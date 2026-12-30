// SPDX-License-Identifier: AGPL-3.0-only
//! Turn walked MAC-address-table rows into entries (ADR-303).
//!
//! Pure: rows in, entries out. The conversation - which tables, in what order, under what deadline -
//! is `worker/adjacency.rs`. Three things every reader here has to get right:
//!
//! * **The MAC address is in the row index**, as six sub-identifiers, never in the value.
//! * **The value is a bridge port, not an `ifIndex`**, in both standard tables. The two numberings
//!   often look alike, so a missing translation would be a plausible, wrong port: an entry whose
//!   bridge port is not in the map is dropped.
//! * **Q-BRIDGE indexes by filtering database, not by VLAN.** On many switches the two numbers are
//!   equal and on some they are not (Junos answers 262144), so the VLAN is only named when the device
//!   says which one the database serves.

use std::collections::BTreeMap;

use yagra_common::{render_mac, FdbEntry, VLAN_MAX, VLAN_MIN};
use yagra_transport::{SnmpInstanceRow, SnmpValue};

use crate::vlans::{column, ints, vlan_arc, BRIDGE_PORT_IFINDEX, CISCO_VTP_VLAN_STATE};

/// BRIDGE-MIB `dot1dTpFdbPort`, indexed by the MAC address.
pub(crate) const BRIDGE_FDB_PORT: &str = "1.3.6.1.2.1.17.4.3.1.2";
/// Q-BRIDGE-MIB `dot1qTpFdbPort`, indexed `(dot1qFdbId, MAC address)`.
pub(crate) const QBRIDGE_FDB_PORT: &str = "1.3.6.1.2.1.17.7.1.2.2.1.2";
/// Q-BRIDGE-MIB `dot1qVlanFdbId`, indexed `(time mark, VLAN)`: the filtering database of each VLAN.
pub(crate) const QBRIDGE_VLAN_FDB_ID: &str = "1.3.6.1.2.1.17.7.1.4.2.1.3";
/// HUAWEI-L2MAM-MIB's dynamic MAC table, indexed `(MAC address, VLAN, VSI name)`; the value is the
/// outgoing port's `ifIndex`. YunShan and VRP both answer it, and some VRP releases leave the
/// standard tables empty beside it.
pub(crate) const HW_FDB_IFINDEX: &str = "1.3.6.1.4.1.2011.5.25.42.2.1.3.1.4";

/// `bridge port -> ifIndex`.
pub(crate) fn port_map(rows: &[SnmpInstanceRow]) -> BTreeMap<u32, u32> {
    ints(rows, BRIDGE_PORT_IFINDEX)
        .into_iter()
        .filter_map(|(port, ifindex)| Some((port, positive(ifindex)?)))
        .collect()
}

