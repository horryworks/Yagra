// SPDX-License-Identifier: AGPL-3.0-only
//! MIB repository (Phase B): a curated, searchable OID catalog.
//!
//! A reference table of `metric_name → (oid, kind)` so operators pick metrics by name in the
//! collection editor instead of typing raw OIDs. Seeded on boot from the built-in standard
//! catalog + the vendor (Cisco/Huawei) OID sets ([`yagra_common::builtin_catalog`] /
//! [`yagra_common::builtin_templates`]); operators can add their own. Not part of the polling
//! path — purely a lookup aid.

use serde::Serialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;
use yagra_common::{
    builtin_catalog, builtin_templates, CollectionItem, CollectionKind, MetricKind,
    TEMPLATE_STANDARD_SNMP,
};

/// One catalog entry returned by the API.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct MibEntry {
    pub id: Uuid,
    pub metric_name: String,
    pub oid: String,
    pub collection: String,
    pub metric_kind: String,
    pub vendor: Option<String>,
    pub description: Option<String>,
}

fn collection_str(k: CollectionKind) -> &'static str {
    // Shared with the seeder and the reader (`CollectionKind::from_token`) so the three cannot
    // drift — a token only two of them knew is what made ADR-062 silently collect nothing.
    k.as_str()
}

fn metric_kind_str(k: MetricKind) -> &'static str {
    match k {
        MetricKind::Gauge => "gauge",
        MetricKind::Counter => "counter",
    }
}

