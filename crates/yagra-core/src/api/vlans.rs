// SPDX-License-Identifier: AGPL-3.0-only
//! A node's VLANs, by name (ADR-257): `GET /api/v1/nodes/{node_id}/vlans`, and the same rows under
//! `vlans` in the MCP `get_node_status` tool — and, for a page of nodes at a time,
//! `GET /api/v1/nodes/vlans` (ADR-289).
//!
//! Three stores feed one list, and the joining is [`vlan_rows`], which is pure:
//!
//! - the port VLAN snapshot (ADR-201), whose `names` a Cisco or Huawei walk fills;
//! - the node's interfaces and their addresses, for the gateway — a switch virtual interface named
//!   `Vlan30` / `Vlanif30` routes VLAN 30 (`yagra_common::svi_vlan`);
//! - for a Meraki node, its network's MX VLAN list (ADR-164 decision 28), which names the VLANs
//!   and whose MX is their gateway.
//!
//! Port counts are deliberately not here (decision 7): the WebUI counts them from the interface
//! list with the predicate its VLAN filter uses, so a count and the list it opens cannot disagree.

use super::collection::{
    addresses_by_ifindex, node_contents_page, InterfaceAddress, NodeContentsQuery,
};
use super::error::{ApiError, ApiResult};
use super::extract::{Admin, ListSlot, RequireView, Scoped, VisibleNode};
use super::ApiState;
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Json, Router,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;
use yagra_common::{svi_vlan, PortMode, VlanDialect, VlanSnapshot, VlanState};
use yagra_meraki::inventory::NetworkVlan;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(list_node_vlans, list_fleet_vlans))]
pub(super) struct Doc;

/// The VLAN routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/nodes/vlans", get(list_fleet_vlans))
        .route("/api/v1/nodes/:node_id/vlans", get(list_node_vlans))
}

/// Whether a VLAN the device defines is forwarding. Only Cisco's VTP table says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NodeVlanState {
    Active,
    Suspended,
}

/// Where a VLAN is routed: a switch virtual interface on this node, or — for a Meraki switch — the
/// network's MX.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct VlanGateway {
    /// The interface's name (`Vl30`, `Vlanif30`). `null` for an MX, which has no interface row.
    pub(crate) if_name: Option<String>,
    /// The interface's `ifIndex`. `null` for an MX.
    pub(crate) ifindex: Option<u32>,
    /// The gateway's addresses on this VLAN. Empty when the address walk has not run yet.
    pub(crate) addresses: Vec<InterfaceAddress>,
    /// The node that routes it, when that is **another** node — a Meraki switch's MX. `null` when
    /// it is this node.
    pub(crate) node_id: Option<Uuid>,
}

/// One VLAN of a node (ADR-257).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeVlan {
    /// The VLAN ID, 1-4094.
    pub(crate) vlan_id: u16,
    /// The name the device (or the Meraki Dashboard) gives it, verbatim. `null` when the names were
    /// not read; an empty string when the device gives this VLAN none.
    pub(crate) name: Option<String>,
    /// `active` or `suspended`, on a Cisco switch. `null` where the device does not say.
    pub(crate) state: Option<NodeVlanState>,
    /// `false`: a port uses this VLAN and the device's own VLAN table does not list it — a
    /// configuration gap. `null` when that cannot be judged (names not read, or a Meraki switch,
    /// whose own VLANs need no definition on the MX).
    pub(crate) defined: Option<bool>,
    /// The VLAN's subnet as the Meraki Dashboard writes it (`10.1.0.0/24`). `null` elsewhere.
    pub(crate) subnet: Option<String>,
    /// Where the VLAN is routed, when Yagra can tell.
    pub(crate) gateway: Option<VlanGateway>,
}

/// What a Meraki node's network contributes, already narrowed to what the caller may see.
pub(crate) struct MerakiVlans {
    /// The network's MX VLANs; `None` until a core that keeps them has read the network.
    pub(crate) vlans: Option<Vec<NetworkVlan>>,
    /// The node is the MX itself, so it is every VLAN's gateway.
    pub(crate) is_mx: bool,
    /// The network's MX, when one is monitored here **and visible to the caller**.
    pub(crate) mx_node: Option<Uuid>,
}

/// Everything [`vlan_rows`] joins.
pub(crate) struct VlanSources<'a> {
    pub(crate) snapshot: Option<&'a VlanSnapshot>,
    pub(crate) interfaces: &'a [yagra_base::repo::InterfaceMeta],
    pub(crate) addresses: &'a BTreeMap<u32, Vec<InterfaceAddress>>,
    pub(crate) meraki: Option<MerakiVlans>,
}

