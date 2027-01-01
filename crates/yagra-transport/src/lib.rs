// SPDX-License-Identifier: AGPL-3.0-only
//! Yagra-transport — device I/O abstraction over ICMP / SNMP / HTTP.
//!
//! All device I/O goes through the [`Transport`] trait so pollers and discovery never
//! speak a raw protocol directly (ADR / coding-conventions). Protocol differences, raw
//! counter collection, and rate-limiting/backpressure live behind it. Crucially, rate
//! and utilization are **not** computed here — pollers store raw counters and rates are
//! derived at query/eval time (ADR-012), so this layer is stateless per device.
//!
//! [`LiveTransport`] is the production implementation (ICMP over an ICMP socket, which needs
//! `CAP_NET_RAW` or ping-socket permission); [`FakeTransport`] lets the poller and the walking
//! skeleton be exercised without privileges or a device.

use async_trait::async_trait;
use std::net::{IpAddr, SocketAddr};
// Only `FakeTransport`'s call log needs these, and it is gated the same way.
#[cfg(any(test, feature = "test-util"))]
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;

mod cloud;
mod dns;
mod http;
mod icmp;
mod meraki;
#[cfg(test)]
mod meraki_http_tests;
mod meraki_neighbors;
mod mist;
#[cfg(test)]
mod mist_http_tests;
#[cfg(test)]
mod module_source;
mod raw_read;
mod shape;
mod snmp;
mod snmp_v2c;
mod snmp_v3;
mod walk_budget;
mod wire_origin;
pub use cloud::{
    CloudApi, CloudCollectSpec, CloudCollected, CloudFetchError, CloudHealth, CloudInventory,
    CloudListedDevice, CloudOrgInfo, CloudRadio, CloudReading, CloudSiteInfo, CloudUsage,
};
pub use icmp::LiveTransport;
pub use meraki::{
    fetch_device_neighbors, fetch_ha_roles, fetch_inventory, fetch_network_lans,
    list_organizations, MerakiAvailability, MerakiDeviceInfo, MerakiDeviceNeighbors,
    MerakiFetchError, MerakiInventory, MerakiInventoryDevice, MerakiLanAddress, MerakiNetworkInfo,
    MerakiNetworkLan, MerakiOrgInfo, MERAKI_MIN_RPS,
};
pub use meraki_neighbors::MERAKI_NEIGHBOR_FORMAT;
#[cfg(any(test, feature = "test-util"))]
pub use raw_read::FakeAgent;
pub use raw_read::{RawPage, RawReadError, RawRow, RawSnmpSession, RawValue};
pub use shape::{FieldShape, ReadShape, RowsShape};
/// Why a multi-column walk stopped early, how long one may run, and how each of its columns ended.
///
/// The rest of `walk_budget` stays private: the budget, the per-column outcome and the counter are
/// this crate's business. **These types are not.** A walk that was cut before it reached a caller's
/// columns returned `Ok` with fewer rows, and no caller could tell that from a device that simply
/// does not implement them (ADR-110 Increment 6); and a caller that sizes its own budget has to be
/// able to say so, and to be told which column the deadline fell in (Increment 10). The budget's
/// multiple of the timeout is exported too, so a caller running two walks back to back can size the
/// second to the time the first left (ADR-201 Increment 2).
pub use walk_budget::{
    ColumnEnd, ColumnReport, TableWalk, Truncation, WalkLimits, WALK_BUDGET_TIMEOUTS,
};
pub use wire_origin::WireOrigin;

pub use yagra_common::{DnsChain, DnsRecordType, HttpAuth, HttpMethod, MerakiTier};

/// Outcome of an ICMP probe. Raw observations only — no derived rates.
#[derive(Debug, Clone, PartialEq)]
pub struct IcmpProbe {
    /// Whether the target responded at least once.
    pub reachable: bool,
    /// Mean round-trip time in milliseconds, if any reply was received.
    pub rtt_ms: Option<f64>,
    /// Packet loss percentage over the probe (0.0–100.0).
    pub loss_pct: f64,
    /// Echo requests actually put on the wire (≤ the requested count — the sweep stops early when
    /// nothing at all has replied by the deadline).
    pub sent: u8,
    /// Echo replies this process received back.
    ///
    /// ⚠️ Carried raw rather than derived from [`Self::loss_pct`]. The percentage is lossy at the
    /// edges and, more to the point, the question these two exist to answer is a **ratio against
    /// what the kernel received** — comparing a rounded percentage to `nstat IcmpInEchoReps` would
    /// blur exactly the gap being looked for (ADR-109).
    pub received: u8,
}

/// One numeric SNMP value: the OID it came from and its value as `f64`. Non-numeric
/// OIDs (strings, etc.) are skipped — only countable/gaugeable values become metrics.
/// Counters are reported **raw** (rates are derived at query time, ADR-012).
#[derive(Debug, Clone, PartialEq)]
pub struct SnmpSample {
    /// The dotted OID, e.g. `1.3.6.1.2.1.1.3.0`.
    pub oid: String,
    /// The value as a float (counters lose no range at MVP magnitudes).
    pub value: f64,
}

/// One string-valued SNMP scalar (e.g. `sysDescr.0`): the instance OID it came from and
/// its value. Used for device *identity* during discovery — metadata, never TSDB.
#[derive(Debug, Clone, PartialEq)]
pub struct SnmpStringSample {
    /// The dotted instance OID, e.g. `1.3.6.1.2.1.1.1.0`.
    pub oid: String,
    /// The string value (lossily decoded UTF-8; device-supplied, treat as untrusted).
    pub value: String,
}

/// One numeric value from a table walk: the column base it was walked from, the row's
/// index (the trailing sub-identifier — the ifIndex), and the raw value. The caller maps
/// `oid_base` back to a metric name (cardinality stays bounded that way).
#[derive(Debug, Clone, PartialEq)]
pub struct SnmpTableSample {
    /// The column base OID that was walked, e.g. `1.3.6.1.2.1.31.1.1.1.6`.
    pub oid_base: String,
    /// Row index (ifIndex) — the trailing sub-identifier of the instance OID.
    pub ifindex: u32,
    /// Raw value (counters reported as-is, ADR-012).
    pub value: f64,
}

/// One string value from a table walk (e.g. `ifName`/`ifAlias`): the column base, the
/// row's ifIndex, and the value. Used for interface *metadata* (PostgreSQL), never TSDB.
#[derive(Debug, Clone, PartialEq)]
pub struct SnmpTableString {
    /// The column base OID that was walked, e.g. `1.3.6.1.2.1.31.1.1.1.1`.
    pub oid_base: String,
    /// Row index (ifIndex).
    pub ifindex: u32,
    /// The string value (lossily decoded UTF-8; device-supplied, treat as untrusted).
    pub value: String,
}

/// One SNMP value as the agent typed it, for the walk path that must **not** coerce.
///
/// The two existing table walkers each collapse information on purpose: the numeric one drops
/// anything non-numeric, and the string one runs every value through lossy UTF-8. Both are right
/// for metrics and interface names, and both destroy an LLDP chassis id — `lldpRemChassisId` with
/// subtype `macAddress` is six raw bytes, and lossy decoding turns different MACs into the same
/// run of replacement characters. So this variant keeps the bytes, and the *caller* decides how to
/// read them (see `yagra_common::render_chassis_id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnmpValue {
    /// Any integer-ish value (`INTEGER`, `Counter32/64`, `Unsigned32`, `TimeTicks`) — the subtype
    /// columns that say how to read the octet strings arrive this way.
    Int(i64),
    /// An `OCTET STRING`, verbatim. Device-supplied: treat as untrusted, and do not assume UTF-8.
    Bytes(Vec<u8>),
    /// An `OBJECT IDENTIFIER`, dotted decimal.
    Oid(String),
}

/// One row from a walk that preserves the **full instance index** and the raw value.
///
/// [`SnmpTableSample`] and [`SnmpTableString`] fold a multi-part instance into a synthetic
/// `ifindex` via [`ifindex_from_tail`], which is fine when rows are only aggregated but fatal here:
/// `lldpRemTable` is indexed by `(lldpRemTimeMark, lldpRemLocalPortNum, lldpRemIndex)` and the
/// adjacency's whole meaning lives in those sub-identifiers. Folding them would leave rows that
/// cannot be reassembled into which local port faces which peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnmpInstanceRow {
    /// The column base OID that was walked, e.g. `1.0.8802.1.1.2.1.4.1.1.5`.
    pub oid_base: String,
    /// Every sub-identifier past the column base, unfolded.
    pub instance: Vec<u32>,
    /// The value as the agent typed it.
    pub value: SnmpValue,
}

/// What an instance walk collected, and whether it heard every column it asked for out.
///
/// The rows alone cannot say so. A column that times out between two that answer is skipped, the
/// walk carries on, and the result is `Ok` with the other columns' rows — shaped exactly like a
/// device that answered for those columns and does not implement the one that is missing. A caller
/// that reads rows **across** columns has to tell those apart: Huawei's patch table pairs a version
/// column with a running-state column, and a half-table reads as "no patch is running"
/// (ADR-138 Increment 3). Callers that use each column on its own can ignore the flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceWalk {
    pub rows: Vec<SnmpInstanceRow>,
    /// Every asked column was walked to its end by the agent — including an agent answering that it
    /// does not implement one. `false` when a column timed out, was skipped for a malformed OID, or was never asked because the deadline, silence or `max_rows` stopped the walk
    /// first.
    pub every_column_answered: bool,
    /// A column ended on an error the device sent, or on a reply that could not be read: a refused
    /// key, `genErr`. What it still held is not known, and `every_column_answered` does not say so.
    /// A caller that takes a missing row for a row that is gone has to ask.
    pub broke_off: bool,
}

