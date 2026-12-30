// SPDX-License-Identifier: AGPL-3.0-only
//! The `nodes` table: inventory rows, their placement in the folder tree, and the batch
//! writers that fill in what a poll learned.
//!
//! Two methods here are filed by what their SQL touches rather than by what they are called.
//! `suppression_opt_outs` and `set_suppression_opt_out` sat among the deployment settings for
//! their whole life and read a **per-node column**, so they belong beside the other node
//! reads — see [`super`] for the rule and why it is the SQL that decides.

use super::scope_predicate;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;

use sqlx::Row;
use uuid::Uuid;
use yagra_common::Node;

// Only the settings struct: `retention::Row` would collide with `sqlx::Row` above.

use super::*;

/// A node row plus its position among its siblings in the folder tree (ADR-133).
///
/// The two by-group reads already `ORDER BY sort_order` and then threw the value away, because
/// [`yagra_common::Node`] has no such field — so the caller asked a **second** query
/// ([`NodeRepo::node_sort_orders`]) for the order of the very rows it had just read. That second
/// read is one more PostgreSQL connection held concurrently on the hottest list in the product,
/// which is what `LIST_SEATS` is sized against.
///
/// 🚨 **A wrapper here rather than a field on `Node`.** `Node` is `yagra-common`, shared by the
/// poller, the bus and every crate that speaks about a device; `sort_order` is a fact about where
/// an operator dragged a row in one particular tree, and putting it there would ship it over the
/// wire to every poller for every job. The column stays inside the one file allowed to name the
/// `nodes` table.
#[derive(Debug, Clone)]
pub struct OrderedNode {
    pub node: Node,
    pub sort_order: f64,
}

/// A node row plus the operator's own free-text note (ADR-135 decision 2), and — since ADR-138 — the
/// OS version its device reports: the two `nodes` columns only the detail surfaces read.
///
/// ⚠️ The name predates the second column and was kept: migration 0108 cites
/// `get_node_with_notes` by name, and an applied migration cannot be edited to follow a rename.
///
/// 🚨 **A wrapper here rather than a field on `Node`, for the reason [`OrderedNode`] gives one
/// paragraph up — and the number is worse.** `Node` is materialized *fleet-wide* by the alert
/// engine's config snapshot, the scheduler's sweep and maintenance-window matching. A note is up
/// to 2,000 characters that **none of those three read**; on a
/// 50,000-node deployment that is up to 100 MB of prose carried through every cached snapshot so
/// that one page at a time can display it.
///
/// So the column stays inside the one file allowed to name the `nodes` table, it is **not** in
/// [`NodeRepo::NODE_COLUMNS`], and exactly two callers read it: the REST node detail and the MCP
/// `get_node_status` tool that mirrors it.
#[derive(Debug, Clone)]
pub struct NodeWithNotes {
    pub node: Node,
    /// `None` ⇒ no note. The API edge maps a whitespace-only string to `None`, so there is one
    /// spelling of "no note" and no reader needs a second case.
    pub notes: Option<String>,
    /// The OS / software version the device last reported over SNMP (ADR-138); `None` ⇒ never
    /// read. Written only by [`NodeRepo::update_os_version_batch`] and
    /// [`NodeRepo::update_os_version_without_patch_batch`] — observed state, which no API route
    /// writes and the configuration bundle does not carry.
    pub os_version: Option<String>,
    /// The serial number the device last reported from its ENTITY-MIB chassis rows (ADR-147), a
    /// stack's members joined with `, `; `None` ⇒ never read. Written only by
    /// [`NodeRepo::update_serial_number_batch`]. A Meraki node's serial is not here — the detail
    /// surfaces fall back to `meraki_devices.serial` when this is `None`.
    pub serial_number: Option<String>,
    /// Whether a person fixed this node's profile, so Nodes ▸ Reclassify never offers to change it
    /// (ADR-140). Read here because the edit dialog shows it and writes it back.
    pub profile_locked: bool,
    /// The name the device gives itself, accepted after two reads in a row (ADR-208); `None` ⇒ not
    /// read yet. The edit dialog offers it as the node's name (Inc.2).
    pub sys_name: Option<String>,
}

/// One row of the inventory read (ADR-249) — see [`NodeRepo::inventory_page`].
///
/// A wrapper rather than fields on `Node`, for [`NodeWithNotes`]'s reason: `Node` is materialized
/// fleet-wide by readers that need none of this.
#[derive(Debug, Clone)]
pub struct InventoryRow {
    pub node: Node,
    /// As [`NodeWithNotes::os_version`].
    pub os_version: Option<String>,
    /// As [`NodeWithNotes::sys_name`].
    pub sys_name: Option<String>,
    /// The serial the device reported (ADR-147); `None` ⇒ never read.
    pub serial_number: Option<String>,
    /// The serial of the node's Meraki binding, untrimmed; `None` ⇒ not a Meraki node.
    pub meraki_serial: Option<String>,
    /// The serial in the node's access-point entry; `None` ⇒ not an imported AP, or the controller
    /// reported none.
    pub ap_serial: Option<String>,
    /// The MAC in the node's access-point entry, lower-case and colon-separated; `None` ⇒ not an
    /// imported AP.
    pub ap_mac: Option<String>,
    /// The software version in the node's access-point entry; `None` ⇒ not an imported AP, or the
    /// controller reported none (ADR-249 Inc.2).
    pub ap_sw_version: Option<String>,
    /// The MAC the Meraki Dashboard lists for the node's device, as the inventory stored it;
    /// `None` ⇒ not a Meraki node, or the Dashboard gave none (ADR-249 Inc.2).
    pub meraki_mac: Option<String>,
    /// The product type of the node's Meraki binding; `None` ⇒ not a Meraki node (ADR-284).
    pub meraki_product_type: Option<String>,
    /// The serial the node's cloud service lists; `None` ⇒ not a cloud-managed node, or none given.
    pub cloud_serial: Option<String>,
    /// The MAC that service lists, as [`Self::cloud_serial`].
    pub cloud_mac: Option<String>,
    /// The stored category token of the node's profile; `None` ⇒ the node has no profile
    /// (ADR-284).
    pub profile_category: Option<String>,
}

/// One device node as Nodes ▸ Reclassify weighs it (ADR-140) — see [`NodeRepo::reclassify_inputs`].
#[derive(Debug, Clone)]
pub struct ReclassifyInput {
    pub id: Uuid,
    pub name: String,
    pub profile_id: Option<Uuid>,
    /// What the device last said it is; `None` ⇒ never read (see `migrations/0113`).
    pub sys_object_id: Option<String>,
    pub sys_descr: Option<String>,
    pub profile_locked: bool,
}

/// What Nodes ▸ Rediscover compares against and guards its write with (ADR-186) — see
/// [`NodeRepo::rediscover_current`].
#[derive(Debug, Clone)]
pub struct RediscoverCurrent {
    pub profile_id: Option<Uuid>,
    pub profile_locked: bool,
    pub vendor: Option<String>,
    pub model: Option<String>,
    /// For the name row (ADR-208 decision 6).
    pub name: String,
    /// What the device last said it is, to tell a replaced device apart (ADR-208 decision 5).
    pub sys_object_id: Option<String>,
}

/// One accepted rediscovery — see [`NodeRepo::apply_rediscovery`]. Each field that is `Some` is a
/// change `(from, to)`; `None` leaves the column alone.
#[derive(Debug, Clone, Default)]
pub struct RediscoverWrite {
    pub profile: Option<(Option<Uuid>, Uuid)>,
    pub vendor: Option<(Option<String>, String)>,
    pub model: Option<(Option<String>, String)>,
    /// The node's name (ADR-208 decision 6), guarded like the three above.
    pub name: Option<(Option<String>, String)>,
    /// What the device reported. `None` leaves the stored value.
    pub sys_object_id: Option<String>,
    pub sys_descr: Option<String>,
    /// The device's `sysName`: what the node's name follows from here on (ADR-208). `None` leaves
    /// the stored one; `Some` also forgets a name read once and not yet accepted.
    pub sys_name: Option<String>,
}

/// The most nodes that may share a value before the value stops counting as evidence (ADR-148
/// decision 3).
///
/// A judgement, not a measurement: a stack or a chassis cluster registered by every member's own
/// address stays under it, and a value carried by nine devices has stopped naming a device. It lives
/// here rather than in `duplicates.rs` because the statements that read a duplicate's candidates cap
/// their rows by it, and this layer may not reach up into the module that judges them (ADR-202).
pub const SHARED_VALUE_MAX: usize = 8;

/// What one identity read says about a node, for [`NodeRepo::fill_node_identity_batch`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityFill {
    pub node: Uuid,
    /// The maker, written only into a node that has none.
    pub vendor: Option<String>,
    /// The model to fill an empty `model` with: a rule's, else the device's, else the guess.
    pub model: Option<String>,
    /// The model the device itself reported (ADR-147 Inc.8), `None` when a classification rule
    /// names a model — the rule wins, so the device's report must not replace it.
    pub device_model: Option<String>,
    /// What `sysDescr` alone would make the model — a stored `model` equal to it is a guess, which
    /// a device report replaces (decision 32).
    pub guess: Option<String>,
}

/// One device node as Nodes ▸ Duplicates compares it (ADR-148) — see [`NodeRepo::duplicate_inputs`].
#[derive(Debug, Clone)]
pub struct DuplicateInput {
    pub id: Uuid,
    pub name: String,
    /// The monitored address.
    pub address: IpAddr,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub group_id: Option<Uuid>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    /// `None` ⇒ never read (see `migrations/0119`). A stack's members are joined with `, `.
    pub serial_number: Option<String>,
    /// What the device last said it is; `None` ⇒ never read (see `migrations/0113`).
    pub sys_object_id: Option<String>,
    /// How many nodes name this one as their dependency parent, in any folder.
    pub dependents: i64,
}

/// One accepted reclassification — see [`NodeRepo::apply_reclassification`].
#[derive(Debug, Clone)]
pub struct ReclassifyWrite {
    pub node: Uuid,
    /// The profile the caller saw the node on; the write is skipped if it is no longer there.
    pub from: Option<Uuid>,
    pub to: Uuid,
    /// The rule's vendor and model. `None` leaves the node's own.
    pub vendor: Option<String>,
    pub model: Option<String>,
}

/// What one "Edit node" save writes (ADR-135).
///
/// A struct rather than nine positional arguments: `clippy::too_many_arguments` is a design
/// signal, not a lint to silence (`coding-conventions.md`), and five of these are
/// `Option<Option<&str>>` — a shape no reader should have to count commas through.
///
/// 🚨 **Two different readings of `None` live here, and mixing them up is a data-loss bug.**
/// The first four fields are *replacements*: a `None` CLEARS the column, because the edit
/// dialog loads the current values and resends all of them. The last three are *three-state*:
/// the outer `None` means LEAVE ALONE. See [`NodeRepo::set_node_bindings`].
#[derive(Debug, Default)]
pub struct NodeBindingUpdate<'a> {
    // ── Replaced unconditionally (None clears) ──
    pub profile: Option<Uuid>,
    pub credential: Option<Uuid>,
    pub vendor: Option<&'a str>,
    pub model: Option<&'a str>,
    // ── Three-state (outer None leaves the column alone) ──
    /// Validated by the caller as a NATS-subject-safe token.
    pub pool: Option<Option<&'a str>>,
    /// Inner `None` is unreachable — `nodes.name` is `NOT NULL`, so the API edge answers 400
    /// for an empty name rather than passing a clear down here. Spelled the same as its two
    /// neighbours anyway, so the UPDATE applies one shape three times rather than
    /// three shapes.
    pub name: Option<Option<&'a str>>,
    pub notes: Option<Option<&'a str>>,
    /// The node's whole label set, **replaced**. `None` leaves the column alone; an empty slice
    /// clears it. Merging one label into many nodes is [`NodeRepo::merge_node_tags`], a different
    /// question.
    pub tags: Option<&'a [String]>,
    /// Labels the node refuses to inherit from its folder chain, **replaced** on the same terms
    /// (ADR-135 inc. 2). `None` leaves the column alone; an empty slice clears it.
    ///
    /// ⚠️ Only inherited labels can be excluded — a label the node carries itself is removed by
    /// dropping it from `tags`, not by adding it here. An entry naming a label nothing currently
    /// supplies is inert and kept deliberately: if an ancestor re-adds it later, the operator's
    /// "not here" still holds.
    pub tags_excluded: Option<&'a [String]>,
    /// Whether a person fixed the node's profile (ADR-140). `None` leaves the column alone — an older
    /// client that has never heard of the field must not unlock a node by saving a form.
    pub profile_locked: Option<bool>,
}

impl NodeRepo {
    /// Every node in the inventory (internal use; the API paginates via [`Self::list_nodes_page`]).
    pub async fn list_nodes(&self) -> anyhow::Result<Vec<Node>> {
        let rows = sqlx::query(&format!("SELECT {} FROM nodes", Self::NODE_COLUMNS))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(node_from_row).collect()
    }

