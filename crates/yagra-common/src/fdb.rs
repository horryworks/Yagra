// SPDX-License-Identifier: AGPL-3.0-only
//! Where a host is plugged in: a switch's MAC address table, and the address-to-MAC pairs a router
//! holds (ADR-303).
//!
//! The two answer one question together. A router's ARP cache turns an IP into a MAC; a switch's
//! forwarding table (FDB) turns the MAC into a port. Neither is ever a TSDB label: both are sized by
//! the network, not by the device.
//!
//! Every read is bounded twice - rows ([`MAX_FDB_ROWS`]) for memory and the bus, and seconds
//! ([`FDB_WALK_BUDGET_SECS`]) for the device - and a read that hit either bound says so in
//! `truncated`. A caller must never turn "not in a truncated table" into "not there".

use serde::{Deserialize, Serialize};
use std::net::IpAddr;

use crate::arp::ArpEntry;

/// The most MAC entries one node may publish. Worst case about 0.8 MiB on the wire, which has to
/// stay under the bus's 1 MiB message limit (a test holds it there).
pub const MAX_FDB_ROWS: usize = 16_384;

/// How long one node's MAC-table read may take, in seconds, over all its tables.
///
/// Below the 60 seconds a one-minute check waits behind another job for the same device: a longer
/// read would cost that device its ordinary polls.
pub const FDB_WALK_BUDGET_SECS: u64 = 45;

/// Which tables a device keeps its MAC addresses in, decided by core from the node's vendor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FdbDialect {
    /// BRIDGE-MIB once per VLAN, each VLAN addressed as `community@vlan`. SNMP v2c only: v3 needs a
    /// context name, which Yagra does not send.
    Cisco,
    /// HUAWEI-L2MAM-MIB first (its value is the `ifIndex` itself), then the standard tables.
    Huawei,
    /// Q-BRIDGE-MIB, then BRIDGE-MIB.
    Standard,
    /// A dialect a newer core knows and this build does not. Nothing is walked.
    #[serde(other)]
    Unknown,
}

impl FdbDialect {
    /// The dialect for a node's recorded vendor. A device with no vendor, or one with no tables of
    /// its own here, is read through the standard ones.
    #[must_use]
    pub fn for_vendor(vendor: Option<&str>) -> Self {
        let v = vendor.unwrap_or_default().trim().to_ascii_lowercase();
        if v.starts_with("cisco") {
            Self::Cisco
        } else if v.starts_with("huawei") {
            Self::Huawei
        } else {
            Self::Standard
        }
    }
}

/// One MAC address on one port. The field names are one letter on the wire because a full table is
/// sixteen thousand of them in one message.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FdbEntry {
    /// Lowercase colon-separated hex.
    #[serde(rename = "m")]
    pub mac: String,
    /// The VLAN it was learned in, when the table says.
    #[serde(rename = "v", default, skip_serializing_if = "Option::is_none")]
    pub vlan: Option<u16>,
    /// The port, as an `ifIndex`.
    #[serde(rename = "i")]
    pub ifindex: u32,
}

/// One node's MAC address table as one read saw it.
///
/// An empty, whole snapshot is an observation ("this device has learned nothing"); a read that
/// failed sends no snapshot at all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FdbSnapshot {
    #[serde(default)]
    pub entries: Vec<FdbEntry>,
    /// Part of the table was not read.
    #[serde(default)]
    pub truncated: bool,
}

impl FdbSnapshot {
    /// Sort, drop repeats and hold to [`MAX_FDB_ROWS`].
    #[must_use]
    pub fn new(mut entries: Vec<FdbEntry>, truncated: bool) -> Self {
        entries.sort();
        entries.dedup();
        let over = entries.len() > MAX_FDB_ROWS;
        entries.truncate(MAX_FDB_ROWS);
        Self {
            entries,
            truncated: truncated || over,
        }
    }
}

/// One IP address and the MAC a router resolved it to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ArpHost {
    pub ip: IpAddr,
    #[serde(rename = "m")]
    pub mac: String,
}

/// Every resolved address one ARP walk read, for finding a host by its IP.
///
/// Beside [`crate::ArpSummary`], not in place of it: that one is a 512-entry sample feeding endpoint
/// discovery, and a host missing from a sample is exactly what a search must not report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArpHosts {
    #[serde(default)]
    pub hosts: Vec<ArpHost>,
    /// The walk stopped at its row budget.
    #[serde(default)]
    pub truncated: bool,
}

