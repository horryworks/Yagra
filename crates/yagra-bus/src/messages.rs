// SPDX-License-Identifier: AGPL-3.0-only
//! Bus message contract between core (Yagra-core) and pollers (Yagra-poller).
//!
//! These are the *only* way core and pollers talk (ADR-003). Messages are
//! **version-tolerant** (ADR-017) so a new core runs against an old poller, and vice
//! versa, during a rolling upgrade.
//!
//! **There is deliberately no version field.** Compatibility rests entirely on structural
//! tolerance, in five mechanisms:
//!
//! 1. Every new field is `#[serde(default)]`, so an N-1 producer that omits it still
//!    deserializes. A new field needs a `…_tolerates_missing_and_unknown_fields` test.
//! 2. We never use `deny_unknown_fields`, so a field an N-1 consumer has never heard of
//!    (including the `schema_version` that older builds still send) is ignored.
//! 3. [`crate::de_lenient_specs`] decodes list elements individually, so one unknown
//!    `CheckSpec` variant drops that element instead of failing the whole message.
//! 4. Subscribers filter with `.ok()`, and new message families get their own subject
//!    ([`crate::subjects`]) rather than overloading an existing one — subject
//!    partitioning is the real version gate.
//! 5. Optional behaviour is negotiated by capability strings in [`HeartbeatMsg::caps`]
//!    (see [`CAP_RAW_CAPTURE`], [`CAP_FLOW_RELAY`]), not by a version number.
//!
//! A `BUS_SCHEMA_VERSION` constant used to be stamped on every message here. Nothing ever
//! read it — no producer varied its output by it and no consumer branched on it — so it
//! read as a version gate without being one, and was removed. Do not reintroduce a version
//! field unless something actually makes a decision from it.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
use uuid::Uuid;
use yagra_common::cloud::CloudProvider;
use yagra_common::{
    ArpColumn, ArpSummary, DnsChain, DnsRecordType, Duplex, ExpectedStatus, HostSample, HttpAuth,
    HttpMethod, IfIndex, InterfaceField, L3Column, L3Snapshot, MerakiTier, MetricKind,
    NeighborColumn, NeighborSet, NodeId, OpticalFlavor, RoutingColumn, RoutingSnapshot, SeriesKey,
    SnmpCredential, SnmpV3Auth,
};

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it attaches the original
/// datagram to passive events ([`EventMsg::raw`], ADR-034). Core requires it before promising a
/// forwarding destination byte-exact output.
pub const CAP_RAW_CAPTURE: &str = "raw-capture";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it relays received flow-export
/// datagrams verbatim on [`crate::subjects::flows_raw`] ([`RawFlowDatagram`], ADR-034 Increment 2).
/// Distinct from [`CAP_RAW_CAPTURE`] because the two shipped separately: an Increment-1 poller
/// attaches raw bytes to events but publishes no flow datagrams at all, so a flow destination fed
/// only by such pollers receives nothing rather than degraded output.
pub const CAP_FLOW_RELAY: &str = "flow-relay";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can present credentials
/// on a URL check ([`HttpCheck::auth`]).
///
/// This gate exists because the failure mode is a *false alert*, not degraded output. A poller that
/// does not understand `auth` drops the field and probes the endpoint anonymously; the endpoint
/// answers 401; `http_up` goes to 0 and the operator is paged for a service that is fine. So core
/// withholds an authenticated URL check from any pool with no live poller advertising this, and
/// records a monitoring gap instead — which is the whole point of the rolling-upgrade contract:
/// upgrading pollers must not require the operator to notice.
pub const CAP_HTTP_AUTH: &str = "http-auth";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can read a URL check's
/// response body and apply a keyword rule to it ([`HttpCheck::body_match`], ADR-047 Inc.2).
///
/// The failure mode is the *inverse* of [`CAP_HTTP_AUTH`]'s and worse. A poller that does not
/// understand `body_match` drops the field, never reads the body, and reports `http_up = 1` — which
/// is byte-identical to "the content rule passed". The operator configured a check for the page
/// that returns 200 while saying `Database unavailable`, and gets a green dashboard for exactly the
/// outage they were guarding against. So core withholds such a monitor from a poller that has not
/// claimed this, producing a visible gap instead of an invisible false OK.
///
/// Separate from [`CAP_HTTP_AUTH`] because the two are independent: a monitor may carry either,
/// both, or neither, and a fleet mid-upgrade can advertise one without the other.
pub const CAP_HTTP_BODY: &str = "http-body";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can replace itself on
/// command: a site updater is deployed beside it and it has seen that updater's heartbeat (ADR-051).
///
/// Declared, never inferred, and the reason is the same one that made `allow_bundle` a declaration
/// in ADR-050 — the side holding the Docker socket is the side that knows whether it exists. Core
/// could guess from a remote poller's address or its pool and would be wrong in both directions: a
/// site that deliberately left the sidecar commented out looks identical on the bus to one that
/// enabled it. Absence therefore means "cannot", so the worst a missing claim costs is a poller that
/// keeps being listed as needing a hand — never a command sent into a container that cannot act on
/// it, and never a version skew nobody was told about.
pub const CAP_SELF_UPGRADE: &str = "self-upgrade";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it carries its site
/// updater's status on the beat — [`HeartbeatMsg::upgrade`] (ADR-051 Inc.5).
///
/// A claim about the **build**, not about the site, and that is the difference from
/// [`CAP_SELF_UPGRADE`] right beside it: this says "if there is a status file, this poller relays
/// it", so it is unconditional the way [`CAP_RAW_CAPTURE`] is. Core only ever asks it of pollers
/// that have already claimed `CAP_SELF_UPGRADE`, so one with no sidecar claiming it costs nothing.
///
/// It exists because the capability list was byte-identical across v0.3.2 and v0.3.3 while the
/// behaviour changed underneath it. Inc.4 made core wait for a site to say it had the image instead
/// of sleeping out a fifteen-minute budget — but a build that reports nothing and a build that has
/// not reported *yet* look the same on the bus, so core spent the whole budget on both. Measured on
/// a lab remote site, 2026-08-27: the site's prefetch succeeded in **six seconds** and core applied
/// **870 seconds** later.
///
/// Absence therefore means "no report is coming", and core stops waiting for one — **unless** the
/// pool would go dark, where the blind wait is the only remaining stand-in for pulling before the
/// outage rather than during it (ADR-051 decision 13).
///
/// ⚠️ **A site's first self-upgrade cannot benefit from this.** The poller being replaced is by
/// definition the older build, so it neither reports nor claims this. What the claim buys on that
/// first run is that core reads the silence correctly instead of reading it as "not yet".
pub const CAP_UPGRADE_REPORT: &str = "upgrade-report";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when the site updater beside it
/// has declared that an apply will not damage this site (ADR-051 Inc.7).
///
/// **The claim is relayed, not made.** Every other conditional capability here is something the
/// poller knows about itself; this one is a fact about a *sibling container* whose script does not
/// live in any image — it is written inline in `docker-compose.poller.yml`, so it is whatever
/// composition the site has on disk. The poller only carries what that script wrote into
/// [`SITE_PREPARED_FIELD`].
///
/// That indirection is the point. The hazard it reports is decision 20's: an updater that addresses
/// its deployment directory by a container-local path makes `docker compose` resolve the poller's
/// relative certificate bind against the wrong root, and Docker creates the missing source as an
/// **empty directory** rather than failing. The replacement poller starts, finds no CA, never
/// reaches the bus — and `up -d` exits 0, so both the site and core report success. Measured on
/// a lab remote site, 2026-08-27.
///
/// **Why not read [`CAP_UPGRADE_REPORT`] for this instead** — it was the obvious candidate, since
/// the fix and that token shipped in one commit, so a build predating one predates the other. It is
/// wrong by one step: that token is claimed by the poller *binary*, and the hazard lives in the
/// *composition*. A site told to run `docker compose up -d` pulls a new poller (the service is
/// `pull_policy: always` on a floating tag) while leaving the updater untouched, because its
/// definition did not change — so the token appears while the hazard remains. The advice in every
/// release note to date produces exactly that state.
///
/// Absence therefore means "this site has not said it is safe", which covers a site that never
/// heard of the field, one whose updater is a build behind, and one that is simply not running the
/// sidecar. All three deserve the same warning, and none of them may read as safe: the only error
/// this must never make is the reassuring one.
pub const CAP_SITE_PREPARED: &str = "site-prepared";

/// The field a site updater writes into its `current.json` to claim [`CAP_SITE_PREPARED`].
///
/// Named here rather than in the poller because it is one half of a pair that must agree across a
/// language boundary — this crate holds the token, the site's composition holds the literal, and
/// `yagra-core`'s composition scan reads *this* constant so the two cannot drift apart silently.
pub const SITE_PREPARED_FIELD: &str = "prepared";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can answer a
/// [`PollerLogRequest`] with its own on-disk log (ADR-045 Inc.4).
///
/// Conditional, like [`CAP_SELF_UPGRADE`] and unlike the four unconditional ones: a poller writes
/// log files only when `YAGRA_LOG_DIR` is set, and asking one that has none produces an empty reply
/// indistinguishable from a poller that is not listening. Core reads absence as "will not answer"
/// and says so in the bundle's omissions **naming the poller**, which is the whole difference
/// between "this site sent nothing" and "there was nothing to send".
pub const CAP_LOG_SHIP: &str = "log-ship";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can answer a
/// [`DeviceReadRequest`] (ADR-297 stage 4).
///
/// Core asks only a poller that claims it. A poller from before it does not subscribe, so the
/// person asking would wait for an answer that cannot come; without the token they are told at once
/// that the poller has to be updated.
pub const CAP_DEVICE_READ: &str = "device-read";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it carries a config-backup
/// relay (ADR-210 stage 5 decision 45): it answers a [`RelayFrame`] that opens a session by
/// connecting to the device and passing its bytes both ways.
///
/// Core asks only a poller that claims it. Every device's configuration is fetched through the
/// poller assigned to it, so a node whose poller predates this is not fetched at all, and the
/// screen says why rather than counting the silence as a failed login.
pub const CAP_CONFIG_RELAY: &str = "config-relay";

/// Claimed **instead of** [`CAP_CONFIG_RELAY`] while the broker refuses this poller its relay
/// subscription (ADR-210 stage 5 decision 52): the build carries the relay, and the bus will not
/// let it hear. Core says so on the node rather than "too old" or "no poller", because the fix is
/// on the bus — its allow-list is older than the poller.
pub const CAP_CONFIG_RELAY_REFUSED: &str = "config-relay-refused";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it honours a
/// [`DiscoveryCancel`] (ADR-068 Increment 2).
///
/// Unlike every other capability here, core **cannot use this to withhold anything** — a sweep is
/// queue-delivered, so core does not know which poller will run it and cannot check that one's
/// claim before publishing. The token buys exactly one thing: telling the operator, *before* they
/// press stop, whether every poller that might be running the sweep understands the command. So it
/// answers "will this work?" and never "should I send it?".
///
/// ⚠️ **It is an approximation and the API field is named for that** (`poller_supports_cancel`, not
/// `will_stop`). For a sweep on the global subject it is the answer across every live poller, and
/// even for a pool-scoped one it says the pool can stop sweeps — not that the poller holding *this*
/// sweep will. The unambiguous signal is the poller's own terminal result carrying
/// [`DiscoveryResult::cancelled`].
pub const CAP_DISCOVERY_CANCEL: &str = "discovery-cancel";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when core — not the poller's own
/// environment — decides which pool it serves (ADR-107 Inc.2).
///
/// A poller that claims it reads [`WorkingSetSnapshot::pool`], re-subscribes its three pool-derived
/// subjects, and forces a NATS reconnect so Auth Callout re-mints its credential for the new pool.
///
/// 🚨 **Core must refuse to move a poller that does not claim it, and the refusal is the point.**
/// Moving one anyway half-works in the worst possible way: the working set arrives on
/// `yagra.poller.assign.{id}`, which carries no pool token, so the poller *does* start polling the
/// new pool's nodes and every screen reads correct — while `poll_now` and discovery sweeps keep
/// going to `yagra.jobs.{old}` / `yagra.discovery.jobs.{old}`, where nobody is listening any more
/// and plain NATS discards them. **No error is produced anywhere.**
///
/// ⚠️ Every poller predating this release is such a poller, so immediately after upgrading core
/// nothing can be moved until the pollers are upgraded too. The UI has to say that; "the drag did
/// nothing" is the failure mode if it does not.
pub const CAP_POOL_FOLLOW: &str = "pool-follow";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can run the Meraki
/// **switch-port** collect tier (`MerakiTier::SwitchPorts`, ADR-167 decision 9).
///
/// 🚨 **Core withholds the tier from a pool unless every live poller in it claims this**, and the
/// reason is worse than a missed reading. A Meraki collect is queue-delivered, and a poller from
/// before the tier cannot decode a [`PollJob`] naming it — it drops the whole job. Core holds one
/// collect in flight per organization, so the dropped job keeps that organization's flight taken
/// for the full lease: its **availability** collects, the only ones that say whether a device is
/// up, wait five minutes behind a job nobody will ever answer, over and over.
///
/// ⚠️ Like [`CAP_DISCOVERY_CANCEL`] it is asked of the whole pool (`Coordinator::pollers_support`),
/// because core cannot know which member will take the job. A pool with no live poller does not
/// support it either — nothing would answer — and the tier is simply not offered, never counted as
/// failing.
pub const CAP_MERAKI_SWITCH_PORTS: &str = "meraki-switch-ports";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can run the Meraki
/// **wireless** collect tier (`MerakiTier::Wireless`, ADR-168 decision 7).
///
/// 🚨 Asked of the whole pool for the reason [`CAP_MERAKI_SWITCH_PORTS`] gives: a poller from before
/// the tier drops the job, and the collect lane it took then waits out the whole lease behind a job
/// nobody will answer.
pub const CAP_MERAKI_WIRELESS: &str = "meraki-wireless";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can run
/// [`CheckSpec::CloudCollect`] for Juniper Mist (ADR-299). One token per service, because a poller
/// from before a service cannot decode a job naming it.
///
/// 🚨 Asked of the whole pool for the reason [`CAP_MERAKI_SWITCH_PORTS`] gives.
pub const CAP_CLOUD_COLLECT_MIST: &str = "cloud-collect-mist";

/// Capability token a poller advertises in [`HeartbeatMsg::caps`] when it can put a collect's list
/// back together from [`CollectPart`]s (ADR-299 Inc.1). Core sends parts to one such poller by name,
/// so it is asked of that poller and not of the whole pool.
pub const CAP_COLLECT_PARTS: &str = "collect-parts";

/// The capability a poller needs to collect from `provider`.
#[must_use]
pub const fn cloud_collect_cap(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::Mist => CAP_CLOUD_COLLECT_MIST,
    }
}

/// W3C trace-context carrier (`traceparent`/`tracestate`) propagated across the bus so one poll is
/// a single distributed trace (yagra-telemetry). An opaque `String`→`String` header bag: the bus
/// contract carries it **without depending on OpenTelemetry**, and it serializes to nothing when
/// empty (tracing export off, or an N-1 producer), preserving N/N-1 compatibility (ADR-017).
pub type TraceContext = std::collections::HashMap<String, String>;

/// A unit of polling work core dispatches to a poller.
///
/// Carries everything the poller needs to execute (target, check spec, interval) so
/// the poller stays stateless. Credentials are delivered by reference here; core
/// resolves/inlines the decrypted secret over the TLS bus at send time (ADR-018/020) —
/// the skeleton's ICMP path needs none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollJob {
    /// Unique id of this job (correlates the result).
    pub job_id: Uuid,
    /// Node being polled.
    pub node_id: NodeId,
    /// Address to poll (IPv4 or IPv6).
    pub target: IpAddr,
    /// What to do.
    pub check: CheckSpec,
    /// Desired polling interval, in seconds (jitter applied by the scheduler).
    pub interval_secs: u32,
    /// Reference to a credential in the credential store, if the check needs one.
    #[serde(default)]
    pub credential_ref: Option<Uuid>,
    /// Ask the poller to also fetch `sysDescr.0` on this poll so core can classify the device's
    /// maker/model (set by core only while a node's vendor is still blank). Honoured for the
    /// scalar SNMP checks. Defaulted for N-1 compatibility (ADR-017): an older poller ignores it
    /// and simply never probes identity.
    ///
    /// ⚠️ **"Probe" is not how much is read** (ADR-138 Increments 6 and 7). A current poller answers
    /// this with `sysDescr` and `sysObjectID` only between full reads, and reads the version,
    /// patch and serial on first sight, hourly, and on a poll now (`worker/identity.rs`). A poller
    /// older than Increment 6 still answers every poll with the full read.
    #[serde(default)]
    pub probe_identity: bool,
    /// An operator asked for this poll — "poll now" (ADR-149). The poller then reads, on this job,
    /// what it otherwise reads on its own hourly cadence: a node's identity and a vendor table's row
    /// names. Set by core on the jobs `poll_now` publishes and nowhere else. Omitted from the wire
    /// while false, so a scheduled job's bytes are unchanged; an N-1 poller ignores it and keeps its
    /// hourly cadence (ADR-017).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_demand: bool,
    /// W3C trace context of the core-side dispatch span, so the poller's poll span joins the same
    /// distributed trace (yagra-telemetry). Empty (and omitted from the wire) when tracing export
    /// is off — zero steady-state cost; an N-1 poller ignores it (ADR-017). Working-set jobs the
    /// poller mints locally carry none (that trace is poller-rooted); only core-dispatched jobs
    /// (legacy per-job / "poll now") set it.
    #[serde(default, skip_serializing_if = "TraceContext::is_empty")]
    pub trace_context: TraceContext,
}

