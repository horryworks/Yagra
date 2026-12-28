// SPDX-License-Identifier: AGPL-3.0-only
//! Wireless LAN controllers and the access points behind them (ADR-064).
//!
//! One controller walk answers for every AP it manages, so the vocabulary here is shared by three
//! programs that must agree without talking: the poller that walks the controller, core that stores
//! the inventory and decides which controller owns an AP, and — later — the Meraki adapter, whose
//! "controller" is a Dashboard network rather than an SNMP agent (ADR-064 revision R1).
//!
//! Three decisions shape the module, and each is written down once, here:
//!
//! 1. **An AP is identified by its MAC and nothing else** ([`ap_id`], ADR-064 decision 8b). A controller
//!    that fails over to its HA peer reports the same AP, and that AP must stay the same node —
//!    otherwise its history, alerts and thresholds split in two at every switchover.
//! 2. **A controller's statement about an AP is one of three things** ([`WlanApState`]). Vendors
//!    have a dozen run states; what the rest of the system needs is whether *this* controller is
//!    serving the AP, standing by for it, or reports it as not working. An HA standby answers
//!    `Backup` for every AP its peer serves, **with CPU, memory and radio values of 0** — measured
//!    on the PoC's AC6508 pair — so a `Backup` observation must never become a sample.
//! 3. **The inventory crosses the bus bounded** ([`MAX_APS_PER_CONTROLLER_HARD`]). Past the cap the
//!    list is truncated and says where, rather than growing a message toward NATS's payload limit.
//!
//! Device-supplied strings (names, serials, models) are untrusted: they are cleaned with the same
//! function the row-name walk uses ([`crate::row_names::sanitize_row_name`]) on the poller, and
//! again by core on receipt.

use crate::row_names::sanitize_row_name;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use uuid::Uuid;

/// Did the controller's AP walk get every column it asked for (1) or not (0) — the one sample a
/// controller result carries, and the only thing that shows the AP data has stopped arriving
/// (ADR-064 decision 9b: a walk that is not complete publishes no inventory at all).
pub const METRIC_WLAN_AP_WALK_COMPLETE: &str = "wlan_ap_walk_complete";

/// An AP node's liveness: 1 while the controller serving it reports it in service, 0 while the
/// controller answering for it reports it down (ADR-064). The liveness metric of
/// [`crate::NodeKind::WirelessAp`].
pub const METRIC_WLAN_AP_UP: &str = "wlan_ap_up";
/// Wireless clients online through an AP, as the controller serving it reports.
pub const METRIC_WLAN_AP_CLIENT_COUNT: &str = "wlan_ap_client_count";
/// How many SSIDs an AP is broadcasting: enabled, and on air on at least one of its radios
/// (ADR-168 decision 2). Only a Meraki MR publishes it today — `wireless/ssids/statuses/byDevice`, read
/// every twenty minutes — and only while the AP's radios are measured at all (decision 4): the
/// Dashboard keeps answering a stopped AP's last configuration as broadcasting.
pub const METRIC_WLAN_AP_SSID_COUNT: &str = "wlan_ap_ssid_count";
/// An AP's CPU in use, percent, as its controller reports.
pub const METRIC_WLAN_AP_CPU_PCT: &str = "wlan_ap_cpu_pct";
/// An AP's memory in use, percent, as its controller reports.
pub const METRIC_WLAN_AP_MEM_PCT: &str = "wlan_ap_mem_pct";
/// An AP's operating temperature, °C, as its controller reports. Absent for an AP with no sensor.
///
/// ⚠️ **Most APs have no such sensor.** Measured on the PoC's AC6508: 36 of 38 answered the
/// `255` placeholder and only 2 a reading. The die temperature the same APs do report is
/// [`METRIC_WLAN_AP_CPU_TEMP_C`], and the two are **different sensors** — never fold one into the
/// other (ADR-064 Inc.E).
pub const METRIC_WLAN_AP_TEMP_C: &str = "wlan_ap_temp_c";
/// An AP's CPU die temperature, °C, as its controller reports (`hwWlanApCpuTemperature`).
///
/// The reading most AirEngine APs actually have: 30 of the PoC's 38 answered 55–69 °C, and the 8
/// that answered the `255` placeholder were exactly the 8 that were down. Sibling of
/// [`METRIC_WLAN_AP_TEMP_C`], not a replacement for it.
pub const METRIC_WLAN_AP_CPU_TEMP_C: &str = "wlan_ap_cpu_temp_c";
/// An AP's power supply state as its controller reports it, as the MIB's own enumeration —
/// `1` normal, `2` insufficient, `3` limited, `4` invalid (`hwWlanAPPowerSupplyState`).
///
/// ⚠️ Published only for an AP the controller is serving, so `4` (what a down AP answers) never
/// reaches the TSDB — a down AP is said by `wlan_ap_up`, not by a power state.
/// ⚠️ **`2` and `3` have never been observed.** Every measured AP answered `1` or `4`, so the two
/// interesting values rest on the MIB's wording alone (ADR-064 Inc.E).
pub const METRIC_WLAN_AP_POWER_STATE: &str = "wlan_ap_power_state";
/// Whether an AP that is meant to have a fixed address is working from another one: `1` when it is,
/// `0` when it is not (ADR-064 Inc.I). Judged by [`ap_address_changed`]; computed by core, which
/// alone remembers the last static address of an AP that no longer has one.
///
/// A Cisco AP that cannot join its controller from its static address restarts as a DHCP client. It
/// then serves clients as before, so nothing else Yagra reads says anything happened.
pub const METRIC_WLAN_AP_ADDRESS_CHANGED: &str = "wlan_ap_address_changed";

/// How many SSIDs the controller is broadcasting — the one node-level number the SSID walk adds.
///
/// Published only when the walk read every column, because a partial row count is a wrong answer
/// rather than a missing one (the per-SSID rows are each independent and are published either way).
pub const METRIC_WLAN_CONTROLLER_SSID_COUNT: &str = "wlan_controller_ssid_count";
/// Did the controller's SSID walk get every column it asked for (1) or not (0).
pub const METRIC_WLAN_SSID_WALK_COMPLETE: &str = "wlan_ssid_walk_complete";

/// Clients online on one SSID, summed over the bands the controller answered for.
///
/// One series per SSID on the **controller** node, keyed by [`ssid_row_key`]; the SSID's name is
/// joined at read time out of `entity_row_names` and is never a series label (ADR-011/ADR-143).
pub const METRIC_WLAN_SSID_CLIENTS: &str = "wlan_ssid_clients";
/// Clients online on one SSID over 2.4 GHz.
pub const METRIC_WLAN_SSID_CLIENTS_2G4: &str = "wlan_ssid_clients_2g4";
/// Clients online on one SSID over 5 GHz.
pub const METRIC_WLAN_SSID_CLIENTS_5G: &str = "wlan_ssid_clients_5g";
/// Clients online on one SSID over 6 GHz.
pub const METRIC_WLAN_SSID_CLIENTS_6G: &str = "wlan_ssid_clients_6g";
/// How many access points are broadcasting one SSID.
pub const METRIC_WLAN_SSID_AP_COUNT: &str = "wlan_ssid_ap_count";
/// Bytes received on one SSID's air interface, as a raw counter (ADR-012).
pub const METRIC_WLAN_SSID_IN_OCTETS: &str = "wlan_ssid_in_octets";
/// Bytes sent on one SSID's air interface, as a raw counter (ADR-012).
pub const METRIC_WLAN_SSID_OUT_OCTETS: &str = "wlan_ssid_out_octets";

/// Every metric the SSID walk publishes per SSID, gauges first.
///
/// Read by the catalogue ledger and by the reader that decides a metric's dimension, so neither can
/// come to hold a different idea of which names are rows of this table.
pub const WLAN_SSID_ROW_METRICS: [&str; 7] = [
    METRIC_WLAN_SSID_CLIENTS,
    METRIC_WLAN_SSID_CLIENTS_2G4,
    METRIC_WLAN_SSID_CLIENTS_5G,
    METRIC_WLAN_SSID_CLIENTS_6G,
    METRIC_WLAN_SSID_AP_COUNT,
    METRIC_WLAN_SSID_IN_OCTETS,
    METRIC_WLAN_SSID_OUT_OCTETS,
];