/// A Catalyst's operational ethernet VLANs. 1002-1005 are the FDDI and Token Ring defaults, which no
/// port can be in.
pub(crate) fn cisco_vlans(rows: &[SnmpInstanceRow]) -> Vec<u16> {
    let mut ids: Vec<u16> = column(rows, CISCO_VTP_VLAN_STATE)
        .into_iter()
        .filter(|(_, v)| matches!(v, SnmpValue::Int(1)))
        .filter_map(|(inst, _)| vlan_arc(&inst))
        .filter(|id| !(1002..=1005).contains(id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// BRIDGE-MIB entries. `vlan` is the one the table was asked for, when it was asked for one.
pub(crate) fn bridge(
    rows: &[SnmpInstanceRow],
    ports: &BTreeMap<u32, u32>,
    vlan: Option<u16>,
) -> Vec<FdbEntry> {
    entries(rows, BRIDGE_FDB_PORT)
        .filter_map(|(inst, port)| {
            Some(FdbEntry {
                mac: station(inst)?,
                vlan,
                ifindex: *ports.get(&port)?,
            })
        })
        .collect()
}

/// Q-BRIDGE entries. `vlan_ids` are the [`QBRIDGE_VLAN_FDB_ID`] rows, or none when not read.
pub(crate) fn qbridge(
    rows: &[SnmpInstanceRow],
    ports: &BTreeMap<u32, u32>,
    vlan_ids: &[SnmpInstanceRow],
) -> Vec<FdbEntry> {
    // A database several VLANs share names none of them.
    let mut vlan_of: BTreeMap<u32, Option<u16>> = BTreeMap::new();
    for (inst, id) in entries(vlan_ids, QBRIDGE_VLAN_FDB_ID) {
        if let Some(vlan) = vlan_arc(inst) {
            vlan_of
                .entry(id)
                .and_modify(|v| {
                    if *v != Some(vlan) {
                        *v = None;
                    }
                })
                .or_insert(Some(vlan));
        }
    }
    entries(rows, QBRIDGE_FDB_PORT)
        .filter_map(|(inst, port)| {
            let [id, mac @ ..] = inst else { return None };
            Some(FdbEntry {
                mac: station(mac)?,
                vlan: vlan_of.get(id).copied().flatten(),
                ifindex: *ports.get(&port)?,
            })
        })
        .collect()
}

/// Huawei's own table. The index goes on after the VLAN with a VSI name, which is not read.
pub(crate) fn huawei(rows: &[SnmpInstanceRow]) -> Vec<FdbEntry> {
    entries(rows, HW_FDB_IFINDEX)
        .filter_map(|(inst, ifindex)| {
            let vlan = u16::try_from(*inst.get(6)?).ok()?;
            Some(FdbEntry {
                mac: station(inst.get(..6)?)?,
                vlan: (VLAN_MIN..=VLAN_MAX).contains(&vlan).then_some(vlan),
                ifindex,
            })
        })
        .collect()
}

/// One column's rows as `(instance, positive value)`. A bridge port of 0 means the switch knows the
/// address but not where it was learned, which places nothing.
fn entries<'a>(
    rows: &'a [SnmpInstanceRow],
    base: &'a str,
) -> impl Iterator<Item = (&'a [u32], u32)> {
    rows.iter()
        .filter(move |r| r.oid_base == base)
        .filter_map(|r| match r.value {
            SnmpValue::Int(n) => Some((r.instance.as_slice(), positive(n)?)),
            SnmpValue::Bytes(_) | SnmpValue::Oid(_) => None,
        })
}

fn positive(n: i64) -> Option<u32> {
    u32::try_from(n).ok().filter(|n| *n > 0)
}

/// Six index arcs as a MAC address that can belong to one host: group addresses (the low bit of the
/// first octet, broadcast included) and all zeros are not one.
fn station(arcs: &[u32]) -> Option<String> {
    let bytes: Vec<u8> = arcs
        .iter()
        .map(|a| u8::try_from(*a).ok())
        .collect::<Option<_>>()?;
    let first = *bytes.first()?;
    if first & 1 == 1 || bytes.iter().all(|b| *b == 0) {
        return None;
    }
    render_mac(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(base: &str, instance: &[u32], value: i64) -> SnmpInstanceRow {
        SnmpInstanceRow {
            oid_base: base.to_owned(),
            instance: instance.to_vec(),
            value: SnmpValue::Int(value),
        }
    }

    fn ports() -> BTreeMap<u32, u32> {
        port_map(&[
            row(BRIDGE_PORT_IFINDEX, &[1], 10_101),
            row(BRIDGE_PORT_IFINDEX, &[962], 962),
            row(BRIDGE_PORT_IFINDEX, &[9], 0),
        ])
    }

    #[test]
    fn a_bridge_port_becomes_its_interface_and_an_unknown_one_is_dropped() {
        let got = bridge(
            &[
                row(BRIDGE_FDB_PORT, &[0, 0, 0x5e, 0, 0x53, 1], 1),
                row(BRIDGE_FDB_PORT, &[0, 0, 0x5e, 0, 0x53, 2], 2),
                row(BRIDGE_FDB_PORT, &[0, 0, 0x5e, 0, 0x53, 3], 0),
                row(BRIDGE_FDB_PORT, &[0, 0, 0x5e, 0, 0x53, 4], 9),
            ],
            &ports(),
            Some(20),
        );
        assert_eq!(
            got,
            [FdbEntry {
                mac: "00:00:5e:00:53:01".into(),
                vlan: Some(20),
                ifindex: 10_101
            }]
        );
    }

    #[test]
    fn group_addresses_and_malformed_indexes_are_not_hosts() {
        let got = bridge(
            &[
                row(BRIDGE_FDB_PORT, &[255; 6], 1),
                row(BRIDGE_FDB_PORT, &[1, 0, 0x5e, 0, 0, 1], 1),
                row(BRIDGE_FDB_PORT, &[0; 6], 1),
                row(BRIDGE_FDB_PORT, &[0, 0, 0x5e, 0, 0x53], 1),
                row(BRIDGE_FDB_PORT, &[0, 0, 0x5e, 0, 0x53, 256], 1),
                row(BRIDGE_FDB_PORT, &[], 1),
            ],
            &ports(),
            None,
        );
        assert!(got.is_empty(), "{got:?}");
    }

    /// Junos numbers its databases 262144 and up; ProVision's own numbers happen to look like VLANs.
    /// Only what the device says maps a database to a VLAN is believed.
    #[test]
    fn a_filtering_database_is_a_vlan_only_when_the_device_says_so() {
        let fdb = |id| row(QBRIDGE_FDB_PORT, &[id, 0, 0, 0x5e, 0, 0x53, 1], 962);
        let vlan = |id, v| row(QBRIDGE_VLAN_FDB_ID, &[0, v], id);
        let one = |rows: &[SnmpInstanceRow], ids: &[SnmpInstanceRow]| {
            qbridge(rows, &ports(), ids)[0].vlan
        };
        assert_eq!(one(&[fdb(13)], &[]), None);
        assert_eq!(one(&[fdb(13)], &[vlan(13, 130)]), Some(130));
        assert_eq!(one(&[fdb(262_144)], &[vlan(262_144, 7)]), Some(7));
        assert_eq!(
            one(&[fdb(1)], &[vlan(1, 10), vlan(1, 20)]),
            None,
            "a shared database names no VLAN"
        );
    }

    #[test]
    fn a_huawei_row_carries_its_vlan_and_its_interface_itself() {
        let got = huawei(&[
            row(HW_FDB_IFINDEX, &[0, 0, 0x5e, 0, 0x53, 1, 30, 1, 48], 5),
            // Learned in a VSI rather than a VLAN.
            row(HW_FDB_IFINDEX, &[0, 0, 0x5e, 0, 0x53, 2, 0, 2, 118, 49], 6),
            row(HW_FDB_IFINDEX, &[0, 0, 0x5e, 0, 0x53], 7),
        ]);
        let seen: Vec<_> = got.iter().map(|e| (e.vlan, e.ifindex)).collect();
        assert_eq!(seen, [(Some(30), 5), (None, 6)]);
    }

    #[test]
    fn a_catalyst_is_asked_about_its_running_ethernet_vlans_only() {
        let v = |id, state| row(CISCO_VTP_VLAN_STATE, &[1, id], state);
        let got = cisco_vlans(&[
            v(20, 1),
            v(1, 1),
            v(30, 2),
            v(1002, 1),
            v(1005, 1),
            v(1006, 1),
        ]);
        assert_eq!(got, [1, 20, 1006]);
    }
}