/// What a URL/HTTP(S) probe needs from the job (the non-secret request shape). The poller maps
/// a [`yagra_bus::HttpCheck`] into this; expected-status matching is applied poller-side, not here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpProbeSpec {
    /// Full URL to request, e.g. `https://api.example.com/health`.
    pub url: String,
    /// Request method.
    pub method: HttpMethod,
    /// Verify the TLS certificate chain (default on; off only by operator opt-in).
    pub verify_tls: bool,
    /// Follow 3xx redirects.
    pub follow_redirects: bool,
    /// Credentials to present, already decrypted by core. `None` ⇒ an anonymous probe.
    pub auth: Option<HttpAuth>,
    /// Read at most this many bytes of the response body; `None` — the default for a monitor with
    /// no content rule — means **do not read the body at all** (ADR-047 Inc.2).
    ///
    /// Whether the captured prefix satisfies anything is decided poller-side, like the expected
    /// status: this layer reports raw observations (ADR-012). What it decides is only *how much* to
    /// pull, so one oversized page cannot cost a poller unbounded memory.
    pub body_capture_bytes: Option<u32>,
}

/// What a DNS name-resolution probe needs from the job (ADR-033). The poller maps a
/// [`yagra_bus::DnsCheck`] into this.
///
/// Unlike the other probes there is no separate result type: the probe returns
/// [`yagra_common::DnsChain`] directly, because the chain *is* the artifact — a transport-local
/// mirror would be a field-for-field copy the worker had to translate back for no benefit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsProbeSpec {
    /// The name to resolve, e.g. `horryworks.net`.
    pub name: String,
    /// Which record type the chain must reach.
    pub record_type: DnsRecordType,
    /// Recursive resolver to query; `None` ⇒ the poller container's system resolver.
    pub resolver: Option<std::net::SocketAddr>,
    /// Maximum CNAME hops before giving up.
    pub max_depth: u8,
}

/// Outcome of an HTTP/HTTPS probe. Raw observations only (ADR-012) — the poller derives
/// `http_up` from `reachable` + the expected-status match.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpProbe {
    /// Whether an HTTP response was received at all (any status counts).
    pub reachable: bool,
    /// The HTTP status code, if a response arrived.
    pub status_code: Option<u16>,
    /// Wall-clock request time in milliseconds.
    pub response_time_ms: f64,
    /// Days until the TLS server certificate expires (HTTPS only); `None` for plain HTTP or
    /// if the certificate couldn't be read.
    pub cert_days_to_expiry: Option<f64>,
    /// The prefix of the response body, when [`HttpProbeSpec::body_capture_bytes`] asked for one.
    /// `None` means the body was never read — not that it was empty.
    pub body: Option<BodyCapture>,
}

/// As much of a response body as the probe was allowed to read, and whether that was all of it.
///
/// **Deliberately does not derive `Debug`.** It rides inside [`HttpProbe`], which does derive it,
/// so a single `tracing::debug!(?probe)` would print up to a megabyte of a monitored endpoint's
/// response — which may hold session data, personal data, or a token the page happened to render.
/// The manual impl below reports the shape and never the content, exactly as
/// [`yagra_common::HttpAuth`] does for credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct BodyCapture {
    /// The captured bytes as text, decoded lossily.
    ///
    /// Lossy on purpose: the cut lands on a byte boundary, so a multi-byte character straddling it
    /// becomes a replacement character. That is harmless for substring matching and is strictly
    /// better than discarding a whole capture over its last character. A body that is not text at
    /// all (an image, a binary blob) decodes to nonsense and simply matches nothing — which is the
    /// honest answer for a keyword rule pointed at a binary endpoint.
    pub text: String,
    /// `true` when the body was longer than the budget, **or** when reading it failed part-way.
    /// Both mean the same thing to a rule: bytes exist that were not examined, so an absent keyword
    /// proves nothing (see `yagra_common::BodyMatch::satisfied_by`).
    pub truncated: bool,
}

impl std::fmt::Debug for BodyCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The length and the truncation flag are the diagnostic facts — they answer "did the budget
        // stop us", which is the only question a log line here is ever asked. The bytes are not.
        f.debug_struct("BodyCapture")
            .field("len", &self.text.len())
            .field("truncated", &self.truncated)
            .field("text", &"<not logged>")
            .finish()
    }
}

/// What one Cisco Meraki org-scoped collect needs (the non-secret request shape plus the resolved
/// API key). Strictly **read-only**: the collector issues GET only, and every request host is
/// checked against [`yagra_common::is_meraki_api_host`] so no host a server names can receive the
/// `api_key`. Where the requests physically go differs only in a lab build, and not through this
/// spec — see [`WireOrigin`] (ADR-166).
#[derive(Clone, PartialEq)]
pub struct MerakiCollectSpec {
    /// The Meraki organizationId (the API path segment).
    pub org_id: String,
    /// Dashboard API base URL (regional shard) — host-allow-listed before any request.
    pub base_url: String,
    /// Resolved read-only API key (decrypted by core; never logged).
    pub api_key: String,
    /// Which tier of endpoints to page this cycle.
    pub tier: MerakiTier,
    /// The watched networks: a collect keeps only these networks' rows (empty ⇒ all). It asks the
    /// whole organization and filters here, never sending them as `networkIds[]` — the Dashboard
    /// refuses a request target past 8,177 characters, which a couple of hundred network ids reach
    /// (ADR-164 decision 22).
    pub network_ids: Vec<String>,
    /// Page-size cap for paginated endpoints.
    pub per_page: u32,
    /// Conservative request-rate budget (requests/sec) the collector paces itself to.
    pub target_rps: f64,
    /// This tier's collect interval (the job's `interval_secs`). The traffic tier asks for usage
    /// over this window, so consecutive collects tile time (ADR-164 decision 23); other tiers ignore it.
    pub interval_secs: u32,
    /// The switch-port tier only: also read the ports' configured names this time (ADR-167 decision 1,
    /// `yagra_bus::MerakiCollectCheck::port_names`).
    pub port_names: bool,
    /// The wireless tier only: also read every access point's SSIDs and radio settings this time
    /// (ADR-168 decision 1, `yagra_bus::MerakiCollectCheck::ssid_statuses`).
    pub ssid_statuses: bool,
    /// The wireless tier only: the SSID read and nothing else — no client counts, no utilization
    /// on the radios (ADR-169 decision 2, `yagra_bus::MerakiCollectCheck::ssid_only`). Implies
    /// `ssid_statuses`.
    pub ssid_only: bool,
    /// The switch-port tier only: also read each port's LLDP/CDP neighbours this time (ADR-181,
    /// `yagra_bus::MerakiCollectCheck::neighbors`).
    pub neighbors: bool,
    /// How long the collect may keep asking. It ends there with what it has read.
    pub budget: Duration,
}

/// By hand so the key cannot reach a log through `{:?}`. Destructured whole, so a new field has to
/// be placed here.
impl std::fmt::Debug for MerakiCollectSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            org_id,
            base_url,
            api_key: _,
            tier,
            network_ids,
            per_page,
            target_rps,
            interval_secs,
            port_names,
            ssid_statuses,
            ssid_only,
            neighbors,
            budget,
        } = self;
        f.debug_struct("MerakiCollectSpec")
            .field("org_id", org_id)
            .field("base_url", base_url)
            .field("api_key", &"<redacted>")
            .field("tier", tier)
            .field("network_ids", network_ids)
            .field("per_page", per_page)
            .field("target_rps", target_rps)
            .field("interval_secs", interval_secs)
            .field("port_names", port_names)
            .field("ssid_statuses", ssid_statuses)
            .field("ssid_only", ssid_only)
            .field("neighbors", neighbors)
            .field("budget", budget)
            .finish()
    }
}

/// Raw per-device observations from a Meraki collect. The poller maps these to per-node
/// [`yagra_bus::PollResult`]s (thin-label gauge samples + uplink interface inventory). All Meraki
/// metrics are gauges (ADR-012 exception: the source pre-aggregates — no raw counters here).
#[derive(Debug, Clone, PartialEq)]
pub struct MerakiObservation {
    /// The device serial (the join key back to a node).
    pub serial: String,
    /// Metric samples for this device.
    pub samples: Vec<MerakiSample>,
    /// Uplinks seen (WAN1/WAN2/cellular) → the interface inventory (names for the UI).
    pub uplinks: Vec<MerakiUplink>,
    /// A switch's ports (ADR-167) → the interface inventory, as an SNMP switch's ifTable walk
    /// fills it. Empty on every other device and every other tier.
    pub ports: Vec<MerakiPort>,
    /// An access point's radios (ADR-168) → one `interfaces` row and one set of per-slot readings
    /// each, built on the poller by `yagra_bus::RadioReadings` so a Meraki radio publishes exactly
    /// what a controller-walked one does. Empty on every other device and every other tier.
    pub radios: Vec<MerakiRadio>,
    /// A switch's LLDP/CDP neighbours (ADR-181) → its `node_neighbors` row, replacing the stored
    /// set. `None` unless this collect read them **completely** and the listing named this switch:
    /// a read cut short says nothing about the switches it did not reach, and an empty set would
    /// erase theirs (decision 3, 4). `Some(vec![])` is a switch that was read and hears nothing.
    pub neighbors: Option<Vec<yagra_common::Neighbor>>,
}