/// The metrics a WLAN collection item names that are **one number for the controller**, not rows.
///
/// 🚨 `dimension_of_item` cannot answer from [`crate::CollectionKind::Wlan`] alone any more: the AP
/// and SSID templates both carry that kind, and one publishes a node-level flag while the other
/// publishes a row per SSID. This list is what tells them apart, and it is read by the API edge and
/// by the catalogue generator so the screen and `/mcp` cannot disagree about which it is.
///
/// ⚠️ **A new controller-wide name on a WLAN template belongs here, and nothing else says so.** Left
/// out, it is reported as `entity` — "read the node-wide max across table rows" — for a value that
/// has no rows. A test in `collection.rs` checks every WLAN item is in exactly one of this list,
/// [`WLAN_SSID_ROW_METRICS`] and [`WLAN_RADIO_METRICS`].
pub const WLAN_NODE_LEVEL_METRICS: [&str; 10] = [
    METRIC_WLAN_AP_WALK_COMPLETE,
    METRIC_WLAN_SSID_WALK_COMPLETE,
    METRIC_WLAN_CONTROLLER_SSID_COUNT,
    METRIC_WLAN_CONTROLLER_APS_JOINED,
    METRIC_WLAN_CONTROLLER_CLIENTS,
    METRIC_WLAN_CONTROLLER_APS_MISSING,
    METRIC_WLAN_CONTROLLER_CLIENTS_2G4,
    METRIC_WLAN_CONTROLLER_CLIENTS_5G,
    METRIC_WLAN_CONTROLLER_CLIENTS_6G,
    METRIC_WLAN_CONTROLLER_AP_CAPACITY,
];

/// How many of the APs this controller is responsible for are not associated to it right now
/// (ADR-064 Inc.F, F10 — the user's "alert when the count falls below the most APs the WLC has held").
///
/// "Responsible for" is: imported as a node, and this controller the last to say it served the AP.
/// Not a high-water mark — that would keep counting an AP moved to another controller or retired —
/// and not "every AP it ever listed": an operator retires an AP by deleting its node.
///
/// Computed by core, which alone knows which APs are imported and who serves each, and published
/// only for a table read whose absences count ([`WlanInventory::absence_is_evidence`]), so it and the
/// per-AP liveness always say the same thing.
pub const METRIC_WLAN_CONTROLLER_APS_MISSING: &str = "wlan_controller_aps_missing";

/// Access points joined to the controller right now. A Huawei AC answers it from a scalar of its
/// own; a Cisco controller has no scalar both AireOS and the 9800 answer, so its walk counts the
/// associated rows of its AP table instead (ADR-064 Inc.F, F8). Either way one number per controller.
pub const METRIC_WLAN_CONTROLLER_APS_JOINED: &str = "wlan_controller_aps_joined";
/// Wireless clients online through the controller. Huawei: a scalar. Cisco: the sum of its SSID
/// table's client counts **over every WLAN row, named or not**, published only when that walk heard
/// every column out (ADR-064 Inc.F, F8, and Inc.H, H2).
pub const METRIC_WLAN_CONTROLLER_CLIENTS: &str = "wlan_controller_clients";
/// Wireless clients online through the controller over 2.4 GHz. Huawei: a scalar of its own. Cisco:
/// the sum of every radio's client count in that band, from the radio walk (ADR-064 Inc.H, H4) —
/// radios whose band could not be decided are left out, so the three bands need not add up to
/// [`METRIC_WLAN_CONTROLLER_CLIENTS`].
pub const METRIC_WLAN_CONTROLLER_CLIENTS_2G4: &str = "wlan_controller_clients_2g4";
/// Wireless clients online through the controller over 5 GHz. See
/// [`METRIC_WLAN_CONTROLLER_CLIENTS_2G4`].
pub const METRIC_WLAN_CONTROLLER_CLIENTS_5G: &str = "wlan_controller_clients_5g";
/// Wireless clients online through the controller over 6 GHz. See
/// [`METRIC_WLAN_CONTROLLER_CLIENTS_2G4`].
pub const METRIC_WLAN_CONTROLLER_CLIENTS_6G: &str = "wlan_controller_clients_6g";
/// The most access points the controller's **platform** supports (ADR-064 Inc.H, H5) — a Cisco
/// AireOS `agentInventoryMaxNumberOfAPsSupported` or a 9800 `cLApGlobalMaxApsSupported`.
///
/// 🚨 **Not Huawei's `wlan_controller_ap_license`, and deliberately not that name** (user decision,
/// 2026-09-22): a licence is what was bought, this is what the model can hold. An AIR-CT3504 says
/// 150 whatever licences it carries. One name for both would put two different numbers in one
/// column across a fleet and let a comparison between them look meaningful.
pub const METRIC_WLAN_CONTROLLER_AP_CAPACITY: &str = "wlan_controller_ap_capacity";

/// One radio of an access point, as a slot on that AP node (ADR-064 R6/R9).
///
/// Radio metrics are **per-interface**: they are published against a slot number on the AP node,
/// the same shape a switch port has, so an interface-tier threshold rule can name one radio of
/// one AP. That is why they are declared as collection items rather than left to the check
/// ledger — `per_interface_metric_names` is built from the catalogue, and a name missing from it
/// is judged as a table row instead, where an interface rule never reaches it.
pub const METRIC_WLAN_RADIO_CLIENT_COUNT: &str = "wlan_radio_client_count";
/// How much of the radio channel is in use, percent.
pub const METRIC_WLAN_RADIO_CHANNEL_UTIL_PCT: &str = "wlan_radio_channel_util_pct";
/// How much of the radio channel is lost to interference, percent.
pub const METRIC_WLAN_RADIO_INTERFERENCE_PCT: &str = "wlan_radio_interference_pct";
/// The radio noise floor, dBm. Absent where the controller answers its invalid marker.
pub const METRIC_WLAN_RADIO_NOISE_DBM: &str = "wlan_radio_noise_dbm";
/// The average signal strength of the clients on this radio, dBm. Absent when there are none.
pub const METRIC_WLAN_RADIO_CLIENT_SIGNAL_DBM: &str = "wlan_radio_client_signal_dbm";
/// The radio actual transmit power, dBm. Absent where the controller answers its invalid marker.
pub const METRIC_WLAN_RADIO_TX_POWER_DBM: &str = "wlan_radio_tx_power_dbm";
/// The channel the radio is working on. An identifier rather than a measurement — useful as a
/// history (a radio-resource-management change shows as a step), never as a threshold.
pub const METRIC_WLAN_RADIO_CHANNEL: &str = "wlan_radio_channel";
/// How much of the radio channel is taken by energy that is not Wi-Fi (microwave ovens, Bluetooth,
/// radar), percent — part of [`METRIC_WLAN_RADIO_CHANNEL_UTIL_PCT`], never added to it.
///
/// Its own name rather than [`METRIC_WLAN_RADIO_INTERFERENCE_PCT`] (ADR-064's "Meraki MR"): a
/// Huawei controller's interference ratio counts co-channel Wi-Fi as interference, and Meraki's
/// `nonWifi` counts only what is not Wi-Fi, so one name would chart two different quantities as
/// one. Only a Meraki MR publishes it (ADR-168), so no collection template declares it and
/// [`crate::MERAKI_RADIO_METRICS`] is what makes it a per-port reading.
pub const METRIC_WLAN_RADIO_NON_WIFI_UTIL_PCT: &str = "wlan_radio_non_wifi_util_pct";

/// Every metric a radio publishes under its own name, in the order the Overview lists them.
///
/// The traffic counters and the operational status are deliberately **not** here: a radio
/// publishes those under the IF-MIB names (`if_hc_in_octets`, `if_hc_out_octets`,
/// `if_oper_status`), which are already per-interface and already have their sentences, so a
/// radio slot reads like any other port on every screen that draws one.
pub const WLAN_RADIO_METRICS: [&str; 7] = [
    METRIC_WLAN_RADIO_CLIENT_COUNT,
    METRIC_WLAN_RADIO_CHANNEL_UTIL_PCT,
    METRIC_WLAN_RADIO_INTERFERENCE_PCT,
    METRIC_WLAN_RADIO_NOISE_DBM,
    METRIC_WLAN_RADIO_CLIENT_SIGNAL_DBM,
    METRIC_WLAN_RADIO_TX_POWER_DBM,
    METRIC_WLAN_RADIO_CHANNEL,
];

/// Which band a radio is working in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WlanBand {
    /// 2.4 GHz.
    Band2G4,
    /// 5 GHz.
    Band5G,
    /// 6 GHz.
    Band6G,
}

impl WlanBand {
    /// Every band, lowest first.
    pub const ALL: [Self; 3] = [Self::Band2G4, Self::Band5G, Self::Band6G];

    /// The slot number a band starts at (ADR-064 R6): 2.4 GHz = 1, 5 GHz = 2, 6 GHz = 3.
    #[must_use]
    pub const fn slot_base(self) -> u32 {
        match self {
            Self::Band2G4 => 1,
            Self::Band5G => 2,
            Self::Band6G => 3,
        }
    }

