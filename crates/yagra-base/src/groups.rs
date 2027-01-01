// SPDX-License-Identifier: AGPL-3.0-only
//! Hierarchical node groups (the inventory folder tree).
//!
//! A group has a [`GroupType`] (rendered with its own icon in the UI) and an optional parent,
//! forming a tree. Nodes reference a group via `nodes.group_id` (see [`crate::repo`]). This
//! module owns group CRUD; node↔group assignment lives on [`crate::repo::NodeRepo`].
//!
//! **Delete takes the whole subtree** (ADR-174): [`GroupRepo::delete`] removes the folder, every
//! folder under it and every node filed in any of them, in one transaction. Re-parenting a group
//! guards against cycles via [`would_create_cycle`].

use crate::repo::scope_predicate;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use uuid::Uuid;

// The folder ids a Meraki organization and its networks are filed under. They live here, not in
// `meraki/`, because the folder tree reads them to mark which folders an integration keeps, and
// this module may name nothing above the database layer (ADR-202 Inc.5).
/// Fixed namespace for deriving stable (idempotent) Meraki group ids via UUIDv5, so re-import /
/// re-sync never duplicates the org→network group tree.
const MERAKI_GROUP_NS: Uuid = Uuid::from_u128(0x6d65_7261_6b69_0000_0000_0000_0000_0001);

/// The deterministic HostTree root group id for an org (so create + import agree).
#[must_use]
pub fn org_group_id(org_uuid: Uuid) -> Uuid {
    Uuid::new_v5(&MERAKI_GROUP_NS, org_uuid.as_bytes())
}

/// The deterministic group id for a network within an org.
#[must_use]
pub fn network_group_id(org_uuid: Uuid, network_id: &str) -> Uuid {
    Uuid::new_v5(
        &MERAKI_GROUP_NS,
        format!("{org_uuid}:{network_id}").as_bytes(),
    )
}

/// Namespace of the folders a cloud organization's devices are filed under (ADR-299).
const CLOUD_GROUP_NS: Uuid = Uuid::from_u128(0x636c_6f75_642d_666f_6c64_6572_0000_0001);

/// The folder of a cloud organization, by its `cloud_orgs` id.
#[must_use]
pub fn cloud_org_group_id(org: Uuid) -> Uuid {
    Uuid::new_v5(&CLOUD_GROUP_NS, org.as_bytes())
}

/// The folder of one site of a cloud organization.
#[must_use]
pub fn cloud_site_group_id(org: Uuid, site_id: &str) -> Uuid {
    Uuid::new_v5(&CLOUD_GROUP_NS, format!("{org}:{site_id}").as_bytes())
}

/// Longest ancestor chain any group walk will follow before giving up.
///
/// `node_groups.parent_id` is a self-FK with no cycle constraint — [`would_create_cycle`] guards
/// the three endpoints that can set a parent, but `GroupRepo::delete`'s re-parenting does not
/// re-check — so every upward walk is bounded by this *and* a visited set. A real folder tree is
/// nowhere near this deep. Lives here rather than beside either caller because the bound is a
/// property of the group tree, not of what is being inherited along it.
pub const MAX_GROUP_DEPTH: usize = 64;

/// The kind of a group — drives the icon and is purely organizational (not a polling concept).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupType {
    /// A physical site / location.
    Site,
    /// A geographic region (a set of sites).
    Region,
    /// A class of device (routers, switches, firewalls, …).
    DeviceType,
    /// A logical service the nodes deliver.
    Service,
    /// A generic folder with no special meaning.
    Generic,
}

impl GroupType {
    /// Every group type, for the type picker.
    pub const ALL: [GroupType; 5] = [
        GroupType::Site,
        GroupType::Region,
        GroupType::DeviceType,
        GroupType::Service,
        GroupType::Generic,
    ];

    /// Stable snake_case key (matches the serde representation and the stored value).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            GroupType::Site => "site",
            GroupType::Region => "region",
            GroupType::DeviceType => "device_type",
            GroupType::Service => "service",
            GroupType::Generic => "generic",
        }
    }

    /// Parse a stored/edge key back into a type (validation at the API edge).
    #[must_use]
    pub fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.key() == s)
    }
}

/// Which way a "sort this folder's children by name" command orders them (ADR-130).
///
/// Two spellings and they must not drift: [`SortDirection::sql`] is the SQL keyword spliced into
/// the `ORDER BY`, and the serde tag is what the API edge parses out of the request body. A test
/// below pins both, because they are produced by different mechanisms and nothing else compares
/// them (`testing.md`, "an enum's token and its serde tag").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    /// A → Z.
    Asc,
    /// Z → A.
    Desc,
}

impl SortDirection {
    /// Every direction, so the agreement test iterates rather than naming them — a third variant
    /// is then covered without anyone remembering to extend the test.
    #[cfg(any(test, feature = "test-util"))]
    pub const ALL: [SortDirection; 2] = [SortDirection::Asc, SortDirection::Desc];

    /// The SQL keyword.
    ///
    /// 🚨 **This is the only thing that reaches the statement.** The request body's string is
    /// parsed into this enum at the API edge and then dropped; nothing operator-supplied is ever
    /// interpolated into SQL (`security.md`).
    #[must_use]
    pub const fn sql(self) -> &'static str {
        match self {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        }
    }
}

/// One group row returned by the API. `group_type` is the snake_case key.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct GroupSummary {
    pub id: Uuid,
    pub name: String,
    pub group_type: String,
    pub parent_id: Option<Uuid>,
    /// Manual order within the parent scope (the UI sorts siblings by this, then by name).
    pub sort_order: f64,
    /// The group's own geo coordinates, as stored (both set ⇒ drawn as a pin). A descendant
    /// folder normally leaves these null and inherits — see the `effective_*` pair below.
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// Where this group sits on the map after inheritance: its own coordinates, else the nearest
    /// ancestor's, else null. Computed on every read; never stored.
    ///
    /// **These do not add a pin.** A group is drawn on the map only when `geo_source` is `own`;
    /// for every other group this says which pin its nodes are counted at (`geo_group`).
    // Resolved by `resolve_group_geo`, which is also where the "why" lives.
    pub effective_latitude: Option<f64>,
    pub effective_longitude: Option<f64>,
    /// Whether the effective position is the group's own, inherited from an ancestor, or absent.
    pub geo_source: GeoSource,
    /// The group that supplied the effective position: this group when `geo_source` is `own`, the
    /// ancestor it inherited from when `inherited`, null when `unset`. This is the pin the group's
    /// nodes belong to, so a client never has to walk the folder tree itself.
    pub geo_group: Option<Uuid>,
    /// Poll-pool this folder assigns to its nodes (ADR-009/020, migration 0054). `null` ⇒ inherit
    /// from the nearest ancestor that sets one, else the default pool. A node's own `pool` still
    /// wins — see `poolres`.
    pub pool: Option<String>,
    /// Labels stored **on this folder** (ADR-135 inc. 2, migration 0110). Every folder and node
    /// beneath it carries them too — see `effective_tags`.
    pub tags: Vec<String>,
    /// Labels this folder refuses to inherit from its own ancestors. Shown in full, including
    /// entries naming a label nothing currently supplies: an exclusion that cannot be seen cannot
    /// be undone.
    pub tags_excluded: Vec<String>,
    /// This folder's labels **plus every ancestor's, minus its exclusions** — what it effectively
    /// carries, and therefore what everything beneath it inherits. Resolved on every read and
    /// never stored, the same call `effective_latitude`/`effective_longitude` above make and for
    /// the same reason.
    ///
    /// 🚨 **Shipped resolved on the row, following geo rather than pool.** `pool` is *not*
    /// resolved here, and the cost of that is visible: `web/src/lib/pool.ts` has to re-walk the
    /// folder tree client-side, carrying a warning that it is only safe for form previews. A
    /// client walk is also wrong for a group-scoped caller, whose breadcrumb ancestors arrive as
    /// names with their content cleared.
    ///
    /// There is deliberately no `tag_source` beside this: unlike a pin or a pool, a label has no
    /// single supplier, and the one question a screen asks — *which of these are mine* — is
    /// `effective_tags` minus `tags`, on the row, with no walk.
    pub effective_tags: Vec<String>,
    /// The IP prefixes in use at this folder (ADR-100 decision 10, migration 0104). Empty for a
    /// folder nothing has attached one to, which is every folder in a deployment with no NetBox.
    ///
    /// 🚨 **Empty also means "you may not see them".** `api::groups::visible_groups`
    /// clears this on a row a scoped caller receives only as a breadcrumb ancestor: such a row is
    /// listed so the tree has a spine, and handing over the subnet layout of a site whose
    /// membership the caller cannot see would be a leak the folder's *name* does not constitute.
    pub prefixes: Vec<GroupPrefix>,
    /// The operator's free-text note about this folder, or null (ADR-239, migration 0173). At most
    /// 2,000 characters, written by `PUT /api/v1/node-groups/{id}/notes`.
    ///
    /// 🚨 **Null also means "you may not see it"**, exactly as `prefixes` above: a breadcrumb
    /// ancestor a scoped caller receives only by name arrives with its note cleared.
    pub notes: Option<String>,
    /// The integration that made this folder and still keeps it, or `null` for one a person made
    /// (ADR-164 Inc.7). See [`GroupOrigin`] for what "still keeps" means.
    pub origin: Option<GroupOrigin>,
    /// True when NetBox made this folder and the last successful sync of its server did not see
    /// it: the site was deleted in NetBox, or it is no longer Active (ADR-100 decisions 5, 11,
    /// 12). The same comparison `NetboxRepo::count_missing` counts, so the folders marked are the
    /// folders counted. Nothing deletes a folder for it - a person decides.
    ///
    /// ➕ **Also set for a Yagra Census folder its source no longer lists** (ADR-286 decision 6);
    /// `origin` says which of the two. The name predates the second source and is kept, because
    /// renaming a response field breaks every API client for a word.
    pub netbox_missing: bool,
    /// The IANA time zone a person set on this folder, or null (ADR-226 decision 5).
    pub time_zone: Option<String>,
    /// The zone the NetBox Site this folder mirrors names, or null. It wins over `time_zone`
    /// whenever it is set, and the editor shows it read-only (ADR-226 decision 6).
    pub netbox_time_zone: Option<String>,
    /// The zone this folder's nodes are judged in after inheritance: its own (NetBox's first,
    /// then a person's), else the nearest ancestor's, else null for the deployment's default.
    /// Resolved on every read, never stored - the same call the effective position makes.
    pub effective_time_zone: Option<String>,
    /// Where an alert about this folder's nodes goes right now, under the routing rules that reach
    /// it (ADR-262 decision 9), or null when it goes to no channel (ADR-252). Judged by core on
    /// every read; this crate only carries it. Null on an ancestor a scoped caller receives only
    /// by name.
    pub delivery: Option<DeliveryNow>,
}

/// Where an alert goes right now, and until when (ADR-252; since ADR-262 decision 9 judged from
/// the routing rules' own hours).
///
/// Only the server judges it: the WebUI lays the instants out in the site's zone and never reads a
/// rule itself, so the screen and the notifier cannot disagree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DeliveryNow {
    /// True: an alert goes out now, to `channels`. False: it is held until `opens_at`.
    pub open: bool,
    /// While open, the instant where it goes changes; null when that is not within a week.
    pub closes_at: Option<chrono::DateTime<chrono::Utc>>,
    /// While held, the instant a rule opens again; null while open.
    pub opens_at: Option<chrono::DateTime<chrono::Utc>>,
    /// While open, the names of the channels it goes to, by name; empty while held.
    pub channels: Vec<String>,
    /// While open, whether those are the catch-all's channels, because no rule that matches is
    /// open.
    pub catch_all: bool,
}

/// A folder's own zone: NetBox's when it names one, else the one a person set (ADR-226 decision 6).
#[must_use]
pub fn own_time_zone(time_zone: Option<&str>, netbox_time_zone: Option<&str>) -> Option<String> {
    netbox_time_zone
        .filter(|z| !z.is_empty())
        .or(time_zone.filter(|z| !z.is_empty()))
        .map(str::to_owned)
}

/// Fill every row's `effective_time_zone` from its own zone or its nearest ancestor's (ADR-226).
///
/// The zone twin of [`resolve_group_geo`], over the same walk.
pub fn resolve_group_time_zone(groups: &mut [GroupSummary]) {
    let resolved = resolve_nearest_ancestor(groups.iter().map(|g| {
        (
            g.id,
            g.parent_id,
            own_time_zone(g.time_zone.as_deref(), g.netbox_time_zone.as_deref()),
        )
    }));
    for g in groups.iter_mut() {
        g.effective_time_zone = resolved.get(&g.id).map(|(zone, _)| zone.clone());
    }
}

/// Which integration a folder belongs to (ADR-164 Inc.7).
///
/// Not decoration. An integration's folder behaves differently from one an operator made: a
/// Meraki organization's tree is **deleted with the organization**, and a NetBox or Yagra Census
/// folder is renamed and re-parented by the next sync whatever was typed over it. A tree that draws both kinds the
/// same leaves that to be found out.
///
/// It says who keeps the folder **now**. Forgetting a NetBox or Census server leaves its folders behind as
/// ordinary ones (ADR-100 decision 5), and they lose the mark with the server — nothing will
/// rename them again.
///
/// No `as_str()`: the serde tag is the only spelling, and the WebUI's `GROUP_ORIGINS` mirrors it
/// (pinned by a test below and by `i18nEnumKeys.test.ts` on the other side).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupOrigin {
    /// A Meraki organization's own folder, or one of its network folders.
    Meraki,
    /// A Region or Site folder a NetBox sync created.
    Netbox,
    /// A folder a Yagra Census sync created, or a NetBox one it was re-linked to (ADR-286).
    Census,
    /// The folder of a cloud-managed organization, or of one of its sites (ADR-299).
    Cloud,
}

impl GroupOrigin {
    /// Every origin, so the token test iterates rather than naming them.
    #[cfg(any(test, feature = "test-util"))]
    pub const ALL: [GroupOrigin; 4] = [
        GroupOrigin::Meraki,
        GroupOrigin::Netbox,
        GroupOrigin::Census,
        GroupOrigin::Cloud,
    ];
}

/// Who put a prefix row on a folder (ADR-131 decision 9).
///
/// This is not decoration: it decides what the editor may offer. A row a NetBox or Yagra Census sync owns is
/// listed read-only — `PUT /node-groups/{id}/prefixes` deliberately cannot touch it — so a UI
/// that could not tell the two apart would draw a remove button that does nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrefixSource {
    /// Typed by an operator here (no `netbox_server_id` and no `census_server_id`).
    Manual,
    /// Written by a NetBox or Yagra Census sync, and swept by it when the source stops mentioning
    /// it (ADR-286 decision 7).
    Sync,
}

/// One IP prefix attached to a folder.
///
/// Three fields, and the third was added under the rule the original two were chosen by
/// (ADR-131 decision 9). NetBox's prefix rows also carry `status`, `vrf`, `is_pool`, `role` and a
/// tenant, and none of them has a reader here — the bar for a field is a real reader, not
/// availability. `source` cleared that bar when two appeared at once: the range editor must not
/// offer to delete a row it cannot delete, and the folder detail pane says where a range came
/// from. It costs one column on a SELECT `attach_prefixes` already runs.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct GroupPrefix {
    /// Canonical CIDR, e.g. `"192.168.1.0/24"`. PostgreSQL's `cidr` type rendered as text, so the
    /// mask is always present — unlike `inet`, where a host address would print bare.
    pub prefix: String,
    /// NetBox's description of the range ("Matsuyama LAN"), or what the operator typed, or empty.
    pub description: String,
    /// Whether an operator typed this row or a sync wrote it.
    pub source: PrefixSource,
}

/// One "this thing's address falls inside this folder's range" hit (ADR-124, generalised by
/// ADR-131).
///
/// Already narrowed to the longest prefix that contains the address, so two rows for the same
/// key mean two *different folders* claim it equally well — the ambiguous case, which is
/// reported and never resolved automatically.
///
/// `K` is what the caller asked about: a `Uuid` when the subject is an existing node
/// ([`GroupRepo::match_prefixes`]), an `IpAddr` when it is an address that is not a node yet
/// ([`GroupRepo::match_address_prefixes`]). The two queries differ in what they join against and
/// in how far the scope reaches; everything downstream of them is identical, which is why
/// [`fold_prefix_matches`] is written once rather than twice.
#[derive(Debug, Clone)]
pub struct PrefixHit<K> {
    pub key: K,
    pub group: Uuid,
    /// The range that matched, for showing the operator *why* this folder was proposed.
    pub prefix: String,
}

/// The three answers a prefix match can give about one key.
///
/// 🚨 **Three, not two.** "No folder's range covers this" and "two folders claim it equally well"
/// both end with the caller falling back to whatever it had planned — but they are different
/// facts about the deployment, and folding them loses the one that is actionable: an ambiguous
/// address means two folders have overlapping ranges configured, which is a thing to go and fix.
#[derive(Debug, Clone, Default)]
pub struct PrefixFold<K> {
    /// Exactly one folder claims this key, with the range that did it.
    pub matched: Vec<(K, Uuid, String)>,
    /// Two or more folders claim it at the same prefix length. Never resolved here.
    pub ambiguous: Vec<(K, Vec<Uuid>)>,
    /// No folder's range contains it.
    pub unmatched: Vec<K>,
}

/// Fold the flat longest-prefix hits into the three answers above.
///
/// Pure, so the part that decides *meaning* is testable without a database. The SQL decides which
/// rows come back; this decides whether one folder claims a key or two do, and that boundary is
/// where a mistake would file a device into a site nobody chose.
///
/// ⚠️ Rows must arrive **ordered by key then group**, so a duplicate folder (one folder carrying
/// two ranges that both contain the address at the same length — impossible for a canonical CIDR,
/// but not worth trusting) collapses with `dedup` before the count is read. Both queries that
/// feed this carry that `ORDER BY`; a third one owes it too.
///
/// ⚠️ A key the caller listed twice is answered once. A key the query dropped — because the scope
/// refused it, or because nothing matched — is `unmatched`, and those two are deliberately
/// indistinguishable here: fail-closed, and the caller reports both the same way.
#[must_use]
pub fn fold_prefix_matches<K>(requested: &[K], hits: Vec<PrefixHit<K>>) -> PrefixFold<K>
where
    K: Copy + Eq + std::hash::Hash,
{
    let mut by_key: HashMap<K, Vec<PrefixHit<K>>> = HashMap::new();
    for h in hits {
        by_key.entry(h.key).or_default().push(h);
    }
    let mut fold = PrefixFold {
        matched: Vec::new(),
        ambiguous: Vec::new(),
        unmatched: Vec::new(),
    };
    let mut seen = HashSet::new();
    for key in requested {
        if !seen.insert(*key) {
            continue;
        }
        let Some(rows) = by_key.remove(key) else {
            fold.unmatched.push(*key);
            continue;
        };
        let mut groups: Vec<Uuid> = rows.iter().map(|h| h.group).collect();
        groups.dedup();
        if groups.len() == 1 {
            fold.matched
                .push((*key, rows[0].group, rows[0].prefix.clone()));
        } else {
            fold.ambiguous.push((*key, groups));
        }
    }
    fold
}

