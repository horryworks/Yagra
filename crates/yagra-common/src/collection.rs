// SPDX-License-Identifier: AGPL-3.0-only
//! Collection sets: *what* Yagra collects from a node, and how those choices resolve.
//!
//! A **collection set** is the list of metrics polled from a node. Like thresholds
//! (ADR-013), items are defined at a scope — a device-class [`ScopeLevel::Profile`] or
//! directly on a node ([`ScopeLevel::Node`]) — and resolve by **inheritance with
//! override**: a node-level item replaces the profile-level item with the same
//! `metric_name`, and node-only items are added on top. This keeps "what to collect"
//! configurable per device class with per-node overrides.
//!
//! Two shapes of item exist (see [`CollectionKind`]): a **scalar** OID fetched with GET
//! (e.g. sysUpTime), and a **table** column base walked with GETBULK to yield one value
//! per interface row. Either way the `metric_name` is a *stable, bounded* identifier — it
//! becomes the TSDB metric label, so it must never be a free-text/device-supplied value,
//! or series cardinality explodes (monitoring-conventions, ADR-011).
//!
//! Resolution lives *only here* so precedence logic is never scattered (mirrors
//! [`crate::thresholds::resolve_effective`]).

use crate::metric::MetricKind;
use crate::profile::ProfileCategory;
use crate::thresholds::ScopeLevel;
use crate::wlan::{
    WlanFlavor, METRIC_WLAN_AP_WALK_COMPLETE, METRIC_WLAN_CONTROLLER_APS_JOINED,
    METRIC_WLAN_CONTROLLER_APS_MISSING, METRIC_WLAN_CONTROLLER_AP_CAPACITY,
    METRIC_WLAN_CONTROLLER_CLIENTS, METRIC_WLAN_CONTROLLER_CLIENTS_2G4,
    METRIC_WLAN_CONTROLLER_CLIENTS_5G, METRIC_WLAN_CONTROLLER_CLIENTS_6G,
    METRIC_WLAN_CONTROLLER_SSID_COUNT, METRIC_WLAN_RADIO_CHANNEL,
    METRIC_WLAN_RADIO_CHANNEL_UTIL_PCT, METRIC_WLAN_RADIO_CLIENT_COUNT, METRIC_WLAN_SSID_AP_COUNT,
    METRIC_WLAN_SSID_CLIENTS, METRIC_WLAN_SSID_CLIENTS_2G4, METRIC_WLAN_SSID_CLIENTS_5G,
    METRIC_WLAN_SSID_CLIENTS_6G, METRIC_WLAN_SSID_IN_OCTETS, METRIC_WLAN_SSID_OUT_OCTETS,
    METRIC_WLAN_SSID_WALK_COMPLETE, WIRELESS_AP_PROFILE, WLAN_RADIO_METRICS,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How a [`CollectionItem`] is collected from the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CollectionKind {
    /// A single scalar instance OID fetched with SNMP GET (e.g. sysUpTime).
    Scalar,
    /// A table *column* base OID walked with GETBULK — one value per row/interface,
    /// keyed by the trailing sub-identifier (the ifIndex).
    Table,
    /// An optical-transceiver (DDM/DOM) probe: several correlated columns walked together and
    /// normalised to dBm, keyed by a **real** ifIndex (ADR-062).
    ///
    /// Not a [`CollectionKind::Table`] because one OID does not make one metric here. The
    /// standard spelling (ENTITY-SENSOR-MIB) needs value + scale + precision + type + a
    /// free-text description correlated across five columns before a single dBm reading exists,
    /// and most vendors key the result by `entPhysicalIndex` (the transceiver is a *part*, not a
    /// port) which must be mapped to an ifIndex before the sample means anything to the rest of
    /// the system. The poller owns all of that; see [`OpticalFlavor`].
    ///
    /// The item's `oid` is the flavour's **entry OID**, not a column base — it selects which
    /// vendor dialect to speak. An `oid` no [`OpticalFlavor::from_root`] recognises is skipped.
    Optical,
    /// A wireless controller's AP table (ADR-064): one walk answers for every access point the
    /// controller manages, and becomes an inventory rather than a series per row.
    ///
    /// Like [`CollectionKind::Optical`], the item's `oid` is the dialect's **entry OID** and selects
    /// the vendor ([`crate::WlanFlavor::from_root`]); an `oid` no dialect claims is skipped. The item
    /// names the one node-level sample the walk publishes, [`crate::METRIC_WLAN_AP_WALK_COMPLETE`].
    Wlan,
}

impl CollectionKind {
    /// Every variant, for exhaustive iteration in tests.
    pub const ALL: [Self; 4] = [Self::Scalar, Self::Table, Self::Optical, Self::Wlan];

    /// The token stored in the `collection` column of `collection_items` /
    /// `collection_template_items`.
    ///
    /// ⚠️ **This is a database value, so it is frozen.** Renaming one makes every existing row
    /// unreadable, and the column has no CHECK constraint to notice.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Table => "table",
            Self::Optical => "optical",
            Self::Wlan => "wlan",
        }
    }

    /// Parse the stored token back, or `None` when this binary does not know it.
    ///
    /// 🚨 **This function exists because its absence shipped a silent, total failure.** The reader
    /// used to be a `match` ending in `_ => CollectionKind::Scalar`, so the moment `optical` rows
    /// were seeded they read back as scalars: the scheduler put them in the SNMP **GET** list, no
    /// optical probe was ever built, and the metric inventory reported them as node-level. Nothing
    /// errored, nothing logged, and every test passed — because every test used the enum directly
    /// and never went through the database. A wildcard over a domain enum is exactly the failure
    /// `.claude/rules/extensibility.md` §1 forbids, and this is what it looks like in production.
    ///
    /// `None` rather than a default is the point: the caller has to decide what an unknown token
    /// means, and "an older binary reading a newer row" is a real case — a rollback after this
    /// shipped will find `optical` rows it cannot run.
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// Which vendor dialect an [`CollectionKind::Optical`] item speaks, selected by the item's `oid`.
///
/// Every dialect answers the same two questions — "what is this port receiving" and "what is it
/// transmitting", in dBm — and differs only in where the numbers live, how they are scaled, and
/// what indexes them. Keeping the dialect in an enum rather than in extra `CollectionItem`
/// columns is what lets a new vendor be one arm here instead of a schema migration (ADR-046
/// decision 6 declined a `unit` column; this ADR does not reopen it — the unit is in the metric
/// *name*, `if_rx_power_dbm`, exactly as `icmp_rtt_ms` does it).
///
/// ⚠️ **Only the dialects whose scale factor was verified against the vendor MIB are here.**
/// MikroTik's `mtxrOpticalTable` was left out deliberately: the column numbers were confirmed but
/// the scale was not, and a wrong scale produces a plausible-looking wrong number, which is worse
/// than no chart at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpticalFlavor {
    /// ENTITY-SENSOR-MIB (RFC 3433) — Cisco, Arista, and most vendors that implement ENTITY-MIB.
    /// The only vendor-neutral spelling, and the most expensive to read: the sensor rows carry a
    /// *type*, a *scale* and a *precision* that must be combined, and nothing but the physical
    /// entity's free-text name says whether a row is the transmit or the receive sensor.
    EntitySensor,
    /// **The same table shape at Cisco's own root** — CISCO-ENTITY-SENSOR-MIB
    /// `cesSensorValue`, read exactly like [`Self::EntitySensor`] (type / scale / precision /
    /// value, correlated to a port through ENTITY-MIB).
    ///
    /// Not a nicety: **Cisco does not implement RFC 3433 at all.** Measured across eight real
    /// walks (2026-08-18) the standard `1.3.6.1.2.1.99` returns 0 rows on seven of them — the
    /// lone exception is a wireless controller — while this root returns 10–342. So every
    /// Catalyst and Nexus profile was pointed at a table its device does not serve, which is
    /// invisible: the item exists, the walk goes out, the agent returns nothing, and one
    /// `no_data` row appears (ADR-070).
    CiscoEntitySensor,
    /// HUAWEI-ENTITY-EXTENT-MIB `hwOpticalModuleInfoTable` — Rx `.8`, Tx `.9`, both dBm × 100,
    /// indexed by `entPhysicalIndex`.
    Huawei,
    /// JUNIPER-DOM-MIB `jnxDomCurrentTable` — Rx `.5`, Tx `.7`, both dBm × 100, and **indexed by
    /// ifIndex directly**, so no entity mapping is needed.
    Juniper,
    /// HH3C-TRANSCEIVER-INFO-MIB `hh3cTransceiverInfoTable` — Tx `.11`, Rx `.12`, both dBm × 100,
    /// indexed by ifIndex. Covers H3C and the HPE Comware switches OEMed from it.
    H3c,
}

impl OpticalFlavor {
    /// Every dialect, for exhaustive iteration in tests and seeding.
    pub const ALL: [Self; 5] = [
        Self::EntitySensor,
        Self::CiscoEntitySensor,
        Self::Huawei,
        Self::Juniper,
        Self::H3c,
    ];

    /// The entry OID that selects this dialect — the value an [`CollectionKind::Optical`] item
    /// carries in its `oid` field.
    #[must_use]
    pub const fn root_oid(self) -> &'static str {
        match self {
            Self::EntitySensor => "1.3.6.1.2.1.99.1.1.1",
            Self::CiscoEntitySensor => "1.3.6.1.4.1.9.9.91.1.1.1.1",
            Self::Huawei => "1.3.6.1.4.1.2011.5.25.31.1.1.3.1",
            Self::Juniper => "1.3.6.1.4.1.2636.3.18.1.1.1",
            Self::H3c => "1.3.6.1.4.1.25506.2.70.1.1.1",
        }
    }

    /// The dialect an item's `oid` selects, or `None` when nothing recognises it.
    ///
    /// `None` is not an error: an operator may have typed an OID by hand, and an older core may
    /// have seeded a dialect this binary predates. The poller skips it rather than failing the job.
    #[must_use]
    pub fn from_root(oid: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.root_oid() == oid)
    }

    /// Whether the dialect's rows are already keyed by ifIndex.
    ///
    /// `false` means the rows are keyed by `entPhysicalIndex` and must be translated through
    /// ENTITY-MIB's `entAliasMappingIdentifier` before they can be attached to an interface —
    /// a row that does not translate is **dropped**, never emitted under its raw index (ADR-062
    /// decision 3): an untranslated row lands on `MetricDimension::Entity`, which means it costs
    /// a series and appears on no chart.
    #[must_use]
    pub const fn is_ifindex_keyed(self) -> bool {
        match self {
            Self::Juniper | Self::H3c => true,
            Self::EntitySensor | Self::CiscoEntitySensor | Self::Huawei => false,
        }
    }

    /// Display name of the built-in collection template that carries this dialect.
    #[must_use]
    pub const fn template_name(self) -> &'static str {
        match self {
            Self::EntitySensor => T_OPTICAL_STD,
            Self::CiscoEntitySensor => T_OPTICAL_CISCO,
            Self::Huawei => T_OPTICAL_HUAWEI,
            Self::Juniper => T_OPTICAL_JUNIPER,
            Self::H3c => T_OPTICAL_H3C,
        }
    }
}

/// Receive optical power, dBm. **The module's reading, not a per-lane one** — a multi-lane QSFP
/// reports one figure per module here, and a future per-lane metric gets its own name rather than
/// silently redefining this one (the `in_ucast_pps` lesson from ADR-060 decision 3).
pub const METRIC_IF_RX_POWER_DBM: &str = "if_rx_power_dbm";

/// Transmit optical power, dBm. Module-level, with the same caveat as [`METRIC_IF_RX_POWER_DBM`].
pub const METRIC_IF_TX_POWER_DBM: &str = "if_tx_power_dbm";

/// Chassis temperature, degrees Celsius, from the Cisco sensor table (ADR-070 decision 2).
///
/// **Node-level, not per-port.** It is the *other* half of the same walk the Cisco optical dialect
/// already performs: the rows that do **not** resolve to an interface. That split is structural,
/// not textual — an SFP's sensors reach a port through ENTITY-MIB (measured 42 of 42), a chassis
/// sensor does not (`module-1 FRONT` climbs four containment hops and dead-ends).
///
/// ⚠️ **Only temperature.** The same table also carries the SFP's own temperature/voltage/bias
/// current — excluded by ADR-062 Issue #66 and still excluded — and the chassis voltage rails,
/// which on one c9500X alone would add ~94 series (ADR-011).
pub const METRIC_CISCO_TEMP_C: &str = "cisco_temp_c";

/// The plausible range of a real optical power reading, in dBm.
///
/// Transceivers live between roughly −40 dBm (below any receiver's sensitivity — what a dark fibre
/// reports) and +10 dBm (above any pluggable's launch power). A normalised value outside this is
/// not a dim link, it is a **scale that was applied wrongly**, and dropping it is the honest
/// response: a wrong-by-100× number plots as a smooth, believable line.
pub const OPTICAL_DBM_MIN: f64 = -60.0;
/// Upper end of [`OPTICAL_DBM_MIN`]'s plausible window.
pub const OPTICAL_DBM_MAX: f64 = 20.0;

/// Whether a normalised dBm reading is inside the plausible window.
#[must_use]
pub fn is_plausible_dbm(v: f64) -> bool {
    v.is_finite() && (OPTICAL_DBM_MIN..=OPTICAL_DBM_MAX).contains(&v)
}

/// One thing to collect: a stable metric name, the OID to collect it from, how to collect
/// it (scalar GET vs table walk), and whether it is a gauge or a raw counter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CollectionItem {
    /// Stable TSDB metric name (e.g. `if_hc_in_octets`). Bounded by convention to keep
    /// label cardinality controlled — never a free-text/device-supplied value (ADR-011).
    pub metric_name: String,
    /// Dotted OID: a scalar instance OID ([`CollectionKind::Scalar`]) or a table column
    /// base ([`CollectionKind::Table`], the walk root).
    pub oid: String,
    /// Scalar GET vs table walk.
    pub kind: CollectionKind,
    /// Gauge vs raw counter — rates/utilization are derived at query time (ADR-012),
    /// never by the poller.
    pub metric_kind: MetricKind,
}

/// A [`CollectionItem`] tagged with the scope it was defined at, for resolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScopedCollectionItem {
    /// Scope this item was defined at.
    pub level: ScopeLevel,
    /// The item itself.
    pub item: CollectionItem,
    /// The display name of the metric set (collection template) the item came from, when it came
    /// from one — `None` for a node's own ad-hoc items. It is what the node Overview files the
    /// metric under (ADR-046 Inc.9): the generated catalog can only name the *first* built-in set
    /// that declares a metric, and a name Huawei and Cisco share went under Huawei's heading on a
    /// Cisco controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

impl ScopedCollectionItem {
    /// An item with no metric set behind it (a node's own override).
    #[must_use]
    pub fn new(level: ScopeLevel, item: CollectionItem) -> Self {
        Self {
            level,
            item,
            template: None,
        }
    }

    /// An item that came from the named metric set.
    #[must_use]
    pub fn from_template(level: ScopeLevel, item: CollectionItem, template: String) -> Self {
        Self {
            level,
            item,
            template: Some(template),
        }
    }
}

/// An interface-metadata field discovered alongside the numeric table columns.
///
/// These are *not* time-series — they are descriptive attributes that live in PostgreSQL
/// and are joined to interface metrics at query time (thin-label model, ADR-011). They are
/// walked from the agent but never become TSDB labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterfaceField {
    /// `ifName` — short interface name (e.g. `Gi0/1`).
    Name,
    /// `ifAlias` — operator-assigned description.
    Alias,
    /// Effective line rate in bits per second. The wire column carries the `ifSpeed` (32-bit)
    /// OID; the poller folds in `ifHighSpeed` ([`OID_IF_HIGH_SPEED`]) so links faster than the
    /// 32-bit `ifSpeed` cap (~4.29 Gbps) report their true rate. Resolved poller-side so the bus
    /// contract stays unchanged (N/N-1 compatible) — no separate `HighSpeed` field on the wire.
    Speed,
}

/// Resolve a set of scoped items into the **effective** collection set for a node.
///
/// Precedence is per `metric_name`: the item at the most-specific [`ScopeLevel`] present
/// wins (Node > Group > Profile), so a node-level entry overrides the profile default and
/// node-only entries are added. Output is sorted by `metric_name` for determinism. Items
/// flagged disabled are filtered out *before* calling this (callers pass only enabled rows).
#[must_use]
pub fn resolve_collection_set(items: &[ScopedCollectionItem]) -> Vec<CollectionItem> {
    resolve_scoped(items)
        .into_iter()
        .map(|s| s.item.clone())
        .collect()
}