impl PollJob {
    /// The one place a [`PollJob`] literal is written (ADR-084).
    ///
    /// Every named constructor below delegates here. Before that they each spelled out all
    /// eight fields, so adding a ninth meant nineteen edits that no compiler compared with one
    /// another — and the two non-obvious defaults (`credential_ref: None`, `probe_identity:
    /// false`) were repeated nineteen times with nothing saying they had to agree. The callers
    /// that need a different value set it on the returned job, which is what the scheduler
    /// already does for `probe_identity`.
    ///
    /// **The named constructors were kept rather than replaced by this one.** Folding the call
    /// sites onto `for_spec` would have made `PollJob::snmp_mau(…, check, …)` into
    /// `PollJob::for_spec(…, CheckSpec::SnmpArp(check), …)` — a spelling in which naming the
    /// wrong variant compiles. A job carrying the wrong spec does not fail; the node quietly
    /// stops being polled for that check, which is the shape of a bug this repo has already
    /// shipped twice. The name is the type check, so the names stay.
    #[must_use]
    pub fn for_spec(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: CheckSpec,
        interval_secs: u32,
    ) -> Self {
        Self {
            job_id,
            node_id,
            target,
            check,
            interval_secs,
            credential_ref: None,
            probe_identity: false,
            on_demand: false,
            trace_context: TraceContext::new(),
        }
    }
    /// A new ICMP poll job for `node` at `target`.
    #[must_use]
    pub fn icmp(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: IcmpCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::Icmp(check),
            interval_secs,
        )
    }

    /// A new SNMP v2c poll job for `node` at `target`.
    #[must_use]
    pub fn snmp(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::Snmp(check),
            interval_secs,
        )
    }

    /// A new SNMP v3 poll job for `node` at `target`.
    #[must_use]
    pub fn snmp_v3(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3Check,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3(check),
            interval_secs,
        )
    }

    /// A new SNMP v2c table-walk poll job for `node` at `target`.
    #[must_use]
    pub fn snmp_table(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpTableCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpTable(check),
            interval_secs,
        )
    }

    /// A new SNMP v3 (USM) table-walk poll job for `node` at `target` — the v3 analogue of
    /// [`PollJob::snmp_table`].
    #[must_use]
    pub fn snmp_v3_table(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3TableCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Table(check),
            interval_secs,
        )
    }

    /// A new HTTP/HTTPS URL-monitor poll job for `node`. The real request target is the
    /// `check.url`; `target` carries the node's management IP (display / optional ICMP).
    #[must_use]
    pub fn http(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: HttpCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::Http(check),
            interval_secs,
        )
    }

    /// A new DNS name-resolution poll job for `node` (ADR-033). The real target is the resolver in
    /// `check` (or the poller's system resolver when it names none); `target` carries the node's
    /// display address, which for a DNS monitor is never pinged.
    #[must_use]
    pub fn dns(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: DnsCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::Dns(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c CDP/LLDP neighbour-walk job (ADR-038).
    #[must_use]
    pub fn snmp_neighbors(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpNeighborCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpNeighbors(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c optical-transceiver probe job (ADR-062).
    #[must_use]
    pub fn snmp_optical(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpOpticalCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpOptical(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) optical-transceiver probe job (ADR-062).
    #[must_use]
    pub fn snmp_v3_optical(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3OpticalCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Optical(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c media-type walk job (ADR-063 Inc.2).
    #[must_use]
    pub fn snmp_mau(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpMauCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpMau(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) media-type walk job (ADR-063 Inc.2).
    #[must_use]
    pub fn snmp_v3_mau(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3MauCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Mau(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) CDP/LLDP neighbour-walk job (ADR-038).
    #[must_use]
    pub fn snmp_v3_neighbors(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3NeighborCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Neighbors(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c interface-address walk job (ADR-043).
    #[must_use]
    pub fn snmp_l3(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpL3Check,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpL3(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) interface-address walk job (ADR-043).
    #[must_use]
    pub fn snmp_v3_l3(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3L3Check,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3L3(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c port VLAN walk job (ADR-201).
    #[must_use]
    pub fn snmp_vlans(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpVlanCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpVlans(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) port VLAN walk job (ADR-201).
    #[must_use]
    pub fn snmp_v3_vlans(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3VlanCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Vlans(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c MAC address table walk job (ADR-303).
    #[must_use]
    pub fn snmp_fdb(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpFdbCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpFdb(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) MAC address table walk job (ADR-303).
    #[must_use]
    pub fn snmp_v3_fdb(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3FdbCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Fdb(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c ARP / IPv6-neighbour walk job (ADR-043 Increment 3).
    #[must_use]
    pub fn snmp_arp(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpArpCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpArp(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) ARP / IPv6-neighbour walk job (ADR-043 Increment 3).
    #[must_use]
    pub fn snmp_v3_arp(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3ArpCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Arp(check),
            interval_secs,
        )
    }

    /// Build an SNMP v2c routing-adjacency job (ADR-043 Increment 4).
    #[must_use]
    pub fn snmp_routing(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpRoutingCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpRouting(check),
            interval_secs,
        )
    }

    /// Build an SNMP v3 (USM) routing-adjacency job (ADR-043 Increment 4).
    #[must_use]
    pub fn snmp_v3_routing(
        job_id: Uuid,
        node_id: NodeId,
        target: IpAddr,
        check: SnmpV3RoutingCheck,
        interval_secs: u32,
    ) -> Self {
        Self::for_spec(
            job_id,
            node_id,
            target,
            CheckSpec::SnmpV3Routing(check),
            interval_secs,
        )
    }

    /// A new Meraki org-scoped collector job. Unlike the per-node checks above, one collect job
    /// pages the org-bulk Dashboard endpoints for a whole organization and fans the result out to
    /// many nodes (the poller emits one [`PollResult`] per device). `node_id`/`target` are
    /// therefore sentinels: `node_id` carries the internal org handle (correlation / collect-lane
    /// clear) and `target` is unspecified (the collector resolves `check.base_url`).
    #[must_use]
    pub fn meraki_collect(job_id: Uuid, check: MerakiCollectCheck, interval_secs: u32) -> Self {
        let org_handle = NodeId::from(check.meraki_org_uuid);
        Self {
            job_id,
            node_id: org_handle,
            target: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            check: CheckSpec::MerakiCollect(check),
            interval_secs,
            credential_ref: None,
            probe_identity: false,
            on_demand: false,
            trace_context: TraceContext::new(),
        }
    }

    /// Ask a cloud service about a whole organization's devices (ADR-299). `node_id` and `target`
    /// are sentinels, as in [`Self::meraki_collect`].
    #[must_use]
    pub fn cloud_collect(job_id: Uuid, check: CloudCollectCheck, interval_secs: u32) -> Self {
        Self {
            job_id,
            node_id: NodeId::from(check.org),
            target: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            check: CheckSpec::CloudCollect(check),
            interval_secs,
            credential_ref: None,
            probe_identity: false,
            on_demand: false,
            trace_context: TraceContext::new(),
        }
    }
}

// ── Distributed poller pool (ADR-009/020) — working-set distribution ────────────────
//
// Instead of core publishing every individual [`PollJob`] on every tick, core hands each
// poller a *working set* — the set of polling specs it owns — as a full snapshot plus
// incremental deltas, and the poller schedules them locally (ADR-020). This cuts steady-state
// bus traffic and keeps polling running through a WAN blip. The messages below are the wire
// contract for that; they follow the same conventions as the rest of this file
// (`#[serde(default)]` on optional fields, no `deny_unknown_fields`), so they stay N/N-1
// tolerant during a rolling upgrade (ADR-017).

/// One polling work item as it lives in a poller's working set: a [`PollJob`] **without** its
/// per-dispatch `job_id` (ADR-020). Core distributes reusable specs; the poller stamps a fresh
/// `job_id` each time it schedules one locally, so the same spec produces correlatable results
/// poll after poll without core re-sending it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    /// Node being polled.
    pub node_id: NodeId,
    /// Address to poll (IPv4 or IPv6).
    pub target: IpAddr,
    /// What to do.
    pub check: CheckSpec,
    /// Desired polling interval, in seconds (the poller's local scheduler applies jitter).
    pub interval_secs: u32,
    /// Ask the poller to also probe `sysDescr.0` on this poll (mirrors [`PollJob::probe_identity`]).
    /// Defaulted for N-1 compatibility (ADR-017).
    #[serde(default)]
    pub probe_identity: bool,
}

impl JobSpec {
    /// Strip a [`PollJob`] down to its reusable working-set spec, dropping the per-dispatch
    /// identity (`job_id`, `credential_ref`).
    #[must_use]
    pub fn from_job(job: &PollJob) -> Self {
        Self {
            node_id: job.node_id,
            target: job.target,
            check: job.check.clone(),
            interval_secs: job.interval_secs,
            probe_identity: job.probe_identity,
        }
    }

    /// Re-hydrate a dispatchable [`PollJob`] from this spec, stamping the given `job_id`.
    /// Credentials are resolved/inlined by core separately, so `credential_ref` is left
    /// `None` here.
    #[must_use]
    pub fn to_job(&self, job_id: Uuid) -> PollJob {
        PollJob {
            job_id,
            node_id: self.node_id,
            target: self.target,
            check: self.check.clone(),
            interval_secs: self.interval_secs,
            credential_ref: None,
            probe_identity: self.probe_identity,
            // A working-set job is the schedule's, never an operator's (ADR-149).
            on_demand: false,
            // A locally-minted working-set job is the root of its own trace (no core dispatch span
            // to inherit) — the result-side context still links it to core's ingest span.
            trace_context: TraceContext::new(),
        }
    }
}

/// All of one node's working-set specs — the granularity of both snapshot and delta, so core
/// can add, replace, or drop a node's polling as a unit (ADR-020).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeJobs {
    /// The node these specs belong to.
    pub node_id: NodeId,
    /// Every polling spec core wants this poller to run for the node. Decoded **per element**
    /// (see [`de_lenient_specs`]) so one spec this binary can't understand never costs us the
    /// whole message.
    #[serde(deserialize_with = "de_lenient_specs")]
    pub specs: Vec<JobSpec>,
}

/// Deserialize a node's specs, **dropping any element this binary can't decode** instead of
/// failing the whole message.
///
/// This is what makes adding a [`CheckSpec`] variant safe during a rolling upgrade. A [`SyncMsg`]
/// is decoded whole, so without this a single unknown `check.kind` inside one snapshot chunk
/// would fail that entire chunk — the poller would then see a `seq` gap, request a resync, receive
/// the very same chunk again, and loop forever, stalling **all** of its polling rather than just
/// the one spec it didn't understand. Per-element decoding degrades gracefully instead: the poller
/// runs everything it understands and simply doesn't poll what it doesn't.
///
/// The JSON wire form is unchanged — this is purely deserialization tolerance, so it is N/N-1 safe
/// on its own and is meant to ship *before* any new `CheckSpec` variant does (ADR-017).
fn de_lenient_specs<'de, D>(deserializer: D) -> Result<Vec<JobSpec>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let total = raw.len();
    let specs: Vec<JobSpec> = raw
        .into_iter()
        .filter_map(|v| serde_json::from_value::<JobSpec>(v).ok())
        .collect();
    if specs.len() < total {
        // Expected only when a newer core talks to an older poller mid-rollout; the fix is to
        // finish upgrading the pollers, so say that rather than just reporting a count.
        tracing::warn!(
            dropped = total - specs.len(),
            total,
            "skipped working-set specs this binary cannot decode — upgrade this poller"
        );
    }
    Ok(specs)
}

/// How many nodes core packs into one snapshot chunk. Sized so a chunk of representative
/// table-walk specs stays well under NATS's 1 MB message cap (ADR-020) — see the chunk-size
/// bound test.
pub const SNAPSHOT_CHUNK_NODES: usize = 100;

/// A working-set sync addressed to one poller on its assignment subject
/// (`yagra.poller.assign.{id}`). Because that single subject preserves order, the poller can use
/// `seq` to gate deltas and detect gaps (ADR-020). Tagged so a new variant never breaks an older
/// poller — an unknown tag is skipped by the poller's malformed-message handling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncMsg {
    /// One chunk of a full working-set snapshot; the poller assembles all chunks of a snapshot
    /// and replaces its whole set with their union.
    SnapshotChunk(WorkingSetSnapshot),
    /// An incremental change (upserts/removes) that must apply at `seq = last_seq + 1`.
    Delta(WorkingSetDelta),
}

/// One chunk of a full working-set snapshot for a poller. A snapshot is `chunk_total` chunks that
/// share one `(epoch, seq)`; the poller reassembles them and replaces its whole set. `epoch`
/// identifies the core process (it bumps on restart) and `seq` is the poller's monotonic stream
/// counter, so the poller can tell a stale/racing snapshot from the current one (ADR-020).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkingSetSnapshot {
    /// The poller this snapshot is addressed to (sanitized id).
    pub poller_id: String,
    /// Core-process epoch — a change forces the poller to resync.
    pub epoch: Uuid,
    /// The monotonic per-poller stream sequence this snapshot establishes.
    pub seq: u64,
    /// 0-based index of this chunk within the snapshot.
    pub chunk_index: u32,
    /// Total number of chunks in this snapshot.
    pub chunk_total: u32,
    /// The nodes (with their specs) carried by this chunk.
    pub nodes: Vec<NodeJobs>,
    /// Total nodes across the whole snapshot (all chunks) — a hint for the poller/UI. Defaulted
    /// for N-1 compatibility (ADR-017).
    #[serde(default)]
    pub total_nodes: u32,
    /// The pool core has this poller serving (ADR-107 Inc.2). `None` from an N-1 core, and from
    /// any snapshot built before pools became core's to decide — the poller then keeps whatever
    /// its own environment said, which is the pre-Inc.2 behaviour exactly.
    ///
    /// 🔑 **This rides the snapshot instead of getting its own subject, and that is the whole
    /// reason the feature is cheap.** `yagra.poller.assign.{id}` is already granted to this poller
    /// in *both* allow-lists — `yagra-authz`'s minted JWT and `nats-server.conf`'s static `poller`
    /// account — so nothing has to be added to either. A new subject family would need an entry in
    /// both, neither is a compile error, and missing either one is a silent runtime denial on
    /// exactly the deployments the other does not cover (extensibility.md §6).
    ///
    /// Sent on every snapshot rather than only on a change: core arms `needs_snapshot` when it
    /// moves a poller, so a snapshot is what a move *is*, and a poller that resyncs for any other
    /// reason (restart, epoch bump, gap) then re-learns its pool for free.
    #[serde(default)]
    pub pool: Option<String>,
}

/// An incremental working-set change for a poller, applied only when it lands exactly at the next
/// sequence (`last_seq + 1`); a gap forces a snapshot resync (ADR-020). This is also the failover
/// mechanism: when a poller dies, the reassignment of its nodes to survivors arrives as ordinary
/// upsert/remove deltas — no special-case code path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkingSetDelta {
    /// The poller this delta is addressed to (sanitized id).
    pub poller_id: String,
    /// Core-process epoch (must match the poller's current epoch, else it resyncs).
    pub epoch: Uuid,
    /// Sequence of this delta; must equal the poller's `last_seq + 1`.
    pub seq: u64,
    /// Nodes to add or replace wholesale. Defaulted so a remove-only delta omits it (ADR-017).
    #[serde(default)]
    pub upserts: Vec<NodeJobs>,
    /// Nodes to drop from the working set. Defaulted so an upsert-only delta omits it.
    #[serde(default)]
    pub removes: Vec<NodeId>,
}

/// A session-revocation notice fanned out **core→core** on [`crate::subjects::auth_revoke`]
/// (Core HA active/active, ADR-016 Increment 2a). Stateless signed session tokens are self-
/// validating, so logout / account-disable must be broadcast to every core's in-memory denylist
/// (and persisted to `auth_revocations`) to take effect. Tagged so a future variant never breaks an
/// N-1 core (unknown tag ⇒ the message is skipped). Carries only a token **hash** or a user id and
/// timestamps — never a raw token or password (security.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthRevoke {
    /// Revoke one specific signed token (server-side logout). `hash` is the SHA-256 hex of the token;
    /// `exp_unix` is the token's own expiry, after which the denylist entry self-prunes.
    Token {
        /// SHA-256 hex of the revoked token (never the token itself).
        hash: String,
        /// Unix seconds after which the entry can be dropped (the token's own `exp`).
        exp_unix: u64,
    },
    /// Revoke every token for `uid` issued at or before `cutoff_iat` — the account was disabled,
    /// demoted, password-reset, or deleted. `exp_unix` bounds how long the entry is retained (the
    /// maximum lifetime of any token that could still be in flight).
    User {
        /// The affected user's id.
        uid: Uuid,
        /// Deny tokens whose `iat` is ≤ this (Unix seconds); a fresh login after this is allowed.
        cutoff_iat: u64,
        /// Unix seconds after which the entry can be dropped.
        exp_unix: u64,
    },
}

/// How often a poller publishes a [`HeartbeatMsg`] (seconds). One shared home for the cadence so
/// the poller's beat interval (Yagra-poller) and core's liveness judgment (Yagra-core) can't drift
/// (ADR-009).
pub const HEARTBEAT_SECS: u64 = 10;

/// Seconds without a heartbeat after which core treats a poller as offline and drops it from its
/// pool's hash ring — three missed [`HEARTBEAT_SECS`] beats (ADR-009). The offline event flows to
/// survivors as ordinary working-set deltas (no special failover path).
pub const OFFLINE_AFTER_SECS: u64 = 30;

/// A poller liveness + telemetry beat, published every ~10s on [`crate::subjects::heartbeat`]
/// (ADR-009). Core's registry marks a poller offline after ~30s (3 missed beats) and rebalances
/// its nodes to survivors. The `epoch`/`last_seq` echo lets core notice a poller that is behind or
/// on a stale epoch and push it a fresh snapshot. Every telemetry field defaults so the beat stays
/// N/N-1 tolerant (ADR-017).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatMsg {
    /// Sanitized poller id (stable across restarts).
    pub poller_id: String,
    /// Pool this poller serves.
    pub pool: String,
    /// Per-process incarnation (a fresh UUID each start → lets core detect a restart).
    pub incarnation: Uuid,
    /// Poller build version (`CARGO_PKG_VERSION`).
    #[serde(default)]
    pub version: String,
    /// The epoch the poller currently holds a working set for (`None` before its first snapshot).
    #[serde(default)]
    pub epoch: Option<Uuid>,
    /// The highest sync sequence the poller has applied.
    #[serde(default)]
    pub last_seq: u64,
    /// Number of nodes in the poller's working set.
    #[serde(default)]
    pub working_set_nodes: u32,
    /// Number of specs in the poller's working set.
    #[serde(default)]
    pub working_set_specs: u32,
    /// Polls currently in flight.
    #[serde(default)]
    pub inflight: u32,
    /// Total results this poller has produced since start.
    #[serde(default)]
    pub results_total: u64,
    /// Passive-event listeners the poller has bound (e.g. `syslog:514`, `trap:162`).
    #[serde(default)]
    pub listeners: Vec<String>,
    /// Optional capabilities this poller build advertises, e.g. [`CAP_RAW_CAPTURE`]. Lets core tell
    /// "this poller cannot do X" apart from "this poller is misconfigured" during a rolling upgrade
    /// (ADR-017) instead of silently degrading — the Forwarding page surfaces the difference.
    /// Empty from an N-1 poller.
    #[serde(default)]
    pub caps: Vec<String>,
    /// The poller host's own resource sample (CPU/load/memory/disk/network) for self-observability. `None`
    /// from an N-1 poller that predates host telemetry — core then simply shows no host data for
    /// it. Core is the single writer of the resulting `yagra_host_*` series to the TSDB (remote
    /// pollers can't reach it directly), so this heartbeat field is that path.
    #[serde(default)]
    pub host: Option<HostSample>,
    /// Set on the **final** beat a poller sends, immediately before it exits on SIGTERM.
    ///
    /// Without it a shutdown is indistinguishable from a network partition, so core waits out
    /// [`OFFLINE_AFTER_SECS`] (three missed beats) before dropping the poller from its pool's hash
    /// ring. During a rolling upgrade that is up to 30 seconds in which the departing poller's
    /// nodes are assigned to something that is no longer running — and if the restart finishes
    /// inside the window, core never reassigns at all and the nodes are simply unpolled for the
    /// duration. One flag turns that into an immediate, deliberate hand-off.
    ///
    /// A field on the existing heartbeat rather than a new message on purpose: a new subject would
    /// need a matching `yagra-authz` publish grant, whose absence fails at runtime with no compile
    /// error. The poller already holds publish rights here.
    ///
    /// An N-1 poller never sets it (falling back to timeout detection) and an N-1 core ignores it,
    /// so the two upgrade in either order.
    #[serde(default)]
    pub leaving: bool,
    /// The poller's own non-loopback interface addresses — where it sits on the network (ADR-043).
    ///
    /// Core needs this to root the derived dependency graph: a node's parents are the nodes
    /// immediately before it on the path *from a poller*, so without knowing where the poller is
    /// there is no direction to derive and the graph has no roots. Every inventory node sharing a
    /// subnet with one of these addresses is an anchor — that is not a guess about which box is the
    /// first hop, it is the statement that a node on the poller's own segment has nothing upstream
    /// of it.
    ///
    /// No prefix length travels with them on purpose: containment is evaluated against each
    /// *node's* prefix, which core already stores, so the wire carries the one fact only the poller
    /// knows.
    ///
    /// ⚠️ A containerized poller reports its bridge address (`172.18.0.x`) and matches nothing. That
    /// is the common case, not the exception, which is why `pollers.anchor_node_id` exists and why
    /// an unresolved anchor blocks derived suppression outright rather than quietly producing a
    /// rootless graph. Empty from an N-1 poller — indistinguishable from "matched nothing", and
    /// both are handled the same way.
    #[serde(default)]
    pub mgmt_addrs: Vec<IpAddr>,
    /// What this poller's site updater last reported about an upgrade (ADR-051 Inc.4 decision 18).
    ///
    /// `None` from a poller with no site updater, from one that has never been asked to upgrade,
    /// and from any N-1 build. Core matches [`UpgradeReport::run_id`] against its own run, so a
    /// stale report from a previous upgrade is inert rather than misleading — which is what makes
    /// it safe to send the last one unconditionally instead of tracking whether it is current.
    ///
    /// **A field on the heartbeat rather than a message of its own, for the same reason
    /// [`HeartbeatMsg::leaving`] is one**: a new subject needs a matching grant in `yagra-authz`
    /// *and* in the static `poller` account, neither of which is a compile error and each of which
    /// covers exactly the deployments the other does not. The poller already publishes here.
    #[serde(default)]
    pub upgrade: Option<UpgradeReport>,
}

/// What a site updater is doing, or last did, about an upgrade (ADR-051 Inc.4).
///
/// **Deserializes directly from the site's `status.json`**, which is why `run_id` is spelled `id` on
/// the wire: the poller reads that file, hands the value to the heartbeat, and nothing in between
/// re-shapes it. One type instead of a private mirror plus a mapping, and the mapping is where a
/// field silently stops being carried.
///
/// Every field defaults and both enums have a catch-all, so an updater newer than this binary is
/// read as far as it makes sense and no further — never as a failed decode, which would cost the
/// whole heartbeat rather than one field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeReport {
    /// The run this describes — core's own upgrade run id, echoed back from the site.
    #[serde(rename = "id", default)]
    pub run_id: String,
    /// Which half of the upgrade it is about.
    #[serde(default)]
    pub command: UpgradeReportCommand,
    /// How that half ended, or that it is still going.
    #[serde(default)]
    pub state: UpgradeReportState,
    /// Where in the command it is (`pull`, `compose`, `verify`), for the page.
    #[serde(default)]
    pub step: String,
    /// A sentence for the operator. Site-authored, so treat it as text and never as a key.
    #[serde(default)]
    pub message: String,
}

/// Which half of an upgrade an [`UpgradeReport`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeReportCommand {
    /// Fetching the image; the poller keeps polling throughout.
    Prefetch,
    /// Recreating the container. This is the outage.
    Apply,
    /// Something this build has no name for. **The default**, so a report core cannot classify is
    /// never mistaken for a prefetch it may act on.
    #[serde(other)]
    #[default]
    Other,
}

/// How the half described by an [`UpgradeReport`] is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeReportState {
    /// Still going.
    Running,
    /// Finished, and did what it said.
    Succeeded,
    /// Finished, and did not.
    Failed,
    /// Unrecognised. **The default**, and deliberately not `Running`: an unknown state must not be
    /// something core waits out, and must not be something core treats as done either.
    #[serde(other)]
    #[default]
    Unknown,
}

/// A poller's request for a fresh full snapshot, published on [`crate::subjects::sync_request`]
/// (ADR-020). Sent at startup and whenever the poller detects a gap / epoch mismatch. This is
/// plain pub/sub, **not** request-reply, because the reply is several snapshot chunks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRequest {
    /// Sanitized id of the poller requesting the snapshot.
    pub poller_id: String,
    /// Pool the poller serves.
    pub pool: String,
    /// The poller's current incarnation.
    pub incarnation: Uuid,
}

/// Which half of an upgrade a [`PollerUpgradeMsg`] is asking for.
///
/// Split because the two have completely different costs to a site. Fetching an image over a WAN
/// link is minutes and costs no monitoring at all; recreating the container is seconds and is the
/// entire outage. Doing them as one step would make a single-poller pool dark for the download,
/// which is the case ADR-051 decision 13 exists to shrink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeStep {
    /// Fetch the release's images and stop. The poller keeps running and keeps polling.
    Prefetch,
    /// Install what is already local: recreate the containers from the target composition.
    ///
    /// The default, so a message from a producer that predates the split still means "do the
    /// upgrade" rather than silently meaning "download it and never install it" — a failure that
    /// would look exactly like success from core's side until the version never changed.
    #[default]
    Apply,
}

/// Core telling one poller to replace itself with a published release (ADR-051).
///
/// Published on [`crate::subjects::upgrade_for`] — its own subject, addressed to a single poller, so
/// a build that has never heard of it simply does not subscribe and nothing happens. That is the
/// whole N-1 story for this family: no version field, no capability check on the receiving side, no
/// way for the command to disturb the working-set stream it travels beside.
///
/// **The poller executes none of this.** It validates the fields and writes them into the hand-off
/// file its site updater reads (ADR-050's format, unchanged), because the container that holds the
/// Docker socket must never be the container that talks to the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollerUpgradeMsg {
    /// Sanitized id of the poller this is addressed to. Redundant with the subject on purpose: a
    /// poller that receives one for someone else drops it rather than acting on a routing mistake.
    pub poller_id: String,
    /// The run this belongs to — core's upgrade run id, so the site's audit trail and the central
    /// one name the same operation.
    pub run_id: String,
    /// Release tag to install, e.g. `v0.2.3`. Validated on both sides (defence in depth: the poller
    /// checks it before writing the file, and the updater checks it again before using it).
    pub tag: String,
    /// Who asked, for the site's own audit line. Empty when core cannot attribute it.
    #[serde(default)]
    pub requested_by: String,
    /// Unix seconds when core issued it.
    #[serde(default)]
    pub requested_at: i64,
    /// Fetch only, or install (see [`UpgradeStep`]).
    #[serde(default)]
    pub step: UpgradeStep,
}

/// Core asking one poller for a window of its own on-disk log (ADR-045 Inc.4).
///
/// Published on [`crate::subjects::poller_logs_for`] — its own subject family addressed to a single
/// poller, for the same reason [`PollerUpgradeMsg`] has one: a build that has never heard of it does
/// not subscribe, so the request reaches nobody rather than being mis-parsed. Core absorbs the
/// silence with a deadline and names the poller in the bundle's omissions.
///
/// **This is the half of the support bundle the disk cannot reach.** A co-located poller's log is
/// read straight off the shared volume (Inc.3); a poller at another site has its own disk, and this
/// is the only way its log crosses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollerLogRequest {
    /// Sanitized id of the poller this is addressed to. Redundant with the subject on purpose,
    /// exactly as [`PollerUpgradeMsg::poller_id`] is: a reply must never be attributed to the wrong
    /// site because of a routing mistake.
    pub poller_id: String,
    /// Correlates every [`PollerLogChunk`] of the answer. Core has one collector per request and
    /// routes replies by this.
    pub request_id: Uuid,
    /// Oldest log file to consider, as Unix seconds. Files last written before it are skipped.
    pub since_unix_s: i64,
    /// How many **raw** log bytes this poller may send in total. It stops at the cap and says so, so
    /// one verbose site cannot fill the bundle.
    pub max_bytes: u64,
}

/// One slice of a poller's answer to a [`PollerLogRequest`] (ADR-045 Inc.4).
///
/// Chunked because NATS's default maximum payload is 1 MB and an hour of a busy poller's JSON lines
/// is larger than that. The shape follows [`DiscoveryResult`]'s: a flat struct with a terminal flag
/// rather than an enum, so a field added later is ignored by an older consumer instead of failing
/// the decode.
///
/// **A refusal is also an answer.** When the poller's own secret scan matches, it sends a single
/// chunk carrying [`PollerLogChunk::refused`] and no bytes — see that field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollerLogChunk {
    /// Echoes [`PollerLogRequest::request_id`].
    pub request_id: Uuid,
    /// Which poller this is from. Core carries it into the archive path, so a bundle from a fleet
    /// says which site each file came from.
    pub poller_id: String,
    /// Position in this reply, from 0. Core reassembles in this order and reports a gap rather than
    /// silently concatenating out of order.
    pub seq: u32,
    /// Set on the final chunk of the reply, including a refusal or an empty answer. Core stops
    /// waiting for this poller when it arrives.
    pub last: bool,
    /// The log file this slice belongs to, e.g. `yagra-poller-edge-1.2026-08-16-10.log`. Empty on a
    /// terminal marker that carries no bytes.
    #[serde(default)]
    pub name: String,
    /// This slice of `name`, base64-encoded ([`encode_raw`]). Base64 rather than a `String` because
    /// a chunk boundary falls at an arbitrary byte offset and would otherwise split a multi-byte
    /// character; the bytes are reassembled before anyone reads them as text.
    #[serde(default)]
    pub bytes: String,
    /// Why this poller sent nothing, when it chose not to.
    ///
    /// Names the **rule**, never the value — the same contract as
    /// [`crate::messages`]'s peers and as core's own redaction refusal, because this string is
    /// logged and then written into the bundle a human reviews. The poller refuses rather than
    /// redacts for the reason ADR-045 decision 4 gives: redacting assumes the pattern set is complete.
    #[serde(default)]
    pub refused: Option<String>,
    /// Set on a chunk that stands for a file the poller left out: the rule its scan matched. The
    /// chunk carries that file's `name` and no bytes, and the poller's other files still follow
    /// (ADR-297 decision 2).
    ///
    /// An N-1 core ignores the field and sees an empty slice, so it carries the other files and
    /// does not say this one is missing. When every file is left out the poller also sends
    /// [`Self::refused`], which that core does report.
    #[serde(default)]
    pub withheld: Option<String>,
}

impl PollerLogChunk {
    /// Decode [`Self::bytes`] back to the slice the poller read. `None` when the field is not valid
    /// base64 — a corrupt chunk drops that slice rather than taking down the collector, the same
    /// reaction [`EventMsg::raw_bytes`] has.
    #[must_use]
    pub fn slice(&self) -> Option<Vec<u8>> {
        if self.bytes.is_empty() {
            return Some(Vec::new());
        }
        data_encoding::BASE64.decode(self.bytes.as_bytes()).ok()
    }
}

/// Core asks the poller a node is assigned to for what the device answers over SNMP, to make a
/// device support request (ADR-297 stage 4). Published on
/// [`crate::subjects::device_read_for`], for the reason [`PollerLogRequest`] has a subject of its
/// own.
///
/// **It carries no credential and no address.** The poller already polls the device; it looks the
/// node up in its own working set and refuses one it does not hold.
///
/// A poller reads one device at a time and the newest request wins: core makes one file at a time,
/// so an older one has nobody waiting for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceReadRequest {
    /// Sanitized id of the poller this is addressed to, redundant with the subject like
    /// [`PollerLogRequest::poller_id`].
    pub poller_id: String,
    pub request_id: Uuid,
    pub node_id: NodeId,
    /// Stop this read instead of starting it.
    #[serde(default)]
    pub cancel: bool,
    /// Read every maker's range and the whole standard tree, not only the parts a device is
    /// normally described by.
    #[serde(default)]
    pub wide: bool,
}

/// One step of the answer to a [`DeviceReadRequest`]: how far the read is, then the rows.
///
/// A flat struct with a terminal flag, for the reason [`PollerLogChunk`] is one. **The rows are
/// already safe to carry when they are sent:** the poller leaves out every row holding a credential
/// it polls with and replaces names, addresses and serial numbers before the first of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceReadChunk {
    pub request_id: Uuid,
    pub poller_id: String,
    /// Position among the chunks that carry rows, from 0. A progress message repeats the next one.
    #[serde(default)]
    pub seq: u32,
    /// Nothing follows.
    #[serde(default)]
    pub last: bool,
    /// Rows read so far.
    #[serde(default)]
    pub rows_read: u32,
    /// Whole lines of the recording: `oid|type|value`, the format a simulated agent (snmpsim)
    /// serves. ASCII. Empty on a progress message.
    #[serde(default)]
    pub lines: String,
    /// Why nothing is sent. Terminal.
    #[serde(default)]
    pub refused: Option<DeviceReadRefusal>,
    /// Why the read ended early. On the last chunk only.
    #[serde(default)]
    pub stopped: Option<DeviceReadStop>,
    /// How many rows were left out for holding a secret. On the last chunk only.
    #[serde(default)]
    pub left_out: u32,
}

/// Why a poller read nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceReadRefusal {
    /// The node is not in its working set.
    NotAssigned,
    /// The node is not polled over SNMP.
    NoSnmp,
    /// The device did not answer.
    NoAnswer,
    /// The device answered, and refused the credential.
    Rejected,
    /// A reason this build does not know.
    #[serde(other)]
    Other,
}

/// Why a read ended before the device had been read through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceReadStop {
    /// The row limit.
    Rows,
    /// The time limit.
    Time,
    /// The device stopped answering, or did not answer for part of its tree.
    Silent,
    /// A reason this build does not know.
    #[serde(other)]
    Other,
}

/// Where a config-backup relay session connects (ADR-210 stage 5 decision 46). Carried only by the
/// frame that opens a session.
///
/// The poller does not take this on trust: it connects only when `node_id` is in its own working
/// set at exactly `target`, and only to [`RELAY_PORTS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTarget {
    pub node_id: NodeId,
    pub target: IpAddr,
    pub port: u16,
}

/// The device ports a relay session may connect to: SSH and telnet.
pub const RELAY_PORTS: [u16; 2] = [22, 23];

/// The most raw bytes one [`RelayFrame`] carries. Base64 makes it a third larger, which stays far
/// below the bus's 1 MiB payload limit.
pub const RELAY_CHUNK_BYTES: usize = 48 * 1024;

/// How long a relay waits for the device to accept the connection (ADR-210 stage 5 decision 49).
/// Core waits a little longer for the poller's answer, so a refusal arrives before core gives up.
pub const RELAY_CONNECT_SECS: u64 = 10;
/// A relay session in which nothing moves for this long is ended by either side.
pub const RELAY_IDLE_SECS: u64 = 120;
/// No relay session lasts longer than this, whatever moves.
pub const RELAY_MAX_SECS: u64 = 600;
/// No relay session carries more than this many bytes, in both directions together.
pub const RELAY_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// One step of a config-backup relay session (ADR-210 stage 5 decision 45): the bundled oxidized
/// connects to core, and core carries the byte stream to the poller assigned to the device, which
/// connects to it. The same shape travels both ways, told apart by its subject:
/// [`crate::subjects::relay_for`] towards one poller, [`crate::subjects::relay_reply`] back.
///
/// A flat struct with optional parts rather than an enum, like [`PollerLogChunk`], so a field added
/// later is ignored by an older reader instead of failing the decode.
///
/// - Core's first frame carries [`Self::open`]. The poller answers with its frame 0: empty when it
///   connected, [`Self::refused`] and [`Self::close`] when it did not.
/// - Each side numbers its own frames from 0 and carries bytes in [`Self::bytes`]. A frame that
///   arrives out of order ends the session: a lost slice breaks an SSH session anyway, and of a
///   telnet one would store a wrong configuration.
/// - Either side ends it with [`Self::close`].
///
/// ⚠️ The bytes are a device login session: a telnet one carries the password in the clear (an
/// SSH one is encrypted end to end between oxidized and the device). Neither side ever logs them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayFrame {
    /// Sanitized id of the poller this session runs through. Redundant with the subject on
    /// purpose, as [`PollerLogRequest::poller_id`] is.
    pub poller_id: String,
    /// One session per connection oxidized makes.
    pub session: Uuid,
    /// Position among this side's frames of the session, from 0.
    pub seq: u64,
    /// Set on core's first frame only.
    #[serde(default)]
    pub open: Option<RelayTarget>,
    /// A slice of the stream, base64-encoded ([`encode_raw`]). Empty on a frame that carries none.
    #[serde(default)]
    pub bytes: String,
    /// The sender is done; the receiver closes its side.
    #[serde(default)]
    pub close: bool,
    /// Why the poller did not connect, or why it ended the session early. Names the rule, never a
    /// value from the stream.
    #[serde(default)]
    pub refused: Option<String>,
}

impl RelayFrame {
    /// Decode [`Self::bytes`]. `None` when the field is not valid base64, which ends the session.
    #[must_use]
    pub fn slice(&self) -> Option<Vec<u8>> {
        if self.bytes.is_empty() {
            return Some(Vec::new());
        }
        data_encoding::BASE64.decode(self.bytes.as_bytes()).ok()
    }
}

/// What kind of check to run. Tagged so new protocols can be added without breaking
/// older consumers (they ignore unknown fields; an unknown *tag* is skipped by the
/// poller's malformed-message handling, so old pollers simply ignore newer check kinds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckSpec {
    /// Liveness/RTT via ICMP echo.
    Icmp(IcmpCheck),
    /// Scalar SNMP v2c GET of a set of OIDs.
    Snmp(SnmpCheck),
    /// Scalar SNMP v3 (USM) GET of a set of OIDs.
    SnmpV3(SnmpV3Check),
    /// SNMP v2c GETBULK walk of table columns (per-interface metrics + metadata).
    /// A new variant: older pollers that don't know this tag simply skip the job
    /// (the poller's malformed-message handling), preserving N-1 compatibility.
    SnmpTable(SnmpTableCheck),
    /// SNMP v3 (USM) GETBULK walk of table columns — the v3 analogue of [`CheckSpec::SnmpTable`].
    /// Like the variants around it, an older poller that doesn't know this tag simply skips the
    /// job (N-1 compatible): a v3 node just keeps getting scalars + ICMP until the poller upgrades.
    SnmpV3Table(SnmpV3TableCheck),
    /// SNMP v2c optical-transceiver (DDM/DOM) probe — receive/transmit power in dBm (ADR-062).
    ///
    /// Kept out of [`CheckSpec::SnmpTable`] because one OID does not make one metric: the
    /// vendor-neutral spelling correlates five ENTITY-SENSOR-MIB columns, and most dialects key
    /// their rows by `entPhysicalIndex`, which the poller translates to a real ifIndex before
    /// publishing so everything downstream sees an ordinary per-interface gauge.
    ///
    /// Runs at the **normal metric interval**, unlike [`CheckSpec::SnmpNeighbors`] — optical power
    /// drifts continuously with temperature and age, and it shares a chart with throughput, so a
    /// slower cadence would draw a sparser line against the same time axis for no saving worth
    /// having. The result is **observational** ([`PollResult::observational`]): a transceiver that
    /// will not answer says nothing about whether the device is up.
    SnmpOptical(SnmpOpticalCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpOptical`], following the same v2c/v3 pairing as
    /// every other SNMP check here (split by credential shape, not by walk logic).
    SnmpV3Optical(SnmpV3OpticalCheck),
    /// Read each Ethernet port's media type — `ifMauTable`, falling back to ENTITY-MIB's
    /// transceiver strings (ADR-063 Inc.2).
    ///
    /// Kept out of [`CheckSpec::SnmpTable`] for a hard technical reason, not for tidiness:
    /// `ifMauTable` is indexed by `(ifMauIfIndex, ifMauIndex)`, and the ordinary walkers fold any
    /// multi-subid tail into a hash — so the ifIndex is destroyed before the poller sees it. This
    /// check goes through the instance walker instead, the same path ADR-038's neighbour walk uses.
    ///
    /// Runs on the **slow cadence** like [`CheckSpec::SnmpNeighbors`] and unlike
    /// [`CheckSpec::SnmpOptical`]: a port's medium changes when someone swaps a module, not
    /// continuously. The result is **observational** ([`PollResult::observational`]) — a device that
    /// does not implement MAU-MIB is not unreachable, and most do not.
    SnmpMau(SnmpMauCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpMau`].
    SnmpV3Mau(SnmpV3MauCheck),
    /// HTTP/HTTPS URL-endpoint check (status/up + TLS cert expiry). Like the variants above,
    /// an older poller that doesn't know this tag simply skips the job (N-1 compatible).
    Http(HttpCheck),
    /// Cisco Meraki org-scoped collector: page one tier of Dashboard org-bulk endpoints and fan
    /// the result out to many nodes. Read-only (GET). Like the variants above, an older poller that
    /// doesn't know this tag simply skips the job (N-1 compatible).
    MerakiCollect(MerakiCollectCheck),
    /// Ask a cloud service about every monitored device of an organization, and fan the answer out
    /// to their nodes (ADR-299). Sent only to a pool whose pollers all claim
    /// [`cloud_collect_cap`].
    CloudCollect(CloudCollectCheck),
    /// DNS name-resolution check: resolve a name through one recursive resolver, following the
    /// CNAME chain so every hop is observable (ADR-033). Like the variants above, an older poller
    /// that doesn't know this tag simply skips the job (N-1 compatible) — and since
    /// [`NodeJobs::specs`] decodes per element, an unknown tag inside a working-set chunk costs
    /// only this spec rather than the whole chunk.
    Dns(DnsCheck),
    /// SNMP v2c walk of the CDP/LLDP neighbour tables (ADR-038), on its own slow cadence.
    ///
    /// Kept out of [`CheckSpec::SnmpTable`] rather than folded into it: adjacency changes on the
    /// order of months, so riding the interface-metric interval would walk `lldpRemTable` on a
    /// 48-port switch every minute for nothing — device load and rate-limit budget spent on a
    /// constant. The result is **observational** ([`PollResult::observational`]): it makes no
    /// statement about the node's reachability.
    SnmpNeighbors(SnmpNeighborCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpNeighbors`], following the
    /// `SnmpTable`/`SnmpV3Table` pairing.
    SnmpV3Neighbors(SnmpV3NeighborCheck),
    /// SNMP v2c walk of the interface-address tables (ADR-043), on the same slow cadence as the
    /// neighbour walk.
    ///
    /// This is what makes the connectivity graph derivable: two nodes with an address in the same
    /// prefix are L3-adjacent as a matter of fact, not inference. Kept off the interface-metric
    /// interval for the same reason [`CheckSpec::SnmpNeighbors`] is — addressing changes on the
    /// order of months. Deliberately *not* a routing-table walk: `ipCidrRouteTable` runs to
    /// hundreds of thousands of rows on a core router, whereas these tables have one row per
    /// interface address. The result is **observational** ([`PollResult::observational`]).
    SnmpL3(SnmpL3Check),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpL3`], following the same pairing as every other
    /// v2c/v3 pair here. Split by credential shape, not by walk logic: v2c carries a community
    /// string and v3 carries six USM fields, and folding them would mean one struct with seven
    /// mutually exclusive optional fields plus a poller that re-derives which protocol to speak.
    SnmpV3L3(SnmpV3L3Check),
    /// SNMP v2c walk of the ARP / IPv6-neighbour cache (ADR-043 Increment 3), on the slowest cadence
    /// of any check here.
    ///
    /// **The only check in ADR-043 that costs the device real work**, which is why it is the only
    /// one shipped disabled by default: `ipNetToPhysicalTable` is thousands of rows on a campus
    /// distribution switch, where `ipAddrTable` is tens. `max_rows` bounds it *inside* the paging
    /// loop rather than after collection. The result is **observational**
    /// ([`PollResult::observational`]) — an ARP walk says nothing about whether the device is up.
    SnmpArp(SnmpArpCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpArp`], following the same pairing as every other
    /// v2c/v3 pair here.
    SnmpV3Arp(SnmpV3ArpCheck),
    /// SNMP v2c collection of routing adjacency (ADR-043 Increment 4): the links that share no
    /// subnet, and therefore the ones Increment 1's derivation structurally cannot see.
    ///
    /// Two shapes in one check, because they answer one question and a device that speaks either
    /// speaks both on the same cadence. `columns` is walked (`bgpPeerState`, `ospfNbrState` — both
    /// indexed by the peer's address, which is why the *instance* walker is used); `route_probes`
    /// is not a walk at all but a list of pre-built subtree roots, one per destination, because
    /// `inetCidrRouteTable` runs to hundreds of thousands of rows on a core router and a bounded
    /// walk of it would return the numerically-first routes rather than the interesting ones. The
    /// result is **observational** ([`PollResult::observational`]).
    SnmpRouting(SnmpRoutingCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpRouting`], following the same pairing as every
    /// other v2c/v3 pair here.
    SnmpV3Routing(SnmpV3RoutingCheck),
    /// SNMP v2c walk of a wireless controller's AP table (ADR-064), at the node's own interval.
    ///
    /// The result is **observational** ([`PollResult::observational`]) — an AP table that will not
    /// answer says nothing about whether the controller is up — but its one sample,
    /// `wlan_ap_walk_complete`, **is** judged ([`PollResult::judge_samples`]): it runs at the node's
    /// interval, and it is the only thing that shows the AP data has stopped arriving.
    SnmpWlanAp(SnmpWlanApCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpWlanAp`].
    SnmpV3WlanAp(SnmpV3WlanApCheck),
    /// SNMP v2c walk of each switch port's mode and VLANs (ADR-201), on the slow adjacency cadence.
    ///
    /// The job names a vendor **dialect** rather than a column list: Cisco's and Huawei's tables
    /// share no OID, the poller owns which columns each dialect means (`yagra-poller/src/vlans.rs`),
    /// and core's only decision is which dialect a device gets — from its recorded vendor.
    /// The result is **observational** ([`PollResult::observational`]), and it carries a snapshot
    /// only when every column answered, so a half-read table never reads as ports losing VLANs.
    SnmpVlans(SnmpVlanCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpVlans`].
    SnmpV3Vlans(SnmpV3VlanCheck),
    /// SNMP v2c walk of a switch's MAC address table (ADR-303), off unless an operator turns it on.
    ///
    /// Names a dialect rather than columns, for [`CheckSpec::SnmpVlans`]'s reason, and one more: a
    /// Cisco read is not one walk but one per VLAN. The result is **observational**
    /// ([`PollResult::observational`]), and a read cut short sends what it got marked `truncated`.
    SnmpFdb(SnmpFdbCheck),
    /// SNMP v3 (USM) analogue of [`CheckSpec::SnmpFdb`].
    SnmpV3Fdb(SnmpV3FdbCheck),
}

