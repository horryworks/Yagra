// SPDX-License-Identifier: AGPL-3.0-only
//! The node domain: the inventory itself.
//!
//! Everything about a node's identity and its place in the folder tree (`group_id`, `sort_order`,
//! drag placement). A node has no parent node any more (ADR-236): an outage's alerts are grouped
//! when it happens, from the links around it, not from an edge someone wrote down.
//!
//! Two things here are shared rather than local, and both are shared for the same reason: they
//! answer a question more than one surface asks, and the surfaces had drifted.
//!
//!  - [`display_state`] / [`display_states`] — "what state do we show for this node". The alert
//!    engine's opinion when it has one, a coarse recent-RTT probe when it does not. The REST list
//!    applied that fallback and the MCP tools did not, so a just-added node read `ok` on the
//!    dashboard and `unknown` to an AI client asking the same question.
//!  - [`poll_now`] — routing a manual poll to the node's *effective* pool, which may be inherited
//!    from its folder. Resolving that on one surface only publishes to a subject no poller is
//!    listening on, and nothing reports an error.
//!
//! Two node-adjacent reads deliberately live elsewhere: `GET /nodes/:id/assignment` stays with the
//! Pollers view in [`super`] (it answers "which poller holds this", sharing that view's resolution
//! helpers), and `GET /nodes/:id/interfaces` belongs to metrics.

use super::extract::{Admin, ListSlot, RequireManageConfig, RequireView, Scoped, VisibleNode};
use super::util::CreatedId;
use super::{AdminState, ApiError, ApiResult, ApiState};
use crate::runtime::node_display::{state_or_fallback, FALLBACK_FRESH_SECS, FALLBACK_METRICS};
use axum::{
    extract::{Path, Query},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use uuid::Uuid;
use yagra_base::config_backup::AddressMoveBackup;
use yagra_base::groups::placement_order;
use yagra_base::repo::SearchWord;
use yagra_common::{
    DeviceClass, DeviceClassFacts, DeviceClassSource, DnsCheckConfig, Node, NodeId, NodeKind,
    NodeRows, NodeState, UrlCheckConfig,
};

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_nodes,
    suggest_node_tags,
    create_node,
    search_nodes,
    list_group_nodes,
    list_node_inventory,
    node_names_batch,
    get_node,
    delete_node,
    get_node_status,
    poll_node_now,
    set_node_bindings,
    set_node_notes,
    bulk_tag_nodes,
    set_node_group,
    move_nodes,
    delete_nodes,
    preview_move_by_prefix,
    preview_move_by_subtree,
    move_nodes_by_prefix,
    set_node_pool,
    set_node_address,
    bulk_set_node_pool,
    preview_name_from_device,
    apply_name_from_device,
    poll_nodes_now,
    place_node
))]
pub(super) struct Doc;

/// The node routes, merged into `/api/v1` by [`super::router`].
pub(crate) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/nodes", get(list_nodes).post(create_node))
        // The static segments must be registered before `/nodes/:node_id`. `matchit` prioritizes a
        // literal over a parameter regardless of order, but keeping them adjacent is what stops
        // someone "tidying" `search` below the param route and assuming it still works.
        .route("/api/v1/nodes/search", get(search_nodes))
        .route("/api/v1/nodes/tag-suggestions", get(suggest_node_tags))
        .route("/api/v1/nodes/by-group", get(list_group_nodes))
        .route("/api/v1/nodes/inventory", get(list_node_inventory))
        .route("/api/v1/node-names", post(node_names_batch))
        .route("/api/v1/nodes/move", post(move_nodes))
        .route("/api/v1/nodes/delete", post(delete_nodes))
        .route("/api/v1/nodes/tags", post(bulk_tag_nodes))
        .route("/api/v1/nodes/move-preview", post(preview_move_by_prefix))
        .route(
            "/api/v1/nodes/move-preview/subtree",
            post(preview_move_by_subtree),
        )
        .route("/api/v1/nodes/move-by-prefix", post(move_nodes_by_prefix))
        .route("/api/v1/nodes/pool", post(bulk_set_node_pool))
        .route(
            "/api/v1/nodes/name-from-device/preview",
            post(preview_name_from_device),
        )
        .route(
            "/api/v1/nodes/name-from-device",
            post(apply_name_from_device),
        )
        .route("/api/v1/nodes/poll", post(poll_nodes_now))
        .route("/api/v1/nodes/:node_id", get(get_node).delete(delete_node))
        .route("/api/v1/nodes/:node_id/status", get(get_node_status))
        .route("/api/v1/nodes/:node_id/poll", post(poll_node_now))
        .route("/api/v1/nodes/:node_id/bindings", put(set_node_bindings))
        .route("/api/v1/nodes/:node_id/notes", put(set_node_notes))
        .route("/api/v1/nodes/:node_id/group", put(set_node_group))
        .route("/api/v1/nodes/:node_id/pool", put(set_node_pool))
        .route("/api/v1/nodes/:node_id/address", put(set_node_address))
        .route("/api/v1/nodes/:node_id/placement", put(place_node))
}

// ── Display state: the one answer to "how is this node doing?" ───────────────

/// The rolled-up state to display for one node.
///
/// The alert engine's opinion when it has one. When it does not — a just-added node, or right
/// after a core restart before the first sweep — fall back to a recent liveness sample meaning
/// `ok`. **Every surface that reports a node's state must go through this or [`display_states`]**,
/// or the same node reads differently depending on which endpoint you ask.
pub(crate) async fn display_state(st: &ApiState, node: NodeId) -> NodeState {
    let known = st.alerts.node_state(node);
    // One node, one round-trip — and only when the engine has nothing to say. Anything holding a
    // page of nodes takes `display_states` instead, which asks once for the whole page (S20).
    //
    // The scoped freshness probe rather than `latest`: `latest` has **no window**, so this path
    // called a node `ok` off a sample from any time in history while the paged path beside it
    // required one inside `FALLBACK_FRESH_SECS`. One rule, two implementations, two answers about
    // the same node depending on which endpoint was asked (ADR-059 decision 4).
    let fresh = known.is_none()
        && !st
            .store
            .fresh_node_ids_scoped(&FALLBACK_METRICS, FALLBACK_FRESH_SECS, &[node.as_uuid()])
            .await
            .is_empty();
    state_or_fallback(known, fresh)
}

/// [`display_state`] for a page of nodes, in one TSDB query per couple of hundred nodes instead of
/// one per node.
///
/// The engine already holds a state for most nodes; only the unobserved remainder needs the probe,
/// and asking `latest()` per node is N sequential HTTP round-trips — worst right after a restart,
/// when `states` is empty and *every* node takes that path. So the unobserved set is answered by
/// the scoped freshness probe (S20 — scoped to this page, never the whole fleet), and the probe is
/// skipped entirely when nothing is unobserved, which is the steady state.
///
/// ⚠️ A 500-node page is more ids than one query may name. The store splits it; until 2026-09-23
/// nothing did, and past about 430 unobserved nodes the whole page read `unknown`.
pub(crate) async fn display_states(st: &ApiState, nodes: &[NodeId]) -> HashMap<NodeId, NodeState> {
    // ⚠️ `node_states_for`, not `node_states` (ADR-125). The latter clones the whole fleet's state
    // map, and this function is on the hottest read in the product — S20 scoped the TSDB query to
    // the page and left the clone fleet-wide, which is a copy of thousands of entries to look up a
    // few dozen, per request, under the lock the poll ingest path shares.
    let known = st.alerts.node_states_for(nodes);
    let unobserved: Vec<Uuid> = nodes
        .iter()
        .filter(|n| !known.contains_key(n))
        .map(NodeId::as_uuid)
        .collect();
    let fresh: HashSet<Uuid> = if unobserved.is_empty() {
        HashSet::new()
    } else {
        st.store
            .fresh_node_ids_scoped(&FALLBACK_METRICS, FALLBACK_FRESH_SECS, &unobserved)
            .await
            .into_iter()
            .collect()
    };
    nodes
        .iter()
        .map(|n| {
            (
                *n,
                state_or_fallback(known.get(n).copied(), fresh.contains(&n.as_uuid())),
            )
        })
        .collect()
}

// ── Reads ────────────────────────────────────────────────────────────────────

/// One inventory row (mirrors the WebUI `NodeSummary`).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeSummary {
    id: NodeId,
    name: String,
    /// The node's address. `0.0.0.0` (or `::`) means the node **has none** — a Meraki device the
    /// Dashboard reports no LAN IP for, such as a mesh repeater (ADR-175). The column cannot be
    /// empty, so that is how "no address" is stored; it is not an address anything can reach.
    address: String,
    state: NodeState,
    /// Descriptive maker/model for the "name (addr) (vendor) (model)" display.
    vendor: Option<String>,
    model: Option<String>,
    /// The device profile that decides what is collected; `null` on a node with none (ICMP only).
    /// The folder list names it and marks the generic one (ADR-231) — read `fallback` on the
    /// profile to tell which that is.
    profile_id: Option<Uuid>,
    /// The group this node belongs to (for the inventory tree); `null` ⇒ ungrouped.
    group_id: Option<Uuid>,
    /// Manual order within the group (the tree sorts members by this, then by name).
    sort_order: f64,
    /// The node's **own** poll-pool; `null` ⇒ inherited from its folder, else the default pool.
    /// The tree's pool picker edits exactly this value, so it is what marks the active choice —
    /// the *effective* pool (and the poller holding the node) comes from `/nodes/:id/assignment`.
    pool: Option<String>,
    /// **What this node is**, and therefore how it is polled — the value that distinguishes a URL
    /// or DNS monitor from an ordinary ICMP/SNMP device in the inventory.
    ///
    /// Resolved by `NodeKind::resolve`, the same function `GET /nodes/{id}` and the scheduler ask,
    /// so a list row can never disagree with the detail page it opens.
    kind: NodeKind,
    /// A Meraki node's product type as the Dashboard names it — `wireless` (an MR access point),
    /// `switch`, `appliance`, … — and absent on every other node. What the list's "AP" badge is
    /// read from (ADR-168 decision 11): an MR stays `kind: meraki`, so the kind alone cannot say it is
    /// an access point. The detail page reads the same value from `meraki_device.product_type`.
    #[serde(skip_serializing_if = "Option::is_none")]
    meraki_product_type: Option<String>,
    /// `true` on a Meraki access point that is a **mesh repeater**: it has no wired uplink, so the
    /// Dashboard reports no LAN IP for it and its `address` is `0.0.0.0` (ADR-175). Absent
    /// otherwise. What the list's "Repeater" badge is read from.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    meraki_repeater: bool,
    /// What the device is to the cloud service that manages it, on a node of kind `cloud`. Absent
    /// on every other node.
    #[serde(skip_serializing_if = "Option::is_none")]
    cloud_device: Option<yagra_cloud::devices::CloudBinding>,
}

/// One keyset page of the inventory.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodePage {
    nodes: Vec<NodeSummary>,
    /// Pass back as `cursor` for the next page; `null` ⇒ this was the last one. Always `null` in
    /// filter mode, which returns a single capped page by design.
    next_cursor: Option<String>,
    /// Filter mode only: matches exist that this answer does not contain, because the page hit its
    /// cap or the candidate scan hit its ceiling. Always `false` while paging.
    ///
    /// A separate field rather than something the client infers from `nodes.len()`, because once
    /// the server rejects candidates after the query those two stop meaning the same thing: a
    /// filter that scans 5,000 rows and keeps 3 returns three rows and is still incomplete.
    truncated: bool,
}

/// One group's direct members, or several groups' when `groups=` was used. Not keyset-paged — a
/// folder is loaded whole when it is expanded — so it reports truncation instead of offering a
/// cursor.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct GroupNodes {
    nodes: Vec<NodeSummary>,
    truncated: bool,
    /// Which groups this answer actually covers — present only when `groups=` was understood.
    ///
    /// 🚨 **This field is what makes the batch form safe against an older core** (ADR-125), and
    /// without it the failure is silent and wrong rather than loud. `GroupNodesQuery` is a plain
    /// `Deserialize` with no `deny_unknown_fields`, so a core that predates `groups=` **ignores it**
    /// — and with no `group=` either, it falls through to the ungrouped bucket and returns those
    /// nodes with a perfectly ordinary 200. A newer WebUI would read that as "here are the members
    /// of the thirty folders you asked about" and file every ungrouped node under all of them.
    ///
    /// ⚠️ **Inferring coverage from the rows cannot work**: a folder with no members and a folder
    /// that was never asked about both come back as no rows. The set has to be stated.
    ///
    /// `None` for the single-group form, so an older WebUI sees exactly the response it always did.
    #[serde(skip_serializing_if = "Option::is_none")]
    answered: Option<Vec<Uuid>>,
}

/// Keyset pagination query for the node list. Any of `search` / `state` / `kind` / `pool`
/// switches the endpoint into **filter mode** — capped, single page, no cursor — so the Nodes
/// tree's filter never full-loads the fleet into the browser (ui-conventions: search is
/// server-side at scale). Both modes return full [`NodeSummary`] rows so the tree can nest and
/// colour them.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct NodePageQuery {
    pub cursor: Option<Uuid>,
    pub limit: Option<i64>,
    /// Words separated by white space, at most eight; a node is returned when **every** word is a
    /// case-insensitive substring of its name, its address, one of its ports' addresses, or the
    /// name of a folder above it that the caller can see.
    pub search: Option<String>,
    /// Exact IP address of the node, compared as an address (so `2001:DB8::1` finds `2001:db8::1`).
    /// Pair it with `kind=device,meraki` to ask whether a device is already monitored at an address.
    /// A value that is not an IP address is rejected.
    pub address: Option<String>,
    /// Comma-separated display states (`ok` | `warning` | `critical` | `unknown` | `unreachable` |
    /// `maintenance`); empty or absent means every state. An unknown token is rejected rather than
    /// ignored.
    pub state: Option<String>,
    /// Comma-separated monitoring kinds (`wireless_ap` | `meraki` | `cloud` | `url` | `dns` |
    /// `device`); empty or absent means every kind.
    pub kind: Option<String>,
    /// Comma-separated **effective** poll pools — a node's own pool when it sets one, otherwise the
    /// nearest folder ancestor that does, otherwise the default pool. Filtering on the stored column
    /// alone would miss every node that inherits, which is most of them. Pools are named by the
    /// operator, so there is no vocabulary to reject against: an unknown name simply matches
    /// nothing.
    pub pool: Option<String>,
    /// Comma-separated tags; a node is returned when its **effective** tags (its own, plus every
    /// one its folder chain supplies, minus the ones it excludes) hold **any** of them, or **every**
    /// one with `tag_match=all`. Compared exactly as stored, since tags are case-sensitive. An
    /// unknown tag simply matches nothing.
    pub tag: Option<String>,
    /// How the `tag` names combine (ADR-267): `any` (the default) or `all`. Read only with `tag`.
    pub tag_match: Option<crate::alerts::applies_to::TagMatch>,
}

/// Why three of the four filters are applied in-process rather than as a `WHERE` clause — and it
/// is not for want of trying:
///
/// - **state** is not in PostgreSQL at all. It lives in the alert engine's in-memory map, with a
///   TSDB freshness probe as the fallback for nodes the engine has never observed.
/// - **kind** is not a stored column either — it is derived from which single-purpose side table
///   carries a row, and the precedence lives in exactly one place ([`NodeKind::resolve`]). A `CASE`
///   in SQL would be a second answer to "what is this node", which is the thing that type exists to
///   prevent.
/// - **pool** is inherited from the folder tree and deliberately not materialized (ADR-013), so the
///   answer is [`crate::fleet::poolres::PoolResolver`]'s, not a column's.
///
/// So they run over a bounded candidate scan ([`yagra_base::repo::NODE_SCAN_MAX`]), through the same
/// resolvers every other surface asks. What that buys is that a row can never disagree with the
/// filter that selected it. What it costs is the bound: past it the answer is a subset, and
/// `NodePage::truncated` says so rather than letting "no matches" mean "none among the first N".
///
/// **tag** is decided in-process too, by the same fold, but it also narrows the scan: the store
/// keeps only the nodes that may carry a wanted tag ([`yagra_base::repo::TagNarrowing`]), so the
/// bound bites only when that many nodes carry it (ADR-265 Inc.2).
///
/// Each field is a **set**, empty meaning unfiltered (ADR-053 Inc.6). Selecting several states is
/// how an operator asks the question this screen is for — "show me everything that is not healthy"
/// is three states, and with one value per filter it was three separate looks at the tree.
#[derive(Debug, Default, Clone)]
pub(crate) struct NodeFilter {
    pub state: Vec<NodeState>,
    pub kind: Vec<NodeKind>,
    pub pool: Vec<String>,
    /// Effective tags (ADR-265): inherited from the folder chain like `pool`, so the answer is the
    /// [`crate::inventory::tagres::TagResolver`]'s, never the node row's own column.
    pub tag: Vec<String>,
    /// Whether a node must carry one of `tag` or every one (ADR-267). Sets nothing on its own.
    pub tag_match: crate::alerts::applies_to::TagMatch,
}

impl NodeFilter {
    /// Whether anything at all is set. `search` is handled separately — it is the one filter SQL
    /// can serve, so it narrows the scan rather than the survivors.
    pub(crate) fn is_set(&self) -> bool {
        !self.state.is_empty()
            || !self.kind.is_empty()
            || !self.pool.is_empty()
            || !self.tag.is_empty()
    }
}

/// Filter mode's page: the candidate scan, the in-process filters, and whether matches were left
/// out. Returns `(rows, truncated)`.
///
/// Shared by `GET /api/v1/nodes` and the MCP `list_nodes` tool (ADR-042 read parity), because the
/// two answering differently about *which nodes match* is exactly the drift the parity rule
/// exists to stop — and it would be invisible, since each answer looks internally consistent.
pub(crate) async fn filtered_node_page(
    st: &ApiState,
    scope: &super::scope::NodeScope,
    words: &[SearchWord],
    address: Option<IpAddr>,
    filter: &NodeFilter,
    limit: i64,
) -> Result<(Vec<Node>, bool), ApiError> {
    // The scan is only widened past one page when something has to reject candidates after the
    // query. A plain text search rejects nothing, so it stays exactly as cheap as it was — and so
    // does an exact address, which the query itself narrows.
    let scan = if filter.is_set() {
        yagra_base::repo::NODE_SCAN_MAX
    } else {
        limit
    };
    // The tag filter is the one post-query filter the store can narrow for (ADR-265 Inc.2): it
    // keeps every node that MAY carry a wanted tag, and the exact rule below decides. Without it
    // the scan was the first NODE_SCAN_MAX nodes by name, so a tagged node sorting past them was
    // never examined at all.
    let tags = tag_resolver_for(st, filter).await;
    let narrowing = tags
        .as_ref()
        .map(|r| tag_narrowing(r, &filter.tag, filter.tag_match))
        .unwrap_or_default();
    let candidates = st
        .nodes
        .search(scope.group_filter(), words, address, &narrowing, scan)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "search nodes for list", "failed to list nodes")
        })?;
    let scan_hit_ceiling = i64::try_from(candidates.len()).unwrap_or(i64::MAX) >= scan;
    let mut nodes = apply_node_filter(st, candidates, filter, tags.as_ref()).await;
    let over_page = i64::try_from(nodes.len()).unwrap_or(i64::MAX) > limit;
    if over_page {
        nodes.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    Ok((nodes, scan_hit_ceiling || over_page))
}

/// The words of a node search, each carrying the folders it names (ADR-258).
///
/// Shared by the Nodes tree, the node picker and MCP `list_nodes`, so the three cannot read one
/// term three ways. A term of more than [`yagra_common::node_search::MAX_SEARCH_WORDS`] words is
/// refused with 400 `too_many_terms` rather than shortened.
///
/// A word names a folder when the folder's own name holds it; the folder's whole subtree comes
/// with it, so "tokyo" finds a node two folders below Tokyo. 🚨 Only folders the caller can see
/// count: a word that matched a folder above their scope would let them test that folder's name
/// one guess at a time (ADR-014). In skeleton mode there are no folders, and a folder read that
/// fails is a 500 rather than a search that quietly stopped looking at folders.
pub(crate) async fn search_words_for(
    st: &ApiState,
    scope: &super::scope::NodeScope,
    term: &str,
) -> ApiResult<Vec<SearchWord>> {
    let words = yagra_common::node_search::search_words(term).map_err(|_| {
        ApiError::bad_request(
            "too_many_terms",
            format!(
                "a search holds at most {} words",
                yagra_common::node_search::MAX_SEARCH_WORDS
            ),
        )
    })?;
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let Some(admin) = st.admin.as_ref() else {
        return Ok(words.into_iter().map(SearchWord::plain).collect());
    };
    let groups = admin.groups.folder_tree().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list folders for a node search",
            "failed to search nodes",
        )
    })?;
    let folders: Vec<(Uuid, Option<Uuid>, String)> = groups
        .into_iter()
        .map(|g| (g.id, g.parent_id, g.name.to_lowercase()))
        .collect();
    Ok(words
        .into_iter()
        .map(|text| SearchWord {
            folders: folders_named(&folders, scope.group_filter(), &text),
            text,
        })
        .collect())
}

/// Every folder `visible` admits whose name holds `word`, and the subtree under each (ADR-258).
/// `folders` is `(id, parent, lower-cased name)`; `None` for `visible` is an unrestricted caller.
///
/// The children index is built once and every match walked from it, so a one-letter word over a
/// thousand folders is one pass rather than a thousand (the cost ADR-133 found in the WebUI).
fn folders_named(
    folders: &[(Uuid, Option<Uuid>, String)],
    visible: Option<&[Uuid]>,
    word: &str,
) -> Vec<Uuid> {
    let sees = |id: &Uuid| visible.is_none_or(|v| v.contains(id));
    let mut children: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (id, parent, _) in folders {
        if let Some(p) = parent {
            children.entry(*p).or_default().push(*id);
        }
    }
    let mut out: Vec<Uuid> = Vec::new();
    let mut seen: HashSet<Uuid> = HashSet::new();
    let mut stack: Vec<Uuid> = folders
        .iter()
        .filter(|(id, _, name)| sees(id) && name.contains(word))
        .map(|(id, _, _)| *id)
        .collect();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if sees(&id) {
            out.push(id);
        }
        if let Some(kids) = children.get(&id) {
            stack.extend(kids.iter().copied());
        }
    }
    out.sort_unstable();
    out
}

/// Which single-purpose rows each of the given nodes carries, resolved into a [`NodeKind`].
///
/// Each read is a `WHERE node_id = ANY($1)` over the ids it is given. A list page passes one
/// page; Missing IP prefixes and a folder's prefix-gap report pass every node they compare, so
/// the bound is the caller's, not this function's. A node absent from all three sets is a
/// `Device` — which is also what a *failed* read degrades to, matching [`get_node`] and the
/// scheduler, so a transient database error cannot make the list and the detail page disagree
/// about what a node is.
///
/// Shared with the MCP `list_nodes` / `get_node_status` tools (ADR-042 read parity) so the two
/// surfaces answer "what is this node" from one place rather than two.
pub(crate) async fn node_kinds(admin: &AdminState, ids: &[Uuid]) -> HashMap<Uuid, NodeKind> {
    node_kinds_with_products(admin, ids).await.kinds
}

/// Each node's kind, and — for a Meraki node — the Dashboard's product type beside it.
#[derive(Debug, Default)]
pub(crate) struct NodeKinds {
    pub(crate) kinds: HashMap<Uuid, NodeKind>,
    /// A Meraki node's product type (`wireless`, `switch`, …), for the list's "AP" badge
    /// (ADR-168 decision 11). Read in the same query that says the node is a Meraki one.
    pub(crate) meraki_product_types: HashMap<Uuid, String>,
    /// The Meraki access points that are mesh repeaters (ADR-175), from the same read.
    pub(crate) meraki_repeaters: HashSet<Uuid>,
    /// What another cloud service's device is (ADR-299), from the read that says it is one.
    pub(crate) cloud_devices: HashMap<Uuid, yagra_cloud::devices::CloudBinding>,
}

/// [`node_kinds`], keeping the Meraki product types the kind was read from.
pub(crate) async fn node_kinds_with_products(admin: &AdminState, ids: &[Uuid]) -> NodeKinds {
    let (wireless_ap, meraki_products, cloud, url, dns) = tokio::join!(
        async {
            admin
                .wireless
                .filter_ap_nodes(ids)
                .await
                .unwrap_or_default()
        },
        async {
            admin
                .meraki_devices
                .product_types(ids)
                .await
                .unwrap_or_default()
        },
        async { admin.cloud_devices.bindings(ids).await.unwrap_or_default() },
        async { admin.url_checks.filter_url(ids).await.unwrap_or_default() },
        async { admin.dns_checks.filter_dns(ids).await.unwrap_or_default() },
    );
    let meraki_repeaters = meraki_products
        .iter()
        .filter(|(_, p)| p.mesh_repeater)
        .map(|(id, _)| *id)
        .collect();
    let meraki_product_types: HashMap<Uuid, String> = meraki_products
        .into_iter()
        .map(|(id, p)| (id, p.product_type))
        .collect();
    let kinds = resolve_kinds(
        ids,
        &KindSets {
            wireless_ap,
            meraki: meraki_product_types.keys().copied().collect(),
            cloud: cloud.keys().copied().collect(),
            url,
            dns,
        },
    );
    NodeKinds {
        kinds,
        meraki_product_types,
        meraki_repeaters,
        cloud_devices: cloud,
    }
}

/// One membership set per side table a node's kind is read from — the inputs to [`resolve_kinds`].
/// A struct rather than several `&HashSet` parameters of the same type, which is exactly where two get
/// swapped without a compile error (`extensibility.md` §3).
#[derive(Default)]
struct KindSets {
    wireless_ap: HashSet<Uuid>,
    meraki: HashSet<Uuid>,
    cloud: HashSet<Uuid>,
    url: HashSet<Uuid>,
    dns: HashSet<Uuid>,
}

/// The pure half of [`node_kinds`]: the membership sets into one kind per id.
///
/// Split out so the precedence can be tested without a database. It must stay a *call* to
/// `NodeKind::resolve` — writing the `if meraki … else if url …` chain here would be a second
/// answer to "what is this node", which is the thing `NodeKind` exists to prevent.
fn resolve_kinds(ids: &[Uuid], sets: &KindSets) -> HashMap<Uuid, NodeKind> {
    ids.iter()
        .map(|id| {
            let kind = NodeKind::resolve(NodeRows {
                wireless_ap: sets.wireless_ap.contains(id),
                meraki: sets.meraki.contains(id),
                cloud: sets.cloud.contains(id),
                url: sets.url.contains(id),
                dns: sets.dns.contains(id),
            });
            (*id, kind)
        })
        .collect()
}

/// What a node list adds to the stored rows: each node's display state and its resolved kind — the
/// two reads `GET /nodes` and `/mcp`'s `list_nodes` must answer identically (ADR-042 read parity,
/// ADR-184). Run concurrently; skeleton mode has no side tables, so every kind is `device`, the
/// same degradation a failed read takes.
pub(crate) async fn node_enrichment(
    st: &ApiState,
    ids: &[NodeId],
) -> (HashMap<NodeId, NodeState>, NodeKinds) {
    let uuids: Vec<Uuid> = ids.iter().map(|n| n.as_uuid()).collect();
    let kinds = async {
        match st.admin.as_ref() {
            Some(admin) => node_kinds_with_products(admin, &uuids).await,
            None => NodeKinds::default(),
        }
    };
    tokio::join!(display_states(st, ids), kinds)
}

/// Enrich raw `Node` rows into UI [`NodeSummary`] rows: live display state, tree sort order, and
/// the node's resolved kind. Shared by the paged fleet list and the per-group lazy tree load so both
/// paths produce identical rows — and, since ADR-146, the pins read, for the same reason.
pub(super) async fn build_node_summaries(
    st: &ApiState,
    nodes: Vec<Node>,
    known_orders: HashMap<Uuid, f64>,
) -> Vec<NodeSummary> {
    let ids: Vec<Uuid> = nodes.iter().map(|n| n.id.as_uuid()).collect();
    let node_ids: Vec<NodeId> = nodes.iter().map(|n| n.id).collect();
    // 🚨 **Only the rows whose order is not already in hand** (ADR-133). The by-group reads
    // `ORDER BY sort_order` and now project it, so they arrive with the answer and this asks
    // nothing — one fewer PostgreSQL connection held concurrently on the hottest list in the
    // product, which is the arithmetic `LIST_SEATS` is sized against. The paged and search paths
    // still come through `NODE_COLUMNS` alone and still pay for the second read; widening that
    // projection would put `sort_order` on every row the MCP `list_nodes` tool serves, for a field
    // it does not have.
    let missing: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| !known_orders.contains_key(id))
        .collect();
    // Skeleton mode has no ordering; a read failure degrades the ordering, never the list.
    let orders = async {
        match st.admin.as_ref() {
            Some(admin) if !missing.is_empty() => {
                let mut orders = admin
                    .repo
                    .node_sort_orders(&missing)
                    .await
                    .unwrap_or_default();
                orders.extend(known_orders);
                orders
            }
            _ => known_orders,
        }
    };
    // Up to five independent reads — four PostgreSQL, one TSDB — on the hottest list in the
    // product: every tree page, every debounced search keystroke, every lazy folder expand runs
    // them. None needs another's answer, so they overlap rather than queue (the shape
    // `interface_heatmap` uses for its per-link fan-out) and the wall clock is the slowest one, not
    // their sum. The two that `node_kinds` added are the price of the list agreeing with the detail
    // page; the cheaper-looking alternative — the three `node_ids()` full-table reads the scheduler
    // uses — is unbounded in how many monitors exist and returns rows this page cannot use.
    //
    // ⚠️ **"Up to", since ADR-133**: a lazy folder expand arrives with its orders already read and
    // spends four, not five. The wall clock barely moves — they were always parallel — but the
    // number of connections one request holds at its peak does, and that is what a pool of 20
    // against eight `ListSlot` seats is measured against.
    let (orders, (states, mut kinds)) = tokio::join!(orders, node_enrichment(st, &node_ids));
    nodes
        .into_iter()
        .map(|n| NodeSummary {
            state: states.get(&n.id).copied().unwrap_or(NodeState::Unknown),
            sort_order: orders.get(&n.id.as_uuid()).copied().unwrap_or(0.0),
            kind: kinds
                .kinds
                .get(&n.id.as_uuid())
                .copied()
                .unwrap_or(NodeKind::Device),
            meraki_product_type: kinds.meraki_product_types.remove(&n.id.as_uuid()),
            meraki_repeater: kinds.meraki_repeaters.contains(&n.id.as_uuid()),
            cloud_device: kinds.cloud_devices.remove(&n.id.as_uuid()),
            id: n.id,
            name: n.name,
            address: n.address.to_string(),
            vendor: n.vendor,
            model: n.model,
            profile_id: n.profile.map(|p| p.as_uuid()),
            group_id: n.group.map(|g| g.as_uuid()),
            pool: n.pool,
        })
        .collect()
}