/// The winning scoped item per `metric_name` — the rule [`resolve_collection_set`] applies, and
/// the only copy of it.
///
/// Returned whole rather than as the bare item because a reader sometimes needs to know *where*
/// the winner came from: the node Overview files a metric under the set its winner came from
/// (ADR-046 Inc.9). Deciding that with a second precedence walk would be a second rule, and the
/// two could disagree about which set's OID is actually polled.
///
/// Among items at the **same** level the first one wins, so the answer depends on the order of
/// `items` — the repository query orders its rows for exactly this reason.
#[must_use]
pub fn resolve_scoped(items: &[ScopedCollectionItem]) -> Vec<&ScopedCollectionItem> {
    // metric_name -> the winner so far. A strictly more-specific level replaces.
    let mut winners: BTreeMap<&str, &ScopedCollectionItem> = BTreeMap::new();
    for sci in items {
        let key = sci.item.metric_name.as_str();
        match winners.get(key) {
            Some(won) if won.level >= sci.level => {}
            _ => {
                winners.insert(key, sci);
            }
        }
    }
    winners.into_values().collect()
}

// --- Built-in standard catalog ------------------------------------------------------
//
// Applied to every SNMP-enabled node that has no explicit collection set, so behaviour is
// useful out of the box (and the legacy "poll sysUpTime" default is preserved). Every
// metric_name here is a fixed identifier — the bounded set is what keeps TSDB cardinality
// controlled.

/// hrProcessorLoad — HOST-RESOURCES-MIB per-processor load %, walked as a table column.
/// The standard cross-vendor CPU metric (net-snmp/host agents); network gear that lacks
/// HOST-RESOURCES simply returns no rows for it (skipped by the poller). Module-internal: used by
/// the built-in catalog builder below, not part of the crate's public OID surface (cf. the
/// re-exported [`OID_IF_HIGH_SPEED`], which the poller references directly).
const OID_HR_PROCESSOR_LOAD: &str = "1.3.6.1.2.1.25.3.3.1.2";

/// ifHighSpeed — ifXTable interface speed in **units of 1,000,000 bits/sec** (Mbps). Required
/// for links faster than the 32-bit `ifSpeed` gauge can report (it saturates at 4,294,967,295,
/// ~4.29 Gbps). The poller walks this alongside `ifSpeed` to resolve the effective bandwidth
/// stored in `interfaces.if_speed` (see [`InterfaceField::Speed`]).
pub const OID_IF_HIGH_SPEED: &str = "1.3.6.1.2.1.31.1.1.1.15";

/// Table column roots whose rows are indexed by `ifIndex`, so a sample's row key names a real
/// interface.
///
/// **This list is the fact; a row key that looks like an ifIndex is not.** A table walk stores its
/// last OID sub-identifier as the sample's `ifindex` label whatever that sub-identifier actually
/// means (a CPU number, an `entPhysicalIndex`, a storage index), because that label is the only row
/// key the TSDB schema has. On a chassis with hundreds of ports those foreign keys *collide* with
/// real ifIndexes — a Catalyst 9500X reports `cpmCPUTotalIndex` 17 and 18, and that switch has an
/// interface 17 and an interface 18 — so "every row key names an interface" is satisfied by tables
/// that have nothing to do with interfaces. Deciding from the key range therefore promotes chassis
/// CPU, PoE budget and PSU state to per-interface values, which is a claim about a port that was
/// never measured.
///
/// Nothing outside IF-MIB is on this list today, and that is not an oversight: every vendor table
/// in [`builtin_templates`] is keyed by an entity, a pool, a peer address or a sensor. A table that
/// genuinely is `INDEX { ifIndex }` belongs here — add it deliberately, with the MIB's `INDEX`
/// clause as the reason.
const IFINDEX_INDEXED_TABLE_ROOTS: &[&str] = &[
    // IF-MIB ifTable — INDEX { ifIndex }
    "1.3.6.1.2.1.2.2.1",
    // IF-MIB ifXTable — INDEX { ifIndex } (an augment of ifTable)
    "1.3.6.1.2.1.31.1.1.1",
];

/// Whether a [`CollectionKind::Table`] column's rows are interfaces, from its OID.
///
/// Takes the column base as stored on the item (`1.3.6.1.2.1.2.2.1.14`) and also accepts a bare
/// table root. Anything not under [`IFINDEX_INDEXED_TABLE_ROOTS`] is not an interface table — see
/// that constant for why the alternative (inspecting the row keys) is unsound.
#[must_use]
pub fn table_rows_are_interfaces(oid: &str) -> bool {
    IFINDEX_INDEXED_TABLE_ROOTS
        .iter()
        .any(|root| crate::oid::is_at_or_under(oid, root))
}

/// Whether one collection item's samples name an **interface**, so a reader may break them out per
/// port rather than only aggregating them node-wide.
///
/// The three kinds answer differently, and only one of them answers from its OID:
///
/// * `Scalar` — one value for the node. Never per-interface.
/// * `Table` — [`table_rows_are_interfaces`] on the column base. Read that constant's note before
///   assuming the row keys could have answered this instead; they cannot.
/// * `Optical` — the *kind* cannot decide, because since ADR-070 the Cisco sensor walk publishes
///   two different shapes from one entry OID: the two power metrics, which the poller attaches to a
///   resolved ifIndex (ADR-062 decision 3), and `cisco_temp_c`, which is deliberately the sensors
///   in that table that reach **no** port and stays keyed by `entPhysicalIndex`. So the metric name
///   decides. ⚠️ A new per-interface optical metric must be named here; the failure is silent
///   (an interface metric that only ever aggregates), which is why the core-side golden list
///   `the_builtin_catalog_calls_exactly_the_if_mib_columns_per_interface` enumerates the answer.
#[must_use]
pub fn item_publishes_per_interface(item: &CollectionItem) -> bool {
    match item.kind {
        CollectionKind::Scalar => false,
        CollectionKind::Table => table_rows_are_interfaces(&item.oid),
        CollectionKind::Optical => {
            item.metric_name == METRIC_IF_RX_POWER_DBM || item.metric_name == METRIC_IF_TX_POWER_DBM
        }
        // 🚨 A WLAN item answers from its **metric name**, because one kind now carries three
        // shapes (ADR-064). The AP walk publishes a node-level flag and an inventory; the SSID
        // walk publishes a row per SSID on the controller; the radio walk publishes a slot per
        // radio on each AP — and only the third is a port, in the sense an interface-tier
        // threshold rule means. Answering `false` for it would leave `is_per_interface` false
        // and every radio judged as a table row, which is the trap ADR-064 wrote down for
        // itself before this increment existed.
        CollectionKind::Wlan => {
            crate::wlan::WLAN_RADIO_METRICS.contains(&item.metric_name.as_str())
        }
    }
}

/// Bytes received on an interface, raw (ADR-012).
///
/// A constant because a **second** producer names it now: a wireless radio publishes its air
/// traffic under the IF-MIB names so it draws like any other port (ADR-064 R9). Written as a
/// literal in both places, a rename would move the catalogue and leave the radio publishing to a
/// series nothing reads.
pub const METRIC_IF_HC_IN_OCTETS: &str = "if_hc_in_octets";
/// Bytes sent on an interface, raw. See [`METRIC_IF_HC_IN_OCTETS`].
pub const METRIC_IF_HC_OUT_OCTETS: &str = "if_hc_out_octets";
/// An interface's operational status, the IF-MIB enumeration: 1 up, 2 down.
pub const METRIC_IF_OPER_STATUS: &str = "if_oper_status";

/// The standard scalar + interface-table metrics collected by default.
///
/// Scalar: sysUpTime. Table (per-interface, ifXTable/ifTable columns): 64-bit octet
/// counters, 64-bit unicast packet counters, error counters, discard counters, oper status, and
/// high-speed. Counters are stored **raw**; utilization is derived from `rate()` at query time
/// (ADR-012).
#[must_use]
pub fn builtin_catalog() -> Vec<CollectionItem> {
    let scalar = |metric: &str, oid: &str, mk: MetricKind| CollectionItem {
        metric_name: metric.to_owned(),
        oid: oid.to_owned(),
        kind: CollectionKind::Scalar,
        metric_kind: mk,
    };
    let table = |metric: &str, oid: &str, mk: MetricKind| CollectionItem {
        metric_name: metric.to_owned(),
        oid: oid.to_owned(),
        kind: CollectionKind::Table,
        metric_kind: mk,
    };
    vec![
        scalar(
            "snmp_sys_uptime_ticks",
            crate::oid::SYS_UPTIME_0,
            MetricKind::Gauge,
        ),
        // ifXTable high-capacity octet counters (64-bit) — preferred over ifInOctets.
        table(
            METRIC_IF_HC_IN_OCTETS,
            "1.3.6.1.2.1.31.1.1.1.6",
            MetricKind::Counter,
        ),
        table(
            METRIC_IF_HC_OUT_OCTETS,
            "1.3.6.1.2.1.31.1.1.1.10",
            MetricKind::Counter,
        ),
        // ifXTable high-capacity unicast *packet* counters (64-bit), the pps counterpart to the
        // octet counters above — a device's forwarding ceiling is often a packet rate, not a bit
        // rate, so a link with bandwidth to spare can still be saturated (ADR-060). Same table as
        // the octets, so this costs no vendor coverage. Unicast only, deliberately: multicast and
        // broadcast (.8/.9/.12/.13) would triple the added series for a fraction of the traffic on
        // a normal link, and cardinality is the single biggest design risk (ADR-011). The API
        // spells the limitation into the field name (`in_ucast_pps`) rather than hiding it, so a
        // later total can be *added* instead of silently redefining an existing number.
        table(
            "if_hc_in_ucast_pkts",
            "1.3.6.1.2.1.31.1.1.1.7",
            MetricKind::Counter,
        ),
        table(
            "if_hc_out_ucast_pkts",
            "1.3.6.1.2.1.31.1.1.1.11",
            MetricKind::Counter,
        ),
        // ifTable error + discard counters. Discards (congestion/queue drops) complement the
        // error counters and are stored raw; rates are derived via rate() at query time.
        table("if_in_errors", "1.3.6.1.2.1.2.2.1.14", MetricKind::Counter),
        table("if_out_errors", "1.3.6.1.2.1.2.2.1.20", MetricKind::Counter),
        table(
            "if_in_discards",
            "1.3.6.1.2.1.2.2.1.13",
            MetricKind::Counter,
        ),
        table(
            "if_out_discards",
            "1.3.6.1.2.1.2.2.1.19",
            MetricKind::Counter,
        ),
        // ifOperStatus / ifAdminStatus (1=up) and ifHighSpeed (Mbps) as gauges. Admin status lets
        // alerting tell an intentionally-shut port (admin-down) from an unplanned outage.
        table(
            METRIC_IF_OPER_STATUS,
            "1.3.6.1.2.1.2.2.1.8",
            MetricKind::Gauge,
        ),
        table("if_admin_status", "1.3.6.1.2.1.2.2.1.7", MetricKind::Gauge),
        table("if_high_speed", OID_IF_HIGH_SPEED, MetricKind::Gauge),
        // hrProcessorLoad — standard per-CPU load % (HOST-RESOURCES-MIB). Best-effort across
        // vendors; absent on devices without HOST-RESOURCES (returns no rows). Surfaced as a
        // node-level CPU% via the query-time `max()` aggregate.
        table(
            "hr_processor_load",
            OID_HR_PROCESSOR_LOAD,
            MetricKind::Gauge,
        ),
    ]
}

/// The declared [`MetricKind`] of a built-in catalog metric, or `None` when `name` is not
/// in the built-in catalog. This is how the API layer asks "is this metric a raw counter?"
/// without re-spelling the catalog's names anywhere else.
#[must_use]
pub fn builtin_metric_kind(name: &str) -> Option<MetricKind> {
    builtin_catalog()
        .into_iter()
        .find(|i| i.metric_name == name)
        .map(|i| i.metric_kind)
}

/// The standard interface-metadata columns (ifName, ifAlias, ifSpeed) and their OID bases.
///
/// Walked alongside the numeric columns to populate the PostgreSQL `interfaces` table; these
/// never become TSDB series. The `Speed` column sends the 32-bit `ifSpeed` OID, but the poller
/// also walks [`OID_IF_HIGH_SPEED`] and resolves the **effective** bandwidth (so >4.29 Gbps
/// links are correct) before storing it — see [`InterfaceField::Speed`]. The OID list here is
/// the bus contract; keep it stable for N/N-1 compatibility.
#[must_use]
pub fn builtin_interface_meta_columns() -> Vec<(InterfaceField, &'static str)> {
    vec![
        (InterfaceField::Name, "1.3.6.1.2.1.31.1.1.1.1"),
        (InterfaceField::Alias, "1.3.6.1.2.1.31.1.1.1.18"),
        (InterfaceField::Speed, "1.3.6.1.2.1.2.2.1.5"),
    ]
}

// --- Built-in collection templates + device profiles --------------------------------
//
// Collection templates are reusable, named metric bundles (the design's middle layer:
// MIB → Collection templates → Device profile references). A device profile is just a set
// of attached templates (it holds no raw OIDs). Core seeds these templates and links the
// built-in profiles to them, so binding a profile (+ an SNMP credential) yields graphs out
// of the box. The generic interface set works on virtually any SNMP agent; the vendor
// columns are *best-effort* common OIDs (walked as table columns so we don't guess an
// instance index) — an OID a device lacks is simply skipped by the poller.

/// A named, reusable collection template and the metrics it bundles.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinTemplate {
    /// Display name (unique).
    pub name: &'static str,
    /// One-line description.
    pub description: &'static str,
    /// The metrics this template collects.
    pub items: Vec<CollectionItem>,
}

/// A built-in device profile: a name, its functional category + vendor, and the template
/// names it references (it holds no raw OIDs — templates do).
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinProfile {
    /// Display name shown in Device profiles.
    pub name: &'static str,
    /// Functional role — the primary split axis / UI grouping.
    pub category: ProfileCategory,
    /// Vendor label (descriptive metadata only — never a TSDB label).
    pub vendor: Option<&'static str>,
    /// Names of the [`builtin_templates`] this profile attaches (empty ⇒ ICMP-only).
    pub templates: Vec<&'static str>,
}

/// A vendor table column (CPU/mem usage etc.), walked per-entity like the interface table.
fn vendor_table(metric: &str, oid: &str) -> CollectionItem {
    CollectionItem {
        metric_name: metric.to_owned(),
        oid: oid.to_owned(),
        kind: CollectionKind::Table,
        metric_kind: MetricKind::Gauge,
    }
}

/// A vendor scalar gauge (a `.0`-instance OID fetched with GET — e.g. FortiGate's
/// `fgSysCpuUsage`). The OID must include the trailing instance (usually `.0`).
fn vendor_scalar(metric: &str, oid: &str) -> CollectionItem {
    CollectionItem {
        metric_name: metric.to_owned(),
        oid: oid.to_owned(),
        kind: CollectionKind::Scalar,
        metric_kind: MetricKind::Gauge,
    }
}

/// A vendor scalar **counter** (a `.0`-instance counter OID — e.g. IPsec global octets). Stored
/// raw; bandwidth/throughput is derived via `rate()` at query time (ADR-012), never by the poller.
fn vendor_scalar_counter(metric: &str, oid: &str) -> CollectionItem {
    CollectionItem {
        metric_name: metric.to_owned(),
        oid: oid.to_owned(),
        kind: CollectionKind::Scalar,
        metric_kind: MetricKind::Counter,
    }
}

// ── Template names (referenced by both templates and profiles below) ────────────────
// Three tiers: role-base (vendor-neutral standard MIBs), vendor-health (per-NOS CPU/mem/
// temp), and role-KPI (functional: firewall sessions etc.). A profile composes one base +
// (optionally) a vendor-health + a role-KPI template. Every name is unique.

/// Standard SNMP template name — the cross-vendor system + interface set every SNMP profile
/// builds on (sysUpTime + interface counters/errors/status + generic `hrProcessorLoad`).
pub const TEMPLATE_STANDARD_SNMP: &str = "Standard SNMP";

/// The built-in profile a device that answers SNMP but matches no classification rule falls back
/// to. The classifier looks it up **by this name**, and the profile list marks it `fallback` from
/// the same constant (ADR-231), so the name is load-bearing: never rename the built-in.
pub const GENERIC_SNMP_PROFILE: &str = "Generic SNMP";

/// The built-in profile for HP's ProVision switches — ProCurve, later ArubaOS-Switch: the 2530,
/// 2920 and their kin (ADR-273). Named here because the classification rule and the oxidized model
/// table both point at it.
pub const HPE_PROVISION_PROFILE: &str = "HPE ProVision switch";

// Role-base (vendor-neutral).
const T_HOST_RESOURCES: &str = "Host resources";
const T_ENTITY_SENSORS: &str = "Entity sensors";
const T_CISCO_SENSORS: &str = "Cisco chassis temperature";
const T_CISCO_ENV_STATE: &str = "Cisco fan/power state";
const T_POE: &str = "PoE (POWER-ETHERNET-MIB)";
const T_BGP: &str = "BGP peers";
const T_UPS: &str = "UPS (RFC1628)";
const T_PRINTER: &str = "Printer (Printer-MIB)";

