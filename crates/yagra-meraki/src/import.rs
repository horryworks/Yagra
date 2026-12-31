// SPDX-License-Identifier: AGPL-3.0-only
//! Which Meraki devices become nodes on their own, and what every import has to find out about a
//! device before [`crate::MerakiOrgRepo::import_devices`] may write it (ADR-164 Inc.4).
//!
//! Two callers reach the one writer: the operator picking devices on the organization's page, and
//! the inventory sync picking them itself. They differ in **which devices they pick** and must not
//! differ in anything else, so everything after the pick lives here, once:
//! - [`ImportResolver::filings`] — where a device goes. The IP-range match is PostgreSQL's
//!   (`GroupRepo::match_address_prefixes`), the fold and the plan are pure
//!   ([`yagra_base::device_import::filing`]); this only strings them together. The organization's device list
//!   calls it as well, to say where a device *would* go, so the page cannot promise one folder and
//!   the import use another.
//! - [`ImportResolver::resolve`] — the profile, the name a nameless device goes by, the filing.
//!
//! [`pick_automatic`] is the sync's half of the pick, and it is pure: the three conditions of
//! ADR-164 decision 5 are read off [`MerakiDeviceState::New`], which already means "listed, seen online,
//! never a node here", plus the network's watch flag and the organization's cap.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use uuid::Uuid;

use crate::inventory::{takes_lan_from_vlans, DeviceRecord, MerakiDeviceState};
use crate::MerakiImportDevice;
use yagra_base::device_import::filing::{addresses_in_a_range, file_addresses, Filing};
use yagra_base::groups::GroupRepo;
use yagra_base::repo::NodeRepo;

/// One device somebody — an operator or the sync — picked for import, before anything about it has
/// been resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportCandidate {
    pub serial: String,
    pub name: String,
    pub model: Option<String>,
    pub product_type: String,
    pub network_id: String,
    /// The network's name, when it is known. Names the folder a device falls back to.
    pub network_name: Option<String>,
    pub lan_ip: Option<IpAddr>,
}

impl From<&DeviceRecord> for ImportCandidate {
    fn from(d: &DeviceRecord) -> Self {
        Self {
            serial: d.serial.clone(),
            name: d.name.clone(),
            model: d.model.clone(),
            product_type: d.product_type.clone(),
            network_id: d.network_id.clone(),
            network_name: d.network_name.clone(),
            lan_ip: d.lan_ip,
        }
    }
}

/// What the sync picked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AutoPick {
    pub chosen: Vec<ImportCandidate>,
    /// Access points and switches that were not picked because Meraki reports no
    /// address for them yet (decision 41). Logged, so a wait is told apart from an import that is
    /// not working.
    pub address_pending: u32,
}

