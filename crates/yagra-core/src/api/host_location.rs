// SPDX-License-Identifier: AGPL-3.0-only
//! Which switch port a host is behind, from its IP or MAC address (ADR-303):
//! `GET /api/v1/host-location`, and the MCP `locate_host` tool.
//!
//! Every switch on the way to a host has its MAC address, so the stored tables answer with many
//! ports and one of them is right. [`rank`] picks it, and it is pure:
//!
//! 1. a port leading to another switch - LLDP or CDP says so, on it or on a member of the bundle it
//!    is - loses to any that does not;
//! 2. then a sighting in the latest read beats one that is gone;
//! 3. then the port with fewest addresses behind it wins, which is what decides where no neighbour
//!    protocol runs;
//! 4. then the latest.
//!
//! When every port leads to a switch the best of them is still given, marked `uplink`: the host is
//! beyond a switch Yagra does not read, and that port is as close as it can be placed.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireView, Scoped};
use super::scope::NodeScope;
use super::ApiState;
use crate::discover::fdb::{ArpSighting, PortSighting};
use axum::{extract::Query, routing::get, Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use uuid::Uuid;
use yagra_common::{Neighbor, NeighborCapability, NeighborSet, VlanSnapshot};

/// The most MAC addresses one IP address is followed to: a reused address has several over a week.
const MAX_HOSTS: usize = 8;
/// The most ports listed beside the answer. `other_ports_total` counts them all.
const MAX_OTHER_PORTS: usize = 20;
/// The most IP addresses listed for one MAC address.
const MAX_IPS: usize = 16;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(locate_host))]
pub(super) struct Doc;

/// Merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/v1/host-location", get(locate_host))
}

/// What to look for.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub(crate) struct HostLocationQuery {
    /// A whole IP address (v4 or v6), or a whole MAC address in any of the usual spellings:
    /// `00:00:5e:00:53:25`, `00-00-5e-00-53-25`, `0000.5e00.5325`, `00005e005325`.
    #[serde(default)]
    address: String,
}

/// One switch port a host was seen on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct HostPort {
    pub(crate) node_id: Uuid,
    pub(crate) node_name: String,
    pub(crate) ifindex: i64,
    /// `null` when the interface list has no name for this port.
    pub(crate) if_name: Option<String>,
    pub(crate) if_alias: Option<String>,
    /// The VLANs the address was learned in on this port. Empty when the switch did not say.
    pub(crate) vlans: Vec<i32>,
    /// Whether the switch's latest read still had it.
    pub(crate) current: bool,
    /// When it was last in the switch's table, to the nearest read.
    pub(crate) seen_at: DateTime<Utc>,
    /// The port leads to another switch, so the host is beyond it rather than on it.
    pub(crate) uplink: bool,
}

/// One host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct LocatedHost {
    pub(crate) mac: String,
    /// The IP addresses monitored routers resolved to this MAC address: the ones a latest read still
    /// has first, then by when they were seen. At most 16.
    pub(crate) ips: Vec<String>,
    /// The port it is behind. `null` when no switch's stored table has it.
    pub(crate) port: Option<HostPort>,
    /// The other ports it was seen on, most likely first. At most 20.
    pub(crate) other_ports: Vec<HostPort>,
    /// How many other ports there are.
    pub(crate) other_ports_total: usize,
}

/// How much was searched. What tells "not there" from "never read".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct HostSearchCoverage {
    /// Nodes whose MAC address table is stored.
    pub(crate) fdb_nodes: i64,
    /// Those of them whose last read was cut short.
    pub(crate) fdb_partial: i64,
    /// Nodes whose ARP cache is stored. Only a search by IP address needs one.
    pub(crate) arp_nodes: i64,
    /// Those of them whose last read was cut short.
    pub(crate) arp_partial: i64,
}

/// Where a host is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct HostLocation {
    /// At most 8. Empty when nothing stored has the address; `coverage` says how much that is worth.
    pub(crate) hosts: Vec<LocatedHost>,
    pub(crate) coverage: HostSearchCoverage,
}