// Vendor-health (per NOS).
const T_CISCO_IOS: &str = "Cisco IOS/IOS-XE health";
const T_CISCO_NXOS: &str = "Cisco NX-OS health";
const T_CISCO_XR: &str = "Cisco IOS-XR health";
const T_CISCO_ASA: &str = "Cisco ASA health";
const T_JUNIPER: &str = "Juniper Junos health";
const T_HUAWEI: &str = "Huawei VRP health";
const T_FORTINET: &str = "Fortinet FortiOS health";
const T_MIKROTIK: &str = "MikroTik RouterOS health";
const T_NETSNMP: &str = "Linux Net-SNMP (UCD)";
const T_HPE_PROVISION: &str = "HPE ProVision health";
/// The clock alone, for a Cisco profile that carries no IOS health template (ADR-280 decision 7).
const T_CISCO_CLOCK: &str = "Cisco device clock";
/// CPU and memory of a Cisco wireless controller, whichever OS it runs (ADR-298 decision 5).
const T_CISCO_WLC: &str = "Cisco WLC health";
/// How long the SNMP engine has been up, in seconds (ADR-048 Inc.2 decision I).
const T_ENGINE_UPTIME: &str = "SNMP engine uptime";

// Role-KPI (functional).
const T_ASA_SESSIONS: &str = "Cisco ASA sessions";
const T_HUAWEI_USG_SESSIONS: &str = "Huawei USG sessions";
/// A wireless controller's own totals — APs and clients — read as scalars (ADR-064 increment A).
/// The AP table walk is a template of its own, named by [`crate::WlanFlavor::template_name`].
/// Vendor-prefixed in name only: the metric names it publishes are the vendor-neutral
/// `wlan_controller_*`, so a Cisco or Aruba flavor later maps its OIDs onto the same series.
const T_HUAWEI_WLAN_CTL: &str = "Huawei WLAN controller (AC)";

// Role-KPI (VPN) — firewalls used as VPN heads. Cisco RA/IPsec reuse across ASA + FTD (+ IOS
// IPsec gateways); Fortinet/Palo Alto carry their own VPN counters.
const T_CISCO_RA_VPN: &str = "Cisco remote-access VPN";
const T_CISCO_IPSEC: &str = "Cisco IPsec tunnels";
const T_FORTINET_VPN: &str = "Fortinet VPN";
const T_PANOS: &str = "Palo Alto sessions/VPN";

// ── Optical transceiver (DDM/DOM) — one per vendor dialect (ADR-062) ────────────────
// A fourth tier. Split by dialect rather than folded into the vendor-health templates above
// because the *reading* differs, not just the OID: see `OpticalFlavor`. Each carries the same
// two metric names, so a node bound to two of them by mistake still produces one series pair.
const T_OPTICAL_STD: &str = "Optical transceivers (ENTITY-SENSOR)";
const T_OPTICAL_CISCO: &str = "Optical transceivers (Cisco)";
const T_OPTICAL_HUAWEI: &str = "Optical transceivers (Huawei)";
const T_OPTICAL_JUNIPER: &str = "Optical transceivers (Juniper)";
const T_OPTICAL_H3C: &str = "Optical transceivers (H3C/Comware)";

