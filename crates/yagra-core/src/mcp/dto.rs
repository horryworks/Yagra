// SPDX-License-Identifier: AGPL-3.0-only
//! Sanitized output types for the MCP tool surface — the ADR-018 enforcement boundary.
//!
//! **Every MCP tool output type is defined in this file**, built field-by-field from the internal
//! model. No tool serializes a raw `sqlx` row, a `yagra_common`/`yagra_alert` model, or anything via
//! `#[serde(flatten)]` of one — that is how a credential reference would leak. The one
//! credential-bearing field on [`yagra_common::Node`] (`credential`, a `CredentialId` reference) and
//! the internal poller-assignment `pool` are deliberately **excluded** from [`NodeSummaryDto`].
//!
//! The canary in this module's tests enforces that in **two tiers**, because the two bans have
//! different reasons and different reaches:
//!
//! - `SECRET_KEYS` (`credential`, `community`, `password`, `token`, `auth_key`, `priv_key`,
//!   `secret`) — never, in any tool result, at any depth (ADR-018 / security.md).
//! - `INVENTORY_NOISE_KEYS` (`pool`, `profile`) — dropped from DTOs describing monitored
//!   equipment. Not secret: `pool` is the *answer* to "which poller owns this node", which
//!   ADR-042 I3 exposes deliberately.
//!
//! A future field addition that reintroduces one fails the build. Which types the canary covers is
//! itself pinned: `the_canary_covers_every_dto_in_this_module` for the types declared here, and
//! `every_typed_tool_result_is_canaried` for the REST types tools serialize straight through.

use serde::Serialize;
use std::collections::BTreeMap;
use uuid::Uuid;
use yagra_alert::Alert;
use yagra_common::{Node, NodeKind, NodeState};

use crate::alerts::history::AlertHistoryRow;
use crate::analysis::{AnalysisFinding, AnalysisJob};
use crate::events::EventRow;
use yagra_base::repo::InterfaceMeta;

/// Render an optional rolled-up state to its stable lowercase string (unobserved ⇒ `"unknown"`).
fn state_str(state: Option<NodeState>) -> String {
    state.map_or("unknown", |s| s.as_str()).to_owned()
}

/// A monitored node, sanitized for AI consumption: identity + display metadata + rolled-up state.
/// Excludes `credential` (ADR-018) and `pool` (internal poller assignment). The device profile is
/// carried as `profile_id` since ADR-231, because the WebUI's folder list shows it; resolve the
/// name with `get_config(kind=profiles)`.
#[derive(Debug, Clone, Serialize)]
pub struct NodeSummaryDto {
    pub id: Uuid,
    pub name: String,
    /// Management address (IPv4 or IPv6), rendered as text. `null` when the node has none — a
    /// Meraki device the Dashboard reports no LAN IP for, such as a mesh repeater (ADR-175). The
    /// inventory stores that as `0.0.0.0`, which is not an address anything can reach, so it is
    /// never passed on as one.
    pub address: Option<String>,
    /// Rolled-up display state: `ok`/`warning`/`critical`/`unknown`/`unreachable`/`maintenance`.
    pub state: String,
    /// What this node is, and therefore what it can be asked about:
    /// `device` (ICMP, plus SNMP when configured) / `url` (an HTTP endpoint monitor) /
    /// `dns` (a name-resolution monitor) / `meraki` (polled through the Meraki Dashboard API) /
    /// `wireless_ap` (an access point, read through its wireless controller's poll).
    ///
    /// Worth reading before `list_node_metrics`: a URL monitor has `http_*` and no interfaces, a
    /// DNS monitor has `dns_*`, and neither is ever pinged — so an absent `icmp_rtt_ms` on one of
    /// them is the design, not an outage.
    pub kind: String,
    pub group: Option<Uuid>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    /// The device profile that decides what is collected from this node; `null` on a node with
    /// none (ICMP only). A profile whose `fallback` is true in `get_config(kind=profiles)` is the
    /// generic one a device lands on when no classification rule recognised it (ADR-231).
    pub profile_id: Option<Uuid>,
    /// The node's **effective** labels: its own plus everything its inventory folder chain
    /// supplies, minus what it refuses (ADR-135 inc. 2). This is what the WebUI shows on the node,
    /// so MCP read parity means the resolved set rather than the raw column.
    pub tags: Vec<String>,
    /// A Meraki node's product type as the Dashboard names it — `wireless` is an MR access point —
    /// and absent on every other node. The WebUI's list badges an MR "AP" from this (ADR-168), so
    /// the list tool carries it too (read parity).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meraki_product_type: Option<String>,
    /// `true` on a Meraki access point that is a mesh repeater: no wired uplink, reached over
    /// Wi-Fi through another AP, and therefore no address (ADR-175). Absent otherwise — the WebUI
    /// badges it "Repeater", so the tools carry it too (read parity).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub meraki_repeater: bool,
    /// Which cloud service manages the device and what it is there, on a node of kind `cloud`
    /// (ADR-299). Absent on every other node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_device: Option<yagra_cloud::devices::CloudBinding>,
}

impl NodeSummaryDto {
    /// Build from a node, its (optional) rolled-up display state, and its resolved kind.
    ///
    /// The kind is passed in rather than derived here: it comes from `NodeKind::resolve` over the
    /// side-table rows, which is a database read the caller has already batched over the page.
    /// `tags` likewise: the resolver is built once per request, never once per node.
    #[must_use]
    pub fn from_node(
        node: &Node,
        state: Option<NodeState>,
        kind: NodeKind,
        tags: &crate::inventory::tagres::TagResolver,
    ) -> Self {
        Self {
            id: node.id.0,
            name: node.name.clone(),
            address: (!node.address.is_unspecified()).then(|| node.address.to_string()),
            state: state_str(state),
            // The serde token, so this string and the REST field are produced by one mechanism.
            kind: serde_json::to_value(kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "device".to_owned()),
            group: node.group.map(|g| g.0),
            vendor: node.vendor.clone(),
            model: node.model.clone(),
            profile_id: node.profile.map(|p| p.0),
            tags: tags.effective(node),
            meraki_product_type: None,
            meraki_repeater: false,
            cloud_device: None,
        }
    }

    /// The same row, with what the cloud service that manages the device says it is.
    #[must_use]
    pub fn with_cloud_device(mut self, device: Option<yagra_cloud::devices::CloudBinding>) -> Self {
        self.cloud_device = device;
        self
    }

    /// The same row, with the Meraki product type the caller read beside the kind.
    #[must_use]
    pub fn with_meraki_product_type(mut self, product_type: Option<String>) -> Self {
        self.meraki_product_type = product_type;
        self
    }

    /// The same row, marked as a mesh repeater when the caller read that it is one (ADR-175).
    #[must_use]
    pub fn with_meraki_repeater(mut self, repeater: bool) -> Self {
        self.meraki_repeater = repeater;
        self
    }
}

/// The numeric breach detail of a threshold alert (liveness alerts carry none).
#[derive(Debug, Clone, Serialize)]
pub struct BreachDto {
    pub value: f64,
    pub threshold: Option<f64>,
    /// `"above"` / `"below"`.
    pub direction: String,
}

/// An active or historical alert, sanitized. Carries no credential-bearing field.
#[derive(Debug, Clone, Serialize)]
pub struct AlertDto {
    /// The node this alert is about; `null` when it is not about a node — read `subject_kind`
    /// first. A `pool` alert says Yagra itself has stopped polling that pool's nodes.
    pub node_id: Option<Uuid>,
    /// What the alert is about: `node` or `pool`.
    pub subject_kind: String,
    /// The subject's name, for a subject identified by name rather than by id (the poller pool).
    pub subject_name: Option<String>,
    /// The check that fired — the third part of an alert's `(subject, check, severity)` identity.
    pub check_id: Uuid,
    /// Resolved node display name when available (else `None`; the caller keeps the id).
    pub node_name: Option<String>,
    /// The node's site: the name of the nearest folder of type Site above it (ADR-248). `null`
    /// when no folder above the node is a Site, and for an alert that is not about a node.
    pub site_name: Option<String>,
    /// `info` / `warning` / `critical` / `unreachable` (low to high; `unreachable` is a node that
    /// does not answer at all, ADR-277).
    pub severity: String,
    /// The committed state that fired: `warning`/`critical`/`unreachable`/…
    pub state: String,
    /// Metric the check measured (`icmp_rtt_ms`, or the liveness sentinel).
    pub metric: String,
    /// What the alert is called, in plain English — `SNMP not responding` for `snmp_up`, `Node not
    /// responding` for the liveness sentinel (ADR-196). Lead with this when telling a person about
    /// the alert; `metric` is what to pass back to other tools. Falls back to `metric` itself when
    /// Yagra has no name for it.
    pub title: Option<String>,
    /// Fire time as an RFC 3339 UTC timestamp.
    pub fired_at: String,
    /// The node whose outage this alert is rolled up into: the border of the outage it sits behind (ADR-236), or its own node for a down node's other alerts (ADR-087).
    pub root_cause: Option<Uuid>,
    /// The port this is about, as its SNMP ifIndex, for a metric collected once per interface —
    /// interface utilisation, port status, optical level. `null` means the alert is about the node
    /// as a whole, which is the ordinary case and not a missing value.
    ///
    /// This is the index the device files the row under, **not** a position on the front panel and
    /// not a name: pair it with `get_node_status`, whose `interfaces` carry the same `ifindex`
    /// alongside the port's name, alias and speed. Two alerts on one node with different values
    /// here are about different ports and are separate incidents, each with its own `check_id`.
    pub ifindex: Option<u32>,
    /// That port's name (`ifName`, e.g. `GigabitEthernet0/1`) when the interface inventory knows
    /// it; `null` for an alert about no port or a port whose name is not known (ADR-196).
    pub if_name: Option<String>,
    /// The row of a vendor table this is about — a memory pool, a CPU, a sensor — for a metric
    /// collected once per table row, as the row key its samples carry. `null` for an alert about the
    /// node as a whole or about a port. Two alerts on one node with different values here are
    /// separate incidents, each with its own `check_id`.
    pub row: Option<u32>,
    /// That row's name when the alert fired (`I/O`, `MPU Board 0`). `null` when it has none — then
    /// only `row` identifies it.
    pub row_name: Option<String>,
    /// Whether the underlying check is currently flapping.
    pub flapping: bool,
    pub breach: Option<BreachDto>,
    /// For an `snmp_up` alert, the stage the SNMP GET that fired it failed at (ADR-268):
    /// `handshake_timeout` (the SNMPv3 engine-discovery exchange got no answer — on a WAN-attached
    /// device, usually a lost packet rather than a dead agent), `handshake_refused` (that exchange
    /// was answered with an error), `no_answer` (nothing came back; on SNMPv2c a wrong community
    /// looks the same), `refused` (every request was answered with an error, e.g. authentication),
    /// `no_values` (the agent answered and none of the objects asked for exist on it) or
    /// `send_failed`. Absent on every other alert, and on one whose poller or restart left no
    /// reason. It is the reason at the poll that fired the alert, not updated while it stays open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snmp_failure: Option<String>,
}

impl AlertDto {
    /// Build from an active alert and an optional resolved node name.
    ///
    /// A non-node subject reports `node_id: null` rather than an invented UUID: a plausible wrong
    /// id is the worst answer to give a model, which will happily go and look it up.
    #[must_use]
    pub fn from_alert(alert: &Alert, node_name: Option<String>) -> Self {
        Self {
            node_id: alert.node().map(|n| n.0),
            subject_kind: alert.subject.kind().as_str().to_owned(),
            subject_name: alert.subject.name().map(str::to_owned),
            check_id: alert.check.0,
            node_name,
            // Filled by the caller, which can read the folder tree; this builder cannot.
            site_name: None,
            severity: alert.severity.as_str().to_owned(),
            state: alert.state.as_str().to_owned(),
            metric: alert.metric.clone(),
            title: crate::tsdb::metric_meaning::alert_title_of(&alert.metric),
            fired_at: unix_ms_to_rfc3339(alert.at_unix_ms),
            root_cause: alert.root_cause.map(|r| r.0),
            ifindex: alert.ifindex.map(|i| i.0),
            // Filled by the caller, which can read the interface inventory; this builder cannot.
            if_name: None,
            row: alert.row,
            row_name: alert.row_name.clone(),
            flapping: alert.flapping,
            breach: alert.breach.as_ref().map(|b| BreachDto {
                value: b.value,
                threshold: b.threshold,
                direction: b.direction.as_str().to_owned(),
            }),
            snmp_failure: alert.snmp_failure.map(|f| f.as_str().to_owned()),
        }
    }
}

