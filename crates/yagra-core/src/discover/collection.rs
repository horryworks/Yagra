// SPDX-License-Identifier: AGPL-3.0-only
//! Collection-set persistence: which OIDs/metrics to collect, per profile and per node.
//!
//! Mirrors [`crate::alerts::thresholds::ThresholdStore`]: scope-based rows that the scheduler
//! resolves into an effective per-node set via [`yagra_common::resolve_collection_set`]
//! (a node-level item overrides the profile default with the same metric name). This is
//! the I/O adapter only; resolution and the built-in catalog live in `yagra-common`.

use serde::Serialize;
use sqlx::{PgPool, Row};
use std::collections::BTreeSet;
use uuid::Uuid;
use yagra_common::{
    CollectionItem, CollectionKind, MetricKind, OpticalFlavor, ScopeLevel, ScopedCollectionItem,
    METRIC_CISCO_TEMP_C, METRIC_IF_RX_POWER_DBM, METRIC_IF_TX_POWER_DBM,
};

/// Why a collection item may not carry a metric name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemNameFault {
    /// Not a legal metric name.
    Invalid,
    /// The liveness sentinel, which is a check's name and not a metric's.
    Reserved,
    /// An optical item named for a reading its dialect does not publish.
    NotOptical,
}

/// What is wrong with a collection item's metric name. The API edge and the configuration-bundle
/// import both ask this: they write the same table, and the looser one would be the way in.
///
/// It judges the name only. An optical item whose OID names no known dialect is the caller's to
/// refuse for the OID, so no name fault is reported for it.
#[must_use]
pub fn item_name_fault(metric_name: &str, collection: &str, oid: &str) -> Option<ItemNameFault> {
    if !yagra_common::is_valid_metric_name(metric_name) {
        return Some(ItemNameFault::Invalid);
    }
    // The liveness sentinel is a *check* name, not a metric, and the two share an identity space:
    // `check_id` is a hash of `(node, name)`, so a collected metric spelled this way would land on
    // the node's liveness check state and have its samples fight the reachability outcome for the
    // same dwell window. Nothing downstream would report an error — the node would just start
    // flipping (ADR-075).
    if metric_name == crate::alerts::LIVENESS {
        return Some(ItemNameFault::Reserved);
    }
    if collection != CollectionKind::Optical.as_str() {
        return None;
    }
    // The correlated Cisco table carries one reading that is not a port's: the chassis
    // temperature (ADR-070 decision 2). It is permitted **only** for that dialect, because
    // only that walk produces rows with no interface behind them — allowing it everywhere
    // would let an operator configure an item the poller can never publish: stored, listed and
    // silently never collected.
    let light = [METRIC_IF_RX_POWER_DBM, METRIC_IF_TX_POWER_DBM].contains(&metric_name);
    let permitted = match OpticalFlavor::from_root(oid)? {
        OpticalFlavor::CiscoEntitySensor => light || metric_name == METRIC_CISCO_TEMP_C,
        OpticalFlavor::EntitySensor
        | OpticalFlavor::Huawei
        | OpticalFlavor::Juniper
        | OpticalFlavor::H3c => light,
    };
    (!permitted).then_some(ItemNameFault::NotOptical)
}

/// A stored collection item with its id and scope, for the API (the scheduler ignores id).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct StoredCollectionItem {
    pub id: Uuid,
    pub scope_level: ScopeLevel,
    pub scope_id: Uuid,
    #[serde(flatten)]
    pub item: CollectionItem,
    pub enabled: bool,
}

/// Read the stored `collection` token back into its kind.
///
/// 🚨 **This used to be its own `match` ending in `_ => Scalar`, and that wildcard shipped a silent
/// total failure.** ADR-062's `optical` rows were seeded, read back as scalars, dispatched as SNMP
/// GETs of a table root, and produced nothing — with no error, no log line, and a green test suite,
/// because every test constructed the enum directly instead of going through the database. The
/// token list now lives on the enum ([`CollectionKind::from_token`]) so adding a variant cannot
/// leave a reader behind.
///
/// An unknown token still has to mean *something* here, since the row exists and the query already
/// succeeded. `Scalar` remains the fallback — it is the shape that asks the device for one OID and
/// stops — but it is now reached only by a token no binary knows, and it says so.
fn parse_collection_kind(s: &str) -> CollectionKind {
    CollectionKind::from_token(s).unwrap_or_else(|| {
        tracing::warn!(
            token = %s,
            "unknown collection kind in the database — treating it as a scalar GET. This row was \
             written by a newer core; the metric it names will not be collected correctly until \
             this binary is upgraded."
        );
        CollectionKind::Scalar
    })
}

fn parse_metric_kind(s: &str) -> MetricKind {
    match s {
        "counter" => MetricKind::Counter,
        _ => MetricKind::Gauge,
    }
}

fn parse_scope_level(s: &str) -> ScopeLevel {
    match s {
        "node" => ScopeLevel::Node,
        _ => ScopeLevel::Profile,
    }
}

/// Every metric name among `items` that publishes **one series per interface** (ADR-076).
///
/// Answered by [`yagra_common::item_publishes_per_interface`] — the OID rules it applies are the only
/// thing that can decide this, because `ifindex` is a row key rather than a port number (ADR-011).
/// The engine needs the set, not a per-metric probe, because it asks the question once per distinct
/// metric on every poll result. `items` is [`CollectionRepo::collected_items`].
///
/// ➕ Plus [`yagra_common::meraki_interface_metrics`] (ADR-167 decision 8, ADR-168 decision 2): a Meraki
/// switch port's traffic and an access point's non-Wi-Fi utilization are read from the Dashboard, so
/// no collection item — and so no OID — could ever declare them. The port's status and speed use the
/// SNMP names, and the radio's other readings the controller-walked radios' names, which the
/// built-in catalog declares already.
pub fn per_interface_metric_names(items: &[CollectionItem]) -> BTreeSet<String> {
    items
        .iter()
        .filter(|i| yagra_common::item_publishes_per_interface(i))
        .map(|i| i.metric_name.clone())
        .chain(yagra_common::meraki_interface_metrics().map(str::to_owned))
        .collect()
}

/// PostgreSQL-backed collection-set store.
pub struct CollectionRepo {
    pool: PgPool,
}