impl CheckSpec {
    /// The short kind label for this spec — the vocabulary core stamps on a dispatched job, and the
    /// `kind` label the poller's phase histogram is broken out by (ADR-110).
    ///
    /// # Why here, and why core still writes its own out
    ///
    /// The poller needs the *same* words core uses, because an operator reading
    /// `yagra_poll_phase_seconds{kind="snmp_table"}` is reading the label they saw in core's
    /// `dispatch.poll_job` span. But `scheduler/assemble.rs` deliberately keeps its sixteen labels
    /// written out beside the builder that chose the variant (ADR-084 Inc.3) — returned *with* the
    /// spec so the spelling and the spec cannot drift apart. Computing them there would undo that.
    ///
    /// So the two coexist and are pinned to each other by
    /// `assemble.rs::every_job_kind_label_matches_the_spec_it_travels_with`. This method is the
    /// authority for the poller and for any surface that has a `CheckSpec` and no dispatch label.
    ///
    /// ⚠️ The four kinds core never labels — it dispatches Meraki, HTTP, DNS and the on-demand ICMP
    /// through other paths — still need a word here, because the poller sees them.
    #[must_use]
    pub const fn kind_label(&self) -> &'static str {
        match self {
            Self::Icmp(_) => "icmp",
            Self::Snmp(_) => "snmp",
            Self::SnmpV3(_) => "snmp_v3",
            Self::SnmpTable(_) => "snmp_table",
            Self::SnmpV3Table(_) => "snmp_v3_table",
            Self::SnmpOptical(_) => "snmp_optical",
            Self::SnmpV3Optical(_) => "snmp_v3_optical",
            Self::SnmpMau(_) => "snmp_mau",
            Self::SnmpV3Mau(_) => "snmp_v3_mau",
            Self::Http(_) => "http",
            Self::MerakiCollect(_) => "meraki_collect",
            Self::CloudCollect(_) => "cloud_collect",
            Self::Dns(_) => "dns",
            Self::SnmpNeighbors(_) => "snmp_neighbors",
            Self::SnmpV3Neighbors(_) => "snmp_v3_neighbors",
            Self::SnmpL3(_) => "snmp_l3",
            Self::SnmpV3L3(_) => "snmp_v3_l3",
            Self::SnmpArp(_) => "snmp_arp",
            Self::SnmpV3Arp(_) => "snmp_v3_arp",
            Self::SnmpRouting(_) => "snmp_routing",
            Self::SnmpV3Routing(_) => "snmp_v3_routing",
            Self::SnmpWlanAp(_) => "snmp_wlan_ap",
            Self::SnmpV3WlanAp(_) => "snmp_v3_wlan_ap",
            Self::SnmpVlans(_) => "snmp_vlans",
            Self::SnmpV3Vlans(_) => "snmp_v3_vlans",
            Self::SnmpFdb(_) => "snmp_fdb",
            Self::SnmpV3Fdb(_) => "snmp_v3_fdb",
        }
    }

    /// Every plaintext credential this spec carries, for a fail-closed scan that must run where the
    /// credentials are (ADR-045 Inc.4).
    ///
    /// # Why this lives on the message type
    ///
    /// The support bundle's redaction scan is built from the *literal* secret values a process can
    /// see, because a pattern set only describes leaks somebody imagined. Core's set comes from its
    /// own environment — which is why it structurally cannot cover a device's SNMP community: that
    /// value is decrypted from the credential store and inlined **here**, and only the poller holding
    /// this spec has it in plaintext. So the scan over a poller's log has to run on the poller, and
    /// the poller needs this list.
    ///
    /// Written beside the fields rather than anywhere else for the reason `extensibility.md` §1
    /// gives: the match is exhaustive, so a variant added with a new credential field will not
    /// compile until somebody decides whether it belongs here. A `_ =>` arm would make the *safe*
    /// answer the silent one — a new credential simply stops being enforced, with every test green.
    ///
    /// Returns borrowed strings and includes duplicates; the caller dedupes and applies its own
    /// length floor. **Never log the result.**
    #[must_use]
    pub fn secret_literals(&self) -> Vec<&str> {
        match self {
            // Neither carries a credential: ICMP has no authentication, and a DNS query is
            // unauthenticated by construction.
            Self::Icmp(_) | Self::Dns(_) => Vec::new(),
            Self::Snmp(c) => vec![c.community.as_str()],
            Self::SnmpTable(c) => vec![c.community.as_str()],
            Self::SnmpOptical(c) => vec![c.community.as_str()],
            Self::SnmpMau(c) => vec![c.community.as_str()],
            Self::SnmpNeighbors(c) => vec![c.community.as_str()],
            Self::SnmpL3(c) => vec![c.community.as_str()],
            Self::SnmpArp(c) => vec![c.community.as_str()],
            Self::SnmpRouting(c) => vec![c.community.as_str()],
            Self::SnmpWlanAp(c) => vec![c.community.as_str()],
            Self::SnmpVlans(c) => vec![c.community.as_str()],
            Self::SnmpFdb(c) => vec![c.community.as_str()],
            Self::SnmpV3(c) => c.auth.secret_literals(),
            Self::SnmpV3Table(c) => c.auth.secret_literals(),
            Self::SnmpV3Optical(c) => c.auth.secret_literals(),
            Self::SnmpV3Mau(c) => c.auth.secret_literals(),
            Self::SnmpV3Neighbors(c) => c.auth.secret_literals(),
            Self::SnmpV3L3(c) => c.auth.secret_literals(),
            Self::SnmpV3Arp(c) => c.auth.secret_literals(),
            Self::SnmpV3Routing(c) => c.auth.secret_literals(),
            Self::SnmpV3WlanAp(c) => c.auth.secret_literals(),
            Self::SnmpV3Vlans(c) => c.auth.secret_literals(),
            Self::SnmpV3Fdb(c) => c.auth.secret_literals(),
            Self::Http(c) => c
                .auth
                .as_ref()
                .map(yagra_common::HttpAuth::secret_literal)
                .into_iter()
                .collect(),
            Self::MerakiCollect(c) => vec![c.api_key.as_str()],
            Self::CloudCollect(c) => vec![c.token.as_str()],
        }
    }

    /// The SNMP credential this check asks the device with, if it is an SNMP check. **Plaintext.**
    #[must_use]
    pub fn snmp_credential(&self) -> Option<SnmpCredential> {
        let community = match self {
            Self::Icmp(_)
            | Self::Dns(_)
            | Self::Http(_)
            | Self::MerakiCollect(_)
            | Self::CloudCollect(_) => return None,
            Self::Snmp(c) => c.community.clone(),
            Self::SnmpTable(c) => c.community.clone(),
            Self::SnmpOptical(c) => c.community.clone(),
            Self::SnmpMau(c) => c.community.clone(),
            Self::SnmpNeighbors(c) => c.community.clone(),
            Self::SnmpL3(c) => c.community.clone(),
            Self::SnmpArp(c) => c.community.clone(),
            Self::SnmpRouting(c) => c.community.clone(),
            Self::SnmpWlanAp(c) => c.community.clone(),
            Self::SnmpVlans(c) => c.community.clone(),
            Self::SnmpFdb(c) => c.community.clone(),
            Self::SnmpV3(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Table(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Optical(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Mau(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Neighbors(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3L3(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Arp(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Routing(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3WlanAp(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Vlans(c) => return Some(SnmpCredential::V3(c.auth.clone())),
            Self::SnmpV3Fdb(c) => return Some(SnmpCredential::V3(c.auth.clone())),
        };
        Some(SnmpCredential::V2c(community))
    }
}

/// ICMP echo parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IcmpCheck {
    /// Number of echo requests to send.
    pub count: u8,
    /// Per-request timeout, in milliseconds.
    pub timeout_ms: u32,
}

impl Default for IcmpCheck {
    fn default() -> Self {
        Self {
            count: 3,
            timeout_ms: 1000,
        }
    }
}

/// DNS name-resolution check parameters (ADR-033). The real target is `resolver` (or, when that is
/// `None`, the poller container's system resolver); the enclosing [`PollJob::target`] stays the
/// node's display address, which a DNS monitor never pings. Every optional field is defaulted so an
/// N-1 core that omits it still produces a runnable check (ADR-017).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsCheck {
    /// The name to resolve, normalized by core before dispatch.
    pub name: String,
    /// Which record type the chain must reach (default `A`).
    #[serde(default)]
    pub record_type: DnsRecordType,
    /// Recursive resolver to query; `None` ⇒ the poller's system resolver.
    #[serde(default)]
    pub resolver: Option<IpAddr>,
    /// Resolver port (default 53).
    #[serde(default = "default_dns_port")]
    pub resolver_port: u16,
    /// Maximum CNAME hops before giving up (default 8).
    #[serde(default = "default_dns_max_depth")]
    pub max_depth: u8,
    /// **Total** budget for the whole chain walk, in milliseconds (default 3000).
    #[serde(default = "default_dns_timeout_ms")]
    pub timeout_ms: u32,
}

const fn default_dns_port() -> u16 {
    53
}
const fn default_dns_max_depth() -> u8 {
    8
}
const fn default_dns_timeout_ms() -> u32 {
    3000
}

/// HTTP/HTTPS URL-endpoint check parameters. The `url` is the actual request target (the
/// enclosing [`PollJob::target`] stays the node's management IP, for display / optional ICMP).
/// Auth lands later (resolved/inlined by core, ADR-018/020); the MVP probe is unauthenticated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpCheck {
    /// Full URL to probe, e.g. `https://api.example.com/health`.
    pub url: String,
    /// Request method (default `GET`).
    #[serde(default)]
    pub method: HttpMethod,
    /// Which status codes count as healthy (default: any 2xx).
    #[serde(default)]
    pub expected_status: ExpectedStatus,
    /// Verify the TLS certificate chain (default `true`).
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    /// Follow 3xx redirects (default `true`).
    #[serde(default = "default_true")]
    pub follow_redirects: bool,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_http_timeout_ms")]
    pub timeout_ms: u32,
    /// Resolved credentials to present, if the monitor is bound to one. Core decrypts and inlines
    /// this exactly as it does SNMP auth; the poller never reads a credential store.
    ///
    /// A field rather than a new [`CheckSpec`] variant, so an N-1 poller drops it rather than
    /// failing to decode the whole working-set chunk. It would then probe *unauthenticated* and
    /// read a 401 as "down", so core withholds authenticated checks from pollers that do not
    /// advertise [`CAP_HTTP_AUTH`] — see that constant.
    #[serde(default)]
    pub auth: Option<HttpAuth>,
    /// Keyword rule to apply to the response body, if the monitor has one (ADR-047 Inc.2).
    ///
    /// A field rather than a new [`CheckSpec`] variant for the same reason `auth` is one: this is a
    /// parameter of the same HTTP probe, and a variant would duplicate the seven fields above it.
    /// Gated on [`CAP_HTTP_BODY`], because an N-1 poller drops it and reports a green result it
    /// never computed.
    #[serde(default)]
    pub body_match: Option<yagra_common::BodyMatch>,
    /// Values to lift out of a JSON response body as operator-named gauges (ADR-047 Inc.3).
    ///
    /// **Not** capability-gated, unlike `body_match`: a poller that drops this records no sample,
    /// so the failure is a visibly absent series rather than a wrong reading. See
    /// `coordinator::spec_required_caps` for why withholding would be the worse trade here.
    #[serde(default)]
    pub json_extract: Vec<yagra_common::JsonExtract>,
    /// How many bytes of the response body the poller may read, for whichever of the two body
    /// features is configured.
    #[serde(default = "default_body_max_bytes")]
    pub body_max_bytes: u32,
}

impl HttpCheck {
    /// How much of the response body to capture, or `None` to skip reading it entirely.
    ///
    /// The rule lives here, at its only point of use, rather than beside the stored config as well:
    /// "does anything need the body" is one fact, and a second copy would disagree the first time a
    /// third body-reading feature lands.
    #[must_use]
    pub fn body_capture_bytes(&self) -> Option<u32> {
        (self.body_match.is_some() || !self.json_extract.is_empty()).then_some(self.body_max_bytes)
    }
}

const fn default_http_timeout_ms() -> u32 {
    5000
}

const fn default_body_max_bytes() -> u32 {
    yagra_common::DEFAULT_BODY_MAX_BYTES
}

/// SNMP v2c check parameters. The community is the resolved credential, inlined by core
/// over the (TLS) bus at send time (ADR-018/020); the poller never reads the secret store.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Bare OIDs to GET (dotted form, e.g. `1.3.6.1.2.1.1.3.0`). The poller names these via
    /// its built-in OID→metric map (legacy / env-configured path).
    pub oids: Vec<String>,
    /// Scalar OIDs to GET *with an explicit metric name and kind*. Used for configured
    /// collection sets so a node's chosen scalar metric names are honoured (rather than the
    /// poller's built-in naming). Defaulted for N-1 compatibility (ADR-017).
    #[serde(default)]
    pub columns: Vec<SnmpColumn>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpCheck {
    hide: [community],
    show: [oids, columns, timeout_ms],
});

const fn default_snmp_timeout_ms() -> u32 {
    2000
}

/// SNMP v3 (USM) check parameters. Auth/priv keys are resolved/decrypted by core and
/// inlined here (ADR-018/020); the poller never reads the secret store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3Check {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// OIDs to GET.
    pub oids: Vec<String>,
    /// Scalar OIDs to GET *with an explicit metric name and kind* (configured collection
    /// sets — mirrors [`SnmpCheck::columns`]). Defaulted for N-1 compatibility (ADR-017).
    #[serde(default)]
    pub columns: Vec<SnmpColumn>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c table-walk parameters. Each numeric column base is walked with GETBULK to
/// yield one sample per interface (keyed by ifIndex); the metadata columns populate the
/// interface inventory and never become TSDB series (ADR-011). The community is the
/// resolved credential, inlined by core (ADR-018/020) — the poller never reads the store.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpTableCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Numeric table columns → per-interface TSDB samples.
    pub columns: Vec<SnmpColumn>,
    /// Interface-metadata columns (ifName/ifAlias/ifSpeed) → interface inventory, not TSDB.
    #[serde(default)]
    pub meta_columns: Vec<SnmpMetaColumn>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpTableCheck {
    hide: [community],
    show: [columns, meta_columns, timeout_ms],
});

/// SNMP v3 (USM) table-walk parameters — the v3 analogue of [`SnmpTableCheck`]. Carries the same
/// USM fields as [`SnmpV3Check`] plus the numeric/metadata table columns. Auth/priv keys are
/// resolved/decrypted by core and inlined here (ADR-018/020); the poller never reads the secret
/// store. All fields are `#[serde(default)]` so an N-1 poller that gains this variant reads a
/// forward-compatible message (ADR-017).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3TableCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Numeric table columns → per-interface TSDB samples.
    pub columns: Vec<SnmpColumn>,
    /// Interface-metadata columns (ifName/ifAlias/ifSpeed) → interface inventory, not TSDB.
    #[serde(default)]
    pub meta_columns: Vec<SnmpMetaColumn>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c neighbour-walk parameters (ADR-038).
///
/// `columns` is the fixed LLDP-MIB / CISCO-CDP-MIB list from
/// [`yagra_common::builtin_neighbor_columns`], sent explicitly rather than assumed by the poller so
/// core stays the one place the OID set is decided (the same reason `meta_columns` is on the wire
/// in [`SnmpTableCheck`]). A poller that receives a column it has no handling for simply ignores
/// that column's rows.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpNeighborCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Neighbour table columns to walk, keeping raw instance indices and raw octets.
    #[serde(default)]
    pub columns: Vec<SnmpNeighborColumn>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpNeighborCheck {
    hide: [community],
    show: [columns, timeout_ms],
});

/// One optical dialect to probe, and the metric names its two readings publish under.
///
/// `rx_metric`/`tx_metric` are `Option` rather than fixed constants because an operator can
/// disable either half of the built-in template at node scope, and because core stays the one
/// place a TSDB metric name is decided (the same reason `meta_columns` travels on the wire).
/// Both `None` is a probe with nothing to do; core does not emit one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpticalProbe {
    /// Which vendor dialect to read.
    pub flavor: OpticalFlavor,
    /// Metric name for receive power, or `None` to skip it.
    #[serde(default)]
    pub rx_metric: Option<String>,
    /// Metric name for transmit power, or `None` to skip it.
    #[serde(default)]
    pub tx_metric: Option<String>,
    /// Metric name for **chassis temperature**, or `None` to skip it (ADR-070 decision 2).
    ///
    /// Only the correlated sensor dialects can produce this, and it is not an optical reading at
    /// all — it is the rows of the same sensor table that do *not* belong to a port. It rides this
    /// probe because it is literally the same walk: splitting it into its own `CheckSpec` would
    /// make a device answer the identical table twice per poll.
    ///
    /// `#[serde(default)]` is what keeps this N-1 safe in both directions: an older poller ignores
    /// the field, and an older core simply never sets it.
    #[serde(default)]
    pub temp_metric: Option<String>,
}

/// SNMP v2c optical-transceiver probe parameters (ADR-062).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpOpticalCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Dialects to read. Normally one; a node bound to two vendor profiles gets both, and the
    /// poller publishes whichever answers.
    #[serde(default)]
    pub probes: Vec<OpticalProbe>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpOpticalCheck {
    hide: [community],
    show: [probes, timeout_ms],
});

/// SNMP v3 (USM) optical-transceiver probe parameters — the v3 analogue of [`SnmpOpticalCheck`].
/// Auth/priv keys are resolved/decrypted by core and inlined here (ADR-018/020); the poller never
/// reads the secret store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3OpticalCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Dialects to read.
    #[serde(default)]
    pub probes: Vec<OpticalProbe>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c media-type walk parameters (ADR-063 Inc.2).
///
/// Carries no column list, unlike [`SnmpTableCheck`]: the OID set is a fixed standard
/// (`ifMauTable`, plus ENTITY-MIB as the fallback) with nothing for an operator to tune, exactly as
/// [`SnmpNeighborCheck`] argued for the LLDP/CDP set. It could not be a collection template either —
/// a `CollectionItem` declares a TSDB series, and a media type is a string attribute.
///
/// **Its own `CheckSpec` variant rather than a field on the table check, and that is the N-1 safe
/// direction.** `de_lenient_specs` decodes per `JobSpec` element, so a poller that has never heard
/// of this variant drops exactly this one spec and keeps collecting everything else. Widening an
/// existing spec would instead have taken the whole `SnmpTable` down with it — the trap ADR-063
/// Inc.1 documents on `InterfaceField`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpMauCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Whether to fall back to ENTITY-MIB's transceiver strings when `ifMauTable` answers nothing.
    ///
    /// Defaults **on**. It is the only source that reaches a device with no MAU-MIB at all —
    /// which, measured, includes the one SNMP device in this project's lab.
    ///
    /// ⚠️ **It is not free when MAU answered.** This line used to say it was; the ENTITY text
    /// walk runs whenever the flag is on, and only the *merge* is limited to ports MAU left
    /// unanswered. On a silent device the walk is skipped for a different reason — the media
    /// walk now reports the device as silent and returns first (ADR-110 Increment 4).
    #[serde(default = "default_true")]
    pub entity_fallback: bool,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpMauCheck {
    hide: [community],
    show: [entity_fallback, timeout_ms],
});

/// SNMP v3 (USM) media-type walk parameters — the v3 analogue of [`SnmpMauCheck`]. Auth/priv keys
/// are resolved/decrypted by core and inlined here (ADR-018/020); the poller never reads the secret
/// store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3MauCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// See [`SnmpMauCheck::entity_fallback`].
    #[serde(default = "default_true")]
    pub entity_fallback: bool,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v3 (USM) neighbour-walk parameters — the v3 analogue of [`SnmpNeighborCheck`]. Auth/priv
/// keys are resolved/decrypted by core and inlined here (ADR-018/020); the poller never reads the
/// secret store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3NeighborCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Neighbour table columns to walk.
    #[serde(default)]
    pub columns: Vec<SnmpNeighborColumn>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c interface-address walk parameters (ADR-043).
///
/// `columns` is the fixed RFC 1213 / RFC 4293 list from [`yagra_common::builtin_l3_columns`], sent
/// explicitly for the same reason [`SnmpNeighborCheck`]'s is: core stays the one place the OID set
/// is decided. A poller that receives a column it has no handling for ignores that column's rows.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpL3Check {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Address table columns to walk, keeping raw instance indices and raw octets — both tables
    /// carry the address itself in the row *index*, so a folded index would destroy the answer.
    #[serde(default)]
    pub columns: Vec<SnmpL3Column>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpL3Check {
    hide: [community],
    show: [columns, timeout_ms],
});

/// SNMP v3 (USM) interface-address walk parameters — the v3 analogue of [`SnmpL3Check`]. Auth/priv
/// keys are resolved/decrypted by core and inlined here (ADR-018/020); the poller never reads the
/// secret store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3L3Check {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Address table columns to walk.
    #[serde(default)]
    pub columns: Vec<SnmpL3Column>,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c port VLAN walk parameters (ADR-201).
///
/// Carries a dialect, not a column list (see [`CheckSpec::SnmpVlans`]). A dialect this poller does
/// not know decodes as `VlanDialect::Unknown`, and the poller then sends nothing — the spec is not
/// lost, the walk is simply not made.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpVlanCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Which vendor's tables to walk.
    pub dialect: yagra_common::VlanDialect,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpVlanCheck {
    hide: [community],
    show: [dialect, timeout_ms],
});

/// SNMP v3 (USM) port VLAN walk parameters — the v3 analogue of [`SnmpVlanCheck`]. Auth/priv keys
/// are resolved/decrypted by core and inlined here (ADR-018/020); the poller never reads the secret
/// store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3VlanCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020). Flattened, like every other
    /// v3 check's, so the six fields sit at the top level of the JSON object.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Which vendor's tables to walk.
    pub dialect: yagra_common::VlanDialect,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c MAC address table walk parameters (ADR-303). Carries a dialect, not a column list (see
/// [`CheckSpec::SnmpFdb`]); a dialect this poller does not know is read as `Unknown` and not walked.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpFdbCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Which tables to walk.
    pub dialect: yagra_common::FdbDialect,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpFdbCheck {
    hide: [community],
    show: [dialect, timeout_ms],
});

/// SNMP v3 (USM) MAC address table walk parameters - the v3 analogue of [`SnmpFdbCheck`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3FdbCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020), flattened like every v3 check's.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Which tables to walk.
    pub dialect: yagra_common::FdbDialect,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c ARP / IPv6-neighbour walk parameters (ADR-043 Increment 3).
///
/// Carries `max_rows` on the wire, which none of the other walk checks do. That is deliberate: the
/// other walks read tables whose size is a property of the device (one row per interface address,
/// one per LLDP peer), while this one reads a table whose size is a property of the *network* — and
/// core is where a fleet-wide bound belongs. A poller that receives a value it considers
/// unreasonable still applies it; the transport's own request ceiling is the backstop.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpArpCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Neighbour-cache columns to walk, keeping raw instance indices — both tables carry the
    /// address and the ifIndex in the row *index*, so a folded index would destroy the answer.
    #[serde(default)]
    pub columns: Vec<SnmpArpColumn>,
    /// Row budget for the whole walk, enforced while paging.
    #[serde(default = "default_arp_max_rows")]
    pub max_rows: u32,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpArpCheck {
    hide: [community],
    show: [columns, max_rows, timeout_ms],
});

/// SNMP v3 (USM) ARP walk parameters — the v3 analogue of [`SnmpArpCheck`]. Auth/priv keys are
/// resolved/decrypted by core and inlined here (ADR-018/020); the poller never reads the secret
/// store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3ArpCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Neighbour-cache columns to walk.
    #[serde(default)]
    pub columns: Vec<SnmpArpColumn>,
    /// Row budget for the whole walk, enforced while paging.
    #[serde(default = "default_arp_max_rows")]
    pub max_rows: u32,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// SNMP v2c wireless-controller AP walk parameters (ADR-064).
///
/// One walk of the controller's AP table answers for every access point it manages. The poller
/// turns the rows into a [`yagra_common::WlanInventory`] and publishes it on the controller's result;
/// what becomes of each AP — whether it is imported as a node, which controller owns it in an HA
/// pair — is decided in core, which holds the state those decisions need.
///
/// **Its own `CheckSpec` variant rather than a field on the table check**, for ADR-063's reason: an
/// N-1 poller that has never heard of it drops exactly this spec (`de_lenient_specs`) and keeps
/// collecting everything else.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpWlanApCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// The vendor dialect, chosen by core from the collection item's OID.
    #[serde(default)]
    pub flavor: yagra_common::WlanFlavor,
    /// The most APs to report. The walk is bounded to it while paging and the inventory says when
    /// the controller had more ([`yagra_common::WlanInventory::truncated_at`]).
    #[serde(default = "default_wlan_max_aps")]
    pub max_aps: u32,
    /// Also walk the controller's SSID statistics table (ADR-064 Inc.D).
    ///
    /// Set by core when the node's collection set holds an item naming the dialect's SSID table, so
    /// an operator turns the walk on and off by attaching the template. Defaulted, which is what
    /// makes it safe in both upgrade orders: an N-1 poller never sees the field and keeps walking
    /// only the AP table, and an N-1 core never sets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub walk_ssids: bool,
    /// Also walk the controller's radio table (ADR-064 Inc.C). Same shape as
    /// [`SnmpWlanApCheck::walk_ssids`]: set from the collection set, defaulted for N-1.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub walk_radios: bool,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpWlanApCheck {
    hide: [community],
    show: [flavor, max_aps, walk_ssids, walk_radios, timeout_ms],
});

/// SNMP v3 (USM) wireless-controller AP walk parameters — the v3 analogue of [`SnmpWlanApCheck`].
/// Auth/priv keys are resolved/decrypted by core and inlined here (ADR-018/020).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3WlanApCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020). Flattened like every other v3
    /// check, so the six fields sit at the top level of the object.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// See [`SnmpWlanApCheck::flavor`].
    #[serde(default)]
    pub flavor: yagra_common::WlanFlavor,
    /// See [`SnmpWlanApCheck::max_aps`].
    #[serde(default = "default_wlan_max_aps")]
    pub max_aps: u32,
    /// See [`SnmpWlanApCheck::walk_ssids`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub walk_ssids: bool,
    /// Also walk the controller's radio table (ADR-064 Inc.C). Same shape as
    /// [`SnmpWlanApCheck::walk_ssids`]: set from the collection set, defaulted for N-1.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub walk_radios: bool,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

const fn default_wlan_max_aps() -> u32 {
    yagra_common::MAX_APS_PER_CONTROLLER_DEFAULT
}

/// SNMP v2c routing-adjacency parameters (ADR-043 Increment 4).
///
/// Carries a **pre-built** probe list rather than a list of addresses, so the OID grammar of
/// `inetCidrRouteTable`'s index stays a fact core owns — the same reason every other check here is
/// sent its column OIDs instead of deriving them poller-side. It also means a poller needs no
/// knowledge of `InetAddress` index encoding to run the probe.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpRoutingCheck {
    /// SNMP v2c community string (resolved/decrypted by core).
    pub community: String,
    /// Adjacency columns to walk, keeping raw instance indices — both tables carry the peer's
    /// address in the row *index*, so a folded index would destroy the answer.
    #[serde(default)]
    pub columns: Vec<SnmpRoutingColumn>,
    /// Targeted route probes: subtree roots that each cover the routes to exactly one destination.
    /// Empty is the normal case — only a node holding a host address of its own is asked to probe.
    #[serde(default)]
    pub route_probes: Vec<SnmpRouteProbe>,
    /// Also read where the IPv4 default route points (ADR-191 Inc.10). Defaults to false, so a job
    /// from an older core asks nothing new; an older poller ignores the key and sends no answer,
    /// which core reads as "not asked".
    #[serde(default)]
    pub default_route: bool,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

yagra_common::redacted_debug!(SnmpRoutingCheck {
    hide: [community],
    show: [columns, route_probes, default_route, timeout_ms],
});

/// SNMP v3 (USM) routing-adjacency parameters — the v3 analogue of [`SnmpRoutingCheck`]. Auth/priv
/// keys are resolved/decrypted by core and inlined here (ADR-018/020); the poller never reads the
/// secret store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpV3RoutingCheck {
    /// USM credentials, resolved and decrypted by core (ADR-018/020).
    ///
    /// Flattened, so the six fields stay at the top level of this JSON object exactly where
    /// they sat before ADR-084 folded eleven copies into one. Do not nest them under a key:
    /// that changes the wire and stops an N-1 poller reading v3 jobs.
    #[serde(flatten)]
    pub auth: SnmpV3Auth,
    /// Adjacency columns to walk.
    #[serde(default)]
    pub columns: Vec<SnmpRoutingColumn>,
    /// Targeted route probes — see [`SnmpRoutingCheck::route_probes`].
    #[serde(default)]
    pub route_probes: Vec<SnmpRouteProbe>,
    /// See [`SnmpRoutingCheck::default_route`].
    #[serde(default)]
    pub default_route: bool,
    /// Per-request timeout, in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
}

/// One routing-adjacency column to walk: which field it carries and the column base OID.
/// Relational metadata (PostgreSQL), never a TSDB label — the same tier as [`SnmpArpColumn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpRoutingColumn {
    /// Which routing attribute this column carries.
    pub field: RoutingColumn,
    /// Column base OID, e.g. `1.3.6.1.2.1.15.3.1.2` (bgpPeerState).
    pub oid: String,
}

/// One targeted route probe: walk this subtree, and whatever it returns describes the route to
/// `target`.
///
/// `oid` is the column base with the destination's index prefix already appended, so the subtree it
/// roots contains every route to that destination and nothing else. `target` is carried alongside
/// rather than decoded back out of the OID — the poller has the answer already, and re-deriving it
/// would be a second implementation of the encoding core just performed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpRouteProbe {
    /// Which routing attribute the probed column carries.
    pub field: RoutingColumn,
    /// The subtree root to walk: `<column base>.<destType>.<addrLen>.<address octets>`.
    pub oid: String,
    /// The destination this probe asks about.
    pub target: IpAddr,
}

/// The row budget an N-1 core that predates the field is assumed to have meant.
const fn default_arp_max_rows() -> u32 {
    // `MAX_ARP_WALK_ROWS`, restated as a `u32` literal because `yagra_common`'s constant is a
    // `usize` and this must be a `const fn` serde can name. The round-trip test below pins them
    // together so the two cannot drift.
    4096
}

/// One neighbour-cache column to walk: which field it carries and the column base OID. Relational
/// metadata (PostgreSQL), never a TSDB label — the same tier as [`SnmpL3Column`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpArpColumn {
    /// Which neighbour-cache attribute this column carries.
    pub field: ArpColumn,
    /// Column base OID, e.g. `1.3.6.1.2.1.4.35.1.4` (ipNetToPhysicalPhysAddress).
    pub oid: String,
}

/// One address-table column to walk: which field it carries and the column base OID. Relational
/// metadata (PostgreSQL), never a TSDB label — the same tier as [`SnmpNeighborColumn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpL3Column {
    /// Which address attribute this column carries.
    pub field: L3Column,
    /// Column base OID, e.g. `1.3.6.1.2.1.4.34.1.5` (ipAddressPrefix).
    pub oid: String,
}

/// One neighbour-table column to walk: which field it carries and the column base OID. The value
/// is relational metadata (PostgreSQL), never a TSDB label — the same tier as [`SnmpMetaColumn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpNeighborColumn {
    /// Which neighbour attribute this column carries.
    pub field: NeighborColumn,
    /// Column base OID, e.g. `1.0.8802.1.1.2.1.4.1.1.5` (lldpRemChassisId).
    pub oid: String,
}

/// One numeric table column to walk: its stable metric name, the column base OID, and
/// whether the values are gauges or raw counters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpColumn {
    /// Stable TSDB metric name (e.g. `if_hc_in_octets`). Bounded by convention (ADR-011).
    pub metric_name: String,
    /// Column base OID (the walk root), e.g. `1.3.6.1.2.1.31.1.1.1.6`.
    pub oid: String,
    /// Gauge vs raw counter (rates derived at query time, ADR-012).
    #[serde(default = "default_metric_kind")]
    pub kind: MetricKind,
}

const fn default_metric_kind() -> MetricKind {
    MetricKind::Gauge
}

/// One interface-metadata column to walk: which interface field it populates and the
/// column base OID. The value is descriptive (PostgreSQL), never a TSDB label.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnmpMetaColumn {
    /// Which interface attribute this column carries.
    pub field: InterfaceField,
    /// Column base OID, e.g. `1.3.6.1.2.1.31.1.1.1.1` (ifName).
    pub oid: String,
}