/// The built-in collection templates shipped with Yagra (seeded on startup).
///
/// Three tiers (see the name constants above). Vendor OIDs are best-effort common columns
/// walked per-entity; an OID a device lacks is simply skipped by the poller. Long-tail
/// vendors carry only the standard-MIB templates — vendor OIDs are added later as data via
/// the template CRUD, no code change.
#[must_use]
pub fn builtin_templates() -> Vec<BuiltinTemplate> {
    vec![
        // ── Role-base (vendor-neutral standard MIBs) ──
        BuiltinTemplate {
            name: TEMPLATE_STANDARD_SNMP,
            description:
                "System uptime + per-interface traffic (bits and packets), errors, discards, \
                 and status (any SNMP agent).",
            items: builtin_catalog(),
        },
        BuiltinTemplate {
            name: T_HOST_RESOURCES,
            description: "HOST-RESOURCES-MIB storage used/size and process count, plus TCP-MIB \
                 established connections (servers, hosts, NAS).",
            items: vec![
                vendor_table("hr_storage_used", "1.3.6.1.2.1.25.2.3.1.6"),
                vendor_table("hr_storage_size", "1.3.6.1.2.1.25.2.3.1.5"),
                vendor_scalar("hr_system_processes", "1.3.6.1.2.1.25.1.6.0"),
                // TCP-MIB tcpCurrEstab — current established TCP connections; a vendor-neutral
                // load signal available on virtually every host/appliance SNMP agent.
                vendor_scalar("tcp_curr_estab", "1.3.6.1.2.1.6.9.0"),
                // The host's own uptime, which tells a device restart from an `snmpd` restart
                // (ADR-048). Here rather than in the standard set: that one's scalar GET holds
                // `sysUpTime` alone, and most network gear does not implement this OID.
                vendor_scalar(
                    crate::device_restart::HOST_UPTIME,
                    crate::device_restart::HOST_UPTIME_OID,
                ),
            ],
        },
        BuiltinTemplate {
            name: T_ENTITY_SENSORS,
            description: "ENTITY-SENSOR-MIB physical sensor values (temperature/fan/voltage).",
            items: vec![vendor_table("ent_sensor_value", "1.3.6.1.2.1.99.1.1.1.4")],
        },
        BuiltinTemplate {
            name: T_BGP,
            description: "BGP4-MIB per-peer session and admin state (routers).",
            items: vec![
                vendor_table("bgp_peer_state", "1.3.6.1.2.1.15.3.1.2"),
                vendor_table("bgp_peer_admin_status", "1.3.6.1.2.1.15.3.1.3"),
            ],
        },
        BuiltinTemplate {
            name: T_UPS,
            description:
                "UPS-MIB (RFC1628) battery status, runtime/charge remaining, and output load.",
            items: vec![
                vendor_scalar("ups_battery_status", "1.3.6.1.2.1.33.1.2.1.0"),
                vendor_scalar("ups_minutes_remaining", "1.3.6.1.2.1.33.1.2.3.0"),
                vendor_scalar("ups_charge_remaining_pct", "1.3.6.1.2.1.33.1.2.4.0"),
                vendor_table("ups_output_load_pct", "1.3.6.1.2.1.33.1.4.4.1.5"),
            ],
        },
        BuiltinTemplate {
            name: T_PRINTER,
            description: "Printer-MIB marker page count and alert severity (network printers).",
            items: vec![
                vendor_table("prt_marker_life_count", "1.3.6.1.2.1.43.10.2.1.4"),
                vendor_table("prt_alert_severity", "1.3.6.1.2.1.43.18.1.1.2"),
            ],
        },
        // ── Vendor-health (per NOS) ──
        BuiltinTemplate {
            name: T_CISCO_IOS,
            description: "Cisco IOS/IOS-XE CPU (cpmCPUTotal5minRev), memory used/free across the \
                 three MIBs different Catalyst generations answer, and chassis temperature.",
            items: vec![
                vendor_table("cisco_cpu_5min", "1.3.6.1.4.1.9.9.109.1.1.1.1.8"),
                // ⚠️ Three memory families, deliberately (ADR-070 decision 4). ciscoMemoryPool
                // answers on 2960X/3560 and returns **0 rows on Catalyst 9000**; cpmCPUMemory and
                // cempMemPool answer on Catalyst 9000 and return 0 rows on 2960X. The poller skips
                // an OID a device does not implement, so listing all three is what makes one
                // template cover both generations — and the asymmetry is why: adding is free,
                // removing would need a migration and would strand whichever generation lost.
                vendor_table("cisco_mem_used", "1.3.6.1.4.1.9.9.48.1.1.1.5"),
                vendor_table("cisco_mem_free", "1.3.6.1.4.1.9.9.48.1.1.1.6"),
                vendor_table("cisco_cpu_mem_used", "1.3.6.1.4.1.9.9.109.1.1.1.1.12"),
                vendor_table("cisco_cpu_mem_free", "1.3.6.1.4.1.9.9.109.1.1.1.1.13"),
                vendor_table("cisco_cemp_mem_used", "1.3.6.1.4.1.9.9.221.1.1.1.1.18"),
                vendor_table("cisco_cemp_mem_free", "1.3.6.1.4.1.9.9.221.1.1.1.1.20"),
                vendor_table("cisco_env_temp", "1.3.6.1.4.1.9.9.13.1.3.1.3"),
                // When running last changed and when startup was last written (ADR-222). Core
                // turns the pair into `config_unsaved_seconds` at ingest; see `config_unsaved`.
                vendor_scalar(
                    crate::config_unsaved::RUNNING_CHANGED,
                    crate::config_unsaved::RUNNING_CHANGED_OID,
                ),
                vendor_scalar(
                    crate::config_unsaved::STARTUP_CHANGED,
                    crate::config_unsaved::STARTUP_CHANGED_OID,
                ),
                // The device's clock against the poller's (ADR-280). `cntpSysClock` is an NTP
                // timestamp the numeric GET cannot read, so the poller reads it raw; see
                // `device_clock`. IOS-XE answers it, classic IOS 15.2 does not.
                vendor_scalar(
                    crate::device_clock::METRIC,
                    crate::device_clock::CISCO_NTP_SYS_CLOCK,
                ),
            ],
        },
        BuiltinTemplate {
            name: T_CISCO_NXOS,
            description: "Cisco NX-OS CPU and memory. The CISCO-SYSTEM-EXT-MIB scalars first, \
                 then the CISCO-PROCESS/ENHANCED-MEMPOOL columns real Nexus hardware answers.",
            items: vec![
                // ⚠️ These two return **nothing** on a real Nexus — measured 0 rows on the lab N3K
                // walk (ADR-070). They are kept rather than removed because removing an item needs
                // a migration, and two scalar GETs that a device ignores cost nothing measurable.
                // If a future NX-OS build does answer them, it costs nothing to have asked.
                vendor_scalar("nxos_cpu_util", "1.3.6.1.4.1.9.9.305.1.1.1.0"),
                vendor_scalar("nxos_mem_util", "1.3.6.1.4.1.9.9.305.1.1.2.0"),
                // What the N3K actually answers: cpmCPUTotal5minRev = 14 %, cempMemPoolHCUsed =
                // 2589782016 bytes. Both are the **same OIDs Yagra already uses for IOS-XR and
                // ASA**, so this needed no new research — only the observation that NX-OS is in
                // that family too. Sharing `cisco_cpu_5min` also lights the Device-health CPU
                // gauge, which already lists that name among its candidates.
                vendor_table("cisco_cpu_5min", "1.3.6.1.4.1.9.9.109.1.1.1.1.8"),
                vendor_table("cisco_cemp_mem_used", "1.3.6.1.4.1.9.9.221.1.1.1.1.18"),
                vendor_table("cisco_cemp_mem_free", "1.3.6.1.4.1.9.9.221.1.1.1.1.20"),
                // The device's clock (ADR-280), measured on a Nexus 3000 recording.
                vendor_scalar(
                    crate::device_clock::METRIC,
                    crate::device_clock::CISCO_NTP_SYS_CLOCK,
                ),
            ],
        },
        BuiltinTemplate {
            name: T_CISCO_XR,
            description: "Cisco IOS-XR CPU (cpmCPUTotal5minRev) and enhanced memory-pool \
                 used/free.",
            items: vec![
                vendor_table("cisco_cpu_5min", "1.3.6.1.4.1.9.9.109.1.1.1.1.8"),
                vendor_table("cisco_cemp_mem_used", "1.3.6.1.4.1.9.9.221.1.1.1.1.18"),
                // Used alone is a number with no denominator — the Device-health memory card needs
                // a pair to show "2.4 GB / 3.9 GB". Measured present wherever `used` is: 12 rows on
                // the lab ASR9010, 9 on the ASA, 2 on Catalyst 9000, 1 on the N3K.
                vendor_table("cisco_cemp_mem_free", "1.3.6.1.4.1.9.9.221.1.1.1.1.20"),
            ],
        },
        BuiltinTemplate {
            name: T_CISCO_ASA,
            description: "Cisco ASA CPU (cpmCPUTotal5minRev) and enhanced memory-pool used/free.",
            items: vec![
                vendor_table("cisco_cpu_5min", "1.3.6.1.4.1.9.9.109.1.1.1.1.8"),
                vendor_table("cisco_cemp_mem_used", "1.3.6.1.4.1.9.9.221.1.1.1.1.18"),
                vendor_table("cisco_cemp_mem_free", "1.3.6.1.4.1.9.9.221.1.1.1.1.20"),
            ],
        },
        BuiltinTemplate {
            name: T_JUNIPER,
            description: "Juniper jnxOperating CPU (1-min), buffer utilization %, and temperature.",
            items: vec![
                vendor_table("juniper_cpu_1min", "1.3.6.1.4.1.2636.3.1.13.1.8"),
                vendor_table("juniper_buffer_util", "1.3.6.1.4.1.2636.3.1.13.1.11"),
                vendor_table("juniper_temp", "1.3.6.1.4.1.2636.3.1.13.1.7"),
            ],
        },
        BuiltinTemplate {
            name: T_HUAWEI,
            description:
                "Huawei VRP entity CPU/memory usage %, RAM total+free bytes, and temperature.",
            items: vec![
                vendor_table("huawei_cpu_usage", "1.3.6.1.4.1.2011.5.25.31.1.1.1.1.5"),
                vendor_table("huawei_mem_usage", "1.3.6.1.4.1.2011.5.25.31.1.1.1.1.7"),
                // HUAWEI-MEMORY-MIB hwMemoryDevTable, 64-bit columns = actual RAM bytes, so the UI
                // can show used/total ("2.6 GB / 3.4 GB"). The entity-extent hwEntityMemSize (.6)
                // returns a bogus small value on YunShan OS, so we don't use it. used = total − free.
                vendor_table("huawei_mem_total", "1.3.6.1.4.1.2011.6.3.5.1.1.8"),
                vendor_table("huawei_mem_free", "1.3.6.1.4.1.2011.6.3.5.1.1.9"),
                vendor_table("huawei_temp", "1.3.6.1.4.1.2011.5.25.31.1.1.1.1.11"),
                // The device's clock in UTC, as text (ADR-280). Measured on YunShan; whether VRP,
                // USG and AC answer it is not known yet, and a device that does not costs nothing.
                vendor_scalar(
                    crate::device_clock::METRIC,
                    crate::device_clock::HUAWEI_UTC_TIME,
                ),
            ],
        },
        BuiltinTemplate {
            name: T_FORTINET,
            description: "FortiGate system CPU/memory usage % and active session count.",
            items: vec![
                vendor_scalar("fortinet_cpu_usage", "1.3.6.1.4.1.12356.101.4.1.3.0"),
                vendor_scalar("fortinet_mem_usage", "1.3.6.1.4.1.12356.101.4.1.4.0"),
                vendor_scalar("fortinet_sessions", "1.3.6.1.4.1.12356.101.4.1.8.0"),
            ],
        },
        BuiltinTemplate {
            name: T_MIKROTIK,
            description: "MikroTik RouterOS processor temperature and voltage (mtxrHealth).",
            items: vec![
                vendor_scalar("mikrotik_cpu_temp", "1.3.6.1.4.1.14988.1.1.3.10.0"),
                vendor_scalar("mikrotik_voltage", "1.3.6.1.4.1.14988.1.1.3.8.0"),
            ],
        },
        BuiltinTemplate {
            name: T_NETSNMP,
            description: "Linux/Unix Net-SNMP (UCD) CPU idle %, real-memory total/available, \
                 load averages, swap, and per-disk usage %.",
            items: vec![
                vendor_scalar("ucd_cpu_idle_pct", "1.3.6.1.4.1.2021.11.11.0"),
                vendor_scalar("ucd_mem_total_kb", "1.3.6.1.4.1.2021.4.5.0"),
                vendor_scalar("ucd_mem_avail_kb", "1.3.6.1.4.1.2021.4.6.0"),
                // laLoadInt (load average ×100 as an integer) for the 1/5/15-min instances — the
                // classic Unix saturation signal. Stored as-is; the UI scales ÷100 to a real load.
                vendor_scalar("ucd_load_1min", "1.3.6.1.4.1.2021.10.1.5.1"),
                vendor_scalar("ucd_load_5min", "1.3.6.1.4.1.2021.10.1.5.2"),
                vendor_scalar("ucd_load_15min", "1.3.6.1.4.1.2021.10.1.5.3"),
                // Swap total/available (KB) and per-mount disk usage % (dskTable column, walked).
                vendor_scalar("ucd_swap_total_kb", "1.3.6.1.4.1.2021.4.3.0"),
                vendor_scalar("ucd_swap_avail_kb", "1.3.6.1.4.1.2021.4.4.0"),
                vendor_table("ucd_disk_used_pct", "1.3.6.1.4.1.2021.9.1.9"),
            ],
        },
        // ── Role-KPI (functional) ──
        BuiltinTemplate {
            name: T_ASA_SESSIONS,
            description: "Cisco ASA current connection count (CISCO-FIREWALL-MIB).",
            items: vec![vendor_table(
                "asa_current_connections",
                "1.3.6.1.4.1.9.9.147.1.2.2.2.1.5",
            )],
        },
        BuiltinTemplate {
            name: T_HUAWEI_USG_SESSIONS,
            description: "Huawei USG firewall session counts: the total, the TCP/UDP/ICMP \
                 breakdown, half-open connections, and the since-boot connection counter \
                 (HUAWEI-SECURITY-STAT-MIB).",
            // ⚠️ Most of these are gauges despite the MIB typing every one of them Counter64:
            // they are instantaneous levels that rise and fall, so they are stored as-is with no
            // rate() at query time. The one genuine counter is called out below.
            items: vec![
                vendor_table(
                    "huawei_usg_total_sessions",
                    "1.3.6.1.4.1.2011.6.122.15.1.2.1.4",
                ),
                // hwSecStatMonCurSessSpeed. ⚠️ Kept, but it is a poor signal and the counter below
                // is the one to read: it is a **one-second instantaneous rate sampled every five
                // minutes**, so on the lab USG 8 of 13 samples were 0 and the rest were spikes.
                // Removing it would need a migration; the WebUI prefers the derived rate instead.
                vendor_table(
                    "huawei_usg_session_setup_rate",
                    "1.3.6.1.4.1.2011.6.122.15.1.2.1.3",
                ),
                // hwSecStatMonTotalBootConnNum — connections since boot. A **real** monotonic
                // counter, so the setup rate becomes rate() at query time (ADR-012) instead of a
                // one-second sample that mostly reads zero.
                vendor_scalar_counter(
                    "huawei_usg_session_total",
                    "1.3.6.1.4.1.2011.6.122.15.1.2.1.1.0",
                ),
                // hwSecStatMonHalfConn. ⚠️ **Not a protocol** — incomplete (half-open) sessions.
                // The ADR first read .5–.8 as a four-way protocol split because their sum tracked
                // the total; the MIB says otherwise, and this one is the more useful of the four:
                // a climbing half-open count is what a SYN flood looks like.
                vendor_table(
                    "huawei_usg_half_open_sessions",
                    "1.3.6.1.4.1.2011.6.122.15.1.2.1.5",
                ),
                vendor_table(
                    "huawei_usg_tcp_sessions",
                    "1.3.6.1.4.1.2011.6.122.15.1.2.1.6",
                ),
                vendor_table(
                    "huawei_usg_udp_sessions",
                    "1.3.6.1.4.1.2011.6.122.15.1.2.1.7",
                ),
                vendor_table(
                    "huawei_usg_icmp_sessions",
                    "1.3.6.1.4.1.2011.6.122.15.1.2.1.8",
                ),
            ],
        },
        // ── Role-KPI (VPN) — appended at end so existing template seed-ids don't shift ──
        BuiltinTemplate {
            name: T_CISCO_RA_VPN,
            description:
                "Cisco remote-access VPN (AnyConnect/SSL/IPsec-RA) active sessions, users, \
                 and traffic (CISCO-REMOTE-ACCESS-MONITOR-MIB) — ASA/FTD VPN concentrators.",
            // Counts are gauges; the octet totals are counters (bandwidth via rate() at query time).
            items: vec![
                vendor_scalar("cisco_ra_sessions", "1.3.6.1.4.1.9.9.392.1.3.1.0"),
                vendor_scalar("cisco_ra_users", "1.3.6.1.4.1.9.9.392.1.3.3.0"),
                vendor_scalar_counter("cisco_ra_in_octets", "1.3.6.1.4.1.9.9.392.1.3.7.0"),
                vendor_scalar_counter("cisco_ra_out_octets", "1.3.6.1.4.1.9.9.392.1.3.9.0"),
            ],
        },
        BuiltinTemplate {
            name: T_CISCO_IPSEC,
            description: "Cisco site-to-site IPsec/IKE active tunnel counts and 64-bit throughput \
                 (CISCO-IPSEC-FLOW-MONITOR-MIB) — ASA and IOS/IOS-XR IPsec gateways.",
            items: vec![
                vendor_scalar("cisco_ike_active_tunnels", "1.3.6.1.4.1.9.9.171.1.2.1.1.0"),
                vendor_scalar(
                    "cisco_ipsec_active_tunnels",
                    "1.3.6.1.4.1.9.9.171.1.3.1.1.0",
                ),
                vendor_scalar_counter("cisco_ipsec_in_octets", "1.3.6.1.4.1.9.9.171.1.3.1.4.0"),
                vendor_scalar_counter("cisco_ipsec_out_octets", "1.3.6.1.4.1.9.9.171.1.3.1.17.0"),
            ],
        },
        BuiltinTemplate {
            name: T_FORTINET_VPN,
            description:
                "FortiGate IPsec tunnels up and SSL-VPN logged-in users (FORTINET-FORTIGATE-MIB).",
            items: vec![
                vendor_scalar("fortinet_vpn_tunnels_up", "1.3.6.1.4.1.12356.101.12.1.1.0"),
                // SSL-VPN logged-in users is a per-VDOM table column — walked, collapsed node-wide.
                vendor_table("fortinet_sslvpn_users", "1.3.6.1.4.1.12356.101.12.2.3.1.2"),
            ],
        },
        BuiltinTemplate {
            name: T_PANOS,
            description: "Palo Alto PAN-OS active sessions, session-table utilization %, and \
                 GlobalProtect connected tunnels (PAN-COMMON-MIB).",
            items: vec![
                vendor_scalar("panos_sessions_active", "1.3.6.1.4.1.25461.2.1.2.3.1.0"),
                vendor_scalar("panos_session_util_pct", "1.3.6.1.4.1.25461.2.1.2.3.2.0"),
                vendor_scalar("panos_gp_active_tunnels", "1.3.6.1.4.1.25461.2.1.2.5.1.3.0"),
            ],
        },
        // ── Optical transceivers (ADR-062) ──
        // ⚠️ APPEND-ONLY, and this is the one array in this file where that matters: `repo.rs`
        // derives each template's seed id from its **index here** (`SeedRange::CollectionTemplates
        // .id(i)`), so inserting above re-keys every template after it and silently breaks the
        // profile→template links of existing deployments. `builtin_profiles` has an end-of-array
        // guard test; this array has none, so the discipline is on the reader.
        //
        // Each template's items are `Optical`, and their `oid` is the dialect's **entry** OID, not
        // a column base — one item does not map to one column here (see `CollectionKind::Optical`).
        // Two items per dialect so the inventory stays honest: `list_node_metrics` joins configured
        // items against real series by metric name, and a single "if_optical_power" family row
        // would report `no_data` forever while the two real series reported `unconfigured`.
        optical_template(OpticalFlavor::EntitySensor),
        optical_template(OpticalFlavor::Huawei),
        optical_template(OpticalFlavor::Juniper),
        optical_template(OpticalFlavor::H3c),
        // ADR-070 decision 1. Appended after H3c so the four ids above keep their array positions.
        optical_template(OpticalFlavor::CiscoEntitySensor),
        // ADR-070 decision 2 — the *other* half of the Cisco dialect's walk.
        //
        // `CollectionKind::Optical` despite not being optical, and deliberately: the kind means
        // "a correlated multi-column sensor walk selected by an entry OID", which is exactly what
        // this is. Sharing the entry OID with the template above means a node carrying both walks
        // the table **once**. Splitting it into a `Table` item instead would store the raw
        // unscaled integer and would include the very SFP rows Issue #66 excluded.
        BuiltinTemplate {
            name: T_CISCO_SENSORS,
            description: "Chassis temperature in degrees Celsius (CISCO-ENTITY-SENSOR-MIB) — the \
                 sensors in that table which are NOT attached to a port, read from the same walk \
                 as the Cisco optical template. Catalyst already reports this through \
                 ciscoEnvMonTemp; attach this to the platforms that do not (NX-OS, IOS-XR).",
            items: vec![CollectionItem {
                metric_name: METRIC_CISCO_TEMP_C.to_owned(),
                oid: OpticalFlavor::CiscoEntitySensor.root_oid().to_owned(),
                kind: CollectionKind::Optical,
                metric_kind: MetricKind::Gauge,
            }],
        },
        // ADR-070 decision 5. Two families in one template, for the same reason decision 4 lists
        // three memory MIBs: Catalyst answers ciscoEnvMon and Nexus does not, Nexus answers
        // cefcFanTray and Catalyst does not, and cefcFRUPower turns out to answer on both. The
        // device skips what it lacks.
        //
        // ⚠️ Stored as the raw enumeration integer, like if_oper_status — this product has no
        // "OID enum value → label" table by design, and the meaning is applied once at the display
        // layer. The _state suffix is load-bearing: analysis/stats.rs::anomaly_usable excludes any
        // metric whose name contains it from anomaly detection, which is right for a discrete code.
        BuiltinTemplate {
            name: T_CISCO_ENV_STATE,
            description: "Cisco fan and power-supply operational state — ciscoEnvMon (Catalyst, \
                 IOS/IOS-XE) and CISCO-ENTITY-FRU-CONTROL (Nexus, and the Catalyst 9000 chassis). \
                 Raw enumeration values; normal is 1 for ciscoEnvMon and 2 (up/on) for FRU.",
            items: vec![
                vendor_table("cisco_fan_state", "1.3.6.1.4.1.9.9.13.1.4.1.3"),
                vendor_table("cisco_psu_state", "1.3.6.1.4.1.9.9.13.1.5.1.3"),
                vendor_table("cisco_fantray_state", "1.3.6.1.4.1.9.9.117.1.4.1.1.1"),
                vendor_table("cisco_fru_power_state", "1.3.6.1.4.1.9.9.117.1.1.2.1.2"),
            ],
        },
        // ADR-070 decision 6. Vendor-neutral (POWER-ETHERNET-MIB), but attached to Catalyst alone:
        // of 1,984 public device walks exactly one carries it, so putting it on every access-switch
        // profile would buy a per-poll empty walk on all of them for no measured return.
        //
        // ⚠️ Chassis totals only. The per-port table is one series per port (ADR-011) and, on the
        // one walk that has this MIB at all, it is absent — so there is nothing to verify against.
        BuiltinTemplate {
            name: T_POE,
            description: "PoE chassis power: what the switch can supply and what it is drawing \
                 (POWER-ETHERNET-MIB, vendor-neutral). Watts.",
            items: vec![
                vendor_table("poe_power_capacity_w", "1.3.6.1.2.1.105.1.3.1.1.2"),
                vendor_table("poe_power_consumed_w", "1.3.6.1.2.1.105.1.3.1.1.4"),
            ],
        },
        // ADR-064 increment A (2026-09-18). Appended at the end: seed ids are array positions.
        //
        // HUAWEI-WLAN-GLOBAL-MIB scalars, measured on the PoC's four AC6508s (V200R024C00SPC100).
        // Vendor-neutral metric names on purpose (ADR-064 R9): Cisco and Aruba controllers expose the
        // same concepts, and a later flavor template maps its own OIDs onto these names so fleet
        // rankings, dashboards and rules work across vendors.
        //
        // 🚨 An HA **standby** AC answers the AP and client counts with the active's values — 30 APs
        // and 16 clients on both members of the measured pair — so summing a pair doubles them. The
        // meaning sentences say so; per-AP totals come from the AP nodes (increment B).
        //
        // Left out, each for a reason: hwWlanGlobalUpSpeed/DownSpeed (`.12.1.2.8/.9`) carry no unit in
        // the MIB and read 0 on the standby — a guessed unit draws a believable wrong line (ADR-062);
        // hwWlanAccessMaxStaNumber (`.12.1.1.3`) is a platform constant (4096); associated STAs
        // (`.12.1.2.2`) equalled the authenticated count on every AC measured; dual-band STAs
        // (`.12.1.2.7`) is a client-capability census; service-normal AP count (`.12.1.5.6`) equalled
        // the joined count and the normal ratio already covers it.
        BuiltinTemplate {
            name: T_HUAWEI_WLAN_CTL,
            description: "Huawei wireless controller totals (HUAWEI-WLAN-GLOBAL-MIB): configured, \
                 joined and licensed access points, the share of APs working normally, online \
                 clients overall and per band, and successful roams. An HA standby reports the \
                 active controller's AP and client counts, so do not add the two together.",
            items: vec![
                vendor_scalar(
                    "wlan_controller_aps_configured",
                    "1.3.6.1.4.1.2011.6.139.12.1.5.7.0",
                ),
                vendor_scalar(
                    METRIC_WLAN_CONTROLLER_APS_JOINED,
                    "1.3.6.1.4.1.2011.6.139.12.1.2.1.0",
                ),
                vendor_scalar(
                    "wlan_controller_ap_license",
                    "1.3.6.1.4.1.2011.6.139.12.1.1.2.0",
                ),
                vendor_scalar(
                    "wlan_controller_ap_normal_pct",
                    "1.3.6.1.4.1.2011.6.139.12.1.5.1.0",
                ),
                vendor_scalar(
                    METRIC_WLAN_CONTROLLER_CLIENTS,
                    "1.3.6.1.4.1.2011.6.139.12.1.2.3.0",
                ),
                vendor_scalar(
                    METRIC_WLAN_CONTROLLER_CLIENTS_2G4,
                    "1.3.6.1.4.1.2011.6.139.12.1.2.5.0",
                ),
                vendor_scalar(
                    METRIC_WLAN_CONTROLLER_CLIENTS_5G,
                    "1.3.6.1.4.1.2011.6.139.12.1.2.6.0",
                ),
                vendor_scalar(
                    METRIC_WLAN_CONTROLLER_CLIENTS_6G,
                    "1.3.6.1.4.1.2011.6.139.12.1.2.13.0",
                ),
                // Integer32 in the MIB but a since-boot total, so a counter: `rate()` turns it into
                // roams per second and absorbs the reset at a reboot (ADR-012). Reads 0 on a standby.
                vendor_scalar_counter(
                    "huawei_wlan_reassoc_success",
                    "1.3.6.1.4.1.2011.6.139.12.1.2.4.0",
                ),
            ],
        },
        // ADR-064 increment B1 (2026-09-18). Appended at the end: seed ids are array positions.
        wlan_ap_template(WlanFlavor::Huawei),
        // ADR-064 increment D (2026-09-18). Appended at the end: seed ids are array positions.
        wlan_ssid_template(WlanFlavor::Huawei),
        // ADR-064 increment C (2026-09-18). Appended at the end: seed ids are array positions.
        wlan_radio_template(WlanFlavor::Huawei),
        // ADR-064 increment F (2026-09-21): the Cisco dialect, AireOS and the 9800 alike. Appended
        // at the end: seed ids are array positions.
        wlan_ap_template(WlanFlavor::CiscoAirespace),
        wlan_ssid_template(WlanFlavor::CiscoAirespace),
        wlan_radio_template(WlanFlavor::CiscoAirespace),
        // ADR-273 (2026-11-29). Appended at the end: seed ids are array positions.
        //
        // Measured on a 2530-24G (YA.16.02): HOST-RESOURCES answers nothing, so this is the only
        // CPU and memory such a switch has. `hpSwitchCpuStat` is a scalar percentage.
        // NETSWITCH-MIB `hpLocalMemTable` is one row per slot (one on a standalone switch, one per
        // member in a stack), in bytes; used = total - free. HP-ICF-CHASSIS `hpicfSensorTable` holds
        // the power supply and the fan, named by its own `hpicfSensorDescr`. The 2530 answers no
        // temperature table, so none is collected here.
        BuiltinTemplate {
            name: T_HPE_PROVISION,
            description: "HPE ProVision (ProCurve / ArubaOS-Switch) CPU usage %, memory total and \
                          free bytes per slot, and the state of each power supply and fan \
                          (1 unknown, 2 bad, 3 warning, 4 good, 5 not present).",
            items: vec![
                vendor_scalar("hp_cpu_usage", "1.3.6.1.4.1.11.2.14.11.5.1.9.6.1.0"),
                vendor_table("hp_mem_total", "1.3.6.1.4.1.11.2.14.11.5.1.1.2.1.1.1.5"),
                vendor_table("hp_mem_free", "1.3.6.1.4.1.11.2.14.11.5.1.1.2.1.1.1.6"),
                // The `_state` suffix is load-bearing, as on the Cisco state template: it keeps a
                // discrete code out of anomaly detection.
                vendor_table("hp_sensor_state", "1.3.6.1.4.1.11.2.14.11.1.2.6.1.4"),
            ],
        },
        // ADR-280 decision 7 (2026-12-03). Appended at the end: seed ids are array positions.
        //
        // A Catalyst 9800 is IOS-XE and answers `cntpSysClock`, but it is classified as a wireless
        // controller, whose profile carries no IOS health template. This one item is all it needs;
        // the IOS template would add CPU, memory and config-save items a controller was never
        // given. Whether AireOS answers is not known: if not, there is simply no value.
        BuiltinTemplate {
            name: T_CISCO_CLOCK,
            description: "The device's clock against the poller's (CISCO-NTP-MIB cntpSysClock).",
            items: vec![vendor_scalar(
                crate::device_clock::METRIC,
                crate::device_clock::CISCO_NTP_SYS_CLOCK,
            )],
        },
        // ADR-048 Inc.2 decision I (2026-12-25). Appended at the end: seed ids are array positions.
        //
        // Attached only to the profiles whose devices were measured to report the same uptime here
        // as in `sysUpTime`. Not to NX-OS, where this wraps together with it, nor to A10, where it
        // is far shorter; and not in the standard set, which every SNMP device is asked.
        BuiltinTemplate {
            name: T_ENGINE_UPTIME,
            description: "Seconds since the SNMP engine started (SNMP-FRAMEWORK-MIB \
                 snmpEngineTime), which does not run out after 497 days as sysUpTime does.",
            items: vec![vendor_scalar(
                crate::device_restart::ENGINE_TIME,
                crate::device_restart::ENGINE_TIME_OID,
            )],
        },
        // ADR-298 decision 5 (2026-12-30). Appended at the end: seed ids are array positions.
        //
        // Two OS families on one profile, and neither answers the other's objects. AireOS (measured
        // on a controller and on an access point that runs one) has the AIRESPACE-SWITCHING-MIB
        // scalars, with memory in kilobytes. A recorded Catalyst 9800 has none of them and answers
        // the IOS-XE tables instead. Both also answer nothing for `hrProcessorLoad`.
        BuiltinTemplate {
            name: T_CISCO_WLC,
            description: "Cisco wireless controller CPU usage % and memory. AireOS answers \
                 AIRESPACE-SWITCHING-MIB; the Catalyst 9800 answers the IOS-XE process and \
                 memory-pool tables.",
            items: vec![
                vendor_scalar("cisco_wlc_cpu_usage", "1.3.6.1.4.1.14179.1.1.5.1.0"),
                vendor_scalar("cisco_wlc_mem_total_kb", "1.3.6.1.4.1.14179.1.1.5.2.0"),
                vendor_scalar("cisco_wlc_mem_free_kb", "1.3.6.1.4.1.14179.1.1.5.3.0"),
                vendor_table("cisco_cpu_5min", "1.3.6.1.4.1.9.9.109.1.1.1.1.8"),
                vendor_table("cisco_cemp_mem_used", "1.3.6.1.4.1.9.9.221.1.1.1.1.18"),
                vendor_table("cisco_cemp_mem_free", "1.3.6.1.4.1.9.9.221.1.1.1.1.20"),
            ],
        },
    ]
}