    /// The controller-wide client total for this band (ADR-064 Inc.H, H4).
    #[must_use]
    pub const fn controller_clients_metric(self) -> &'static str {
        match self {
            Self::Band2G4 => METRIC_WLAN_CONTROLLER_CLIENTS_2G4,
            Self::Band5G => METRIC_WLAN_CONTROLLER_CLIENTS_5G,
            Self::Band6G => METRIC_WLAN_CONTROLLER_CLIENTS_6G,
        }
    }

    /// What the slot is called on screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Band2G4 => "2.4 GHz",
            Self::Band5G => "5 GHz",
            Self::Band6G => "6 GHz",
        }
    }

    /// The band a Huawei `hwWlanRadioFreqType` names — frequency2G(1)/5G(2)/6G(3).
    #[must_use]
    pub fn from_huawei(value: i64) -> Option<Self> {
        match value {
            1 => Some(Self::Band2G4),
            2 => Some(Self::Band5G),
            3 => Some(Self::Band6G),
            _ => None,
        }
    }

    /// The band the Meraki Dashboard names — `"2.4"`, `"5"`, `"6"` — on both
    /// `wireless/devices/channelUtilization/byDevice` (`byBand[].band`) and
    /// `wireless/ssids/statuses/byDevice` (`radio.band`). Measured on a real organization
    /// (2026-09-22): `"2.4"` and `"5"` only. A word this build does not know is `None` — a radio
    /// filed under a guessed band is a series under the wrong slot.
    #[must_use]
    pub fn from_meraki(word: &str) -> Option<Self> {
        match word.trim() {
            "2.4" => Some(Self::Band2G4),
            "5" => Some(Self::Band5G),
            "6" => Some(Self::Band6G),
            _ => None,
        }
    }

    /// The band of a Cisco radio, from `bsnAPIfType` and, when the type does not settle it, the
    /// working channel (`bsnAPIfPhyChannelNumber`) — ADR-064 Inc.F, F5.
    ///
    /// The type decides when it names one band: dot11b(1) — "also implies 802.11b/g" — is 2.4 GHz,
    /// dot11a(2) is 5 GHz, dot116ghz(6) is 6 GHz. Any other value falls to the channel: 1–14 is
    /// 2.4 GHz and 32–177 is 5 GHz. Measured on the PoC's AIR-AP2802I: slot 0 answers type `3`, a
    /// value the MIB does not list, on channel 6.
    ///
    /// 🚨 **dot11xor56ghz(7) is refused, channel or not.** A radio that switches between 5 and 6 GHz
    /// can sit on a 6 GHz channel whose number is also a 2.4 or 5 GHz channel number, so the channel
    /// cannot tell them apart — and a radio filed under the wrong band is a series attributed to the
    /// wrong slot, which reads as a working measurement rather than a missing one.
    #[must_use]
    pub fn from_cisco_airespace(if_type: Option<i64>, channel: Option<u32>) -> Option<Self> {
        match if_type {
            Some(1) => Some(Self::Band2G4),
            Some(2) => Some(Self::Band5G),
            Some(6) => Some(Self::Band6G),
            Some(7) => None,
            _ => match channel? {
                1..=14 => Some(Self::Band2G4),
                32..=177 => Some(Self::Band5G),
                _ => None,
            },
        }
    }
}

/// How far apart two radios of the same band sit in the slot numbering (ADR-064 R6).
///
/// A second 5 GHz radio is slot 12, a third 22. Ten rather than one so a band always owns its
/// last digit: an operator reading `12` can tell the band without a lookup, and a future band
/// cannot collide with a second radio of an existing one.
pub const WLAN_RADIO_SLOT_STRIDE: u32 = 10;

/// One radio of one AP, as one controller reported it.
///
/// Numbers the controller answered with its "no reading" marker are already `None` here — the
/// markers are a dialect fact and are dropped on the poller (ADR-064 revision R10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WlanRadioObservation {
    /// The slot this radio occupies on its AP node — its `ifindex` in every series and the row
    /// key of its `interfaces` row.
    pub slot: u32,
    /// The band it is working in.
    pub band: WlanBand,
    /// Up (`true`), down (`false`), or unknown (`None`) — the controller's own run state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up: Option<bool>,
    /// Clients online through this radio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clients: Option<u32>,
    /// The working channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u32>,
    /// Channel utilization, percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_util_pct: Option<u32>,
    /// Interference ratio, percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interference_pct: Option<u32>,
    /// Noise floor, dBm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_dbm: Option<i32>,
    /// Average client signal strength, dBm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_signal_dbm: Option<i32>,
    /// Actual transmit power, dBm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_power_dbm: Option<i32>,
    /// Bytes received on the air interface, raw (ADR-012).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_octets: Option<u64>,
    /// Bytes sent on the air interface, raw (ADR-012).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_octets: Option<u64>,
}

/// Number one AP's radios into slots, in the vendor's own radio order within each band.
///
/// 🚨 **The order within a band is the vendor's radio id, not the walk order.** A walk returns
/// rows in OID order, which happens to agree today; a dialect whose rows arrive by some other key
/// would otherwise renumber an AP's radios between polls, and a slot that moves is a series that
/// starts again and a threshold rule that stops matching.
#[must_use]
pub fn assign_radio_slots(
    mut radios: Vec<(u32, WlanRadioObservation)>,
) -> Vec<WlanRadioObservation> {
    radios.sort_by_key(|(vendor_id, r)| (r.band, *vendor_id));
    let mut nth: std::collections::BTreeMap<WlanBand, u32> = std::collections::BTreeMap::new();
    let mut out = Vec::with_capacity(radios.len());
    for (_, mut r) in radios {
        let n = nth.entry(r.band).or_default();
        r.slot = r.band.slot_base() + *n * WLAN_RADIO_SLOT_STRIDE;
        *n += 1;
        out.push(r);
    }
    out
}

/// The row key one SSID's series carry, derived from its **name**.
///
/// FNV-1a over the cleaned name, never over the index's sub-identifiers. Two reasons, and the
/// second is the one that matters later: `fold_subids` is private to `yagra-transport`, and a
/// Huawei AC indexes this table by the SSID string while Cisco's equivalent indexes it by a number
/// — so folding the index would give one SSID a different series on each dialect, and a controller
/// replaced by another vendor's would start its history again.
///
/// 🚨 **Changing this function re-keys every stored series and orphans every row name.** It is
/// pinned to literal values by a test, the same way [`ap_id`] is pinned to its MAC.
#[must_use]
pub fn ssid_row_key(name: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in name.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    // 0 is reserved: a row key of zero reads as "no row" at several edges, and one SSID in four
    // billion is not worth the ambiguity.
    if h == 0 {
        1
    } else {
        h
    }
}

/// The built-in profile an imported AP node carries (ADR-064). It attaches no template: an AP is
/// never polled itself — its controller's walk answers for it.
pub const WIRELESS_AP_PROFILE: &str = "Wireless AP (via controller)";

/// The AP cap a controller gets unless an operator sets another (ADR-064 decision 8 / revision R12).
pub const MAX_APS_PER_CONTROLLER_DEFAULT: u32 = 1024;

/// The most APs one controller result may carry, whatever an operator asks for.
///
/// Sized from the payload, not from taste — and since ADR-064 Inc.C the payload, not this number,
/// is what actually bounds a large controller.
///
/// 🚨 **Radios roughly double an observation, so the two caps no longer agree.** Measured with the
/// strings and numbers a real AC answers and the two radios a real AP reports: 1,024 APs are
/// **797 KB**, which fits [`WLAN_INVENTORY_BYTE_BUDGET`] and is the default cap
/// ([`MAX_APS_PER_CONTROLLER_DEFAULT`]); 2,048 are about 1.4 MB, which fits neither the budget nor
/// NATS's 1 MiB `max_payload` at any setting. A controller asked for both the hard cap and its
/// radios is therefore **cut, and says where** ([`WlanInventory::truncated_at`]) — the designed
/// answer, and much better than a publish silently dropped for being oversized.
///
/// ⚠️ **The default cap now has about 0.4% of the budget to spare on a Huawei controller** (a Cisco
/// one, which answers fewer readings but the static address, takes 722 KB), so a field added to
/// [`WlanApObservation`] or [`WlanRadioObservation`] spends headroom that is no longer there.
/// Re-measure rather than assume; `a_controller_result_at_the_hard_cap_fits_the_bus` in the bus
/// crate does both cases, and its realistic one is realistic about **numbers and radios** as well as
/// strings — a ten-digit temperature and three worst-case radios are not what a device sends, and
/// letting the fixture keep them hid how much of the budget each reading costs.
pub const MAX_APS_PER_CONTROLLER_HARD: u32 = 2048;