#[utoipa::path(
    get, path = "/api/v1/nodes", tag = "nodes",
    params(NodePageQuery),
    responses(
        (status = 200, description = "One keyset page of the inventory, or a single capped page in search mode", body = NodePage),
        (status = 400, description = "An unknown state or kind token, an address that is not an IP address, or a search of more than eight words (`too_many_terms`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
        (status = 503, description = "Too many inventory reads in flight — retry shortly (`list_busy`)", body = super::error::ErrorBody),
    ),
)]
async fn list_nodes(
    _perm: RequireView,
    // A seat at the fleet-scale reads (ADR-125). After the permission guard, before the work: an
    // unauthenticated caller must not be able to occupy one.
    _seat: ListSlot,
    Scoped(scope): Scoped,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Query(q): Query<NodePageQuery>,
) -> ApiResult<Json<NodePage>> {
    let limit = q
        .limit
        .unwrap_or(100)
        .clamp(1, yagra_base::repo::NODE_SEARCH_MAX);
    let words = search_words_for(&st, &scope, q.search.as_deref().unwrap_or("")).await?;
    let address = parse_address_filter(q.address.as_deref())?;
    let filter = parse_node_filter(
        q.state.as_deref(),
        q.kind.as_deref(),
        q.pool.as_deref(),
        q.tag.as_deref(),
        q.tag_match,
    )?;
    // Filter mode: any of search / address / state / kind / pool returns a single capped page (no
    // keyset cursor) — the tree narrows the fleet without loading it.
    if !words.is_empty() || address.is_some() || filter.is_set() {
        let (nodes, truncated) =
            filtered_node_page(&st, &scope, &words, address, &filter, limit).await?;
        return Ok(Json(NodePage {
            nodes: build_node_summaries(&st, nodes, HashMap::new()).await,
            next_cursor: None,
            truncated,
        }));
    }
    // Fetch one extra row to tell "exactly a full page" from "a full page with more after it",
    // so the client never makes a trailing request that returns an empty page at the boundary.
    // Scoping is a `WHERE` predicate, so it composes with the cursor rather than perturbing it —
    // a scoped page is simply shorter, and the cursor still advances by node id.
    let mut nodes = st
        .nodes
        .list_page(scope.group_filter(), q.cursor, limit + 1)
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "list nodes", "failed to list nodes"))?;
    let has_more = i64::try_from(nodes.len()).unwrap_or(i64::MAX) > limit;
    if has_more {
        nodes.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    let next_cursor = if has_more {
        nodes.last().map(|n| n.id.to_string())
    } else {
        None
    };
    Ok(Json(NodePage {
        nodes: build_node_summaries(&st, nodes, HashMap::new()).await,
        next_cursor,
        // Paging is not truncation: `next_cursor` already says there is more, and a client that
        // read both would show a "results were cut" notice on every page but the last.
        truncated: false,
    }))
}

/// One node in the inventory read (ADR-249): who it is and what it reported about itself.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeInventoryRow {
    id: NodeId,
    name: String,
    /// The node's address. `0.0.0.0` (or `::`) means the node has none (see `NodeSummary.address`).
    address: String,
    /// What this node is, resolved the way `GET /api/v1/nodes` resolves it.
    kind: NodeKind,
    /// The state the node list shows for it.
    state: NodeState,
    /// The node's folder; `null` ⇒ ungrouped.
    group_id: Option<Uuid>,
    vendor: Option<String>,
    model: Option<String>,
    /// The name the device gives itself (`sysName`); `null` ⇒ not read yet.
    sys_name: Option<String>,
    /// The OS / software version the device last reported (ADR-138), and for an imported wireless
    /// access point the version its controller reports — the detail's `wireless.ap.sw_version`.
    /// `null` ⇒ not known. Observed, so it can trail an upgrade.
    os_version: Option<String>,
    /// The serial number, as `GET /api/v1/nodes/{node_id}` gives it (ADR-147): what the device
    /// reported (a stack lists every member, joined with `, `), else the serial of its Meraki
    /// binding — and for an imported wireless access point, the serial its controller reports.
    /// `null` ⇒ not known.
    serial_number: Option<String>,
    /// The device's MAC address, lower-case and colon-separated: for an imported wireless access
    /// point the one its controller reports, for a Meraki node the one the Dashboard lists.
    /// `null` on every other node, and when neither reported one.
    mac: Option<String>,
    /// What kind of device this is (ADR-284), as `GET /api/v1/nodes/{node_id}` gives it; `null` ⇒
    /// Yagra has no signal saying. Always `null` for a URL or DNS monitor.
    device_class: Option<DeviceClass>,
    /// Which signal decided `device_class`; `null` exactly when it is.
    device_class_source: Option<DeviceClassSource>,
}

/// One keyset page of the inventory read.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeInventoryPage {
    nodes: Vec<NodeInventoryRow>,
    /// Pass back as `cursor` for the next page; `null` ⇒ this was the last one.
    next_cursor: Option<String>,
}

/// Keyset paging for the inventory read: the same `cursor` / `limit` as `GET /api/v1/nodes`.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct NodeInventoryQuery {
    /// `next_cursor` from the previous page; absent for the first.
    pub cursor: Option<Uuid>,
    /// Page size, 1–500 (default 100).
    pub limit: Option<i64>,
}

/// Every node with its observed identity — serial number, OS version, `sysName` — one keyset page
/// at a time, ordered by node id (ADR-249).
///
/// For a script that reconciles this inventory against another system: the same fields
/// `GET /api/v1/nodes/{node_id}` gives, for a whole page in one request. A wireless access point
/// that has not been imported as a node is not listed; `GET /api/v1/wireless/aps` lists those.
#[utoipa::path(
    get, path = "/api/v1/nodes/inventory", tag = "nodes",
    params(NodeInventoryQuery),
    responses(
        (status = 200, description = "One keyset page of nodes with their serial number and OS version", body = NodeInventoryPage),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
        (status = 503, description = "Too many inventory reads in flight — retry shortly (`list_busy`), or this deployment has no inventory store", body = super::error::ErrorBody),
    ),
)]
async fn list_node_inventory(
    _perm: RequireView,
    // A seat at the fleet-scale reads (ADR-125), for the reason `list_nodes` takes one: a page
    // here runs the same enrichment over up to 500 nodes.
    _seat: ListSlot,
    Scoped(scope): Scoped,
    admin: Admin,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Query(q): Query<NodeInventoryQuery>,
) -> ApiResult<Json<NodeInventoryPage>> {
    let limit = q
        .limit
        .unwrap_or(100)
        .clamp(1, yagra_base::repo::NODE_SEARCH_MAX);
    // One row past the page, as `list_nodes` does, so the last full page says so itself.
    let mut rows = admin
        .repo
        .inventory_page(scope.group_filter(), q.cursor, limit + 1)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "node inventory", "failed to read the inventory")
        })?;
    let has_more = i64::try_from(rows.len()).unwrap_or(i64::MAX) > limit;
    if has_more {
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    let next_cursor = if has_more {
        rows.last().map(|r| r.node.id.to_string())
    } else {
        None
    };
    let ids: Vec<NodeId> = rows.iter().map(|r| r.node.id).collect();
    let (states, kinds) = node_enrichment(&st, &ids).await;
    let kind_of = |id: NodeId| {
        kinds
            .kinds
            .get(&id.as_uuid())
            .copied()
            .unwrap_or(NodeKind::Device)
    };
    let mut classes = device_classes(
        &admin,
        rows.iter().map(|r| DeviceClassInput {
            id: r.node.id,
            kind: kind_of(r.node.id),
            address: r.node.address,
            meraki_product_type: r.meraki_product_type.as_deref(),
            profile_category: r
                .profile_category
                .as_deref()
                .and_then(yagra_common::ProfileCategory::from_token),
        }),
    )
    .await;
    let nodes = rows
        .into_iter()
        .map(|r| NodeInventoryRow {
            device_class: classes.get(&r.node.id).map(|c| c.0),
            device_class_source: classes.remove(&r.node.id).map(|c| c.1),
            state: states
                .get(&r.node.id)
                .copied()
                .unwrap_or(NodeState::Unknown),
            kind: kinds
                .kinds
                .get(&r.node.id.as_uuid())
                .copied()
                .unwrap_or(NodeKind::Device),
            // The detail page's rule (ADR-147 decision 7), then the access point's own entry.
            serial_number: or_nonblank(
                or_nonblank(
                    or_nonblank(r.serial_number, r.meraki_serial.as_deref()),
                    r.cloud_serial.as_deref(),
                ),
                r.ap_serial.as_deref(),
            ),
            mac: inventory_mac([
                r.ap_mac.as_deref(),
                r.meraki_mac.as_deref(),
                r.cloud_mac.as_deref(),
            ]),
            // The node's own reading, then the access point's entry (ADR-249 decision 9) — what
            // the detail shows as `os_version`, or else as `wireless.ap.sw_version`.
            os_version: or_nonblank(r.os_version, r.ap_sw_version.as_deref()),
            id: r.node.id,
            name: r.node.name,
            address: r.node.address.to_string(),
            group_id: r.node.group.map(|g| g.as_uuid()),
            vendor: r.node.vendor,
            model: r.node.model,
            sys_name: r.sys_name,
        })
        .collect();
    Ok(Json(NodeInventoryPage { nodes, next_cursor }))
}

/// What [`device_classes`] needs about one node, beyond its id.
pub(crate) struct DeviceClassInput<'a> {
    pub id: NodeId,
    pub kind: NodeKind,
    pub address: IpAddr,
    pub meraki_product_type: Option<&'a str>,
    pub profile_category: Option<yagra_common::ProfileCategory>,
}

/// Each node's device class and the signal that decided it (ADR-284), for the inventory read, the
/// node detail and MCP `get_node_status` alike, so the three cannot answer differently. A node no
/// signal classifies is absent.
///
/// The neighbour read (signal 4) is asked only for the nodes the stronger signals left open, and
/// only for nodes that have an address. Best effort like the other detail facts: a failed read is
/// logged and reads as "no neighbour said", which leaves those nodes unclassified rather than
/// failing the whole response.
pub(crate) async fn device_classes<'a>(
    admin: &super::AdminState,
    nodes: impl IntoIterator<Item = DeviceClassInput<'a>>,
) -> HashMap<NodeId, (DeviceClass, DeviceClassSource)> {
    let mut out = HashMap::new();
    let mut open: Vec<DeviceClassInput<'a>> = Vec::new();
    for n in nodes {
        let facts = DeviceClassFacts {
            kind: n.kind,
            meraki_product_type: n.meraki_product_type,
            profile_category: n.profile_category,
            advertised: &[],
        };
        match yagra_common::device_class::decide(facts) {
            Some(c) => {
                out.insert(n.id, c);
            }
            // Only a device can be named by a neighbour; a URL or DNS monitor never is.
            None if matches!(
                n.kind,
                NodeKind::Device | NodeKind::Meraki | NodeKind::Cloud
            ) && !n.address.is_unspecified() =>
            {
                open.push(n);
            }
            None => {}
        }
    }
    if open.is_empty() {
        return out;
    }
    let addresses: Vec<String> = open.iter().map(|n| n.address.to_string()).collect();
    let advertised = match admin.neighbors.advertised_capabilities(&addresses).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read advertised capabilities for device classes");
            return out;
        }
    };
    for n in open {
        let Some(caps) = advertised.get(&n.address) else {
            continue;
        };
        let facts = DeviceClassFacts {
            kind: n.kind,
            meraki_product_type: n.meraki_product_type,
            profile_category: n.profile_category,
            advertised: caps,
        };
        if let Some(c) = yagra_common::device_class::decide(facts) {
            out.insert(n.id, c);
        }
    }
    out
}

/// The MAC an inventory row carries (ADR-249 decision 10): an access point's entry first, then a
/// Meraki device's Dashboard listing, then a cloud service's, trimmed and lower-cased so all read
/// the same way. A node has at most one of them.
fn inventory_mac(listed: [Option<&str>; 3]) -> Option<String> {
    listed
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|m| !m.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Parse the list's exact-address filter at the edge, for both the REST list and the MCP tool
/// (ADR-139 Inc.2).
///
/// Refused rather than dropped: a filter that silently fell away would answer with the whole fleet,
/// and the caller that sends it — the add-node dialog's duplicate check — would read that as "a
/// device is already monitored here".
pub(crate) fn parse_address_filter(raw: Option<&str>) -> Result<Option<IpAddr>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<IpAddr>().map(Some).map_err(|_| {
        ApiError::bad_request(
            "invalid_address",
            format!("address {raw:?} is not a valid IP address"),
        )
    })
}

/// Parse the three set filters, in one place, for both the REST edge and the MCP tool.
///
/// Same spelling as every other set in the API (ADR-053): comma-separated, empty means unfiltered,
/// an unknown token is a 400 rather than being dropped — a filter that silently widens is one an
/// operator reads as "there are no Meraki nodes".
///
/// ⚠️ **`pool` is the exception, and it is not an oversight.** State and kind are closed
/// vocabularies this build owns, so a token outside them is a mistake worth reporting. A pool is a
/// name the operator invented; there is no list to check against, and refusing an unrecognised one
/// would mean an empty pool could not be asked about.
pub(crate) fn parse_node_filter(
    state: Option<&str>,
    kind: Option<&str>,
    pool: Option<&str>,
    tag: Option<&str>,
    tag_match: Option<crate::alerts::applies_to::TagMatch>,
) -> Result<NodeFilter, ApiError> {
    Ok(NodeFilter {
        state: super::util::parse_set_with(
            "invalid_state",
            "state",
            state,
            |s| {
                format!(
                    "unknown node state {s:?}; must be one of: {}",
                    super::util::token_list(NodeState::ALL.iter().map(|v| v.as_str()))
                )
            },
            NodeState::from_token,
        )?,
        kind: super::util::parse_set_with(
            "invalid_kind",
            "kind",
            kind,
            |s| {
                format!(
                    "unknown node kind {s:?}; must be one of: {}",
                    super::util::token_list(NodeKind::ALL.iter().map(|v| v.as_str()))
                )
            },
            NodeKind::from_token,
        )?,
        pool: super::util::split_set(pool),
        // Like `pool`, a tag is a name the operator invented, so an unknown one matches nothing.
        tag: super::util::split_set(tag),
        tag_match: tag_match.unwrap_or_default(),
    })
}

/// Keep the candidates that match `filter`, asking the one resolver that owns each question.
///
/// Each resolver is consulted only when its filter is set — a state filter must not pay for the
/// folder tree, and a pool filter must not pay for a TSDB freshness probe. `search` already
/// applied the caller's scope, so nothing here can widen it.
/// The tag resolver a filter needs, or `None` when it names no tag — read once per request, so
/// the store's narrowing and the exact rule fold the same folder tree.
async fn tag_resolver_for(
    st: &ApiState,
    filter: &NodeFilter,
) -> Option<crate::inventory::tagres::TagResolver> {
    match (filter.tag.is_empty(), st.admin.as_ref()) {
        (true, _) => None,
        (false, Some(admin)) => Some(super::util::tag_resolver(admin).await),
        // Skeleton mode has no folders, so a node's effective tags are its own.
        (false, None) => Some(crate::inventory::tagres::TagResolver::empty()),
    }
}

/// The store narrowings for a tag filter (ADR-265 Inc.2, ADR-267): one naming every wanted tag
/// when any one is enough, one per tag when every one is needed. A node carrying all the tags
/// passes each per-tag narrowing, so the second is still a superset — and it is far smaller when
/// one tag is common and another rare, which is the case the scan ceiling would otherwise cut.
fn tag_narrowing(
    resolver: &crate::inventory::tagres::TagResolver,
    want: &[String],
    tag_match: crate::alerts::applies_to::TagMatch,
) -> Vec<yagra_base::repo::TagNarrowing> {
    let one = |tags: &[String]| yagra_base::repo::TagNarrowing {
        tags: tags.to_vec(),
        folders: resolver.folders_carrying(tags),
    };
    match tag_match {
        crate::alerts::applies_to::TagMatch::Any => vec![one(want)],
        // Capped: any subset of the per-tag narrowings is still a superset of the nodes carrying
        // every tag, so a long list costs the query no more than `TAG_NARROWINGS_MAX` predicates
        // and the exact rule still weighs every tag.
        crate::alerts::applies_to::TagMatch::All => want
            .iter()
            .take(TAG_NARROWINGS_MAX)
            .map(|t| one(std::slice::from_ref(t)))
            .collect(),
    }
}

/// The most per-tag narrowings an every-tag filter hands the store. Each is a predicate and two
/// bound values; past a handful, another one hardly shortens the scan.
const TAG_NARROWINGS_MAX: usize = 8;

async fn apply_node_filter(
    st: &ApiState,
    nodes: Vec<Node>,
    filter: &NodeFilter,
    tags: Option<&crate::inventory::tagres::TagResolver>,
) -> Vec<Node> {
    if !filter.is_set() {
        return nodes;
    }
    let ids: Vec<Uuid> = nodes.iter().map(|n| n.id.as_uuid()).collect();
    let node_ids: Vec<NodeId> = nodes.iter().map(|n| n.id).collect();
    let states = async {
        if filter.state.is_empty() {
            HashMap::new()
        } else {
            display_states(st, &node_ids).await
        }
    };
    let kinds = async {
        match (filter.kind.is_empty(), st.admin.as_ref()) {
            (false, Some(admin)) => node_kinds(admin, &ids).await,
            // Skeleton mode has no side tables, so every node is a plain device — which is what
            // `build_node_summaries` reports for the same rows, so the two still agree.
            _ => HashMap::new(),
        }
    };
    let pools = async {
        match (filter.pool.is_empty(), st.admin.as_ref()) {
            (false, Some(admin)) => Some(super::util::pool_resolver(admin).await),
            _ => None,
        }
    };
    let (states, kinds, pools) = tokio::join!(states, kinds, pools);
    nodes
        .into_iter()
        .filter(|n| {
            // An empty set is "no filter", never "match nothing" — the same rule the SQL sets use
            // (a NULL bind rather than an empty array, `analysis/repo.rs::search_findings`).
            if !filter.state.is_empty() {
                let have = states
                    .get(&n.id)
                    .copied()
                    .unwrap_or(yagra_common::NodeState::Unknown);
                if !filter.state.contains(&have) {
                    return false;
                }
            }
            if !filter.kind.is_empty() {
                let have = kinds
                    .get(&n.id.as_uuid())
                    .copied()
                    .unwrap_or(NodeKind::Device);
                if !filter.kind.contains(&have) {
                    return false;
                }
            }
            if !filter.pool.is_empty() {
                let have = pools
                    .as_ref()
                    .map_or(yagra_bus::DEFAULT_POOL, |r| r.resolve_pool(n));
                if !filter.pool.iter().any(|w| w == have) {
                    return false;
                }
            }
            // The store's narrowing (`tag_narrowing`) kept only a superset: every node that may
            // carry one of the tags, or for `all` one that may carry each of the first few. The
            // exact rule, every tag included, is decided here (ADR-267).
            if let Some(resolver) = tags {
                if !crate::alerts::applies_to::carries(
                    &resolver.effective(n),
                    &filter.tag,
                    filter.tag_match,
                ) {
                    return false;
                }
            }
            true
        })
        .collect()
}

/// Query for the tag picker in the Nodes tree's filter (ADR-265).
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct TagSuggestQuery {
    /// Text typed so far. Empty or absent returns the tags carried by the most nodes; otherwise
    /// the tags holding it (case-insensitive), the ones starting with it first.
    q: Option<String>,
    /// How many to return (1 to 50, default 20).
    limit: Option<u32>,
    /// Comma-separated tags already chosen. Their counts come back in `chosen` whether or not they
    /// match `q`, so the picker can show a count beside every ticked tag.
    chosen: Option<String>,
}

/// One tag and how many nodes the caller can see carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct TagCount {
    pub tag: String,
    /// Visible nodes whose effective tags hold this one.
    pub nodes: u64,
}

/// The tag picker's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct TagSuggestions {
    pub tags: Vec<TagCount>,
    /// How many more tags matched than were returned.
    pub more: u64,
    /// The counts of the tags named in `chosen`, in the order named; 0 when no visible node
    /// carries one.
    pub chosen: Vec<TagCount>,
}

/// Rank the counted tags for the picker. Pure, so the order is tested without a database.
///
/// No text: most-carried first. Text: case-insensitive substring, the tags that **start** with it
/// before the rest, then most-carried, then by name, so `co` offers `core` before `telco`.
fn rank_tag_suggestions(counts: HashMap<String, u64>, typed: &str, limit: usize) -> TagSuggestions {
    let needle = typed.trim().to_lowercase();
    let mut hits: Vec<(bool, TagCount)> = counts
        .into_iter()
        .filter_map(|(tag, nodes)| {
            let low = tag.to_lowercase();
            if needle.is_empty() {
                Some((false, TagCount { tag, nodes }))
            } else if low.contains(&needle) {
                Some((low.starts_with(&needle), TagCount { tag, nodes }))
            } else {
                None
            }
        })
        .collect();
    hits.sort_by(|(pa, a), (pb, b)| {
        pb.cmp(pa)
            .then_with(|| b.nodes.cmp(&a.nodes))
            .then_with(|| a.tag.cmp(&b.tag))
    });
    let more = u64::try_from(hits.len().saturating_sub(limit)).unwrap_or(u64::MAX);
    hits.truncate(limit);
    TagSuggestions {
        tags: hits.into_iter().map(|(_, t)| t).collect(),
        more,
        chosen: Vec::new(),
    }
}

/// The counts of the chosen tags, in the order chosen.
fn chosen_counts(counts: &HashMap<String, u64>, chosen: &[String]) -> Vec<TagCount> {
    chosen
        .iter()
        .map(|t| TagCount {
            tag: t.clone(),
            nodes: counts.get(t).copied().unwrap_or(0),
        })
        .collect()
}

/// Count the effective tags of the nodes the caller can see. Every node is read (three columns)
/// because ranking by "most carried" needs every count; only the page leaves this function.
fn count_visible_tags(
    rows: &[yagra_base::repo::NodeLabelRow],
    resolver: &crate::inventory::tagres::TagResolver,
    scope: &super::scope::NodeScope,
) -> HashMap<String, u64> {
    let mut counts: HashMap<String, u64> = HashMap::new();
    for row in rows.iter().filter(|r| scope.allows_group(r.group_id)) {
        for t in resolver.effective_parts(row.group_id, &row.tags, &row.tags_excluded) {
            *counts.entry(t).or_default() += 1;
        }
    }
    counts
}

#[utoipa::path(
    get, path = "/api/v1/nodes/tag-suggestions", tag = "nodes",
    params(TagSuggestQuery),
    responses(
        (status = 200, description = "Tags carried by the nodes the caller can see, with how many carry each", body = TagSuggestions),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
        (status = 503, description = "Too many inventory reads in flight — retry shortly (`list_busy`)", body = super::error::ErrorBody),
    ),
)]
async fn suggest_node_tags(
    _perm: RequireView,
    _seat: ListSlot,
    Scoped(scope): Scoped,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Query(q): Query<TagSuggestQuery>,
) -> ApiResult<Json<TagSuggestions>> {
    let limit = usize::try_from(super::util::page_limit(q.limit, 20u32, 50)).unwrap_or(20);
    // Skeleton mode has no inventory to count, so the picker is simply empty.
    let Some(admin) = st.admin.as_ref() else {
        return Ok(Json(rank_tag_suggestions(HashMap::new(), "", limit)));
    };
    let rows = admin.repo.label_rows().await.map_err(|e| {
        ApiError::from_internal(e.as_ref(), "count node tags", "failed to list tags")
    })?;
    let resolver = super::util::tag_resolver(admin).await;
    let counts = count_visible_tags(&rows, &resolver, &scope);
    let chosen = chosen_counts(&counts, &super::util::split_set(q.chosen.as_deref()));
    Ok(Json(TagSuggestions {
        chosen,
        ..rank_tag_suggestions(counts, q.q.as_deref().unwrap_or(""), limit)
    }))
}

/// Query for the node-picker typeahead: `?q=<substr>&limit=<n>`. Empty/absent `q` returns the
/// first page ordered by name.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct NodeSearchQuery {
    q: Option<String>,
    limit: Option<i64>,
}

// The exclusion is security.md's rule; it stays in `//` because `///` on a `ToSchema` is published
// verbatim to API clients, who cannot open a file that is not in the repository.
/// One node-picker result: id + display name + address. Deliberately excludes credentials and
/// bindings — the picker only needs to show and select a node.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeSearchResult {
    id: Uuid,
    name: String,
    address: String,
}

/// Server-side node search for the node-picker typeahead: white-space-separated words, every one of
/// which must match the node's name, its address, one of its ports' addresses or a folder above it
/// (ADR-258), capped, so a picker never loads the whole inventory into the browser (ui-conventions:
/// search is server-side at fleet scale). Also backs the Nodes tree name filter and the
/// Troubleshoot scope picker. Routes through the shared `NodeListing`, so it works in skeleton mode.
#[utoipa::path(
    get, path = "/api/v1/nodes/search", tag = "nodes",
    params(NodeSearchQuery),
    responses(
        (status = 200, description = "Matching nodes, capped", body = Vec<NodeSearchResult>),
        (status = 400, description = "A search of more than eight words (`too_many_terms`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
    ),
)]
async fn search_nodes(
    _perm: RequireView,
    Scoped(scope): Scoped,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Query(q): Query<NodeSearchQuery>,
) -> ApiResult<Json<Vec<NodeSearchResult>>> {
    let words = search_words_for(&st, &scope, q.q.as_deref().unwrap_or("")).await?;
    let limit = q.limit.unwrap_or(50);
    let nodes = st
        .nodes
        .search(scope.group_filter(), &words, None, &[], limit)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "node search", "failed to search nodes")
        })?;
    Ok(Json(
        nodes
            .into_iter()
            .map(|n| NodeSearchResult {
                id: n.id.as_uuid(),
                name: n.name,
                address: n.address.to_string(),
            })
            .collect(),
    ))
}

/// Query for the per-group lazy tree load.
///
/// - `?groups=<uuid>,<uuid>,…` — several folders' direct members in one answer (ADR-125). The
///   response echoes the set it covered in `answered`.
/// - `?group=<uuid>` — one folder's direct members.
/// - neither — the ungrouped nodes (`group_id IS NULL`).
///
/// ⚠️ `groups` wins when both are given. They are never sent together by this product; the rule
/// exists so the behaviour is decided rather than incidental.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct GroupNodesQuery {
    group: Option<Uuid>,
    /// Comma-separated group ids. Bounded by [`BY_GROUP_BATCH_MAX`].
    groups: Option<String>,
}

/// How many folders one batch may name.
///
/// Twice the largest window the inventory tree can ask for (its viewport holds ~30 folder rows at
/// 1080p), so the client never has to split a request it can legitimately make.
const BY_GROUP_BATCH_MAX: usize = 64;

/// Backstop cap on one group's direct-member load. The inventory tree lazy-loads a group's members
/// only when it is expanded, so this bounds a single pathologically large group; the client flags a
/// truncated group. Normal groups are far below this.
const GROUP_NODES_CAP: i64 = 2000;

/// A group's direct members for the lazy inventory tree: the nodes whose `group_id` is exactly
/// `group` (or the ungrouped bucket), in tree order, capped. Loaded on demand when a group is
/// expanded, so the initial page never pulls the whole fleet — it fetches the group skeleton plus
/// per-group counts (`/fleet/group-summary`) and streams members per open group.
#[utoipa::path(
    get, path = "/api/v1/nodes/by-group", tag = "nodes",
    params(GroupNodesQuery),
    responses(
        (status = 200, description = "The group's direct members in tree order, flagged if capped", body = GroupNodes),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
        (status = 503, description = "Too many inventory reads in flight — retry shortly (`list_busy`)", body = super::error::ErrorBody),
    ),
)]
async fn list_group_nodes(
    _perm: RequireView,
    // The other seat holder, and the one the burst actually came through (ADR-125).
    _seat: ListSlot,
    Scoped(scope): Scoped,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Query(q): Query<GroupNodesQuery>,
) -> ApiResult<Json<GroupNodes>> {
    // The batch form. Parsed at the edge into typed ids, so an unparseable one is a 400 rather than
    // a folder silently missing from an answer that still looks complete.
    let batch: Option<Vec<Uuid>> =
        match q.groups.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(raw) => {
                let ids = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(Uuid::parse_str)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| {
                        ApiError::bad_request(
                            "invalid_group_id",
                            "`groups` must be comma-separated UUIDs",
                        )
                    })?;
                // 🚨 Refused, never truncated. Silently dropping the tail would answer with a set the
                // caller did not ask for while looking exactly like success — the same failure the
                // `answered` echo exists to prevent, arriving by a different door (ADR-124 decision 7).
                if ids.len() > BY_GROUP_BATCH_MAX {
                    return Err(ApiError::bad_request(
                        "too_many_groups",
                        format!("at most {BY_GROUP_BATCH_MAX} groups per request"),
                    ));
                }
                Some(ids)
            }
        };

    let Some(admin) = st.admin.as_ref() else {
        // Skeleton mode has no group membership; the demo node is ungrouped. Return it for the
        // ungrouped bucket, nothing for a specific group. A scoped caller gets nothing either way:
        // an ungrouped node is outside every group scope, which `search` enforces for us.
        let nodes = if q.group.is_none() && batch.is_none() {
            st.nodes
                .search(scope.group_filter(), &[], None, &[], GROUP_NODES_CAP)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        return Ok(Json(GroupNodes {
            nodes: build_node_summaries(&st, nodes, HashMap::new()).await,
            truncated: false,
            // Still echoed in skeleton mode: the answer is empty because there is no inventory,
            // which is a different statement from "this core does not understand the question".
            answered: batch,
        }));
    };
    let mut nodes = match &batch {
        Some(ids) => {
            admin
                .repo
                .list_nodes_in_groups(scope.group_filter(), ids, GROUP_NODES_CAP + 1)
                .await
        }
        None => {
            admin
                .repo
                .list_nodes_in_group(scope.group_filter(), q.group, GROUP_NODES_CAP + 1)
                .await
        }
    }
    .map_err(|e| {
        ApiError::from_internal(e.as_ref(), "list group nodes", "failed to load group nodes")
    })?;
    let truncated = i64::try_from(nodes.len()).unwrap_or(i64::MAX) > GROUP_NODES_CAP;
    if truncated {
        nodes.truncate(usize::try_from(GROUP_NODES_CAP).unwrap_or(usize::MAX));
    }
    // Both reads above `ORDER BY sort_order` and project it, so the order arrives with the rows and
    // `build_node_summaries` asks no second question about them (ADR-133). Split AFTER the
    // truncation, so the map describes the rows that are actually being returned.
    let orders: HashMap<Uuid, f64> = nodes
        .iter()
        .map(|o| (o.node.id.as_uuid(), o.sort_order))
        .collect();
    let nodes: Vec<Node> = nodes.into_iter().map(|o| o.node).collect();
    Ok(Json(GroupNodes {
        nodes: build_node_summaries(&st, nodes, orders).await,
        truncated,
        answered: batch,
    }))
}

/// Cap on one batch name-resolution request so a client can't force an unbounded `IN (…)` query.
const NODE_NAMES_BATCH_MAX: usize = 1000;

/// Request body for `POST /api/v1/node-names`: the node ids whose display names to resolve.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NodeNamesReq {
    ids: Vec<Uuid>,
}

/// One resolved node id → display name (unresolved ids are omitted; the caller keeps the raw id).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeNameEntry {
    id: Uuid,
    name: String,
    /// The folder the node is filed in; `null` for an ungrouped node. The Geo map files each
    /// alerting node under its site pin by it (ADR-191 Inc.15). Always present, so a client can
    /// tell "ungrouped" from a core too old to say.
    group_id: Option<Uuid>,
    /// The nearest folder of type Site at or above `group_id`; `null` when no folder on the way up
    /// is a Site (ADR-248). The alert lists show it in their Site column. Always present.
    site_id: Option<Uuid>,
}