/// One historical alert transition, sanitized (from the alert-history store).
#[derive(Debug, Clone, Serialize)]
pub struct AlertHistoryDto {
    /// The node this transition was about; `null` when it was not about a node — read
    /// `subject_kind` first.
    pub node_id: Option<Uuid>,
    /// What the transition was about: `node` or `pool`.
    pub subject_kind: String,
    /// The subject's name, for a subject identified by name rather than by id (the poller pool).
    pub subject_name: Option<String>,
    pub node_name: Option<String>,
    /// The node's site **now** — the nearest folder of type Site above it (ADR-248) — not where it
    /// was filed when this row was written. `null` when no folder above it is a Site.
    pub site_name: Option<String>,
    pub severity: String,
    pub state: String,
    pub metric: Option<String>,
    /// What the alert is called, in plain English (ADR-196) — see `get_active_alerts`' `title`.
    pub title: Option<String>,
    /// Whether this row is the resolution (clear) of a prior fire.
    pub resolved: bool,
    /// When this transition happened, as an RFC 3339 UTC timestamp: the fire, the clear, or the
    /// moment the alert was grouped into an outage.
    pub at: String,
    pub observed_value: Option<f64>,
    pub threshold_value: Option<f64>,
    /// Breach direction, `above`/`below` (threshold checks only).
    pub direction: Option<String>,
    /// The port this is about, as its SNMP ifIndex, for a metric collected once per interface —
    /// interface utilisation, port status, optical level. `null` means the alert is about the node
    /// as a whole, which is the ordinary case and not a missing value.
    ///
    /// This is the index the device files the row under, **not** a position on the front panel and
    /// not a name: pair it with `get_node_status`, whose `interfaces` carry the same `ifindex`
    /// alongside the port's name, alias and speed. Two alerts on one node with different values
    /// here are about different ports and are separate incidents, each with its own `check_id`.
    ///
    /// Also `null` on every row recorded before Yagra could alert per port, so an old row is not
    /// evidence that the alert was node-wide.
    pub ifindex: Option<u32>,
    /// That port's name as it is called **now** (ADR-196) — read from the interface inventory, so
    /// not necessarily what it was called when this row was written. `null` when unknown.
    pub if_name: Option<String>,
    /// The row of a vendor table this was about — a memory pool, a CPU, a sensor — as its row key.
    /// `null` for an alert about the node as a whole or about a port, and on every row recorded
    /// before a table row could alert on its own.
    pub row: Option<u32>,
    /// That row's name when the alert fired (`I/O`, `MPU Board 0`); `null` when it had none.
    pub row_name: Option<String>,
    /// Keyset cursor for the next page, first half — pass the **oldest** returned row's value as
    /// `before`. This is insertion time, which is **not** `at`: `at` is when it happened, and
    /// paging on it returns the wrong rows.
    pub cursor_at: String,
    /// Keyset cursor, second half — pass the same row's value as `before_id`. Required: a whole
    /// flush of alerts is written in one transaction and shares one `cursor_at`, so a
    /// timestamp-only cursor lands inside that group and skips its remaining rows.
    pub cursor_id: Uuid,
    /// The node whose outage this alert was grouped into when the row was written (ADR-236,
    /// ADR-270): its notification went out as part of that node's. `null` when it was not
    /// grouped, and on rows recorded before this was kept. Equal to `node_id` on a down node's
    /// other alerts, which belong to its own outage.
    pub grouped_under: Option<Uuid>,
    /// That node's name now; `null` when it cannot be named.
    pub grouped_under_name: Option<String>,
    /// `true` on the row written when an open alert was grouped into an outage: one that had
    /// already paged, or a member moving into a wider outage from the one it sat in. It is still
    /// open, so the row is neither a fire nor a resolve.
    pub rolled_up: bool,
}

impl AlertHistoryDto {
    /// Build from a history row and an optional resolved node name.
    #[must_use]
    pub fn from_row(row: &AlertHistoryRow, node_name: Option<String>) -> Self {
        Self {
            node_id: row.node,
            subject_kind: row.subject_kind.as_str().to_owned(),
            subject_name: row.subject_name.clone(),
            node_name,
            // Filled by the caller, which can read the folder tree; this builder cannot.
            site_name: None,
            severity: row.severity.as_str().to_owned(),
            state: row.state.as_str().to_owned(),
            metric: row.metric.clone(),
            title: row
                .metric
                .as_deref()
                .and_then(crate::tsdb::metric_meaning::alert_title_of),
            resolved: row.resolved,
            at: unix_ms_to_rfc3339(row.moment_ms()),
            observed_value: row.observed_value,
            threshold_value: row.threshold_value,
            direction: row.direction.map(|d| d.as_str().to_owned()),
            ifindex: row.ifindex,
            if_name: None,
            row: row.row,
            row_name: row.row_name.clone(),
            // Without these the tool advertised `before` while returning nothing a caller could
            // build it from — and its description pointed at `at`, which is a different clock.
            cursor_at: row.recorded_at.clone(),
            cursor_id: row.id,
            grouped_under: row.root_cause,
            // Filled by the caller, which resolves names.
            grouped_under_name: None,
            rolled_up: row.rolled_up,
        }
    }
}

/// One interface's identity, link metadata and current load (no secrets).
///
/// Mirrors what `GET /api/v1/nodes/{id}/interfaces` gives the WebUI's Interfaces tab. It used to
/// carry identity only, which made the route ledger's claim that `get_node_status` folds that
/// endpoint half true: an MCP client could name a node's ports but could not tell which one was
/// **down** or which one was **busy** — the two questions the tab exists to answer (ADR-042 I4).
#[derive(Debug, Clone, Serialize)]
pub struct InterfaceDto {
    pub ifindex: i32,
    pub name: Option<String>,
    pub alias: Option<String>,
    /// Nominal speed in bits/sec, if known.
    pub speed: Option<i64>,
    /// Negotiated duplex — `half` or `full` — or `None` when it is not known (ADR-063 Inc.1).
    ///
    /// `None` covers three cases that are indistinguishable here: the device implements none of
    /// the three columns Yagra reads (EtherLike-MIB's `dot3StatsDuplexStatus`, Huawei's
    /// `hwEthernetDuplex`, MAU-MIB's `ifMauType`), the port is down and has negotiated nothing,
    /// and the device answered "unknown".
    ///
    /// ⚠️ **`None` on an optical port is normal, not a fault** — IEEE 802.3 defines no
    /// half duplex above 1 Gbit/s, so there is nothing to negotiate. The field is diagnostic on
    /// copper, where one end forced to full against an auto-negotiating peer is a real and common
    /// cause of a link that works but is slow.
    pub duplex: Option<String>,
    /// IANAifType as the raw integer (6 = ethernetCsmacd), if the device reported one.
    ///
    /// Use it to tell **"duplex does not apply to this interface"** — a loopback (24), a virtual
    /// interface (53), a dialer (23), a tunnel (131) — from "we could not read it". Reporting a
    /// missing duplex as a problem on a loopback would be a false finding.
    pub if_type: Option<i32>,
    /// Canonical IEEE media designation — `1000BASE-T`, `1000BASE-SX`, `10GBASE-SR` — or `None`
    /// when it is not known (ADR-063 Inc.2).
    ///
    /// ⚠️ `None` is the common case, and does **not** mean the port has no medium — it means no
    /// source Yagra reads named one. In precedence order: MAU-MIB's `ifMauType` (canonical, and
    /// rarely implemented); CISCO-STACK-MIB's `portType`, which names medium and reach together;
    /// Huawei's `hwEthernetPortType`, from which a **copper** port's designation follows from its
    /// speed (802.3 registers one twisted-pair standard per rate); an ENTITY-MIB pluggable string
    /// that contains a designation, or a Huawei optic description (`1300Mb/sec-1310nm-…(SMF)`)
    /// read as rate, wavelength and fibre (ADR-063 Inc.8); and last a Cisco port whose ENTITY
    /// vendor type says "BaseT", named from its speed. Cisco ISR routers and ASAv state no medium
    /// anywhere, so theirs stay empty.
    ///
    /// On a port whose link is down (`oper_status` not 1) a designation derived from speed is
    /// withheld — the port is running as nothing — unless a transceiver was found, in which case
    /// the module's designation is still reported.
    pub media: Option<String>,
    /// The pluggable transceiver's vendor part string, verbatim — `SFP-1000BaseLX`.
    ///
    /// ⚠️ **A part number, not a media type.** It is reported separately from `media` precisely so
    /// nothing has to pretend one is the other; `media` is filled from it only when it demonstrably
    /// contains a canonical designation. `None` for a fixed copper port, which has no pluggable.
    pub transceiver_model: Option<String>,
    /// Last time this interface was seen, as an RFC 3339 UTC timestamp (if ever).
    pub last_seen: Option<String>,
    /// Latest `ifOperStatus` (1 = up), or `None` when the node has never reported one.
    pub oper_status: Option<f64>,
    /// Current inbound rate in **bits**/sec over the standard lookback.
    pub in_bps: Option<f64>,
    /// Current outbound rate in **bits**/sec.
    pub out_bps: Option<f64>,
    /// Inbound rate as a percentage of `speed`; `None` when the speed is unknown or zero.
    pub in_util_pct: Option<f64>,
    /// Outbound rate as a percentage of `speed`.
    pub out_util_pct: Option<f64>,
    /// The transceiver's own acceptable receive-power window, dBm — the module's published floor.
    ///
    /// `None` for any interface that is not optical, and for optical ones whose vendor MIB
    /// publishes no thresholds. Present so a reader can judge `rx_power_dbm` at all: −7 dBm is
    /// comfortable on one module and failing on another, and without the window a light level is a
    /// number with no scale. **Nothing alerts on these** — they are the module's figures, not a
    /// threshold configured in Yagra (ADR-062 Inc.4).
    pub rx_power_low_dbm: Option<f64>,
    /// Ceiling of the receive window. See [`InterfaceDto::rx_power_low_dbm`].
    pub rx_power_high_dbm: Option<f64>,
    /// Floor of the transmit window. See [`InterfaceDto::rx_power_low_dbm`].
    pub tx_power_low_dbm: Option<f64>,
    /// Ceiling of the transmit window. See [`InterfaceDto::rx_power_low_dbm`].
    pub tx_power_high_dbm: Option<f64>,
    /// The node has not reported this interface recently — treat its numbers as history.
    pub stale: bool,
    /// Every IP address configured on this interface, secondaries included, as the device lists
    /// them in its IP address tables (ADR-157): `ip` plus `prefix_len` in bits, `prefix_len`
    /// `null` when the device's mask could not be decoded. Ordered IPv4 first, then IPv6, numeric
    /// within each; SNMP does not say which address is primary. Read from the hourly address
    /// walk, so empty until it has run and for a port that carries no address. The same list the
    /// WebUI's Interfaces tab shows.
    pub addresses: Vec<crate::api::collection::InterfaceAddress>,
    /// The port's mode and VLANs, as configured on the device (ADR-201) — the same value the
    /// WebUI's Interfaces tab shows. `null` when the node's VLANs are not reported: the walk has not
    /// run yet, the device answers none of the VLAN tables, or it is not a make whose tables Yagra reads (today Cisco Catalyst,
    /// Huawei and Meraki MS). `mode` is `access`, `trunk`, `hybrid`, `member` (bundled into the
    /// aggregate named by `lag`, whose VLANs it carries), `not_l2` or `unknown`.
    pub vlan: Option<crate::api::collection::InterfaceVlan>,
}

impl InterfaceDto {
    /// Build from an interface-metadata row plus its query-time rates and its stored addresses.
    ///
    /// ⚠️ **`InterfaceLive`'s octet rates are BYTES per second** — the name says `bps` and the
    /// contents do not, which is why the ×8 lives at every call site rather than in the store. Drop
    /// it and every interface reads one eighth of its real load, with nothing to show it is wrong.
    #[must_use]
    pub fn from_meta_and_live(
        meta: &InterfaceMeta,
        live: crate::tsdb::store::InterfaceLive,
        now_s: i64,
        stale_after_s: i64,
        addresses: Vec<crate::api::collection::InterfaceAddress>,
        vlan: Option<crate::api::collection::InterfaceVlan>,
    ) -> Self {
        let in_bps = live.in_bps.map(|r| r * 8.0);
        let out_bps = live.out_bps.map(|r| r * 8.0);
        // A zero or absent speed means "unknown", not "0 bps": dividing by it would report an
        // infinite utilization for an interface that never advertised its rate.
        let speed = meta.if_speed.filter(|s| *s > 0);
        let util = |bps: Option<f64>| match (bps, speed) {
            (Some(b), Some(s)) => Some(b / s as f64 * 100.0),
            _ => None,
        };
        // The same display rule as the Interfaces list (ADR-063 Inc.8 decision 1).
        let (duplex, media) = crate::api::collection::shown_link_mode(meta, live.oper_status);
        Self {
            ifindex: meta.ifindex,
            name: meta.if_name.clone(),
            alias: meta.if_alias.clone(),
            speed: meta.if_speed,
            duplex,
            if_type: meta.if_type,
            media,
            transceiver_model: meta.transceiver_model.clone(),
            last_seen: meta.last_seen_s.map(unix_s_to_rfc3339),
            oper_status: live.oper_status,
            in_bps,
            out_bps,
            in_util_pct: util(in_bps),
            out_util_pct: util(out_bps),
            rx_power_low_dbm: meta.rx_power_low_dbm,
            rx_power_high_dbm: meta.rx_power_high_dbm,
            tx_power_low_dbm: meta.tx_power_low_dbm,
            tx_power_high_dbm: meta.tx_power_high_dbm,
            stale: meta.last_seen_s.is_none_or(|s| now_s - s > stale_after_s),
            addresses,
            vlan,
        }
    }
}