/// The longest device string kept on an observation (name, serial, model, version, group), in
/// characters. The same bound the row-name walk applies.
pub const WLAN_TEXT_MAX_CHARS: usize = crate::row_names::ROW_NAME_MAX_CHARS;

/// The most bytes of serialized observations one inventory may carry.
///
/// 🚨 **The AP count alone does not bound the message.** Measured: 2,048 observations of realistic
/// length are about 400 KB, but with every string at [`WLAN_TEXT_MAX_CHARS`] they are 1.6 MB — past
/// NATS's 1 MiB `max_payload`, and a publish that is too large is lost rather than shortened. So the
/// list is cut at whichever comes first, the count or this budget, and says where
/// ([`WlanInventory::truncated_at`]). 800 KB leaves room for the rest of the result.
pub const WLAN_INVENTORY_BYTE_BUDGET: usize = 800_000;

/// An access point's MAC address, the identity every source can produce.
///
/// Serialized as lower-case, colon-separated hex (`54:f6:e2:0a:02:80`), which is also how Meraki's
/// Dashboard API spells it, so a later Meraki adapter parses the same string into the same value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ApMac([u8; 6]);

impl ApMac {
    /// The six bytes, as given.
    #[must_use]
    pub const fn new(bytes: [u8; 6]) -> Self {
        Self(bytes)
    }

    /// The bytes.
    #[must_use]
    pub const fn bytes(self) -> [u8; 6] {
        self.0
    }

    /// From six SNMP sub-identifiers — how a MAC-indexed table spells its row (`…84.246.226.10.2.128`).
    /// `None` unless there are exactly six and each fits a byte.
    #[must_use]
    pub fn from_subids(subids: &[u32]) -> Option<Self> {
        let bytes: [u32; 6] = subids.try_into().ok()?;
        let mut out = [0u8; 6];
        for (o, b) in out.iter_mut().zip(bytes) {
            *o = u8::try_from(b).ok()?;
        }
        Some(Self(out))
    }

    /// Parse `aa:bb:cc:dd:ee:ff` or `aa-bb-cc-dd-ee-ff`, in either case. `None` for anything else.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let parts: Vec<&str> = s.trim().split([':', '-']).collect();
        if parts.len() != 6 {
            return None;
        }
        let mut out = [0u8; 6];
        for (o, p) in out.iter_mut().zip(parts) {
            if p.len() != 2 {
                return None;
            }
            *o = u8::from_str_radix(p, 16).ok()?;
        }
        Some(Self(out))
    }
}

impl fmt::Display for ApMac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

impl From<ApMac> for String {
    fn from(mac: ApMac) -> Self {
        mac.to_string()
    }
}

impl TryFrom<String> for ApMac {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::parse(&s).ok_or_else(|| format!("not a MAC address: {s:?}"))
    }
}

/// The namespace [`ap_id`] derives from. Fixed forever: changing it re-keys every AP node.
pub const WLAN_AP_NS: Uuid = Uuid::from_u128(0x5c1b_7a3e_064a_4d1e_9b2f_a9c0_0f3e_6401);

/// An access point's stable id — the identity of its node and of its inventory row (ADR-064 decision 8b).
///
/// 🚨 **Derived from the MAC alone.** Mixing the controller into the seed would give an AP a new id
/// at every HA switchover and split its history in two. Hashed over the raw bytes, so no spelling
/// of the MAC can change the answer.
#[must_use]
pub fn ap_id(mac: ApMac) -> Uuid {
    Uuid::new_v5(&WLAN_AP_NS, &mac.0)
}

/// Which vendor dialect a controller speaks, selected by the collection item's OID
/// (the [`crate::OpticalFlavor`] shape, ADR-064 decision 3).
///
/// Only dialects measured on a real controller are here. Aruba is a later increment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WlanFlavor {
    /// Huawei AC (HUAWEI-WLAN-AP-MIB) — measured on the AC6508, V200R024C00SPC100.
    Huawei,
    /// Cisco wireless LAN controller (AIRESPACE-WIRELESS-MIB) — measured on the PoC's AIR-CT3504
    /// (AireOS 8.5.140.0), and matched against the lab's Catalyst 9800 recording (IOS-XE 17.9.4),
    /// which answers the same tables with the same columns (ADR-064 Inc.F, F1). One dialect for
    /// both, named for the MIB rather than the OS.
    CiscoAirespace,
}

impl WlanFlavor {
    /// Every dialect.
    pub const ALL: [Self; 2] = [Self::Huawei, Self::CiscoAirespace];

    /// The stored and serialized token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Huawei => "huawei",
            Self::CiscoAirespace => "cisco_airespace",
        }
    }

    /// The inverse of [`Self::as_str`].
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }

    /// The entry OID of the dialect's AP table — the collection item's `oid`.
    ///
    /// Huawei: `hwWlanApEntry`, `INDEX { hwWlanApMac }`. The MAC-indexed table rather than
    /// `hwWlanIDIndexedApTable`, because its index *is* the identity and the radio table's index
    /// starts with the same six sub-identifiers (verified on the PoC), so one key runs end to end
    /// and nothing depends on AP ids being stable across an HA pair.
    ///
    /// Cisco: `bsnAPEntry`, `INDEX { bsnAPDot3MacAddress }`. Despite the name, the index is the
    /// AP's **base radio MAC** on both the AireOS controller and the 9800 recording — the same value
    /// as CISCO-LWAPP-AP-MIB's `cLApSysMacAddress`, while the Ethernet MAC is column `.33`. That
    /// index is the AP's id (F2, the user's choice): it keys every table this dialect reads, so it
    /// cannot go missing the way a column can.
    #[must_use]
    pub const fn root_oid(self) -> &'static str {
        match self {
            Self::Huawei => "1.3.6.1.4.1.2011.6.139.13.3.3.1",
            Self::CiscoAirespace => "1.3.6.1.4.1.14179.2.2.1.1",
        }
    }

    /// The entry OID of the dialect's **SSID statistics** table (ADR-064 Inc.D).
    ///
    /// Huawei: `hwWlanSsidStatisticTable`, `INDEX { hwWlanSsid }` — the index *is* the SSID name,
    /// as a length-prefixed octet string. ⚠️ The name has no readable column: `.1` is
    /// not-accessible and answered nothing on the measured AC6508, which is why the poller decodes
    /// it out of the index rather than walking for it.
    ///
    /// Cisco: `bsnDot11EssEntry`, `INDEX { bsnDot11EssIndex }` — a WLAN number, with the SSID name in
    /// column `.2`, or — on a controller that does not answer `.2`, like the lab's 9800 recording —
    /// in CISCO-LWAPP-WLAN-MIB's `cLWlanSsid`, indexed by the same WLAN number (ADR-064 Inc.H, H1).
    #[must_use]
    pub const fn ssid_root_oid(self) -> &'static str {
        match self {
            Self::Huawei => "1.3.6.1.4.1.2011.6.139.17.1.2.1",
            Self::CiscoAirespace => "1.3.6.1.4.1.14179.2.1.1.1",
        }
    }

    /// The entry OID of the dialect's **radio** table (ADR-064 Inc.C).
    ///
    /// Huawei: `hwWlanRadioInfoTable`, `INDEX { hwWlanRadioInfoApMac, hwWlanRadioID }`. The first
    /// six sub-identifiers are the AP table's index, which is what lets a radio row be attached to
    /// an AP without a second lookup — verified on the PoC, where all 60 rows matched.
    ///
    /// Cisco: `bsnAPIfEntry`, `INDEX { bsnAPDot3MacAddress, bsnAPIfSlotId }` — the AP table's
    /// index, then the radio's slot, the same shape.
    #[must_use]
    pub const fn radio_root_oid(self) -> &'static str {
        match self {
            Self::Huawei => "1.3.6.1.4.1.2011.6.139.16.1.2.1",
            Self::CiscoAirespace => "1.3.6.1.4.1.14179.2.2.2.1",
        }
    }

    /// The built-in collection template that walks this dialect's radio table.
    #[must_use]
    pub const fn radio_template_name(self) -> &'static str {
        match self {
            Self::Huawei => "Huawei WLAN radios (AC)",
            Self::CiscoAirespace => "Cisco WLAN radios (WLC)",
        }
    }

    /// The built-in collection template that walks this dialect's SSID table.
    #[must_use]
    pub const fn ssid_template_name(self) -> &'static str {
        match self {
            Self::Huawei => "Huawei WLAN SSIDs (AC)",
            Self::CiscoAirespace => "Cisco WLAN SSIDs (WLC)",
        }
    }

    /// The dialect an item's OID selects, or `None` — a job for an OID no dialect claims is skipped.
    #[must_use]
    pub fn from_root(oid: &str) -> Option<Self> {
        let oid = oid.trim_start_matches('.');
        Self::ALL
            .into_iter()
            .find(|f| f.root_oid() == oid || f.ssid_root_oid() == oid || f.radio_root_oid() == oid)
    }

    /// Whether `oid` is this dialect's SSID table rather than its AP table — what decides which
    /// walk a collection item asks for.
    #[must_use]
    pub fn is_ssid_root(self, oid: &str) -> bool {
        oid.trim_start_matches('.') == self.ssid_root_oid()
    }

    /// Whether `oid` is this dialect's radio table.
    #[must_use]
    pub fn is_radio_root(self, oid: &str) -> bool {
        oid.trim_start_matches('.') == self.radio_root_oid()
    }

    /// The built-in collection template that walks this dialect's AP table.
    #[must_use]
    pub const fn template_name(self) -> &'static str {
        match self {
            Self::Huawei => "Huawei WLAN access points (AC)",
            Self::CiscoAirespace => "Cisco WLAN access points (WLC)",
        }
    }

    /// The vendor an AP imported from this dialect's controller is filed under — the node's
    /// `vendor` column (ADR-064 increment B2).
    #[must_use]
    pub const fn vendor(self) -> &'static str {
        match self {
            Self::Huawei => "Huawei",
            Self::CiscoAirespace => "Cisco",
        }
    }

    /// Whether this dialect's controller **drops an AP it has lost from its table**, rather than
    /// listing it in a state that says so (ADR-064 Inc.F, F9).
    ///
    /// A Huawei AC keeps a down AP as a `fault` row, so its table always speaks for every AP it
    /// manages and absence is never needed. A Cisco controller has no such state and lists only the
    /// APs joined to it — so on this dialect, and only on it, an AP gone from a complete table read
    /// may be taken as not associated ([`WlanInventory::absence_is_evidence`]).
    #[must_use]
    pub const fn lists_only_joined_aps(self) -> bool {
        match self {
            Self::Huawei => false,
            Self::CiscoAirespace => true,
        }
    }
}