/// Find the switch port a host is behind, from its IP or MAC address.
///
/// Reads what the ARP and MAC address table walks stored; nothing is asked of a device. Only nodes
/// the caller may see are searched, routers and switches alike.
#[utoipa::path(
    get, path = "/api/v1/host-location", tag = "discovery",
    params(HostLocationQuery),
    responses(
        (status = 200, description = "The hosts with that address and the port each is behind", body = HostLocation),
        (status = 400, description = "Not a whole IP or MAC address (`invalid_address`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn locate_host(
    _guard: RequireView,
    Scoped(scope): Scoped,
    admin: Admin,
    Query(q): Query<HostLocationQuery>,
) -> ApiResult<Json<HostLocation>> {
    Ok(Json(locate(&admin, &scope, &q.address).await?))
}

/// The search itself - the seam both surfaces call.
pub(crate) async fn locate(
    admin: &super::AdminState,
    scope: &NodeScope,
    address: &str,
) -> ApiResult<HostLocation> {
    let address = address.trim();
    let wanted = if let Ok(ip) = address.parse::<IpAddr>() {
        // `::ffff:192.0.2.1` is how some tools write the IPv4 address the tables hold.
        Wanted::Ip(ip.to_canonical())
    } else if let Some(mac) =
        yagra_common::mac::parse_typed_mac(address).and_then(|m| yagra_common::render_mac(&m))
    {
        Wanted::Mac(mac)
    } else {
        return Err(ApiError::bad_request(
            "invalid_address",
            "address must be a whole IP address or MAC address",
        ));
    };
    find(admin, scope.group_filter(), wanted)
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "locate host", "failed to find the host"))
}

enum Wanted {
    Ip(IpAddr),
    Mac(String),
}

async fn find(
    admin: &super::AdminState,
    groups: Option<&[Uuid]>,
    wanted: Wanted,
) -> anyhow::Result<HostLocation> {
    let coverage = admin.locations.coverage(groups).await?;
    let macs: Vec<String> = match &wanted {
        Wanted::Ip(ip) => holders(admin.locations.macs_of_ip(*ip, groups).await?)
            .into_iter()
            .take(MAX_HOSTS)
            .map(|s| s.mac)
            .collect(),
        Wanted::Mac(mac) => vec![mac.clone()],
    };
    let mut hosts = Vec::with_capacity(macs.len());
    for mac in macs {
        let ips = admin.locations.ips_of_mac(&mac, groups).await?;
        let sightings = admin.locations.ports_of(&mac, groups).await?;
        if ips.is_empty() && sightings.is_empty() {
            continue;
        }
        let mut ports = ranked_ports(admin, sightings).await?.into_iter();
        let port = ports.next();
        let other_ports_total = ports.len();
        hosts.push(LocatedHost {
            mac,
            ips: ips.into_iter().take(MAX_IPS).map(|s| s.ip).collect(),
            port,
            other_ports: ports.take(MAX_OTHER_PORTS).collect(),
            other_ports_total,
        });
    }
    Ok(HostLocation {
        hosts,
        coverage: HostSearchCoverage {
            fdb_nodes: coverage.fdb_nodes,
            fdb_partial: coverage.fdb_partial,
            arp_nodes: coverage.arp_nodes,
            arp_partial: coverage.arp_partial,
        },
    })
}

/// Who holds an IP address: the pairs a latest read still has, or every stored one when none does.
/// An address given to another host leaves its former holder's pair behind for a week, and that
/// host may still be plugged in - under another address, on a port that is not the answer.
fn holders(pairs: Vec<ArpSighting>) -> Vec<ArpSighting> {
    let held = pairs.iter().any(|p| p.current);
    pairs.into_iter().filter(|p| p.current || !held).collect()
}