/// Cisco Meraki org-scoped collector parameters. One job pages one [`MerakiTier`] of the org's
/// Dashboard API and yields per-device samples. Strictly **read-only** (the poller issues GET only).
///
/// `api_key` is the resolved credential, inlined by core over the (TLS) bus at send time
/// (ADR-018/020) — the poller never reads the secret store. It is sent only to hosts matching
/// [`yagra_common::is_meraki_api_host`] (validated on every request incl. pagination links) so it
/// cannot be exfiltrated. `devices` is the serial→node_id map (built from `meraki_devices`) the
/// stateless poller needs to attribute each API row to a node.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MerakiCollectCheck {
    /// The Meraki organizationId (the API path segment).
    pub org_id: String,
    /// Internal handle of the owning `meraki_orgs` row (correlation / single-flight clear).
    pub meraki_org_uuid: Uuid,
    /// Which tier of endpoints to page this cycle.
    pub tier: MerakiTier,
    /// Dashboard API base URL (regional shard); host-allow-listed by the collector.
    pub base_url: String,
    /// Resolved read-only API key (decrypted by core; never logged).
    pub api_key: String,
    /// serial → node_id map for this org (only in-scope devices; empty ⇒ nothing to attribute).
    #[serde(default)]
    pub devices: Vec<MerakiDeviceRef>,
    /// The Meraki networks this collect reports on (empty ⇒ all). A poller keeps only their rows;
    /// since ADR-164 decision 22 it asks the whole organization and filters itself, because the
    /// Dashboard refuses a URL carrying a couple of hundred `networkIds[]` (414). A poller from
    /// before that sends them in the URL and still fails that way until it is upgraded.
    ///
    /// ⚠️ Core no longer sends an empty list (ADR-164 decision 16): an organization that watches no
    /// network gets no collect at all. The "empty ⇒ all" reading stays, because a poller from
    /// before that change still has it and a message that omits the field still decodes to it.
    #[serde(default)]
    pub network_ids: Vec<String>,
    /// Page size cap for paginated endpoints.
    #[serde(default = "default_meraki_per_page")]
    pub per_page: u32,
    /// Conservative request-rate budget (requests/sec) the collector paces itself to — well under
    /// the org cap so the customer's own tooling keeps headroom (safeguard).
    #[serde(default = "default_meraki_target_rps")]
    pub target_rps: f64,
    /// Overall per-request timeout, in milliseconds.
    #[serde(default = "default_meraki_timeout_ms")]
    pub timeout_ms: u32,
    /// The switch-port tier only (ADR-167 decision 1): also read the ports' configured names
    /// (`switch/ports/bySwitch`) this time. That listing took 84 s for 854 switches on a real
    /// organization — longer than the rest of the collect — so core asks for it once an hour per
    /// organization, and on its first collect after starting. Every other tier ignores it, and so
    /// does a poller from before it, which never runs the switch-port tier at all
    /// ([`crate::CAP_MERAKI_SWITCH_PORTS`]).
    #[serde(default)]
    pub port_names: bool,
    /// The wireless tier only (ADR-168 decision 1): also read every access point's SSIDs and radio
    /// settings (`wireless/ssids/statuses/byDevice`) this time. That listing took 78 s for 1,710
    /// access points on a real organization, and what it answers barely changes (8 of 1,710 in five
    /// minutes), so core asks for it every twenty minutes per organization — inside the thirty
    /// minutes a latest reading is looked back for — and on its first collect after starting. Every
    /// other tier ignores it, and so does a poller from before it, which never runs the wireless tier
    /// at all ([`crate::CAP_MERAKI_WIRELESS`]).
    #[serde(default)]
    pub ssid_statuses: bool,
    /// The wireless tier only (ADR-169 decision 2): this collect is **the SSID read and nothing else**
    /// — no client counts, no utilization samples. Core sends it in the organization's slow lane,
    /// apart from the wireless rounds, so a read that holds the lane for a minute and a half moves
    /// neither the rounds' timing nor their samples. The utilization listing is still read,
    /// because it is what says which radios answered (a stopped access point gets no SSID values).
    ///
    /// ⚠️ A poller from before it ignores the flag and runs a whole wireless round with the SSIDs:
    /// correct values, plus one extra client count and utilization sample every twenty minutes.
    /// VictoriaMetrics estimates a series' interval from its samples, so at a 600 s wireless
    /// interval those extra samples can make the ordinary interval read as a gap until that poller
    /// is upgraded.
    #[serde(default)]
    pub ssid_only: bool,
    /// The switch-port tier only (ADR-181): also read each port's LLDP/CDP neighbours
    /// (`switch/ports/topology/discovery/byDevice`) this time, so each listed switch's
    /// `PollResult.neighbors` is filled. Core asks at the deployment's neighbour interval
    /// (`neighbor_interval_secs`, an hour by default) and never while neighbour discovery is off.
    ///
    /// A poller from before it ignores the flag and reads no neighbours: its results carry
    /// `neighbors: None`, which leaves every stored set as it was — the switches' neighbours are
    /// an interval late until that poller is upgraded, and nothing is erased (decision 7).
    #[serde(default)]
    pub neighbors: bool,
    /// How long the collect may run, in seconds. Core lengthens it with the organization's size;
    /// 0, and a core from before it, mean [`MERAKI_COLLECT_MAX`].
    #[serde(default)]
    pub budget_secs: u32,
}

yagra_common::redacted_debug!(MerakiCollectCheck {
    hide: [api_key],
    show: [
        org_id,
        meraki_org_uuid,
        tier,
        base_url,
        devices,
        network_ids,
        per_page,
        target_rps,
        timeout_ms,
        port_names,
        ssid_statuses,
        ssid_only,
        neighbors,
        budget_secs
    ],
});

const fn default_meraki_per_page() -> u32 {
    1000
}

fn default_meraki_target_rps() -> f64 {
    2.0
}

const fn default_meraki_timeout_ms() -> u32 {
    30_000
}

/// One serial → node_id mapping inlined into a [`MerakiCollectCheck`] so the stateless poller can
/// attribute each org-bulk API row (keyed by serial) to the right node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MerakiDeviceRef {
    /// Device serial (the join key from the org-bulk endpoints).
    pub serial: String,
    /// The Yagra node representing that device.
    pub node_id: NodeId,
}

/// One part of a collect whose list of devices does not fit one message (see
/// [`crate::collect_parts`]). Core → one poller, on [`crate::subjects::collect_for`].
///
/// Carries the credential [`PollJob`] carries, so it is never logged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectPart {
    /// Sanitized id of the poller this is addressed to, redundant with the subject like
    /// [`PollerLogRequest::poller_id`].
    pub poller_id: String,
    /// Which part this is, from 0.
    pub index: u32,
    /// How many there are.
    pub total: u32,
    /// The whole job but for its lists, which hold this part's share. Every part has its `job_id`.
    pub job: PollJob,
}

/// How long a poller spends on one [`MerakiCollectCheck`] that sets no
/// [`MerakiCollectCheck::budget_secs`].
pub const MERAKI_COLLECT_MAX: std::time::Duration = std::time::Duration::from_secs(240);

/// How long a poller spends on one [`CloudCollectCheck`] that sets no
/// [`CloudCollectCheck::budget_secs`].
pub const CLOUD_COLLECT_MAX: std::time::Duration = std::time::Duration::from_secs(540);

/// The longest any organization's collect may run, however many devices it has. A latest reading is
/// looked back for thirty minutes, so a longer read would leave its first values blank before the
/// next one replaced them.
pub const COLLECT_LONGEST: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// How much longer core waits for a collect than the poller may spend on it, before it calls the
/// collect lost and sends another. Covers a list sent in parts, which is put together first.
pub const COLLECT_LEASE_MARGIN: std::time::Duration = std::time::Duration::from_secs(60);

/// What `budget_secs` says, or `default` when it says nothing.
fn collect_budget(budget_secs: u32, default: std::time::Duration) -> std::time::Duration {
    match budget_secs {
        0 => default,
        secs => std::time::Duration::from_secs(u64::from(secs)).min(COLLECT_LONGEST),
    }
}

impl MerakiCollectCheck {
    /// How long the poller may spend on this collect.
    #[must_use]
    pub fn budget(&self) -> std::time::Duration {
        collect_budget(self.budget_secs, MERAKI_COLLECT_MAX)
    }
}

impl CloudCollectCheck {
    /// How long the poller may spend on this collect.
    #[must_use]
    pub fn budget(&self) -> std::time::Duration {
        collect_budget(self.budget_secs, CLOUD_COLLECT_MAX)
    }
}

/// One organization's collect from a cloud service (ADR-299). Read-only.
///
/// `token` is inlined by core at send time and never logged; the reader sends it only to a host on
/// `provider`'s own list.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudCollectCheck {
    /// The `cloud_orgs` row, echoed in the report.
    pub org: Uuid,
    pub provider: CloudProvider,
    pub api_host: String,
    /// The service's own id for the organization.
    pub org_id: String,
    pub token: String,
    /// The devices asked about.
    pub devices: Vec<CloudDeviceRef>,
    /// Per request.
    pub timeout_ms: u32,
    /// How long the collect may run, in seconds. Core lengthens it with the organization's size;
    /// 0, and a core from before it, mean [`CLOUD_COLLECT_MAX`].
    #[serde(default)]
    pub budget_secs: u32,
}

yagra_common::redacted_debug!(CloudCollectCheck {
    hide: [token],
    show: [
        org,
        provider,
        api_host,
        org_id,
        devices,
        timeout_ms,
        budget_secs
    ],
});

/// A device and the node it is. Kept to two short fields: one message then holds about thirteen
/// thousand of them, and only a larger organization needs [`CollectPart`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudDeviceRef {
    /// Its canonical MAC, or the service's id for one with none.
    pub key: String,
    pub node_id: NodeId,
}

/// The result of executing a [`PollJob`], sent back to core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PollResult {
    /// The job this answers.
    pub job_id: Uuid,
    /// Node that was polled.
    pub node_id: NodeId,
    /// When the poll completed, as Unix time in milliseconds (UTC).
    pub at_unix_ms: i64,
    /// High-level reachability outcome.
    pub outcome: CheckOutcome,
    /// Collected metric samples (raw values; rates are derived later, ADR-012).
    #[serde(default)]
    pub samples: Vec<Sample>,
    /// Interfaces discovered on this poll (table walks only). Descriptive metadata that
    /// core upserts into the interface inventory; empty for non-table checks. Defaulted so
    /// an older poller that doesn't send it stays N-1 compatible (ADR-017).
    #[serde(default)]
    pub interfaces: Vec<DiscoveredInterface>,
    /// The device's SNMP `sysDescr.0`, if this poll was asked to probe identity (`probe_identity`).
    /// Core classifies it (maker/model) and fills the node's blank vendor/model. Descriptive
    /// device text — never a TSDB label. Defaulted so an older poller stays N-1 compatible.
    #[serde(default)]
    pub sys_descr: Option<String>,
    /// The OS / software version the device reports, resolved poller-side from `sysDescr`, a
    /// vendor MIB or ENTITY-MIB by `yagra_discovery::os_version` (ADR-138). Rides the same identity
    /// probe as `sys_descr`, so it is present on exactly the results that read identity **in full**
    /// and found a version — a light read (`identity_partial`) carries `sys_descr` and never this;
    /// `None` means "not probed or not found", never "the device has no version", and
    /// core leaves the stored value alone on `None`. Descriptive device text — never a TSDB label.
    ///
    /// Defaulted so an N-1 poller stays compatible, and skipped when absent so every other result's
    /// wire form is unchanged (ADR-017).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    /// The OS version the identity probe found **without** its running-patch suffix, sent only when
    /// the patch table that version's row walks did not answer in time — so `os_version` is `None`
    /// on the same result (ADR-138 Increment 4).
    ///
    /// Core writes it only where the stored version is empty or is a *different* version: a stored
    /// `X` or `X [patch]` is kept when this says `X`, so a slow patch table cannot strip a patch that
    /// was read on an earlier hour. It is a field of its own rather than `os_version` so that an N-1
    /// core, which drops a field it does not know, keeps doing what it did — writing nothing —
    /// instead of overwriting the patched value Increment 3 protects.
    ///
    /// Defaulted so an N-1 poller stays compatible, and skipped when absent so every other result's
    /// wire form is unchanged (ADR-017). Descriptive device text — never a TSDB label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version_without_patch: Option<String>,
    /// The device's `sysObjectID.0`, read by the same identity probe as `sys_descr` (ADR-140), so
    /// core can keep what the device says it is and re-run the classification rules on a node that
    /// already exists. Normalized poller-side to dotted digits; `None` means "not probed or not
    /// read", never "the device has none", and core leaves the stored value alone on `None`.
    /// Descriptive — never a TSDB label.
    ///
    /// Defaulted so an N-1 poller stays compatible, and skipped when absent so every other result's
    /// wire form is unchanged (ADR-017).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sys_object_id: Option<String>,
    /// The device's `sysName.0`, read in the same GET as `sys_object_id` by both the full and the
    /// light identity read, trimmed (ADR-208). Core lets a node's name follow it while nobody has
    /// renamed the node. `None` means "not probed, or blank", never "the device has none", and core
    /// leaves the stored name alone on `None`. Descriptive device text — never a TSDB label.
    ///
    /// Defaulted so an N-1 poller stays compatible — its nodes simply do not follow — and skipped
    /// when absent so every other result's wire form is unchanged (ADR-017).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sys_name: Option<String>,
    /// The device's serial number, read by the same identity probe from ENTITY-MIB's chassis rows
    /// (ADR-147) — a stack's members joined with `, `. `None` means "not probed, not read to the
    /// end, or no chassis row carries one", never "the device has none", and core leaves the stored
    /// value alone on `None`. Descriptive device text — never a TSDB label.
    ///
    /// Defaulted so an N-1 poller stays compatible, and skipped when absent so every other result's
    /// wire form is unchanged (ADR-017).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    /// The device's own model name, read by the same identity probe at the OID its OS-version row
    /// names — today only Cisco AireOS, whose `sysDescr` (`Cisco Controller`) names no model
    /// (ADR-147 Increment 6). `None` means "not probed, or the row names no such OID", never "the
    /// device has none". Core writes it into a node whose model is still empty, and nowhere else.
    /// Descriptive device text — never a TSDB label.
    ///
    /// Defaulted so an N-1 poller stays compatible, and skipped when absent so every other result's
    /// wire form is unchanged (ADR-017).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_model: Option<String>,
    /// The identity on this result is the poller's light read — `sysDescr` and `sysObjectID` only,
    /// for a node whose maker core does not know yet (ADR-138 Increments 6 and 8). Core fills the
    /// node's vendor from it but **not its model**: the read carries no `hardware_model`, so a
    /// model guessed from `sysDescr` here could land ahead of the device's own and be kept for
    /// good. The model comes from a full read only.
    ///
    /// Defaulted to `false` and skipped when false (ADR-017): an N-1 poller sends only full reads,
    /// which is what `false` says; an N-1 core ignores it and fills the model as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub identity_partial: bool,
    /// The DNS resolution chain observed on this poll (DNS checks only, ADR-033). Structured
    /// metadata core persists into PostgreSQL — **never a TSDB label** (ADR-011), the same tier as
    /// `interfaces` and `sys_descr`. Defaulted so an older poller that doesn't send it stays N-1
    /// compatible; skipped when absent so every non-DNS result's wire form is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_chain: Option<DnsChain>,
    /// The CDP/LLDP neighbours observed on this poll (neighbour walks only, ADR-038). Same tier as
    /// `dns_chain`: relational metadata core persists into PostgreSQL, **never** a TSDB label
    /// (ADR-011). Defaulted so an older poller stays N-1 compatible; skipped when absent so every
    /// other result's wire form is unchanged.
    ///
    /// `None` and `Some(empty set)` mean different things and core acts on the difference:
    /// `None` = "the walk did not produce a set" (it failed, or this was not a neighbour job) and
    /// nothing is written; `Some(empty)` = "this device reports no neighbours", which replaces the
    /// stored set. Conflating them would let one failed walk read as "every link disappeared".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neighbors: Option<NeighborSet>,
    /// The interface addresses observed on this poll (L3 walks only, ADR-043). Same tier as
    /// `neighbors`: relational metadata core persists into PostgreSQL, **never** a TSDB label
    /// (ADR-011) — an IP in a series label is the cardinality explosion CLAUDE.md §7.1 names.
    /// Defaulted so an older poller stays N-1 compatible; skipped when absent so every other
    /// result's wire form is unchanged.
    ///
    /// `None` and `Some(empty snapshot)` mean different things and core acts on the difference,
    /// exactly as for `neighbors`: `None` = "the walk did not produce a snapshot" and nothing is
    /// written; `Some(empty)` = "this device reports no interface addresses", which replaces the
    /// stored snapshot. Conflating them would let one failed walk read as "every address
    /// disappeared" — and, one derivation later, as "every link disappeared".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l3: Option<L3Snapshot>,
    /// Each switch port's mode and VLANs observed on this poll (VLAN walks and the Meraki port-name
    /// round, ADR-201). Same tier as `l3` — relational metadata for PostgreSQL, **never** a TSDB
    /// label.
    ///
    /// `None` and `Some(empty)` mean different things, exactly as for `l3`: `None` = "no complete
    /// observation this poll" and nothing is written; `Some(empty)` = "this device reports no
    /// switch ports", which replaces the stored snapshot. A walk in which any column went
    /// unanswered sends `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlans: Option<yagra_common::VlanSnapshot>,
    /// The ARP / IPv6-neighbour cache observed on this poll (ARP walks only, ADR-043 Increment 3).
    /// Same tier as `l3` again — relational metadata, **never** a TSDB label.
    ///
    /// Already aggregated poller-side: a bounded endpoint sample plus per-port totals, not the raw
    /// table. That is the difference between a few kilobytes and several thousand rows per node per
    /// cycle on the bus, and the aggregation is deterministic so two pollers reading the same device
    /// publish the same summary.
    ///
    /// `None` and `Some(empty summary)` mean different things, exactly as for `neighbors` and `l3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arp: Option<ArpSummary>,
    /// Every address the same ARP walk resolved, for finding a host by its IP (ADR-303). `arp` is a
    /// bounded sample and stays what it was; this is what the walk read, up to its row budget.
    ///
    /// `None` = nothing was read and nothing is written, exactly as for `arp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arp_hosts: Option<yagra_common::ArpHosts>,
    /// The MAC address table observed on this poll (MAC-table walks only, ADR-303). Relational
    /// metadata, **never** a TSDB label.
    ///
    /// `None` = nothing was read and nothing is written; `Some(empty)` = the device has learned no
    /// address. A partial read is `Some` with `truncated` set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fdb: Option<yagra_common::FdbSnapshot>,
    /// The routing adjacencies observed on this poll (routing walks only, ADR-043 Increment 4).
    /// Same tier as `arp` again — relational metadata, **never** a TSDB label.
    ///
    /// `None` and `Some(empty snapshot)` mean different things, exactly as for `neighbors`, `l3`
    /// and `arp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<RoutingSnapshot>,
    /// The access points a wireless controller reported on this poll (AP walks only, ADR-064). Same
    /// tier as `routing` — relational metadata for PostgreSQL and the AP list, **never** a TSDB label.
    /// Bounded by the check's `max_aps`, itself capped at
    /// [`yagra_common::MAX_APS_PER_CONTROLLER_HARD`].
    ///
    /// `None` and `Some(empty)` mean different things, as for `neighbors`: `None` = "no complete
    /// inventory this poll" and nothing is written; `Some(empty)` = "this controller manages no APs".
    /// A walk that did not get every column publishes `None` (ADR-064 decision 9b), so a half-read table
    /// can never read as APs disappearing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wlan: Option<yagra_common::WlanInventory>,
    /// The names of the vendor-table rows this poll's values arrived on — `Processor` and `I/O` for
    /// a Cisco memory pool, `MPU Board 0` for a Huawei entity (ADR-143). Read by the hourly row-name
    /// walk after a table job, and only for rows whose value on this poll was not zero. Descriptive
    /// device text for PostgreSQL and the alert engine — **never a TSDB label** (ADR-011).
    ///
    /// Defaulted so an N-1 poller stays compatible, and skipped when empty so every other result's
    /// wire form is unchanged (ADR-017).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub row_names: Vec<RowName>,
    /// This result carries **observations only** and makes no claim about the node's reachability.
    ///
    /// Core skips the alert engine entirely for such results. That is not a nicety: `outcome` feeds
    /// the liveness state machine on *every* result, so an hourly neighbour walk that timed out
    /// would push `Unreachable` into the dwell window ICMP owns and page someone for a healthy
    /// device — while hard-coding `Reachable` instead would cancel a genuine outage. A check that
    /// has nothing to say about liveness has to be able to say nothing.
    ///
    /// Defaulted (and omitted from the wire when false) so every existing result is byte-identical
    /// and an N-1 poller's results keep driving alerts exactly as before (ADR-017).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observational: bool,
    /// An **observational** result whose **samples** are still judged against threshold rules
    /// (ADR-158 A10). Meaningless without `observational`: every other result's samples are always
    /// judged.
    ///
    /// `observational` answers one question — does this result say anything about liveness — and
    /// it used to answer a second by accident: core returned before the alert engine, so a band on
    /// an optical light level was stored, listed and never evaluated. The two are separate flags
    /// because the second is not true of every observational check. Set it only on a check that
    /// runs at the node's own poll interval (today: the optical probe). The adjacency walks run
    /// hourly to daily. Their count samples would then outlive the freshness sweep's window
    /// (`alerts/stale.rs`), and a dwell counted in their polls would be days long.
    ///
    /// One deliberate exception (ADR-164): a Meraki org's **uplink and traffic tiers** set it on
    /// their own cadence. Their samples were always judged — those results used to be ordinary
    /// ones — so this keeps what was true and removes only their say over liveness, which belongs
    /// to the availability tier. The freshness argument does not apply: Meraki nodes are excluded
    /// from that sweep altogether (`alerts/stale.rs::MerakiNodeSet`).
    ///
    /// Defaulted and omitted when false, like `observational`: an N-1 poller's optical results stay
    /// unjudged exactly as before, and an N-1 core ignores the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub judge_samples: bool,
    /// Which poller produced this result (its sanitized id), when the poller stamps one
    /// (ADR-009). Descriptive provenance for the Pollers view / self-observability — never a
    /// TSDB label. Defaulted so an older poller that doesn't stamp it stays N-1 compatible
    /// (ADR-017); core treats `None` as "unknown / central".
    #[serde(default)]
    pub poller_id: Option<String>,
    /// W3C trace context of the poller's poll span, so core's result-ingest span joins the same
    /// distributed trace (yagra-telemetry). This is what links a poll end-to-end in **both**
    /// dispatch modes — including working-set mode, where the trace is poller-rooted. Empty (and
    /// omitted from the wire) when tracing export is off; an N-1 poller never sends it (ADR-017).
    #[serde(default, skip_serializing_if = "TraceContext::is_empty")]
    pub trace_context: TraceContext,
    /// How one Meraki collect ended — sent once per collect job, on a result of its own (ADR-164
    /// decision 18). `None` on every other result, including the per-device ones of the same job.
    ///
    /// A collect that failed used to publish nothing at all, so core could not tell "the Dashboard
    /// is not answering" from "nothing is due": every node of the organization kept its last state
    /// and nothing alerted. This is the signal, and it rides the existing result subject on
    /// purpose — a new bus message would need a grant in both `yagra-authz` and
    /// `nats-server.conf`, and either one missed fails silently in one deployment shape only.
    ///
    /// Defaulted and omitted when absent: an N-1 poller never sends it, and an N-1 core reads the
    /// result that carries it as an observational result with no samples — inert, except that it
    /// releases the collect lane that job holds, as any result of that job does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meraki_collect: Option<MerakiCollectReport>,
    /// How one cloud organization's collect ended (ADR-299): the first result of its job, and on no
    /// other. Defaulted and omitted when absent, as [`Self::meraki_collect`] is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_collect: Option<CloudCollectReport>,
    /// Why this scalar SNMP GET produced no value, when it produced none — a
    /// [`yagra_common::SnmpFailure`] token (ADR-268). Set only on the result that carries
    /// `snmp_up = 0`; `None` everywhere else, including a GET that read a value.
    ///
    /// A token rather than the enum, as [`MerakiCollectReport::failure`] is: a core that does not
    /// know a newer token loses the reason and keeps the result. Defaulted and omitted when absent,
    /// so an N-1 poller never sends it and an N-1 core drops it (ADR-017).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snmp_failure: Option<String>,
}

impl PollResult {
    /// A result carrying only what every result must: which job, which node, when, and how it
    /// went. Everything else is what the wire gives a field its producer did not send.
    ///
    /// ⚠️ **Deliberately not `Default`.** A defaulted `outcome` would be a liveness verdict nobody
    /// reached, and the engine feeds `outcome` to the node's state machine on every result
    /// (`extensibility.md` §6). The four that decide what a result *means* are arguments; the rest
    /// are optional evidence, and their default here is their `#[serde(default)]` — which is what a
    /// test pins, so a field added with a different wire default fails the build instead of making
    /// in-process results disagree with N-1 ones. Same shape as `NeighborSet::new` (ADR-182).
    #[must_use]
    pub fn new(job_id: Uuid, node_id: NodeId, at_unix_ms: i64, outcome: CheckOutcome) -> Self {
        Self {
            job_id,
            node_id,
            at_unix_ms,
            outcome,
            samples: Vec::new(),
            interfaces: Vec::new(),
            sys_descr: None,
            os_version: None,
            os_version_without_patch: None,
            sys_object_id: None,
            sys_name: None,
            serial_number: None,
            hardware_model: None,
            identity_partial: false,
            dns_chain: None,
            neighbors: None,
            l3: None,
            vlans: None,
            arp: None,
            arp_hosts: None,
            fdb: None,
            routing: None,
            wlan: None,
            row_names: Vec::new(),
            observational: false,
            judge_samples: false,
            poller_id: None,
            trace_context: TraceContext::default(),
            meraki_collect: None,
            cloud_collect: None,
            snmp_failure: None,
        }
    }
}

/// How one Meraki collect ended (see [`PollResult::meraki_collect`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerakiCollectReport {
    /// The owning `meraki_orgs` row — [`MerakiCollectCheck::meraki_org_uuid`], echoed back.
    pub org: Uuid,
    /// The tier that was collected.
    pub tier: MerakiTier,
    /// `None` when the Dashboard answered. Otherwise the closed token of why it did not
    /// (`yagra_transport::MerakiFetchError::token`).
    ///
    /// A `String` rather than an enum on purpose: the vocabulary can grow, and a token this core
    /// has never heard of must cost it the *reason*, not the whole result — a bare enum would fail
    /// the decode and with it the report that the collect failed at all.
    #[serde(default)]
    pub failure: Option<String>,
    /// Which of the tier's reads failed, when one did while the others answered
    /// (`yagra_common::MerakiListing::as_str`, ADR-164 decision 25) — the uplink tier reads three. `None`
    /// for a success, and for a failure a poller from before decision 25 reported.
    ///
    /// A `String` for the reason `failure` is one: a listing this core does not know costs the
    /// label, never the report. Left off the wire when absent, so a report an older core reads is
    /// byte-identical to what it has always read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<String>,
    /// The reads that ended early with some of their rows (`MerakiListing::as_str`): the devices
    /// they had not reached have no new reading. Not a failure, because the Dashboard did answer.
    /// Left off the wire when empty, like `listing`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut_short: Vec<String>,
    /// The reads that ran to their end. A tier does not make every read every time, so this is what
    /// says an earlier cut is over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub complete: Vec<String>,
}

/// How one cloud organization's collect ended (see [`PollResult::cloud_collect`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudCollectReport {
    /// The `cloud_orgs` row.
    pub org: Uuid,
    /// `None` when the service answered, otherwise why it did not
    /// (`yagra_transport::CloudFetchError::token`). A `String` for the reason
    /// [`MerakiCollectReport::failure`] is one.
    #[serde(default)]
    pub failure: Option<String>,
    /// How many requests the collect sent. 0 from a poller from before it.
    #[serde(default)]
    pub requests: u32,
}

/// An interface discovered during a table walk: its index and the descriptive metadata
/// columns. Joined to per-interface metrics at query time; never a TSDB label (ADR-011).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredInterface {
    /// Interface index (the table row key).
    pub ifindex: IfIndex,
    /// `ifName`, if walked.
    #[serde(default)]
    pub if_name: Option<String>,
    /// `ifAlias`, if walked.
    #[serde(default)]
    pub if_alias: Option<String>,
    /// Line rate in bits/sec, if walked.
    #[serde(default)]
    pub if_speed: Option<i64>,
    /// Negotiated duplex from `dot3StatsDuplexStatus`, if the device implements EtherLike-MIB
    /// (ADR-063 Inc.1).
    ///
    /// `None` covers "MIB absent", "port down so no row" and the agent's own `unknown(1)` alike —
    /// migration 0085 records why that collapse is deliberate. ⚠️ Expect `None` on optical ports:
    /// IEEE 802.3 defines no half duplex above 1 Gbit/s, so there is nothing to negotiate and an
    /// agent answering `unknown(1)` there is being accurate.
    ///
    /// Safe on the wire as a bare enum only because the set is closed — see [`Duplex`].
    #[serde(default)]
    pub if_duplex: Option<Duplex>,
    /// `ifType` (IANAifType) as the raw integer, if walked. Lets a reader tell "the question does
    /// not apply to this interface" from "we could not read it".
    #[serde(default)]
    pub if_type: Option<i32>,
    /// Canonical IEEE media designation — `1000BASE-T`, `10GBASE-SR` — from the MAU walk
    /// (ADR-063 Inc.2).
    ///
    /// A `String` rather than an enum: `dot3MauType` is an IANA registry of 250-and-growing
    /// designations that are byte-identical in every language. `None` for a registration the
    /// poller's table does not carry, which it logs rather than guessing at.
    #[serde(default)]
    pub if_media: Option<String>,
    /// The pluggable's vendor part string from ENTITY-MIB, verbatim — `SFP-1000BaseLX`.
    ///
    /// ⚠️ **Not a media type and never coerced into one.** It is kept as its own fact; it may
    /// *populate* `if_media` when it contains a canonical designation as a whole token, and
    /// otherwise stands alone. `None` for every fixed copper port, which has no pluggable.
    #[serde(default)]
    pub transceiver_model: Option<String>,
    /// Lowest receive power the transceiver considers acceptable, dBm (ADR-062 Inc.4).
    ///
    /// These four arrive from the **optical probe**, not the interface-metadata walk, and every
    /// other field is `None` when they do. That is safe because core's interface upsert COALESCEs
    /// each column against its existing value, so the two walks fill disjoint columns of the same
    /// row — a property with a test, because losing it would blank every interface name once a
    /// poll cycle.
    #[serde(default)]
    pub rx_power_low_dbm: Option<f64>,
    /// Highest acceptable receive power, dBm. See [`DiscoveredInterface::rx_power_low_dbm`].
    #[serde(default)]
    pub rx_power_high_dbm: Option<f64>,
    /// Lowest acceptable transmit power, dBm. See [`DiscoveredInterface::rx_power_low_dbm`].
    #[serde(default)]
    pub tx_power_low_dbm: Option<f64>,
    /// Highest acceptable transmit power, dBm. See [`DiscoveredInterface::rx_power_low_dbm`].
    #[serde(default)]
    pub tx_power_high_dbm: Option<f64>,
}

/// The name of one row of a vendor table, as the row-name walk read it (ADR-143).
///
/// `metric` and `row` are exactly the pair a [`Sample`] of that row carries — the metric name and
/// its `ifindex` row key — so core joins a name to a value without knowing any OID. A table with two
/// value columns (`cisco_mem_used` and `cisco_mem_free`) produces one entry per metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowName {
    /// The metric whose samples carry this row key.
    pub metric: String,
    /// The row key, as the sample's `ifindex` holds it (folded for a multi-part index).
    pub row: u32,
    /// The row's name, already cleaned by `yagra_common::row_names::sanitize_row_name`.
    pub name: String,
}