/// Take the nodes [`GroupRepo::nodes_in_place`] found out of a node match before it is folded, so
/// a node already where it belongs is neither proposed, nor ambiguous, nor unmatched (ADR-176
/// decision 2). Returns what is left to ask about, and its hits.
#[must_use]
pub fn without_in_place(
    requested: &[Uuid],
    hits: Vec<PrefixHit<Uuid>>,
    in_place: &HashSet<Uuid>,
) -> (Vec<Uuid>, Vec<PrefixHit<Uuid>>) {
    (
        requested
            .iter()
            .copied()
            .filter(|id| !in_place.contains(id))
            .collect(),
        hits.into_iter()
            .filter(|h| !in_place.contains(&h.key))
            .collect(),
    )
}

/// The gap a drop lands in: the order values on either side of it, within `siblings` — the
/// destination scope's current items, ordered ascending and **not** including whatever is moving.
/// `before`/`after` name the drop target (at most one is set); if neither matches a sibling the
/// drop appends, which is the gap after the last one.
fn placement_gap(
    siblings: &[(Uuid, f64)],
    before: Option<Uuid>,
    after: Option<Uuid>,
) -> (Option<f64>, Option<f64>) {
    let pos = |id: Uuid| siblings.iter().position(|(s, _)| *s == id);
    if let Some(i) = before.and_then(pos) {
        (i.checked_sub(1).map(|j| siblings[j].1), Some(siblings[i].1))
    } else if let Some(i) = after.and_then(pos) {
        (Some(siblings[i].1), siblings.get(i + 1).map(|(_, o)| *o))
    } else {
        (siblings.last().map(|(_, o)| *o), None)
    }
}

/// The new sort_order for an item dropped into `siblings` — the destination scope's current
/// items, ordered ascending and **not** including the moving item. `before`/`after` name the
/// drop target (at most one is set); if neither matches a sibling the item is appended after the
/// last one. Pure so the placement maths is unit-tested without a database.
#[must_use]
pub fn placement_order(siblings: &[(Uuid, f64)], before: Option<Uuid>, after: Option<Uuid>) -> f64 {
    // One item is a batch of one, so there is one answer to where a drop lands (ADR-124 Inc.8).
    placement_orders(siblings, before, after, 1)[0]
}

/// The new sort_orders for **`n` items dropped together**, in the order they are to appear.
///
/// The same gap [`placement_order`] finds, divided into `n + 1` steps so every item lands inside
/// it and their relative order is the one the caller passed. At an edge the step is 1.0, matching
/// the integer spacing migration 0015 seeded and the `MAX + 1` an append writes.
///
/// 🚨 **This is what a multi-node drag needed and did not have** (ADR-124 Inc.4 decision C): with only
/// the single-item form, dropping three nodes between two rows had to append them instead, so the
/// same gesture answered differently at one node and at three. Calling the single form `n` times
/// would give all `n` the *same* order, because none of them is in `siblings`.
///
/// ⚠️ The gap shrinks by `1 / (n + 1)` each time a batch lands in the same place, the same way the
/// single form halves it. Seeded integer spacing keeps a long run well inside `f64` precision.
///
/// `n == 0` returns empty — the caller has nothing to place.
#[must_use]
pub fn placement_orders(
    siblings: &[(Uuid, f64)],
    before: Option<Uuid>,
    after: Option<Uuid>,
    n: usize,
) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    let steps = n as f64 + 1.0;
    match placement_gap(siblings, before, after) {
        // Inside the list: divide the gap evenly, so the batch keeps its own order between them.
        (Some(p), Some(next)) => (1..=n).map(|k| p + (next - p) * k as f64 / steps).collect(),
        // Past the end: integer spacing, which is what an append has always written.
        (Some(p), None) => (1..=n).map(|k| p + k as f64).collect(),
        // Before the first: integer spacing below it, landing the last item just under `next`.
        (None, Some(next)) => (1..=n).map(|k| next - (steps - k as f64)).collect(),
        // An empty scope: start at 0 and count up, matching a freshly seeded list.
        (None, None) => (0..n).map(|k| k as f64).collect(),
    }
}

/// The `(id, sort_order)` of **everything** directly under `parent` — its sub-folders *and* its
/// member nodes — ordered the way the tree renders them. `None` is the top level.
///
/// 🚨 **This is the one answer to "what is a sibling" (ADR-162).** `sort_order` has always meant
/// "where this row sits among its siblings", and `node_groups.parent_id` / `nodes.group_id` name
/// the same parent — what kept folders and nodes apart was the renderer walking two lists in turn.
/// Now that they are one list, a placement computed over half of it lands in a gap that is not
/// there: [`placement_orders`] divides the space between two *adjacent* rows, so if the row the
/// operator dropped next to is not adjacent in the real order, the value it returns is somewhere
/// else. Reading one table is how "the write returned 204 and nothing moved" happens.
///
/// A free function rather than a method on either repository because both need it and neither owns
/// it: `GroupRepo` would be reaching into `nodes`, `NodeRepo` into `node_groups`. It lives beside
/// [`placement_order`] so "which list" and "where in the list" are read together.
///
/// ⚠️ **Deliberately not scope-filtered**, exactly as `NodeRepo::ordered_nodes_in_group` is not:
/// this feeds arithmetic, and dropping rows a caller may not *see* would compute a position among
/// a list that does not exist. Nothing here reaches a response — the placement endpoints answer
/// 204 with no body — so no id is disclosed.
///
/// ⚠️ The ordering must stay `sort_order, name, id`: it is the third implementation of the tree's
/// order, after `GroupRepo::list`'s `ORDER BY` and the browser's `byOrder`
/// (`web/src/lib/nodeTree.ts`).
pub async fn ordered_tree_siblings(
    pool: &PgPool,
    parent: Option<Uuid>,
) -> anyhow::Result<Vec<(Uuid, f64)>> {
    let rows = sqlx::query(
        "SELECT id, sort_order FROM ( \
           SELECT id, sort_order, name FROM node_groups \
             WHERE parent_id IS NOT DISTINCT FROM $1::uuid \
           UNION ALL \
           SELECT id, sort_order, name FROM nodes \
             WHERE group_id IS NOT DISTINCT FROM $1::uuid \
         ) t ORDER BY sort_order, name, id",
    )
    .bind(parent)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| Ok((row.try_get("id")?, row.try_get("sort_order")?)))
        .collect()
}

/// The `MAX(sort_order)` of a scope — folders and nodes counted **together** (ADR-162).
///
/// The caller adds its own step (`+ 1` for a single append, `+ t.ord` for a batch), so this
/// returns the base rather than the next value. `scope_bind` is the bind position holding the
/// scope id (`NULL` ⇒ top level) and is read twice; `node_filter` is an extra predicate for the
/// `nodes` half, used by the movers to exclude the rows they are moving (`" AND id <> $1"`).
/// Pass `""` when nothing is moving.
///
/// 🚨 **Every append has to read both tables.** After migration 0122 a scope is one integer
/// sequence with the folders first, so a max taken over `node_groups` alone lands a new folder
/// *on top of* the first node's value — a tie, which the browser then breaks by name. The folder
/// appears in the middle of the list and the operator has no way to tell why. The same the other
/// way round: a node appended against `nodes` alone in a scope that holds only folders starts at
/// 1 and lands above every one of them.
///
/// A SQL fragment rather than a number so the append stays inside one statement: reading the max
/// and then inserting would let a concurrent append take the same value.
///
/// ⚠️ Nothing an operator typed reaches this — both arguments are `&'static str` written at the
/// call sites (`security.md`).
#[must_use]
pub fn append_base_sql(scope_bind: &str, node_filter: &str) -> String {
    format!(
        "(SELECT COALESCE(MAX(sort_order), 0) FROM ( \
           SELECT sort_order FROM node_groups \
             WHERE parent_id IS NOT DISTINCT FROM {scope_bind}::uuid \
           UNION ALL \
           SELECT sort_order FROM nodes \
             WHERE group_id IS NOT DISTINCT FROM {scope_bind}::uuid{node_filter} \
         ) t)"
    )
}

/// Whether re-parenting `moving` under `new_parent` would create a cycle, given the current
/// `(id, parent_id)` edges. A group cannot become its own ancestor (or its own parent). Pure so
/// it can be unit-tested without a database; the API calls it before persisting a move.
#[must_use]
pub fn would_create_cycle(
    edges: &[(Uuid, Option<Uuid>)],
    moving: Uuid,
    new_parent: Option<Uuid>,
) -> bool {
    let parent_of = |id: Uuid| edges.iter().find(|(e, _)| *e == id).and_then(|(_, p)| *p);
    let mut cur = new_parent;
    // Bound the walk by the edge count so malformed (already-cyclic) data can't loop forever.
    for _ in 0..=edges.len() {
        match cur {
            None => return false,
            Some(p) if p == moving => return true,
            Some(p) => cur = parent_of(p),
        }
    }
    true
}

/// The `root` group plus every group beneath it, via BFS over `(id, parent_id)` edges (the shape
/// [`GroupRepo::edges`] returns). Always includes `root`; a visited set bounds the walk so cyclic
/// or malformed data can't loop forever. Pure, so the subtree maths is unit-tested without a DB.
/// Used to resolve a Troubleshoot "group" scope to the group + all its descendant subgroups.
#[must_use]
pub fn group_subtree(edges: &[(Uuid, Option<Uuid>)], root: Uuid) -> Vec<Uuid> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(root);
    seen.insert(root);
    while let Some(cur) = queue.pop_front() {
        out.push(cur);
        for (id, parent) in edges {
            if *parent == Some(cur) && seen.insert(*id) {
                queue.push_back(*id);
            }
        }
    }
    out
}

/// The chain of groups **above** `start`, nearest parent first, over the same `(id, parent_id)`
/// edges [`group_subtree`] walks. Excludes `start` itself. A visited set bounds the walk so cyclic
/// or malformed data can't loop forever.
///
/// This is what keeps a group-scoped inventory tree from rendering as orphans: the WebUI builds the
/// forest from `parent_id`, so handing it a scoped subtree without the ancestors leaves every
/// visible root pointing at a parent that is not in the response. The ancestors are breadcrumb
/// only — they carry no membership, and being able to *name* the group above yours is not the same
/// as being able to see what is in it.
#[must_use]
pub fn group_ancestors(edges: &[(Uuid, Option<Uuid>)], start: Uuid) -> Vec<Uuid> {
    let parent_of = |id: Uuid| edges.iter().find(|(e, _)| *e == id).and_then(|(_, p)| *p);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(start);
    let mut cur = parent_of(start);
    while let Some(p) = cur {
        if !seen.insert(p) {
            break;
        }
        out.push(p);
        cur = parent_of(p);
    }
    out
}

/// For every group, the nearest group at-or-above it that carries a value — the shared engine
/// behind *both* inheritable folder attributes (poll pool, ADR-009/020; map coordinates).
///
/// `rows` are `(id, parent_id, own value)`; the result maps a group to the value it resolves to
/// **and the group that supplied it** (itself, when it carries its own). A group whose whole chain
/// is unset is absent from the map.
///
/// One upward walk per group with **path compression** — the answer is written back to every group
/// on the chain — so a resolved chain is walked once, not once per descendant. (Chains that resolve
/// to nothing aren't memoized, so an all-unset forest costs O(groups × depth); with hundreds of rows
/// and [`MAX_GROUP_DEPTH`] that is still trivial, and it keeps the map's meaning simple.) A cycle or
/// an over-deep chain resolves to "nothing inherited" and warns, rather than hanging.
///
/// **One walk, not one per attribute.** The cycle guard, the depth bound and the compression are
/// the parts that are easy to get subtly wrong, and a second copy would be the one that drifts —
/// so callers supply the payload and the fallback rule, never the traversal.
pub fn resolve_nearest_ancestor<T: Clone>(
    rows: impl IntoIterator<Item = (Uuid, Option<Uuid>, Option<T>)>,
) -> HashMap<Uuid, (T, Uuid)> {
    let own: HashMap<Uuid, (Option<Uuid>, Option<T>)> = rows
        .into_iter()
        .map(|(id, parent, value)| (id, (parent, value)))
        .collect();

    let mut resolved: HashMap<Uuid, (T, Uuid)> = HashMap::new();
    for &start in own.keys() {
        if resolved.contains_key(&start) {
            continue; // already answered as part of an earlier group's chain
        }
        // Walk up to the first group with a value (or a memoized answer), recording the path.
        let mut chain: Vec<Uuid> = Vec::new();
        let mut cur = Some(start);
        let mut answer: Option<(T, Uuid)> = None;
        let mut depth = 0usize;
        while let Some(id) = cur {
            if let Some(found) = resolved.get(&id) {
                answer = Some(found.clone());
                break;
            }
            if chain.contains(&id) || depth > MAX_GROUP_DEPTH {
                tracing::warn!(
                    group = %id,
                    "node group ancestry is cyclic or deeper than the supported bound — \
                     treating it as having nothing to inherit"
                );
                break;
            }
            let Some((parent, value)) = own.get(&id) else {
                break; // dangling parent_id: nothing more to inherit from
            };
            // Recorded before the value check so the supplying group is memoized too, not just
            // the descendants that inherit from it.
            chain.push(id);
            if let Some(v) = value {
                answer = Some((v.clone(), id));
                break;
            }
            cur = *parent;
            depth += 1;
        }
        // Path compression: every group we walked through shares the answer.
        if let Some(found) = answer {
            for id in chain {
                resolved.insert(id, found.clone());
            }
        }
    }
    resolved
}

/// One folder's label row as every reader of the folder tree sees it:
/// `(id, parent_id, labels added here, labels refused here)`.
///
/// An alias rather than the tuple spelled out, because it crosses four boundaries —
/// [`GroupRepo::tag_rows`], the `AlertConfigSources` seam, `tagres::TagResolver::build`
/// and [`accumulate_ancestor_labels`] — and a four-element tuple written four times is four places
/// to get the order wrong with no compiler help (the last two elements are the same type).
pub type LabelRow = (Uuid, Option<Uuid>, Vec<String>, Vec<String>);

/// For every group, the labels it and **every** ancestor supply, minus the ones each level
/// excludes — the accumulating twin of [`resolve_nearest_ancestor`] (ADR-135 inc. 2).
///
/// `rows` are `(id, parent_id, labels added here, labels refused here)`. The result maps every
/// group to the set it effectively carries, including groups whose whole chain is empty.
///
/// 🚨 **A second function rather than a flag on the first, and the reason is structural.**
/// [`resolve_nearest_ancestor`] stops walking at the first group carrying a value, and that stop
/// *is* "nearest wins" — there is no argument that makes one function also accumulate. What must
/// not be written twice is the part that is easy to get subtly wrong, so the cycle guard, the
/// [`MAX_GROUP_DEPTH`] bound and the memoization are written the same way here, and
/// `the_two_resolvers_disagree_about_a_farther_ancestor` runs both over one forest so the reason
/// two exist is executable rather than asserted in this comment.
///
/// **The fold at each level is `(what came from above − excluded here) ∪ added here`** — remove
/// first, add second. That ordering is what makes "exclude a label and also set it here" mean the
/// obvious thing instead of being a contradiction, and it is why a group cannot exclude its own
/// label (it would be re-added immediately; the way to drop one is to stop adding it).
///
/// Memoization is by **unwind** rather than path compression: every group on a chain resolves to a
/// *different* set, so the walk goes up to the first memoized ancestor and then fills back down,
/// which is one walk amortized per group. Every group is inserted **including the empty set** —
/// an all-empty forest is the state every deployment starts in, and skipping empties there would
/// re-walk every chain (the cost `resolve_nearest_ancestor`'s doc admits to).
///
/// 🚨 **A cycle or an over-deep chain keeps what was collected below it** and warns, rather than
/// degrading to "nothing inherited" the way pool resolution does. Deliberate: a label decides
/// which threshold rules and which maintenance windows apply to a node, so silently dropping a
/// site's labels because somebody made a loop three levels up is the *narrowing* failure ADR-080
/// names — while inventing labels nobody set would be the widening one. Keeping exactly what the
/// bounded walk saw does neither.
pub fn accumulate_ancestor_labels(
    rows: impl IntoIterator<Item = LabelRow>,
) -> HashMap<Uuid, BTreeSet<String>> {
    /// One row, keyed out of its id: the parent to walk to, and the two lists to fold.
    type Own = (Option<Uuid>, Vec<String>, Vec<String>);
    let own: HashMap<Uuid, Own> = rows
        .into_iter()
        .map(|(id, parent, add, remove)| (id, (parent, add, remove)))
        .collect();

    let mut resolved: HashMap<Uuid, BTreeSet<String>> = HashMap::new();
    for &start in own.keys() {
        if resolved.contains_key(&start) {
            continue; // already answered while unwinding an earlier group's chain
        }
        // Walk up, recording the path, until a memoized ancestor or the top.
        let mut chain: Vec<Uuid> = Vec::new();
        let mut seen: HashSet<Uuid> = HashSet::new();
        let mut acc: BTreeSet<String> = BTreeSet::new();
        let mut cur = Some(start);
        let mut depth = 0usize;
        while let Some(id) = cur {
            if let Some(found) = resolved.get(&id) {
                acc = found.clone();
                break;
            }
            if !seen.insert(id) || depth > MAX_GROUP_DEPTH {
                tracing::warn!(
                    group = %id,
                    "node group ancestry is cyclic or deeper than the supported bound — \
                     resolving labels from the part of the chain already walked"
                );
                break;
            }
            let Some((parent, _, _)) = own.get(&id) else {
                break; // dangling parent_id: nothing more to inherit from
            };
            chain.push(id);
            cur = *parent;
            depth += 1;
        }
        // Shallowest first, so each group sees everything above it before its own turn.
        for id in chain.into_iter().rev() {
            if let Some((_, add, remove)) = own.get(&id) {
                for r in remove {
                    acc.remove(r);
                }
                acc.extend(add.iter().cloned());
            }
            resolved.insert(id, acc.clone());
        }
    }
    resolved
}

/// Where a group's effective map position came from.
// The geo twin of `poolres::PoolSource`, minus a node level (nodes have no coordinates)
// and minus a default (there is no implicit place on Earth).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GeoSource {
    /// The group carries its own coordinates and is drawn as a pin.
    Own,
    /// Inherited from the nearest ancestor that carries coordinates, named by `geo_group`. The
    /// group is not drawn as its own pin; its nodes are counted at that ancestor's.
    Inherited,
    /// Neither this group nor any ancestor is placed — it is not on the map.
    Unset,
}