/// One radio of a Meraki access point seen on a wireless collect (ADR-168 decision 2): its slot on the
/// AP node and whatever the collect read about it this time. Every reading is `None` when this
/// collect did not read it — the channel and power come from the twenty-minute SSID read only.
#[derive(Debug, Clone, PartialEq)]
pub struct MerakiRadio {
    /// The radio's slot on its AP node — [`yagra_common::WlanBand::slot_base`] for the first radio
    /// of a band, [`yagra_common::assign_radio_slots`]' numbering after that.
    pub slot: u32,
    /// The band it works in.
    pub band: yagra_common::WlanBand,
    /// Channel utilization over the last five minutes, percent (`total`).
    pub channel_util_pct: Option<f64>,
    /// The part of it that was not Wi-Fi, percent (`nonWifi`).
    pub non_wifi_util_pct: Option<f64>,
    /// The working channel.
    pub channel: Option<u32>,
    /// Transmit power, dBm.
    pub tx_power_dbm: Option<f64>,
}

/// One Meraki switch port seen on a switch-port collect (ADR-167): what goes in its `interfaces`
/// row. The port's readings (status, speed, traffic) travel as [`MerakiSample`]s keyed by
/// [`Self::ifindex`].
#[derive(Debug, Clone, PartialEq)]
pub struct MerakiPort {
    /// [`yagra_common::switch_port_ifindex`] of [`Self::port_id`].
    pub ifindex: u32,
    /// The Dashboard's port id (`"7"`, `"1_MA-MOD-8X10G_1"`) — the port's `if_name`.
    pub port_id: String,
    /// The name an operator gave the port in the Dashboard — its `if_alias`. `None` when the names
    /// were not read on this collect (they are read once an hour), so the stored one stays;
    /// `Some("")` when they were read and the port has none, so a removed name goes too.
    pub alias: Option<String>,
    /// Line rate in bits per second; `None` while the port has no link.
    pub speed_bps: Option<i64>,
    /// Negotiated duplex; `None` while the port has no link.
    pub duplex: Option<yagra_common::Duplex>,
    /// The port's mode and VLANs from its Dashboard configuration (ADR-201). Read with the names,
    /// so `None` on a collect that did not read them — and the stored snapshot stays.
    pub vlan: Option<yagra_common::PortVlan>,
}

/// What one Meraki collect brought back, and why it ended early if it did (ADR-164 decision 18).
///
/// A collect is best-effort: a listing that stops on page 3 still hands over pages 1 and 2, because
/// a device missing from one round is a gap in a chart. What that contract used to hide is the
/// round that brought back **nothing** — a Dashboard outage, a 429 storm and a dropped connection
/// all read as an `Ok` with no observations, the poller published no result, and every node of the
/// organization kept its last state with nothing saying why. `stopped` is the reason that was
/// being thrown away.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MerakiCollected {
    /// Per-device observations, possibly partial.
    pub observations: Vec<MerakiObservation>,
    /// Why a listing ended before the server said it was finished. `None` is a complete answer.
    pub stopped: Option<MerakiFetchError>,
    /// The first listing that stopped early **with none of the rows the collect keeps**, and why
    /// (ADR-164 decision 25). A tier that reads several listings — the uplink tier reads three — used to
    /// hide a listing that failed whenever another one answered.
    pub failed_listing: Option<(yagra_common::MerakiListing, MerakiFetchError)>,
    /// The listings that stopped early with some of those rows: the devices they had not reached
    /// are missing from [`Self::observations`] (ADR-164 decision 45).
    pub cut_short: Vec<yagra_common::MerakiListing>,
    /// The listings that ran to their end.
    pub complete: Vec<yagra_common::MerakiListing>,
}

impl MerakiCollected {
    /// Why this collect counts as **failed**: one of its listings stopped early with none of the
    /// rows it keeps, or the collect stopped early and brought nothing back at all.
    ///
    /// A partial answer is not a failure — the Dashboard did answer, which is the question an
    /// "API is not answering" alert asks. A complete answer that lists no device is not one
    /// either. A tier with several listings fails when one of them does, even while the others
    /// answered; which one is [`Self::failed_listing`] (ADR-164 decision 25). Only the availability
    /// tier raises an alert on it — the others are shown on the organization's page.
    #[must_use]
    pub fn failure(&self) -> Option<MerakiFetchError> {
        self.failed_listing
            .map(|(_, why)| why)
            .or_else(|| self.stopped.filter(|_| self.observations.is_empty()))
    }
}

/// One Meraki metric sample: a bounded metric name, an optional synthetic uplink ifindex, and a
/// gauge value.
#[derive(Debug, Clone, PartialEq)]
pub struct MerakiSample {
    /// Stable bounded metric name (e.g. `meraki_device_up`).
    pub metric: String,
    /// Synthetic uplink ifindex for per-uplink metrics; `None` for device-level.
    pub ifindex: Option<u32>,
    /// Gauge value.
    pub value: f64,
}

/// One Meraki uplink discovered on a collect: its synthetic ifindex and display name (WAN1/…).
/// Stored in the interface inventory so the UI can label per-uplink series (thin-label model).
#[derive(Debug, Clone, PartialEq)]
pub struct MerakiUplink {
    /// Synthetic ifindex (bounded — WAN1→1, WAN2→2, cellular→3).
    pub ifindex: u32,
    /// Display name (e.g. `WAN1`).
    pub name: String,
}

/// SNMPv3 USM parameters (resolved/decrypted by core and inlined into the job).
///
/// The name stays, the type does not: since ADR-084 this is [`yagra_common::SnmpV3Auth`], the one
/// definition the bus checks also carry. Keeping the local alias means every `SnmpV3Params` here
/// and in the poller reads the same as before, while `SnmpWalker::V3(check.auth.clone())` needs no
/// conversion — the walker and the job now speak the same type rather than two identical ones.
pub use yagra_common::SnmpV3Auth as SnmpV3Params;

/// Errors performing device I/O.
#[derive(Debug, Error)]
pub enum TransportError {
    /// Underlying socket/IO failure.
    #[error("transport io error: {0}")]
    Io(String),
    /// The transport for this protocol is not yet implemented.
    #[error("transport not implemented: {0}")]
    Unimplemented(&'static str),
    /// The device answered nothing at all: a multi-column walk stopped on
    /// `walk_budget::Truncation::Silent` having collected no rows (ADR-110 Increment 4), or a
    /// scalar GET whose every OID went unanswered (ADR-138 Increment 5).
    ///
    /// 🚨 **Distinct from an empty `Ok`, and that distinction is the whole point.**
    /// `Ok(vec![])` means "the agent answered, and does not implement these columns" — the property
    /// `walk_budget`'s safety argument rests on. This means nothing came back at all, which is what
    /// lets a caller that would otherwise fire more walks at the same silent device stop after the
    /// first. `execute_mau` fires three, and paid 10,006 ms instead of 4,002 for exactly that. The
    /// scalar GET's caller reads it the same way: the identity probe that rides the GET runs on an
    /// empty `Ok` — a device that answers `noSuchObject` to its whole profile still says what it
    /// is — and is not sent after this.
    #[error("no answer from {0}")]
    Silent(IpAddr),
    /// SNMPv3: the engine-discovery exchange every v3 session opens with got no answer in time
    /// (ADR-268). A variant of its own, rather than `Io` text, so the poller can name it on the
    /// result without matching a string. The message is the one `Io` used to carry, so the
    /// existing log lines read as before.
    #[error("transport io error: snmp v3 engine discovery {0}: timeout")]
    HandshakeTimeout(SocketAddr),
    /// SNMPv3: the engine-discovery exchange was answered with an error — an authentication
    /// complaint, a report PDU, an engine the device would not agree to (ADR-268).
    #[error("transport io error: snmp v3 engine discovery {addr}: {detail}")]
    HandshakeRefused { addr: SocketAddr, detail: String },
    /// SNMPv3: the session opened and every request was answered with an error rather than a
    /// value (ADR-268). Before this an all-error read came back as an empty `Ok`, which reads as
    /// "the agent implements none of these objects" — a healthy agent — when the device was in
    /// fact refusing the credential.
    #[error("{0} answered every request with an error")]
    Refused(IpAddr),
}

/// The failure stages a [`FakeTransport`] scalar GET can be told to report (ADR-268) — the ones a
/// real v3 GET reports as variants of their own.
#[cfg(any(test, feature = "test-util"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeSnmpFailure {
    /// The v3 engine-discovery exchange timed out.
    HandshakeTimeout,
    /// The v3 engine-discovery exchange was answered with an error.
    HandshakeRefused,
    /// Every request was answered with an error.
    Refused,
}

#[cfg(any(test, feature = "test-util"))]
impl FakeSnmpFailure {
    fn error(self, target: IpAddr) -> TransportError {
        let addr = SocketAddr::new(target, 161);
        match self {
            Self::HandshakeTimeout => TransportError::HandshakeTimeout(addr),
            Self::HandshakeRefused => TransportError::HandshakeRefused {
                addr,
                detail: "authentication failure".to_owned(),
            },
            Self::Refused => TransportError::Refused(target),
        }
    }
}