impl RowName {
    /// The names a result carried, made safe to keep: each cleaned by
    /// [`yagra_common::row_names::sanitize_row_name`], dropped when nothing is left, and cut off at
    /// [`yagra_common::row_names::ROW_NAMES_MAX`].
    ///
    /// The poller already does all three before it sends, and this does them again on receipt on
    /// purpose: a check the sender promises is not a check the receiver made (ADR-143 Inc.2). Core
    /// keeps these names in the alert engine and in PostgreSQL, and both go through here, so the
    /// two cannot hold different names for the same row.
    #[must_use]
    pub fn cleaned(names: &[RowName]) -> Vec<RowName> {
        names
            .iter()
            .filter_map(|n| {
                Some(RowName {
                    metric: n.metric.clone(),
                    row: n.row,
                    name: yagra_common::row_names::sanitize_row_name(&n.name)?,
                })
            })
            .take(yagra_common::row_names::ROW_NAMES_MAX)
            .collect()
    }
}

/// High-level outcome of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    /// Target responded.
    Reachable,
    /// Target did not respond within the timeout.
    Unreachable,
    /// The check could not be run (transport error, bad config).
    Error,
}

/// One collected metric value. `metric`+`ifindex` form the thin-label identity once
/// combined with the result's node (ADR-011); rates are not computed here (ADR-012).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Stable metric name (e.g. `icmp_rtt_ms`, `if_in_octets`).
    pub metric: String,
    /// Interface index for per-interface metrics; `None` for node-level.
    #[serde(default)]
    pub ifindex: Option<IfIndex>,
    /// Raw value.
    pub value: f64,
    /// Whether this is a gauge or a (raw) counter.
    pub kind: MetricKind,
}

impl Sample {
    /// A node-level gauge sample.
    #[must_use]
    pub fn gauge(metric: impl Into<String>, value: f64) -> Self {
        Self {
            metric: metric.into(),
            ifindex: None,
            value,
            kind: MetricKind::Gauge,
        }
    }

    /// A node-level raw-counter sample (rates derived at query time, ADR-012).
    #[must_use]
    pub fn counter(metric: impl Into<String>, value: f64) -> Self {
        Self {
            metric: metric.into(),
            ifindex: None,
            value,
            kind: MetricKind::Counter,
        }
    }

    /// A per-interface sample of the given kind (gauge or raw counter).
    #[must_use]
    pub fn interface(
        metric: impl Into<String>,
        ifindex: IfIndex,
        value: f64,
        kind: MetricKind,
    ) -> Self {
        Self {
            metric: metric.into(),
            ifindex: Some(ifindex),
            value,
            kind,
        }
    }

    /// The thin-label series identity for this sample under `node`.
    #[must_use]
    pub fn series_key(&self, node: NodeId) -> SeriesKey {
        match self.ifindex {
            Some(idx) => SeriesKey::interface(node, idx, self.metric.as_str()),
            None => SeriesKey::node(node, self.metric.as_str()),
        }
    }
}

// ── Discovery (Phase C) — a separate job/result pair on its own subjects ────────────

/// A discovery sweep request: probe each target for ICMP liveness + SNMP identity (sysDescr /
/// sysName), trying the candidate credentials and communities. Runs on the poller (it has
/// raw-socket ICMP).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryJob {
    /// Correlates the result back to the originating scan.
    pub scan_id: Uuid,
    /// Addresses to probe (IPv4 or IPv6).
    pub targets: Vec<IpAddr>,
    /// Candidate SNMP v2c communities to try; the first that answers wins.
    #[serde(default)]
    pub communities: Vec<String>,
    /// Candidate stored credentials (v2c or v3), resolved/decrypted by core and inlined
    /// (ADR-018/020). Tried before the ad-hoc `communities`; the first that answers wins
    /// and its `cred_ref` is echoed back so import can bind it by reference. Defaulted for
    /// N-1 compatibility (an older poller ignores this field and uses `communities` only).
    #[serde(default)]
    pub credentials: Vec<DiscoveryCredential>,
    /// Per-probe timeout in milliseconds.
    #[serde(default = "default_snmp_timeout_ms")]
    pub timeout_ms: u32,
    /// Whether to try SNMP on a target that did not answer ICMP (ADR-068 Increment 3).
    ///
    /// ⚠️ **The default is `true` — today's behaviour — and it is a decision about the wire, not
    /// about what an operator wants.** This field is absent only from a job published by an N-1
    /// core, and that core meant "probe everything"; defaulting to `false` here would silently
    /// change what an older core's sweeps do at the moment a poller is upgraded. The
    /// operator-facing default is the opposite one and lives at the API edge (`StartScan`), where
    /// "unspecified" means a fresh request that should take the fast path.
    #[serde(default = "default_true")]
    pub snmp_when_unreachable: bool,
}

yagra_common::redacted_debug!(DiscoveryJob {
    hide: [communities],
    show: [
        scan_id,
        targets,
        credentials,
        timeout_ms,
        snmp_when_unreachable
    ],
});

/// One candidate credential for a discovery sweep. Exactly one of `community` / `v3` is
/// set (kind-dependent); the secret is resolved/decrypted by core and inlined over the
/// bus (ADR-018/020) — the poller never reads the secret store.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryCredential {
    /// Credential-store id, echoed back on a match (the matched credential is bound to
    /// the imported node **by reference**, never by value — security.md).
    pub cred_ref: Uuid,
    /// SNMP v2c community (non-v3 credential kinds).
    #[serde(default)]
    pub community: Option<String>,
    /// SNMP v3 USM parameters (`snmp_v3` credential kind).
    #[serde(default)]
    pub v3: Option<DiscoveryV3>,
}

yagra_common::redacted_debug!(DiscoveryCredential {
    hide: [community],
    show: [cred_ref, v3],
});

/// SNMP v3 USM parameters for a discovery probe.
///
/// An **alias**, not a `#[serde(flatten)]` wrapper like the checks above: this type never had a
/// field of its own, so it *was* the credential rather than something that carries one. Spelling
/// that as an alias keeps every `DiscoveryV3 { user, .. }` literal compiling and leaves nothing
/// to fall out of step. Give the discovery probe a parameter that is not a USM credential and
/// this becomes a struct again — deliberately, and in one visible edit.
pub type DiscoveryV3 = SnmpV3Auth;

/// One device found by a discovery sweep.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredDevice {
    /// The probed address.
    pub address: IpAddr,
    /// Whether it answered ICMP.
    pub reachable: bool,
    /// `sysDescr.0` if it answered SNMP (device-supplied — treat as untrusted).
    #[serde(default)]
    pub sysdescr: Option<String>,
    /// `sysName.0` if it answered SNMP.
    #[serde(default)]
    pub sysname: Option<String>,
    /// `sysObjectID.0` if it answered SNMP — the vendor-assigned enterprise OID that
    /// authoritatively identifies the device type (e.g. `1.3.6.1.4.1.9.1.516`). Preferred
    /// over the free-form `sysdescr` for profile classification. `None` for an older poller
    /// that didn't probe it (ADR-017 N-1: core falls back to `sysdescr`).
    #[serde(default)]
    pub sysobjectid: Option<String>,
    /// The stored credential that answered SNMP, by reference (never the value). `None`
    /// when an ad-hoc community matched or nothing answered.
    #[serde(default)]
    pub matched_credential: Option<Uuid>,
    /// The device's serial number, read the way the hourly identity probe reads it (ADR-139 Inc.5)
    /// — a stack's members joined with `, `. `None` when it did not answer `sysDescr`, has no
    /// ENTITY-MIB, listed more rows than the sweep reads, or the poller predates the field.
    /// Device-supplied: treat as untrusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
}

/// A (possibly partial) result of one [`DiscoveryJob`]. The poller publishes progress as
/// it sweeps: each message carries the **cumulative** `found` list so any single message
/// is a complete snapshot (an older core that treats the first message as final still
/// converges on correct data — ADR-017).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryResult {
    pub scan_id: Uuid,
    /// All devices found so far (cumulative).
    pub found: Vec<DiscoveredDevice>,
    /// Targets probed so far — addresses this sweep has put a probe at, which is not the same as
    /// addresses it finished identifying. A target cut short mid-identification still counts; one
    /// the sweep never reached does not. Defaults to 0 for an older poller's single final message.
    #[serde(default)]
    pub probed: u32,
    /// Total targets in the sweep.
    #[serde(default)]
    pub total: u32,
    /// Whether the sweep has finished. Defaults to **true** so an older poller's single
    /// result message still completes the scan (ADR-017).
    #[serde(default = "default_true")]
    pub done: bool,
    /// Whether this sweep stopped because it was cancelled rather than because it finished
    /// (ADR-068 Increment 2). Only meaningful together with `done`.
    ///
    /// **The N-1 default is right by argument, not by luck.** A poller that predates cancellation
    /// never sends this, so it decodes as `false` — and that is exactly true of such a poller: it
    /// never received the stop, so it really did run to completion. Core therefore reads a
    /// `done` without `cancelled` as "the sweep finished before the stop could take effect", which
    /// is the honest report rather than a guess.
    ///
    /// Core could instead infer cancellation from `probed < total`, and deliberately does not: a
    /// stop landing during the final chunk produces a full count, so the inference would report a
    /// cancelled sweep as completed. One bool is cheaper than a wrong answer.
    #[serde(default)]
    pub cancelled: bool,
}

const fn default_true() -> bool {
    true
}

/// Core → pollers: stop sweeping `scan_id` (ADR-068 Increment 2).
///
/// Carries nothing but the id on purpose. It is broadcast to every poller (see
/// [`crate::subjects::discovery_cancel`]) because core does not know which one took the job, so the
/// id is both the address and the whole instruction. Adding a `poller_id` would suggest a targeting
/// this design does not have.
///
/// Publishing is **core-only**: the poller allow-lists grant subscribe and not publish, or one
/// site's poller could stop another site's sweep.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryCancel {
    pub scan_id: Uuid,
}

// ── Passive events (Phase 2) — edge-received syslog / SNMP traps / webhooks ─────────

/// What kind of passive event a poller (or core, for webhooks) received.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A syslog datagram (RFC 5424 / RFC 3164 / raw fallback).
    Syslog,
    /// An SNMP trap or inform (v1/v2c).
    Trap,
    /// An inbound webhook received on core's northbound API.
    Webhook,
}

impl EventKind {
    /// Every kind. The enumeration for anything that must present all three — a filter's accepted
    /// values, a per-kind tally — so a fourth source cannot be added to some of them and not others.
    pub const ALL: [EventKind; 3] = [Self::Syslog, Self::Trap, Self::Webhook];

    /// Stable string form (matches the serde tag and the `events.kind` DB column).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Syslog => "syslog",
            Self::Trap => "trap",
            Self::Webhook => "webhook",
        }
    }

    /// The inverse of [`Self::as_str`]: an exact token, or `None`.
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

/// A passive event received at the edge, published on `yagra.events` for core to match
/// against event rules. The `message` field is the single normalized text rules bite on
/// (for traps it is rendered as `"<trap_oid> oid=value; …"`); the structured fields are
/// preserved for display. All detail fields are `#[serde(default)]` so the message stays
/// N/N-1 tolerant (ADR-017).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventMsg {
    /// Receiver-generated id (idempotency / tracing).
    pub event_id: Uuid,
    /// What kind of event this is.
    pub kind: EventKind,
    /// Reception time at the edge, as Unix time in milliseconds (UTC).
    pub at_unix_ms: i64,
    /// Datagram source address (`None` for webhooks — they correlate via the source binding).
    #[serde(default)]
    pub source_ip: Option<IpAddr>,
    /// Which poller pool received it, if known.
    #[serde(default)]
    pub pool: Option<String>,
    /// Normalized text the match rules run against (≤ 4096 chars, lossy UTF-8).
    pub message: String,
    /// Syslog facility (decoded from PRI), if present.
    #[serde(default)]
    pub facility: Option<u8>,
    /// Syslog severity (decoded from PRI), if present. Named to avoid confusion with
    /// the alert severity a matching rule assigns.
    #[serde(default)]
    pub syslog_severity: Option<u8>,
    /// Syslog HOSTNAME field, if present.
    #[serde(default)]
    pub hostname: Option<String>,
    /// Syslog APP-NAME / TAG field, if present.
    #[serde(default)]
    pub app_name: Option<String>,
    /// The trap's snmpTrapOID (v1 mapped per RFC 3584), if this is a trap.
    #[serde(default)]
    pub trap_oid: Option<String>,
    /// Trap varbinds as dotted-OID → rendered-value pairs (capped at the receiver).
    #[serde(default)]
    pub varbinds: Vec<(String, String)>,
    /// Whether the original message was clipped to the size cap.
    #[serde(default)]
    pub truncated: bool,
    /// The **original datagram**, base64-encoded (ADR-034 forwarding). Every other field on this
    /// message is lossy — the text is lossy-UTF-8 and clipped to 4096 chars, and only the first 32
    /// varbinds survive — so byte-exact forwarding to an external collector needs the bytes
    /// themselves. Pollers attach this for syslog/trap; `None` for webhooks and from an N-1 poller
    /// that predates forwarding (core then falls back to re-rendering from the parsed fields).
    ///
    /// Use [`encode_raw`] / [`EventMsg::raw_bytes`] rather than encoding at the call site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// Source port of the datagram. Kept alongside `source_ip` because a forwarding target may want
    /// the full peer address; `None` for webhooks and from an N-1 poller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_port: Option<u16>,
}

/// Encode a raw datagram for [`EventMsg::raw`] (RFC 4648 standard base64, with padding).
#[must_use]
pub fn encode_raw(bytes: &[u8]) -> String {
    data_encoding::BASE64.encode(bytes)
}

impl EventMsg {
    /// Decode [`EventMsg::raw`] back to the original datagram. Returns `None` when the producer
    /// attached no raw payload, or when the payload is not valid base64 (a corrupt field must not
    /// take down the consumer — the caller falls back to re-rendering from the parsed fields).
    #[must_use]
    pub fn raw_bytes(&self) -> Option<Vec<u8>> {
        let raw = self.raw.as_deref()?;
        data_encoding::BASE64.decode(raw.as_bytes()).ok()
    }
}

// ── Flow records (Phase 3, ADR-031) — edge-received NetFlow/IPFIX/sFlow, pre-aggregated ─────

/// A batch of edge-aggregated flow records for one bucket window, published on `yagra.flows`
/// for core to write to ClickHouse (ADR-031).
///
/// The poller receives raw NetFlow/IPFIX/sFlow datagrams, folds identical 5-tuples within the
/// bucket window, and keeps only the **top-N by bytes** — so the high-cardinality flow tuple
/// stays bounded on the wire and **never reaches the TSDB** (the cardinality invariant that
/// motivates the whole ADR). Flow is a best-effort, loss-tolerant tier (ADR-017): a failed
/// publish is dropped, not buffered. All detail fields are `#[serde(default)]` for N/N-1
/// tolerance. Core resolves `exporter_ip` → node via its own inventory, so the poller need not
/// know which node an exporter maps to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowBatch {
    /// Poller that received and aggregated the flows.
    pub poller_id: String,
    /// Pool the poller belongs to.
    pub pool: String,
    /// Source address of the export datagrams (the monitored device). Core maps this to a node.
    pub exporter_ip: IpAddr,
    /// Bucket start as Unix time in milliseconds (UTC), aligned to `bucket_secs`.
    pub bucket_start_ms: i64,
    /// Aggregation window width in seconds (e.g. 60).
    pub bucket_secs: u32,
    /// Top-N aggregated records for this bucket, ordered by bytes descending.
    pub records: Vec<FlowRecord>,
    /// Count of distinct flows dropped/folded beyond the top-N (or key) cap (observability).
    #[serde(default)]
    pub dropped: u32,
}

/// One aggregated flow within a [`FlowBatch`]: a 5-tuple (+ ingress ifIndex / ToS) with summed
/// byte/packet/flow counts over the bucket window. Addresses are `IpAddr` (v4 or v6 — never
/// assume v4). `src_as`/`dst_as` are reserved for a later increment (`0` = unknown until then).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowRecord {
    /// Source address.
    pub src_ip: IpAddr,
    /// Destination address.
    pub dst_ip: IpAddr,
    /// Source transport port (0 for non-port protocols).
    pub src_port: u16,
    /// Destination transport port (0 for non-port protocols).
    pub dst_port: u16,
    /// IP protocol number (6 = TCP, 17 = UDP, 1 = ICMP, …).
    pub proto: u8,
    /// IP type-of-service / DSCP byte, if the exporter provided it.
    #[serde(default)]
    pub tos: u8,
    /// Ingress interface ifIndex, if the exporter provided it (`0` = unknown).
    #[serde(default)]
    pub if_index: u32,
    /// Source autonomous-system number (reserved; ADR-031 Increment 3, `0` = unknown).
    #[serde(default)]
    pub src_as: u32,
    /// Destination autonomous-system number (reserved; ADR-031 Increment 3, `0` = unknown).
    #[serde(default)]
    pub dst_as: u32,
    /// Bytes observed over the bucket window.
    pub bytes: u64,
    /// Packets observed over the bucket window.
    pub packets: u64,
    /// Number of original flow records folded into this row.
    pub flows: u32,
}

// ── Raw flow datagrams (ADR-034 Increment 2) — verbatim relay for forwarding ────────────────

/// Which flow-export wire format a datagram carries. Also the poller listener's protocol selector
/// (`yagra_poller::flow::FlowProto` is an alias of this) so the value on the wire and the value the
/// listener was configured with can never drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawFlowProto {
    /// NetFlow v5 / v9 / IPFIX (template-based).
    Netflow,
    /// sFlow v5 (packet sampling).
    Sflow,
}

impl RawFlowProto {
    /// Stable string form (matches the serde tag; also the metric label and the `kind` filter field).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Netflow => "netflow",
            Self::Sflow => "sflow",
        }
    }
}

/// One received flow-export datagram relayed **verbatim**, published on
/// [`crate::subjects::flows_raw`] for core's forwarder (ADR-034 Increment 2).
///
/// This is deliberately *not* a second copy of [`FlowBatch`]. The batch is edge-aggregated —
/// 1-minute buckets, top-N by bytes, identical 5-tuples folded, and every field outside the
/// aggregation key (TCP flags, ToS, ifIndex, next-hop, per-flow start/end times) discarded — so a
/// downstream collector could never be given back what the exporter actually sent. Forwarding
/// promises "what Yagra received, unchanged", which only the original bytes can satisfy. Both
/// streams therefore ride the bus: the aggregate for ClickHouse (ADR-031), the datagram for the tee.
///
/// A poller publishes these continuously once a flow listener is bound — there is no capture toggle,
/// because a toggle would make forwarding fidelity a function of configuration rather than a
/// property of the system. The cost is the raw datagram volume on the bus (a NetFlow v9 export is
/// ~1400 bytes carrying ~30 records, so ~370 kbit/s at 1000 flows/s); see DEPLOYMENT.md.
///
/// Best-effort, loss-tolerant tier like the rest of flow (ADR-017): a failed publish is counted and
/// dropped, never buffered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawFlowDatagram {
    /// Poller that received the datagram.
    pub poller_id: String,
    /// Which poller pool received it, if the poller declares one.
    #[serde(default)]
    pub pool: Option<String>,
    /// Source address of the datagram — the exporting device.
    pub exporter_ip: IpAddr,
    /// Source port of the datagram.
    #[serde(default)]
    pub src_port: u16,
    /// The wire format, so core decodes with the right parser without sniffing.
    pub proto: RawFlowProto,
    /// Reception time at the edge, as Unix time in milliseconds (UTC).
    pub at_unix_ms: i64,
    /// The original datagram, base64-encoded. Encode with [`encode_raw`], decode with
    /// [`RawFlowDatagram::datagram`].
    pub bytes: String,
}

impl RawFlowDatagram {
    /// Decode [`Self::bytes`] back to the original datagram. Returns `None` when the payload is not
    /// valid base64 — a corrupt field must not take down the consumer.
    #[must_use]
    pub fn datagram(&self) -> Option<Vec<u8>> {
        data_encoding::BASE64.decode(self.bytes.as_bytes()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_frame_round_trips_and_tolerates_missing_and_unknown_fields() {
        let open = RelayFrame {
            poller_id: "edge-1".into(),
            session: Uuid::from_u128(7),
            seq: 0,
            open: Some(RelayTarget {
                node_id: NodeId(Uuid::from_u128(9)),
                target: "192.0.2.10".parse().expect("ip"),
                port: 22,
            }),
            bytes: encode_raw(b"SSH-2.0-x"),
            close: false,
            refused: None,
        };
        let json = serde_json::to_string(&open).expect("serialize");
        assert_eq!(
            serde_json::from_str::<RelayFrame>(&json).expect("decode"),
            open
        );
        assert_eq!(open.slice().as_deref(), Some(&b"SSH-2.0-x"[..]));

        // An older or newer writer: only the required fields, plus one nobody knows.
        let bare: RelayFrame = serde_json::from_str(
            r#"{"poller_id":"edge-1","session":"00000000-0000-0000-0000-000000000007","seq":3,"window":9}"#,
        )
        .expect("decode");
        assert_eq!(bare.open, None);
        assert!(!bare.close);
        assert_eq!(bare.slice(), Some(Vec::new()));
        let bad = RelayFrame {
            bytes: "!!".into(),
            ..bare
        };
        assert_eq!(bad.slice(), None);
        const { assert!(RELAY_CHUNK_BYTES * 4 / 3 + 1024 < 1024 * 1024) };
    }

    /// ADR-143 Inc.2: what core keeps from a result's row names. The accepting cases come first — a
    /// clean name passes untouched and a dirty one is cleaned rather than dropped — because a rule
    /// tested only by what it removes is satisfied by one that removes everything.
    #[test]
    fn row_names_are_cleaned_capped_and_empty_ones_dropped_on_receipt() {
        use yagra_common::row_names::{ROW_NAMES_MAX, ROW_NAME_MAX_CHARS};
        let n = |row: u32, name: &str| RowName {
            metric: "cisco_mem_used".to_owned(),
            row,
            name: name.to_owned(),
        };

        assert_eq!(RowName::cleaned(&[n(1, "I/O")]), vec![n(1, "I/O")]);
        assert_eq!(
            RowName::cleaned(&[n(2, "MPU\tBoard\n0")]),
            vec![n(2, "MPU Board 0")]
        );
        assert!(
            RowName::cleaned(&[n(3, " \u{7} ")]).is_empty(),
            "nothing is left of it, so it is no name at all"
        );
        let long = "x".repeat(ROW_NAME_MAX_CHARS + 1);
        assert_eq!(
            RowName::cleaned(&[n(4, &long)])[0].name.chars().count(),
            ROW_NAME_MAX_CHARS
        );

        let cap = u32::try_from(ROW_NAMES_MAX).expect("the cap fits a row key");
        let many: Vec<RowName> = (0..=cap).map(|i| n(i, "pool")).collect();
        let kept = RowName::cleaned(&many);
        assert_eq!(kept.len(), ROW_NAMES_MAX, "one past the cap is dropped");
        assert_eq!(
            kept.last().map(|r| r.row),
            Some(cap - 1),
            "and the one dropped is the one past the cap"
        );

        // A name with nothing left in it does not use up a place under the cap.
        let mut padded = vec![n(9_999, "  ")];
        padded.extend((0..cap).map(|i| n(i, "pool")));
        assert_eq!(RowName::cleaned(&padded).len(), ROW_NAMES_MAX);
    }
    use std::net::Ipv4Addr;

    fn sample_job() -> PollJob {
        PollJob::icmp(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IcmpCheck::default(),
            30,
        )
    }

    #[test]
    fn job_round_trips_through_json() {
        let job = sample_job();
        let json = serde_json::to_string(&job).unwrap();
        let back: PollJob = serde_json::from_str(&json).unwrap();
        assert_eq!(job, back);
    }

    #[test]
    fn trace_context_round_trips_and_is_omitted_when_empty() {
        // Tracing off (the default): an empty carrier must not appear on the wire, so there's zero
        // steady-state cost and an N-1 peer sees exactly the old shape (skip_serializing_if).
        let job = sample_job();
        assert!(job.trace_context.is_empty());
        let json = serde_json::to_string(&job).unwrap();
        assert!(
            !json.contains("trace_context"),
            "empty trace context must be omitted from the wire: {json}"
        );

        // Tracing on: a populated W3C context round-trips intact so the poller can rebuild the
        // parent span from it.
        let traceparent = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        let mut traced = sample_job();
        traced
            .trace_context
            .insert("traceparent".to_owned(), traceparent.to_owned());
        let json = serde_json::to_string(&traced).unwrap();
        assert!(json.contains("traceparent"));
        let back: PollJob = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.trace_context.get("traceparent").map(String::as_str),
            Some(traceparent)
        );
    }

    #[test]
    fn unknown_and_removed_fields_are_tolerated() {
        // Both directions of ADR-017 at once: an N-1 producer still stamps the removed
        // `schema_version`, and a newer one added a field we don't know. Neither may fail.
        let json = r#"{
            "schema_version": 1,
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "target": "10.0.0.1",
            "check": { "kind": "icmp", "count": 3, "timeout_ms": 1000 },
            "interval_secs": 30,
            "future_field": "ignored"
        }"#;
        let job: PollJob = serde_json::from_str(json).unwrap();
        assert_eq!(job.interval_secs, 30);
        assert!(!job.probe_identity); // N-1: absent identity-probe flag defaults off
        assert!(!job.on_demand); // N-1: an older core's job is a scheduled one (ADR-149)
    }

    /// ADR-149: `on_demand` is invisible on the wire while off — a scheduled job's bytes are what an
    /// N-1 poller has always read — survives the trip when on, and never reaches a working-set job.
    #[test]
    fn on_demand_is_omitted_while_off_and_round_trips_when_on() {
        let job = sample_job();
        assert!(!job.on_demand);
        let json = serde_json::to_string(&job).unwrap();
        assert!(
            !json.contains("on_demand"),
            "a scheduled job's wire shape is unchanged: {json}"
        );

        let mut asked = sample_job();
        asked.on_demand = true;
        let json = serde_json::to_string(&asked).unwrap();
        assert!(json.contains(r#""on_demand":true"#), "{json}");
        let back: PollJob = serde_json::from_str(&json).unwrap();
        assert!(back.on_demand);

        assert!(
            !JobSpec::from_job(&asked).to_job(Uuid::nil()).on_demand,
            "a working-set job is the schedule's, even when built from an asked-for one"
        );
    }

    #[test]
    fn snmp_table_job_round_trips_with_snake_case_tag() {
        let job = PollJob::snmp_table(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
            SnmpTableCheck {
                community: "public".into(),
                columns: vec![SnmpColumn {
                    metric_name: "if_hc_in_octets".into(),
                    oid: "1.3.6.1.2.1.31.1.1.1.6".into(),
                    kind: MetricKind::Counter,
                }],
                meta_columns: vec![SnmpMetaColumn {
                    field: InterfaceField::Name,
                    oid: "1.3.6.1.2.1.31.1.1.1.1".into(),
                }],
                timeout_ms: 2000,
            },
            60,
        );
        let json = serde_json::to_string(&job).unwrap();
        assert!(json.contains("\"kind\":\"snmp_table\""));
        let back: PollJob = serde_json::from_str(&json).unwrap();
        assert_eq!(job, back);
    }

    #[test]
    fn snmp_v3_table_job_round_trips_with_snake_case_tag() {
        let job = PollJob::snmp_v3_table(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3)),
            SnmpV3TableCheck {
                auth: SnmpV3Auth {
                    user: "monitor".into(),
                    security_level: "authpriv".into(),
                    auth_protocol: Some("sha256".into()),
                    auth_key: Some("auth-pass".into()),
                    priv_protocol: Some("aes256".into()),
                    priv_key: Some("priv-pass".into()),
                },
                columns: vec![SnmpColumn {
                    metric_name: "if_hc_in_octets".into(),
                    oid: "1.3.6.1.2.1.31.1.1.1.6".into(),
                    kind: MetricKind::Counter,
                }],
                meta_columns: vec![SnmpMetaColumn {
                    field: InterfaceField::Name,
                    oid: "1.3.6.1.2.1.31.1.1.1.1".into(),
                }],
                timeout_ms: 2000,
            },
            60,
        );
        let json = serde_json::to_string(&job).unwrap();
        assert!(json.contains("\"kind\":\"snmp_v3_table\""));
        let back: PollJob = serde_json::from_str(&json).unwrap();
        assert_eq!(job, back);
    }

    /// 🚨 The v3 wire contract: the six USM fields sit at the **top level** of the check object,
    /// beside `kind` and the check's own fields — never nested under a key.
    ///
    /// ADR-084 replaced eight verbatim copies of those six fields with one flattened
    /// [`SnmpV3Auth`]. `#[serde(flatten)]` makes that invisible on the wire, which is the point —
    /// and also why it needs pinning here. Every other v3 test in this file round-trips through
    /// Rust, and a round-trip is exactly what a nested `"auth": { … }` would still pass: the new
    /// core would write it and read it back happily while every N-1 poller stopped decoding v3
    /// jobs mid-rollout, the one failure ADR-017 forbids.
    ///
    /// Asserted on the **key set**, and for a `None`-heavy check as well as a full one, because
    /// flatten also decides whether an absent optional field is emitted as `null` or dropped —
    /// a second way the object could change shape without any Rust-side test noticing.
    #[test]
    fn the_v3_usm_fields_stay_at_the_top_level_of_the_check_object() {
        let keys_of = |spec: &CheckSpec| {
            let v = serde_json::to_value(spec).unwrap();
            let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        let usm = [
            "auth_key",
            "auth_protocol",
            "priv_key",
            "priv_protocol",
            "security_level",
            "user",
        ];

        let full = CheckSpec::SnmpV3(SnmpV3Check {
            auth: SnmpV3Auth {
                user: "monitor".into(),
                security_level: "authpriv".into(),
                auth_protocol: Some("sha256".into()),
                auth_key: Some("auth-pass".into()),
                priv_protocol: Some("aes256".into()),
                priv_key: Some("priv-pass".into()),
            },
            oids: vec!["1.3.6.1.2.1.1.3.0".into()],
            columns: Vec::new(),
            timeout_ms: 2000,
        });
        let full_keys = keys_of(&full);
        for k in usm {
            assert!(
                full_keys.iter().any(|got| got == k),
                "`{k}` must be a top-level key of the v3 check, got {full_keys:?}"
            );
        }

        // noauth: the four optionals are `None`. Whatever the answer is — emitted as `null` or
        // omitted — it must be the *same* answer flatten gave before, so pin it rather than
        // assume it.
        let bare = CheckSpec::SnmpV3(SnmpV3Check {
            auth: SnmpV3Auth {
                user: "monitor".into(),
                security_level: "noauth".into(),
                ..SnmpV3Auth::default()
            },
            oids: vec!["1.3.6.1.2.1.1.3.0".into()],
            columns: Vec::new(),
            timeout_ms: 2000,
        });
        assert_eq!(
            keys_of(&bare),
            full_keys,
            "an absent optional must not change the v3 check's key set"
        );
    }

    #[test]
    fn snmp_v3_table_check_defaults_are_forward_compatible() {
        // An N-1 producer that omits every newer optional field (auth/priv, meta_columns,
        // timeout) still deserializes with safe defaults (ADR-017).
        let json = r#"{
            "kind": "snmp_v3_table",
            "user": "monitor",
            "security_level": "noauth",
            "columns": [
                { "metric_name": "if_hc_in_octets", "oid": "1.3.6.1.2.1.31.1.1.1.6" }
            ]
        }"#;
        let check: CheckSpec = serde_json::from_str(json).unwrap();
        let CheckSpec::SnmpV3Table(t) = check else {
            panic!("expected snmp_v3_table variant");
        };
        assert_eq!(t.auth.user, "monitor");
        assert!(t.auth.auth_protocol.is_none());
        assert!(t.auth.priv_key.is_none());
        assert!(t.meta_columns.is_empty());
        assert_eq!(t.timeout_ms, default_snmp_timeout_ms());
        assert_eq!(t.columns[0].kind, MetricKind::Gauge); // column kind defaults to gauge
    }