/// The VLANs a port uses by its own configuration: its access and voice VLAN, its native VLAN.
/// A trunk's allowed list is left out on purpose (decision 5) — `1-4094` is a setting, not 4,094
/// VLANs — and so is a member, which only repeats its aggregate.
fn used_by_ports(snapshot: Option<&VlanSnapshot>) -> BTreeSet<u16> {
    let mut used = BTreeSet::new();
    for p in snapshot.iter().flat_map(|s| &s.ports) {
        if p.lag_ifindex.is_some() {
            continue;
        }
        match p.mode {
            PortMode::Access => used.extend(p.access_vlan.into_iter().chain(p.voice_vlan)),
            PortMode::Trunk | PortMode::Hybrid => used.extend(p.native),
            PortMode::NotL2 | PortMode::Unknown => {}
        }
    }
    used
}

/// An MX's address on a VLAN, with the prefix length its subnet gives.
fn mx_address(v: &NetworkVlan) -> Vec<InterfaceAddress> {
    let prefix_len = v
        .subnet
        .as_deref()
        .and_then(|s| s.split_once('/'))
        .and_then(|(_, p)| p.trim().parse::<u8>().ok());
    v.appliance_ip
        .iter()
        .map(|ip| InterfaceAddress {
            ip: ip.to_string(),
            prefix_len,
        })
        .collect()
}

/// Join a node's VLAN sources into its VLAN list, ordered by ID (ADR-257 decisions 5 and 6). Pure.
pub(crate) fn vlan_rows(src: VlanSources<'_>) -> Vec<NodeVlan> {
    let used = used_by_ports(src.snapshot);
    // Each SVI by the VLAN it routes, the lowest ifIndex winning should two claim one.
    let mut svis: BTreeMap<u16, &yagra_base::repo::InterfaceMeta> = BTreeMap::new();
    for m in src.interfaces {
        if let Some(v) = m.if_name.as_deref().and_then(svi_vlan) {
            svis.entry(v)
                .and_modify(|cur| {
                    if m.ifindex < cur.ifindex {
                        *cur = m;
                    }
                })
                .or_insert(m);
        }
    }
    let snmp_gateway = |v: u16| {
        svis.get(&v).map(|m| {
            let ifindex = u32::try_from(m.ifindex).ok();
            VlanGateway {
                if_name: m.if_name.clone(),
                ifindex,
                addresses: ifindex
                    .and_then(|i| src.addresses.get(&i).cloned())
                    .unwrap_or_default(),
                node_id: None,
            }
        })
    };

    let mut out = Vec::new();
    match &src.meraki {
        None => {
            let names: Option<BTreeMap<u16, &yagra_common::VlanName>> = src
                .snapshot
                .and_then(|s| s.names.as_ref())
                .map(|n| n.iter().map(|v| (v.id, v)).collect());
            let ids: BTreeSet<u16> = used
                .iter()
                .copied()
                .chain(names.iter().flat_map(|n| n.keys().copied()))
                .collect();
            for id in ids {
                let named = names.as_ref().and_then(|n| n.get(&id));
                out.push(NodeVlan {
                    vlan_id: id,
                    name: named.map(|v| v.name.clone()),
                    state: named.and_then(|v| match v.state? {
                        VlanState::Active => Some(NodeVlanState::Active),
                        VlanState::Suspended => Some(NodeVlanState::Suspended),
                        VlanState::Unknown => None,
                    }),
                    defined: names.as_ref().map(|n| n.contains_key(&id)),
                    subnet: None,
                    gateway: snmp_gateway(id),
                });
            }
        }
        Some(m) => {
            let listed: BTreeMap<u16, &NetworkVlan> =
                m.vlans.iter().flatten().map(|v| (v.id, v)).collect();
            let ids: BTreeSet<u16> = used.iter().copied().chain(listed.keys().copied()).collect();
            for id in ids {
                let v = listed.get(&id);
                let gateway = v.and_then(|v| {
                    if m.is_mx {
                        Some(VlanGateway {
                            if_name: None,
                            ifindex: None,
                            addresses: mx_address(v),
                            node_id: None,
                        })
                    } else {
                        m.mx_node.map(|node| VlanGateway {
                            if_name: None,
                            ifindex: None,
                            addresses: mx_address(v),
                            node_id: Some(node),
                        })
                    }
                });
                out.push(NodeVlan {
                    vlan_id: id,
                    name: v.map(|v| v.name.clone()),
                    state: None,
                    // A switch-only VLAN needs no definition on the MX (decision 5).
                    defined: None,
                    subnet: v.and_then(|v| v.subnet.clone()),
                    gateway,
                });
            }
        }
    }
    out
}