/// Read what [`rank`] needs to know about these ports, and rank them.
async fn ranked_ports(
    admin: &super::AdminState,
    sightings: Vec<PortSighting>,
) -> anyhow::Result<Vec<HostPort>> {
    let mut ports = by_port(sightings);
    if ports.is_empty() {
        return Ok(ports);
    }
    let mut nodes: Vec<Uuid> = ports.iter().map(|p| p.node_id).collect();
    nodes.sort_unstable();
    nodes.dedup();
    let keys: Vec<(Uuid, i64)> = ports.iter().map(|p| (p.node_id, p.ifindex)).collect();
    let (neighbors, vlans, addresses) = tokio::try_join!(
        admin.neighbors.current_for(&nodes),
        admin.vlans.current_for(&nodes),
        admin.locations.addresses_on(&keys),
    )?;
    let vlans: HashMap<Uuid, VlanSnapshot> = vlans.into_iter().collect();
    let members: Vec<(Uuid, i64)> = keys
        .iter()
        .flat_map(|(node, ifindex)| {
            members_of(vlans.get(node), *ifindex)
                .into_iter()
                .map(move |m| (*node, m))
        })
        .collect();
    let member_names = admin.locations.port_names(&members).await?;
    for p in &mut ports {
        let Some(set) = neighbors.get(&p.node_id) else {
            continue;
        };
        let mut lines = vec![(p.ifindex, p.if_name.clone())];
        for m in members_of(vlans.get(&p.node_id), p.ifindex) {
            lines.push((m, member_names.get(&(p.node_id, m)).cloned()));
        }
        p.uplink = leads_to_a_switch(set, &lines);
    }
    rank(&mut ports, &addresses);
    Ok(ports)
}

/// The physical ports bundled into `ifindex`, where the VLAN walk recorded any.
fn members_of(vlans: Option<&VlanSnapshot>, ifindex: i64) -> Vec<i64> {
    vlans
        .into_iter()
        .flat_map(|s| &s.ports)
        .filter(|p| p.lag_ifindex.map(i64::from) == Some(ifindex))
        .map(|p| i64::from(p.ifindex))
        .collect()
}

/// One row per port: an address learned in several VLANs on one port is one place.
fn by_port(sightings: Vec<PortSighting>) -> Vec<HostPort> {
    let mut out: BTreeMap<(Uuid, i64), HostPort> = BTreeMap::new();
    for s in sightings {
        let vlan = (s.vlan > 0).then_some(s.vlan);
        match out.entry((s.node_id, s.ifindex)) {
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(HostPort {
                    node_id: s.node_id,
                    node_name: s.node_name,
                    ifindex: s.ifindex,
                    if_name: s.if_name,
                    if_alias: s.if_alias.filter(|a| !a.is_empty()),
                    vlans: vlan.into_iter().collect(),
                    current: s.current,
                    seen_at: s.seen_at,
                    uplink: false,
                });
            }
            std::collections::btree_map::Entry::Occupied(mut e) => {
                let p = e.get_mut();
                // A VLAN it has left is not where it is.
                if s.current && !p.current {
                    p.vlans.clear();
                }
                if s.current || !p.current {
                    p.vlans.extend(vlan);
                    p.vlans.sort_unstable();
                    p.vlans.dedup();
                    p.seen_at = p.seen_at.max(s.seen_at);
                }
                p.current |= s.current;
            }
        }
    }
    out.into_values().collect()
}

/// Whether a neighbour on any of these `(ifIndex, name)` ports is a switch or a router.
fn leads_to_a_switch(set: &NeighborSet, lines: &[(i64, Option<String>)]) -> bool {
    set.neighbors.iter().filter(|n| is_network(n)).any(|n| {
        lines.iter().any(|(ifindex, name)| {
            n.local_ifindex.map(i64::from) == Some(*ifindex)
                || name
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(n.local_port.trim()))
        })
    })
}

/// A phone and an access point bridge too, and a host behind one is where that port says it is.
fn is_network(n: &Neighbor) -> bool {
    let has = |c| n.capabilities.contains(&c);
    (has(NeighborCapability::Switch)
        || has(NeighborCapability::Bridge)
        || has(NeighborCapability::Router))
        && !(has(NeighborCapability::Phone)
            || has(NeighborCapability::Host)
            || has(NeighborCapability::WlanAp))
}