/// The devices the sync imports on its own (ADR-164 decision 5). Pure.
///
/// A device qualifies when all three hold: Meraki lists it and has reported it online at least once
/// and it has never been a node here — which is exactly [`MerakiDeviceState::New`] — and its network
/// is one the organization watches.
/// - *Never online* keeps out the spares still in their boxes: the Dashboard lists them, and each
///   would raise a node-down alert the moment it became a node.
/// - *Never a node here* keeps out a device an operator deleted. Putting it back is theirs to do,
///   from the organization's page.
///
/// An MX whose network's LAN side has not been read yet ([`DeviceRecord::lan_pending`]) **waits**:
/// its address, and so its folder, is not known, and an import files a node once and never moves it
/// (decision 6, decision 28). The sync that reads its network imports it.
///
/// `mx_ready` is false when this sync's LAN reads were cut short (ADR-164 decision 31): a time limit,
/// 429s that outlasted the retries or a refused key stopped them before every network they meant to
/// read had been asked. Then **no** MX is picked — not only the ones whose network is still unread —
/// because an address reused by a network the reads never reached is not known to be reused yet,
/// and an MX filed by that address is filed for good. A network
/// whose own read failed does not make this false: it was asked, and only its MX waits
/// (`lan_pending`). That is what keeps one unreadable network from holding up every MX of the
/// organization — the reason increment 15 gave for not waiting at all.
///
/// An access point or switch with no address yet ([`DeviceRecord::address_pending`], decision 41)
/// waits the same way and for the same reason: listed online a sync before its `lanIp` arrives, it
/// would be filed under its network's folder by no address, and never moved. There
/// is no time limit, so a mesh repeater — which never reports an address — is never picked; it is imported by hand. Only while `file_by_prefix` is on: with it
/// off every device goes under its network's folder whatever its address, so there is nothing to
/// wait for.
#[must_use]
pub fn pick_automatic(devices: &[DeviceRecord], mx_ready: bool, file_by_prefix: bool) -> AutoPick {
    let waits = |d: &DeviceRecord| file_by_prefix && d.address_pending();
    let qualifying: Vec<&DeviceRecord> = devices
        .iter()
        .filter(|d| d.state == MerakiDeviceState::New && d.network_monitored && !d.lan_pending)
        .collect();
    AutoPick {
        address_pending: u32::try_from(qualifying.iter().filter(|d| waits(d)).count())
            .unwrap_or(u32::MAX),
        chosen: qualifying
            .into_iter()
            .filter(|d| !waits(d) && (mx_ready || !takes_lan_from_vlans(&d.product_type)))
            .map(ImportCandidate::from)
            .collect(),
    }
}

/// Candidates with everything the writer needs, and whether there was anything to match against.
pub struct ResolvedImport {
    pub devices: Vec<MerakiImportDevice>,
    /// Whether any folder carries an IP range at all. False means an "unmatched" says nothing about
    /// the device: there was nothing for its address to match.
    pub ranges_configured: bool,
}

/// Resolves picked devices into what the writer takes. One per process, shared by the API and the
/// sync.
pub struct ImportResolver {
    groups: Arc<GroupRepo>,
    repo: Arc<NodeRepo>,
}

impl ImportResolver {
    #[must_use]
    pub fn new(groups: Arc<GroupRepo>, repo: Arc<NodeRepo>) -> Self {
        Self { groups, repo }
    }

    /// One [`Filing`] per address, in order, and whether any folder has an IP range.
    ///
    /// The rule is [`file_addresses`]'s.
    ///
    /// Unscoped on purpose: every caller has already refused a folder-scoped account (the API), or
    /// is the system itself (the sync), so there is no scope to narrow by.
    pub async fn filings(
        &self,
        addresses: &[Option<IpAddr>],
        file_by_prefix: bool,
    ) -> anyhow::Result<(Vec<Filing>, bool)> {
        file_addresses(&self.groups, addresses, file_by_prefix).await
    }

    /// Which of `addresses` lie inside some folder's IP range — what picks an MX's address out of
    /// its VLANs (decision 28). One statement for all of them, the one [`Self::filings`] asks.
    ///
    /// 🚨 **A failed read is an error, never "none of them".** An empty answer makes every MX take
    /// its lowest VLAN, and the next sync that reads the ranges moves them back: a database hiccup
    /// would rewrite hundreds of node addresses twice.
    pub async fn in_a_range(
        &self,
        addresses: &[IpAddr],
    ) -> anyhow::Result<std::collections::HashSet<IpAddr>> {
        addresses_in_a_range(&self.groups, addresses).await
    }