/// Resolve a batch of node ids to their display names. The shared `useEntityNames` resolver, and
/// any table rendering a node reference by id, use this so names resolve across the **whole**
/// fleet: the old path resolved against the first page of `list_nodes` (default 100), so a
/// reference to the 101st node silently degraded to a raw UUID.
#[utoipa::path(
    post, path = "/api/v1/node-names", tag = "nodes",
    request_body = NodeNamesReq,
    responses(
        (status = 200, description = "The resolved names; an id with no row is omitted", body = Vec<NodeNameEntry>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
    ),
)]
async fn node_names_batch(
    _perm: RequireView,
    Scoped(scope): Scoped,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Json(req): Json<NodeNamesReq>,
) -> ApiResult<Json<Vec<NodeNameEntry>>> {
    let mut ids = req.ids;
    ids.truncate(NODE_NAMES_BATCH_MAX);
    let Some(admin) = st.admin.as_ref() else {
        return Ok(Json(Vec::new()));
    };
    // Best-effort like `resolve_node_names`: a failed read answers nothing, and every cell keeps
    // the raw id it already had. A failed folder read only blanks the Site column.
    let (found, groups) = tokio::join!(
        admin.repo.node_names_and_groups(scope.group_filter(), &ids),
        admin.groups.folder_tree(),
    );
    let found = found.unwrap_or_default();
    let groups = groups.unwrap_or_default();
    let sites = crate::inventory::sites::nearest_site_by_node(
        &groups,
        found.iter().map(|(id, (_, group_id))| (*id, *group_id)),
    );
    Ok(Json(
        ids.iter()
            .filter_map(|id| {
                found.get(id).map(|(name, group_id)| NodeNameEntry {
                    id: *id,
                    name: name.clone(),
                    group_id: *group_id,
                    site_id: sites.get(id).copied().flatten(),
                })
            })
            .collect(),
    ))
}

/// Resolve node ids → display names.
///
/// This is the ADR-011 join, and it is shared because the rule it encodes is easy to state and
/// easy to get subtly wrong three separate times: **the TSDB carries only node ids**, so anything
/// ranked or sampled out of it has to come back to PostgreSQL for a name. It is best-effort by
/// design — skeleton mode has no repo, and a node deleted since the sample was written has no row
/// — so a missing id is simply absent from the map and the caller falls back to the id string. A
/// Top-N that fails because one node was deleted mid-query would be worse than one that shows a
/// UUID.
///
/// Ids are sorted and deduplicated first: a ranking that mentions the same node twice must not
/// widen the `IN (…)`, and an empty input skips the query entirely.
///
/// **Scoped.** The callers pass ids the client chose (`POST /api/v1/node-names` reads the same
/// rows through `node_names_and_groups`, with the same scope) — so unscoped it would answer "what
/// is node `<uuid>` called" for the whole fleet. An out-of-scope id is omitted exactly like an unknown one, so the caller's
/// existing id-string fallback covers it and the two cases stay indistinguishable from outside.
pub(crate) async fn resolve_node_names(
    st: &ApiState,
    scope: &super::scope::NodeScope,
    ids: impl IntoIterator<Item = Uuid>,
) -> HashMap<Uuid, String> {
    let mut ids: Vec<Uuid> = ids.into_iter().collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return HashMap::new();
    }
    match st.admin.as_ref() {
        Some(admin) => admin
            .repo
            .node_names(scope.group_filter(), &ids)
            .await
            .unwrap_or_default(),
        None => HashMap::new(),
    }
}

/// One node's configuration detail, including its bindings (profile and credential) so the
/// node-detail page can show and edit them. Live mode only (PostgreSQL inventory).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeDetail {
    id: NodeId,
    name: String,
    /// The node's address; `0.0.0.0` (or `::`) means it has none (see `NodeSummary.address`).
    address: String,
    profile_id: Option<Uuid>,
    credential_id: Option<Uuid>,
    /// Descriptive maker/model, editable from the node detail.
    vendor: Option<String>,
    model: Option<String>,
    /// The OS / software version the device last reported over SNMP (ADR-138), e.g. `15.0(2a)EX5`;
    /// `null` ⇒ never read — the node is not SNMP-polled, the version table does not cover the
    /// device, or the poller that owns it predates the field.
    ///
    /// ⚠️ **Observed, not configured.** Nothing writes it but the poll path: the poller re-reads it
    /// hourly, so it can trail an upgrade by up to an hour, and a poll that cannot read it leaves
    /// the last value in place. Detail-only, like `notes`.
    os_version: Option<String>,
    /// The device's serial number (ADR-147), e.g. `FCW1929B68S`; a stack lists every member in
    /// order, joined with `, `. For an SNMP device it is the serial of each chassis in ENTITY-MIB,
    /// read hourly; for a Meraki device it is the serial the node was imported with. `null` ⇒ not
    /// known — the device keeps no chassis serial in ENTITY-MIB, or it has not been read yet.
    ///
    /// ⚠️ **Observed, not configured**, like `os_version`: it can trail a chassis swap by up to an
    /// hour, and a read that fails leaves the last value in place. Detail-only.
    serial_number: Option<String>,
    /// Whether a person fixed this node's profile (ADR-140). A locked node is never offered on
    /// Nodes ▸ Reclassify; the edit dialog is where it is set and cleared. Detail-only.
    profile_locked: bool,
    /// The name the device gives itself (`sysName`), accepted after two reads in a row (ADR-208);
    /// `null` ⇒ not read yet. While the node's name equals it, the name follows the device; the
    /// edit dialog offers it as the name. ⚠️ Observed, like `os_version`. Detail-only.
    sys_name: Option<String>,
    /// The group this node belongs to; `null` ⇒ ungrouped.
    group_id: Option<Uuid>,
    /// The node's **own** poll-pool (ADR-009/020); `null` ⇒ it inherits from its folder, else the
    /// default pool. Deliberately the raw stored value, not the effective one, so the edit form can
    /// tell an explicit assignment from an inherited one — the *effective* pool (and which poller
    /// currently holds the node) comes from `GET /nodes/:id/assignment`.
    pool: Option<String>,
    /// **What this node is** — the kind the scheduler actually polls it as, resolved by the one
    /// precedence in [`NodeKind::resolve`].
    ///
    /// The three configs below are the raw rows, and a node is not guaranteed to carry only one:
    /// the API edge refuses a second, but rows predating that guard exist. Reading the configs and
    /// concluding a kind from whichever is non-null is how the node page came to show a URL-monitor
    /// health card for a node the poller was treating as a Meraki device. Branch on this instead.
    kind: NodeKind,
    /// URL-monitor config when this node carries a `url_checks` row; `null` otherwise.
    url_check: Option<UrlCheckConfig>,
    /// DNS-monitor config when this node carries a `dns_checks` row; `null` otherwise.
    dns_check: Option<DnsCheckConfig>,
    /// Cisco Meraki binding when this node carries a `meraki_devices` row; `null` otherwise.
    meraki_device: Option<yagra_common::MerakiDeviceConfig>,
    /// **What kind of device this is** — a switch, a router, an access point, a server (ADR-284).
    /// Not the same question as `kind`, which says how the node is monitored. Decided on every read
    /// from, in order of trust: a wireless controller listing it as an access point, its Meraki
    /// product type, its profile's category, and what the device advertises about itself over
    /// LLDP/CDP to a neighbour Yagra monitors. No table of model names is consulted. `null` ⇒ no
    /// signal says; always `null` for a URL or DNS monitor.
    device_class: Option<DeviceClass>,
    /// Which signal decided `device_class`; `null` exactly when it is. `neighbor` is the weakest: a
    /// Linux host running lldpd with IP forwarding and a bridge advertises itself as a switch.
    device_class_source: Option<DeviceClassSource>,
    /// `true` when the Meraki device is a mesh repeater — an access point with no wired uplink,
    /// whose `address` is therefore `0.0.0.0` (ADR-175). Absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    meraki_repeater: bool,
    /// What the device is to the cloud service that manages it; `null` for a node that is not of
    /// kind `cloud`.
    cloud_device: Option<yagra_cloud::devices::CloudBinding>,
    /// What this node is to the wireless inventory: a controller's AP inventory and import settings,
    /// or an imported access point's entry in the AP list. `null` for a node that is neither.
    wireless: Option<super::wireless::NodeWireless>,
    /// A Meraki MX's warm-spare pair: its configured role, the other MX, and whether the site runs on
    /// its spare (ADR-164 decision 26). `null` for a node that is not an MX in a pair.
    meraki_pair: Option<super::meraki::MerakiPairView>,
    /// The Meraki organization and network this node sits in, by name (ADR-185). `null` for a node
    /// with no Meraki binding.
    meraki_site: Option<yagra_meraki::MerakiSite>,
    /// The cloud service's organization and site this node sits in, by name. `null` for a node that
    /// is not of kind `cloud`.
    cloud_site: Option<yagra_cloud::devices::CloudSite>,
    /// Whether SNMP polling is **configured** for this node — not whether it is answering.
    ///
    /// 🚨 **Do not re-derive this from `credential_id`.** The scheduler falls back to the
    /// deployment-wide `YAGRA_SNMP_COMMUNITY` for every node with no bound credential, so on such a
    /// deployment a `credential_id` of `null` still means a device that is walked, has interface
    /// rows and has neighbours. The WebUI uses this to hide the tabs whose only data source is an
    /// SNMP walk (Interfaces, Neighbors — ADR-119); deriving it client-side would hide them on
    /// exactly the nodes that have the data. The other direction is wrong too: a node whose profile
    /// is in the `ping-only` category is not polled over SNMP even with a credential bound, and
    /// this is `false` for it.
    ///
    /// ⚠️ Over-reports rather than under-reports — see
    /// `PollDispatcher::snmp_configured_for`, which is the one place the rule lives.
    snmp_configured: bool,
    /// Whether this node's VLANs are read, and so whether the node detail offers its VLANs tab
    /// (ADR-257 decision 8): a Cisco or Huawei device polled over SNMP, or a Meraki switch or MX.
    /// Decided by `api::vlans::vlans_read_for` alone — do not re-derive it from `vendor`.
    vlans_read: bool,
    /// The IANA zone this node's site keeps time in (ADR-252): its folder's own, else the nearest
    /// ancestor's, NetBox's winning over a person's on each folder (ADR-226 decision 6). `null` ⇒
    /// no folder above it names one; the screen then shows no local clock.
    time_zone: Option<String>,
    /// Whether notifications about this node are delivered right now, under the delivery-hours
    /// schedules that reach its folder (ADR-226), and until when; `null` ⇒ no schedule does, so
    /// they always are (ADR-252).
    delivery: Option<yagra_base::groups::DeliveryNow>,
    /// The operator's free-text note about this node; `null` ⇒ none (ADR-135).
    ///
    /// ⚠️ **Detail only — deliberately not on `NodeSummary`.** The inventory tree fetches one
    /// summary per node and ADR-133 had just made that response smaller; a note is up to 2,000
    /// characters that the tree does not draw.
    notes: Option<String>,
    /// The labels stored **on this node** (ADR-135). Empty when it has none, sorted.
    ///
    /// Also detail-only, and for a second reason beyond size: the tree does not display them, and
    /// `NodeSummaryDto` on the MCP side has carried them since before any writer existed.
    ///
    /// ⚠️ This is what the edit dialog writes back, so it is the node's OWN set — not what it
    /// effectively carries. The inherited half is `inherited_tags` below.
    tags: Vec<String>,
    /// The labels this node gets from its inventory folder and that folder's ancestors, already
    /// minus the ones it excludes and minus anything it carries itself (ADR-135 inc. 2). Sorted.
    ///
    /// Resolved on every read and never stored — a copy written onto the node row would go stale
    /// the moment a parent is edited or a folder is moved, which is the same call folder-pool and
    /// map-coordinate inheritance already made.
    ///
    /// The screen draws `tags` and these as two marked groups; a chip here is removed by adding it
    /// to `tags_excluded`, not by editing `tags`.
    inherited_tags: Vec<String>,
    /// Labels this node refuses to inherit (ADR-135 inc. 2). Sorted.
    ///
    /// Shown in full, including entries naming a label nothing currently supplies: an exclusion
    /// that cannot be seen cannot be undone, and it stays meaningful because an ancestor may
    /// re-add that label later.
    tags_excluded: Vec<String>,
}

/// One node's device class (ADR-284) for the REST detail and MCP `get_node_status`: the same
/// [`device_classes`] the inventory read calls, over the one node. Best effort: a failed profile
/// read is logged and reads as "no profile".
pub(crate) async fn device_class_of(
    admin: &super::AdminState,
    node: &Node,
    kind: NodeKind,
    meraki: Option<&yagra_common::MerakiDeviceConfig>,
) -> (Option<DeviceClass>, Option<DeviceClassSource>) {
    let category = match admin.repo.profile_categories(&[node.id.as_uuid()]).await {
        Ok(mut m) => m.remove(&node.id.as_uuid()),
        Err(e) => {
            tracing::warn!(error = %e, "failed to read a node's profile category");
            None
        }
    };
    let found = device_classes(
        admin,
        [DeviceClassInput {
            id: node.id,
            kind,
            address: node.address,
            meraki_product_type: meraki.map(|m| m.product_type.as_str()),
            profile_category: category,
        }],
    )
    .await
    .remove(&node.id);
    (found.map(|c| c.0), found.map(|c| c.1))
}

/// The serial number a node's detail shows (ADR-147 decision 7): what the identity probe stored,
/// or — for a node that has none — the serial its Meraki binding was imported with, or the one its
/// cloud service lists.
///
/// One function because two surfaces answer the question: `GET /api/v1/nodes/{node_id}` and the MCP
/// `get_node_status` tool that folds it. Written out in each, the fallback is the half that would go
/// missing from one of them.
pub(crate) fn serial_number_of(
    stored: Option<String>,
    meraki: Option<&yagra_common::MerakiDeviceConfig>,
    cloud: Option<&str>,
) -> Option<String> {
    or_nonblank(
        or_nonblank(stored, meraki.map(|m| m.serial.as_str())),
        cloud,
    )
}

/// Where a cloud-managed node sits and the serial its service lists, for the node detail and the MCP
/// tool that folds it. Best effort: a failed read leaves the detail without them.
pub(crate) async fn node_cloud_site(
    admin: &super::AdminState,
    node: Uuid,
) -> (Option<yagra_cloud::devices::CloudSite>, Option<String>) {
    match admin.cloud_devices.site(node).await {
        Ok(found) => found.map_or((None, None), |(site, serial)| (Some(site), serial)),
        Err(e) => {
            tracing::warn!(node = %node, error = %e, "cloud site read failed");
            (None, None)
        }
    }
}

/// `stored`, or else `fallback` when it is not blank — the one step [`serial_number_of`] takes.
/// The inventory read takes it for the serial (Meraki, a cloud service, then an access point's
/// entry) and once for the OS version (an access point's `sw_version`, ADR-249 decision 9).
fn or_nonblank(stored: Option<String>, fallback: Option<&str>) -> Option<String> {
    stored.or_else(|| {
        fallback
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "The node's configuration, bindings and resolved kind", body = NodeDetail),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or this deployment has no inventory", body = super::error::ErrorBody),
    ),
)]
async fn get_node(
    _perm: RequireView,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    super::extract::ReadsRouting(names): super::extract::ReadsRouting,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Path(node_id): Path<Uuid>,
) -> ApiResult<Json<NodeDetail>> {
    // Not the `Admin` extractor: skeleton mode has no inventory at all, so "no write side" and
    // "no such node" are the same answer to this question, and 404 is the truthful one.
    let missing = || ApiError::not_found("node_not_found", format!("no node {node_id}"));
    let admin = st.admin.as_ref().ok_or_else(missing)?;
    // `get_node_with_notes`, not `get_node`: the note is not in `NODE_COLUMNS` and this is one of
    // the two surfaces allowed to ask for it (ADR-135 decision 2).
    let yagra_base::repo::NodeWithNotes {
        mut node,
        notes,
        os_version,
        serial_number,
        profile_locked,
        sys_name,
    } = admin
        .repo
        .get_node_with_notes(node_id)
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "get node", "failed to load node"))?
        .ok_or_else(missing)?;
    // Best-effort: a URL/DNS-check or Meraki load failure shouldn't fail the node detail. A failed
    // lookup reads as "no row", which degrades the resolved kind toward `Device` — the same way the
    // scheduler degrades on the same failure, so the two still agree.
    let url_check = admin.url_checks.get(node_id).await.unwrap_or(None);
    let dns_check = admin.dns_checks.get(node_id).await.unwrap_or(None);
    let meraki_device = admin.meraki_devices.get(node_id).await.unwrap_or(None);
    let cloud_device = admin
        .cloud_devices
        .bindings(&[node_id])
        .await
        .unwrap_or_default()
        .remove(&node_id);
    let meraki_repeater = match meraki_device {
        Some(_) => admin
            .meraki_devices
            .product_types(&[node_id])
            .await
            .unwrap_or_default()
            .get(&node_id)
            .is_some_and(|p| p.mesh_repeater),
        None => false,
    };
    let wireless = super::wireless::node_wireless(&st, admin, &scope, node_id).await;
    let meraki_pair =
        super::meraki::node_meraki_pair(&st, admin, &scope, node_id, meraki_device.as_ref()).await;
    let meraki_site = match meraki_device {
        Some(_) => super::meraki::node_meraki_site(admin, node_id).await,
        None => None,
    };
    let (cloud_site, cloud_serial) = match cloud_device {
        Some(_) => node_cloud_site(admin, node_id).await,
        None => (None, None),
    };
    let serial_number = serial_number_of(
        serial_number,
        meraki_device.as_ref(),
        cloud_serial.as_deref(),
    );
    // Asked of the dispatcher, which is the only holder of the environment community — before the
    // struct literal below moves `node`'s fields out.
    let snmp_configured = admin.dispatcher.snmp_configured_for(&node).await;
    let vlans_read = super::vlans::vlans_read_for(
        node.vendor.as_deref(),
        snmp_configured,
        meraki_device.as_ref().map(|m| m.product_type.as_str()),
    );
    // One whole-table read of `node_groups` per detail GET — the same profile the pool fact beside
    // it already accepts, against a table of hundreds of rows.
    let inherited_tags = super::util::tag_resolver(admin).await.inherited(&node);
    let (time_zone, delivery) = local_time_of(admin, &node, names).await;
    // Taken before the literal below moves the node's fields out.
    let tags = std::mem::take(&mut node.tags);
    let tags_excluded = std::mem::take(&mut node.tags_excluded);
    let kind = NodeKind::resolve(NodeRows {
        wireless_ap: wireless.as_ref().is_some_and(|w| w.ap.is_some()),
        meraki: meraki_device.is_some(),
        cloud: cloud_device.is_some(),
        url: url_check.is_some(),
        dns: dns_check.is_some(),
    });
    let (device_class, device_class_source) =
        device_class_of(admin, &node, kind, meraki_device.as_ref()).await;
    Ok(Json(NodeDetail {
        kind,
        device_class,
        device_class_source,
        url_check,
        dns_check,
        meraki_device,
        meraki_repeater,
        cloud_device,
        wireless,
        meraki_pair,
        meraki_site,
        cloud_site,
        id: node.id,
        name: node.name,
        address: node.address.to_string(),
        profile_id: node.profile.map(|p| p.0),
        credential_id: node.credential.map(|c| c.as_uuid()),
        vendor: node.vendor,
        model: node.model,
        os_version,
        serial_number,
        profile_locked,
        sys_name,
        group_id: node.group.map(|g| g.as_uuid()),
        pool: node.pool,
        snmp_configured,
        vlans_read,
        time_zone,
        delivery,
        notes,
        tags,
        inherited_tags,
        tags_excluded,
    }))
}

/// A node's site zone, and where an alert about it goes now (ADR-252; ADR-262 decision 9), for
/// the REST detail and `get_node_status` alike, so the two cannot answer differently.
///
/// Best effort like the other detail facts: a failed read answers "no zone, nowhere", which hides
/// the clock rather than failing the whole detail. Logged, because a hidden clock is otherwise
/// indistinguishable from a site with no zone.
///
/// `names` says whether the caller may read notification routing; without it the answer says
/// whether and until when an alert goes out, not to which channels.
pub(crate) async fn local_time_of(
    admin: &super::AdminState,
    node: &yagra_common::Node,
    names: bool,
) -> (Option<String>, Option<yagra_base::groups::DeliveryNow>) {
    // A node filed nowhere has no site: nothing to read.
    let Some(group) = node.group.map(|g| g.as_uuid()) else {
        return (None, None);
    };
    let rows = match admin.groups.time_zone_rows().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read a node's local time");
            return (None, None);
        }
    };
    let zone = yagra_base::groups::resolve_nearest_ancestor(rows)
        .remove(&group)
        .map(|(zone, _)| zone);
    let delivery = match crate::api::notifications::place_routes(admin).await {
        Ok(Some(routes)) => {
            let tags = super::util::tag_resolver(admin).await.effective(node);
            routes.at(group, &tags, chrono::Utc::now()).map(|d| {
                if names {
                    d
                } else {
                    crate::alerts::rule_time::without_names(d)
                }
            })
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read where a node's alerts go");
            None
        }
    };
    (zone, delivery)
}

/// One node's live status: its display state plus the alerts currently attributed to it, so node
/// detail can show *why* it is down without re-deriving from the list.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeStatus {
    node_id: NodeId,
    state: NodeState,
    /// The alerts attributed to this node, each with the name of the port it is about when it is
    /// about one (ADR-196 decision 6), as the Active alerts list names it.
    alerts: Vec<super::alerts::PortNamedAlert>,
    /// Set when `state` is **not a current reading**: what feeds this node has stopped
    /// answering, so `state` is the last one collected. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    collection_fault: Option<CollectionFault>,
}

/// What a node's state is collected through, when that has stopped answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CollectionFaultCause {
    /// The Cisco Meraki Dashboard API is not answering the collects of this node's organization.
    /// The node keeps the last state collected (ADR-164 decision 18).
    MerakiApi,
    /// Another cloud service is not answering for this node's organization. The node keeps the last
    /// state collected (ADR-299).
    CloudApi,
    /// This node is a wireless access point, and no wireless controller has reported it within its
    /// window — ten minutes, or three of the controller's poll intervals when that is longer. An
    /// `ok` it last had reads `unknown`; any other state is kept — `unreachable` if it was down
    /// when last reported, `maintenance`, or the colour of an alert still open on it (ADR-064 Inc.G).
    WirelessController,
}

/// Why a node's `state` is not a current reading (ADR-164 decision 18, ADR-064 Inc.G).
///
/// Two kinds of node are never polled themselves, and this is what each says when the thing that
/// tells it about them stops:
///
/// * **A Meraki device, or one of another cloud service**: what its API says about it is all Yagra
///   knows. When the API
///   stops answering for the whole organization, **one** alert is raised about the organization and
///   the devices keep their last state — they did not fail. This is what stops that stale `ok` from
///   being read as a current one.
/// * **A wireless access point**: its controller's AP walk is what reports it. When the controller
///   stops reporting it, the AP reads `unknown` rather than its last `ok`, and nothing is raised
///   about the AP itself — the controller's own alert is the one alert. This says since when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct CollectionFault {
    /// What stopped answering.
    pub(crate) cause: CollectionFaultCause,
    /// The Meraki organization (`GET /api/v1/meraki/orgs`) the node belongs to. Present only when
    /// `cause` is `meraki_api`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) meraki_org: Option<Uuid>,
    /// That organization's name, when it is known. Only with `meraki_api`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) meraki_org_name: Option<String>,
    /// The cloud organization (`GET /api/v1/cloud/orgs`) the node belongs to. Present only when
    /// `cause` is `cloud_api`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cloud_org: Option<Uuid>,
    /// That organization's name, when it is known. Only with `cloud_api`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cloud_org_name: Option<String>,
    /// Why the most recent availability collect failed, when it is known. Not with
    /// `wireless_controller`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<yagra_meraki::sync::MerakiSyncFailure>,
    /// `meraki_api` and `cloud_api`: when the organization's alert was raised — three failed collects after the
    /// last answer, so the state shown is older than this. `wireless_controller`: when a controller
    /// last reported the access point — nothing has been heard about it since.
    pub(crate) since_unix_ms: i64,
}

/// The collection fault of `node`, if it has one. Shared with the MCP `get_node_status` tool: what
/// the WebUI can see, `/mcp` can see.
///
/// Costs nothing for a node that is neither an organization's nor an access point, or whose source is
/// answering — all of that is answered from the alert engine's memory. The one database read (the
/// reason, off the organization's row) happens only while an organization's alert is open.
///
/// ⚠️ An access point's fault names no controller. Which controller serves it is on the node
/// detail (`wireless.controller_node_id`), already narrowed to what the caller may see; naming the
/// reporter here would hand a group-scoped caller a controller outside its folders.
pub(crate) async fn collection_fault_of(st: &ApiState, node: NodeId) -> Option<CollectionFault> {
    let Some((org, alert)) = st.alerts.collect_fault_of(node) else {
        return st
            .alerts
            .unreported_since(node)
            .map(|since_unix_ms| CollectionFault {
                cause: CollectionFaultCause::WirelessController,
                meraki_org: None,
                meraki_org_name: None,
                cloud_org: None,
                cloud_org_name: None,
                reason: None,
                since_unix_ms,
            });
    };
    let name = st.alerts.org_name(org);
    if alert.subject.cloud_org().is_some() {
        let row = match st.admin.as_ref() {
            Some(admin) => admin.cloud_orgs.get(org).await.ok().flatten(),
            None => None,
        };
        return Some(CollectionFault {
            cause: CollectionFaultCause::CloudApi,
            meraki_org: None,
            meraki_org_name: None,
            cloud_org: Some(org),
            cloud_org_name: name,
            reason: row.and_then(|o| o.collect_failure).map(|f| f.reason),
            since_unix_ms: alert.at_unix_ms,
        });
    }
    let reason = match st.admin.as_ref() {
        Some(admin) => admin
            .meraki_orgs
            .get(org)
            .await
            .ok()
            .flatten()
            .and_then(|o| {
                o.collect_failures
                    .into_iter()
                    .find(|f| f.tier == yagra_common::MerakiTier::Availability && !f.cut_short)
            })
            .map(|f| f.reason),
        None => None,
    };
    Some(CollectionFault {
        cause: CollectionFaultCause::MerakiApi,
        meraki_org: Some(org),
        meraki_org_name: name,
        cloud_org: None,
        cloud_org_name: None,
        reason,
        since_unix_ms: alert.at_unix_ms,
    })
}

/// Assemble one node's live status. Shared with the MCP `get_node_status` tool so both surfaces
/// apply the same fallback — see [`display_state`].
pub(crate) async fn node_status(st: &ApiState, node_id: Uuid) -> NodeStatus {
    let node = NodeId::from(node_id);
    NodeStatus {
        node_id: node,
        state: display_state(st, node).await,
        alerts: super::alerts::with_port_names(st, st.alerts.alerts_for(node)).await,
        collection_fault: collection_fault_of(st, node).await,
    }
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/status", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "The node's display state and the alerts attributed to it", body = NodeStatus),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
    ),
)]
async fn get_node_status(
    _perm: RequireView,
    _visible: VisibleNode,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Path(node_id): Path<Uuid>,
) -> ApiResult<Json<NodeStatus>> {
    Ok(Json(node_status(&st, node_id).await))
}

// ── Writes ───────────────────────────────────────────────────────────────────

/// Create-node request body. `profile_id`/`credential_id` are optional.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CreateNode {
    name: String,
    address: String,
    pool: Option<String>,
    profile_id: Option<Uuid>,
    credential_id: Option<Uuid>,
    #[serde(default)]
    vendor: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

/// Trim a descriptive free-text field, treating whitespace-only as absent.
fn trimmed(s: Option<&String>) -> Option<&str> {
    s.map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// Longest note a node may carry (ADR-135). Enforced here rather than as a `CHECK` constraint:
/// a violation answers 400 with a message an operator can act on, where a constraint would come
/// back through `from_internal` as an opaque 500 — and narrowing the column later on a deployment
/// that already holds a longer value is a migration that fails, which is a core that will not start.
pub(crate) const NOTES_MAX: usize = 2000;

/// A node's name, trimmed, or the 400 that says it was blank.
///
/// One helper rather than a fourth copy: [`create_node`] and [`set_node_bindings`] share it.
/// ⚠️ **`api/discovery.rs` and `api/checks.rs` keep their own** — the three had already drifted on
/// the error *code* (`invalid_node` there, `invalid_name` here), and folding them together would
/// change a published response code for a reason that is only tidiness.
fn validated_name(raw: &str) -> ApiResult<&str> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "node name must not be empty",
        ));
    }
    Ok(name)
}

/// Label limits (ADR-135). This endpoint is the **first validator `nodes.tags` has ever had** —
/// the column carried no constraint, and its only writer before ADR-135 was a config-bundle import
/// that checked nothing.
///
/// ⚠️ `LABELS_MAX` is 32 *per node and per folder*, while the RCA prompt silently keeps only the
/// first **8** (`rca/context.rs::MAX_TAGS`) and a node's effective set is capped at
/// `tagres::EFFECTIVE_LABELS_MAX`. None of those are contradictions to fix here: a node may
/// legitimately carry more labels than an LLM prompt should be spent on. They are written down
/// because "the AI did not see my label" otherwise has no discoverable cause.
pub(crate) const LABEL_MAX: usize = 64;
pub(crate) const LABELS_MAX: usize = 32;

/// Validate and normalize one whole label set.
///
/// **Deliberately unrestricted in character** beyond the length and a ban on control characters: a
/// label is a word a person reads off a badge (`JAPAN`, a site name in Japanese, `spare parts`) and
/// carries to a notification; since ADR-229 nothing Yagra judges by matches on it, except a
/// routing rule choosing which channels a node's alerts reach (ADR-259), which validates the tags
/// it names here too so a rule can name exactly what a node can carry. The old
/// key/value shape restricted the *key* to `[A-Za-z0-9_.:-]` and left the *value* free; with one
/// string, the free rule is the one that survives — a badge is prose.
///
/// 🚨 **An empty entry is refused, where the key/value validator silently dropped one.** That drop
/// existed because the old editor sent a blank row for every unfilled "add tag" click. The chip
/// input cannot produce one, so a blank arriving here means a client built a bad request, and
/// swallowing it is how "my label did not save" becomes unexplainable.
///
/// ⚠️ **Do not route a *removal* list through this.** A label longer than [`LABEL_MAX`] can exist
/// in the database — migration 0109 converts from a column whose values could be 128 characters —
/// and length-checking a removal would make exactly the labels somebody wants gone impossible to
/// remove. See [`normalized_removals`].
pub(super) fn validated_labels(raw: Vec<String>) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for label in raw {
        let label = label.trim().to_owned();
        if label.is_empty() {
            return Err(ApiError::bad_request(
                "invalid_tag",
                "a tag cannot be empty".to_owned(),
            ));
        }
        if label.chars().count() > LABEL_MAX {
            return Err(ApiError::bad_request(
                "invalid_tag",
                format!("tag {label:?} is longer than {LABEL_MAX} characters"),
            ));
        }
        if label.chars().any(char::is_control) {
            return Err(ApiError::bad_request(
                "invalid_tag",
                format!("tag {label:?} contains a control character"),
            ));
        }
        if !out.contains(&label) {
            out.push(label);
        }
    }
    if out.len() > LABELS_MAX {
        return Err(ApiError::bad_request(
            "invalid_tag",
            format!("at most {LABELS_MAX} tags are allowed, got {}", out.len()),
        ));
    }
    out.sort();
    Ok(out)
}

/// Trim and de-duplicate a list of labels to *remove* or to *exclude*, with **no** length or
/// character check.
///
/// 🚨 The asymmetry with [`validated_labels`] is the point. Those rules police what can be
/// created; a label already in the database may predate them (0109 converts values that could be
/// twice as long, from a column that never rejected a control character). Applying them here would
/// mean the only labels an operator cannot delete are the ones they most want to.
pub(super) fn normalized_removals(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for label in raw {
        let label = label.trim().to_owned();
        if !label.is_empty() && !out.contains(&label) {
            out.push(label);
        }
    }
    out.sort();
    out
}