/// Whether the VLANs tab is offered for a node (ADR-257 decision 8): a Cisco or Huawei device that
/// is polled over SNMP, or a Meraki switch or MX. The one place the rule lives; the node detail
/// carries it as `vlans_read`.
pub(crate) fn vlans_read_for(
    vendor: Option<&str>,
    snmp_configured: bool,
    meraki_product_type: Option<&str>,
) -> bool {
    match meraki_product_type {
        Some(p) => matches!(
            p.trim().to_ascii_lowercase().as_str(),
            "switch" | "appliance"
        ),
        None => snmp_configured && vendor.and_then(VlanDialect::for_vendor).is_some(),
    }
}

/// The MX a Meraki node's VLANs are routed by, as the caller may see it: the first of the
/// network's MXs (lowest node id first) that is another node and visible. In a warm-spare pair
/// whose first MX sits in a folder the caller cannot see, the second one still answers. Pure.
fn gateway_mx(mx_nodes: &[Uuid], node_id: Uuid, visible: impl Fn(Uuid) -> bool) -> Option<Uuid> {
    mx_nodes
        .iter()
        .copied()
        .find(|mx| *mx != node_id && visible(*mx))
}

/// Read and join one node's VLANs — the REST handler and `get_node_status` both call this, so the
/// two cannot answer differently. `visible` says whether the caller may see another node; it
/// decides whether a Meraki switch's MX may be named as its gateway.
pub(crate) async fn node_vlans(
    admin: &super::AdminState,
    node_id: Uuid,
    visible: impl Fn(Uuid) -> bool,
) -> anyhow::Result<Vec<NodeVlan>> {
    // Four independent reads, asked together rather than one after another.
    let (interfaces, l3, snapshot, context) = tokio::try_join!(
        admin.repo.list_interfaces(node_id),
        admin.l3.current(node_id),
        admin.vlans.current(node_id),
        admin.meraki_devices.vlan_context(node_id),
    )?;
    Ok(join_node(
        node_id,
        &interfaces,
        l3.as_ref(),
        snapshot.as_ref(),
        context,
        visible,
    ))
}

/// One node's stored reads joined into its VLAN list — the half [`node_vlans`] and the fleet-wide
/// read share, so a node's answer is the same in both (ADR-289 decision 4). Pure.
fn join_node(
    node_id: Uuid,
    interfaces: &[yagra_base::repo::InterfaceMeta],
    l3: Option<&yagra_common::L3Snapshot>,
    snapshot: Option<&VlanSnapshot>,
    context: Option<yagra_meraki::MerakiVlanContext>,
    visible: impl Fn(Uuid) -> bool,
) -> Vec<NodeVlan> {
    let addresses = addresses_by_ifindex(l3);
    let meraki = context.map(|c| MerakiVlans {
        is_mx: c.product_type.trim().eq_ignore_ascii_case("appliance"),
        vlans: c.vlans,
        mx_node: gateway_mx(&c.mx_nodes, node_id, visible),
    });
    vlan_rows(VlanSources {
        snapshot,
        interfaces,
        addresses: &addresses,
        meraki,
    })
}

/// A node's VLANs with their names, states and gateways (ADR-257).
///
/// `View`, like the interface list it sits beside. Skeleton mode answers an empty list: the VLANs
/// are PostgreSQL-only, so "none known" is the truthful answer.
#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/vlans", tag = "collection",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "The node's VLANs by ID: the ones its VLAN table defines and the ones its ports use. Empty until the hourly VLAN walk (or, for Meraki, the network's LAN read) has run, and in skeleton mode", body = Vec<NodeVlan>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
    ),
)]
async fn list_node_vlans(
    _guard: RequireView,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    State(st): State<ApiState>,
    Path(node_id): Path<Uuid>,
) -> ApiResult<Json<Vec<NodeVlan>>> {
    let Some(admin) = st.admin.as_ref() else {
        return Ok(Json(Vec::new()));
    };
    let rows = node_vlans(admin, node_id, |n| {
        scope.allows_node(&st, yagra_common::NodeId::from(n))
    })
    .await
    .map_err(|e| ApiError::from_internal(e.as_ref(), "read VLANs", "failed to read VLANs"))?;
    Ok(Json(rows))
}

/// One node and its VLANs.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeVlans {
    id: yagra_common::NodeId,
    name: String,
    /// By VLAN ID, as `GET /api/v1/nodes/{node_id}/vlans` lists them. Empty for a node whose VLANs
    /// are not read.
    vlans: Vec<NodeVlan>,
}