    /// Resolve each candidate's filing, profile and display name.
    pub async fn resolve(
        &self,
        candidates: Vec<ImportCandidate>,
        file_by_prefix: bool,
    ) -> anyhow::Result<ResolvedImport> {
        let addresses: Vec<Option<IpAddr>> = candidates.iter().map(|c| c.lan_ip).collect();
        let (filings, ranges_configured) = self.filings(&addresses, file_by_prefix).await?;

        // One lookup per product type, not per device: a batch names a handful of types and may
        // name a thousand devices, most of which the writer will skip as already imported.
        let mut profiles: HashMap<String, Option<Uuid>> = HashMap::new();
        let mut devices = Vec::with_capacity(candidates.len());
        for (c, filing) in candidates.into_iter().zip(filings) {
            let profile_id = match profiles.get(&c.product_type) {
                Some(known) => *known,
                None => {
                    let found = self.profile_for(&c.product_type).await;
                    profiles.insert(c.product_type.clone(), found);
                    found
                }
            };
            // A device with no name is identified by its serial, which is always present. The rule is
            // `node_name_for`'s and not written here: the sync recognises a later rename by
            // comparing a node's name with what this produced (ADR-164 decision 14).
            let name = crate::inventory::node_name_for(&c.name, &c.serial);
            let network_name = c
                .network_name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| c.network_id.clone());
            devices.push(MerakiImportDevice {
                serial: c.serial,
                name,
                model: c.model,
                product_type: c.product_type,
                network_id: c.network_id,
                network_name,
                lan_ip: c.lan_ip,
                profile_id,
                filing,
            });
        }
        Ok(ResolvedImport {
            devices,
            ranges_configured,
        })
    }

    /// The profile a Meraki device of this product type is monitored with: the built-in Meraki-API
    /// profile for the type, else its category's profile, so an unrecognized product type still gets
    /// monitored rather than nothing. A failed read is `None` — the node is created without a
    /// profile and an operator can set one; refusing the import over it would be the worse trade.
    async fn profile_for(&self, product_type: &str) -> Option<Uuid> {
        let by_name = match yagra_common::api_profile_name_for_product_type(product_type) {
            Some(name) => self.repo.profile_id_for_name(name).await.unwrap_or(None),
            None => None,
        };
        match by_name {
            Some(p) => Some(p),
            None => self
                .repo
                .profile_id_for_category(
                    yagra_common::category_for_product_type(product_type).as_str(),
                )
                .await
                .unwrap_or(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;

    fn record(serial: &str, state: MerakiDeviceState, network_monitored: bool) -> DeviceRecord {
        let has_node = matches!(
            state,
            MerakiDeviceState::Monitored | MerakiDeviceState::Missing
        );
        DeviceRecord {
            serial: serial.into(),
            name: format!("dev-{serial}"),
            model: Some("MR46".into()),
            product_type: "wireless".into(),
            network_id: "N_1".into(),
            network_name: Some("HQ".into()),
            network_monitored,
            lan_ip: Some("10.0.0.7".parse().expect("ip")),
            lan_pending: false,
            state,
            node_id: has_node.then(|| Uuid::from_u128(1)),
            node_group_id: None,
            first_seen_at: DateTime::from_timestamp(1_800_000_000, 0).expect("in range"),
            missing_since: None,
            ha_role: None,
        }
    }

    fn serials(pick: &AutoPick) -> Vec<&str> {
        pick.chosen.iter().map(|c| c.serial.as_str()).collect()
    }

    /// ADR-164 decision 5, every condition in both directions: each device below differs from the one
    /// that qualifies in exactly one fact.
    #[test]
    fn only_a_new_device_in_a_watched_network_is_picked() {
        use MerakiDeviceState as S;
        let devices = [
            record("QUALIFIES", S::New, true),
            record("unwatched-network", S::New, false),
            record("never-online", S::NeverOnline, true),
            record("deleted-here", S::Deleted, true),
            record("already-a-node", S::Monitored, true),
            record("node-gone-from-meraki", S::Missing, true),
        ];
        let pick = pick_automatic(&devices, true, true);
        assert_eq!(serials(&pick), ["QUALIFIES"]);
    }

    /// The name orders the pick and decides nothing else: two devices Meraki calls the same thing
    /// both qualify.
    #[test]
    fn two_devices_with_the_same_name_are_both_picked() {
        let named = |serial: &str| DeviceRecord {
            name: "branch-gw".into(),
            ..record(serial, MerakiDeviceState::New, true)
        };
        let devices = [named("Q3-1"), named("Q3-2")];
        let pick = pick_automatic(&devices, true, true);
        assert_eq!(serials(&pick), ["Q3-1", "Q3-2"]);
    }

    /// ADR-164 decision 28: an MX whose network's LAN side has not been read yet has no address, and an
    /// import would file it by none and never move it. It waits, and
    /// nothing else does.
    #[test]
    fn an_mx_waiting_for_its_network_holds_nothing_else_up() {
        use MerakiDeviceState as S;
        let mut waiting = record("mx-unread", S::New, true);
        waiting.product_type = "appliance".into();
        waiting.lan_ip = None;
        waiting.lan_pending = true;
        let devices = [
            waiting,
            record("ap-1", S::New, true),
            record("ap-2", S::New, true),
        ];
        assert_eq!(
            serials(&pick_automatic(&devices, true, true)),
            ["ap-1", "ap-2"]
        );

        let mut read = devices.clone();
        read[0].lan_pending = false;
        let after = pick_automatic(&read, true, true);
        assert_eq!(serials(&after), ["mx-unread", "ap-1", "ap-2"]);
    }

    /// ADR-164 decision 31: a sync whose LAN reads were cut short picks no MX at all — even one whose
    /// own network was read, since a network the reads never reached may reuse its address — while
    /// switches and access points, whose address is their own `lanIp`, go in as usual.
    #[test]
    fn reads_cut_short_hold_every_mx_and_nothing_else() {
        use MerakiDeviceState as S;
        let mut mx = record("mx-read", S::New, true);
        mx.product_type = "appliance".into();
        let devices = [
            mx,
            record("ap-1", S::New, true),
            record("ap-2", S::New, true),
        ];

        let cut = pick_automatic(&devices, false, true);
        assert_eq!(serials(&cut), ["ap-1", "ap-2"]);

        let whole = pick_automatic(&devices, true, true);
        assert_eq!(serials(&whole), ["mx-read", "ap-1", "ap-2"]);
    }

    /// ADR-164 decision 41: an access point or switch listed online before Meraki reports its
    /// address waits rather than being filed under its network's folder by no
    /// address and never moved. The next sync, with the address, imports it.
    #[test]
    fn an_ap_or_switch_with_no_address_yet_waits_and_goes_in_once_it_has_one() {
        use MerakiDeviceState as S;
        let mut ap = record("ap-new", S::New, true);
        ap.lan_ip = None;
        let mut switch = record("sw-new", S::New, true);
        switch.product_type = "Switch".into();
        switch.lan_ip = None;
        let devices = [ap, switch, record("ap-wired", S::New, true)];

        let pick = pick_automatic(&devices, true, true);
        assert_eq!(serials(&pick), ["ap-wired"]);
        assert_eq!(pick.address_pending, 2);

        let mut listed = devices.clone();
        listed[0].lan_ip = Some("10.0.0.8".parse().expect("ip"));
        listed[1].lan_ip = Some("10.0.0.9".parse().expect("ip"));
        let after = pick_automatic(&listed, true, true);
        assert_eq!(serials(&after), ["ap-new", "sw-new", "ap-wired"]);
        assert_eq!(after.address_pending, 0);
    }

    /// Only access points and switches wait (decision 41): a sensor never has an address, so waiting
    /// would keep it out for good, and a camera is unchanged. And with filing by IP range off there
    /// is nothing to wait for — every device goes under its network's folder anyway.
    #[test]
    fn only_aps_and_switches_wait_and_only_while_filing_by_range() {
        use MerakiDeviceState as S;
        let addressless = |serial: &str, product_type: &str| {
            let mut d = record(serial, S::New, true);
            d.product_type = product_type.into();
            d.lan_ip = None;
            d
        };
        let devices = [
            addressless("ap", "wireless"),
            addressless("cam", "camera"),
            addressless("mt", "sensor"),
        ];
        let on = pick_automatic(&devices, true, true);
        assert_eq!(serials(&on), ["cam", "mt"]);
        assert_eq!(on.address_pending, 1);

        let off = pick_automatic(&devices, true, false);
        assert_eq!(serials(&off), ["ap", "cam", "mt"]);
        assert_eq!(off.address_pending, 0);
    }
}