/// Most likely first - the module doc says why in this order.
fn rank(ports: &mut [HostPort], addresses: &HashMap<(Uuid, i64), i64>) {
    ports.sort_by_key(|p| {
        (
            p.uplink,
            !p.current,
            addresses.get(&(p.node_id, p.ifindex)).copied().unwrap_or(0),
            std::cmp::Reverse(p.seen_at),
            p.node_id,
            p.ifindex,
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests_support::{live_state, private_state, send, token};
    use axum::http::StatusCode;
    use yagra_base::pgtest;
    use yagra_common::{ArpHost, ArpHosts, FdbEntry, FdbSnapshot, Role};

    const HOST: &str = "00:00:5e:00:53:25";

    fn port(n: u128, ifindex: i64) -> HostPort {
        HostPort {
            node_id: Uuid::from_u128(n),
            node_name: format!("sw-{n:02}"),
            ifindex,
            if_name: None,
            if_alias: None,
            vlans: vec![],
            current: true,
            seen_at: DateTime::from_timestamp(1_000, 0).unwrap(),
            uplink: false,
        }
    }

    fn neighbor(caps: &[&str]) -> Neighbor {
        serde_json::from_value(serde_json::json!({
            "proto": "lldp", "local_port": "Gi1/0/1", "remote_chassis": "sw-09",
            "remote_port": "1", "capabilities": caps,
        }))
        .unwrap()
    }

    #[test]
    fn an_uplink_loses_then_a_gone_row_then_the_crowded_port() {
        let first = |ports: &mut Vec<HostPort>, counts: &[(u128, i64, i64)]| {
            let counts = counts
                .iter()
                .map(|(n, i, c)| ((Uuid::from_u128(*n), *i), *c))
                .collect();
            rank(ports, &counts);
            ports[0].node_name.clone()
        };
        let mut up = port(1, 1);
        up.uplink = true;
        assert_eq!(
            first(&mut vec![up, port(2, 1)], &[(1, 1, 1), (2, 1, 9)]),
            "sw-02"
        );
        let mut gone = port(1, 1);
        gone.current = false;
        assert_eq!(first(&mut vec![gone, port(2, 1)], &[(2, 1, 40)]), "sw-02");
        assert_eq!(
            first(&mut vec![port(1, 1), port(2, 1)], &[(1, 1, 300), (2, 1, 1)]),
            "sw-02"
        );
    }

    #[test]
    fn a_switch_neighbour_makes_an_uplink_and_a_phone_or_ap_does_not() {
        let set = |caps: &[&str]| NeighborSet {
            neighbors: vec![neighbor(caps)],
            ..NeighborSet::default()
        };
        let here = [(1, Some("gi1/0/1".to_owned()))];
        assert!(leads_to_a_switch(&set(&["bridge", "router"]), &here));
        assert!(!leads_to_a_switch(&set(&["bridge", "phone"]), &here));
        assert!(!leads_to_a_switch(&set(&["bridge", "wlan_ap"]), &here));
        assert!(!leads_to_a_switch(&set(&[]), &here), "it did not say");
        // A bundle: the neighbour is on a member, the address on the aggregate.
        let bundle = [
            (500, Some("Po1".to_owned())),
            (1, Some("Gi1/0/1".to_owned())),
        ];
        assert!(leads_to_a_switch(&set(&["switch"]), &bundle));
        assert!(!leads_to_a_switch(&set(&["switch"]), &bundle[..1]));
    }

    #[test]
    fn two_vlans_on_one_port_are_one_place_and_a_left_vlan_is_not_listed() {
        let s = |vlan, current| PortSighting {
            node_id: Uuid::nil(),
            node_name: "sw-01".into(),
            ifindex: 5,
            vlan,
            if_name: None,
            if_alias: Some(String::new()),
            current,
            seen_at: DateTime::from_timestamp(i64::from(vlan), 0).unwrap(),
        };
        let got = by_port(vec![s(30, false), s(20, true), s(10, true), s(0, true)]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].vlans, [10, 20]);
        assert!(got[0].current && got[0].if_alias.is_none());
    }

    #[test]
    fn an_address_given_to_another_host_is_not_answered_with_its_former_holder() {
        let pair = |mac: &str, current| ArpSighting {
            ip: "192.0.2.25".into(),
            mac: mac.into(),
            current,
            seen_at: Utc::now(),
        };
        let macs = |pairs| -> Vec<String> { holders(pairs).into_iter().map(|p| p.mac).collect() };
        assert_eq!(
            macs(vec![pair("a", true), pair("b", true), pair("old", false)]),
            ["a", "b"]
        );
        assert_eq!(
            macs(vec![pair("old", false), pair("older", false)]).len(),
            2
        );
    }

    #[tokio::test]
    async fn an_anonymous_caller_is_refused_first() {
        let (status, _) = send(
            &private_state(),
            "GET",
            "/api/v1/host-location?address=192.0.2.25",
            "",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    /// The whole path: an IP address through ARP to a MAC address to the access port, past the
    /// uplink that also has it - and nothing of it for a caller who cannot see those nodes.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_ip_address_leads_to_the_access_port_and_never_out_of_scope(pool: sqlx::PgPool) {
        let state = live_state(pool.clone()).await;
        let admin = state.admin.as_ref().expect("live");
        let (site_a, site_b) = (
            pgtest::group(&pool, "site-a").await,
            pgtest::group(&pool, "site-b").await,
        );
        let core = pgtest::node(&pool, "core-01", 1, Some(site_a)).await;
        let access = pgtest::node(&pool, "sw-01", 2, Some(site_b)).await;
        let fdb = |ifindex, vlan| {
            FdbSnapshot::new(
                vec![FdbEntry {
                    mac: HOST.into(),
                    vlan: Some(vlan),
                    ifindex,
                }],
                false,
            )
        };
        let hosts = ArpHosts {
            hosts: vec![ArpHost {
                ip: "192.0.2.25".parse().unwrap(),
                mac: HOST.into(),
            }],
            truncated: true,
        };
        admin
            .locations
            .record_arp(core, &hosts, Utc::now())
            .await
            .expect("arp");
        admin
            .locations
            .record_fdb(core, &fdb(1, 20), Utc::now())
            .await
            .expect("core");
        admin
            .locations
            .record_fdb(access, &fdb(12, 20), Utc::now())
            .await
            .expect("access");
        let mut n = neighbor(&["switch"]);
        n.local_ifindex = Some(1);
        let set = NeighborSet {
            neighbors: vec![n],
            ..NeighborSet::default()
        };
        admin
            .neighbors
            .record_observation(core, &set)
            .await
            .expect("lldp");

        for address in ["192.0.2.25", "::ffff:192.0.2.25", "0000.5e00.5325"] {
            let got = locate(admin, &NodeScope::All, address)
                .await
                .expect("found");
            assert_eq!(got.hosts.len(), 1, "{address}");
            let h = &got.hosts[0];
            assert_eq!(
                (h.mac.as_str(), h.ips.as_slice()),
                (HOST, &["192.0.2.25".to_owned()][..])
            );
            let p = h.port.as_ref().expect("a port");
            assert_eq!(
                (p.node_name.as_str(), p.ifindex, p.uplink),
                ("sw-01", 12, false)
            );
            assert_eq!(p.vlans, [20]);
            assert_eq!(h.other_ports_total, 1);
            assert!(h.other_ports[0].uplink);
            assert_eq!((got.coverage.fdb_nodes, got.coverage.arp_partial), (2, 1));
        }

        let only = |g: Uuid| {
            NodeScope::Groups(std::sync::Arc::new(crate::api::scope::ScopeSet {
                visible: vec![g],
                breadcrumb: vec![],
            }))
        };
        // site-b has no router: the ARP entry it cannot see must not resolve the address for it.
        let b = locate(admin, &only(site_b), "192.0.2.25")
            .await
            .expect("ok");
        assert!(b.hosts.is_empty());
        assert_eq!((b.coverage.fdb_nodes, b.coverage.arp_nodes), (1, 0));
        // site-a sees only its own uplink, and is told that is what it is.
        let a = locate(admin, &only(site_a), HOST).await.expect("ok");
        assert_eq!(a.hosts[0].other_ports_total, 0);
        assert!(a.hosts[0].port.as_ref().expect("a port").uplink);
        let none = locate(admin, &NodeScope::sees_nothing(), HOST)
            .await
            .expect("ok");
        assert!(none.hosts.is_empty() && none.coverage.fdb_nodes == 0);

        let viewer = token(&state, Role::Viewer);
        let (status, body) = send(
            &state,
            "GET",
            "/api/v1/host-location?address=192.0.2",
            &viewer,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_address");
    }
}