    /// One node by id, if it exists (for endpoints that need its profile/bindings).
    pub async fn get_node(&self, id: Uuid) -> anyhow::Result<Option<Node>> {
        let row = sqlx::query(&format!(
            "SELECT {} FROM nodes WHERE id = $1",
            Self::NODE_COLUMNS
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(node_from_row).transpose()
    }

    /// When a node was added to the inventory, in Unix milliseconds — before that its availability
    /// graph has nothing to say (ADR-223). `None` if the node is gone.
    pub async fn created_at_ms(&self, id: Uuid) -> anyhow::Result<Option<i64>> {
        let row = sqlx::query(
            "SELECT (extract(epoch FROM created_at) * 1000)::bigint AS ms FROM nodes WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| r.try_get("ms").map_err(Into::into)).transpose()
    }

    /// MANY nodes by id, narrowed to the caller's scope (ADR-124 Inc.11/12).
    ///
    /// The batch reader behind a bulk action that has to *do* something per node rather than write
    /// one statement — a manual poll builds each node's own job set. Ids that name nothing, and
    /// ids outside `scope`, are simply absent from the result: the caller reports how many it
    /// found against how many were asked for, and the two reasons are not distinguished.
    ///
    /// ⚠️ **Not ordered by the caller's array.** PostgreSQL returns what it returns; a caller that
    /// needs the operator's order has to impose it, as `place_node_batch` does with `unnest … WITH
    /// ORDINALITY`. Nothing reading this cares, because dispatching N jobs has no order.
    ///
    /// The scope predicate is written out rather than reusing [`Self::SCOPE_PREDICATE`] for the
    /// reason [`Self::merge_node_tags`] gives: that constant binds `$1`, which is the id array.
    pub async fn nodes_by_ids(
        &self,
        ids: &[Uuid],
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<Node>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(&format!(
            "SELECT {} FROM nodes \
             WHERE id = ANY($1) AND {}",
            Self::NODE_COLUMNS,
            scope_predicate(2, "group_id"),
        ))
        .bind(ids)
        .bind(Self::scope_bind(scope))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(node_from_row).collect()
    }

    /// One node by id **plus its note** (ADR-135). For the two detail surfaces only.
    ///
    /// A second projection rather than a column on [`Self::NODE_COLUMNS`]: see [`NodeWithNotes`]
    /// for why the note must not ride along on every fleet-wide read. The column list is
    /// interpolated from the same constant, so the two cannot disagree about the node half.
    pub async fn get_node_with_notes(&self, id: Uuid) -> anyhow::Result<Option<NodeWithNotes>> {
        let row = sqlx::query(&format!(
            "SELECT {}, notes, os_version, serial_number, profile_locked, sys_name FROM nodes WHERE id = $1",
            Self::NODE_COLUMNS
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref()
            .map(|row| {
                Ok(NodeWithNotes {
                    node: node_from_row(row)?,
                    notes: row.try_get("notes")?,
                    os_version: row.try_get("os_version")?,
                    serial_number: row.try_get("serial_number")?,
                    profile_locked: row.try_get("profile_locked")?,
                    sys_name: row.try_get("sys_name")?,
                })
            })
            .transpose()
    }

    /// One keyset page of nodes ordered by id, starting after `after`, within `groups`.
    ///
    /// The scope predicate lives in the `WHERE`, the cursor in `id > $2` — they are independent, so
    /// paging is unaffected by scoping (a page may simply contain fewer than `limit` rows).
    pub async fn list_nodes_page(
        &self,
        groups: GroupFilter<'_>,
        after: Option<Uuid>,
        limit: i64,
    ) -> anyhow::Result<Vec<Node>> {
        // Upper bound 501 (not 500) so the API can fetch one extra row past a 500-item page to
        // detect "has more" without an extra round-trip; the user-facing limit is capped at 500.
        let limit = limit.clamp(1, 501);
        let rows = match after {
            Some(after) => {
                sqlx::query(&format!(
                    "SELECT {} FROM nodes WHERE {} AND id > $2 ORDER BY id LIMIT $3",
                    Self::NODE_COLUMNS,
                    Self::SCOPE_PREDICATE
                ))
                .bind(Self::scope_bind(groups))
                .bind(after)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(&format!(
                    "SELECT {} FROM nodes WHERE {} ORDER BY id LIMIT $2",
                    Self::NODE_COLUMNS,
                    Self::SCOPE_PREDICATE
                ))
                .bind(Self::scope_bind(groups))
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        rows.iter().map(node_from_row).collect()
    }

    /// One keyset page of the inventory read (ADR-249): every node in `groups` after `after`, by
    /// id, with the observed identity the detail page shows and the paged list does not carry.
    ///
    /// The serial number comes back in its three parts — the node's own, its Meraki binding's,
    /// and its access-point entry's — so the API can apply the detail page's rule
    /// (`api/nodes.rs::serial_number_of`) and the two reads cannot disagree about one node.
    /// ⚠️ Not [`Self::DEVICE_SERIAL_SQL`]: that joins both serials for duplicate detection, while
    /// the detail page takes the first one it has.
    ///
    /// The OS version and MAC come back the same way (ADR-249 Inc.2): the node's own version and
    /// its AP entry's `sw_version`, and the MAC of its AP entry and of its Meraki inventory row.
    ///
    /// Two `LATERAL` joins, each projecting only aliased columns: each side table holds at most
    /// one row per node (`wireless_aps.node_id` is `UNIQUE`, `meraki_devices.node_id` is the key
    /// and `meraki_inventory` is keyed by `(org_id, serial)`), and naming only aliases keeps the
    /// unqualified [`Self::NODE_COLUMNS`] unambiguous — `wireless_aps` has a `name` and a `model`
    /// too. A Meraki node whose device the Dashboard no longer lists keeps the MAC it last had:
    /// `missing_since` is not filtered, because a device's MAC does not change.
    pub async fn inventory_page(
        &self,
        groups: GroupFilter<'_>,
        after: Option<Uuid>,
        limit: i64,
    ) -> anyhow::Result<Vec<InventoryRow>> {
        // 501 for the same reason as `list_nodes_page`: one row past a 500-row page says "more".
        let limit = limit.clamp(1, 501);
        let rows = sqlx::query(&format!(
            "SELECT {cols}, n.os_version, n.sys_name, n.serial_number, \
                    mk.meraki_serial, mk.meraki_mac, mk.meraki_product_type, \
                    cl.cloud_serial, cl.cloud_mac, \
                    ap.ap_serial, ap.ap_mac, ap.ap_sw_version, pc.profile_category \
             FROM nodes n \
             LEFT JOIN LATERAL ( \
                 SELECT p.category AS profile_category FROM profiles p WHERE p.id = n.profile_id \
             ) pc ON true \
             LEFT JOIN LATERAL ( \
                 SELECT a.serial AS ap_serial, a.mac AS ap_mac, a.sw_version AS ap_sw_version \
                 FROM wireless_aps a WHERE a.node_id = n.id \
             ) ap ON true \
             LEFT JOIN LATERAL ( \
                 SELECT d.serial AS meraki_serial, i.mac AS meraki_mac, \
                        d.product_type AS meraki_product_type \
                 FROM meraki_devices d \
                 LEFT JOIN meraki_inventory i ON i.org_id = d.org_id AND i.serial = d.serial \
                 WHERE d.node_id = n.id \
             ) mk ON true \
             LEFT JOIN LATERAL ( \
                 SELECT ci.serial AS cloud_serial, ci.mac AS cloud_mac \
                 FROM cloud_devices cd JOIN cloud_inventory ci \
                   ON ci.org_id = cd.org_id AND ci.device_id = cd.device_id \
                 WHERE cd.node_id = n.id \
             ) cl ON true \
             WHERE {scope} AND ($2::uuid IS NULL OR n.id > $2) \
             ORDER BY n.id LIMIT $3",
            cols = Self::NODE_COLUMNS,
            scope = Self::SCOPE_PREDICATE,
        ))
        .bind(Self::scope_bind(groups))
        .bind(after)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(InventoryRow {
                    node: node_from_row(row)?,
                    os_version: row.try_get("os_version")?,
                    sys_name: row.try_get("sys_name")?,
                    serial_number: row.try_get("serial_number")?,
                    meraki_serial: row.try_get("meraki_serial")?,
                    ap_serial: row.try_get("ap_serial")?,
                    ap_mac: row.try_get("ap_mac")?,
                    ap_sw_version: row.try_get("ap_sw_version")?,
                    meraki_mac: row.try_get("meraki_mac")?,
                    meraki_product_type: row.try_get("meraki_product_type")?,
                    cloud_serial: row.try_get("cloud_serial")?,
                    cloud_mac: row.try_get("cloud_mac")?,
                    profile_category: row.try_get("profile_category")?,
                })
            })
            .collect()
    }

    /// Create a node; returns its new id. Optional profile, bound credential, parent, and
    /// descriptive vendor/model metadata.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_node(
        &self,
        name: &str,
        address: IpAddr,
        pool: Option<&str>,
        profile: Option<Uuid>,
        credential: Option<Uuid>,
        parent: Option<Uuid>,
        vendor: Option<&str>,
        model: Option<&str>,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        // Append to the end of the top-level scope rather than leaving the column at its DEFAULT 0
        // (ADR-162). A node created here has no folder, so the scope is the same one the top-level
        // folders live in — and after migration 0122 that scope is one integer sequence. A 0 would
        // put every newly created node above every folder in it.
        let order = crate::groups::append_base_sql("NULL", "");
        sqlx::query(&format!(
            "INSERT INTO nodes \
             (id, name, address, pool, profile_id, credential_id, parent_id, vendor, model, \
              sort_order) \
             VALUES ($1, $2, $3::inet, $4, $5, $6, $7, $8, $9, {order} + 1)"
        ))
        .bind(id)
        .bind(name)
        .bind(address.to_string())
        .bind(pool)
        .bind(profile)
        .bind(credential)
        .bind(parent)
        .bind(vendor)
        .bind(model)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Every serial number a `nodes n` row's device is known by, as one text value: the serial the
    /// device reported (`nodes.serial_number`, a stack's members joined with `, `) and the one its
    /// Meraki Dashboard or its cloud service lists, joined the same way, or `NULL` when there is neither (ADR-139 Inc.5). The reader
    /// splits it as `duplicates::serial_parts` does, the rule Nodes ▸ Duplicates keeps.
    pub const DEVICE_SERIAL_SQL: &'static str = "NULLIF(concat_ws(', ', n.serial_number, \
         (SELECT m.serial FROM meraki_devices m WHERE m.node_id = n.id), \
         (SELECT ci.serial FROM cloud_devices cd JOIN cloud_inventory ci \
          ON ci.org_id = cd.org_id AND ci.device_id = cd.device_id WHERE cd.node_id = n.id)), '')";

    /// "This `nodes n` row is a **device**": no URL monitor and no DNS monitor is bound to it
    /// (ADR-139 decision 1). Interpolated after an `AND`; the row must be aliased `n`.
    ///
    /// 🚨 **Why an address match alone is wrong.** A URL monitor stores the address its host
    /// resolved to, and a DNS monitor the resolver it asks (`api/checks.rs::display_address`). A
    /// router whose web page is URL-checked therefore "stands at" its own address twice, and a rule
    /// matching on the address alone would refuse to import the router itself — with no way round
    /// it. A Meraki device is a device and does count.
    ///
    /// One copy, read by [`Self::device_nodes_at`], [`Self::import_nodes`],
    /// `DiscoveredRepo::reconcile_promotions` and the three same-device readers
    /// ([`Self::device_nodes_carrying`], [`Self::device_nodes_named`],
    /// [`Self::device_nodes_with_serials`]), so the Discovery screen's two tables cannot disagree
    /// about the same address.
    pub const DEVICE_NODE_PREDICATE: &'static str =
        "NOT EXISTS (SELECT 1 FROM url_checks uc WHERE uc.node_id = n.id) \
         AND NOT EXISTS (SELECT 1 FROM dns_checks dc WHERE dc.node_id = n.id)";

    /// The advisory lock [`Self::import_nodes`] serialises on.
    ///
    /// 🚨 **Never `leader`'s key.** The leader holds that one as a *session* lock for its
    /// whole life, so an import taking it on the leader core would wait forever. Transaction-scoped
    /// (`pg_advisory_xact_lock`), so a failed import cannot leave it held.
    const IMPORT_LOCK_KEY: i64 = 0x5941_4752_494d_5054;

    /// The device nodes standing at any of `addresses`, each marked with whether `groups` can see it
    /// (ADR-139 decision 2/3). Several rows for one address mean duplicates an earlier release created.
    ///
    /// The scope is **projected, not filtered**: a node outside the caller's folders is still
    /// returned, because the import refuses its address either way. Withholding its name and id is
    /// the API layer's decision, taken on `visible`.
    pub async fn device_nodes_at(
        &self,
        addresses: &[IpAddr],
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<AddressMatch>> {
        if addresses.is_empty() {
            return Ok(Vec::new());
        }
        let text: Vec<String> = addresses.iter().map(ToString::to_string).collect();
        // 🚨 `COALESCE`, because the predicate is a *projection* here and not a filter. For a scoped
        // caller and a node at the tree root it evaluates `false OR (NULL = ANY(...))`, which is
        // NULL — harmless in a `WHERE`, where NULL drops the row, and fatal in a column read as
        // `bool`: the whole read failed, so a scoped operator's scan answered 500 whenever it had
        // found a device the tree root already held. Invisible is the answer NULL means here.
        let sql = format!(
            "SELECT host(n.address) AS address, n.id, n.name, COALESCE({scope}, false) AS visible \
             FROM nodes n \
             WHERE n.address = ANY($2::text[]::inet[]) AND {device} \
             ORDER BY n.name, n.id",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let rows = sqlx::query(&sql)
            .bind(Self::scope_bind(groups))
            .bind(&text)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                let address: String = row.try_get("address")?;
                Ok(AddressMatch {
                    address: address.parse().map_err(|e| {
                        anyhow::anyhow!("node has unparseable address {address:?}: {e}")
                    })?,
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    visible: row.try_get("visible")?,
                })
            })
            .collect()
    }

    /// Bulk-import nodes **atomically**, skipping every address a device node already stands at
    /// (ADR-139). All rows insert in a single transaction, so a failure partway rolls back the whole
    /// batch instead of leaving a partial import. Caller pre-validates.
    ///
    /// **Skipped, not refused.** An address that is already a device node — or that an earlier row
    /// of this same batch has just made one — is reported in [`ImportOutcome::skipped`] and the rest
    /// of the batch still lands. Refusing the whole request because somebody added one device a few
    /// seconds earlier would throw away the other forty-nine.
    ///
    /// The existing-address read and the inserts sit under [`Self::IMPORT_LOCK_KEY`], so two
    /// concurrent imports of one address leave one row. ⚠️ **Only imports are serialised**: a
    /// hand-added node, a URL/DNS monitor, a Meraki sync or a configuration bundle can still race
    /// one, briefly (ADR-139 decision 8). `nodes.address` carries no `UNIQUE`, deliberately — a
    /// deployment that already holds duplicates would fail that migration and not start.
    pub async fn import_nodes(&self, nodes: &[NewNode<'_>]) -> anyhow::Result<ImportOutcome> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(Self::IMPORT_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        // One read for the whole batch, inside the lock: a per-row `NOT EXISTS` would be up to 1024
        // statements, and reading before the lock would let two imports both see an address free.
        let wanted: Vec<String> = nodes.iter().map(|n| n.address.to_string()).collect();
        let taken_sql = format!(
            "SELECT DISTINCT host(n.address) AS address FROM nodes n \
             WHERE n.address = ANY($1::text[]::inet[]) AND {}",
            Self::DEVICE_NODE_PREDICATE
        );
        let mut taken: HashSet<IpAddr> = HashSet::new();
        for row in sqlx::query(&taken_sql)
            .bind(&wanted)
            .fetch_all(&mut *tx)
            .await?
        {
            let address: String = row.try_get("address")?;
            if let Ok(addr) = address.parse::<IpAddr>() {
                taken.insert(addr);
            }
        }
        // The scope is the row's own destination folder (`$1`), so this fragment is the same for
        // every destination of the batch; built once.
        let base_sql = format!(
            "SELECT {}::double precision AS base",
            crate::groups::append_base_sql("$1", "")
        );
        // The next `sort_order` per destination, read once per folder rather than once per row:
        // the base is a `MAX` over the whole folder through `IS NOT DISTINCT FROM`, which no index
        // serves, so asking it per row made a sweep-sized import quadratic in its own length.
        let mut next_order: HashMap<Option<Uuid>, f64> = HashMap::new();
        let mut outcome = ImportOutcome::default();
        for (i, n) in nodes.iter().enumerate() {
            // `insert` returning false is the second row of this batch at an address the first one
            // has just taken — the same fact as an address that was taken before the call.
            if !taken.insert(n.address) {
                outcome.skipped.push(i);
                continue;
            }
            // `sort_order` is computed the same way `set_node_group` does, rather than left at
            // the column default: every imported node would otherwise share one value and sort
            // ahead of whatever the operator had already placed in that folder. The base is read
            // inside the transaction, under the import lock, and each row of the batch takes the
            // next value after it, so a batch lands in order.
            //
            // 🚨 **Over the whole scope, folders included** (ADR-162): the destination folder's
            // sub-folders share this sequence, so a max taken over `nodes` alone lands the import
            // on top of them.
            let order = match next_order.get_mut(&n.group) {
                Some(last) => {
                    *last += 1.0;
                    *last
                }
                None => {
                    let base: f64 = sqlx::query_scalar(&base_sql)
                        .bind(n.group)
                        .fetch_one(&mut *tx)
                        .await?;
                    next_order.insert(n.group, base + 1.0);
                    base + 1.0
                }
            };
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO nodes \
                   (id, name, address, profile_id, credential_id, vendor, model, group_id, sort_order, \
                    sys_descr) \
                 VALUES ($1, $2, $3::inet, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(id)
            .bind(n.name)
            .bind(n.address.to_string())
            .bind(n.profile)
            .bind(n.credential)
            .bind(n.vendor)
            .bind(n.model)
            .bind(n.group)
            .bind(order)
            .bind(n.sys_descr.as_deref())
            .execute(&mut *tx)
            .await?;
            outcome.created += 1;
            outcome.created_ids.push(id);
        }
        tx.commit().await?;
        Ok(outcome)
    }

    /// Apply one "Edit node" save. Returns whether the node exists.
    ///
    /// **Why the last three are gated and the first four are not**, since the asymmetry looks
    /// arbitrary and is not:
    ///
    /// `profile`/`credential`/`vendor`/`model` have been full replacements since they shipped, and
    /// a caller that omits one blanks it. That is survivable for `vendor`/`model` because
    /// [`Self::fill_node_identity_batch`] refills them from the next poll's `sysDescr`.
    ///
    /// 🚨 **Nothing refills a name or a note.** A caller that omits `notes` — an older WebUI bundle
    /// still open in a tab during a rolling upgrade, an API client written against N-1 — would
    /// silently destroy operator-authored text with no way back. So those two join `pool` in the
    /// three-state reading the `NodeBindings` DTO documents: **absent means leave alone**, and the
    /// only way to clear one is to say so with an empty string.
    pub async fn set_node_bindings(
        &self,
        id: Uuid,
        u: NodeBindingUpdate<'_>,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE nodes SET profile_id = $2, credential_id = $3, vendor = $4, model = $5, \
             pool  = CASE WHEN $6::boolean  THEN $7::text  ELSE pool  END, \
             name  = CASE WHEN $8::boolean  THEN $9::text  ELSE name  END, \
             notes = CASE WHEN $10::boolean THEN $11::text ELSE notes END, \
             tags  = CASE WHEN $12::boolean THEN $13::text[] ELSE tags END, \
             tags_excluded = CASE WHEN $14::boolean THEN $15::text[] ELSE tags_excluded END, \
             profile_locked = CASE WHEN $16::boolean THEN $17::boolean ELSE profile_locked END, \
             updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(u.profile)
        .bind(u.credential)
        .bind(u.vendor)
        .bind(u.model)
        // Each pair is (touch this column at all?, the new value — NULL when clearing).
        .bind(u.pool.is_some())
        .bind(u.pool.flatten())
        .bind(u.name.is_some())
        .bind(u.name.flatten())
        .bind(u.notes.is_some())
        .bind(u.notes.flatten())
        .bind(u.tags.is_some())
        .bind(u.tags.unwrap_or(&[]))
        .bind(u.tags_excluded.is_some())
        .bind(u.tags_excluded.unwrap_or(&[]))
        .bind(u.profile_locked.is_some())
        .bind(u.profile_locked.unwrap_or(false))
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Set (or clear with `None`) only this node's note (ADR-239). Returns whether the node exists.
    ///
    /// 🚨 **Not [`Self::set_node_bindings`] with everything else absent.** That statement
    /// *replaces* `profile_id`/`credential_id`/`vendor`/`model`, so a body carrying only a note
    /// would unbind the node's profile and credential. The note is written where it is shown, on
    /// its own, so it gets a statement that cannot touch anything else.
    pub async fn set_node_notes(&self, id: Uuid, notes: Option<&str>) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE nodes SET notes = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(notes)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Add and/or remove tags across MANY nodes at once, **merging** rather than replacing
    /// (ADR-135 decision 7). Returns `(requested, applied)`.
    ///
    /// 🚨 **Merge, not replace, and the difference is the whole reason this is its own method.**
    /// The caller selected nodes in the tree and knows one label it wants on all of them; it does
    /// **not** know what else each of them carries. Only the labels named are added or taken away.
    ///
    /// 🚨 **The three things `jsonb` gave for free and `text[]` does not** (ADR-135 inc. 2):
    ///
    /// * `COALESCE(array_agg(…), '{}')` — `array_agg` over zero rows returns **NULL**, so removing
    ///   a node's last label would otherwise write NULL into a `NOT NULL` column. It fails loudly
    ///   *because* the column is `NOT NULL`; on a nullable one it would silently make every
    ///   reader's `try_get::<Vec<String>>` fail instead.
    /// * `DISTINCT … ORDER BY` — `array ||` concatenates, where `jsonb ||` merged by key. Without
    ///   it, adding a label a node already carries stores it twice, and every badge, every
    ///   `contains` and every RCA fingerprint then sees the duplicate.
    /// * `t <> ALL($3)` — correct on an empty array (removes nothing) and cannot see a NULL,
    ///   because the bind is a `Vec<String>`.
    ///
    /// ⚠️ **Do not add `AND tags IS DISTINCT FROM (the new value)` to skip no-ops.**
    /// `rows_affected()` *is* the `applied` count the API reports, so suppressing a no-op would
    /// make `applied < requested` for a node that already carried the label — which reads to the
    /// operator as a partial failure.
    ///
    /// ⚠️ **This path cannot enforce the per-node label cap** and does not try: it does not know
    /// what each node already carries, and enforcing it in SQL would silently skip some rows,
    /// which would give `applied` two meanings. The edit dialog can always save a node back under
    /// the cap, so an over-cap node is never stuck.
    ///
    /// `scope` narrows which nodes may be written: a caller restricted to some folders cannot
    /// label a node they cannot see. The predicate is written out rather than reusing
    /// [`NodeRepo::SCOPE_PREDICATE`], which is bound to `$1` while this statement needs `$1` for
    /// the id array — the same shape, and the same fail-closed reading of an empty slice, as
    /// [`Self::set_node_group_batch`].
    ///
    /// `applied` lower than `requested` is normal and not an error: an id can name a node that has
    /// since been deleted, or one outside the caller's scope. The two are not distinguished, for
    /// the reason the bulk move states — telling them apart would confirm that a node the caller
    /// may not see exists.
    pub async fn merge_node_tags(
        &self,
        ids: &[Uuid],
        add: &[String],
        remove: &[String],
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<(usize, u64)> {
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<Uuid> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        if ids.is_empty() {
            return Ok((0, 0));
        }
        let res = sqlx::query(&format!(
            "UPDATE nodes SET tags = ( \
                   SELECT COALESCE(array_agg(DISTINCT t ORDER BY t), '{{}}') \
                     FROM unnest(tags || $2::text[]) AS t \
                    WHERE t <> ALL ($3::text[])), \
                 updated_at = now() \
             WHERE id = ANY($1) AND {}",
            scope_predicate(4, "group_id"),
        ))
        .bind(&ids)
        .bind(add)
        .bind(remove)
        .bind(Self::scope_bind(scope))
        .execute(&self.pool)
        .await?;
        Ok((ids.len(), res.rows_affected()))
    }

    /// Move a node into a group (or `None` to ungroup it), appending it to the **end** of the
    /// destination scope so it lands predictably at the bottom. Returns whether the node exists.
    /// Used by the "Move to…" picker and a drop directly onto a group; drag-reorder between
    /// siblings goes through [`Self::place_node_batch`] instead (the WebUI sends every move
    /// through the bulk path since ADR-124 Inc.4; [`Self::place_node`] is what the single-node
    /// `PUT /nodes/{id}/placement` still serves for an external client).
    ///
    /// ⚠️ **"The end" counts the destination's sub-folders too** (ADR-162) — they share this
    /// sequence — and excludes the node being moved, which may already be in the destination.
    pub async fn set_node_group(&self, id: Uuid, group: Option<Uuid>) -> anyhow::Result<bool> {
        let order = crate::groups::append_base_sql("$2", " AND id <> $1");
        let res = sqlx::query(&format!(
            "UPDATE nodes SET group_id = $2, updated_at = now(), \
             sort_order = {order} + 1 \
             WHERE id = $1"
        ))
        .bind(id)
        .bind(group)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Move MANY nodes into one group (or `None` to ungroup them) in a single statement, appending
    /// them to the end of the destination scope **in the order given**. Returns
    /// `(requested, moved)` — the de-duplicated id count, and how many rows actually moved.
    ///
    /// ⚠️ **The `sort_order` base excludes the nodes being moved**, exactly as the single-node
    /// [`Self::set_node_group`] excludes the one node it moves (`id <> $1`). Without that, a node
    /// already sitting in the destination raises the base with its own value and the batch lands
    /// after itself — which reads as "the order jumped" and is invisible in any unit test that
    /// starts from an empty destination.
    ///
    /// ⚠️ **Ids are de-duplicated keeping the first occurrence.** A repeated id becomes two rows
    /// out of `WITH ORDINALITY` and gives that node a non-deterministic order. The order is
    /// preserved rather than sorted: what arrives is the operator's tree order.
    ///
    /// `moved < requested` is normal and not an error — an id can be stale (the node was deleted
    /// between the page load and the click). The caller reports **both** numbers rather than
    /// claiming a count it did not achieve (ADR-124 decision 7).
    ///
    /// `scope` narrows which nodes may move: a caller restricted to some folders cannot pull a
    /// node out of one they cannot see. ⚠️ **The predicate is written out rather than reusing
    /// [`Self::SCOPE_PREDICATE`]**, which is bound to `$1` and this statement needs `$1` for the
    /// id array. Same shape, same fail-closed reading of an empty slice (match nothing).
    /// A node refused by the scope is indistinguishable from a deleted one in the count — both
    /// simply do not move — which the endpoint's doc says out loud.
    pub async fn set_node_group_batch(
        &self,
        ids: &[Uuid],
        group: Option<Uuid>,
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<(usize, u64)> {
        Self::set_node_group_batch_on(&self.pool, ids, group, scope).await
    }

    /// Several of [`Self::set_node_group_batch`], each into its own folder, **in one
    /// transaction** — the IP-range move, whose nodes go to as many folders as their addresses
    /// match (ADR-172 decision 2). Returns `(requested, moved)` per entry, in the order given.
    ///
    /// 🚨 Why one transaction: the browser used to send one request per destination, so a tab
    /// closed mid-way left some folders moved and the rest not, and no summary was ever shown.
    /// Now either every destination is written or none is. The entries are applied in order, so a
    /// node named twice ends where the later entry puts it — the endpoint refuses that rather than
    /// relying on it.
    pub async fn set_node_group_batches(
        &self,
        moves: &[(Uuid, Vec<Uuid>)],
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<(usize, u64)>> {
        let mut tx = self.pool.begin().await?;
        let mut out = Vec::with_capacity(moves.len());
        for (group, ids) in moves {
            out.push(Self::set_node_group_batch_on(&mut *tx, ids, Some(*group), scope).await?);
        }
        tx.commit().await?;
        Ok(out)
    }

    async fn set_node_group_batch_on<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        ids: &[Uuid],
        group: Option<Uuid>,
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<(usize, u64)> {
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<Uuid> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        if ids.is_empty() {
            return Ok((0, 0));
        }
        // The base the batch counts up from: the destination's highest position, folders included
        // (ADR-162), minus the rows being moved — a node already sitting there would otherwise
        // raise the base with its own value and the batch would land after itself.
        let base = crate::groups::append_base_sql("$2", " AND NOT (id = ANY($1))");
        let res = sqlx::query(&format!(
            "UPDATE nodes SET group_id = $2, updated_at = now(), \
             sort_order = {base} + t.ord::double precision \
             FROM unnest($1::uuid[]) WITH ORDINALITY AS t(id, ord) \
             WHERE nodes.id = t.id \
               AND {}",
            scope_predicate(3, "nodes.group_id")
        ))
        .bind(&ids)
        .bind(group)
        .bind(Self::scope_bind(scope))
        .execute(executor)
        .await?;
        Ok((ids.len(), res.rows_affected()))
    }

    /// Move MANY nodes into one group **and place them at a position inside it**, next to a
    /// sibling (`before`/`after`, at most one), in the order given. Returns `(requested, moved)`
    /// the same way [`Self::set_node_group_batch`] does, and with the same meaning for a shortfall.
    ///
    /// 🚨 **This is what a multi-node drag had no way to express** (ADR-124 Inc.4 decision C → Inc.8).
    /// `PUT /nodes/{id}/placement` takes one node, and calling it N times is a write that can fail
    /// halfway with no way to read how far it got. This is one statement: either the batch lands or
    /// nothing does.
    ///
    /// ⚠️ **The whole decision lives here, not in the caller.** De-duplication has to happen before
    /// the orders are computed — a handler that computed N orders from an un-deduplicated list
    /// would hand this function two arrays of different lengths, and `unnest` would silently pair
    /// them off against the shorter one.
    ///
    /// ⚠️ **The anchor is looked up among the destination's *other* nodes.** The moving ids are
    /// removed from the sibling list first, so a batch cannot anchor against itself; and if the
    /// anchor is not there at all — deleted since the page loaded, or one of the nodes being moved
    /// — [`crate::groups::placement_orders`] appends, exactly as the single-node writer does
    /// rather than answering 404 for a stale anchor.
    ///
    /// `scope` narrows which nodes may move, written out rather than reusing
    /// [`Self::SCOPE_PREDICATE`] for the reason [`Self::set_node_group_batch`] gives — that
    /// constant binds `$1`, and this statement needs `$1` for the id array.
    pub async fn place_node_batch(
        &self,
        ids: &[Uuid],
        group: Option<Uuid>,
        before: Option<Uuid>,
        after: Option<Uuid>,
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<(usize, u64)> {
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<Uuid> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        if ids.is_empty() {
            return Ok((0, 0));
        }
        // The destination's current rows, minus whatever is moving, so the gap is measured against
        // the rows that will still be there afterwards.
        //
        // 🚨 **Sub-folders are among them** (ADR-162). Measuring the gap over the nodes alone puts
        // the batch between two rows that are not adjacent, so it lands somewhere else — or, when
        // the two nodes have a folder between them and equal-looking neighbours, nowhere at all.
        let siblings: Vec<(Uuid, f64)> = crate::groups::ordered_tree_siblings(&self.pool, group)
            .await?
            .into_iter()
            .filter(|(sid, _)| !seen.contains(sid))
            .collect();
        let orders = crate::groups::placement_orders(&siblings, before, after, ids.len());
        let res = sqlx::query(&format!(
            "UPDATE nodes SET group_id = $3, sort_order = t.ord, updated_at = now() \
             FROM unnest($1::uuid[], $2::float8[]) AS t(id, ord) \
             WHERE nodes.id = t.id \
               AND {}",
            scope_predicate(4, "nodes.group_id"),
        ))
        .bind(&ids)
        .bind(&orders)
        .bind(group)
        .bind(Self::scope_bind(scope))
        .execute(&self.pool)
        .await?;
        Ok((ids.len(), res.rows_affected()))
    }

    /// Set (or clear with `None`) a node's own poll-pool (ADR-009/020). `None` ⇒ NULL, so the node
    /// falls back to its folder's pool, else the default pool. Returns whether the node exists.
    ///
    /// Single-purpose on purpose: [`Self::set_node_bindings`] overwrites profile/credential/
    /// vendor/model unconditionally (only its `pool` is three-state-gated), so a caller that wants
    /// to move *just* the pool — the inventory tree's context menu — must not go through it.
    pub async fn set_node_pool(&self, id: Uuid, pool: Option<&str>) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE nodes SET pool = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(pool)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Set (or clear with `None`) the own poll-pool of MANY nodes in one statement (ADR-124
    /// Inc.10). Returns `(requested, applied)` — the de-duplicated id count, and how many rows
    /// were written.
    ///
    /// Moving a site between pollers is a fleet-shaped edit that rarely follows folder boundaries,
    /// so the folder-wide `GroupRepo::set_pool` cannot express it and the single-node writer meant
    /// one request per node.
    ///
    /// ⚠️ `applied < requested` is normal and not an error: an id can name a node deleted since
    /// the page loaded, or one outside the caller's scope. The two are not distinguished — saying
    /// which would confirm that a node the caller may not see exists.
    ///
    /// The scope predicate is written out rather than reusing [`Self::SCOPE_PREDICATE`] for the
    /// reason [`Self::merge_node_tags`] gives: that constant binds `$1`, which is the id array here.
    pub async fn set_node_pool_batch(
        &self,
        ids: &[Uuid],
        pool: Option<&str>,
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<(usize, u64)> {
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<Uuid> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        if ids.is_empty() {
            return Ok((0, 0));
        }
        let res = sqlx::query(&format!(
            "UPDATE nodes SET pool = $2, updated_at = now() \
             WHERE id = ANY($1) AND {}",
            scope_predicate(3, "group_id"),
        ))
        .bind(&ids)
        .bind(pool)
        .bind(Self::scope_bind(scope))
        .execute(&self.pool)
        .await?;
        Ok((ids.len(), res.rows_affected()))
    }

    /// The name and accepted `sysName` of each of these nodes the caller may see, device nodes only
    /// (ADR-208 Inc.2) — what the "name from device" dialog previews. Ids that name no such node are
    /// simply absent; the caller tells "no device name" and "already the same" apart itself.
    pub async fn name_from_device_inputs(
        &self,
        ids: &[Uuid],
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<NameFromDevice>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(&format!(
            "SELECT n.id, n.name, n.sys_name FROM nodes n \
             WHERE n.id = ANY($2) AND {scope} AND {device} ORDER BY n.name, n.id",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        ))
        .bind(Self::scope_bind(scope))
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(node, name, sys_name)| NameFromDevice {
                node,
                name,
                sys_name,
            })
            .collect())
    }

    /// Rename each node to its device's `sysName` — **only while it still holds the name and the
    /// `sysName` the dialog showed** (ADR-208 Inc.2, the guard Rediscover's Apply uses). A name equal
    /// to `sys_name` is what makes it follow the device from then on. Returns `(requested, applied)`:
    /// distinct ids asked for, and rows written; a node renamed, re-read or moved out of the caller's
    /// folders since the preview is simply not among the written.
    pub async fn rename_to_sys_name(
        &self,
        changes: &[(Uuid, String, String)],
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<(usize, u64)> {
        let mut seen = std::collections::HashSet::new();
        let changes: Vec<&(Uuid, String, String)> =
            changes.iter().filter(|c| seen.insert(c.0)).collect();
        if changes.is_empty() {
            return Ok((0, 0));
        }
        let ids: Vec<Uuid> = changes.iter().map(|c| c.0).collect();
        let froms: Vec<String> = changes.iter().map(|c| c.1.clone()).collect();
        let tos: Vec<String> = changes.iter().map(|c| c.2.clone()).collect();
        let res = sqlx::query(&format!(
            "UPDATE nodes n SET name = t.to_name, updated_at = now() \
             FROM unnest($2::uuid[], $3::text[], $4::text[]) AS t(id, from_name, to_name) \
             WHERE n.id = t.id AND n.name = t.from_name AND n.sys_name = t.to_name \
               AND n.name <> n.sys_name AND {scope} AND {device}",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        ))
        .bind(Self::scope_bind(scope))
        .bind(&ids)
        .bind(&froms)
        .bind(&tos)
        .execute(&self.pool)
        .await?;
        Ok((ids.len(), res.rows_affected()))
    }

    /// The distinct non-empty pools nodes are assigned to. Feeds the pool picker; the `pool` index
    /// (migration 0001) keeps this cheap even at fleet scale.
    pub async fn distinct_pools(&self) -> anyhow::Result<Vec<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT pool FROM nodes WHERE pool IS NOT NULL AND pool <> ''",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Everything directly under `group` — its sub-folders and its member nodes in one ordered
    /// list. The list a drag's before/after anchor is looked up in; see
    /// [`crate::groups::ordered_tree_siblings`], which owns the statement because it names both
    /// tables and neither repository owns the other's.
    pub async fn ordered_tree_siblings(
        &self,
        group: Option<Uuid>,
    ) -> anyhow::Result<Vec<(Uuid, f64)>> {
        crate::groups::ordered_tree_siblings(&self.pool, group).await
    }

    /// The `(id, sort_order)` of the nodes in `group` (NULL ⇒ ungrouped), ordered.
    ///
    /// ⚠️ **This is not what a placement is computed against** (ADR-162). A node and a sub-folder
    /// under one parent are siblings in one list, so the midpoint arithmetic reads
    /// [`crate::groups::ordered_tree_siblings`]; this half-list is for callers that are asking
    /// about nodes — which, since ADR-162, is the tests and nothing else.
    ///
    /// ⚠️ **Deliberately not scope-narrowed.** It only ever answers "what is already in this
    /// folder", and the folder itself has been checked against the caller's scope before anything
    /// reads this; every member of a visible folder is visible. Narrowing here would make the
    /// anchor invisible to a scoped caller and silently turn their drop into an append.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn ordered_nodes_in_group(
        &self,
        group: Option<Uuid>,
    ) -> anyhow::Result<Vec<(Uuid, f64)>> {
        let rows = sqlx::query(
            "SELECT id, sort_order FROM nodes \
             WHERE group_id IS NOT DISTINCT FROM $1::uuid ORDER BY sort_order, name, id",
        )
        .bind(group)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("id")?, row.try_get("sort_order")?)))
            .collect()
    }

    /// The ids of nodes whose `group_id` is in `group_ids` — used to resolve a Troubleshoot
    /// "group" scope to a group + its descendant subgroups (the caller flattens the subtree via
    /// [`crate::groups::group_subtree`]). Parameterized `= ANY($1)` (security.md); empty input
    /// short-circuits so we never run an empty-array query.
    pub async fn nodes_in_groups(&self, group_ids: &[Uuid]) -> anyhow::Result<Vec<Uuid>> {
        if group_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT id FROM nodes WHERE group_id = ANY($1) ORDER BY sort_order, name, id",
        )
        .bind(group_ids)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(|row| Ok(row.try_get("id")?)).collect()
    }

    /// A group's **direct** member nodes (or the ungrouped bucket when `group` is `None`), ordered
    /// by the tree's sort order, capped at `limit`. Backs the inventory tree's per-group lazy load
    /// (A-3): the tree fetches a group's members only when it is expanded, so the initial view never
    /// pulls the whole fleet.
    ///
    /// 🚨 **The `NULL` case is a separate statement, and that is the whole point** (ADR-133).
    /// One query reading `group_id IS NOT DISTINCT FROM $2::uuid` is the obvious spelling and
    /// PostgreSQL cannot use a btree index for it — `IS NOT DISTINCT FROM` is not the equality
    /// operator `nodes_group_idx` is built on, so the planner reaches for a sequential scan even
    /// for an unscoped caller. That matters because the inventory tree asks for the ungrouped
    /// bucket **on every render** (ADR-125 decision 1, unconditionally — the bucket's header counts
    /// from what is loaded, not from the server rollup), so the cost is paid per tree, per viewer,
    /// and grows with the fleet rather than with the answer.
    ///
    /// Measured on 10,032 nodes, none of them ungrouped:
    ///
    /// | | plan | rows scanned | shared buffers | execution |
    /// |---|---|---|---|---|
    /// | `IS NOT DISTINCT FROM` | Seq Scan | 10,032 | 166 | 0.636 ms |
    /// | `IS NULL` | Index Scan (`nodes_group_idx`) | 0 | 2 | 0.089 ms |
    ///
    /// ⚠️ **An index alone would not have fixed it** — this is a shape problem, not a missing
    /// index, and ADR-125 recorded that while deferring the index it never shipped.
    ///
    /// The scope predicate rides alongside the group filter rather than replacing it: asking for
    /// the ungrouped bucket (`group = None`) as a scoped caller correctly returns nothing, because
    /// an ungrouped node is outside every group scope (`rbac.rs`).
    pub async fn list_nodes_in_group(
        &self,
        groups: GroupFilter<'_>,
        group: Option<Uuid>,
        limit: i64,
    ) -> anyhow::Result<Vec<OrderedNode>> {
        let limit = limit.clamp(1, 5001);
        // Two statements, one `$2`: the bucket takes the cap there, a named folder takes the id.
        // Written as two literals rather than one built from a flag, so each is greppable as the
        // thing the planner sees.
        let rows = match group {
            None => {
                sqlx::query(&format!(
                    "SELECT {}, sort_order FROM nodes \
                     WHERE {} AND group_id IS NULL \
                     ORDER BY sort_order, name, id LIMIT $2",
                    Self::NODE_COLUMNS,
                    Self::SCOPE_PREDICATE
                ))
                .bind(Self::scope_bind(groups))
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            Some(id) => {
                sqlx::query(&format!(
                    "SELECT {}, sort_order FROM nodes \
                     WHERE {} AND group_id = $2 \
                     ORDER BY sort_order, name, id LIMIT $3",
                    Self::NODE_COLUMNS,
                    Self::SCOPE_PREDICATE
                ))
                .bind(Self::scope_bind(groups))
                .bind(id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        rows.iter().map(ordered_node_from_row).collect()
    }

    /// The direct member nodes of **several** groups at once, ordered by group then by the tree's
    /// sort order, capped at `limit` across the whole answer (ADR-125).
    ///
    /// The inventory tree asks for the folders in its viewport, which is tens of them — one request
    /// each meant tens of round trips and, worse, tens of runs of `build_node_summaries` (five
    /// reads apiece). Batching collapses that to one of each.
    ///
    /// 🚨 **`= ANY($2)`, deliberately not `IS NOT DISTINCT FROM`.** PostgreSQL does not treat the
    /// latter as the btree equality operator, so the single-group form above cannot use
    /// `nodes_group_idx` even for an unscoped caller — adding an index would not have helped it.
    /// This form can. The ungrouped bucket keeps the other method precisely because `NULL` is not a
    /// value `= ANY` can match, and pretending otherwise is what the `IS NOT DISTINCT FROM` there
    /// is for.
    ///
    /// ⚠️ `ORDER BY group_id` first so a truncated answer is truncated at a folder boundary rather
    /// than mixing a partial folder into the middle of the list.
    pub async fn list_nodes_in_groups(
        &self,
        groups: GroupFilter<'_>,
        group_ids: &[Uuid],
        limit: i64,
    ) -> anyhow::Result<Vec<OrderedNode>> {
        if group_ids.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 5001);
        let rows = sqlx::query(&format!(
            "SELECT {}, sort_order FROM nodes \
             WHERE {} AND group_id = ANY($2) \
             ORDER BY group_id, sort_order, name, id LIMIT $3",
            Self::NODE_COLUMNS,
            Self::SCOPE_PREDICATE
        ))
        .bind(Self::scope_bind(groups))
        .bind(group_ids)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(ordered_node_from_row).collect()
    }

    /// The nodes among `ids` this caller may see, with their tree order (ADR-146).
    ///
    /// The pins read: a pinned node usually sits in a folder the tree has not loaded, so it is
    /// fetched by id rather than by folder. An id naming a deleted node, or one outside the scope,
    /// is simply absent — the reading [`Self::node_names`] gives an unknown id.
    ///
    /// Not capped here: the only caller hands in one account's pins, which `pins::PINS_MAX` bounds.
    pub async fn list_nodes_by_ids(
        &self,
        groups: GroupFilter<'_>,
        ids: &[Uuid],
    ) -> anyhow::Result<Vec<OrderedNode>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(&format!(
            "SELECT {}, sort_order FROM nodes \
             WHERE {} AND id = ANY($2) \
             ORDER BY group_id, sort_order, name, id",
            Self::NODE_COLUMNS,
            Self::SCOPE_PREDICATE
        ))
        .bind(Self::scope_bind(groups))
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(ordered_node_from_row).collect()
    }

    /// Assign a node to `group` and set its order in one update (drag reorder). Returns existence.
    pub async fn place_node(
        &self,
        id: Uuid,
        group: Option<Uuid>,
        order: f64,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE nodes SET group_id = $2, sort_order = $3, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(group)
        .bind(order)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Fill blank vendor/model
    /// for MANY nodes in one `UPDATE` (the async ingest writer, ADR-025). `COALESCE` preserves any
    /// existing value; a `None` leaves that column alone. `unnest` binds arrays, so the row count is
    /// unbounded by Postgres' parameter ceiling. Dedups keeping the last occurrence per node.
    ///
    /// ⚠️ **"Fill" is meant literally: a node whose vendor and model are already set is not
    /// written** (ADR-110 Increment 1). It used to be — `updated_at = now()` was unconditional, so
    /// a poll carrying a `sysDescr` rewrote its node's row with the values it already had. The
    /// COALESCE meant the stored values never moved, so the write was pure cost.
    ///
    /// 🚨 **How much cost is small, and an earlier version of this note said otherwise.** It is not
    /// a per-cycle fleet write: `assemble.rs` sets `probe_identity` only while `node.vendor` is
    /// `None`, so a node stops sending `sysDescr` as soon as this fills it, and `identify()` never
    /// returns a model without a vendor. What remains is the window between the fill landing in
    /// PostgreSQL and the scheduler's node cache noticing — a few polls per node, once. Measured on
    /// the 32-node lab: **88 `nodes` updates in total** against 14.6M on `interfaces`. Keep the
    /// predicate because a repeated no-op write is still a write, not because it was ever the
    /// expensive one.
    ///
    /// `updated_at` has no reader — it is not in [`NodeRepo::NODE_COLUMNS`], so `node_from_row`
    /// never selects it and no API or UI surface carries it — which is why not advancing it changes
    /// nothing observable.
    ///
    /// **One exception to "fill", since ADR-147 Inc.8 decision 32: a model the device reported
    /// replaces the stored one** when the stored one is the `sysDescr` guess (`guess`) or what the
    /// device reported last time (`nodes.device_model`). A model an operator typed is neither, so it
    /// stays; a classification rule's model never arrives as `device_model`, so it stays too. The
    /// row is still written only when something changes — the predicate grew by those two cases.
    pub async fn fill_node_identity_batch(&self, rows: &[IdentityFill]) -> anyhow::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut by_node: BTreeMap<Uuid, &IdentityFill> = BTreeMap::new();
        for row in rows {
            by_node.insert(row.node, row);
        }
        let ids: Vec<Uuid> = by_node.keys().copied().collect();
        let column = |pick: fn(&IdentityFill) -> &Option<String>| -> Vec<Option<String>> {
            by_node.values().map(|row| pick(row).clone()).collect()
        };
        // Every `nodes.*` below reads the row as it was before this statement, so the CASE compares
        // against the previous `device_model` while the SET replaces it.
        sqlx::query(
            "UPDATE nodes SET \
                vendor = COALESCE(nodes.vendor, t.vendor), \
                model = CASE \
                    WHEN nodes.model IS NULL THEN t.model \
                    WHEN t.device_model IS NOT NULL \
                     AND (nodes.model = t.guess OR nodes.model = nodes.device_model) \
                        THEN t.device_model \
                    ELSE nodes.model END, \
                device_model = COALESCE(t.device_model, nodes.device_model), \
                updated_at = now() \
             FROM unnest($1::uuid[], $2::text[], $3::text[], $4::text[], $5::text[]) \
                  AS t(id, vendor, model, device_model, guess) \
             WHERE nodes.id = t.id \
               AND ((nodes.vendor IS NULL AND t.vendor IS NOT NULL) \
                 OR (nodes.model IS NULL AND t.model IS NOT NULL) \
                 OR (t.device_model IS NOT NULL \
                     AND nodes.device_model IS DISTINCT FROM t.device_model) \
                 OR (t.device_model IS NOT NULL \
                     AND nodes.model IS DISTINCT FROM t.device_model \
                     AND (nodes.model = t.guess OR nodes.model = nodes.device_model)))",
        )
        .bind(&ids)
        .bind(column(|r| &r.vendor))
        .bind(column(|r| &r.model))
        .bind(column(|r| &r.device_model))
        .bind(column(|r| &r.guess))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record the OS version each node's device reported (ADR-138), for MANY nodes in one
    /// `UPDATE` (the async ingest writer, ADR-025). Returns how many rows actually changed.
    ///
    /// ⚠️ **Only a value that differs is written** (`IS DISTINCT FROM`). The poller re-reads the
    /// version hourly for every SNMP node, so without the predicate this would be a fleet-wide
    /// write every hour that almost never changes anything — the no-op-write shape ADR-110
    /// Increment 1 already removed from [`Self::fill_node_identity_batch`].
    ///
    /// There is no "clear" row: a poll that found no version sends nothing, so a transient failure
    /// never blanks a version that was read before (ADR-138 decision 10). Dedups keeping the last
    /// occurrence per node, so two polls of one node in a batch write the newer answer.
    pub async fn update_os_version_batch(&self, rows: &[(Uuid, String)]) -> anyhow::Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        let (ids, versions) = last_version_per_node(rows);
        let res = sqlx::query(
            "UPDATE nodes SET os_version = t.os_version, updated_at = now() \
             FROM unnest($1::uuid[], $2::text[]) AS t(id, os_version) \
             WHERE nodes.id = t.id AND nodes.os_version IS DISTINCT FROM t.os_version",
        )
        .bind(&ids)
        .bind(&versions)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Write versions read **without their running-patch suffix** — what the identity probe sends
    /// when the patch table did not answer in time (ADR-138 Increment 4).
    ///
    /// Not a plain replace, unlike [`Self::update_os_version_batch`]: a stored value that is the
    /// same version, bare or as `version [patch]`, is kept, so a slow patch table never strips a
    /// patch read on an earlier hour. What it does write is a node with no version yet, and a node
    /// whose stored version is a different one — the device was upgraded, and a patch suffix read
    /// before describes the image it no longer runs. Dedups keeping the last occurrence per node.
    pub async fn update_os_version_without_patch_batch(
        &self,
        rows: &[(Uuid, String)],
    ) -> anyhow::Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        let (ids, versions) = last_version_per_node(rows);
        let res = sqlx::query(
            "UPDATE nodes SET os_version = t.os_version, updated_at = now() \
             FROM unnest($1::uuid[], $2::text[]) AS t(id, os_version) \
             WHERE nodes.id = t.id AND nodes.os_version IS DISTINCT FROM t.os_version \
               AND (nodes.os_version IS NULL \
                    OR NOT starts_with(nodes.os_version, t.os_version || ' ['))",
        )
        .bind(&ids)
        .bind(&versions)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Record the serial number each node's device reported (ADR-147) — its ENTITY-MIB chassis
    /// rows, a stack's members joined — for MANY nodes in one `UPDATE`. Returns how many rows
    /// actually changed.
    ///
    /// ⚠️ **Only a value that differs is written** (`IS DISTINCT FROM`), for the reason
    /// [`Self::update_os_version_batch`] gives: the poller re-reads it hourly for every SNMP node.
    /// There is no "clear" row — a read that found nothing sends nothing, so a failed walk never
    /// blanks a serial read before. Dedups keeping the last occurrence per node.
    pub async fn update_serial_number_batch(&self, rows: &[(Uuid, String)]) -> anyhow::Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        let (ids, serials) = last_version_per_node(rows);
        let res = sqlx::query(
            "UPDATE nodes SET serial_number = t.serial_number, updated_at = now() \
             FROM unnest($1::uuid[], $2::text[]) AS t(id, serial_number) \
             WHERE nodes.id = t.id AND nodes.serial_number IS DISTINCT FROM t.serial_number",
        )
        .bind(&ids)
        .bind(&serials)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Record what each node's device says it is — `sysObjectID` and `sysDescr` (ADR-140) — for MANY
    /// nodes in one `UPDATE` (the async ingest writer). Returns how many rows actually changed.
    ///
    /// ⚠️ **A column is written only when a value arrived and differs from the stored one.** The
    /// poller re-reads both hourly for every SNMP node, so without the predicate this is a
    /// fleet-wide hourly write that changes nothing — the shape ADR-110 Increment 1 removed from
    /// [`Self::fill_node_identity_batch`]. A `None` leaves that column alone, so a probe that read one
    /// value and not the other never blanks the other. Two polls of one node in a batch merge, the
    /// later value winning column by column.
    ///
    /// 🚨 **A stored `sysObjectID` is never replaced by a different one** (ADR-208 decision 5). A
    /// different model at the node's address is a replaced device, and the row is left exactly as
    /// it is — its `sysDescr` too — until a person applies Nodes ▸ Rediscover, which writes both.
    /// The caller raises the alert that says so; this predicate is what keeps a race between that
    /// check and this write from overwriting the evidence.
    pub async fn update_snmp_identity_batch(
        &self,
        rows: &[(Uuid, Option<String>, Option<String>)],
    ) -> anyhow::Result<u64> {
        if rows.is_empty() {
            return Ok(0);
        }
        let mut by_node: BTreeMap<Uuid, (Option<String>, Option<String>)> = BTreeMap::new();
        for (node, oid, descr) in rows {
            let slot = by_node.entry(*node).or_default();
            if oid.is_some() {
                slot.0.clone_from(oid);
            }
            if descr.is_some() {
                slot.1.clone_from(descr);
            }
        }
        let ids: Vec<Uuid> = by_node.keys().copied().collect();
        let oids: Vec<Option<String>> = by_node.values().map(|v| v.0.clone()).collect();
        let descrs: Vec<Option<String>> = by_node.values().map(|v| v.1.clone()).collect();
        let res = sqlx::query(
            "UPDATE nodes SET \
                sys_object_id = COALESCE(t.sys_object_id, nodes.sys_object_id), \
                sys_descr = COALESCE(t.sys_descr, nodes.sys_descr), \
                updated_at = now() \
             FROM unnest($1::uuid[], $2::text[], $3::text[]) AS t(id, sys_object_id, sys_descr) \
             WHERE nodes.id = t.id \
               AND (t.sys_object_id IS NULL OR nodes.sys_object_id IS NULL \
                    OR nodes.sys_object_id = t.sys_object_id) \
               AND ((t.sys_object_id IS NOT NULL \
                     AND nodes.sys_object_id IS DISTINCT FROM t.sys_object_id) \
                 OR (t.sys_descr IS NOT NULL AND nodes.sys_descr IS DISTINCT FROM t.sys_descr))",
        )
        .bind(&ids)
        .bind(&oids)
        .bind(&descrs)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Which of these nodes already hold a `sysObjectID`, and whether the one just read is it
    /// (ADR-208 decision 5). `true` = the device at the address is a different model. A node with
    /// none stored is left out: its first read is a fill, not a change.
    ///
    /// Read before any identity write of the batch, so the caller can hold every write for a
    /// replaced device and raise the alert, and close it for one that reads as stored again. Dedups
    /// keeping the last read per node.
    pub async fn sys_object_id_changes(
        &self,
        rows: &[(Uuid, String)],
    ) -> anyhow::Result<Vec<(Uuid, bool)>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let (ids, oids) = last_version_per_node(rows);
        let found: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT n.id, n.sys_object_id <> t.sys_object_id \
             FROM nodes n \
             JOIN unnest($1::uuid[], $2::text[]) AS t(id, sys_object_id) ON t.id = n.id \
             WHERE n.sys_object_id IS NOT NULL",
        )
        .bind(&ids)
        .bind(&oids)
        .fetch_all(&self.pool)
        .await?;
        Ok(found)
    }

    /// Let each node's name follow the `sysName` its device reported (ADR-208), for MANY nodes in
    /// one statement. Returns the nodes whose **name** changed, with the name they had.
    ///
    /// A new `sysName` is accepted only on the second read in a row that says it (decision 3): the
    /// first is kept in `sys_name_seen`, and a read that says the accepted one again forgets it, so
    /// a shared address answered by alternate HA members never settles. On acceptance the name
    /// follows when it is still what the device said before (`sys_name`, compared trimmed and
    /// case-blind), or — on a node that never had one accepted — when it is still the bare address
    /// Discovery falls back to (decision 2). Anything else is a name a person gave, and stays.
    ///
    /// ⚠️ The caller sanitizes (`yagra_discovery::sanitize_sys_name`) and leaves out every node whose
    /// device was replaced: this writer does not look at `sysObjectID`. Rows that would change
    /// nothing are not written. Dedups keeping the last read per node.
    pub async fn follow_sys_names(
        &self,
        rows: &[(Uuid, String)],
    ) -> anyhow::Result<Vec<NameFollowed>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let (ids, names) = last_version_per_node(rows);
        let followed: Vec<(Uuid, String, String)> = sqlx::query_as(
            "WITH t AS ( \
                 SELECT * FROM unnest($1::uuid[], $2::text[]) AS t(id, read) \
             ), cur AS ( \
                 SELECT n.id, n.name AS old_name, n.sys_name AS prev, n.sys_name_seen AS seen, \
                        t.read, host(n.address) AS addr, \
                        (t.read IS DISTINCT FROM n.sys_name \
                         AND t.read = n.sys_name_seen) AS accept \
                 FROM nodes n JOIN t ON t.id = n.id \
                 WHERE n.sys_name IS DISTINCT FROM t.read OR n.sys_name_seen IS NOT NULL \
                 FOR UPDATE OF n \
             ), upd AS ( \
                 UPDATE nodes SET \
                     sys_name_seen = CASE \
                         WHEN cur.read IS NOT DISTINCT FROM cur.prev OR cur.accept THEN NULL \
                         ELSE cur.read END, \
                     sys_name = CASE WHEN cur.accept THEN cur.read ELSE nodes.sys_name END, \
                     name = CASE \
                         WHEN cur.accept AND cur.prev IS NOT NULL \
                              AND lower(btrim(nodes.name)) = lower(cur.prev) THEN cur.read \
                         WHEN cur.accept AND cur.prev IS NULL \
                              AND lower(btrim(nodes.name)) = cur.addr THEN cur.read \
                         ELSE nodes.name END, \
                     updated_at = now() \
                 FROM cur WHERE nodes.id = cur.id \
                 RETURNING nodes.id, cur.old_name, nodes.name AS new_name \
             ) \
             SELECT id, old_name, new_name FROM upd WHERE old_name IS DISTINCT FROM new_name",
        )
        .bind(&ids)
        .bind(&names)
        .fetch_all(&self.pool)
        .await?;
        Ok(followed
            .into_iter()
            .map(|(node, from, to)| NameFollowed { node, from, to })
            .collect())
    }

    /// Move each node to the profile a classification rule chose for what it now says it is —
    /// **only while it sits on "Generic SNMP" and nobody has locked it** (ADR-140 Inc.2 decisions
    /// 13 and 14). Returns the nodes actually moved, with the name of the profile each went to.
    ///
    /// "Generic SNMP" is where the classifier puts a device it could not place, never a person's
    /// choice, so leaving it decides nothing a person decided. Every other profile is left to
    /// Nodes ▸ Reclassify. The guard is in the statement: a node someone re-profiled or locked
    /// between the read and this write is not touched. Callers pass only rule matches, never the
    /// Generic fallback itself; the last row for a node wins.
    pub async fn promote_from_generic(
        &self,
        moves: &[(Uuid, Uuid)],
    ) -> anyhow::Result<Vec<ProfilePromoted>> {
        if moves.is_empty() {
            return Ok(Vec::new());
        }
        let by_node: BTreeMap<Uuid, Uuid> = moves.iter().copied().collect();
        let ids: Vec<Uuid> = by_node.keys().copied().collect();
        let to: Vec<Uuid> = by_node.into_values().collect();
        let sql = format!(
            "UPDATE nodes n SET profile_id = t.to_profile, updated_at = now() \
             FROM unnest($1::uuid[], $2::uuid[]) AS t(id, to_profile), \
                  profiles g, profiles dest \
             WHERE n.id = t.id AND g.id = n.profile_id AND g.name = $3 \
               AND dest.id = t.to_profile AND dest.id <> g.id \
               AND NOT n.profile_locked AND {device} \
             RETURNING n.id, dest.name",
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let moved: Vec<(Uuid, String)> = sqlx::query_as(&sql)
            .bind(&ids)
            .bind(&to)
            .bind(yagra_common::GENERIC_SNMP_PROFILE)
            .fetch_all(&self.pool)
            .await?;
        Ok(moved
            .into_iter()
            .map(|(node, to)| ProfilePromoted { node, to })
            .collect())
    }

    /// Every device node the caller may see, with what Nodes ▸ Reclassify weighs it on (ADR-140),
    /// ordered by name.
    ///
    /// Device nodes only ([`Self::DEVICE_NODE_PREDICATE`]): a URL or DNS monitor has a profile of its
    /// own kind and never an SNMP identity, so counting it as "not identified yet" would be noise. A
    /// Meraki node and a ping-only one are counted — they are devices that simply sent none.
    pub async fn reclassify_inputs(
        &self,
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<ReclassifyInput>> {
        let sql = format!(
            "SELECT n.id, n.name, n.profile_id, n.sys_object_id, n.sys_descr, n.profile_locked \
             FROM nodes n WHERE {scope} AND {device} ORDER BY n.name, n.id",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let rows = sqlx::query(&sql)
            .bind(Self::scope_bind(groups))
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(ReclassifyInput {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    profile_id: row.try_get("profile_id")?,
                    sys_object_id: row.try_get("sys_object_id")?,
                    sys_descr: row.try_get("sys_descr")?,
                    profile_locked: row.try_get("profile_locked")?,
                })
            })
            .collect()
    }

    /// Every device node the caller may see, with what Nodes ▸ Duplicates compares (ADR-148), ordered
    /// by name.
    ///
    /// Device nodes only ([`Self::DEVICE_NODE_PREDICATE`]): a URL or DNS monitor stores a resolved
    /// address in `nodes.address`, and two monitors of one site are not one device registered twice.
    ///
    /// `dependents` counts every node that names this one as its dependency parent, **in any folder**.
    /// It decides which member is suggested to keep, and that suggestion should not change with who
    /// is asking; a count names no node.
    pub async fn duplicate_inputs(
        &self,
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<DuplicateInput>> {
        let sql = format!(
            "SELECT n.id, n.name, host(n.address) AS address, n.created_at, n.group_id, n.vendor, n.model, n.serial_number, n.sys_object_id, coalesce(d.dependents, 0) AS dependents FROM nodes n LEFT JOIN (SELECT parent_id, count(*) AS dependents FROM nodes WHERE parent_id IS NOT NULL GROUP BY parent_id) d ON d.parent_id = n.id WHERE {scope} AND {device} ORDER BY n.name, n.id",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let rows = sqlx::query(&sql)
            .bind(Self::scope_bind(groups))
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            // `host()`, never `::TEXT`: the cast renders the netmask and every parse would fail.
            let Ok(address) = row.try_get::<String, _>("address")?.parse::<IpAddr>() else {
                continue;
            };
            out.push(DuplicateInput {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                address,
                created_at: row.try_get("created_at")?,
                group_id: row.try_get("group_id")?,
                vendor: row.try_get("vendor")?,
                model: row.try_get("model")?,
                serial_number: row.try_get("serial_number")?,
                sys_object_id: row.try_get("sys_object_id")?,
                dependents: row.try_get("dependents")?,
            });
        }
        Ok(out)
    }

    /// The device nodes the caller may see whose name, trimmed and lower-cased, is one of `keys`
    /// (ADR-139 Inc.3) — what a Discovery candidate's sysName is compared against.
    ///
    /// At most `SHARED_VALUE_MAX + 1` rows come back per name: a name more nodes than that share
    /// identifies none of them (ADR-148 decision 3), and one past the cap is all the caller needs to see
    /// that. Without the bound, a candidate named `switch` would read every node called that.
    ///
    /// ⚠️ `lower(btrim(n.name))` is the expression migration 0142 indexes, and the key
    /// `duplicates::name_key` builds — change all three together, or the read falls back to a full
    /// scan of the inventory every two seconds while a sweep runs.
    pub async fn device_nodes_named(
        &self,
        keys: &[String],
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<DeviceIdentity>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT id, name, address, sys_object_id, serial_number FROM ( \
               SELECT n.id, n.name, host(n.address) AS address, n.sys_object_id, \
                      {serial} AS serial_number, \
                      row_number() OVER (PARTITION BY lower(btrim(n.name)) ORDER BY n.id) AS rn \
               FROM nodes n \
               WHERE lower(btrim(n.name)) = ANY($2::text[]) AND n.address IS NOT NULL \
                 AND {scope} AND {device} \
             ) named WHERE rn <= $3",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
            serial = Self::DEVICE_SERIAL_SQL,
        );
        let per_name = i64::try_from(super::SHARED_VALUE_MAX + 1).unwrap_or(i64::MAX);
        let rows = sqlx::query(&sql)
            .bind(Self::scope_bind(groups))
            .bind(keys)
            .bind(per_name)
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let Ok(address) = row.try_get::<String, _>("address")?.parse::<IpAddr>() else {
                continue;
            };
            out.push(DeviceIdentity {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                address,
                sys_object_id: row.try_get("sys_object_id")?,
                serial_number: row.try_get("serial_number")?,
            });
        }
        Ok(out)
    }

    /// The device nodes the caller may see that are known by one of `serials` (ADR-139 Inc.5) —
    /// what a Discovery candidate's serial is compared against. Each key is one serial as
    /// `duplicates::serial_parts` spells it (trimmed, upper-cased), and a node matches when any
    /// member of its [`Self::DEVICE_SERIAL_SQL`] list does, so a stack is found by any member.
    ///
    /// At most `SHARED_VALUE_MAX + 1` nodes come back per serial, as [`Self::device_nodes_named`]
    /// does per name: a serial more nodes than that report identifies none of them (ADR-148
    /// decision 3). Returns each match with the key it matched.
    ///
    /// ⚠️ No index serves this: the stored value is a list, split here. Each node's list is split
    /// once and joined to the keys by equality, so the planner can hash the keys rather than
    /// compare every key with every node's list — the read runs on every scan-status poll once a
    /// candidate has reported a serial. Its cost at fifty thousand nodes has not been measured.
    pub async fn device_nodes_with_serials(
        &self,
        serials: &[String],
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<(String, DeviceIdentity)>> {
        if serials.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT matched, id, name, address, sys_object_id, serial_number FROM ( \
               SELECT q.s AS matched, d.id, d.name, host(d.address) AS address, d.sys_object_id, \
                      d.known AS serial_number, \
                      row_number() OVER (PARTITION BY q.s ORDER BY d.id) AS rn \
               FROM (SELECT n.id, n.name, n.address, n.sys_object_id, {serial} AS known \
                     FROM nodes n \
                     WHERE n.address IS NOT NULL AND {scope} AND {device}) d \
               CROSS JOIN LATERAL ( \
                 SELECT DISTINCT upper(btrim(p)) AS s FROM unnest(string_to_array(d.known, ',')) p \
               ) part \
               JOIN unnest($2::text[]) AS q(s) ON q.s = part.s \
             ) matched WHERE rn <= $3",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
            serial = Self::DEVICE_SERIAL_SQL,
        );
        let per_serial = i64::try_from(super::SHARED_VALUE_MAX + 1).unwrap_or(i64::MAX);
        let rows = sqlx::query(&sql)
            .bind(Self::scope_bind(groups))
            .bind(serials)
            .bind(per_serial)
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let Ok(address) = row.try_get::<String, _>("address")?.parse::<IpAddr>() else {
                continue;
            };
            out.push((
                row.try_get("matched")?,
                DeviceIdentity {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    address,
                    sys_object_id: row.try_get("sys_object_id")?,
                    serial_number: row.try_get("serial_number")?,
                },
            ));
        }
        Ok(out)
    }

    /// Move each node to the profile the rules chose for it — **only while it is still on the
    /// profile the caller saw and nobody has locked it** (ADR-140). Returns the ids actually moved.
    ///
    /// 🚨 The guard is the point, not a nicety. The screen was read seconds or hours ago; in between,
    /// a person may have picked a profile by hand or locked the node, and a write that lost that race
    /// must not land over the newer human decision. A vendor or model the rule names replaces the
    /// node's; one it does not name leaves the node's alone. Callers de-duplicate `writes` by node.
    pub async fn apply_reclassification(
        &self,
        writes: &[ReclassifyWrite],
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<Uuid>> {
        if writes.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<Uuid> = writes.iter().map(|w| w.node).collect();
        let from: Vec<Option<Uuid>> = writes.iter().map(|w| w.from).collect();
        let to: Vec<Uuid> = writes.iter().map(|w| w.to).collect();
        let vendors: Vec<Option<String>> = writes.iter().map(|w| w.vendor.clone()).collect();
        let models: Vec<Option<String>> = writes.iter().map(|w| w.model.clone()).collect();
        let sql = format!(
            "UPDATE nodes n SET profile_id = t.to_profile, \
                 vendor = COALESCE(t.vendor, n.vendor), model = COALESCE(t.model, n.model), \
                 updated_at = now() \
             FROM unnest($2::uuid[], $3::uuid[], $4::uuid[], $5::text[], $6::text[]) \
                  AS t(id, from_profile, to_profile, vendor, model) \
             WHERE n.id = t.id AND n.profile_id IS NOT DISTINCT FROM t.from_profile \
               AND NOT n.profile_locked AND {scope} AND {device} \
             RETURNING n.id",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let moved: Vec<Uuid> = sqlx::query_scalar(&sql)
            .bind(Self::scope_bind(groups))
            .bind(&ids)
            .bind(&from)
            .bind(&to)
            .bind(&vendors)
            .bind(&models)
            .fetch_all(&self.pool)
            .await?;
        Ok(moved)
    }

    /// What Nodes ▸ Rediscover compares with (ADR-186): one device node the caller may see, or
    /// `None` when it is not a device node, is outside the caller's folders, or does not exist.
    pub async fn rediscover_current(
        &self,
        id: Uuid,
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Option<RediscoverCurrent>> {
        let sql = format!(
            "SELECT n.profile_id, n.profile_locked, n.vendor, n.model, n.name, n.sys_object_id \
             FROM nodes n WHERE n.id = $2 AND {scope} AND {device}",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let row = sqlx::query(&sql)
            .bind(Self::scope_bind(groups))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|row| {
            Ok(RediscoverCurrent {
                profile_id: row.try_get("profile_id")?,
                profile_locked: row.try_get("profile_locked")?,
                vendor: row.try_get("vendor")?,
                model: row.try_get("model")?,
                name: row.try_get("name")?,
                sys_object_id: row.try_get("sys_object_id")?,
            })
        })
        .transpose()
    }

    /// Write what a person accepted in Nodes ▸ Rediscover (ADR-186) — **only while every changed
    /// column still holds what they were shown**, and never a profile a person locked. Returns
    /// whether the row was written.
    ///
    /// 🚨 One statement, one guard for all four fields: the dialog was read seconds or minutes
    /// ago, and a partial write that took the vendor but refused the profile would leave a node the
    /// person never agreed to. Like [`Self::apply_reclassification`] it does not set the lock.
    pub async fn apply_rediscovery(
        &self,
        id: Uuid,
        write: &RediscoverWrite,
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<bool> {
        let sql = format!(
            "UPDATE nodes n SET \
                 profile_id = CASE WHEN $3 THEN $5 ELSE n.profile_id END, \
                 vendor = CASE WHEN $6 THEN $8 ELSE n.vendor END, \
                 model = CASE WHEN $9 THEN $11 ELSE n.model END, \
                 name = CASE WHEN $14 THEN $16 ELSE n.name END, \
                 sys_object_id = COALESCE($12, n.sys_object_id), \
                 sys_descr = COALESCE($13, n.sys_descr), \
                 sys_name = COALESCE($17, n.sys_name), \
                 sys_name_seen = CASE WHEN $17 IS NULL THEN n.sys_name_seen END, \
                 updated_at = now() \
             WHERE n.id = $2 \
               AND (NOT $3 OR (n.profile_id IS NOT DISTINCT FROM $4 AND NOT n.profile_locked)) \
               AND (NOT $6 OR n.vendor IS NOT DISTINCT FROM $7) \
               AND (NOT $9 OR n.model IS NOT DISTINCT FROM $10) \
               AND (NOT $14 OR n.name IS NOT DISTINCT FROM $15) \
               AND {scope} AND {device} \
             RETURNING n.id",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let (p_from, p_to) = write
            .profile
            .map_or((None, None), |(from, to)| (from, Some(to)));
        let (v_from, v_to) = write
            .vendor
            .clone()
            .map_or((None, None), |(from, to)| (from, Some(to)));
        let (m_from, m_to) = write
            .model
            .clone()
            .map_or((None, None), |(from, to)| (from, Some(to)));
        let (n_from, n_to) = write
            .name
            .clone()
            .map_or((None, None), |(from, to)| (from, Some(to)));
        let written: Option<Uuid> = sqlx::query_scalar(&sql)
            .bind(Self::scope_bind(groups))
            .bind(id)
            .bind(write.profile.is_some())
            .bind(p_from)
            .bind(p_to)
            .bind(write.vendor.is_some())
            .bind(v_from)
            .bind(v_to)
            .bind(write.model.is_some())
            .bind(m_from)
            .bind(m_to)
            .bind(&write.sys_object_id)
            .bind(&write.sys_descr)
            .bind(write.name.is_some())
            .bind(n_from)
            .bind(n_to)
            .bind(&write.sys_name)
            .fetch_optional(&self.pool)
            .await?;
        Ok(written.is_some())
    }

    /// Lock or unlock the profile of each node the caller may see (ADR-140). Returns the ids written;
    /// an id outside the caller's folders, or not a device node, is simply not among them.
    pub async fn set_profile_locks(
        &self,
        ids: &[Uuid],
        locked: bool,
        groups: GroupFilter<'_>,
    ) -> anyhow::Result<Vec<Uuid>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "UPDATE nodes n SET profile_locked = $2, updated_at = now() \
             WHERE n.id = ANY($3) AND {scope} AND {device} RETURNING n.id",
            scope = Self::SCOPE_PREDICATE,
            device = Self::DEVICE_NODE_PREDICATE,
        );
        let written: Vec<Uuid> = sqlx::query_scalar(&sql)
            .bind(Self::scope_bind(groups))
            .bind(locked)
            .bind(ids)
            .fetch_all(&self.pool)
            .await?;
        Ok(written)
    }

    /// The `sort_order` of each of the given node ids (for the inventory tree, which orders nodes
    /// within their group). Ids absent from the map default to 0 at the call site. One query.
    pub async fn node_sort_orders(&self, ids: &[Uuid]) -> anyhow::Result<HashMap<Uuid, f64>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query("SELECT id, sort_order FROM nodes WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("id")?, row.try_get("sort_order")?)))
            .collect()
    }

    /// The display name of each of the given node ids, in one query. For joining TSDB results
    /// (which carry only the node id, ADR-011) back to human-readable names — e.g. the fleet
    /// Top-N endpoint. Ids absent from the map default to the id string at the call site.
    ///
    /// Scoped, because this is also the batch resolver behind `POST /api/v1/node-names`: a caller
    /// supplies ids and receives names, so without the filter it would answer "does a node with
    /// this id exist, and what is it called" for the entire fleet. An out-of-scope id is simply
    /// omitted, which is what the endpoint already does for an unknown id.
    pub async fn node_names(
        &self,
        groups: GroupFilter<'_>,
        ids: &[Uuid],
    ) -> anyhow::Result<HashMap<Uuid, String>> {
        // One scoped lookup behind both: a rule added to it reaches the entity resolver and the
        // Geo map's bubble alike.
        Ok(self
            .node_names_and_groups(groups, ids)
            .await?
            .into_iter()
            .map(|(id, (name, _))| (id, name))
            .collect())
    }

    /// [`Self::node_names`] plus the folder each node is filed in (`None` = ungrouped). Behind
    /// `POST /api/v1/node-names`, where the Geo map files each alerting node under its site pin
    /// (ADR-191 Inc.15). Scoped the same way: an out-of-scope id is simply absent.
    pub async fn node_names_and_groups(
        &self,
        groups: GroupFilter<'_>,
        ids: &[Uuid],
    ) -> anyhow::Result<HashMap<Uuid, (String, Option<Uuid>)>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(&format!(
            "SELECT id, name, group_id FROM nodes WHERE {} AND id = ANY($2)",
            Self::SCOPE_PREDICATE
        ))
        .bind(Self::scope_bind(groups))
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    row.try_get("id")?,
                    (row.try_get("name")?, row.try_get("group_id")?),
                ))
            })
            .collect()
    }

    /// Node ids whose display name matches a case-insensitive substring, capped at `cap`. Lets the
    /// event-log search (which runs against the log store, ADR-024) still find events by node name
    /// without the name ever entering the log store: the API resolves the name → ids here and
    /// passes them as a `node_id` filter (query-time join, ADR-011).
    pub async fn node_ids_by_name_like(
        &self,
        groups: GroupFilter<'_>,
        term: &str,
        cap: i64,
    ) -> anyhow::Result<Vec<Uuid>> {
        let rows = sqlx::query(&format!(
            "SELECT id FROM nodes WHERE {} AND name ILIKE '%' || $2 || '%' LIMIT $3",
            Self::SCOPE_PREDICATE
        ))
        .bind(Self::scope_bind(groups))
        .bind(yagra_common::node_search::like_escape(term))
        .bind(cap.clamp(1, 200))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(|row| Ok(row.try_get("id")?)).collect()
    }

    /// The category of each node's device profile, for the nodes that have a profile whose
    /// category this build knows (ADR-191 Inc.6). A node with none is absent.
    pub async fn profile_categories(
        &self,
        ids: &[Uuid],
    ) -> anyhow::Result<HashMap<Uuid, yagra_common::ProfileCategory>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            "SELECT n.id, p.category FROM nodes n \
               JOIN profiles p ON p.id = n.profile_id \
              WHERE n.id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashMap::new();
        for row in rows {
            let id: Uuid = row.try_get("id")?;
            let category: String = row.try_get("category")?;
            if let Some(c) = yagra_common::ProfileCategory::from_token(&category) {
                out.insert(id, c);
            }
        }
        Ok(out)
    }

    /// The display facts a notification template renders against (ADR-039), for the given ids in
    /// one query. `LEFT JOIN`ed so an ungrouped node or one with no profile still comes back —
    /// the template just finds those variables undefined.
    ///
    // Unscoped, unlike `node_names`: the notifier is the deployment acting on its own behalf, not
    // a principal reading the inventory, so there is no scope to apply. Same call
    // `analysis/mod.rs` makes for a background run. The result never reaches an API response — it
    // renders into a notification whose destination the operator configured.
    /// Ids with no row are simply absent from the map; the caller falls back to the raw id.
    pub async fn node_facts(&self, ids: &[Uuid]) -> anyhow::Result<HashMap<Uuid, NodeFacts>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            // `group_id` and `tags_excluded` ride along for the label resolution the caller does:
            // a node's effective labels are `(what its folder chain supplies - tags_excluded) +
            // tags`, and the folder chain is not reachable from this query (ADR-135 inc. 2).
            "SELECT n.id, n.name, host(n.address) AS address, g.name AS group_name, \
                    p.name AS profile_name, n.tags, n.tags_excluded, n.group_id \
               FROM nodes n \
               LEFT JOIN node_groups g ON g.id = n.group_id \
               LEFT JOIN profiles p ON p.id = n.profile_id \
              WHERE n.id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    row.try_get("id")?,
                    NodeFacts {
                        name: row.try_get("name")?,
                        address: row.try_get("address")?,
                        group: row.try_get("group_name")?,
                        profile: row.try_get("profile_name")?,
                        tags: row.try_get("tags")?,
                        tags_excluded: row.try_get("tags_excluded")?,
                        group_id: row.try_get("group_id")?,
                    },
                ))
            })
            .collect()
    }

    /// Every node's own labels, the ones it refuses and its folder, unscoped - the three columns a
    /// node's effective labels are folded from (ADR-135 Inc.2). Read whole by the routing rule's
    /// tag picker, which counts how many nodes carry each tag (ADR-259 Inc.2); an Admin-only read,
    /// so there is no scope to apply. Narrow on purpose: three columns per node keeps a 50,000-node
    /// fleet a few megabytes.
    pub async fn label_rows(&self) -> anyhow::Result<Vec<NodeLabelRow>> {
        let rows = sqlx::query("SELECT group_id, tags, tags_excluded FROM nodes")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(NodeLabelRow {
                    group_id: row.try_get("group_id")?,
                    tags: row.try_get("tags")?,
                    tags_excluded: row.try_get("tags_excluded")?,
                })
            })
            .collect()
    }

    /// Every node's own folder (`None` = ungrouped), unscoped: what a routing rule's folders are
    /// resolved against (ADR-262). Two columns, so the 30-second routing refresh stays cheap.
    pub async fn folder_rows(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>)>> {
        let rows = sqlx::query("SELECT id, group_id FROM nodes")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("id")?, row.try_get("group_id")?)))
            .collect()
    }

    /// The folder each of these nodes is filed in (`None` = ungrouped), unscoped. A node that does not
    /// exist is absent. Read by the map to tell which site a node and its default gateway are in
    /// (ADR-191 Inc.10).
    pub async fn group_ids_of(&self, ids: &[Uuid]) -> anyhow::Result<HashMap<Uuid, Option<Uuid>>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query("SELECT id, group_id FROM nodes WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| Ok((row.try_get("id")?, row.try_get("group_id")?)))
            .collect()
    }

    /// Which of these node ids still exist (ADR-141).
    ///
    /// For the batch writers' retry after a foreign-key violation: a poll result or an event queued
    /// before its node was deleted still names the old id, and one such row fails a statement that
    /// writes for many nodes. Asked only on that failure path — the normal path writes without it.
    pub async fn existing_node_ids(
        &self,
        ids: &[Uuid],
    ) -> anyhow::Result<std::collections::HashSet<Uuid>> {
        if ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let rows: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM nodes WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().collect())
    }

    /// Delete many nodes in one statement (ADR-124 Inc.6). Returns `(requested, deleted)`:
    /// distinct ids asked for, and rows actually removed.
    ///
    /// `deleted < requested` is normal and not an error — an id can name a node already gone, or
    /// one outside `scope`. The caller reports **both** numbers, as the bulk move does
    /// (ADR-124 decision 7).
    ///
    /// ⚠️ **Scoped, unlike [`Self::delete_node`]'s route.** `manage_config` is held by Operator and
    /// an Operator can be group-scoped, so a bulk delete that ignored the scope would let one site's
    /// operator remove another site's inventory. The predicate is written out rather than reusing
    /// `SCOPE_PREDICATE` for the reason [`Self::set_node_group_batch`] gives: that one is bound to
    /// `$1`, and this statement needs `$1` for the ids. An empty slice matches nothing.
    pub async fn delete_nodes_batch(
        &self,
        ids: &[Uuid],
        scope: GroupFilter<'_>,
    ) -> anyhow::Result<(usize, u64)> {
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<Uuid> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        if ids.is_empty() {
            return Ok((0, 0));
        }
        let res = sqlx::query(&format!(
            "DELETE FROM nodes WHERE id = ANY($1) \
               AND {}",
            scope_predicate(2, "group_id"),
        ))
        .bind(&ids)
        .bind(Self::scope_bind(scope))
        .execute(&self.pool)
        .await?;
        Ok((ids.len(), res.rows_affected()))
    }

    /// Delete a node by id. Returns whether a row was removed.
    pub async fn delete_node(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM nodes WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }
}