/// Fill every row's effective coordinates from the nearest ancestor that carries them.
///
/// **This is the whole of "geo inheritance", and it deliberately does not create pins.** A pin is
/// drawn for a group that carries its *own* coordinates; inheritance means a descendant resolves
/// *to* that pin, so its nodes are counted there. Placing a pin per inheriting group would draw
/// thirty exactly-overlapping pins for thirty racks in one building and hide the site behind them.
///
/// The map therefore has the same number of pins before and after this runs — what changes is what
/// each pin counts, from "the folder's direct members" to "everything that resolves here". That is
/// the substance: a site pin whose nodes all live in rack sub-folders showed nothing at all before.
///
/// Pure (the resolution rule is unit-tested without a database) and resolved on read rather than
/// materialized, for the reason threshold and pool inheritance are (ADR-013): a stored copy goes
/// stale the moment a parent is edited or a folder is moved.
pub fn resolve_group_geo(groups: &mut [GroupSummary]) {
    let resolved = resolve_nearest_ancestor(
        groups
            .iter()
            .map(|g| (g.id, g.parent_id, coords_of(g.latitude, g.longitude))),
    );
    for g in groups.iter_mut() {
        match resolved.get(&g.id) {
            Some(((lat, lon), from)) => {
                g.effective_latitude = Some(*lat);
                g.effective_longitude = Some(*lon);
                g.geo_group = Some(*from);
                g.geo_source = if *from == g.id {
                    GeoSource::Own
                } else {
                    GeoSource::Inherited
                };
            }
            None => {
                g.effective_latitude = None;
                g.effective_longitude = None;
                g.geo_group = None;
                g.geo_source = GeoSource::Unset;
            }
        }
    }
}