/// A three-state free-text update: `None` = leave the column alone, `Some(None)` = clear it,
/// `Some(Some(v))` = set it. Mirrors [`validate_pool_update`]'s shape, for the same reason.
///
/// 🚨 **Not `trimmed`.** That helper maps `""` to `None`, which is exactly the distinction this
/// field turns on — "the client did not mention notes" and "the client asked to clear the notes"
/// would become the same value, and the first would start destroying text.
fn free_text_update<'a>(
    raw: Option<&'a String>,
    max: usize,
    code: &'static str,
    what: &str,
) -> ApiResult<Option<Option<&'a str>>> {
    let Some(raw) = raw else { return Ok(None) };
    let v = raw.trim();
    if v.chars().count() > max {
        return Err(ApiError::bad_request(
            code,
            format!("{what} may be at most {max} characters"),
        ));
    }
    Ok(Some(if v.is_empty() { None } else { Some(v) }))
}

#[utoipa::path(
    post, path = "/api/v1/nodes", tag = "nodes",
    request_body = CreateNode,
    responses(
        (status = 201, description = "Node created", body = CreatedId),
        (status = 400, description = "Empty name, an address that is not an IP, or an illegal pool name", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn create_node(
    _perm: RequireManageConfig,
    admin: Admin,
    Json(body): Json<CreateNode>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    let name = validated_name(&body.name)?;
    let address = body.address.parse::<IpAddr>().map_err(|_| {
        ApiError::bad_request(
            "invalid_address",
            format!("address {:?} is not a valid IP address", body.address),
        )
    })?;
    let pool = validate_pool_create(body.pool)?;
    let id = admin
        .repo
        .create_node(
            name,
            address,
            pool.as_deref(),
            body.profile_id,
            body.credential_id,
            // A node has no parent since ADR-236; the column stays until it is dropped.
            None,
            trimmed(body.vendor.as_ref()),
            trimmed(body.model.as_ref()),
        )
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "create node", "failed to create node"))?;
    Ok((StatusCode::CREATED, Json(CreatedId { id })))
}

#[utoipa::path(
    delete, path = "/api/v1/nodes/{node_id}", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 204, description = "Node deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or the node is outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_node(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let deleted =
        admin.repo.delete_node(id).await.map_err(|e| {
            ApiError::from_internal(e.as_ref(), "delete node", "failed to delete node")
        })?;
    node_write_result(deleted, id)
}

/// The common tail of every single-node write: `204` if the row was there, a typed `404` if not.
///
/// `Ok(false)` from the repository means the node does not exist, and answering `204` to that would
/// tell a client its edit landed when nothing was written.
fn node_write_result(found: bool, id: Uuid) -> ApiResult<StatusCode> {
    if found {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(
            "node_not_found",
            format!("no node {id}"),
        ))
    }
}

/// The whole note, as the one thing a request says (ADR-239). Shared by the node and the folder.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NotesBody {
    /// The new note. `""` (or whitespace) clears it. At most 2,000 characters, trimmed.
    ///
    /// Required rather than optional: this body says nothing else, so there is no "leave it
    /// alone" to express, and a missing field is a client mistake refused (the body framework's
    /// own 422) rather than a silent clear.
    pub(super) notes: String,
}

/// The note to store: `None` to clear, else the trimmed text — or the 400 for one too long.
pub(super) fn validated_notes(body: &NotesBody) -> ApiResult<Option<&str>> {
    Ok(free_text_update(Some(&body.notes), NOTES_MAX, "invalid_notes", "notes")?.flatten())
}

#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/notes", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = NotesBody,
    responses(
        (status = 204, description = "The note was replaced (or cleared)"),
        (status = 400, description = "A note over 2,000 characters", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or the node is outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
/// Replace only this node's note, leaving every other field alone (ADR-239).
///
/// The WebUI writes the note where it shows it, on the node's Overview tab. Not
/// `PUT /nodes/{id}/bindings`: that body *replaces* the profile, credential, vendor and model, so
/// sending it with only a note would unbind them.
async fn set_node_notes(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<NotesBody>,
) -> ApiResult<StatusCode> {
    let notes = validated_notes(&body)?;
    let found = admin.repo.set_node_notes(id, notes).await.map_err(|e| {
        ApiError::from_internal(e.as_ref(), "set node notes", "failed to update node")
    })?;
    node_write_result(found, id)
}

/// One "Edit node" save: the node's own name and note, its profile + bound credential and
/// descriptive maker/model, and optionally a move to a different poll-pool.
///
/// 🚨 **Two different readings of "absent" live in this one body, and the split is deliberate.**
/// `profile_id`/`credential_id`/`vendor`/`model` are **replaced**: the node-edit UI loads the
/// current values and resends them, so omitting one CLEARS it. `pool`/`name`/`notes` are
/// **three-state**: omitting one LEAVES IT ALONE.
///
/// The asymmetry is not history, it is what the columns can survive. A blanked `vendor`/`model` is
/// refilled from the next poll's `sysDescr` (`fill_node_identity_batch`). **Nothing refills a name
/// or a note** — so an older client that has never heard of those fields must not be able to
/// destroy them by saving a form (ADR-135 decision 4; the trap `026e1ef8` paid for).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NodeBindings {
    profile_id: Option<Uuid>,
    credential_id: Option<Uuid>,
    #[serde(default)]
    vendor: Option<String>,
    #[serde(default)]
    model: Option<String>,
    /// Poll-pool assignment (ADR-009). **Absent** = leave the pool unchanged; `""` (or whitespace)
    /// = clear it to the `default` pool; otherwise move the node to that pool (validated as a
    /// NATS-subject-safe token). See [`validate_pool_update`].
    #[serde(default)]
    pool: Option<String>,
    /// The node's display name. **Absent** = leave it unchanged; otherwise rename the node.
    /// `""` (or whitespace) is **400**, not a clear — `nodes.name` is `NOT NULL`.
    ///
    /// Renaming is safe for everything downstream: `Node::id` is the identity every store is keyed
    /// by, so metric series and alert history follow the node across a rename. A name set here
    /// stays: the three other writers — the Meraki sync, the wireless-AP sync and the device's own
    /// `sysName` (ADR-208) — rename a node only while it still carries the name they gave it.
    #[serde(default)]
    name: Option<String>,
    /// The operator's free-text note about this node. **Absent** = leave it unchanged; `""` (or
    /// whitespace) = clear it; otherwise set it. At most 2,000 characters.
    ///
    /// Spelled `notes` rather than `description` on purpose: in this product "Description" already
    /// means what a *device* reports about one of its ports (`interfaces.if_alias`).
    #[serde(default)]
    notes: Option<String>,
    /// The node's own labels. **Absent** = leave them unchanged; otherwise **the whole list is
    /// replaced** by what is sent — the edit dialog shows every label and resends every label, so
    /// a replacement is what the operator sees. `[]` clears them all.
    ///
    /// Free-form strings of at most 64 characters, at most 32 of them; trimmed, de-duplicated and
    /// sorted by the server. A label is a description carried to notifications (PagerDuty, Jira
    /// Service Management) for routing; no threshold or maintenance window matches on it.
    ///
    /// ⚠️ This sets only what the node itself carries. Labels it inherits from its folder are
    /// changed on the folder (`PUT /api/v1/node-groups/{id}/tags`) or refused here with
    /// `tags_excluded`.
    ///
    /// ⚠️ To add one label to many nodes without knowing what else they carry, use
    /// `POST /api/v1/nodes/tags`, which **merges**. Replacing from a bulk caller would silently
    /// wipe labels it never saw.
    #[serde(default)]
    tags: Option<Vec<String>>,
    /// Labels this node refuses to inherit from its folder chain. Same three-state and
    /// whole-value contract as `tags`; `[]` clears the refusals.
    ///
    /// ⚠️ **Not length- or character-checked**, unlike `tags`. A label already in the database may
    /// predate those rules, and refusing to let one be excluded because it is too long would make
    /// exactly the wrong labels unrefusable. Only trimmed and de-duplicated.
    ///
    /// An entry naming a label no folder currently supplies is kept, not dropped: if an ancestor
    /// re-adds it later, the refusal still holds.
    #[serde(default)]
    tags_excluded: Option<Vec<String>>,
    /// Whether a person fixed this node's profile, so Nodes ▸ Reclassify never offers to change it
    /// (ADR-140). **Absent** = leave it unchanged. The edit dialog sets it when the operator picks a
    /// different profile, and an older client must not unlock a node by saving a form.
    #[serde(default)]
    profile_locked: Option<bool>,
}

#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/bindings", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = NodeBindings,
    responses(
        (status = 204, description = "Bindings updated"),
        (status = 400, description = "Illegal pool name, an empty name, or a note over 2,000 characters", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or the node is outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_node_bindings(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<NodeBindings>,
) -> ApiResult<StatusCode> {
    let pool_update = validate_pool_update(body.pool)?;
    // A rename is present-or-absent, never a clear: `nodes.name` is NOT NULL, so an empty string is
    // a mistake to report rather than an instruction to obey.
    let name_update = body
        .name
        .as_deref()
        .map(validated_name)
        .transpose()?
        .map(Some);
    let notes_update = free_text_update(body.notes.as_ref(), NOTES_MAX, "invalid_notes", "notes")?;
    let tags_update = body.tags.map(validated_labels).transpose()?;
    let excluded_update = body.tags_excluded.map(normalized_removals);
    let found = admin
        .repo
        .set_node_bindings(
            id,
            yagra_base::repo::NodeBindingUpdate {
                profile: body.profile_id,
                credential: body.credential_id,
                vendor: trimmed(body.vendor.as_ref()),
                model: trimmed(body.model.as_ref()),
                pool: pool_update.as_ref().map(|inner| inner.as_deref()),
                name: name_update,
                notes: notes_update,
                tags: tags_update.as_deref(),
                tags_excluded: excluded_update.as_deref(),
                profile_locked: body.profile_locked,
            },
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "set node bindings", "failed to update node")
        })?;
    node_write_result(found, id)
}

/// Move a node into a group (or `null` to ungroup). Used by the inventory tree (drag/move).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NodeGroupAssignment {
    group_id: Option<Uuid>,
}

#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/group", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = NodeGroupAssignment,
    responses(
        (status = 204, description = "Node moved in the folder tree"),
        (status = 400, description = "The destination folder does not exist", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the caller cannot see ungrouped nodes", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or the node or the destination folder is outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_node_group(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<NodeGroupAssignment>,
) -> ApiResult<StatusCode> {
    // The destination as well as the node: moving a node into a folder this caller may not act on
    // puts it where they can no longer reach it (the bulk move's rule, ADR-124 decision 8).
    require_visible_destination(&scope, body.group_id)?;
    // A folder that does not exist is a 400 that names it, rather than the foreign key turning
    // into a 500 that names nothing. Shared with the import and the bulk move (ADR-124 decision 1).
    super::groups::require_group_exists(&admin, body.group_id).await?;
    let found = admin
        .repo
        .set_node_group(id, body.group_id)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "set node group", "failed to move node")
        })?;
    node_write_result(found, id)
}

// ── Moving MANY nodes at once (ADR-124) ─────────────────────────────────────

/// Ceiling on one bulk move / delete / preview.
///
/// 🚨 **Over the ceiling is a refusal, not a truncation** — deliberately unlike
/// [`NODE_NAMES_BATCH_MAX`] beside it, which silently drops the tail because a name that does not
/// come back falls back to the raw id and nothing is lost. Truncating a *write* would answer
/// "moved" while leaving everything past the cut where it was, with no way for the operator to see
/// which half (ADR-124 decision 7).
const NODE_MOVE_BATCH_MAX: usize = 1000;

/// Move many nodes into one folder (or `null` to ungroup them all), optionally placing them at a
/// position inside it rather than at the end.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct BulkNodeMove {
    node_ids: Vec<Uuid>,
    #[serde(default)]
    group_id: Option<Uuid>,
    /// Place the nodes immediately **before** this sibling, keeping the order they were given in.
    /// At most one of `before`/`after`; both omitted appends to the end, which is what every
    /// caller did before ADR-124 Inc.8 and what an N-1 WebUI still sends.
    #[serde(default)]
    before: Option<Uuid>,
    /// Place the nodes immediately **after** this sibling. See `before`.
    #[serde(default)]
    after: Option<Uuid>,
}

/// What a bulk move actually did.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct BulkMoveResult {
    /// Distinct ids the request named, after de-duplication.
    requested: usize,
    /// Rows that actually moved. **Lower than `requested` is normal**: an id can name a node that
    /// has since been deleted, or one outside the caller's scope. The two are not distinguished.
    moved: u64,
}

/// The nodes to examine.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NodeIdBatch {
    node_ids: Vec<Uuid>,
}

/// One node, and the single folder whose IP range contains its address.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct PrefixProposal {
    node_id: Uuid,
    group_id: Uuid,
    /// The range that matched — shown so the operator can see *why* this folder is proposed.
    prefix: String,
}

/// One node claimed equally well by two or more folders. Never moved automatically.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct PrefixAmbiguity {
    node_id: Uuid,
    group_ids: Vec<Uuid>,
}

/// What the IP-range match proposes. **A proposal, not an action** — nothing is written by the
/// endpoint that returns this (ADR-124 decision 6).
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct MovePreviewResult {
    matched: Vec<PrefixProposal>,
    ambiguous: Vec<PrefixAmbiguity>,
    /// Ids whose address falls inside no visible folder's range.
    unmatched: Vec<Uuid>,
    /// Ids already in the folder their range names, or in a folder beneath it (ADR-176 decision 2).
    /// Not a move, so in none of the three lists above.
    in_place: Vec<Uuid>,
    /// Whether **any** folder this caller can see carries a range at all.
    ///
    /// Without this, a deployment with no NetBox reports every node as unmatched and the operator
    /// cannot tell "these addresses are not covered" from "there was never anything to match
    /// against" — one message for two situations is how an inert feature looks like a working one.
    any_prefixes: bool,
}

/// Shape this domain's DTOs from the shared fold (`yagra_base::groups::fold_prefix_matches`).
///
/// The fold itself moved to `yagra_base::groups` in ADR-131, because a second caller appeared that asks
/// the same question about **addresses that are not nodes yet**. What is left here is the part
/// that is genuinely about this domain: turning `(key, group, prefix)` into the node-shaped DTOs
/// this endpoint publishes.
fn node_prefix_dtos(
    fold: yagra_base::groups::PrefixFold<Uuid>,
) -> (Vec<PrefixProposal>, Vec<PrefixAmbiguity>, Vec<Uuid>) {
    (
        fold.matched
            .into_iter()
            .map(|(node_id, group_id, prefix)| PrefixProposal {
                node_id,
                group_id,
                prefix,
            })
            .collect(),
        fold.ambiguous
            .into_iter()
            .map(|(node_id, group_ids)| PrefixAmbiguity { node_id, group_ids })
            .collect(),
        fold.unmatched,
    )
}

/// Add and/or remove tags across many nodes at once (ADR-135).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct BulkNodeTags {
    node_ids: Vec<Uuid>,
    /// Labels to add to every named node. One a node already carries is a no-op, and one not named
    /// here is left alone. Same validation as the single-node edit.
    ///
    /// ⚠️ Adds to each node's **own** labels. A label a node inherits from its folder is not
    /// touched by this, and cannot be removed by it.
    #[serde(default)]
    add: Vec<String>,
    /// Labels to take off every named node. One a node does not carry is not an error.
    ///
    /// ⚠️ Not length- or character-checked, for the reason `normalized_removals` records: a label
    /// already stored may predate the rules that now apply to new ones.
    #[serde(default)]
    remove: Vec<String>,
}

/// What a bulk tag edit actually did.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct BulkTagResult {
    /// Distinct ids the request named, after de-duplication.
    requested: usize,
    /// Rows that were actually written. **Lower than `requested` is normal**: an id can name a node
    /// that has since been deleted, or one outside the caller's scope. The two are not
    /// distinguished — saying which would confirm that a node the caller may not see exists.
    applied: u64,
}

/// Label many nodes at once — the operation that makes tagging usable at all.
///
/// 🚨 **This MERGES; it does not replace.** The caller picked rows in the inventory tree and knows
/// one label it wants on all of them; it has no idea what else each of them carries. A replacing
/// bulk write would silently wipe every other label on every selected node
/// (`PUT /nodes/{id}/bindings` replaces, and that is correct there because the dialog shows the
/// whole map).
///
/// ⚠️ **Scoped via `Scoped`, not `Admin` alone.** `manage_config` is held by Operator, and an
/// Operator can be group-scoped, so a bulk write that skipped the scope would let one site's
/// operator relabel another's. This is the shape `POST /nodes/move` chose deliberately (ADR-124
/// decision 8). The single-node writes took `VisibleNode` later: their old `ADMIN_CFG` claim let a
/// scoped caller write any node by id (ADR-158 A8).
#[utoipa::path(
    post, path = "/api/v1/nodes/tags", tag = "nodes",
    request_body = BulkNodeTags,
    responses(
        (status = 200, description = "How many of the named nodes were relabelled", body = BulkTagResult),
        (status = 400, description = "An illegal tag key or value, or more ids than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn bulk_tag_nodes(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<BulkNodeTags>,
) -> ApiResult<Json<BulkTagResult>> {
    if body.node_ids.len() > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!(
                "at most {NODE_MOVE_BATCH_MAX} nodes may be relabelled in one request, got {}",
                body.node_ids.len()
            ),
        ));
    }
    let add = validated_labels(body.add)?;
    let remove = normalized_removals(body.remove);
    let (requested, applied) = admin
        .repo
        .merge_node_tags(&body.node_ids, &add, &remove, scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "bulk tag nodes", "failed to tag nodes")
        })?;
    // The audit middleware records method and path only, so without this the log says that someone
    // relabelled something and never how much (the bulk move does the same).
    tracing::info!(
        requested,
        applied,
        added = add.len(),
        removed = remove.len(),
        "bulk node tag"
    );
    Ok(Json(BulkTagResult { requested, applied }))
}

#[utoipa::path(
    post, path = "/api/v1/nodes/move", tag = "nodes",
    request_body = BulkNodeMove,
    responses(
        (status = 200, description = "How many of the named nodes moved", body = BulkMoveResult),
        (status = 400, description = "Unknown destination folder, both `before` and `after` given, or more ids than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the caller cannot see ungrouped nodes", body = super::error::ErrorBody),
        (status = 404, description = "The destination folder is not one this caller may act on", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn move_nodes(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<BulkNodeMove>,
) -> ApiResult<Json<BulkMoveResult>> {
    if body.node_ids.len() > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!(
                "at most {NODE_MOVE_BATCH_MAX} nodes may be moved in one request, got {}",
                body.node_ids.len()
            ),
        ));
    }
    // The same refusal the single-node placement endpoint makes: the two are separate ordering
    // hints and a request carrying both has not said where it wants the nodes.
    if body.before.is_some() && body.after.is_some() {
        return Err(ApiError::bad_request(
            "invalid_placement",
            "specify at most one of before/after",
        ));
    }
    // The destination is checked before the ids: moving nodes *into* a folder this caller may not
    // act on would put them where that caller can no longer reach them.
    require_visible_destination(&scope, body.group_id)?;
    super::groups::require_group_exists(&admin, body.group_id).await?;
    // Two writers, because appending does not need to read the destination first: the plain move
    // takes the `MAX(sort_order)` inside its own statement, and paying for a sibling read on every
    // "Move to…" would be a round trip for an answer nobody asked for.
    let placed = body.before.is_some() || body.after.is_some();
    let done = if placed {
        admin
            .repo
            .place_node_batch(
                &body.node_ids,
                body.group_id,
                body.before,
                body.after,
                scope.group_filter(),
            )
            .await
    } else {
        admin
            .repo
            .set_node_group_batch(&body.node_ids, body.group_id, scope.group_filter())
            .await
    };
    let (requested, moved) = done.map_err(|e| {
        ApiError::from_internal(e.as_ref(), "bulk move nodes", "failed to move nodes")
    })?;
    // The audit middleware records method and path only, so without this the log says that someone
    // moved something and never how much (`api/maintenance.rs` does the same for its bulk clear).
    tracing::info!(requested, moved, group = ?body.group_id, placed, "bulk node move");
    Ok(Json(BulkMoveResult { requested, moved }))
}

/// One destination of an IP-range move: a folder, and the nodes the preview proposed for it.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct PrefixMoveDestination {
    group_id: Uuid,
    node_ids: Vec<Uuid>,
}

/// Apply what `POST /api/v1/nodes/move-preview` proposed and the operator accepted: every
/// destination at once, in one transaction (ADR-172 decision 2).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct PrefixMoveReq {
    moves: Vec<PrefixMoveDestination>,
}

/// What one destination of an IP-range move did.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct PrefixMoveOutcome {
    group_id: Uuid,
    /// Distinct ids named for this folder.
    requested: usize,
    /// Rows that moved. Lower than `requested` for a node deleted since the preview or outside the
    /// caller's scope — the same meaning as in `BulkMoveResult`.
    moved: u64,
}

/// What an IP-range move did, one entry per destination in the order given.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct PrefixMoveResult {
    results: Vec<PrefixMoveOutcome>,
}

#[utoipa::path(
    post, path = "/api/v1/nodes/move-by-prefix", tag = "nodes",
    request_body = PrefixMoveReq,
    responses(
        (status = 200, description = "Every destination was written, in one transaction; the counts say how many of each moved", body = PrefixMoveResult),
        (status = 400, description = "An unknown destination folder, a folder named twice (`duplicate_destination`), a node named for two folders, or more ids in total than one request may carry. Nothing moved", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "A destination folder is not one this caller may act on. Nothing moved", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn move_nodes_by_prefix(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<PrefixMoveReq>,
) -> ApiResult<Json<PrefixMoveResult>> {
    // The client sends back the pairs the preview showed rather than asking the server to match
    // again: what is applied is exactly what the operator looked at and pressed (ADR-124 decision 6).
    // One request, one transaction — it used to be one request per destination from the browser,
    // and a tab closed mid-way left the move half done with no summary (ADR-172 decision 2).
    let total: usize = body.moves.iter().map(|m| m.node_ids.len()).sum();
    if total > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!("at most {NODE_MOVE_BATCH_MAX} nodes may be moved in one request, got {total}"),
        ));
    }
    let mut destinations = std::collections::HashSet::new();
    let mut named = std::collections::HashSet::new();
    for m in &body.moves {
        if !destinations.insert(m.group_id) {
            return Err(ApiError::bad_request(
                "duplicate_destination",
                format!("folder {} is named more than once", m.group_id),
            ));
        }
        // Within one destination a repeat is harmless (the writer de-duplicates); across two it is
        // a request that has not said where the node goes.
        let mine: std::collections::HashSet<Uuid> = m.node_ids.iter().copied().collect();
        for id in mine {
            if !named.insert(id) {
                return Err(ApiError::bad_request(
                    "duplicate_node",
                    format!("node {id} is named for more than one folder"),
                ));
            }
        }
    }
    // Every destination is checked before anything is written, so a refusal moves nothing.
    for m in &body.moves {
        require_visible_destination(&scope, Some(m.group_id))?;
        super::groups::require_group_exists(&admin, Some(m.group_id)).await?;
    }
    let moves: Vec<(Uuid, Vec<Uuid>)> = body
        .moves
        .into_iter()
        .map(|m| (m.group_id, m.node_ids))
        .collect();
    let counts = admin
        .repo
        .set_node_group_batches(&moves, scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "move nodes by prefix", "failed to move nodes")
        })?;
    let results: Vec<PrefixMoveOutcome> = moves
        .iter()
        .zip(counts)
        .map(|((group_id, _), (requested, moved))| PrefixMoveOutcome {
            group_id: *group_id,
            requested,
            moved,
        })
        .collect();
    let moved: u64 = results.iter().map(|r| r.moved).sum();
    tracing::info!(
        destinations = results.len(),
        requested = total,
        moved,
        "node move by prefix"
    );
    Ok(Json(PrefixMoveResult { results }))
}

/// Refuse a move into a folder the caller may not act on — `404` for a folder outside their scope
/// (its existence is not theirs to learn), `403 out_of_scope` for "ungrouped" when they cannot see
/// ungrouped nodes. One rule for the three writers that move a node: the bulk move, the single move
/// and the drag placement (ADR-158 A8).
fn require_visible_destination(
    scope: &super::scope::NodeScope,
    group: Option<Uuid>,
) -> Result<(), ApiError> {
    match group {
        Some(group) => super::scope::require_visible_group(scope, group),
        None if !scope.allows_group(None) => Err(ApiError::forbidden_code(
            "out_of_scope",
            "this token cannot see ungrouped nodes",
        )),
        None => Ok(()),
    }
}

/// The nodes to delete.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct BulkNodeDelete {
    node_ids: Vec<Uuid>,
}

/// What a bulk delete actually did.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct BulkDeleteResult {
    /// Distinct ids the request named, after de-duplication.
    requested: usize,
    /// Nodes actually deleted. **Lower than `requested` is normal**: an id can name a node that no
    /// longer exists, or one outside the caller's scope. The two are not distinguished.
    deleted: u64,
}

/// Delete many nodes in one request.
///
/// Scoped to the caller's folders: a node outside them is not deleted and is not counted.
#[utoipa::path(
    post, path = "/api/v1/nodes/delete", tag = "nodes",
    request_body = BulkNodeDelete,
    responses(
        (status = 200, description = "How many of the named nodes were deleted", body = BulkDeleteResult),
        (status = 400, description = "More ids than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_nodes(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<BulkNodeDelete>,
) -> ApiResult<Json<BulkDeleteResult>> {
    // Refused, never truncated (ADR-124 decision 7): a truncated delete would report the whole batch
    // handled while leaving everything past the cut in place.
    if body.node_ids.len() > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!(
                "at most {NODE_MOVE_BATCH_MAX} nodes may be deleted in one request, got {}",
                body.node_ids.len()
            ),
        ));
    }
    let (requested, deleted) = admin
        .repo
        .delete_nodes_batch(&body.node_ids, scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "bulk delete nodes", "failed to delete nodes")
        })?;
    // The audit middleware records method and path only, so without this the log says that someone
    // deleted something and never how much — the same reason the bulk move logs.
    tracing::info!(requested, deleted, "bulk node delete");
    Ok(Json(BulkDeleteResult { requested, deleted }))
}

#[utoipa::path(
    post, path = "/api/v1/nodes/move-preview", tag = "nodes",
    request_body = NodeIdBatch,
    responses(
        (status = 200, description = "Which folder's IP range contains each node's address", body = MovePreviewResult),
        (status = 400, description = "More ids than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn preview_move_by_prefix(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<NodeIdBatch>,
) -> ApiResult<Json<MovePreviewResult>> {
    if body.node_ids.len() > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!(
                "at most {NODE_MOVE_BATCH_MAX} nodes may be examined in one request, got {}",
                body.node_ids.len()
            ),
        ));
    }
    let hits = admin
        .groups
        .match_prefixes(&body.node_ids, scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "match node prefixes",
                "failed to match prefixes",
            )
        })?;
    let any_prefixes = admin
        .groups
        .any_prefixes(scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "read group prefixes", "failed to read prefixes")
        })?;
    let (in_place, left, hits) = split_in_place(&admin, &body.node_ids, hits).await?;
    let (matched, ambiguous, unmatched) =
        node_prefix_dtos(yagra_base::groups::fold_prefix_matches(&left, hits));
    Ok(Json(MovePreviewResult {
        matched,
        ambiguous,
        unmatched,
        in_place,
        any_prefixes,
    }))
}

/// Take the nodes already where their range puts them out of a match (ADR-176 decision 2). Returns
/// those ids, and what is left to fold.
async fn split_in_place(
    admin: &Admin,
    requested: &[Uuid],
    hits: Vec<yagra_base::groups::PrefixHit<Uuid>>,
) -> Result<
    (
        Vec<Uuid>,
        Vec<Uuid>,
        Vec<yagra_base::groups::PrefixHit<Uuid>>,
    ),
    ApiError,
> {
    let found = admin.groups.nodes_in_place(&hits).await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "read node placement",
            "failed to match prefixes",
        )
    })?;
    let (left, hits) = yagra_base::groups::without_in_place(requested, hits, &found);
    let in_place = requested
        .iter()
        .copied()
        .filter(|id| found.contains(id))
        .collect();
    Ok((in_place, left, hits))
}

/// How many ambiguous or unmatched nodes a subtree proposal names. The totals are always exact;
/// the lists are a sample, because a whole inventory with no ranges would otherwise name every
/// node it has (ADR-176 decision 4).
const SUBTREE_PREVIEW_LIST_MAX: usize = 200;

/// Which folder a subtree proposal covers.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct SubtreeMoveReq {
    /// The folder whose subtree to examine. `null` examines the whole inventory the caller may
    /// see, ungrouped nodes included.
    #[serde(default)]
    group_id: Option<Uuid>,
}

/// A node named in a subtree proposal, so the dialog can show it without the tree having loaded it.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct PreviewNodeLabel {
    node_id: Uuid,
    name: String,
    address: String,
}

/// What the IP-range match proposes for a whole subtree. **A proposal, not an action**, like
/// [`MovePreviewResult`], and applied through the same `POST /api/v1/nodes/move-by-prefix`.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct SubtreeMovePreviewResult {
    /// At most 1,000 proposals — what one `move-by-prefix` request may carry. Apply them and ask
    /// again: the moved nodes are then in place, so the next slice comes back.
    matched: Vec<PrefixProposal>,
    /// Every node that would move, including those past the first 1,000.
    matched_total: usize,
    /// At most 200.
    ambiguous: Vec<PrefixAmbiguity>,
    ambiguous_total: usize,
    /// At most 200.
    unmatched: Vec<Uuid>,
    unmatched_total: usize,
    /// Nodes already in the folder their range names, or beneath it. Counted, not listed.
    in_place_total: usize,
    /// Name and address of every node the three lists above name.
    nodes: Vec<PreviewNodeLabel>,
    /// Whether **any** folder this caller can see carries a range at all.
    any_prefixes: bool,
}

#[utoipa::path(
    post, path = "/api/v1/nodes/move-preview/subtree", tag = "nodes",
    request_body = SubtreeMoveReq,
    responses(
        (status = 200, description = "Which folder's IP range contains the address of each node in the subtree (or the whole inventory)", body = SubtreeMovePreviewResult),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 400, description = "The folder does not exist (`invalid_group`) — answered to a caller who may see every folder", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "The folder is not one this caller may see", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn preview_move_by_subtree(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<SubtreeMoveReq>,
) -> ApiResult<Json<SubtreeMovePreviewResult>> {
    if let Some(g) = body.group_id {
        super::scope::require_visible_group(&scope, g)?;
        super::groups::require_group_exists(&admin, Some(g)).await?;
    }
    let fail = |what: &'static str| {
        move |e: anyhow::Error| {
            ApiError::from_internal(e.as_ref(), what, "failed to match prefixes")
        }
    };
    let ids = admin
        .groups
        .nodes_under(body.group_id, scope.group_filter())
        .await
        .map_err(fail("list subtree nodes"))?;
    let hits = admin
        .groups
        .match_prefixes(&ids, scope.group_filter())
        .await
        .map_err(fail("match node prefixes"))?;
    let any_prefixes = admin
        .groups
        .any_prefixes(scope.group_filter())
        .await
        .map_err(fail("read group prefixes"))?;
    let (in_place, left, hits) = split_in_place(&admin, &ids, hits).await?;
    let (mut matched, mut ambiguous, mut unmatched) =
        node_prefix_dtos(yagra_base::groups::fold_prefix_matches(&left, hits));
    let (matched_total, ambiguous_total, unmatched_total) =
        (matched.len(), ambiguous.len(), unmatched.len());
    matched.truncate(NODE_MOVE_BATCH_MAX);
    ambiguous.truncate(SUBTREE_PREVIEW_LIST_MAX);
    unmatched.truncate(SUBTREE_PREVIEW_LIST_MAX);
    let named: Vec<Uuid> = matched
        .iter()
        .map(|m| m.node_id)
        .chain(ambiguous.iter().map(|a| a.node_id))
        .chain(unmatched.iter().copied())
        .collect();
    let nodes = admin
        .groups
        .node_labels(&named)
        .await
        .map_err(fail("read node labels"))?
        .into_iter()
        .map(|(node_id, name, address)| PreviewNodeLabel {
            node_id,
            name,
            address,
        })
        .collect();
    Ok(Json(SubtreeMovePreviewResult {
        matched,
        matched_total,
        ambiguous,
        ambiguous_total,
        unmatched,
        unmatched_total,
        in_place_total: in_place.len(),
        nodes,
        any_prefixes,
    }))
}