/// A node's full status: its summary, active alerts, and interfaces.
#[derive(Debug, Clone, Serialize)]
pub struct NodeStatusDto {
    pub node: NodeSummaryDto,
    pub alerts: Vec<AlertDto>,
    /// Set when `node.state` is **not a current reading** — what feeds this node has stopped
    /// answering. Two cases, by `cause`. `meraki_api`: the Cisco Meraki Dashboard API is not
    /// answering the node's organization, and the state is the last one collected (ADR-164
    /// decision 18). `wireless_controller`: the node is a wireless access point no controller has
    /// reported lately, so an `ok` it last had reads `unknown`, while any other state is kept —
    /// `unreachable` if it was down when last reported, `maintenance`, or the colour of an alert
    /// still open on it (ADR-064 Inc.G); `since_unix_ms` is the last report. `null` otherwise.
    ///
    /// Mirrors `NodeStatus.collection_fault` on `GET /api/v1/nodes/{node_id}/status`, from the same
    /// function. ⚠️ Read it before concluding such a node is healthy or broken: neither kind raises
    /// an alert of its own for this — the alert is about the organization, or the controller.
    pub collection_fault: Option<crate::api::nodes::CollectionFault>,
    pub interfaces: Vec<InterfaceDto>,
    /// The node's VLANs by name (ADR-257) — the rows `GET /api/v1/nodes/{node_id}/vlans` serves,
    /// from the same `api::vlans::node_vlans`. Empty until the VLAN walk has run.
    pub vlans: Vec<crate::api::vlans::NodeVlan>,
    /// Whether SNMP polling is **configured** for this node — not whether it is answering.
    ///
    /// Mirrors `NodeDetail.snmp_configured` on `GET /api/v1/nodes/{node_id}`, which is the question
    /// the WebUI asks to decide whether the Interfaces and Neighbors tabs can ever hold anything
    /// (ADR-119). Without it here, the tool the ledger says folds that route could not answer a
    /// question the UI can — and "no metrics have arrived" is a different fact, which is what
    /// `list_node_metrics` reports.
    ///
    /// 🚨 **Do not re-derive it from anything in `node`.** The scheduler falls back to the
    /// deployment-wide `YAGRA_SNMP_COMMUNITY` for nodes with no bound credential, and this DTO
    /// carries no credential field at all. `PollDispatcher::snmp_configured_for` is the one place
    /// the rule lives; it over-reports rather than under-reports.
    pub snmp_configured: bool,
    /// What kind of device this is — switch, router, wireless_ap, firewall, server and so on
    /// (ADR-284); `null` ⇒ no signal says. Not `node.kind`, which is how the node is monitored.
    /// Mirrors `NodeDetail.device_class`, from the same function.
    pub device_class: Option<yagra_common::DeviceClass>,
    /// Which signal decided `device_class`: `wireless_controller`, `meraki`, `profile`, or
    /// `neighbor` (what the device advertised over LLDP/CDP — the weakest). Mirrors
    /// `NodeDetail.device_class_source`.
    pub device_class_source: Option<yagra_common::DeviceClassSource>,
    /// The IANA zone this node's site keeps time in, after inheritance; `null` ⇒ no folder above
    /// it names one (ADR-252). Mirrors `NodeDetail.time_zone`, from the same function.
    pub time_zone: Option<String>,
    /// Whether an alert about this node goes out right now, and until when; `null` ⇒ to no
    /// channel (ADR-252, ADR-262). Mirrors `NodeDetail.delivery`, from the same function: the
    /// channel names are filled in only for a token holding `ManageSystem`, the permission that
    /// reads the routing rules, and are empty for any other. A held notification is not lost: it
    /// goes out when a rule opens if its alert is still open.
    pub delivery: Option<yagra_base::groups::DeliveryNow>,
    /// The operator's free-text note about this node; `null` ⇒ none (ADR-135).
    ///
    /// Mirrors `NodeDetail.notes` on `GET /api/v1/nodes/{node_id}`, the route this tool folds —
    /// read parity is the rule (`api-conventions.md`), and a note is exactly the standing context
    /// a diagnosis should have ("this link flaps on purpose", "replacement scheduled").
    ///
    /// ⚠️ A **sibling of `node`, not a field on it**, for the same reason `snmp_configured` is:
    /// `NodeSummaryDto` is also what `list_nodes` returns one of per fleet row, and the note is
    /// detail-only. Same split the REST side makes between `NodeDetail` and `NodeSummary`.
    pub notes: Option<String>,
    /// The OS / software version the device last reported over SNMP (ADR-138); `null` ⇒ never read.
    ///
    /// Mirrors `NodeDetail.os_version` on `GET /api/v1/nodes/{node_id}`, and is a sibling of `node`
    /// for the reason `notes` is. ⚠️ Observed state: up to an hour behind an upgrade, and left in
    /// place when a later poll cannot read it — so treat it as "last known", not "confirmed now".
    pub os_version: Option<String>,
    /// The device's serial number (ADR-147); a stack lists every member, joined with `, `. `null`
    /// ⇒ not known.
    ///
    /// Mirrors `NodeDetail.serial_number` on `GET /api/v1/nodes/{node_id}` — the same fallback to a
    /// Meraki binding's serial, from the same function — and is a sibling of `node` for the reason
    /// `notes` is. ⚠️ Observed state, up to an hour behind a chassis swap: "last known".
    pub serial_number: Option<String>,
    /// Whether a person fixed this node's profile, so reclassification never offers to change it
    /// (ADR-140). Mirrors `NodeDetail.profile_locked`, a sibling of `node` for the reason `notes` is.
    pub profile_locked: bool,
    /// The name the device gives itself (`sysName`), accepted after two reads in a row (ADR-208);
    /// `null` ⇒ not read yet. While the node's name equals it, the name follows the device.
    /// Mirrors `NodeDetail.sys_name`, a sibling of `node` for the reason `notes` is.
    pub sys_name: Option<String>,
    /// What this node is to the wireless inventory (ADR-064): a controller's AP inventory and
    /// import settings, or an imported AP's entry in the AP list. Mirrors `NodeDetail.wireless`,
    /// from the same function, so a scoped caller's controllers are narrowed the same way.
    pub wireless: Option<crate::api::wireless::NodeWireless>,
    /// A Meraki MX's warm-spare pair (ADR-164 decision 26). Mirrors `NodeDetail.meraki_pair`, from the
    /// same function and narrowed to the same scope.
    pub meraki_pair: Option<crate::api::meraki::MerakiPairView>,
    /// The Meraki organization and network this node sits in, by name (ADR-185). Mirrors
    /// `NodeDetail.meraki_site`, from the same function.
    pub meraki_site: Option<yagra_meraki::MerakiSite>,
    /// The cloud service's organization and site this node sits in, by name (ADR-299). Mirrors
    /// `NodeDetail.cloud_site`, from the same function.
    pub cloud_site: Option<yagra_cloud::devices::CloudSite>,
    /// Config backup through the bundled oxidized (ADR-210 stage 2): whether the node is fetched,
    /// or the one thing to fix, and the last result. Mirrors `GET
    /// /api/v1/nodes/{node_id}/config-backup`, from the same function. The configuration text is
    /// `get_node_config`'s (ADR-210 stage 10), not this tool's. `null` ⇒ the read failed.
    pub config_backup: Option<crate::api::config_backup::ConfigBackupSummary>,
}

// The dependency-graph DTO is not here: `get_topology` serves `api::topology::TopologyPage`, the
// same type `GET /api/v1/topology` returns. A second, thinner `TopologyEdgeDto` lived here and
// carried only (id, name, parent) — so the AI surface, the one surface whose whole job is
// diagnosis, was the one that could not see node state or root-cause attribution. The canary in
// this module's tests covers the shared type; do not re-add a parallel one.

/// One metric sample.
#[derive(Debug, Clone, Serialize)]
pub struct MetricPointDto {
    /// Unix timestamp (seconds).
    pub t: i64,
    pub v: f64,
}

/// A metric query answer: the series (range/rate) or a single latest value.
#[derive(Debug, Clone, Serialize)]
pub struct MetricSeriesDto {
    pub node_id: Uuid,
    pub metric: String,
    /// `latest` / `range` / `rate`.
    pub mode: String,
    /// The single latest value (mode `latest`); `None` if the series has no data.
    pub latest: Option<f64>,
    /// The sampled points (modes `range`/`rate`), oldest first.
    pub points: Vec<MetricPointDto>,
    /// How the answer was reached, when that is not simply "the series". Present when the node
    /// carries several series under this name and they were collapsed to their maximum — a
    /// collapsed number that reads like a plain one is a wrong answer wearing the right shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// For a metric collected once per table row, read in `latest` mode: every row's latest value
    /// and name. Omitted otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<MetricRowDto>,
}

/// One row of a vendor table — a memory pool, a CPU, a sensor — and its latest value (ADR-143).
#[derive(Debug, Clone, Serialize)]
pub struct MetricRowDto {
    /// The row key. Pass it as `row` to read this row's own series; an alert about the row carries
    /// the same number.
    pub row: u32,
    /// The row's name as the device reports it (`I/O`, `MPU Board 0`); `null` when none was read.
    pub name: Option<String>,
    pub value: f64,
}

/// Fleet health summary: inventory size and rolled-up state counts + which optional stores are on.
#[derive(Debug, Clone, Serialize)]
pub struct FleetSummaryDto {
    /// Total nodes in the inventory.
    pub total_nodes: i64,
    /// Count per rolled-up state (`ok`/`warning`/`critical`/`unreachable`/`maintenance`), plus a
    /// derived `unknown` for never-observed nodes (`total_nodes − observed`).
    pub states: BTreeMap<String, i64>,
    /// Number of currently active alerts.
    pub active_alerts: usize,
    /// Whether the TSDB (metrics) backend answered its health probe.
    pub metrics_healthy: bool,
    /// Whether the flow tier (ClickHouse) is enabled on this core.
    pub flow_tier_enabled: bool,
    /// Whether the event-log tier (VictoriaLogs) is enabled on this core.
    pub log_tier_enabled: bool,
}

/// One folder group in the inventory tree, sanitized for AI consumption.
///
/// **Not `yagra_base::groups::GroupSummary` served directly**, unlike the `get_topology` move above: that
/// type carries `pool`, the poll-pool assignment, which is a forbidden key here — see this module's
/// canary. The precedent for reusing a REST type applies only when the REST type is already clean.
///
/// Everything else is kept, geo included: "which site is this, and where" is a question an operator
/// asks during an incident, and parity is about which questions can be answered.
#[derive(Debug, Clone, Serialize)]
pub struct NodeGroupDto {
    pub id: Uuid,
    pub name: String,
    /// The folder's kind (`site`, `rack`, …) as a stable key.
    pub group_type: String,
    /// Parent folder; `None` for a root. The tree is rebuilt from this.
    pub parent_id: Option<Uuid>,
    /// Manual order within the parent (siblings sort by this, then by name).
    pub sort_order: f64,
    /// The folder's own coordinates, as stored; `None` when it inherits.
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// Where it sits on the map after inheritance: its own, else the nearest placed ancestor's.
    pub effective_latitude: Option<f64>,
    pub effective_longitude: Option<f64>,
    /// `own` | `inherited` | `unset` — whether the effective position is this folder's own.
    ///
    /// The enum itself rather than a string: it has no `as_str()`, only `#[serde(rename_all)]`, so
    /// spelling the tokens out here would create a second spelling with nothing making the two
    /// agree (`testing.md`, "an enum's token and its serde tag").
    pub geo_source: yagra_base::groups::GeoSource,
    /// The folder that supplied the effective position: the map pin this folder's nodes count at.
    pub geo_group: Option<Uuid>,
    /// Direct-member state tallies, when the caller asked for them (ADR-042 I2, the
    /// `/fleet/group-summary` rollup). `None` means "not requested", never "no members" — the
    /// counts cost a second query, so they are opt-in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_counts: Option<crate::api::fleet::GroupStateCounts>,
    /// The IP prefixes in use at this site (ADR-100 decision 10). Kept, for the reason geo is
    /// kept: "which subnets are at this site" is a question asked during an incident, and read
    /// parity (ADR-042) is about which questions can be answered.
    ///
    /// Not a new exposure — the addresses of the nodes in those ranges are already returned by
    /// `list_nodes`. And the scope filter that clears this for a breadcrumb ancestor runs before
    /// the projection, so a scoped caller sees here exactly what the WebUI shows them.
    pub prefixes: Vec<yagra_base::groups::GroupPrefix>,
    /// Labels stored on this folder (ADR-135 inc. 2).
    pub tags: Vec<String>,
    /// This folder's labels plus every ancestor's, minus its refusals — what everything beneath it
    /// inherits, and therefore what a threshold rule or a maintenance window scoped to a label
    /// will match down here.
    ///
    /// Kept for the reason geo and the prefixes are kept: "which labels route this site's alerts"
    /// is an incident question, and read parity (ADR-042) is about which questions can be
    /// answered. Not a new exposure either — the same labels already arrive on every `list_nodes`
    /// row once inheritance resolves.
    pub effective_tags: Vec<String>,
    /// The operator's free-text note about this folder (ADR-239) — how to get in, who holds the
    /// key. Kept for read parity (ADR-042): the WebUI shows it on the folder. Cleared before the
    /// projection for a breadcrumb ancestor, as `prefixes` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// `meraki` | `netbox` | `census` when an integration made this folder and still keeps it, else absent
    /// (ADR-164 Inc.7). Worth knowing before advising anyone to tidy the tree: a Meraki
    /// organization's folders are deleted with the organization, and a NetBox or Yagra Census
    /// folder is renamed back by the next sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<yagra_base::groups::GroupOrigin>,
    /// Present and true when NetBox or Yagra Census made this folder and its last successful sync
    /// no longer saw it - deleted there, or no longer active. The folder and its nodes stay until a
    /// person removes them (ADR-100 decision 12).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub netbox_missing: bool,
    /// The IANA zone a person set on this folder, or null (ADR-226 decision 5).
    pub time_zone: Option<String>,
    /// The zone the NetBox Site this folder mirrors names, or null. It wins over `time_zone`
    /// whenever it is set (ADR-226 decision 6).
    pub netbox_time_zone: Option<String>,
    /// The zone this folder's nodes keep time in after inheritance: its own (NetBox's first), else
    /// the nearest ancestor's; null when no folder above names one. The WebUI shows the site's
    /// local clock from it (ADR-252).
    pub effective_time_zone: Option<String>,
    /// Whether notifications about this folder's nodes are delivered right now, and until when;
    /// null when no delivery-hours schedule reaches it, which means always (ADR-252). Mirrors the
    /// same field on `GET /api/v1/node-groups`, cleared for a breadcrumb ancestor as `prefixes` is.
    pub delivery: Option<yagra_base::groups::DeliveryNow>,
}