impl CollectionRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The ids of every profile in `category`. Profiles are tens of rows, so this is one small
    /// read however many nodes there are.
    pub async fn profiles_in_category(
        &self,
        category: yagra_common::ProfileCategory,
    ) -> anyhow::Result<std::collections::HashSet<Uuid>> {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM profiles WHERE category = $1")
            .bind(category.as_str())
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.into_iter().collect())
    }

    /// The enabled collection items that apply to a node, each tagged with the scope it came
    /// from: **profile-scope** items from the templates attached to the node's profile, plus
    /// **node-scope** ad-hoc overrides. The scheduler resolves these (node overrides profile,
    /// duplicate metric names across templates dedup by name); an empty result means "fall
    /// back to the built-in catalog".
    pub async fn list_items_for_node(
        &self,
        node_id: Uuid,
        profile_id: Option<Uuid>,
    ) -> anyhow::Result<Vec<ScopedCollectionItem>> {
        let to_item = |metric_name: String,
                       oid: String,
                       collection: String,
                       metric_kind: String| CollectionItem {
            metric_name,
            oid,
            kind: parse_collection_kind(&collection),
            metric_kind: parse_metric_kind(&metric_kind),
        };

        let mut out: Vec<ScopedCollectionItem> = Vec::new();

        // Profile scope: metrics from every template attached to the node's profile, each tagged
        // with its template's name — the heading the node Overview files it under (ADR-046 Inc.9).
        //
        // ⚠️ The ORDER BY is load-bearing. Two templates on one profile may declare the same metric
        // name, and among items at one level the first row wins (`resolve_scoped`). Unordered, the
        // winner — the OID that is polled, and the heading — was whatever order the planner chose,
        // and the scheduler and the inventory read in different requests could disagree.
        if let Some(profile) = profile_id {
            let rows = sqlx::query(
                "SELECT cti.metric_name, cti.oid, cti.collection, cti.metric_kind, \
                        ct.name AS template_name \
                 FROM profile_collection_templates pct \
                 JOIN collection_templates ct ON ct.id = pct.template_id \
                 JOIN collection_template_items cti ON cti.template_id = pct.template_id \
                 WHERE pct.profile_id = $1 AND cti.enabled = true \
                 ORDER BY ct.name, cti.metric_name",
            )
            .bind(profile)
            .fetch_all(&self.pool)
            .await?;
            for row in rows {
                out.push(ScopedCollectionItem::from_template(
                    ScopeLevel::Profile,
                    to_item(
                        row.try_get("metric_name")?,
                        row.try_get("oid")?,
                        row.try_get("collection")?,
                        row.try_get("metric_kind")?,
                    ),
                    row.try_get("template_name")?,
                ));
            }
        }

        // Node scope: the node's own ad-hoc overrides/additions.
        let rows = sqlx::query(
            "SELECT metric_name, oid, collection, metric_kind FROM collection_items \
             WHERE enabled = true AND scope_level = 'node' AND scope_id = $1",
        )
        .bind(node_id)
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            out.push(ScopedCollectionItem::new(
                ScopeLevel::Node,
                to_item(
                    row.try_get("metric_name")?,
                    row.try_get("oid")?,
                    row.try_get("collection")?,
                    row.try_get("metric_kind")?,
                ),
            ));
        }
        Ok(out)
    }

    /// All collection items defined at one scope (for the API editor), with ids.
    pub async fn list_items(
        &self,
        scope_level: &str,
        scope_id: Uuid,
    ) -> anyhow::Result<Vec<StoredCollectionItem>> {
        let rows = sqlx::query(
            "SELECT id, scope_level, scope_id, metric_name, oid, collection, metric_kind, enabled \
             FROM collection_items WHERE scope_level = $1 AND scope_id = $2 ORDER BY metric_name",
        )
        .bind(scope_level)
        .bind(scope_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(StoredCollectionItem {
                    id: row.try_get("id")?,
                    scope_level: parse_scope_level(&row.try_get::<String, _>("scope_level")?),
                    scope_id: row.try_get("scope_id")?,
                    item: CollectionItem {
                        metric_name: row.try_get("metric_name")?,
                        oid: row.try_get("oid")?,
                        kind: parse_collection_kind(&row.try_get::<String, _>("collection")?),
                        metric_kind: parse_metric_kind(&row.try_get::<String, _>("metric_kind")?),
                    },
                    enabled: row.try_get("enabled")?,
                })
            })
            .collect()
    }

    /// Create (or update, on the unique scope+metric_name) a collection item; returns its id.
    /// Upserts so re-adding the same metric at a scope edits it rather than 409-ing.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_item(
        &self,
        scope_level: &str,
        scope_id: Uuid,
        metric_name: &str,
        oid: &str,
        collection: &str,
        metric_kind: &str,
        enabled: bool,
    ) -> anyhow::Result<Uuid> {
        let row = sqlx::query(
            "INSERT INTO collection_items \
                (id, scope_level, scope_id, metric_name, oid, collection, metric_kind, enabled) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (scope_level, scope_id, metric_name) DO UPDATE SET \
                oid = EXCLUDED.oid, collection = EXCLUDED.collection, \
                metric_kind = EXCLUDED.metric_kind, enabled = EXCLUDED.enabled \
             RETURNING id",
        )
        .bind(Uuid::new_v4())
        .bind(scope_level)
        .bind(scope_id)
        .bind(metric_name)
        .bind(oid)
        .bind(collection)
        .bind(metric_kind)
        .bind(enabled)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get("id")?)
    }

    /// Whether any stored collection item or template item declares `metric_name` as a raw
    /// counter. Consulted by threshold creation: a counter's sampled value is monotonic, so a
    /// fixed bound cannot be evaluated against it (rates are query-time derived, ADR-012).
    pub async fn metric_declared_counter(&self, metric_name: &str) -> anyhow::Result<bool> {
        let row = sqlx::query(
            "SELECT EXISTS(SELECT 1 FROM collection_items \
                    WHERE metric_name = $1 AND metric_kind = 'counter') \
                 OR EXISTS(SELECT 1 FROM collection_template_items \
                    WHERE metric_name = $1 AND metric_kind = 'counter') AS is_counter",
        )
        .bind(metric_name)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get("is_counter")?)
    }

    /// Every collection item this deployment knows: the built-in catalogue plus both
    /// operator-editable item tables.
    ///
    /// Read whole because two sets are derived from it, and both are decided in Rust from the OID
    /// rather than stored: which metric names publish **one series per interface**
    /// ([`per_interface_metric_names`], ADR-076 — `ifindex` is a row key rather than a port number,
    /// ADR-011) and which carry a vendor **no-reading placeholder**
    /// ([`yagra_alert::no_reading::NoReadingMarkers::from_items`], ADR-156). One read means the two
    /// can never be built from different states of the tables.
    ///
    /// Both item tables are consulted, exactly as [`Self::metric_declared_counter`] does: an item
    /// defined on a template and one defined at a scope are the same thing to a poller, and
    /// consulting only one would silently leave half the fleet's interface metrics sharing a
    /// single check. `enabled` is deliberately not consulted: the question is what a metric *is*,
    /// and a disabled item whose name is still arriving from somewhere else must not change it.
    pub async fn collected_items(&self) -> anyhow::Result<Vec<CollectionItem>> {
        let mut out = yagra_common::builtin_catalog();
        let rows = sqlx::query(
            "SELECT metric_name, oid, collection, metric_kind FROM collection_items              UNION              SELECT metric_name, oid, collection, metric_kind FROM collection_template_items",
        )
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            out.push(CollectionItem {
                metric_name: row.try_get("metric_name")?,
                oid: row.try_get("oid")?,
                kind: parse_collection_kind(&row.try_get::<String, _>("collection")?),
                metric_kind: parse_metric_kind(&row.try_get::<String, _>("metric_kind")?),
            });
        }
        Ok(out)
    }

    /// Delete a collection item by id. Returns whether a row was removed.
    pub async fn delete_item(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM collection_items WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ── Collection templates (reusable metric bundles) ───────────────────────

    /// All collection templates with their metric counts (for the templates list + the
    /// profile attach picker).
    pub async fn list_templates(&self) -> anyhow::Result<Vec<TemplateSummary>> {
        let rows = sqlx::query(
            "SELECT t.id, t.name, t.description, count(i.id) AS item_count, \
                    (SELECT count(*) FROM profile_collection_templates pp \
                      WHERE pp.template_id = t.id) AS profile_count \
             FROM collection_templates t \
             LEFT JOIN collection_template_items i ON i.template_id = t.id \
             GROUP BY t.id, t.name, t.description ORDER BY t.name",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(template_summary).collect()
    }

    /// Create a template; returns its id, or [`CreateTemplateOutcome::NameTaken`] on a
    /// duplicate name (the `name` column is UNIQUE).
    pub async fn create_template(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> anyhow::Result<CreateTemplateOutcome> {
        let id = Uuid::new_v4();
        let res = sqlx::query(
            "INSERT INTO collection_templates (id, name, description) VALUES ($1, $2, $3)",
        )
        .bind(id)
        .bind(name)
        .bind(description)
        .execute(&self.pool)
        .await;
        match res {
            Ok(_) => Ok(CreateTemplateOutcome::Created(id)),
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23505") => {
                Ok(CreateTemplateOutcome::NameTaken)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Delete a template (cascades to its items + profile links). Returns whether it existed.
    pub async fn delete_template(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM collection_templates WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// The metrics in a template (for the template editor).
    pub async fn list_template_items(
        &self,
        template_id: Uuid,
    ) -> anyhow::Result<Vec<TemplateItem>> {
        let rows = sqlx::query(
            "SELECT id, metric_name, oid, collection, metric_kind, enabled \
             FROM collection_template_items WHERE template_id = $1 ORDER BY metric_name",
        )
        .bind(template_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(TemplateItem {
                    id: row.try_get("id")?,
                    item: CollectionItem {
                        metric_name: row.try_get("metric_name")?,
                        oid: row.try_get("oid")?,
                        kind: parse_collection_kind(&row.try_get::<String, _>("collection")?),
                        metric_kind: parse_metric_kind(&row.try_get::<String, _>("metric_kind")?),
                    },
                    enabled: row.try_get("enabled")?,
                })
            })
            .collect()
    }

    /// Add (or update, on the unique template+metric_name) a metric in a template; returns its id.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_template_item(
        &self,
        template_id: Uuid,
        metric_name: &str,
        oid: &str,
        collection: &str,
        metric_kind: &str,
        enabled: bool,
    ) -> anyhow::Result<Uuid> {
        let row = sqlx::query(
            "INSERT INTO collection_template_items \
                (id, template_id, metric_name, oid, collection, metric_kind, enabled) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (template_id, metric_name) DO UPDATE SET \
                oid = EXCLUDED.oid, collection = EXCLUDED.collection, \
                metric_kind = EXCLUDED.metric_kind, enabled = EXCLUDED.enabled \
             RETURNING id",
        )
        .bind(Uuid::new_v4())
        .bind(template_id)
        .bind(metric_name)
        .bind(oid)
        .bind(collection)
        .bind(metric_kind)
        .bind(enabled)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get("id")?)
    }

    /// Delete a metric from a template (scoped to the template so a wrong id can't reach
    /// another template's row). Returns whether a row was removed.
    pub async fn delete_template_item(
        &self,
        template_id: Uuid,
        item_id: Uuid,
    ) -> anyhow::Result<bool> {
        let res =
            sqlx::query("DELETE FROM collection_template_items WHERE id = $1 AND template_id = $2")
                .bind(item_id)
                .bind(template_id)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() > 0)
    }

    /// The templates attached to a profile.
    pub async fn list_profile_templates(
        &self,
        profile_id: Uuid,
    ) -> anyhow::Result<Vec<TemplateSummary>> {
        let rows = sqlx::query(
            "SELECT t.id, t.name, t.description, count(i.id) AS item_count, \
                    (SELECT count(*) FROM profile_collection_templates pp \
                      WHERE pp.template_id = t.id) AS profile_count \
             FROM profile_collection_templates pct \
             JOIN collection_templates t ON t.id = pct.template_id \
             LEFT JOIN collection_template_items i ON i.template_id = t.id \
             WHERE pct.profile_id = $1 \
             GROUP BY t.id, t.name, t.description ORDER BY t.name",
        )
        .bind(profile_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(template_summary).collect()
    }

    /// Replace the set of templates attached to a profile (transactional).
    pub async fn set_profile_templates(
        &self,
        profile_id: Uuid,
        template_ids: &[Uuid],
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM profile_collection_templates WHERE profile_id = $1")
            .bind(profile_id)
            .execute(&mut *tx)
            .await?;
        for template_id in template_ids {
            sqlx::query(
                "INSERT INTO profile_collection_templates (profile_id, template_id) \
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(profile_id)
            .bind(template_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

/// Read one template listing row (both listings project the same columns).
///
/// Their `profile_count` is a correlated subquery rather than a second join: joined beside the
/// items, every link would be counted once per metric and every metric once per link.
fn template_summary(row: sqlx::postgres::PgRow) -> anyhow::Result<TemplateSummary> {
    Ok(TemplateSummary {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        item_count: row.try_get("item_count")?,
        profile_count: row.try_get("profile_count")?,
    })
}

/// A collection template row for the API (id + name + description + metric count).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TemplateSummary {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub item_count: i64,
    /// How many device profiles have this template attached. Every node using one of those
    /// profiles collects the template's metrics, so an edit here reaches all of them.
    pub profile_count: i64,
}

/// One metric in a template, with its id, for the template editor.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TemplateItem {
    pub id: Uuid,
    #[serde(flatten)]
    pub item: CollectionItem,
    pub enabled: bool,
}

/// Result of creating a template: its new id, or that the name is already taken.
pub enum CreateTemplateOutcome {
    Created(Uuid),
    NameTaken,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This module's code, comments stripped — see
    /// [`crate::module_source::code_no_comments`] for why both.
    fn production_source() -> String {
        crate::module_source::code_no_comments("src/discover", "collection")
    }

    /// ADR-167 decision 8 and ADR-168 decision 2: a Meraki switch port's traffic and an access point's
    /// non-Wi-Fi utilization are per-interface whatever the catalogue holds — no item can declare
    /// them — and only those three names are added.
    #[test]
    fn a_meraki_switch_ports_traffic_is_per_interface_with_no_item_behind_it() {
        let set = per_interface_metric_names(&[]);
        assert_eq!(
            set.iter().map(String::as_str).collect::<Vec<_>>(),
            [
                "meraki_port_in_bps",
                "meraki_port_out_bps",
                "wlan_radio_non_wifi_util_pct"
            ]
        );
    }

    #[test]
    fn an_unknown_stored_token_degrades_to_the_safe_default() {
        // These columns carry what some build wrote, and a newer core may use a token this one has
        // never seen. Each fallback is the conservative reading: a `Scalar` collection fetches one
        // OID instead of walking a table, and a `Gauge` is used as-is rather than being treated as
        // a counter — the direction that cannot fabricate a rate.
        assert_eq!(parse_collection_kind("nonsense"), CollectionKind::Scalar);
        assert_eq!(parse_metric_kind("nonsense"), MetricKind::Gauge);
        assert_eq!(parse_scope_level("nonsense"), ScopeLevel::Profile);
    }

    #[test]
    fn the_parsers_round_trip_every_token_the_writers_store() {
        // `create_item` / `create_template_item` bind the caller's string straight into the column,
        // so reader and writer must agree on the whole vocabulary or a stored row reads back as
        // something else entirely.
        assert_eq!(parse_collection_kind("table"), CollectionKind::Table);
        assert_eq!(parse_collection_kind("scalar"), CollectionKind::Scalar);
        assert_eq!(parse_metric_kind("counter"), MetricKind::Counter);
        assert_eq!(parse_metric_kind("gauge"), MetricKind::Gauge);
        assert_eq!(parse_scope_level("node"), ScopeLevel::Node);
        assert_eq!(parse_scope_level("profile"), ScopeLevel::Profile);
    }

    #[test]
    fn the_counter_probe_asks_both_tables_because_a_metric_can_live_in_either() {
        // A metric is a counter if *any* stored item says so — ad-hoc node items and template
        // items are two independent places an operator can declare one, and the threshold guard
        // that consumes this must not be fooled by checking only one of them.
        let src = production_source();
        assert!(src.contains("FROM collection_items"));
        assert!(src.contains("FROM collection_template_items"));
        let probe = src
            .split_once("pub async fn metric_declared_counter")
            .expect("the counter probe exists")
            .1;
        let body = probe.split_once("pub async fn").map_or(probe, |(b, _)| b);
        assert_eq!(
            body.matches("metric_kind = 'counter'").count(),
            2,
            "both item tables must be consulted, or a counter threshold slips through"
        );
        assert!(
            body.contains("$1"),
            "the metric name must be bound, never interpolated"
        );
    }

    #[test]
    fn both_template_listings_count_profiles_apart_from_the_metric_join() {
        // A second join on the links beside the items join would multiply the two counts into
        // each other. The database test proves the numbers; this pins the shape where no database
        // runs.
        let src = production_source();
        for list in [
            "pub async fn list_templates",
            "pub async fn list_profile_templates",
        ] {
            let body = src.split_once(list).expect("the listing exists").1;
            let body = body.split_once("pub async fn").map_or(body, |(b, _)| b);
            assert!(
                body.contains("(SELECT count(*) FROM profile_collection_templates pp"),
                "{list}: the profile count is a correlated subquery"
            );
            assert!(
                !body.contains("LEFT JOIN profile_collection_templates"),
                "{list}: joined, the links would be counted once per metric"
            );
        }
    }

    #[test]
    fn deleting_a_template_item_is_scoped_to_its_template() {
        // Without the template_id in the WHERE, a wrong id would reach across and delete another
        // template's row — a cross-tenant delete by typo.
        assert!(production_source()
            .contains("DELETE FROM collection_template_items WHERE id = $1 AND template_id = $2"));
    }

    #[test]
    fn replacing_a_profiles_templates_is_transactional() {
        // The delete-then-insert would otherwise be able to land half-applied, leaving a profile
        // collecting nothing at all.
        let src = production_source();
        let replace = src
            .split_once("pub async fn set_profile_templates")
            .expect("the replace exists")
            .1;
        assert!(replace.contains("self.pool.begin()"));
        assert!(replace.contains("tx.commit()"));
        assert!(replace.contains("DELETE FROM profile_collection_templates WHERE profile_id = $1"));
    }

    #[test]
    fn a_duplicate_template_name_is_a_named_outcome_not_an_opaque_error() {
        // 23505 is the unique violation on `collection_templates.name`; mapping it here is what
        // lets the API answer 409 instead of 500.
        let src = production_source();
        assert!(src.contains(r#"e.code().as_deref() == Some("23505")"#));
        assert!(src.contains("CreateTemplateOutcome::NameTaken"));
    }

    #[test]
    fn every_statement_binds_its_values_instead_of_interpolating_them() {
        // Metric names, OIDs and scope levels all arrive from the API edge.
        let src = production_source();
        for builder in ["format!(", "push_str("] {
            assert!(
                !src.contains(builder),
                "SQL may be being built by string concatenation ({builder}); bind the value instead"
            );
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn re_adding_a_metric_at_one_scope_edits_it_instead_of_adding_a_second(
        pool: sqlx::PgPool,
    ) {
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "core-sw-01", 11, None).await;
        let other = yagra_base::pgtest::node(&pool, "core-sw-02", 12, None).await;

        let first = repo
            .create_item(
                "node",
                node,
                "cpu_load",
                "1.3.6.1.4.1.9.1",
                "scalar",
                "gauge",
                true,
            )
            .await
            .expect("create");
        // The upsert is on `(scope_level, scope_id, metric_name)`. Re-adding the same metric edits
        // the row and returns the id it already had, which is what lets the API answer without a
        // 409 — a second row would give the scheduler two answers for one metric name.
        let again = repo
            .create_item(
                "node",
                node,
                "cpu_load",
                "1.3.6.1.4.1.2011.5",
                "table",
                "counter",
                false,
            )
            .await
            .expect("create");
        assert_eq!(again, first, "the upsert must return the row it updated");
        assert_eq!(yagra_base::pgtest::rows(&pool, "collection_items").await, 1);

        let stored = repo.list_items("node", node).await.expect("list");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].item.oid, "1.3.6.1.4.1.2011.5");
        assert_eq!(stored[0].item.kind, CollectionKind::Table);
        assert_eq!(stored[0].item.metric_kind, MetricKind::Counter);
        assert!(!stored[0].enabled);

        // The same metric name at a *different* scope is a different row — the uniqueness is per
        // scope, which is the whole point of a per-node override existing at all.
        let elsewhere = repo
            .create_item(
                "node",
                other,
                "cpu_load",
                "1.3.6.1.4.1.9.1",
                "scalar",
                "gauge",
                true,
            )
            .await
            .expect("create");
        assert_ne!(elsewhere, first);
        assert_eq!(yagra_base::pgtest::rows(&pool, "collection_items").await, 2);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn what_a_node_collects_is_its_profiles_templates_plus_its_own_overrides(
        pool: sqlx::PgPool,
    ) {
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "core-sw-01", 11, None).await;
        let profile = yagra_base::pgtest::profile(&pool, "Generic switch").await;

        let template = match repo
            .create_template("Interfaces", Some("the usual"))
            .await
            .expect("create template")
        {
            CreateTemplateOutcome::Created(id) => id,
            CreateTemplateOutcome::NameTaken => panic!("a fresh database cannot have this name"),
        };
        repo.create_template_item(
            template,
            "if_in_octets",
            "1.3.6.1.2.1.31.1.1.1.6",
            "table",
            "counter",
            true,
        )
        .await
        .expect("template item");
        // Disabled in the template. A poller that collected it anyway would walk a table nobody
        // asked for on every node carrying this profile.
        repo.create_template_item(
            template,
            "if_out_errors",
            "1.3.6.1.2.1.2.2.1.20",
            "table",
            "counter",
            false,
        )
        .await
        .expect("template item");
        repo.set_profile_templates(profile, &[template])
            .await
            .expect("attach");

        repo.create_item(
            "node",
            node,
            "cpu_load",
            "1.3.6.1.4.1.9.1",
            "scalar",
            "gauge",
            true,
        )
        .await
        .expect("node item");
        repo.create_item(
            "node",
            node,
            "sensor_temp",
            "1.3.6.1.4.1.9.2",
            "scalar",
            "gauge",
            false,
        )
        .await
        .expect("node item");
        // A *group*-scope row carrying the node's own id. The node read filters on
        // `scope_level = 'node'` as well as on the id, and without that half this row would be
        // collected from a scope the operator never attached to this node.
        repo.create_item(
            "group",
            node,
            "not_mine",
            "1.3.6.1.4.1.9.3",
            "scalar",
            "gauge",
            true,
        )
        .await
        .expect("group item");

        let mut got = repo
            .list_items_for_node(node, Some(profile))
            .await
            .expect("for node");
        got.sort_by(|a, b| a.item.metric_name.cmp(&b.item.metric_name));
        assert_eq!(
            got.iter()
                .map(|s| (s.level, s.item.metric_name.as_str()))
                .collect::<Vec<_>>(),
            [
                (ScopeLevel::Node, "cpu_load"),
                (ScopeLevel::Profile, "if_in_octets"),
            ]
        );
        // The level each item reports is what lets the resolver let a node override its profile,
        // so a read that returned the right metrics under the wrong level would resolve backwards.
        assert_eq!(got[1].item.kind, CollectionKind::Table);
        assert_eq!(got[1].item.metric_kind, MetricKind::Counter);
        // A profile item names the set it came from — the node Overview's heading for it — and a
        // node's own item names none (ADR-046 Inc.9).
        assert_eq!(got[0].template, None);
        assert_eq!(got[1].template.as_deref(), Some("Interfaces"));

        // With no profile the template half is not queried at all — a node with no profile
        // collects only what was put on it.
        let node_only = repo
            .list_items_for_node(node, None)
            .await
            .expect("for node");
        assert_eq!(
            node_only
                .iter()
                .map(|s| s.item.metric_name.as_str())
                .collect::<Vec<_>>(),
            ["cpu_load"]
        );

        // Another node carrying the same profile gets the profile half and nothing of this node's.
        let sibling = yagra_base::pgtest::node(&pool, "core-sw-02", 12, None).await;
        let theirs = repo
            .list_items_for_node(sibling, Some(profile))
            .await
            .expect("for node");
        assert_eq!(
            theirs
                .iter()
                .map(|s| (s.level, s.item.metric_name.as_str()))
                .collect::<Vec<_>>(),
            [(ScopeLevel::Profile, "if_in_octets")]
        );
    }

    /// Two sets on one profile that declare the same name: the winner is decided by the rows'
    /// order, so the read must order them — by set name, never by insertion or by the planner.
    /// Created and attached Zeta-first so that an unordered read has a real chance to disagree.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn two_sets_declaring_one_name_resolve_the_same_way_every_time(pool: sqlx::PgPool) {
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "wlc-01", 21, None).await;
        let profile = yagra_base::pgtest::profile(&pool, "Wireless controller").await;
        let mut ids = Vec::new();
        for (name, oid) in [
            ("Zeta set", "1.3.6.1.4.1.9.9"),
            ("Alpha set", "1.3.6.1.4.1.9.1"),
        ] {
            let id = match repo.create_template(name, None).await.expect("template") {
                CreateTemplateOutcome::Created(id) => id,
                CreateTemplateOutcome::NameTaken => panic!("fresh database"),
            };
            repo.create_template_item(id, "shared_total", oid, "scalar", "gauge", true)
                .await
                .expect("item");
            ids.push(id);
        }
        repo.set_profile_templates(profile, &ids)
            .await
            .expect("attach");

        let rows = repo
            .list_items_for_node(node, Some(profile))
            .await
            .expect("for node");
        assert_eq!(
            rows.iter()
                .map(|s| s.template.as_deref().unwrap_or("-"))
                .collect::<Vec<_>>(),
            ["Alpha set", "Zeta set"],
            "rows are ordered by set name"
        );
        let won = yagra_common::resolve_scoped(&rows);
        assert_eq!(won.len(), 1);
        assert_eq!(won[0].template.as_deref(), Some("Alpha set"));
        assert_eq!(won[0].item.oid, "1.3.6.1.4.1.9.1");
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn deleting_an_item_removes_exactly_that_row(pool: sqlx::PgPool) {
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "core-sw-01", 11, None).await;
        let doomed = repo
            .create_item(
                "node",
                node,
                "cpu_load",
                "1.3.6.1.4.1.9.1",
                "scalar",
                "gauge",
                true,
            )
            .await
            .expect("create");
        repo.create_item(
            "node",
            node,
            "mem_used",
            "1.3.6.1.4.1.9.2",
            "scalar",
            "gauge",
            true,
        )
        .await
        .expect("create");

        assert!(repo.delete_item(doomed).await.expect("delete"));
        assert_eq!(
            repo.list_items("node", node)
                .await
                .expect("list")
                .iter()
                .map(|i| i.item.metric_name.as_str())
                .collect::<Vec<_>>(),
            ["mem_used"]
        );

        // An id that is not there reports it rather than reporting success — the API edge turns
        // that `false` into a 404, so a statement that always claimed a row would make deleting an
        // already-deleted item look like it worked.
        assert!(!repo.delete_item(doomed).await.expect("delete"));
        assert!(!repo.delete_item(Uuid::new_v4()).await.expect("delete"));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_metric_is_a_counter_from_either_table_it_can_be_declared_in(pool: sqlx::PgPool) {
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "core-sw-01", 11, None).await;
        let template = match repo
            .create_template("Interfaces", None)
            .await
            .expect("template")
        {
            CreateTemplateOutcome::Created(id) => id,
            CreateTemplateOutcome::NameTaken => panic!("a fresh database cannot have this name"),
        };

        // Nothing declares it, so nothing says it is a counter. This is the answer that lets a
        // threshold be created, so a statement that failed open here would let an operator set a
        // fixed bound on a monotonic value and never see it fire.
        assert!(!repo
            .metric_declared_counter("cpu_load")
            .await
            .expect("probe"));

        repo.create_item(
            "node",
            node,
            "cpu_load",
            "1.3.6.1.4.1.9.1",
            "scalar",
            "gauge",
            true,
        )
        .await
        .expect("item");
        assert!(
            !repo
                .metric_declared_counter("cpu_load")
                .await
                .expect("probe"),
            "a gauge is not a counter"
        );

        // Declared at a scope…
        repo.create_item(
            "node",
            node,
            "if_in_octets",
            "1.3.6.1.2.1.31.1.1.1.6",
            "table",
            "counter",
            true,
        )
        .await
        .expect("item");
        assert!(repo
            .metric_declared_counter("if_in_octets")
            .await
            .expect("probe"));

        // …and the other half of the `OR EXISTS`: declared only on a template. An item defined on
        // a template and one defined at a scope are the same thing to a poller, so a probe that
        // consulted one table would answer "not a counter" about half the fleet's counters.
        repo.create_template_item(
            template,
            "if_out_errors",
            "1.3.6.1.2.1.2.2.1.20",
            "table",
            "counter",
            true,
        )
        .await
        .expect("template item");
        assert!(repo
            .metric_declared_counter("if_out_errors")
            .await
            .expect("probe"));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_per_interface_set_unions_the_catalog_with_both_item_tables(pool: sqlx::PgPool) {
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "core-sw-01", 11, None).await;
        let template = match repo
            .create_template("Interfaces", None)
            .await
            .expect("template")
        {
            CreateTemplateOutcome::Created(id) => id,
            CreateTemplateOutcome::NameTaken => panic!("a fresh database cannot have this name"),
        };

        // The built-in half answers on an empty database — the operator tables only add to it.
        let builtin = per_interface_metric_names(&repo.collected_items().await.expect("items"));
        // Both names come out of the catalogue rather than being spelled here: a metric name that
        // does not exist satisfies the negation below without checking anything, and the positive
        // one was wrong on the first run (the built-in is `if_hc_in_octets`, not `if_in_octets`).
        let table_builtin = yagra_common::builtin_catalog()
            .into_iter()
            .find(yagra_common::item_publishes_per_interface)
            .expect("the catalogue has a per-interface table item");
        assert!(builtin.contains(&table_builtin.metric_name), "{builtin:?}");
        let scalar_builtin = yagra_common::builtin_catalog()
            .into_iter()
            .find(|i| i.kind == CollectionKind::Scalar)
            .expect("the catalogue has a scalar");
        assert!(
            !builtin.contains(&scalar_builtin.metric_name),
            "{builtin:?}"
        );

        // A table item whose column base is an ifTable/ifXTable column: per-interface.
        repo.create_item(
            "node",
            node,
            "if_in_broadcast",
            "1.3.6.1.2.1.31.1.1.1.3",
            "table",
            "counter",
            true,
        )
        .await
        .expect("item");
        // A table item indexed by something else — a vendor CPU table. The row keys look exactly
        // like ifIndexes and are not (ADR-011), which is why the OID decides and not the values.
        repo.create_item(
            "node",
            node,
            "cpu_5sec",
            "1.3.6.1.4.1.9.9.109.1.1.1.1.3",
            "table",
            "gauge",
            true,
        )
        .await
        .expect("item");
        // A scalar, whatever its OID.
        repo.create_item(
            "node",
            node,
            "sensor_temp",
            "1.3.6.1.2.1.31.1.1.1.9",
            "scalar",
            "gauge",
            true,
        )
        .await
        .expect("item");
        // Template-only, and per-interface. The doc says consulting one table would "silently
        // leave half the fleet's interface metrics sharing a single check" — this is that half.
        //
        // 🚨 The name must be one the built-in catalogue does not already carry, and that is
        // asserted rather than assumed: the first version of this used `if_out_discards`, which
        // *is* a built-in, so dropping the template table from the UNION left the test green.
        const TEMPLATE_ONLY: &str = "template_only_if_counter";
        assert!(!builtin.contains(TEMPLATE_ONLY), "{builtin:?}");
        repo.create_template_item(
            template,
            TEMPLATE_ONLY,
            "1.3.6.1.2.1.2.2.1.19",
            "table",
            "counter",
            true,
        )
        .await
        .expect("template item");

        let set = per_interface_metric_names(&repo.collected_items().await.expect("items"));
        assert!(set.contains("if_in_broadcast"), "{set:?}");
        assert!(set.contains(TEMPLATE_ONLY), "the template table: {set:?}");
        assert!(
            !set.contains("cpu_5sec"),
            "not an interface-indexed table: {set:?}"
        );
        assert!(!set.contains("sensor_temp"), "a scalar: {set:?}");
        // …and the built-ins are still there: the union adds, it does not replace.
        assert!(set.contains(&table_builtin.metric_name), "{set:?}");

        // `enabled` is deliberately not consulted: the question is what the metric *is*, and the
        // engine asks it once per distinct metric name on every poll result. A disabled item whose
        // name is still arriving from somewhere else must not change the answer.
        repo.create_item(
            "node",
            node,
            "if_in_unknown_protos",
            "1.3.6.1.2.1.2.2.1.15",
            "table",
            "counter",
            false,
        )
        .await
        .expect("item");
        assert!(
            per_interface_metric_names(&repo.collected_items().await.expect("items"))
                .contains("if_in_unknown_protos")
        );
    }

    /// ADR-156: the no-reading table is built from both item tables, with each row's real kinds —
    /// and an operator item that reuses the metric name on another column takes the marker away.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_no_reading_table_follows_the_items_in_both_tables(pool: sqlx::PgPool) {
        use yagra_alert::no_reading::NoReadingMarkers;
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "S90001wac002", 12, None).await;
        let template = match repo
            .create_template("Huawei VRP health (test)", None)
            .await
            .expect("template")
        {
            CreateTemplateOutcome::Created(id) => id,
            CreateTemplateOutcome::NameTaken => panic!("a fresh database cannot have this name"),
        };
        repo.create_template_item(
            template,
            "huawei_temp",
            "1.3.6.1.4.1.2011.5.25.31.1.1.1.1.11",
            "table",
            "gauge",
            true,
        )
        .await
        .expect("template item");

        let items = repo.collected_items().await.expect("items");
        let temp: Vec<&CollectionItem> = items
            .iter()
            .filter(|i| i.metric_name == "huawei_temp")
            .collect();
        assert_eq!(temp.len(), 1, "{temp:?}");
        assert_eq!(temp[0].kind, CollectionKind::Table);
        assert_eq!(temp[0].metric_kind, MetricKind::Gauge);
        assert_ne!(
            NoReadingMarkers::from_items(&items),
            NoReadingMarkers::default(),
            "a template item on the declared column carries its placeholder"
        );

        // A counter item reads back as a counter: the kind is read, not assumed.
        repo.create_item(
            "node",
            node,
            "if_in_broadcast",
            "1.3.6.1.2.1.31.1.1.1.3",
            "table",
            "counter",
            true,
        )
        .await
        .expect("item");
        let items = repo.collected_items().await.expect("items");
        assert!(items
            .iter()
            .any(|i| i.metric_name == "if_in_broadcast" && i.metric_kind == MetricKind::Counter));

        // The same name on another column, from the other table: core cannot tell those samples
        // apart, so the name loses its marker.
        repo.create_item(
            "node",
            node,
            "huawei_temp",
            "1.3.6.1.4.1.99999.1.1.1",
            "table",
            "gauge",
            true,
        )
        .await
        .expect("item");
        assert_eq!(
            NoReadingMarkers::from_items(&repo.collected_items().await.expect("items")),
            NoReadingMarkers::default()
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_template_with_no_metrics_still_lists_with_a_count_of_zero(pool: sqlx::PgPool) {
        let repo = CollectionRepo::new(pool.clone());
        let profile = yagra_base::pgtest::profile(&pool, "Generic switch").await;
        let created = |o: CreateTemplateOutcome| match o {
            CreateTemplateOutcome::Created(id) => id,
            CreateTemplateOutcome::NameTaken => panic!("a fresh database cannot have this name"),
        };
        let filled = created(
            repo.create_template("A interfaces", Some("two"))
                .await
                .expect("t"),
        );
        let empty = created(repo.create_template("B empty", None).await.expect("t"));

        for (metric, oid) in [
            ("if_in_octets", "1.3.6.1.2.1.31.1.1.1.6"),
            ("if_out_octets", "1.3.6.1.2.1.31.1.1.1.10"),
        ] {
            repo.create_template_item(filled, metric, oid, "table", "counter", true)
                .await
                .expect("template item");
        }

        // 🚨 The join is a LEFT JOIN and the count is `count(i.id)`, not `count(*)`. With
        // `count(*)` the empty template reports **1** — the one all-NULL row the outer join
        // produced — and the templates list tells the operator a metric is there to find.
        let all = repo.list_templates().await.expect("list");
        assert_eq!(
            all.iter()
                .map(|t| (t.name.as_str(), t.item_count))
                .collect::<Vec<_>>(),
            [("A interfaces", 2), ("B empty", 0)]
        );
        assert_eq!(all[0].description.as_deref(), Some("two"));
        assert_eq!(all[1].description, None);

        // A template's metrics are its own, by name order.
        let items = repo.list_template_items(filled).await.expect("items");
        assert_eq!(
            items
                .iter()
                .map(|i| i.item.metric_name.as_str())
                .collect::<Vec<_>>(),
            ["if_in_octets", "if_out_octets"]
        );
        assert_eq!(items[0].item.kind, CollectionKind::Table);
        assert_eq!(items[0].item.metric_kind, MetricKind::Counter);
        assert!(items[0].enabled);
        assert!(repo
            .list_template_items(empty)
            .await
            .expect("items")
            .is_empty());

        // The profile's own list is the same shape, restricted to what is attached.
        repo.set_profile_templates(profile, &[filled])
            .await
            .expect("attach");
        let attached = repo
            .list_profile_templates(profile)
            .await
            .expect("attached");
        assert_eq!(
            attached
                .iter()
                .map(|t| (t.name.as_str(), t.item_count, t.profile_count))
                .collect::<Vec<_>>(),
            [("A interfaces", 2, 1)]
        );

        // A second profile using it: the count is of profiles, not of (profile, metric) pairs.
        // Joined beside the two metrics instead of counted apart, it would read 4 here, and the
        // metric count would double with it.
        let other = yagra_base::pgtest::profile(&pool, "Generic router").await;
        repo.set_profile_templates(other, &[filled])
            .await
            .expect("attach");
        assert_eq!(
            repo.list_templates()
                .await
                .expect("list")
                .iter()
                .map(|t| (t.name.as_str(), t.item_count, t.profile_count))
                .collect::<Vec<_>>(),
            [("A interfaces", 2, 2), ("B empty", 0, 0)]
        );
        assert_eq!(
            repo.list_profile_templates(other)
                .await
                .expect("attached")
                .iter()
                .map(|t| (t.item_count, t.profile_count))
                .collect::<Vec<_>>(),
            [(2, 2)]
        );
        assert!(repo
            .list_profile_templates(Uuid::new_v4())
            .await
            .expect("attached")
            .is_empty());

        // Deleting takes the metrics and the attachment with it — both are `ON DELETE CASCADE`
        // from here, so neither has a statement of its own to go wrong separately.
        assert!(repo.delete_template(filled).await.expect("delete"));
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "collection_template_items").await,
            0
        );
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "profile_collection_templates").await,
            0
        );
        assert_eq!(
            repo.list_templates()
                .await
                .expect("list")
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["B empty"]
        );
        assert!(!repo.delete_template(filled).await.expect("delete"));
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn removing_a_metric_from_a_template_cannot_reach_another_templates_row(
        pool: sqlx::PgPool,
    ) {
        let repo = CollectionRepo::new(pool.clone());
        let created = |o: CreateTemplateOutcome| match o {
            CreateTemplateOutcome::Created(id) => id,
            CreateTemplateOutcome::NameTaken => panic!("a fresh database cannot have this name"),
        };
        let mine = created(repo.create_template("A mine", None).await.expect("t"));
        let theirs = created(repo.create_template("B theirs", None).await.expect("t"));
        let my_item = repo
            .create_template_item(
                mine,
                "if_in_octets",
                "1.3.6.1.2.1.31.1.1.1.6",
                "table",
                "counter",
                true,
            )
            .await
            .expect("item");
        let their_item = repo
            .create_template_item(
                theirs,
                "if_out_octets",
                "1.3.6.1.2.1.31.1.1.1.10",
                "table",
                "counter",
                true,
            )
            .await
            .expect("item");

        // 🚨 The delete is keyed on `(id, template_id)`, not on the id alone. The item id comes
        // from the URL, so keying on it alone would let an operator editing one template remove a
        // metric from another — and both templates would look correct to whoever was looking at
        // the one they meant to edit.
        assert!(
            !repo
                .delete_template_item(mine, their_item)
                .await
                .expect("delete"),
            "an item id from another template must not be removable through this template"
        );
        assert_eq!(
            repo.list_template_items(theirs).await.expect("items").len(),
            1
        );

        assert!(repo
            .delete_template_item(mine, my_item)
            .await
            .expect("delete"));
        assert!(repo
            .list_template_items(mine)
            .await
            .expect("items")
            .is_empty());
        assert_eq!(
            repo.list_template_items(theirs).await.expect("items").len(),
            1
        );
        assert!(!repo
            .delete_template_item(mine, my_item)
            .await
            .expect("delete"));
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    /// The reader accepts every token the writer can produce.
    ///
    /// 🚨 The bug this pins was invisible from either side alone: the seeder wrote `optical`
    /// correctly and the enum handled it correctly, but the reader in between fell through a
    /// wildcard to `Scalar`. The scheduler then built an SNMP GET of a table root, the optical
    /// probe was never created, and `list_node_metrics` reported the metric as node-level — all
    /// without an error or a log line.
    ///
    /// ⚠️ This one crosses the writer/reader seam **in Rust only** —
    /// [`an_item_round_trips_with_the_kind_the_wildcard_used_to_swallow`] below is the same
    /// claim through a real column, and is the one that would have caught the original bug.
    #[test]
    fn the_reader_accepts_every_token_the_seeder_writes() {
        for kind in CollectionKind::ALL {
            assert_eq!(
                parse_collection_kind(kind.as_str()),
                kind,
                "{kind:?} does not survive the database round trip"
            );
        }
    }

    /// An unknown token degrades to a scalar GET rather than failing the whole query — an older
    /// core must still be able to read a newer core's rows, losing only the metric it cannot run.
    #[test]
    fn an_unknown_token_degrades_instead_of_failing() {
        assert_eq!(
            parse_collection_kind("from_the_future"),
            CollectionKind::Scalar
        );
    }

    #[test]
    fn metric_kinds_round_trip_too() {
        assert_eq!(parse_metric_kind("counter"), MetricKind::Counter);
        assert_eq!(parse_metric_kind("gauge"), MetricKind::Gauge);
    }

    // ── Database tests (ADR-114) ───────────────────────────────────────────────────────
    //
    // What a node collects. The reader above (`parse_collection_kind`) carries a 🚨 about a
    // wildcard that shipped a silent total failure, and the reason it survived is stated there:
    // *every test used the enum directly and never went through the database*. These do.

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_item_round_trips_with_the_kind_the_wildcard_used_to_swallow(pool: sqlx::PgPool) {
        let repo = CollectionRepo::new(pool.clone());
        let node = yagra_base::pgtest::node(&pool, "core-sw-01", 11, None).await;

        // Every kind, written as its stored token and read back through the parser. `optical` is
        // the one that matters: it was seeded, read back as `Scalar`, dispatched as an SNMP GET of
        // a table root, and produced nothing — no error, no log line, green suite.
        for (i, kind) in CollectionKind::ALL.iter().enumerate() {
            repo.create_item(
                "node",
                node,
                &format!("m{i}_{}", kind.as_str()),
                "1.3.6.1.2.1.1.3.0",
                kind.as_str(),
                "gauge",
                true,
            )
            .await
            .expect("create item");
        }

        let stored = repo.list_items("node", node).await.expect("list");
        assert_eq!(stored.len(), CollectionKind::ALL.len());
        for (item, kind) in stored.iter().zip(CollectionKind::ALL) {
            assert_eq!(
                item.item.kind, kind,
                "{} came back as {:?}",
                item.item.metric_name, item.item.kind
            );
        }

        // `ORDER BY metric_name`, which is what makes the zip above a statement about pairs rather
        // than about whatever order the rows happened to be inserted in.
        assert_eq!(
            stored
                .iter()
                .map(|i| i.item.metric_name.as_str())
                .collect::<Vec<_>>(),
            ["m0_scalar", "m1_table", "m2_optical", "m3_wlan"]
        );

        // The other three columns the row mapper reads, and the scope it reports itself at.
        let one = &stored[0];
        assert_eq!(one.item.oid, "1.3.6.1.2.1.1.3.0");
        assert_eq!(one.item.metric_kind, MetricKind::Gauge);
        assert_eq!(one.scope_level, ScopeLevel::Node);
        assert_eq!(one.scope_id, node);
        assert!(one.enabled);

        // A counter is not a gauge, and threshold creation branches on exactly this.
        repo.create_item(
            "node",
            node,
            "if_in_octets",
            "1.3.6.1.2.1.31.1.1.1.6",
            "table",
            "counter",
            false,
        )
        .await
        .expect("create item");
        let counters = repo.list_items("node", node).await.expect("list");
        let octets = counters
            .iter()
            .find(|i| i.item.metric_name == "if_in_octets")
            .expect("the counter");
        assert_eq!(octets.item.metric_kind, MetricKind::Counter);
        // …and a disabled item is still *listed* — the editor has to show what it can re-enable.
        // Only the scheduler's read filters on `enabled`, which the next test covers.
        assert!(!octets.enabled);

        // The list is keyed on both halves of the scope: another scope's items are not this
        // scope's, even when the id matches.
        assert!(repo
            .list_items("profile", node)
            .await
            .expect("list")
            .is_empty());
        assert!(repo
            .list_items("node", Uuid::new_v4())
            .await
            .expect("list")
            .is_empty());
    }
}