/// How long after a controller starts an AP missing from its table is not yet taken as down
/// (ADR-064 Inc.F, F11): the APs rejoin one by one after a controller reboot, and until they have,
/// the table is short for a reason that is not theirs.
///
/// ⚠️ **A guess, not a measurement.** How long a real controller's APs take to rejoin is only known
/// from a real reboot.
pub const WLAN_ABSENCE_GRACE_AFTER_BOOT_SECS: u64 = 15 * 60;

/// What one controller says about one AP, reduced to the three answers the system acts on
/// (ADR-064 revision R5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WlanApState {
    /// This controller is serving the AP and its values are real.
    Associated,
    /// This controller is an HA standby for the AP. **Its values are zeros, not readings.**
    Backup,
    /// The controller knows the AP and reports it as not working (down, not yet joined, failed its
    /// configuration, wrong software…).
    NotAssociated,
}

impl WlanApState {
    /// Every state.
    pub const ALL: [Self; 3] = [Self::Associated, Self::Backup, Self::NotAssociated];

    /// The stored and serialized token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Associated => "associated",
            Self::Backup => "backup",
            Self::NotAssociated => "not_associated",
        }
    }

    /// The inverse of [`Self::as_str`].
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

/// Huawei `hwWlanApRunState` (HUAWEI-WLAN-AP-MIB), as `(value, token, state)`.
///
/// The token is the MIB's own label, kept so an operator sees what the controller said. Measured on
/// the PoC: the active AC answers `normal` for its 30 working APs and `fault` for 8; its HA standby
/// answers `standby` for the same 30 and `fault` for the same 8.
///
/// ⚠️ `committing` is a normal AP applying configuration and counts as associated, as the MIB's own
/// `hwWlanApNormalRatio` ("normal and commit states") does.
pub const HUAWEI_AP_RUN_STATES: [(i64, &str, WlanApState); 15] = [
    (1, "idle", WlanApState::NotAssociated),
    (2, "autofind", WlanApState::NotAssociated),
    (3, "type_not_match", WlanApState::NotAssociated),
    (4, "fault", WlanApState::NotAssociated),
    (5, "config", WlanApState::NotAssociated),
    (6, "config_failed", WlanApState::NotAssociated),
    (7, "download", WlanApState::NotAssociated),
    (8, "normal", WlanApState::Associated),
    (9, "committing", WlanApState::Associated),
    (10, "commit_failed", WlanApState::NotAssociated),
    (11, "standby", WlanApState::Backup),
    (12, "version_mismatch", WlanApState::NotAssociated),
    (13, "name_conflicted", WlanApState::NotAssociated),
    (14, "invalid", WlanApState::NotAssociated),
    (15, "country_code_mismatch", WlanApState::NotAssociated),
];

/// A run state value a Huawei AC answered, as `(token, state)`. A value outside the MIB is reported
/// as `unknown_<n>` and treated as not associated — never as serving.
#[must_use]
pub fn huawei_run_state(value: i64) -> (String, WlanApState) {
    HUAWEI_AP_RUN_STATES
        .iter()
        .find(|(v, _, _)| *v == value)
        .map_or_else(
            || (format!("unknown_{value}"), WlanApState::NotAssociated),
            |(_, token, state)| ((*token).to_owned(), *state),
        )
}

/// Cisco `bsnAPOperationStatus` (AIRESPACE-WIRELESS-MIB), as `(value, token, state)`.
///
/// 🚨 **There is no "down" value.** The MIB lists only associated(1), disassociating(2) and
/// downloading(3), and a controller drops an AP it has lost from the table altogether rather than
/// reporting it in some fault state (LibreNMS deletes an AP that stops being listed). So on this
/// dialect `NotAssociated` is transient — an AP on its way out, or downloading an image — and an AP
/// that is simply gone is the case ADR-064 Inc.F's F9 exists for. Measured on the PoC: all seven APs
/// answer associated(1). An AP in a `downloading` state is not serving clients.
pub const CISCO_AIRESPACE_AP_STATES: [(i64, &str, WlanApState); 3] = [
    (1, "associated", WlanApState::Associated),
    (2, "disassociating", WlanApState::NotAssociated),
    (3, "downloading", WlanApState::NotAssociated),
];

/// A state value a Cisco controller answered, as `(token, state)`. A value outside the MIB is
/// reported as `unknown_<n>` and treated as not associated — never as serving.
#[must_use]
pub fn cisco_airespace_run_state(value: i64) -> (String, WlanApState) {
    CISCO_AIRESPACE_AP_STATES
        .iter()
        .find(|(v, _, _)| *v == value)
        .map_or_else(
            || (format!("unknown_{value}"), WlanApState::NotAssociated),
            |(_, token, state)| ((*token).to_owned(), *state),
        )
}

/// One AP as one controller saw it on one poll.
///
/// Descriptive fields are for PostgreSQL and the AP list — **never a TSDB label** (ADR-011). The
/// numbers are carried so core can publish them on the AP's own node once the AP is imported
/// (increment B2), and are `None` wherever the device answered its "no reading" value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WlanApObservation {
    /// The identity (ADR-064 decision 8b).
    pub mac: ApMac,
    /// The AP's name on the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Serial number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Model, as the controller spells it (`AirEngine5776-26`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Software version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sw_version: Option<String>,
    /// Management address. `None` when the controller reports none (Huawei answers
    /// `255.255.255.255` for an AP that is down).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<IpAddr>,
    /// The vendor's own grouping of APs (a Huawei AP group).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_group: Option<String>,
    /// The controller's own word for the AP's state (`normal`, `fault`, `standby`).
    pub run_state: String,
    /// What that word means to Yagra.
    pub state: WlanApState,
    /// Wireless clients online through this AP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clients: Option<u32>,
    /// CPU in use, percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u32>,
    /// Memory in use, percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_pct: Option<u32>,
    /// Operating temperature, °C. `None` on the many APs with no such sensor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<i32>,
    /// CPU die temperature, °C — read from a **second, optional** walk (ADR-064 Inc.E), so `None`
    /// also covers "this controller never answered that column".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_temp_c: Option<i32>,
    /// Power supply state, the MIB's own enumeration (see [`METRIC_WLAN_AP_POWER_STATE`]). From the
    /// optional walk, so `None` also means the column went unanswered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_state: Option<u32>,
    /// Whether the AP is configured with a static address (`bsnAPIsStaticIP`), from the optional
    /// walk. `None` when the controller did not answer the column, which is every Huawei one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_ip_enabled: Option<bool>,
    /// The static address configured on the AP (`bsnAPStaticIPAddress`), from the optional walk.
    ///
    /// ⚠️ Read it only with [`Self::static_ip_enabled`]: a 9800 was measured answering the AP's
    /// current address here for an AP with no static address (ADR-064 Inc.I).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_ip: Option<IpAddr>,
    /// This AP's radios, already numbered into slots (ADR-064 Inc.C).
    ///
    /// 🚨 **Inside the AP rather than beside it, and that placement does three jobs at once.**
    /// [`WlanInventory::bounded`] measures each AP's serialized bytes, so radios carried here are
    /// inside the budget instead of past it; the standby-controller rule that drops an AP's
    /// readings drops its radios with them, for free; and the owning controller is decided once,
    /// per AP, rather than once per radio.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub radios: Vec<WlanRadioObservation>,
}