impl ArpHosts {
    /// Keep the resolved, host-naming entries. Bounded by the walk itself
    /// ([`crate::MAX_ARP_WALK_ROWS`]), and held to it again here.
    #[must_use]
    pub fn from_entries(entries: &[ArpEntry], walk_truncated: bool) -> Self {
        let mut hosts: Vec<ArpHost> = entries
            .iter()
            .filter(|e| e.is_discoverable())
            .filter_map(|e| {
                Some(ArpHost {
                    ip: e.ip,
                    mac: e.mac.clone()?,
                })
            })
            .collect();
        hosts.sort();
        hosts.dedup();
        let over = hosts.len() > crate::MAX_ARP_WALK_ROWS;
        hosts.truncate(crate::MAX_ARP_WALK_ROWS);
        Self {
            hosts,
            truncated: walk_truncated || over,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: u32, ifindex: u32) -> FdbEntry {
        let b = n.to_be_bytes();
        FdbEntry {
            mac: format!("00:00:{:02x}:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2], b[3]),
            vlan: Some(4094),
            ifindex,
        }
    }

    #[test]
    fn the_dialect_is_the_recorded_vendor_and_everyone_else_reads_the_standard_tables() {
        assert_eq!(FdbDialect::for_vendor(Some(" Cisco ")), FdbDialect::Cisco);
        assert_eq!(FdbDialect::for_vendor(Some("Huawei")), FdbDialect::Huawei);
        assert_eq!(
            FdbDialect::for_vendor(Some("Juniper")),
            FdbDialect::Standard
        );
        assert_eq!(FdbDialect::for_vendor(None), FdbDialect::Standard);
        let newer: FdbDialect = serde_json::from_str(r#""context_per_vlan""#).unwrap();
        assert_eq!(newer, FdbDialect::Unknown);
    }

    #[test]
    fn a_full_table_fits_one_bus_message() {
        let full: Vec<FdbEntry> = (0..u32::try_from(MAX_FDB_ROWS + 5).unwrap())
            .map(|n| entry(n, u32::MAX))
            .collect();
        let snap = FdbSnapshot::new(full, false);
        assert_eq!(snap.entries.len(), MAX_FDB_ROWS);
        assert!(snap.truncated, "a table over the cap says so");
        let bytes = serde_json::to_vec(&snap).unwrap().len();
        // 1 MiB is the broker's default limit; the rest of the result needs some of it.
        assert!(bytes < 900 * 1024, "{bytes} bytes");
    }

    #[test]
    fn repeats_collapse_and_a_mac_on_two_ports_stays_two_facts() {
        let snap = FdbSnapshot::new(vec![entry(1, 5), entry(1, 5), entry(1, 6)], false);
        assert_eq!(snap.entries.len(), 2);
        assert!(!snap.truncated);
    }

    #[test]
    fn arp_hosts_keep_only_resolved_hosts_and_every_mac_of_an_address() {
        let e = |ip: &str, mac: Option<&str>| ArpEntry {
            ifindex: 1,
            ip: ip.parse().unwrap(),
            mac: mac.map(str::to_owned),
        };
        let got = ArpHosts::from_entries(
            &[
                e("192.0.2.9", Some("00:00:5e:00:53:02")),
                e("192.0.2.9", Some("00:00:5e:00:53:01")),
                e("192.0.2.10", None),
                e("fe80::1", Some("00:00:5e:00:53:03")),
                e("2001:db8::1", Some("00:00:5e:00:53:04")),
            ],
            true,
        );
        let ips: Vec<String> = got.hosts.iter().map(|h| h.ip.to_string()).collect();
        assert_eq!(ips, ["192.0.2.9", "192.0.2.9", "2001:db8::1"]);
        assert!(got.truncated);
    }

    #[test]
    fn an_older_senders_snapshot_and_a_newer_senders_fields_both_decode() {
        let s: FdbSnapshot =
            serde_json::from_str(r#"{"entries":[{"m":"00:00:5e:00:53:01","i":7}],"x":1}"#).unwrap();
        assert_eq!(s.entries[0].vlan, None);
        assert!(!s.truncated);
        assert_eq!(
            serde_json::from_str::<ArpHosts>("{}").unwrap(),
            ArpHosts::default()
        );
    }
}
