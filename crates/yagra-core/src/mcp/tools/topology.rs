// SPDX-License-Identifier: AGPL-3.0-only
//! MCP tools: what is cabled or adjacent to what (ADR-086).
//!
//! Split out of the single `tools.rs` by ADR-086; the module doc for the surface as a whole,
//! and the rules every tool here obeys, are in [`super`].

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
// The module (not just the trait) — the `JsonSchema` derive expands to `schemars::…` paths, so the
// `schemars` name must be in scope. rmcp re-exports it, keeping exactly one schemars version.
use rmcp::schemars;
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{tool, tool_router, ErrorData as McpError};
use serde::Deserialize;
use uuid::Uuid;

use super::YagraMcp;
use crate::api::scope::NodeScope;

// The shared scope: the helpers in `support.rs` and the types the other domain modules declare,
// re-exported by `mod.rs` so no file has to name where a sibling keeps a thing.
use super::*;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(super) struct NeighborsParams {
    /// The node's UUID.
    pub(super) node_id: Uuid,
    /// Max recent adjacency changes to include (1–200, default 10).
    pub(super) history_limit: Option<i64>,
    /// Keyset cursor: the `at` of the last change you saw (RFC 3339). Pair with `before_id`.
    pub(super) before_at: Option<String>,
    /// Keyset cursor: the `id` of the last change you saw. Pair with `before_at`.
    pub(super) before_id: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(super) struct DiscoveredEndpointsParams {
    /// Max endpoints to return (1–500, default 100).
    limit: Option<i64>,
    /// Only rows whose representative observer (`via_node`, the lowest-id observing node) is
    /// this monitored node (its UUID). A row it also saw, but a lower-id node saw too, is not
    /// returned — read `evidence` for every observer.
    via_node: Option<Uuid>,
    /// Also include endpoints that have since become monitored nodes (default false).
    include_promoted: Option<bool>,
    /// Keyset cursor: the `last_seen` of the last row you saw (RFC 3339). Pair with `before_id`.
    before_last_seen: Option<String>,
    /// Keyset cursor: the `id` of the last row you saw. Pair with `before_last_seen`.
    before_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(super) struct LocateHostParams {
    /// The host's IP address (v4 or v6) or MAC address, whole. A MAC may be written
    /// `00:00:5e:00:53:25`, `00-00-5e-00-53-25`, `0000.5e00.5325` or `00005e005325`.
    address: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct TopologyParams {
    /// Which view: "links" (default), "map" or "overrides".
    kind: Option<String>,
    /// For kind=map: the folder (node group) UUID to draw. Omit for the whole network.
    group: Option<Uuid>,
    /// Keyset cursor for kind=links: the numeric `next_cursor` from the previous page.
    after: Option<String>,
    /// Max rows to return (1–1000, default 200).
    limit: Option<i64>,
}

/// Which graph `get_topology` was asked for.
///
/// Split out of the tool body so the folding decision is testable without a `RequestContext` — the
/// `*_in` shape `api-conventions.md` asks for. `Unknown` is deliberately distinct from the default:
/// a caller who typed `kind="Links"` should be told, not silently handed another view.
///
/// `dependency` and `shadow` are gone with the dependency graph (ADR-236), and a caller still
/// asking for either is told so by name rather than handed the links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TopologyKind {
    Links,
    Map,
    Overrides,
    Retired,
    Unknown,
}

pub(super) fn topology_kind(kind: Option<&str>) -> TopologyKind {
    match kind {
        None | Some("links") => TopologyKind::Links,
        Some("map") => TopologyKind::Map,
        Some("overrides") => TopologyKind::Overrides,
        Some("dependency" | "shadow") => TopologyKind::Retired,
        Some(_) => TopologyKind::Unknown,
    }
}

#[tool_router(router = topology_router, vis = "pub(super)")]
impl YagraMcp {
    #[tool(
        description = "A node's CDP/LLDP neighbours: which local port faces which peer right now, \
                       plus the most recent adjacency changes. A change row is written only when \
                       the adjacency actually moved, so a stable rack has none. `history_limit` is \
                       1–200 (default 10); page further back with `before_at` (RFC 3339) and \
                       `before_id` taken from `next` — both together or neither. Returns an \
                       availability note when no walk has recorded anything for the node, which is \
                       different from a device that reports no neighbours. \
                       `current.peers` says, per advertised management address, whether one \
                       monitored node owns it (with its id and name), one outside your scope does \
                       (no name), several do (a shared or duplicate address), or none does. When \
                       several do and exactly one of them — one you may see — bears the name the \
                       neighbour sent, that one is answered with `matched_by_name` set; either way \
                       `also_claimed_by` lists the other claimants you may see (at most ten, each \
                       with `port_state`: up, link_down or unknown for the ports carrying the \
                       address) and `also_claimed_total` counts them all, so a duplicate address \
                       stays visible. For \
                       an address no node owns, `managed_by` names the wireless controller or \
                       Meraki organization that already lists the device there, and for one \
                       nothing adds, `setup_blocked` says why (not a device address, an end \
                       station, on the Unregistered list only through nodes outside your scope, \
                       or not listed yet). \
                       `current.chassis_peers` answers the same for a row that advertises no \
                       management address (an MR or MX heard by a Meraki switch): its MAC chassis \
                       id is matched to the device a Meraki organization lists under that MAC — \
                       a monitored node, one outside your scope, or a listed device not yet \
                       imported (with `managed_by` naming the organization) — and its \
                       `capabilities` say what that product is (switch, wlan_ap, router) for a \
                       row whose own capabilities are empty. On a Meraki device a CDP row with no \
                       name carries the name its LLDP row gave the same chassis, and an LLDP row \
                       the capabilities its CDP row did; local ports read `Port N` (an MR's one \
                       wired port reads `wired0`). A Meraki switch's, MX's and MR's neighbours \
                       are all read from the Meraki Dashboard. \
                       `current.mac_vendors` names the IEEE-registered maker of each id the device \
                       labelled a MAC address (on a Meraki switch, MX or MR, which report no label, each id \
                       shaped like one — six octets, or twelve bare hex digits for a CDP device \
                       id) — the maker of the network interface, which is not \
                       necessarily who made the device or its software. \
                       `current.shared_ports` lists the local ports that hear two or more \
                       pieces of network equipment over one protocol (a peer that states only \
                       phone or host roles is not counted; one that states none is) — a hub or \
                       a switch that does not \
                       speak CDP/LLDP sits in between, so those rows are not direct links and \
                       the network map draws none from them."
    )]
    async fn get_neighbors(
        &self,
        Parameters(p): Parameters<NeighborsParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "get_neighbors";
        match self.scope_for(identity_of(&ctx)).await {
            Ok(scope) => self.neighbors_in(p, &scope).await,
            Err(e) => tool_api_error(TOOL, &e),
        }
    }

    pub(super) async fn neighbors_in(
        &self,
        p: NeighborsParams,
        scope: &NodeScope,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "get_neighbors";
        // Scope first, availability second — the same order the REST guards run in. Reversed, a
        // scoped caller learns from the error which nodes exist.
        if let Some(deny) = deny_invisible_node(&self.state, scope, TOOL, p.node_id) {
            return deny;
        }
        let Some(admin) = self.state.admin.as_ref() else {
            return tool_unavailable(TOOL, "neighbours require live mode");
        };
        let cursor = match crate::api::neighbors::parse_history_cursor(
            p.before_at.as_deref(),
            p.before_id,
        ) {
            Ok(c) => c,
            Err(e) => return tool_api_error(TOOL, &e),
        };
        // Current and history are one question, so this returns both rather than branching on a
        // mode param — a result whose shape depends on an argument is harder for a model than two
        // tools would be, and buys nothing.
        let current = match crate::api::neighbors::current_neighbors(
            admin,
            self.state.store.as_ref(),
            scope,
            p.node_id,
        )
        .await
        {
            Ok(c) => c,
            // 404 here means "never walked", which `tool_api_error` renders as an availability note
            // rather than an error. Inventing an empty set instead would assert the device has no
            // neighbours, which is a different and false claim.
            Err(e) => return tool_api_error(TOOL, &e),
        };
        let history = match crate::api::neighbors::neighbor_history(
            admin,
            p.node_id,
            cursor,
            p.history_limit,
        )
        .await
        {
            Ok(h) => h,
            Err(e) => return tool_api_error(TOOL, &e),
        };
        ok_json_value(
            TOOL,
            serde_json::json!({ "current": current, "history": history }),
        )
    }

    #[tool(
        description = "IP addresses seen on the network that Yagra does **not** monitor, from what \
                       the devices it does monitor report: ARP\\IPv6-neighbour caches, LLDP/CDP \
                       neighbours advertising a management address (phones and end stations left \
                       out), OSPF neighbours and BGP peers — plus syslog/trap senders no node \
                       claimed. Use this to answer \"what is out there that we are not watching\". \
                       Each row names the address, a `name` when a neighbour or a syslog header gave \
                       one, its MAC where ARP knows it, and `evidence`: every source that saw it, \
                       with the observing node, its ifIndex and port name. `via_node` plus \
                       `via_ifindex` is the lowest observer and the port the host is behind. \
                       `limit` is 1–500 (default 100); page with `before_last_seen` (RFC 3339) and \
                       `before_id` from `next`, both together or neither. Filter on that lowest \
                       observer with `via_node` (a row a lower-id node also saw is not matched). `summary.unmonitored_total` counts every unmonitored row \
                       you can see. A sender behind NAT shows the translator's address. \
                       ⚠️ Check `summary.truncated_nodes`: above zero, at least one router's ARP \
                       cache exceeded its row budget and the ARP half is a sample. ARP discovery is \
                       off by default; the other sources are not. \
                       These endpoints are deliberately not topology vertices — they have no \
                       monitored state — so get_topology will not show them."
    )]
    async fn list_discovered_endpoints(
        &self,
        Parameters(p): Parameters<DiscoveredEndpointsParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "list_discovered_endpoints";
        match self.scope_for(identity_of(&ctx)).await {
            Ok(scope) => self.discovered_endpoints_in(p, &scope).await,
            Err(e) => tool_api_error(TOOL, &e),
        }
    }

    pub(super) async fn discovered_endpoints_in(
        &self,
        p: DiscoveredEndpointsParams,
        scope: &NodeScope,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "list_discovered_endpoints";
        let Some(admin) = self.state.admin.as_ref() else {
            return tool_unavailable(TOOL, "endpoint discovery requires live mode");
        };
        let cursor = match crate::api::discovery::endpoint_cursor(
            p.before_last_seen.as_deref(),
            p.before_id,
        ) {
            Ok(c) => c,
            Err(e) => return tool_api_error(TOOL, &e),
        };
        // The scope reaches the SQL rather than being applied here: the rows carry an address and no
        // node id, so the only thing that bounds them is the *observing* node's group, and that join
        // belongs in the one statement both surfaces share.
        match crate::api::discovery::discovered_endpoint_page(
            admin,
            scope,
            p.via_node,
            p.include_promoted.unwrap_or(false),
            cursor,
            p.limit,
        )
        .await
        {
            Ok(page) => ok_json(TOOL, &page),
            Err(e) => tool_api_error(TOOL, &e),
        }
    }

    #[tool(
        description = "Which switch port a host is plugged into, from its IP or MAC address: a PC, a \
                       printer, a phone - anything, monitored by Yagra or not. An IP address is \
                       first turned into a MAC address through the monitored routers' ARP caches, \
                       then the MAC is looked up in the monitored switches' MAC address tables. \
                       Each entry of `hosts` has the `mac`, the `ips` known for it, `port` (the \
                       best answer) and `other_ports` (the switches it was also seen through). \
                       `uplink: true` on `port` means every sighting was on a port that leads to \
                       another switch, so the host is somewhere beyond it, not on it. `current` \
                       false means the latest read no longer had it, and `seen_at` is when it was \
                       last there; kept seven days. ⚠️ An empty `hosts` is not proof of absence: \
                       check `coverage` first. `fdb_nodes` 0 means no MAC address table has been \
                       read (the walk is off by default), `arp_nodes` 0 means an IP address cannot \
                       be resolved at all, and a `_partial` count above zero means some tables were \
                       cut short. Tables are read every few hours, and a switch forgets a quiet \
                       host within minutes, so a host that was silent then is missing."
    )]
    async fn locate_host(
        &self,
        Parameters(p): Parameters<LocateHostParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "locate_host";
        match self.scope_for(identity_of(&ctx)).await {
            Ok(scope) => self.locate_host_in(p, &scope).await,
            Err(e) => tool_api_error(TOOL, &e),
        }
    }

    pub(super) async fn locate_host_in(
        &self,
        p: LocateHostParams,
        scope: &NodeScope,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "locate_host";
        let Some(admin) = self.state.admin.as_ref() else {
            return tool_unavailable(TOOL, "finding a host requires live mode");
        };
        match crate::api::host_location::locate(admin, scope, &p.address).await {
            Ok(found) => ok_json(TOOL, &found),
            Err(e) => tool_api_error(TOOL, &e),
        }
    }

    #[tool(
        description = "How the network is connected. `kind=links` (default, keyset pages) is \
                       the physical/logical connectivity graph derived from \
                       CDP/LLDP adjacency and shared IP subnets: undirected links between nodes, \
                       each with the evidence that produced it (`sources`) and the subnet behind a \
                       shared-subnet link. `kind=map` is one folder of the network map, the same \
                       level the WebUI draws: the folder's own nodes (one with no edge has no link \
                       found; past `node_limit` nodes only linked ones are listed, and \
                       `isolated_count` says how many are not), each subfolder as one \
                       box with its subtree's state counts, links between the same two things \
                       bundled into one edge (`count`, up to 50 `members` with ports), and `stubs` \
                       for where links leave the folder (`level_group` is the folder to open next \
                       to see both ends). `group` picks the folder (omit for the whole network); a \
                       level too large to draw answers `overflow: true` with its boxes only. \
                       A Site folder and every folder beneath it is drawn flat \
                       (`flattened: true`): no boxes, every node in the subtree, each with \
                       the folders down to the one it is filed in (`folder_path`), and a link to \
                       another folder of the same site is a stub for the far node; over the \
                       bounds it falls back to boxes. Each map node carries a `role` (`edge` for \
                       a router or firewall, `l3_switch`, `l2_switch`, `access_point`, `other`) \
                       that decides its row, the `role_reason` behind it, and `subnet_count`. \
                       `kind=overrides` lists the decisions an operator has \
                       recorded about links (pin or hide), which always beat what was derived. \
                       Links return `next_cursor` for the following page; `after` is that cursor \
                       and `limit` is 1–1000 (default 200). Which alerts were rolled up into which \
                       node's outage is on each alert (`root_cause` in get_active_alerts). \
                       Requires live mode."
    )]
    async fn get_topology(
        &self,
        Parameters(p): Parameters<TopologyParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "get_topology";
        match self.scope_for(identity_of(&ctx)).await {
            Ok(scope) => self.topology_in(p, &scope).await,
            Err(e) => tool_api_error(TOOL, &e),
        }
    }

    pub(crate) async fn topology_in(
        &self,
        p: TopologyParams,
        scope: &NodeScope,
    ) -> Result<CallToolResult, McpError> {
        const TOOL: &str = "get_topology";
        let Some(admin) = self.state.admin.as_ref() else {
            return tool_unavailable(TOOL, "topology requires live mode");
        };
        // Same assembly as the REST handlers; only the page bound differs, because an AI client
        // wants a handful of edges where the graph view wants the fleet.
        let limit = crate::api::util::page_limit(p.limit, 200, 1000);
        match topology_kind(p.kind.as_deref()) {
            TopologyKind::Links => {
                let after = match p.after.as_deref().map(str::parse::<i64>) {
                    Some(Ok(id)) => Some(id),
                    Some(Err(_)) => {
                        return tool_bad_params(TOOL, "`after` must be a number when kind is links")
                    }
                    None => None,
                };
                match crate::api::topology::topology_link_page(admin, scope, after, limit).await {
                    Ok(page) => ok_json(TOOL, &page),
                    Err(e) => tool_api_error(TOOL, &e),
                }
            }
            TopologyKind::Map => {
                match crate::api::topology::topology_map_level(&self.state, admin, scope, p.group)
                    .await
                {
                    Ok(level) => ok_json(TOOL, &level),
                    Err(e) => tool_api_error(TOOL, &e),
                }
            }
            TopologyKind::Overrides => {
                match crate::api::topology::link_override_list(&self.state, admin, scope).await {
                    Ok(list) => ok_json(TOOL, &list),
                    Err(e) => tool_api_error(TOOL, &e),
                }
            }
            TopologyKind::Retired => tool_bad_params(
                TOOL,
                "the dependency graph is gone: alerts are rolled up when an outage happens, and \
                 each alert's `root_cause` in get_active_alerts names the node it was rolled up \
                 into. `kind` must be one of: links, map, overrides",
            ),
            TopologyKind::Unknown => {
                tool_bad_params(TOOL, "`kind` must be one of: links, map, overrides")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tools::testkit::*;

    /// The fold's dispatch, tested without a `RequestContext`. A misspelled kind is an error rather
    /// than a silent fallback to the default, and a retired one says so.
    #[test]
    fn the_topology_kind_defaults_to_links_and_rejects_a_typo() {
        assert_eq!(topology_kind(None), TopologyKind::Links);
        assert_eq!(topology_kind(Some("dependency")), TopologyKind::Retired);
        assert_eq!(topology_kind(Some("shadow")), TopologyKind::Retired);
        assert_eq!(topology_kind(Some("links")), TopologyKind::Links);
        assert_eq!(topology_kind(Some("map")), TopologyKind::Map);
        for bad in ["Links", "link", "LINKS", "", "edges", "Map", "maps"] {
            assert_eq!(
                topology_kind(Some(bad)),
                TopologyKind::Unknown,
                "{bad} must be refused, not silently treated as the default"
            );
        }
    }

    // ── ADR-042 I1 tools ────────────────────────────────────────────────────────────────────────

    /// A half-specified cursor is rejected, not ignored: dropping it restarts paging from the top,
    /// so a client walking the history loops over page one forever while looking like progress.
    ///
    /// Asserted against the shared parser rather than through the tool, because the tool checks
    /// availability before it parses — the same order the REST handler's extractors run in — so on
    /// this skeleton state the cursor is never reached. Testing it through the tool would have
    /// meant reordering the tool to suit the test, and that order is a disclosure property.
    #[test]
    fn a_half_specified_neighbour_cursor_is_rejected() {
        assert!(
            crate::api::neighbors::parse_history_cursor(Some("2026-08-03T00:00:00Z"), None)
                .is_err()
        );
        assert!(crate::api::neighbors::parse_history_cursor(None, Some(7)).is_err());
        assert!(crate::api::neighbors::parse_history_cursor(None, None)
            .expect("no cursor is fine")
            .is_none());
        assert!(
            crate::api::neighbors::parse_history_cursor(Some("2026-08-03T00:00:00Z"), Some(7))
                .expect("both halves")
                .is_some()
        );
    }

    /// Scope is checked **before** availability, so the error a scoped caller gets does not reveal
    /// whether the node exists on a live deployment.
    #[tokio::test]
    async fn neighbours_hide_an_invisible_node_rather_than_reporting_skeleton_mode() {
        let r = mcp()
            .neighbors_in(neighbor_params(Uuid::nil()), &sees_nothing())
            .await
            .expect("ok result");
        assert_eq!(
            json_of(&r)["reason"],
            "no node with that id",
            "the scope check runs before the live-mode check"
        );
    }
}