/// Drag-reorder a node within (or into) a group, positioning it relative to a sibling.
/// `group_id` is the destination group (`null` ⇒ ungrouped); `before`/`after` name the sibling to
/// land next to (both omitted ⇒ append to the end). At most one of before/after may be set.
///
/// ⚠️ **A sibling is a folder OR a node** (ADR-162). Under one group the two are one ordered list,
/// so `before`/`after` may carry a folder id and the node lands at that row's edge. An id that
/// names neither appends.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NodePlacement {
    #[serde(default)]
    group_id: Option<Uuid>,
    #[serde(default)]
    before: Option<Uuid>,
    #[serde(default)]
    after: Option<Uuid>,
}

#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/placement", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = NodePlacement,
    responses(
        (status = 204, description = "Node repositioned"),
        (status = 400, description = "Both `before` and `after` were given", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the caller cannot see ungrouped nodes", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or the node or the destination folder is outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn place_node(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<NodePlacement>,
) -> ApiResult<StatusCode> {
    if body.before.is_some() && body.after.is_some() {
        return Err(ApiError::bad_request(
            "invalid_placement",
            "specify at most one of before/after",
        ));
    }
    require_visible_destination(&scope, body.group_id)?;
    // Order among the destination folder's current rows — its sub-folders as well as its nodes
    // (ADR-162) — excluding the moving node so it doesn't anchor against itself, then interpolate
    // a fractional order next to the target.
    let siblings: Vec<(Uuid, f64)> = admin
        .repo
        .ordered_tree_siblings(body.group_id)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "load node siblings", "failed to move node")
        })?
        .into_iter()
        .filter(|(sid, _)| *sid != id)
        .collect();
    let order = placement_order(&siblings, body.before, body.after);
    let found = admin
        .repo
        .place_node(id, body.group_id, order)
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "place node", "failed to move node"))?;
    node_write_result(found, id)
}

// ── Poll pools (ADR-009/020) ─────────────────────────────────────────────────

/// Validate an operator-supplied pool name for an **update**, returning the DB update instruction:
/// outer `None` = the field was absent, leave the node's pool unchanged; inner `None` = clear it to
/// NULL (the node falls back to the `default` pool); inner `Some` = set it.
///
/// A pool name becomes the `yagra.jobs.<pool>` / assignment subject, so it must already be a legal
/// single NATS token (`[A-Za-z0-9_-]`). Anything that would sanitize to a *different* string (dots,
/// spaces, slashes, …) is **rejected** rather than silently rewritten, so operator intent stays
/// explicit. Surrounding whitespace is trimmed first (matching the sibling vendor/model fields), and
/// a value that trims to empty clears the pool.
pub(crate) fn validate_pool_update(
    pool: Option<String>,
) -> Result<Option<Option<String>>, ApiError> {
    let Some(raw) = pool else {
        return Ok(None); // field absent → leave the pool as-is
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Some(None)); // explicit clear → NULL (default pool)
    }
    Ok(Some(Some(super::util::pool_token(trimmed)?.to_owned())))
}

/// [`validate_pool_update`] for a **create** path, where there is no prior value to leave alone:
/// absent and empty both mean "no pool" (inherit from the folder, else the default pool).
///
/// Every path that writes a pool must go through one of these two. The pool name becomes the
/// `yagra.jobs.<pool>` subject verbatim (`subjects::jobs_for_pool` does not sanitize), so an
/// unvalidated value like `tokyo.1` would publish to a subject no poller subscribes to and the
/// node's jobs would be silently discarded.
pub(crate) fn validate_pool_create(pool: Option<String>) -> Result<Option<String>, ApiError> {
    Ok(validate_pool_update(pool)?.flatten())
}

/// Move a node (or a folder) to a poll-pool, or clear it back to inherited. Absent or `""` ⇒ NULL
/// (inherit from the folder, else the default pool).
#[derive(Deserialize, utoipa::ToSchema)]
pub(crate) struct PoolAssignment {
    #[serde(default)]
    pub pool: Option<String>,
}

/// `PUT /api/v1/nodes/:node_id/pool` — set just the node's own pool.
///
/// Deliberately **not** folded into [`set_node_bindings`]: that handler overwrites
/// profile/credential/vendor/model unconditionally (only its `pool` is three-state-gated), so a
/// pool-only caller going through it would silently blank all four.
#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/pool", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = PoolAssignment,
    responses(
        (status = 204, description = "Pool set, or cleared back to inherited"),
        (status = 400, description = "Illegal pool name", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or the node is outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_node_pool(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<PoolAssignment>,
) -> ApiResult<StatusCode> {
    // A single-field endpoint has no "leave unchanged" case, so absent and empty both mean clear.
    let pool = validate_pool_create(body.pool)?;
    let found = admin
        .repo
        .set_node_pool(id, pool.as_deref())
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "set node pool", "failed to set node pool")
        })?;
    node_write_result(found, id)
}

/// The address a node should be monitored at from now on (ADR-281).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NodeAddress {
    /// An IPv4 or IPv6 address, written as a literal.
    address: String,
}

/// What changing a node's address did.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NodeAddressChanged {
    /// What became of the node's config backup: it goes on at the new address (`carried`), its
    /// logins are withheld until someone switches it on again (`withheld`), or it is not switched
    /// on (`not_switched_on`).
    backup: yagra_base::config_backup::AddressMoveBackup,
}

/// `PUT /api/v1/nodes/:node_id/address` — monitor a device node at another of its addresses
/// (ADR-281). The node keeps its id, so its metrics, alerts, thresholds and maintenance windows
/// carry on; the folder is left as it is (decision 4).
///
/// A field of its own rather than one more in [`set_node_bindings`], whose body replaces the
/// profile and credential. Only a `device` node: a Meraki node and a controller-managed AP have
/// their address written by a sync, and a URL or DNS monitor's address means something else.
///
/// ⚠️ The config-backup lock (`bound_address`) moves with the address only for a caller who could
/// have switched the backup on: a signed-in person who manages credentials and sees every folder
/// (decision 6, the gate of ADR-210 decision 73). For anyone else — an API token above all — the
/// backup stops, exactly as for an address changed by any other writer, so changing an address is
/// never a way to send the node's logins somewhere new.
#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/address", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = NodeAddress,
    responses(
        (status = 200, description = "Address changed; what became of the node's config backup", body = NodeAddressChanged),
        (status = 400, description = "Not an address a node can be monitored at: not an IP literal, or the unspecified, a loopback, a link-local or a multicast address (`invalid_address`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or the node is outside the caller's scope", body = super::error::ErrorBody),
        (status = 409, description = "`not_a_device`: a URL, DNS, Meraki or controller-managed AP node, whose address is not this kind of address", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_node_address(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    may_hand_out: super::config_backup::MayHandOutLogins,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<NodeAddress>,
) -> ApiResult<Json<NodeAddressChanged>> {
    let address = parse_node_address(&body.address)?;
    let kind = NodeKind::resolve(super::checks::current_node_rows(&admin, id).await?);
    if kind != NodeKind::Device {
        return Err(ApiError::conflict(
            "not_a_device",
            format!(
                "a {} node's address is not chosen by hand",
                kind.display_name()
            ),
        ));
    }
    let carry_lock = may_hand_out.allowed() && scope.is_all();
    let backup = admin
        .config_backup
        .move_node_address(id, address, carry_lock)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "set node address",
                "failed to change the address",
            )
        })?
        .ok_or_else(|| ApiError::not_found("node_not_found", format!("no node {id}")))?;
    // oxidized holds the old address in its node list until it re-reads it: carried, it should
    // fetch at the new one now; withheld, it should drop the node now rather than within five
    // minutes, as switching the backup on or off does.
    match backup {
        AddressMoveBackup::Carried | AddressMoveBackup::Withheld => {
            super::config_backup::reload_quietly(&admin).await;
        }
        AddressMoveBackup::NotSwitchedOn => {}
    }
    Ok(Json(NodeAddressChanged { backup }))
}

/// An address a node may be monitored at: an IP literal that names one device from a poller.
/// Also what Rediscover reads a device at before a move.
///
/// Refused (ADR-281): the unspecified address, which is how "this node has no address" is stored
/// (ADR-175); a loopback, which would have the poller ask itself — a device reports one on every
/// `InLoopBack0`; a link-local address, which names nothing outside its own link; and a multicast
/// group. An IPv4 address written IPv6-mapped is judged as the IPv4 address it is, and returned
/// as that address: stored mapped, the node would be polled over IPv6 and match no other
/// registration of the same device.
pub(super) fn parse_node_address(raw: &str) -> Result<IpAddr, ApiError> {
    match raw.trim().parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(ip) if monitorable(ip) => Ok(ip),
        _ => Err(ApiError::bad_request(
            "invalid_address",
            format!("address {raw:?} is not an IP address a node can be monitored at"),
        )),
    }
}

fn monitorable(ip: IpAddr) -> bool {
    let link_local = match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    };
    !(ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || link_local)
}

/// Move MANY nodes to one poll-pool at once.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct BulkNodePool {
    node_ids: Vec<Uuid>,
    /// Absent or `""` clears every named node back to inherited, exactly as the single-node form
    /// reads it. There is no "leave unchanged" case: the whole request is about this one field.
    #[serde(default)]
    pool: Option<String>,
}

/// What a bulk pool change actually did.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct BulkPoolResult {
    /// Distinct ids the request named, after de-duplication.
    requested: usize,
    /// Rows actually written. **Lower than `requested` is normal**: an id can name a node that has
    /// since been deleted, or one outside the caller's scope. The two are not distinguished.
    applied: u64,
}

/// Move many nodes to one poll-pool, or clear them all back to inherited (ADR-124 Inc.10).
///
/// Re-homing a site onto different pollers is the case the two existing writers cannot serve: the
/// folder-wide `PUT /node-groups/{id}/pool` only reaches nodes that share a folder, and the
/// per-node `PUT /nodes/{node_id}/pool` meant one request each.
///
/// ⚠️ **Scoped via `Scoped`, not `Admin` alone** — the shape `POST /nodes/move` chose deliberately
/// (ADR-124 decision 8). The single-node writer is `NodeScoped` too since ADR-158 A8.
/// `manage_config` is held by Operator, an Operator can be group-scoped, and the pool decides which
/// poller reaches a device, so an unscoped bulk write would let one site's operator strand
/// another's inventory on a poller that cannot see it.
#[utoipa::path(
    post, path = "/api/v1/nodes/pool", tag = "nodes",
    request_body = BulkNodePool,
    responses(
        (status = 200, description = "How many of the named nodes were moved to the pool", body = BulkPoolResult),
        (status = 400, description = "Illegal pool name, or more ids than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn bulk_set_node_pool(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<BulkNodePool>,
) -> ApiResult<Json<BulkPoolResult>> {
    if body.node_ids.len() > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!(
                "at most {NODE_MOVE_BATCH_MAX} nodes may be moved to a pool in one request, got {}",
                body.node_ids.len()
            ),
        ));
    }
    // The same validator the single-node and folder writers use: a name that would sanitize to a
    // different NATS token is refused rather than silently rewritten.
    let pool = validate_pool_create(body.pool)?;
    let (requested, applied) = admin
        .repo
        .set_node_pool_batch(&body.node_ids, pool.as_deref(), scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "bulk set node pool", "failed to set the pool")
        })?;
    // The audit middleware records method and path only, so without this the log says that someone
    // re-homed something and never how much (the bulk move and the bulk tag do the same).
    tracing::info!(requested, applied, pool = ?pool, "bulk node pool");
    Ok(Json(BulkPoolResult { requested, applied }))
}

// ── Name from device (ADR-208 Inc.2) ────────────────────────────────────────────────────────────

/// One node whose name would become its device's name.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NameFromDeviceRow {
    node_id: Uuid,
    /// The name the node has now.
    name: String,
    /// The name the device gives itself (`sysName`, accepted after two reads in a row).
    sys_name: String,
}

/// What "name from device" would do to the selected nodes.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NameFromDevicePreview {
    /// Distinct ids the request named.
    requested: usize,
    /// The nodes that would be renamed, ordered by their current name.
    changes: Vec<NameFromDeviceRow>,
    /// Device nodes whose `sysName` has not been accepted yet — nothing to rename them to.
    no_device_name: usize,
    /// Device nodes already named as their device names itself.
    already_same: usize,
}

/// One rename the dialog showed, echoed back so the write can refuse a node that moved since.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NameFromDeviceChange {
    node_id: Uuid,
    /// The name the dialog showed as current.
    from: String,
    /// The device's name the dialog showed.
    to: String,
}

/// The renames a person accepted.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct NameFromDeviceBody {
    changes: Vec<NameFromDeviceChange>,
}

/// What a "name from device" apply did.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct NameFromDeviceResult {
    /// Distinct nodes the request named.
    requested: usize,
    /// Nodes renamed. **Lower than `requested` is normal**: a node renamed, re-read, deleted or moved
    /// out of the caller's folders since the preview is left as it is. The cases are not told apart.
    applied: u64,
}

fn refuse_over_the_batch_cap(len: usize) -> ApiResult<()> {
    if len > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!("at most {NODE_MOVE_BATCH_MAX} nodes may be renamed in one request, got {len}"),
        ));
    }
    Ok(())
}

/// Preview renaming the selected nodes to their device's name (ADR-208 Inc.2).
///
/// A POST only because the id list is too long for a query string; it writes nothing, and it is in
/// `changes_monitoring_config`'s exemptions for that reason. Device nodes the caller may see only.
#[utoipa::path(
    post, path = "/api/v1/nodes/name-from-device/preview", tag = "nodes",
    request_body = NodeIdBatch,
    responses(
        (status = 200, description = "Which of the selected nodes would be renamed, and how many would not", body = NameFromDevicePreview),
        (status = 400, description = "More ids than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn preview_name_from_device(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<NodeIdBatch>,
) -> ApiResult<Json<NameFromDevicePreview>> {
    refuse_over_the_batch_cap(body.node_ids.len())?;
    let requested = body
        .node_ids
        .iter()
        .collect::<std::collections::HashSet<_>>()
        .len();
    let rows = admin
        .repo
        .name_from_device_inputs(&body.node_ids, scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "preview name from device",
                "failed to read the nodes",
            )
        })?;
    let mut preview = NameFromDevicePreview {
        requested,
        changes: Vec::new(),
        no_device_name: 0,
        already_same: 0,
    };
    for row in rows {
        match row.sys_name {
            None => preview.no_device_name += 1,
            Some(sys_name) if sys_name == row.name => preview.already_same += 1,
            Some(sys_name) => preview.changes.push(NameFromDeviceRow {
                node_id: row.node,
                name: row.name,
                sys_name,
            }),
        }
    }
    Ok(Json(preview))
}

/// Rename nodes to their device's name, as the preview showed (ADR-208 Inc.2).
///
/// A renamed node's name then equals its `sysName`, so it follows the device from here on. Each
/// change is written only while the node still holds the name and the `sysName` that were shown.
/// ⚠️ Scoped via `Scoped` for the reason `POST /nodes/pool` is: an Operator holds `manage_config`
/// and can be group-scoped.
#[utoipa::path(
    post, path = "/api/v1/nodes/name-from-device", tag = "nodes",
    request_body = NameFromDeviceBody,
    responses(
        (status = 200, description = "How many of the named nodes were renamed", body = NameFromDeviceResult),
        (status = 400, description = "More changes than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn apply_name_from_device(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<NameFromDeviceBody>,
) -> ApiResult<Json<NameFromDeviceResult>> {
    refuse_over_the_batch_cap(body.changes.len())?;
    let changes: Vec<(Uuid, String, String)> = body
        .changes
        .into_iter()
        .map(|c| (c.node_id, c.from, c.to))
        .collect();
    let (requested, applied) = admin
        .repo
        .rename_to_sys_name(&changes, scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "rename to device name",
                "failed to rename the nodes",
            )
        })?;
    // The audit middleware records method and path only, so this line is what says how many.
    tracing::info!(requested, applied, "nodes renamed to their device's name");
    Ok(Json(NameFromDeviceResult { requested, applied }))
}

// ── Manual poll ──────────────────────────────────────────────────────────────

/// What an out-of-schedule poll dispatched.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct PollNowResult {
    /// How many poll jobs went to the bus. Results arrive asynchronously on the normal result
    /// path, so this confirms dispatch, not completion.
    pub dispatched: usize,
    pub node_id: Uuid,
    /// The pool the jobs were published to — the node's *effective* pool, which may be inherited
    /// from its folder rather than set on the node.
    pub pool: String,
    /// The node was last seen with an unsaved configuration over the command line, so a fetch of
    /// its configuration was asked for as well, which compares it again. It takes a minute or two.
    /// Never for a node automatic save is on for.
    pub config_check: bool,
}

/// Dispatch one node's full configured poll set (ICMP liveness + SNMP scalar/table, per its
/// bindings) to the bus immediately, bypassing the scheduler's interval and jitter.
///
/// Shared by [`poll_on_request`] and the polls Yagra makes on its own. Routing to the node's
/// *effective* pool is the part worth sharing: resolving it on only one of them would poke a
/// folder-inherited node on the default pool's subject, where no poller for it is listening.
pub(crate) async fn poll_now(
    admin: &super::AdminState,
    node_id: Uuid,
) -> Result<PollNowResult, ApiError> {
    let node = admin
        .repo
        .get_node(node_id)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "poll-now: load node", "failed to load node")
        })?
        .ok_or_else(|| ApiError::not_found("node_not_found", format!("no node {node_id}")))?;
    // Not the degrading resolver: with the folder tree unread, a folder-inherited node resolves to
    // `default`, its jobs go where no poller for it listens, and the caller is told they were
    // dispatched (ADR-158 B4).
    let resolver = super::util::pool_resolver_or_error(admin).await?;
    Ok(poll_now_with(admin, &resolver, &node).await)
}

/// "Poll now", for the REST handler and the MCP tool: the poll, and for a node whose configuration
/// was last read as unsaved, the fetch that reads it again (ADR-222 Inc.14 decision 38). A poll
/// alone cannot: over the command line that is only read when the configuration is fetched.
///
/// ⚠️ Not in [`poll_now`], which Yagra also calls itself right after such a reading.
pub(crate) async fn poll_on_request(
    admin: &super::AdminState,
    node_id: Uuid,
) -> Result<PollNowResult, ApiError> {
    let mut result = poll_now(admin, node_id).await?;
    result.config_check = super::config_backup::check_unsaved(admin, &[node_id]).await > 0;
    Ok(result)
}

/// Dispatch one node's poll set against a resolver the caller already built.
///
/// 🚨 **The split exists because the resolver is a whole-tree read** (`groups.pool_rows()`), and
/// [`poll_now`] builds one per call. A batch looping over that would rebuild the folder tree once
/// per node — the shape `MonitorHints` was introduced to remove from the sweep (ADR-111). The
/// batch builds it once; the single-node callers are unchanged, and there is still one
/// implementation of "which pool does this node's job go to".
pub(crate) async fn poll_now_with(
    admin: &super::AdminState,
    resolver: &crate::fleet::poolres::PoolResolver,
    node: &yagra_common::Node,
) -> PollNowResult {
    let node_id = node.id.0;
    let pool = resolver.resolve(node).pool;
    let dispatched = admin.dispatcher.poll_now(node, &pool).await;
    tracing::info!(node = %node_id, dispatched, pool = %pool, "manual poll dispatched");
    PollNowResult {
        dispatched,
        node_id,
        pool,
        config_check: false,
    }
}

/// The nodes to poll now.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct BulkPoll {
    node_ids: Vec<Uuid>,
}

/// What a bulk manual poll dispatched.
#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct BulkPollResult {
    /// Distinct ids the request named, after de-duplication.
    requested: usize,
    /// Nodes whose jobs were published. **Lower than `requested` is normal**: an id can name a
    /// node that has since been deleted, or one outside the caller's scope. The two are not
    /// distinguished.
    dispatched: usize,
    /// Poll jobs published in total — several per node, since a node's configured check set is
    /// dispatched whole.
    jobs: usize,
}

/// Poll many nodes now (ADR-124 Inc.12) — the batch form of `POST /nodes/{node_id}/poll`.
///
/// Confirming a change across a set of devices is the case the single-node form serves badly: it
/// is the action an operator reaches for immediately after every other bulk edit on this screen.
///
/// ⚠️ **The publishes are one per node and there is no transaction to roll back**, so a bus error
/// partway leaves the earlier nodes polled. That is accepted rather than worked around: a poll
/// writes no configuration and is idempotent, so the failure mode is "some nodes were polled
/// twice", not a half-applied change — unlike every other bulk route on this screen, which is why
/// they are single statements and this one is not.
#[utoipa::path(
    post, path = "/api/v1/nodes/poll", tag = "nodes",
    request_body = BulkPoll,
    responses(
        (status = 202, description = "How many of the named nodes were dispatched. Those whose configuration was last seen unsaved over the command line are also fetched, a few at a time, to compare it again", body = BulkPollResult),
        (status = 400, description = "More ids than one request may carry", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn poll_nodes_now(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<BulkPoll>,
) -> ApiResult<(StatusCode, Json<BulkPollResult>)> {
    if body.node_ids.len() > NODE_MOVE_BATCH_MAX {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!(
                "at most {NODE_MOVE_BATCH_MAX} nodes may be polled in one request, got {}",
                body.node_ids.len()
            ),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<Uuid> = body
        .node_ids
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect();
    let nodes = admin
        .repo
        .nodes_by_ids(&ids, scope.group_filter())
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "poll-now: load nodes", "failed to load nodes")
        })?;
    // 🚨 Built once, outside the loop. `poll_now` builds one per call and it is a whole-tree read,
    // so calling that N times would re-read the folder tree once per node. A failed read is a 500,
    // as it is for the single-node form.
    let resolver = super::util::pool_resolver_or_error(&admin).await?;
    let mut jobs = 0usize;
    for node in &nodes {
        jobs += poll_now_with(&admin, &resolver, node).await.dispatched;
    }
    // The ids the caller may see, not the ones the request named.
    let polled: Vec<Uuid> = nodes.iter().map(|n| n.id.0).collect();
    let config_checks = super::config_backup::check_unsaved(&admin, &polled).await;
    // The audit middleware records method and path only, so without this the log says that someone
    // polled something and never how much (every bulk route here does the same).
    tracing::info!(
        requested = ids.len(),
        dispatched = nodes.len(),
        jobs,
        config_checks,
        "bulk manual poll"
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(BulkPollResult {
            requested: ids.len(),
            dispatched: nodes.len(),
            jobs,
        }),
    ))
}