impl NodeGroupDto {
    /// Project a repo row, dropping the poll-pool assignment.
    #[must_use]
    pub fn from_summary(g: &yagra_base::groups::GroupSummary) -> Self {
        Self {
            id: g.id,
            name: g.name.clone(),
            group_type: g.group_type.clone(),
            parent_id: g.parent_id,
            sort_order: g.sort_order,
            latitude: g.latitude,
            longitude: g.longitude,
            effective_latitude: g.effective_latitude,
            effective_longitude: g.effective_longitude,
            geo_source: g.geo_source,
            geo_group: g.geo_group,
            prefixes: g.prefixes.clone(),
            tags: g.tags.clone(),
            effective_tags: g.effective_tags.clone(),
            notes: g.notes.clone(),
            origin: g.origin,
            netbox_missing: g.netbox_missing,
            time_zone: g.time_zone.clone(),
            netbox_time_zone: g.netbox_time_zone.clone(),
            effective_time_zone: g.effective_time_zone.clone(),
            delivery: g.delivery.clone(),
            state_counts: None,
        }
    }

    /// The same projection, carrying this folder's direct-member state tally.
    #[must_use]
    pub fn with_state(mut self, counts: Option<&crate::api::fleet::GroupStateCounts>) -> Self {
        // A folder with no direct members has no row in the rollup; a zeroed tally is the truthful
        // answer there, and is what the site-matrix widget renders too.
        self.state_counts = Some(counts.cloned().unwrap_or_default());
        self
    }
}

/// What is currently suppressing alerts: planned maintenance windows.
///
/// Every array in one result rather than a `kind` parameter, because "is the fleet quiet or is it
/// silenced" is one question — the same reasoning `get_neighbors` uses for current + history. The
/// rows are the REST types; none carries a secret, and the canary checks that by type.
///
/// `exemptions` is the negative half and belongs here for the same reason: a node released from
/// its group's window is *not* silenced, and a reader that saw only the window would conclude the
/// opposite.
#[derive(Debug, Clone, Serialize)]
pub struct SuppressionsDto {
    pub maintenance_windows: Vec<crate::alerts::maintenance::StoredWindow>,
    pub exemptions: Vec<crate::alerts::maintenance::StoredExemption>,
    /// Notifications kept back because their node is outside its delivery hours (ADR-226). The
    /// alerts themselves are open and visible; only the page is waiting.
    pub held_notifications: Vec<crate::api::delivery_hours::HeldNotification>,
}

/// A Troubleshoot analysis job (ADR-022), sanitized for AI consumption — identity, tool, scope, and
/// lifecycle state. Timestamps are RFC 3339 UTC. Carries no credential-bearing field (a job is a
/// record of a **read** over the TSDB; ADR-028 Increment 2 treats analyses as read-only).
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisJobDto {
    pub id: Uuid,
    /// `anomaly` / `correlation` / `capacity` / `flap`.
    pub tool: String,
    /// `all` / `group` / `node`.
    pub scope_kind: String,
    /// Group/node id the analysis ran over (`None` for fleet-wide `all` scope).
    pub scope_id: Option<Uuid>,
    /// Human label for the scope (e.g. a group or node name).
    pub scope_label: String,
    /// Lifecycle state: `queued` / `running` / `done` / `failed` / `cancelled`. Typed rather than
    /// copied as text, so this tool's vocabulary is the one the writers produce.
    pub state: crate::analysis::AnalysisJobState,
    /// Progress percent (0–100).
    pub pct: i32,
    /// Current progress caption while running (`None` once terminal).
    pub phase: Option<String>,
    /// Number of findings produced (valid once `done`).
    pub finding_count: i32,
    /// One-line result summary (once `done`).
    pub summary: Option<String>,
    /// Failure reason (once `failed`).
    pub error: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl AnalysisJobDto {
    /// Build from an analysis-job row.
    #[must_use]
    pub fn from_job(job: &AnalysisJob) -> Self {
        Self {
            id: job.id,
            tool: job.tool.clone(),
            scope_kind: job.scope_kind.clone(),
            scope_id: job.scope_id,
            scope_label: job.scope_label.clone(),
            state: job.state,
            pct: job.pct,
            phase: job.phase.clone(),
            finding_count: job.finding_count,
            summary: job.summary.clone(),
            error: job.error.clone(),
            created_at: unix_ms_to_rfc3339(job.created_ms),
            started_at: job.started_ms.map(unix_ms_to_rfc3339),
            finished_at: job.finished_ms.map(unix_ms_to_rfc3339),
        }
    }
}

/// One analysis finding (anomaly card / correlation pair / capacity projection / flap row), sanitized.
/// The bulky chart `points` array is stripped from `detail` (see [`compact_detail`]) — the LLM needs
/// the scalar characterization, not per-sample data. No secret can appear: findings are derived from
/// metric values keyed by node id, never from device credentials.
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisFindingDto {
    /// 0–100 significance score (higher = more urgent).
    pub score: f64,
    /// `info` / `warn` / `crit`.
    pub severity: String,
    /// The node this finding is about (`None` for cross-node correlations).
    pub node_id: Option<Uuid>,
    pub node_name: String,
    /// The metric involved (or, for correlation, the two series being related).
    pub metric: String,
    /// Finding kind/shape: `spike`/`level`/`drift`/`flat`/`season` (anomaly), `capacity`, `flap`,
    /// `correlation`, or one of the event/flow kinds (`event_storm`, `event_flap`, `severity_shift`,
    /// `rule_gap`, `auth_probe`, `traffic_anomaly`, `talker_shift`, `new_destination`, `flow_scan`,
    /// `saturation`, `incident_correlate`).
    pub kind: String,
    /// Relative "when" label (e.g. `2h ago`, `co-rising`, `N flaps`).
    pub when_label: String,
    /// Duration/magnitude label (e.g. `ongoing`, `~30d to 100%`, `r=0.93`).
    pub duration: String,
    /// Scalar detail for the finding kind (chart `points` removed). Shapes: capacity →
    /// `{current, slope_per_day, tte_days}`; correlation → `{r, samples}`; flap → `{flaps, per_hour}`;
    /// anomaly → `{mean, sigma, recent_from}`.
    pub detail: serde_json::Value,
}

impl AnalysisFindingDto {
    /// Build from a finding row, compacting its `detail`.
    #[must_use]
    pub fn from_finding(f: &AnalysisFinding) -> Self {
        Self {
            score: f.score,
            severity: f.severity.clone(),
            node_id: f.node_id,
            node_name: f.node_name.clone(),
            metric: f.metric.clone(),
            kind: f.kind.clone(),
            when_label: f.when_label.clone(),
            duration: f.duration.clone(),
            detail: compact_detail(f.detail.clone()),
        }
    }
}

/// Strip the bulky per-sample `points` array from a finding's `detail` (kept for the WebUI chart, of
/// no use to an LLM), leaving the scalar characterization. A non-object detail passes through.
fn compact_detail(mut detail: serde_json::Value) -> serde_json::Value {
    if let Some(obj) = detail.as_object_mut() {
        obj.remove("points");
    }
    detail
}

/// A node's URL check as this surface serves it: the probe definition, with the bound credential
/// lowered to a yes/no (ADR-042 I3b).
///
/// The field it drops is a [`yagra_common::CredentialId`] *reference*, not a secret value. It is
/// dropped anyway, for the reason [`NodeSummaryDto`] drops `Node.credential`: ADR-018's guard is a
/// rule about key names, and an id a model cannot resolve, cannot use, and can only repeat into its
/// own output is not worth the exception. `has_credential` answers the question a model actually
/// has — is this probe authenticated — which the id does not. Same shape as `has_secret` /
/// `has_bind_password` / `has_api_key` elsewhere on this surface.
///
/// The REST body keeps `credential`, and must: the WebUI's edit form prefills the credential
/// selector from it and PUTs the whole config back, and that PUT is a replace, so a form that could
/// not prefill the binding would clear it every time an operator changed a timeout. `mcp/folded.rs`
/// records the divergence in `lowered_to`.
#[derive(Debug, Clone, Serialize)]
pub struct UrlCheckDto {
    /// The URL probed.
    pub url: String,
    /// Request method.
    pub method: yagra_common::HttpMethod,
    /// Which status codes count as healthy.
    pub expected_status: yagra_common::ExpectedStatus,
    /// Whether the TLS certificate chain is verified.
    pub verify_tls: bool,
    /// Whether 3xx redirects are followed.
    pub follow_redirects: bool,
    /// Per-request timeout, in milliseconds.
    pub timeout_ms: u32,
    /// Whether an auth credential is bound. Which one is not served (ADR-018).
    pub has_credential: bool,
    /// The response-body keyword rule, if the monitor has one (ADR-047 Inc.2).
    ///
    /// Served in full, unlike the credential: the keyword and the mode are what an AI client needs
    /// to explain why `http_body_match` is 0, and neither is secret material.
    pub body_match: Option<yagra_common::BodyMatch>,
    /// The JSON extraction rules, if any (ADR-047 Inc.3). These name metrics the monitor reports,
    /// so without them a client sees a series it has no way to explain.
    pub json_extract: Vec<yagra_common::JsonExtract>,
    /// How many bytes of the response body the monitor reads.
    pub body_max_bytes: u32,
}

impl UrlCheckDto {
    /// Project a stored URL check onto the sanitized shape.
    ///
    /// Field by field rather than `#[serde(flatten)]` on purpose: flatten would carry `credential`
    /// straight through, and a field added to [`yagra_common::UrlCheckConfig`] later should have to
    /// be looked at rather than inherited.
    #[must_use]
    pub fn from_config(cfg: &yagra_common::UrlCheckConfig) -> Self {
        Self {
            url: cfg.url.clone(),
            method: cfg.method,
            expected_status: cfg.expected_status.clone(),
            verify_tls: cfg.verify_tls,
            follow_redirects: cfg.follow_redirects,
            timeout_ms: cfg.timeout_ms,
            has_credential: cfg.credential.is_some(),
            body_match: cfg.body_match.clone(),
            json_extract: cfg.json_extract.clone(),
            body_max_bytes: cfg.body_max_bytes,
        }
    }
}

/// One received passive event (syslog / SNMP trap / webhook), sanitized for AI consumption. Excludes
/// the internal `pool` (poller-assignment) and `source_id` (event-source id) — the LLM sees the
/// human-facing shape (source IP, hostname, trap name, message), never internal routing ids.
#[derive(Debug, Clone, Serialize)]
pub struct EventDto {
    pub id: Uuid,
    /// `syslog` / `trap` / `webhook`.
    pub kind: String,
    /// Event time as an RFC 3339 UTC timestamp.
    pub at: String,
    pub node_id: Option<Uuid>,
    /// Resolved node display name when available.
    pub node_name: Option<String>,
    /// The datagram source address (device that emitted the event), if known.
    pub source_ip: Option<String>,
    /// Syslog hostname field, if present.
    pub hostname: Option<String>,
    /// Syslog app-name field, if present.
    pub app_name: Option<String>,
    /// SNMP trap OID (trap events only).
    pub trap_oid: Option<String>,
    /// Well-known MIB name for `trap_oid` (e.g. `linkDown`), if in the curated set.
    pub trap_name: Option<String>,
    pub message: String,
    /// The event rule that matched (raised/cleared an alert), if any.
    pub matched_rule_id: Option<Uuid>,
    /// What the pipeline did with the event: `raised` / `cleared` / `logged` / …
    pub action: String,
}

impl EventDto {
    /// Build from an event row and an optional resolved node name.
    #[must_use]
    pub fn from_row(row: &EventRow, node_name: Option<String>) -> Self {
        Self {
            id: row.id,
            kind: row.kind.as_str().to_owned(),
            at: unix_ms_to_rfc3339(row.at_unix_ms),
            node_id: row.node_id,
            node_name,
            source_ip: row.source_ip.clone(),
            hostname: row.hostname.clone(),
            app_name: row.app_name.clone(),
            trap_oid: row.trap_oid.clone(),
            trap_name: row.trap_name.clone(),
            message: row.message.clone(),
            matched_rule_id: row.matched_rule_id,
            action: row.action.as_str().to_owned(),
        }
    }
}

/// Convert Unix milliseconds to an RFC 3339 UTC string (falls back to the epoch on an out-of-range
/// value rather than panicking — a malformed timestamp must never take down a tool call).
fn unix_ms_to_rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).expect("epoch is valid"))
        .to_rfc3339()
}