/// Every built-in catalog row, paired with the template name it is tagged with (`None` for the
/// vendor-less standard set).
///
/// Extracted rather than inlined in [`MibRepo::seed_builtin`] because it now has **two** readers:
/// the seeder, and the generator behind `the_committed_metric_catalog_is_current` that writes
/// `web/src/api/metricCatalog.json`. Two copies of "which metrics are built in" would drift the
/// moment someone adds a template, and the drift would be silent on the WebUI side — a metric with
/// no explanation degrades to its OID rather than failing (ADR-075 Inc.4 decision 17).
#[must_use]
pub fn builtin_mib_rows() -> Vec<(CollectionItem, Option<&'static str>)> {
    let mut rows: Vec<(CollectionItem, Option<&'static str>)> =
        builtin_catalog().into_iter().map(|i| (i, None)).collect();
    for tpl in builtin_templates() {
        if tpl.name == TEMPLATE_STANDARD_SNMP {
            continue; // already covered by builtin_catalog (vendor-less standard set)
        }
        for item in tpl.items {
            rows.push((item, Some(tpl.name)));
        }
    }
    rows
}

/// PostgreSQL-backed OID catalog.
pub struct MibRepo {
    pool: PgPool,
}

impl MibRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// List catalog entries, optionally filtered by a case-insensitive substring on the
    /// metric name / OID / vendor. Ordered by metric name, capped at `limit` rows.
    ///
    /// The bound is not optional. This query used to have none on either edge — the REST handler
    /// passed the term straight through — which was survivable while the only caller was a settings
    /// screen an operator opened by hand, and stopped being survivable when the catalog became
    /// reachable from an MCP tool (ADR-042 I3b). The caller clamps; this signature only refuses to
    /// let anyone forget.
    pub async fn list(&self, q: Option<&str>, limit: i64) -> anyhow::Result<Vec<MibEntry>> {
        let rows = sqlx::query(
            "SELECT id, metric_name, oid, collection, metric_kind, vendor, description \
             FROM mib_catalog \
             WHERE $1 IS NULL \
                OR metric_name ILIKE '%' || $1 || '%' \
                OR oid ILIKE '%' || $1 || '%' \
                OR vendor ILIKE '%' || $1 || '%' \
             ORDER BY metric_name \
             LIMIT $2",
        )
        .bind(q.map(yagra_common::node_search::like_escape))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(MibEntry {
                    id: row.try_get("id")?,
                    metric_name: row.try_get("metric_name")?,
                    oid: row.try_get("oid")?,
                    collection: row.try_get("collection")?,
                    metric_kind: row.try_get("metric_kind")?,
                    vendor: row.try_get("vendor")?,
                    description: row.try_get("description")?,
                })
            })
            .collect()
    }

    /// Create a catalog entry. Returns `Ok(None)` if the metric name is already taken.
    pub async fn create(
        &self,
        metric_name: &str,
        oid: &str,
        collection: &str,
        metric_kind: &str,
        vendor: Option<&str>,
        description: Option<&str>,
    ) -> anyhow::Result<Option<Uuid>> {
        let id = Uuid::new_v4();
        let row = sqlx::query(
            "INSERT INTO mib_catalog \
                (id, metric_name, oid, collection, metric_kind, vendor, description) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (metric_name) DO NOTHING RETURNING id",
        )
        .bind(id)
        .bind(metric_name)
        .bind(oid)
        .bind(collection)
        .bind(metric_kind)
        .bind(vendor)
        .bind(description)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|_| id))
    }

    /// Delete a catalog entry. Returns whether a row was removed.
    pub async fn delete(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM mib_catalog WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Seed the catalog from the built-in OIDs (idempotent: stable ids + `ON CONFLICT DO
    /// NOTHING`, so operator-added/edited rows are never clobbered). Standard interface/system
    /// metrics carry no vendor; vendor-template metrics are tagged with the template name.
    pub async fn seed_builtin(&self) -> anyhow::Result<()> {
        // Stable id per metric name so re-seeding doesn't duplicate.
        let stable_id =
            |metric: &str| Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("mib:{metric}").as_bytes());
        for (item, vendor) in builtin_mib_rows() {
            sqlx::query(
                "INSERT INTO mib_catalog \
                    (id, metric_name, oid, collection, metric_kind, vendor) \
                 VALUES ($1, $2, $3, $4, $5, $6) \
                 ON CONFLICT (metric_name) DO NOTHING",
            )
            .bind(stable_id(&item.metric_name))
            .bind(&item.metric_name)
            .bind(&item.oid)
            .bind(collection_str(item.kind))
            .bind(metric_kind_str(item.metric_kind))
            .bind(vendor)
            .execute(&self.pool)
            .await?;
        }
        tracing::info!("seeded built-in MIB catalog");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_common::item_publishes_per_interface;

    /// The built-in metric catalog as the WebUI consumes it: name, gauge-vs-counter, and whether
    /// the metric publishes one series per interface.
    ///
    /// Only the built-ins. An operator's own `mib_catalog` rows arrive over the API at runtime;
    /// what this file is for is the **coverage gate** — `web/src/lib/metricMeaning.ts` derives the
    /// set of metrics that owe an explanation from it, so adding a metric in Rust fails a WebUI
    /// test until someone writes the EN and JA sentences (ADR-075 Inc.4 decision 17).
    fn metric_catalog_json() -> String {
        // First row wins, exactly as `seed_builtin`'s `ON CONFLICT (metric_name) DO NOTHING`
        // decides it — so this file says what the deployment's catalog will say. BTreeMap for a
        // name-sorted file: a stable order is what makes the diff readable when one is added.
        let mut by_name: std::collections::BTreeMap<String, serde_json::Value> =
            std::collections::BTreeMap::new();
        for (item, vendor) in builtin_mib_rows() {
            by_name.entry(item.metric_name.clone()).or_insert_with(|| {
                // ⚠️ The one fact the API cannot supply. Whether a table's rows are
                // interfaces is an OID rule that lives in `yagra_common`, and guessing it
                // from the row keys is the mistake `api/metrics.rs::dimension_of_item`
                // documents (30 of 108 chassis readings once claimed to be per-port).
                let per_interface = item_publishes_per_interface(&item);
                // Where it comes from, in the vocabulary `/api/v1/metric-meanings` already
                // serves — always `collected` on this side of the loop.
                let source = crate::tsdb::metric_meaning::metric_source(&item.metric_name);
                serde_json::json!({
                    "metric_name": item.metric_name,
                    "metric_kind": metric_kind_str(item.metric_kind),
                    "per_interface": per_interface,
                    "source": source,
                    // The metric set it belongs to, by the template's display name — the same
                    // string `mib_catalog.vendor` carries at runtime, so the Overview's section
                    // heading and the picker's group heading are one string (ADR-046 Inc.8).
                    // The vendor-less standard set is filed under its own name rather than
                    // left blank: a blank is what an operator's own row looks like.
                    "family": vendor.unwrap_or(TEMPLATE_STANDARD_SNMP),
                })
            });
        }
        // Yagra's own checks (ADR-046 Inc.8). They have no `mib_catalog` row and never will —
        // they are emitted by a probe, not read off a device — so this generated file is the
        // only catalog the WebUI has for them. Appended here and NOT in `builtin_mib_rows()`,
        // which also feeds the seeder (a check has no OID to seed). The liveness sentinel is
        // skipped: it is a rule token, not a series, and its family is `None` for that reason.
        for (name, family) in crate::tsdb::metric_meaning::CHECK_FAMILIES {
            let Some(family) = family else { continue };
            // 🚨 A check metric is node-level — except the ones a Meraki collect publishes per port
            // or per radio (ADR-167 decision 8, ADR-168 decision 2). The alert engine already judges those
            // per interface (`per_interface_metric_names` adds the same list), so a `false` here
            // only ever disagreed with it in one direction: the threshold editor's port-rule picker
            // filters on this flag, so a rule could not be written for the very metrics that are
            // stored one series per port.
            let per_interface = yagra_common::meraki_interface_metrics().any(|m| m == name);
            let prior = by_name.insert(
                name.to_owned(),
                serde_json::json!({
                    "metric_name": name,
                    "metric_kind": "gauge",
                    "per_interface": per_interface,
                    "source": "check",
                    "family": family.as_str(),
                }),
            );
            assert!(prior.is_none(), "{name} is both a check and a catalog row");
        }
        let rows: Vec<serde_json::Value> = by_name.into_values().collect();
        let mut out = serde_json::to_string_pretty(&rows).expect("serialize metric catalog");
        out.push('\n');
        out
    }

    /// ADR-167 decision 8 and ADR-168 decision 2: the metrics a Meraki collect stores one series per port or
    /// per radio are marked per-interface in the generated catalogue, because the WebUI's port-rule
    /// picker filters on that flag — and the alert engine, which judges them, reads its own list.
    /// A disagreement is a rule an operator cannot write for a metric that has the rows for it.
    #[test]
    fn the_catalogue_marks_every_meraki_per_port_metric_as_per_interface() {
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&metric_catalog_json()).expect("the generated catalogue");
        let mut checked = 0;
        for name in yagra_common::meraki_interface_metrics() {
            let row = rows
                .iter()
                .find(|r| r["metric_name"] == name)
                .unwrap_or_else(|| panic!("{name} is not in the catalogue at all"));
            assert_eq!(row["per_interface"], true, "{name}");
            checked += 1;
        }
        assert!(checked >= 3, "the list shrank to {checked}");
        // And nothing else a check publishes became per-interface by accident.
        let stray: Vec<&str> = rows
            .iter()
            .filter(|r| r["source"] == "check" && r["per_interface"] == true)
            .filter_map(|r| r["metric_name"].as_str())
            .filter(|n| !yagra_common::meraki_interface_metrics().any(|m| m == *n))
            .collect();
        assert!(stray.is_empty(), "{stray:?}");
    }

    #[test]
    fn the_committed_metric_catalog_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../web/src/api/metricCatalog.json");
        let generated = metric_catalog_json();

        if std::env::var_os("UPDATE_METRIC_CATALOG").is_some() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).expect("create web/src/api");
            }
            std::fs::write(&path, &generated).expect("write metricCatalog.json");
            return;
        }

        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            committed, generated,
            "web/src/api/metricCatalog.json is stale. Regenerate it with:\n    \
             UPDATE_METRIC_CATALOG=1 cargo test -p yagra-core the_committed_metric_catalog_is_current\n\
             then write the EN and JA sentences for any new metric in web/src/locales/*/metrics.json."
        );
    }

    /// The generated file is only useful if it actually distinguishes the two things the WebUI
    /// branches on. A file where every row said `gauge` would pass the staleness check forever.
    #[test]
    fn the_generated_catalog_carries_both_kinds_and_both_dimensions() {
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&metric_catalog_json()).expect("valid json");
        assert!(
            rows.len() > 50,
            "the built-in catalog is much larger than this"
        );
        let has = |key: &str, val: serde_json::Value| rows.iter().any(|r| r[key] == val);
        assert!(has("metric_kind", "gauge".into()), "no gauge");
        assert!(has("metric_kind", "counter".into()), "no counter");
        assert!(has("per_interface", true.into()), "no per-interface metric");
        assert!(has("per_interface", false.into()), "no node-level metric");
        // The two the WebUI names directly, so a rename upstream is caught here rather than by a
        // silently empty picker.
        assert!(has("metric_name", "if_oper_status".into()));
        assert!(has("metric_name", "if_hc_in_octets".into()));
        // ADR-046 Inc.8: both sources, the standard set filed under its own name, a vendor set
        // filed under its template name, and every check but the liveness sentinel.
        assert!(has("source", "check".into()), "no check row");
        assert!(has("source", "collected".into()), "no collected row");
        assert!(
            has("family", TEMPLATE_STANDARD_SNMP.into()),
            "standard set not filed"
        );
        assert!(
            has("family", "Huawei VRP health".into()),
            "vendor set not filed by its name"
        );
        assert!(has("family", "icmp".into()), "the ICMP pair is not filed");
        let checks = rows.iter().filter(|r| r["source"] == "check").count();
        let filed = crate::tsdb::metric_meaning::CHECK_FAMILIES
            .iter()
            .filter(|(_, f)| f.is_some())
            .count();
        assert_eq!(checks, filed);
        assert!(
            !has("metric_name", crate::alerts::LIVENESS.into()),
            "the liveness sentinel is a rule token, not a series"
        );
        for r in &rows {
            assert!(
                r["family"].as_str().is_some_and(|f| !f.is_empty()),
                "{} has no family",
                r["metric_name"]
            );
        }
    }

    #[test]
    fn kind_tokens_match_db_values() {
        assert_eq!(collection_str(CollectionKind::Scalar), "scalar");
        assert_eq!(collection_str(CollectionKind::Table), "table");
        assert_eq!(metric_kind_str(MetricKind::Gauge), "gauge");
        assert_eq!(metric_kind_str(MetricKind::Counter), "counter");
    }

    #[test]
    fn builtin_catalog_is_seedable_and_vendor_templates_excluded_from_standard() {
        // The standard catalog has entries (seeded vendor-less), and the vendor templates
        // (Cisco/Huawei) are distinct named bundles that get vendor tags.
        assert!(!builtin_catalog().is_empty());
        let vendor_templates: Vec<_> = builtin_templates()
            .into_iter()
            .filter(|t| t.name != TEMPLATE_STANDARD_SNMP)
            .collect();
        assert!(vendor_templates.iter().any(|t| t.name.contains("Huawei")));
    }
}