/// Abstraction over device access. Implementations: a real ICMP/SNMP/HTTP transport
/// (production) and [`FakeTransport`] (tests / skeleton).
#[async_trait]
pub trait Transport: Send + Sync {
    /// Send `count` ICMP echoes to `target`, each bounded by `timeout`, and report a
    /// single aggregated [`IcmpProbe`].
    async fn probe_icmp(
        &self,
        target: IpAddr,
        count: u8,
        timeout: Duration,
    ) -> Result<IcmpProbe, TransportError>;

    /// Fetch the given OIDs from `target` via SNMP v2c with `community`, returning the
    /// numeric values (non-numeric OIDs skipped). Counters are returned raw (ADR-012).
    async fn snmp_get(
        &self,
        target: IpAddr,
        community: &str,
        oids: &[String],
        timeout: Duration,
    ) -> Result<Vec<SnmpSample>, TransportError>;

    /// Fetch OIDs via SNMP v3 (USM) — pure-Rust `snmp2` backend (ADR-021). Counters are
    /// returned raw (ADR-012); auth/priv parameters come resolved from core (ADR-018/020).
    async fn snmp_v3_get(
        &self,
        target: IpAddr,
        params: &SnmpV3Params,
        oids: &[String],
        timeout: Duration,
    ) -> Result<Vec<SnmpSample>, TransportError>;

    /// Fetch string-valued scalar OIDs (e.g. `sysDescr.0` / `sysName.0`) via SNMP v3
    /// (USM). Non-string values are skipped. Used by discovery for device identity.
    async fn snmp_v3_get_strings(
        &self,
        target: IpAddr,
        params: &SnmpV3Params,
        oids: &[String],
        timeout: Duration,
    ) -> Result<Vec<SnmpStringSample>, TransportError>;