/// Fill every row's `effective_tags` from its own labels plus every ancestor's (ADR-135 inc. 2).
///
/// The label twin of [`resolve_group_geo`], and it follows that one rather than `pool` on purpose:
/// resolving here means every client gets the answer on the row and none of them has to walk the
/// folder tree. `pool` did not, and `web/src/lib/pool.ts` is the cost — a second implementation of
/// the inheritance rule, in another language, that is only safe for form previews.
///
/// Pure, and resolved on read rather than materialized, for the same reason: a stored copy goes
/// stale the moment a parent is edited or a folder is moved.
pub fn resolve_group_tags(groups: &mut [GroupSummary]) {
    let resolved = accumulate_ancestor_labels(
        groups
            .iter()
            .map(|g| (g.id, g.parent_id, g.tags.clone(), g.tags_excluded.clone())),
    );
    for g in groups.iter_mut() {
        g.effective_tags = resolved
            .get(&g.id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
    }
}

/// Mark each folder an integration keeps (ADR-164 Inc.7). Each set is the ids of the folders one
/// owns; every other row is left `None`.
///
/// 🚨 **By id, never by ancestry.** "Anything under a Meraki organization's folder" is the obvious
/// rule and it is wrong: an operator can make a folder of their own in there, and it would be
/// marked as something the integration made — and, by implication, will look after.
pub fn resolve_group_origin(
    groups: &mut [GroupSummary],
    meraki: &std::collections::HashSet<Uuid>,
    netbox: &std::collections::HashSet<Uuid>,
    census: &std::collections::HashSet<Uuid>,
    cloud: &std::collections::HashSet<Uuid>,
) {
    for g in groups.iter_mut() {
        g.origin = if meraki.contains(&g.id) {
            Some(GroupOrigin::Meraki)
        } else if netbox.contains(&g.id) {
            Some(GroupOrigin::Netbox)
        } else if census.contains(&g.id) {
            Some(GroupOrigin::Census)
        } else if cloud.contains(&g.id) {
            Some(GroupOrigin::Cloud)
        } else {
            None
        };
    }
}

/// A placement is both coordinates or neither — a row with only one is unplaced, not half-placed.
/// The write path (`PUT /node-groups/{id}/geo`) sets and clears them together, so a lone value is
/// legacy or hand-edited data; treating it as placed would put a pin on the prime meridian.
fn coords_of(lat: Option<f64>, lon: Option<f64>) -> Option<(f64, f64)> {
    match (lat, lon) {
        // NaN/±inf would project to nowhere and poison the fit-to-view bounds for every other pin.
        (Some(la), Some(lo)) if la.is_finite() && lo.is_finite() => Some((la, lo)),
        _ => None,
    }
}

/// The `(id, parent_id)` edge list of the folder tree, shared out of [`GroupRepo::cached_edges`].
pub type GroupEdges = std::sync::Arc<Vec<(Uuid, Option<Uuid>)>>;

/// PostgreSQL-backed group store.
pub struct GroupRepo {
    pool: PgPool,
    /// [`Self::cached_edges`]' copy of the tree and the config generation it was read at.
    ///
    /// 🚨 **Here, beside the pool it was read from — not in a `static`.** It used to be one per
    /// process in `api/scope.rs`, keyed by the generation alone, so two stores over two databases
    /// shared it. Production has one database and never noticed; the test suite, where every
    /// `#[sqlx::test]` gets its own database and runs in parallel, did: a test whose generation
    /// happened to match another's resolved a scoped token against the *other* test's tree and
    /// answered 404 for a folder it had just made. Six flash-verify runs lost a test that way
    /// (memory `edge-cache-flakes-parallel-db-tests`).
    edge_cache: std::sync::Mutex<Option<(u64, GroupEdges)>>,
}

/// One folder's place in the tree: what [`GroupRepo::folder_tree`] answers.
#[derive(Debug, Clone)]
pub struct FolderNode {
    pub id: Uuid,
    pub name: String,
    pub group_type: String,
    pub parent_id: Option<Uuid>,
}

impl GroupRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            edge_cache: std::sync::Mutex::new(None),
        }
    }

    /// All groups (the UI builds the tree from the flat list). Ordered by the manual sort_order
    /// within each parent scope, then name — the same order the tree renders.
    ///
    /// Geo inheritance is resolved here rather than by the caller, so there is exactly one place
    /// that answers "where is this folder on the map" — see [`resolve_group_geo`]. It needs the
    /// whole table, which is precisely what this query already returns.
    pub async fn list(&self) -> anyhow::Result<Vec<GroupSummary>> {
        let rows = sqlx::query(
            "SELECT id, name, group_type, parent_id, sort_order, latitude, longitude, pool, \
                    tags, tags_excluded, time_zone, netbox_time_zone, notes \
             FROM node_groups ORDER BY sort_order, name, id",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut groups: Vec<GroupSummary> = rows
            .into_iter()
            .map(|row| {
                Ok(GroupSummary {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    group_type: row.try_get("group_type")?,
                    parent_id: row.try_get("parent_id")?,
                    sort_order: row.try_get("sort_order")?,
                    latitude: row.try_get("latitude")?,
                    longitude: row.try_get("longitude")?,
                    // Overwritten wholesale by `resolve_group_geo` below; the row carries no
                    // stored answer for these.
                    effective_latitude: None,
                    effective_longitude: None,
                    geo_source: GeoSource::Unset,
                    geo_group: None,
                    pool: row.try_get("pool")?,
                    tags: row.try_get("tags")?,
                    tags_excluded: row.try_get("tags_excluded")?,
                    // Overwritten wholesale by `resolve_group_tags` below, like the geo pair.
                    effective_tags: Vec::new(),
                    // Filled from the second query below: one round trip for the whole tree
                    // rather than a lateral join, because most deployments have no rows here at
                    // all and the empty answer is then a single index-less scan of nothing.
                    prefixes: Vec::new(),
                    notes: row.try_get("notes")?,
                    // Filled by `attach_origin` below, both of them.
                    origin: None,
                    netbox_missing: false,
                    time_zone: row.try_get("time_zone")?,
                    netbox_time_zone: row.try_get("netbox_time_zone")?,
                    // Overwritten wholesale by `resolve_group_time_zone` below.
                    effective_time_zone: None,
                    // Core's to fill (ADR-252): the schedules are not this crate's.
                    delivery: None,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        resolve_group_geo(&mut groups);
        resolve_group_tags(&mut groups);
        resolve_group_time_zone(&mut groups);
        self.attach_prefixes(&mut groups).await?;
        self.attach_origin(&mut groups).await?;
        Ok(groups)
    }

    /// Every folder's place in the tree and nothing else (ADR-292 decision 3).
    ///
    /// For the readers that only walk the tree: [`Self::list`] also reads every IP range and every
    /// integration's folders, thousands of rows on a large deployment. In no particular order.
    pub async fn folder_tree(&self) -> anyhow::Result<Vec<FolderNode>> {
        let rows = sqlx::query("SELECT id, name, group_type, parent_id FROM node_groups")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(FolderNode {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    group_type: row.try_get("group_type")?,
                    parent_id: row.try_get("parent_id")?,
                })
            })
            .collect()
    }

    /// Fold "which integration keeps this folder" into an already-built group list (ADR-164 Inc.7).
    ///
    /// NetBox and Yagra Census record their folders (`netbox_groups.group_id`,
    /// `census_groups.group_id`). Meraki does not and does not need
    /// to: its folder ids are **derived** — [`org_group_id`] from the organization,
    /// [`network_group_id`] from the organization and the network — so the set is
    /// computed from the two tables that already exist rather than stored in a third that an
    /// import would have to keep in step. A network whose folder was never made (every device in
    /// it was filed by IP range) yields an id no row has, which marks nothing.
    ///
    /// A cloud organization's folders are derived the same way ([`cloud_org_group_id`]).
    ///
    /// One statement for all of them: this runs on every read of the folder tree, and a deployment
    /// with none of them — most of them — pays one scan of a few empty tables.
    async fn attach_origin(&self, groups: &mut [GroupSummary]) -> anyhow::Result<()> {
        let rows = sqlx::query(
            "SELECT 'netbox' AS source, g.group_id, NULL::uuid AS org, NULL::text AS network, \
                    (s.last_sync_at IS NOT NULL AND g.last_seen_at < s.last_sync_at) AS missing \
               FROM netbox_groups g JOIN netbox_servers s ON s.id = g.server_id \
             UNION ALL \
             SELECT 'census', g.group_id, NULL::uuid, NULL::text, \
                    (s.last_sync_at IS NOT NULL AND g.last_seen_at < s.last_sync_at) \
               FROM census_groups g JOIN census_servers s ON s.id = g.server_id \
             UNION ALL \
             SELECT 'meraki_org', group_id, id, NULL::text, false FROM meraki_orgs \
             UNION ALL \
             SELECT 'meraki_network', NULL::uuid, org_id, network_id, false \
               FROM meraki_org_networks \
             UNION ALL \
             SELECT 'cloud_org', NULL::uuid, id, NULL::text, false FROM cloud_orgs \
             UNION ALL \
             SELECT 'cloud_site', NULL::uuid, org_id, site_id, false FROM cloud_sites",
        )
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut meraki = std::collections::HashSet::new();
        let mut netbox = std::collections::HashSet::new();
        let mut census = std::collections::HashSet::new();
        let mut cloud = std::collections::HashSet::new();
        // The folders NetBox made and its last good sync did not see (ADR-100 decision 12). The
        // `missing` expression is `NetboxRepo::count_missing`'s, so the mark and the count agree.
        let mut netbox_missing = std::collections::HashSet::new();
        for row in rows {
            let source: String = row.try_get("source")?;
            let group: Option<Uuid> = row.try_get("group_id")?;
            let org: Option<Uuid> = row.try_get("org")?;
            let network: Option<String> = row.try_get("network")?;
            match (source.as_str(), org, network) {
                ("netbox", _, _) => {
                    if row.try_get::<bool, _>("missing")? {
                        netbox_missing.extend(group);
                    }
                    netbox.extend(group);
                }
                // Same mark, same comparison, for the second folder source (ADR-286 decision 6).
                ("census", _, _) => {
                    if row.try_get::<bool, _>("missing")? {
                        netbox_missing.extend(group);
                    }
                    census.extend(group);
                }
                // The stored pointer and the derived id are the same folder by construction. Both,
                // because the pointer goes NULL when the folder is deleted (`ON DELETE SET NULL`)
                // and the import that re-creates it at the derived id re-points it a moment later.
                ("meraki_org", Some(org), _) => {
                    meraki.extend(group);
                    meraki.insert(org_group_id(org));
                }
                ("meraki_network", Some(org), Some(network)) => {
                    meraki.insert(network_group_id(org, &network));
                }
                ("cloud_org", Some(org), _) => {
                    cloud.insert(cloud_org_group_id(org));
                }
                ("cloud_site", Some(org), Some(site)) => {
                    cloud.insert(cloud_site_group_id(org, &site));
                }
                _ => {}
            }
        }
        resolve_group_origin(groups, &meraki, &netbox, &census, &cloud);
        for g in groups.iter_mut() {
            g.netbox_missing = netbox_missing.contains(&g.id);
        }
        Ok(())
    }

    /// Fold `node_group_prefixes` into an already-built group list.
    ///
    /// ⚠️ `prefix::TEXT` — the column is `cidr`, and sqlx has no mapping for it without the
    /// `ipnetwork` feature. Casting in the query keeps that feature (and a crate) out of the
    /// build, and for `cidr` the text form is exactly what was stored: the mask is always
    /// rendered, so `192.168.1.0/24` round-trips. (`inet` would **add** a `/32` to a host
    /// address, which is the trap `dns_check.rs` records.)
    async fn attach_prefixes(&self, groups: &mut [GroupSummary]) -> anyhow::Result<()> {
        let rows = sqlx::query(
            "SELECT group_id, prefix::TEXT AS prefix, description, \
                    (netbox_server_id IS NULL AND census_server_id IS NULL) AS manual \
             FROM node_group_prefixes ORDER BY prefix",
        )
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut by_group: std::collections::HashMap<Uuid, Vec<GroupPrefix>> =
            std::collections::HashMap::new();
        for row in rows {
            let group_id: Uuid = row.try_get("group_id")?;
            // `IS NULL` is never itself NULL, so this is a plain bool rather than an Option.
            let manual: bool = row.try_get("manual")?;
            by_group.entry(group_id).or_default().push(GroupPrefix {
                prefix: row.try_get("prefix")?,
                description: row.try_get("description")?,
                source: if manual {
                    PrefixSource::Manual
                } else {
                    PrefixSource::Sync
                },
            });
        }
        for g in groups.iter_mut() {
            if let Some(v) = by_group.remove(&g.id) {
                g.prefixes = v;
            }
        }
        Ok(())
    }

    /// Which folder's IP range each of these nodes falls inside, narrowed to the **longest**
    /// prefix that contains the address (ADR-124 decision 5). A node with no hit is simply absent
    /// from the result; a node with two hits of the same length is **ambiguous** and appears
    /// twice, because choosing between two sites on the caller's behalf is exactly the decision
    /// this feature refuses to make.
    ///
    /// 🚨 **The containment test lives here, in PostgreSQL, and must not move into Rust.** Two
    /// reasons, and the second is the one that bites: there is no CIDR parser in this workspace
    /// (migration 0104 chose the `cidr` column type precisely so the *write* is the validation),
    /// and `api::groups::visible_groups` **clears `prefixes` on breadcrumb ancestors** —
    /// so a client computing this from the group list it was served would silently miss every
    /// range it was allowed to match against but not to read. `<<=` is the containment operator;
    /// an IPv4 address against an IPv6 prefix is simply `false`, never an error.
    ///
    /// `scope` is the caller's visible group ids (`None` ⇒ unrestricted), and it narrows
    /// **both sides**: the candidate folders, and the nodes themselves. Without the first, the
    /// reply would describe the subnet layout of sites the caller may not see — the leak
    /// `visible_groups` exists to prevent. Without the second, naming a node id would answer a
    /// question about a node the caller cannot read.
    ///
    /// ⚠️ A node the scope refuses is **absent from the result, exactly like one that matched
    /// nothing**. The caller reports it as unmatched. That is fail-closed and it is also the
    /// honest limit of this shape: the UI can only name nodes the tree already showed, so the
    /// case is unreachable from the product and unmeasured anywhere else.
    pub async fn match_prefixes(
        &self,
        nodes: &[Uuid],
        scope: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<PrefixHit<Uuid>>> {
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        let scope_bind: Option<Vec<Uuid>> = scope.map(<[Uuid]>::to_vec);
        // The longest match is a `rank()`, for the reason `match_address_prefixes` gives: the
        // correlated `MAX(masklen)` it replaced re-scanned every range once per candidate row
        // (ADR-131 Inc.2 decision 12). Ties share rank 1, so an ambiguity still comes back twice.
        let rows = sqlx::query(&format!(
            "WITH hits AS ( \
               SELECT n.id AS node_id, p.group_id, p.prefix, \
                      rank() OVER (PARTITION BY n.id \
                                   ORDER BY masklen(p.prefix) DESC) AS depth_rank \
               FROM nodes n \
               JOIN node_group_prefixes p ON n.address <<= p.prefix \
               WHERE n.id = ANY($1) \
                 AND {} \
                 AND {}) \
             SELECT node_id, group_id, prefix::TEXT AS prefix \
             FROM hits \
             WHERE depth_rank = 1 \
             ORDER BY node_id, group_id",
            scope_predicate(2, "n.group_id"),
            scope_predicate(2, "p.group_id"),
        ))
        .bind(nodes)
        .bind(&scope_bind)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(PrefixHit {
                    key: row.try_get::<Uuid, _>("node_id")?,
                    group: row.try_get("group_id")?,
                    prefix: row.try_get("prefix")?,
                })
            })
            .collect()
    }

    /// Which of `hits`' nodes **already sit where a match would put them** — in the claimed folder
    /// or anywhere beneath it (ADR-176 decision 2).
    ///
    /// Such a node is not a move. Counting it as one both inflated the proposal and, worse, pulled a
    /// node an operator had filed into a child folder with no range of its own back up into the
    /// parent that carries the range. For an ambiguous node, sitting under **any** of the tied
    /// folders counts: it is already in one of the sites that claim it, and choosing between them
    /// is the decision the preview refuses to make.
    ///
    /// The ancestor closure is built over `node_groups` once (hundreds of rows) and hash-joined, so
    /// the cost grows with the hits, not with hits × folders. `UNION` stops the walk on a cyclic
    /// parent chain, for the reason `delete_subtree` gives.
    pub async fn nodes_in_place(&self, hits: &[PrefixHit<Uuid>]) -> anyhow::Result<HashSet<Uuid>> {
        if hits.is_empty() {
            return Ok(HashSet::new());
        }
        let nodes: Vec<Uuid> = hits.iter().map(|h| h.key).collect();
        let groups: Vec<Uuid> = hits.iter().map(|h| h.group).collect();
        let rows: Vec<Uuid> = sqlx::query_scalar(
            "WITH RECURSIVE anc(gid, ancestor) AS ( \
               SELECT id, id FROM node_groups \
               UNION \
               SELECT a.gid, g.parent_id FROM anc a JOIN node_groups g ON g.id = a.ancestor \
               WHERE g.parent_id IS NOT NULL \
             ) \
             SELECT DISTINCT t.node \
             FROM unnest($1::uuid[], $2::uuid[]) AS t(node, grp) \
             JOIN nodes n ON n.id = t.node \
             JOIN anc ON anc.gid = n.group_id AND anc.ancestor = t.grp",
        )
        .bind(&nodes)
        .bind(&groups)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// Every node in `root`'s subtree, or in the whole inventory when `root` is `None`, that the
    /// caller may see — ordered by name, so a capped proposal is the same slice on every press
    /// (ADR-176 decision 3). Ungrouped nodes belong to the whole inventory and to no folder's subtree.
    pub async fn nodes_under(
        &self,
        root: Option<Uuid>,
        scope: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<Uuid>> {
        let scope_bind: Option<Vec<Uuid>> = scope.map(<[Uuid]>::to_vec);
        let ids = sqlx::query_scalar(&format!(
            "WITH RECURSIVE sub(id) AS ( \
               SELECT id FROM node_groups WHERE id = $1 \
               UNION \
               SELECT g.id FROM node_groups g JOIN sub ON g.parent_id = sub.id \
             ) \
             SELECT n.id FROM nodes n \
             WHERE ($1::uuid IS NULL OR n.group_id IN (SELECT id FROM sub)) \
               AND {} \
             ORDER BY n.name, n.id",
            scope_predicate(2, "n.group_id"),
        ))
        .bind(root)
        .bind(&scope_bind)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }

    /// Name and address of each node named, for a proposal the browser has no node list for
    /// (ADR-176). `host()` rather than `::TEXT`, which appends the netmask.
    pub async fn node_labels(&self, ids: &[Uuid]) -> anyhow::Result<Vec<(Uuid, String, String)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows =
            sqlx::query("SELECT id, name, host(address) AS address FROM nodes WHERE id = ANY($1)")
                .bind(ids)
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|r| Ok((r.try_get("id")?, r.try_get("name")?, r.try_get("address")?)))
            .collect()
    }

    /// The same question as [`GroupRepo::match_prefixes`], asked about **addresses that are not
    /// nodes yet** — the candidates a discovery sweep just found (ADR-131 decision 4).
    ///
    /// 🚨 **`$1` is `text[]`, not `inet[]`.** sqlx has no `inet` mapping without the `ipnetwork`
    /// feature, which this module keeps out of the build on purpose (see `attach_prefixes`). The
    /// cast happens in SQL, exactly as `NodeRepo::import_nodes` binds `$3::inet`.
    /// ⚠️ **Only ever hand this parsed addresses.** The caller takes `IpAddr`, so raw request text
    /// cannot reach the cast — a value that is not an address would fail the *statement*, which is
    /// an internal error rather than the named 400 the edge already produces.
    ///
    /// 🚨 **`host(addr)`, never `addr::TEXT`.** Casting an `inet` to text **adds the mask**
    /// (`10.0.0.1` becomes `10.0.0.1/32`), which is the defect `arp.rs` shipped for a release.
    /// `host()` renders the bare address, and the caller parses it back into an `IpAddr` before
    /// using it as a key — so no text-canonicalisation difference (`2001:DB8::1` against
    /// `2001:db8::1`) can split one address into two answers.
    ///
    /// ⚠️ **The scope narrows the folder side only, and that is the difference from the node
    /// version.** There, both sides narrow, because naming a node id asks a question about a row
    /// that already exists and the caller may not be allowed to read. Here there is no such row:
    /// the addresses are ones the caller's own sweep just found and already holds, so there is
    /// nothing to withhold about them. The folders still narrow, for the reason
    /// `api::groups::visible_groups` clears prefixes — answering with a folder the caller
    /// cannot see hands over the subnet layout of a site whose membership they were refused.
    /// A future reader "fixing" the asymmetry would be adding a filter to data the client supplied.
    ///
    /// `DISTINCT` in the CTE so fifty candidates in one /24 are ranked once rather than fifty times;
    /// [`fold_prefix_matches`] still answers per requested address.
    ///
    /// 🚨 **The longest match is a `rank()`, not a correlated `MAX(masklen)`** (ADR-131 Inc.2
    /// decision 12). The correlated form re-scanned every range once per candidate row — addresses ×
    /// ranges² — and against the PoC box's 2,618 NetBox ranges one address took 8.9 s, which held a
    /// 64-device import for fifteen minutes. Ranking each address's containing ranges once is
    /// addresses × ranges: the same data answered 65 addresses in 43 ms. Ties at the longest length
    /// share rank 1, so a range two folders both claim still comes back twice — the ambiguity the
    /// fold reports rather than resolves. The old form survives only in the tests, as the oracle the
    /// new one is compared against.
    pub async fn match_address_prefixes(
        &self,
        addresses: &[IpAddr],
        scope: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<PrefixHit<IpAddr>>> {
        if addresses.is_empty() {
            return Ok(Vec::new());
        }
        let text: Vec<String> = addresses.iter().map(ToString::to_string).collect();
        let scope_bind: Option<Vec<Uuid>> = scope.map(<[Uuid]>::to_vec);
        let rows = sqlx::query(&format!(
"WITH addrs AS (SELECT DISTINCT a.txt::inet AS addr FROM unnest($1::text[]) AS a(txt)), \
                  hits AS ( \
                    SELECT addrs.addr, p.group_id, p.prefix, \
                           rank() OVER (PARTITION BY addrs.addr \
                                        ORDER BY masklen(p.prefix) DESC) AS depth_rank \
                    FROM addrs \
                    JOIN node_group_prefixes p ON addrs.addr <<= p.prefix \
                    WHERE {}) \
             SELECT host(addr) AS address, group_id, prefix::TEXT AS prefix \
             FROM hits \
             WHERE depth_rank = 1 \
             ORDER BY addr, group_id",
scope_predicate(2, "p.group_id"),
))
        .bind(&text)
        .bind(&scope_bind)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let rendered: String = row.try_get("address")?;
                let key: IpAddr = rendered.parse().map_err(|_| {
                    // Unreachable: `host()` of an `inet` PostgreSQL accepted is always parseable.
                    // Named rather than unwrapped so a future projection change fails loudly.
                    anyhow::anyhow!("prefix match returned an unparseable address")
                })?;
                Ok(PrefixHit {
                    key,
                    group: row.try_get("group_id")?,
                    prefix: row.try_get("prefix")?,
                })
            })
            .collect()
    }

    /// Whether any folder the caller may see carries an IP range at all.
    ///
    /// Exists so "nothing matched" can be told apart from "there was nothing to match against"
    /// (ADR-124 decision 6). Folding the two into one message is the shape that ships an inert
    /// feature looking like a working one: a deployment with no NetBox would report every node as
    /// unmatched and give the operator no way to learn that the answer was never possible.
    pub async fn any_prefixes(&self, scope: Option<&[Uuid]>) -> anyhow::Result<bool> {
        let scope_bind: Option<Vec<Uuid>> = scope.map(<[Uuid]>::to_vec);
        let found: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM node_group_prefixes \
             WHERE {})",
            scope_predicate(1, "group_id"),
        ))
        .bind(&scope_bind)
        .fetch_one(&self.pool)
        .await?;
        Ok(found)
    }

    /// Canonicalise one operator-typed range, or `None` when it is not an address at all.
    ///
    /// 🚨 **`network($1::inet)::cidr`, not `$1::cidr`.** A plain `cidr` cast **rejects** a value
    /// with host bits set, so `192.168.1.5/24` — which is what a person reading a device's config
    /// types — would be refused as malformed. `network()` canonicalises it to `192.168.1.0/24`.
    /// Migration 0104's header records this; the NetBox writer uses the same spelling, and so must
    /// anything else that stores one.
    ///
    /// **The database is the validator, because there is no CIDR parser in this workspace** and
    /// `web/src/lib/cidr.ts` — the only one in the repository — is IPv4-only while IPv6 is in
    /// scope. This method exists so a caller can turn PostgreSQL's refusal into a 400 naming the
    /// offending string, rather than letting a failed statement become a 500 naming nothing.
    ///
    /// ⚠️ **Call it outside a transaction, one row at a time.** A failed statement poisons its
    /// transaction, so probing inside one would abort the write it was meant to guard. And one
    /// `unnest` covering the batch cannot say *which* value failed: PostgreSQL does not promise
    /// row-evaluation order, so the only honest message would be "one of these is wrong". At
    /// form-submit pace the round trips are free; the named row is not.
    pub async fn canonical_prefix(&self, raw: &str) -> anyhow::Result<Option<String>> {
        let canonical: Result<String, _> =
            sqlx::query_scalar("SELECT network($1::inet)::cidr::TEXT")
                .bind(raw)
                .fetch_one(&self.pool)
                .await;
        match canonical {
            Ok(v) => Ok(Some(v)),
            // Any database error here means the cast refused the value. Distinguishing a genuine
            // outage would need the SQLSTATE, and the caller's fallback for both is the same 400 —
            // a real outage fails again on the very next statement of the write itself.
            Err(_) => Ok(None),
        }
    }

    /// Replace this folder's **hand-made** ranges with `rows` (ADR-131 decision 5).
    ///
    /// 🚨 **The `DELETE` is scoped to rows with neither a `netbox_server_id` nor a
    /// `census_server_id`, and both halves are the safety property.** A plain "replace the folder's
    /// list" would let an operator delete rows a NetBox or Yagra Census sync owns — rows the sync would then re-create on its next run, so the edit would appear to
    /// work and silently undo itself. Scoping the delete means this endpoint can only touch what
    /// it created, and `delete_stale_prefixes`' ownership model is never disturbed.
    ///
    /// 🚨 **`ON CONFLICT DO NOTHING`, never `DO UPDATE`.** Taking over a sync-owned row would
    /// clear its owner and put it permanently out of the stale sweep's reach. The
    /// normal path for a collision is the caller's named 400; `DO NOTHING` is what keeps the race
    /// (a sync landing between the check and the commit) harmless instead of aborting the
    /// transaction.
    ///
    /// Every `prefix` must already have been through [`GroupRepo::canonical_prefix`] — the
    /// `network()` cast is repeated here so there is one spelling of migration 0104's rule, not so
    /// that an unvalidated value may be passed.
    pub async fn set_manual_prefixes(
        &self,
        group: Uuid,
        rows: &[(String, String)],
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM node_group_prefixes WHERE group_id = $1 \
             AND netbox_server_id IS NULL AND census_server_id IS NULL",
        )
        .bind(group)
        .execute(&mut *tx)
        .await?;
        for (prefix, description) in rows {
            sqlx::query(
                "INSERT INTO node_group_prefixes \
                   (group_id, prefix, description, netbox_server_id) \
                 VALUES ($1, network($2::inet)::cidr, $3, NULL) \
                 ON CONFLICT (group_id, prefix) DO NOTHING",
            )
            .bind(group)
            .bind(prefix)
            .bind(description)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The canonical ranges on this folder that a **sync** owns, so a write path can refuse to
    /// take one over with a 400 that names it.
    ///
    /// Refusing is more honest than silently dropping the row: the operator typed it, and nothing
    /// on screen would otherwise say it did not land.
    pub async fn sync_owned_prefixes(&self, group: Uuid) -> anyhow::Result<Vec<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT prefix::TEXT FROM node_group_prefixes \
             WHERE group_id = $1 \
               AND (netbox_server_id IS NOT NULL OR census_server_id IS NOT NULL)",
        )
        .bind(group)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Whether a folder with this id exists.
    ///
    /// Exists so a write path can refuse an unknown folder with a 400 that names the problem,
    /// instead of letting the foreign key turn it into a 500 that names nothing.
    pub async fn exists(&self, id: Uuid) -> anyhow::Result<bool> {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM node_groups WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        Ok(n > 0)
    }

    /// The `(id, sort_order)` of the **sub-folders** directly under `parent` (NULL ⇒ top level),
    /// ordered.
    ///
    /// ⚠️ **This is not what a placement is computed against** (ADR-162). A folder and a node under
    /// one parent are siblings in one list, so the midpoint arithmetic reads
    /// [`ordered_tree_siblings`]; this half-list is for callers that are asking about folders —
    /// which, since ADR-162, is the tests and nothing else.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn ordered_subfolders(
        &self,
        parent: Option<Uuid>,
    ) -> anyhow::Result<Vec<(Uuid, f64)>> {
        let rows = sqlx::query(
            "SELECT id, sort_order FROM node_groups \
             WHERE parent_id IS NOT DISTINCT FROM $1::uuid ORDER BY sort_order, name, id",
        )
        .bind(parent)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("id")?, row.try_get("sort_order")?)))
            .collect()
    }

    /// Everything directly under `parent` — sub-folders and member nodes in one ordered list.
    /// The list a drag's before/after anchor is looked up in; see [`ordered_tree_siblings`].
    pub async fn ordered_tree_siblings(
        &self,
        parent: Option<Uuid>,
    ) -> anyhow::Result<Vec<(Uuid, f64)>> {
        ordered_tree_siblings(&self.pool, parent).await
    }

    /// Re-parent a group and set its order in one update (drag reorder/nest). The caller must
    /// have rejected a cycle-inducing `parent` (see [`would_create_cycle`]). Returns existence.
    pub async fn place(&self, id: Uuid, parent: Option<Uuid>, order: f64) -> anyhow::Result<bool> {
        let res =
            sqlx::query("UPDATE node_groups SET parent_id = $2, sort_order = $3 WHERE id = $1")
                .bind(id)
                .bind(parent)
                .bind(order)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() > 0)
    }

    /// [`Self::edges`], re-read only when the config generation has moved since the last read
    /// (ADR-026) — the scope resolver's copy, asked on every scoped request.
    ///
    /// ⚠️ **Only as fresh as the generation.** A write to `node_groups` that does not end in
    /// [`crate::config_gen::bump`] leaves this answering with the old tree until something else
    /// bumps it. Every API write bumps through the audit middleware; a background writer has to do
    /// it itself — the Meraki sync does, and the NetBox sync does since ADR-178 decision 7.
    pub async fn cached_edges(&self) -> anyhow::Result<GroupEdges> {
        let generation = crate::config_gen::current();
        if let Some((at, cached)) = self
            .edge_cache
            .lock()
            .expect("edge cache poisoned")
            .as_ref()
        {
            if *at == generation {
                return Ok(cached.clone());
            }
        }
        let fresh: GroupEdges = std::sync::Arc::new(self.edges().await?);
        // Stored under the generation read BEFORE the query: a mutation that lands while it is in
        // flight moves the counter past this, so the next caller re-reads rather than pinning
        // edges that may predate it to a number that says they do not.
        *self.edge_cache.lock().expect("edge cache poisoned") = Some((generation, fresh.clone()));
        Ok(fresh)
    }

    /// The `(id, parent_id)` edges, for cycle checks before a move.
    pub async fn edges(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>)>> {
        let rows = sqlx::query("SELECT id, parent_id FROM node_groups")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("id")?, row.try_get("parent_id")?)))
            .collect()
    }

    /// The `(id, parent_id, tags, tags_excluded)` rows, for building a
    /// `tagres::TagResolver` — the twin of [`Self::pool_rows`], read whole for the same
    /// reason (ADR-135 inc. 2).
    pub async fn tag_rows(&self) -> anyhow::Result<Vec<LabelRow>> {
        let rows = sqlx::query("SELECT id, parent_id, tags, tags_excluded FROM node_groups")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    row.try_get("id")?,
                    row.try_get("parent_id")?,
                    row.try_get("tags")?,
                    row.try_get("tags_excluded")?,
                ))
            })
            .collect()
    }

    /// Replace a folder's own labels and the ones it refuses to inherit, as one whole value
    /// (ADR-135 inc. 2). Returns whether the folder exists.
    ///
    /// A whole-value write for the reason `set_prefixes` records: the editor is a dialog with a
    /// Save button, so a per-label `DELETE` would act the moment ✕ is clicked — before Save, and
    /// with no way back.
    pub async fn set_tags(
        &self,
        id: Uuid,
        tags: &[String],
        excluded: &[String],
    ) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE node_groups SET tags = $2, tags_excluded = $3 WHERE id = $1")
            .bind(id)
            .bind(tags)
            .bind(excluded)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Set (or clear with `None`) this folder's note (ADR-239). Returns whether the folder exists.
    ///
    /// Its own statement rather than a field on a wider update, so writing a note can never touch
    /// anything else on the row — the trap `PUT /nodes/{id}/bindings` sets for a node.
    pub async fn set_notes(&self, id: Uuid, notes: Option<&str>) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE node_groups SET notes = $2 WHERE id = $1")
            .bind(id)
            .bind(notes)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// The `(id, parent_id, pool)` rows, for building a `poolres::PoolResolver`. Read
    /// whole (the table is small) so effective-pool resolution costs one query, not one per node.
    pub async fn pool_rows(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>, Option<String>)>> {
        let rows = sqlx::query("SELECT id, parent_id, pool FROM node_groups")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    row.try_get("id")?,
                    row.try_get("parent_id")?,
                    row.try_get("pool")?,
                ))
            })
            .collect()
    }

    /// Set (or clear with `None`) just this folder's poll-pool, leaving name/type/parent alone —
    /// the inventory tree's context-menu action. Returns whether the group exists.
    pub async fn set_pool(&self, id: Uuid, pool: Option<&str>) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE node_groups SET pool = $2 WHERE id = $1")
            .bind(id)
            .bind(pool)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Set (or clear with a `None` pair) this folder's map pin. Returns whether the group exists.
    ///
    /// The caller is responsible for the both-or-neither and range rules — half a coordinate pair
    /// is not a location. Written by `PUT /api/v1/node-groups/{id}/geo`, read back by
    /// [`Self::list`] and rendered by the dashboard's Geo map widget.
    pub async fn set_geo(
        &self,
        id: Uuid,
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE node_groups SET latitude = $2, longitude = $3 WHERE id = $1")
            .bind(id)
            .bind(latitude)
            .bind(longitude)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Set (or clear with `None`) the zone a person gave this folder (ADR-226 decision 5). Returns
    /// whether the folder exists. The caller checks the name against the zone database; a NetBox
    /// folder's own zone is a different column and is left alone.
    pub async fn set_time_zone(&self, id: Uuid, time_zone: Option<&str>) -> anyhow::Result<bool> {
        let res = sqlx::query("UPDATE node_groups SET time_zone = $2 WHERE id = $1")
            .bind(id)
            .bind(time_zone)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// The zone NetBox gives this folder, if any, so a person's write can be refused while it
    /// wins (ADR-226 decision 6). `Ok(None)` for a folder that does not exist, too.
    pub async fn netbox_time_zone(&self, id: Uuid) -> anyhow::Result<Option<String>> {
        let zone: Option<Option<String>> =
            sqlx::query_scalar("SELECT netbox_time_zone FROM node_groups WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(zone.flatten().filter(|z| !z.is_empty()))
    }

    /// `(group, parent, own zone)` for every folder, the own zone being NetBox's first and then a
    /// person's (ADR-226). What the delivery-hours policy resolves each node's zone from.
    pub async fn time_zone_rows(
        &self,
    ) -> anyhow::Result<Vec<(Uuid, Option<Uuid>, Option<String>)>> {
        let rows =
            sqlx::query("SELECT id, parent_id, time_zone, netbox_time_zone FROM node_groups")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|row| {
                let own: Option<String> = row.try_get("time_zone")?;
                let netbox: Option<String> = row.try_get("netbox_time_zone")?;
                Ok((
                    row.try_get("id")?,
                    row.try_get("parent_id")?,
                    own_time_zone(own.as_deref(), netbox.as_deref()),
                ))
            })
            .collect()
    }

    /// The distinct non-empty pools folders assign. Feeds the pool picker together with
    /// [`crate::repo::NodeRepo::distinct_pools`].
    pub async fn distinct_pools(&self) -> anyhow::Result<Vec<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT pool FROM node_groups WHERE pool IS NOT NULL AND pool <> ''",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Create a group; returns its id. `pool` is the folder's poll-pool assignment (`None` ⇒
    /// inherit), already validated by the caller.
    pub async fn create(
        &self,
        name: &str,
        group_type: GroupType,
        parent: Option<Uuid>,
        pool: Option<&str>,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        // Append to the end of the parent scope so a new folder lands at the bottom of its
        // siblings rather than jumping to the top (the DEFAULT 0).
        //
        // 🚨 **Siblings means folders AND nodes** (ADR-162). Taken over `node_groups` alone the
        // max lands on the first node's value, and the new folder appears in the middle.
        let order = append_base_sql("$4", "");
        sqlx::query(&format!(
            "INSERT INTO node_groups (id, name, group_type, parent_id, sort_order, pool) VALUES \
             ($1, $2, $3, $4, {order} + 1, $5)"
        ))
        .bind(id)
        .bind(name)
        .bind(group_type.key())
        .bind(parent)
        .bind(pool)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Rename / re-type / re-parent a group, and optionally move its poll-pool. Returns whether
    /// the group exists. The caller must have already rejected a cycle-inducing `parent` (see
    /// [`would_create_cycle`]).
    ///
    /// `pool` is three-state, matching `Repo::set_node_bindings`: outer `None` leaves the column
    /// alone, `Some(None)` clears it to NULL (inherit), `Some(Some(p))` sets it.
    pub async fn update(
        &self,
        id: Uuid,
        name: &str,
        group_type: GroupType,
        parent: Option<Uuid>,
        pool: Option<Option<&str>>,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE node_groups SET name = $2, group_type = $3, parent_id = $4, \
                    pool = CASE WHEN $5 THEN $6 ELSE pool END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(name)
        .bind(group_type.key())
        .bind(parent)
        .bind(pool.is_some())
        .bind(pool.flatten())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Delete a folder **and everything under it** — every descendant folder and every node filed
    /// in any of them (ADR-174). Atomic: a request dropped mid-way rolls the whole thing back.
    /// Returns what went, or `None` when the folder did not exist.
    ///
    /// 🚨 **Destructive, and a behaviour change to a shipped endpoint.** Before ADR-174 this
    /// re-parented the direct children to the folder's own parent and deleted no node. The caller
    /// is responsible for the scope check; this method deletes whatever subtree it is named.
    pub async fn delete(&self, id: Uuid) -> anyhow::Result<Option<GroupDeletion>> {
        let mut tx = self.pool.begin().await?;
        let out = delete_subtree(&mut tx, id).await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Renumber one folder's **direct** children by name — its sub-folders and its member nodes as
    /// **one list** (ADR-130, amended by ADR-162). Returns whether the folder existed.
    ///
    /// One scope, not two. Sub-folders are `node_groups` sharing this `parent_id` and member nodes
    /// are `nodes` sharing this `group_id`, but those name the same parent and the tree renders
    /// them as one ordered list — so a sort that renumbered each table from 1 would leave every
    /// folder tied with a node, and the browser would break the tie by name. Grandchildren are not
    /// touched: the operator right-clicked one folder and that is the scope that changes.
    ///
    /// ⚠️ **This is a behaviour change to a shipped command.** Before ADR-162 sorting a folder left
    /// its sub-folders above its nodes, because the renderer could not do otherwise. Now A→Z means
    /// A→Z over everything in the folder, and a sub-folder named `m` lands between the nodes named
    /// `k` and `p`. Chosen deliberately: a tree an operator can interleave by hand, and a sort that
    /// un-interleaves it, are two rules for one list.
    ///
    /// `row_number()` over the merged scope is the shape migration `0015_tree_ordering.sql`
    /// seeded this column with and `0122_tree_ordering_single_scale.sql` re-seeded it with. Two
    /// consequences worth knowing: the values land as **integers from 1**, which re-spaces a scope
    /// whose fractions have been squeezed by a long run of midpoint drags; and `lower(name)` is
    /// what makes `SW-01` and `sw-02` fall where a person expects, with `id` last so the same
    /// input always produces the same output.
    ///
    /// 🚨 **This overwrites a hand-arranged order and there is no undo** (ADR-130 decision 5:
    /// no confirmation dialog — the caller named the folder by right-clicking it).
    ///
    /// ⚠️ `dir.sql()` is a `&'static str` from an enum parsed at the API edge. Nothing an operator
    /// typed reaches the statement (`security.md`).
    pub async fn sort_children(&self, id: Uuid, dir: SortDirection) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // Confirm the folder exists and hold it for the length of the transaction, so a concurrent
        // delete cannot leave this renumbering half-applied against a folder that has gone.
        let found: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM node_groups WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        if found.is_none() {
            return Ok(false);
        }
        let keyword = dir.sql();
        // The rank is computed once over the merged scope and applied to each table in turn. Both
        // statements are inside the transaction opened above, so a reader never sees half of it.
        let ranked = format!(
            "SELECT id, is_group, \
               row_number() OVER (ORDER BY lower(name) {keyword}, id) AS rn \
             FROM ( \
               SELECT id, name, TRUE AS is_group FROM node_groups WHERE parent_id = $1 \
               UNION ALL \
               SELECT id, name, FALSE AS is_group FROM nodes WHERE group_id = $1 \
             ) m"
        );
        sqlx::query(&format!(
            "UPDATE node_groups g SET sort_order = s.rn FROM ({ranked}) s \
             WHERE g.id = s.id AND s.is_group"
        ))
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!(
            "UPDATE nodes n SET sort_order = s.rn, updated_at = now() FROM ({ranked}) s \
             WHERE n.id = s.id AND NOT s.is_group"
        ))
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }
}

/// What deleting one folder took with it (ADR-174). Both counts include the folder's whole
/// subtree; `groups` includes the folder itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupDeletion {
    /// Folders removed: the one named and every one beneath it.
    pub groups: u64,
    /// Nodes removed: every node filed in any of those folders.
    pub nodes: u64,
}

/// Delete `root`, every folder beneath it and every node filed in any of them, inside the
/// caller's transaction (ADR-174). `None` when `root` does not exist.
///
/// Only for a folder somebody asked to delete. Removing a cloud-managed organization does **not**
/// come here: it takes that organization's own devices and the folders they leave empty
/// ([`OrgRemoval`], ADR-174 Inc.1).
///
/// Nodes go first, then folders. The root row is locked first so a concurrent create under it
/// waits and then fails its foreign key, rather than landing under a folder about to vanish.
/// `UNION` (not `UNION ALL`) stops the walk on a cyclic parent chain, which the API refuses to
/// write but the column cannot rule out.
///
/// ⚠️ A node outside the subtree whose dependency parent (`nodes.parent_id`) is one of the deleted
/// nodes keeps its row and loses that parent (`ON DELETE SET NULL`) — ADR-174 accepts that.
pub async fn delete_subtree(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    root: Uuid,
) -> anyhow::Result<Option<GroupDeletion>> {
    let found: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM node_groups WHERE id = $1 FOR UPDATE")
            .bind(root)
            .fetch_optional(&mut **tx)
            .await?;
    if found.is_none() {
        return Ok(None);
    }
    let subtree: Vec<Uuid> = sqlx::query_scalar(
        "WITH RECURSIVE sub(id) AS ( \
             SELECT $1::uuid \
             UNION \
             SELECT g.id FROM node_groups g JOIN sub ON g.parent_id = sub.id \
         ) SELECT id FROM sub",
    )
    .bind(root)
    .fetch_all(&mut **tx)
    .await?;
    let nodes = sqlx::query("DELETE FROM nodes WHERE group_id = ANY($1)")
        .bind(&subtree)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    let groups = sqlx::query("DELETE FROM node_groups WHERE id = ANY($1)")
        .bind(&subtree)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    Ok(Some(GroupDeletion { groups, nodes }))
}

/// What removing a cloud-managed organization takes, and what it leaves in that organization's
/// folders (ADR-174 Inc.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgRemovalCounts {
    /// Nodes of the organization itself. They go wherever they are filed.
    pub nodes: u64,
    /// Nodes of something else filed beneath the organization's folders. They stay.
    pub nodes_kept: u64,
    /// Folders that stay: a person's, and every organization folder with something left in it.
    pub folders_kept: u64,
}