/// How long an AP that no longer has a static address is still held to its last one
/// (ADR-064 Inc.I, I3).
///
/// A 9800 describes an AP that fell back to DHCP and one that was moved to DHCP on purpose the same
/// way, so the first day is reported and after it the AP is taken to be a DHCP one.
pub const WLAN_STATIC_IP_KEPT_SECS: i64 = 24 * 60 * 60;

/// Whether an AP is working from an address other than its static one (ADR-064 Inc.I).
///
/// `static_ip` is the address configured now for an AP that has one — so changing one static
/// address for another is no change — and the last one configured for an AP that no longer does,
/// while it is remembered ([`WLAN_STATIC_IP_KEPT_SECS`]). [`WlanApObservation::address_changed`]
/// picks between the two.
///
/// `None` is "cannot tell" — no current address, or a controller that does not say whether the AP
/// has a static one — and must be published as nothing rather than as "unchanged".
#[must_use]
pub fn ap_address_changed(
    current: Option<IpAddr>,
    static_ip_enabled: Option<bool>,
    static_ip: Option<IpAddr>,
) -> Option<bool> {
    let current = current?;
    let enabled = static_ip_enabled?;
    match static_ip {
        Some(home) => Some(current != home),
        // Enabled and not named is half an answer; not enabled and none remembered is plain DHCP.
        None => (!enabled).then_some(false),
    }
}

impl WlanApObservation {
    /// The static address configured on the AP, when it has one. `static_ip` alone is not that: a
    /// 9800 fills it with the current address of an AP that has none.
    #[must_use]
    pub fn configured_static_ip(&self) -> Option<IpAddr> {
        self.static_ip
            .filter(|_| self.static_ip_enabled == Some(true))
    }

    /// Whether the AP is working from an address other than its static one, given the last static
    /// address `remembered` for it. See [`ap_address_changed`].
    #[must_use]
    pub fn address_changed(&self, remembered: Option<IpAddr>) -> Option<bool> {
        let home = if self.static_ip_enabled == Some(true) {
            self.static_ip
        } else {
            remembered
        };
        ap_address_changed(self.ip, self.static_ip_enabled, home)
    }

    /// Re-apply the string bounds, for a reader that did not produce the observation itself
    /// (core, on receipt). A poller of another version is not trusted to have done it.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        let clean = |s: Option<String>| s.as_deref().and_then(sanitize_wlan_text);
        self.name = clean(self.name);
        self.serial = clean(self.serial);
        self.model = clean(self.model);
        self.sw_version = clean(self.sw_version);
        self.vendor_group = clean(self.vendor_group);
        self.run_state = sanitize_wlan_text(&self.run_state).unwrap_or_else(|| "unknown".into());
        self
    }
}

/// Everything one controller reported about its APs on one poll.
///
/// Published only when the walk got **every** column (ADR-064 decision 9b): a partial table would read
/// as APs disappearing. `None` on the result and `Some(empty)` mean different things, as for the
/// neighbour set — `None` is "no inventory this poll", `Some(empty)` is "this controller manages no
/// APs".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WlanInventory {
    /// The dialect that produced it.
    #[serde(default = "default_flavor")]
    pub flavor: WlanFlavor,
    /// The APs, sorted by MAC so two pollers reading one controller publish the same list.
    #[serde(default)]
    pub aps: Vec<WlanApObservation>,
    /// Set when the controller reported more APs than the cap: how many it reported. The list then
    /// holds the first `cap` by MAC. A controller over its cap is shown as such, never silently cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_at: Option<u32>,
    /// How long the controller had been up when its table was read, in seconds (`sysUpTime.0`) —
    /// read only for a dialect that [lists only joined APs](WlanFlavor::lists_only_joined_aps),
    /// because it is what [`Self::absence_is_evidence`] waits on. `None` from an N-1 poller, or when
    /// the controller did not answer it: then absence is not evidence (ADR-064 Inc.F, F11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_uptime_secs: Option<u64>,
}

impl WlanInventory {
    /// The inventory to publish from every AP a controller reported: sorted by MAC, cut at `max_aps`
    /// **and** at [`WLAN_INVENTORY_BYTE_BUDGET`], whichever comes first.
    ///
    /// Sorting first is what makes a cut deterministic — two pollers reading one controller keep the
    /// same APs — and `truncated_at` carries how many the controller reported, so a controller over
    /// either bound is shown as such rather than silently managing fewer APs than it does.
    /// `max_aps` is itself capped at [`MAX_APS_PER_CONTROLLER_HARD`].
    #[must_use]
    pub fn bounded(flavor: WlanFlavor, mut aps: Vec<WlanApObservation>, max_aps: u32) -> Self {
        aps.sort_by_key(|a| a.mac);
        aps.dedup_by_key(|a| a.mac);
        let reported = aps.len();
        let cap = usize::try_from(max_aps.min(MAX_APS_PER_CONTROLLER_HARD)).unwrap_or(usize::MAX);
        let mut bytes = 0usize;
        let mut kept = 0usize;
        for ap in aps.iter().take(cap) {
            // Serializing a plain struct of strings and numbers cannot fail; an error would only
            // overstate the size, which cuts sooner — the safe direction.
            bytes += serde_json::to_vec(ap).map_or(WLAN_INVENTORY_BYTE_BUDGET, |v| v.len() + 1);
            if bytes > WLAN_INVENTORY_BYTE_BUDGET {
                break;
            }
            kept += 1;
        }
        aps.truncate(kept);
        Self {
            flavor,
            aps,
            truncated_at: (kept < reported).then(|| u32::try_from(reported).unwrap_or(u32::MAX)),
            controller_uptime_secs: None,
        }
    }

    /// Whether an AP **missing** from this inventory may be taken as not associated (ADR-064 Inc.F,
    /// F9 — the user's decision of 2026-09-21, for Cisco only). All three must hold:
    ///
    /// * the dialect lists only joined APs — on any other, absence stays what ADR-156 decision 3
    ///   says it is, no evidence of anything;
    /// * the list was not cut at a cap — an AP past the cut is missing because of the cap;
    /// * the controller has been up for [`WLAN_ABSENCE_GRACE_AFTER_BOOT_SECS`] — and a controller
    ///   that did not say how long is not believed to have been.
    ///
    /// The inventory itself exists only for a walk that heard every required column out (decision 9b),
    /// which is the fourth condition, and the reason it is not repeated here. **The one question both
    /// sites ask** — core's fan-out, which makes the AP's node down, and the inventory writer, which
    /// makes its row say so — so the two cannot come to disagree about when absence counts.
    #[must_use]
    pub fn absence_is_evidence(&self) -> bool {
        self.flavor.lists_only_joined_aps()
            && self.truncated_at.is_none()
            && self
                .controller_uptime_secs
                .is_some_and(|up| up >= WLAN_ABSENCE_GRACE_AFTER_BOOT_SECS)
    }
}

fn default_flavor() -> WlanFlavor {
    WlanFlavor::Huawei
}

impl Default for WlanFlavor {
    fn default() -> Self {
        default_flavor()
    }
}