    #[test]
    fn meraki_collect_job_round_trips_with_snake_case_tag() {
        let job = PollJob::meraki_collect(
            Uuid::nil(),
            MerakiCollectCheck {
                org_id: "123456".into(),
                meraki_org_uuid: Uuid::nil(),
                tier: MerakiTier::Uplink,
                base_url: "https://api.meraki.com".into(),
                api_key: "k-plaintext".into(),
                devices: vec![MerakiDeviceRef {
                    serial: "Q2XX-XXXX-XXXX".into(),
                    node_id: NodeId::from(Uuid::nil()),
                }],
                network_ids: vec!["N_1".into()],
                per_page: 1000,
                target_rps: 2.0,
                timeout_ms: 30_000,
                port_names: false,
                ssid_statuses: false,
                ssid_only: false,
                neighbors: false,
                budget_secs: 0,
            },
            300,
        );
        let json = serde_json::to_string(&job).unwrap();
        assert!(json.contains("\"kind\":\"meraki_collect\""));
        assert!(json.contains("\"tier\":\"uplink\""));
        // The key travels, and `{:?}` of the whole job does not show it.
        assert!(json.contains("k-plaintext"));
        let debug = format!("{job:?}");
        assert!(debug.contains("api_key: \"<redacted>\""), "{debug}");
        assert!(!debug.contains("k-plaintext"), "{debug}");
        let back: PollJob = serde_json::from_str(&json).unwrap();
        assert_eq!(job, back);
        // Sentinels: node_id carries the org handle; target is unspecified (the collector uses
        // check.base_url, not this address).
        assert_eq!(back.target, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    }

    #[test]
    fn meraki_collect_check_defaults_are_forward_compatible() {
        // A producer that omits the newer optional fields still deserializes with safe defaults.
        let json = r#"{
            "org_id":"123456",
            "meraki_org_uuid":"00000000-0000-0000-0000-000000000000",
            "tier":"availability",
            "base_url":"https://api.meraki.com",
            "api_key":"x"
        }"#;
        let c: MerakiCollectCheck = serde_json::from_str(json).unwrap();
        assert!(c.devices.is_empty());
        assert!(c.network_ids.is_empty());
        assert_eq!(c.per_page, 1000);
        assert_eq!(c.target_rps, 2.0);
        assert_eq!(c.timeout_ms, 30_000);
        assert!(
            !c.port_names,
            "a producer that never heard of port names asks for none"
        );
    }