/// Convert Unix seconds to an RFC 3339 UTC string (same fallback discipline).
fn unix_s_to_rfc3339(s: i64) -> String {
    chrono::DateTime::from_timestamp(s, 0)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).expect("epoch is valid"))
        .to_rfc3339()
}

/// One stored version of a node's configuration, as `get_node_config(view=versions)` lists it
/// (ADR-210 stage 10). No text: a version id is what `view=text` and `view=diff` take.
#[derive(Debug, Clone, Serialize)]
pub struct ConfigVersionDto {
    /// The version id (a Git object id) to pass as `version`, `from` or `to`.
    pub version: String,
    /// When it was stored; `null` when the time could not be read.
    pub stored_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// `get_node_config(view=versions)`: the node's stored versions, newest first.
#[derive(Debug, Clone, Serialize)]
pub struct NodeConfigVersionsDto {
    pub node_id: Uuid,
    pub versions: Vec<ConfigVersionDto>,
}

/// `get_node_config(view=attempts)`: the node's login attempts, newest first (ADR-242 decision 10).
#[derive(Debug, Serialize)]
pub struct NodeConfigAttemptsDto {
    pub node_id: Uuid,
    pub(crate) attempts: Vec<crate::api::config_backup::AttemptView>,
    /// Older attempts are on record than the ones returned.
    pub truncated: bool,
}

/// One line of configuration text, as `get_node_config` returns it.
#[derive(Debug, Clone, Serialize)]
pub struct ConfigLineDto {
    /// The line's position, from 1: in the version for `text` and `unsaved`, in the whole
    /// comparison for `diff`. A jump between two lines is lines left out (filtered, or unchanged
    /// lines outside a diff's context).
    pub n: usize,
    /// `diff` only: `added` (only in `to`), `removed` (only in `from`) or `same` (context).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<&'static str>,
    /// The line, with secrets replaced by `<redacted>`.
    pub text: String,
}

/// `get_node_config(view=text|diff|unsaved)`: one page of configuration text with its secrets
/// blanked (ADR-210 stage 10 decisions 84 and 87). Carries the counts a caller needs to know it
/// has not seen everything — a page that stopped short and said nothing would read as the end.
#[derive(Debug, Clone, Serialize)]
pub struct NodeConfigTextDto {
    pub node_id: Uuid,
    /// `text`, `diff` or `unsaved`.
    pub view: &'static str,
    /// `text`: the version shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `diff`: the older and the newer version compared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// `unsaved`: when running and startup were first seen to differ, and last compared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Lines in the whole text (for `diff`, lines of the comparison kept as changes or context).
    pub total_lines: usize,
    /// Of those, the lines `match` kept (all of them without one).
    pub matched_lines: usize,
    /// The first matched line this page starts at, from 0.
    pub offset: usize,
    /// More matched lines follow this page: ask again with a larger `offset`.
    pub truncated: bool,
    /// Lines of the whole text in which something was replaced by `<redacted>`.
    pub redacted_lines: usize,
    pub lines: Vec<ConfigLineDto>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use yagra_common::{CredentialId, GroupId, Node, NodeId};

    /// Keys that must NEVER appear in any serialized MCP DTO (ADR-018 / security.md). If a future
    /// field addition reintroduces one, this test fails the build.
    const SECRET_KEYS: &[&str] = &[
        "credential",
        "community",
        "password",
        "token",
        "auth_key",
        "priv_key",
        "secret",
    ];

    /// Internal identifiers dropped from **inventory** DTOs — a node, a group, an event. These are
    /// not secret; they are noise on a row describing monitored equipment, and `pool` in particular
    /// is a scheduling detail an AI client reasoning about a device has no use for.
    ///
    /// ⚠️ **Kept separate from [`SECRET_KEYS`] deliberately.** They were one list, which read as
    /// "these eight things are equally forbidden" and was not true in either direction: `pool` is
    /// the *answer* when the question is which poller owns a node (ADR-042 I3 folds `/pollers`,
    /// `/pools` and `/nodes/:id/assignment` into a tool), while `credential` is forbidden
    /// everywhere and for a different reason. With one list, relaxing it for the poller tools would
    /// have relaxed it for the node DTOs too.
    const INVENTORY_NOISE_KEYS: &[&str] = &["pool", "profile"];