/// Clean a device string for storage and display. See [`sanitize_row_name`].
#[must_use]
pub fn sanitize_wlan_text(raw: &str) -> Option<String> {
    sanitize_row_name(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mac_reads_the_same_from_every_spelling() {
        let from_index = ApMac::from_subids(&[84, 246, 226, 10, 2, 128]).expect("six bytes");
        assert_eq!(from_index.to_string(), "54:f6:e2:0a:02:80");
        assert_eq!(ApMac::parse("54:F6:E2:0A:02:80"), Some(from_index));
        assert_eq!(ApMac::parse("54-f6-e2-0a-02-80"), Some(from_index));
        assert_eq!(
            ap_id(from_index),
            ap_id(ApMac::parse("54:f6:e2:0a:02:80").unwrap())
        );
    }

    #[test]
    fn a_mac_that_is_not_six_bytes_is_refused() {
        assert_eq!(ApMac::from_subids(&[1, 2, 3, 4, 5]), None);
        assert_eq!(ApMac::from_subids(&[1, 2, 3, 4, 5, 6, 7]), None);
        assert_eq!(ApMac::from_subids(&[1, 2, 3, 4, 5, 256]), None);
        assert_eq!(ApMac::parse("54:f6:e2:0a:02"), None);
        assert_eq!(ApMac::parse("54:f6:e2:0a:02:8"), None);
        assert_eq!(ApMac::parse("zz:f6:e2:0a:02:80"), None);
    }

    /// The id is a function of the MAC and of nothing else, and it never changes: a changed
    /// namespace or hash input would re-key every AP node in every deployment.
    #[test]
    fn an_ap_id_is_pinned_to_its_mac() {
        let mac = ApMac::new([0x54, 0xf6, 0xe2, 0x0a, 0x02, 0x80]);
        assert_eq!(
            ap_id(mac).to_string(),
            Uuid::new_v5(&WLAN_AP_NS, &[0x54, 0xf6, 0xe2, 0x0a, 0x02, 0x80]).to_string()
        );
        assert_ne!(
            ap_id(mac),
            ap_id(ApMac::new([0x54, 0xf6, 0xe2, 0x0a, 0x02, 0xa0]))
        );
        assert_eq!(
            WLAN_AP_NS.to_string(),
            "5c1b7a3e-064a-4d1e-9b2f-a9c00f3e6401"
        );
    }

    #[test]
    fn a_mac_serializes_as_a_string_and_back() {
        let mac = ApMac::new([0x60, 0x10, 0x9e, 0x0a, 0x03, 0xa0]);
        let json = serde_json::to_string(&mac).unwrap();
        assert_eq!(json, "\"60:10:9e:0a:03:a0\"");
        assert_eq!(serde_json::from_str::<ApMac>(&json).unwrap(), mac);
        assert!(serde_json::from_str::<ApMac>("\"not a mac\"").is_err());
    }

    #[test]
    fn every_token_round_trips_through_its_parser_and_through_serde() {
        for f in WlanFlavor::ALL {
            assert_eq!(WlanFlavor::from_token(f.as_str()), Some(f));
            assert_eq!(
                serde_json::to_string(&f).unwrap(),
                format!("\"{}\"", f.as_str())
            );
            assert_eq!(WlanFlavor::from_root(f.root_oid()), Some(f));
            assert_eq!(
                WlanFlavor::from_root(&format!(".{}", f.root_oid())),
                Some(f)
            );
        }
        for s in WlanApState::ALL {
            assert_eq!(WlanApState::from_token(s.as_str()), Some(s));
            assert_eq!(
                serde_json::to_string(&s).unwrap(),
                format!("\"{}\"", s.as_str())
            );
        }
        assert_eq!(
            WlanFlavor::from_root("1.3.6.1.4.1.2011.6.139.13.3.10.1"),
            None
        );
    }

    /// The measured states land where the arbitration needs them: the active answers `normal`, the
    /// standby `standby`, and a broken AP `fault` on both.
    #[test]
    fn the_cisco_airespace_states_classify_as_the_mib_lists_them() {
        assert_eq!(
            cisco_airespace_run_state(1),
            ("associated".into(), WlanApState::Associated)
        );
        assert_eq!(
            cisco_airespace_run_state(2),
            ("disassociating".into(), WlanApState::NotAssociated)
        );
        assert_eq!(
            cisco_airespace_run_state(3),
            ("downloading".into(), WlanApState::NotAssociated)
        );
        assert_eq!(
            cisco_airespace_run_state(0),
            ("unknown_0".into(), WlanApState::NotAssociated)
        );
        // The MIB's whole enumeration, and no standby among it: a Cisco controller never reports
        // an AP as Backup, so nothing it says is dropped as a standby's zeros.
        let values: Vec<i64> = CISCO_AIRESPACE_AP_STATES
            .iter()
            .map(|(v, _, _)| *v)
            .collect();
        assert_eq!(values, vec![1, 2, 3]);
        assert!(CISCO_AIRESPACE_AP_STATES
            .iter()
            .all(|(_, _, s)| *s != WlanApState::Backup));
    }

    /// ADR-064 Inc.F, F9/F11: absence counts on a Cisco table that is uncut and read past the
    /// grace — and on nothing else. The accepting row is first, so a gate that refused everything
    /// could not pass this.
    #[test]
    fn absence_is_evidence_only_on_an_uncut_cisco_table_read_past_the_grace() {
        let inventory = |flavor, truncated_at, uptime| WlanInventory {
            flavor,
            aps: Vec::new(),
            truncated_at,
            controller_uptime_secs: uptime,
        };
        let grace = WLAN_ABSENCE_GRACE_AFTER_BOOT_SECS;
        let cisco = WlanFlavor::CiscoAirespace;
        assert!(inventory(cisco, None, Some(grace)).absence_is_evidence());
        assert!(inventory(cisco, None, Some(grace * 100)).absence_is_evidence());
        assert!(
            !inventory(cisco, None, Some(grace - 1)).absence_is_evidence(),
            "just booted"
        );
        assert!(
            !inventory(cisco, None, None).absence_is_evidence(),
            "uptime unknown"
        );
        assert!(
            !inventory(cisco, Some(3000), Some(grace)).absence_is_evidence(),
            "cut at a cap"
        );
        assert!(
            !inventory(WlanFlavor::Huawei, None, Some(grace)).absence_is_evidence(),
            "a Huawei keeps its down APs in the table"
        );
        assert!(cisco.lists_only_joined_aps());
        assert!(!WlanFlavor::Huawei.lists_only_joined_aps());
    }

    /// An N-1 poller sends no uptime, and an inventory without one keeps its old wire form.
    #[test]
    fn an_inventory_without_an_uptime_reads_and_writes_as_before() {
        let old: WlanInventory =
            serde_json::from_str(r#"{"flavor":"cisco_airespace","aps":[],"future":1}"#).unwrap();
        assert_eq!(old.controller_uptime_secs, None);
        assert!(!old.absence_is_evidence());
        let wire = serde_json::to_string(&old).unwrap();
        assert!(!wire.contains("controller_uptime_secs"), "{wire}");
        let mut new = old;
        new.controller_uptime_secs = Some(1_406_883);
        let back: WlanInventory =
            serde_json::from_str(&serde_json::to_string(&new).unwrap()).unwrap();
        assert_eq!(back.controller_uptime_secs, Some(1_406_883));
    }

    /// The PoC's AIR-AP2802I answers slot 0 as type `3` — not in the MIB's list — on channel 6, and
    /// slot 1 as dot11a(2) on channel 132 (ADR-064 Inc.F, F5).
    #[test]
    fn a_cisco_radio_band_comes_from_its_type_then_its_channel() {
        use WlanBand::{Band2G4, Band5G, Band6G};
        assert_eq!(
            WlanBand::from_cisco_airespace(Some(3), Some(6)),
            Some(Band2G4)
        );
        assert_eq!(
            WlanBand::from_cisco_airespace(Some(2), Some(132)),
            Some(Band5G)
        );
        // The type wins when it names a band, whatever the channel says.
        assert_eq!(
            WlanBand::from_cisco_airespace(Some(1), Some(149)),
            Some(Band2G4)
        );
        assert_eq!(
            WlanBand::from_cisco_airespace(Some(6), Some(5)),
            Some(Band6G)
        );
        // The channel's two ranges, and their edges.
        for (channel, band) in [
            (1, Some(Band2G4)),
            (14, Some(Band2G4)),
            (15, None),
            (31, None),
            (32, Some(Band5G)),
            (177, Some(Band5G)),
            (178, None),
        ] {
            assert_eq!(
                WlanBand::from_cisco_airespace(Some(3), Some(channel)),
                band,
                "channel {channel}"
            );
        }
        // A 5/6 GHz switching radio is never guessed, and neither is a radio with no channel.
        assert_eq!(WlanBand::from_cisco_airespace(Some(7), Some(36)), None);
        assert_eq!(WlanBand::from_cisco_airespace(Some(7), Some(5)), None);
        assert_eq!(WlanBand::from_cisco_airespace(Some(3), None), None);
        assert_eq!(
            WlanBand::from_cisco_airespace(None, Some(11)),
            Some(Band2G4)
        );
    }

    /// ADR-168: the Dashboard's band words. `"2.4"` and `"5"` were the only two on a real
    /// organization of 1,710 access points; anything else is not guessed at.
    #[test]
    fn a_meraki_band_word_names_one_band_or_none() {
        use WlanBand::{Band2G4, Band5G, Band6G};
        for (word, band) in [
            ("2.4", Some(Band2G4)),
            ("5", Some(Band5G)),
            ("6", Some(Band6G)),
            (" 5 ", Some(Band5G)),
            ("2.4GHz", None),
            ("5.0", None),
            ("", None),
        ] {
            assert_eq!(WlanBand::from_meraki(word), band, "{word:?}");
        }
    }

    #[test]
    fn the_huawei_run_states_classify_as_measured_on_the_poc_pair() {
        assert_eq!(
            huawei_run_state(8),
            ("normal".into(), WlanApState::Associated)
        );
        assert_eq!(
            huawei_run_state(11),
            ("standby".into(), WlanApState::Backup)
        );
        assert_eq!(
            huawei_run_state(4),
            ("fault".into(), WlanApState::NotAssociated)
        );
        assert_eq!(
            huawei_run_state(99),
            ("unknown_99".into(), WlanApState::NotAssociated)
        );
        // The table is the MIB's enumeration, 1..=15, each value once.
        let values: Vec<i64> = HUAWEI_AP_RUN_STATES.iter().map(|(v, _, _)| *v).collect();
        assert_eq!(values, (1..=15).collect::<Vec<_>>());
        // Exactly one value means standby: anything else read as Backup would drop real values.
        assert_eq!(
            HUAWEI_AP_RUN_STATES
                .iter()
                .filter(|(_, _, s)| *s == WlanApState::Backup)
                .count(),
            1
        );
    }

    fn observation(mac: [u8; 6], text: &str) -> WlanApObservation {
        WlanApObservation {
            mac: ApMac::new(mac),
            name: Some(text.to_owned()),
            serial: Some(text.to_owned()),
            model: Some(text.to_owned()),
            sw_version: Some(text.to_owned()),
            ip: None,
            vendor_group: Some(text.to_owned()),
            run_state: "normal".into(),
            state: WlanApState::Associated,
            clients: Some(1),
            cpu_pct: None,
            mem_pct: None,
            temp_c: None,
            cpu_temp_c: None,
            power_state: None,
            static_ip_enabled: None,
            static_ip: None,
            radios: Vec::new(),
        }
    }

    #[test]
    fn an_inventory_under_its_bounds_keeps_every_ap_in_mac_order() {
        let inv = WlanInventory::bounded(
            WlanFlavor::Huawei,
            vec![
                observation([0, 0, 0, 0, 0, 2], "b"),
                observation([0, 0, 0, 0, 0, 1], "a"),
            ],
            1024,
        );
        assert_eq!(inv.aps.len(), 2);
        assert_eq!(inv.aps[0].mac, ApMac::new([0, 0, 0, 0, 0, 1]));
        assert_eq!(inv.truncated_at, None);
    }

    #[test]
    fn an_inventory_over_its_ap_cap_is_cut_and_says_how_many_there_were() {
        let aps = (0u8..10)
            .map(|i| observation([0, 0, 0, 0, 0, i], "ap"))
            .collect();
        let inv = WlanInventory::bounded(WlanFlavor::Huawei, aps, 4);
        assert_eq!(inv.aps.len(), 4);
        assert_eq!(inv.truncated_at, Some(10));
        // The first four by MAC, so another poller cuts the same way.
        assert_eq!(inv.aps[3].mac, ApMac::new([0, 0, 0, 0, 0, 3]));
    }

    /// The count is not enough: the byte budget cuts a list of long strings well before the count
    /// cap, and the result then serializes within the budget.
    #[test]
    fn an_inventory_of_long_strings_is_cut_by_the_byte_budget() {
        let long = "x".repeat(WLAN_TEXT_MAX_CHARS);
        let aps = (0..2048u16)
            .map(|i| {
                let [hi, lo] = i.to_be_bytes();
                observation([0, 0, 0, 0, hi, lo], &long)
            })
            .collect();
        let inv = WlanInventory::bounded(WlanFlavor::Huawei, aps, MAX_APS_PER_CONTROLLER_HARD);
        assert!(inv.aps.len() < 2048, "{}", inv.aps.len());
        assert!(!inv.aps.is_empty());
        assert_eq!(inv.truncated_at, Some(2048));
        assert!(serde_json::to_vec(&inv).unwrap().len() <= WLAN_INVENTORY_BYTE_BUDGET + 64);
    }

    #[test]
    fn a_cap_above_the_hard_cap_is_held_to_it() {
        let aps = (0..2100u16)
            .map(|i| {
                let [hi, lo] = i.to_be_bytes();
                observation([0, 0, 0, 0, hi, lo], "a")
            })
            .collect();
        let inv = WlanInventory::bounded(WlanFlavor::Huawei, aps, u32::MAX);
        assert_eq!(inv.aps.len(), 2048);
        assert_eq!(inv.truncated_at, Some(2100));
    }

    /// Every shape measured or expected, as the controller answers it.
    #[test]
    fn an_ap_away_from_its_static_address_has_changed_and_a_readdressed_one_has_not() {
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        let (home, new_home, dhcp) = (ip("192.0.2.10"), ip("192.0.2.77"), ip("198.51.100.23"));
        let judge = |current, enabled, configured, remembered| {
            let mut ap = observation([0, 0, 0, 0, 0, 1], "ap");
            (ap.ip, ap.static_ip_enabled, ap.static_ip) = (current, enabled, configured);
            ap.address_changed(remembered)
        };
        assert_eq!(judge(home, Some(true), home, home), Some(false));
        // One static address for another: the remembered one is not consulted.
        assert_eq!(judge(new_home, Some(true), new_home, home), Some(false));
        // Fallen back, as AireOS answers it (measured), on the first read and after.
        assert_eq!(judge(dhcp, Some(true), home, None), Some(true));
        assert_eq!(judge(dhcp, Some(true), home, home), Some(true));
        // No longer static; a 9800 repeats the current address (measured), which must not be
        // taken for the static one.
        assert_eq!(judge(dhcp, Some(false), dhcp, home), Some(true));
        assert_eq!(judge(home, Some(false), home, home), Some(false));
        // Always DHCP, or forgotten after a day.
        assert_eq!(judge(dhcp, Some(false), dhcp, None), Some(false));
        // Cannot tell.
        assert_eq!(judge(None, Some(true), home, home), None);
        assert_eq!(judge(dhcp, None, None, home), None);
        assert_eq!(judge(dhcp, Some(true), None, home), None);
    }

    #[test]
    fn the_configured_address_is_only_an_enabled_one() {
        let mut ap = observation([0, 0, 0, 0, 0, 1], "ap");
        ap.static_ip = Some("192.0.2.10".parse().unwrap());
        assert_eq!(ap.configured_static_ip(), None);
        ap.static_ip_enabled = Some(false);
        assert_eq!(ap.configured_static_ip(), None);
        ap.static_ip_enabled = Some(true);
        assert_eq!(ap.configured_static_ip(), ap.static_ip);
    }

    /// An N-1 poller's observation carries neither field, and one without them is sent as it was.
    #[test]
    fn the_static_address_is_optional_on_the_wire() {
        let ap = observation([0, 0, 0, 0, 0, 1], "ap");
        let wire = serde_json::to_string(&ap).unwrap();
        assert!(!wire.contains("static_ip"), "{wire}");
        let back: WlanApObservation = serde_json::from_str(&wire).unwrap();
        assert_eq!((back.static_ip_enabled, back.static_ip), (None, None));
    }

    #[test]
    fn a_received_observation_is_cleaned_again() {
        let raw = WlanApObservation {
            mac: ApMac::new([1, 2, 3, 4, 5, 6]),
            name: Some("ap\u{0}001\n".into()),
            serial: Some("   ".into()),
            model: Some("x".repeat(500)),
            sw_version: None,
            ip: None,
            vendor_group: None,
            run_state: "\u{7}".into(),
            state: WlanApState::Associated,
            clients: Some(3),
            cpu_pct: None,
            mem_pct: None,
            temp_c: None,
            cpu_temp_c: None,
            power_state: None,
            static_ip_enabled: None,
            static_ip: None,
            radios: Vec::new(),
        };
        let clean = raw.sanitized();
        assert_eq!(clean.name.as_deref(), Some("ap 001"));
        assert_eq!(clean.serial, None);
        assert_eq!(
            clean.model.map(|m| m.chars().count()),
            Some(WLAN_TEXT_MAX_CHARS)
        );
        assert_eq!(clean.run_state, "unknown");
    }
}