    /// ADR-167. The switch-port tier travels as its token, and the port-name flag with it — and an
    /// unknown field from a newer core costs nothing.
    #[test]
    fn a_switch_port_collect_round_trips_and_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "org_id":"123456",
            "meraki_org_uuid":"00000000-0000-0000-0000-000000000000",
            "tier":"switch_ports",
            "base_url":"https://api.meraki.com",
            "api_key":"x",
            "port_names":true,
            "a_field_from_a_newer_core":[1,2,3]
        }"#;
        let c: MerakiCollectCheck = serde_json::from_str(json).unwrap();
        assert_eq!(c.tier, MerakiTier::SwitchPorts);
        assert!(c.port_names);
        assert!(
            !c.neighbors,
            "a core from before ADR-181 asks for no neighbours"
        );
        let back: MerakiCollectCheck =
            serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    /// ADR-181. The neighbour flag travels with the switch-port tier.
    #[test]
    fn a_switch_port_collect_carries_the_neighbour_flag() {
        let json = r#"{
            "org_id":"123456",
            "meraki_org_uuid":"00000000-0000-0000-0000-000000000000",
            "tier":"switch_ports",
            "base_url":"https://api.meraki.com",
            "api_key":"x",
            "neighbors":true
        }"#;
        let c: MerakiCollectCheck = serde_json::from_str(json).unwrap();
        assert!(c.neighbors);
        assert!(!c.port_names);
        let back: MerakiCollectCheck =
            serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    /// ADR-168. The wireless tier travels as its token and the SSID-read flag with it; a producer
    /// that never heard of the flag asks for no SSID read, and an unknown field costs nothing.
    #[test]
    fn a_wireless_collect_round_trips_and_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "org_id":"123456",
            "meraki_org_uuid":"00000000-0000-0000-0000-000000000000",
            "tier":"wireless",
            "base_url":"https://api.meraki.com",
            "api_key":"x",
            "ssid_statuses":true,
            "a_field_from_a_newer_core":{"x":1}
        }"#;
        let c: MerakiCollectCheck = serde_json::from_str(json).unwrap();
        assert_eq!(c.tier, MerakiTier::Wireless);
        assert!(c.ssid_statuses);
        assert!(!c.port_names);
        let back: MerakiCollectCheck =
            serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);

        let older = r#"{"org_id":"1","meraki_org_uuid":"00000000-0000-0000-0000-000000000000",
            "tier":"wireless","base_url":"https://api.meraki.com","api_key":"x"}"#;
        let c: MerakiCollectCheck = serde_json::from_str(older).unwrap();
        assert!(
            !c.ssid_statuses,
            "a producer that never heard of it asks for none"
        );
        assert!(!c.ssid_only, "nor for an SSID read on its own");
    }

    /// ADR-169 decision 2. The SSID read on its own travels as the wireless tier with both flags; a
    /// consumer from before `ssid_only` decodes it as a wireless round that reads the SSIDs too,
    /// which is still a correct collect.
    #[test]
    fn an_ssid_read_on_its_own_round_trips_and_an_older_poller_reads_it_as_a_round() {
        let json = r#"{
            "org_id":"123456",
            "meraki_org_uuid":"00000000-0000-0000-0000-000000000000",
            "tier":"wireless",
            "base_url":"https://api.meraki.com",
            "api_key":"x",
            "ssid_statuses":true,
            "ssid_only":true
        }"#;
        let c: MerakiCollectCheck = serde_json::from_str(json).unwrap();
        assert!(c.ssid_statuses && c.ssid_only);
        let back: MerakiCollectCheck =
            serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);

        // What a poller from before the flag sees: the same object with the field it cannot name
        // dropped — a wireless round with the SSID read.
        #[derive(serde::Deserialize)]
        struct Older {
            tier: MerakiTier,
            ssid_statuses: bool,
        }
        let older: Older = serde_json::from_str(json).unwrap();
        assert_eq!(older.tier, MerakiTier::Wireless);
        assert!(older.ssid_statuses);
    }

    #[test]
    fn snmp_column_kind_defaults_to_gauge_when_absent() {
        // Forward-compat: a column without an explicit kind defaults rather than failing.
        let col: SnmpColumn = serde_json::from_str(r#"{"metric_name":"x","oid":"1.2.3"}"#).unwrap();
        assert_eq!(col.kind, MetricKind::Gauge);
    }

    #[test]
    fn poll_result_without_interfaces_defaults_empty() {
        // N-1: an older poller's PollResult has no `interfaces` field — new core must
        // default it to empty rather than failing to deserialize (ADR-017).
        let json = r#"{
            "schema_version": 1,
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "samples": []
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.interfaces.is_empty());
        assert!(result.sys_descr.is_none()); // N-1: older poller sends no sysDescr
    }

    #[test]
    fn sample_counter_and_interface_helpers_set_kind_and_ifindex() {
        let c = Sample::counter("if_hc_in_octets", 5.0);
        assert_eq!(c.kind, MetricKind::Counter);
        assert_eq!(c.ifindex, None);

        let i = Sample::interface("if_hc_in_octets", IfIndex(4), 9.0, MetricKind::Counter);
        assert_eq!(i.ifindex, Some(IfIndex(4)));
        assert_eq!(i.kind, MetricKind::Counter);
    }

    #[test]
    fn discovery_job_with_credentials_round_trips() {
        let job = DiscoveryJob {
            scan_id: Uuid::nil(),
            targets: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))],
            communities: vec!["public".into()],
            credentials: vec![
                DiscoveryCredential {
                    cred_ref: Uuid::nil(),
                    community: Some("secret-community".into()),
                    v3: None,
                },
                DiscoveryCredential {
                    cred_ref: Uuid::nil(),
                    community: None,
                    v3: Some(DiscoveryV3 {
                        user: "monitor".into(),
                        security_level: "authpriv".into(),
                        auth_protocol: Some("sha256".into()),
                        auth_key: Some("a-pass".into()),
                        priv_protocol: Some("aes256".into()),
                        priv_key: Some("p-pass".into()),
                    }),
                },
            ],
            timeout_ms: 2000,
            snmp_when_unreachable: false,
        };
        let json = serde_json::to_string(&job).unwrap();
        let back: DiscoveryJob = serde_json::from_str(&json).unwrap();
        assert_eq!(job, back);
    }

    #[test]
    fn old_discovery_messages_default_new_fields() {
        // N-1 (ADR-017): an older core's job has no `credentials`; an older poller's
        // single result has no progress fields — it must read as a *final* snapshot.
        let job: DiscoveryJob = serde_json::from_str(
            r#"{
                "scan_id": "00000000-0000-0000-0000-000000000000",
                "targets": ["10.0.0.1"],
                "communities": ["public"]
            }"#,
        )
        .unwrap();
        assert!(job.credentials.is_empty());
        // ADR-068 Inc.3. The one field whose default is *not* the new behaviour: an N-1 core asked
        // for a sweep that probes SNMP everywhere, and an upgraded poller must keep doing that for
        // it rather than quietly narrowing what an older deployment discovers.
        assert!(
            job.snmp_when_unreachable,
            "a job from a core that predates the ICMP gate must still probe silent addresses"
        );

        let result: DiscoveryResult = serde_json::from_str(
            r#"{
                "scan_id": "00000000-0000-0000-0000-000000000000",
                "found": [{"address": "10.0.0.1", "reachable": true}]
            }"#,
        )
        .unwrap();
        assert!(result.done, "missing done must default to true");
        assert_eq!(result.probed, 0);
        assert_eq!(result.found[0].matched_credential, None);
    }

    #[test]
    fn event_msg_round_trips_through_json() {
        let event = EventMsg {
            event_id: Uuid::nil(),
            kind: EventKind::Syslog,
            at_unix_ms: 1_700_000_000_000,
            source_ip: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))),
            pool: Some("default".into()),
            message: "link down on ge-0/0/1".into(),
            facility: Some(23),
            syslog_severity: Some(4),
            hostname: Some("edge-sw1".into()),
            app_name: Some("chassisd".into()),
            trap_oid: None,
            varbinds: Vec::new(),
            truncated: false,
            raw: Some(encode_raw(b"<188>link down on ge-0/0/1")),
            src_port: Some(54_321),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"kind\":\"syslog\""));
        let back: EventMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(event, back);
        // The raw payload survives the round trip byte-for-byte — that is the whole point of
        // carrying it (ADR-034): re-rendering from the parsed fields is lossy.
        assert_eq!(
            back.raw_bytes().as_deref(),
            Some(&b"<188>link down on ge-0/0/1"[..])
        );
    }

    #[test]
    fn event_msg_without_raw_decodes_to_none_and_omits_the_field() {
        let event = EventMsg {
            event_id: Uuid::nil(),
            kind: EventKind::Webhook,
            at_unix_ms: 0,
            source_ip: None,
            pool: None,
            message: "alert".into(),
            facility: None,
            syslog_severity: None,
            hostname: None,
            app_name: None,
            trap_oid: None,
            varbinds: Vec::new(),
            truncated: false,
            raw: None,
            src_port: None,
        };
        let json = serde_json::to_string(&event).unwrap();
        // `skip_serializing_if` keeps the common (webhook / no-capture) case off the wire entirely.
        assert!(!json.contains("\"raw\""), "{json}");
        assert!(!json.contains("\"src_port\""), "{json}");
        assert_eq!(event.raw_bytes(), None);
    }

    #[test]
    fn corrupt_raw_payload_decodes_to_none_instead_of_panicking() {
        let mut event = EventMsg {
            event_id: Uuid::nil(),
            kind: EventKind::Syslog,
            at_unix_ms: 0,
            source_ip: None,
            pool: None,
            message: "x".into(),
            facility: None,
            syslog_severity: None,
            hostname: None,
            app_name: None,
            trap_oid: None,
            varbinds: Vec::new(),
            truncated: false,
            raw: Some("!!!not base64!!!".into()),
            src_port: None,
        };
        assert_eq!(event.raw_bytes(), None);
        event.raw = Some(encode_raw(&[0xff, 0x00, 0xfe]));
        assert_eq!(event.raw_bytes(), Some(vec![0xff, 0x00, 0xfe]));
    }

    #[test]
    fn minimal_event_msg_defaults_optional_fields() {
        // N/N-1 (ADR-017): a producer that sends only the required fields (or an older
        // schema without the detail fields) still deserializes; extras are ignored.
        let json = r#"{
            "schema_version": 1,
            "event_id": "00000000-0000-0000-0000-000000000000",
            "kind": "trap",
            "at_unix_ms": 0,
            "message": "1.3.6.1.6.3.1.1.5.3",
            "future_field": "ignored"
        }"#;
        let event: EventMsg = serde_json::from_str(json).unwrap();
        assert_eq!(event.kind, EventKind::Trap);
        assert!(event.source_ip.is_none());
        assert!(event.varbinds.is_empty());
        assert!(!event.truncated);
        // N-1 poller (pre-ADR-034): no raw payload — core falls back to re-rendering.
        assert!(event.raw.is_none());
        assert!(event.src_port.is_none());
    }

    #[test]
    fn event_kind_str_matches_serde_tag() {
        for kind in [EventKind::Syslog, EventKind::Trap, EventKind::Webhook] {
            let tag = serde_json::to_string(&kind).unwrap();
            assert_eq!(tag, format!("\"{}\"", kind.as_str()));
        }
    }

    #[test]
    fn flow_batch_round_trips_through_json() {
        let batch = FlowBatch {
            poller_id: "edge-1".into(),
            pool: "default".into(),
            exporter_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            bucket_start_ms: 1_700_000_000_000,
            bucket_secs: 60,
            records: vec![FlowRecord {
                src_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
                dst_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3)),
                src_port: 40000,
                dst_port: 443,
                proto: 6,
                tos: 0,
                if_index: 2,
                src_as: 0,
                dst_as: 0,
                bytes: 8192,
                packets: 12,
                flows: 4,
            }],
            dropped: 7,
        };
        let json = serde_json::to_string(&batch).unwrap();
        let back: FlowBatch = serde_json::from_str(&json).unwrap();
        assert_eq!(batch, back);
    }

    #[test]
    fn minimal_flow_record_defaults_optional_fields() {
        // N/N-1 (ADR-017): a producer that predates tos/if_index/as fields still deserializes.
        let json = r#"{
            "src_ip": "10.0.0.2",
            "dst_ip": "2001:db8::1",
            "src_port": 40000,
            "dst_port": 443,
            "proto": 6,
            "bytes": 8192,
            "packets": 12,
            "flows": 4,
            "future_field": "ignored"
        }"#;
        let rec: FlowRecord = serde_json::from_str(json).unwrap();
        assert_eq!(rec.tos, 0);
        assert_eq!(rec.if_index, 0);
        assert_eq!(rec.src_as, 0);
        assert_eq!(rec.dst_as, 0);
        assert!(rec.dst_ip.is_ipv6()); // v6 addresses parse (never assume v4)
    }

    #[test]
    fn minimal_flow_batch_defaults_dropped() {
        let json = r#"{
            "schema_version": 1,
            "poller_id": "edge-1",
            "pool": "default",
            "exporter_ip": "192.168.1.1",
            "bucket_start_ms": 0,
            "bucket_secs": 60,
            "records": []
        }"#;
        let batch: FlowBatch = serde_json::from_str(json).unwrap();
        assert_eq!(batch.dropped, 0); // defaulted
        assert!(batch.records.is_empty());
    }

    #[test]
    fn raw_flow_datagram_round_trips_and_decodes_to_the_original_bytes() {
        // A NetFlow v9 header's leading bytes include 0x00 — the payload must survive as *bytes*,
        // which is the whole reason it is base64 rather than a string field.
        let original = [0x00u8, 0x09, 0x00, 0x01, 0xff, 0xfe, 0x00, 0x7f];
        let dg = RawFlowDatagram {
            poller_id: "edge-1".into(),
            pool: Some("tokyo".into()),
            exporter_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            src_port: 51_234,
            proto: RawFlowProto::Netflow,
            at_unix_ms: 1_700_000_000_000,
            bytes: encode_raw(&original),
        };
        let json = serde_json::to_string(&dg).unwrap();
        assert!(json.contains("\"proto\":\"netflow\""), "{json}");
        let back: RawFlowDatagram = serde_json::from_str(&json).unwrap();
        assert_eq!(dg, back);
        assert_eq!(back.datagram().unwrap(), original.to_vec());
    }

    #[test]
    fn minimal_raw_flow_datagram_defaults_pool_and_port() {
        let json = r#"{
            "schema_version": 1,
            "poller_id": "edge-1",
            "exporter_ip": "2001:db8::1",
            "proto": "sflow",
            "at_unix_ms": 0,
            "bytes": "",
            "future_field": "ignored"
        }"#;
        let dg: RawFlowDatagram = serde_json::from_str(json).unwrap();
        assert_eq!(dg.pool, None);
        assert_eq!(dg.src_port, 0);
        assert!(dg.exporter_ip.is_ipv6()); // never assume v4
        assert_eq!(dg.datagram().unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn corrupt_raw_flow_payload_decodes_to_none_instead_of_panicking() {
        let dg = RawFlowDatagram {
            poller_id: "edge-1".into(),
            pool: None,
            exporter_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            src_port: 0,
            proto: RawFlowProto::Netflow,
            at_unix_ms: 0,
            bytes: "not base64!!".into(),
        };
        assert!(dg.datagram().is_none());
    }

    #[test]
    fn raw_flow_proto_str_matches_serde_tag() {
        for proto in [RawFlowProto::Netflow, RawFlowProto::Sflow] {
            let tag = serde_json::to_string(&proto).unwrap();
            assert_eq!(tag, format!("\"{}\"", proto.as_str()));
        }
    }

    #[test]
    fn sample_builds_thin_label_series_key() {
        let node = NodeId::from(Uuid::nil());
        let s = Sample::gauge("icmp_rtt_ms", 12.5);
        assert_eq!(s.series_key(node).ifindex, None);

        let iface = Sample {
            metric: "if_in_octets".into(),
            ifindex: Some(IfIndex(3)),
            value: 1000.0,
            kind: MetricKind::Counter,
        };
        let key = iface.series_key(node);
        assert_eq!(key.ifindex, Some(IfIndex(3)));
    }

    // ── Distributed poller pool (ADR-009/020) — working-set wire contract ────────────

    fn sample_node_jobs() -> NodeJobs {
        NodeJobs {
            node_id: NodeId::from(Uuid::nil()),
            specs: vec![JobSpec::from_job(&sample_job())],
        }
    }

    #[test]
    fn unknown_check_spec_tag_in_snapshot_chunk_drops_only_that_spec() {
        // The N-1 guarantee that makes adding a CheckSpec variant safe on the working-set path.
        // A SyncMsg is decoded whole, so an unknown `check.kind` anywhere inside a chunk used to
        // fail the entire chunk → seq gap → resync → same chunk → infinite loop, stalling ALL of
        // that poller's polling. It must now cost exactly the one spec nobody understands.
        let json = r#"{
            "type": "snapshot_chunk",
            "poller_id": "edge-1",
            "epoch": "00000000-0000-0000-0000-000000000000",
            "seq": 7,
            "chunk_index": 0,
            "chunk_total": 1,
            "nodes": [{
                "node_id": "00000000-0000-0000-0000-000000000000",
                "specs": [
                    {"node_id":"00000000-0000-0000-0000-000000000000","target":"192.0.2.1",
                     "check":{"kind":"icmp","count":3,"timeout_ms":1000},"interval_secs":60},
                    {"node_id":"00000000-0000-0000-0000-000000000000","target":"192.0.2.1",
                     "check":{"kind":"quantum_tunnel","frobnicate":true},"interval_secs":60}
                ]
            }]
        }"#;

        let msg: SyncMsg = serde_json::from_str(json).expect("chunk must still decode");
        let SyncMsg::SnapshotChunk(snap) = msg else {
            panic!("expected a snapshot chunk");
        };
        assert_eq!(snap.seq, 7, "the chunk's sequence must survive intact");
        assert_eq!(snap.nodes.len(), 1);
        assert_eq!(
            snap.nodes[0].specs.len(),
            1,
            "the known icmp spec is kept and only the unknown one is dropped"
        );
        assert!(matches!(snap.nodes[0].specs[0].check, CheckSpec::Icmp(_)));
    }

    #[test]
    fn unknown_check_spec_tag_in_delta_upsert_drops_only_that_spec() {
        // Deltas carry NodeJobs too, so the same tolerance must hold on the incremental path —
        // otherwise a delta gap forces the resync this whole mechanism exists to avoid.
        let json = r#"{
            "type": "delta",
            "poller_id": "edge-1",
            "epoch": "00000000-0000-0000-0000-000000000000",
            "seq": 8,
            "upserts": [{
                "node_id": "00000000-0000-0000-0000-000000000000",
                "specs": [
                    {"node_id":"00000000-0000-0000-0000-000000000000","target":"192.0.2.1",
                     "check":{"kind":"from_the_future"},"interval_secs":60}
                ]
            }]
        }"#;

        let msg: SyncMsg = serde_json::from_str(json).expect("delta must still decode");
        let SyncMsg::Delta(delta) = msg else {
            panic!("expected a delta");
        };
        assert_eq!(delta.seq, 8);
        assert_eq!(delta.upserts.len(), 1);
        assert!(
            delta.upserts[0].specs.is_empty(),
            "the only spec was undecodable, so the node ends up with no work — not an error"
        );
    }

    #[test]
    fn poll_result_without_poller_id_defaults_none() {
        // N-1 (ADR-017): a PollResult from a poller that doesn't stamp provenance has no
        // `poller_id` — new core must default it to None, not fail to deserialize.
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable"
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.poller_id.is_none());
        assert!(result.samples.is_empty());
        // Same N-1 rule for the trace context: an older poller sends none → defaults to empty.
        assert!(result.trace_context.is_empty());
    }

    #[test]
    fn poll_result_with_poller_id_round_trips() {
        let result = PollResult {
            samples: vec![Sample::gauge("icmp_rtt_ms", 5.0)],
            poller_id: Some("edge-poller-1".into()),
            ..PollResult::new(
                Uuid::nil(),
                NodeId::from(Uuid::nil()),
                42,
                CheckOutcome::Reachable,
            )
        };
        let json = serde_json::to_string(&result).unwrap();
        let back: PollResult = serde_json::from_str(&json).unwrap();
        assert_eq!(result, back);
        assert_eq!(back.poller_id.as_deref(), Some("edge-poller-1"));
    }

    /// ADR-143's row names. An N-1 poller sends none; a result without any keeps exactly the wire
    /// form it had; and names survive the round trip in the order they were read.
    #[test]
    fn poll_result_row_names_tolerate_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "some_future_field": 42
        }"#;
        let mut result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.row_names.is_empty());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("row_names"), "{wire}");

        result.row_names = vec![
            RowName {
                metric: "cisco_mem_used".into(),
                row: 2,
                name: "I/O".into(),
            },
            RowName {
                metric: "cisco_cemp_mem_used".into(),
                row: 227_729_484,
                name: "DP System memory".into(),
            },
        ];
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(back.row_names, result.row_names);
    }

    /// ADR-038's two new result fields, both N-1 sensitive in the same way `dns_chain` was.
    #[test]
    fn poll_result_neighbor_fields_tolerate_missing_and_unknown_fields() {
        // An N-1 poller sends neither field. `observational` must default to *false*, or every
        // pre-upgrade result would stop driving alerts.
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "some_future_field": 42
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.neighbors.is_none());
        assert!(
            !result.observational,
            "an older poller's results must keep driving liveness"
        );

        // And an ordinary result's wire form is byte-identical to what it was before the fields
        // existed: both are skipped when unset.
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("neighbors"), "{wire}");
        assert!(!wire.contains("observational"), "{wire}");
    }

    /// ADR-208's identity field. An N-1 poller sends no `sys_name`; a result without one keeps
    /// exactly the wire form it had; and a probed one survives the round trip.
    #[test]
    fn poll_result_sys_name_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "sys_object_id": "1.3.6.1.4.1.9.1.516",
            "some_future_field": 42
        }"#;
        let mut result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.sys_name.is_none());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("sys_name"), "{wire}");

        result.sys_name = Some("sw-01".to_owned());
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(back.sys_name.as_deref(), Some("sw-01"));
    }

    /// ADR-140's identity field. An N-1 poller sends no `sys_object_id`; a result without one keeps
    /// exactly the wire form it had; and a probed one survives the round trip.
    #[test]
    fn poll_result_sys_object_id_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "sys_descr": "Cisco IOS Software",
            "some_future_field": 42
        }"#;
        let mut result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.sys_object_id.is_none());
        assert_eq!(result.sys_descr.as_deref(), Some("Cisco IOS Software"));
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("sys_object_id"), "{wire}");

        result.sys_object_id = Some("1.3.6.1.4.1.9.1.516".to_owned());
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(back.sys_object_id.as_deref(), Some("1.3.6.1.4.1.9.1.516"));
    }

    /// ADR-138 Increment 4's field. An N-1 poller sends none; a result without one keeps its wire
    /// form; a probed one survives the round trip — and it travels **beside** `os_version`, never
    /// in it, which is what keeps an N-1 core from writing it as a full version.
    #[test]
    fn poll_result_os_version_without_patch_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "sys_descr": "S5731-S48T4X",
            "some_future_field": 42
        }"#;
        let mut result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.os_version_without_patch.is_none());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("os_version"), "{wire}");

        result.os_version_without_patch = Some("5.170 (V200R021C00SPC100)".to_owned());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains(r#""os_version":"#), "{wire}");
        let back: PollResult = serde_json::from_str(&wire).unwrap();
        assert_eq!(
            back.os_version_without_patch.as_deref(),
            Some("5.170 (V200R021C00SPC100)")
        );
        assert_eq!(back.os_version, None);
    }

    /// ADR-147's field. An N-1 poller sends no `serial_number`; a result without one keeps exactly
    /// the wire form it had; and a probed one — a stack's members joined — survives the round trip.
    #[test]
    fn poll_result_serial_number_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "sys_descr": "Cisco IOS Software, C2960X Software",
            "some_future_field": 42
        }"#;
        let mut result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.serial_number.is_none());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("serial_number"), "{wire}");

        result.serial_number = Some("FCW1929B68S, FCW1931A06Z".to_owned());
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(
            back.serial_number.as_deref(),
            Some("FCW1929B68S, FCW1931A06Z")
        );
    }

    /// ADR-147 Increment 6's field, the same three ways: absent from an N-1 poller, absent from the
    /// wire when unset, and a probed model survives the round trip.
    #[test]
    fn poll_result_hardware_model_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "sys_descr": "Cisco Controller",
            "some_future_field": 42
        }"#;
        let mut result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.hardware_model.is_none());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("hardware_model"), "{wire}");

        result.hardware_model = Some("AIR-CT3504-K9".to_owned());
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(back.hardware_model.as_deref(), Some("AIR-CT3504-K9"));
    }

    /// ADR-138 Increment 8's field, the same three ways: absent from an N-1 poller (a full read),
    /// absent from the wire when unset, and a set mark survives the round trip.
    #[test]
    fn poll_result_identity_partial_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "sys_descr": "Cisco Controller",
            "some_future_field": 42
        }"#;
        let mut result: PollResult = serde_json::from_str(json).unwrap();
        assert!(
            !result.identity_partial,
            "an N-1 poller's read is a full one"
        );
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("identity_partial"), "{wire}");

        result.identity_partial = true;
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert!(back.identity_partial);
    }

    /// `None` (no set observed) and `Some(empty)` (this device has no neighbours) must survive the
    /// wire as different values — core writes nothing for the first and replaces the stored set for
    /// the second, so collapsing them would make one failed walk erase a node's whole adjacency.
    #[test]
    fn an_empty_neighbor_set_is_distinct_from_no_set_on_the_wire() {
        let mut result: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable"}"#,
        )
        .unwrap();
        result.neighbors = Some(yagra_common::NeighborSet::default());
        result.observational = true;
        let wire = serde_json::to_string(&result).unwrap();
        let back: PollResult = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.neighbors, Some(yagra_common::NeighborSet::default()));
        assert!(back.observational);
    }

    /// ADR-158 A10's field. An N-1 poller never sends it, so its optical results stay unjudged; an
    /// ordinary result's wire form does not change; and a result that sets it keeps it.
    #[test]
    fn judge_samples_tolerates_missing_and_unknown_fields() {
        let mut result: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable","observational":true,
                "a_field_from_a_newer_poller":1}"#,
        )
        .unwrap();
        assert!(result.observational);
        assert!(
            !result.judge_samples,
            "an N-1 poller's observational result must stay out of the threshold rules"
        );
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("judge_samples"), "{wire}");

        result.judge_samples = true;
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert!(back.observational && back.judge_samples);
    }

    /// ADR-164 decision 18's field. An N-1 poller never sends it; an ordinary result's wire form does
    /// not change; a report keeps what it says; and a report written by a **newer** poller — a
    /// failure token this build has never heard of, a field inside the report it does not know —
    /// still decodes, because losing the reason is acceptable and losing "the collect failed" is
    /// not.
    #[test]
    fn a_meraki_collect_report_tolerates_missing_and_unknown_fields() {
        let mut result: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable",
                "a_field_from_a_newer_poller":1}"#,
        )
        .unwrap();
        assert_eq!(result.meraki_collect, None);
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("meraki_collect"), "{wire}");

        result.meraki_collect = Some(MerakiCollectReport {
            org: Uuid::from_u128(7),
            tier: MerakiTier::Availability,
            failure: Some("auth".to_owned()),
            listing: None,
            cut_short: Vec::new(),
            complete: Vec::new(),
        });
        let wire = serde_json::to_string(&result).unwrap();
        for absent in ["listing", "cut_short", "complete"] {
            assert!(
                !wire.contains(absent),
                "an absent {absent} stays off the wire: {wire}"
            );
        }
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
        assert_eq!(back.meraki_collect, result.meraki_collect);

        let newer: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable","observational":true,
                "meraki_collect":{"org":"00000000-0000-0000-0000-000000000007",
                  "tier":"availability","failure":"a_token_from_the_future",
                  "retry_in_secs":30}}"#,
        )
        .unwrap();
        let report = newer.meraki_collect.expect("the report");
        assert_eq!(report.failure.as_deref(), Some("a_token_from_the_future"));

        // A success names no failure at all.
        let ok: MerakiCollectReport = serde_json::from_str(
            r#"{"org":"00000000-0000-0000-0000-000000000007","tier":"uplink"}"#,
        )
        .unwrap();
        assert_eq!(ok.failure, None);
        assert_eq!(ok.listing, None);

        // ADR-164 decision 25: the failed listing travels, and an unknown one is still read.
        let named: MerakiCollectReport = serde_json::from_str(
            r#"{"org":"00000000-0000-0000-0000-000000000007","tier":"uplink",
                "failure":"upstream","listing":"a_listing_from_the_future"}"#,
        )
        .unwrap();
        assert_eq!(named.failure.as_deref(), Some("upstream"));
        assert_eq!(named.listing.as_deref(), Some("a_listing_from_the_future"));
    }

    /// ADR-299: the job and its report survive a field and a reason of a newer build, and a result
    /// without a report is what it always was.
    #[test]
    fn a_cloud_collect_and_its_report_tolerate_a_newer_build() {
        let org = Uuid::from_u128(7);
        let check = CloudCollectCheck {
            org,
            provider: CloudProvider::Mist,
            api_host: "api.mist.com".to_owned(),
            org_id: "an-org".to_owned(),
            token: "a-token".to_owned(),
            devices: vec![CloudDeviceRef {
                key: "02:00:00:00:00:01".to_owned(),
                node_id: NodeId::from(Uuid::from_u128(1)),
            }],
            timeout_ms: 30_000,
            budget_secs: 0,
        };
        assert_eq!(check.budget(), CLOUD_COLLECT_MAX);
        let job = PollJob::cloud_collect(Uuid::nil(), check, 300);
        assert_eq!(job.node_id.as_uuid(), org);
        assert_eq!(job.check.secret_literals(), ["a-token"]);
        let mut wire = serde_json::to_value(&job).unwrap();
        assert_eq!(wire["check"]["kind"], "cloud_collect");
        wire["check"]["later"] = 1.into();
        assert_eq!(
            serde_json::from_value::<PollJob>(wire.clone()).unwrap(),
            job
        );
        // From a core that never heard of the budget.
        wire["check"].as_object_mut().unwrap().remove("budget_secs");
        assert_eq!(serde_json::from_value::<PollJob>(wire).unwrap(), job);

        let mut result = PollResult::new(Uuid::nil(), job.node_id, 0, CheckOutcome::Reachable);
        let mut wire = serde_json::to_value(&result).unwrap();
        assert!(wire.get("cloud_collect").is_none());
        wire["cloud_collect"] = serde_json::json!({"org": org, "failure": "later", "more": 1});
        result.cloud_collect = Some(CloudCollectReport {
            org,
            failure: Some("later".to_owned()),
            requests: 0,
        });
        assert_eq!(serde_json::from_value::<PollResult>(wire).unwrap(), result);
    }

    #[test]
    fn a_collect_part_tolerates_unknown_fields() {
        let check: MerakiCollectCheck = serde_json::from_value(serde_json::json!({
            "org_id": "1", "meraki_org_uuid": Uuid::nil(), "tier": MerakiTier::Availability,
            "base_url": "https://api.meraki.com", "api_key": "k",
        }))
        .unwrap();
        assert_eq!(check.budget(), MERAKI_COLLECT_MAX);
        let long = MerakiCollectCheck {
            budget_secs: u32::MAX,
            ..check.clone()
        };
        assert_eq!(long.budget(), COLLECT_LONGEST);
        let part = CollectPart {
            poller_id: "edge-1".to_owned(),
            index: 0,
            total: 2,
            job: PollJob::meraki_collect(Uuid::nil(), check, 300),
        };
        let mut wire = serde_json::to_value(&part).unwrap();
        wire["later"] = 1.into();
        assert_eq!(serde_json::from_value::<CollectPart>(wire).unwrap(), part);
    }

    /// The size [`CloudDeviceRef`] is kept to: an organization of this size needs no parts.
    #[test]
    fn ten_thousand_cloud_devices_fit_one_message() {
        let one = CloudDeviceRef {
            key: "02:00:00:00:00:01".to_owned(),
            node_id: NodeId::from(Uuid::from_u128(u128::MAX)),
        };
        let bytes = serde_json::to_vec(&vec![one; 10_000]).unwrap().len();
        assert!(bytes < 1_000_000, "{bytes}");
    }

    /// ADR-043's result field, N-1 sensitive in exactly the way `neighbors` was.
    #[test]
    fn an_l3_result_field_tolerates_missing_and_unknown_fields() {
        // An N-1 poller sends no `l3` at all.
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "some_future_field": 42
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.l3.is_none());

        // A result that carries no L3 snapshot is byte-identical to what it was before the field
        // existed — the whole point of `skip_serializing_if` here.
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("l3"), "{wire}");
    }

    /// `None` (no snapshot observed) and `Some(empty)` (this device reports no addresses) must
    /// survive the wire as different values, for the same reason the neighbour set must: core
    /// writes nothing for the first and *replaces* the stored snapshot for the second. Collapse
    /// them and one failed walk erases a node's addressing — and, one derivation later, every link
    /// that node was part of.
    #[test]
    fn an_empty_l3_snapshot_is_distinct_from_no_snapshot_on_the_wire() {
        let mut result: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable"}"#,
        )
        .unwrap();
        result.l3 = Some(yagra_common::L3Snapshot::default());
        result.observational = true;
        let wire = serde_json::to_string(&result).unwrap();
        let back: PollResult = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.l3, Some(yagra_common::L3Snapshot::default()));
        assert_ne!(
            back.l3, None,
            "an empty observation is still an observation"
        );
        assert!(back.observational);
    }

    /// An L3 check from an N-1 core (or one that gains a field later) still decodes.
    #[test]
    fn an_l3_check_tolerates_missing_and_unknown_fields() {
        let v2c: SnmpL3Check =
            serde_json::from_str(r#"{"community":"public","future":1}"#).unwrap();
        assert!(v2c.columns.is_empty());
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());
        let v3: SnmpV3L3Check =
            serde_json::from_str(r#"{"user":"monitor","security_level":"authpriv"}"#).unwrap();
        assert!(v3.auth.auth_key.is_none() && v3.columns.is_empty());

        // The tags are what an N-1 poller skips on, so they must be the expected snake_case.
        let spec = CheckSpec::SnmpL3(v2c);
        let wire = serde_json::to_string(&spec).unwrap();
        assert!(wire.contains(r#""kind":"snmp_l3""#), "{wire}");
        let spec3 = CheckSpec::SnmpV3L3(v3);
        let wire3 = serde_json::to_string(&spec3).unwrap();
        assert!(wire3.contains(r#""kind":"snmp_v3_l3""#), "{wire3}");
    }

    /// ADR-201's result field: an N-1 poller sends none, and a result without one is byte-identical.
    #[test]
    fn a_vlans_result_field_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "some_future_field": 42
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.vlans.is_none());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("vlans"), "{wire}");

        // An empty snapshot is an observation and survives the wire as one.
        let mut r = result;
        r.vlans = Some(yagra_common::VlanSnapshot::default());
        let back: PollResult = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back.vlans, Some(yagra_common::VlanSnapshot::default()));
    }

    /// ADR-201's checks: a future field is ignored, an unknown dialect still decodes, and the tags
    /// an N-1 poller skips on are the expected snake_case.
    #[test]
    fn a_vlan_check_tolerates_missing_and_unknown_fields() {
        let v2c: SnmpVlanCheck =
            serde_json::from_str(r#"{"community":"public","dialect":"cisco","future":1}"#).unwrap();
        assert_eq!(v2c.dialect, yagra_common::VlanDialect::Cisco);
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());
        let v3: SnmpV3VlanCheck = serde_json::from_str(
            r#"{"user":"monitor","security_level":"authpriv","dialect":"juniper"}"#,
        )
        .unwrap();
        assert_eq!(v3.dialect, yagra_common::VlanDialect::Unknown);
        let wire = serde_json::to_string(&CheckSpec::SnmpVlans(v2c)).unwrap();
        assert!(wire.contains(r#""kind":"snmp_vlans""#), "{wire}");
        let wire3 = serde_json::to_string(&CheckSpec::SnmpV3Vlans(v3)).unwrap();
        assert!(wire3.contains(r#""kind":"snmp_v3_vlans""#), "{wire3}");
    }

    /// ADR-303's checks and result fields: the same N-1 contract as the VLAN walk's.
    #[test]
    fn a_mac_table_check_and_its_results_tolerate_missing_and_unknown_fields() {
        let v2c: SnmpFdbCheck =
            serde_json::from_str(r#"{"community":"public","dialect":"cisco","future":1}"#).unwrap();
        assert_eq!(v2c.dialect, yagra_common::FdbDialect::Cisco);
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());
        let v3: SnmpV3FdbCheck = serde_json::from_str(
            r#"{"user":"monitor","security_level":"authpriv","dialect":"newer"}"#,
        )
        .unwrap();
        assert_eq!(v3.dialect, yagra_common::FdbDialect::Unknown);
        let wire = serde_json::to_string(&CheckSpec::SnmpFdb(v2c)).unwrap();
        assert!(wire.contains(r#""kind":"snmp_fdb""#), "{wire}");
        let wire3 = serde_json::to_string(&CheckSpec::SnmpV3Fdb(v3)).unwrap();
        assert!(wire3.contains(r#""kind":"snmp_v3_fdb""#), "{wire3}");

        let mut r = PollResult::new(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            0,
            CheckOutcome::Reachable,
        );
        let quiet = serde_json::to_string(&r).unwrap();
        assert!(
            !quiet.contains("fdb") && !quiet.contains("arp_hosts"),
            "{quiet}"
        );
        r.fdb = Some(yagra_common::FdbSnapshot::default());
        r.arp_hosts = Some(yagra_common::ArpHosts::default());
        let back: PollResult = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!((back.fdb, back.arp_hosts), (r.fdb, r.arp_hosts));
    }

    /// ADR-062's optical check, N-1 sensitive in the same way every other check spec is.
    #[test]
    fn an_optical_check_tolerates_missing_and_unknown_fields() {
        let v2c: SnmpOpticalCheck =
            serde_json::from_str(r#"{"community":"public","future":1}"#).unwrap();
        assert!(v2c.probes.is_empty());
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());
        let v3: SnmpV3OpticalCheck =
            serde_json::from_str(r#"{"user":"monitor","security_level":"authpriv"}"#).unwrap();
        assert!(v3.auth.auth_key.is_none() && v3.probes.is_empty());

        // A probe may name only one of the two readings — that is how an operator disabling one
        // half of the built-in template reaches the poller.
        let probe: OpticalProbe =
            serde_json::from_str(r#"{"flavor":"huawei","rx_metric":"if_rx_power_dbm"}"#).unwrap();
        assert_eq!(probe.flavor, yagra_common::OpticalFlavor::Huawei);
        assert!(probe.tx_metric.is_none());

        // The tags are what an N-1 poller skips on, so they must be the expected snake_case.
        let spec = CheckSpec::SnmpOptical(v2c);
        let wire = serde_json::to_string(&spec).unwrap();
        assert!(wire.contains(r#""kind":"snmp_optical""#), "{wire}");
        let spec3 = CheckSpec::SnmpV3Optical(v3);
        let wire3 = serde_json::to_string(&spec3).unwrap();
        assert!(wire3.contains(r#""kind":"snmp_v3_optical""#), "{wire3}");
    }

    /// `DiscoveredInterface` decodes both N-1 directions (ADR-063 Inc.1).
    ///
    /// The producer half is the one that matters here: an **older poller** publishes a record with
    /// no `if_duplex` / `if_type` at all, and a new core must read it as "not known" rather than
    /// failing — because a failure would take the whole `PollResult` with it. The `schema_version`
    /// key is sent on purpose; it is what an N-1 producer actually puts on the wire (the field was
    /// removed from the structs but old binaries still write it), and ignoring it is the property.
    /// ADR-139 Inc.5's field. An N-1 poller sends no `serial_number`; a device without one keeps the
    /// wire form it had (an N-1 core reads it as before); and a read one survives the round trip.
    #[test]
    fn a_discovered_device_serial_number_tolerates_missing_and_unknown_fields() {
        let json = r#"{"address":"192.0.2.10","reachable":true,"sysdescr":"x","future_field":1}"#;
        let mut dev: DiscoveredDevice = serde_json::from_str(json).unwrap();
        assert!(dev.serial_number.is_none());
        let wire = serde_json::to_string(&dev).unwrap();
        assert!(!wire.contains("serial_number"), "{wire}");

        dev.serial_number = Some("FCW0000A0AA, FCW0000B0BB".to_owned());
        let back: DiscoveredDevice =
            serde_json::from_str(&serde_json::to_string(&dev).unwrap()).unwrap();
        assert_eq!(
            back.serial_number.as_deref(),
            Some("FCW0000A0AA, FCW0000B0BB")
        );
    }

    #[test]
    fn a_discovery_result_tolerates_missing_and_unknown_fields() {
        // The N-1 producer: a poller that predates ADR-068 Inc.2 sends no `cancelled`. The default
        // must be `false`, and that is not merely a safe default — it is *true* of such a poller.
        // It never received the stop, so it really did run to completion, and core reading
        // "finished, not cancelled" reports what happened rather than guessing.
        let old: DiscoveryResult =
            serde_json::from_str(r#"{"scan_id":"00000000-0000-0000-0000-000000000001","found":[],"schema_version":1,"future_field":"x"}"#)
                .unwrap();
        assert!(old.done, "an old poller's single message still completes");
        assert!(
            !old.cancelled,
            "absent `cancelled` must read as 'it finished', which is what an old poller did"
        );
        assert_eq!((old.probed, old.total), (0, 0));

        let stopped = DiscoveryResult {
            scan_id: Uuid::from_u128(1),
            found: Vec::new(),
            probed: 96,
            total: 254,
            done: true,
            cancelled: true,
        };
        let wire = serde_json::to_string(&stopped).unwrap();
        assert!(wire.contains(r#""cancelled":true"#), "{wire}");
        assert_eq!(
            serde_json::from_str::<DiscoveryResult>(&wire).unwrap(),
            stopped
        );
    }

    #[test]
    fn a_discovery_cancel_tolerates_unknown_fields() {
        // A newer core may add fields; an older poller must still act on the id rather than drop
        // the message — dropping it would leave the sweep running with the UI saying "stopping…".
        let c: DiscoveryCancel = serde_json::from_str(
            r#"{"scan_id":"00000000-0000-0000-0000-000000000009","reason":"operator","schema_version":1}"#,
        )
        .unwrap();
        assert_eq!(c.scan_id, Uuid::from_u128(9));
    }

    #[test]
    fn a_discovered_interface_tolerates_missing_and_unknown_fields() {
        let old: DiscoveredInterface =
            serde_json::from_str(r#"{"ifindex":7,"schema_version":1,"future_field":"x"}"#).unwrap();
        assert_eq!(old.ifindex, IfIndex(7));
        assert!(
            old.if_duplex.is_none(),
            "absent duplex must read as unknown"
        );
        assert!(old.if_type.is_none(), "absent ifType must read as unknown");
        assert!(old.if_name.is_none() && old.if_speed.is_none());

        // And the populated case round-trips under the tokens the DB column also uses, so a
        // rename here would be caught rather than silently writing rows core cannot parse back.
        let full = DiscoveredInterface {
            ifindex: IfIndex(7),
            if_name: Some("GE0/0/1".to_owned()),
            if_alias: Some("Internet".to_owned()),
            if_speed: Some(100_000_000),
            if_duplex: Some(Duplex::Full),
            if_type: Some(yagra_common::IF_TYPE_ETHERNET_CSMACD),
            if_media: Some("1000BASE-T".to_owned()),
            transceiver_model: None,
            rx_power_low_dbm: None,
            rx_power_high_dbm: None,
            tx_power_low_dbm: None,
            tx_power_high_dbm: None,
        };
        let wire = serde_json::to_string(&full).unwrap();
        assert!(wire.contains(r#""if_duplex":"full""#), "{wire}");
        assert_eq!(
            serde_json::from_str::<DiscoveredInterface>(&wire).unwrap(),
            full
        );
    }

    /// Every optical dialect survives the wire under a stable token.
    ///
    /// The token is the N/N-1 contract: a core that learns a new dialect sends a tag an older
    /// poller cannot parse, and `de_lenient_specs` then drops **that one spec** rather than the
    /// chunk. Renaming an existing one would instead make every current poller silently stop
    /// collecting optics, with no error anywhere.
    #[test]
    fn every_optical_flavor_round_trips_under_a_stable_token() {
        for flavor in yagra_common::OpticalFlavor::ALL {
            let probe = OpticalProbe {
                flavor,
                rx_metric: Some("if_rx_power_dbm".to_owned()),
                tx_metric: None,
                temp_metric: Some("cisco_temp_c".to_owned()),
            };
            let wire = serde_json::to_string(&probe).unwrap();
            let back: OpticalProbe = serde_json::from_str(&wire).unwrap();
            assert_eq!(back, probe, "{flavor:?} did not round trip");
        }
        // Pinned literally: these strings are the wire, not an implementation detail.
        let wire = serde_json::to_string(&OpticalProbe {
            flavor: yagra_common::OpticalFlavor::EntitySensor,
            rx_metric: None,
            tx_metric: None,
            temp_metric: None,
        })
        .unwrap();
        assert!(wire.contains(r#""flavor":"entity_sensor""#), "{wire}");
        // ADR-070's dialect, pinned the same way. The standard one above must keep its token or
        // every deployed poller silently stops collecting optics; this one must keep its token for
        // the same reason from the day it ships.
        let wire = serde_json::to_string(&OpticalProbe {
            flavor: yagra_common::OpticalFlavor::CiscoEntitySensor,
            rx_metric: None,
            tx_metric: None,
            temp_metric: None,
        })
        .unwrap();
        assert!(wire.contains(r#""flavor":"cisco_entity_sensor""#), "{wire}");
    }

    /// An N-1 core sends no `temp_metric`; a probe without it must still decode (ADR-070).
    ///
    /// The mirror case — a new core sending it to an old poller — is covered by serde ignoring
    /// unknown fields, which every message here relies on and no lint enforces.
    #[test]
    fn an_optical_probe_tolerates_a_missing_temp_metric() {
        let json = r#"{"flavor":"entity_sensor","rx_metric":"if_rx_power_dbm"}"#;
        let probe: OpticalProbe = serde_json::from_str(json).expect("N-1 probe decodes");
        assert_eq!(probe.rx_metric.as_deref(), Some("if_rx_power_dbm"));
        assert_eq!(probe.tx_metric, None);
        assert_eq!(probe.temp_metric, None);
        // And a field this binary has never heard of does not fail the decode either.
        let json = r#"{"flavor":"entity_sensor","some_future_reading":"x"}"#;
        let probe: OpticalProbe = serde_json::from_str(json).expect("unknown field tolerated");
        assert_eq!(probe.temp_metric, None);
    }

    /// ADR-043 Increment 3's result field, N-1 sensitive in exactly the way `l3` was.
    #[test]
    fn an_arp_result_field_tolerates_missing_and_unknown_fields() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "some_future_field": 42
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.arp.is_none());

        // A result that carries no ARP summary is byte-identical to what it was before the field
        // existed. Note the needle: `"arp"` with quotes, because `at_unix_ms` and `trace_context`
        // both contain the bare letters.
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("\"arp\""), "{wire}");

        // And `None` vs `Some(empty)` survives the wire as two different answers, for the third
        // time and the same reason: core writes nothing for the first and replaces the stored
        // summary for the second.
        let mut with = result;
        with.arp = Some(yagra_common::ArpSummary::default());
        with.observational = true;
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.arp, Some(yagra_common::ArpSummary::default()));
        assert!(back.observational);
    }

    /// An ARP check from an N-1 core (or one that gains a field later) still decodes, and its row
    /// budget falls back to the value `yagra-common` declares rather than to zero.
    #[test]
    fn an_arp_check_tolerates_missing_and_unknown_fields() {
        let v2c: SnmpArpCheck =
            serde_json::from_str(r#"{"community":"public","future":1}"#).unwrap();
        assert!(v2c.columns.is_empty());
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());
        // A zero here would mean "walk nothing" and the feature would silently collect no data.
        assert_eq!(
            usize::try_from(v2c.max_rows).unwrap(),
            yagra_common::MAX_ARP_WALK_ROWS,
            "the wire default must be the constant yagra-common declares"
        );
        let v3: SnmpV3ArpCheck =
            serde_json::from_str(r#"{"user":"monitor","security_level":"authpriv"}"#).unwrap();
        assert!(v3.auth.auth_key.is_none() && v3.columns.is_empty());
        assert_eq!(v3.max_rows, v2c.max_rows);

        // The tags are what an N-1 poller skips on, so they must be the expected snake_case.
        let wire = serde_json::to_string(&CheckSpec::SnmpArp(v2c)).unwrap();
        assert!(wire.contains(r#""kind":"snmp_arp""#), "{wire}");
        let wire3 = serde_json::to_string(&CheckSpec::SnmpV3Arp(v3)).unwrap();
        assert!(wire3.contains(r#""kind":"snmp_v3_arp""#), "{wire3}");
    }

    /// A result from an N-1 poller carries no routing snapshot, and one that does still round-trips.
    #[test]
    fn a_poll_result_without_routing_is_byte_identical_to_today() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable",
            "some_future_field": 42
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.routing.is_none());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("\"routing\""), "{wire}");

        // `None` vs `Some(empty)` survives the wire as two different answers, for the fourth time
        // and the same reason: core writes nothing for the first and replaces the stored snapshot
        // for the second.
        let mut with = result;
        with.routing = Some(yagra_common::RoutingSnapshot::default());
        with.observational = true;
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.routing, Some(yagra_common::RoutingSnapshot::default()));
        assert!(back.observational);
    }

    /// A result from an N-1 poller carries no AP inventory and is byte-identical to today, and an
    /// empty inventory survives the wire as "this controller manages no APs" (ADR-064).
    #[test]
    fn a_poll_result_without_an_ap_inventory_is_byte_identical_to_today() {
        let json = r#"{
            "job_id": "00000000-0000-0000-0000-000000000000",
            "node_id": "00000000-0000-0000-0000-000000000000",
            "at_unix_ms": 0,
            "outcome": "reachable"
        }"#;
        let result: PollResult = serde_json::from_str(json).unwrap();
        assert!(result.wlan.is_none());
        let wire = serde_json::to_string(&result).unwrap();
        assert!(!wire.contains("\"wlan\""), "{wire}");

        let mut with = result;
        with.wlan = Some(yagra_common::WlanInventory::default());
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.wlan, Some(yagra_common::WlanInventory::default()));
    }

    /// An AP walk check from an N-1 core (or one that gains a field later) still decodes, with the
    /// dialect and the AP cap falling back to what `yagra-common` declares rather than to zero.
    #[test]
    fn a_wlan_ap_check_tolerates_missing_and_unknown_fields() {
        let v2c: SnmpWlanApCheck =
            serde_json::from_str(r#"{"community":"public","future":1}"#).unwrap();
        assert_eq!(v2c.flavor, yagra_common::WlanFlavor::Huawei);
        // A zero would mean "report no APs" and the feature would silently list nothing.
        assert_eq!(v2c.max_aps, yagra_common::MAX_APS_PER_CONTROLLER_DEFAULT);
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());
        let v3: SnmpV3WlanApCheck =
            serde_json::from_str(r#"{"user":"monitor","security_level":"authpriv"}"#).unwrap();
        assert_eq!(v3.max_aps, v2c.max_aps);

        let wire = serde_json::to_string(&CheckSpec::SnmpWlanAp(v2c)).unwrap();
        assert!(wire.contains(r#""kind":"snmp_wlan_ap""#), "{wire}");
        let wire3 = serde_json::to_string(&CheckSpec::SnmpV3WlanAp(v3)).unwrap();
        assert!(wire3.contains(r#""kind":"snmp_v3_wlan_ap""#), "{wire3}");
    }

    /// The inventory's bounds are payload bounds, so measure them: a controller result built through
    /// [`yagra_common::WlanInventory::bounded`] fits NATS's 1 MiB `max_payload` even when every
    /// string is at the sanitizer's cap, and at realistic lengths the whole hard cap fits
    /// (ADR-064 revision R12).
    ///
    /// 🚨 The first version of this test built the list by hand and measured 1.6 MB at the hard cap —
    /// which is how the byte budget came to exist. A count cap alone does not bound the message.
    #[test]
    fn a_controller_result_at_the_hard_cap_fits_the_bus() {
        let observation = |i: u32, text: &str, ip: &str| {
            let [.., hi, lo] = i.to_be_bytes();
            yagra_common::WlanApObservation {
                mac: yagra_common::ApMac::new([0xff, 0xff, 0xff, 0xff, hi, lo]),
                name: Some(text.to_owned()),
                serial: Some(text.to_owned()),
                model: Some(text.to_owned()),
                sw_version: Some(text.to_owned()),
                ip: Some(ip.parse().unwrap()),
                vendor_group: Some(text.to_owned()),
                run_state: "country_code_mismatch".into(),
                state: yagra_common::WlanApState::NotAssociated,
                clients: Some(u32::MAX),
                cpu_pct: Some(u32::MAX),
                mem_pct: Some(u32::MAX),
                temp_c: Some(i32::MIN),
                cpu_temp_c: Some(i32::MIN),
                power_state: Some(u32::MAX),
                static_ip_enabled: Some(true),
                static_ip: Some(ip.parse().unwrap()),
                // Three radios, every field at its widest: the byte budget has to hold against an
                // AP that reports the most a radio can say, not the least.
                radios: (0..3)
                    .map(|i| yagra_common::WlanRadioObservation {
                        slot: u32::MAX,
                        band: yagra_common::WlanBand::ALL[i],
                        up: Some(true),
                        clients: Some(u32::MAX),
                        channel: Some(u32::MAX),
                        channel_util_pct: Some(u32::MAX),
                        interference_pct: Some(u32::MAX),
                        noise_dbm: Some(i32::MIN),
                        client_signal_dbm: Some(i32::MIN),
                        tx_power_dbm: Some(i32::MIN),
                        in_octets: Some(u64::MAX),
                        out_octets: Some(u64::MAX),
                    })
                    .collect(),
            }
        };
        // The same shape with the numbers a real controller answers, measured on the PoC AC6508:
        // the worst case above widens every integer to prove the budget holds, but an inventory is
        // sized by what devices actually send, and a two-digit temperature is not a ten-digit one.
        let realistic_observation = |i: u32, text: &str, ip: &str| {
            let mut obs = observation(i, text, ip);
            obs.run_state = "normal".into();
            obs.state = yagra_common::WlanApState::Associated;
            obs.clients = Some(25);
            obs.cpu_pct = Some(5);
            obs.mem_pct = Some(66);
            obs.temp_c = None;
            obs.cpu_temp_c = Some(66);
            obs.power_state = Some(1);
            // A Huawei controller has no static-address columns; the Cisco load is measured below.
            obs.static_ip_enabled = None;
            obs.static_ip = None;
            // Two radios with the numbers the measured controller answers. The worst case above
            // gives every AP three at their widest, which is the bound; this is the load.
            obs.radios = [
                (yagra_common::WlanBand::Band2G4, 1, 1, 4),
                (yagra_common::WlanBand::Band5G, 2, 44, 14),
            ]
            .into_iter()
            .map(
                |(band, slot, channel, util)| yagra_common::WlanRadioObservation {
                    slot,
                    band,
                    up: Some(true),
                    clients: Some(13),
                    channel: Some(channel),
                    channel_util_pct: Some(util),
                    interference_pct: Some(3),
                    noise_dbm: Some(-96),
                    client_signal_dbm: Some(-77),
                    tx_power_dbm: Some(23),
                    in_octets: Some(2_555_209_504),
                    out_octets: Some(5_819_880_561),
                },
            )
            .collect();
            obs
        };
        let empty = || -> PollResult {
            serde_json::from_str(
                r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                    "node_id":"00000000-0000-0000-0000-000000000000",
                    "at_unix_ms":0,"outcome":"reachable"}"#,
            )
            .unwrap()
        };
        let hard = yagra_common::MAX_APS_PER_CONTROLLER_HARD;

        // Worst case: every string at its cap, an IPv6 address, every number at its widest.
        let long = "x".repeat(yagra_common::WLAN_TEXT_MAX_CHARS);
        let worst = (0..hard)
            .map(|i| observation(i, &long, "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"))
            .collect();
        let mut result = empty();
        result.wlan = Some(yagra_common::WlanInventory::bounded(
            yagra_common::WlanFlavor::Huawei,
            worst,
            hard,
        ));
        let bytes = serde_json::to_vec(&result).unwrap().len();
        assert!(
            bytes < 1_000_000,
            "a worst-case controller result is {bytes} bytes"
        );
        assert!(result.wlan.as_ref().unwrap().truncated_at.is_some());

        // Realistic lengths (the longest string measured on the PoC was 22 characters), with the
        // two radios a measured AP reports: the **default** cap is kept whole and well inside the
        // budget.
        //
        // 🚨 The hard cap is not, and that is the fact to know rather than a number to raise
        // (ADR-064 Inc.C). Radios roughly double an observation, so a controller asked for both
        // 2,048 APs and their radios does not fit one NATS message however the budget is set —
        // 2,048 of these is about 1.4 MB against a 1 MiB `max_payload`. The list is cut and says
        // where, which is the designed answer; what must never happen is a publish that is
        // silently dropped for being too large.
        let realistic = |n: u32| -> Vec<yagra_common::WlanApObservation> {
            (0..n)
                .map(|i| realistic_observation(i, "AirEngine5776-26-S90001", "10.225.171.227"))
                .collect()
        };
        let default_cap = yagra_common::MAX_APS_PER_CONTROLLER_DEFAULT;
        let mut result = empty();
        result.wlan = Some(yagra_common::WlanInventory::bounded(
            yagra_common::WlanFlavor::Huawei,
            realistic(default_cap),
            default_cap,
        ));
        let inv = result.wlan.as_ref().unwrap();
        assert_eq!(inv.aps.len(), default_cap as usize);
        assert_eq!(inv.truncated_at, None, "the default cap is carried whole");
        let bytes = serde_json::to_vec(&result).unwrap().len();
        assert!(
            bytes < 900_000,
            "a realistic controller result at the default cap is {bytes} bytes"
        );

        // The same for a Cisco controller, which answers the static address (ADR-064 Inc.I) and
        // none of the readings only Huawei has: CPU temperature, power state, radio octets.
        let cisco = (0..default_cap)
            .map(|i| {
                let mut obs = realistic_observation(i, "AIR-AP3802I-Q-K9-S9000", "10.225.171.227");
                obs.run_state = "associated".into();
                obs.cpu_temp_c = None;
                obs.power_state = None;
                obs.static_ip_enabled = Some(true);
                obs.static_ip = obs.ip;
                for radio in &mut obs.radios {
                    radio.in_octets = None;
                    radio.out_octets = None;
                }
                obs
            })
            .collect();
        let mut result = empty();
        result.wlan = Some(yagra_common::WlanInventory::bounded(
            yagra_common::WlanFlavor::CiscoAirespace,
            cisco,
            default_cap,
        ));
        let inv = result.wlan.as_ref().unwrap();
        let bytes = serde_json::to_vec(&result).unwrap().len();
        println!("a realistic Cisco result at the default cap is {bytes} bytes");
        assert_eq!(inv.aps.len(), default_cap as usize, "{bytes} bytes");
        assert_eq!(inv.truncated_at, None, "the default cap is carried whole");
        assert!(bytes < 900_000, "{bytes} bytes");

        // At the hard cap it truncates rather than overflowing, and says so.
        let mut result = empty();
        result.wlan = Some(yagra_common::WlanInventory::bounded(
            yagra_common::WlanFlavor::Huawei,
            realistic(hard),
            hard,
        ));
        let inv = result.wlan.as_ref().unwrap();
        assert_eq!(inv.truncated_at, Some(hard), "and says how many there were");
        assert!(inv.aps.len() >= default_cap as usize, "{}", inv.aps.len());
        let bytes = serde_json::to_vec(&result).unwrap().len();
        assert!(
            bytes < 1_000_000,
            "a realistic controller result at the hard cap is {bytes} bytes"
        );
    }

    /// A routing check from an N-1 core (or one that gains a field later) still decodes, and an
    /// absent probe list means "probe nothing" rather than a panic or an unbounded walk.
    #[test]
    fn a_routing_check_tolerates_missing_and_unknown_fields() {
        let v2c: SnmpRoutingCheck =
            serde_json::from_str(r#"{"community":"public","future":1}"#).unwrap();
        assert!(v2c.columns.is_empty());
        assert!(v2c.route_probes.is_empty());
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());

        let v3: SnmpV3RoutingCheck =
            serde_json::from_str(r#"{"user":"monitor","security_level":"authpriv"}"#).unwrap();
        assert!(v3.auth.auth_key.is_none() && v3.columns.is_empty() && v3.route_probes.is_empty());
        // A job from a core that predates ADR-191 Inc.10 asks nothing new.
        assert!(!v2c.default_route && !v3.default_route);
        let asked: SnmpRoutingCheck =
            serde_json::from_str(r#"{"community":"public","default_route":true}"#).unwrap();
        assert!(asked.default_route);

        // The tags are what an N-1 poller skips on, so they must be the expected snake_case.
        let wire = serde_json::to_string(&CheckSpec::SnmpRouting(v2c)).unwrap();
        assert!(wire.contains(r#""kind":"snmp_routing""#), "{wire}");
        let wire3 = serde_json::to_string(&CheckSpec::SnmpV3Routing(v3)).unwrap();
        assert!(wire3.contains(r#""kind":"snmp_v3_routing""#), "{wire3}");
    }

    /// A probe carries the destination it asks about alongside the OID that encodes it, and both
    /// survive the wire. Losing `target` would leave the poller with rows it cannot attribute.
    #[test]
    fn a_route_probe_round_trips_with_its_target() {
        let probe = SnmpRouteProbe {
            field: RoutingColumn::InetCidrRouteType,
            oid: yagra_common::route_probe_oid(
                "1.3.6.1.2.1.4.24.7.1.8",
                "203.0.113.109".parse().unwrap(),
            ),
            target: "203.0.113.109".parse().unwrap(),
        };
        let back: SnmpRouteProbe =
            serde_json::from_str(&serde_json::to_string(&probe).unwrap()).unwrap();
        assert_eq!(back, probe);
        assert!(back.oid.ends_with(".1.4.203.0.113.109"), "{}", back.oid);
    }

    /// A neighbour check from an N-1 core (or one that gains a field later) still decodes.
    #[test]
    fn neighbor_checks_tolerate_missing_and_unknown_fields() {
        let v2c: SnmpNeighborCheck =
            serde_json::from_str(r#"{"community":"public","future":1}"#).unwrap();
        assert!(v2c.columns.is_empty());
        assert_eq!(v2c.timeout_ms, default_snmp_timeout_ms());
        let v3: SnmpV3NeighborCheck =
            serde_json::from_str(r#"{"user":"monitor","security_level":"authpriv"}"#).unwrap();
        assert!(v3.auth.auth_key.is_none() && v3.columns.is_empty());
    }

    /// The working-set decoder drops a spec it cannot understand rather than failing the chunk —
    /// which is what makes adding these variants safe in *either* upgrade order. Modelled on an
    /// N+1 core sending a variant this build has never heard of.
    #[test]
    fn an_unknown_check_variant_costs_only_its_own_spec() {
        let json = r#"{
            "node_id": "00000000-0000-0000-0000-000000000000",
            "specs": [
              {"node_id":"00000000-0000-0000-0000-000000000000","target":"10.0.0.1",
               "check":{"kind":"icmp","count":3,"timeout_ms":1000},"interval_secs":60},
              {"node_id":"00000000-0000-0000-0000-000000000000","target":"10.0.0.1",
               "check":{"kind":"telepathy","vibes":"good"},"interval_secs":3600}
            ]
        }"#;
        let jobs: NodeJobs = serde_json::from_str(json).unwrap();
        assert_eq!(jobs.specs.len(), 1);
        assert!(matches!(jobs.specs[0].check, CheckSpec::Icmp(_)));
    }

    #[test]
    fn job_spec_from_and_to_job_is_inverse_modulo_identity() {
        let job = PollJob::snmp(
            Uuid::new_v4(),
            NodeId::from(Uuid::new_v4()),
            IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3)),
            SnmpCheck {
                community: "public".into(),
                oids: vec!["1.3.6.1.2.1.1.3.0".into()],
                columns: Vec::new(),
                timeout_ms: 2000,
            },
            45,
        );
        let spec = JobSpec::from_job(&job);
        let new_id = Uuid::new_v4();
        let rebuilt = spec.to_job(new_id);
        // Everything but the per-dispatch identity survives the round-trip.
        assert_eq!(rebuilt.job_id, new_id);
        assert_eq!(rebuilt.credential_ref, None);
        assert_eq!(rebuilt.node_id, job.node_id);
        assert_eq!(rebuilt.target, job.target);
        assert_eq!(rebuilt.check, job.check);
        assert_eq!(rebuilt.interval_secs, job.interval_secs);
        assert_eq!(rebuilt.probe_identity, job.probe_identity);
        // …and from_job(to_job(spec)) is the identity on the spec itself.
        assert_eq!(JobSpec::from_job(&rebuilt), spec);
    }

    #[test]
    fn job_spec_round_trips_through_json() {
        let spec = JobSpec::from_job(&sample_job());
        let json = serde_json::to_string(&spec).unwrap();
        let back: JobSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(spec, back);
    }

    #[test]
    fn job_spec_tolerates_missing_and_unknown_fields() {
        // Old producer: no probe_identity; new producer: an extra field we ignore (ADR-017).
        let json = r#"{
            "node_id": "00000000-0000-0000-0000-000000000000",
            "target": "10.0.0.1",
            "check": { "kind": "icmp", "count": 3, "timeout_ms": 1000 },
            "interval_secs": 30,
            "future_field": "ignored"
        }"#;
        let spec: JobSpec = serde_json::from_str(json).unwrap();
        assert!(!spec.probe_identity);
        assert_eq!(spec.interval_secs, 30);
    }

    #[test]
    fn heartbeat_tolerates_a_missing_leaving_flag() {
        // An N-1 poller sends no `leaving`, and must read as a normal beat rather than failing to
        // decode — a heartbeat that does not parse is a poller core believes is dead.
        let json = r#"{
            "poller_id": "edge-1",
            "pool": "default",
            "incarnation": "00000000-0000-0000-0000-000000000000"
        }"#;
        let hb: HeartbeatMsg = serde_json::from_str(json).unwrap();
        assert!(!hb.leaving);

        // And the flag round-trips when an N poller does set it.
        let mut bye = hb;
        bye.leaving = true;
        let wire = serde_json::to_string(&bye).unwrap();
        let back: HeartbeatMsg = serde_json::from_str(&wire).unwrap();
        assert!(back.leaving);
    }

    /// The site's `status.json` is read straight into [`UpgradeReport`] (ADR-051 Inc.4).
    ///
    /// This is the property that removes a mapping step, so it is the property worth pinning: the
    /// literal below is the shape `docker-compose.poller.yml`'s updater writes, extra fields and
    /// all. If the two ever part company, the field core waits on is silently always `None` and the
    /// prefetch wait quietly goes back to being a fifteen-minute sleep.
    #[test]
    fn a_site_status_file_is_an_upgrade_report_verbatim() {
        let status = r#"{
            "id": "1a2b3c4d-0000-0000-0000-00000000abcd",
            "command": "prefetch",
            "target": "v0.3.3",
            "state": "succeeded",
            "step": "pull",
            "message": "fetched v0.3.3",
            "started_at": 1786444236,
            "finished_at": 1786444291
        }"#;
        let r: UpgradeReport = serde_json::from_str(status).unwrap();
        assert_eq!(r.run_id, "1a2b3c4d-0000-0000-0000-00000000abcd");
        assert_eq!(r.command, UpgradeReportCommand::Prefetch);
        assert_eq!(r.state, UpgradeReportState::Succeeded);
        assert_eq!(r.step, "pull");

        // It rides the heartbeat, so it must survive that round trip too.
        let mut hb: HeartbeatMsg = serde_json::from_str(
            r#"{"poller_id":"edge-1","pool":"default","incarnation":"00000000-0000-0000-0000-000000000000"}"#,
        )
        .unwrap();
        hb.upgrade = Some(r);
        let back: HeartbeatMsg =
            serde_json::from_str(&serde_json::to_string(&hb).unwrap()).unwrap();
        assert_eq!(back.upgrade, hb.upgrade);
    }

    /// An updater newer than this binary costs one field, never the whole beat.
    ///
    /// 🚨 **Both enums default to their catch-all, and that is the safety property.** `Unknown` must
    /// not be `Running` (core would wait out a budget for a report it cannot read) and must not be
    /// `Succeeded` (core would start the outage on a pull that may not have happened). `Other` must
    /// not be `Prefetch` for the same reason from the other side. An N-1 poller sends no `upgrade`
    /// at all and must read as a normal beat — a heartbeat that fails to decode is a poller core
    /// believes is dead.
    #[test]
    fn an_upgrade_report_tolerates_missing_and_unknown_fields() {
        let hb: HeartbeatMsg = serde_json::from_str(
            r#"{"poller_id":"edge-1","pool":"default","incarnation":"00000000-0000-0000-0000-000000000000"}"#,
        )
        .unwrap();
        assert!(hb.upgrade.is_none(), "an N-1 poller reports nothing here");

        let newer: UpgradeReport =
            serde_json::from_str(r#"{"id":"x","command":"rollback","state":"paused","extra":1}"#)
                .unwrap();
        assert_eq!(newer.command, UpgradeReportCommand::Other);
        assert_eq!(newer.state, UpgradeReportState::Unknown);
        assert!(newer.message.is_empty());

        // An empty object is the minimum, and still decodes.
        let bare: UpgradeReport = serde_json::from_str("{}").unwrap();
        assert_eq!(bare.state, UpgradeReportState::Unknown);
        assert!(bare.run_id.is_empty());
    }

    #[test]
    fn poller_upgrade_tolerates_missing_and_unknown_fields() {
        // The mandatory three are what a command means; everything else defaults. `step` defaulting
        // to `Apply` is the load-bearing one: a producer that predates the prefetch split means
        // "upgrade", and defaulting to `Prefetch` would download the release and never install it —
        // a failure indistinguishable from success until the version never changed.
        let json = r#"{
            "poller_id": "edge-1",
            "run_id": "1a2b3c4d-0000-0000-0000-00000000abcd",
            "tag": "v0.2.3",
            "something_newer": {"nested": true}
        }"#;
        let msg: PollerUpgradeMsg = serde_json::from_str(json).unwrap();
        assert_eq!(msg.step, UpgradeStep::Apply);
        assert_eq!(msg.requested_by, "");
        assert_eq!(msg.requested_at, 0);

        let wire = serde_json::to_string(&PollerUpgradeMsg {
            step: UpgradeStep::Prefetch,
            ..msg
        })
        .unwrap();
        let back: PollerUpgradeMsg = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.step, UpgradeStep::Prefetch);
    }

    #[test]
    fn the_upgrade_subject_is_its_own_family_not_a_variant_of_the_assignment_stream() {
        // Subject partitioning *is* the version gate for this family (module docs, mechanism 4): an
        // older poller never subscribes here, so the command reaches nobody and the site stays put.
        // It also means `yagra.poller.assign.>` does not cover it — the trap both bus allow-lists
        // have to be edited for, with no compile error if either is missed.
        let up = crate::subjects::upgrade_for("edge-1");
        assert_eq!(up, "yagra.poller.upgrade.edge-1");
        assert!(!up.starts_with("yagra.poller.assign"));
        // Sanitized like every other per-poller subject, so an id cannot become two tokens.
        assert_eq!(
            crate::subjects::upgrade_for("a.b/c"),
            "yagra.poller.upgrade.a-b-c"
        );
    }

    #[test]
    fn a_heartbeat_tolerates_missing_and_unknown_fields() {
        // ADR-043 added `mgmt_addrs`. An N-1 poller sends none, and a beat that fails to decode is
        // a poller core believes is dead — so the absence has to read as "reported no addresses",
        // which is also what a poller that has none reports.
        let json = r#"{
            "poller_id": "edge-1",
            "pool": "default",
            "incarnation": "00000000-0000-0000-0000-000000000000",
            "future_field": "ignored"
        }"#;
        let hb: HeartbeatMsg = serde_json::from_str(json).unwrap();
        assert!(hb.mgmt_addrs.is_empty());

        // Both families survive the round trip; a v4-only assumption here would silently drop a
        // v6-addressed poller's location.
        let mut located = hb;
        located.mgmt_addrs = vec![
            "192.168.1.9".parse().unwrap(),
            "2001:db8::9".parse().unwrap(),
        ];
        let wire = serde_json::to_string(&located).unwrap();
        let back: HeartbeatMsg = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.mgmt_addrs, located.mgmt_addrs);
    }
    #[test]
    fn a_heartbeats_host_sample_tolerates_missing_and_unknown_fields() {
        // ADR-137 added four traffic counters to `HostSample`. An N-1 poller's host block carries
        // none of them, and a host block that failed to decode would take the whole beat with it —
        // core would read a poller with no traffic counters as a poller that is dead.
        let json = r#"{
            "poller_id": "edge-1",
            "pool": "default",
            "incarnation": "00000000-0000-0000-0000-000000000000",
            "host": {
                "cpu_pct": 12.5,
                "mem_used_bytes": 2,
                "mem_total_bytes": 8,
                "disks": [],
                "future_field": "ignored"
            }
        }"#;
        let hb: HeartbeatMsg = serde_json::from_str(json).unwrap();
        let host = hb.host.expect("an N-1 host block must still decode");
        assert_eq!(host.mem_total_bytes, 8, "the fields it did send survive");
        assert_eq!(
            (host.net_rx_bytes, host.net_tx_bytes),
            (0, 0),
            "an N-1 poller reports no interface traffic"
        );
        assert_eq!(
            (host.bus_rx_bytes, host.bus_tx_bytes),
            (0, 0),
            "an N-1 poller reports no bus traffic"
        );
    }
    #[test]
    fn http_check_tolerates_missing_and_unknown_fields() {
        // N-1 producer: no `auth` at all. It must decode as an unauthenticated check rather than
        // failing — a failed decode inside a working-set chunk takes the whole chunk down.
        let json = r#"{
            "url": "https://example.test/health",
            "timeout_ms": 5000,
            "future_field": 1
        }"#;
        let check: HttpCheck = serde_json::from_str(json).unwrap();
        assert!(check.auth.is_none());
        assert!(
            check.body_match.is_none(),
            "an absent body_match must read as 'do not read the body'"
        );
        assert!(
            check.verify_tls,
            "an absent verify_tls must not read as disabled"
        );

        // N producer: the field round-trips through its tagged form.
        let with_auth = HttpCheck {
            url: "https://example.test/health".into(),
            method: HttpMethod::Get,
            expected_status: ExpectedStatus::TwoXx,
            verify_tls: true,
            follow_redirects: true,
            timeout_ms: 5000,
            auth: Some(HttpAuth::Bearer {
                token: "tok".into(),
            }),
            body_match: Some(yagra_common::BodyMatch {
                pattern: "\"status\":\"ok\"".into(),
                mode: yagra_common::BodyMatchMode::NotContains,
            }),
            json_extract: vec![yagra_common::JsonExtract {
                metric: "queue_depth".into(),
                path: "data.queue.depth".into(),
            }],
            body_max_bytes: 4096,
        };
        let wire = serde_json::to_string(&with_auth).unwrap();
        assert!(wire.contains("\"scheme\":\"bearer\""));
        assert!(wire.contains("\"mode\":\"not_contains\""));
        let back: HttpCheck = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.auth, with_auth.auth);
        assert_eq!(back.body_match, with_auth.body_match);
        assert_eq!(back.json_extract, with_auth.json_extract);
        assert_eq!(back.body_max_bytes, 4096);

        // The N-1 case for both body features: a rule carrying only a pattern is the shape an older
        // core (or a hand-written job) sends, and it must land on the documented defaults rather
        // than failing the decode and taking the spec with it.
        let bare: HttpCheck = serde_json::from_str(
            r#"{"url":"https://example.test/","body_match":{"pattern":"ok"}}"#,
        )
        .unwrap();
        let rule = bare.body_match.as_ref().expect("rule decoded");
        assert_eq!(rule.mode, yagra_common::BodyMatchMode::Contains);
        assert_eq!(bare.body_max_bytes, yagra_common::DEFAULT_BODY_MAX_BYTES);
        assert!(bare.json_extract.is_empty());
    }

    #[test]
    fn the_body_is_read_only_when_a_feature_needs_it() {
        // The one place that decides whether a poll pays for a body read. A monitor with neither
        // feature must behave exactly as it did before ADR-047 Inc.2 — that is what keeps
        // `http_response_time_ms` measured at the response headers for every monitor.
        let plain = HttpCheck {
            url: "https://example.test/".into(),
            method: HttpMethod::Get,
            expected_status: ExpectedStatus::TwoXx,
            verify_tls: true,
            follow_redirects: true,
            timeout_ms: 5000,
            auth: None,
            body_match: None,
            json_extract: Vec::new(),
            body_max_bytes: 4096,
        };
        assert_eq!(plain.body_capture_bytes(), None);

        let matching = HttpCheck {
            body_match: Some(yagra_common::BodyMatch::contains("ok")),
            ..plain.clone()
        };
        assert_eq!(matching.body_capture_bytes(), Some(4096));

        // Extraction alone must also open the body — it was the second feature to need it, and the
        // budget moved off `BodyMatch` precisely so this case has an answer.
        let extracting = HttpCheck {
            json_extract: vec![yagra_common::JsonExtract {
                metric: "queue_depth".into(),
                path: "queue.depth".into(),
            }],
            ..plain
        };
        assert_eq!(extracting.body_capture_bytes(), Some(4096));
    }

    #[test]
    fn a_poll_job_debug_never_prints_url_credentials() {
        // PollJob, CheckSpec and HttpCheck all derive Debug, so this is one `debug!(?job)` away
        // from being a credential leak if HttpAuth's manual impl is ever replaced by a derive.
        let job = PollJob::http(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            "10.0.0.1".parse().unwrap(),
            HttpCheck {
                url: "https://example.test/health".into(),
                method: HttpMethod::Get,
                expected_status: ExpectedStatus::TwoXx,
                verify_tls: true,
                follow_redirects: true,
                timeout_ms: 5000,
                auth: Some(HttpAuth::Basic {
                    username: "probe".into(),
                    password: "hunter2".into(),
                }),
                body_match: None,
                json_extract: Vec::new(),
                body_max_bytes: yagra_common::DEFAULT_BODY_MAX_BYTES,
            },
            60,
        );
        assert!(!format!("{job:?}").contains("hunter2"));
    }

    #[test]
    fn a_check_debug_never_prints_a_community_a_v3_key_or_an_api_token() {
        let checks: Vec<CheckSpec> = [
            serde_json::json!({"kind": "snmp", "community": "hunter2", "oids": ["1.3.6.1"]}),
            serde_json::json!({"kind": "snmp_v3", 
                "user": "probe", "security_level": "authpriv",
                         "auth_key": "hunter2", "priv_key": "hunter2",
                "oids": ["1.3.6.1"]}),
            serde_json::json!({"kind": "cloud_collect", 
                "org": Uuid::nil(), "provider": "mist", "api_host": "api.example.com",
                "org_id": "1.3.6.1", "token": "hunter2", "devices": [], "timeout_ms": 1}),
        ]
        .into_iter()
        .map(|v| serde_json::from_value(v).expect("a check"))
        .collect();
        for check in checks {
            let printed = format!("{check:?}");
            assert!(!printed.contains("hunter2"), "{printed}");
            assert!(
                printed.contains("1.3.6.1"),
                "the rest still prints: {printed}"
            );
        }
    }

    #[test]
    fn snapshot_chunk_round_trips_and_carries_snake_case_tag() {
        let msg = SyncMsg::SnapshotChunk(WorkingSetSnapshot {
            poller_id: "edge-1".into(),
            epoch: Uuid::nil(),
            seq: 7,
            chunk_index: 0,
            chunk_total: 1,
            nodes: vec![sample_node_jobs()],
            total_nodes: 1,
            pool: None,
        });
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"snapshot_chunk\""));
        let back: SyncMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn delta_round_trips_and_carries_snake_case_tag() {
        let msg = SyncMsg::Delta(WorkingSetDelta {
            poller_id: "edge-1".into(),
            epoch: Uuid::nil(),
            seq: 8,
            upserts: vec![sample_node_jobs()],
            removes: vec![NodeId::from(Uuid::nil())],
        });
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"delta\""));
        let back: SyncMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn sync_msg_tags_are_stable_and_unknown_tag_errs() {
        // The literal tag strings are part of the wire contract — pin them.
        let snap: SyncMsg = serde_json::from_str(
            r#"{"type":"snapshot_chunk","poller_id":"p","epoch":"00000000-0000-0000-0000-000000000000","seq":1,"chunk_index":0,"chunk_total":1,"nodes":[]}"#,
        )
        .unwrap();
        assert!(matches!(snap, SyncMsg::SnapshotChunk(_)));

        let delta: SyncMsg = serde_json::from_str(
            r#"{"type":"delta","poller_id":"p","epoch":"00000000-0000-0000-0000-000000000000","seq":2}"#,
        )
        .unwrap();
        assert!(matches!(delta, SyncMsg::Delta(_)));

        // An unknown tag is an error the consumer can skip — it must not panic.
        let unknown = serde_json::from_str::<SyncMsg>(r#"{"type":"reset","poller_id":"p"}"#);
        assert!(unknown.is_err());
    }

    #[test]
    fn working_set_snapshot_tolerates_missing_and_unknown_fields() {
        // Old producer: the removed `schema_version`, no `total_nodes`; new producer: an
        // extra field (ADR-017).
        let json = r#"{
            "schema_version": 1,
            "poller_id": "edge-1",
            "epoch": "00000000-0000-0000-0000-000000000000",
            "seq": 3,
            "chunk_index": 1,
            "chunk_total": 4,
            "nodes": [],
            "future_field": 99
        }"#;
        let snap: WorkingSetSnapshot = serde_json::from_str(json).unwrap();
        assert_eq!(snap.total_nodes, 0); // defaulted
        assert_eq!(snap.chunk_total, 4);
    }

    #[test]
    fn working_set_delta_tolerates_missing_and_unknown_fields() {
        // A remove-only delta omits `upserts`; an upsert-only delta omits `removes`; both, plus
        // the removed `schema_version` and an unknown field, must deserialize (ADR-017).
        let json = r#"{
            "schema_version": 1,
            "poller_id": "edge-1",
            "epoch": "00000000-0000-0000-0000-000000000000",
            "seq": 9,
            "removes": ["00000000-0000-0000-0000-000000000000"],
            "future_field": true
        }"#;
        let delta: WorkingSetDelta = serde_json::from_str(json).unwrap();
        assert!(delta.upserts.is_empty()); // defaulted
        assert_eq!(delta.removes.len(), 1);
    }

    #[test]
    fn heartbeat_round_trips_and_tolerates_minimal_form() {
        let hb = HeartbeatMsg {
            poller_id: "edge-1".into(),
            pool: "tokyo".into(),
            incarnation: Uuid::nil(),
            version: "0.1.0".into(),
            epoch: Some(Uuid::nil()),
            last_seq: 12,
            working_set_nodes: 3,
            working_set_specs: 7,
            inflight: 1,
            results_total: 100,
            listeners: vec!["syslog:514".into()],
            caps: vec![CAP_RAW_CAPTURE.to_owned()],
            leaving: false,
            mgmt_addrs: Vec::new(),
            upgrade: None,
            host: Some(yagra_common::HostSample {
                cpu_pct: 12.5,
                mem_used_bytes: 2,
                mem_total_bytes: 8,
                disks: vec![yagra_common::DiskUsage {
                    mount: "root".into(),
                    used_bytes: 10,
                    size_bytes: 100,
                }],
                ..Default::default()
            }),
        };
        let json = serde_json::to_string(&hb).unwrap();
        let back: HeartbeatMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(hb, back);

        // Old producer: only the required identity fields + an unknown extra (ADR-017).
        let minimal = r#"{
            "schema_version": 1,
            "poller_id": "edge-1",
            "pool": "default",
            "incarnation": "00000000-0000-0000-0000-000000000000",
            "future_field": "ignored"
        }"#;
        let hb: HeartbeatMsg = serde_json::from_str(minimal).unwrap();
        assert!(hb.version.is_empty());
        assert!(hb.epoch.is_none());
        assert_eq!(hb.last_seq, 0);
        assert!(hb.listeners.is_empty());
        assert!(hb.host.is_none()); // N-1 poller: no host telemetry
        assert!(hb.caps.is_empty()); // N-1 poller: advertises no capabilities (ADR-034)
    }

    #[test]
    fn sync_request_round_trips_and_tolerates_legacy_fields() {
        let req = SyncRequest {
            poller_id: "edge-1".into(),
            pool: "tokyo".into(),
            incarnation: Uuid::nil(),
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: SyncRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(req, back);

        let old = r#"{
            "schema_version": 1,
            "poller_id": "edge-1",
            "pool": "default",
            "incarnation": "00000000-0000-0000-0000-000000000000",
            "future_field": 1
        }"#;
        let old: SyncRequest = serde_json::from_str(old).unwrap();
        assert_eq!(old.poller_id, "edge-1");
        assert_eq!(old.pool, "default");
        assert_eq!(old.incarnation, Uuid::nil());
    }

    #[test]
    fn full_snapshot_chunk_stays_under_nats_message_cap() {
        // A worst-case-ish chunk: SNAPSHOT_CHUNK_NODES nodes, each with one interface table-walk
        // spec (community + several numeric columns + metadata columns). It must serialize to well
        // under NATS's 1 MB message cap (ADR-020); we assert a conservative 900 KB ceiling.
        let spec = JobSpec {
            node_id: NodeId::from(Uuid::new_v4()),
            target: IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)),
            check: CheckSpec::SnmpTable(SnmpTableCheck {
                community: "a-representative-community-string".into(),
                columns: vec![
                    SnmpColumn {
                        metric_name: "if_hc_in_octets".into(),
                        oid: "1.3.6.1.2.1.31.1.1.1.6".into(),
                        kind: MetricKind::Counter,
                    },
                    SnmpColumn {
                        metric_name: "if_hc_out_octets".into(),
                        oid: "1.3.6.1.2.1.31.1.1.1.10".into(),
                        kind: MetricKind::Counter,
                    },
                    SnmpColumn {
                        metric_name: "if_in_errors".into(),
                        oid: "1.3.6.1.2.1.2.2.1.14".into(),
                        kind: MetricKind::Counter,
                    },
                    SnmpColumn {
                        metric_name: "if_out_errors".into(),
                        oid: "1.3.6.1.2.1.2.2.1.20".into(),
                        kind: MetricKind::Counter,
                    },
                    SnmpColumn {
                        metric_name: "if_oper_status".into(),
                        oid: "1.3.6.1.2.1.2.2.1.8".into(),
                        kind: MetricKind::Gauge,
                    },
                ],
                meta_columns: vec![
                    SnmpMetaColumn {
                        field: InterfaceField::Name,
                        oid: "1.3.6.1.2.1.31.1.1.1.1".into(),
                    },
                    SnmpMetaColumn {
                        field: InterfaceField::Alias,
                        oid: "1.3.6.1.2.1.31.1.1.1.18".into(),
                    },
                    SnmpMetaColumn {
                        field: InterfaceField::Speed,
                        oid: "1.3.6.1.2.1.31.1.1.1.15".into(),
                    },
                ],
                timeout_ms: 2000,
            }),
            interval_secs: 60,
            probe_identity: false,
        };
        let nodes: Vec<NodeJobs> = (0..SNAPSHOT_CHUNK_NODES)
            .map(|_| NodeJobs {
                node_id: NodeId::from(Uuid::new_v4()),
                specs: vec![spec.clone()],
            })
            .collect();
        let snap = SyncMsg::SnapshotChunk(WorkingSetSnapshot {
            poller_id: "edge-poller-fully-qualified.example.com".into(),
            epoch: Uuid::new_v4(),
            seq: u64::MAX,
            chunk_index: 0,
            chunk_total: 1,
            total_nodes: SNAPSHOT_CHUNK_NODES as u32,
            pool: None,
            nodes,
        });
        let bytes = serde_json::to_vec(&snap).unwrap();
        assert!(
            bytes.len() < 900_000,
            "snapshot chunk of {SNAPSHOT_CHUNK_NODES} nodes was {} bytes",
            bytes.len()
        );
    }

    #[test]
    fn auth_revoke_round_trips_both_variants() {
        let token = AuthRevoke::Token {
            hash: "deadbeef".into(),
            exp_unix: 1_800_000_000,
        };
        let user = AuthRevoke::User {
            uid: Uuid::new_v4(),
            cutoff_iat: 1_700_000_000,
            exp_unix: 1_700_086_400,
        };
        for msg in [token, user] {
            let bytes = serde_json::to_vec(&msg).unwrap();
            assert_eq!(serde_json::from_slice::<AuthRevoke>(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn auth_revoke_tag_is_stable_and_tolerates_unknown_fields() {
        // The wire tag must stay `kind` (a consumer keys on it) and unknown fields are ignored
        // (N-1 tolerance, ADR-017 — we never use deny_unknown_fields).
        let json = r#"{"kind":"token","hash":"abc","exp_unix":42,"future_field":true}"#;
        let msg: AuthRevoke = serde_json::from_str(json).unwrap();
        assert_eq!(
            msg,
            AuthRevoke::Token {
                hash: "abc".into(),
                exp_unix: 42
            }
        );
    }

    /// ADR-184: `PollResult::new` gives every optional field the value the wire gives a field its
    /// producer did not send — so an in-process result and one read from an N-1 poller agree. A
    /// field added with a different `#[serde(default)]` than `new()`'s fails here.
    #[test]
    fn a_new_poll_result_field_defaults_the_way_the_wire_does() {
        let job = Uuid::from_u128(7);
        let node = NodeId::from(Uuid::from_u128(9));
        let built = PollResult::new(job, node, 42, CheckOutcome::Reachable);
        let minimal = serde_json::json!({
            "job_id": job,
            "node_id": node,
            "at_unix_ms": 42,
            "outcome": CheckOutcome::Reachable,
        });
        let read: PollResult = serde_json::from_value(minimal).expect("four fields are enough");
        assert_eq!(built, read);
        // And the round trip: what `new()` sends is read back as itself.
        let back: PollResult =
            serde_json::from_str(&serde_json::to_string(&built).unwrap()).unwrap();
        assert_eq!(built, back);
    }

    /// ADR-268: the SNMP failure reason crosses the wire in both directions — an N-1 core drops it,
    /// and an N-1 poller's result (no field) reads as no reason.
    #[test]
    fn poll_result_snmp_failure_tolerates_missing_and_unknown_fields() {
        let job = Uuid::from_u128(7);
        let node = NodeId::from(Uuid::from_u128(9));
        let mut built = PollResult::new(job, node, 42, CheckOutcome::Unreachable);
        built.snmp_failure = Some(
            yagra_common::SnmpFailure::HandshakeTimeout
                .as_str()
                .to_owned(),
        );
        let wire = serde_json::to_value(&built).unwrap();
        assert_eq!(wire["snmp_failure"], "handshake_timeout");
        let back: PollResult = serde_json::from_value(wire).unwrap();
        assert_eq!(back, built);
        // An N-1 poller sends no field at all.
        let old = serde_json::json!({
            "job_id": job, "node_id": node, "at_unix_ms": 42, "outcome": "unreachable",
        });
        let read: PollResult = serde_json::from_value(old).unwrap();
        assert_eq!(read.snmp_failure, None);
        // A token this build does not know still reads — it is a string on the wire.
        let newer = serde_json::json!({
            "job_id": job, "node_id": node, "at_unix_ms": 42, "outcome": "unreachable",
            "snmp_failure": "a_newer_reason", "a_newer_field": 1,
        });
        let read: PollResult = serde_json::from_value(newer).unwrap();
        assert_eq!(read.snmp_failure.as_deref(), Some("a_newer_reason"));
        // And a result that read a value omits it.
        let ok = PollResult::new(job, node, 42, CheckOutcome::Reachable);
        assert!(serde_json::to_value(&ok)
            .unwrap()
            .get("snmp_failure")
            .is_none());
    }

    /// ADR-184: nobody spells a result's optional fields out by hand any more. The two needles are
    /// fields no caller has a reason to set to their default explicitly, so either one outside this
    /// file is a full literal that will need a new field added to it by hand.
    #[test]
    fn no_poll_result_is_written_out_field_by_field() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let needles = [
            format!("{}: None", "meraki_collect"),
            format!("{}: None", "os_version_without_patch"),
        ];
        let mut read = 0;
        let mut offenders = Vec::new();
        let mut stack = vec![crates];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                let name = path.to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    if !name.ends_with("/target") && !name.contains("/vendor") {
                        stack.push(path);
                    }
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                read += 1;
                if name.ends_with("yagra-bus/src/messages.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                if needles.iter().any(|n| text.contains(n.as_str())) {
                    offenders.push(name);
                }
            }
        }
        assert!(read >= 300, "only {read} files read");
        assert!(
            offenders.is_empty(),
            "{offenders:?} build a PollResult field by field — use `PollResult {{ .., ..PollResult::new(..) }}`"
        );
    }

    /// ADR-017 for the device read (ADR-297 stage 4): a missing field takes its default, an unknown
    /// one is ignored, and a reason a newer poller gives is still a reason.
    #[test]
    fn the_device_read_messages_tolerate_missing_and_unknown_fields() {
        let id = Uuid::from_u128(1);
        let req: DeviceReadRequest = serde_json::from_value(serde_json::json!({
            "poller_id": "edge-1", "request_id": id, "node_id": id, "later": 1,
        }))
        .unwrap();
        assert!(!req.cancel && !req.wide);
        let chunk: DeviceReadChunk = serde_json::from_value(serde_json::json!({
            "request_id": id, "poller_id": "edge-1", "later": 1,
        }))
        .unwrap();
        assert_eq!(
            chunk,
            DeviceReadChunk {
                request_id: id,
                poller_id: "edge-1".into(),
                ..Default::default()
            }
        );
        let chunk: DeviceReadChunk = serde_json::from_value(serde_json::json!({
            "request_id": id, "poller_id": "edge-1", "last": true,
            "refused": "a_new_reason", "stopped": "another",
        }))
        .unwrap();
        assert_eq!(chunk.refused, Some(DeviceReadRefusal::Other));
        assert_eq!(chunk.stopped, Some(DeviceReadStop::Other));
    }

    /// The request names a node and carries nothing else about it: no credential, no address.
    #[test]
    fn a_device_read_request_carries_no_credential_and_no_address() {
        let id = Uuid::from_u128(1);
        let v = serde_json::to_value(DeviceReadRequest {
            poller_id: "edge-1".into(),
            request_id: id,
            node_id: NodeId(id),
            cancel: false,
            wide: true,
        })
        .unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["cancel", "node_id", "poller_id", "request_id", "wide"]
        );
    }
}