/// The built-in AP-table template for one wireless controller dialect (ADR-064).
///
/// Its OID selects the dialect, and its first metric is the controller's walk-complete sample. A
/// Cisco controller also counts its joined APs out of the same walk (ADR-064 Inc.F, F8) — a Huawei
/// AC answers that from a scalar of its own template instead. The per-AP inventory the walk
/// produces is not a collection item — it is relational data for PostgreSQL (the AP list), never a
/// series per row (ADR-011).
fn wlan_ap_template(flavor: WlanFlavor) -> BuiltinTemplate {
    let item = |metric: &str| CollectionItem {
        metric_name: metric.to_owned(),
        oid: flavor.root_oid().to_owned(),
        kind: CollectionKind::Wlan,
        metric_kind: MetricKind::Gauge,
    };
    let (description, items) = match flavor {
        WlanFlavor::Huawei => (
            "The access points a Huawei wireless controller manages (HUAWEI-WLAN-AP-MIB): each \
             AP's name, model, software version, address, state and client count, for the \
             controller's AP list. Adds one sample to the controller, whether the AP table was \
             read to its end.",
            vec![item(METRIC_WLAN_AP_WALK_COMPLETE)],
        ),
        WlanFlavor::CiscoAirespace => (
            "The access points a Cisco wireless controller manages (AIRESPACE-WIRELESS-MIB, which \
             AireOS and the Catalyst 9800 both answer): each AP's name, model, serial, software \
             version, address, state, AP group, CPU and memory, for the controller's AP list. \
             Adds to the controller whether the AP table was read to its end, how many APs are \
             joined — counted from that table, because the two OS families keep that total in \
             different objects — how many of the APs it serves are missing from it, and the most \
             APs the platform supports (not the licence count). A Cisco controller drops an AP it \
             has lost from the table, so an imported AP missing from a complete read is recorded \
             as down.",
            vec![
                item(METRIC_WLAN_AP_WALK_COMPLETE),
                item(METRIC_WLAN_CONTROLLER_APS_JOINED),
                item(METRIC_WLAN_CONTROLLER_APS_MISSING),
                // Read by one GET that asks AireOS's and the 9800's object together, whichever
                // answers (ADR-064 Inc.H, H5) — one template item cannot hold two OIDs.
                item(METRIC_WLAN_CONTROLLER_AP_CAPACITY),
            ],
        ),
    };
    BuiltinTemplate {
        name: flavor.template_name(),
        description,
        items,
    }
}

/// The built-in SSID-statistics template for one dialect (ADR-064 Inc.D).
///
/// Every item names the dialect's **SSID** entry OID, which is what selects the walk — the AP
/// template names the AP table's, and a node may carry either or both.
///
/// The seven per-SSID names are listed as items so the metric catalogue, the Overview sections
/// and the meaning sentences all know they exist; they are not what the poller reads (it reads
/// the columns declared in the poller crate). Their *dimension* cannot be answered from the kind
/// alone — see [`crate::WLAN_NODE_LEVEL_METRICS`].
///
/// ⚠️ **An HA standby answers the per-SSID client counts with the active controller numbers**,
/// exactly as it does for the AP and client totals, so the two members of a pair show the same
/// figures and must not be added together. Unlike an AP, an SSID has no owning controller to
/// arbitrate: it is a fact about each controller own configuration.
fn wlan_ssid_template(flavor: WlanFlavor) -> BuiltinTemplate {
    let item = |metric: &str, metric_kind: MetricKind| CollectionItem {
        metric_name: metric.to_owned(),
        oid: flavor.ssid_root_oid().to_owned(),
        kind: CollectionKind::Wlan,
        metric_kind,
    };
    let (description, items) = match flavor {
        WlanFlavor::Huawei => (
            "The SSIDs a Huawei wireless controller is broadcasting, and what each one \
             carries (HUAWEI-WLAN-VAP-MIB): clients on 2.4, 5 and 6 GHz, how many access \
             points broadcast it, and bytes in and out. One row per SSID, named by the SSID \
             itself. An HA standby reports the active controller's client counts, so do not \
             add the two together.",
            vec![
                item(METRIC_WLAN_SSID_WALK_COMPLETE, MetricKind::Gauge),
                item(METRIC_WLAN_CONTROLLER_SSID_COUNT, MetricKind::Gauge),
                item(METRIC_WLAN_SSID_CLIENTS, MetricKind::Gauge),
                item(METRIC_WLAN_SSID_CLIENTS_2G4, MetricKind::Gauge),
                item(METRIC_WLAN_SSID_CLIENTS_5G, MetricKind::Gauge),
                item(METRIC_WLAN_SSID_CLIENTS_6G, MetricKind::Gauge),
                item(METRIC_WLAN_SSID_AP_COUNT, MetricKind::Gauge),
                item(METRIC_WLAN_SSID_IN_OCTETS, MetricKind::Counter),
                item(METRIC_WLAN_SSID_OUT_OCTETS, MetricKind::Counter),
            ],
        ),
        // Only what the table has: `bsnDot11EssTable` counts clients per SSID with no band split,
        // no AP count and no bytes, and a declared metric that never arrives reads `no_data`
        // forever. The controller's client total is the sum over SSIDs (F8), published only when
        // this walk heard every column out.
        WlanFlavor::CiscoAirespace => (
            "The SSIDs a Cisco wireless controller is broadcasting (AIRESPACE-WIRELESS-MIB): the \
             clients on each, one row per SSID named by the SSID itself, and their total as the \
             controller's client count.",
            vec![
                item(METRIC_WLAN_SSID_WALK_COMPLETE, MetricKind::Gauge),
                item(METRIC_WLAN_CONTROLLER_SSID_COUNT, MetricKind::Gauge),
                item(METRIC_WLAN_CONTROLLER_CLIENTS, MetricKind::Gauge),
                item(METRIC_WLAN_SSID_CLIENTS, MetricKind::Gauge),
            ],
        ),
    };
    BuiltinTemplate {
        name: flavor.ssid_template_name(),
        description,
        items,
    }
}

/// The built-in radio template for one dialect (ADR-064 Inc.C).
///
/// 🚨 **The items are declared on the controller, and the metrics land on the access points.**
/// That is not a mistake in either direction: the controller is what is walked, and the radio is
/// part of an AP. What it buys is the thing the increment exists for —
/// `per_interface_metric_names` is built from the catalogue across the whole deployment, so
/// declaring the names here is what lets an interface-tier threshold rule reach one radio of one
/// AP. Left out of the catalogue they would be judged as table rows instead, where an interface
/// rule never reaches them, and nothing would have said so.
fn wlan_radio_template(flavor: WlanFlavor) -> BuiltinTemplate {
    let (description, metrics): (&'static str, &[&str]) = match flavor {
        WlanFlavor::Huawei => (
            "Each radio of each access point a Huawei wireless controller manages \
             (HUAWEI-WLAN-AP-RADIO-MIB): clients, channel and how busy it is, interference, \
             the noise floor, the average client signal and the transmit power. Published on \
             the access point as a slot, so a radio reads like a port: 2.4 GHz is 1, 5 GHz \
             is 2, 6 GHz is 3. Needs the access points to have been imported as nodes.",
            &WLAN_RADIO_METRICS,
        ),
        // The three the Cisco tables carry. `bsnAPIfPhyTxPowerLevel` is a step number, not dBm,
        // and there is no noise, interference or signal column to read (ADR-064 Inc.F, F5).
        // Plus the controller's clients per band, summed over these same rows (Inc.H, H4): a Cisco
        // controller has no per-band total of its own, and a Huawei AC answers them from scalars.
        WlanFlavor::CiscoAirespace => (
            "Each radio of each access point a Cisco wireless controller manages \
             (AIRESPACE-WIRELESS-MIB): clients, channel and how busy it is. Published on the \
             access point as a slot, so a radio reads like a port: 2.4 GHz is 1, 5 GHz is 2, \
             6 GHz is 3. Needs the access points to have been imported as nodes. Also adds the \
             controller's clients on each band, summed over every radio.",
            &[
                METRIC_WLAN_RADIO_CLIENT_COUNT,
                METRIC_WLAN_RADIO_CHANNEL_UTIL_PCT,
                METRIC_WLAN_RADIO_CHANNEL,
                METRIC_WLAN_CONTROLLER_CLIENTS_2G4,
                METRIC_WLAN_CONTROLLER_CLIENTS_5G,
                METRIC_WLAN_CONTROLLER_CLIENTS_6G,
            ],
        ),
    };
    BuiltinTemplate {
        name: flavor.radio_template_name(),
        description,
        items: metrics
            .iter()
            .map(|metric| CollectionItem {
                metric_name: (*metric).to_owned(),
                oid: flavor.radio_root_oid().to_owned(),
                kind: CollectionKind::Wlan,
                metric_kind: MetricKind::Gauge,
            })
            .collect(),
    }
}

/// The built-in optical template for one dialect: the same two metric names, pointed at the
/// dialect's entry OID.
fn optical_template(flavor: OpticalFlavor) -> BuiltinTemplate {
    let item = |metric: &str| CollectionItem {
        metric_name: metric.to_owned(),
        oid: flavor.root_oid().to_owned(),
        kind: CollectionKind::Optical,
        metric_kind: MetricKind::Gauge,
    };
    BuiltinTemplate {
        name: flavor.template_name(),
        description: match flavor {
            OpticalFlavor::EntitySensor => {
                "Transceiver receive/transmit optical power in dBm, read from ENTITY-SENSOR-MIB \
                 (RFC 3433) and attached to interfaces through ENTITY-MIB's alias mapping. The \
                 vendor-neutral spelling — Cisco, Arista and most implementers of ENTITY-MIB."
            }
            OpticalFlavor::CiscoEntitySensor => {
                "Transceiver receive/transmit optical power in dBm, read from \
                 CISCO-ENTITY-SENSOR-MIB and attached to interfaces through ENTITY-MIB's alias \
                 mapping. Cisco does not implement the vendor-neutral RFC 3433 table at all, so \
                 this is the spelling every Catalyst and Nexus actually answers."
            }
            OpticalFlavor::Huawei => {
                "Transceiver receive/transmit optical power in dBm, read from Huawei's \
                 hwOpticalModuleInfoTable and attached to interfaces through ENTITY-MIB's alias \
                 mapping."
            }
            OpticalFlavor::Juniper => {
                "Transceiver receive/transmit optical power in dBm, read from JUNIPER-DOM-MIB. \
                 Indexed by ifIndex directly, so no entity mapping is needed."
            }
            OpticalFlavor::H3c => {
                "Transceiver receive/transmit optical power in dBm, read from \
                 HH3C-TRANSCEIVER-INFO-MIB. Covers H3C and the HPE Comware switches OEMed from \
                 it; devices without the MIB simply return no rows."
            }
        },
        items: vec![item(METRIC_IF_RX_POWER_DBM), item(METRIC_IF_TX_POWER_DBM)],
    }
}