    /// Walk one or more table *column base* OIDs via SNMP v2c GETBULK, returning the
    /// numeric value of every row, tagged with its ifIndex. A column that fails keeps the rows it
    /// had paged, and the walk moves on (one bad column doesn't fail the poll). Counters are raw
    /// (ADR-012).
    ///
    /// `limits` says how long the walk may run — see [`WalkLimits`]. Every caller but the interface
    /// table walk passes [`WalkLimits::per_round_trip`], which is the budget every walk had before
    /// ADR-110 Increment 10.
    ///
    /// 🚨 **[`TableWalk::stopped`] says whether every column was actually asked for.** `Ok` with
    /// fewer rows than expected has two causes that look identical from here — the device does not
    /// implement those columns, or the walk's budget ran out before reaching them — and the caller
    /// has to act on them differently. `Some(_)` is how the interface walk knows its node's
    /// configured metric columns were never sent (ADR-110 Increment 6); [`TableWalk::columns`] says
    /// which ones, and where a column cut part-way stopped.
    async fn snmp_walk(
        &self,
        target: IpAddr,
        community: &str,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableSample>, TransportError>;

    /// Walk table *column base* OIDs whose values are strings (e.g. `ifName`, `ifAlias`),
    /// returning each row's string value tagged with its ifIndex. For interface metadata
    /// (PostgreSQL), never TSDB labels (ADR-011). `limits` and the report mean what they do on
    /// [`Transport::snmp_walk`].
    async fn snmp_walk_strings(
        &self,
        target: IpAddr,
        community: &str,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableString>, TransportError>;

    /// Walk numeric table *column base* OIDs via SNMP v3 (USM) GETBULK — the v3 analogue of
    /// [`Transport::snmp_walk`], returning one numeric row per instance tagged with its ifIndex.
    /// A per-column walk failure is logged and skipped. Counters are raw (ADR-012); auth/priv
    /// come resolved from core (ADR-018/020) and are never logged. `limits` and the report mean
    /// what they do on [`Transport::snmp_walk`].
    async fn snmp_v3_walk(
        &self,
        target: IpAddr,
        params: &SnmpV3Params,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableSample>, TransportError>;

    /// Walk string-valued table *column base* OIDs (e.g. `ifName`, `ifAlias`) via SNMP v3 (USM)
    /// GETBULK — the v3 analogue of [`Transport::snmp_walk_strings`]. For interface metadata
    /// (PostgreSQL), never TSDB labels (ADR-011).
    async fn snmp_v3_walk_strings(
        &self,
        target: IpAddr,
        params: &SnmpV3Params,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableString>, TransportError>;

    /// Walk table *column base* OIDs via SNMP v2c GETBULK, keeping each row's **full instance
    /// index** and its **raw** value (ADR-038). The neighbour walk needs both: `lldpRemTable`'s
    /// meaning is in its three-part index, and a chassis id is typed octets that lossy UTF-8 would
    /// destroy. A per-column walk failure is logged and skipped, as in the other walkers.
    ///
    /// `max_rows` bounds the **whole call**, across every column, and is enforced *while paging* —
    /// not by truncating the result. The distinction is the reason the parameter exists: a
    /// hundred-thousand-row ARP table has already cost its memory by the time a caller could
    /// truncate it (ADR-043 Increment 3).
    ///
    /// The rows come with whether every column answered — see [`InstanceWalk`] for why a caller
    /// pairing rows across columns cannot work that out from the rows.
    async fn snmp_walk_instances(
        &self,
        target: IpAddr,
        community: &str,
        column_oids: &[String],
        timeout: Duration,
        max_rows: usize,
    ) -> Result<InstanceWalk, TransportError>;

    /// The SNMP v3 (USM) analogue of [`Transport::snmp_walk_instances`]. Auth/priv come resolved
    /// from core (ADR-018/020) and are never logged.
    async fn snmp_v3_walk_instances(
        &self,
        target: IpAddr,
        params: &SnmpV3Params,
        column_oids: &[String],
        timeout: Duration,
        max_rows: usize,
    ) -> Result<InstanceWalk, TransportError>;

    /// [`Transport::snmp_walk_instances`] under a deadline the caller names, consulted before every
    /// page (ADR-303). A table sized by the network, read from an agent that gives twenty rows in a
    /// third of a second, would otherwise hold its device for minutes: the row cap bounds memory,
    /// not time. A walk the deadline cut comes back with the rows it had and
    /// `every_column_answered = false`.
    ///
    /// The default ignores the deadline, for the stand-ins in tests; the real transport overrides it.
    async fn snmp_walk_instances_until(
        &self,
        target: IpAddr,
        community: &str,
        column_oids: &[String],
        limits: WalkLimits,
        max_rows: usize,
    ) -> Result<InstanceWalk, TransportError> {
        self.snmp_walk_instances(target, community, column_oids, limits.timeout, max_rows)
            .await
    }

    /// The SNMP v3 (USM) analogue of [`Transport::snmp_walk_instances_until`].
    async fn snmp_v3_walk_instances_until(
        &self,
        target: IpAddr,
        params: &SnmpV3Params,
        column_oids: &[String],
        limits: WalkLimits,
        max_rows: usize,
    ) -> Result<InstanceWalk, TransportError> {
        self.snmp_v3_walk_instances(target, params, column_oids, limits.timeout, max_rows)
            .await
    }

    /// Probe an HTTP/HTTPS URL endpoint: reachability + status code + response time, and (for
    /// HTTPS) the server certificate's days-to-expiry. A network failure is reported as
    /// `reachable = false` (an outage), not an `Err`; `Err` is for un-runnable configs only
    /// (bad URL/scheme, SSRF-blocked target).
    async fn probe_http(
        &self,
        spec: &HttpProbeSpec,
        timeout: Duration,
    ) -> Result<HttpProbe, TransportError>;

    /// Resolve a DNS name through one recursive resolver, walking the CNAME chain so every hop is
    /// observable (ADR-033), and return the chain as observed.
    ///
    /// A DNS-level failure (NXDOMAIN / SERVFAIL / REFUSED / timeout / malformed response / CNAME
    /// loop / depth exceeded) is reported **inside** the returned chain as `failure = Some(..)`,
    /// not as an `Err` — the same contract as [`Transport::probe_http`]. `Err` is reserved for a
    /// check that cannot be run at all: an unusable name, an SSRF-blocked resolver address, or no
    /// system resolver to fall back on. The returned chain is already canonicalized.
    async fn resolve_dns(
        &self,
        spec: &DnsProbeSpec,
        timeout: Duration,
    ) -> Result<DnsChain, TransportError>;

    /// Run one Cisco Meraki org-scoped collect: page the given tier's Dashboard org-bulk endpoints
    /// (**GET only**, host-allow-listed, paced to `spec.target_rps`, honouring 429/`Retry-After`)
    /// and return raw per-device observations. A transient network/5xx failure yields the partial
    /// results collected so far (best-effort, like the ICMP arm) **together with why it stopped**
    /// ([`MerakiCollected::stopped`]); `Err` is reserved for un-runnable configs (bad/blocked base
    /// URL), an auth failure (401/403) and an unreadable answer.
    ///
    /// The error is [`MerakiFetchError`] rather than [`TransportError`] because the caller reports
    /// it to core as a closed reason (ADR-164 decision 18), and a string would have to be hidden.
    async fn collect_meraki(
        &self,
        spec: &MerakiCollectSpec,
        timeout: Duration,
    ) -> Result<MerakiCollected, MerakiFetchError>;

    /// Ask a cloud service about an organization's devices (ADR-299). **GET only**, and only to a host
    /// on the service's own list. `timeout` is per request.
    ///
    /// A default for the stand-ins, which have no organization to answer for.
    async fn collect_cloud(
        &self,
        _spec: CloudCollectSpec<'_>,
        _timeout: Duration,
    ) -> Result<CloudCollected, CloudFetchError> {
        Err(CloudFetchError::Config)
    }

    /// Open a conversation that reads an agent's tree with the wire types kept (ADR-297 stage 4).
    ///
    /// A default too: it is asked for by one feature, on a person's request, and a stand-in that
    /// polls has nothing to say to it.
    async fn open_raw_snmp(
        &self,
        _target: IpAddr,
        _credential: &yagra_common::SnmpCredential,
        _timeout: Duration,
    ) -> Result<Box<dyn RawSnmpSession>, TransportError> {
        Err(TransportError::Unimplemented("raw snmp"))
    }
}

/// A canned [`Transport`] for tests and the single-process walking skeleton.
///
/// Returns a fixed probe regardless of target, so poller logic can be exercised with no
/// raw-socket privilege and no real device.
///
/// **Test-only.** Gated behind this crate's own `cfg(test)` and the `test-util` feature, so it is
/// not compiled into the shipped library — a transport that reports every device reachable has no
/// business being reachable from a release binary. Downstream crates opt in from
/// **dev-dependencies** (`yagra-transport = { …, features = ["test-util"] }`); with resolver v2 that
/// does not leak into a normal `cargo build` of the dependent.
#[cfg(any(test, feature = "test-util"))]
#[derive(Debug, Clone)]
pub struct FakeTransport {
    /// The probe every ICMP call returns.
    pub probe: IcmpProbe,
    /// The samples every SNMP GET call returns.
    pub snmp: Vec<SnmpSample>,
    /// The numeric rows every SNMP table walk returns.
    pub snmp_table: Vec<SnmpTableSample>,
    /// The string rows every SNMP string-table walk returns (v2c and v3 share this canned set).
    pub snmp_table_strings: Vec<SnmpTableString>,
    /// The raw-instance rows every instance walk returns (v2c and v3 share this canned set).
    pub snmp_instances: Vec<SnmpInstanceRow>,
    /// The string scalars every SNMP v3 string GET returns.
    pub snmp_v3_strings: Vec<SnmpStringSample>,
    /// The probe every HTTP call returns.
    pub http: HttpProbe,
    /// The observations every Meraki collect returns.
    pub meraki: Vec<MerakiObservation>,
    /// Why every Meraki collect stopped early, if it did — handed back beside [`Self::meraki`].
    pub meraki_stopped: Option<MerakiFetchError>,
    /// When set, every Meraki collect is refused outright with this error.
    pub meraki_refused: Option<MerakiFetchError>,
    /// What every cloud collect answers.
    pub cloud: Result<CloudCollected, CloudFetchError>,
    /// How long every Meraki and cloud collect takes to answer.
    pub organization_delay: Duration,
    /// A listing of every Meraki collect that failed while the others answered (ADR-164 decision 25).
    pub meraki_failed_listing: Option<(yagra_common::MerakiListing, MerakiFetchError)>,
    /// The chain every DNS resolution returns.
    pub dns: DnsChain,
    /// Every SNMP call's requested OID list, in the order the calls were made.
    ///
    /// **What the poller asked the device for**, which is a different question from what came
    /// back — and the only one that can see a walk asking for the same column twice, or not
    /// asking at all. `ifHighSpeed` was walked twice per interface poll for months precisely
    /// because this did not exist: the canned rows are matched with `any()`, so a duplicated
    /// column returns the same row set and every assertion about the *result* agrees
    /// (ADR-110 Increment 3).
    ///
    /// ⚠️ **Shared across clones, deliberately.** A poller holds its transport behind
    /// `Arc<dyn Transport>`; a log that cloned would leave the test reading its own private copy
    /// and observing nothing. The flip side is that a fake reused between assertions
    /// accumulates — build a fresh one per test.
    pub asked: Arc<Mutex<Vec<Vec<String>>>>,
    /// When set, every scalar SNMP GET (v2c and v3) fails with this message instead of
    /// returning [`Self::snmp`].
    ///
    /// "The agent refused" and "the agent answered with nothing" are different device states
    /// that a caller can easily conflate, and the empty-vec default can only express the second.
    pub snmp_get_error: Option<String>,
    /// When set, every scalar SNMP GET (v2c and v3) fails at the stage named, ahead of
    /// [`Self::snmp_get_error`] (ADR-268) — the failures a real v3 GET reports as variants of their
    /// own rather than as `Io` text.
    pub snmp_get_failure: Option<FakeSnmpFailure>,
    /// When set, every scalar SNMP GET (v2c and v3) reports the device as silent —
    /// `TransportError::Silent` — instead of returning [`Self::snmp`].
    ///
    /// The third device state a scalar GET can be in (ADR-138 Increment 5): not refused, not
    /// answered with nothing, but never answered at all. The identity probe rides the scalar GET
    /// and runs on the empty answer and not on this, and a test that cannot produce this cannot
    /// see the probe sent at a device that is not there.
    pub snmp_gets_silent: bool,
    /// When set, every **instance** walk (v2c and v3) reports the device as silent —
    /// `TransportError::Silent` — instead of returning [`Self::snmp_instances`].
    ///
    /// The state a real walker reaches when two columns in a row go unanswered (ADR-110
    /// Increment 4). It is its own field rather than a reuse of [`Self::snmp_get_error`]
    /// because the whole question these two answer is different: an empty `Ok` from an
    /// instance walk means "the agent does not implement these columns", and only this
    /// means "nothing came back". A caller that fires more walks at the device must
    /// distinguish them, and a test that cannot produce the second cannot see it fail to.
    pub snmp_instances_silent: bool,
    /// When set, every **instance** walk (v2c and v3) still returns [`Self::snmp_instances`] but
    /// reports that not every column answered — the walk a real agent produces when one column
    /// times out between two that answer (ADR-138 Increment 3).
    pub snmp_instances_unanswered: bool,
    /// Column OIDs whose presence in a walk's request makes **that walk** report an incomplete
    /// answer, while every other walk at the same device stays complete.
    ///
    /// 🚨 [`Self::snmp_instances_unanswered`] is device-wide, which makes it useless for a caller
    /// that fires **more than one** walk and depends on only some of them — every walk fails
    /// together, so a test cannot tell "the list survived the column that failed" from "nothing
    /// failed". That is not hypothetical: it is why the first version of ADR-064 Inc.E's
    /// regression test stayed green with the optional columns moved back into the required walk
    /// (`failure-injection-must-break-only-the-read-under-test`).
    pub unanswered_instance_columns: Vec<String>,
    /// Instance columns whose walk ends on an error the device sent ([`InstanceWalk::broke_off`]).
    pub broken_instance_columns: Vec<String>,
    /// Instance rows a v2c walk answers for **one community only**, in place of
    /// [`Self::snmp_instances`] — how a Catalyst answers `community@vlan` with that VLAN's own MAC
    /// table (ADR-303). A community not named here gets the ordinary canned rows.
    pub instances_by_community: std::collections::BTreeMap<String, Vec<SnmpInstanceRow>>,
    /// Communities a v2c instance walk gets no answer under, while the others go on answering.
    pub silent_communities: std::collections::BTreeSet<String>,
    /// The per-round-trip timeout every instance walk (v2c and v3) was called with, oldest first —
    /// so a test can see that a caller which stretches one walk's patience really passed it on
    /// (ADR-138 Increment 4). [`Self::asked`] records what was asked, never how long to wait.
    pub instance_walk_timeouts: Arc<Mutex<Vec<Duration>>>,
    /// The [`WalkLimits`] every numeric and string table walk (v2c and v3) was called with, oldest
    /// first — so a test can see the deadline a caller computed, which no row it gets back reflects
    /// (ADR-110 Increment 10).
    pub walk_limits: Arc<Mutex<Vec<WalkLimits>>>,
    /// When set, every **numeric column** walk (v2c and v3) reports itself as having stopped early
    /// with this reason, alongside whatever [`Self::snmp_table`] rows it returns.
    ///
    /// 🚨 **The rows and the verdict are independent on purpose, because that is the real shape of
    /// the failure.** A truncated walk answers its first columns and never sends the rest, so it
    /// returns rows *and* a reason — a fake that could only do one or the other could not build the
    /// case ADR-110 Increment 6 is about: a device whose metadata columns all answered while none
    /// of its configured metric columns were ever asked for.
    pub snmp_walk_truncated: Option<Truncation>,
    /// When set, every **numeric column** walk (v2c and v3) fails with this message instead of
    /// returning [`Self::snmp_table`].
    ///
    /// The walk analogue of [`Self::snmp_get_error`], and its own field for the same reason: an
    /// empty `Ok` means "the agent implements none of these columns", and only an `Err` means the
    /// conversation never happened. A caller that must behave differently on the second — the
    /// interface walk owes its completeness gauge on *every* path, including this one — cannot be
    /// tested at all while the fake can only produce the first.
    pub snmp_walk_error: Option<String>,
    /// When set, every **string column** walk (v2c and v3) still returns
    /// [`Self::snmp_table_strings`] but ends the way this fault says (ADR-158).
    ///
    /// Its own field rather than a reuse of [`Self::snmp_walk_truncated`], which only numeric walks
    /// read: the row-name walk issues a numeric walk and a string walk against one device, and a
    /// test has to be able to break one without the other.
    pub string_walk_fault: Option<StringWalkFault>,
}

/// How a fake string walk ends short, in the shapes the real walkers produce. See
/// [`FakeTransport::string_walk_fault`].
#[cfg(any(test, feature = "test-util"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StringWalkFault {
    /// The deadline fell part-way down the columns: every column that returned a row was cut
    /// (`Partial`, resuming after its last row), the rest were never asked, `stopped` is `Deadline`.
    CutAtDeadline,
    /// The budget called the device silent: every column that returned no row `Failed`, `stopped`
    /// is `Silent`.
    Silent,
    /// Every column that returned no row `Failed`, and **nothing says `stopped`** — what a real
    /// walker gives a silent device asked for a single column, because the budget needs two failures
    /// in a row before it calls the device silent.
    ColumnsFailed,
}

/// The canned `rows` whose column was asked for, with one report per asked column.
///
/// A column is [`ColumnEnd::Answered`] unless the walk is `truncated` and the column returned no row,
/// in which case it is [`ColumnEnd::NotAsked`] — the shape a real truncated walk leaves: its first
/// columns answered, the rest never sent. ⚠️ So a fake cannot build a column cut part-way; the
/// scripted agent in `snmp.rs` is where that is tested.
#[cfg(any(test, feature = "test-util"))]
fn canned_walk<R: Clone>(
    rows: &[R],
    base_of: impl Fn(&R) -> &str,
    column_oids: &[String],
    truncated: Option<Truncation>,
) -> TableWalk<R> {
    let rows: Vec<R> = rows
        .iter()
        .filter(|r| column_oids.iter().any(|c| c == base_of(r)))
        .cloned()
        .collect();
    let columns = column_oids
        .iter()
        .map(|column| ColumnReport {
            column: column.clone(),
            end: if truncated.is_none() || rows.iter().any(|r| base_of(r) == column) {
                ColumnEnd::Answered
            } else {
                ColumnEnd::NotAsked
            },
        })
        .collect();
    TableWalk {
        rows,
        columns,
        stopped: truncated,
    }
}

/// A canned one-hop chain resolving to `10.1.2.3`, or the same query having timed out.
#[cfg(any(test, feature = "test-util"))]
fn fake_dns_chain(resolved: bool) -> DnsChain {
    DnsChain {
        query: "example.test".to_owned(),
        record_type: DnsRecordType::A,
        resolver: "system".to_owned(),
        hops: if resolved {
            vec![yagra_common::DnsHop {
                name: "example.test".to_owned(),
                answers: vec![yagra_common::DnsAnswer {
                    record: yagra_common::DnsRecord::A {
                        addr: std::net::Ipv4Addr::new(10, 1, 2, 3),
                    },
                    ttl: 60,
                }],
            }]
        } else {
            Vec::new()
        },
        failure: if resolved {
            None
        } else {
            Some(yagra_common::DnsFailure::Timeout)
        },
        resolve_ms: 1.0,
    }
}

#[cfg(any(test, feature = "test-util"))]
impl FakeTransport {
    /// The canned instance rows for `column_oids`, honouring `max_rows`.
    ///
    /// The fake enforces the cap because a test is where a caller's budget arithmetic gets checked:
    /// a fake that ignored `max_rows` would let a caller pass the wrong bound and still pass its
    /// tests, and the real walk only proves itself against a device with a hundred-thousand-row
    /// table. Truncated after filtering and in declaration order, so which rows survive is
    /// deterministic.
    fn canned_instances(
        &self,
        source: &[SnmpInstanceRow],
        column_oids: &[String],
        max_rows: usize,
    ) -> InstanceWalk {
        InstanceWalk {
            rows: source
                .iter()
                .filter(|r| column_oids.iter().any(|c| c == &r.oid_base))
                .take(max_rows)
                .cloned()
                .collect(),
            every_column_answered: !self.snmp_instances_unanswered
                && !column_oids
                    .iter()
                    .any(|c| self.unanswered_instance_columns.contains(c)),
            broke_off: column_oids
                .iter()
                .any(|c| self.broken_instance_columns.contains(c)),
        }
    }

    /// The canned string rows for `column_oids`, ended as [`Self::string_walk_fault`] says.
    fn canned_string_walk(&self, column_oids: &[String]) -> TableWalk<SnmpTableString> {
        let mut walk = canned_walk(
            &self.snmp_table_strings,
            |r| r.oid_base.as_str(),
            column_oids,
            None,
        );
        let Some(fault) = self.string_walk_fault else {
            return walk;
        };
        for report in &mut walk.columns {
            let last_row = walk
                .rows
                .iter()
                .rev()
                .find(|r| r.oid_base == report.column)
                .map(|r| r.ifindex);
            report.end = match (fault, last_row) {
                (StringWalkFault::CutAtDeadline, Some(row)) => ColumnEnd::Partial {
                    resume_after: vec![row],
                },
                (StringWalkFault::CutAtDeadline, None) => ColumnEnd::NotAsked,
                (StringWalkFault::Silent | StringWalkFault::ColumnsFailed, Some(_)) => {
                    ColumnEnd::Answered
                }
                (StringWalkFault::Silent | StringWalkFault::ColumnsFailed, None) => {
                    ColumnEnd::Failed
                }
            };
        }
        walk.stopped = match fault {
            StringWalkFault::CutAtDeadline => Some(Truncation::Deadline),
            StringWalkFault::Silent => Some(Truncation::Silent),
            StringWalkFault::ColumnsFailed => None,
        };
        walk
    }

    /// Note that an SNMP call asked for `oids`. See [`Self::asked`] for why this is recorded.
    fn record_asked(&self, oids: &[String]) {
        if let Ok(mut log) = self.asked.lock() {
            log.push(oids.to_vec());
        }
    }

    /// Note that a table walk asked for `oids` within `limits`.
    fn record_walk(&self, oids: &[String], limits: WalkLimits) {
        self.record_asked(oids);
        if let Ok(mut log) = self.walk_limits.lock() {
            log.push(limits);
        }
    }

    /// Every table walk's [`WalkLimits`], oldest first — a snapshot, for the reason [`Self::asked`]
    /// is one.
    #[must_use]
    pub fn walk_limits(&self) -> Vec<WalkLimits> {
        self.walk_limits
            .lock()
            .map(|log| log.clone())
            .unwrap_or_default()
    }

    /// Every SNMP call's requested OID list, oldest first.
    ///
    /// A snapshot rather than a guard, so a test can assert against it without holding the lock
    /// while it panics — a poisoned mutex turns one failing assertion into every later test in
    /// the file failing for an unrelated reason.
    #[must_use]
    pub fn asked(&self) -> Vec<Vec<String>> {
        self.asked.lock().map(|log| log.clone()).unwrap_or_default()
    }

    /// Every instance walk's per-round-trip timeout, oldest first — a snapshot, for the reason
    /// [`Self::asked`] is one.
    #[must_use]
    pub fn instance_walk_timeouts(&self) -> Vec<Duration> {
        self.instance_walk_timeouts
            .lock()
            .map(|log| log.clone())
            .unwrap_or_default()
    }

    /// A fake that always reports the target reachable with the given RTT (and an HTTP 200).
    #[must_use]
    pub fn reachable(rtt_ms: f64) -> Self {
        Self {
            probe: IcmpProbe {
                reachable: true,
                rtt_ms: Some(rtt_ms),
                loss_pct: 0.0,
                // Kept consistent with `loss_pct` on purpose: a fake whose counts disagree with its
                // own percentage would let a reader of either one pass while the other is wrong.
                // Three is the shipped `IcmpCheck::default().count`.
                sent: 3,
                received: 3,
            },
            snmp: Vec::new(),
            snmp_table: Vec::new(),
            snmp_table_strings: Vec::new(),
            snmp_instances: Vec::new(),
            snmp_v3_strings: Vec::new(),
            http: HttpProbe {
                reachable: true,
                status_code: Some(200),
                response_time_ms: rtt_ms,
                cert_days_to_expiry: None,
                body: None,
            },
            meraki: Vec::new(),
            meraki_stopped: None,
            meraki_refused: None,
            cloud: Ok(CloudCollected::default()),
            organization_delay: Duration::ZERO,
            meraki_failed_listing: None,
            asked: Arc::new(Mutex::new(Vec::new())),
            snmp_get_error: None,
            snmp_get_failure: None,
            snmp_gets_silent: false,
            snmp_instances_silent: false,
            snmp_instances_unanswered: false,
            unanswered_instance_columns: Vec::new(),
            broken_instance_columns: Vec::new(),
            instances_by_community: std::collections::BTreeMap::new(),
            silent_communities: std::collections::BTreeSet::new(),
            instance_walk_timeouts: Arc::new(Mutex::new(Vec::new())),
            walk_limits: Arc::new(Mutex::new(Vec::new())),
            snmp_walk_truncated: None,
            snmp_walk_error: None,
            string_walk_fault: None,
            dns: fake_dns_chain(true),
        }
    }

    /// A fake that always reports the target unreachable (100% loss; HTTP unreachable).
    #[must_use]
    pub fn unreachable() -> Self {
        Self {
            probe: IcmpProbe {
                reachable: false,
                rtt_ms: None,
                loss_pct: 100.0,
                sent: 3,
                received: 0,
            },
            snmp: Vec::new(),
            snmp_table: Vec::new(),
            snmp_table_strings: Vec::new(),
            snmp_instances: Vec::new(),
            snmp_v3_strings: Vec::new(),
            http: HttpProbe {
                reachable: false,
                status_code: None,
                response_time_ms: 0.0,
                cert_days_to_expiry: None,
                body: None,
            },
            meraki: Vec::new(),
            meraki_stopped: None,
            meraki_refused: None,
            cloud: Ok(CloudCollected::default()),
            organization_delay: Duration::ZERO,
            meraki_failed_listing: None,
            asked: Arc::new(Mutex::new(Vec::new())),
            snmp_get_error: None,
            snmp_get_failure: None,
            snmp_gets_silent: false,
            snmp_instances_silent: false,
            snmp_instances_unanswered: false,
            unanswered_instance_columns: Vec::new(),
            broken_instance_columns: Vec::new(),
            instances_by_community: std::collections::BTreeMap::new(),
            silent_communities: std::collections::BTreeSet::new(),
            instance_walk_timeouts: Arc::new(Mutex::new(Vec::new())),
            walk_limits: Arc::new(Mutex::new(Vec::new())),
            snmp_walk_truncated: None,
            snmp_walk_error: None,
            string_walk_fault: None,
            dns: fake_dns_chain(false),
        }
    }

    /// Set the canned SNMP GET samples this fake returns.
    #[must_use]
    pub fn with_snmp(mut self, samples: Vec<SnmpSample>) -> Self {
        self.snmp = samples;
        self
    }

    /// Make every scalar SNMP GET (v2c and v3) fail, as an unreachable or refusing agent does.
    #[must_use]
    pub fn with_snmp_get_error(mut self, message: &str) -> Self {
        self.snmp_get_error = Some(message.to_owned());
        self
    }

    /// Make every scalar SNMP GET (v2c and v3) fail at `stage`, as a real v3 GET does (ADR-268).
    #[must_use]
    pub fn with_snmp_get_failure(mut self, stage: FakeSnmpFailure) -> Self {
        self.snmp_get_failure = Some(stage);
        self
    }

    /// Make every scalar SNMP GET (v2c and v3) report the device as silent, as the real GET does
    /// when not one of the OIDs it asked for was answered (ADR-138 Increment 5).
    #[must_use]
    pub fn with_silent_snmp_gets(mut self) -> Self {
        self.snmp_gets_silent = true;
        self
    }

    /// Make every instance walk (v2c and v3) report the device as silent, as a walker does
    /// once two columns in a row go unanswered (ADR-110 Increment 4).
    #[must_use]
    pub fn with_silent_instance_walks(mut self) -> Self {
        self.snmp_instances_silent = true;
        self
    }

    /// Make every instance walk (v2c and v3) return its rows but report that not every column
    /// answered, as a walker does when one column times out and the next answers (ADR-138
    /// Increment 3).
    #[must_use]
    pub fn with_unanswered_instance_columns(mut self) -> Self {
        self.snmp_instances_unanswered = true;
        self
    }

    /// Make only the walks that ask for `column_oids` report an incomplete answer — the device
    /// implements everything else. See [`Self::unanswered_instance_columns`] for why the
    /// device-wide switch above cannot stand in for this.
    #[must_use]
    pub fn with_unanswered_instance_column(mut self, oid: impl Into<String>) -> Self {
        self.unanswered_instance_columns.push(oid.into());
        self
    }

    /// Make every instance walk that asks for `oid` end on an error the device sent
    /// ([`InstanceWalk::broke_off`]).
    #[must_use]
    pub fn with_broken_instance_column(mut self, oid: impl Into<String>) -> Self {
        self.broken_instance_columns.push(oid.into());
        self
    }

    /// Make every numeric column walk (v2c and v3) report that it stopped early with `reason`,
    /// while still returning whatever [`Self::snmp_table`] rows it was given.
    ///
    /// The device this builds is the one ADR-110 Increment 6 was written for: it answers, and the
    /// walk runs out of budget part-way down the column list. Give it the *metadata* rows only and
    /// it reproduces the real fault exactly — a node whose ports all have names and speeds and
    /// whose configured metric columns were never sent.
    #[must_use]
    pub fn with_truncated_walks(mut self, reason: Truncation) -> Self {
        self.snmp_walk_truncated = Some(reason);
        self
    }

    /// Make every numeric column walk (v2c and v3) fail outright, as an unreachable agent does.
    #[must_use]
    pub fn with_snmp_walk_error(mut self, message: &str) -> Self {
        self.snmp_walk_error = Some(message.to_owned());
        self
    }

    /// Set the canned numeric table-walk rows this fake returns.
    #[must_use]
    pub fn with_snmp_table(mut self, rows: Vec<SnmpTableSample>) -> Self {
        self.snmp_table = rows;
        self
    }

    /// Make every string column walk (v2c and v3) end short as `fault` says, while still returning
    /// whatever [`Self::snmp_table_strings`] rows it was given.
    #[must_use]
    pub fn with_string_walk_fault(mut self, fault: StringWalkFault) -> Self {
        self.string_walk_fault = Some(fault);
        self
    }

    /// Set the canned string table-walk rows this fake returns.
    #[must_use]
    pub fn with_snmp_table_strings(mut self, rows: Vec<SnmpTableString>) -> Self {
        self.snmp_table_strings = rows;
        self
    }

    /// Set the canned HTTP probe this fake returns.
    #[must_use]
    pub fn with_http(mut self, probe: HttpProbe) -> Self {
        self.http = probe;
        self
    }

    /// Set the canned DNS chain this fake returns.
    #[must_use]
    pub fn with_dns(mut self, chain: DnsChain) -> Self {
        self.dns = chain;
        self
    }

    /// Set the canned Meraki observations this fake returns.
    #[must_use]
    pub fn with_meraki(mut self, observations: Vec<MerakiObservation>) -> Self {
        self.meraki = observations;
        self
    }

    /// Make every Meraki collect stop early for `why`, still handing over [`Self::meraki`].
    #[must_use]
    pub fn with_meraki_stopped(mut self, why: MerakiFetchError) -> Self {
        self.meraki_stopped = Some(why);
        self
    }

    /// Make one listing of every Meraki collect fail while the others answer (ADR-164 decision 25).
    #[must_use]
    pub fn with_meraki_listing_failed(
        mut self,
        listing: yagra_common::MerakiListing,
        why: MerakiFetchError,
    ) -> Self {
        self.meraki_failed_listing = Some((listing, why));
        self
    }

    /// What every cloud collect answers.
    #[must_use]
    pub fn with_cloud(mut self, answer: Result<CloudCollected, CloudFetchError>) -> Self {
        self.cloud = answer;
        self
    }

    /// Make every Meraki and cloud collect take this long to answer.
    #[must_use]
    pub fn answering_an_organization_after(mut self, delay: Duration) -> Self {
        self.organization_delay = delay;
        self
    }

    /// Make every Meraki collect be refused outright (a rejected key, an unusable base URL).
    #[must_use]
    pub fn with_meraki_refused(mut self, why: MerakiFetchError) -> Self {
        self.meraki_refused = Some(why);
        self
    }
}

#[cfg(any(test, feature = "test-util"))]
#[async_trait]
impl Transport for FakeTransport {
    async fn probe_icmp(
        &self,
        _target: IpAddr,
        _count: u8,
        _timeout: Duration,
    ) -> Result<IcmpProbe, TransportError> {
        Ok(self.probe.clone())
    }

    async fn snmp_get(
        &self,
        target: IpAddr,
        _community: &str,
        oids: &[String],
        _timeout: Duration,
    ) -> Result<Vec<SnmpSample>, TransportError> {
        // Recorded before the verdict, as the real GET is sent before the device is silent.
        self.record_asked(oids);
        if let Some(stage) = self.snmp_get_failure {
            return Err(stage.error(target));
        }
        if self.snmp_gets_silent {
            return Err(TransportError::Silent(target));
        }
        match &self.snmp_get_error {
            Some(e) => Err(TransportError::Io(e.clone())),
            None => Ok(self.snmp.clone()),
        }
    }

    async fn snmp_v3_get(
        &self,
        target: IpAddr,
        _params: &SnmpV3Params,
        oids: &[String],
        _timeout: Duration,
    ) -> Result<Vec<SnmpSample>, TransportError> {
        self.record_asked(oids);
        if let Some(stage) = self.snmp_get_failure {
            return Err(stage.error(target));
        }
        if self.snmp_gets_silent {
            return Err(TransportError::Silent(target));
        }
        match &self.snmp_get_error {
            Some(e) => Err(TransportError::Io(e.clone())),
            None => Ok(self.snmp.clone()),
        }
    }

    async fn snmp_v3_get_strings(
        &self,
        _target: IpAddr,
        _params: &SnmpV3Params,
        oids: &[String],
        _timeout: Duration,
    ) -> Result<Vec<SnmpStringSample>, TransportError> {
        self.record_asked(oids);
        Ok(self
            .snmp_v3_strings
            .iter()
            .filter(|s| oids.iter().any(|o| o == &s.oid))
            .cloned()
            .collect())
    }

    async fn snmp_walk(
        &self,
        _target: IpAddr,
        _community: &str,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableSample>, TransportError> {
        self.record_walk(column_oids, limits);
        if let Some(msg) = &self.snmp_walk_error {
            return Err(TransportError::Io(msg.clone()));
        }
        // Return only the rows for the requested columns, as a real per-column walk would.
        Ok(canned_walk(
            &self.snmp_table,
            |r| r.oid_base.as_str(),
            column_oids,
            self.snmp_walk_truncated,
        ))
    }

    async fn snmp_walk_strings(
        &self,
        _target: IpAddr,
        _community: &str,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableString>, TransportError> {
        self.record_walk(column_oids, limits);
        Ok(self.canned_string_walk(column_oids))
    }

    async fn snmp_v3_walk(
        &self,
        _target: IpAddr,
        _params: &SnmpV3Params,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableSample>, TransportError> {
        self.record_walk(column_oids, limits);
        if let Some(msg) = &self.snmp_walk_error {
            return Err(TransportError::Io(msg.clone()));
        }
        // Same canned rows as the v2c walk — the fake is protocol-agnostic.
        Ok(canned_walk(
            &self.snmp_table,
            |r| r.oid_base.as_str(),
            column_oids,
            self.snmp_walk_truncated,
        ))
    }

    async fn snmp_v3_walk_strings(
        &self,
        _target: IpAddr,
        _params: &SnmpV3Params,
        column_oids: &[String],
        limits: WalkLimits,
    ) -> Result<TableWalk<SnmpTableString>, TransportError> {
        self.record_walk(column_oids, limits);
        Ok(self.canned_string_walk(column_oids))
    }

    async fn snmp_walk_instances(
        &self,
        _target: IpAddr,
        community: &str,
        column_oids: &[String],
        _timeout: Duration,
        max_rows: usize,
    ) -> Result<InstanceWalk, TransportError> {
        self.record_asked(column_oids);
        if let Ok(mut log) = self.instance_walk_timeouts.lock() {
            log.push(_timeout);
        }
        if self.snmp_instances_silent || self.silent_communities.contains(community) {
            return Err(TransportError::Silent(_target));
        }
        let source = self
            .instances_by_community
            .get(community)
            .unwrap_or(&self.snmp_instances);
        Ok(self.canned_instances(source, column_oids, max_rows))
    }

    async fn snmp_v3_walk_instances(
        &self,
        _target: IpAddr,
        _params: &SnmpV3Params,
        column_oids: &[String],
        _timeout: Duration,
        max_rows: usize,
    ) -> Result<InstanceWalk, TransportError> {
        self.record_asked(column_oids);
        if let Ok(mut log) = self.instance_walk_timeouts.lock() {
            log.push(_timeout);
        }
        if self.snmp_instances_silent {
            return Err(TransportError::Silent(_target));
        }
        // Same canned rows as the v2c walk — the fake is protocol-agnostic.
        Ok(self.canned_instances(&self.snmp_instances, column_oids, max_rows))
    }

    async fn probe_http(
        &self,
        _spec: &HttpProbeSpec,
        _timeout: Duration,
    ) -> Result<HttpProbe, TransportError> {
        Ok(self.http.clone())
    }

    async fn resolve_dns(
        &self,
        _spec: &DnsProbeSpec,
        _timeout: Duration,
    ) -> Result<DnsChain, TransportError> {
        Ok(self.dns.clone())
    }

    async fn collect_meraki(
        &self,
        _spec: &MerakiCollectSpec,
        _timeout: Duration,
    ) -> Result<MerakiCollected, MerakiFetchError> {
        tokio::time::sleep(self.organization_delay).await;
        if let Some(why) = self.meraki_refused {
            return Err(why);
        }
        Ok(MerakiCollected {
            observations: self.meraki.clone(),
            stopped: self.meraki_stopped,
            failed_listing: self.meraki_failed_listing,
            ..MerakiCollected::default()
        })
    }

    async fn collect_cloud(
        &self,
        _spec: CloudCollectSpec<'_>,
        _timeout: Duration,
    ) -> Result<CloudCollected, CloudFetchError> {
        tokio::time::sleep(self.organization_delay).await;
        self.cloud.clone()
    }
}

/// Row key for a table instance from its **tail** — the sub-identifiers past the column base. A
/// single trailing sub-id is the row key directly (the common case: ifIndex, entPhysicalIndex, …).
/// A multi-part tail (a multi-index table such as HUAWEI-MEMORY-MIB `hwMemoryDevTable` or BGP4-MIB
/// peers) folds to a stable synthetic key so the row is still collected (node-level health
/// aggregates over rows, so the key only needs to be distinct, not meaningful). An empty tail (the
/// column base itself, no instance) yields `None`.
///
/// Shared by the v2c (`snmp`) and v3 (`snmp_v3`) walkers so their keying can never diverge — a
/// node is only ever polled over one protocol, but keeping one implementation prevents a future
/// drift that would remap synthetic ifindexes (and break TSDB series continuity).
pub(crate) fn ifindex_from_tail(tail: &[u32]) -> Option<u32> {
    match tail {
        [] => None,
        [ifindex] => Some(*ifindex),
        multi => Some(fold_subids(multi)),
    }
}

/// Fold a multi-part instance index into a stable `u32` row key (FNV-1a over the sub-ids). Used
/// only for multi-index tables, where the key just needs to be deterministic and collision-rare.
pub(crate) fn fold_subids(subids: &[u32]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &n in subids {
        for b in n.to_be_bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[tokio::test]
    async fn fake_reachable_reports_rtt_and_no_loss() {
        let t = FakeTransport::reachable(12.5);
        let p = t
            .probe_icmp(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                3,
                Duration::from_millis(1000),
            )
            .await
            .unwrap();
        assert!(p.reachable);
        assert_eq!(p.rtt_ms, Some(12.5));
        assert_eq!(p.loss_pct, 0.0);
    }

    #[tokio::test]
    async fn fake_unreachable_reports_full_loss() {
        let t = FakeTransport::unreachable();
        let p = t
            .probe_icmp(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                3,
                Duration::from_millis(1000),
            )
            .await
            .unwrap();
        assert!(!p.reachable);
        assert_eq!(p.rtt_ms, None);
        assert_eq!(p.loss_pct, 100.0);
    }

    #[test]
    fn ifindex_from_tail_keys_single_and_folds_multi() {
        // The shared row-keying contract used by both the v2c and v3 table walkers.
        assert_eq!(ifindex_from_tail(&[]), None); // the column base itself: no instance
        assert_eq!(ifindex_from_tail(&[7]), Some(7)); // single trailing sub-id used directly
                                                      // Multi-part tails fold to a stable, distinct, deterministic key.
        let a = ifindex_from_tail(&[1, 0, 0]);
        let b = ifindex_from_tail(&[2, 0, 0]);
        assert!(a.is_some() && b.is_some());
        assert_ne!(a, b);
        assert_eq!(ifindex_from_tail(&[1, 0, 0]), a, "folding is deterministic");
    }

    /// `snmp_v3::raw_value`'s doc says it "mirrors `snmp::raw_value`", and nothing checked that —
    /// so it had silently drifted on two types (`IpAddress` and `Opaque`) that the v2c mapper
    /// handles. Nobody noticed because the only consumer at the time, the neighbour walk, reads
    /// neither. `ipAdEntNetMask` is an ASN.1 `IpAddress`, so ADR-043's IPv4 mask column would have
    /// come back empty on every SNMPv3 node while working perfectly on v2c — a difference no error
    /// would ever surface.
    ///
    /// The two clients have separate value enums, so this feeds each mapper its *own* spelling of
    /// the same ASN.1 type and demands the same [`SnmpValue`] out. That is the only form of this
    /// assertion that can catch a one-sided change.
    #[test]
    fn both_snmp_mappers_agree_on_every_value_type_they_share() {
        use crate::snmp_v2c::{ObjectIdentifier, ObjectValue};
        use snmp2::Value;

        let v2c = |v: &ObjectValue| Some(crate::snmp::raw_value(v));
        let v3 = crate::snmp_v3::raw_value;

        // INTEGER
        assert_eq!(v2c(&ObjectValue::Integer(-5)), v3(&Value::Integer(-5)));
        // Counter32
        assert_eq!(v2c(&ObjectValue::Counter32(7)), v3(&Value::Counter32(7)));
        // Counter64, including the saturating out-of-range case.
        assert_eq!(
            v2c(&ObjectValue::Counter64(u64::MAX)),
            v3(&Value::Counter64(u64::MAX))
        );
        // OCTET STRING — octets verbatim on both.
        let mac = b"\x00\x1bT\xff\x00\x9a";
        assert_eq!(
            v2c(&ObjectValue::String(mac.to_vec())),
            v3(&Value::OctetString(mac))
        );
        // Opaque — the second variant the v3 wildcard used to swallow.
        assert_eq!(
            v2c(&ObjectValue::Opaque(mac.to_vec())),
            v3(&Value::Opaque(mac))
        );
        // IpAddress — the one ADR-043 actually needs. Both must yield the four octets, so the
        // caller reads a netmask the same way on either transport.
        assert_eq!(
            v2c(&ObjectValue::IpAddress(Ipv4Addr::new(255, 255, 255, 0))),
            v3(&Value::IpAddress([255, 255, 255, 0]))
        );
        assert_eq!(
            v3(&Value::IpAddress([255, 255, 255, 0])),
            Some(SnmpValue::Bytes(vec![255, 255, 255, 0])),
            "a netmask must survive the v3 walk as its octets"
        );
        // OBJECT IDENTIFIER — dotted decimal on both. This is what carries `ipAddressPrefix`.
        let dotted = "1.3.6.1.2.1.4.32.1.5.8.1.4.192.168.1.0.24";
        let v2c_oid = {
            let arcs: Vec<u32> = dotted.split('.').map(|p| p.parse().unwrap()).collect();
            ObjectIdentifier::try_from(arcs.as_slice()).unwrap()
        };
        let v3_oid = {
            let parts: Vec<u64> = dotted.split('.').map(|p| p.parse().unwrap()).collect();
            snmp2::Oid::from(parts.as_slice()).unwrap()
        };
        assert_eq!(
            v2c(&ObjectValue::ObjectId(v2c_oid)),
            v3(&Value::ObjectIdentifier(v3_oid))
        );
    }
}