/// The plan for removing one organization: its nodes, and which of the folders its import made are
/// left with nothing in them.
///
/// The confirmation dialog and the removal both read [`OrgRemoval::plan`], so the numbers an
/// operator agrees to come from the same rule that deletes.
#[derive(Debug)]
pub struct OrgRemoval {
    nodes: Vec<Uuid>,
    empty_folders: Vec<Uuid>,
    pub counts: OrgRemovalCounts,
}

impl OrgRemoval {
    /// Work out the removal of an organization whose nodes are `nodes` and whose import made
    /// `folders`. Ids in `folders` that no longer exist are ignored.
    ///
    /// A folder of the import goes only when nothing beneath it stays. Two things make it stay, at
    /// any depth: a node that is not the organization's, and a folder the import did not make —
    /// even an empty one, because a person made it.
    pub async fn plan(
        conn: &mut sqlx::PgConnection,
        nodes: Vec<Uuid>,
        folders: &[Uuid],
    ) -> anyhow::Result<Self> {
        // `UNION`, not `UNION ALL`, for the reason `delete_subtree` gives.
        let row = sqlx::query(
            "WITH RECURSIVE reach(top, id) AS ( \
                 SELECT id, id FROM node_groups WHERE id = ANY($1) \
                 UNION \
                 SELECT r.top, g.id FROM node_groups g JOIN reach r ON g.parent_id = r.id \
             ), kept AS ( \
                 SELECT n.id, n.group_id FROM nodes n \
                 LEFT JOIN unnest($2::uuid[]) AS own(id) ON own.id = n.id \
                 WHERE own.id IS NULL AND n.group_id IN (SELECT id FROM reach) \
             ), stays AS ( \
                 SELECT top FROM reach WHERE id <> ALL($1) \
                 UNION \
                 SELECT r.top FROM reach r JOIN kept k ON k.group_id = r.id \
             ) \
             SELECT ARRAY(SELECT DISTINCT top FROM reach \
                          WHERE top NOT IN (SELECT top FROM stays)) AS empty_folders, \
                    (SELECT count(*) FROM kept) AS nodes_kept, \
                    (SELECT count(DISTINCT id) FROM reach) AS reached",
        )
        .bind(folders)
        .bind(&nodes)
        .fetch_one(conn)
        .await?;
        let empty_folders: Vec<Uuid> = row.try_get("empty_folders")?;
        let nodes_kept: i64 = row.try_get("nodes_kept")?;
        let reached: i64 = row.try_get("reached")?;
        let counts = OrgRemovalCounts {
            nodes: nodes.len() as u64,
            nodes_kept: nodes_kept.unsigned_abs(),
            folders_kept: reached
                .unsigned_abs()
                .saturating_sub(empty_folders.len() as u64),
        };
        Ok(Self {
            nodes,
            empty_folders,
            counts,
        })
    }

    /// Lock the import's folders, so a node being filed into one waits for the removal instead of
    /// losing its folder to it. Call it before [`OrgRemoval::plan`], in the same transaction.
    pub async fn lock_folders(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        folders: &[Uuid],
    ) -> anyhow::Result<()> {
        sqlx::query("SELECT id FROM node_groups WHERE id = ANY($1) ORDER BY id FOR UPDATE")
            .bind(folders)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// Delete the nodes, then the folders left empty, inside the caller's transaction.
    ///
    /// ⚠️ As with [`delete_subtree`], a node elsewhere whose dependency parent is one of the deleted
    /// nodes keeps its row and loses that parent.
    pub async fn apply(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM nodes WHERE id = ANY($1)")
            .bind(&self.nodes)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM node_groups WHERE id = ANY($1)")
            .bind(&self.empty_folders)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NetBox's zone beats a person's on the same folder, and a folder with neither inherits the
    /// nearest ancestor's (ADR-226 decisions 5 and 6).
    #[test]
    fn a_folder_takes_netbox_zone_first_then_its_own_then_its_parents() {
        let mut site = geo_row(1, None, None);
        site.time_zone = Some("Europe/London".to_owned());
        site.netbox_time_zone = Some("Asia/Tokyo".to_owned());
        let floor = geo_row(2, Some(1), None);
        let mut lab = geo_row(3, None, None);
        lab.time_zone = Some("America/New_York".to_owned());
        lab.netbox_time_zone = Some(String::new());
        let none = geo_row(4, None, None);
        let mut rows = vec![site, floor, lab, none];
        resolve_group_time_zone(&mut rows);
        let zone = |i: usize| rows[i].effective_time_zone.as_deref();
        assert_eq!(zone(0), Some("Asia/Tokyo"));
        assert_eq!(
            zone(1),
            Some("Asia/Tokyo"),
            "a sub-folder inherits the site's zone"
        );
        assert_eq!(
            zone(2),
            Some("America/New_York"),
            "an empty NetBox zone is no zone"
        );
        assert_eq!(zone(3), None);
    }

    /// **The anchor does not have to be the same kind as the thing being placed** (ADR-162).
    ///
    /// This is the property the whole increment rests on and it needed no code change: the function
    /// looks an id up in the list it is handed, so widening "what is a sibling" was enough and the
    /// wire shape (`before`/`after`, one uuid) never moved. Written down because the argument is
    /// easy to make and hard to remember — a reader asking "can `before` carry a node id?" has to
    /// be able to find the answer.
    #[test]
    fn a_placement_anchors_on_any_row_in_the_list_it_is_given() {
        let folder = Uuid::new_v4();
        let node_a = Uuid::new_v4();
        let node_b = Uuid::new_v4();
        // A merged scope: node, node, folder.
        let siblings = [(node_a, 1.0), (node_b, 2.0), (folder, 3.0)];
        // Placing the folder between the two nodes — the gesture ADR-162 exists for. (The folder
        // is left in the list here; the API filters the moving row out before calling.)
        let between = placement_order(&siblings[..2], Some(node_b), None);
        assert!(
            between > 1.0 && between < 2.0,
            "a folder anchored on a node lands between the two nodes, got {between}"
        );
        // And the mirror: a node anchored on a folder.
        let after_folder = placement_order(&siblings, None, Some(folder));
        assert!(
            after_folder > 3.0,
            "a node anchored after the folder lands past it, got {after_folder}"
        );
        // An id that is in neither list appends, which is what a stale anchor does — unchanged by
        // ADR-162 and the reason a deleted row never turns a drop into a 404.
        let unknown = placement_order(&siblings, Some(Uuid::new_v4()), None);
        assert!(unknown > 3.0, "an unknown anchor appends, got {unknown}");
    }

    #[test]
    fn sort_direction_token_and_serde_agree() {
        // Two spellings of one value, produced by different mechanisms: `sql()` is a hand-written
        // match and the JSON tag comes from `rename_all`. Nothing but this test compares them, and
        // a disagreement would mean the API edge accepts a word the statement never sees
        // (`testing.md`, "an enum's token and its serde tag").
        for d in SortDirection::ALL {
            let json = serde_json::to_string(&d).expect("serialize");
            let back: SortDirection = serde_json::from_str(&json).expect("round trip");
            assert_eq!(back, d);
            assert_eq!(json.to_uppercase(), format!("\"{}\"", d.sql()));
        }
        // Pinned as literals too: the assertion above would pass if both sides were renamed
        // together, and `ASC`/`DESC` are SQL keywords that may not be renamed at all.
        assert_eq!(SortDirection::Asc.sql(), "ASC");
        assert_eq!(SortDirection::Desc.sql(), "DESC");
        assert_eq!(
            serde_json::to_string(&SortDirection::Asc).unwrap(),
            "\"asc\""
        );
        assert_eq!(
            serde_json::to_string(&SortDirection::Desc).unwrap(),
            "\"desc\""
        );
    }

    #[test]
    fn group_type_keys_round_trip() {
        for t in GroupType::ALL {
            assert_eq!(GroupType::from_key(t.key()), Some(t));
        }
        assert_eq!(GroupType::from_key("nope"), None);
        // Keys agree with the serde wire form.
        assert_eq!(
            serde_json::to_string(&GroupType::DeviceType).unwrap(),
            "\"device_type\""
        );
    }

    /// A group row with only the fields geo resolution reads.
    fn geo_row(id: u128, parent: Option<u128>, coords: Option<(f64, f64)>) -> GroupSummary {
        GroupSummary {
            id: Uuid::from_u128(id),
            name: format!("g{id}"),
            group_type: GroupType::Generic.key().to_owned(),
            parent_id: parent.map(Uuid::from_u128),
            sort_order: 0.0,
            latitude: coords.map(|c| c.0),
            longitude: coords.map(|c| c.1),
            effective_latitude: None,
            effective_longitude: None,
            geo_source: GeoSource::Unset,
            geo_group: None,
            pool: None,
            tags: Vec::new(),
            tags_excluded: Vec::new(),
            effective_tags: Vec::new(),
            prefixes: Vec::new(),
            notes: None,
            origin: None,
            netbox_missing: false,
            time_zone: None,
            netbox_time_zone: None,
            effective_time_zone: None,
            delivery: None,
        }
    }

    // ── which integration keeps a folder (ADR-164 Inc.7) ─────────────────────────────────────

    #[test]
    fn a_folder_is_marked_by_its_own_id_and_never_by_where_it_sits() {
        // 1 = a Meraki organization's folder, 2 = one of its networks, 3 = a folder an operator
        // made inside it, 4 = a NetBox site, 5 = a Census folder, 6 = a cloud site.
        let mut groups = vec![
            geo_row(1, None, None),
            geo_row(2, Some(1), None),
            geo_row(3, Some(1), None),
            geo_row(4, None, None),
            geo_row(5, None, None),
            geo_row(6, None, None),
        ];
        let meraki = [1, 2].map(Uuid::from_u128).into_iter().collect();
        let netbox = [4].map(Uuid::from_u128).into_iter().collect();
        let census = [5].map(Uuid::from_u128).into_iter().collect();
        let cloud = [6].map(Uuid::from_u128).into_iter().collect();
        resolve_group_origin(&mut groups, &meraki, &netbox, &census, &cloud);
        let origins: Vec<_> = groups.iter().map(|g| g.origin).collect();
        assert_eq!(
            origins,
            vec![
                Some(GroupOrigin::Meraki),
                Some(GroupOrigin::Meraki),
                // The one the ancestry rule gets wrong: inside the organization's folder, and an
                // operator's own. The integration neither made it nor will look after it.
                None,
                Some(GroupOrigin::Netbox),
                Some(GroupOrigin::Census),
                Some(GroupOrigin::Cloud),
            ]
        );
    }

    #[test]
    fn resolving_origins_again_clears_a_mark_that_no_longer_holds() {
        let mut groups = vec![geo_row(1, None, None)];
        let one = [1].map(Uuid::from_u128).into_iter().collect();
        let none = std::collections::HashSet::new();
        resolve_group_origin(&mut groups, &none, &one, &none, &none);
        assert_eq!(groups[0].origin, Some(GroupOrigin::Netbox));
        // The NetBox server was forgotten: the folder stays, the mark does not.
        resolve_group_origin(&mut groups, &none, &none, &none, &none);
        assert_eq!(groups[0].origin, None);
    }

    /// The serde tag is the only spelling there is, and `web/src/types/api.ts::GROUP_ORIGINS` is a
    /// copy of it. Read from that file so the two cannot drift silently — the WebUI builds a
    /// translation key out of this token.
    #[test]
    fn every_origin_token_is_one_the_webui_lists() {
        let ts = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/src/types/api.ts"),
        )
        .expect("web/src/types/api.ts");
        let line = ts
            .lines()
            .find(|l| l.contains("export const GROUP_ORIGINS"))
            .expect("GROUP_ORIGINS is declared in types/api.ts");
        let listed: Vec<&str> = line.split('\'').skip(1).step_by(2).collect();
        let ours: Vec<String> = GroupOrigin::ALL
            .iter()
            .map(|o| {
                serde_json::to_value(o)
                    .expect("serializes")
                    .as_str()
                    .expect("a string tag")
                    .to_owned()
            })
            .collect();
        assert_eq!(
            ours,
            vec!["meraki", "netbox", "census", "cloud"],
            "the published tokens"
        );
        assert_eq!(
            listed, ours,
            "types/api.ts lists exactly these, in this order"
        );
    }

    /// ADR-178 decision 7: the folder-tree cache belongs to the store that read it. Two stores see
    /// their own reads even at one generation — the property the process-wide `static` lacked,
    /// which let one parallel test resolve its scope against another test's database — and a
    /// bump is what makes a store read again.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_edge_cache_belongs_to_its_store_and_follows_the_generation(pool: sqlx::PgPool) {
        let first = GroupRepo::new(pool.clone());
        let a = crate::pgtest::group(&pool, "a").await;
        let before = first.cached_edges().await.expect("edges");
        assert!(before.iter().any(|(id, _)| *id == a));

        // A folder written straight to the table, with no bump — what a writer that forgets to
        // bump looks like. The store that already cached the tree keeps its copy …
        let b = crate::pgtest::group(&pool, "b").await;
        let second = GroupRepo::new(pool.clone());
        let generation = crate::config_gen::current();
        let cached = first.cached_edges().await.expect("edges");
        if crate::config_gen::current() == generation {
            // (Only meaningful if no parallel test bumped in between; skip the claim otherwise.)
            assert!(
                !cached.iter().any(|(id, _)| *id == b),
                "the first store answers from its cache"
            );
        }
        // … while a second store never sees the first one's copy: it reads its own.
        assert!(
            second
                .cached_edges()
                .await
                .expect("edges")
                .iter()
                .any(|(id, _)| *id == b),
            "a store never answers from another store's cache"
        );

        // A bump makes the first store read again.
        crate::config_gen::bump();
        assert!(first
            .cached_edges()
            .await
            .expect("edges")
            .iter()
            .any(|(id, _)| *id == b));
    }