/// The built-in device profiles: split by **functional role (category) × vendor-NOS family**,
/// each composing reusable templates (role-base + optional vendor-health + role-KPI). **Never one
/// per model** — a value a model lacks goes in a metric set on the profile it already has (ADR-298).
/// 🚨 **Append only.** A profile's seed id is its index here (`SeedRange::Profiles`), so inserting
/// one mid-array re-keys every later profile and breaks node→profile bindings in production. The
/// entries up to "Generic ping" are ordered by category; everything after it is in the order it was
/// added, and the UI groups by `category`, not by array order. Major vendors carry real
/// vendor-health/role-KPI OIDs; long-tail devices carry the standard-MIB base, with vendor OIDs
/// added later as data. Every SNMP profile attaches "Standard SNMP" so it graphs out of the box.
///
/// **Stable name required:** "Generic SNMP" is the classifier's SNMP fallback (looked up by
/// name) and "Generic ping" the ICMP-only default — keep both names.
#[must_use]
pub fn builtin_profiles() -> Vec<BuiltinProfile> {
    let prof = |name: &'static str,
                category: ProfileCategory,
                vendor: Option<&'static str>,
                templates: Vec<&'static str>| BuiltinProfile {
        name,
        category,
        vendor,
        templates,
    };
    use ProfileCategory as C;
    vec![
        // ── Routers ──
        prof(
            "Cisco IOS/IOS-XE router",
            C::Router,
            Some("Cisco"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_CISCO_IOS,
                T_ENTITY_SENSORS,
                T_BGP,
                T_OPTICAL_CISCO,
                T_CISCO_ENV_STATE,
                T_ENGINE_UPTIME,
            ],
        ),
        prof(
            "Cisco IOS-XR router",
            C::Router,
            Some("Cisco"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_CISCO_XR,
                T_ENTITY_SENSORS,
                T_BGP,
                T_OPTICAL_CISCO,
                // ciscoEnvMonTempValue returns nothing on IOS-XR; the 60 chassis sensors on the
                // lab ASR9010 are all in the Cisco sensor table (ADR-070).
                T_CISCO_SENSORS,
                T_CISCO_ENV_STATE,
            ],
        ),
        prof(
            "Juniper MX router",
            C::Router,
            Some("Juniper"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_JUNIPER,
                T_ENTITY_SENSORS,
                T_BGP,
                T_OPTICAL_JUNIPER,
            ],
        ),
        prof(
            "Huawei NE/AR router",
            C::Router,
            Some("Huawei"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_HUAWEI,
                T_ENTITY_SENSORS,
                T_BGP,
                T_OPTICAL_HUAWEI,
            ],
        ),
        prof(
            "Nokia SR router",
            C::Router,
            Some("Nokia"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_ENTITY_SENSORS,
                T_BGP,
                T_OPTICAL_STD,
            ],
        ),
        prof(
            "MikroTik RouterOS",
            C::Router,
            Some("MikroTik"),
            vec![TEMPLATE_STANDARD_SNMP, T_MIKROTIK],
        ),
        prof(
            "Generic router",
            C::Router,
            None,
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_ENTITY_SENSORS,
                T_BGP,
                T_OPTICAL_STD,
            ],
        ),
        // ── Switches (L3 / L2) ──
        prof(
            "Cisco Catalyst switch (IOS/IOS-XE)",
            C::L3Switch,
            Some("Cisco"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_CISCO_IOS,
                T_ENTITY_SENSORS,
                // No T_CISCO_SENSORS: T_CISCO_IOS already carries ciscoEnvMonTempValue, which
                // answers on every measured Catalyst (3–44 rows). Attaching both would store the
                // same sensors twice under two names.
                T_OPTICAL_CISCO,
                T_CISCO_ENV_STATE,
                // The only profile that gets PoE: of 1,984 public walks, the one carrying
                // POWER-ETHERNET-MIB is a Catalyst 2960X (ADR-070 decision 6).
                T_POE,
                T_ENGINE_UPTIME,
            ],
        ),
        prof(
            "Cisco Nexus switch (NX-OS)",
            C::L3Switch,
            Some("Cisco"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_CISCO_NXOS,
                T_ENTITY_SENSORS,
                T_OPTICAL_CISCO,
                // Nexus has no ciscoEnvMon at all, so this is its only temperature (ADR-070).
                T_CISCO_SENSORS,
                T_CISCO_ENV_STATE,
            ],
        ),
        prof(
            "Arista EOS switch",
            C::L3Switch,
            Some("Arista"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_HOST_RESOURCES,
                T_ENTITY_SENSORS,
                T_OPTICAL_STD,
            ],
        ),
        prof(
            "Juniper EX/QFX switch",
            C::L3Switch,
            Some("Juniper"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_JUNIPER,
                T_ENTITY_SENSORS,
                T_OPTICAL_JUNIPER,
            ],
        ),
        prof(
            "Huawei CloudEngine switch",
            C::L3Switch,
            Some("Huawei"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_HUAWEI,
                T_ENTITY_SENSORS,
                T_OPTICAL_HUAWEI,
                T_ENGINE_UPTIME,
            ],
        ),
        prof(
            "Aruba/HPE switch",
            C::L3Switch,
            Some("Aruba/HPE"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_ENTITY_SENSORS,
                T_HOST_RESOURCES,
                T_OPTICAL_H3C,
            ],
        ),
        prof(
            "Dell switch",
            C::L3Switch,
            Some("Dell"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_ENTITY_SENSORS,
                T_HOST_RESOURCES,
                T_OPTICAL_STD,
            ],
        ),
        prof(
            "Extreme EXOS switch",
            C::L3Switch,
            Some("Extreme Networks"),
            vec![TEMPLATE_STANDARD_SNMP, T_ENTITY_SENSORS, T_OPTICAL_STD],
        ),
        prof(
            "Brocade / Ruckus switch",
            C::L2Switch,
            Some("Brocade"),
            vec![TEMPLATE_STANDARD_SNMP, T_ENTITY_SENSORS],
        ),
        prof(
            "Ubiquiti switch/AP",
            C::L2Switch,
            Some("Ubiquiti"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof(
            "NETGEAR switch",
            C::L2Switch,
            Some("NETGEAR"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof(
            "D-Link switch",
            C::L2Switch,
            Some("D-Link"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof(
            "TP-Link switch",
            C::L2Switch,
            Some("TP-Link"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof(
            "Zyxel switch",
            C::L2Switch,
            Some("Zyxel"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof(
            "Generic switch",
            C::L2Switch,
            None,
            vec![TEMPLATE_STANDARD_SNMP, T_ENTITY_SENSORS, T_OPTICAL_STD],
        ),
        // ── Firewalls ──
        prof(
            "Cisco ASA firewall",
            C::Firewall,
            Some("Cisco"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_CISCO_ASA,
                T_ASA_SESSIONS,
                T_CISCO_RA_VPN,
                T_CISCO_IPSEC,
                T_ENTITY_SENSORS,
                T_OPTICAL_STD,
            ],
        ),
        prof(
            "Cisco Firepower (FTD)",
            C::Firewall,
            Some("Cisco"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_HOST_RESOURCES,
                T_CISCO_RA_VPN,
                T_ENTITY_SENSORS,
            ],
        ),
        prof(
            "Fortinet FortiGate",
            C::Firewall,
            Some("Fortinet"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_FORTINET,
                T_FORTINET_VPN,
                T_ENTITY_SENSORS,
            ],
        ),
        prof(
            "Palo Alto PAN-OS firewall",
            C::Firewall,
            Some("Palo Alto"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_HOST_RESOURCES,
                T_PANOS,
                T_ENTITY_SENSORS,
            ],
        ),
        prof(
            "Check Point firewall",
            C::Firewall,
            Some("Check Point"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES, T_ENTITY_SENSORS],
        ),
        prof(
            "Juniper SRX firewall",
            C::Firewall,
            Some("Juniper"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_JUNIPER,
                T_ENTITY_SENSORS,
                T_OPTICAL_JUNIPER,
            ],
        ),
        prof(
            "Huawei USG firewall",
            C::Firewall,
            Some("Huawei"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_HUAWEI,
                T_HUAWEI_USG_SESSIONS,
                T_ENTITY_SENSORS,
                T_OPTICAL_HUAWEI,
                T_ENGINE_UPTIME,
            ],
        ),
        prof(
            "Generic firewall",
            C::Firewall,
            None,
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES, T_ENTITY_SENSORS],
        ),
        // ── Wireless ──
        // ADR-064 Inc.F: AireOS and the 9800 are both classified here, and both answer the
        // AIRESPACE tables, so the one dialect goes on the one profile. A deployment gets the new
        // links on its next start: the seeder inserts each (profile, template) pair it lacks.
        prof(
            "Cisco wireless controller",
            C::WirelessController,
            Some("Cisco"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                WlanFlavor::CiscoAirespace.template_name(),
                WlanFlavor::CiscoAirespace.ssid_template_name(),
                WlanFlavor::CiscoAirespace.radio_template_name(),
                T_CISCO_CLOCK,
                T_ENGINE_UPTIME,
                T_CISCO_WLC,
            ],
        ),
        prof(
            "Aruba wireless controller",
            C::WirelessController,
            Some("Aruba"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof(
            "Generic wireless AP",
            C::WirelessAp,
            None,
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        // ── Load balancers / ADC ──
        prof(
            "F5 BIG-IP",
            C::LoadBalancer,
            Some("F5"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        prof(
            "Citrix ADC (NetScaler)",
            C::LoadBalancer,
            Some("Citrix"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        prof(
            "Generic load balancer",
            C::LoadBalancer,
            None,
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        // ── Servers ──
        prof(
            "Linux server (Net-SNMP)",
            C::Server,
            Some("Linux"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES, T_NETSNMP],
        ),
        prof(
            "Windows server",
            C::Server,
            Some("Microsoft"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        prof(
            "Unix server",
            C::Server,
            None,
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        prof(
            "Generic server",
            C::Server,
            None,
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        // ── Hypervisors ──
        prof(
            "VMware ESXi host",
            C::Hypervisor,
            Some("VMware"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        // ── Storage / NAS ──
        prof(
            "Synology NAS",
            C::Storage,
            Some("Synology"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        prof(
            "QNAP NAS",
            C::Storage,
            Some("QNAP"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        prof(
            "NetApp / generic storage",
            C::Storage,
            Some("NetApp"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        // ── Power (UPS / PDU) ──
        prof(
            "APC UPS",
            C::Power,
            Some("APC"),
            vec![TEMPLATE_STANDARD_SNMP, T_UPS],
        ),
        prof(
            "Generic UPS (RFC1628)",
            C::Power,
            None,
            vec![TEMPLATE_STANDARD_SNMP, T_UPS],
        ),
        prof("Generic PDU", C::Power, None, vec![TEMPLATE_STANDARD_SNMP]),
        // ── Printers ──
        prof(
            "Network printer",
            C::Printer,
            None,
            vec![TEMPLATE_STANDARD_SNMP, T_PRINTER],
        ),
        // ── Generic / fallback (keep these names — classifier looks them up) ──
        prof(
            GENERIC_SNMP_PROFILE,
            C::GenericSnmp,
            None,
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof("Generic ping", C::PingOnly, None, Vec::new()),
        // ── Appended post-redesign — kept at array end on purpose ──
        // Seed ids are Uuid::from_u128(BASE + index); inserting mid-array would shift every later
        // profile's id and duplicate its row on reseed (ON CONFLICT DO NOTHING). Appending gives
        // these fresh ids with zero churn. The UI groups by `category`, not array order, so each
        // still appears in its proper section (Wireless controller / Load balancer).
        prof(
            "Huawei wireless controller",
            C::WirelessController,
            Some("Huawei"),
            vec![
                TEMPLATE_STANDARD_SNMP,
                T_HUAWEI,
                T_HUAWEI_WLAN_CTL,
                WlanFlavor::Huawei.template_name(),
                WlanFlavor::Huawei.ssid_template_name(),
                WlanFlavor::Huawei.radio_template_name(),
            ],
        ),
        prof(
            "A10 Thunder ADC",
            C::LoadBalancer,
            Some("A10 Networks"),
            vec![TEMPLATE_STANDARD_SNMP, T_HOST_RESOURCES],
        ),
        // Cisco Meraki (cloud-managed): local per-device SNMP exposes standard MIBs only (IF-MIB +
        // system uptime) — no vendor CPU/mem and no VPN/AutoVPN (those live in the Dashboard API,
        // not SNMP). So both carry just the Standard SNMP base: interface traffic/errors/status +
        // ICMP liveness. MX = security appliance (firewall), MS = switch.
        prof(
            "Cisco Meraki MX",
            C::Firewall,
            Some("Cisco Meraki"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        prof(
            "Cisco Meraki MS switch",
            C::L2Switch,
            Some("Cisco Meraki"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        // URL / HTTP(S) endpoint monitor. Polled over HTTP (status/up + cert expiry), not SNMP —
        // so it carries no collection templates; the per-node URL config drives the probe and the
        // profile only exists to group these nodes and host their default thresholds. Kept at the
        // array end for seed-id stability (see the note above).
        prof("URL / HTTP endpoint", C::UrlCheck, None, Vec::new()),
        // Cisco Meraki (Dashboard API) profiles — distinct from the SNMP "Cisco Meraki MX/MS"
        // profiles above. These devices are polled over the cloud Dashboard API (org-scoped
        // collector), not SNMP, so they carry NO collection templates; the per-org collector emits
        // the metrics and the profile only groups these nodes. The MX one also hosts the seeded
        // Meraki thresholds (`SeedRange::MerakiThresholds`, ADR-164 Inc.13); MS and MR have none —
        // a Meraki device's liveness comes from the global rule, fed by the availability tier.
        // Kept at the array end for seed-id stability. Roles mirror category_for_product_type():
        // MX→firewall, MS→switch, MR→AP.
        prof(
            crate::meraki::PROFILE_MERAKI_MX_API,
            C::Firewall,
            Some("Cisco Meraki"),
            Vec::new(),
        ),
        prof(
            crate::meraki::PROFILE_MERAKI_MS_API,
            C::L2Switch,
            Some("Cisco Meraki"),
            Vec::new(),
        ),
        prof(
            crate::meraki::PROFILE_MERAKI_MR_API,
            C::WirelessAp,
            Some("Cisco Meraki"),
            Vec::new(),
        ),
        // DNS name-resolution monitor (ADR-033). Polled over DNS (resolve + CNAME-chain walk), not
        // SNMP — so it carries no collection templates; the per-node DNS config drives the probe and
        // the profile only exists to group these nodes and host their default threshold (`dns_up`).
        // Kept at the array end for seed-id stability (see the note above).
        prof("DNS name resolution", C::DnsCheck, None, Vec::new()),
        // Alcatel-Lucent Enterprise OmniSwitch (AOS 6/7/8, enterprise 6486). Until ADR-140 the 6486.
        // rule sent these to "Nokia SR router", whose BGP-peers set an OmniSwitch does not answer.
        // Standard SNMP only: LibreNMS's aos6, aos6_aos6 and aos7 walks hold no ENTITY-SENSOR row,
        // so Entity sensors would be a set that always comes back empty.
        prof(
            "Alcatel-Lucent OmniSwitch",
            C::L3Switch,
            Some("Alcatel-Lucent"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        // Ruckus wireless — ZoneDirector, Unleashed and SmartZone (enterprise 25053). Until ADR-140
        // they shared "Brocade / Ruckus switch" with the ICX switches, which answer under 1991.
        // Standard SNMP only, like the Cisco and Aruba controllers: AP and client counts are not
        // collected yet.
        prof(
            "Ruckus wireless controller",
            C::WirelessController,
            Some("Ruckus"),
            vec![TEMPLATE_STANDARD_SNMP],
        ),
        // An access point imported from its wireless controller's AP list (ADR-064 increment B2).
        // No template, deliberately: the AP is never polled itself — its controller's walk answers
        // for it — so any collection set here would list metrics as `no_data` forever. It exists to
        // group AP nodes and to host rules written for them. Vendor none: the node carries its own.
        prof(WIRELESS_AP_PROFILE, C::WirelessAp, None, Vec::new()),
        // HP ProVision switches (ADR-273). Its own profile rather than "Aruba/HPE switch": that one
        // holds Comware and AOS-CX, which answer other MIBs and are fetched with other oxidized
        // models. No Host resources (the 2530 answers none) and no Entity sensors (its one row is a
        // humidity of 0 on the fan, which would read as a reading). No optical template: the light
        // levels' scale could not be checked on a module that has DOM.
        prof(
            HPE_PROVISION_PROFILE,
            C::L2Switch,
            Some("HP"),
            vec![TEMPLATE_STANDARD_SNMP, T_HPE_PROVISION],
        ),
        // Juniper Mist devices read from the Mist API (ADR-299), one per role, for the reason the
        // Meraki API profiles are their own: nothing asks the device, so no template applies.
        prof(
            crate::cloud::PROFILE_MIST_AP_API,
            C::WirelessAp,
            Some("Juniper"),
            Vec::new(),
        ),
        prof(
            crate::cloud::PROFILE_MIST_SWITCH_API,
            C::L2Switch,
            Some("Juniper"),
            Vec::new(),
        ),
        prof(
            crate::cloud::PROFILE_MIST_GATEWAY_API,
            C::Firewall,
            Some("Juniper"),
            Vec::new(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_metric_kind_reads_the_catalog_not_a_second_list() {
        // Counters and gauges resolve from the one catalog; an unknown name is None, not a guess.
        assert_eq!(
            builtin_metric_kind("if_hc_in_octets"),
            Some(MetricKind::Counter)
        );
        assert_eq!(
            builtin_metric_kind("if_in_errors"),
            Some(MetricKind::Counter)
        );
        // sysUpTime is deliberately a gauge (reboot detection via `below` must keep working).
        assert_eq!(
            builtin_metric_kind("snmp_sys_uptime_ticks"),
            Some(MetricKind::Gauge)
        );
        assert_eq!(builtin_metric_kind("icmp_rtt_ms"), None);
    }

    #[test]
    fn builtin_profile_names_are_unique() {
        let names: Vec<&str> = builtin_profiles().into_iter().map(|p| p.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "duplicate built-in profile name");
    }

    /// A description is seeded once and shown as written, so a literal that lost its `\` line
    /// continuation shows the source's indentation in the middle of a sentence.
    #[test]
    fn no_builtin_template_description_carries_a_run_of_spaces() {
        for t in builtin_templates() {
            assert!(
                !t.description.contains("  "),
                "{}: {:?}",
                t.name,
                t.description
            );
        }
    }

    #[test]
    fn newest_builtin_profile_stays_at_the_array_end() {
        // Seed ids are Uuid::from_u128(BASE + index), so inserting a profile mid-array silently
        // re-keys every profile after it. New profiles must be appended; this pins the most
        // recently added one (Juniper Mist, ADR-299) so a future insertion trips here instead of
        // in prod.
        let profiles = builtin_profiles();
        assert_eq!(
            profiles.last().map(|p| p.name),
            Some(crate::cloud::PROFILE_MIST_GATEWAY_API),
            "append new built-in profiles; never insert mid-array. And first ask whether a profile \
             is what is needed: one stands for a role on an OS family, never for a model. A value \
             a model lacks goes in a metric set on the profile it already has \
             (monitoring-conventions.md, ADR-298)"
        );
    }

    fn item(metric: &str, oid: &str) -> CollectionItem {
        CollectionItem {
            metric_name: metric.to_owned(),
            oid: oid.to_owned(),
            kind: CollectionKind::Scalar,
            metric_kind: MetricKind::Gauge,
        }
    }

    #[test]
    fn node_overrides_profile_for_same_metric() {
        // Profile and Node both define cpu_util; the node-level OID must win.
        let items = [
            ScopedCollectionItem::new(ScopeLevel::Profile, item("cpu_util", "1.1.1")),
            ScopedCollectionItem::new(ScopeLevel::Node, item("cpu_util", "2.2.2")),
        ];
        let resolved = resolve_collection_set(&items);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].oid, "2.2.2");
    }

    #[test]
    fn node_only_items_are_added_on_top_of_profile() {
        let items = [
            ScopedCollectionItem::new(ScopeLevel::Profile, item("a", "1")),
            ScopedCollectionItem::new(ScopeLevel::Node, item("b", "2")),
        ];
        let resolved = resolve_collection_set(&items);
        let names: Vec<&str> = resolved.iter().map(|i| i.metric_name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]); // sorted by metric_name, both present
    }

    #[test]
    fn profile_default_used_when_no_node_override() {
        let items = [ScopedCollectionItem::new(
            ScopeLevel::Profile,
            item("cpu_util", "1.1.1"),
        )];
        let resolved = resolve_collection_set(&items);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].oid, "1.1.1");
    }

    #[test]
    fn empty_resolves_to_empty() {
        assert!(resolve_collection_set(&[]).is_empty());
    }

    /// The winner carries the set it came from, and it is the same winner `resolve_collection_set`
    /// picks — the Overview heading and the polled OID come from one decision (ADR-046 Inc.9).
    #[test]
    fn the_winner_carries_the_set_it_came_from() {
        let items = [
            ScopedCollectionItem::from_template(
                ScopeLevel::Profile,
                item("clients", "1.1"),
                "Cisco WLAN SSIDs (WLC)".to_owned(),
            ),
            ScopedCollectionItem::from_template(
                ScopeLevel::Profile,
                item("clients", "2.2"),
                "Huawei WLAN controller (AC)".to_owned(),
            ),
            ScopedCollectionItem::new(ScopeLevel::Node, item("mine", "3.3")),
        ];
        let won = resolve_scoped(&items);
        let names: Vec<(&str, Option<&str>)> = won
            .iter()
            .map(|s| (s.item.metric_name.as_str(), s.template.as_deref()))
            .collect();
        // Same level: the first row wins. A node's own item has no set.
        assert_eq!(
            names,
            vec![("clients", Some("Cisco WLAN SSIDs (WLC)")), ("mine", None)]
        );
        let polled: Vec<String> = resolve_collection_set(&items)
            .into_iter()
            .map(|i| i.oid)
            .collect();
        assert_eq!(polled, vec!["1.1", "3.3"]);
    }

    #[test]
    fn a_node_override_wins_and_drops_the_set_name() {
        let items = [
            ScopedCollectionItem::from_template(
                ScopeLevel::Profile,
                item("cpu", "1"),
                "Huawei VRP health".to_owned(),
            ),
            ScopedCollectionItem::new(ScopeLevel::Node, item("cpu", "2")),
        ];
        let won = resolve_scoped(&items);
        assert_eq!(won.len(), 1);
        assert_eq!(won[0].item.oid, "2");
        assert_eq!(won[0].template, None);
    }

    /// Among items at one level the first wins, so a profile that attaches two sets declaring the
    /// same name would make the winner — its OID and its Overview heading — depend on row order.
    /// The repository orders the rows so that is deterministic (ADR-046 Inc.9 decision 9-D); this pins
    /// that no built-in profile relies on it at all.
    #[test]
    fn no_builtin_profile_attaches_two_sets_that_declare_one_name() {
        let templates = builtin_templates();
        let by_name: BTreeMap<&str, &BuiltinTemplate> =
            templates.iter().map(|t| (t.name, t)).collect();
        let mut checked = 0;
        for profile in builtin_profiles() {
            let mut owner: BTreeMap<&str, &str> = BTreeMap::new();
            for set in &profile.templates {
                let tpl = by_name
                    .get(set)
                    .unwrap_or_else(|| panic!("{} names unknown set {set}", profile.name));
                for i in &tpl.items {
                    if let Some(first) = owner.insert(i.metric_name.as_str(), set) {
                        panic!(
                            "profile {} attaches {first} and {set}, which both declare {}",
                            profile.name, i.metric_name
                        );
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked > 200, "inspected only {checked} items");
    }

    /// The two IF-MIB tables answer yes and every other table in the catalog answers no.
    ///
    /// The negatives are not invented: each one is a table that was actually being reported as
    /// per-interface on the test fleet, because its row keys — a storage index, a device index, a
    /// PoE group, an `entPhysicalIndex`, a UPS line, a `cpmCPUTotalIndex` — landed inside the
    /// ifIndex range of a chassis with a few hundred ports.
    #[test]
    fn only_the_if_mib_tables_are_indexed_by_ifindex() {
        for yes in [
            "1.3.6.1.2.1.2.2.1.14",    // ifInErrors
            "1.3.6.1.2.1.2.2.1",       // a bare ifEntry root
            "1.3.6.1.2.1.31.1.1.1.6",  // ifHCInOctets
            "1.3.6.1.2.1.31.1.1.1.15", // ifHighSpeed
        ] {
            assert!(
                table_rows_are_interfaces(yes),
                "{yes} is INDEX {{ ifIndex }}"
            );
        }
        for no in [
            "1.3.6.1.2.1.25.2.3.1.5",        // hrStorageSize        — hrStorageIndex
            "1.3.6.1.2.1.25.3.3.1.2",        // hrProcessorLoad      — hrDeviceIndex
            "1.3.6.1.2.1.105.1.3.1.1.2",     // pethMainPsePower     — PSE group
            "1.3.6.1.2.1.99.1.1.1.4",        // entPhySensorValue    — entPhysicalIndex
            "1.3.6.1.2.1.33.1.4.4.1.5",      // upsOutputPercentLoad — upsOutputLineIndex
            "1.3.6.1.2.1.15.3.1.2",          // bgpPeerState         — peer address
            "1.3.6.1.4.1.9.9.109.1.1.1.1.8", // cpmCPUTotal5minRev   — cpmCPUTotalIndex
            "1.3.6.1.4.1.2011.5.25.31.1.1.1.1.5", // hwEntityCpuUsage — entPhysicalIndex
            // 🚨 The boundary a plain `starts_with` gets wrong: a sibling of ifEntry shares its
            // text prefix and is a different table. Nothing in the catalog uses this OID; it is
            // here because the day one does, the bug is invisible.
            "1.3.6.1.2.1.2.2.15.1",
        ] {
            assert!(
                !table_rows_are_interfaces(no),
                "{no} is not INDEX {{ ifIndex }}"
            );
        }
    }

    /// One entry OID, two shapes — the split ADR-070 created and the reason the kind cannot decide.
    ///
    /// Built from the real catalog rather than hand-made items, so it cannot drift from what ships.
    #[test]
    fn the_cisco_sensor_walks_temperature_is_not_a_per_interface_metric() {
        let sensor_items: Vec<CollectionItem> = builtin_templates()
            .iter()
            .flat_map(|t| t.items.iter())
            .filter(|i| i.oid == OpticalFlavor::CiscoEntitySensor.root_oid())
            .cloned()
            .collect();
        assert_eq!(
            sensor_items.len(),
            3,
            "the Cisco sensor entry OID should carry rx, tx and the chassis temperature"
        );
        for i in &sensor_items {
            let per_if = item_publishes_per_interface(i);
            if i.metric_name == METRIC_CISCO_TEMP_C {
                assert!(
                    !per_if,
                    "chassis temperature is keyed by entPhysicalIndex and reaches no port"
                );
            } else {
                assert!(
                    per_if,
                    "{} is attached to a resolved ifIndex",
                    i.metric_name
                );
            }
        }
    }

    /// A scalar has no rows at all, whatever its OID looks like.
    #[test]
    fn a_scalar_never_publishes_per_interface() {
        assert!(!item_publishes_per_interface(&CollectionItem {
            metric_name: "snmp_sys_uptime_ticks".to_owned(),
            // Deliberately an ifXTable-shaped OID: the kind decides first.
            oid: "1.3.6.1.2.1.31.1.1.1.6.0".to_owned(),
            kind: CollectionKind::Scalar,
            metric_kind: MetricKind::Gauge,
        }));
    }

    #[test]
    fn builtin_catalog_has_scalar_and_table_items_with_bounded_names() {
        let cat = builtin_catalog();
        assert!(cat
            .iter()
            .any(|i| i.metric_name == "snmp_sys_uptime_ticks" && i.kind == CollectionKind::Scalar));
        let octets = cat
            .iter()
            .find(|i| i.metric_name == "if_hc_in_octets")
            .expect("hc in octets present");
        assert_eq!(octets.kind, CollectionKind::Table);
        assert_eq!(octets.metric_kind, MetricKind::Counter);
    }

    #[test]
    fn builtin_catalog_includes_standard_cpu_load() {
        let cat = builtin_catalog();
        let cpu = cat
            .iter()
            .find(|i| i.metric_name == "hr_processor_load")
            .expect("hr_processor_load present in Standard SNMP");
        assert_eq!(cpu.oid, OID_HR_PROCESSOR_LOAD);
        assert_eq!(cpu.kind, CollectionKind::Table);
        assert_eq!(cpu.metric_kind, MetricKind::Gauge);
    }

    /// The pps counterpart to the octet counters (ADR-060). Pinned on three axes because each one
    /// is a different silent failure: a `Gauge` kind would make the API draw an odometer as if it
    /// were a rate, a `Scalar` kind would collect one value per *node* instead of per interface,
    /// and an OID outside `1.3.6.1.2.1.31.1.1.1` (ifXTable) would be a different table's column —
    /// none of which fails to compile, and none of which is visible on a lab device that happens
    /// to answer anyway.
    #[test]
    fn builtin_catalog_includes_unicast_packet_counters() {
        let cat = builtin_catalog();
        for (metric, oid) in [
            ("if_hc_in_ucast_pkts", "1.3.6.1.2.1.31.1.1.1.7"),
            ("if_hc_out_ucast_pkts", "1.3.6.1.2.1.31.1.1.1.11"),
        ] {
            let item = cat
                .iter()
                .find(|i| i.metric_name == metric)
                .unwrap_or_else(|| panic!("{metric} present in Standard SNMP"));
            assert_eq!(item.oid, oid, "{metric} OID");
            assert_eq!(
                item.kind,
                CollectionKind::Table,
                "{metric} is per-interface"
            );
            assert_eq!(
                item.metric_kind,
                MetricKind::Counter,
                "{metric} is a raw counter (rate() at query time, ADR-012)"
            );
        }
    }

    /// Every optical dialect ships a template, and every one of those templates collects exactly
    /// the two metric names the poller knows how to publish.
    ///
    /// The pairing is what keeps the metric inventory honest: `list_node_metrics` joins configured
    /// items against real series **by name**, so a template naming anything else would report
    /// `no_data` forever beside two series reporting `unconfigured`.
    #[test]
    fn every_optical_dialect_has_a_template_carrying_both_readings() {
        let templates = builtin_templates();
        for flavor in OpticalFlavor::ALL {
            let t = templates
                .iter()
                .find(|t| t.name == flavor.template_name())
                .unwrap_or_else(|| panic!("no template for {flavor:?}"));
            let mut names: Vec<&str> = t.items.iter().map(|i| i.metric_name.as_str()).collect();
            names.sort_unstable();
            assert_eq!(names, [METRIC_IF_RX_POWER_DBM, METRIC_IF_TX_POWER_DBM]);
            for item in &t.items {
                assert_eq!(item.kind, CollectionKind::Optical, "{flavor:?}");
                // Optical power is a level, never an odometer. A counter here would make the API
                // serve it through rate(), plotting the change in a logarithm per second.
                assert_eq!(item.metric_kind, MetricKind::Gauge, "{flavor:?}");
                // The item's OID selects the dialect, so it must be the root the poller matches on
                // and not one of the underlying columns.
                assert_eq!(item.oid, flavor.root_oid(), "{flavor:?}");
            }
        }
    }

    /// 🚨 **The built-in template array is append-only, and this is what enforces it.**
    ///
    /// `repo.rs` derives a template's seed id from its **index here** (`SeedRange::
    /// CollectionTemplates.id(i)`), and the seeder inserts `ON CONFLICT (id) DO NOTHING`. So
    /// inserting or reordering an entry does not fail, does not warn, and does not even change
    /// anything on a fresh install — it silently breaks **existing** deployments two ways at once:
    /// every template after the insertion point keeps the old row under its id (so the new content
    /// never arrives), and the profile→template links built from those ids now point at the wrong
    /// templates.
    ///
    /// This replaces `optical_templates_stay_at_the_end_of_the_array`, which pinned only the four
    /// optical entries — a proxy for "nothing moved" that stopped working the moment ADR-070
    /// appended a template that is not optical. Listing every name is the direct statement, and it
    /// makes appending an explicit act: add your name at the **end** of this array.
    ///
    /// ⚠️ Renaming a template is a different question and is deliberately *not* pinned here — the
    /// stored id is the identity, and `collection_templates.name` is never updated by the seeder
    /// anyway (`ON CONFLICT (id) DO NOTHING`), so an existing deployment keeps the old display name
    /// regardless.
    #[test]
    fn the_template_order_is_the_one_seed_ids_were_issued_for() {
        let expected = [
            TEMPLATE_STANDARD_SNMP,
            T_HOST_RESOURCES,
            T_ENTITY_SENSORS,
            T_BGP,
            T_UPS,
            T_PRINTER,
            T_CISCO_IOS,
            T_CISCO_NXOS,
            T_CISCO_XR,
            T_CISCO_ASA,
            T_JUNIPER,
            T_HUAWEI,
            T_FORTINET,
            T_MIKROTIK,
            T_NETSNMP,
            T_ASA_SESSIONS,
            T_HUAWEI_USG_SESSIONS,
            T_CISCO_RA_VPN,
            T_CISCO_IPSEC,
            T_FORTINET_VPN,
            T_PANOS,
            OpticalFlavor::EntitySensor.template_name(),
            OpticalFlavor::Huawei.template_name(),
            OpticalFlavor::Juniper.template_name(),
            OpticalFlavor::H3c.template_name(),
            // ── ADR-070 appended from here ──
            OpticalFlavor::CiscoEntitySensor.template_name(),
            T_CISCO_SENSORS,
            T_CISCO_ENV_STATE,
            T_POE,
            // ── ADR-064 appended from here ──
            T_HUAWEI_WLAN_CTL,
            WlanFlavor::Huawei.template_name(),
            WlanFlavor::Huawei.ssid_template_name(),
            WlanFlavor::Huawei.radio_template_name(),
            // ── ADR-064 Inc.F appended from here ──
            WlanFlavor::CiscoAirespace.template_name(),
            WlanFlavor::CiscoAirespace.ssid_template_name(),
            WlanFlavor::CiscoAirespace.radio_template_name(),
            // ── ADR-273 appended from here ──
            T_HPE_PROVISION,
            // ── ADR-280 decision 7 appended from here ──
            T_CISCO_CLOCK,
            // ── ADR-048 Inc.2 appended from here ──
            T_ENGINE_UPTIME,
            // ── ADR-298 appended from here ──
            T_CISCO_WLC,
        ];
        let actual: Vec<&str> = builtin_templates().iter().map(|t| t.name).collect();
        assert_eq!(
            actual, expected,
            "the built-in template array changed order or gained an entry that is not at the end; \
             seed ids are array positions (extensibility.md §6)"
        );
    }

    /// The wireless controller totals are GETs of `.0` instances under HUAWEI-WLAN, and only the
    /// since-boot roam total is a counter (ADR-064 increment A).
    ///
    /// Pinned because each shape fails silently. A column base without `.0` makes the GET answer
    /// "no such instance" and the metric reads `no_data` forever; a `Table` item would be walked,
    /// land in the Entity dimension and read as a node-wide **max** of one row; and a count stored as
    /// a counter would be charted as a rate of APs per second.
    #[test]
    fn the_wlan_controller_totals_are_scalar_gets_under_huawei_wlan() {
        let templates = builtin_templates();
        let t = templates
            .iter()
            .find(|t| t.name == T_HUAWEI_WLAN_CTL)
            .expect("the WLAN controller template exists");
        assert_eq!(t.items.len(), 9, "{:?}", t.items);
        for item in &t.items {
            assert_eq!(item.kind, CollectionKind::Scalar, "{}", item.metric_name);
            assert!(
                item.oid.starts_with("1.3.6.1.4.1.2011.6.139.12.1.") && item.oid.ends_with(".0"),
                "{}: {}",
                item.metric_name,
                item.oid
            );
            let expected = if item.metric_name == "huawei_wlan_reassoc_success" {
                MetricKind::Counter
            } else {
                assert!(
                    item.metric_name.starts_with("wlan_controller_"),
                    "{}: a vendor-neutral name",
                    item.metric_name
                );
                MetricKind::Gauge
            };
            assert_eq!(item.metric_kind, expected, "{}", item.metric_name);
        }
    }

    /// Every profile that attaches an optical template attaches exactly one.
    ///
    /// Two dialects on one node is not a crash — the poller runs both and publishes whichever
    /// answers — but it is always a mistake in the catalog: a box speaks one transceiver MIB, and
    /// the second walk is a per-poll SNMP session spent on a table that will never have rows.
    #[test]
    fn no_builtin_profile_attaches_two_optical_dialects() {
        let optical: Vec<&str> = OpticalFlavor::ALL
            .iter()
            .map(|f| f.template_name())
            .collect();
        for p in builtin_profiles() {
            let n = p.templates.iter().filter(|t| optical.contains(t)).count();
            assert!(n <= 1, "{} attaches {n} optical templates", p.name);
        }
    }

    /// A plausibility window that rejected everything would satisfy any "bad values are dropped"
    /// test while silently discarding every real reading, so the accepting cases are pinned too.
    #[test]
    fn the_plausible_dbm_window_admits_real_readings_and_rejects_scale_errors() {
        for ok in [-40.0, -20.0, -7.42, 0.0, 3.0] {
            assert!(is_plausible_dbm(ok), "{ok} should be plausible");
        }
        for bad in [-742.0, 742.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!is_plausible_dbm(bad), "{bad} should be refused");
        }
    }

    /// Every kind survives the trip through its **stored** token.
    ///
    /// 🚨 This is the test whose absence let ADR-062 ship inert. The reader in `yagra-core` ended
    /// in `_ => Scalar`, so `optical` rows came back as scalars and no optical probe was ever
    /// built — silently, with every other test green, because they all used the enum directly and
    /// never went through the database. A round trip is the only shape that catches it.
    #[test]
    fn every_collection_kind_round_trips_through_its_stored_token() {
        for kind in CollectionKind::ALL {
            assert_eq!(
                CollectionKind::from_token(kind.as_str()),
                Some(kind),
                "{kind:?} does not survive its own token"
            );
        }
        // Distinct tokens, or two kinds would read back as one.
        let mut tokens: Vec<&str> = CollectionKind::ALL.iter().map(|k| k.as_str()).collect();
        tokens.sort_unstable();
        let before = tokens.len();
        tokens.dedup();
        assert_eq!(before, tokens.len(), "two kinds share a stored token");
        // An unknown token is refused rather than defaulted — the caller decides what it means.
        assert_eq!(CollectionKind::from_token("something_new"), None);
        assert_eq!(CollectionKind::from_token(""), None);
    }

    /// The stored token and the JSON tag are produced by two different mechanisms — `as_str` and
    /// `#[serde(rename_all)]` — and nothing makes them agree. They must, because the same value is
    /// both a database column and an API field.
    #[test]
    fn the_stored_token_and_the_serde_tag_agree_for_every_kind() {
        for kind in CollectionKind::ALL {
            let json = serde_json::to_string(&kind).expect("serialize");
            assert_eq!(
                json,
                format!("\"{}\"", kind.as_str()),
                "{kind:?}: stored token and serde tag disagree"
            );
        }
    }

    #[test]
    fn collection_kind_serde_is_snake_case() {
        assert_eq!(
            serde_json::to_string(&CollectionKind::Table).unwrap(),
            "\"table\""
        );
        assert_eq!(
            serde_json::from_str::<CollectionKind>("\"scalar\"").unwrap(),
            CollectionKind::Scalar
        );
    }

    #[test]
    fn builtin_templates_carry_expected_metrics() {
        let templates = builtin_templates();
        let by_name = |n: &str| templates.iter().find(|t| t.name == n).unwrap();

        // Standard SNMP = the system + interface set.
        let std = &by_name(TEMPLATE_STANDARD_SNMP).items;
        assert!(std.iter().any(|i| i.metric_name == "snmp_sys_uptime_ticks"));
        assert!(std.iter().any(|i| i.metric_name == "if_hc_in_octets"
            && i.kind == CollectionKind::Table
            && i.metric_kind == MetricKind::Counter));

        // Vendor templates carry only their extras (not the generic set).
        let cisco = &by_name("Cisco IOS/IOS-XE health").items;
        assert!(cisco.iter().any(|i| i.metric_name == "cisco_cpu_5min"));
        assert!(!cisco.iter().any(|i| i.metric_name == "if_hc_in_octets"));
        let huawei = &by_name("Huawei VRP health").items;
        assert!(huawei.iter().any(|i| i.metric_name == "huawei_cpu_usage"));
        assert!(huawei.iter().any(|i| i.metric_name == "huawei_mem_usage"));
        // RAM total/free come from HUAWEI-MEMORY-MIB (bytes) so the UI shows used/total; the
        // bogus entity-extent size metric must be gone.
        assert!(huawei.iter().any(|i| i.metric_name == "huawei_mem_total"
            && i.kind == CollectionKind::Table
            && i.metric_kind == MetricKind::Gauge));
        assert!(huawei
            .iter()
            .any(|i| i.metric_name == "huawei_mem_free" && i.metric_kind == MetricKind::Gauge));
        assert!(!huawei.iter().any(|i| i.metric_name == "huawei_mem_size"));

        // USG firewall sessions. Everything the MIB types Counter64 but which actually rises and
        // falls is a **gauge** here — storing a level as a counter would serve it through rate()
        // and plot the change in a session count per second (ADR-012).
        let usg = &by_name(T_HUAWEI_USG_SESSIONS).items;
        let gauges = [
            "huawei_usg_total_sessions",
            "huawei_usg_session_setup_rate",
            "huawei_usg_half_open_sessions",
            "huawei_usg_tcp_sessions",
            "huawei_usg_udp_sessions",
            "huawei_usg_icmp_sessions",
        ];
        for name in gauges {
            assert!(
                usg.iter().any(|i| i.metric_name == name
                    && i.kind == CollectionKind::Table
                    && i.metric_kind == MetricKind::Gauge),
                "{name} must be a table gauge"
            );
        }
        // The one genuine counter: connections since boot. It is what makes a setup *rate*
        // computable at query time instead of relying on the device's one-second sample.
        assert!(
            usg.iter()
                .any(|i| i.metric_name == "huawei_usg_session_total"
                    && i.kind == CollectionKind::Scalar
                    && i.metric_kind == MetricKind::Counter),
            "the since-boot connection count must be a scalar counter"
        );
        assert_eq!(usg.len(), gauges.len() + 1, "no unaccounted USG item");
    }

    /// Every WLAN dialect ships its three templates, each pointed at the dialect's own table — the
    /// optical check's shape for a second family (ADR-064 Inc.F). A dialect added to
    /// [`WlanFlavor::ALL`] without them has an AP table nothing ever walks; one whose items name
    /// another dialect's root would walk that dialect's table on this dialect's controllers.
    #[test]
    fn every_wlan_dialect_has_its_three_templates_on_its_own_tables() {
        let templates = builtin_templates();
        for flavor in WlanFlavor::ALL {
            for (name, root) in [
                (flavor.template_name(), flavor.root_oid()),
                (flavor.ssid_template_name(), flavor.ssid_root_oid()),
                (flavor.radio_template_name(), flavor.radio_root_oid()),
            ] {
                let t = templates
                    .iter()
                    .find(|t| t.name == name)
                    .unwrap_or_else(|| panic!("{flavor:?} has no template {name}"));
                assert!(!t.items.is_empty(), "{name}");
                for item in &t.items {
                    assert_eq!(
                        item.kind,
                        CollectionKind::Wlan,
                        "{name}: {}",
                        item.metric_name
                    );
                    assert_eq!(item.oid, root, "{name}: {}", item.metric_name);
                    assert_eq!(WlanFlavor::from_root(&item.oid), Some(flavor), "{name}");
                }
            }
        }
    }

    /// A WLAN item's dimension is decided by which of three lists names it — node-level, a row per
    /// SSID, or a slot per radio — and a name in none of them is silently reported as `entity`
    /// (ADR-064 Inc.H: the per-band totals and the AP capacity are the first controller-wide names
    /// on the radio and AP templates). Exactly one, so the answer cannot depend on which list a
    /// reader happens to consult first.
    #[test]
    fn every_wlan_item_is_in_exactly_one_dimension_list() {
        let mut checked = 0;
        for t in builtin_templates() {
            for i in t.items.iter().filter(|i| i.kind == CollectionKind::Wlan) {
                let name = i.metric_name.as_str();
                let lists = [
                    crate::wlan::WLAN_NODE_LEVEL_METRICS.contains(&name),
                    crate::wlan::WLAN_SSID_ROW_METRICS.contains(&name),
                    WLAN_RADIO_METRICS.contains(&name),
                ];
                assert_eq!(
                    lists.iter().filter(|b| **b).count(),
                    1,
                    "{} declares {name}, which is in {lists:?}",
                    t.name
                );
                checked += 1;
            }
        }
        assert!(checked >= 30, "inspected only {checked} WLAN items");
    }

    #[test]
    fn builtin_profiles_reference_existing_templates() {
        let profiles = builtin_profiles();
        let by_name = |n: &str| profiles.iter().find(|p| p.name == n);

        // The classifier resolves these two by name — they must stay present.
        assert!(
            by_name("Generic ping").is_some_and(|p| p.templates.is_empty()),
            "Generic ping must exist and be ICMP-only"
        );
        assert_eq!(
            by_name("Generic SNMP").map(|p| p.templates.clone()),
            Some(vec![TEMPLATE_STANDARD_SNMP])
        );
        // A representative split profile composes its vendor-health template.
        assert!(by_name("Cisco Catalyst switch (IOS/IOS-XE)")
            .unwrap()
            .templates
            .contains(&T_CISCO_IOS));

        // Every referenced template actually exists.
        let template_names: std::collections::BTreeSet<&str> =
            builtin_templates().iter().map(|t| t.name).collect();
        for p in &profiles {
            for t in &p.templates {
                assert!(
                    template_names.contains(t),
                    "{} references unknown template {t}",
                    p.name
                );
            }
        }
    }

    #[test]
    fn appended_profiles_have_expected_category_and_templates() {
        let profiles = builtin_profiles();
        let by_name = |n: &str| profiles.iter().find(|p| p.name == n);

        let wac = by_name("Huawei wireless controller").expect("Huawei WAC profile present");
        assert_eq!(wac.category, ProfileCategory::WirelessController);
        assert_eq!(wac.vendor, Some("Huawei"));
        assert!(wac.templates.contains(&T_HUAWEI), "WAC carries VRP health");
        assert!(
            wac.templates.contains(&T_HUAWEI_WLAN_CTL),
            "WAC carries the controller's AP and client totals (ADR-064 increment A)"
        );
        assert!(
            wac.templates.contains(&WlanFlavor::Huawei.template_name()),
            "WAC walks its AP table (ADR-064 increment B1)"
        );

        // ADR-064 Inc.F: the Cisco profile walks the AIRESPACE tables, and only those — a
        // Huawei template on it would be a per-poll walk of a table no Cisco has.
        let wlc = by_name("Cisco wireless controller").expect("Cisco WLC profile present");
        assert_eq!(wlc.category, ProfileCategory::WirelessController);
        assert_eq!(
            wlc.templates,
            vec![
                TEMPLATE_STANDARD_SNMP,
                WlanFlavor::CiscoAirespace.template_name(),
                WlanFlavor::CiscoAirespace.ssid_template_name(),
                WlanFlavor::CiscoAirespace.radio_template_name(),
                T_CISCO_CLOCK,
                T_ENGINE_UPTIME,
                T_CISCO_WLC,
            ]
        );

        let a10 = by_name("A10 Thunder ADC").expect("A10 load-balancer profile present");
        assert_eq!(a10.category, ProfileCategory::LoadBalancer);
        assert_eq!(a10.vendor, Some("A10 Networks"));
        assert!(a10.templates.contains(&T_HOST_RESOURCES));

        // ADR-140: generic sets only, by decision — no vendor health set exists for either yet.
        let ale = by_name("Alcatel-Lucent OmniSwitch").expect("OmniSwitch profile present");
        assert_eq!(ale.category, ProfileCategory::L3Switch);
        assert_eq!(ale.templates, vec![TEMPLATE_STANDARD_SNMP]);
        let ruckus = by_name("Ruckus wireless controller").expect("Ruckus controller present");
        assert_eq!(ruckus.category, ProfileCategory::WirelessController);
        assert_eq!(ruckus.templates, vec![TEMPLATE_STANDARD_SNMP]);
    }

    #[test]
    fn every_profile_has_templates_except_ping_only() {
        for p in builtin_profiles() {
            // ICMP-only (ping), URL/HTTP monitors, DNS monitors, Cisco Meraki *Dashboard API*
            // profiles, and an AP answered for by its controller carry no SNMP collection templates
            // — the metrics come from the per-node config / the org collector / the controller's
            // AP walk, not an OID set. (The SNMP "Cisco Meraki MX/MS" profiles still do.)
            if matches!(
                p.category,
                ProfileCategory::PingOnly | ProfileCategory::UrlCheck | ProfileCategory::DnsCheck
            ) || p.name.ends_with("(API)")
                || p.name == WIRELESS_AP_PROFILE
            {
                assert!(
                    p.templates.is_empty(),
                    "{} should carry no SNMP templates",
                    p.name
                );
            } else {
                assert!(
                    !p.templates.is_empty(),
                    "{} (SNMP) must attach at least one template",
                    p.name
                );
                assert!(
                    p.templates.contains(&TEMPLATE_STANDARD_SNMP),
                    "{} must build on the standard base",
                    p.name
                );
            }
        }
    }

    #[test]
    fn builtin_template_oids_are_dotted_digits() {
        // Mirror the API's is_valid_oid so seeded items can never be rejected on re-create.
        let dotted_digits = |oid: &str| {
            !oid.is_empty()
                && oid
                    .split('.')
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        };
        for t in builtin_templates() {
            for item in t.items {
                assert!(
                    dotted_digits(&item.oid),
                    "bad OID {} in {}",
                    item.oid,
                    t.name
                );
            }
        }
    }

    #[test]
    fn vpn_templates_carry_expected_metrics() {
        let templates = builtin_templates();
        let by_name = |n: &str| templates.iter().find(|t| t.name == n).unwrap();

        // Cisco remote-access VPN: session/user gauges + octet counters (all scalar GETs).
        let ra = &by_name(T_CISCO_RA_VPN).items;
        assert!(ra.iter().any(|i| i.metric_name == "cisco_ra_sessions"
            && i.kind == CollectionKind::Scalar
            && i.metric_kind == MetricKind::Gauge));
        assert!(
            ra.iter()
                .any(|i| i.metric_name == "cisco_ra_in_octets"
                    && i.metric_kind == MetricKind::Counter)
        );

        // Cisco IPsec tunnels: active-tunnel gauges + 64-bit throughput counters.
        let ipsec = &by_name(T_CISCO_IPSEC).items;
        assert!(ipsec
            .iter()
            .any(|i| i.metric_name == "cisco_ipsec_active_tunnels"
                && i.metric_kind == MetricKind::Gauge));
        assert!(ipsec
            .iter()
            .any(|i| i.metric_name == "cisco_ipsec_out_octets"
                && i.metric_kind == MetricKind::Counter));

        // Fortinet VPN: scalar tunnels-up + per-VDOM SSL-VPN users table.
        let fgt = &by_name(T_FORTINET_VPN).items;
        assert!(fgt.iter().any(
            |i| i.metric_name == "fortinet_vpn_tunnels_up" && i.kind == CollectionKind::Scalar
        ));
        assert!(fgt
            .iter()
            .any(|i| i.metric_name == "fortinet_sslvpn_users" && i.kind == CollectionKind::Table));

        // Palo Alto sessions/VPN: active sessions + GlobalProtect tunnels.
        let pan = &by_name(T_PANOS).items;
        assert!(pan.iter().any(|i| i.metric_name == "panos_sessions_active"));
        assert!(pan
            .iter()
            .any(|i| i.metric_name == "panos_gp_active_tunnels"));
    }

    #[test]
    fn firewall_profiles_attach_vpn_and_sensor_templates() {
        let profiles = builtin_profiles();
        let by_name = |n: &str| profiles.iter().find(|p| p.name == n).unwrap();

        let asa = &by_name("Cisco ASA firewall").templates;
        assert!(
            asa.contains(&T_CISCO_RA_VPN) && asa.contains(&T_CISCO_IPSEC),
            "ASA gains both VPN templates"
        );
        assert!(asa.contains(&T_ENTITY_SENSORS), "ASA gains entity sensors");
        assert!(by_name("Cisco Firepower (FTD)")
            .templates
            .contains(&T_CISCO_RA_VPN));
        assert!(by_name("Fortinet FortiGate")
            .templates
            .contains(&T_FORTINET_VPN));
        assert!(by_name("Palo Alto PAN-OS firewall")
            .templates
            .contains(&T_PANOS));
    }

    #[test]
    fn standard_host_and_ucd_templates_gained_p3_metrics() {
        let templates = builtin_templates();
        let by_name = |n: &str| templates.iter().find(|t| t.name == n).unwrap();

        let std = &by_name(TEMPLATE_STANDARD_SNMP).items;
        for m in ["if_in_discards", "if_out_discards", "if_admin_status"] {
            assert!(
                std.iter().any(|i| i.metric_name == m),
                "Standard SNMP missing {m}"
            );
        }
        assert!(by_name(T_HOST_RESOURCES)
            .items
            .iter()
            .any(|i| i.metric_name == "tcp_curr_estab"));
        let ucd = &by_name(T_NETSNMP).items;
        for m in ["ucd_load_1min", "ucd_swap_total_kb", "ucd_disk_used_pct"] {
            assert!(ucd.iter().any(|i| i.metric_name == m), "UCD missing {m}");
        }
    }

    #[test]
    fn meraki_profiles_present_and_snmp_only() {
        let profiles = builtin_profiles();
        let by_name = |n: &str| profiles.iter().find(|p| p.name == n);

        let mx = by_name("Cisco Meraki MX").expect("Meraki MX profile present");
        assert_eq!(mx.category, ProfileCategory::Firewall);
        assert_eq!(mx.vendor, Some("Cisco Meraki"));
        // Cloud-managed: Standard SNMP only — VPN/AutoVPN is Dashboard-API, not SNMP.
        assert_eq!(mx.templates, vec![TEMPLATE_STANDARD_SNMP]);

        let ms = by_name("Cisco Meraki MS switch").expect("Meraki MS profile present");
        assert_eq!(ms.category, ProfileCategory::L2Switch);
        assert_eq!(ms.templates, vec![TEMPLATE_STANDARD_SNMP]);
    }
}