/// One keyset page of the fleet-wide VLAN read.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeVlansPage {
    nodes: Vec<NodeVlans>,
    /// Pass back as `cursor` for the next page; `null` ⇒ this was the last one.
    next_cursor: Option<String>,
}

/// Every node's VLANs with their names, states and gateways, one page of nodes at a time, ordered
/// by node id (ADR-289).
///
/// For a script that documents or draws the network. Which ports carry each VLAN is in
/// `GET /api/v1/nodes/interfaces`; join the two on the node id.
#[utoipa::path(
    get, path = "/api/v1/nodes/vlans", tag = "collection",
    params(NodeContentsQuery),
    responses(
        (status = 200, description = "One page of nodes, each with its VLANs; a node with none is listed with an empty array", body = NodeVlansPage),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
        (status = 503, description = "Too many inventory reads in flight — retry shortly (`list_busy`), or this deployment has no inventory store", body = super::error::ErrorBody),
    ),
)]
async fn list_fleet_vlans(
    _perm: RequireView,
    _seat: ListSlot,
    Scoped(scope): Scoped,
    admin: Admin,
    State(st): State<ApiState>,
    Query(q): Query<NodeContentsQuery>,
) -> ApiResult<Json<NodeVlansPage>> {
    let (nodes, next_cursor) = node_contents_page(&st, &scope, &q).await?;
    let ids: Vec<Uuid> = nodes.iter().map(|n| n.id.as_uuid()).collect();
    // One read per store for the whole page, never one per node.
    let (interfaces, l3, snapshots, mut contexts) = tokio::try_join!(
        admin.repo.interfaces_for(&ids),
        admin.l3.current_for(&ids),
        admin.vlans.current_for(&ids),
        admin.meraki_devices.vlan_contexts(&ids),
    )
    .map_err(|e| ApiError::from_internal(e.as_ref(), "read fleet VLANs", "failed to read VLANs"))?;
    let l3: HashMap<Uuid, _> = l3.into_iter().collect();
    let snapshots: HashMap<Uuid, _> = snapshots.into_iter().collect();
    let nodes = nodes
        .into_iter()
        .map(|n| {
            let id = n.id.as_uuid();
            NodeVlans {
                vlans: join_node(
                    id,
                    interfaces.get(&id).map_or(&[][..], Vec::as_slice),
                    l3.get(&id),
                    snapshots.get(&id),
                    contexts.remove(&id),
                    |other| scope.allows_node(&st, yagra_common::NodeId::from(other)),
                ),
                id: n.id,
                name: n.name,
            }
        })
        .collect();
    Ok(Json(NodeVlansPage { nodes, next_cursor }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_base::repo::InterfaceMeta;
    use yagra_common::{PortVlan, VlanName};

    fn meta(ifindex: i32, name: &str) -> InterfaceMeta {
        InterfaceMeta {
            ifindex,
            if_name: Some(name.to_owned()),
            ..InterfaceMeta::default()
        }
    }
    fn access(ifindex: u32, vlan: u16, voice: Option<u16>) -> PortVlan {
        PortVlan {
            access_vlan: Some(vlan),
            voice_vlan: voice,
            ..PortVlan::new(ifindex, PortMode::Access)
        }
    }
    fn trunk(ifindex: u32, native: u16) -> PortVlan {
        PortVlan {
            native: Some(native),
            allowed: vec![(1, 4094)],
            ..PortVlan::new(ifindex, PortMode::Trunk)
        }
    }
    fn name(id: u16, n: &str, state: Option<VlanState>) -> VlanName {
        VlanName {
            id,
            name: n.into(),
            state,
        }
    }
    fn addr(ip: &str, len: u8) -> InterfaceAddress {
        InterfaceAddress {
            ip: ip.into(),
            prefix_len: Some(len),
        }
    }
    fn ids(rows: &[NodeVlan]) -> Vec<u16> {
        rows.iter().map(|r| r.vlan_id).collect()
    }

    /// The Catalyst shape: names read, two SVIs (one spelt as ifName), an access port in a VLAN the
    /// table does not list, a trunk allowing every VLAN, and a member that only repeats its LAG.
    #[test]
    fn a_switch_lists_its_named_and_used_vlans_with_their_gateways() {
        let mut member = trunk(9, 999);
        member.lag_ifindex = Some(8);
        let snap = VlanSnapshot::new(vec![
            access(1, 20, Some(30)),
            access(2, 999, None),
            trunk(8, 1),
            member,
        ])
        .with_names(Some(vec![
            name(1, "default", Some(VlanState::Active)),
            name(20, "USERS", Some(VlanState::Active)),
            name(30, "VOICE", Some(VlanState::Active)),
            name(200, "GUEST", Some(VlanState::Suspended)),
        ]));
        let ifs = vec![meta(1, "Gi1/0/1"), meta(50, "Vl20"), meta(51, "Vlan30")];
        let mut addrs = BTreeMap::new();
        addrs.insert(50, vec![addr("10.0.20.1", 23)]);
        let rows = vlan_rows(VlanSources {
            snapshot: Some(&snap),
            interfaces: &ifs,
            addresses: &addrs,
            meraki: None,
        });
        // The trunk's 1-4094 adds nothing; the member's native 999 is not its own.
        assert_eq!(ids(&rows), vec![1, 20, 30, 200, 999]);
        let by = |id| rows.iter().find(|r| r.vlan_id == id).unwrap();
        assert_eq!(by(20).name.as_deref(), Some("USERS"));
        assert_eq!(by(20).defined, Some(true));
        let gw = by(20).gateway.as_ref().unwrap();
        assert_eq!(
            (gw.if_name.as_deref(), gw.ifindex),
            (Some("Vl20"), Some(50))
        );
        assert_eq!(gw.addresses, vec![addr("10.0.20.1", 23)]);
        // An SVI the address walk has not reached is still the gateway, with no address yet.
        assert_eq!(by(30).gateway.as_ref().unwrap().addresses, vec![]);
        assert_eq!(by(200).state, Some(NodeVlanState::Suspended));
        assert_eq!(by(200).gateway, None);
        // Used by a port, absent from the table the device answered: a configuration gap.
        assert_eq!(by(999).name, None);
        assert_eq!(by(999).defined, Some(false));
    }

    /// Names not read (an older poller, a name walk that did not finish): the used VLANs are
    /// listed and nothing is called undefined.
    #[test]
    fn without_names_nothing_is_judged_undefined() {
        let snap = VlanSnapshot::new(vec![access(1, 20, None), trunk(2, 1)]);
        let rows = vlan_rows(VlanSources {
            snapshot: Some(&snap),
            interfaces: &[],
            addresses: &BTreeMap::new(),
            meraki: None,
        });
        assert_eq!(ids(&rows), vec![1, 20]);
        assert!(rows.iter().all(|r| r.name.is_none() && r.defined.is_none()));
    }

    #[test]
    fn nothing_stored_is_an_empty_list() {
        let rows = vlan_rows(VlanSources {
            snapshot: None,
            interfaces: &[meta(50, "Vlan20")],
            addresses: &BTreeMap::new(),
            meraki: None,
        });
        assert!(rows.is_empty(), "an SVI alone does not make a VLAN row");
    }

    fn net_vlan(id: u16, n: &str, ip: Option<&str>) -> NetworkVlan {
        NetworkVlan {
            id,
            name: n.into(),
            subnet: Some(format!("10.{id}.0.0/24")),
            appliance_ip: ip.map(|i| i.parse().unwrap()),
        }
    }

    #[test]
    fn a_meraki_switch_takes_its_names_from_the_mx_and_judges_nothing_undefined() {
        let mx = Uuid::from_u128(7);
        let snap = VlanSnapshot::new(vec![access(1, 10, None), access(2, 77, None)]);
        let rows = vlan_rows(VlanSources {
            snapshot: Some(&snap),
            interfaces: &[],
            addresses: &BTreeMap::new(),
            meraki: Some(MerakiVlans {
                vlans: Some(vec![
                    net_vlan(10, "Data", Some("10.10.0.1")),
                    net_vlan(20, "Voice", None),
                ]),
                is_mx: false,
                mx_node: Some(mx),
            }),
        });
        assert_eq!(ids(&rows), vec![10, 20, 77]);
        assert!(rows.iter().all(|r| r.defined.is_none()));
        let gw = rows[0].gateway.as_ref().unwrap();
        assert_eq!(gw.node_id, Some(mx));
        assert_eq!(gw.addresses, vec![addr("10.10.0.1", 24)]);
        assert_eq!(rows[0].subnet.as_deref(), Some("10.10.0.0/24"));
        // A switch-only VLAN: no name, no gateway, no judgement.
        assert_eq!(
            (rows[2].name.as_ref(), rows[2].gateway.as_ref()),
            (None, None)
        );
    }

    #[test]
    fn a_meraki_switch_whose_mx_is_hidden_names_no_gateway() {
        let rows = vlan_rows(VlanSources {
            snapshot: None,
            interfaces: &[],
            addresses: &BTreeMap::new(),
            meraki: Some(MerakiVlans {
                vlans: Some(vec![net_vlan(10, "Data", Some("10.10.0.1"))]),
                is_mx: false,
                mx_node: None,
            }),
        });
        assert_eq!(rows[0].name.as_deref(), Some("Data"));
        assert_eq!(rows[0].gateway, None);
    }

    #[test]
    fn a_warm_spare_mx_answers_when_the_first_is_hidden() {
        let (a, b, me) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(9));
        // Both visible: the lowest id, every time.
        assert_eq!(gateway_mx(&[a, b], me, |_| true), Some(a));
        // The first hidden from this caller: the spare still names the gateway.
        assert_eq!(gateway_mx(&[a, b], me, |n| n != a), Some(b));
        // Neither visible, or none monitored: no gateway.
        assert_eq!(gateway_mx(&[a, b], me, |_| false), None);
        assert_eq!(gateway_mx(&[], me, |_| true), None);
        // An MX is never named as its own gateway.
        assert_eq!(gateway_mx(&[me, b], me, |_| true), Some(b));
    }

    #[test]
    fn an_mx_is_the_gateway_of_its_own_vlans() {
        let rows = vlan_rows(VlanSources {
            snapshot: None,
            interfaces: &[],
            addresses: &BTreeMap::new(),
            meraki: Some(MerakiVlans {
                vlans: Some(vec![net_vlan(10, "Data", Some("10.10.0.1"))]),
                is_mx: true,
                mx_node: None,
            }),
        });
        let gw = rows[0].gateway.as_ref().unwrap();
        assert_eq!((gw.node_id, gw.addresses.len()), (None, 1));
    }

    #[test]
    fn the_tab_is_offered_to_cisco_huawei_over_snmp_and_meraki_switches_and_mx() {
        assert!(vlans_read_for(Some("Cisco"), true, None));
        assert!(vlans_read_for(Some("Huawei"), true, None));
        assert!(!vlans_read_for(Some("Cisco"), false, None));
        assert!(!vlans_read_for(Some("Arista"), true, None));
        assert!(!vlans_read_for(None, true, None));
        assert!(vlans_read_for(None, false, Some("switch")));
        assert!(vlans_read_for(None, false, Some("appliance")));
        assert!(!vlans_read_for(Some("Cisco"), true, Some("wireless")));
    }
}

/// The two fleet-wide reads — this module's and `collection`'s — against a real PostgreSQL
/// (ADR-289). They sit together because one fixture answers both.
#[cfg(test)]
mod fleet_tests {
    use super::*;
    use crate::api::tests_support::{live_state, scoped_token, send, token};
    use axum::http::StatusCode;
    use serde_json::{json, Value};
    use std::net::IpAddr;
    use yagra_base::pgtest;
    use yagra_base::repo::InterfaceUpsert;
    use yagra_common::{L3Address, L3Snapshot, PortVlan, VlanName};

    const READS: [&str; 2] = ["interfaces", "vlans"];

    struct Fleet {
        st: ApiState,
        /// The folder of every node but the MX.
        mine: Uuid,
        /// The MX's folder.
        theirs: Uuid,
        switch: Uuid,
        ms: Uuid,
        mx: Uuid,
        bare: Uuid,
    }

    /// A Cisco switch with an aggregate and a gateway, a Meraki switch whose MX is in another
    /// folder, that MX, and a node nothing was ever read from.
    async fn fleet(pool: &sqlx::PgPool) -> Fleet {
        let mine = pgtest::group(pool, "site-a").await;
        let theirs = pgtest::group(pool, "site-b").await;
        let switch = pgtest::node(pool, "sw-01", 1, Some(mine)).await;
        let ms = pgtest::node(pool, "ms-01", 2, Some(mine)).await;
        let mx = pgtest::node(pool, "mx-01", 3, Some(theirs)).await;
        let bare = pgtest::node(pool, "rt-01", 4, Some(mine)).await;
        let st = live_state(pool.clone()).await;
        let admin = st.admin.clone().expect("live state");

        let port = |ifindex: i32, name: &str| InterfaceUpsert {
            ifindex,
            if_name: Some(name.to_owned()),
            if_alias: Some(format!("to {name}")),
            if_speed: Some(1_000_000_000),
            if_duplex: Some("full".to_owned()),
            if_type: Some(6),
            if_media: None,
            transceiver_model: None,
            rx_power_low_dbm: None,
            rx_power_high_dbm: None,
            tx_power_low_dbm: None,
            tx_power_high_dbm: None,
        };
        admin
            .repo
            .upsert_interfaces_batch(&[
                (switch, port(1, "Gi1/0/1")),
                (switch, port(2, "Gi1/0/2")),
                (switch, port(8, "Po1")),
                (switch, port(50, "Vl20")),
                (ms, port(1, "Port 1")),
            ])
            .await
            .expect("interfaces");
        let ip = |s: &str| s.parse::<IpAddr>().expect("address");
        admin
            .l3
            .record_observation(
                switch,
                &L3Snapshot::new(vec![
                    L3Address::new(50, ip("192.0.2.1"), 24),
                    L3Address::new(50, ip("198.51.100.1"), 24),
                ]),
            )
            .await
            .expect("addresses");
        let access = |ifindex, vlan| PortVlan {
            access_vlan: Some(vlan),
            ..PortVlan::new(ifindex, PortMode::Access)
        };
        let member = PortVlan {
            lag_ifindex: Some(8),
            ..PortVlan::new(2, PortMode::Trunk)
        };
        let aggregate = PortVlan {
            native: Some(1),
            allowed: vec![(20, 30)],
            ..PortVlan::new(8, PortMode::Trunk)
        };
        let named = |id, n: &str| VlanName {
            id,
            name: n.to_owned(),
            state: Some(VlanState::Active),
        };
        admin
            .vlans
            .record_observation(
                switch,
                &VlanSnapshot::new(vec![access(1, 20), member, aggregate])
                    .with_names(Some(vec![named(1, "default"), named(20, "USERS")])),
            )
            .await
            .expect("switch VLANs");
        admin
            .vlans
            .record_observation(ms, &VlanSnapshot::new(vec![access(1, 30)]))
            .await
            .expect("MS VLANs");

        let credential = pgtest::credential(pool, "meraki-key", "meraki_api").await;
        let org = admin
            .meraki_orgs
            .create("123456", "Acme", "https://api.meraki.com", credential)
            .await
            .expect("create org");
        for (node, serial, product) in [
            (ms, "Q2XX-AAAA-0001", "switch"),
            (mx, "Q2XX-AAAA-0002", "appliance"),
        ] {
            sqlx::query(
                "INSERT INTO meraki_devices (node_id, org_id, serial, network_id, product_type) \
                 VALUES ($1, $2, $3, 'N_1', $4)",
            )
            .bind(node)
            .bind(org)
            .bind(serial)
            .bind(product)
            .execute(pool)
            .await
            .expect("meraki binding");
        }
        sqlx::query(
            "INSERT INTO meraki_org_networks (org_id, network_id, lan_vlans) VALUES ($1, 'N_1', $2)",
        )
        .bind(org)
        .bind(json!([{
            "id": 30, "name": "VOICE", "subnet": "203.0.113.0/24", "appliance_ip": "203.0.113.1"
        }]))
        .execute(pool)
        .await
        .expect("meraki network");

        // A scoped caller's view of a node comes from the alert engine's configuration, which a
        // live core loads on its own. Without it every node is invisible to a scoped caller, and
        // the scope test below would pass whatever the handler did.
        let meta = [(switch, mine), (ms, mine), (mx, theirs), (bare, mine)]
            .into_iter()
            .map(|(node, group)| {
                (
                    yagra_common::NodeId::from(node),
                    crate::alerts::NodeMeta {
                        folder_group: Some(group),
                        folder_chain: vec![group],
                        ..crate::alerts::NodeMeta::default()
                    },
                )
            })
            .collect();
        st.alerts
            .set_config(crate::alerts::AlertConfig::new(Vec::new(), meta));
        Fleet {
            st,
            mine,
            theirs,
            switch,
            ms,
            mx,
            bare,
        }
    }

    /// Every node of `/nodes/{read}`, `limit` at a time, with how many pages it took.
    async fn read_all(st: &ApiState, tok: &str, read: &str, limit: u32) -> (Vec<Value>, usize) {
        let mut nodes = Vec::new();
        let mut cursor = String::new();
        for page_no in 1..10 {
            let path = format!("/api/v1/nodes/{read}?limit={limit}{cursor}");
            let (status, page) = send(st, "GET", &path, tok, None).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            nodes.extend(page["nodes"].as_array().expect("nodes").iter().cloned());
            match page["next_cursor"].as_str() {
                Some(c) => cursor = format!("&cursor={c}"),
                None => return (nodes, page_no),
            }
        }
        panic!("the cursor never ran out");
    }

    fn of(nodes: &[Value], id: Uuid) -> &Value {
        nodes
            .iter()
            .find(|n| n["id"] == id.to_string())
            .unwrap_or_else(|| panic!("{id} missing from {nodes:?}"))
    }

    /// Each node's answer is the one its own endpoint gives — compared against that endpoint, not
    /// a literal — and the fixture really has something to disagree about.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_fleet_reads_agree_with_each_nodes_own(pool: sqlx::PgPool) {
        let f = fleet(&pool).await;
        let tok = token(&f.st, yagra_common::Role::Viewer);
        let (ports, _) = read_all(&f.st, &tok, "interfaces", 200).await;
        let (vlans, _) = read_all(&f.st, &tok, "vlans", 200).await;
        for id in [f.switch, f.ms, f.mx, f.bare] {
            let own = |read: &str| format!("/api/v1/nodes/{id}/{read}");
            let (_, own_vlans) = send(&f.st, "GET", &own("vlans"), &tok, None).await;
            assert_eq!(of(&vlans, id)["vlans"], own_vlans, "VLANs of {id}");

            let (_, own_ports) = send(&f.st, "GET", &own("interfaces"), &tok, None).await;
            let own_ports = own_ports.as_array().expect("a list");
            let bulk = of(&ports, id)["interfaces"].as_array().expect("interfaces");
            assert_eq!(bulk.len(), own_ports.len(), "ports of {id}");
            for (b, o) in bulk.iter().zip(own_ports) {
                for (field, value) in b.as_object().expect("a row") {
                    assert_eq!(Some(value), o.get(field), "{field} of {id}: {b} / {o}");
                }
            }
        }

        let sw = of(&ports, f.switch);
        assert_eq!(sw["name"], "sw-01");
        assert_eq!(sw["interfaces"][1]["vlan"]["lag"]["name"], "Po1", "{sw}");
        assert_eq!(
            sw["interfaces"][3]["addresses"].as_array().map(Vec::len),
            Some(2),
            "{sw}"
        );
        let users = &of(&vlans, f.switch)["vlans"][1];
        assert_eq!(users["name"], "USERS");
        assert_eq!(users["gateway"]["if_name"], "Vl20", "{users}");
        let voice = &of(&vlans, f.ms)["vlans"][0];
        assert_eq!(voice["name"], "VOICE");
        assert_eq!(voice["gateway"]["node_id"], f.mx.to_string(), "{voice}");
        // A node nothing was read from is listed, empty, rather than missing.
        assert_eq!(of(&ports, f.bare)["interfaces"], json!([]));
        assert_eq!(of(&vlans, f.bare)["vlans"], json!([]));
    }

    /// Every node arrives once, in id order, and a last page that is exactly full says it is last.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_fleet_reads_page_to_the_end(pool: sqlx::PgPool) {
        let f = fleet(&pool).await;
        let tok = token(&f.st, yagra_common::Role::Viewer);
        let mut want = [f.switch, f.ms, f.mx, f.bare];
        want.sort_unstable();
        let want: Vec<String> = want.iter().map(Uuid::to_string).collect();
        for read in READS {
            let (nodes, pages) = read_all(&f.st, &tok, read, 2).await;
            let ids: Vec<&str> = nodes.iter().filter_map(|n| n["id"].as_str()).collect();
            assert_eq!(ids, want, "{read}");
            assert_eq!(
                pages, 2,
                "{read}: 4 nodes in pages of 2, with no empty third"
            );
        }
    }

    /// A folder-scoped caller reads only the nodes in those folders, and a Meraki switch does not
    /// name an MX the caller cannot see as its gateway.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_fleet_reads_stay_inside_the_callers_folders(pool: sqlx::PgPool) {
        let f = fleet(&pool).await;
        let narrow = scoped_token(&f.st, &[f.mine]);
        for read in READS {
            let (nodes, _) = read_all(&f.st, &narrow, read, 200).await;
            assert_eq!(nodes.len(), 3, "{read}: {nodes:?}");
            assert!(
                !json!(nodes).to_string().contains(&f.mx.to_string()),
                "{read} names a node outside the caller's folders: {nodes:?}"
            );
        }
        // The same switch does name it once the MX's folder is in scope, so the line above is the
        // scope's doing.
        let both = scoped_token(&f.st, &[f.mine, f.theirs]);
        let (nodes, _) = read_all(&f.st, &both, "vlans", 200).await;
        assert_eq!(
            of(&nodes, f.ms)["vlans"][0]["gateway"]["node_id"],
            f.mx.to_string()
        );
    }

    /// Both are View reads: no token, no answer.
    #[tokio::test]
    async fn the_fleet_reads_refuse_an_anonymous_caller() {
        let st = crate::api::tests_support::private_state();
        for read in READS {
            let path = format!("/api/v1/nodes/{read}");
            let (status, _) = send(&st, "GET", &path, "", None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{read}");
        }
    }
}