/// One node as the "name from device" dialog previews it (ADR-208 Inc.2) — see
/// [`NodeRepo::name_from_device_inputs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameFromDevice {
    pub node: Uuid,
    pub name: String,
    /// `None` ⇒ the device's name has not been accepted yet.
    pub sys_name: Option<String>,
}

/// A node whose name followed its device's `sysName` (ADR-208): what [`NodeRepo::follow_sys_names`]
/// renamed, for the audit row that says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameFollowed {
    pub node: Uuid,
    pub from: String,
    pub to: String,
}

/// A node [`NodeRepo::promote_from_generic`] moved off "Generic SNMP", for the audit row that says
/// so (ADR-140 Inc.2 decision 15). `to` is the profile's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePromoted {
    pub node: Uuid,
    pub to: String,
}

/// `(node, version)` rows as the two parallel arrays `unnest` takes, one per node — the **last**
/// row for a node wins, so two polls of one node in a batch write the newer answer. Shared by both
/// OS-version writers so they cannot disagree about which of two answers is current.
fn last_version_per_node(rows: &[(Uuid, String)]) -> (Vec<Uuid>, Vec<String>) {
    let mut by_node: BTreeMap<Uuid, String> = BTreeMap::new();
    for (node, version) in rows {
        by_node.insert(*node, version.clone());
    }
    let ids = by_node.keys().copied().collect();
    (ids, by_node.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgtest;

    /// ADR-147 Inc.8 decision 32. A device's own model replaces a stored `sysDescr` guess, and
    /// later replaces its own earlier report (a hardware swap); a model an operator typed and a
    /// rule's model are neither, so they stay. An empty model is filled as before.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_device_reported_model_replaces_a_guess_but_not_an_operators_model(
        pool: sqlx::PgPool,
    ) {
        let repo = pgtest::repo(pool.clone());
        let node = |name: &'static str, model: Option<&'static str>| {
            let repo = &repo;
            async move {
                repo.create_node(
                    name,
                    "192.0.2.1".parse().expect("address"),
                    None,
                    None,
                    None,
                    None,
                    Some("Cisco"),
                    model,
                )
                .await
                .expect("create")
            }
        };
        let guessed = node("guessed", Some("C3750E")).await;
        let typed = node("typed", Some("Core switch A")).await;
        let empty = node("empty", None).await;
        let ruled = node("ruled", Some("Core stack")).await;
        let stack = "WS-C3750X-24T-E, WS-C3750X-24T-E";
        let report = |node: Uuid, device: Option<&str>, model: &str| IdentityFill {
            node,
            vendor: Some("Cisco".to_owned()),
            model: Some(model.to_owned()),
            device_model: device.map(str::to_owned),
            guess: Some("C3750E".to_owned()),
        };
        repo.fill_node_identity_batch(&[
            report(guessed, Some(stack), stack),
            report(typed, Some(stack), stack),
            report(empty, Some(stack), stack),
            // A rule named the model, so the writer is handed no device model.
            report(ruled, None, "Core stack"),
        ])
        .await
        .expect("fill");
        let stored = |id: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (Option<String>, Option<String>)>(
                    "SELECT model, device_model FROM nodes WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("read")
            }
        };
        assert_eq!(
            stored(guessed).await,
            (Some(stack.to_owned()), Some(stack.to_owned()))
        );
        assert_eq!(
            stored(typed).await,
            (Some("Core switch A".to_owned()), Some(stack.to_owned())),
            "the operator's model stays; the report is still remembered"
        );
        assert_eq!(stored(empty).await.0.as_deref(), Some(stack));
        assert_eq!(stored(ruled).await, (Some("Core stack".to_owned()), None));

        // The stack's members are replaced: the stored model is the device's last report, so the
        // new report replaces it. The operator's model still does not move.
        let swapped = "WS-C3750X-48P-S, WS-C3750X-24T-E";
        repo.fill_node_identity_batch(&[
            report(guessed, Some(swapped), swapped),
            report(typed, Some(swapped), swapped),
        ])
        .await
        .expect("fill");
        assert_eq!(stored(guessed).await.0.as_deref(), Some(swapped));
        assert_eq!(
            stored(typed).await,
            (Some("Core switch A".to_owned()), Some(swapped.to_owned()))
        );
    }

    /// A node written through the production writer comes back with every column it was given.
    ///
    /// The whole point of this file's SQL, and until ADR-115 nothing ran a line of it.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_created_node_reads_back_with_every_column_it_was_given(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool);
        let id = repo
            .create_node(
                "core-sw-01",
                "10.1.2.3".parse().expect("address"),
                Some("edge"),
                None,
                None,
                None,
                Some("Cisco"),
                Some("C9300"),
            )
            .await
            .expect("create");
        let node = repo.get_node(id).await.expect("read").expect("the node");
        assert_eq!(node.name, "core-sw-01");
        assert_eq!(node.address.to_string(), "10.1.2.3");
        assert_eq!(node.pool.as_deref(), Some("edge"));
        assert_eq!(node.vendor.as_deref(), Some("Cisco"));
        assert_eq!(node.model.as_deref(), Some("C9300"));
        assert_eq!(repo.list_nodes().await.expect("list").len(), 1);
        // A freshly created node has no note, and the detail projection says so rather than
        // failing: `get_node_with_notes` reads a column `create_node` never writes.
        let detail = repo
            .get_node_with_notes(id)
            .await
            .expect("read")
            .expect("the node");
        assert_eq!(detail.notes, None);
        assert_eq!(detail.node.name, "core-sw-01");
    }

    /// Renaming a node changes the name and **nothing else** — in particular not its id.
    ///
    /// The id is what every store is keyed by, so a rename that re-keyed the row would silently
    /// orphan the node's metric series and its alert history. Nothing in the product could notice:
    /// the new row would simply have no past.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn renaming_a_node_keeps_its_id_and_every_other_column(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool);
        let id = repo
            .create_node(
                "typo-sw-01",
                "10.1.2.3".parse().expect("address"),
                Some("edge"),
                None,
                None,
                None,
                Some("Cisco"),
                Some("C9300"),
            )
            .await
            .expect("create");

        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    vendor: Some("Cisco"),
                    model: Some("C9300"),
                    name: Some(Some("core-sw-01")),
                    ..Default::default()
                },
            )
            .await
            .expect("rename"));

        let node = repo.get_node(id).await.expect("read").expect("the node");
        assert_eq!(node.name, "core-sw-01");
        assert_eq!(node.id, yagra_common::NodeId::from(id), "the id moved");
        assert_eq!(node.address.to_string(), "10.1.2.3");
        assert_eq!(node.vendor.as_deref(), Some("Cisco"));
        // The pool was not mentioned, so it is untouched — the same three-state rule the name uses.
        assert_eq!(node.pool.as_deref(), Some("edge"));
    }

    /// 🚨 **The whole point of the three-state reading, and it needs both directions.**
    ///
    /// A save that does not mention `notes` must leave the note alone; a save that sends an empty
    /// string must clear it. A test with only the first half passes just as well against an
    /// implementation that ignores the field entirely, and a test with only the second half passes
    /// against one that clears on every write — which is the data-loss bug this shape exists to
    /// prevent (`closing-a-check-must-be-tested-with-reopening`).
    ///
    /// The same is asserted for `name`, where "leave alone" is the only safe reading of absence
    /// because the column is `NOT NULL`.
    /// An OS version is written when it changes, and only then (ADR-138).
    ///
    /// 🚨 **The repeated write is the assertion that matters.** A version read back after the first
    /// write passes against an implementation with no `IS DISTINCT FROM` at all — and that one
    /// rewrites every SNMP node's row every hour. Only the second call's `0` tells the two apart.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_os_version_is_written_only_when_it_changes(pool: sqlx::PgPool) {
        let id = pgtest::node(&pool, "sw-1", 1, None).await;
        let repo = pgtest::repo(pool);
        async fn read(repo: &NodeRepo, id: uuid::Uuid) -> Option<String> {
            repo.get_node_with_notes(id)
                .await
                .expect("read")
                .expect("the node")
                .os_version
        }
        assert_eq!(read(&repo, id).await, None, "a fresh node has no version");

        let first = repo
            .update_os_version_batch(&[(id, "15.0(2a)EX5".to_owned())])
            .await
            .expect("write");
        assert_eq!(first, 1);
        assert_eq!(read(&repo, id).await.as_deref(), Some("15.0(2a)EX5"));

        let again = repo
            .update_os_version_batch(&[(id, "15.0(2a)EX5".to_owned())])
            .await
            .expect("rewrite");
        assert_eq!(again, 0, "an unchanged version must not be written");

        // Two polls of one node in the same batch: the later answer wins, and it is one write.
        let upgraded = repo
            .update_os_version_batch(&[(id, "15.2(7)E8".to_owned()), (id, "15.2(7)E9".to_owned())])
            .await
            .expect("upgrade");
        assert_eq!(upgraded, 1);
        assert_eq!(read(&repo, id).await.as_deref(), Some("15.2(7)E9"));

        assert_eq!(repo.update_os_version_batch(&[]).await.expect("empty"), 0);
    }

    /// A serial number is written when it changes, and only then (ADR-147).
    ///
    /// 🚨 As for the version, **the repeated write is the assertion that matters**: a serial read
    /// back after the first write passes against an implementation with no `IS DISTINCT FROM`, and
    /// that one rewrites every SNMP node's row every hour.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_serial_number_is_written_only_when_it_changes(pool: sqlx::PgPool) {
        let id = pgtest::node(&pool, "sw-1", 1, None).await;
        let repo = pgtest::repo(pool);
        async fn read(repo: &NodeRepo, id: uuid::Uuid) -> Option<String> {
            repo.get_node_with_notes(id)
                .await
                .expect("read")
                .expect("the node")
                .serial_number
        }
        assert_eq!(read(&repo, id).await, None, "a fresh node has no serial");

        const STACK: &str = "FCW1929B68S, FCW1931A06Z, FCW1929B6BP";
        let first = repo
            .update_serial_number_batch(&[(id, STACK.to_owned())])
            .await
            .expect("write");
        assert_eq!(first, 1);
        assert_eq!(read(&repo, id).await.as_deref(), Some(STACK));

        let again = repo
            .update_serial_number_batch(&[(id, STACK.to_owned())])
            .await
            .expect("rewrite");
        assert_eq!(again, 0, "an unchanged serial must not be written");

        // A member swapped out, polled twice in one batch: the later answer wins, as one write.
        let swapped = repo
            .update_serial_number_batch(&[
                (id, "FCW1929B68S, FCW1931A06Z".to_owned()),
                (id, "FCW1929B68S, FCW2000ZZZZ".to_owned()),
            ])
            .await
            .expect("swap");
        assert_eq!(swapped, 1);
        assert_eq!(
            read(&repo, id).await.as_deref(),
            Some("FCW1929B68S, FCW2000ZZZZ")
        );

        assert_eq!(
            repo.update_serial_number_batch(&[]).await.expect("empty"),
            0
        );
    }

    /// A version read without its patch fills an empty row and follows an upgrade, but never
    /// replaces the same version — bare or patched — that is already stored (ADR-138 Increment 4).
    ///
    /// 🚨 The patched row is the assertion that matters: an implementation that wrote whenever the
    /// value differed passes every other line here and puts back the defect Increment 3 removed —
    /// a slow patch table stripping the patch every hour.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_version_without_its_patch_never_strips_the_patch_from_the_same_version(
        pool: sqlx::PgPool,
    ) {
        let empty = pgtest::node(&pool, "vrp-never-read", 1, None).await;
        let patched = pgtest::node(&pool, "yunshan-patched", 2, None).await;
        let repo = pgtest::repo(pool);
        async fn read(repo: &NodeRepo, id: uuid::Uuid) -> Option<String> {
            repo.get_node_with_notes(id)
                .await
                .expect("read")
                .expect("the node")
                .os_version
        }
        async fn bare(repo: &NodeRepo, id: uuid::Uuid, version: &str) -> u64 {
            repo.update_os_version_without_patch_batch(&[(id, version.to_owned())])
                .await
                .expect("write")
        }

        // The accepting side first: the case the increment exists for.
        assert_eq!(bare(&repo, empty, "5.170 (V200R021C00SPC100)").await, 1);
        assert_eq!(
            read(&repo, empty).await.as_deref(),
            Some("5.170 (V200R021C00SPC100)")
        );
        assert_eq!(
            bare(&repo, empty, "5.170 (V200R021C00SPC100)").await,
            0,
            "an unchanged version must not be written"
        );

        let with_patch = "V600R024C00SPC500 [V600R024HP0021]";
        repo.update_os_version_batch(&[(patched, with_patch.to_owned())])
            .await
            .expect("patched write");
        assert_eq!(
            bare(&repo, patched, "V600R024C00SPC500").await,
            0,
            "the same version must keep its patch"
        );
        assert_eq!(read(&repo, patched).await.as_deref(), Some(with_patch));

        // An upgrade: the stored patch describes an image the device no longer runs.
        assert_eq!(bare(&repo, patched, "V600R025C00SPC100").await, 1);
        assert_eq!(
            read(&repo, patched).await.as_deref(),
            Some("V600R025C00SPC100")
        );
        // A version that is a text prefix of the stored one is still a different version — the
        // match is on `version [`, not on the first characters.
        assert_eq!(bare(&repo, patched, "V600R025C00SPC10").await, 1);

        assert_eq!(
            repo.update_os_version_without_patch_batch(&[])
                .await
                .expect("empty"),
            0
        );
    }

    /// What the device says it is is written when it changes and only then, one column at a time
    /// (ADR-140).
    ///
    /// 🚨 The repeated write's `0` is the assertion that matters, for the reason the OS-version test
    /// above gives. The half-`None` write is the other one: an implementation that wrote both
    /// columns from every row would blank the stored `sysDescr` here and still pass the rest.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_snmp_identity_is_written_only_when_it_changes(pool: sqlx::PgPool) {
        let id = pgtest::node(&pool, "sw-1", 1, None).await;
        let repo = pgtest::repo(pool.clone());
        async fn read(pool: &sqlx::PgPool, id: uuid::Uuid) -> (Option<String>, Option<String>) {
            sqlx::query_as("SELECT sys_object_id, sys_descr FROM nodes WHERE id = $1")
                .bind(id)
                .fetch_one(pool)
                .await
                .expect("read")
        }
        let oid = || Some("1.3.6.1.4.1.9.1.516".to_owned());
        let descr = || Some("Cisco IOS Software, C3750".to_owned());

        assert_eq!(read(&pool, id).await, (None, None), "a fresh node has none");
        let first = repo
            .update_snmp_identity_batch(&[(id, oid(), descr())])
            .await
            .expect("write");
        assert_eq!(first, 1);
        assert_eq!(read(&pool, id).await, (oid(), descr()));

        let again = repo
            .update_snmp_identity_batch(&[(id, oid(), descr())])
            .await
            .expect("rewrite");
        assert_eq!(again, 0, "an unchanged identity must not be written");

        // Only the sysDescr arrives: it changes, and the stored sysObjectID stays.
        let moved = repo
            .update_snmp_identity_batch(&[(
                id,
                None,
                Some("Cisco IOS Software, C3750E".to_owned()),
            )])
            .await
            .expect("half write");
        assert_eq!(moved, 1);
        assert_eq!(
            read(&pool, id).await,
            (oid(), Some("Cisco IOS Software, C3750E".to_owned()))
        );

        // A different model at the address writes nothing at all — not even its sysDescr — until a
        // person applies Rediscover (ADR-208 decision 5).
        let swapped = repo
            .update_snmp_identity_batch(&[(
                id,
                Some("1.3.6.1.4.1.9.1.2066".to_owned()),
                Some("Cisco IOS Software, C9300".to_owned()),
            )])
            .await
            .expect("swapped write");
        assert_eq!(
            swapped, 0,
            "a replaced device must not overwrite the stored identity"
        );
        assert_eq!(
            read(&pool, id).await,
            (oid(), Some("Cisco IOS Software, C3750E".to_owned()))
        );

        assert_eq!(
            repo.update_snmp_identity_batch(&[]).await.expect("empty"),
            0
        );
    }

    /// ADR-208 decision 5: a node with no `sysObjectID` stored is left out (its first read is a
    /// fill), one that reads as stored is `false`, one that reads differently is `true`.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_changed_sys_object_id_is_reported_and_a_first_one_is_not(pool: sqlx::PgPool) {
        let fresh = pgtest::node(&pool, "fresh", 1, None).await;
        let same = pgtest::node(&pool, "same", 2, None).await;
        let swapped = pgtest::node(&pool, "swapped", 3, None).await;
        let repo = pgtest::repo(pool.clone());
        let oid = "1.3.6.1.4.1.9.1.516".to_owned();
        repo.update_snmp_identity_batch(&[
            (same, Some(oid.clone()), None),
            (swapped, Some(oid.clone()), None),
        ])
        .await
        .expect("seed");

        let mut got = repo
            .sys_object_id_changes(&[
                (fresh, oid.clone()),
                (same, oid.clone()),
                (swapped, "1.3.6.1.4.1.9.1.2066".to_owned()),
            ])
            .await
            .expect("compare");
        got.sort();
        let mut want = vec![(same, false), (swapped, true)];
        want.sort();
        assert_eq!(got, want);
        assert!(repo
            .sys_object_id_changes(&[])
            .await
            .expect("empty")
            .is_empty());
    }

    /// ADR-208 decisions 1–3, in the order a node meets them: a name a person gave never follows;
    /// a name still equal to the sysName follows a new one, but only on the second read in a row;
    /// a read in between that says the old name again resets the count.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_name_follows_the_sys_name_only_while_nobody_renamed_it(pool: sqlx::PgPool) {
        let follows = pgtest::node(&pool, "SW-01", 1, None).await;
        let by_address = pgtest::node(&pool, "10.0.0.2", 2, None).await;
        let person = pgtest::node(&pool, "Core switch", 3, None).await;
        let repo = pgtest::repo(pool.clone());
        async fn state(pool: &sqlx::PgPool, id: uuid::Uuid) -> (String, Option<String>) {
            sqlx::query_as("SELECT name, sys_name FROM nodes WHERE id = $1")
                .bind(id)
                .fetch_one(pool)
                .await
                .expect("read")
        }
        let read = |id, name: &str| (id, name.to_owned());

        // First read: nothing is accepted yet, so nothing is renamed.
        let first = repo
            .follow_sys_names(&[
                read(follows, "sw-01"),
                read(by_address, "sw-02"),
                read(person, "sw-03"),
            ])
            .await
            .expect("first");
        assert!(first.is_empty(), "{first:?}");
        assert_eq!(state(&pool, follows).await, ("SW-01".to_owned(), None));

        // Second read in a row: accepted. The name equal to it (case-blind) keeps its own
        // spelling, the bare address follows, the name a person gave stays.
        let mut second = repo
            .follow_sys_names(&[
                read(follows, "sw-01"),
                read(by_address, "sw-02"),
                read(person, "sw-03"),
            ])
            .await
            .expect("second");
        second.sort_by_key(|f| f.node);
        assert_eq!(
            second,
            vec![NameFollowed {
                node: by_address,
                from: "10.0.0.2".to_owned(),
                to: "sw-02".to_owned(),
            }]
        );
        assert_eq!(
            state(&pool, follows).await,
            ("SW-01".to_owned(), Some("sw-01".to_owned()))
        );
        assert_eq!(
            state(&pool, person).await,
            ("Core switch".to_owned(), Some("sw-03".to_owned()))
        );

        // The device is renamed, then a read says the old name again: the count starts over.
        for name in ["sw-01-new", "sw-01"] {
            assert!(repo
                .follow_sys_names(&[read(follows, name)])
                .await
                .expect("flap")
                .is_empty());
        }
        assert!(repo
            .follow_sys_names(&[read(follows, "sw-01-new")])
            .await
            .expect("once more")
            .is_empty());
        let renamed = repo
            .follow_sys_names(&[read(follows, "sw-01-new")])
            .await
            .expect("twice in a row");
        assert_eq!(
            renamed,
            vec![NameFollowed {
                node: follows,
                from: "SW-01".to_owned(),
                to: "sw-01-new".to_owned(),
            }]
        );

        // A person renames it: the next device rename is not followed.
        sqlx::query("UPDATE nodes SET name = 'Lobby switch' WHERE id = $1")
            .bind(follows)
            .execute(&pool)
            .await
            .expect("rename");
        for _ in 0..2 {
            assert!(repo
                .follow_sys_names(&[read(follows, "sw-01-newer")])
                .await
                .expect("not followed")
                .is_empty());
        }
        assert_eq!(
            state(&pool, follows).await,
            ("Lobby switch".to_owned(), Some("sw-01-newer".to_owned()))
        );
        assert!(repo.follow_sys_names(&[]).await.expect("empty").is_empty());
    }

    /// ADR-208 Inc.2: the rename writes only what the dialog showed — a node renamed since, a
    /// `sysName` re-read since, one outside the caller's folders, and one already named so are left.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rename_to_the_device_name_writes_only_what_was_shown(pool: sqlx::PgPool) {
        let mine = pgtest::group(&pool, "mine").await;
        let theirs = pgtest::group(&pool, "theirs").await;
        let shown = pgtest::node(&pool, "Core switch", 1, Some(mine)).await;
        let renamed = pgtest::node(&pool, "Lobby", 2, Some(mine)).await;
        let outside = pgtest::node(&pool, "Edge", 3, Some(theirs)).await;
        let unread = pgtest::node(&pool, "Spare", 4, Some(mine)).await;
        for (id, name) in [(shown, "sw-01"), (renamed, "sw-02"), (outside, "sw-03")] {
            sqlx::query("UPDATE nodes SET sys_name = $2 WHERE id = $1")
                .bind(id)
                .bind(name)
                .execute(&pool)
                .await
                .expect("seed");
        }
        let repo = pgtest::repo(pool.clone());
        let scope = [mine];

        let mut seen = repo
            .name_from_device_inputs(&[shown, renamed, outside, unread], Some(&scope))
            .await
            .expect("preview");
        seen.sort_by_key(|n| n.node);
        let mut want = vec![
            NameFromDevice {
                node: shown,
                name: "Core switch".into(),
                sys_name: Some("sw-01".into()),
            },
            NameFromDevice {
                node: renamed,
                name: "Lobby".into(),
                sys_name: Some("sw-02".into()),
            },
            NameFromDevice {
                node: unread,
                name: "Spare".into(),
                sys_name: None,
            },
        ];
        want.sort_by_key(|n| n.node);
        assert_eq!(
            seen, want,
            "the node outside the caller's folders is not previewed"
        );

        sqlx::query("UPDATE nodes SET name = 'Lobby AP' WHERE id = $1")
            .bind(renamed)
            .execute(&pool)
            .await
            .expect("renamed since");
        let (requested, applied) = repo
            .rename_to_sys_name(
                &[
                    (shown, "Core switch".into(), "sw-01".into()),
                    (shown, "Core switch".into(), "sw-01".into()),
                    (renamed, "Lobby".into(), "sw-02".into()),
                    (outside, "Edge".into(), "sw-03".into()),
                ],
                Some(&scope),
            )
            .await
            .expect("rename");
        assert_eq!((requested, applied), (3, 1));
        let names: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, name FROM nodes WHERE id = ANY($1) ORDER BY name")
                .bind(vec![shown, renamed, outside])
                .fetch_all(&pool)
                .await
                .expect("read");
        assert_eq!(
            names,
            vec![
                (outside, "Edge".to_owned()),
                (renamed, "Lobby AP".to_owned()),
                (shown, "sw-01".to_owned()),
            ]
        );
        assert_eq!(
            repo.rename_to_sys_name(&[], None).await.expect("empty"),
            (0, 0)
        );
    }

    /// A save that names `profile_locked` sets it, and one that does not leaves it (ADR-140) — both
    /// directions, because an implementation that ignores the field passes the second half alone.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_profile_lock_is_set_by_naming_it_and_kept_by_not(pool: sqlx::PgPool) {
        let id = pgtest::node(&pool, "sw-1", 1, None).await;
        let repo = pgtest::repo(pool);
        async fn is_locked(repo: &NodeRepo, id: uuid::Uuid) -> bool {
            repo.get_node_with_notes(id)
                .await
                .expect("read")
                .expect("the node")
                .profile_locked
        }
        assert!(!is_locked(&repo, id).await, "a node starts unlocked");
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    profile_locked: Some(true),
                    ..Default::default()
                },
            )
            .await
            .expect("lock"));
        assert!(is_locked(&repo, id).await);
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    name: Some(Some("sw-1b")),
                    ..Default::default()
                },
            )
            .await
            .expect("rename"));
        assert!(
            is_locked(&repo, id).await,
            "an unmentioned lock must survive a save"
        );
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    profile_locked: Some(false),
                    ..Default::default()
                },
            )
            .await
            .expect("unlock"));
        assert!(!is_locked(&repo, id).await);
    }

    /// A reclassification lands only on a node still on the profile the caller saw and not locked
    /// (ADR-140) — the race its guard exists for, in both of its shapes, beside a node that moves.
    ///
    /// 🚨 The node that does move is the half that proves the statement writes at all; without it an
    /// UPDATE whose `WHERE` matched nothing would pass both skips.
    /// ADR-140 Inc.2: only an unlocked device node still on "Generic SNMP" is moved to the profile
    /// a rule chose; a locked one, one already elsewhere and a URL monitor are left alone.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn only_an_unlocked_node_on_generic_snmp_is_promoted(pool: sqlx::PgPool) {
        use crate::seed_ids::SeedRange;
        let repo = pgtest::repo(pool.clone());
        repo.seed_builtin_profiles().await.expect("seed");
        let generic: Uuid = sqlx::query_scalar("SELECT id FROM profiles WHERE name = $1")
            .bind(yagra_common::GENERIC_SNMP_PROFILE)
            .fetch_one(&pool)
            .await
            .expect("generic profile");
        let (elsewhere, chosen) = (SeedRange::Profiles.id(0), SeedRange::Profiles.id(1));
        assert_ne!(chosen, generic);
        let chosen_name: String = sqlx::query_scalar("SELECT name FROM profiles WHERE id = $1")
            .bind(chosen)
            .fetch_one(&pool)
            .await
            .expect("chosen name");

        let ready = pgtest::node(&pool, "ready", 1, None).await;
        let locked = pgtest::node(&pool, "locked", 2, None).await;
        let placed = pgtest::node(&pool, "placed", 3, None).await;
        let monitor = pgtest::node(&pool, "monitor", 4, None).await;
        for (id, profile, lock) in [
            (ready, generic, false),
            (locked, generic, true),
            (placed, elsewhere, false),
            (monitor, generic, false),
        ] {
            sqlx::query("UPDATE nodes SET profile_id = $2, profile_locked = $3 WHERE id = $1")
                .bind(id)
                .bind(profile)
                .bind(lock)
                .execute(&pool)
                .await
                .expect("set profile");
        }
        sqlx::query("INSERT INTO url_checks (node_id, url) VALUES ($1, 'https://example.com/')")
            .bind(monitor)
            .execute(&pool)
            .await
            .expect("a URL monitor");

        let moved = repo
            .promote_from_generic(&[
                (ready, chosen),
                (locked, chosen),
                (placed, chosen),
                (monitor, chosen),
            ])
            .await
            .expect("promote");
        assert_eq!(
            moved,
            [ProfilePromoted {
                node: ready,
                to: chosen_name
            }]
        );
        let profile_of = |id: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Option<Uuid>>("SELECT profile_id FROM nodes WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("profile")
            }
        };
        assert_eq!(profile_of(ready).await, Some(chosen));
        assert_eq!(profile_of(locked).await, Some(generic));
        assert_eq!(profile_of(placed).await, Some(elsewhere));
        assert_eq!(profile_of(monitor).await, Some(generic));
        // Asked again, it has nothing left to move.
        assert!(repo
            .promote_from_generic(&[(ready, chosen)])
            .await
            .expect("again")
            .is_empty());
    }

    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_reclassification_skips_a_node_that_moved_or_was_locked(pool: sqlx::PgPool) {
        use crate::seed_ids::SeedRange;
        let repo = pgtest::repo(pool.clone());
        repo.seed_builtin_profiles().await.expect("seed");
        let (seen, by_hand, chosen) = (
            SeedRange::Profiles.id(0),
            SeedRange::Profiles.id(1),
            SeedRange::Profiles.id(2),
        );
        let moved = pgtest::node(&pool, "moved", 1, None).await;
        let locked = pgtest::node(&pool, "locked", 2, None).await;
        let ready = pgtest::node(&pool, "ready", 3, None).await;
        for id in [moved, locked, ready] {
            sqlx::query("UPDATE nodes SET profile_id = $2 WHERE id = $1")
                .bind(id)
                .bind(seen)
                .execute(&pool)
                .await
                .expect("the profile the screen showed");
        }
        // Between the read and the apply, someone picked a profile by hand and locked another node.
        sqlx::query("UPDATE nodes SET profile_id = $2 WHERE id = $1")
            .bind(moved)
            .bind(by_hand)
            .execute(&pool)
            .await
            .expect("moved by hand");
        sqlx::query("UPDATE nodes SET profile_locked = true WHERE id = $1")
            .bind(locked)
            .execute(&pool)
            .await
            .expect("locked");

        let write = |node| ReclassifyWrite {
            node,
            from: Some(seen),
            to: chosen,
            vendor: Some("Alcatel-Lucent".to_owned()),
            model: None,
        };
        let applied = repo
            .apply_reclassification(&[write(moved), write(locked), write(ready)], None)
            .await
            .expect("apply");
        assert_eq!(applied, vec![ready]);

        async fn profile_and_vendor(
            pool: &sqlx::PgPool,
            id: Uuid,
        ) -> (Option<Uuid>, Option<String>) {
            sqlx::query_as("SELECT profile_id, vendor FROM nodes WHERE id = $1")
                .bind(id)
                .fetch_one(pool)
                .await
                .expect("read")
        }
        assert_eq!(
            profile_and_vendor(&pool, ready).await,
            (Some(chosen), Some("Alcatel-Lucent".to_owned()))
        );
        assert_eq!(profile_and_vendor(&pool, moved).await.0, Some(by_hand));
        assert_eq!(profile_and_vendor(&pool, locked).await.0, Some(seen));
    }

    /// A scoped caller's Reclassify reads, applies and locks only the device nodes in its own
    /// folders (ADR-140, ADR-014) — never a node in another folder, never one at the tree root
    /// (`group_id` NULL), and never a URL monitor.
    ///
    /// 🚨 The unrestricted calls at the end are half the test. They prove the three statements do
    /// reach the other two device nodes; without them, a predicate that matched nothing at all would
    /// pass every scoped assertion (`rejection-only-tests-pass-when-everything-rejects`).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_scoped_reclassification_touches_only_device_nodes_in_the_callers_folders(
        pool: sqlx::PgPool,
    ) {
        use crate::seed_ids::SeedRange;
        let repo = pgtest::repo(pool.clone());
        repo.seed_builtin_profiles().await.expect("seed");
        let (seen, chosen) = (SeedRange::Profiles.id(0), SeedRange::Profiles.id(2));
        let mine = pgtest::group(&pool, "mine").await;
        let theirs = pgtest::group(&pool, "theirs").await;
        // Named so `ORDER BY n.name` lists them in this order.
        let inside = pgtest::node(&pool, "a-inside", 1, Some(mine)).await;
        let other = pgtest::node(&pool, "b-other-folder", 2, Some(theirs)).await;
        let root = pgtest::node(&pool, "c-tree-root", 3, None).await;
        let monitor = pgtest::node(&pool, "d-url-monitor", 4, Some(mine)).await;
        sqlx::query("INSERT INTO url_checks (node_id, url) VALUES ($1, 'https://10.0.0.4/')")
            .bind(monitor)
            .execute(&pool)
            .await
            .expect("url check");
        let everyone = [inside, other, root, monitor];
        for id in everyone {
            sqlx::query("UPDATE nodes SET profile_id = $2 WHERE id = $1")
                .bind(id)
                .bind(seen)
                .execute(&pool)
                .await
                .expect("the profile the screen showed");
        }
        let write = |node| ReclassifyWrite {
            node,
            from: Some(seen),
            to: chosen,
            vendor: None,
            model: None,
        };
        let sorted = |mut ids: Vec<Uuid>| {
            ids.sort();
            ids
        };
        let scope: &[Uuid] = &[mine];

        let listed: Vec<Uuid> = repo
            .reclassify_inputs(Some(scope))
            .await
            .expect("scoped read")
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(listed, vec![inside], "the scoped list");
        let applied = repo
            .apply_reclassification(&everyone.map(write), Some(scope))
            .await
            .expect("scoped apply");
        assert_eq!(applied, vec![inside], "the scoped apply");
        let locked = repo
            .set_profile_locks(&everyone, true, Some(scope))
            .await
            .expect("scoped lock");
        assert_eq!(locked, vec![inside], "the scoped lock");

        // Unrestricted: both other device nodes are reached, and the URL monitor still is not.
        let listed: Vec<Uuid> = repo
            .reclassify_inputs(None)
            .await
            .expect("read")
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(listed, vec![inside, other, root], "the unrestricted list");
        let applied = repo
            .apply_reclassification(&everyone.map(write), None)
            .await
            .expect("apply");
        // `inside` is already on `chosen` and locked, so only the other two move.
        assert_eq!(
            sorted(applied),
            sorted(vec![other, root]),
            "the unrestricted apply"
        );
        let locked = repo
            .set_profile_locks(&everyone, true, None)
            .await
            .expect("lock");
        assert_eq!(
            sorted(locked),
            sorted(vec![inside, other, root]),
            "the unrestricted lock"
        );
    }

    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_unmentioned_note_survives_a_save_and_an_empty_one_clears_it(pool: sqlx::PgPool) {
        let id = pgtest::node(&pool, "sw-1", 1, None).await;
        let repo = pgtest::repo(pool);
        // Write one.
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    notes: Some(Some("in the ceiling void; needs a ladder")),
                    ..Default::default()
                },
            )
            .await
            .expect("set note"));
        let written = repo
            .get_node_with_notes(id)
            .await
            .expect("read")
            .expect("the node");
        assert_eq!(
            written.notes.as_deref(),
            Some("in the ceiling void; needs a ladder")
        );

        // A save that says nothing about notes — what an older client sends — leaves it alone.
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    pool: Some(Some("edge")),
                    ..Default::default()
                },
            )
            .await
            .expect("set pool"));
        let after = repo
            .get_node_with_notes(id)
            .await
            .expect("read")
            .expect("the node");
        assert_eq!(
            after.notes.as_deref(),
            Some("in the ceiling void; needs a ladder"),
            "an unmentioned note was destroyed by an unrelated save"
        );
        assert_eq!(after.node.pool.as_deref(), Some("edge"));
        assert_eq!(after.node.name, "sw-1", "an unmentioned name was rewritten");

        // An explicit clear does clear it — otherwise "leave alone" would be indistinguishable
        // from "this column is write-once".
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    notes: Some(None),
                    ..Default::default()
                },
            )
            .await
            .expect("clear note"));
        let cleared = repo
            .get_node_with_notes(id)
            .await
            .expect("read")
            .expect("the node");
        assert_eq!(cleared.notes, None);
    }

    /// The same three-state reading, for the two label lists (ADR-135 inc. 2).
    ///
    /// 🚨 Both directions, for the reason the note's twin above states: a test with only the "leave
    /// alone" half passes against an implementation that ignores the field, and one with only the
    /// "clear it" half passes against one that clears on every write. `tags` is the field most
    /// exposed to the second — every save the edit dialog makes carries it, and a caller that omits
    /// it (an older WebUI tab mid-upgrade) must not strip a node bare.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn unmentioned_labels_survive_a_save_and_an_empty_list_clears_them(pool: sqlx::PgPool) {
        let id = pgtest::node(&pool, "sw-1", 1, None).await;
        let repo = pgtest::repo(pool);
        let tags = vec!["JAPAN".to_owned(), "core".to_owned()];
        let excluded = vec!["noisy".to_owned()];
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    tags: Some(&tags),
                    tags_excluded: Some(&excluded),
                    ..Default::default()
                },
            )
            .await
            .expect("set labels"));

        // A save that mentions neither — the shape a pool-only edit takes.
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    pool: Some(Some("edge")),
                    ..Default::default()
                },
            )
            .await
            .expect("pool only"));
        let kept = repo.get_node(id).await.expect("read").expect("the node");
        assert_eq!(kept.tags, tags, "an unmentioned label list was destroyed");
        assert_eq!(kept.tags_excluded, excluded);
        assert_eq!(kept.pool.as_deref(), Some("edge"));

        // …and an empty list is a clear, not a no-op: otherwise removing the last label would look
        // like it worked and come back on the next read.
        assert!(repo
            .set_node_bindings(
                id,
                NodeBindingUpdate {
                    tags: Some(&[]),
                    tags_excluded: Some(&[]),
                    ..Default::default()
                },
            )
            .await
            .expect("clear labels"));
        let cleared = repo.get_node(id).await.expect("read").expect("the node");
        assert!(cleared.tags.is_empty());
        assert!(cleared.tags_excluded.is_empty());
    }

    /// 🚨 **A bulk tag edit MERGES. The label a caller never mentioned must survive it.**
    ///
    /// This is the whole reason `merge_node_tags` exists beside the replacing path: the tree gives
    /// the caller a set of ids and one label, and it has no idea what else those nodes carry. A
    /// replacing implementation passes any test that starts from an untagged node — so this one
    /// starts from a node that already has two labels, and checks both of them afterwards.
    ///
    /// Removal is asserted too, and in the same run: a merge that could only add would make the ✕
    /// in the bulk dialog do nothing, silently.
    ///
    /// 🚨 Since ADR-135 inc. 2 it also asserts **de-duplication** and **that the last label leaves
    /// an empty array rather than NULL**. `jsonb ||` merged by key and gave both for free; `text[]`
    /// `||` concatenates, and `array_agg` over no rows returns NULL into a `NOT NULL` column.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_tag_merges_and_leaves_unmentioned_labels_alone(pool: sqlx::PgPool) {
        let a = pgtest::node(&pool, "a", 1, None).await;
        let b = pgtest::node(&pool, "b", 2, None).await;
        let repo = pgtest::repo(pool);
        let existing = vec!["core".to_owned(), "neteng".to_owned()];
        assert!(repo
            .set_node_bindings(
                a,
                NodeBindingUpdate {
                    tags: Some(&existing),
                    ..Default::default()
                },
            )
            .await
            .expect("seed tags"));

        // `core` is deliberately re-added: on `text[]` the concat would store it twice.
        let add = vec!["JAPAN".to_owned(), "core".to_owned()];
        let (requested, applied) = repo
            .merge_node_tags(&[a, b, a], &add, &[], None)
            .await
            .expect("merge");
        assert_eq!(requested, 2, "the repeated id was not de-duplicated");
        assert_eq!(applied, 2);

        // ⚠️ Compared as **sets**. This list is ordered by the statement's own `ORDER BY`, so its
        // order is the test database's collation — `C` puts `JAPAN` first, `en_US.utf8` does not.
        // What is under test is the merge and the de-duplication, and pinning a collation here
        // would fail on a database that is not wrong.
        let sorted = |mut v: Vec<String>| {
            v.sort_unstable();
            v
        };
        let tagged = repo.get_node(a).await.expect("read").expect("a");
        assert_eq!(
            sorted(tagged.tags),
            vec!["JAPAN".to_owned(), "core".to_owned(), "neteng".to_owned()],
            "a label nobody mentioned was destroyed, or a re-added one was stored twice"
        );
        // The node that started empty got exactly the two labels, once each.
        let fresh = repo.get_node(b).await.expect("read").expect("b");
        assert_eq!(
            sorted(fresh.tags),
            vec!["JAPAN".to_owned(), "core".to_owned()]
        );

        // Removing names labels, and touches only those.
        let (_, applied) = repo
            .merge_node_tags(&[a], &[], &["core".to_owned()], None)
            .await
            .expect("remove");
        assert_eq!(applied, 1);
        let after = repo.get_node(a).await.expect("read").expect("a");
        assert_eq!(
            sorted(after.tags),
            vec!["JAPAN".to_owned(), "neteng".to_owned()],
            "removal took a label it was not asked to"
        );

        // 🚨 The last one out must leave `{}`, not NULL. A NULL here is a `NOT NULL` violation that
        // would surface as a 500 from a handler nobody would connect to this statement.
        let (_, applied) = repo
            .merge_node_tags(&[b], &[], &["JAPAN".to_owned(), "core".to_owned()], None)
            .await
            .expect("remove every label");
        assert_eq!(applied, 1);
        let emptied = repo.get_node(b).await.expect("read").expect("b");
        assert!(emptied.tags.is_empty());
    }

    /// 🚨 **A group-scoped caller cannot relabel a node outside its folders.**
    ///
    /// ADR-135's own remnant recorded that this was never written: the predicate was copied from
    /// `move_nodes` and believed. A scope test that only ever checks the *unscoped* call proves
    /// nothing — this one drives the same statement twice, once with a scope that admits the node
    /// and once with one that does not, so "the predicate is ignored" and "the predicate refuses
    /// everything" are both visible.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_tag_leaves_nodes_outside_the_scope_alone(pool: sqlx::PgPool) {
        let mine = uuid::Uuid::new_v4();
        let theirs = uuid::Uuid::new_v4();
        for (id, name) in [(mine, "mine"), (theirs, "theirs")] {
            sqlx::query("INSERT INTO node_groups (id, name, group_type) VALUES ($1, $2, 'site')")
                .bind(id)
                .bind(name)
                .execute(&pool)
                .await
                .expect("seed group");
        }
        let a = pgtest::node(&pool, "a", 1, Some(mine)).await;
        let b = pgtest::node(&pool, "b", 2, Some(theirs)).await;
        let repo = pgtest::repo(pool);

        let add = vec!["JAPAN".to_owned()];
        let (requested, applied) = repo
            .merge_node_tags(&[a, b], &add, &[], Some(&[mine]))
            .await
            .expect("scoped merge");
        assert_eq!(requested, 2, "both ids were asked for");
        assert_eq!(applied, 1, "the node outside the scope must not be written");
        assert_eq!(repo.get_node(a).await.expect("read").expect("a").tags, add);
        assert!(
            repo.get_node(b)
                .await
                .expect("read")
                .expect("b")
                .tags
                .is_empty(),
            "a caller scoped to one folder relabelled a node in another"
        );

        // And the accept side: unscoped, the same call reaches both. Without this the test would
        // pass on an implementation that refuses everything.
        let (_, applied) = repo
            .merge_node_tags(&[a, b], &add, &[], None)
            .await
            .expect("unscoped merge");
        assert_eq!(applied, 2);
    }

    /// Every setter reports whether it found the row — and says `false` for one that is not there.
    ///
    /// Both directions on purpose: a setter that reported `true` unconditionally would satisfy any
    /// test that only ever names a node that exists, and the callers branch on this to answer 404.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_setter_reports_whether_it_found_the_row(pool: sqlx::PgPool) {
        let group = pgtest::group(&pool, "tokyo").await;
        let id = pgtest::node(&pool, "n1", 1, None).await;
        let repo = pgtest::repo(pool);
        let absent = Uuid::new_v4();

        assert!(repo.set_node_group(id, Some(group)).await.expect("group"));
        assert!(!repo
            .set_node_group(absent, Some(group))
            .await
            .expect("group"));
        assert!(repo.set_node_pool(id, Some("edge")).await.expect("pool"));
        assert!(!repo
            .set_node_pool(absent, Some("edge"))
            .await
            .expect("pool"));

        let node = repo.get_node(id).await.expect("read").expect("the node");
        assert_eq!(node.pool.as_deref(), Some("edge"));
        // The folder is not a column on the node the API returns, so it is read where it lives.
        assert_eq!(
            repo.nodes_in_groups(&[group]).await.expect("in group"),
            vec![id]
        );
    }

    /// Placing a node sets its folder and its order, and both readers agree afterwards.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn placing_a_node_is_visible_to_both_order_readers(pool: sqlx::PgPool) {
        let group = pgtest::group(&pool, "osaka").await;
        let first = pgtest::node(&pool, "a", 1, None).await;
        let second = pgtest::node(&pool, "b", 2, None).await;
        let repo = pgtest::repo(pool);

        assert!(repo.place_node(second, Some(group), 20.0).await.expect("b"));
        assert!(repo.place_node(first, Some(group), 10.0).await.expect("a"));

        let ordered = repo
            .ordered_nodes_in_group(Some(group))
            .await
            .expect("ordered");
        assert_eq!(
            ordered.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![first, second],
            "the group is not returned in sort order"
        );
        let orders = repo
            .node_sort_orders(&[first, second])
            .await
            .expect("orders");
        assert_eq!(orders.get(&first).copied(), Some(10.0));
        assert_eq!(orders.get(&second).copied(), Some(20.0));
    }

    /// A pre-validated row at `addr`, for the import tests below.
    fn new_node<'a>(name: &'a str, addr: &str) -> NewNode<'a> {
        NewNode {
            name,
            address: addr.parse().expect("address"),
            profile: None,
            credential: None,
            vendor: None,
            model: None,
            sys_descr: None,
            group: None,
        }
    }

    /// Importing the same sweep twice creates each address **once**, and says what it skipped.
    ///
    /// 🚨 This test used to assert the opposite — four rows — and said so in its doc: ADR-115
    /// decision 3 pinned the duplicate rather than deciding what to do about it. ADR-139 decided. The
    /// cost it names is still the reason: the event and flow address book (ADR-245) is keyed by
    /// address and an inventory address is matched first-row-wins, so of two
    /// nodes at one address one is silently never attributed a syslog line or a flow.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn importing_the_same_addresses_twice_creates_them_once(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let rows = vec![
            new_node("imported-1", "10.9.0.1"),
            new_node("imported-2", "10.9.0.2"),
        ];
        let first = repo.import_nodes(&rows).await.expect("first");
        assert_eq!(first.created, 2);
        assert!(first.skipped.is_empty(), "{first:?}");
        assert_eq!(pgtest::rows(&pool, "nodes").await, 2);

        let second = repo.import_nodes(&rows).await.expect("second");
        assert_eq!(second.created, 0);
        assert_eq!(second.skipped, vec![0, 1], "both rows, by position");
        assert_eq!(pgtest::rows(&pool, "nodes").await, 2, "nothing duplicated");
        assert_eq!(repo.managed_addresses().await.expect("rows").len(), 2);
    }

    /// A URL or DNS monitor at an address does not stop the device there from being imported —
    /// both store a resolved address — while a device node at an address does (ADR-139 decision 1).
    ///
    /// Both directions, so a predicate that refused everything, or nothing, cannot pass.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_url_or_dns_monitor_at_an_address_does_not_block_the_device(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let ip = |s: &str| s.parse::<IpAddr>().expect("address");
        let page = pgtest::node_at(&pool, "web-page", ip("10.9.4.1"), None).await;
        sqlx::query("INSERT INTO url_checks (node_id, url) VALUES ($1, 'https://10.9.4.1/')")
            .bind(page)
            .execute(&pool)
            .await
            .expect("url check");
        let resolver = pgtest::node_at(&pool, "resolver", ip("10.9.4.2"), None).await;
        sqlx::query(
            "INSERT INTO dns_checks (node_id, name, resolver_ip) \
             VALUES ($1, 'example.com', '10.9.4.2')",
        )
        .bind(resolver)
        .execute(&pool)
        .await
        .expect("dns check");
        pgtest::node_at(&pool, "switch", ip("10.9.4.3"), None).await;

        let seen = repo
            .device_nodes_at(&[ip("10.9.4.1"), ip("10.9.4.2"), ip("10.9.4.3")], None)
            .await
            .expect("read");
        let names: Vec<&str> = seen.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["switch"], "only the device node counts");

        let outcome = repo
            .import_nodes(&[
                new_node("router", "10.9.4.1"),
                new_node("dns-box", "10.9.4.2"),
                new_node("switch-again", "10.9.4.3"),
            ])
            .await
            .expect("import");
        assert_eq!(outcome.created, 2, "{outcome:?}");
        assert_eq!(outcome.skipped, vec![2]);
    }

    /// An import lands after everything already in each destination — nodes and sub-folders alike
    /// (ADR-162) — and in batch order, with each destination keeping its own sequence when the
    /// batch interleaves two of them. The base is read once per destination, not once per row.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_import_continues_each_destinations_order_after_what_is_there(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let a = pgtest::group(&pool, "site-a").await;
        let b = pgtest::group(&pool, "site-b").await;
        let sub = pgtest::group(&pool, "site-a-floor").await;
        sqlx::query("UPDATE node_groups SET parent_id = $1, sort_order = 7 WHERE id = $2")
            .bind(a)
            .bind(sub)
            .execute(&pool)
            .await
            .expect("sub-folder");
        let there = pgtest::node(&pool, "already-there", 1, Some(a)).await;
        sqlx::query("UPDATE nodes SET sort_order = 5 WHERE id = $1")
            .bind(there)
            .execute(&pool)
            .await
            .expect("order");
        let into = |name: &'static str, addr: &str, group: Uuid| NewNode {
            group: Some(group),
            ..new_node(name, addr)
        };
        repo.import_nodes(&[
            into("a-1", "10.9.5.1", a),
            into("b-1", "10.9.5.2", b),
            into("a-2", "10.9.5.3", a),
            into("b-2", "10.9.5.4", b),
        ])
        .await
        .expect("import");
        let order = |name: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, f64>("SELECT sort_order FROM nodes WHERE name = $1")
                    .bind(name)
                    .fetch_one(&pool)
                    .await
                    .expect("row")
            }
        };
        assert_eq!(
            order("a-1").await,
            8.0,
            "after the sub-folder at 7, not the node at 5"
        );
        assert_eq!(order("a-2").await, 9.0);
        assert_eq!(order("b-1").await, 1.0, "an empty folder starts at 1");
        assert_eq!(order("b-2").await, 2.0);
    }

    /// One batch naming an address twice lands it once — the second row meets the node the first
    /// row has just created, which is the same fact as meeting one that was there before the call.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_batch_naming_one_address_twice_creates_it_once(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let outcome = repo
            .import_nodes(&[
                new_node("twin-1", "10.9.1.1"),
                new_node("other", "10.9.1.2"),
                new_node("twin-2", "10.9.1.1"),
            ])
            .await
            .expect("import");
        assert_eq!(outcome.created, 2);
        assert_eq!(outcome.skipped, vec![2], "the third row, not the first");
        let names: Vec<String> =
            sqlx::query_scalar("SELECT name FROM nodes WHERE address = '10.9.1.1'::inet")
                .fetch_all(&pool)
                .await
                .expect("names");
        assert_eq!(names, vec!["twin-1".to_owned()], "the first row wins");
    }

    /// Two imports of one address racing each other leave one row: the existing-address read and
    /// the insert sit under one advisory lock.
    ///
    /// ⚠️ This passes when the lock works *and* when the two happen not to overlap. It cannot fail
    /// for a lock that is present; what it guards against is the lock being removed, which leaves
    /// both reads seeing the address free often enough to trip it across the loop.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn two_imports_of_one_address_at_once_leave_one_row(pool: sqlx::PgPool) {
        for i in 0..20u8 {
            let addr = format!("10.9.2.{i}");
            let a = pgtest::repo(pool.clone());
            let b = pgtest::repo(pool.clone());
            let (addr_a, addr_b) = (addr.clone(), addr.clone());
            let ta = tokio::spawn(async move {
                a.import_nodes(&[new_node("racer-a", &addr_a)])
                    .await
                    .expect("a")
            });
            let tb = tokio::spawn(async move {
                b.import_nodes(&[new_node("racer-b", &addr_b)])
                    .await
                    .expect("b")
            });
            let (oa, ob) = (ta.await.expect("join a"), tb.await.expect("join b"));
            assert_eq!(oa.created + ob.created, 1, "round {i}: {oa:?} {ob:?}");
            let at: i64 = sqlx::query_scalar("SELECT count(*) FROM nodes WHERE address = $1::inet")
                .bind(&addr)
                .fetch_one(&pool)
                .await
                .expect("count");
            assert_eq!(at, 1, "round {i}");
        }
    }

    /// The scope is projected onto each match, never used to drop one (ADR-139 decision 3).
    ///
    /// A node in a folder the caller cannot see — including one at the tree root, which no scoped
    /// caller sees — still comes back, marked invisible, so the import can refuse its address. Both
    /// sides are asserted: a query that returned nothing would satisfy "hides the other folder".
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn device_nodes_at_marks_what_the_scope_can_see(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let mine = pgtest::group(&pool, "mine").await;
        let theirs = pgtest::group(&pool, "theirs").await;
        let ip = |s: &str| s.parse::<IpAddr>().expect("address");
        let in_mine = pgtest::node_at(&pool, "in-mine", ip("10.9.3.1"), Some(mine)).await;
        pgtest::node_at(&pool, "in-theirs", ip("10.9.3.2"), Some(theirs)).await;
        pgtest::node_at(&pool, "at-root", ip("10.9.3.3"), None).await;
        pgtest::node_at(&pool, "dup-a", ip("10.9.3.4"), Some(mine)).await;
        pgtest::node_at(&pool, "dup-b", ip("10.9.3.4"), Some(mine)).await;
        let asked = [
            ip("10.9.3.1"),
            ip("10.9.3.2"),
            ip("10.9.3.3"),
            ip("10.9.3.4"),
            ip("10.9.3.9"),
        ];

        let scoped = repo
            .device_nodes_at(&asked, Some(&[mine]))
            .await
            .expect("scoped");
        let view: Vec<(&str, bool)> = scoped
            .iter()
            .map(|m| (m.name.as_str(), m.visible))
            .collect();
        assert_eq!(
            view,
            vec![
                ("at-root", false),
                ("dup-a", true),
                ("dup-b", true),
                ("in-mine", true),
                ("in-theirs", false),
            ],
            "every device at an asked address, ordered by name; nothing at 10.9.3.9"
        );
        assert_eq!(
            scoped.iter().find(|m| m.name == "in-mine").map(|m| m.id),
            Some(in_mine)
        );

        let all = repo.device_nodes_at(&asked, None).await.expect("all");
        assert_eq!(all.len(), 5);
        assert!(
            all.iter().all(|m| m.visible),
            "unrestricted sees everything"
        );

        assert!(repo
            .device_nodes_at(&[], None)
            .await
            .expect("empty")
            .is_empty());
    }

    /// Deleting reports whether it removed anything, and the row is gone afterwards.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn deleting_a_node_removes_it_once(pool: sqlx::PgPool) {
        let id = pgtest::node(&pool, "doomed", 1, None).await;
        let repo = pgtest::repo(pool.clone());
        assert!(repo.delete_node(id).await.expect("first"));
        assert!(
            !repo.delete_node(id).await.expect("second"),
            "a second delete claimed to have removed the same row"
        );
        assert!(repo.get_node(id).await.expect("read").is_none());
        assert_eq!(pgtest::rows(&pool, "nodes").await, 0);
    }

    /// The name search matches a substring, honours its cap, and stays inside the caller's scope.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_name_search_is_capped_and_scoped(pool: sqlx::PgPool) {
        let mine = pgtest::group(&pool, "mine").await;
        let theirs = pgtest::group(&pool, "theirs").await;
        pgtest::node(&pool, "edge-router-1", 1, Some(mine)).await;
        pgtest::node(&pool, "edge-router-2", 2, Some(mine)).await;
        pgtest::node(&pool, "edge-router-3", 3, Some(theirs)).await;
        let repo = pgtest::repo(pool);

        let all = repo
            .node_ids_by_name_like(None, "edge-router", 10)
            .await
            .expect("search");
        assert_eq!(all.len(), 3);
        let capped = repo
            .node_ids_by_name_like(None, "edge-router", 2)
            .await
            .expect("search");
        assert_eq!(capped.len(), 2, "the cap was not applied");
        let scoped = repo
            .node_ids_by_name_like(Some(&[mine]), "edge-router", 10)
            .await
            .expect("search");
        assert_eq!(scoped.len(), 2, "the scope did not narrow the search");
        assert!(repo
            .node_ids_by_name_like(None, "no-such-name", 10)
            .await
            .expect("search")
            .is_empty());
    }

    /// The id→name lookup answers only for nodes the caller may see.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_name_lookup_answers_only_inside_the_scope(pool: sqlx::PgPool) {
        let mine = pgtest::group(&pool, "mine").await;
        let theirs = pgtest::group(&pool, "theirs").await;
        let a = pgtest::node(&pool, "visible", 1, Some(mine)).await;
        let b = pgtest::node(&pool, "hidden", 2, Some(theirs)).await;
        let repo = pgtest::repo(pool);

        let unrestricted = repo.node_names(None, &[a, b]).await.expect("names");
        assert_eq!(unrestricted.len(), 2);

        let scoped = repo
            .node_names(Some(&[mine]), &[a, b])
            .await
            .expect("names");
        assert_eq!(scoped.get(&a).map(String::as_str), Some("visible"));
        assert!(
            !scoped.contains_key(&b),
            "a name outside the caller's scope was resolved"
        );
    }

    /// The name lookup that carries the folder answers each node's own folder, `None` for an
    /// ungrouped one, and nothing outside the scope.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_name_and_folder_lookup_answers_each_nodes_folder(pool: sqlx::PgPool) {
        let mine = pgtest::group(&pool, "mine").await;
        let theirs = pgtest::group(&pool, "theirs").await;
        let a = pgtest::node(&pool, "filed", 1, Some(mine)).await;
        let b = pgtest::node(&pool, "loose", 2, None).await;
        let c = pgtest::node(&pool, "hidden", 3, Some(theirs)).await;
        let repo = pgtest::repo(pool);

        let all = repo
            .node_names_and_groups(None, &[a, b, c])
            .await
            .expect("names");
        assert_eq!(all.get(&a), Some(&("filed".to_string(), Some(mine))));
        assert_eq!(all.get(&b), Some(&("loose".to_string(), None)));
        assert_eq!(all.get(&c), Some(&("hidden".to_string(), Some(theirs))));

        let scoped = repo
            .node_names_and_groups(Some(&[mine]), &[a, b, c])
            .await
            .expect("names");
        assert_eq!(
            scoped.len(),
            1,
            "a node outside the caller's scope was answered"
        );
        assert!(scoped.contains_key(&a));
    }

    /// The address book's first half carries the address the node was created with, and the two
    /// columns its pool is resolved from (ADR-245).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_managed_addresses_carry_the_address_and_the_pool_inputs(pool: sqlx::PgPool) {
        let folder = pgtest::group(&pool, "Tokyo").await;
        let id = pgtest::node(&pool, "mapped", 42, Some(folder)).await;
        sqlx::query("UPDATE nodes SET pool = 'tokyo' WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .expect("pool");
        let repo = pgtest::repo(pool);
        let rows = repo.managed_addresses().await.expect("rows");
        assert_eq!(
            rows,
            vec![crate::repo::ManagedAddress {
                node: id,
                address: "10.0.0.42".parse::<IpAddr>().expect("address"),
                pool: Some("tokyo".to_owned()),
                group: Some(folder),
            }]
        );
    }

    /// A batch lands in the order it was given, appended after what is already there.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_batch_move_appends_in_the_order_it_was_given(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        let a = pgtest::node(&pool, "a", 1, None).await;
        let b = pgtest::node(&pool, "b", 2, None).await;
        let c = pgtest::node(&pool, "c", 3, None).await;

        let (requested, moved) = repo
            .set_node_group_batch(&[c, a, b], Some(dest), None)
            .await
            .expect("move");
        assert_eq!((requested, moved), (3, 3));

        let order = repo.node_sort_orders(&[a, b, c]).await.expect("orders");
        let of = |id: uuid::Uuid| *order.get(&id).expect("an order");
        assert!(
            of(c) < of(a) && of(a) < of(b),
            "input order was not preserved: {order:?}"
        );
    }

    /// 🚨 The base excludes the nodes being moved.
    ///
    /// A node already sitting in the destination must not raise the base with its own value —
    /// which is invisible in any test that starts from an empty destination, and is why the
    /// single-node writer beside this one carries `AND id <> $1`.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_already_in_the_destination_does_not_push_the_batch_past_itself(
        pool: sqlx::PgPool,
    ) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        let sitting = pgtest::node(&pool, "sitting", 1, Some(dest)).await;
        let a = pgtest::node(&pool, "a", 2, None).await;

        // Move both — the one already there, and one from outside.
        repo.set_node_group_batch(&[sitting, a], Some(dest), None)
            .await
            .expect("move");

        let order = repo.node_sort_orders(&[sitting, a]).await.expect("orders");
        let of = |id: uuid::Uuid| *order.get(&id).expect("an order");
        assert!(
            of(sitting) < of(a),
            "the batch did not land in its own order: {order:?}"
        );
        assert!(
            of(a) <= 2.0,
            "the base counted a node that was itself moving, so the batch landed at {}",
            of(a)
        );
    }

    /// A stale id is not an error: it simply does not move, and both counts say so.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_batch_reports_how_many_of_the_named_nodes_it_actually_moved(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        let a = pgtest::node(&pool, "a", 1, None).await;
        let gone = uuid::Uuid::new_v4();

        let (requested, moved) = repo
            .set_node_group_batch(&[a, gone], Some(dest), None)
            .await
            .expect("move");
        assert_eq!(requested, 2, "both ids were asked for");
        assert_eq!(moved, 1, "only one of them exists");
    }

    /// A repeated id is one node, not two rows out of `WITH ORDINALITY`.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_repeated_id_is_moved_once(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        let a = pgtest::node(&pool, "a", 1, None).await;

        let (requested, moved) = repo
            .set_node_group_batch(&[a, a, a], Some(dest), None)
            .await
            .expect("move");
        assert_eq!((requested, moved), (1, 1), "the id was counted three times");
    }

    /// The scope narrows which nodes may move, not which folder they may reach.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_batch_move_leaves_nodes_outside_the_scope_where_they_are(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let mine = pgtest::group(&pool, "Mine").await;
        let theirs = pgtest::group(&pool, "Theirs").await;
        let dest = pgtest::group(&pool, "Tokyo").await;
        let ours = pgtest::node(&pool, "ours", 1, Some(mine)).await;
        let hidden = pgtest::node(&pool, "hidden", 2, Some(theirs)).await;

        let (requested, moved) = repo
            .set_node_group_batch(&[ours, hidden], Some(dest), Some(&[mine, dest]))
            .await
            .expect("move");
        assert_eq!((requested, moved), (2, 1), "the scope did not hold");
        let still = repo
            .get_node(hidden)
            .await
            .expect("read")
            .expect("the node");
        assert_eq!(
            still.group.map(|g| g.0),
            Some(theirs),
            "an out-of-scope node was moved"
        );
    }

    /// 🚨 **The batch lands where it was dropped, in its own order** (ADR-124 Inc.8).
    ///
    /// The property the append-only writer beside this one cannot express: three nodes dropped
    /// before a sibling sit between that sibling and the one above it, keeping the order the
    /// operator checked them in.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_placed_batch_lands_between_the_anchor_and_its_neighbour(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        // Two nodes already filed, with a gap between them to land in.
        let top = pgtest::node(&pool, "top", 1, Some(dest)).await;
        let bottom = pgtest::node(&pool, "bottom", 2, Some(dest)).await;
        repo.place_node(top, Some(dest), 1.0).await.expect("top");
        repo.place_node(bottom, Some(dest), 2.0)
            .await
            .expect("bottom");
        let c = pgtest::node(&pool, "c", 3, None).await;
        let a = pgtest::node(&pool, "a", 4, None).await;

        let (requested, moved) = repo
            .place_node_batch(&[c, a], Some(dest), Some(bottom), None, None)
            .await
            .expect("place");
        assert_eq!((requested, moved), (2, 2));

        let order = repo
            .node_sort_orders(&[top, bottom, c, a])
            .await
            .expect("orders");
        let of = |id: uuid::Uuid| *order.get(&id).expect("an order");
        assert!(
            of(top) < of(c) && of(c) < of(a) && of(a) < of(bottom),
            "the batch did not land inside the gap, in its own order: {order:?}"
        );
    }

    /// An anchor that is not in the destination appends, rather than refusing.
    ///
    /// The row can have been deleted between the page load and the drop, and the single-node
    /// placement writer has always appended in that case rather than answering 404.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_placed_batch_with_a_stale_anchor_appends(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        let sitting = pgtest::node(&pool, "sitting", 1, Some(dest)).await;
        repo.place_node(sitting, Some(dest), 5.0)
            .await
            .expect("sitting");
        let a = pgtest::node(&pool, "a", 2, None).await;

        repo.place_node_batch(
            &[a],
            Some(dest),
            Some(uuid::Uuid::new_v4()), // never existed
            None,
            None,
        )
        .await
        .expect("place");

        let order = repo.node_sort_orders(&[sitting, a]).await.expect("orders");
        let of = |id: uuid::Uuid| *order.get(&id).expect("an order");
        assert!(
            of(a) > of(sitting),
            "a stale anchor did not append: {order:?}"
        );
    }

    /// 🚨 The scope predicate is `$4` here and `$3` in the appending writer, and nothing checks a
    /// bind position. A test passing `None` for the scope short-circuits that argument entirely,
    /// so it has to be exercised with a real filter or a swapped bind would ship green.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_placed_batch_leaves_nodes_outside_the_scope_where_they_are(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let mine = pgtest::group(&pool, "Mine").await;
        let theirs = pgtest::group(&pool, "Theirs").await;
        let dest = pgtest::group(&pool, "Tokyo").await;
        let anchor = pgtest::node(&pool, "anchor", 1, Some(dest)).await;
        let ours = pgtest::node(&pool, "ours", 2, Some(mine)).await;
        let hidden = pgtest::node(&pool, "hidden", 3, Some(theirs)).await;

        let (requested, moved) = repo
            .place_node_batch(
                &[ours, hidden],
                Some(dest),
                Some(anchor),
                None,
                Some(&[mine, dest]),
            )
            .await
            .expect("place");
        assert_eq!((requested, moved), (2, 1), "the scope did not hold");
        let still = repo
            .get_node(hidden)
            .await
            .expect("read")
            .expect("the node");
        assert_eq!(
            still.group.map(|g| g.0),
            Some(theirs),
            "an out-of-scope node was moved"
        );
    }

    /// An empty batch is a no-op, and does not go near the database.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_empty_placed_batch_moves_nothing(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        assert_eq!(
            repo.place_node_batch(&[], Some(dest), None, None, None)
                .await
                .expect("place"),
            (0, 0)
        );
    }

    /// An empty batch is a no-op, and does not go near the database.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_empty_batch_moves_nothing(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        let dest = pgtest::group(&pool, "Tokyo").await;
        assert_eq!(
            repo.set_node_group_batch(&[], Some(dest), None)
                .await
                .expect("move"),
            (0, 0)
        );
    }

    /// 🚨 **The batch read must return exactly what the single reads return** (ADR-125).
    /// `list_nodes_in_groups` is a second implementation of `list_nodes_in_group` — a different
    /// `ORDER BY`, and since ADR-133 the single read is itself two statements (`IS NULL` for the
    /// bucket, `= $2` for a named folder, so the planner can use `nodes_group_idx` for both). That
    /// is now **three** spellings of one question, written so the tree can ask about a viewport in
    /// one round trip and still ask about the bucket. Three implementations is a mirror, and a
    /// mirror needs the test that fails when they drift (`extensibility.md` §2). Nothing else would
    /// notice: all three return a plausible list of nodes.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_batch_read_returns_what_the_single_reads_return(pool: sqlx::PgPool) {
        let tokyo = pgtest::group(&pool, "Tokyo").await;
        let osaka = pgtest::group(&pool, "Osaka").await;
        let empty = pgtest::group(&pool, "Empty").await;
        let a = pgtest::node(&pool, "a", 1, Some(tokyo)).await;
        let b = pgtest::node(&pool, "b", 2, Some(tokyo)).await;
        let c = pgtest::node(&pool, "c", 1, Some(osaka)).await;
        let ungrouped = pgtest::node(&pool, "z", 1, None).await;
        let repo = pgtest::repo(pool);

        let ids = |v: Vec<OrderedNode>| {
            v.into_iter()
                .map(|o| o.node.id.as_uuid())
                .collect::<Vec<_>>()
        };
        let one = |g| {
            let repo = &repo;
            async move {
                ids(repo
                    .list_nodes_in_group(None, Some(g), 100)
                    .await
                    .expect("one"))
            }
        };

        // Folder by folder, then the same three folders in one call.
        assert_eq!(one(tokyo).await, vec![a, b]);
        assert_eq!(one(osaka).await, vec![c]);
        assert_eq!(one(empty).await, Vec::<Uuid>::new());
        let batched = ids(repo
            .list_nodes_in_groups(None, &[tokyo, osaka, empty], 100)
            .await
            .expect("batch"));
        let mut expected = vec![a, b, c];
        expected.sort();
        let mut got = batched.clone();
        got.sort();
        assert_eq!(got, expected, "the batch must cover exactly the same rows");

        // ⚠️ The empty folder contributes nothing and is indistinguishable in the ROWS from a
        // folder that was never asked about — which is why the API echoes `answered` rather than
        // letting a caller infer coverage from what came back.
        assert_eq!(batched.len(), 3);

        // The ungrouped bucket is NOT reachable through the batch form: `= ANY` cannot match NULL,
        // and that is the whole reason `list_nodes_in_group` keeps a statement of its own for it
        // (`group_id IS NULL` since ADR-133 — index-usable, unlike `IS NOT DISTINCT FROM`).
        assert!(!batched.contains(&ungrouped));
        assert_eq!(
            ids(repo
                .list_nodes_in_group(None, None, 100)
                .await
                .expect("ungrouped")),
            vec![ungrouped]
        );

        // An empty id list asks nothing and touches no database.
        assert!(repo
            .list_nodes_in_groups(None, &[], 100)
            .await
            .expect("empty")
            .is_empty());
    }

    /// 🚨 **Both by-group reads carry each row's `sort_order` back** (ADR-133).
    ///
    /// They have always ordered by it and never returned it, so the API asked a second query for
    /// the order of the rows it had just read. Projecting it is only safe if the value that arrives
    /// is the STORED one — a projection that silently returned the default `0` would look correct
    /// (every row present, plausible order) and would flatten the operator's manual ordering the
    /// moment anything re-sorted client-side.
    ///
    /// ⚠️ The three spellings are checked against each other here too: the bucket (`IS NULL`), a
    /// named folder (`= $2`) and the batch (`= ANY`) must agree about the same rows.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn both_by_group_reads_return_the_stored_sort_order(pool: sqlx::PgPool) {
        let tokyo = pgtest::group(&pool, "Tokyo").await;
        let a = pgtest::node(&pool, "a", 1, Some(tokyo)).await;
        let b = pgtest::node(&pool, "b", 2, Some(tokyo)).await;
        let loose = pgtest::node(&pool, "z", 3, None).await;
        let repo = pgtest::repo(pool);

        // Deliberately not 0, and deliberately fractional: `sort_order` is a `DOUBLE PRECISION`
        // that drag-reorder bisects, so a run of integers would not notice a column read as an int.
        repo.place_node(b, Some(tokyo), 1.5).await.expect("place b");
        repo.place_node(a, Some(tokyo), 2.5).await.expect("place a");
        repo.place_node(loose, None, 7.25).await.expect("place z");

        let named = repo
            .list_nodes_in_group(None, Some(tokyo), 100)
            .await
            .expect("named folder");
        assert_eq!(
            named
                .iter()
                .map(|o| (o.node.id.as_uuid(), o.sort_order))
                .collect::<Vec<_>>(),
            vec![(b, 1.5), (a, 2.5)],
            "the named-folder read returns the stored order, in it"
        );

        let batched = repo
            .list_nodes_in_groups(None, &[tokyo], 100)
            .await
            .expect("batch");
        assert_eq!(
            batched
                .iter()
                .map(|o| (o.node.id.as_uuid(), o.sort_order))
                .collect::<Vec<_>>(),
            vec![(b, 1.5), (a, 2.5)],
            "and the batch form agrees with it, row for row"
        );

        // The bucket takes the third statement (`group_id IS NULL`), so it needs its own case.
        let bucket = repo
            .list_nodes_in_group(None, None, 100)
            .await
            .expect("ungrouped");
        assert_eq!(
            bucket
                .iter()
                .map(|o| (o.node.id.as_uuid(), o.sort_order))
                .collect::<Vec<_>>(),
            vec![(loose, 7.25)],
            "the ungrouped bucket carries it too"
        );
    }

    /// A scoped caller cannot widen their view by batching. The scope predicate rides alongside the
    /// group filter in both forms, and this is the direction that fails open if it ever stops.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_batch_read_refuses_a_group_outside_the_scope(pool: sqlx::PgPool) {
        let mine = pgtest::group(&pool, "Mine").await;
        let theirs = pgtest::group(&pool, "Theirs").await;
        let ours = pgtest::node(&pool, "ours", 1, Some(mine)).await;
        let _hidden = pgtest::node(&pool, "hidden", 1, Some(theirs)).await;
        let repo = pgtest::repo(pool);

        let scope = [mine];
        let got = repo
            .list_nodes_in_groups(Some(&scope), &[mine, theirs], 100)
            .await
            .expect("scoped batch");
        assert_eq!(
            got.into_iter()
                .map(|o| o.node.id.as_uuid())
                .collect::<Vec<_>>(),
            vec![ours],
            "asking about a folder outside the scope must not return its nodes"
        );
    }

    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_nodes_profile_category_is_read_and_a_node_without_one_is_absent(pool: sqlx::PgPool) {
        let routed = pgtest::node(&pool, "rt-01", 1, None).await;
        let bare = pgtest::node(&pool, "sw-01", 2, None).await;
        let repo = pgtest::repo(pool.clone());
        let profile = repo
            .create_profile("Edge routers", "router", None, None)
            .await
            .expect("profile");
        sqlx::query("UPDATE nodes SET profile_id = $2 WHERE id = $1")
            .bind(routed)
            .bind(profile)
            .execute(&pool)
            .await
            .expect("bind the profile");
        let got = repo
            .profile_categories(&[routed, bare])
            .await
            .expect("read");
        assert_eq!(
            got.get(&routed),
            Some(&yagra_common::ProfileCategory::Router)
        );
        assert!(!got.contains_key(&bare), "a node with no profile is absent");
        assert!(repo
            .profile_categories(&[])
            .await
            .expect("empty")
            .is_empty());
    }
}