    /// Recursively assert no object key in `value` is in `banned`.
    fn assert_no_keys(value: &serde_json::Value, banned: &[&str], ctx: &str, why: &str) {
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    assert!(
                        !banned.contains(&k.as_str()),
                        "{why} key {k:?} appeared in a {ctx} DTO"
                    );
                    assert_no_keys(v, banned, ctx, why);
                }
            }
            serde_json::Value::Array(items) => {
                for v in items {
                    assert_no_keys(v, banned, ctx, why);
                }
            }
            _ => {}
        }
    }

    /// The rule every tool result obeys: no secret material, anywhere, at any depth.
    fn assert_no_forbidden_keys(value: &serde_json::Value, ctx: &str) {
        assert_no_keys(value, SECRET_KEYS, ctx, "forbidden");
    }

    /// The stricter rule for a DTO describing monitored equipment: secrets *and* internal ids.
    fn assert_inventory_dto_is_clean(value: &serde_json::Value, ctx: &str) {
        assert_no_forbidden_keys(value, ctx);
        assert_no_keys(value, INVENTORY_NOISE_KEYS, ctx, "internal-inventory");
    }

    fn sample_node_with_secret() -> Node {
        let mut node = Node::new(
            NodeId::from(uuid::Uuid::new_v4()),
            "edge-router-1",
            Ipv4Addr::new(10, 0, 0, 1).into(),
        );
        // Populate exactly the fields the DTO must NOT surface.
        node.credential = Some(CredentialId::from(uuid::Uuid::new_v4()));
        node.pool = Some("tokyo".to_owned());
        node.group = Some(GroupId::from(uuid::Uuid::new_v4()));
        node.tags.push("tokyo".to_owned());
        node
    }

    #[test]
    fn node_summary_dto_omits_credential_and_pool() {
        let node = sample_node_with_secret();
        let dto = NodeSummaryDto::from_node(
            &node,
            Some(NodeState::Warning),
            NodeKind::Url,
            &crate::inventory::tagres::TagResolver::empty(),
        );
        let json = serde_json::to_value(&dto).expect("serialize");
        // Sanity: it carries the safe fields…
        assert_eq!(json["name"], "edge-router-1");
        assert_eq!(json["state"], "warning");
        // The kind is the serde token, not the Debug spelling — a model reads this string and the
        // REST `kind` field must be the same word.
        assert_eq!(json["kind"], "url");
        assert_eq!(json["tags"][0], "tokyo");
        assert!(
            json["profile_id"].is_null(),
            "a node with no profile says so"
        );
        // …and not the secret/internal ones.
        assert!(json.get("credential").is_none());
        assert!(json.get("pool").is_none());
        assert!(json.get("profile").is_none());
    }

    /// ADR-168: an MR stays `kind: meraki`, so the list tool carries the Dashboard product type
    /// beside it — the field the WebUI badges "AP" from. Absent on every other node, so a reader
    /// cannot mistake "not a Meraki node" for "a Meraki node of an unknown type".
    #[test]
    fn node_summary_dto_carries_a_meraki_product_type_only_when_there_is_one() {
        let node = sample_node_with_secret();
        let tags = crate::inventory::tagres::TagResolver::empty();
        let plain = NodeSummaryDto::from_node(&node, None, NodeKind::Device, &tags);
        assert!(serde_json::to_value(&plain)
            .expect("serialize")
            .get("meraki_product_type")
            .is_none());
        let ap = NodeSummaryDto::from_node(&node, None, NodeKind::Meraki, &tags)
            .with_meraki_product_type(Some("wireless".to_owned()));
        let json = serde_json::to_value(&ap).expect("serialize");
        assert_eq!(json["kind"], "meraki");
        assert_eq!(json["meraki_product_type"], "wireless");
        assert!(
            json.get("meraki_repeater").is_none(),
            "an AP that is not a repeater carries the field"
        );
        let repeater = ap.with_meraki_repeater(true);
        let json = serde_json::to_value(&repeater).expect("serialize");
        assert_eq!(json["meraki_repeater"], true);
    }

    /// ADR-175: a node with no address is stored at the unspecified address, and the tools say
    /// `null` rather than hand a model `0.0.0.0` as if it were one. Both families.
    #[test]
    fn node_summary_dto_reports_no_address_for_the_unspecified_one() {
        let tags = crate::inventory::tagres::TagResolver::empty();
        let mut node = sample_node_with_secret();
        for unspecified in ["0.0.0.0", "::"] {
            node.address = unspecified.parse().expect("addr");
            let dto = NodeSummaryDto::from_node(&node, None, NodeKind::Meraki, &tags);
            let json = serde_json::to_value(&dto).expect("serialize");
            assert!(
                json["address"].is_null(),
                "{unspecified} was passed on as an address"
            );
        }
        node.address = "192.0.2.7".parse().expect("addr");
        let dto = NodeSummaryDto::from_node(&node, None, NodeKind::Device, &tags);
        assert_eq!(dto.address.as_deref(), Some("192.0.2.7"));
    }

    /// A URL check with the binding actually set — the only version of this test that proves
    /// anything. `has_credential: false` would pass with a projection that simply forgot the field.
    fn sample_url_check_with_credential() -> yagra_common::UrlCheckConfig {
        let mut cfg = yagra_common::UrlCheckConfig::new("https://api.example.com/health");
        cfg.credential = Some(CredentialId::from(uuid::Uuid::new_v4()));
        cfg
    }

    #[test]
    fn url_check_dto_omits_the_credential_binding() {
        let json =
            serde_json::to_value(UrlCheckDto::from_config(&sample_url_check_with_credential()))
                .expect("serialize");
        // The positive half: the binding is reported, as a yes/no…
        assert_eq!(json["has_credential"], true);
        assert_eq!(json["url"], "https://api.example.com/health");
        // …and the negative half: never as the reference itself.
        assert!(json.get("credential").is_none());
    }

    #[test]
    fn a_url_check_without_a_credential_says_so() {
        let cfg = yagra_common::UrlCheckConfig::new("https://api.example.com/health");
        let json = serde_json::to_value(UrlCheckDto::from_config(&cfg)).expect("serialize");
        assert_eq!(json["has_credential"], false);
    }

    #[test]
    fn every_dto_is_free_of_forbidden_keys() {
        // Build one instance of each DTO with representative data and run the canary over each.
        let node = sample_node_with_secret();

        // Built from a config that *does* carry a binding, so the canary sees the case that would
        // fail rather than the one that trivially passes.
        assert_no_forbidden_keys(
            &serde_json::to_value(UrlCheckDto::from_config(&sample_url_check_with_credential()))
                .unwrap(),
            "UrlCheck",
        );

        let summary = NodeSummaryDto::from_node(
            &node,
            Some(NodeState::Ok),
            NodeKind::Device,
            &crate::inventory::tagres::TagResolver::empty(),
        );
        assert_inventory_dto_is_clean(&serde_json::to_value(&summary).unwrap(), "NodeSummary");

        let status = NodeStatusDto {
            node: summary.clone(),
            alerts: vec![],
            // Populated, so the canary below sees every key the type can put on the wire.
            collection_fault: Some(crate::api::nodes::CollectionFault {
                cause: crate::api::nodes::CollectionFaultCause::MerakiApi,
                meraki_org: Some(Uuid::new_v4()),
                meraki_org_name: Some("Acme".to_owned()),
                cloud_org: Some(Uuid::new_v4()),
                cloud_org_name: Some("Acme".to_owned()),
                reason: Some(yagra_meraki::sync::MerakiSyncFailure::Auth),
                since_unix_ms: 1,
            }),
            snmp_configured: true,
            device_class: Some(yagra_common::DeviceClass::Switch),
            device_class_source: Some(yagra_common::DeviceClassSource::Profile),
            time_zone: Some("Asia/Tokyo".to_owned()),
            delivery: Some(yagra_base::groups::DeliveryNow {
                open: false,
                closes_at: None,
                opens_at: Some(chrono::Utc::now()),
                channels: Vec::new(),
                catch_all: false,
            }),
            notes: Some("reachable only from the jump host".to_owned()),
            os_version: Some("15.0(2a)EX5".to_owned()),
            serial_number: Some("FCW1929B68S, FCW1931A06Z".to_owned()),
            profile_locked: true,
            sys_name: Some("sw-01".to_owned()),
            config_backup: Some(crate::api::config_backup::ConfigBackupSummary::sample()),
            // Populated, both halves: the canary sees only the keys an instance fills.
            wireless: Some(crate::api::wireless::NodeWireless {
                controller: Some(crate::api::wireless::WirelessControllerSummary {
                    node_id: uuid::Uuid::nil(),
                    flavor: Some(yagra_common::WlanFlavor::Huawei),
                    aps_reported: 38,
                    aps_truncated_at: Some(3000),
                    last_inventory_at: Some(unix_s_to_rfc3339(0)),
                    import_aps: true,
                    max_aps: 1024,
                    ap_group_id: Some(uuid::Uuid::nil()),
                    aps_over_cap: 2,
                }),
                ap: Some(crate::api::wireless::WirelessApRow {
                    ap_id: uuid::Uuid::nil(),
                    mac: "54:f6:e2:0a:02:80".to_owned(),
                    name: Some("floor-2-east".to_owned()),
                    serial: Some("2102353VUR10P5000123".to_owned()),
                    model: Some("AirEngine5776-26".to_owned()),
                    sw_version: Some("V600R024C00SPC100".to_owned()),
                    ip: Some("10.0.0.27".to_owned()),
                    static_ip_moved_from: Some("192.0.2.10".to_owned()),
                    vendor_group: Some("default".to_owned()),
                    state: Some(yagra_common::WlanApState::Associated),
                    run_state: "normal".to_owned(),
                    clients: Some(4),
                    node_id: Some(uuid::Uuid::nil()),
                    controller_node_id: Some(uuid::Uuid::nil()),
                    first_seen: unix_s_to_rfc3339(0),
                    last_seen: unix_s_to_rfc3339(0),
                    last_associated_at: Some(unix_s_to_rfc3339(0)),
                    reported_by: vec![crate::api::wireless::WirelessApSighting {
                        controller_node_id: Some(uuid::Uuid::nil()),
                        state: Some(yagra_common::WlanApState::Backup),
                        run_state: "standby".to_owned(),
                        clients: Some(4),
                        last_seen: unix_s_to_rfc3339(0),
                        last_associated_at: None,
                    }],
                }),
            }),
            meraki_pair: Some(crate::api::meraki::MerakiPairView {
                role: yagra_common::MerakiHaRole::Primary,
                state: crate::api::meraki::MerakiPairState::RunningOnSpare,
                partner: Some(crate::api::meraki::MerakiPartnerView {
                    name: "site-a-mx-2".to_owned(),
                    role: Some(yagra_common::MerakiHaRole::Spare),
                    node_id: Some(uuid::Uuid::nil()),
                    node_state: Some(yagra_common::NodeState::Ok),
                }),
            }),
            meraki_site: Some(yagra_meraki::MerakiSite {
                org_id: uuid::Uuid::nil(),
                org_name: "Example Org".to_owned(),
                network_id: "N_1".to_owned(),
                network_name: Some("site-a".to_owned()),
            }),
            cloud_site: Some(yagra_cloud::devices::CloudSite {
                org_id: uuid::Uuid::nil(),
                org_name: "Example Org".to_owned(),
                site_name: Some("site-a".to_owned()),
            }),
            interfaces: vec![InterfaceDto {
                ifindex: 1,
                name: Some("Gig0/1".to_owned()),
                alias: Some("uplink".to_owned()),
                speed: Some(1_000_000_000),
                duplex: Some("full".to_owned()),
                if_type: Some(yagra_common::IF_TYPE_ETHERNET_CSMACD),
                media: Some("1000BASE-T".to_owned()),
                transceiver_model: None,
                last_seen: Some(unix_s_to_rfc3339(0)),
                oper_status: Some(1.0),
                in_bps: Some(4_000_000.0),
                out_bps: Some(500_000.0),
                in_util_pct: Some(0.4),
                out_util_pct: Some(0.05),
                // A populated optical window, not `None`: the canary only sees the fields an
                // instance actually fills, so leaving these empty would exempt them from the
                // forbidden-key scan they exist to be covered by.
                rx_power_low_dbm: Some(-24.0),
                rx_power_high_dbm: Some(-3.0),
                tx_power_low_dbm: Some(-9.0),
                tx_power_high_dbm: Some(-1.0),
                stale: false,
                // Populated for the same reason as the optical window: the canary scans the keys
                // an instance actually carries, and a nested list is only scanned if it has an
                // element (ADR-157).
                addresses: vec![crate::api::collection::InterfaceAddress {
                    ip: "192.0.2.1".to_owned(),
                    prefix_len: Some(24),
                }],
                // Populated, including a nested reference, for the same reason (ADR-201).
                vlan: Some(crate::api::collection::InterfaceVlan {
                    mode: crate::api::collection::InterfaceVlanMode::Trunk,
                    native: Some(1),
                    access_vlan: None,
                    voice_vlan: None,
                    allowed: vec![crate::api::collection::VlanSpan {
                        first: 10,
                        last: 20,
                    }],
                    untagged: Vec::new(),
                    tagged: Vec::new(),
                    lag: None,
                    members: vec![crate::api::collection::InterfaceRef {
                        ifindex: 3,
                        name: Some("Gi1/0/1".to_owned()),
                    }],
                }),
            }],
            // Populated, gateway and its addresses included, for the same reason (ADR-257).
            vlans: vec![crate::api::vlans::NodeVlan {
                vlan_id: 30,
                name: Some("VOICE".to_owned()),
                state: Some(crate::api::vlans::NodeVlanState::Active),
                defined: Some(true),
                subnet: Some("192.0.2.0/24".to_owned()),
                gateway: Some(crate::api::vlans::VlanGateway {
                    if_name: Some("Vlan30".to_owned()),
                    ifindex: Some(30),
                    addresses: vec![crate::api::collection::InterfaceAddress {
                        ip: "192.0.2.1".to_owned(),
                        prefix_len: Some(24),
                    }],
                    node_id: Some(uuid::Uuid::nil()),
                }),
            }],
        };
        assert_inventory_dto_is_clean(&serde_json::to_value(&status).unwrap(), "NodeStatus");

        let alert = AlertDto {
            node_id: Some(node.id.0),
            subject_kind: "node".to_owned(),
            subject_name: None,
            check_id: uuid::Uuid::new_v4(),
            node_name: Some("edge-router-1".to_owned()),
            site_name: Some("site-a".to_owned()),
            severity: "critical".to_owned(),
            state: "unreachable".to_owned(),
            metric: "icmp_rtt_ms".to_owned(),
            title: Some("Ping response time".to_owned()),
            fired_at: unix_ms_to_rfc3339(0),
            root_cause: None,
            // Populated, not `None`: the canary only scans the fields an instance actually fills.
            ifindex: Some(7),
            if_name: Some("Gi0/7".to_owned()),
            row: None,
            row_name: None,
            flapping: false,
            breach: Some(BreachDto {
                value: 900.0,
                threshold: Some(500.0),
                direction: "above".to_owned(),
            }),
            snmp_failure: Some("handshake_timeout".to_owned()),
        };
        assert_no_forbidden_keys(&serde_json::to_value(&alert).unwrap(), "Alert");

        // `get_topology`'s four branches and `list_discovered_endpoints` stood here, one
        // hand-built instance each. ADR-085 Inc.3 moved them to `folded::FOLDED_READS`, where
        // `every_folded_result_is_free_of_forbidden_keys` walks their response schema instead —
        // every field of every nested type, rather than the fields these samples happened to set.
        // The discovered-endpoint shape is the one that most wanted the stronger check: it is the
        // only tool result built from what a *device* volunteered about hosts nobody registered,
        // and it names a router and a port beside each address.

        let series = MetricSeriesDto {
            node_id: node.id.0,
            metric: "cpu_percent".to_owned(),
            mode: "range".to_owned(),
            latest: None,
            points: vec![MetricPointDto { t: 0, v: 42.0 }],
            note: Some("collapsed the node's 15 table-row series to their maximum".to_owned()),
            rows: vec![MetricRowDto {
                row: 2,
                name: Some("I/O".to_owned()),
                value: 83.9,
            }],
        };
        assert_no_forbidden_keys(&serde_json::to_value(&series).unwrap(), "MetricSeries");

        let mut states = BTreeMap::new();
        states.insert("ok".to_owned(), 3);
        let fleet = FleetSummaryDto {
            total_nodes: 3,
            states,
            active_alerts: 0,
            metrics_healthy: true,
            flow_tier_enabled: false,
            log_tier_enabled: false,
        };
        assert_no_forbidden_keys(&serde_json::to_value(&fleet).unwrap(), "FleetSummary");

        let job = AnalysisJob {
            id: node.id.0,
            tool: "anomaly".to_owned(),
            scope_kind: "all".to_owned(),
            scope_id: None,
            scope_label: "All nodes".to_owned(),
            params: serde_json::json!({ "sensitivity": 3.0 }),
            state: crate::analysis::AnalysisJobState::Done,
            pct: 100,
            phase: None,
            finding_count: 1,
            summary: Some("1 anomaly".to_owned()),
            error: None,
            created_ms: 0,
            started_ms: Some(0),
            finished_ms: Some(1000),
        };
        assert_no_forbidden_keys(
            &serde_json::to_value(AnalysisJobDto::from_job(&job)).unwrap(),
            "AnalysisJob",
        );

        let finding = AnalysisFinding {
            id: node.id.0,
            score: 92.0,
            severity: "crit".to_owned(),
            node_id: Some(node.id.0),
            node_name: "edge-router-1".to_owned(),
            metric: "cpu_percent".to_owned(),
            kind: "spike".to_owned(),
            when_label: "2h ago".to_owned(),
            duration: "ongoing".to_owned(),
            detail: serde_json::json!({
                "mean": 20.0, "sigma": 3.0,
                "points": [{ "t": 0, "v": 20.0 }, { "t": 60, "v": 90.0 }],
            }),
        };
        assert_no_forbidden_keys(
            &serde_json::to_value(AnalysisFindingDto::from_finding(&finding)).unwrap(),
            "AnalysisFinding",
        );

        // EventRow carries `pool` (a forbidden key) — the DTO must drop it.
        let event = EventRow {
            id: node.id.0,
            kind: yagra_bus::EventKind::Trap,
            at_unix_ms: 0,
            recorded_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
            source_ip: Some("10.0.0.1".to_owned()),
            node_id: Some(node.id.0),
            source_id: None,
            pool: Some("tokyo".to_owned()),
            facility: None,
            syslog_severity: None,
            hostname: Some("edge-router-1".to_owned()),
            app_name: None,
            trap_oid: Some("1.3.6.1.6.3.1.1.5.3".to_owned()),
            trap_name: Some("linkDown".to_owned()),
            varbinds: None,
            message: "link down on Gi0/1".to_owned(),
            matched_rule_id: None,
            // Was "raised", which the pipeline has never produced — the String field let the
            // fixture name an outcome that does not exist.
            action: crate::events::EventAction::Fired,
        };
        let event_json =
            serde_json::to_value(EventDto::from_row(&event, Some("edge-router-1".to_owned())))
                .unwrap();
        assert!(
            event_json.get("pool").is_none(),
            "pool dropped from EventDto"
        );
        assert_inventory_dto_is_clean(&event_json, "Event");

        // ADR-042 I1. A REST type served directly, clean as it stands, so a parallel DTO would
        // only add drift. Two siblings stood here — the topology page and the interface series —
        // and both moved to `folded::FOLDED_READS` in ADR-085 Inc.3, where the walk reads their
        // schema instead of this sample. `top_interfaces` did not: it answers two REST routes
        // (`interface-top` and `interface-delta`) with no argument naming which, so it has no
        // branch key to file rows under.
        let top_ifaces = crate::api::util::Ranked {
            entries: vec![crate::api::metrics::InterfaceTopEntry {
                node_id: node.id.0,
                node_name: "edge-router-1".to_owned(),
                ifindex: 1,
                if_name: Some("Gi0/1".to_owned()),
                if_alias: Some("uplink".to_owned()),
                if_speed_bps: Some(1_000_000_000),
                value: 42.0,
            }],
            partial: false,
        };
        assert_no_forbidden_keys(
            &serde_json::to_value(&top_ifaces).unwrap(),
            "RankedInterfaceTopEntry",
        );

        // `GroupSummary` is the one that is *not* clean — it carries `pool` — which is why this DTO
        // exists rather than the row being served directly.
        let group = yagra_base::groups::GroupSummary {
            id: uuid::Uuid::new_v4(),
            name: "Tokyo".to_owned(),
            group_type: "site".to_owned(),
            parent_id: None,
            sort_order: 1.0,
            latitude: Some(35.6),
            longitude: Some(139.7),
            effective_latitude: Some(35.6),
            effective_longitude: Some(139.7),
            geo_source: yagra_base::groups::GeoSource::Own,
            geo_group: None,
            pool: Some("tokyo".to_owned()),
            tags: vec!["JAPAN".to_owned()],
            tags_excluded: Vec::new(),
            effective_tags: vec!["JAPAN".to_owned()],
            prefixes: vec![yagra_base::groups::GroupPrefix {
                prefix: "192.168.1.0/24".to_owned(),
                description: "Tokyo LAN".to_owned(),
                source: yagra_base::groups::PrefixSource::Manual,
            }],
            notes: Some("key at reception".to_owned()),
            origin: Some(yagra_base::groups::GroupOrigin::Meraki),
            netbox_missing: false,
            time_zone: None,
            netbox_time_zone: Some("Asia/Tokyo".to_owned()),
            effective_time_zone: Some("Asia/Tokyo".to_owned()),
            delivery: Some(yagra_base::groups::DeliveryNow {
                open: true,
                closes_at: Some(chrono::Utc::now()),
                opens_at: None,
                channels: vec!["NOC mail".to_owned()],
                catch_all: false,
            }),
        };
        let group_json = serde_json::to_value(NodeGroupDto::from_summary(&group)).unwrap();
        assert!(
            group_json.get("pool").is_none(),
            "the poll-pool assignment is dropped from NodeGroupDto"
        );
        assert_eq!(
            group_json["geo_source"], "own",
            "the enum keeps its serde tag"
        );
        assert_eq!(
            group_json["origin"], "meraki",
            "the folder's origin is carried"
        );
        assert_inventory_dto_is_clean(&group_json, "NodeGroup");

        // Served straight through from the REST handler (ADR-170).
        let gaps = crate::inventory::prefix_gaps::PrefixGapReport {
            group_id: uuid::Uuid::new_v4(),
            nodes_total: 2,
            nodes_with_addresses: 1,
            nodes_truncated: 0,
            subnets_checked: 3,
            gaps: vec![crate::inventory::prefix_gaps::PrefixGap {
                subnet: "10.1.2.0/24".to_owned(),
                kind: crate::inventory::prefix_gaps::GapKind::OtherFolder,
                range: Some("10.1.2.0/24".to_owned()),
                range_group: Some(uuid::Uuid::new_v4()),
                range_group_name: Some("site-b".to_owned()),
                node_count: 1,
                seen_on: vec![crate::inventory::prefix_gaps::SeenOn {
                    node_id: uuid::Uuid::new_v4(),
                    ifindex: 3,
                    if_name: Some("Vlan10".to_owned()),
                    ip: "10.1.2.1".to_owned(),
                }],
                intentional: None,
            }],
        };
        assert_inventory_dto_is_clean(&serde_json::to_value(&gaps).unwrap(), "PrefixGapReport");

        // Served straight through from the REST handler (ADR-170 Inc.2).
        let site_gaps = crate::api::prefix_gaps::PrefixGapSitesView::sample();
        assert_inventory_dto_is_clean(
            &serde_json::to_value(&site_gaps).unwrap(),
            "PrefixGapSitesView",
        );

        // Served straight through from the REST handler (ADR-187).
        let overlaps = crate::api::subnet_overlaps::SubnetOverlapsView::sample();
        assert_inventory_dto_is_clean(
            &serde_json::to_value(&overlaps).unwrap(),
            "SubnetOverlapsView",
        );

        let history = AlertHistoryDto::from_row(
            &AlertHistoryRow {
                id: Uuid::new_v4(),
                node: Some(node.id.0),
                subject_kind: yagra_alert::SubjectKind::Node,
                subject_name: None,
                subject_id: node.id.0,
                check: uuid::Uuid::new_v4(),
                severity: yagra_common::Severity::Critical,
                state: NodeState::Unreachable,
                metric: Some("icmp_rtt_ms".to_owned()),
                resolved: false,
                at_unix_ms: 0,
                observed_value: Some(1.0),
                threshold_value: Some(2.0),
                direction: None,
                recorded_at: "1970-01-01T00:00:00Z".to_owned(),
                root_cause: None,
                rolled_up: false,
                ifindex: None,
                row: None,
                row_name: None,
            },
            Some("edge-router-1".to_owned()),
        );
        assert_no_forbidden_keys(&serde_json::to_value(&history).unwrap(), "AlertHistory");

        // ── Types tools serve straight through, found by `every_typed_tool_result_is_canaried` ──

        // `FlowRows` is `#[serde(untagged)]`, so it serializes as the bare array the REST edge
        // returns; one variant is enough to prove the wrapper adds no key of its own.
        let flow_rows =
            crate::api::flow::FlowRows::Talkers(vec![crate::passive::flowstore::FlowTalker {
                addr: "10.0.0.1".to_owned(),
                bytes: 1,
                packets: 1,
                flows: 1,
            }]);
        assert_no_forbidden_keys(&serde_json::to_value(&flow_rows).unwrap(), "FlowRows");

        let fanout = vec![crate::passive::flowstore::FlowFanout {
            src: "10.0.0.1".to_owned(),
            distinct_dst: 2,
            distinct_ports: 3,
            flows: 4,
            bytes: 5,
        }];
        assert_no_forbidden_keys(&serde_json::to_value(&fanout).unwrap(), "FlowFanout");

        // ⚠️ **Not** `assert_inventory_dto_is_clean`: this one carries `pool` on purpose. A poll
        // receipt saying which pool the jobs went to is the answer to "why did nothing happen" —
        // the node's *effective* pool may be inherited, and the caller cannot derive it. That is
        // the distinction the two-tier split exists to express; under the old single list this
        // type was simply never checked at all.
        let poll = crate::api::nodes::PollNowResult {
            dispatched: 3,
            node_id: node.id.0,
            pool: "tokyo".to_owned(),
            config_check: true,
        };
        let poll_json = serde_json::to_value(&poll).unwrap();
        assert_no_forbidden_keys(&poll_json, "PollNowResult");
        assert_eq!(
            poll_json["pool"], "tokyo",
            "the dispatch pool is part of the receipt, not leakage"
        );

        // ── ADR-042 I2 tool results ─────────────────────────────────────────────────────────────

        let suppressions = SuppressionsDto {
            maintenance_windows: vec![crate::alerts::maintenance::StoredWindow {
                id: uuid::Uuid::new_v4(),
                name: "core upgrade".to_owned(),
                level: crate::alerts::maintenance::WindowScope::Node,
                scope_id: node.id.0.to_string(),
                starts_at: "1970-01-01T00:00:00Z".to_owned(),
                ends_at: "1970-01-01T01:00:00Z".to_owned(),
                enabled: true,
                active: false,
                time_zone: Some("America/New_York".to_owned()),
            }],
            exemptions: vec![crate::alerts::maintenance::StoredExemption {
                id: uuid::Uuid::new_v4(),
                kind: crate::alerts::maintenance::ExemptionKind::Maintenance,
                node_id: node.id.0,
                until_at: "1970-01-01T01:00:00Z".to_owned(),
            }],
            held_notifications: vec![crate::api::delivery_hours::HeldNotification {
                node_id: Some(node.id.0),
                check: uuid::Uuid::new_v4(),
                metric: "icmp_rtt_ms".to_owned(),
                severity: yagra_common::Severity::Critical,
                event: crate::alerts::delivery_hours::HeldEvent::Fire,
                held_at: chrono::Utc::now(),
                release_at: None,
            }],
        };
        assert_no_forbidden_keys(
            &serde_json::to_value(&suppressions).unwrap(),
            "Suppressions",
        );

        // ── ADR-210 stage 10 ────────────────────────────────────────────────────────────────────

        let versions = NodeConfigVersionsDto {
            node_id: node.id.0,
            versions: vec![ConfigVersionDto {
                version: "0".repeat(40),
                stored_at: Some(chrono::Utc::now()),
            }],
        };
        assert_no_forbidden_keys(
            &serde_json::to_value(&versions).unwrap(),
            "NodeConfigVersions",
        );
        let attempts = NodeConfigAttemptsDto {
            node_id: node.id.0,
            attempts: vec![crate::api::config_backup::AttemptView::sample()],
            truncated: true,
        };
        assert_no_forbidden_keys(
            &serde_json::to_value(&attempts).unwrap(),
            "NodeConfigAttempts",
        );
        // Every optional field filled, so the canary sees every key the type can carry.
        let text = NodeConfigTextDto {
            node_id: node.id.0,
            view: "diff",
            version: Some("0".repeat(40)),
            from: Some("1".repeat(40)),
            to: Some("2".repeat(40)),
            since: Some(chrono::Utc::now()),
            checked_at: Some(chrono::Utc::now()),
            total_lines: 3,
            matched_lines: 1,
            offset: 0,
            truncated: false,
            redacted_lines: 1,
            lines: vec![ConfigLineDto {
                n: 2,
                change: Some("added"),
                text: "snmp-server community <redacted>".to_owned(),
            }],
        };
        assert_no_forbidden_keys(&serde_json::to_value(&text).unwrap(), "NodeConfigText");
        let found = crate::api::config_search::ConfigSearchResult {
            nodes: vec![crate::api::config_search::ConfigSearchNode {
                node_id: node.id.0,
                name: "sw-01".to_owned(),
                group_id: Some(node.id.0),
                matched_lines: 1,
                lines: vec![crate::api::config_search::ConfigSearchLine {
                    n: 2,
                    text: "snmp-server community <redacted>".to_owned(),
                }],
            }],
            matched_nodes: 1,
            searched: 1,
            not_searched: 0,
            asks_for_secret: false,
        };
        assert_no_forbidden_keys(&serde_json::to_value(&found).unwrap(), "ConfigSearchResult");
        let lines = found.nodes[0].lines.clone();
        let broken = crate::api::config_rules::ConfigRuleViolations {
            nodes: vec![crate::api::config_rules::ConfigRuleNode {
                node_id: node.id.0,
                name: "sw-01".to_owned(),
                group_id: Some(node.id.0),
                undecided: true,
                lines: lines.clone(),
            }],
            violations: 0,
            undecided: 1,
        };
        assert_no_forbidden_keys(
            &serde_json::to_value(&broken).unwrap(),
            "ConfigRuleViolations",
        );
        let rule = crate::api::config_rules::NodeConfigRule {
            rule: yagra_base::config_rule::ConfigRule {
                id: node.id.0,
                spec: yagra_base::config_rule::ConfigRuleSpec {
                    name: "no telnet".to_owned(),
                    enabled: true,
                    line: "transport input telnet".to_owned(),
                    must_exist: false,
                    from_line_start: true,
                    models: vec!["ios".to_owned()],
                    group_id: Some(node.id.0),
                    severity: Some(yagra_common::Severity::Warning),
                },
            },
            undecided: false,
            lines,
        };
        assert_no_forbidden_keys(&serde_json::to_value(&rule).unwrap(), "NodeConfigRule");
    }

    /// **Every DTO in this module is covered by the canary above.**
    ///
    /// That canary is a hand-written body listing one instance per type, and a hand-maintained list
    /// that mirrors another list drifts — this one already had: `AlertHistoryDto` shipped uncovered,
    /// so the forbidden-key check had a hole in it for as long as that type existed, and nothing
    /// said so. `testing.md` names exactly this shape ("a hand-maintained list that mirrors a
    /// directory or another list: pin it to its source"), so the list is now pinned to the module's
    /// own declarations.
    ///
    /// This turns "someone forgets a DTO" from *will happen again* into *cannot*, at the cost of
    /// one line per new type — which is the line that was being forgotten anyway.
    #[test]
    fn the_canary_covers_every_dto_in_this_module() {
        let src = include_str!("dto.rs");
        // Needles assembled at runtime: this test reads its own file, so a literal would match
        // itself and the assertion would pass forever without checking anything.
        let decl = format!("pub {} ", "struct");
        let canary_fn = format!("fn {}_dto_is_free_of_forbidden_keys", "every");
        let after = src
            .split(&canary_fn)
            .nth(1)
            .expect("the canary test must exist for this guard to mean anything");
        // Bounded to the canary's own body. Without this the window runs to the end of the file and
        // a type merely *mentioned* by some later test would count as covered — the guard would
        // still pass while the canary skipped it.
        let body = after
            .split(&format!("#[{}]", "test"))
            .next()
            .unwrap_or(after);
        let mut checked = 0usize;
        let mut missing = Vec::new();
        for chunk in src.split(&decl).skip(1) {
            let name: String = chunk
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if name.is_empty() {
                continue;
            }
            checked += 1;
            if !body.contains(&name) {
                missing.push(name);
            }
        }
        assert!(
            checked >= 15,
            "only found {checked} DTO declarations — the parser drifted"
        );
        assert!(
            missing.is_empty(),
            "these DTOs are declared here but never reach the forbidden-key canary — add an \
             instance of each to it: {missing:?}"
        );
    }

    /// Every tool that serializes a **shared type**, and the canary label covering that type.
    ///
    /// The sibling guard above only reaches types declared in this module. A tool may also serve a
    /// REST type straight through (`api::topology::TopologyPage`, `api::metrics::InterfaceSeries`,
    /// …), and for those there is nothing in this file to enumerate — so they were added to the
    /// canary by hand, and forgetting one cost nothing. It had already cost something: `poll_now`
    /// serialized `api::nodes::PollNowResult`, which carries `pool`, from the day ADR-028 WS-E
    /// shipped it. Nothing failed, because no instance of that type ever reached the canary.
    ///
    /// One row per `ok_json` call site. Adding a tool that returns a type means adding a line here
    /// and an instance to the canary; that is the whole cost, and it is the cost of the line that
    /// was being skipped.
    ///
    /// A tool may hold **several** rows: `alert_trends` and `list_analyses` fold endpoints whose
    /// row type differs by `kind`, so each shape it can return needs its own coverage.
    const TOOL_RESULT_TYPES: &[(&str, &str)] = &[
        ("list_nodes", "NodeSummary"),
        ("get_node_status", "NodeStatus"),
        ("get_active_alerts", "Alert"),
        ("get_alert_history", "AlertHistory"),
        ("query_metrics", "MetricSeries"),
        ("top_interfaces", "RankedInterfaceTopEntry"),
        ("list_node_groups", "NodeGroup"),
        ("get_prefix_gaps", "PrefixGapReport"),
        ("get_subnet_overlaps", "SubnetOverlapsView"),
        ("get_site_prefix_gaps", "PrefixGapSitesView"),
        ("top_flows", "FlowRows"),
        ("flow_fanout", "FlowFanout"),
        ("search_events", "Event"),
        ("poll_now", "PollNowResult"),
        ("list_suppressions", "Suppressions"),
        ("get_node_config", "NodeConfigVersions"),
        ("get_node_config", "NodeConfigText"),
        ("get_node_config", "NodeConfigAttempts"),
        ("search_node_configs", "ConfigSearchResult"),
        ("list_config_violations", "ConfigRuleViolations"),
        ("list_config_violations", "NodeConfigRule"),
    ];

    /// Tools whose result is a `serde_json::json!` object built in the tool body. There is no
    /// shared type to instantiate, and the keys are visible at the call site, so the canary has
    /// nothing to hold — but the tool still has to be accounted for, or "not in either list" would
    /// be the quiet way to skip the check.
    const TOOLS_WITH_INLINE_RESULTS: &[(&str, &str)] = &[
        (
            "get_neighbors",
            "a json! of `current` + `history`, both api::neighbors types with no secret-bearing field",
        ),
        (
            "run_analysis",
            "a json! wrapper around findings already covered as AnalysisFinding",
        ),
        (
            "get_analysis_findings",
            "a json! wrapper around findings already covered as AnalysisFinding",
        ),
        ("event_stats", "a json! of counts built from group-by rows"),
        (
            "open_maintenance",
            "a json! receipt carrying the created window's id and bounds",
        ),
    ];

    /// The distinct tool names passed as the first argument to `fname(` in `src`.
    ///
    /// Tolerates the call being wrapped across lines, which a literal `fname("` needle does not —
    /// see the note in [`every_typed_tool_result_is_canaried`]. Anything that is neither
    /// `fname(<whitespace>"…"` nor `fname(<whitespace>TOOL` is skipped rather than guessed at.
    ///
    /// **It follows `const TOOL` because ADR-085 Inc.2 moved the name there** — a tool body used to
    /// spell its own name at every call site, and now declares it once at the top and passes the
    /// constant. Resolving it by taking the nearest preceding declaration is exact rather than a
    /// heuristic: a `const` is function-scoped, so a body using `TOOL` without declaring one does
    /// not compile, and every declaration is its function's first statement.
    ///
    /// 🚨 **That increment broke this guard and only its floor noticed.** After the conversion the
    /// literal needle matched nothing, so the loop below had no sites to check and the whole
    /// canary would have passed while verifying nothing — `assert!(sites.len() >= 22)` is what
    /// turned that into a failure. Keep that assertion, and keep it above the loop.
    fn call_sites(src: &str, fname: &str) -> Vec<String> {
        // `const TOOL: &str = "` — assembled rather than written, so this stays safe if the helper
        // is ever pointed at a file that contains it (this one does not; `dto.rs` reads the `mcp/tools/` surface).
        let const_decl = format!("const {}: &str = {}", "TOOL", '"');
        let needle = format!("{fname}(");
        let mut out: Vec<String> = Vec::new();
        let mut at = 0usize;
        while let Some(rel) = src[at..].find(&needle) {
            let start = at + rel + needle.len();
            at = start;
            let rest = src[start..].trim_start();
            let name: String = if let Some(inner) = rest.strip_prefix('"') {
                inner.chars().take_while(|c| *c != '"').collect()
            } else if rest
                .strip_prefix("TOOL")
                .is_some_and(|t| !t.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
            {
                match src[..start].rfind(&const_decl) {
                    Some(k) => src[k + const_decl.len()..]
                        .chars()
                        .take_while(|c| *c != '"')
                        .collect(),
                    None => continue,
                }
            } else {
                continue;
            };
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    /// **No tool is covered by both tables** (ADR-085 Inc.3).
    ///
    /// [`every_typed_tool_result_is_canaried`] skips any tool with a row in `FOLDED_READS`, because
    /// the schema walk over there checks the same thing and checks it harder. So a tool listed in
    /// both is a `TOOL_RESULT_TYPES` row **nothing reads** — and, worse, an instance in the canary
    /// that exists only to satisfy a claim no longer being made. A row nobody reads is the kind
    /// that goes on asserting something after it stops being true.
    ///
    /// This is not hypothetical: `("get_fleet_summary", "FleetSummary")` had been dead since
    /// ADR-042 I3a folded that tool's `coverage` branch, and was removed by the increment that
    /// added this test. Nothing had noticed, because being covered twice looks exactly like being
    /// covered once from either side.
    #[test]
    fn no_tool_is_covered_by_both_the_folded_table_and_the_instance_canary() {
        let folded: std::collections::BTreeSet<&str> = crate::mcp::folded::FOLDED_READS
            .iter()
            .map(|f| f.tool)
            .collect();
        let both: Vec<&str> = TOOL_RESULT_TYPES
            .iter()
            .map(|(t, _)| *t)
            .filter(|t| folded.contains(t))
            .collect();
        assert!(
            both.is_empty(),
            "{both:?} appear in both TOOL_RESULT_TYPES and FOLDED_READS. The canary skips a folded \
             tool, so those rows are read by nothing — drop them, and drop the instances they \
             claim, or the canary keeps carrying values for a check that no longer runs"
        );
        // …and the same rule for the inline list, which the canary skips for a different reason.
        let inline: Vec<&str> = TOOLS_WITH_INLINE_RESULTS
            .iter()
            .map(|(t, _)| *t)
            .filter(|t| folded.contains(t))
            .collect();
        assert!(
            inline.is_empty(),
            "{inline:?} are folded, so saying they build their result inline explains nothing that \
             is still checked"
        );
        // The load-bearing half: an empty `folded` makes "no overlap" vacuously true, and it is
        // built by iterating at run time, so nothing else here would notice.
        //
        // `TOOL_RESULT_TYPES` needs no such assertion and must not be given one — it is a `const`,
        // so clippy folds `is_empty()` to a literal and refuses the line as an expression that
        // always evaluates the same way. What guards *that* table against being emptied is
        // [`every_typed_tool_result_is_canaried`]'s own floor.
        assert!(
            !folded.is_empty(),
            "the folded table came back empty; this test proves nothing"
        );
    }

    /// **Every `ok_json` call site names a type the canary instantiates.**
    ///
    /// Reads the `mcp/tools/` surface for the call sites rather than the tool declarations, because the risk is
    /// specifically about *what a tool serializes* — a tool can exist without returning a shared
    /// type, and the write tools do.
    #[test]
    fn every_typed_tool_result_is_canaried() {
        let tools_src = crate::mcp::tool_source::tool_surface();
        let tools_src = tools_src.as_str();
        let dto_src = include_str!("dto.rs");
        // The surface is other files, so a literal needle is safe here; the canary-body needles
        // below read this file and are assembled at runtime for the usual reason.
        //
        // The tool name is read *after skipping whitespace*, not straight after the paren. The
        // needle used to be `ok_json("`, which silently missed a call rustfmt had wrapped —
        // `list_suppressions` was already invisible to it, and since the floor sat exactly on the
        // count, the next tool written that way would have been skipped without moving it.
        let sites = call_sites(tools_src, "ok_json");
        assert!(
            sites.len() >= 22,
            "only matched {} ok_json call sites; the parser drifted",
            sites.len()
        );

        let canary_fn = format!("fn {}_dto_is_free_of_forbidden_keys", "every");
        let after = dto_src
            .split(&canary_fn)
            .nth(1)
            .expect("the canary test must exist for this guard to mean anything");
        let body = after
            .split(&format!("#[{}]", "test"))
            .next()
            .unwrap_or(after);

        for tool in &sites {
            // A tool whose branches are all in the folded table is already checked, and checked
            // harder: `folded::every_folded_result_is_free_of_forbidden_keys` walks the OpenAPI
            // schema of each branch's response, which sees every field of every nested type —
            // where an instance only shows the fields that instance happened to populate. Asking
            // for a hand-built instance *as well* would be ~20 of them for `get_system_health`
            // alone, to prove less. So the schema walk discharges the obligation for these.
            if crate::mcp::folded::FOLDED_READS
                .iter()
                .any(|f| f.tool == *tool)
            {
                continue;
            }
            let labels: Vec<_> = TOOL_RESULT_TYPES
                .iter()
                .filter(|(t, _)| t == tool)
                .map(|(_, l)| *l)
                .collect();
            assert!(
                !labels.is_empty(),
                "MCP tool `{tool}` serializes a shared type that nothing checks. Either add a row \
                 to TOOL_RESULT_TYPES plus an instance in the canary, or — if every branch of the \
                 tool mirrors a REST route — add its rows to `folded::FOLDED_READS`, which checks \
                 the response schema instead and needs no instance."
            );
            for label in labels {
                assert!(
                    body.contains(label),
                    "`{tool}` claims canary label {label:?}, but the forbidden-key canary never \
                     instantiates it — add an instance so the type is actually checked"
                );
            }
        }

        // The inline list is accounted for too: a reason, and no overlap with the typed list.
        for (tool, why) in TOOLS_WITH_INLINE_RESULTS {
            assert!(
                why.len() >= 20,
                "`{tool}` is listed as an inline result with no real explanation"
            );
            assert!(
                !TOOL_RESULT_TYPES.iter().any(|(t, _)| t == tool),
                "`{tool}` is in both result lists; it can only be one"
            );
        }

        // …and the other direction, which nothing checked before: a tool that builds its result
        // inline must *say* so. Without this, "in neither list" was the quiet way past both halves
        // of the canary — the exact shape of hole that let `poll_now` return `pool` uncovered.
        for tool in call_sites(tools_src, "ok_json_value") {
            assert!(
                TOOLS_WITH_INLINE_RESULTS.iter().any(|(t, _)| *t == tool),
                "MCP tool `{tool}` builds its result inline but is not listed in \
                 TOOLS_WITH_INLINE_RESULTS; add a row saying what it returns and why the canary \
                 has nothing to hold"
            );
        }
    }

    #[test]
    fn finding_dto_strips_chart_points() {
        // The bulky per-sample `points` array is dropped; the scalar characterization is kept.
        let finding = AnalysisFinding {
            id: uuid::Uuid::new_v4(),
            score: 80.0,
            severity: "warn".to_owned(),
            node_id: None,
            node_name: "a ↔ b".to_owned(),
            metric: "a ↔ b".to_owned(),
            kind: "correlation".to_owned(),
            when_label: "co-rising".to_owned(),
            duration: "r=0.93".to_owned(),
            detail: serde_json::json!({
                "r": 0.93, "samples": 42,
                "points": [{ "t": 0, "v": 1.0 }],
            }),
        };
        let json = serde_json::to_value(AnalysisFindingDto::from_finding(&finding)).unwrap();
        assert!(json["detail"].get("points").is_none(), "points stripped");
        assert_eq!(json["detail"]["r"], 0.93, "scalars kept");
        assert_eq!(json["detail"]["samples"], 42);
    }
}