    /// `(effective lat, effective lon, source, supplying group)` for one row, for terse asserts.
    fn geo_of(
        groups: &[GroupSummary],
        id: u128,
    ) -> (Option<f64>, Option<f64>, GeoSource, Option<u128>) {
        let g = groups
            .iter()
            .find(|g| g.id == Uuid::from_u128(id))
            .expect("row present");
        (
            g.effective_latitude,
            g.effective_longitude,
            g.geo_source,
            g.geo_group.map(|id| id.as_u128()),
        )
    }

    #[test]
    fn a_subgroup_inherits_the_nearest_placed_ancestors_position() {
        // tokyo(placed) → floor2(unplaced) → rack7(unplaced): the whole chain resolves to tokyo's
        // pin. This is the bug the feature exists for — nodes live in racks, the operator places
        // the site, and before inheritance the site pin counted nothing.
        let mut groups = vec![
            geo_row(1, None, Some((35.68, 139.76))),
            geo_row(2, Some(1), None),
            geo_row(3, Some(2), None),
        ];
        resolve_group_geo(&mut groups);
        assert_eq!(
            geo_of(&groups, 1),
            (Some(35.68), Some(139.76), GeoSource::Own, Some(1)),
            "a placed group supplies its own position and names itself as the pin"
        );
        for id in [2, 3] {
            assert_eq!(
                geo_of(&groups, id),
                (Some(35.68), Some(139.76), GeoSource::Inherited, Some(1)),
                "group {id} resolves to the site pin"
            );
        }
    }

    #[test]
    fn the_nearest_placed_ancestor_wins_over_a_farther_one() {
        // region(placed) → site(placed) → rack(unplaced): the rack belongs to the site's pin, not
        // the region's. Nearest wins, exactly as pool and threshold inheritance do.
        let mut groups = vec![
            geo_row(1, None, Some((10.0, 10.0))),
            geo_row(2, Some(1), Some((20.0, 20.0))),
            geo_row(3, Some(2), None),
        ];
        resolve_group_geo(&mut groups);
        assert_eq!(
            geo_of(&groups, 3),
            (Some(20.0), Some(20.0), GeoSource::Inherited, Some(2))
        );
    }

    #[test]
    fn inheritance_never_adds_a_pin() {
        // The load-bearing property: however many groups inherit, the number of groups drawn is
        // still the number carrying their own coordinates. Thirty racks under one building must
        // not become thirty exactly-overlapping pins that hide the building.
        let mut groups = vec![geo_row(1, None, Some((35.0, 139.0)))];
        for i in 2..=31u128 {
            groups.push(geo_row(i, Some(1), None));
        }
        resolve_group_geo(&mut groups);
        assert_eq!(
            groups
                .iter()
                .filter(|g| g.geo_source == GeoSource::Own)
                .count(),
            1,
            "one placed group ⇒ one pin, regardless of how many descendants inherit"
        );
        assert_eq!(
            groups
                .iter()
                .filter(|g| g.geo_group == Some(Uuid::from_u128(1)))
                .count(),
            31,
            "every descendant is counted at that one pin"
        );
    }

    #[test]
    fn an_unplaced_chain_stays_off_the_map() {
        // Nothing placed anywhere, and a dangling parent_id, must both read as "not on the map" —
        // never as (0, 0), which is a real place in the Gulf of Guinea.
        let mut groups = vec![
            geo_row(1, None, None),
            geo_row(2, Some(1), None),
            geo_row(4, Some(9), None),
        ];
        resolve_group_geo(&mut groups);
        for id in [1, 2, 4] {
            assert_eq!(geo_of(&groups, id), (None, None, GeoSource::Unset, None));
        }
    }

    #[test]
    fn a_half_set_or_non_finite_coordinate_is_not_a_placement() {
        // A lone latitude is legacy or hand-edited data (the write path sets both or clears both);
        // treating it as placed would pin the group on the prime meridian. NaN/inf would project
        // to nowhere *and* poison the fit-to-view bounds computed across every other pin.
        let mut groups = vec![
            geo_row(1, None, None),
            geo_row(2, Some(1), None),
            geo_row(3, Some(1), None),
        ];
        groups[0].latitude = Some(35.0); // longitude left null
        groups[1].latitude = Some(f64::NAN);
        groups[1].longitude = Some(139.0);
        groups[2].latitude = Some(35.0);
        groups[2].longitude = Some(f64::INFINITY);
        resolve_group_geo(&mut groups);
        for id in [1, 2, 3] {
            assert_eq!(geo_of(&groups, id), (None, None, GeoSource::Unset, None));
        }
    }

    #[test]
    fn cyclic_ancestry_resolves_to_unplaced_without_hanging() {
        // `would_create_cycle` guards the endpoints that set a parent, but `delete`'s re-parenting
        // does not re-check and there is no DB constraint — so the resolver must survive one.
        let mut groups = vec![geo_row(1, Some(1), None)];
        resolve_group_geo(&mut groups);
        assert_eq!(geo_of(&groups, 1).2, GeoSource::Unset);

        let mut groups = vec![
            geo_row(1, Some(2), None),
            geo_row(2, Some(1), None),
            geo_row(3, None, Some((1.0, 2.0))),
        ];
        resolve_group_geo(&mut groups);
        assert_eq!(geo_of(&groups, 1).2, GeoSource::Unset);
        assert_eq!(geo_of(&groups, 2).2, GeoSource::Unset);
        assert_eq!(
            geo_of(&groups, 3),
            (Some(1.0), Some(2.0), GeoSource::Own, Some(3)),
            "a cycle elsewhere in the forest does not affect a healthy branch"
        );
    }

    #[test]
    fn resolution_is_idempotent() {
        // `list()` fills these on every read; running twice must not drift, and re-resolving rows
        // that already carry an answer must not mistake an inherited value for an own one.
        let mut groups = vec![
            geo_row(1, None, Some((35.0, 139.0))),
            geo_row(2, Some(1), None),
        ];
        resolve_group_geo(&mut groups);
        let once: Vec<_> = groups.iter().map(|g| (g.geo_source, g.geo_group)).collect();
        resolve_group_geo(&mut groups);
        let twice: Vec<_> = groups.iter().map(|g| (g.geo_source, g.geo_group)).collect();
        assert_eq!(once, twice);
        assert_eq!(geo_of(&groups, 2).2, GeoSource::Inherited);
    }