/// `ManageConfig` — an operator action, like a discovery scan. Audited by the mutation middleware.
/// `202` because the poll is dispatched, not finished, when this returns.
#[utoipa::path(
    post, path = "/api/v1/nodes/{node_id}/poll", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 202, description = "Jobs dispatched to the node's effective pool. A node whose configuration was last seen unsaved over the command line is also fetched, to compare it again (`config_check`)", body = PollNowResult),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn poll_node_now(
    _perm: RequireManageConfig,
    // An operator action against one node, so it is scoped like a read of that node even though
    // `ManageConfig` is admin-only today. The guard is here rather than resting on "admins are
    // unscoped": that invariant lives in the account writer, and a write path that assumes it
    // would be the thing that breaks when the invariant is relaxed.
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
) -> ApiResult<(StatusCode, Json<PollNowResult>)> {
    Ok((
        StatusCode::ACCEPTED,
        Json(poll_on_request(&admin, node_id).await?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::api::router;
    use crate::api::tests_support::{private_state, public_state, status_with};
    use axum::body::Body;
    use axum::http::{header::AUTHORIZATION, Request};
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};

    /// ADR-281: an address a node is moved to names one device from a poller.
    #[test]
    fn a_node_is_monitored_only_at_an_address_that_names_one_device() {
        for ok in ["192.0.2.10", " 198.51.100.1 ", "2001:db8::10", "10.0.0.1"] {
            assert!(parse_node_address(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "sw-01.example.com",
            "0.0.0.0",
            "::",
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "::ffff:127.0.0.1",
            "169.254.10.1",
            "fe80::1",
            "224.0.0.5",
            "ff02::1",
        ] {
            assert!(parse_node_address(bad).is_err(), "{bad}");
        }
        // Written IPv6-mapped, it is stored as the IPv4 address it was judged as.
        assert_eq!(
            parse_node_address("::ffff:192.0.2.7").expect("mapped"),
            "192.0.2.7".parse::<IpAddr>().expect("ip")
        );
    }

    fn poll_request(token: Option<&str>) -> Request<Body> {
        let mut b = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/nodes/{}/poll", Uuid::nil()));
        if let Some(t) = token {
            b = b.header(AUTHORIZATION, format!("Bearer {t}"));
        }
        b.body(Body::empty()).unwrap()
    }

    async fn status_of(st: ApiState, method: &str, path: &str, token: Option<&str>) -> StatusCode {
        let body = matches!(method, "POST" | "PUT").then_some("{}");
        status_with(st, method, path, token, body).await
    }

    /// A folder named by a word brings its whole subtree, and only the folders the caller sees
    /// count — including a matching folder ABOVE the caller's scope (ADR-258 decision 4).
    #[test]
    fn a_word_names_the_visible_folders_holding_it_and_their_subtrees() {
        let japan = Uuid::from_u128(1);
        let tokyo = Uuid::from_u128(2);
        let core = Uuid::from_u128(3);
        let osaka = Uuid::from_u128(4);
        let folders = vec![
            (japan, None, "japan".to_owned()),
            (tokyo, Some(japan), "tokyo".to_owned()),
            (core, Some(tokyo), "core".to_owned()),
            (osaka, Some(japan), "osaka".to_owned()),
        ];
        assert_eq!(folders_named(&folders, None, "tokyo"), vec![tokyo, core]);
        assert_eq!(
            folders_named(&folders, None, "japan"),
            vec![japan, tokyo, core, osaka]
        );
        assert!(folders_named(&folders, None, "nagoya").is_empty());
        // A caller who sees only Tokyo's subtree cannot match on "japan" above it.
        let visible = [tokyo, core];
        assert!(folders_named(&folders, Some(&visible), "japan").is_empty());
        assert_eq!(
            folders_named(&folders, Some(&visible), "tokyo"),
            vec![tokyo, core]
        );
        // One letter over every folder is still each folder once.
        assert_eq!(folders_named(&folders, None, "a").len(), 4);
    }

    /// A ninth word is refused on both node searches, never shortened (ADR-258 decision 1).
    #[tokio::test]
    async fn a_search_of_nine_words_is_refused_on_both_routes() {
        let nine = "a%20b%20c%20d%20e%20f%20g%20h%20i";
        for path in [
            format!("/api/v1/nodes?search={nine}"),
            format!("/api/v1/nodes/search?q={nine}"),
        ] {
            assert_eq!(
                status_of(public_state(), "GET", &path, None).await,
                StatusCode::BAD_REQUEST,
                "{path}"
            );
        }
        let eight = "a%20b%20c%20d%20e%20f%20g%20h";
        assert_eq!(
            status_of(
                public_state(),
                "GET",
                &format!("/api/v1/nodes?search={eight}"),
                None
            )
            .await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_write_stays_closed_on_a_public_dashboard() {
        // `public_dashboard` opens reads only. A manual poll is an operator action that reaches
        // real devices, so it must stay authenticated even where the dashboard is open.
        let resp = router(public_state())
            .oneshot(poll_request(None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    /// The batch form's edge validation (ADR-125). Both of these are refusals a caller can reach
    /// without a database, and both are refusals rather than quiet repairs: a request that names
    /// more folders than allowed, or names one that is not a UUID, must not come back looking like
    /// a complete answer to a smaller question.
    #[tokio::test]
    async fn the_batch_form_refuses_a_bad_group_list_rather_than_trimming_it() {
        use crate::api::tests_support::send;

        let st = private_state();
        let token = st.sessions.issue(
            Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );

        // 🚨 Over the cap: refused, not truncated. Truncating would answer about the first 64 of
        // the 65 folders asked for, with a 200 and no way for the caller to tell.
        let too_many = (0..=BY_GROUP_BATCH_MAX)
            .map(|_| Uuid::new_v4().to_string())
            .collect::<Vec<_>>()
            .join(",");
        let (status, body) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/by-group?groups={too_many}"),
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "too_many_groups");

        // An unparseable id is the same shape of mistake: it would otherwise be dropped by the
        // filter and the folder would simply be missing from the answer.
        let (status, body) = send(
            &st,
            "GET",
            "/api/v1/nodes/by-group?groups=not-a-uuid",
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_group_id");

        // ⚠️ And the single-group form is untouched — an older WebUI keeps working unchanged.
        let (status, _) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/by-group?group={}", Uuid::new_v4()),
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    /// The N-1 contract, from the side this core can actually demonstrate: the single-group form
    /// carries no `answered`, so a newer WebUI talking to a core that predates the batch form sees
    /// its absence and falls back. `skip_serializing_if` is what makes that absence real rather
    /// than a `null` the client would have to special-case.
    #[tokio::test]
    async fn the_single_group_form_carries_no_answered_echo() {
        use crate::api::tests_support::send;

        let st = private_state();
        let token = st.sessions.issue(
            Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        let (status, body) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/by-group?group={}", Uuid::new_v4()),
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.get("answered").is_none(),
            "the single-group form must look exactly as it did before ADR-125"
        );

        // The batch form echoes the set even when it can answer nothing, which is the whole point:
        // "no rows" and "this core does not understand the question" must not look alike.
        let g = Uuid::new_v4();
        let (status, body) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/by-group?groups={g}"),
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["answered"], serde_json::json!([g.to_string()]));
    }

    #[tokio::test]
    async fn a_viewer_is_forbidden_not_unauthorized() {
        // The two must stay distinguishable: 401 means "who are you", 403 means "not allowed".
        let st = private_state();
        let token = st.sessions.issue(
            Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        let resp = router(st)
            .oneshot(poll_request(Some(&token)))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn an_authorized_caller_in_skeleton_mode_gets_the_availability_error() {
        // Permission first, availability second: an operator who *is* allowed learns that the
        // write side is absent, which is exactly what the anonymous caller above must not.
        let st = private_state();
        let token = st.sessions.issue(
            Uuid::new_v4(),
            Principal::new(Role::Admin, Scope::All),
            "admin1",
        );
        let resp = router(st)
            .oneshot(poll_request(Some(&token)))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn the_result_reports_the_pool_the_jobs_actually_went_to() {
        // The pool is in the DTO because it is the non-obvious half of the answer: a node with no
        // pool of its own is polled on its folder's, and "dispatched: 3" alone hides where.
        let json = serde_json::to_value(PollNowResult {
            dispatched: 3,
            node_id: Uuid::nil(),
            pool: "site-osaka".to_owned(),
            config_check: false,
        })
        .unwrap();
        assert_eq!(json["dispatched"], 3);
        assert_eq!(json["pool"], "site-osaka");
    }

    #[test]
    fn pool_name_validation() {
        // Absent → leave the node's pool unchanged.
        assert_eq!(validate_pool_update(None).ok(), Some(None));
        // Empty / whitespace-only → clear to NULL (the default pool).
        assert_eq!(
            validate_pool_update(Some(String::new())).ok(),
            Some(Some(None))
        );
        assert_eq!(
            validate_pool_update(Some("   ".to_owned())).ok(),
            Some(Some(None))
        );
        // A legal NATS-subject token → set (surrounding whitespace is trimmed).
        assert_eq!(
            validate_pool_update(Some("tokyo".to_owned())).ok(),
            Some(Some(Some("tokyo".to_owned())))
        );
        assert_eq!(
            validate_pool_update(Some("  edge-1_lab  ".to_owned())).ok(),
            Some(Some(Some("edge-1_lab".to_owned())))
        );
        // Rejected: anything that would sanitize to a different subject token (dot / space / slash).
        assert!(validate_pool_update(Some("tokyo.1".to_owned())).is_err());
        assert!(validate_pool_update(Some("east dc".to_owned())).is_err());
        assert!(validate_pool_update(Some("a/b".to_owned())).is_err());
        // Rejected: over the length bound; the bound itself is accepted.
        let max = super::super::util::POOL_NAME_MAX;
        assert!(validate_pool_update(Some("p".repeat(max + 1))).is_err());
        assert!(validate_pool_update(Some("p".repeat(max))).is_ok());
    }

    #[test]
    fn pool_name_validation_on_create_collapses_absent_and_empty() {
        // A create has no prior value to leave alone, so "absent" and "cleared" are the same answer.
        assert_eq!(validate_pool_create(None).ok(), Some(None));
        assert_eq!(validate_pool_create(Some(String::new())).ok(), Some(None));
        assert_eq!(
            validate_pool_create(Some(" tokyo ".to_owned())).ok(),
            Some(Some("tokyo".to_owned()))
        );
        // The create paths used to skip validation entirely: `tokyo.1` reached the DB and its jobs
        // were published to `yagra.jobs.tokyo.1`, a subject no poller subscribes to, and silently
        // discarded (plain NATS, not JetStream).
        assert!(validate_pool_create(Some("tokyo.1".to_owned())).is_err());
        assert!(validate_pool_create(Some("east dc".to_owned())).is_err());
    }

    /// A store holding one RTT reading for `node`, and nothing else.
    fn store_with_rtt(node: NodeId) -> std::sync::Arc<dyn crate::tsdb::store::MetricStore> {
        let sink = crate::tsdb::sink::InMemorySink::default();
        sink.ingest(&yagra_bus::PollResult {
            samples: vec![yagra_bus::Sample::gauge("icmp_rtt_ms", 1.5)],
            ..yagra_bus::PollResult::new(Uuid::nil(), node, 0, yagra_bus::CheckOutcome::Reachable)
        });
        std::sync::Arc::new(sink)
    }

    #[tokio::test]
    async fn an_unobserved_node_falls_back_to_a_recent_rtt_sample() {
        // The alert engine has no opinion about a just-added node, and none right after a core
        // restart either. Reporting `unknown` for a node that is plainly answering pings is what
        // this fallback exists to prevent.
        //
        // The two forms must agree: the list uses the batched one and the detail view the single
        // one, and MCP's two node tools used to use neither — which is the drift this shares away.
        let node = NodeId::from(Uuid::new_v4());
        let mut st = private_state();

        assert_eq!(display_state(&st, node).await, NodeState::Unknown);
        assert_eq!(
            display_states(&st, &[node]).await.get(&node).copied(),
            Some(NodeState::Unknown)
        );

        st.store = store_with_rtt(node);
        assert_eq!(display_state(&st, node).await, NodeState::Ok);
        assert_eq!(
            display_states(&st, &[node]).await.get(&node).copied(),
            Some(NodeState::Ok),
            "the batched form must agree with the single-node form"
        );

        // A different node's sample must not make this one look alive.
        let stranger = NodeId::from(Uuid::new_v4());
        assert_eq!(display_state(&st, stranger).await, NodeState::Unknown);
        assert_eq!(
            display_states(&st, &[stranger])
                .await
                .get(&stranger)
                .copied(),
            Some(NodeState::Unknown)
        );
    }

    /// ADR-064 Inc.G on the status both surfaces serve: an access point no controller has reported
    /// for twenty minutes reads `unknown` and says since when — with no organization on the wire,
    /// and no controller either (a scoped caller may not be allowed to see it). One reported a
    /// minute ago says nothing.
    #[tokio::test]
    async fn an_access_point_its_controller_stopped_reporting_reads_unknown_and_says_since_when() {
        let st = private_state();
        let (ap, fresh, controller) = (Uuid::new_v4(), Uuid::new_v4(), NodeId::new());
        let now = crate::fleet::pool_coverage::now_unix_ms();
        let last = now - 20 * 60_000;
        for i in 0..3 {
            for (node, at) in [(ap, last + i), (fresh, now - 60_000 + i)] {
                st.alerts.note_report(NodeId::from(node), controller, at);
                st.alerts.observe(&yagra_bus::PollResult::new(
                    Uuid::nil(),
                    NodeId::from(node),
                    at,
                    yagra_bus::CheckOutcome::Reachable,
                ));
            }
        }
        let status = node_status(&st, ap).await;
        assert_eq!(status.state, NodeState::Unknown);
        let json = serde_json::to_value(&status).unwrap();
        let fault = &json["collection_fault"];
        assert_eq!(fault["cause"], "wireless_controller", "{json}");
        assert_eq!(fault["since_unix_ms"], last + 2);
        for absent in ["meraki_org", "meraki_org_name", "reason"] {
            assert!(
                fault.get(absent).is_none(),
                "{absent} on an AP's fault: {fault}"
            );
        }
        assert_eq!(
            display_states(&st, &[NodeId::from(ap)])
                .await
                .get(&NodeId::from(ap))
                .copied(),
            Some(NodeState::Unknown),
            "the list must agree with the detail"
        );

        let status = node_status(&st, fresh).await;
        assert_eq!(status.state, NodeState::Ok);
        assert!(status.collection_fault.is_none());
    }

    /// Every config write this module serves. A route missing here is a route whose authorization
    /// nothing checks.
    fn write_routes() -> Vec<(&'static str, String)> {
        let id = Uuid::nil();
        vec![
            ("POST", "/api/v1/nodes".to_owned()),
            ("DELETE", format!("/api/v1/nodes/{id}")),
            ("PUT", format!("/api/v1/nodes/{id}/bindings")),
            ("PUT", format!("/api/v1/nodes/{id}/group")),
            ("PUT", format!("/api/v1/nodes/{id}/pool")),
            ("PUT", format!("/api/v1/nodes/{id}/address")),
            ("PUT", format!("/api/v1/nodes/{id}/placement")),
            ("POST", format!("/api/v1/nodes/{id}/poll")),
        ]
    }

    #[tokio::test]
    async fn every_inventory_write_is_authenticated_before_anything_else() {
        // Guard order: the permission check runs before the availability check, so an anonymous
        // caller learns only that it is anonymous — never whether this deployment has a write side.
        for (method, path) in write_routes() {
            assert_eq!(
                status_of(public_state(), method, &path, None).await,
                StatusCode::UNAUTHORIZED,
                "{method} {path}"
            );
            assert_eq!(
                status_of(private_state(), method, &path, None).await,
                StatusCode::UNAUTHORIZED,
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn editing_the_inventory_takes_manage_config() {
        // Reshaping the inventory is an operator's job since ADR-057 — moving a node between
        // folders rewires which alerts an operator sees, and re-parenting rewires root-cause
        // suppression, both of which are the monitoring rather than the deployment. A viewer still
        // changes nothing. 503 = past the guard, into skeleton mode.
        let st = private_state();
        for (role, name, want) in [
            (Role::Viewer, "viewer1", StatusCode::FORBIDDEN),
            (Role::Operator, "op1", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let token = st
                .sessions
                .issue(Uuid::new_v4(), Principal::new(role, Scope::All), name);
            for (method, path) in write_routes() {
                assert_eq!(
                    status_of(st.clone(), method, &path, Some(&token)).await,
                    want,
                    "{role:?} {method} {path}"
                );
            }
        }
        let token = st.sessions.issue(
            Uuid::new_v4(),
            Principal::new(Role::Admin, Scope::All),
            "admin1",
        );
        for (method, path) in write_routes() {
            assert_eq!(
                status_of(st.clone(), method, &path, Some(&token)).await,
                StatusCode::SERVICE_UNAVAILABLE,
                "admin {method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn a_missing_node_reads_as_missing_not_as_a_configuration_error() {
        // `get_node` deliberately does not take the `Admin` extractor: skeleton mode has no
        // inventory, so "no write side" and "no such node" are the same fact, and 503 would send an
        // operator looking for a broken deployment instead of a wrong id.
        let st = private_state();
        let token = st.sessions.issue(
            Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        assert_eq!(
            status_of(
                st,
                "GET",
                &format!("/api/v1/nodes/{}", Uuid::nil()),
                Some(&token)
            )
            .await,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn the_reported_kind_is_the_one_that_wins_not_the_first_row_found() {
        // `get_node` returns every row it finds *and* the resolved kind. The UI branches on the
        // kind; returning the rows as well is what lets an operator see the stray row that is being
        // ignored, instead of it vanishing from the API and staying in the database forever.
        //
        // The pairing is the point: reading the configs and concluding a kind from whichever is
        // non-null is what made the node page show a URL-monitor health card for a node the poller
        // was treating as a Meraki device.
        let both = NodeRows {
            wireless_ap: false,
            meraki: true,
            cloud: true,
            url: true,
            dns: false,
        };
        assert_eq!(NodeKind::resolve(both), NodeKind::Meraki);
        assert_eq!(NodeKind::resolve(NodeRows::default()), NodeKind::Device);
    }

    #[test]
    fn a_failed_side_table_read_degrades_the_kind_the_same_way_the_scheduler_does() {
        // Every one of the three lookups in `get_node` is `unwrap_or(None)` — a check-config read
        // failure must not fail the whole node detail. That makes a failed read indistinguishable
        // from "no row", which is only safe because the scheduler degrades identically (its own
        // lookups warn and treat the node as not-that-kind). Both sides fall toward `Device`, so a
        // transient database error cannot make the API and the poller disagree about a node.
        //
        // ⚠️ One deliberate exception: the scheduler does NOT treat a failed `wireless_aps` read as
        // "not an AP" (ADR-064). An AP node's address is usually `0.0.0.0`, so polling it by mistake
        // is a false outage; the sweep keeps its last-known AP set and poll-now skips the node. Here
        // the page may badge such a node `device` for one read — a display error, not a page.
        assert_eq!(NodeKind::resolve(NodeRows::default()), NodeKind::Device);
        assert!(NodeKind::Device.is_polled_per_node());
    }

    #[test]
    fn the_inventory_row_reports_the_same_kind_the_node_detail_does() {
        // The list and the detail are two code paths answering one question, and an operator moves
        // between them in one click — a row badged `device` that opens a page saying `url` is the
        // disagreement `NodeKind::resolve` exists to make impossible. `resolve_kinds` therefore
        // delegates, and delegation is cheap to "optimize" back into a local `if` chain, so pin it
        // over every combination of side-table rows rather than over the three that occur in
        // practice — the stray-row cases are exactly where a re-derived precedence would differ.
        let id = Uuid::from_u128(1);
        let ids = [id];
        for bits in 0u8..32 {
            let rows = NodeRows {
                wireless_ap: bits & 8 != 0,
                meraki: bits & 1 != 0,
                cloud: bits & 16 != 0,
                url: bits & 2 != 0,
                dns: bits & 4 != 0,
            };
            let set = |present: bool| {
                if present {
                    HashSet::from([id])
                } else {
                    HashSet::new()
                }
            };
            let sets = KindSets {
                wireless_ap: set(rows.wireless_ap),
                meraki: set(rows.meraki),
                cloud: set(rows.cloud),
                url: set(rows.url),
                dns: set(rows.dns),
            };
            let got = resolve_kinds(&ids, &sets);
            assert_eq!(
                got.get(&id).copied(),
                Some(NodeKind::resolve(rows)),
                "{rows:?}"
            );
        }
    }

    #[test]
    fn a_failed_side_table_read_degrades_a_list_row_toward_device() {
        // Each of the four reads behind `node_kinds` is `unwrap_or_default()`, so a database
        // hiccup looks exactly like "no row" — the empty-set case. It must land on `Device`, the
        // same direction `get_node` and the scheduler degrade in, or a transient error would badge
        // a URL monitor as a device on one surface and not the other.
        let id = Uuid::from_u128(2);
        let empty = KindSets::default();
        let got = resolve_kinds(&[id], &empty);
        assert_eq!(got.get(&id).copied(), Some(NodeKind::Device));
        // An id nobody asked about is not invented, and an empty page is an empty map.
        assert_eq!(got.len(), 1);
        assert!(resolve_kinds(&[], &empty).is_empty());
    }

    // ── Filter mode ─────────────────────────────────────────────────────────────────────────────

    fn n(id: u128, name: &str, pool: Option<&str>) -> Node {
        let mut node = Node::new(
            NodeId::from(Uuid::from_u128(id)),
            name,
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1)),
        );
        node.pool = pool.map(str::to_owned);
        node
    }

    #[tokio::test]
    async fn a_filter_that_is_set_widens_the_scan_and_one_that_is_not_does_not() {
        // The cost of filter mode is paid only by the filters that reject rows *after* the query.
        // A plain text search rejects nothing, so widening the scan for it would make every
        // keystroke in the tree read 5,000 rows to show 100.
        let st = public_state();
        let scope = super::super::scope::NodeScope::All;
        let (rows, truncated) = filtered_node_page(
            &st,
            &scope,
            &[SearchWord::plain("demo")],
            None,
            &NodeFilter::default(),
            100,
        )
        .await
        .expect("search succeeds");
        assert_eq!(rows.len(), 1, "the skeleton inventory holds one node");
        assert!(!truncated);
    }

    #[tokio::test]
    async fn a_state_filter_selects_on_the_state_the_row_would_display() {
        // The whole reason these run in-process: the filter and the rendered row must come from
        // one resolver, so a row can never disagree with the filter that selected it. In skeleton
        // mode the alert engine has observed nothing and there is no TSDB fallback, so every node
        // displays `unknown` — and therefore matches `unknown` and nothing else.
        let st = public_state();
        let scope = super::super::scope::NodeScope::All;
        let want_unknown = NodeFilter {
            state: vec![NodeState::Unknown],
            ..Default::default()
        };
        let (rows, _) = filtered_node_page(&st, &scope, &[], None, &want_unknown, 100)
            .await
            .expect("filter succeeds");
        assert_eq!(rows.len(), 1);
        let want_ok = NodeFilter {
            state: vec![NodeState::Ok],
            ..Default::default()
        };
        let (rows, _) = filtered_node_page(&st, &scope, &[], None, &want_ok, 100)
            .await
            .expect("filter succeeds");
        assert!(rows.is_empty(), "no node displays ok, so none may match ok");
    }

    #[tokio::test]
    async fn a_kind_filter_agrees_with_what_the_row_is_badged() {
        // Skeleton mode has no side tables, so every node resolves to `Device` — the same answer
        // `build_node_summaries` puts on the row. Asking for anything else must return nothing
        // rather than everything.
        let st = public_state();
        let scope = super::super::scope::NodeScope::All;
        for (kind, expect) in [
            (NodeKind::Device, 1),
            (NodeKind::Url, 0),
            (NodeKind::Dns, 0),
        ] {
            let f = NodeFilter {
                kind: vec![kind],
                ..Default::default()
            };
            let (rows, _) = filtered_node_page(&st, &scope, &[], None, &f, 100)
                .await
                .expect("filter succeeds");
            assert_eq!(rows.len(), expect, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn a_pool_filter_reads_the_effective_pool_not_the_stored_column() {
        // A node that sets no pool of its own is not "pool-less" — it inherits, and with no folder
        // saying otherwise it lands on the default. Filtering the column would find nothing for
        // `default`, which is the pool most of the fleet is actually in.
        let st = public_state();
        let scope = super::super::scope::NodeScope::All;
        let f = NodeFilter {
            pool: vec![yagra_bus::DEFAULT_POOL.to_owned()],
            ..Default::default()
        };
        let (rows, _) = filtered_node_page(&st, &scope, &[], None, &f, 100)
            .await
            .expect("filter succeeds");
        assert_eq!(rows.len(), 1, "the demo node inherits the default pool");
        let f = NodeFilter {
            pool: vec!["tokyo".to_owned()],
            ..Default::default()
        };
        let (rows, _) = filtered_node_page(&st, &scope, &[], None, &f, 100)
            .await
            .expect("filter succeeds");
        assert!(rows.is_empty());
    }

    #[test]
    fn the_three_node_filters_take_sets_and_an_empty_one_means_unfiltered() {
        // The inversion that would be silent: an empty set read as "match nothing" makes the whole
        // tree go blank the moment any *other* filter is set. Every set filter in this codebase
        // spells "no filter" as empty, and this is where the node list agrees.
        let none = parse_node_filter(None, None, None, None, None).expect("no filter parses");
        assert!(!none.is_set());
        let empty =
            parse_node_filter(Some(""), Some(""), Some(""), None, None).expect("empty parses");
        assert!(
            !empty.is_set(),
            "an empty value is no filter, not an empty result"
        );

        let f = parse_node_filter(Some("warning,critical,unreachable"), None, None, None, None)
            .expect("a set parses");
        assert_eq!(
            f.state,
            vec![
                NodeState::Warning,
                NodeState::Critical,
                NodeState::Unreachable
            ]
        );
        assert!(f.is_set());
    }

    #[test]
    fn an_unknown_state_or_kind_is_rejected_but_an_unknown_pool_is_not() {
        // State and kind are closed vocabularies this build owns, so a token outside them is a
        // mistake worth a 400 — dropping it would widen the answer and read as "there are no Meraki
        // nodes". A pool is a name the operator invented, so there is nothing to check against and
        // an unrecognised one must simply match nothing.
        assert!(parse_node_filter(Some("melted"), None, None, None, None).is_err());
        assert!(parse_node_filter(None, Some("toaster"), None, None, None).is_err());
        // …and the message names the real vocabulary rather than a copy of it.
        let err = parse_node_filter(Some("melted"), None, None, None, None).unwrap_err();
        let body = format!("{err:?}");
        assert!(body.contains("unreachable"), "{body}");

        let f = parse_node_filter(None, None, Some(" tokyo , , osaka "), None, None)
            .expect("pools parse");
        assert_eq!(f.pool, vec!["tokyo".to_owned(), "osaka".to_owned()]);
    }

    #[test]
    fn an_every_tag_filter_narrows_the_store_once_per_tag_up_to_the_cap() {
        // ADR-267: one narrowing naming them all for `any`; one per tag for `all`, so the scan is
        // the nodes that may carry each, and never more than the cap however long the list.
        use crate::alerts::applies_to::TagMatch;
        let r = crate::inventory::tagres::TagResolver::empty();
        let want: Vec<String> = (0..20).map(|i| format!("t{i}")).collect();
        let any = tag_narrowing(&r, &want[..2], TagMatch::Any);
        assert_eq!(any.len(), 1);
        assert_eq!(any[0].tags, want[..2].to_vec());
        let all = tag_narrowing(&r, &want[..2], TagMatch::All);
        assert_eq!(
            all.iter().map(|n| n.tags.clone()).collect::<Vec<_>>(),
            vec![vec!["t0".to_owned()], vec!["t1".to_owned()]]
        );
        assert_eq!(
            tag_narrowing(&r, &want, TagMatch::All).len(),
            TAG_NARROWINGS_MAX
        );
    }

    #[test]
    fn a_tag_filter_is_a_set_of_names_matched_by_any_or_by_all() {
        // ADR-265 decisions 3 and 5: tags are operator names (no vocabulary to refuse), several
        // are a union unless `tag_match=all` asks for every one (ADR-267), and the comparison is
        // exact because tags are stored case-sensitively.
        use crate::alerts::applies_to::{carries, TagMatch};
        let f =
            parse_node_filter(None, None, None, Some(" core , , wan "), None).expect("tags parse");
        assert_eq!(f.tag, vec!["core".to_owned(), "wan".to_owned()]);
        assert_eq!(
            f.tag_match,
            TagMatch::Any,
            "omitted = any, what every link meant"
        );
        assert!(f.is_set());
        let have = vec!["wan".to_owned(), "fw".to_owned()];
        assert!(
            carries(&have, &f.tag, f.tag_match),
            "one of the two is enough"
        );
        assert!(!carries(&have, &["core".to_owned()], TagMatch::Any));
        assert!(
            !carries(&have, &["WAN".to_owned()], TagMatch::Any),
            "case-sensitive"
        );
        assert!(
            carries(&have, &[], TagMatch::Any),
            "an empty set is no filter"
        );
        let all = parse_node_filter(None, None, None, Some("core,wan"), Some(TagMatch::All))
            .expect("all parses");
        assert!(!carries(&have, &all.tag, all.tag_match), "all needs both");
        let both = vec!["core".to_owned(), "wan".to_owned()];
        assert!(carries(&both, &all.tag, all.tag_match));
        let alone = parse_node_filter(None, None, None, None, Some(TagMatch::All)).expect("parses");
        assert!(!alone.is_set(), "tag_match with no tag narrows nothing");
    }

    #[tokio::test]
    async fn a_tag_nobody_carries_selects_no_node() {
        // The demo inventory carries no tags, so asking for one must answer nothing rather than
        // fall through to "unfiltered".
        let st = public_state();
        let scope = super::super::scope::NodeScope::All;
        let f = NodeFilter {
            tag: vec!["core".to_owned()],
            ..Default::default()
        };
        let (rows, _) = filtered_node_page(&st, &scope, &[], None, &f, 100)
            .await
            .expect("filter succeeds");
        assert!(rows.is_empty());
    }

    /// 🚨 **A tagged node that sorts past the scan ceiling is still found** (ADR-265 Inc.2).
    ///
    /// The tag filter used to read the first `NODE_SCAN_MAX` nodes by name and judge only those,
    /// so on a 6,841-node deployment a whole site whose devices sorted late vanished from the
    /// filtered tree, with a "some matches are not shown" banner as the only trace. The tests
    /// above ran it over one demo node, where no ceiling can bite. This one puts more untagged
    /// nodes ahead of the tagged ones than the scan may read, and asks the REST edge.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_tag_filter_finds_tagged_nodes_past_the_scan_ceiling(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use yagra_base::pgtest;
        let filler = yagra_base::repo::NODE_SCAN_MAX + 100;
        sqlx::query(
            "INSERT INTO nodes (id, name, address, sort_order, tags)              SELECT gen_random_uuid(), 'a-' || lpad(i::text, 6, '0'), '198.51.100.0'::inet + i, i,                     ARRAY['common']              FROM generate_series(1, $1) AS i",
        )
        .bind(filler)
        .execute(&pool)
        .await
        .expect("insert the filler nodes");
        let site = pgtest::group(&pool, "site").await;
        sqlx::query("UPDATE node_groups SET tags = ARRAY['8x5x5'] WHERE id = $1")
            .bind(site)
            .execute(&pool)
            .await
            .expect("tag the folder");
        let own = pgtest::node(&pool, "zz-own", 1, None).await;
        let inherits = pgtest::node(&pool, "zz-inherits", 2, Some(site)).await;
        let refuses = pgtest::node(&pool, "zz-refuses", 3, Some(site)).await;
        sqlx::query("UPDATE nodes SET tags = ARRAY['8x5x5', 'common'] WHERE id = $1")
            .bind(own)
            .execute(&pool)
            .await
            .expect("tag the node");
        sqlx::query("UPDATE nodes SET tags_excluded = ARRAY['8x5x5'] WHERE id = $1")
            .bind(refuses)
            .execute(&pool)
            .await
            .expect("refuse the folder's tag");
        let st = live_state(pool).await;
        let viewer = token(&st, yagra_common::Role::Viewer);

        let (status, page) = send(
            &st,
            "GET",
            "/api/v1/nodes?tag=8x5x5&limit=500",
            &viewer,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{page}");
        let mut got: Vec<String> = page["nodes"]
            .as_array()
            .expect("an array")
            .iter()
            .map(|n| n["id"].as_str().expect("an id").to_owned())
            .collect();
        got.sort_unstable();
        let mut want = vec![own.to_string(), inherits.to_string()];
        want.sort_unstable();
        assert_eq!(
            got, want,
            "own tag and folder tag, not the node that refuses it"
        );
        assert_eq!(page["truncated"], false, "every candidate was examined");

        // ADR-267: every one of a common tag and a rare one. Every filler may carry `common`, so a
        // scan narrowed by "any of the tags" holds more than the ceiling and never reaches the one
        // node that carries both; narrowed per tag, it holds only the nodes that may carry each.
        let (status, page) = send(
            &st,
            "GET",
            "/api/v1/nodes?tag=common,8x5x5&tag_match=all&limit=500",
            &viewer,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{page}");
        let got: Vec<&str> = page["nodes"]
            .as_array()
            .expect("an array")
            .iter()
            .map(|n| n["id"].as_str().expect("an id"))
            .collect();
        assert_eq!(got, vec![own.to_string().as_str()], "{page}");
        assert_eq!(
            page["truncated"], false,
            "the scan was cut to the nodes that may carry both"
        );

        // The ceiling still means what it says when that many nodes really carry the tag.
        let (status, page) = send(
            &st,
            "GET",
            "/api/v1/nodes?state=unknown&limit=500",
            &viewer,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{page}");
        assert_eq!(
            page["truncated"], true,
            "an untaggable filter still reports the bound"
        );
    }

    #[test]
    fn tag_counts_follow_inheritance_and_exclusion_and_the_callers_scope() {
        // ADR-265 decision 2: a folder's tag counts for every node below it, a node that excludes
        // it does not carry it, and a node the caller cannot see is not counted at all.
        use yagra_base::repo::NodeLabelRow;
        let site_a = Uuid::from_u128(1);
        let site_b = Uuid::from_u128(2);
        let resolver = crate::inventory::tagres::TagResolver::build(vec![
            (site_a, None, vec!["core".to_owned()], vec![]),
            (site_b, None, vec![], vec![]),
        ]);
        let row = |g: Uuid, own: &[&str], ex: &[&str]| NodeLabelRow {
            group_id: Some(g),
            tags: own.iter().map(|s| (*s).to_owned()).collect(),
            tags_excluded: ex.iter().map(|s| (*s).to_owned()).collect(),
        };
        let rows = vec![
            row(site_a, &["wan"], &[]),
            row(site_a, &[], &[]),
            row(site_a, &[], &["core"]),
            row(site_b, &["core"], &[]),
        ];
        let all = count_visible_tags(&rows, &resolver, &super::super::scope::NodeScope::All);
        assert_eq!(
            all.get("core"),
            Some(&3),
            "two inherit it, one excludes it, one owns it"
        );
        assert_eq!(all.get("wan"), Some(&1));

        let only_a = super::super::scope::NodeScope::Groups(std::sync::Arc::new(
            super::super::scope::expand(&[(site_a, None), (site_b, None)], &[site_a]),
        ));
        let scoped = count_visible_tags(&rows, &resolver, &only_a);
        assert_eq!(scoped.get("core"), Some(&2), "site-b's node is not counted");
    }

    #[test]
    fn tag_suggestions_rank_prefix_first_then_most_carried_and_count_the_rest() {
        let counts: HashMap<String, u64> = [
            ("telco", 50),
            ("core", 9),
            ("Core-dc", 30),
            ("wifi", 100),
            ("wan", 20),
        ]
        .into_iter()
        .map(|(t, n)| (t.to_owned(), n))
        .collect();

        let top = rank_tag_suggestions(counts.clone(), "", 2);
        let names: Vec<&str> = top.tags.iter().map(|t| t.tag.as_str()).collect();
        assert_eq!(names, vec!["wifi", "telco"], "no text: most carried first");
        assert_eq!(top.more, 3);

        let typed = rank_tag_suggestions(counts.clone(), " CO ", 20);
        let names: Vec<&str> = typed.tags.iter().map(|t| t.tag.as_str()).collect();
        assert_eq!(
            names,
            vec!["Core-dc", "core", "telco"],
            "case-insensitive, a prefix before a substring, then most carried"
        );
        assert_eq!(typed.more, 0);

        let none = rank_tag_suggestions(counts.clone(), "zzz", 20);
        assert!(none.tags.is_empty());
        assert_eq!(none.more, 0);

        // A chosen tag is counted whether or not it matched, and one nobody carries is 0.
        let chosen = chosen_counts(&counts, &["wan".to_owned(), "gone".to_owned()]);
        assert_eq!(
            chosen,
            vec![
                TagCount {
                    tag: "wan".to_owned(),
                    nodes: 20
                },
                TagCount {
                    tag: "gone".to_owned(),
                    nodes: 0
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_state_set_is_a_union_rather_than_an_intersection() {
        // Two states must return the rows matching *either*. In skeleton mode everything displays
        // `unknown`, so a set containing it matches and one that does not must not — which is also
        // the assertion that catches a `contains` written as an `all`.
        let st = public_state();
        let scope = super::super::scope::NodeScope::All;
        let with = NodeFilter {
            state: vec![NodeState::Ok, NodeState::Unknown],
            ..Default::default()
        };
        let (rows, _) = filtered_node_page(&st, &scope, &[], None, &with, 100)
            .await
            .expect("filter succeeds");
        assert_eq!(rows.len(), 1);
        let without = NodeFilter {
            state: vec![NodeState::Ok, NodeState::Warning],
            ..Default::default()
        };
        let (rows, _) = filtered_node_page(&st, &scope, &[], None, &without, 100)
            .await
            .expect("filter succeeds");
        assert!(rows.is_empty());
    }

    #[test]
    fn a_pool_filter_matches_a_nodes_own_pool_over_any_inheritance() {
        // `resolve_pool`'s precedence, pinned where the filter reads it: a node naming its own pool
        // is in that pool whatever its folder says. Pure, so it does not need a state.
        let resolver = crate::fleet::poolres::PoolResolver::empty();
        assert_eq!(resolver.resolve_pool(&n(1, "a", Some("osaka"))), "osaka");
        assert_eq!(
            resolver.resolve_pool(&n(2, "b", None)),
            yagra_bus::DEFAULT_POOL
        );
        // A blank string is "unset", not a pool literally named "" — otherwise a cleared field in
        // the UI would put a node into a pool no poller ever registers for.
        assert_eq!(
            resolver.resolve_pool(&n(3, "c", Some(""))),
            yagra_bus::DEFAULT_POOL
        );
    }

    /// An address filter that is not an IP address is refused, never dropped: a dropped filter
    /// answers with the whole fleet, which a duplicate check would read as "already monitored".
    #[tokio::test]
    async fn an_address_filter_that_is_not_an_ip_is_refused() {
        let st = public_state();
        let resp = router(st)
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes?address=not-an-ip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "invalid_address", "{body}");
    }

    #[tokio::test]
    async fn paging_never_reports_truncation() {
        // `next_cursor` already says there is more. A client reading both would show a "results
        // were cut" notice on every page but the last.
        let st = public_state();
        let resp = router(st)
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes?limit=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(page["truncated"], false);
    }
    // ── An accepted write (ADR-115) ──────────────────────────────────────────────────

    /// Creating a node answers 201, writes the row, and the node is then listed.
    ///
    /// The whole point of ADR-115: before it, no test in this module had ever seen a 201 from any
    /// endpoint, because every fixture was skeleton mode and this handler answered 503.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn creating_a_node_writes_the_row_and_then_lists_it(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes",
            &tok,
            Some(serde_json::json!({ "name": "core-sw-01", "address": "10.0.0.1" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
        assert_eq!(yagra_base::pgtest::rows(&pool, "nodes").await, 1);

        let (status, list) = send(&st, "GET", "/api/v1/nodes", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{list}");
        assert!(list.to_string().contains("core-sw-01"), "{list}");
    }

    /// Moving a node to another address answers 200 and writes the row, and the config backup's
    /// lock follows only a signed-in person (ADR-281 decision 6): the same move by an API token
    /// stops the backup.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn moving_a_node_keeps_its_backup_only_for_a_person(pool: sqlx::PgPool) {
        use crate::api::tests_support::{account_token, live_state, send};
        use axum::http::StatusCode;
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let (operator, _) =
            account_token(&st, "fixture-operator", yagra_common::Role::Operator).await;
        let backup = format!("/api/v1/nodes/{node}/config-backup");
        let on = serde_json::json!({"enabled": true, "input": "ssh", "model_override": "ios"});
        let (status, body) = send(&st, "PUT", &backup, &operator, Some(on)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let address = || async {
            sqlx::query_scalar::<_, String>("SELECT host(address) FROM nodes WHERE id = $1")
                .bind(node)
                .fetch_one(&pool)
                .await
                .expect("address")
        };

        let path = format!("/api/v1/nodes/{node}/address");
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &operator,
            Some(serde_json::json!({ "address": "192.0.2.30" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["backup"], "carried", "{body}");
        assert_eq!(address().await, "192.0.2.30");

        let mint = serde_json::json!({ "name": "ci", "role": "operator", "surfaces": ["rest"] });
        let (admin, _) = account_token(&st, "fixture-admin", yagra_common::Role::Admin).await;
        let (status, body) = send(&st, "POST", "/api/v1/api-tokens", &admin, Some(mint)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let api_token = body["token"].as_str().expect("the raw token").to_owned();
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &api_token,
            Some(serde_json::json!({ "address": "2001:db8::30" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["backup"], "withheld", "{body}");
        assert_eq!(address().await, "2001:db8::30");

        // Not an address a node can be monitored at.
        for bad in [
            "sw-01.example.com",
            "0.0.0.0",
            "::",
            "127.0.0.1",
            "::1",
            "169.254.1.1",
        ] {
            let (status, body) = send(
                &st,
                "PUT",
                &path,
                &operator,
                Some(serde_json::json!({ "address": bad })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
            assert_eq!(body["error"]["code"], "invalid_address", "{body}");
        }
        assert_eq!(address().await, "2001:db8::30");
    }

    /// A list row names the node's device profile, so the folder list can show it and mark the
    /// generic one (ADR-231), and says `null` for a node with none.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_list_row_carries_the_nodes_profile(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let repo = yagra_base::pgtest::repo(pool.clone());
        let profile = repo
            .create_profile("edge switch", "switch", None, None)
            .await
            .expect("profile");
        for (name, address) in [("with-profile", "10.0.0.1"), ("without", "10.0.0.2")] {
            let (status, body) = send(
                &st,
                "POST",
                "/api/v1/nodes",
                &tok,
                Some(serde_json::json!({ "name": name, "address": address })),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
        }
        sqlx::query("UPDATE nodes SET profile_id = $1 WHERE name = 'with-profile'")
            .bind(profile)
            .execute(&pool)
            .await
            .expect("bind the profile");
        sqlx::query("UPDATE nodes SET profile_id = NULL WHERE name = 'without'")
            .execute(&pool)
            .await
            .expect("clear the profile");

        let (status, list) = send(&st, "GET", "/api/v1/nodes", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{list}");
        let row = |name: &str| {
            list["nodes"]
                .as_array()
                .expect("nodes")
                .iter()
                .find(|n| n["name"] == name)
                .cloned()
                .unwrap_or_else(|| panic!("no {name} in {list}"))
        };
        assert_eq!(row("with-profile")["profile_id"], profile.to_string());
        assert!(row("without")["profile_id"].is_null(), "{list}");
    }

    /// The Geo map's bubble cuts its ids into batches of `NODE_NAMES_BATCH`, a copy of
    /// [`NODE_NAMES_BATCH_MAX`]. This endpoint drops the tail past its cap without an error, so a
    /// WebUI batch larger than the cap would leave alerting nodes unplaced and a pin reading "No
    /// active alerts" (ADR-191 Inc.15).
    #[test]
    fn the_geo_bubbles_batch_is_the_node_names_cap() {
        let path = format!(
            "{}/../../web/src/pages/geoPinAlerts.ts",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).expect("the Geo bubble's helper");
        let line = text
            .lines()
            .find(|l| l.starts_with("export const NODE_NAMES_BATCH ="))
            .unwrap_or_else(|| panic!("no NODE_NAMES_BATCH in {path}"));
        let value: usize = line
            .trim_start_matches("export const NODE_NAMES_BATCH =")
            .trim()
            .trim_end_matches(';')
            .replace('_', "")
            .parse()
            .unwrap_or_else(|e| panic!("NODE_NAMES_BATCH in {path} is not a number: {e}"));
        assert_eq!(
            value, NODE_NAMES_BATCH_MAX,
            "NODE_NAMES_BATCH in {path} is not NODE_NAMES_BATCH_MAX"
        );
    }

    /// `POST /node-names` answers each node's folder beside its name, `null` (present, not left
    /// out) for an ungrouped node, and a scoped caller gets nothing for a node outside its folders
    /// (ADR-191 Inc.15).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn node_names_carry_each_nodes_folder_inside_the_scope(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send, token};
        use yagra_base::pgtest;
        let mine = pgtest::group(&pool, "site-a").await;
        let theirs = pgtest::group(&pool, "site-b").await;
        let a = pgtest::node(&pool, "sw-01", 1, Some(mine)).await;
        let b = pgtest::node(&pool, "loose", 2, None).await;
        let c = pgtest::node(&pool, "sw-02", 3, Some(theirs)).await;
        let st = live_state(pool).await;
        let body = serde_json::json!({ "ids": [a, b, c] });

        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, rows) = send(
            &st,
            "POST",
            "/api/v1/node-names",
            &viewer,
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{rows}");
        let rows = rows.as_array().expect("an array");
        assert_eq!(rows.len(), 3, "{rows:?}");
        let row = |id: Uuid| rows.iter().find(|r| r["id"] == id.to_string()).unwrap();
        assert_eq!(row(a)["name"], "sw-01");
        assert_eq!(row(a)["group_id"], mine.to_string());
        assert!(
            row(b)
                .get("group_id")
                .is_some_and(serde_json::Value::is_null),
            "an ungrouped node must say null, not leave the field out"
        );
        assert_eq!(row(c)["group_id"], theirs.to_string());

        let scoped = scoped_token(&st, &[mine]);
        let (status, rows) = send(&st, "POST", "/api/v1/node-names", &scoped, Some(body)).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{rows}");
        let ids: Vec<&str> = rows
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["id"].as_str())
            .collect();
        assert_eq!(
            ids,
            vec![a.to_string().as_str()],
            "the scope did not narrow the answer"
        );
    }

    /// `POST /node-names` names each node's site (ADR-248): the nearest Site folder at or above its
    /// folder, and `null` — present, not left out — when there is none, never the node's own
    /// folder.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn node_names_carry_the_nearest_site_folder_or_null(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use yagra_base::groups::{GroupRepo, GroupType};
        use yagra_base::pgtest;
        let repo = GroupRepo::new(pool.clone());
        let site = pgtest::group(&pool, "site-a").await;
        let floor = repo
            .create("floor-1", GroupType::Generic, Some(site), None)
            .await
            .unwrap();
        let plain = repo
            .create("core", GroupType::DeviceType, None, None)
            .await
            .unwrap();
        let under = pgtest::node(&pool, "sw-01", 1, Some(floor)).await;
        let inside = pgtest::node(&pool, "sw-02", 2, Some(site)).await;
        let no_site = pgtest::node(&pool, "rt-01", 3, Some(plain)).await;
        let root = pgtest::node(&pool, "loose", 4, None).await;
        let st = live_state(pool).await;

        let viewer = token(&st, yagra_common::Role::Viewer);
        let body = serde_json::json!({ "ids": [under, inside, no_site, root] });
        let (status, rows) = send(&st, "POST", "/api/v1/node-names", &viewer, Some(body)).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{rows}");
        let rows = rows.as_array().expect("an array");
        let row = |id: Uuid| rows.iter().find(|r| r["id"] == id.to_string()).unwrap();
        assert_eq!(row(under)["site_id"], site.to_string(), "under a site");
        assert_eq!(
            row(inside)["site_id"],
            site.to_string(),
            "in the site itself"
        );
        for (id, what) in [(no_site, "no site above"), (root, "at the root")] {
            assert!(
                row(id)
                    .get("site_id")
                    .is_some_and(serde_json::Value::is_null),
                "{what}: must say null, not leave the field out or name the own folder"
            );
        }
    }

    /// Writing only the note is **accepted** (204) and touches nothing else on the node (ADR-239).
    ///
    /// 🚨 The vendor is the canary: `PUT /bindings` *replaces* it, so a handler that routed the
    /// note through that statement would pass the first assertion and fail the second.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_note_alone_is_accepted_and_leaves_the_rest_of_the_node_alone(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let id = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        sqlx::query("UPDATE nodes SET vendor = 'Cisco' WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .expect("vendor");
        let path = format!("/api/v1/nodes/{id}/notes");

        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "notes": "needs a ladder" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
        let (_, detail) = send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
        assert_eq!(detail["notes"], "needs a ladder", "{detail}");
        assert_eq!(
            detail["vendor"], "Cisco",
            "the note write touched another column: {detail}"
        );

        let (status, _) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "notes": "x".repeat(2001) })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);

        let (status, _) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "notes": " " })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT);
        let (_, detail) = send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
        assert_eq!(detail["notes"], serde_json::Value::Null, "{detail}");
    }

    /// Renaming a node and writing its note are **accepted**, and the detail shows both (ADR-135).
    ///
    /// ⚠️ The status is named rather than `is_success()`: this route documents **204**, and a check
    /// that cannot tell 204 from 200 would pass against the wrong one (ADR-115).
    ///
    /// 🚨 **The second save is the half that matters.** It sends only `pool`, which is what every
    /// client written before this change sends — and asserts the name and the note survived it. A
    /// version of this test with only the first save passes against an implementation that blanks
    /// both on every write, which is the data-loss bug the three-state reading exists to prevent.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rename_and_a_note_are_accepted_and_survive_an_unrelated_save(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let id = yagra_base::pgtest::node(&pool, "typo-sw-01", 1, None).await;
        let path = format!("/api/v1/nodes/{id}/bindings");

        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({
                "name": "core-sw-01",
                "notes": "in the ceiling void; needs a ladder",
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");

        let (status, detail) = send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{detail}");
        assert_eq!(detail["name"], "core-sw-01", "{detail}");
        assert_eq!(
            detail["notes"], "in the ceiling void; needs a ladder",
            "{detail}"
        );

        // What an N-1 client sends: a save that has never heard of either field.
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "pool": "edge" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");

        let (_, detail) = send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
        assert_eq!(detail["name"], "core-sw-01", "the rename was undone");
        assert_eq!(
            detail["notes"], "in the ceiling void; needs a ladder",
            "the note was destroyed by an unrelated save"
        );
        assert_eq!(detail["pool"], "edge", "{detail}");

        // An empty name is refused rather than obeyed — the column is NOT NULL.
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "name": "   " })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_name", "{body}");

        // An empty note is obeyed: that is how an operator deletes one.
        let (status, _) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "notes": "" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT);
        let (_, detail) = send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
        assert_eq!(detail["notes"], serde_json::Value::Null, "{detail}");
    }

    /// The node detail shows the OS version the poll path recorded (ADR-138), to a caller holding
    /// only View.
    ///
    /// 🚨 The `null` before the write proves only that the field exists; the value after it is what
    /// separates a detail that reads the column from one that does not.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_detail_shows_the_os_version_the_poll_path_recorded(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Viewer);
        let id = yagra_base::pgtest::node(&pool, "fw-1", 1, None).await;
        let path = format!("/api/v1/nodes/{id}");

        let (status, detail) = send(&st, "GET", &path, &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{detail}");
        assert_eq!(detail["os_version"], serde_json::Value::Null, "{detail}");

        yagra_base::pgtest::repo(pool.clone())
            .update_os_version_batch(&[(id, "v7.2.6,build1575,230926 (GA.F)".to_owned())])
            .await
            .expect("record a version");
        let (status, detail) = send(&st, "GET", &path, &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{detail}");
        assert_eq!(
            detail["os_version"], "v7.2.6,build1575,230926 (GA.F)",
            "{detail}"
        );
    }

    /// The node detail shows the serial number the poll path recorded (ADR-147), to a caller
    /// holding only View. The `null` before the write proves only that the field exists.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_detail_shows_the_serial_number_the_poll_path_recorded(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Viewer);
        let id = yagra_base::pgtest::node(&pool, "sw-stack", 1, None).await;
        let path = format!("/api/v1/nodes/{id}");

        let (status, detail) = send(&st, "GET", &path, &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{detail}");
        assert_eq!(detail["serial_number"], serde_json::Value::Null, "{detail}");

        yagra_base::pgtest::repo(pool.clone())
            .update_serial_number_batch(&[(id, "FCW1929B68S, FCW1931A06Z".to_owned())])
            .await
            .expect("record a serial");
        let (status, detail) = send(&st, "GET", &path, &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{detail}");
        assert_eq!(
            detail["serial_number"], "FCW1929B68S, FCW1931A06Z",
            "{detail}"
        );
    }

    /// ADR-147 decision 7: what was read wins, a Meraki binding fills in for a node with nothing
    /// read, and a blank Meraki serial is not shown as a value.
    #[test]
    fn a_stored_serial_wins_and_a_meraki_serial_fills_in() {
        let meraki = |serial: &str| yagra_common::MerakiDeviceConfig {
            org_uuid: Uuid::nil(),
            org_id: "123456".to_owned(),
            serial: serial.to_owned(),
            network_id: "N_1".to_owned(),
            product_type: "switch".to_owned(),
            model: Some("MS120-8".to_owned()),
        };
        assert_eq!(
            serial_number_of(
                Some("FCW1929B68S".to_owned()),
                Some(&meraki("Q2XX-AAAA-BBBB")),
                Some("SN-1")
            )
            .as_deref(),
            Some("FCW1929B68S")
        );
        assert_eq!(
            serial_number_of(None, Some(&meraki("Q2XX-AAAA-BBBB")), None).as_deref(),
            Some("Q2XX-AAAA-BBBB")
        );
        assert_eq!(
            serial_number_of(None, None, Some("SN-1")).as_deref(),
            Some("SN-1")
        );
        assert_eq!(serial_number_of(None, Some(&meraki("  ")), Some(" ")), None);
        assert_eq!(serial_number_of(None, None, None), None);
    }

    /// ADR-249: the inventory read gives each kind of node the serial its detail page gives —
    /// a reported stack, a Meraki binding's — and an imported access point the serial and MAC of
    /// its AP entry, which the detail page shows under `wireless.ap` instead — and since Inc.2 the
    /// AP its version and a Meraki node the MAC the Dashboard lists.
    ///
    /// 🚨 The stack and the Meraki node are compared against `GET /nodes/{id}` itself, not against
    /// a literal: what this pins is that the two reads cannot disagree about one node.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_inventory_gives_each_node_the_serial_its_detail_gives(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use yagra_base::pgtest;
        let st = live_state(pool.clone()).await;
        let admin = st.admin.clone().expect("live state");
        let stack = pgtest::node(&pool, "sw-stack", 1, None).await;
        let mx = pgtest::node(&pool, "mx-1", 2, None).await;
        let ap = pgtest::node(&pool, "ap-1", 3, None).await;
        let plain = pgtest::node(&pool, "rt-1", 4, None).await;
        let cloud = pgtest::node(&pool, "sw-cloud", 5, None).await;
        let token_id = pgtest::credential(&pool, "mist-token", "mist_api").await;
        let cloud_org = Uuid::from_u128(0xACE);
        sqlx::query(
            "INSERT INTO cloud_orgs (id, provider, org_id, name, api_host, credential_id) \
             VALUES ($1, 'mist', 'org-1', 'Example', 'api.mist.com', $2)",
        )
        .bind(cloud_org)
        .bind(token_id)
        .execute(&pool)
        .await
        .expect("cloud org");
        sqlx::query(
            "INSERT INTO cloud_inventory (org_id, device_id, name, kind, mac, serial, site_id) \
             VALUES ($1, 'dev-1', 'sw-cloud', 'switch', '02:00:00:00:00:01', 'SN-1', 's-1')",
        )
        .bind(cloud_org)
        .execute(&pool)
        .await
        .expect("cloud listing");
        sqlx::query("INSERT INTO cloud_sites (org_id, site_id, name) VALUES ($1, 's-1', 'site-a')")
            .bind(cloud_org)
            .execute(&pool)
            .await
            .expect("cloud site");
        sqlx::query(
            "INSERT INTO cloud_devices (node_id, org_id, device_id) VALUES ($1, $2, 'dev-1')",
        )
        .bind(cloud)
        .bind(cloud_org)
        .execute(&pool)
        .await
        .expect("cloud binding");
        let repo = pgtest::repo(pool.clone());
        repo.update_serial_number_batch(&[(stack, "FCW0000A001, FCW0000A002".to_owned())])
            .await
            .expect("record a serial");
        repo.update_os_version_batch(&[(stack, "15.2(7)E4".to_owned())])
            .await
            .expect("record a version");
        let credential = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let org = admin
            .meraki_orgs
            .create("123456", "Acme", "https://api.meraki.com", credential)
            .await
            .expect("create org");
        sqlx::query(
            "INSERT INTO meraki_devices (node_id, org_id, serial, network_id, product_type) \
             VALUES ($1, $2, 'Q2XX-AAAA-BBBB', 'N_1', 'appliance')",
        )
        .bind(mx)
        .bind(org)
        .execute(&pool)
        .await
        .expect("meraki binding");
        // The Dashboard's listing of the same device, with its MAC in capitals, so the test also
        // sees the read normalize it (ADR-249 decision 10).
        sqlx::query(
            "INSERT INTO meraki_inventory (org_id, serial, name, product_type, network_id, mac) \
             VALUES ($1, 'Q2XX-AAAA-BBBB', 'mx-1', 'appliance', 'N_1', '00:00:5E:00:53:02')",
        )
        .bind(org)
        .execute(&pool)
        .await
        .expect("meraki inventory row");
        sqlx::query(
            "INSERT INTO wireless_aps (ap_id, mac, node_id, serial, sw_version, run_state, state) \
             VALUES ($1, '00:00:5e:00:53:01', $2, 'AP0000000001', '8.10.185.0', 'normal', \
                     'associated')",
        )
        .bind(Uuid::new_v4())
        .bind(ap)
        .execute(&pool)
        .await
        .expect("ap entry");

        let tok = token(&st, yagra_common::Role::Viewer);
        let (status, page) = send(&st, "GET", "/api/v1/nodes/inventory", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{page}");
        let rows = page["nodes"].as_array().expect("nodes");
        assert_eq!(rows.len(), 5, "{page}");
        assert_eq!(page["next_cursor"], serde_json::Value::Null, "{page}");
        let row = |id: Uuid| {
            rows.iter()
                .find(|r| r["id"] == id.to_string())
                .unwrap_or_else(|| panic!("{id} missing from {page}"))
        };

        for id in [stack, mx, plain, cloud] {
            let (status, detail) =
                send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{detail}");
            assert_eq!(
                detail["cloud_site"]["site_name"].as_str(),
                (id == cloud).then_some("site-a"),
                "{detail}"
            );
            assert_eq!(
                row(id)["serial_number"],
                detail["serial_number"],
                "the inventory and the detail disagree about {id}"
            );
            assert_eq!(row(id)["kind"], detail["kind"]);
        }
        // The rule the Issue #67 reporter checks their pull against (ADR-249 decision 9): for
        // every node, the inventory's `os_version` is the detail's, or — where that is null — the
        // detail's `wireless.ap.sw_version`.
        for id in [stack, mx, ap, plain] {
            let (_, detail) = send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
            let want = if detail["os_version"].is_null() {
                detail["wireless"]["ap"]["sw_version"].clone()
            } else {
                detail["os_version"].clone()
            };
            assert_eq!(row(id)["os_version"], want, "os_version of {id}: {detail}");
        }
        assert_eq!(row(ap)["os_version"], "8.10.185.0");
        assert_eq!(row(mx)["mac"], "00:00:5e:00:53:02", "lower-cased");
        assert_eq!(row(plain)["mac"], serde_json::Value::Null);
        assert_eq!(row(stack)["serial_number"], "FCW0000A001, FCW0000A002");
        assert_eq!(row(stack)["os_version"], "15.2(7)E4");
        assert_eq!(row(mx)["serial_number"], "Q2XX-AAAA-BBBB");
        assert_eq!(row(mx)["kind"], "meraki");
        assert_eq!(row(cloud)["serial_number"], "SN-1");
        assert_eq!(row(cloud)["mac"], "02:00:00:00:00:01");
        assert_eq!(row(plain)["serial_number"], serde_json::Value::Null);
        assert_eq!(row(ap)["serial_number"], "AP0000000001");
        assert_eq!(row(ap)["mac"], "00:00:5e:00:53:01");
        assert_eq!(row(ap)["kind"], "wireless_ap");
        assert_eq!(row(stack)["mac"], serde_json::Value::Null);
    }

    /// ADR-284: each signal classifies the node it is about, in the inventory and the detail alike,
    /// and a node no signal names is `null` — with its source `null` too.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_inventory_and_the_detail_say_what_each_device_is(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use yagra_base::pgtest;
        use yagra_common::{Neighbor, NeighborCapability, NeighborProto, NeighborSet};
        let st = live_state(pool.clone()).await;
        let admin = st.admin.clone().expect("live state");
        let sw = pgtest::node(&pool, "sw-01", 1, None).await;
        let mx = pgtest::node(&pool, "mx-01", 2, None).await;
        let ap = pgtest::node(&pool, "ap-01", 3, None).await;
        let heard = pgtest::node(&pool, "rt-01", 4, None).await;
        let bare = pgtest::node(&pool, "unknown-01", 5, None).await;
        let generic = pgtest::node(&pool, "host-01", 6, None).await;

        let repo = pgtest::repo(pool.clone());
        let l3 = repo
            .create_profile("Test L3 switch", "l3-switch", None, None)
            .await
            .expect("profile");
        let gen = pgtest::profile(&pool, "Test generic").await;
        for (node, profile) in [(sw, l3), (generic, gen)] {
            sqlx::query("UPDATE nodes SET profile_id = $1 WHERE id = $2")
                .bind(profile)
                .bind(node)
                .execute(&pool)
                .await
                .expect("bind profile");
        }
        let credential = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let org = admin
            .meraki_orgs
            .create("123456", "Acme", "https://api.meraki.com", credential)
            .await
            .expect("create org");
        sqlx::query(
            "INSERT INTO meraki_devices (node_id, org_id, serial, network_id, product_type) \
             VALUES ($1, $2, 'Q2XX-AAAA-BBBB', 'N_1', 'appliance')",
        )
        .bind(mx)
        .bind(org)
        .execute(&pool)
        .await
        .expect("meraki binding");
        sqlx::query(
            "INSERT INTO wireless_aps (ap_id, mac, node_id, serial, sw_version, run_state, state) \
             VALUES ($1, '00:00:5e:00:53:01', $2, 'AP0000000001', '8.10.185.0', 'normal', \
                     'associated')",
        )
        .bind(Uuid::new_v4())
        .bind(ap)
        .execute(&pool)
        .await
        .expect("ap entry");
        // sw-01 hears rt-01 (10.0.0.4) advertise itself as a router, and host-01 (10.0.0.6) as a
        // bridge — which host-01's generic profile does not outrank, because it says nothing.
        let row = |port: &str, chassis: &str, addr: &str, caps: Vec<NeighborCapability>| {
            let mut n = Neighbor::new(NeighborProto::Lldp, port, chassis, "Gi0/1");
            n.remote_mgmt_addr = Some(addr.to_owned());
            n.capabilities = caps;
            n
        };
        admin
            .neighbors
            .record_observation(
                sw,
                &NeighborSet::new(
                    vec![
                        row(
                            "Gi1/0/1",
                            "rt-01",
                            "10.0.0.4",
                            vec![NeighborCapability::Router],
                        ),
                        row(
                            "Gi1/0/2",
                            "host-01",
                            "10.0.0.6",
                            vec![NeighborCapability::Bridge],
                        ),
                    ],
                    yagra_common::SNMP_NEIGHBOR_FORMAT,
                ),
            )
            .await
            .expect("neighbours");

        let tok = token(&st, yagra_common::Role::Viewer);
        let (status, page) = send(&st, "GET", "/api/v1/nodes/inventory", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{page}");
        let rows = page["nodes"].as_array().expect("nodes");
        let want = [
            (sw, Some(("switch", "profile"))),
            (mx, Some(("firewall", "meraki"))),
            (ap, Some(("wireless_ap", "wireless_controller"))),
            (heard, Some(("router", "neighbor"))),
            (generic, Some(("switch", "neighbor"))),
            (bare, None),
        ];
        for (id, expected) in want {
            let r = rows
                .iter()
                .find(|r| r["id"] == id.to_string())
                .unwrap_or_else(|| panic!("{id} missing from {page}"));
            let (class, source) = match expected {
                Some((c, s)) => (serde_json::json!(c), serde_json::json!(s)),
                None => (serde_json::Value::Null, serde_json::Value::Null),
            };
            assert_eq!(r["device_class"], class, "{r}");
            assert_eq!(r["device_class_source"], source, "{r}");
            let (status, detail) =
                send(&st, "GET", &format!("/api/v1/nodes/{id}"), &tok, None).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{detail}");
            assert_eq!(detail["device_class"], class, "detail of {id}");
            assert_eq!(detail["device_class_source"], source, "detail of {id}");
        }
    }

    /// ADR-249: the inventory pages by node id, every node arrives exactly once, and the last
    /// page says so with a `null` cursor — including when it is exactly full.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_inventory_pages_to_the_end_and_says_so(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use yagra_base::pgtest;
        let mut all = Vec::new();
        for (i, name) in ["n-1", "n-2", "n-3", "n-4"].into_iter().enumerate() {
            all.push(pgtest::node(&pool, name, u8::try_from(i + 1).unwrap(), None).await);
        }
        all.sort_unstable();
        let st = live_state(pool).await;
        let tok = token(&st, yagra_common::Role::Viewer);

        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            let path = match &cursor {
                Some(c) => format!("/api/v1/nodes/inventory?limit=2&cursor={c}"),
                None => "/api/v1/nodes/inventory?limit=2".to_owned(),
            };
            let (status, page) = send(&st, "GET", &path, &tok, None).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{page}");
            pages += 1;
            for r in page["nodes"].as_array().expect("nodes") {
                seen.push(Uuid::parse_str(r["id"].as_str().unwrap()).unwrap());
            }
            match page["next_cursor"].as_str() {
                Some(c) => cursor = Some(c.to_owned()),
                None => break,
            }
            assert!(pages < 10, "the cursor never ran out");
        }
        assert_eq!(seen, all, "every node once, in id order");
        assert_eq!(
            pages, 2,
            "4 nodes in pages of 2 is two pages, with no empty third"
        );
    }

    /// ADR-249: a folder-scoped token reads only the nodes under its folders, its subfolders
    /// included — the rule `GET /api/v1/nodes` applies.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_inventory_is_narrowed_to_the_callers_folders(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send};
        use yagra_base::pgtest;
        let mine = pgtest::group(&pool, "site-a").await;
        let floor = pgtest::group(&pool, "site-a-floor-1").await;
        sqlx::query("UPDATE node_groups SET parent_id = $1 WHERE id = $2")
            .bind(mine)
            .bind(floor)
            .execute(&pool)
            .await
            .expect("nest the floor under the site");
        let theirs = pgtest::group(&pool, "site-b").await;
        let a = pgtest::node(&pool, "sw-01", 1, Some(mine)).await;
        let b = pgtest::node(&pool, "sw-02", 2, Some(floor)).await;
        pgtest::node(&pool, "sw-03", 3, Some(theirs)).await;
        pgtest::node(&pool, "loose", 4, None).await;
        let st = live_state(pool).await;

        let scoped = scoped_token(&st, &[mine]);
        let (status, page) = send(&st, "GET", "/api/v1/nodes/inventory", &scoped, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{page}");
        let mut ids: Vec<String> = page["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort_unstable();
        let mut want = vec![a.to_string(), b.to_string()];
        want.sort_unstable();
        assert_eq!(ids, want, "{page}");
    }

    /// The inventory read is a View read: no token, no answer.
    #[tokio::test]
    async fn the_inventory_refuses_an_anonymous_caller() {
        let st = crate::api::tests_support::private_state();
        let (status, _) =
            crate::api::tests_support::send(&st, "GET", "/api/v1/nodes/inventory", "", None).await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    }

    /// ADR-249: an access point's entry fills in only when nothing earlier did, and a blank one
    /// is no value.
    #[test]
    fn an_access_points_serial_fills_in_last() {
        assert_eq!(
            or_nonblank(or_nonblank(None, None), Some("AP0000000001")).as_deref(),
            Some("AP0000000001")
        );
        assert_eq!(
            or_nonblank(
                or_nonblank(Some("FCW0000A001".to_owned()), None),
                Some("AP1")
            )
            .as_deref(),
            Some("FCW0000A001")
        );
        assert_eq!(or_nonblank(None, Some(" ")), None);
    }

    /// ADR-249 decision 10: an access point's MAC, else a Meraki device's, lower-cased, and a
    /// blank one is no value.
    #[test]
    fn the_inventory_mac_is_the_aps_then_merakis_lower_cased() {
        assert_eq!(
            inventory_mac([Some("00:00:5e:00:53:01"), None, None]).as_deref(),
            Some("00:00:5e:00:53:01")
        );
        assert_eq!(
            inventory_mac([None, Some(" 00:00:5E:00:53:02 "), None]).as_deref(),
            Some("00:00:5e:00:53:02")
        );
        assert_eq!(
            inventory_mac([Some(""), None, Some("00:00:5E:00:53:02")]).as_deref(),
            Some("00:00:5e:00:53:02")
        );
        assert_eq!(inventory_mac([None, Some("  "), None]), None);
        assert_eq!(inventory_mac([None, None, None]), None);
    }

    /// A bulk tag edit is **accepted**, it **merges**, and the node detail shows the result.
    ///
    /// ⚠️ The status is named, not `is_success()`: this route documents 200 with a body.
    ///
    /// 🚨 The first node is seeded with a label the bulk call never mentions, and that label is
    /// asserted afterwards. Without it, an implementation that replaced the whole list would pass —
    /// and would silently strip every other label off every node an operator ever bulk-tags.
    ///
    /// 🚨 **The bodies below are untyped `json!` literals, and that is exactly what made this test
    /// survive ADR-135 Inc.2's type change unnoticed.** Every typed caller of the label fields
    /// turned into a compile error when they became `Vec<String>`; these did not, so the test
    /// compiled, ran only under `--include-ignored`, and answered 422 against a machine with no
    /// PostgreSQL to run it on. A `json!` body is a hand-written copy of the request schema with
    /// nothing pinning it to the real one — when you change a DTO, grep the `json!` literals.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_tag_is_accepted_and_merges_into_what_is_already_there(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let b = yagra_base::pgtest::node(&pool, "b", 2, None).await;

        // Give `a` a label through the single-node path, which replaces.
        let (status, body) = send(
            &st,
            "PUT",
            &format!("/api/v1/nodes/{a}/bindings"),
            &tok,
            Some(serde_json::json!({ "tags": ["core"] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/tags",
            &tok,
            Some(serde_json::json!({
                "node_ids": [a, b],
                "add": ["JAPAN"],
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 2, "{body}");
        assert_eq!(body["applied"], 2, "{body}");

        let (_, detail) = send(&st, "GET", &format!("/api/v1/nodes/{a}"), &tok, None).await;
        // ⚠️ Compared as a **set**, because this list is ordered by PostgreSQL's `ORDER BY` inside
        // `merge_node_tags` and therefore by the test database's collation — `C` puts `JAPAN`
        // before `core`, `en_US.utf8` does the opposite. What this test is about is that the
        // merge kept both and stored neither twice; pinning a collation here would make it fail on
        // a database that is not wrong.
        let mut got: Vec<&str> = detail["tags"]
            .as_array()
            .unwrap_or_else(|| panic!("tags is a list: {detail}"))
            .iter()
            .map(|v| v.as_str().expect("a string"))
            .collect();
        got.sort_unstable();
        assert_eq!(
            got,
            vec!["JAPAN", "core"],
            "the bulk add replaced the list instead of merging into it, or stored a duplicate: \
             {detail}"
        );

        // A label the validator refuses is refused rather than stored. An empty one, since the
        // character rule the old key carried went away with the key — `has space` is legal now.
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/tags",
            &tok,
            Some(serde_json::json!({ "node_ids": [a], "add": ["  "] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_tag", "{body}");
    }

    /// A bulk move is **accepted** and the rows actually move (ADR-115's shape, ADR-124's route).
    ///
    /// ⚠️ The status is named, not `is_success()`: this endpoint documents 200 with a body, and
    /// nine of the write routes measured in ADR-115 are 204s — a check that cannot tell them apart
    /// would pass on the wrong one.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_move_is_accepted_and_the_nodes_land_in_the_folder(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let dest = yagra_base::pgtest::group(&pool, "Tokyo").await;
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let b = yagra_base::pgtest::node(&pool, "b", 2, None).await;

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move",
            &tok,
            Some(serde_json::json!({ "node_ids": [a, b], "group_id": dest })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 2, "{body}");
        assert_eq!(body["moved"], 2, "{body}");

        let repo = yagra_base::pgtest::repo(pool);
        for id in [a, b] {
            let node = repo.get_node(id).await.expect("read").expect("the node");
            assert_eq!(node.group.map(|g| g.0), Some(dest), "{id} did not move");
        }
    }

    /// ADR-172 decision 2: an IP-range move is one request and one transaction — every destination or
    /// none. It used to be one request per destination from the browser.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_move_by_prefix_writes_every_destination_or_none(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let tokyo = yagra_base::pgtest::group(&pool, "Tokyo").await;
        let osaka = yagra_base::pgtest::group(&pool, "Osaka").await;
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let b = yagra_base::pgtest::node(&pool, "b", 2, None).await;
        let c = yagra_base::pgtest::node(&pool, "c", 3, None).await;
        let repo = yagra_base::pgtest::repo(pool.clone());
        let group_of = |id| {
            let repo = &repo;
            async move {
                repo.get_node(id)
                    .await
                    .expect("read")
                    .expect("the node")
                    .group
                    .map(|g| g.0)
            }
        };

        // One destination the caller cannot use: nothing moves, not even the valid one before it.
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move-by-prefix",
            &tok,
            Some(serde_json::json!({ "moves": [
                { "group_id": tokyo, "node_ids": [a] },
                { "group_id": uuid::Uuid::new_v4(), "node_ids": [b] },
            ] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(group_of(a).await, None, "a refused request moves nothing");

        // A node named for two folders has not said where it goes.
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move-by-prefix",
            &tok,
            Some(serde_json::json!({ "moves": [
                { "group_id": tokyo, "node_ids": [a] },
                { "group_id": osaka, "node_ids": [a] },
            ] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "duplicate_node", "{body}");

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move-by-prefix",
            &tok,
            Some(serde_json::json!({ "moves": [
                { "group_id": tokyo, "node_ids": [a, b] },
                { "group_id": osaka, "node_ids": [c] },
            ] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["results"][0]["group_id"], tokyo.to_string(), "{body}");
        assert_eq!(body["results"][0]["requested"], 2, "{body}");
        assert_eq!(body["results"][0]["moved"], 2, "{body}");
        assert_eq!(body["results"][1]["moved"], 1, "{body}");
        assert_eq!(group_of(a).await, Some(tokyo));
        assert_eq!(group_of(b).await, Some(tokyo));
        assert_eq!(group_of(c).await, Some(osaka));
    }

    /// 🚨 **A batch dropped between two rows lands there, not at the end** (ADR-124 Inc.8).
    ///
    /// The gesture this endpoint could not express until it grew `before`/`after`: the drag had to
    /// append a multi-node batch, so the same drop answered differently at one node and at three.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_move_places_the_batch_where_it_was_dropped(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let dest = yagra_base::pgtest::group(&pool, "Tokyo").await;
        let repo = yagra_base::pgtest::repo(pool.clone());
        let top = yagra_base::pgtest::node(&pool, "top", 1, Some(dest)).await;
        let anchor = yagra_base::pgtest::node(&pool, "anchor", 2, Some(dest)).await;
        repo.place_node(top, Some(dest), 1.0).await.expect("top");
        repo.place_node(anchor, Some(dest), 2.0)
            .await
            .expect("anchor");
        let c = yagra_base::pgtest::node(&pool, "c", 3, None).await;
        let a = yagra_base::pgtest::node(&pool, "a", 4, None).await;

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move",
            &tok,
            // The ids are deliberately not in name order: what arrives is the operator's tree
            // order, and it must survive to the folder.
            Some(serde_json::json!({ "node_ids": [c, a], "group_id": dest, "before": anchor })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["moved"], 2, "{body}");

        let order = repo
            .node_sort_orders(&[top, anchor, c, a])
            .await
            .expect("orders");
        let of = |id: uuid::Uuid| *order.get(&id).expect("an order");
        assert!(
            of(top) < of(c) && of(c) < of(a) && of(a) < of(anchor),
            "the batch was appended instead of placed: {order:?}"
        );
    }

    /// Both ordering hints at once is a refusal, not a guess about which one was meant.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_move_naming_both_sides_of_a_sibling_is_refused(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let dest = yagra_base::pgtest::group(&pool, "Tokyo").await;
        let anchor = yagra_base::pgtest::node(&pool, "anchor", 1, Some(dest)).await;
        let a = yagra_base::pgtest::node(&pool, "a", 2, None).await;

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move",
            &tok,
            Some(serde_json::json!({
                "node_ids": [a], "group_id": dest, "before": anchor, "after": anchor
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_placement", "{body}");
    }

    /// An unknown destination is a 400 that names it, not the foreign key's 500 that names nothing.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn moving_into_a_folder_that_does_not_exist_is_refused_by_name(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let ghost = uuid::Uuid::new_v4();

        // Both paths share one helper, so both are checked here — the single-node route was the
        // one that used to 500 (ADR-124 decision 1).
        for (method, path) in [
            ("POST", "/api/v1/nodes/move".to_string()),
            ("PUT", format!("/api/v1/nodes/{a}/group")),
        ] {
            let body = if method == "POST" {
                serde_json::json!({ "node_ids": [a], "group_id": ghost })
            } else {
                serde_json::json!({ "group_id": ghost })
            };
            let (status, out) = send(&st, method, &path, &tok, Some(body)).await;
            assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{path}: {out}");
            assert_eq!(out["error"]["code"], "invalid_group", "{path}: {out}");
        }
    }

    /// Over the ceiling is refused outright — a truncated *write* would report a move it did not
    /// make for everything past the cut.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_batch_over_the_ceiling_is_refused_rather_than_truncated(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let ids: Vec<uuid::Uuid> = (0..=NODE_MOVE_BATCH_MAX)
            .map(|_| uuid::Uuid::new_v4())
            .collect();

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move",
            &tok,
            Some(serde_json::json!({ "node_ids": ids, "group_id": null })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "too_many_nodes", "{body}");
    }

    /// A bulk delete is **accepted** and the rows are gone (ADR-115's shape, ADR-124 Inc.6).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_delete_is_accepted_and_the_nodes_are_gone(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let b = yagra_base::pgtest::node(&pool, "b", 2, None).await;
        let kept = yagra_base::pgtest::node(&pool, "kept", 3, None).await;

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/delete",
            &tok,
            // `a` twice: the count is of distinct nodes, not of ids sent.
            Some(serde_json::json!({ "node_ids": [a, b, a] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 2, "{body}");
        assert_eq!(body["deleted"], 2, "{body}");

        let repo = yagra_base::pgtest::repo(pool);
        for id in [a, b] {
            assert!(
                repo.get_node(id).await.expect("read").is_none(),
                "{id} survived"
            );
        }
        assert!(
            repo.get_node(kept).await.expect("read").is_some(),
            "an unnamed node was deleted"
        );
    }

    /// ADR-208 Inc.2, **accepted**: the preview sorts the selection into renames, nodes with no
    /// device name and nodes already named so; the apply renames what was shown and leaves a node
    /// renamed since; a scoped caller previews and renames only inside its folders; a Viewer is
    /// refused both.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rename_to_the_device_name_is_previewed_and_accepted(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let mine = yagra_base::pgtest::group(&pool, "mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "theirs").await;
        let a = yagra_base::pgtest::node(&pool, "Core switch", 1, Some(mine)).await;
        let b = yagra_base::pgtest::node(&pool, "sw-02", 2, Some(mine)).await;
        let c = yagra_base::pgtest::node(&pool, "Spare", 3, Some(mine)).await;
        let d = yagra_base::pgtest::node(&pool, "Edge", 4, Some(theirs)).await;
        for (id, name) in [(a, "sw-01"), (b, "sw-02"), (d, "sw-04")] {
            sqlx::query("UPDATE nodes SET sys_name = $2 WHERE id = $1")
                .bind(id)
                .bind(name)
                .execute(&pool)
                .await
                .expect("seed");
        }

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/name-from-device/preview",
            &tok,
            Some(serde_json::json!({ "node_ids": [a, b, c, d, a] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 4, "{body}");
        assert_eq!(body["no_device_name"], 1, "{body}");
        assert_eq!(body["already_same"], 1, "{body}");
        let names: Vec<&str> = body["changes"]
            .as_array()
            .expect("changes")
            .iter()
            .map(|r| r["sys_name"].as_str().expect("sys_name"))
            .collect();
        assert_eq!(names, vec!["sw-01", "sw-04"], "{body}");

        let scoped = scoped_token(&st, &[mine]);
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/name-from-device/preview",
            &scoped,
            Some(serde_json::json!({ "node_ids": [a, d] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(
            body["changes"].as_array().expect("changes").len(),
            1,
            "{body}"
        );

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/name-from-device",
            &scoped,
            Some(serde_json::json!({ "changes": [
                { "node_id": a, "from": "Core switch", "to": "sw-01" },
                { "node_id": d, "from": "Edge", "to": "sw-04" },
            ]})),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 2, "{body}");
        assert_eq!(
            body["applied"], 1,
            "the node outside the caller's folders stays: {body}"
        );
        let repo = yagra_base::pgtest::repo(pool.clone());
        assert_eq!(
            repo.get_node(a).await.expect("read").expect("a").name,
            "sw-01"
        );
        assert_eq!(
            repo.get_node(d).await.expect("read").expect("d").name,
            "Edge"
        );

        let viewer = token(&st, yagra_common::Role::Viewer);
        for path in [
            "/api/v1/nodes/name-from-device/preview",
            "/api/v1/nodes/name-from-device",
        ] {
            let (status, _) = send(
                &st,
                "POST",
                path,
                &viewer,
                Some(serde_json::json!({ "node_ids": [], "changes": [] })),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "{path}");
        }
    }

    /// A bulk pool change is accepted, and clearing it puts the nodes back to inherited.
    ///
    /// ⚠️ The status is named, not `is_success()`: this route documents 200 with a body.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_pool_change_is_accepted_and_can_be_cleared(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let b = yagra_base::pgtest::node(&pool, "b", 2, None).await;
        let repo = yagra_base::pgtest::repo(pool.clone());

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/pool",
            &tok,
            Some(serde_json::json!({ "node_ids": [a, b], "pool": "osaka" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 2, "{body}");
        assert_eq!(body["applied"], 2, "{body}");
        for id in [a, b] {
            let node = repo.get_node(id).await.expect("read").expect("the node");
            assert_eq!(node.pool.as_deref(), Some("osaka"), "{id} kept its pool");
        }

        // 🚨 Absent and empty both mean "back to inherited", the same as the single-node form. A
        // batch that could only ever *set* a pool would leave no way to undo a mistaken one.
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/pool",
            &tok,
            Some(serde_json::json!({ "node_ids": [a, b] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        for id in [a, b] {
            let node = repo.get_node(id).await.expect("read").expect("the node");
            assert_eq!(node.pool, None, "{id} was not cleared back to inherited");
        }

        // A name that would sanitize to a different NATS token is refused, not rewritten.
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/pool",
            &tok,
            Some(serde_json::json!({ "node_ids": [a], "pool": "two words" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_pool", "{body}");
    }

    /// A bulk poll is accepted, counts only the nodes it could reach, and refuses a Viewer.
    ///
    /// ⚠️ **The bus in this fixture is in-memory**, so what is asserted is that the jobs were
    /// *built and published* — no poller receives them (`tests_support`'s own doc says so). A
    /// node that reaches no poller is exactly what `dispatched` claims and no more.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_poll_dispatches_each_node_the_caller_can_see(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send, token};
        let st = live_state(pool.clone()).await;
        let mine = yagra_base::pgtest::group(&pool, "mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "theirs").await;
        let a = yagra_base::pgtest::node(&pool, "a", 1, Some(mine)).await;
        let hidden = yagra_base::pgtest::node(&pool, "hidden", 2, Some(theirs)).await;
        let gone = uuid::Uuid::new_v4();

        let tok = scoped_token(&st, &[mine]);
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/poll",
            &tok,
            Some(serde_json::json!({ "node_ids": [a, hidden, gone] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["requested"], 3, "{body}");
        assert_eq!(
            body["dispatched"], 1,
            "the scope did not hold, or a stale id was counted: {body}"
        );

        // A repeated id is one node, so the counts cannot be inflated by the caller.
        let (_, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/poll",
            &tok,
            Some(serde_json::json!({ "node_ids": [a, a, a] })),
        )
        .await;
        assert_eq!(body["requested"], 1, "{body}");
        assert_eq!(body["dispatched"], 1, "{body}");

        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, out) = send(
            &st,
            "POST",
            "/api/v1/nodes/poll",
            &viewer,
            Some(serde_json::json!({ "node_ids": [a] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "{out}");
    }

    /// 🚨 **A scoped caller's bulk pool change does not reach another site's nodes.**
    ///
    /// The pool decides which poller reaches a device, so an unscoped write here would strand
    /// another site's inventory on a poller that cannot see it — which is why this route is
    /// `GroupFiltered`, and why the single-node one takes `VisibleNode` (ADR-158 A8).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_pool_change_does_not_reach_outside_the_callers_scope(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send};
        let st = live_state(pool.clone()).await;
        let mine = yagra_base::pgtest::group(&pool, "mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "theirs").await;
        let own = yagra_base::pgtest::node(&pool, "own", 1, Some(mine)).await;
        let other = yagra_base::pgtest::node(&pool, "other", 2, Some(theirs)).await;
        let tok = scoped_token(&st, &[mine]);

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/pool",
            &tok,
            Some(serde_json::json!({ "node_ids": [own, other], "pool": "osaka" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 2, "{body}");
        assert_eq!(body["applied"], 1, "{body}");

        let repo = yagra_base::pgtest::repo(pool);
        assert_eq!(
            repo.get_node(other)
                .await
                .expect("read")
                .expect("the node")
                .pool,
            None,
            "a scoped caller re-homed a node in a folder it cannot see"
        );
    }

    /// 🚨 **A scoped caller's bulk delete does not reach another site's nodes**, and the count says
    /// so rather than claiming the batch.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_delete_does_not_reach_outside_the_callers_scope(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send};
        let st = live_state(pool.clone()).await;
        let mine = yagra_base::pgtest::group(&pool, "mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "theirs").await;
        let own = yagra_base::pgtest::node(&pool, "own", 1, Some(mine)).await;
        let other = yagra_base::pgtest::node(&pool, "other", 2, Some(theirs)).await;
        let tok = scoped_token(&st, &[mine]);

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/delete",
            &tok,
            Some(serde_json::json!({ "node_ids": [own, other] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["requested"], 2, "{body}");
        assert_eq!(body["deleted"], 1, "{body}");

        let repo = yagra_base::pgtest::repo(pool);
        assert!(repo.get_node(own).await.expect("read").is_none());
        assert!(
            repo.get_node(other).await.expect("read").is_some(),
            "a scoped caller deleted a node in a folder it cannot see"
        );
    }

    /// 🚨 **A group-scoped caller cannot write a node outside its folders by naming its id**
    /// (ADR-158 A8).
    ///
    /// Eleven single-node writes took `ManageConfig` and no scope, so a caller limited to one site
    /// could delete, rename, re-home, re-parent, move, or attach a check or a collection item to any
    /// node in the deployment, and tell from `204` against `404` whether an id existed at all. The
    /// bulk forms beside them were scoped; these were not.
    ///
    /// Both halves on one fixture: every route answers `404 node_not_found` for the other site's
    /// node and writes nothing, and every route is **accepted** for the caller's own node — so a
    /// handler that refused everything would fail the second half.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_scoped_caller_cannot_write_a_node_outside_its_folders(pool: sqlx::PgPool) {
        use crate::alerts::{AlertConfig, NodeMeta};
        use crate::api::tests_support::{live_state, scoped_token, send};
        use axum::http::StatusCode;
        use serde_json::json;

        let st = live_state(pool.clone()).await;
        let mine = yagra_base::pgtest::group(&pool, "mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "theirs").await;
        let own = yagra_base::pgtest::node(&pool, "own", 1, Some(mine)).await;
        let own_url = yagra_base::pgtest::node(&pool, "own-url", 2, Some(mine)).await;
        let own_dns = yagra_base::pgtest::node(&pool, "own-dns", 3, Some(mine)).await;
        let other = yagra_base::pgtest::node(&pool, "other", 4, Some(theirs)).await;
        // `VisibleNode` reads a node's folder from the alert engine's snapshot, which a live
        // deployment refreshes from these rows and this fixture does not.
        let meta = [
            (own, mine),
            (own_url, mine),
            (own_dns, mine),
            (other, theirs),
        ]
        .into_iter()
        .map(|(node, group)| {
            (
                NodeId::from(node),
                NodeMeta {
                    folder_group: Some(group),
                    folder_chain: vec![group],
                    ..NodeMeta::default()
                },
            )
        })
        .collect();
        st.alerts.set_config(AlertConfig::new(Vec::new(), meta));
        let tok = scoped_token(&st, &[mine]);

        let url = json!({ "url": "http://10.0.0.5/health" });
        let dns = json!({ "name": "example.test" });
        let item = json!({
            "metric_name": "scoped_probe",
            "oid": "1.3.6.1.4.1.9.9.1",
            "collection": "scalar",
            "metric_kind": "gauge",
        });
        // (method, path suffix, body, the status the caller's own node gets). Deletes last, so each
        // runs against something its write created.
        let writes = |url_node: Uuid, dns_node: Uuid, node: Uuid| {
            vec![
                (
                    "PUT",
                    format!("{node}/bindings"),
                    Some(json!({ "name": "renamed" })),
                    StatusCode::NO_CONTENT,
                ),
                (
                    "PUT",
                    format!("{node}/group"),
                    Some(json!({ "group_id": mine })),
                    StatusCode::NO_CONTENT,
                ),
                (
                    "PUT",
                    format!("{node}/placement"),
                    Some(json!({ "group_id": mine })),
                    StatusCode::NO_CONTENT,
                ),
                (
                    "PUT",
                    format!("{node}/pool"),
                    Some(json!({ "pool": "osaka" })),
                    StatusCode::NO_CONTENT,
                ),
                (
                    "POST",
                    format!("{node}/collection"),
                    Some(item.clone()),
                    StatusCode::CREATED,
                ),
                (
                    "PUT",
                    format!("{url_node}/url-check"),
                    Some(url.clone()),
                    StatusCode::NO_CONTENT,
                ),
                (
                    "PUT",
                    format!("{dns_node}/dns-check"),
                    Some(dns.clone()),
                    StatusCode::NO_CONTENT,
                ),
                (
                    "DELETE",
                    format!("{url_node}/url-check"),
                    None,
                    StatusCode::NO_CONTENT,
                ),
                (
                    "DELETE",
                    format!("{dns_node}/dns-check"),
                    None,
                    StatusCode::NO_CONTENT,
                ),
                ("DELETE", format!("{node}"), None, StatusCode::NO_CONTENT),
            ]
        };

        let refused = writes(other, other, other);
        assert_eq!(refused.len(), 10, "every single-node write is exercised");
        for (method, path, body, _) in refused {
            let (status, out) =
                send(&st, method, &format!("/api/v1/nodes/{path}"), &tok, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {out}");
            assert_eq!(
                out["error"]["code"], "node_not_found",
                "{method} {path}: {out}"
            );
        }
        let repo = yagra_base::pgtest::repo(pool.clone());
        let untouched = repo
            .get_node(other)
            .await
            .expect("read")
            .expect("a scoped caller deleted a node in a folder it cannot see");
        assert_eq!(untouched.name, "other", "renamed from outside its scope");
        assert_eq!(untouched.pool, None, "re-homed from outside its scope");
        assert_eq!(yagra_base::pgtest::rows(&pool, "collection_items").await, 0);
        assert_eq!(yagra_base::pgtest::rows(&pool, "url_checks").await, 0);
        assert_eq!(yagra_base::pgtest::rows(&pool, "dns_checks").await, 0);

        for (method, path, body, expected) in writes(own_url, own_dns, own) {
            let (status, out) =
                send(&st, method, &format!("/api/v1/nodes/{path}"), &tok, body).await;
            assert_eq!(status, expected, "{method} {path}: {out}");
        }
        assert!(
            repo.get_node(own).await.expect("read").is_none(),
            "the caller's own node was not deleted"
        );

        // A move INTO a folder the caller cannot see is refused too, even for its own node.
        let (status, out) = send(
            &st,
            "PUT",
            &format!("/api/v1/nodes/{own_url}/group"),
            &tok,
            Some(json!({ "group_id": theirs })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{out}");
        assert_eq!(out["error"]["code"], "group_not_found", "{out}");
    }

    /// Over the ceiling is refused outright, as the bulk move is.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_bulk_delete_over_the_ceiling_is_refused(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let ids: Vec<uuid::Uuid> = (0..=NODE_MOVE_BATCH_MAX)
            .map(|_| uuid::Uuid::new_v4())
            .collect();
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/delete",
            &tok,
            Some(serde_json::json!({ "node_ids": ids })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "too_many_nodes", "{body}");
    }

    /// The exact-address filter finds the device at that address and not its near neighbour
    /// (ADR-139 Inc.2) — through the whole router, with the kind filter the add-node dialog sends.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_list_finds_the_device_at_an_exact_address(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Viewer);
        let one = yagra_base::pgtest::node(&pool, "one", 1, None).await;
        yagra_base::pgtest::node(&pool, "ten", 10, None).await;

        let (status, body) = send(
            &st,
            "GET",
            "/api/v1/nodes?address=10.0.0.1&kind=device,meraki",
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        let ids: Vec<String> = body["nodes"]
            .as_array()
            .expect("a node list")
            .iter()
            .map(|n| n["id"].as_str().expect("an id").to_owned())
            .collect();
        assert_eq!(ids, vec![one.to_string()], "{body}");
    }

    /// A viewer may read the inventory and may not rearrange it.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_viewer_cannot_move_nodes(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let body = serde_json::json!({ "node_ids": [a], "group_id": null });

        // ⚠️ A hand-written list, so a new bulk route does not join it by itself. Every `POST`
        // under `/nodes/` that writes belongs here.
        let viewer = token(&st, yagra_common::Role::Viewer);
        for path in [
            "/api/v1/nodes/move",
            "/api/v1/nodes/move-preview",
            "/api/v1/nodes/delete",
            "/api/v1/nodes/pool",
        ] {
            let (status, out) = send(&st, "POST", path, &viewer, Some(body.clone())).await;
            assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "{path}: {out}");
        }
    }

    /// The preview proposes and **writes nothing** — the property the whole feature rests on.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_preview_proposes_a_folder_and_moves_nothing(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let site = yagra_base::pgtest::group(&pool, "Tokyo").await;
        yagra_base::pgtest::prefix(&pool, site, "10.0.0.0/24").await;
        let inside = yagra_base::pgtest::node(&pool, "inside", 7, None).await;
        let outside = yagra_base::pgtest::node_at(
            &pool,
            "outside",
            "192.168.9.9".parse().expect("addr"),
            None,
        )
        .await;

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move-preview",
            &tok,
            Some(serde_json::json!({ "node_ids": [inside, outside] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["matched"][0]["node_id"], inside.to_string(), "{body}");
        assert_eq!(body["matched"][0]["group_id"], site.to_string(), "{body}");
        assert_eq!(body["unmatched"][0], outside.to_string(), "{body}");
        assert_eq!(body["any_prefixes"], true, "{body}");

        let repo = yagra_base::pgtest::repo(pool);
        let node = repo
            .get_node(inside)
            .await
            .expect("read")
            .expect("the node");
        assert_eq!(node.group, None, "the preview moved a node");
    }

    /// ADR-176: the whole inventory is examined without the browser naming a node — ungrouped
    /// nodes and nodes in the wrong folder are proposed, a node already filed beneath its folder
    /// is counted in place, and the labels come back with the proposal.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_subtree_preview_covers_the_inventory_and_leaves_placed_nodes(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let tokyo = yagra_base::pgtest::group(&pool, "Tokyo").await;
        let floor = yagra_base::pgtest::group(&pool, "Floor 3").await;
        let osaka = yagra_base::pgtest::group(&pool, "Osaka").await;
        sqlx::query("UPDATE node_groups SET parent_id = $1 WHERE id = $2")
            .bind(tokyo)
            .bind(floor)
            .execute(&pool)
            .await
            .expect("nest");
        yagra_base::pgtest::prefix(&pool, tokyo, "10.0.0.0/24").await;
        let loose = yagra_base::pgtest::node(&pool, "loose", 1, None).await;
        let wrong = yagra_base::pgtest::node(&pool, "wrong", 2, Some(osaka)).await;
        let placed = yagra_base::pgtest::node(&pool, "placed", 3, Some(floor)).await;
        let far =
            yagra_base::pgtest::node_at(&pool, "far", "192.0.2.9".parse().expect("addr"), None)
                .await;

        let path = "/api/v1/nodes/move-preview/subtree";
        let (status, body) = send(&st, "POST", path, &tok, Some(serde_json::json!({}))).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        let ids = |v: &serde_json::Value, key: &str| -> Vec<String> {
            v.as_array()
                .expect("array")
                .iter()
                .map(|m| {
                    if key.is_empty() {
                        m.as_str().expect("id").to_string()
                    } else {
                        m[key].as_str().expect("id").to_string()
                    }
                })
                .collect()
        };
        assert_eq!(
            ids(&body["matched"], "node_id"),
            vec![loose.to_string(), wrong.to_string()],
            "{body}"
        );
        assert_eq!(body["matched_total"], 2, "{body}");
        assert_eq!(ids(&body["unmatched"], ""), vec![far.to_string()], "{body}");
        assert_eq!(body["in_place_total"], 1, "{body}");
        let named = body["nodes"].as_array().expect("nodes");
        assert_eq!(named.len(), 3, "{body}");
        let far_label = named
            .iter()
            .find(|n| n["node_id"] == far.to_string())
            .expect("far is labelled");
        assert_eq!(far_label["name"], "far");
        assert_eq!(far_label["address"], "192.0.2.9", "the netmask leaked in");
        let _ = placed;

        // A folder's subtree only: Osaka holds `wrong` alone.
        let (status, body) = send(
            &st,
            "POST",
            path,
            &tok,
            Some(serde_json::json!({ "group_id": osaka })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(ids(&body["matched"], "node_id"), vec![wrong.to_string()]);
        assert_eq!(body["unmatched_total"], 0, "{body}");

        let repo = yagra_base::pgtest::repo(pool);
        let node = repo.get_node(loose).await.expect("read").expect("node");
        assert_eq!(node.group, None, "the preview moved a node");
    }

    /// A folder outside the caller's scope is a 404, and a scoped whole-inventory preview names
    /// nothing outside it (ADR-176 decision 3).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_subtree_preview_stays_inside_the_callers_scope(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send};
        let st = live_state(pool.clone()).await;
        let mine = yagra_base::pgtest::group(&pool, "Mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "Theirs").await;
        yagra_base::pgtest::prefix(&pool, mine, "10.0.0.0/24").await;
        let a = yagra_base::pgtest::node(&pool, "a", 1, Some(theirs)).await;
        let tok = scoped_token(&st, &[mine]);
        let path = "/api/v1/nodes/move-preview/subtree";

        let (status, body) = send(
            &st,
            "POST",
            path,
            &tok,
            Some(serde_json::json!({ "group_id": theirs })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");

        let (status, body) = send(&st, "POST", path, &tok, Some(serde_json::json!({}))).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(
            !body.to_string().contains(&a.to_string()),
            "a node outside the scope was named: {body}"
        );
    }

    /// Past 1,000 proposals the list stops at what one `move-by-prefix` may carry and the total
    /// says how many are left (ADR-176 decision 4).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_subtree_preview_caps_its_proposals_at_one_request(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let site = yagra_base::pgtest::group(&pool, "Big").await;
        yagra_base::pgtest::prefix(&pool, site, "10.8.0.0/16").await;
        // The fixture writes one node per call; 1,001 of them through it would dominate the run.
        sqlx::query(
            "INSERT INTO nodes (id, name, address) \
             SELECT gen_random_uuid(), 'n' || i, ('10.8.' || (i / 256) || '.' || (i % 256))::inet \
             FROM generate_series(1, 1001) AS i",
        )
        .execute(&pool)
        .await
        .expect("seed");

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move-preview/subtree",
            &tok,
            Some(serde_json::json!({ "group_id": null })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(body["matched"].as_array().expect("matched").len(), 1000);
        assert_eq!(body["matched_total"], 1001);
    }

    /// `any_prefixes` is false where no folder carries a range — the difference between "your
    /// addresses do not match" and "there was nothing to match against".
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_preview_says_when_there_were_no_ranges_at_all(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;

        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/nodes/move-preview",
            &tok,
            Some(serde_json::json!({ "node_ids": [a] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["any_prefixes"], false, "{body}");
        assert_eq!(body["unmatched"][0], a.to_string(), "{body}");
    }

    /// ADR-158 B4. A node inheriting `siteA` from its folder is polled on `siteA`; with the folder
    /// tree unreadable, both poll-now forms answer 500. They used to resolve the node to `default`,
    /// publish its jobs where no poller for it listens, and answer 202.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn poll_now_refuses_to_guess_a_pool_it_cannot_resolve(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use axum::http::StatusCode;
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let folder = yagra_base::pgtest::group(&pool, "site-a").await;
        yagra_base::groups::GroupRepo::new(pool.clone())
            .set_pool(folder, Some("siteA"))
            .await
            .unwrap();
        let node = yagra_base::pgtest::node(&pool, "inherits", 1, Some(folder)).await;
        let single = format!("/api/v1/nodes/{node}/poll");
        let bulk = serde_json::json!({ "node_ids": [node] });

        let (status, body) = send(&st, "POST", &single, &tok, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["pool"], "siteA", "{body}");

        sqlx::query("ALTER TABLE node_groups RENAME COLUMN parent_id TO parent_unreadable")
            .execute(&pool)
            .await
            .unwrap();
        let (status, body) = send(&st, "POST", &single, &tok, None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        let (status, body) = send(&st, "POST", "/api/v1/nodes/poll", &tok, Some(bulk)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    }
}