    /// The four edge conventions a single drop has always written, kept named after
    /// `order_between` was folded into [`placement_orders`] (ADR-124 Inc.8): it was that function
    /// at `n = 1`, so keeping both would have been two copies of these four numbers.
    #[test]
    fn one_item_keeps_the_midpoint_and_integer_edge_conventions() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        // Between two neighbours → midpoint.
        assert_eq!(
            placement_orders(&[(a, 1.0), (b, 3.0)], Some(b), None, 1),
            vec![2.0]
        );
        // Append after the last → +1.
        assert_eq!(placement_orders(&[(a, 5.0)], None, Some(a), 1), vec![6.0]);
        // Prepend before the first → -1.
        assert_eq!(placement_orders(&[(a, 2.0)], Some(a), None, 1), vec![1.0]);
        // Only element.
        assert_eq!(placement_orders(&[], None, None, 1), vec![0.0]);
    }

    #[test]
    fn placement_order_targets_neighbours() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        // Siblings already ordered, NOT including the moving item.
        let sibs = [(a, 1.0), (b, 2.0), (c, 3.0)];

        // Drop before b → midpoint of a and b.
        assert_eq!(placement_order(&sibs, Some(b), None), 1.5);
        // Drop after b → midpoint of b and c.
        assert_eq!(placement_order(&sibs, None, Some(b)), 2.5);
        // Drop before the first → below a.
        assert_eq!(placement_order(&sibs, Some(a), None), 0.0);
        // Drop after the last → above c.
        assert_eq!(placement_order(&sibs, None, Some(c)), 4.0);
        // No / unknown target → append to the end.
        assert_eq!(placement_order(&sibs, None, None), 4.0);
        assert_eq!(placement_order(&sibs, Some(Uuid::from_u128(9)), None), 4.0);
        // Empty scope → 0.
        assert_eq!(placement_order(&[], None, None), 0.0);
    }

    /// 🚨 The property ADR-124 Inc.8 turns on: **N items land inside the gap, in the order given.**
    ///
    /// Calling the single form N times cannot do this — none of the moving items is in `siblings`,
    /// so every call finds the same gap and answers with the same number, and the batch arrives
    /// with N identical sort_orders (i.e. in whatever order PostgreSQL feels like).
    #[test]
    fn placement_orders_divides_the_gap_it_lands_in() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        let sibs = [(a, 1.0), (b, 2.0), (c, 3.0)];

        // Three dropped before b → three values strictly between a and b, ascending.
        let got = placement_orders(&sibs, Some(b), None, 3);
        assert_eq!(got, vec![1.25, 1.5, 1.75]);
        assert!(
            got.windows(2).all(|w| w[0] < w[1]),
            "not ascending: {got:?}"
        );
        assert!(
            got.iter().all(|o| *o > 1.0 && *o < 2.0),
            "a value escaped the gap: {got:?}"
        );

        // After b → between b and c.
        assert_eq!(
            placement_orders(&sibs, None, Some(b), 3),
            vec![2.25, 2.5, 2.75]
        );

        // Past the end (append, and the no-target case): integer spacing above the last.
        assert_eq!(
            placement_orders(&sibs, None, Some(c), 3),
            vec![4.0, 5.0, 6.0]
        );
        assert_eq!(placement_orders(&sibs, None, None, 3), vec![4.0, 5.0, 6.0]);
        // An unknown anchor appends rather than failing — the row was deleted since the page load.
        assert_eq!(
            placement_orders(&sibs, Some(Uuid::from_u128(9)), None, 2),
            vec![4.0, 5.0]
        );

        // Before the first: integer spacing below it, the last one just under `a`.
        assert_eq!(
            placement_orders(&sibs, Some(a), None, 3),
            vec![-2.0, -1.0, 0.0]
        );

        // An empty scope counts up from 0, the shape migration 0015 seeded.
        assert_eq!(placement_orders(&[], None, None, 3), vec![0.0, 1.0, 2.0]);

        // Nothing to place is not an error, and must not be a one-element vec.
        assert!(placement_orders(&sibs, Some(b), None, 0).is_empty());
    }

    /// The single form is the batch form at `n = 1` — so the two cannot answer differently.
    #[test]
    fn one_item_is_a_batch_of_one() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let sibs = [(a, 1.0), (b, 2.0)];
        for (before, after) in [
            (Some(b), None),
            (None, Some(a)),
            (Some(a), None),
            (None, None),
        ] {
            assert_eq!(
                vec![placement_order(&sibs, before, after)],
                placement_orders(&sibs, before, after, 1),
                "the two forms disagree for before={before:?} after={after:?}"
            );
        }
    }

    #[test]
    fn cycle_detection() {
        // a → b → c  (c's parent is b, b's parent is a, a is root)
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        let edges = vec![(a, None), (b, Some(a)), (c, Some(b))];

        // Moving a under c would make a a descendant of itself → cycle.
        assert!(would_create_cycle(&edges, a, Some(c)));
        // A group cannot be its own parent.
        assert!(would_create_cycle(&edges, b, Some(b)));
        // Moving c under a (a is not below c) is fine.
        assert!(!would_create_cycle(&edges, c, Some(a)));
        // Moving to root is always fine.
        assert!(!would_create_cycle(&edges, b, None));
    }

    #[test]
    fn group_subtree_collects_root_and_descendants() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        let d = Uuid::from_u128(4);
        // a → {b, c}, b → d.
        let edges = vec![(a, None), (b, Some(a)), (c, Some(a)), (d, Some(b))];

        let mut from_a = group_subtree(&edges, a);
        from_a.sort();
        assert_eq!(from_a, vec![a, b, c, d]); // whole subtree, incl. the root

        let mut from_b = group_subtree(&edges, b);
        from_b.sort();
        assert_eq!(from_b, vec![b, d]); // a branch

        assert_eq!(group_subtree(&edges, c), vec![c]); // a leaf is just itself
    }

    #[test]
    fn group_subtree_unknown_root_is_just_itself() {
        let x = Uuid::from_u128(9);
        assert_eq!(group_subtree(&[], x), vec![x]);
    }

    #[test]
    fn group_subtree_terminates_on_a_cycle() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        // Malformed data: a ↔ b parent each other. The visited set must stop the walk.
        let edges = vec![(a, Some(b)), (b, Some(a))];
        let mut sub = group_subtree(&edges, a);
        sub.sort();
        assert_eq!(sub, vec![a, b]);
    }

    #[test]
    fn group_ancestors_walks_up_nearest_first_and_excludes_the_start() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let d = Uuid::from_u128(4);
        // a → b → d.
        let edges = vec![(a, None), (b, Some(a)), (d, Some(b))];
        assert_eq!(group_ancestors(&edges, d), vec![b, a]);
        assert_eq!(group_ancestors(&edges, b), vec![a]);
        assert_eq!(group_ancestors(&edges, a), Vec::<Uuid>::new()); // a root has none
    }

    #[test]
    fn group_ancestors_of_an_unknown_group_is_empty() {
        assert_eq!(group_ancestors(&[], Uuid::from_u128(9)), Vec::<Uuid>::new());
    }

    #[test]
    fn group_ancestors_terminates_on_a_cycle() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let edges = vec![(a, Some(b)), (b, Some(a))];
        // Walking up from `a` reaches `b`, then `a` again — which is the start, already seen.
        assert_eq!(group_ancestors(&edges, a), vec![b]);
    }

    // The two walks must agree about direction: nothing above a group may also be below it, or a
    // scoped caller's breadcrumb would quietly hand them a sibling subtree's membership.
    #[test]
    fn a_groups_ancestors_and_its_subtree_never_overlap() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        let d = Uuid::from_u128(4);
        let edges = vec![(a, None), (b, Some(a)), (c, Some(a)), (d, Some(b))];
        let sub = group_subtree(&edges, b);
        for up in group_ancestors(&edges, b) {
            assert!(!sub.contains(&up), "{up} is both above and below b");
        }
    }

    /// The longest prefix containing the address wins.
    ///
    /// A site inside a region: both ranges contain the node, and the answer is the site.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_longest_matching_prefix_wins(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let region = crate::pgtest::group(&pool, "Japan").await;
        let site = crate::pgtest::group(&pool, "Tokyo").await;
        crate::pgtest::prefix(&pool, region, "10.0.0.0/8").await;
        crate::pgtest::prefix(&pool, site, "10.1.2.0/24").await;
        let node =
            crate::pgtest::node_at(&pool, "sw", "10.1.2.7".parse().expect("addr"), None).await;

        let hits = repo.match_prefixes(&[node], None).await.expect("match");
        assert_eq!(
            hits.len(),
            1,
            "more than the longest match came back: {hits:?}"
        );
        assert_eq!(hits[0].group, site);
        assert_eq!(hits[0].prefix, "10.1.2.0/24");
    }

    /// Two folders claiming the same address at the same length is ambiguous — both come back, so
    /// the caller can show the choice rather than making it.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn two_folders_at_the_same_length_both_come_back(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let a = crate::pgtest::group(&pool, "Site A").await;
        let b = crate::pgtest::group(&pool, "Site B").await;
        crate::pgtest::prefix(&pool, a, "10.1.2.0/24").await;
        crate::pgtest::prefix(&pool, b, "10.1.2.0/24").await;
        let node =
            crate::pgtest::node_at(&pool, "sw", "10.1.2.7".parse().expect("addr"), None).await;

        let hits = repo.match_prefixes(&[node], None).await.expect("match");
        assert_eq!(hits.len(), 2, "the tie was resolved somewhere: {hits:?}");
    }

    /// Put `child` under `parent`. The fixture only makes top-level folders.
    async fn nest(pool: &sqlx::PgPool, child: Uuid, parent: Uuid) {
        sqlx::query("UPDATE node_groups SET parent_id = $1 WHERE id = $2")
            .bind(parent)
            .bind(child)
            .execute(pool)
            .await
            .expect("nest");
    }

    /// 🚨 A node already in the claimed folder, or filed by hand into a child of it, is in place —
    /// the one elsewhere is not (ADR-176 decision 2). Before this, the child's node was proposed back
    /// up into the parent.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_at_or_below_its_claimed_folder_is_in_place(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let site = crate::pgtest::group(&pool, "Tokyo").await;
        let floor = crate::pgtest::group(&pool, "Floor 3").await;
        let grand = crate::pgtest::group(&pool, "Rack 1").await;
        let other = crate::pgtest::group(&pool, "Osaka").await;
        nest(&pool, floor, site).await;
        nest(&pool, grand, floor).await;
        crate::pgtest::prefix(&pool, site, "10.1.2.0/24").await;
        let addr = |s: &str| s.parse().expect("addr");
        let at = crate::pgtest::node_at(&pool, "at", addr("10.1.2.1"), Some(site)).await;
        let below = crate::pgtest::node_at(&pool, "below", addr("10.1.2.2"), Some(grand)).await;
        let away = crate::pgtest::node_at(&pool, "away", addr("10.1.2.3"), Some(other)).await;
        let loose = crate::pgtest::node_at(&pool, "loose", addr("10.1.2.4"), None).await;

        let asked = [at, below, away, loose];
        let hits = repo.match_prefixes(&asked, None).await.expect("match");
        let in_place = repo.nodes_in_place(&hits).await.expect("in place");
        assert_eq!(in_place, HashSet::from([at, below]));

        let (left, hits) = without_in_place(&asked, hits, &in_place);
        let fold = fold_prefix_matches(&left, hits);
        let moved: Vec<Uuid> = fold.matched.iter().map(|m| m.0).collect();
        assert_eq!(moved, vec![away, loose]);
        assert!(fold.unmatched.is_empty() && fold.ambiguous.is_empty());
    }

    /// A folder's subtree reaches its grandchildren and nothing beside it; the whole inventory
    /// includes ungrouped nodes, and a scope narrows it (ADR-176 decision 3).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn nodes_under_walks_the_subtree_or_the_whole_inventory(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let site = crate::pgtest::group(&pool, "Tokyo").await;
        let floor = crate::pgtest::group(&pool, "Floor 3").await;
        let other = crate::pgtest::group(&pool, "Osaka").await;
        nest(&pool, floor, site).await;
        let a = crate::pgtest::node(&pool, "a", 1, Some(site)).await;
        let b = crate::pgtest::node(&pool, "b", 2, Some(floor)).await;
        let c = crate::pgtest::node(&pool, "c", 3, Some(other)).await;
        let d = crate::pgtest::node(&pool, "d", 4, None).await;

        assert_eq!(
            repo.nodes_under(Some(site), None).await.expect("sub"),
            vec![a, b]
        );
        assert_eq!(
            repo.nodes_under(None, None).await.expect("all"),
            vec![a, b, c, d]
        );
        assert_eq!(
            repo.nodes_under(None, Some(&[other]))
                .await
                .expect("scoped"),
            vec![c],
            "a scoped caller got nodes outside its folders"
        );
    }

    /// An address inside no range is simply absent, and a v4 node never matches a v6 range.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_address_outside_every_range_matches_nothing(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let site = crate::pgtest::group(&pool, "Tokyo").await;
        crate::pgtest::prefix(&pool, site, "10.1.2.0/24").await;
        crate::pgtest::prefix(&pool, site, "2001:db8::/32").await;
        let outside =
            crate::pgtest::node_at(&pool, "far", "192.168.9.9".parse().expect("addr"), None).await;
        let v6 =
            crate::pgtest::node_at(&pool, "v6", "2001:db8::1".parse().expect("addr"), None).await;

        let hits = repo
            .match_prefixes(&[outside, v6], None)
            .await
            .expect("match");
        // The v6 node matches its own family's range; the v4 one matches nothing. `<<=` across
        // families is false rather than an error, which is what makes storing both safe.
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].key, v6);
    }

    /// 🚨 The scope narrows the candidate folders.
    ///
    /// Answering with a folder the caller may not see would hand over the subnet layout of a site
    /// whose membership they were refused — the leak `api::groups::visible_groups` clears
    /// `prefixes` to prevent, met again on a different route.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_scoped_caller_is_not_told_about_a_folder_they_cannot_see(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let mine = crate::pgtest::group(&pool, "Mine").await;
        let theirs = crate::pgtest::group(&pool, "Theirs").await;
        crate::pgtest::prefix(&pool, theirs, "10.1.2.0/24").await;
        let node =
            crate::pgtest::node_at(&pool, "sw", "10.1.2.7".parse().expect("addr"), Some(mine))
                .await;

        assert_eq!(
            repo.match_prefixes(&[node], None)
                .await
                .expect("match")
                .len(),
            1,
            "unrestricted, the folder does claim this node"
        );
        assert!(
            repo.match_prefixes(&[node], Some(&[mine]))
                .await
                .expect("match")
                .is_empty(),
            "a scoped caller was told about a folder outside their scope"
        );
    }

    /// And it narrows the nodes: naming an id the caller cannot read answers nothing.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_scoped_caller_learns_nothing_about_a_node_outside_their_scope(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let mine = crate::pgtest::group(&pool, "Mine").await;
        let theirs = crate::pgtest::group(&pool, "Theirs").await;
        crate::pgtest::prefix(&pool, mine, "10.1.2.0/24").await;
        let hidden =
            crate::pgtest::node_at(&pool, "sw", "10.1.2.7".parse().expect("addr"), Some(theirs))
                .await;

        assert!(
            repo.match_prefixes(&[hidden], Some(&[mine]))
                .await
                .expect("match")
                .is_empty(),
            "a node outside the scope was answered for"
        );
    }

    /// A prefix written with host bits set is stored as its network, so it still contains the
    /// address someone typed it from.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_prefix_with_host_bits_still_matches_its_own_network(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let site = crate::pgtest::group(&pool, "Tokyo").await;
        crate::pgtest::prefix(&pool, site, "10.1.2.5/24").await;
        let node =
            crate::pgtest::node_at(&pool, "sw", "10.1.2.9".parse().expect("addr"), None).await;

        let hits = repo.match_prefixes(&[node], None).await.expect("match");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].prefix, "10.1.2.0/24", "the host bits were kept");
    }

    /// `any_prefixes` tells "nothing matched" apart from "there was nothing to match against".
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn any_prefixes_answers_for_the_callers_scope(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let mine = crate::pgtest::group(&pool, "Mine").await;
        let theirs = crate::pgtest::group(&pool, "Theirs").await;
        assert!(
            !repo.any_prefixes(None).await.expect("read"),
            "a fresh database has none"
        );

        crate::pgtest::prefix(&pool, theirs, "10.1.2.0/24").await;
        assert!(repo.any_prefixes(None).await.expect("read"));
        assert!(
            !repo.any_prefixes(Some(&[mine])).await.expect("read"),
            "a range outside the scope was counted"
        );
    }

    // ── The shared fold (moved from `api/nodes.rs` by ADR-131) ──────────────────────────

    /// The fold, without a database: which of the three answers each key lands in.
    #[test]
    fn folding_hits_separates_one_folder_from_two_and_from_none() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (g1, g2) = (Uuid::new_v4(), Uuid::new_v4());
        let hit = |key, group| PrefixHit {
            key,
            group,
            prefix: "10.0.0.0/24".to_string(),
        };
        // `a` is claimed once, `b` twice, `c` not at all — and `a` is named twice in the request.
        let fold = fold_prefix_matches(&[a, b, c, a], vec![hit(a, g1), hit(b, g1), hit(b, g2)]);
        assert_eq!(fold.matched.len(), 1);
        assert_eq!(fold.matched[0].0, a);
        assert_eq!(fold.ambiguous.len(), 1);
        assert_eq!(fold.ambiguous[0].1, vec![g1, g2]);
        assert_eq!(fold.unmatched, vec![c], "a repeated id was answered twice");
    }

    /// One folder carrying two ranges that both contain the address is still one folder.
    #[test]
    fn folding_hits_does_not_call_one_folder_a_tie() {
        let node = Uuid::new_v4();
        let group = Uuid::new_v4();
        let hit = |prefix: &str| PrefixHit {
            key: node,
            group,
            prefix: prefix.to_string(),
        };
        let fold = fold_prefix_matches(&[node], vec![hit("10.0.0.0/24"), hit("10.0.0.0/24")]);
        assert_eq!(fold.matched.len(), 1, "one folder read as a tie");
        assert!(fold.ambiguous.is_empty());
    }

    /// The same fold, keyed by an address — the shape ADR-131's import path uses.
    ///
    /// Worth its own test rather than trusting the generic: `IpAddr` is the key type where a
    /// mixed-family list is normal, and an IPv6 key must not collide with an IPv4 one.
    #[test]
    fn folding_hits_works_the_same_when_the_key_is_an_address() {
        let v4: IpAddr = "192.168.1.10".parse().expect("v4");
        let v6: IpAddr = "2001:db8::1".parse().expect("v6");
        let absent: IpAddr = "10.9.9.9".parse().expect("v4");
        let (g1, g2) = (Uuid::new_v4(), Uuid::new_v4());
        let hit = |key, group, prefix: &str| PrefixHit {
            key,
            group,
            prefix: prefix.to_string(),
        };
        let fold = fold_prefix_matches(
            &[v4, v6, absent],
            vec![
                hit(v4, g1, "192.168.1.0/24"),
                hit(v6, g1, "2001:db8::/32"),
                hit(v6, g2, "2001:db8::/32"),
            ],
        );
        assert_eq!(
            fold.matched.len(),
            1,
            "only the v4 address landed on one folder"
        );
        assert_eq!(fold.matched[0].0, v4);
        assert_eq!(
            fold.matched[0].2, "192.168.1.0/24",
            "the range that matched is reported"
        );
        assert_eq!(fold.ambiguous.len(), 1);
        assert_eq!(fold.ambiguous[0].0, v6);
        assert_eq!(fold.unmatched, vec![absent]);
    }

    /// `PrefixSource` round-trips through serde with the tokens the WebUI branches on.
    ///
    /// The TypeScript side has a `PREFIX_SOURCES` array and builds `t()` keys from it, so a
    /// rename here that nothing compared would render a raw key in both locales at once.
    #[test]
    fn prefix_source_serializes_as_the_tokens_the_web_ui_expects() {
        assert_eq!(
            serde_json::to_string(&PrefixSource::Manual).expect("manual"),
            "\"manual\""
        );
        assert_eq!(
            serde_json::to_string(&PrefixSource::Sync).expect("sync"),
            "\"sync\""
        );
    }

    // ── ADR-131: matching addresses that are not nodes yet, and hand-made ranges ─────────

    /// Longest prefix wins, a same-length tie comes back twice, and an address outside every
    /// range is simply absent.
    ///
    /// The address-keyed twin of `match_prefixes`' own tests. Worth repeating rather than trusting
    /// the shared fold: this query joins against `unnest`, not `nodes`, so the containment and the
    /// `MAX(masklen)` correlation are a second implementation of the same rule.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn matching_addresses_narrows_to_the_longest_prefix(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let broad = crate::pgtest::group(&pool, "broad").await;
        let narrow = crate::pgtest::group(&pool, "narrow").await;
        crate::pgtest::prefix(&pool, broad, "10.0.0.0/8").await;
        crate::pgtest::prefix(&pool, narrow, "10.1.2.0/24").await;

        let inside: IpAddr = "10.1.2.5".parse().expect("addr");
        let broader: IpAddr = "10.9.9.9".parse().expect("addr");
        let outside: IpAddr = "192.0.2.1".parse().expect("addr");
        let hits = repo
            .match_address_prefixes(&[inside, broader, outside], None)
            .await
            .expect("match");
        let fold = fold_prefix_matches(&[inside, broader, outside], hits);
        assert_eq!(fold.matched.len(), 2, "{fold:?}");
        let by_key: HashMap<IpAddr, Uuid> = fold.matched.iter().map(|(k, g, _)| (*k, *g)).collect();
        assert_eq!(by_key[&inside], narrow, "the /24 beat the /8");
        assert_eq!(by_key[&broader], broad);
        assert_eq!(fold.unmatched, vec![outside]);
        assert!(fold.ambiguous.is_empty());
    }

    /// Two folders claiming an address at the same length is reported, never resolved.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn matching_addresses_reports_a_tie_rather_than_choosing(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let a = crate::pgtest::group(&pool, "a").await;
        let b = crate::pgtest::group(&pool, "b").await;
        crate::pgtest::prefix(&pool, a, "192.168.1.0/24").await;
        crate::pgtest::prefix(&pool, b, "192.168.1.0/24").await;

        let addr: IpAddr = "192.168.1.50".parse().expect("addr");
        let hits = repo
            .match_address_prefixes(&[addr], None)
            .await
            .expect("match");
        let fold = fold_prefix_matches(&[addr], hits);
        assert!(fold.matched.is_empty(), "a tie must not be filed");
        assert_eq!(fold.ambiguous.len(), 1);
        let mut claimed = fold.ambiguous[0].1.clone();
        claimed.sort();
        let mut expected = vec![a, b];
        expected.sort();
        assert_eq!(claimed, expected);
    }

    /// 🚨 The key that comes back parses into the address that was sent.
    ///
    /// The projection is `host(addr)`, not `addr::TEXT` — the latter **adds a mask**
    /// (`10.0.0.1/32`), which is the defect `arp.rs` shipped for a release and which here would
    /// make every candidate read as filed nowhere. IPv6 is in the fixture because that is where a
    /// text round trip is most likely to change spelling.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn matching_addresses_returns_keys_that_are_the_addresses_sent(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "mixed").await;
        crate::pgtest::prefix(&pool, g, "192.168.1.0/24").await;
        crate::pgtest::prefix(&pool, g, "2001:db8::/32").await;

        // Deliberately upper-case, so a text comparison rather than a parse would fail here.
        let v6: IpAddr = "2001:DB8::1".parse().expect("v6");
        let v4: IpAddr = "192.168.1.1".parse().expect("v4");
        let hits = repo
            .match_address_prefixes(&[v4, v6], None)
            .await
            .expect("match");
        assert_eq!(hits.len(), 2, "{hits:?}");
        let keys: HashSet<IpAddr> = hits.iter().map(|h| h.key).collect();
        assert!(keys.contains(&v4), "{keys:?}");
        assert!(keys.contains(&v6), "{keys:?}");
        // And the fold agrees, which is the property the import path actually depends on.
        let fold = fold_prefix_matches(&[v4, v6], hits);
        assert_eq!(fold.matched.len(), 2, "{fold:?}");
        assert!(fold.unmatched.is_empty());
    }

    /// An IPv4 address against an IPv6 range is `false`, never an error — so storing both is safe.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn matching_addresses_does_not_cross_address_families(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "v6 only").await;
        crate::pgtest::prefix(&pool, g, "2001:db8::/32").await;

        let v4: IpAddr = "192.168.1.1".parse().expect("v4");
        let v6: IpAddr = "2001:db8::5".parse().expect("v6");
        let hits = repo
            .match_address_prefixes(&[v4, v6], None)
            .await
            .expect("match");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].key, v6);
    }

    /// 🚨 The scope narrows the **folder** side, and nothing else.
    ///
    /// Unlike `match_prefixes` there is no node side to narrow: the addresses are the caller's own
    /// sweep results, which they already hold. What must still be true is that a folder outside the
    /// scope never appears in the answer — that is the leak `visible_groups` clears prefixes to
    /// prevent, and it would be handed over here instead.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn matching_addresses_narrows_the_folder_side_only(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let mine = crate::pgtest::group(&pool, "mine").await;
        let theirs = crate::pgtest::group(&pool, "theirs").await;
        crate::pgtest::prefix(&pool, mine, "10.0.0.0/8").await;
        crate::pgtest::prefix(&pool, theirs, "10.1.2.0/24").await;

        let addr: IpAddr = "10.1.2.5".parse().expect("addr");
        // Unscoped, the /24 wins.
        let unscoped = repo
            .match_address_prefixes(&[addr], None)
            .await
            .expect("match");
        assert_eq!(unscoped.len(), 1);
        assert_eq!(unscoped[0].group, theirs);

        // Scoped to `mine`, the other folder's range is invisible — and the answer falls back to
        // the longest prefix *among the folders the caller may see*, rather than to nothing.
        let scoped = repo
            .match_address_prefixes(&[addr], Some(&[mine]))
            .await
            .expect("match");
        assert_eq!(scoped.len(), 1, "{scoped:?}");
        assert_eq!(scoped[0].group, mine);
        // The address itself was never filtered: it is answered for, which is the asymmetry.
        assert_eq!(scoped[0].key, addr);
    }

    // ── ADR-131 Inc.2: the ranked longest match, against the correlated form it replaced ────

    /// The address match as it was before ADR-131 Inc.2 — kept **only** as the oracle the ranked
    /// form is compared against. It re-scans every range once per candidate row, which is why it
    /// left production: 8.9 s per address against the PoC box's 2,618 ranges.
    const CORRELATED_ADDRESS_MATCH: &str =
        "WITH addrs AS (SELECT DISTINCT a.txt::inet AS addr FROM unnest($1::text[]) AS a(txt)) \
         SELECT host(addrs.addr) AS address, p.group_id AS group_id, p.prefix::TEXT AS prefix \
         FROM addrs \
         JOIN node_group_prefixes p ON addrs.addr <<= p.prefix \
         WHERE ($2::uuid[] IS NULL OR p.group_id = ANY($2)) \
           AND masklen(p.prefix) = ( \
                 SELECT MAX(masklen(q.prefix)) FROM node_group_prefixes q \
                 WHERE addrs.addr <<= q.prefix \
                   AND ($2::uuid[] IS NULL OR q.group_id = ANY($2)))";

    /// The node match as it was before ADR-131 Inc.2 — the same oracle, for `match_prefixes`.
    const CORRELATED_NODE_MATCH: &str =
        "SELECT n.id AS node_id, p.group_id AS group_id, p.prefix::TEXT AS prefix \
         FROM nodes n \
         JOIN node_group_prefixes p ON n.address <<= p.prefix \
         WHERE n.id = ANY($1) \
           AND ($2::uuid[] IS NULL OR n.group_id = ANY($2)) \
           AND ($2::uuid[] IS NULL OR p.group_id = ANY($2)) \
           AND masklen(p.prefix) = ( \
                 SELECT MAX(masklen(q.prefix)) FROM node_group_prefixes q \
                 WHERE n.address <<= q.prefix \
                   AND ($2::uuid[] IS NULL OR q.group_id = ANY($2)))";

    /// Six folders sharing 150 ranges drawn from a deliberately small space, so that `/8 ⊃ /16 ⊃
    /// /24` nesting is everywhere and the same CIDR regularly lands in two folders — the two shapes
    /// a longest match can get wrong. Duplicates of one `(folder, range)` are skipped, not failed.
    async fn tangled_ranges(pool: &sqlx::PgPool) -> Vec<Uuid> {
        let mut groups = Vec::new();
        for i in 0..6 {
            groups.push(crate::pgtest::group(pool, &format!("tangle-{i}")).await);
        }
        for i in 0..150usize {
            let (b, c) = ((i * 3) % 4, (i * 7) % 4);
            let cidr = match i % 3 {
                0 => "10.0.0.0/8".to_owned(),
                1 => format!("10.{b}.0.0/16"),
                _ => format!("10.{b}.{c}.0/24"),
            };
            sqlx::query(
                "INSERT INTO node_group_prefixes (group_id, prefix, description) \
                 VALUES ($1, network($2::inet)::cidr, 'tangle') ON CONFLICT DO NOTHING",
            )
            .bind(groups[(i * 5) % groups.len()])
            .bind(&cidr)
            .execute(pool)
            .await
            .expect("seed a tangled range");
        }
        groups
    }

    /// Addresses across the tangle, plus one no range covers and one IPv6 address.
    fn tangle_addresses() -> Vec<IpAddr> {
        let mut out: Vec<IpAddr> = (0..100u8)
            .map(|i| IpAddr::from([10, i % 5, (i / 5) % 5, i % 250 + 1]))
            .collect();
        out.push("192.0.2.1".parse().expect("outside"));
        out.push("2001:db8::7".parse().expect("v6"));
        out
    }

    /// `(key, group, prefix)` triples as a sorted list, so two answers compare regardless of order.
    fn triples<K: Ord + Copy>(hits: &[PrefixHit<K>]) -> Vec<(K, Uuid, String)> {
        let mut out: Vec<(K, Uuid, String)> = hits
            .iter()
            .map(|h| (h.key, h.group, h.prefix.clone()))
            .collect();
        out.sort();
        out
    }

    /// 🚨 **The ranked address match answers exactly as the correlated one did**, scoped and not.
    ///
    /// The rewrite is a performance change and must not be a behaviour change: the same folders for
    /// the same addresses, and a tie still reported as two rows. The floor on ties is what keeps this
    /// from passing over a fixture that happens to contain none.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_ranked_address_match_answers_as_the_correlated_one_did(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let groups = tangled_ranges(&pool).await;
        let addresses = tangle_addresses();
        let text: Vec<String> = addresses.iter().map(ToString::to_string).collect();

        for scope in [None, Some(&groups[..3])] {
            let ranked = repo
                .match_address_prefixes(&addresses, scope)
                .await
                .expect("ranked");
            let rows: Vec<(String, Uuid, String)> = sqlx::query_as(CORRELATED_ADDRESS_MATCH)
                .bind(&text)
                .bind(scope.map(<[Uuid]>::to_vec))
                .fetch_all(&pool)
                .await
                .expect("correlated");
            let correlated: Vec<PrefixHit<IpAddr>> = rows
                .into_iter()
                .map(|(address, group, prefix)| PrefixHit {
                    key: address.parse().expect("an address"),
                    group,
                    prefix,
                })
                .collect();

            assert_eq!(triples(&ranked), triples(&correlated), "scope {scope:?}");
            assert!(
                ranked.len() > 50,
                "the fixture matched almost nothing: {}",
                ranked.len()
            );
            let fold = fold_prefix_matches(&addresses, ranked);
            if scope.is_none() {
                assert!(
                    !fold.ambiguous.is_empty(),
                    "the fixture produced no tie, so the tie half of the rule went unchecked"
                );
            }
        }
    }

    /// 🚨 **The ranked node match answers exactly as the correlated one did**, on both sides of the
    /// scope — the node side narrows too, which the address match does not.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_ranked_node_match_answers_as_the_correlated_one_did(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let groups = tangled_ranges(&pool).await;
        let mut nodes = Vec::new();
        for (i, addr) in tangle_addresses().into_iter().enumerate().step_by(3) {
            let home = groups[i % groups.len()];
            nodes.push(crate::pgtest::node_at(&pool, &format!("n{i}"), addr, Some(home)).await);
        }

        for scope in [None, Some(&groups[..3])] {
            let ranked = repo.match_prefixes(&nodes, scope).await.expect("ranked");
            let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(CORRELATED_NODE_MATCH)
                .bind(&nodes)
                .bind(scope.map(<[Uuid]>::to_vec))
                .fetch_all(&pool)
                .await
                .expect("correlated");
            let correlated: Vec<PrefixHit<Uuid>> = rows
                .into_iter()
                .map(|(key, group, prefix)| PrefixHit { key, group, prefix })
                .collect();
            assert_eq!(triples(&ranked), triples(&correlated), "scope {scope:?}");
            assert!(!ranked.is_empty(), "scope {scope:?} matched nothing");
        }
    }

    /// 🚨 **A full sweep against thousands of ranges answers promptly** (ADR-131 Inc.2).
    ///
    /// The PoC box held 2,618 ranges; this holds 3,001 and asks about 1,024 addresses — the most one
    /// sweep may carry. The correlated form was addresses × ranges² and would take hours here, so a
    /// generous ceiling still catches a return to it without being sensitive to a slow machine.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_full_sweep_against_thousands_of_ranges_is_matched_promptly(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let mut groups = Vec::new();
        for i in 0..40 {
            groups.push(crate::pgtest::group(&pool, &format!("site-{i}")).await);
        }
        // One /24 per range, spread over 40 folders, plus a /8 over all of them for depth.
        sqlx::query(
            "INSERT INTO node_group_prefixes (group_id, prefix, description) \
             SELECT ($1::uuid[])[1 + (i % 40)], \
                    network(format('10.%s.%s.0/24', i / 256, i % 256)::inet)::cidr, 'scale' \
             FROM generate_series(0, 2999) AS i",
        )
        .bind(&groups)
        .execute(&pool)
        .await
        .expect("seed 3,000 ranges");
        crate::pgtest::prefix(&pool, groups[0], "10.0.0.0/8").await;

        let addresses: Vec<IpAddr> = (0..1024u32)
            .map(|i| IpAddr::from([10, (i / 256) as u8, (i % 256) as u8, 5]))
            .collect();
        let started = std::time::Instant::now();
        let hits = repo
            .match_address_prefixes(&addresses, None)
            .await
            .expect("match");
        let took = started.elapsed();

        let fold = fold_prefix_matches(&addresses, hits);
        assert_eq!(
            fold.matched.len(),
            1024,
            "every address sits in its own /24"
        );
        assert!(fold
            .matched
            .iter()
            .all(|(_, _, prefix)| prefix.ends_with("/24")));
        assert!(
            took < std::time::Duration::from_secs(10),
            "1,024 addresses against 3,001 ranges took {took:?}"
        );
        eprintln!("1,024 addresses against 3,001 ranges: {took:?}");
    }

    /// `canonical_prefix` accepts host bits and normalises them; a non-address is `None`.
    ///
    /// 🚨 And the pool is still usable afterwards — that is the whole reason the probe runs outside
    /// a transaction. A failed statement poisons its transaction, so probing inside the write would
    /// abort the very thing it guards.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn canonicalising_a_prefix_accepts_host_bits_and_refuses_a_non_address(
        pool: sqlx::PgPool,
    ) {
        let repo = GroupRepo::new(pool.clone());
        assert_eq!(
            repo.canonical_prefix("192.168.1.5/24")
                .await
                .expect("probe"),
            Some("192.168.1.0/24".to_string()),
            "a plain ::cidr cast would have rejected this"
        );
        assert_eq!(
            repo.canonical_prefix("2001:db8::1/64")
                .await
                .expect("probe"),
            Some("2001:db8::/64".to_string())
        );
        assert_eq!(
            repo.canonical_prefix("not-an-address")
                .await
                .expect("probe"),
            None
        );
        // The refusal did not take the connection with it.
        assert_eq!(
            repo.canonical_prefix("10.0.0.0/8").await.expect("probe"),
            Some("10.0.0.0/8".to_string())
        );
    }

    /// 🚨 Replacing the hand-made ranges leaves a sync's rows exactly where they are.
    ///
    /// The failure this exists for is not a crash: a plain "replace the folder's list" would delete
    /// rows NetBox owns, NetBox would re-create them on its next run, and the edit would appear to
    /// work and silently undo itself.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn setting_manual_prefixes_never_touches_a_syncs_rows(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "site").await;
        let server = crate::pgtest::netbox_server(&pool, "nb").await;
        sqlx::query(
            "INSERT INTO node_group_prefixes (group_id, prefix, description, netbox_server_id) \
             VALUES ($1, network($2::inet)::cidr, 'from netbox', $3)",
        )
        .bind(g)
        .bind("172.16.0.0/12")
        .bind(server)
        .execute(&pool)
        .await
        .expect("seed sync row");

        repo.set_manual_prefixes(
            g,
            &[
                ("192.168.1.0/24".into(), "office".into()),
                ("10.0.0.0/8".into(), String::new()),
            ],
        )
        .await
        .expect("set");
        assert_eq!(crate::pgtest::rows(&pool, "node_group_prefixes").await, 3);

        // A second write replaces only what this endpoint created.
        repo.set_manual_prefixes(g, &[("192.168.2.0/24".into(), "annex".into())])
            .await
            .expect("set again");
        let listed = repo.list().await.expect("list");
        let folder = listed.first().expect("one folder");
        let mut seen: Vec<(String, PrefixSource)> = folder
            .prefixes
            .iter()
            .map(|p| (p.prefix.clone(), p.source))
            .collect();
        seen.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            seen,
            vec![
                ("172.16.0.0/12".to_string(), PrefixSource::Sync),
                ("192.168.2.0/24".to_string(), PrefixSource::Manual),
            ],
            "the sync row survived both writes and the first manual pair was replaced"
        );

        // Clearing removes every manual row and still leaves the sync's.
        repo.set_manual_prefixes(g, &[]).await.expect("clear");
        assert_eq!(crate::pgtest::rows(&pool, "node_group_prefixes").await, 1);
    }

    /// A hand-made row is **not** swept when a sync prunes what NetBox no longer mentions.
    ///
    /// Migration 0104's header claims this and nothing tested it. It holds because the sweep is
    /// `WHERE netbox_server_id = $1` and `NULL = $1` is never true.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_hand_made_range_survives_a_syncs_stale_sweep(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "site").await;
        let server = crate::pgtest::netbox_server(&pool, "nb").await;
        repo.set_manual_prefixes(g, &[("192.168.1.0/24".into(), "typed".into())])
            .await
            .expect("set");

        // The sweep's own statement, with a cutoff in the future so it would delete anything it
        // was entitled to delete.
        let swept = sqlx::query(
            "DELETE FROM node_group_prefixes \
             WHERE netbox_server_id = $1 AND last_seen_at < now() + interval '1 hour'",
        )
        .bind(server)
        .execute(&pool)
        .await
        .expect("sweep");
        assert_eq!(swept.rows_affected(), 0);
        assert_eq!(crate::pgtest::rows(&pool, "node_group_prefixes").await, 1);
    }

    /// The other direction, decided by ADR-131 decision 6: a sync that learns a hand-made CIDR
    /// **takes the row over**, and it then becomes sweepable.
    ///
    /// This was already how `netbox.rs`'s `ON CONFLICT ... DO UPDATE SET netbox_server_id =
    /// EXCLUDED.netbox_server_id` behaved; it was an accident of the clause rather than a decision.
    /// Pinned here so changing it is deliberate.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_sync_that_learns_a_hand_made_range_takes_it_over(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "site").await;
        let server = crate::pgtest::netbox_server(&pool, "nb").await;
        repo.set_manual_prefixes(g, &[("192.168.1.0/24".into(), "typed".into())])
            .await
            .expect("set");

        // `netbox.rs::upsert_prefix`'s statement, verbatim in shape.
        sqlx::query(
            "INSERT INTO node_group_prefixes \
               (group_id, prefix, description, netbox_server_id, last_seen_at) \
             VALUES ($1, network($2::inet)::cidr, $3, $4, now()) \
             ON CONFLICT (group_id, prefix) DO UPDATE SET \
               description = EXCLUDED.description, \
               netbox_server_id = EXCLUDED.netbox_server_id, \
               last_seen_at = now()",
        )
        .bind(g)
        .bind("192.168.1.0/24")
        .bind("Matsuyama LAN")
        .bind(server)
        .execute(&pool)
        .await
        .expect("sync upsert");

        let listed = repo.list().await.expect("list");
        let folder = listed.first().expect("one folder");
        assert_eq!(folder.prefixes.len(), 1);
        assert_eq!(
            folder.prefixes[0].source,
            PrefixSource::Sync,
            "the row is the sync's now"
        );
        // And `set_manual_prefixes` can no longer remove it — which is what the API's
        // `prefix_owned_by_sync` refusal exists to explain rather than to hide.
        repo.set_manual_prefixes(g, &[]).await.expect("clear");
        assert_eq!(crate::pgtest::rows(&pool, "node_group_prefixes").await, 1);
    }

    /// `sync_owned_prefixes` names only the sync's rows, canonicalised.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn sync_owned_prefixes_lists_only_what_a_sync_wrote(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "site").await;
        let server = crate::pgtest::netbox_server(&pool, "nb").await;
        repo.set_manual_prefixes(g, &[("10.0.0.0/8".into(), String::new())])
            .await
            .expect("set");
        sqlx::query(
            "INSERT INTO node_group_prefixes (group_id, prefix, description, netbox_server_id) \
             VALUES ($1, network($2::inet)::cidr, '', $3)",
        )
        .bind(g)
        .bind("172.16.0.0/12")
        .bind(server)
        .execute(&pool)
        .await
        .expect("seed");
        assert_eq!(
            repo.sync_owned_prefixes(g).await.expect("read"),
            vec!["172.16.0.0/12".to_string()]
        );
    }

    /// Deleting a folder takes its whole subtree — grandchildren included — and every node filed
    /// in any of it, and nothing else (ADR-174). Before, the children moved up to the parent.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn deleting_a_folder_deletes_its_whole_subtree_and_its_nodes(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let top = crate::pgtest::group(&pool, "top").await;
        let doomed = repo
            .create("doomed", GroupType::Site, Some(top), None)
            .await
            .expect("doomed");
        let child = repo
            .create("child", GroupType::Generic, Some(doomed), None)
            .await
            .expect("child");
        let grandchild = repo
            .create("grandchild", GroupType::Generic, Some(child), None)
            .await
            .expect("grandchild");
        let sibling = repo
            .create("sibling", GroupType::Generic, Some(top), None)
            .await
            .expect("sibling");
        crate::pgtest::node(&pool, "in-doomed", 1, Some(doomed)).await;
        crate::pgtest::node(&pool, "in-child", 2, Some(child)).await;
        crate::pgtest::node(&pool, "in-grandchild", 3, Some(grandchild)).await;
        let kept_top = crate::pgtest::node(&pool, "in-top", 4, Some(top)).await;
        let kept_sibling = crate::pgtest::node(&pool, "in-sibling", 5, Some(sibling)).await;
        let kept_loose = crate::pgtest::node(&pool, "ungrouped", 6, None).await;

        let gone = repo.delete(doomed).await.expect("delete");
        assert_eq!(
            gone,
            Some(GroupDeletion {
                groups: 3,
                nodes: 3
            })
        );

        let mut left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM node_groups")
            .fetch_all(&pool)
            .await
            .expect("groups");
        left.sort();
        let mut want = vec![top, sibling];
        want.sort();
        assert_eq!(
            left, want,
            "the parent and the sibling survive, nothing else"
        );
        let mut nodes: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM nodes")
            .fetch_all(&pool)
            .await
            .expect("nodes");
        nodes.sort();
        let mut want = vec![kept_top, kept_sibling, kept_loose];
        want.sort();
        assert_eq!(nodes, want, "only nodes outside the subtree survive");
    }

    /// A folder that does not exist deletes nothing and says so.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn deleting_a_missing_folder_deletes_nothing(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let kept = crate::pgtest::group(&pool, "kept").await;
        crate::pgtest::node(&pool, "n", 1, Some(kept)).await;
        assert_eq!(repo.delete(Uuid::new_v4()).await.expect("delete"), None);
        assert_eq!(crate::pgtest::rows(&pool, "node_groups").await, 1);
        assert_eq!(crate::pgtest::rows(&pool, "nodes").await, 1);
    }

    /// A node outside the subtree that named a deleted node as its dependency parent keeps its
    /// row and loses the parent — the cost ADR-174 accepts, pinned so it is not a surprise.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_dependent_outside_the_subtree_survives_without_its_parent(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let doomed = crate::pgtest::group(&pool, "doomed").await;
        let parent = crate::pgtest::node(&pool, "core-sw", 1, Some(doomed)).await;
        let child = crate::pgtest::node(&pool, "edge-sw", 2, None).await;
        sqlx::query("UPDATE nodes SET parent_id = $1 WHERE id = $2")
            .bind(parent)
            .bind(child)
            .execute(&pool)
            .await
            .expect("set parent");

        repo.delete(doomed).await.expect("delete");

        let left: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT parent_id FROM nodes WHERE id = $1")
                .bind(child)
                .fetch_optional(&pool)
                .await
                .expect("read");
        assert_eq!(
            left,
            Some(None),
            "the dependent survives, its parent link cleared"
        );
    }

    /// The short read of the tree says the same as the full one (ADR-292 decision 3).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_folder_tree_agrees_with_the_full_list(pool: sqlx::PgPool) {
        let repo = GroupRepo::new(pool.clone());
        let site = crate::pgtest::group(&pool, "site-a").await;
        repo.create("floor-1", GroupType::Generic, Some(site), None)
            .await
            .expect("floor");
        let mut tree: Vec<_> = repo
            .folder_tree()
            .await
            .expect("tree")
            .into_iter()
            .map(|f| (f.id, f.name, f.group_type, f.parent_id))
            .collect();
        let mut full: Vec<_> = repo
            .list()
            .await
            .expect("list")
            .into_iter()
            .map(|g| (g.id, g.name, g.group_type, g.parent_id))
            .collect();
        tree.sort();
        full.sort();
        assert_eq!(tree.len(), 2);
        assert_eq!(tree, full);
    }
}
