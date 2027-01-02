// SPDX-License-Identifier: AGPL-3.0-only
//! Northbound REST API (`/api/v1`).
//!
//! Path-versioned (ADR-019). Responses are JSON; errors use the fixed envelope
//! `{"error": {"code", "message"}}` so clients never see a raw internal error. Readings
//! come from the [`MetricStore`] (VictoriaMetrics live, in-memory for the skeleton) and
//! the inventory from a [`NodeListing`]. A node's display state and the alert endpoints are
//! served from the live [`AlertManager`] (committed liveness + threshold roll-up + active
//! alerts). Cursor pagination is in, and so is **RBAC group scoping** (ADR-014): every route
//! declares how it treats the caller's scope in [`route_table`], and [`scope`] is the one place
//! that resolves it — see that module for what each rule means and where it is applied.
//!
//! ## Layout
//!
//! This module was a single 13.7k-line file holding 28 unrelated domains separated only by comment
//! banners, with one 393-line `router()` expression registering all ~200 method/path pairs — so
//! every feature branch edited the same two places and conflicted. **That split is finished**
//! (2026-07-31): every handler lives in an `api/<domain>.rs` that owns its handlers, its DTOs, its
//! `#[utoipa::path]` fragment and its own [`axum::Router`], and [`router`] merges them. What is
//! left here is what belongs to no domain — the state structs, [`router`], [`audit_mw`], and the
//! two unauthenticated probes.
//!
//! Cross-cutting pieces live beside it:
//!  - [`error`] — the typed [`ApiError`] and the ADR-019 envelope. Handlers return `ApiResult<T>`
//!    and propagate with `?`; there is no hand-built-`Response` path left.
//!  - [`extract`] — auth/availability guards as extractors, so a missing guard is a compile error
//!    rather than a silent hole.
//!  - [`route_table`] — the full method/path inventory, pinned in both directions against the
//!    router *and* the OpenAPI document, so moving a domain out cannot quietly drop an endpoint
//!    (which would still compile) nor leave the published contract describing it.
//!  - [`openapi`] — the generated document (ADR-035); the WebUI's types come from it.

pub(crate) mod alert_grouping;
pub(crate) mod alerts;
pub(crate) mod analysis;
pub(crate) mod api_port;
mod api_tokens;
pub(crate) mod audit;
pub(crate) mod availability;
mod bus;
pub(crate) mod census;
mod changes;
pub(crate) mod checks;
mod classification;
pub(crate) mod cloud;
pub(crate) mod collection;
pub(crate) mod config_backup;
mod config_bundle;
pub(crate) mod config_remote;
pub(crate) mod config_rules;
pub(crate) mod config_save;
pub(crate) mod config_search;
pub(crate) mod credentials;
mod dashboard;
pub(crate) mod delivery_hours;
pub(crate) mod discovery;
pub(crate) mod duplicates;
mod error;
pub(crate) mod eventlog;
mod events;
pub(crate) mod extract;
pub(crate) mod fleet;
pub(crate) mod flow;
pub(crate) mod flow_reception;
pub(crate) mod forwarding;
pub(crate) mod groups;
#[cfg(test)]
mod guards;
pub(crate) mod health;
pub(crate) mod host_location;
pub(crate) mod investigate;
mod ldap;
pub(crate) mod maintenance;
pub(crate) mod meraki;
pub(crate) mod metrics;
pub(crate) mod mib;
pub(crate) mod neighbors;
pub(crate) mod netbox;
pub(crate) mod nodes;
pub(crate) mod notifications;
mod oidc;
pub mod openapi;
mod pins;
pub(crate) mod pollers;
pub(crate) mod pools;
mod preferences;
pub(crate) mod prefix_gaps;
mod profiles;
/// What an anonymous caller may reach, derived from the widgets on the public board (ADR-123).
pub(crate) mod public_access;
/// The public board an anonymous visitor sees, and the switch that serves it (ADR-123). Apart from
/// `dashboard` on purpose: this board is an access-control list, not presentation state.
mod public_dashboard;
pub(crate) mod rca;
pub(crate) mod reclassify;
pub(crate) mod rediscover;
/// Moving this whole deployment to another server (ADR-121). Named apart from `config_bundle`,
/// which moves a configuration and carries no secret.
pub(crate) mod relocation;
pub(crate) mod reports;
pub(crate) mod retention;
/// The two spellings a parameterized route has (OpenAPI `{id}` vs axum `:id`), and the
/// conversion between them. Production, unlike its neighbour below: ADR-123 needs it at runtime.
pub(crate) mod route_path;
#[cfg(test)]
pub(crate) mod route_table;
pub(crate) mod scope;
mod session;
pub(crate) mod subnet_overlaps;
mod support;
mod support_cloud;
mod support_collect;
mod support_device;
mod support_history;
mod support_requests;
pub(crate) mod system;
#[cfg(test)]
pub(crate) mod tests_support;
pub(crate) mod thresholds;
pub(crate) mod topology;
/// One folder level of the network map (ADR-191) — the pure half of `topology.rs`'s level route.
pub(crate) mod topology_level;
pub(crate) mod upgrade;
pub(crate) mod users;
pub(crate) mod util;
pub(crate) mod vlans;
mod webtls;
pub(crate) mod webui_url;
pub(crate) mod wireless;

pub(crate) use error::error_response;
pub use error::{ApiError, ApiResult};
pub(crate) use extract::bearer;
// Pool names are validated in `nodes` — every writer of one, including the folder-group and Meraki
// import paths still here, must go through these (a name becomes a NATS subject verbatim).
pub(crate) use util::{audit_record, is_valid_oid, is_valid_oid_prefix, now_unix_s, parse_rfc3339};

use crate::account::dashboard::{DashboardRepo, SharedDashboardRepo};
use crate::account::preferences::UserPrefsRepo;
use crate::alerts::history::AlertHistoryStore;
use crate::alerts::maintenance::MaintenanceRepo;
use crate::alerts::notifications::NotificationRepo;
use crate::alerts::AlertManager;
use crate::analysis::AnalysisRunner;
use crate::discover::classification::{ClassificationRepo, Classifier};
use crate::discover::collection::CollectionRepo;
use crate::discover::discovery::DiscoveryRunner;
use crate::discover::mib::MibRepo;
use crate::fleet::coordinator::Coordinator;
use crate::fleet::pollers::PollerRepo;
use crate::passive::logstore::LogStore;
use yagra_auth::audit::AuditRepo;
use yagra_auth::auth::{LoginThrottle, SessionStore, UserStore};
use yagra_base::groups::GroupRepo;

use crate::alerts::thresholds::ThresholdStore;
use crate::reports::{ReportRunner, ReportsRepo};
use crate::scheduler::PollDispatcher;
use crate::tsdb::store::MetricStore;
use axum::{
    extract::{DefaultBodyLimit, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::sync::Arc;
use yagra_base::repo::{NodeListing, NodeRepo};
use yagra_base::secrets::CredentialStore;

/// Live-only write side: inventory, credentials, and user accounts. Absent in skeleton
/// mode, where the management/auth endpoints return 503.
pub struct AdminState {
    /// Config backup (ADR-210 stage 2): which nodes oxidized fetches, and what it last reported.
    pub config_backup: Arc<yagra_base::config_backup::ConfigBackupRepo>,
    /// The saved checks over those configurations, and what they said (ADR-301 stage 2).
    pub config_rules: Arc<yagra_base::config_rule::ConfigRuleRepo>,
    /// Saves Yagra made or was asked to make to a device, and what the save script last saw about
    /// whether a device is saved (ADR-222).
    pub config_saves: Arc<yagra_base::config_save::ConfigSaveRepo>,
    /// What the save script last saw, as the result pipeline adds it to each poll. A save the
    /// script reports is written here at once, so the poll asked for after it reads the new state.
    pub config_unsaved: Arc<crate::tsdb::config_unsaved::UnsavedCache>,
    /// The bundled oxidized; `None` on a deployment without one, where its routes answer 503.
    pub oxidized: Option<Arc<config_backup::OxidizedHandle>>,
    /// Where config backups are pushed (ADR-210 stage 4).
    pub config_remote: Arc<yagra_base::config_remote::RemoteRepo>,
    /// The poller each node's config-backup login goes through, and which relays failed (ADR-210
    /// stage 5). Read on every core; the relay itself runs on the leader.
    pub config_relay: Arc<crate::oxidized::relay::Relay>,
    pub repo: Arc<NodeRepo>,
    pub creds: Arc<CredentialStore>,
    pub users: Arc<UserStore>,
    pub thresholds: Arc<ThresholdStore>,
    pub collection: Arc<CollectionRepo>,
    pub notifications: Arc<NotificationRepo>,
    /// Delivery-hours schedules, the default zone and the held notifications (ADR-226).
    pub delivery_hours: Arc<crate::alerts::delivery_hours::DeliveryHoursRepo>,
    /// The notification delivery log (ADR-195): read by the Notification delivery screen and
    /// written directly by a test send. Real deliveries are written by the notifier's own writer.
    pub deliveries: Arc<crate::alerts::notification_log::DeliveryLogRepo>,
    /// The kinds of channel this core's env default route is made of (ADR-200 Inc.28), copied
    /// from its `Notifier` at startup. Kinds only: the URL and the mail settings stay where they are.
    pub notify_default_route: Vec<crate::alerts::notify::DefaultRouteKind>,
    pub mib: Arc<MibRepo>,
    pub discovery: Arc<DiscoveryRunner>,
    pub maintenance: Arc<MaintenanceRepo>,
    /// Operator-editable device-classification rules (CRUD) + the in-memory classifier the
    /// discovery runner consults; handlers reload the classifier after a rule edit.
    pub classification: Arc<ClassificationRepo>,
    pub classifier: Arc<Classifier>,
    pub groups: Arc<GroupRepo>,
    pub audit: Arc<AuditRepo>,
    /// Per-user "My Dashboard" widget layouts (server-side persistence).
    pub dashboards: Arc<DashboardRepo>,
    /// The single global "Shared Dashboard" layout (admin-edited, shown to all users).
    pub shared_dashboard: Arc<SharedDashboardRepo>,
    /// The "Public Dashboard" layout — the one board an anonymous visitor sees (ADR-123).
    ///
    /// ⚠️ Not a third presentation store. What this board carries decides which API routes an
    /// unauthenticated request may reach ([`crate::api::public_access`]), which is why its write takes
    /// `manage_system` while its shared-board sibling takes `manage_config`.
    pub public_dashboard: Arc<crate::account::dashboard::PublicDashboardRepo>,
    /// Per-account WebUI preferences — one opaque JSON document per account (ADR-058).
    pub prefs: Arc<UserPrefsRepo>,
    /// Per-account pins on the inventory tree (ADR-146).
    pub pins: Arc<crate::inventory::pins::UserPinsRepo>,
    /// Live poll-loop self-monitoring counters (the poller-health endpoint).
    pub scheduler_stats: Arc<crate::scheduler::SchedulerStats>,
    /// On-demand poll dispatch (the "poll now" action) — shares the scheduler's job-building so a
    /// manual poll matches a periodic one. Bus-only (core⇄poller never call directly, ADR-003).
    pub dispatcher: Arc<PollDispatcher>,
    /// Troubleshoot deep-diagnostic jobs (anomaly/correlation/capacity/flap). A TSDB-read
    /// background computation in core (ADR-022) — not a poller/bus job.
    pub analysis: Arc<AnalysisRunner>,
    /// Reports (Dashboard → Reports): definitions/schedules/runs + the background generator. A
    /// TSDB+PostgreSQL-read computation in core (shared resource — admin-edited, ADR-017).
    pub reports: Arc<ReportRunner>,
    /// Report definitions/schedules/runs in PostgreSQL. Held **beside** the runner rather than
    /// reached through it: a background generator is not a service locator for a store, and
    /// keeping the concrete type out of `ReportRunner` is what lets that runner be built from
    /// seams in a test (ADR-112).
    pub reports_repo: Arc<ReportsRepo>,
    /// Per-node URL-monitor configs (HTTP/HTTPS endpoint checks).
    pub url_checks: Arc<crate::monitors::url_check::UrlCheckRepo>,
    /// Per-node DNS-monitor configs plus the observed resolution chains and their history.
    pub dns_checks: Arc<crate::monitors::dns_check::DnsCheckRepo>,
    /// Observed CDP/LLDP adjacency per node, and its append-on-change history (ADR-038).
    pub neighbors: Arc<yagra_base::neighbors::NeighborRepo>,
    /// Observed interface addresses per node (ADR-043). Read here to place a poller on a segment
    /// when the shadow preview resolves anchors.
    pub l3: Arc<crate::topology::l3::L3Repo>,
    /// Observed port modes and VLANs per node (ADR-201), joined onto the Interfaces list by ifIndex.
    pub vlans: Arc<crate::topology::vlans::VlanRepo>,
    /// Observed routing adjacency and default routes per node (ADR-043, ADR-191 Inc.10). Read here
    /// for where each node's default route points, which tells a site's way out on the map.
    pub routing: Arc<crate::topology::l3_routing::RoutingRepo>,
    /// Observed ARP/ND caches per node (ADR-043 Increment 3). Read here for the coverage line that
    /// tells an operator whether the endpoint list is complete or a sample.
    pub arp: Arc<crate::discover::arp::ArpRepo>,
    /// Which port a host is behind, and which MAC its IP address has (ADR-303).
    pub locations: Arc<crate::discover::fdb::EndpointLocationRepo>,
    /// Endpoints the fleet has seen but does not monitor (ADR-043 Increment 3). Recomputable from
    /// `arp` **except** for `first_seen`, which is why it is a table and not a view.
    pub discovered: Arc<crate::discover::arp::DiscoveredRepo>,
    /// Wireless controllers and the access points they report (ADR-064).
    pub wireless: Arc<crate::topology::wireless::WirelessRepo>,
    /// The derived connectivity graph (ADR-043) — a cache the leader recomputes, not a source of
    /// truth, so a stale read is a stale map rather than lost data.
    pub topology_links: Arc<crate::topology::topology_links::TopoLinkRepo>,
    /// Operator decisions about links (ADR-043 decision 4). Unlike `topology_links` this is a source of
    /// truth — nothing here is recomputable — which is why it is a separate store rather than a
    /// column on the cache.
    pub link_overrides: Arc<crate::topology::link_overrides::LinkOverrideRepo>,
    /// Cisco Meraki organizations + network scope + device import (read-only Dashboard API).
    pub meraki_orgs: Arc<yagra_meraki::MerakiOrgRepo>,
    /// What the Dashboard says each organization holds, kept between syncs (ADR-164).
    pub meraki_inventory: Arc<yagra_meraki::inventory::MerakiInventoryRepo>,
    /// What a Meraki import resolves before it writes — shared with the sync (ADR-164 Inc.4).
    pub meraki_import: Arc<yagra_meraki::import::ImportResolver>,
    /// The inventory sync itself — the same value the leader's loop runs, so "Sync now" and the
    /// loop share the organization's lanes (ADR-169).
    pub meraki_sync: Arc<yagra_meraki::sync::MerakiSync>,
    /// Configured NetBox deployments and the folder tree pulled from them (ADR-100). Read-only
    /// and outbound from core; the API token lives sealed in `creds`, never on this row.
    pub netbox: Arc<yagra_netbox::NetboxRepo>,
    /// Configured Yagra Census deployments and the folder tree pulled from them (ADR-286). The
    /// same shape as `netbox`: read-only, outbound from core, the token sealed in `creds`.
    pub census: Arc<yagra_census::CensusRepo>,
    /// Organizations of a cloud service (ADR-299): Juniper Mist.
    pub cloud_orgs: Arc<yagra_cloud::CloudOrgRepo>,
    /// The sites and devices each one holds, kept between syncs.
    pub cloud_inventory: Arc<yagra_cloud::inventory::CloudInventoryRepo>,
    /// Their sync, and this process's one way to ask a service anything.
    pub cloud_sync: Arc<yagra_cloud::sync::CloudSync>,
    /// Which nodes are their devices.
    pub cloud_devices: Arc<yagra_cloud::devices::CloudDeviceRepo>,
    /// Per-node Cisco Meraki device bindings.
    pub meraki_devices: Arc<yagra_meraki::MerakiDeviceRepo>,
    /// Nodes a cloud organization collector polls, so no pool poller does.
    pub org_collected: crate::inventory::org_collected::OrgCollected,
    /// The fleet-wide reads behind `GET /fleet/watch`, shared by every caller for a few seconds
    /// (`fleet::WatchInputsCache`): the shell asks on every screen of every open tab.
    pub fleet_watch_inputs: fleet::WatchInputsCache,
    /// Passive-event sources / rules / event log (syslog/trap/webhook pipeline).
    pub events: Arc<crate::events::EventRepo>,
    /// Distributed poller pool control plane (ADR-009/020): the live poller registry + working-set
    /// publisher. Backs the Pollers view's live stats and the pool-routing decisions (discovery
    /// scans, node pool moves). Live mode only — skeleton mode has no coordinator.
    pub coordinator: Arc<Coordinator>,
    /// Durable poller inventory (ADR-009): lets the Pollers view surface a poller that is currently
    /// offline (its live liveness lives only in the coordinator/Redis, which forget it on TTL).
    pub pollers: Arc<PollerRepo>,
    /// Long-lived API tokens (PATs) for non-browser clients (ADR-028): backs Settings ▸ API / MCP
    /// and the MCP auth gate. Admin-managed; the raw token is shown once at creation, never stored.
    pub api_tokens: Arc<yagra_auth::apitokens::ApiTokenStore>,
    /// Forwarding destinations (ADR-034): backs Settings ▸ Forwarding. Present on every core so
    /// destination CRUD works from either; only the leader's dispatcher actually sends.
    pub forward: Arc<crate::passive::forward_store::ForwardStore>,
    /// Live forwarding status + the poke that makes a destination edit take effect immediately.
    pub forward_handle: crate::passive::forward::ForwardHandle,
    /// AI-assisted RCA provider configuration (ADR-029): backs Settings ▸ AI. The credential is
    /// envelope-encrypted and write-only, so this store never hands one back out.
    pub llm: Arc<crate::rca::store::RcaRepo>,
    /// Configuration bundle export/import (ADR-040 decision 3): move a monitoring configuration
    /// between deployments. Reads and writes many tables in one transaction and carries no secrets.
    pub config_bundle: Arc<crate::config_bundle::ConfigBundleRepo>,
    /// Read-only PostgreSQL introspection for the support bundle (ADR-045): applied migrations,
    /// per-table sizes, connection counts. Reads nothing a normal endpoint reads, which is the
    /// point — the questions a bundle answers are the ones no page asks.
    pub support: Arc<yagra_ops::support_bundle::SupportRepo>,
    /// The one support file being made or held for download (ADR-297).
    pub support_files: yagra_ops::support_files::SupportFiles,
    /// Sends that file to the developers, and holds the requests sent (ADR-300).
    pub support_sender: Arc<yagra_ops::support_requests::SupportSender>,
}

/// Default range window when `from`/`to` are omitted (seconds).
const DEFAULT_RANGE_SECS: i64 = 3600;
/// Default range step when `step` is omitted (seconds).
const DEFAULT_STEP_SECS: u64 = 60;

/// Hard cap on the number of samples one range query may materialize, regardless of the requested
/// window and step (S20). A client asking for a huge span at a tiny step would otherwise make
/// VictoriaMetrics emit — and core parse — millions of points (a cheap resource-exhaustion vector).
/// ~5000 comfortably exceeds any chart's horizontal pixel resolution.
const MAX_RANGE_POINTS: i64 = 5000;

/// Clamp a range query's `step` so `[from, to]` yields at most [`MAX_RANGE_POINTS`] samples. Floors
/// at the caller's own minimum (`min_step`) and at 1s, then raises it further if the requested span
/// would otherwise exceed the point cap. `from`/`to` are Unix seconds.
pub(crate) fn clamp_range_step(from: i64, to: i64, step: u64, min_step: u64) -> u64 {
    let span = (to - from).max(0);
    let needed = u64::try_from(span / MAX_RANGE_POINTS.max(1)).unwrap_or(u64::MAX);
    step.max(min_step).max(needed).max(1)
}

/// Shared API state: the metric store, the node inventory source, and the alert engine.
#[derive(Clone)]
pub struct ApiState {
    /// TSDB read/write seam.
    pub store: Arc<dyn MetricStore>,
    /// Event log store (ADR-024). `Some` when VictoriaLogs is configured — then event search
    /// reads from it and it holds the full firehose; `None` keeps events entirely in PostgreSQL.
    pub logs: Option<Arc<dyn LogStore>>,
    /// Flow store (ADR-031, the traffic-flow tier). `Some` when ClickHouse is configured — then the
    /// flow-query endpoints serve top talkers/conversations/ports/protocols/trend; `None` (default-OFF)
    /// makes those endpoints return `503 service_unavailable`.
    pub flows: Option<Arc<dyn crate::passive::flowstore::FlowStore>>,
    /// Offline IP→ASN table (ADR-031 Increment 3), behind a hot-swappable handle so a periodic
    /// reloader can refresh it without a restart. Holds `Some` when `YAGRA_IPASN_DB` is configured —
    /// then the flow top-AS endpoint resolves AS numbers to organization names; `None` leaves names
    /// unset.
    pub ipasn: crate::passive::ipasn::IpAsnHandle,
    /// Core's own latest host-resource sample (CPU/load/mem/disk/network), for the System Health page.
    pub host_sample: crate::tsdb::host_collector::CoreHostSample,
    /// Inventory read seam.
    pub nodes: Arc<dyn NodeListing>,
    /// Alert engine (active alerts + live event stream).
    pub alerts: Arc<AlertManager>,
    /// Write side (inventory + credentials + users); `None` in skeleton mode.
    pub admin: Option<Arc<AdminState>>,
    /// Bearer-token sessions for local auth.
    pub sessions: Arc<SessionStore>,
    /// Brute-force guard for `POST /auth/login` (per-account lockout + global rate cap).
    pub login_throttle: Arc<LoginThrottle>,
    /// Alert history (read); `None` in skeleton mode.
    pub history: Option<Arc<AlertHistoryStore>>,
    /// Passive-event engine (webhook ingest + manual close + inline rule reload);
    /// `None` in skeleton mode.
    pub event_engine: Option<Arc<crate::events::EventEngine>>,
    /// What an **anonymous** request may reach (ADR-123): whether public viewing is switched on,
    /// and the route allow-list derived from the widgets on the public board.
    ///
    /// ⚠️ This used to be a `bool` meaning "every `RequireView` handler answers without a
    /// credential" — 76 endpoints, so a public deployment served the node list, the event log and
    /// the board composed for colleagues to strangers. It is now a handle because both halves
    /// change at runtime: the switch is a row an admin toggles (`app_settings`), and the allow-list
    /// changes whenever the public board is edited. A refresh loop keeps standby cores in step
    /// (ADR-123 decision 5); reads go through `public_access::current`.
    pub public_access: crate::api::public_access::PublicAccessHandle,
    /// HA leadership (ADR-016): `true` when this core holds the advisory lock and runs the
    /// coordinator + ingest + alert/notify singletons. Drives `/readyz` (so a load balancer routes
    /// only to the leader) and gates the event-ingest handlers that would otherwise enqueue to an
    /// undrained channel on a standby. Always `true` when HA is off or in skeleton mode.
    pub is_leader: Arc<std::sync::atomic::AtomicBool>,
    /// External-IdP (OIDC) provider store (ADR-010 Phase 3); `None` in skeleton mode. Drives the
    /// SSO login endpoints and Settings ▸ Auth CRUD.
    /// The LDAP/AD directory store (ADR-041). `None` in skeleton mode.
    pub ldap: Option<Arc<yagra_auth::ldap::LdapRepo>>,
    pub oidc: Option<Arc<yagra_auth::oidc::OidcRepo>>,
    /// In-flight OIDC authorizations (CSRF state → nonce/PKCE), one per pending SSO login.
    pub oidc_flight: Arc<yagra_auth::oidc::OidcFlight>,
    /// MCP server enabled (ADR-028, `YAGRA_ENABLE_MCP`). When `true` — **the default since ADR-028
    /// Increment 3** — `serve()` mounts the read-only MCP tool surface at `/mcp`; when `false` the
    /// route is absent (a request 404s). Held here so `serve()` reads it off the same state it
    /// already threads. ⚠️ Skeleton mode and every test builder set it `false` explicitly: the
    /// default belongs to `Config::from_env`, and a state with no `AdminState` has no `api_tokens`
    /// table to authenticate a PAT against.
    pub enable_mcp: bool,
    /// AI-assisted root-cause analysis (ADR-029); `None` in skeleton mode. Present on every core —
    /// generation is an on-demand read plus one outbound call, so there is nothing for a standby to
    /// double-do. Whether it actually *works* depends on an operator having configured a provider;
    /// with no config row every RCA endpoint answers 503 and no request leaves the building.
    pub rca: Option<Arc<crate::rca::orchestrator::RcaOrchestrator>>,
    /// The WebUI's own TLS certificate (ADR-044); `None` in skeleton mode. Present on every core:
    /// materializing is idempotent and content-addressed, so there is nothing for a standby to
    /// double-do, and a standby that starts first on a fresh database still has to be able to
    /// bootstrap one or the web container waits forever.
    pub webtls: Option<Arc<crate::certs::webtls::WebTlsRepo>>,
    /// The certificate the core⇄poller bus serves (ADR-065); `None` in skeleton mode. Read-mostly
    /// here — the `bus-cert` one-shot establishes it before this process starts, and core only shows
    /// it and mints a replacement on request. Present on every core: reissuing is an operator action
    /// either way, so there is nothing for a standby to double-do.
    pub bus_tls: Option<Arc<crate::certs::bus_cert::BusTlsRepo>>,
    /// Migration history and the compatibility floor it implies (ADR-050); `None` in skeleton mode.
    /// Read-only, so every core answers — there is nothing here for a standby to double-do.
    pub upgrade: Option<Arc<yagra_ops::upgrade::UpgradeRepo>>,
    /// The bus, for the one API path that publishes on it: aligning remote pollers to this core's
    /// build (ADR-051 Inc.4). `None` in skeleton mode.
    ///
    /// Narrowed to [`yagra_bus::UpgradeBus`] rather than held as the whole client, so this state
    /// cannot become the way any other handler reaches the bus. Core⇄poller traffic belongs to the
    /// scheduler and the coordinator; an upgrade command is the exception because the operator
    /// presses a button and the command must leave with them, not on the next sweep.
    ///
    /// ⚠️ Publishing on it is leader-gated at the handler (`Leader`), not here — two cores driving
    /// one convergence would each count the other's restarts as its own returns.
    pub upgrade_bus: Option<Arc<dyn yagra_bus::UpgradeBus>>,
    /// The process's Prometheus registry handle, so the support bundle (ADR-045) can carry the same
    /// scrape `/metrics` serves. `None` only where there is no recorder to read (the API tests).
    ///
    /// Held here rather than fetched over HTTP by the bundle: core asking itself for its own
    /// `/metrics` would need a URL, a client and a working listener — three things that are broken
    /// exactly when a bundle is being taken.
    pub metrics: Option<yagra_telemetry::prometheus::Handle>,
    /// When this process started. The bundle reports uptime from it, which is how "did core restart
    /// while nobody was looking?" is answered from a bundle taken afterwards.
    pub started: std::time::SystemTime,
    /// Retrieval of a remote-site poller's log over the bus, for the support bundle (ADR-045
    /// Inc.4). `None` in skeleton mode and wherever there is no bus — the bundle then records every
    /// non-co-located poller as unrepresented, which is the honest answer rather than an absence.
    ///
    /// On [`ApiState`] rather than [`AdminState`] because it is a bus seam, not a store, and because
    /// holding it here keeps the disclosure boundary visible: this is the one handle in the API
    /// state that can make another host send its log body.
    pub poller_logs: Option<Arc<yagra_ops::poller_logs::PollerLogCollector>>,
    /// Has a poller read one of its devices through (ADR-297 stage 4). `None` where
    /// [`Self::poller_logs`] is, and beside it for the same reason.
    pub device_reads: Option<Arc<yagra_ops::device_reads::DeviceReadCollector>>,
}

/// Build the `/api/v1` router backed by the given state.
pub fn router(state: ApiState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        // The inventory itself: listing, detail, and the folder/dependency-tree writes.
        .merge(nodes::routes())
        // Nodes ▸ Duplicates (ADR-148): one read, whose cleanup is the bulk delete in `nodes`.
        .merge(duplicates::routes())
        // Nodes ▸ Subnet overlaps (ADR-187): ranges two sites both use, and the rules that excuse them.
        .merge(subnet_overlaps::routes())
        // Nodes ▸ Missing IP prefixes (ADR-170 Inc.2): every site's subnets its IP prefixes miss.
        .merge(prefix_gaps::routes())
        // One node's availability graph (ADR-223): when it was down, in maintenance, not recorded.
        .merge(availability::routes())
        // Investigate (ADR-251): confirm a hunch about one node, answered in the request.
        .merge(investigate::routes())
        // Which pool the node effectively belongs to, and which poller currently holds it. Stays
        // with the Pollers view below, whose resolution helpers it shares.
        // URL/HTTP and DNS monitoring (ADR-033) — one node is one kind, see `api/checks.rs`.
        .merge(checks::routes())
        // Metric reads + fleet Top-N rankings, in `api/metrics.rs`.
        .merge(metrics::routes())
        // Threshold rules — the one config table that grows with the fleet, so its list is capped.
        .merge(thresholds::routes())
        // Flow analysis (ADR-031) — the twelve `/flow/*` endpoints, in `api/flow.rs`.
        .merge(flow::routes())
        // Local user accounts + roles (admin-only), in `api/users.rs`.
        .merge(users::routes())
        // API tokens (PATs) for the MCP tool surface at `/mcp` (ADR-028) — this REST API rejects
        // them, so they are not a second way to call these endpoints. Admin-only;
        // issuance/revocation are audited by `audit_mw`. The raw token is returned once on create.
        // Forwarding ("tee", ADR-034): relay received syslog/traps to external collectors.
        // `ManageConfig`-gated and audited by `audit_mw` — a destination sends log bodies, which
        // routinely carry credentials, off-box.
        // OIDC login (external IdP, ADR-010 Phase 3). Both are unauthenticated (pre-session), guarded
        // by the CSRF `state` + PKCE + nonce in the flow itself.
        // AI-assisted RCA (ADR-029). Provider config is admin-only and its credential is
        // write-only; generation is `AckAlerts` (the people who actually work incidents) plus the
        // orchestrator's own rate + concurrency caps, and reading a stored report is `View`.
        // Alerts: active list, history + aggregations, and the two SSE streams,
        // in `api/alerts.rs`.
        .merge(alerts::routes())
        // The dependency graph, in `api/topology.rs`.
        .merge(topology::routes())
        // Fleet-wide rollups (summary / per-group / coverage / timeline), in `api/fleet.rs`.
        .merge(fleet::routes())
        // Distributed poller pool (ADR-009/020): the fleet of registered pollers + per-pool summary.
        // Static `/pollers/:id/nodes` drill-down alongside the `:id` param route.
        // Store-and-forward (Phase 3): recent core↔poller visibility outages (monitoring gaps).
        // Host self-observability: current CPU/load/mem/disk/network of core + each poller, and the trend
        // series behind the System Health "Host resources" charts.
        // Troubleshoot analysis jobs (ADR-022), in `api/analysis.rs`.
        .merge(analysis::routes())
        // Maintenance windows (alert suppression), in `api/maintenance.rs`.
        .merge(maintenance::routes())
        // The event-log read surface (list + stats), in `api/eventlog.rs`.
        .merge(eventlog::routes())
        .merge(audit::routes())
        .merge(dashboard::routes())
        // The public board and the switch that serves it anonymously (ADR-123). Separate from
        // `dashboard` because saving this board changes what an unauthenticated request may read.
        .merge(public_dashboard::routes())
        // Per-account WebUI preferences (ADR-058), in `api/preferences.rs`.
        .merge(preferences::routes())
        // The change feed browsers follow to re-read inventory (ADR-019 Inc.2), in `api/changes.rs`.
        .merge(changes::routes())
        // Per-account pins on the inventory tree (ADR-146), in `api/pins.rs`.
        .merge(pins::routes())
        .merge(mib::routes())
        .merge(api_tokens::routes())
        .merge(session::routes())
        .merge(ldap::routes())
        .merge(webtls::routes())
        // The bus certificate and the remote-poller switch (ADR-065), in `api/bus.rs`.
        .merge(bus::routes())
        .merge(upgrade::routes())
        // Moving the whole deployment to another server (ADR-121). Beside the upgrade routes
        // because it is the same sidecar and the same hand-off volume.
        .merge(relocation::routes())
        .merge(oidc::routes())
        .merge(system::routes())
        // The support-bundle download (ADR-045). Its own module because its guard is the union of
        // three permissions rather than one — see `api/support.rs`.
        .merge(support::routes())
        .merge(support_requests::routes())
        .merge(collection::routes())
        // A node's VLANs by name (ADR-257), beside the interface list they are read with.
        .merge(vlans::routes())
        .merge(classification::routes())
        .merge(reclassify::routes())
        .merge(rediscover::routes())
        // Config backup through the bundled oxidized (ADR-210 stage 2), and oxidized's source.
        .merge(config_backup::routes())
        .merge(config_search::routes())
        .merge(config_rules::routes())
        .merge(config_save::routes())
        .merge(config_remote::routes())
        // The generated OpenAPI document itself (ADR-035) — unauthenticated, see `api/openapi.rs`.
        .merge(openapi::routes())
        .merge(discovery::routes())
        .merge(host_location::routes())
        .merge(notifications::routes())
        .merge(delivery_hours::routes())
        .merge(alert_grouping::routes())
        .merge(rca::routes())
        .merge(forwarding::routes())
        .merge(groups::routes())
        .merge(profiles::routes())
        .merge(credentials::routes())
        .merge(pollers::routes())
        .merge(pools::routes())
        .merge(health::routes())
        .merge(reports::routes())
        .merge(neighbors::routes())
        .merge(retention::routes())
        .merge(webui_url::routes())
        .merge(flow_reception::routes())
        .merge(api_port::routes())
        // Configuration bundle export/import (ADR-040 decision 3): move a configuration between
        // deployments. Admin-only in both directions, and it carries no secrets.
        .merge(config_bundle::routes())
        .merge(meraki::routes())
        .merge(netbox::routes())
        .merge(census::routes())
        .merge(cloud::routes())
        // Wireless controllers and their access points (ADR-064).
        .merge(wireless::routes())
        // Passive events: sources/rules CRUD + manual alert close, in `api/events.rs`.
        .merge(events::routes())
        // Machine-scoped webhook ingest, layered with its own small body cap: it is the one
        // endpoint an untrusted sender posts to, so the limit belongs on this path alone.
        .merge(events::ingest_route().layer(DefaultBodyLimit::max(events::WEBHOOK_BODY_LIMIT)))
        // Audit middleware: records every mutating /api/v1 request (who + method/path +
        // status) so new write endpoints are covered automatically (security.md).
        .layer(middleware::from_fn_with_state(state.clone(), audit_mw))
        // Bearer resolution, *outside* the audit layer so it runs first and both the audit record
        // and every guard read the same answer. Layers added later wrap earlier ones, so this is
        // the outermost of the two. It authenticates nothing by itself — see `extract::resolve_auth`.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            resolve_auth_mw,
        ))
        .with_state(state)
}

/// Which of core's two listeners a router is served on (ADR-217).
///
/// One router serves both, so the route ledger and the OpenAPI document stay one list; the edge
/// decides which half each listener lets through. `/internal/*` hands the bundled oxidized device
/// logins and the config-backup destination's credential in plaintext, so it is answered only on
/// the internal listener, which the composition never publishes — and that listener answers
/// nothing else, so it cannot become a second way into `/api/v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listener {
    /// The northbound port (8080): everything but `/internal/*`.
    Public,
    /// The unpublished port (8090): `/internal/*` alone.
    Internal,
}

impl Listener {
    fn admits(self, path: &str) -> bool {
        let internal = path == "/internal" || path.starts_with("/internal/");
        match self {
            Listener::Public => !internal,
            Listener::Internal => internal,
        }
    }

    /// `app` with every path this listener does not serve answered 404 before any other layer —
    /// before authentication, auditing or the handler — exactly as an unknown route is.
    pub fn edge(self, app: Router) -> Router {
        app.layer(middleware::from_fn(
            move |req: Request, next: Next| async move {
                if self.admits(req.uri().path()) {
                    next.run(req).await
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            },
        ))
    }
}

/// Username recorded when a mutating request carries no valid session.
const AUDIT_ANONYMOUS: &str = "(unauthenticated)";

/// Record one audit entry, best-effort: auditing must never take the API down, so
/// failures are logged and swallowed.
/// Middleware: append an audit row for every mutating `/api/v1` request. Auth endpoints
/// are excluded here — login is recorded by its handler (with the attempted username,
/// never the credential). Reads are not audited.
/// Resolve the request's bearer token once and stash the answer for the guards and the audit log.
///
/// A plain middleware rather than work inside each extractor because an API token costs a database
/// round-trip: a handler taking two guards would otherwise verify the same credential twice, and
/// `audit_mw` — which runs outside the extractors entirely — would have to verify it a third time.
async fn resolve_auth_mw(State(st): State<ApiState>, mut req: Request, next: Next) -> Response {
    if let Some(auth) = extract::resolve_auth(&st, req.headers()).await {
        req.extensions_mut().insert(auth);
    }
    next.run(req).await
}

async fn audit_mw(State(st): State<ApiState>, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let audited = is_audited(&method, &path);
    // Resolve the actor before the handler runs (the request is consumed by it). Read from the
    // extension `resolve_auth_mw` already filled rather than looking the bearer up again — that
    // second lookup consulted the session store alone, so a mutating call authenticated by an API
    // token was recorded as anonymous.
    let username = if audited {
        req.extensions()
            .get::<extract::Authenticated>()
            .map(extract::Authenticated::audit_actor)
    } else {
        None
    };
    let resp = next.run(req).await;
    if audited {
        // A successful config mutation bumps the process-wide config generation so background
        // rebuilders (alert-config reloader, scheduler spec resolution) skip their full-fleet
        // rebuild when nothing changed (S2/S6). Coarse but safe: any config write invalidates.
        if resp.status().is_success() {
            if changes_monitoring_config(&path) {
                // Moves the browsers' change feed as well (`config_gen::bump`).
                yagra_base::config_gen::bump();
            } else if changes_what_the_tree_draws(&path) {
                // Nothing a poller reads, so no config generation — but an open inventory tree
                // draws it, so the browsers are told (ADR-019 Inc.2).
                yagra_base::change_feed::publish();
            }
        }
        if let Some(admin) = st.admin.as_ref() {
            let user = username.as_deref().unwrap_or(AUDIT_ANONYMOUS);
            let action = format!("{method} {path}");
            audit_record(&admin.audit, user, &action, resp.status().as_u16()).await;
        }
    }
    resp
}

/// Whether a request leaves a row in the audit log.
///
/// Every mutating `/api/v1` request does, with three deliberate exceptions:
///
/// - `auth/` — signing in and out is recorded by the auth handlers themselves, with the outcome.
/// - `ingest/` — a per-event row would flood the log; the events table is itself the record.
///   Config changes to sources and rules stay audited as usual.
/// - `PUT /api/v1/preferences` — one account's own WebUI chrome (ADR-154 decision 5). The audit
///   log answers "who changed what", and this document changes nothing but the caller's own
///   screen: no monitoring, no notification, nobody else's view. It is written by gestures — a
///   folder's twisty in the inventory tree, a column edge, the Interfaces dock — so auditing it
///   filled a log kept forever (`retention.rs`, `UNLIMITED_BY_DECISION`) with rows nobody reads,
///   and buried the ones somebody does. **Exact match**: a sibling path added later is audited
///   until someone decides otherwise. The shared dashboard is *not* this — it changes what other
///   people see.
fn is_audited(method: &axum::http::Method, path: &str) -> bool {
    let mutating = matches!(method.as_str(), "POST" | "PUT" | "DELETE" | "PATCH");
    mutating
        && path.starts_with("/api/v1/")
        && !path.starts_with("/api/v1/auth/")
        && !path.starts_with("/api/v1/ingest/")
        && path != "/api/v1/preferences"
}

/// Whether a mutating request can have changed the inputs to the alert-config / poll-spec rebuild.
///
/// Almost everything can, so this is a deny-list of the exceptions rather than an allow-list of the
/// ~22 write handlers — keeping the S6 signal's safe-over-invalidation property (a needed rebuild is
/// never skipped because someone forgot to add a path).
///
/// Most of the exceptions are endpoints that are **reads wearing POST**: they create a job or a
/// report, touch no node, profile, threshold, group or credential, and are admission-controlled
/// precisely because they are expensive to *run*, not because they change anything. Counting them as
/// config writes would defeat S6 exactly when it matters most — during an incident, when an operator
/// is launching analyses and asking for explanations, every one of them would force the next 30s
/// tick to redo a full-fleet rebuild across tens of thousands of nodes.
///
/// ⚠️ **Not all of them are reads, and the charter is really "writes nothing the rebuild reads".**
/// The preferences and dashboard routes are genuine writes; they are here because what they write is
/// *presentation state* — an opaque blob no rebuild input touches — and because each is driven by a
/// direct-manipulation gesture that emits a save per adjustment. Judge a new exception by what the
/// rebuild reads, not by the HTTP verb.
///
/// One shape is checked mechanically rather than left to that judgement:
/// `every_read_shaped_write_route_is_exempt_from_the_dirty_signal` fails when a mutating route's
/// handler demands only a *read* permission and the path is not listed here. It cannot see the
/// entries that legitimately demand `ManageConfig` — a config **test** is still a read — so the
/// judgement above remains the rule and the test is a floor under its most obvious violation.
///
/// They stay **audited**; only the dirty signal is suppressed — except `/api/v1/preferences`, which
/// [`is_audited`] also leaves out, for its own reason (ADR-154).
fn changes_monitoring_config(path: &str) -> bool {
    !(path.starts_with("/api/v1/analysis/")
        || path == "/api/v1/rca"
        // Renders a notification template against a fixed sample and returns the text (ADR-039).
        // It reads nothing and writes nothing — and an operator iterating on a template will hit
        // it on almost every keystroke-batch, which is the worst possible source of full-fleet
        // rebuilds.
        || path == "/api/v1/notification-channels/preview"
        // Sends one test notification through a stored channel (ADR-192). It reads the channel and
        // writes nothing; the outbound request is the whole point. A ManageSystem route, so the
        // read-shaped check beside this function cannot see it - only the test below keeps it here.
        || (path.starts_with("/api/v1/notification-channels/") && path.ends_with("/test"))
        // Asks the updater to re-read the registry's tag list (ADR-050). It refreshes a cache the
        // GET beside it serves and changes nothing this deployment monitors — the POST is only
        // because it reaches out over the network, not because it writes configuration.
        || path == "/api/v1/system/upgrade/check"
        // Generates a report now and, for a schedule, sends it to that schedule's channels
        // (ADR-102, ADR-279). Each inserts a `report_runs` row and changes nothing a rebuild reads.
        // ManageConfig routes, so the read-shaped check beside this function cannot see them.
        || (path.starts_with("/api/v1/reports/")
            && (path.ends_with("/run") || path.ends_with("/send")))
        // Presentation state: one account's WebUI preferences (ADR-058) and the saved dashboard
        // layouts (`api/dashboard.rs`). All three store an opaque JSON document the backend never
        // parses and no rebuild input reads. Unlike the entries above these are real writes, and
        // they are the reason the doc comment says to judge by what the rebuild reads.
        //
        // Each is also driven by direct manipulation — dragging a widget, dragging the interface
        // dock's edge — so a single layout session emits many saves. Counting them made *laying out
        // a dashboard* force a full-fleet re-resolution on the next tick: a DB scan, a per-node spec
        // build and a credential decrypt in the scheduler, plus the alert-config, pool-coverage and
        // topology rebuilds. Nothing failed and nothing was logged; the deployment just did the work
        // again for no reason, and only at fleet scale was it large enough to matter.
        || path == "/api/v1/preferences"
        || path == "/api/v1/dashboard"
        || path == "/api/v1/shared-dashboard"
        // One account's pins on the inventory tree (ADR-146). Real writes, like the three above,
        // and read by no rebuild: they decide which rows one person's tree shows, never what is
        // polled or alerted on. A prefix because the target id is in the path; nothing else lives
        // under `/api/v1/pins/`, and the trailing slash keeps a sibling like `/api/v1/pinsets`
        // from inheriting it.
        || path.starts_with("/api/v1/pins/")
        // Resolving a batch of node ids to display names (`useEntityNames`). A `RequireView` read
        // that is a POST only because the id list is too long for a query string — and it fires on
        // **every** table that renders a node reference, which made it the largest source of
        // spurious rebuilds in the product. Measured on the test server 2026-08-15: fourteen page
        // reloads, no other write in the window, and the next scheduler sweep lost its cache.
        || path == "/api/v1/node-names"
        // Registering a tag by name (ADR-263 Inc.2). It writes `registered_tags`, which only the
        // tag list and the suggestion list read; no rebuild input does. A ManageSystem route, so
        // the read-shape check cannot see it and the test beside this function holds it. The
        // accepted cost: another open Routing tab offers the new tag only once it re-reads. Exact
        // match: `…/rename` and `…/delete` change the labels nodes carry and stay dirty.
        || path == "/api/v1/node-tags"
        // Proposing which folder's IP range each selected node falls into (ADR-124 decision 5). It is
        // a POST because the id list is too long for a query string, and it writes nothing — the
        // move that may follow is `POST /nodes/move`, which is **not** listed here and does bump
        // the signal.
        //
        // 🚨 `every_read_shaped_write_route_is_exempt_from_the_dirty_signal` cannot see this one:
        // that check only looks at routes whose handler demands a *read* permission, and this one
        // demands ManageConfig (the operator is deciding a move). So nothing but the test beside
        // this function keeps the entry honest — and forgetting it makes every press of the
        // preview button rebuild the poll specs for the whole fleet, silently.
        || path == "/api/v1/nodes/move-preview"
        // The same proposal over a subtree or the whole inventory (ADR-176). Same blind spot.
        || path == "/api/v1/nodes/move-preview/subtree"
        // Where the nodes about to be switched on for config backup stand (ADR-224 decision 11).
        // It writes nothing. Same blind spot: it demands ManageConfig.
        || path == "/api/v1/config-backups/plan"
        // Which selected nodes would take their device's name (ADR-208 Inc.2). It writes nothing —
        // the rename that may follow is `POST /nodes/name-from-device`, which is **not** listed here.
        // The same blind spot as the move preview: it demands ManageConfig, so the read-shape check
        // cannot see it, and the test beside this function is what holds it.
        || path == "/api/v1/nodes/name-from-device/preview"
        // Reading a stored credential back for a person (ADR-210). A POST only so `audit_mw`
        // records who read which one; it writes nothing. The read-shape check cannot see it — it
        // demands RevealCredentials, not a read permission — so the test beside this function is
        // what holds it. The trailing segment keeps `PUT /credentials/{id}` (a real re-seal,
        // which the scheduler must pick up) dirty.
        || (path.starts_with("/api/v1/credentials/") && path.ends_with("/reveal"))
        // What config backup is set to: one node, many at once, and forgetting a login (ADR-210
        // stage 13).
        || changes_config_backup_settings(path)
        // Asking the bundled oxidized to fetch a node now (ADR-210 stage 2). It writes nothing a
        // rebuild reads. Same blind spot as the previews: ManageConfig.
        || (path.starts_with("/api/v1/nodes/") && path.ends_with("/config-backup/fetch"))
        // The same for many nodes (ADR-222 Inc.14), the save of many (Inc.15), and the test save of
        // automatic save (Inc.13): each leaves a mark only the schedule's loop reads.
        || path == "/api/v1/config-backups/fetch"
        // ...and nodes sent on past the login limit (ADR-240 decision 18): the rotation reads it.
        || path == "/api/v1/config-backups/try-now"
        || path == "/api/v1/config-backups/save"
        // The search over every configuration (ADR-301) is a read sent as a POST.
        || path == "/api/v1/config-backups/search"
        // Nor does trying a config rule before it is saved.
        || path == "/api/v1/config-rules/test"
        || path == "/api/v1/config-backups/auto-save/test"
        // Cutting that fetch (ADR-210 stage 5 decision 54): it records an attempt and closes a relay
        // connection, neither of which a rebuild reads.
        || (path.starts_with("/api/v1/nodes/") && path.ends_with("/config-backup/cancel"))
        // Asking for a save (ADR-222), switching automatic save, and the config backup schedule
        // (ADR-210 stage 6): they write `config_saves`, `node_config_backup.auto_save` (with its
        // mirror in `config_save_settings`, Inc.11) and `config_backup_schedule`, which no rebuild
        // reads - the save script, the schedule loop and their screens read them afresh each time.
        // Same blind spot as the previews: they demand SaveDeviceConfig or ManageConfig.
        || (path.starts_with("/api/v1/nodes/") && path.ends_with("/config-backup/save"))
        || path == "/api/v1/config-backups/auto-save"
        || path == "/api/v1/config-backup-schedule"
        // The MCP config-text switch (ADR-210 stage 10) is the same row of `config_save_settings`,
        // read afresh by `get_node_config` at every call.
        || path == "/api/v1/config-mcp-settings"
        // The same shape, one step earlier in the workflow (ADR-131 decision 7): which folder's range
        // would claim each address a sweep just found. It writes nothing — the import that may
        // follow is `POST /discovery/import`, which is **not** listed here and does bump the
        // signal.
        //
        // 🚨 The same blind spot applies: `every_read_shaped_write_route_is_exempt_from_the_dirty_signal`
        // cannot see this one either, because it demands ManageConfig rather than a read
        // permission. And this one is pressed *harder* than the move preview — the candidate list
        // grows on a 2s poll while a sweep runs, so a missing entry here rebuilds the whole fleet's
        // poll specs every few seconds for the length of the scan.
        || path == "/api/v1/discovery/import-preview"
        // A manual poll (ADR-124 Inc.12), in both its forms. It dispatches the node's **existing**
        // configured check set to the bus and writes nothing the rebuilds read — no binding, no
        // pool, no threshold, no folder. The criterion is what those rebuilds read, and a poll
        // changes none of it.
        //
        // 🚨 **Both spellings, and the single-node one was not exempt before this.** Poll now is
        // the button an operator presses right after every other edit on the Nodes screen, so
        // every press was re-resolving the poll specs for the whole fleet — `/api/v1/node-names`'
        // failure (v0.2.10) in a second place. The batch form would have inherited it.
        //
        // 🚨 The same blind spot as the two previews: the mechanical check cannot see either of
        // these, because they demand ManageConfig rather than a read permission. The test beside
        // this function is what keeps them honest.
        || path == "/api/v1/nodes/poll"
        || (path.starts_with("/api/v1/nodes/") && path.ends_with("/poll"))
        // Arranging one folder's children in name order (ADR-130 decision 4). It writes real rows —
        // `node_groups.sort_order` and `nodes.sort_order` — so the verb is not why it is here. The
        // criterion is what the rebuilds read, and **none of them reads `sort_order`**: measured
        // across `scheduler/`, `alerts/`, `poolres.rs` and `yagra-topology/`, zero hits. It is the
        // tree's display order and nothing else. Counting it would make tidying a folder re-resolve
        // the poll specs for the whole fleet, which is `/api/v1/node-names`' failure one floor up.
        //
        // ⚠️ The two `/placement` routes beside it have the same property and are **not** exempt, so
        // every drag-reorder still invalidates. That is older behaviour this decision deliberately
        // did not change; it wants deciding on its own.
        || (path.starts_with("/api/v1/node-groups/") && path.ends_with("/sort"))
        // Where an operator placed the boxes of a network-map level (ADR-274). Real rows, read by
        // no rebuild: the map's drawing and nothing else. Driven by dragging, so one tidying
        // session is many saves - the dashboard's failure above, on the map.
        || path == "/api/v1/topology/map/placement"
        // The "test this before you save it" probes. Each compiles a pattern, opens an outbound
        // connection, or asks a vendor API a question, and writes nothing — the same shape as
        // `/notification-channels/preview` above, and pressed the same way: repeatedly, while
        // someone iterates on a form. That one was exempt and these four were not, which is the
        // drift `every_read_shaped_write_route_is_exempt_from_the_dirty_signal` now prevents.
        || path == "/api/v1/event-rules/test"
        || path == "/api/v1/llm/test"
        || path == "/api/v1/settings/ldap/test"
        // ADR-210 stage 4: asks the Git destination whether it would take a push, from core.
        // It needs ManageSystem, so the read-shape check cannot see it either.
        || path == "/api/v1/config-backup-remote/test"
        || path == "/api/v1/meraki/orgs/discover"
        || path == "/api/v1/cloud/orgs/discover"
        || path == "/api/v1/netbox/test"
        || path == "/api/v1/census/test"
        // "Sync now" (ADR-164 decision 32) writes one column, `full_sync_requested_at`, which none of the
        // rebuilds reads; the read it asks for runs in the leader's sync loop, and whatever that
        // changes it bumps itself. Counted, every press re-resolved the whole fleet (Inc.18).
        || (path.starts_with("/api/v1/meraki/orgs/") && path.ends_with("/sync"))
        // NetBox's "Sync now" has the same shape since ADR-172: it writes `sync_requested_at` and
        // nothing else, and the sync loop bumps the generation itself when a folder actually
        // changes (ADR-178 decision 7). Counted, every press re-resolved the whole fleet for nothing.
        || (path.starts_with("/api/v1/netbox/servers/") && path.ends_with("/sync"))
        // Yagra Census's "Sync now" (ADR-286) is the same shape: one column, and the loop bumps
        // the generation itself when a folder changes.
        || (path.starts_with("/api/v1/census/servers/") && path.ends_with("/sync"))
        // A cloud-managed organization's (ADR-299), the same.
        || (path.starts_with("/api/v1/cloud/orgs/") && path.ends_with("/sync"))
        // Detect on one unregistered device (ADR-179 Inc.2): a one-address scan held in memory,
        // like a range sweep's. It writes nothing a rebuild reads — the import that may follow is
        // `POST /discovered-endpoints/{id}/import`, which is **not** listed here and does bump.
        // Counted, every press re-resolved the whole fleet (ADR-179 Inc.5). Invisible to the
        // mechanical check for the same reason as the previews: the handler demands ManageConfig.
        || (path.starts_with("/api/v1/discovered-endpoints/") && path.ends_with("/probe"))
        // Rediscover on one monitored node (ADR-186): the same one-address scan held in memory. The
        // Apply that may follow is `…/rediscover/apply`, which does **not** end in `/rediscover`
        // and so does bump — it can move the node's profile. Invisible to the mechanical check for
        // the same reason as Detect: the handler demands ManageConfig.
        || (path.starts_with("/api/v1/nodes/") && path.ends_with("/rediscover"))
        // The overlap screen's exclusion rules and "intentional" marks (ADR-187). Only that
        // screen's own comparison reads them — no poll spec, alert rule or topology does — and
        // counted, working through the Open tab re-resolved the whole fleet on every press.
        // Invisible to the mechanical check: the handlers demand ManageConfig.
        || path.starts_with("/api/v1/subnet-overlaps/")
        // Missing IP prefixes' "intentional" marks (ADR-170 Inc.4), for the same reason: only that
        // screen's own comparison reads them. Invisible to the mechanical check: ManageConfig.
        || path.starts_with("/api/v1/prefix-gaps/")
        // The order stored credentials are listed in (ADR-205 Inc.2). It writes
        // `credentials.try_order`, which only `CredentialStore::list` reads; no poll spec, alert
        // rule or topology does, and Discovery takes its order from the request body, not the
        // table. Counted, each press of an arrow on Credentials & secrets re-resolved the whole
        // fleet - nine presses to move one credential from tenth to first. Invisible to the
        // mechanical check: the handler demands ManageCredentials. The credential writes beside it
        // (create, edit, delete) are NOT exempt: a secret the scheduler binds does change.
        || path == "/api/v1/credentials/order"
        // Relocation (ADR-121). All three are real writes, and none of them changes what this
        // deployment monitors: the request builds an archive of the current configuration, the
        // download reads that file back, and the delete removes it. Nothing a rebuild reads moves
        // — which is exactly the judgement this doc comment asks for, rather than the verb.
        //
        // They stay audited, and here that is the whole point: the download is the one API
        // response in this product that carries secrets.
        || path == "/api/v1/system/relocation"
        || path == "/api/v1/system/relocation/archive"
        // Making and discarding a support file (ADR-297): it reads the deployment and keeps the
        // archive in memory, so there is nothing for a rebuild to pick up.
        || path.starts_with("/api/v1/system/support-files")
        // Writing to the developers about one (ADR-300): the words go out and nothing is kept here.
        || path.starts_with("/api/v1/system/support-requests/"))
}

/// Whether a path writes how a node's configuration is backed up (ADR-210 stage 13).
///
/// All three write `node_config_backup` and its mirror in `config_save_settings`, and no rebuild
/// reads either: the relay listeners reconcile on their own timer, and the two that change what is
/// fetched ask oxidized to re-read its list themselves. Counted as monitoring changes, switching
/// nodes on one after another rebuilt the whole fleet's poll specs per save - about ten CPU-seconds
/// each on a deployment with 1,800 nodes to resolve, which kept it saturated for as long as the
/// operator went on.
///
/// Exempt from the config generation and still told to the browsers, so both functions beside this
/// one ask it. Invisible to the mechanical read-shape check: the handlers demand ManageConfig.
fn changes_config_backup_settings(path: &str) -> bool {
    path == "/api/v1/config-backups/switch"
        || (path.starts_with("/api/v1/nodes/")
            && (path.ends_with("/config-backup") || path.ends_with("/config-backup/rescan")))
}

/// Whether a write the config generation deliberately ignores still changes what an open screen
/// draws - first the inventory tree - so open tabs must hear about it (ADR-019 Inc.2).
///
/// Folder sorting writes `sort_order`, which no rebuild reads (hence its exemption above) and which
/// is exactly the order the tree lists a folder's children in. A map level's placement (ADR-274) is
/// the same shape for the network map: open maps re-read it on this signal. So are a node's config
/// backup settings, which an open Config tab shows. An allow-list, not a deny-list like its
/// neighbour, because the default for an exempt path is "nobody else sees it".
fn changes_what_the_tree_draws(path: &str) -> bool {
    (path.starts_with("/api/v1/node-groups/") && path.ends_with("/sort"))
        || path == "/api/v1/topology/map/placement"
        || changes_config_backup_settings(path)
}

/// Liveness probe for the deploy/orchestrator — no auth, no store access. Both the leader and HA
/// standbys answer this so their containers stay healthy while a standby waits for leadership.
#[utoipa::path(
    get, path = "/healthz", tag = "meta", security(()),
    responses((status = 200, description = "This process is alive", content_type = "text/plain")),
)]
pub(super) async fn healthz() -> &'static str {
    "ok"
}

/// Readiness probe (ADR-016): `200` only when this core holds HA leadership — i.e. it is running the
/// coordinator + ingest and can serve live status. A standby returns `503` so a load balancer /
/// orchestrator routes traffic only to the active core. With HA off this core is always the leader,
/// so it always returns `200`. No auth, no store access (mirrors `/healthz`).
#[utoipa::path(
    get, path = "/readyz", tag = "meta", security(()),
    responses(
        (status = 200, description = "This core holds HA leadership and can serve live status"),
        (status = 503, description = "This core is a standby — route traffic elsewhere"),
    ),
)]
pub(super) async fn readyz(State(st): State<ApiState>) -> StatusCode {
    if st.is_leader.load(std::sync::atomic::Ordering::Acquire) {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

/// A Prometheus-style metric name: `[a-zA-Z_:][a-zA-Z0-9_:]*`. Validating at the edge
/// keeps the (untrusted) path segment from being interpolated into the PromQL selector
/// sent to the TSDB (security.md: parse into strong, bounded types at the API edge).
///
/// Re-exported, not re-implemented: the TSDB write path applies the identical rule to
/// poller-supplied sample names ([`yagra_common::is_valid_metric_name`]), and this file held a
/// byte-for-byte copy of it — with the API's own call sites split between the two spellings. Two
/// copies of a validation rule is the worst kind of duplication to keep, because when they drift
/// the looser one becomes the security boundary.
pub(crate) use yagra_common::is_valid_metric_name;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tsdb::sink::InMemorySink;
    use axum::body::{to_bytes, Body};
    use axum::http::{header::AUTHORIZATION, Request};
    use tower::ServiceExt; // for `oneshot`
    use uuid::Uuid;
    use yagra_base::repo::StaticNodeList;
    use yagra_bus::{CheckOutcome, PollResult, Sample};
    use yagra_common::NodeId;

    fn state_with(store: Arc<dyn MetricStore>) -> ApiState {
        // Public-dashboard mode: read endpoints are open (no token required).
        ApiState {
            store,
            logs: None,
            flows: None,
            ipasn: crate::passive::ipasn::empty_handle(),
            nodes: Arc::new(StaticNodeList::demo()),
            alerts: Arc::new(crate::alerts::new_manager()),
            host_sample: Arc::new(std::sync::Mutex::new(None)),
            admin: None,
            sessions: Arc::new(SessionStore::new()),
            login_throttle: Arc::new(LoginThrottle::new()),
            history: None,
            event_engine: None,
            public_access: crate::api::public_access::handle(
                crate::api::public_access::PublicAccess::skeleton_open(),
            ),
            is_leader: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            ldap: None,
            oidc: None,
            oidc_flight: Arc::new(yagra_auth::oidc::OidcFlight::new()),
            enable_mcp: false,
            rca: None,
            webtls: None,
            bus_tls: None,
            upgrade: None,
            upgrade_bus: None,
            metrics: None,
            started: std::time::SystemTime::now(),
            poller_logs: None,
            device_reads: None,
        }
    }

    /// A private (auth-required) state plus a freshly issued Viewer token for it.
    fn private_state_with(store: Arc<dyn MetricStore>) -> (ApiState, String) {
        use yagra_common::{Principal, Role, Scope};
        let sessions = Arc::new(SessionStore::new());
        let token = sessions.issue(
            Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        let state = ApiState {
            store,
            logs: None,
            flows: None,
            ipasn: crate::passive::ipasn::empty_handle(),
            nodes: Arc::new(StaticNodeList::demo()),
            alerts: Arc::new(crate::alerts::new_manager()),
            host_sample: Arc::new(std::sync::Mutex::new(None)),
            admin: None,
            sessions,
            login_throttle: Arc::new(LoginThrottle::new()),
            history: None,
            event_engine: None,
            public_access: crate::api::public_access::handle(
                crate::api::public_access::PublicAccess::closed(),
            ),
            is_leader: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            ldap: None,
            oidc: None,
            oidc_flight: Arc::new(yagra_auth::oidc::OidcFlight::new()),
            enable_mcp: false,
            rca: None,
            webtls: None,
            bus_tls: None,
            upgrade: None,
            upgrade_bus: None,
            metrics: None,
            started: std::time::SystemTime::now(),
            poller_logs: None,
            device_reads: None,
        };
        (state, token)
    }

    /// A private (auth-required) state plus a freshly issued token for `role` — for RBAC tests on
    /// admin-only writes (e.g. the Shared Dashboard PUT).
    fn state_with_role_token(role: yagra_common::Role) -> (ApiState, String) {
        use yagra_common::{Principal, Scope};
        let sessions = Arc::new(SessionStore::new());
        let token = sessions.issue(Uuid::new_v4(), Principal::new(role, Scope::All), "u1");
        let state = ApiState {
            store: Arc::new(InMemorySink::default()),
            logs: None,
            flows: None,
            ipasn: crate::passive::ipasn::empty_handle(),
            nodes: Arc::new(StaticNodeList::demo()),
            alerts: Arc::new(crate::alerts::new_manager()),
            host_sample: Arc::new(std::sync::Mutex::new(None)),
            admin: None,
            sessions,
            login_throttle: Arc::new(LoginThrottle::new()),
            history: None,
            event_engine: None,
            public_access: crate::api::public_access::handle(
                crate::api::public_access::PublicAccess::closed(),
            ),
            is_leader: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            ldap: None,
            oidc: None,
            oidc_flight: Arc::new(yagra_auth::oidc::OidcFlight::new()),
            enable_mcp: false,
            rca: None,
            webtls: None,
            bus_tls: None,
            upgrade: None,
            upgrade_bus: None,
            metrics: None,
            started: std::time::SystemTime::now(),
            poller_logs: None,
            device_reads: None,
        };
        (state, token)
    }

    fn store_with_reading(node: NodeId, metric: &str, value: f64) -> Arc<dyn MetricStore> {
        let sink = InMemorySink::default();
        sink.ingest(&PollResult {
            samples: vec![Sample::gauge(metric, value)],
            ..PollResult::new(Uuid::nil(), node, 0, CheckOutcome::Reachable)
        });
        Arc::new(sink)
    }

    async fn body_json(resp: Response) -> serde_json::Value {
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn returns_latest_reading() {
        let node = NodeId::from(Uuid::nil());
        let app = router(state_with(store_with_reading(node, "icmp_rtt_ms", 8.0)));

        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/metrics/icmp_rtt_ms"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json["metric"], "icmp_rtt_ms");
        assert_eq!(json["value"], 8.0);
    }

    #[tokio::test]
    async fn missing_metric_returns_error_envelope() {
        let node = NodeId::from(Uuid::nil());
        let app = router(state_with(Arc::new(InMemorySink::default())));

        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/metrics/icmp_rtt_ms"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let json = body_json(resp).await;
        assert_eq!(json["error"]["code"], "metric_not_found");
    }

    #[tokio::test]
    async fn flow_endpoint_returns_503_when_flow_store_disabled() {
        // Default state has `flows: None` (default-OFF) — the flow API must 503, not 500/panic.
        let node = Uuid::nil();
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/flow/top-talkers"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let json = body_json(resp).await;
        assert_eq!(json["error"]["code"], "flow_unavailable");
    }

    #[tokio::test]
    async fn flow_top_talkers_returns_data_when_enabled() {
        use crate::passive::flowstore::{FlowRow, FlowStore, InMemoryFlowStore};
        let node = Uuid::from_u128(7);
        let store = InMemoryFlowStore::default();
        let mk = |src: &str, bytes: u64| FlowRow {
            node_id: node,
            ts_unix_ms: 1_000_000,
            exporter_ip: "192.168.1.1".parse().unwrap(),
            if_index: 2,
            src_ip: src.parse().unwrap(),
            dst_ip: "8.8.8.8".parse().unwrap(),
            src_port: 40000,
            dst_port: 443,
            proto: 6,
            tos: 0,
            src_as: 0,
            dst_as: 0,
            bytes,
            packets: bytes / 100,
            flows: 1,
        };
        store
            .insert_batch(&[mk("10.0.0.2", 5000), mk("10.0.0.3", 100)])
            .await
            .unwrap();

        let mut st = state_with(Arc::new(InMemorySink::default()));
        st.flows = Some(Arc::new(store));
        let app = router(st);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/nodes/{node}/flow/top-talkers?from=0&to=100000"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json[0]["addr"], "10.0.0.2");
        assert_eq!(json[0]["bytes"], 5000);
    }

    #[tokio::test]
    async fn flow_top_as_ranks_and_filters() {
        // Endpoint shape + ordering + protocol filter (AS-name resolution is covered by the
        // `ipasn` unit tests; here `st.ipasn` is None so names stay unset).
        use crate::passive::flowstore::{FlowRow, FlowStore, InMemoryFlowStore};
        let node = Uuid::from_u128(9);
        let store = InMemoryFlowStore::default();
        let mk = |dst: &str, dst_as: u32, proto: u8, bytes: u64| FlowRow {
            node_id: node,
            ts_unix_ms: 1_000_000,
            exporter_ip: "192.168.1.1".parse().unwrap(),
            if_index: 2,
            src_ip: "10.0.0.2".parse().unwrap(),
            dst_ip: dst.parse().unwrap(),
            src_port: 40000,
            dst_port: 443,
            proto,
            tos: 0,
            src_as: 0,
            dst_as,
            bytes,
            packets: bytes / 100,
            flows: 1,
        };
        store
            .insert_batch(&[mk("8.8.8.8", 15169, 6, 5000), mk("1.1.1.1", 13335, 17, 100)])
            .await
            .unwrap();

        let mut st = state_with(Arc::new(InMemorySink::default()));
        st.flows = Some(Arc::new(store));
        let app = router(st);
        // Default dir = dst: AS 15169 (5000) ranks above AS 13335 (100).
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/flow/top-as?from=0&to=100000"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json[0]["asn"], 15169);
        assert_eq!(json[0]["bytes"], 5000);

        // Protocol filter (UDP) narrows to AS 13335 only.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/nodes/{node}/flow/top-as?from=0&to=100000&proto=17"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json.as_array().unwrap().len(), 1);
        assert_eq!(json[0]["asn"], 13335);

        // AS filter narrows to just that ASN (drill-down from the Top-AS card).
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/nodes/{node}/flow/top-as?from=0&to=100000&asn=13335"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json.as_array().unwrap().len(), 1);
        assert_eq!(json[0]["asn"], 13335);
    }

    #[tokio::test]
    async fn flow_conversations_carry_as() {
        // The conversations endpoint surfaces per-flow src/dst ASN (name-resolution is the
        // `ipasn` layer's job; `st.ipasn` is None here so the `*_as_name` stay null).
        use crate::passive::flowstore::{FlowRow, FlowStore, InMemoryFlowStore};
        let node = Uuid::from_u128(11);
        let store = InMemoryFlowStore::default();
        store
            .insert_batch(&[FlowRow {
                node_id: node,
                ts_unix_ms: 1_000_000,
                exporter_ip: "192.168.1.1".parse().unwrap(),
                if_index: 2,
                src_ip: "10.0.0.2".parse().unwrap(),
                dst_ip: "17.248.221.6".parse().unwrap(),
                src_port: 40000,
                dst_port: 443,
                proto: 6,
                tos: 0,
                src_as: 0,     // internal host, unknown AS
                dst_as: 15169, // Google
                bytes: 5000,
                packets: 50,
                flows: 1,
            }])
            .await
            .unwrap();

        let mut st = state_with(Arc::new(InMemorySink::default()));
        st.flows = Some(Arc::new(store));
        let app = router(st);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/nodes/{node}/flow/conversations?from=0&to=100000"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json[0]["src"], "10.0.0.2");
        assert_eq!(json[0]["dst"], "17.248.221.6");
        assert_eq!(json[0]["src_asn"], 0);
        assert_eq!(json[0]["dst_asn"], 15169);
        // No IP→ASN table wired ⇒ names stay null.
        assert!(json[0]["src_as_name"].is_null());
        assert!(json[0]["dst_as_name"].is_null());
    }

    #[test]
    fn metric_name_validation_rejects_injection() {
        assert!(is_valid_metric_name("icmp_rtt_ms"));
        assert!(is_valid_metric_name("_internal:ratio"));
        // PromQL-injection attempts and stray characters are rejected.
        assert!(!is_valid_metric_name("up} or vector(1) #"));
        assert!(!is_valid_metric_name("a b"));
        assert!(!is_valid_metric_name("9starts_with_digit"));
        assert!(!is_valid_metric_name(""));
    }

    #[test]
    fn clamp_range_step_bounds_point_count_but_honors_floors() {
        // A normal request keeps its step (well under the point cap).
        assert_eq!(clamp_range_step(0, 3600, 60, 1), 60);
        // The caller's own minimum floor is respected when the requested step is smaller.
        assert_eq!(clamp_range_step(0, 3600, 5, 60), 60);
        // A huge span at a tiny step is forced up so it yields at most MAX_RANGE_POINTS samples.
        let from = 0;
        let to = 100 * 24 * 3600; // 100 days
        let step = clamp_range_step(from, to, 1, 1);
        assert!(step > 1, "tiny step over a huge span is raised");
        assert!(
            (to - from) / (step as i64) <= MAX_RANGE_POINTS,
            "point count stays within the cap"
        );
        // Degenerate/backwards ranges never divide by zero or underflow; step floors at 1.
        assert_eq!(clamp_range_step(500, 500, 0, 0), 1);
        assert_eq!(clamp_range_step(500, 100, 0, 0), 1);
    }

    #[test]
    fn oid_validation_accepts_dotted_digits_only() {
        assert!(is_valid_oid("1.3.6.1.2.1.31.1.1.1.6"));
        assert!(is_valid_oid("0"));
        // Injection / non-numeric / malformed are rejected.
        assert!(!is_valid_oid("1.3.6.x"));
        assert!(!is_valid_oid("1..3"));
        assert!(!is_valid_oid(".1.3"));
        assert!(!is_valid_oid(""));
        assert!(!is_valid_oid("1.3; DROP"));
    }

    #[tokio::test]
    async fn node_names_batch_resolves_and_is_bounded() {
        // Route registers (no collision with /nodes/:node_id), the JSON body parses, and the
        // read gate is open in public-dashboard mode. Without an admin repo no names resolve, so
        // the response is a well-formed empty array — the client then keeps the raw id (S12).
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let id = Uuid::new_v4();
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node-names")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"ids":["{id}"]}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(body_json(resp).await.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn node_detail_not_found_without_admin() {
        // Skeleton has no metadata store, so node-detail (bindings) reads 404.
        let node = Uuid::nil();
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(body_json(resp).await["error"]["code"], "node_not_found");
    }

    // `poll_now_unavailable_without_admin` moved to `api/nodes.rs` when that handler did, and
    // split in two: it asserted only that an *anonymous* caller sees 503, which is the ordering
    // this migration deliberately reverses. The replacements pin both halves — anonymous ⇒ 401
    // (availability is not disclosed before authentication), authorized ⇒ 503.

    #[tokio::test]
    async fn interfaces_empty_array_without_admin() {
        // Interface inventory is PostgreSQL-only; skeleton returns an empty array, not 503.
        let node = Uuid::nil();
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/interfaces"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert!(json.is_array());
        assert_eq!(json.as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn interface_series_returns_aligned_arrays() {
        // No history (in-memory store) ⇒ 200 with empty, aligned series arrays.
        let node = Uuid::nil();
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/interfaces/3/series"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert!(json["timestamps"].is_array());
        assert_eq!(json["timestamps"].as_array().unwrap().len(), 0);
        // Every series the DTO promises is present, packets and discards included — an absent key
        // would deserialize as `undefined` in the WebUI and draw an empty chart rather than
        // failing, so the unit toggle would look like "no data" instead of a missing field.
        for k in [
            "in_bps",
            "out_bps",
            "in_ucast_pps",
            "out_ucast_pps",
            "in_errors",
            "out_errors",
            "in_discards",
            "out_discards",
        ] {
            assert!(json[k].is_array(), "{k} must be an array");
        }
    }

    #[tokio::test]
    async fn invalid_metric_name_returns_bad_request() {
        let node = NodeId::from(Uuid::nil());
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/metrics/bad%20name"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let json = body_json(resp).await;
        assert_eq!(json["error"]["code"], "invalid_metric_name");
    }

    #[tokio::test]
    async fn lists_nodes_with_derived_state() {
        let node = NodeId::from(Uuid::nil());
        // Demo node has a live RTT ⇒ state "ok".
        let app = router(state_with(store_with_reading(node, "icmp_rtt_ms", 8.0)));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json["nodes"][0]["id"], node.to_string());
        assert_eq!(json["nodes"][0]["state"], "ok");
    }

    #[tokio::test]
    async fn node_without_reading_is_unknown() {
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let json = body_json(resp).await;
        assert_eq!(json["nodes"][0]["state"], "unknown");
    }

    #[tokio::test]
    async fn range_returns_points_array() {
        let node = NodeId::from(Uuid::nil());
        // In-memory store has no history, so points is an empty array (not an error).
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/metrics/icmp_rtt_ms/range"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json["metric"], "icmp_rtt_ms");
        assert!(json["points"].is_array());
    }

    // `create_node` moved to `api/nodes.rs` and is guard-first now, so its skeleton-mode answer to
    // an *anonymous* caller is 401 rather than 503 — pinned from both sides by
    // `nodes::tests::every_inventory_write_is_authenticated_before_anything_else` and
    // `nodes::tests::editing_the_inventory_takes_manage_config`.

    #[tokio::test]
    async fn node_status_reports_state_and_alerts() {
        let node = NodeId::from(Uuid::nil());
        // Demo node has a live RTT but no alert-engine activity ⇒ fallback state "ok",
        // and no active alerts attributed to it.
        let app = router(state_with(store_with_reading(node, "icmp_rtt_ms", 8.0)));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{node}/status"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json["node_id"], node.to_string());
        assert_eq!(json["state"], "ok");
        assert_eq!(json["alerts"].as_array().map(Vec::len), Some(0));
    }

    #[tokio::test]
    async fn alerts_empty_by_default() {
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/alerts")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json.as_array().map(Vec::len), Some(0));
    }

    #[tokio::test]
    async fn private_mode_rejects_unauthenticated_reads() {
        // Default (non-public) mode: listing nodes without a token is 401.
        let (state, _token) = private_state_with(Arc::new(InMemorySink::default()));
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let json = body_json(resp).await;
        assert_eq!(json["error"]["code"], "unauthorized");
    }

    #[tokio::test]
    async fn private_mode_allows_reads_with_viewer_token() {
        let node = NodeId::from(Uuid::nil());
        let (state, token) = private_state_with(store_with_reading(node, "icmp_rtt_ms", 8.0));
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/nodes")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json["nodes"][0]["id"], node.to_string());
    }

    #[tokio::test]
    async fn roles_matrix_lists_roles_and_permissions() {
        // The matrix is a read endpoint: gated like other reads (View), and it reflects grants().
        let (state, token) = private_state_with(Arc::new(InMemorySink::default()));
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/roles")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        assert_eq!(json["permissions"].as_array().unwrap().len(), 10);
        let roles = json["roles"].as_array().unwrap();
        assert_eq!(roles.len(), 3);
        let admin = roles.iter().find(|r| r["key"] == "admin").unwrap();
        let admin_perms = admin["permissions"].as_array().unwrap();
        assert!(admin_perms.iter().any(|p| p == "manage_users"));
        let viewer = roles.iter().find(|r| r["key"] == "viewer").unwrap();
        assert_eq!(viewer["permissions"].as_array().unwrap(), &vec!["view"]);
    }

    #[tokio::test]
    async fn roles_matrix_requires_auth_in_private_mode() {
        let (state, _token) = private_state_with(Arc::new(InMemorySink::default()));
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/roles")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn private_mode_healthz_stays_open() {
        // The liveness probe is never gated, even in private mode.
        let (state, _token) = private_state_with(Arc::new(InMemorySink::default()));
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn healthz_returns_ok() {
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn report_sections_catalog_is_open_read() {
        // The section catalog is static — served even in skeleton mode — and drives the builder.
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/reports/sections")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json = body_json(resp).await;
        let kinds: Vec<&str> = json
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["kind"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"availability-summary"));
        assert!(kinds.contains(&"top-cpu"));
    }

    #[tokio::test]
    async fn report_runs_empty_without_admin() {
        // No DB wired ⇒ the saved-reports list is an empty array (not a 503), like analysis jobs.
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/reports/runs")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await, serde_json::json!([]));
    }

    #[tokio::test]
    async fn create_report_definition_forbidden_for_non_admin() {
        // Reports are a shared resource: writing a definition needs ManageConfig (admin only). A
        // Viewer is rejected before any DB/admin work (decision is testable without a DB).
        let (state, token) = state_with_role_token(yagra_common::Role::Viewer);
        let resp = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/reports/definitions")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"name":"Weekly","spec":{"version":1,"sections":[]}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(body_json(resp).await["error"]["code"], "forbidden");
    }

    #[tokio::test]
    async fn create_report_schedule_admin_passes_authorization() {
        // Admin clears the RBAC gate; with no DB wired it hits the admin/503 fallback — proving
        // ManageConfig admits Admin (auth passed → 503, not 403).
        let (state, token) = state_with_role_token(yagra_common::Role::Admin);
        let resp = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/reports/schedules")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"definition_id":"00000000-0000-0000-0000-000000000000","frequency":"daily","at_hour":9,"at_minute":0}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body_json(resp).await["error"]["code"], "admin_unavailable");
    }

    #[tokio::test]
    async fn readyz_reflects_leadership() {
        // Leader (the default in test state) ⇒ ready.
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Standby (advisory lock not held) ⇒ 503 so a load balancer routes elsewhere.
        let mut state = state_with(Arc::new(InMemorySink::default()));
        state.is_leader = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let app = router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    // ── Passive events API ──

    // ── Distributed poller pool (ADR-009/020) — Pollers API ───────────────────

    /// A test send (ADR-192) reads one channel and writes nothing, and it demands ManageSystem, so
    /// the read-shaped check cannot see it. The siblings that do write a channel still invalidate:
    /// the exemption is the path ending in `/test`, not the channel subtree.
    #[test]
    fn testing_a_notification_channel_does_not_dirty_the_config_generation() {
        assert!(!changes_monitoring_config(
            "/api/v1/notification-channels/abc/test"
        ));
        for path in [
            "/api/v1/notification-channels",
            "/api/v1/notification-channels/abc",
            "/api/v1/notification-channels/abc/template",
        ] {
            assert!(changes_monitoring_config(path), "{path} must invalidate");
        }
    }

    /// Registering a tag (ADR-263 Inc.2) writes a table no rebuild reads, and it demands
    /// ManageSystem, so the read-shaped check cannot see it. Renaming or deleting a tag rewrites
    /// the labels nodes carry, so both still invalidate.
    #[test]
    fn registering_a_tag_does_not_dirty_the_config_generation() {
        assert!(!changes_monitoring_config("/api/v1/node-tags"));
        for path in ["/api/v1/node-tags/rename", "/api/v1/node-tags/delete"] {
            assert!(changes_monitoring_config(path), "{path} must invalidate");
        }
    }

    #[test]
    fn expensive_reads_wearing_post_do_not_dirty_the_config_generation() {
        // S6 caches a full-fleet alert-config rebuild keyed on this generation. Launching an
        // analysis or asking for an explanation changes no monitoring config, so counting either
        // as a config write would force a fleet-wide rebuild on the next 30s tick — during an
        // incident, which is when the fleet is largest and busiest.
        assert!(!changes_monitoring_config("/api/v1/rca"));
        assert!(!changes_monitoring_config("/api/v1/analysis/jobs"));
        assert!(!changes_monitoring_config(
            "/api/v1/analysis/jobs/abc/cancel"
        ));
        // Generating a report, and sending a schedule's report now (ADR-279).
        assert!(!changes_monitoring_config(
            "/api/v1/reports/definitions/abc/run"
        ));
        assert!(!changes_monitoring_config(
            "/api/v1/reports/schedules/abc/send"
        ));
        // Saving a schedule is still a write.
        assert!(changes_monitoring_config("/api/v1/reports/schedules/abc"));
        // Everything else still invalidates — a deny-list, so a new write handler is dirty by
        // default rather than silently skipping a rebuild it needed.
        for path in [
            "/api/v1/nodes",
            "/api/v1/nodes/abc/collection",
            "/api/v1/thresholds",
            "/api/v1/groups",
            "/api/v1/llm/config",
            "/api/v1/some-endpoint-invented-tomorrow",
        ] {
            assert!(changes_monitoring_config(path), "{path} must invalidate");
        }
    }

    #[test]
    fn saving_presentation_state_does_not_dirty_the_config_generation() {
        // These three store an opaque JSON document the backend never parses and no rebuild input
        // reads, and each is written by a direct-manipulation gesture that saves per adjustment.
        // Counting them made *laying out a dashboard* force a full-fleet re-resolution on the next
        // tick — a DB scan, a per-node spec build and a credential decrypt in the scheduler, plus
        // three other rebuilds. Nothing failed and nothing was logged, which is why it survived: a
        // redundant rebuild produces the right answer, just at fleet-scale cost.
        for path in [
            "/api/v1/preferences",
            "/api/v1/dashboard",
            "/api/v1/shared-dashboard",
        ] {
            assert!(
                !changes_monitoring_config(path),
                "{path} must not invalidate"
            );
        }
        // Exact match, not a prefix: a future sibling under one of these names is a new endpoint
        // that has to argue for its own exemption rather than inheriting one.
        assert!(changes_monitoring_config("/api/v1/dashboards"));
        assert!(changes_monitoring_config("/api/v1/preferences/reset"));
    }

    #[test]
    fn ones_own_preferences_are_not_audited_and_nothing_else_rides_along() {
        use axum::http::Method;
        // ADR-154: the document is the caller's own screen chrome, written by gestures, and the
        // audit log is kept forever. Both verbs are asked so the exemption is seen to be about the
        // PUT the endpoint serves, not about the path being skipped outright.
        assert!(!is_audited(&Method::PUT, "/api/v1/preferences"));
        assert!(!is_audited(&Method::GET, "/api/v1/preferences"));
        // Exact match: a sibling is a new endpoint that argues for itself.
        assert!(is_audited(&Method::PUT, "/api/v1/preferences/reset"));
        assert!(is_audited(&Method::PUT, "/api/v1/preferencesx"));
        // The other presentation documents keep their rows. The shared dashboard changes what other
        // people see, and the personal one is composed by hand rather than by a gesture.
        assert!(is_audited(&Method::PUT, "/api/v1/dashboard"));
        assert!(is_audited(&Method::PUT, "/api/v1/shared-dashboard"));
        assert!(is_audited(
            &Method::PUT,
            "/api/v1/pins/nodes/00000000-0000-0000-0000-000000000001"
        ));
        // The long-standing exemptions and the ordinary case, unchanged.
        assert!(!is_audited(&Method::POST, "/api/v1/auth/login"));
        assert!(!is_audited(&Method::POST, "/api/v1/ingest/webhook/abc"));
        assert!(is_audited(&Method::POST, "/api/v1/nodes"));
        assert!(!is_audited(&Method::GET, "/api/v1/nodes"));
    }

    /// Pinning is one account's navigation (ADR-146): it must not rebuild the fleet's poll specs.
    ///
    /// The one prefix among the presentation exemptions, because the pinned id is in the path. The
    /// second half pins the trailing slash — a sibling route whose name merely starts with `pins`
    /// has to argue for its own exemption.
    #[test]
    fn pinning_does_not_dirty_the_config_generation() {
        let id = "8c7e1b0a-0000-4000-8000-000000000001";
        for path in [
            format!("/api/v1/pins/nodes/{id}"),
            format!("/api/v1/pins/groups/{id}"),
        ] {
            assert!(
                !changes_monitoring_config(&path),
                "{path} must not invalidate"
            );
        }
        assert!(changes_monitoring_config("/api/v1/pinsets"));
    }

    /// 🚨 Proposing a move must not rebuild the fleet's poll specs; making one must.
    ///
    /// This pair is here because **no mechanical check covers it**. The one below only looks at
    /// routes whose handler demands a *read* permission, and `/nodes/move-preview` demands
    /// ManageConfig — the operator is deciding a move — so it is invisible there. Forgetting the
    /// exemption costs a full-fleet re-resolution on every press of the preview button, silently
    /// and with nothing in the log (ADR-124 decision 8).
    #[test]
    fn detecting_an_endpoint_does_not_dirty_the_config_generation_but_importing_it_does() {
        let id = "00000000-0000-0000-0000-000000000001";
        assert!(
            !changes_monitoring_config(&format!("/api/v1/discovered-endpoints/{id}/probe")),
            "Detect writes nothing a rebuild reads and must not invalidate"
        );
        assert!(
            changes_monitoring_config(&format!("/api/v1/discovered-endpoints/{id}/import")),
            "an import creates a node"
        );
    }

    /// ADR-186: starting a rediscovery writes nothing a rebuild reads; applying one may move the
    /// node's profile, so it must invalidate.
    #[test]
    fn rediscovering_does_not_dirty_the_config_generation_but_applying_it_does() {
        let id = "00000000-0000-0000-0000-000000000001";
        assert!(!changes_monitoring_config(&format!(
            "/api/v1/nodes/{id}/rediscover"
        )));
        assert!(changes_monitoring_config(&format!(
            "/api/v1/nodes/{id}/rediscover/apply"
        )));
    }

    /// ADR-187 Inc.2: the overlap screen's rules and acknowledgements are read only by that
    /// screen, so marking an overlap must not re-resolve the fleet. The trailing slash is pinned:
    /// a sibling route merely starting with the name argues for its own exemption.
    #[test]
    fn subnet_overlap_writes_do_not_dirty_the_config_generation() {
        let id = "00000000-0000-0000-0000-000000000001";
        for path in [
            "/api/v1/subnet-overlaps/rules".to_owned(),
            format!("/api/v1/subnet-overlaps/rules/{id}"),
            "/api/v1/subnet-overlaps/acks".to_owned(),
        ] {
            assert!(
                !changes_monitoring_config(&path),
                "{path} must not invalidate"
            );
        }
        assert!(changes_monitoring_config("/api/v1/subnet-overlapsx"));
        assert!(
            !changes_monitoring_config("/api/v1/prefix-gaps/acks"),
            "a missing-prefix mark is read only by its own screen"
        );
        // ADR-205 Inc.2: the try order is read by the credential list alone. The writes that
        // change a secret the scheduler binds stay dirty, and so does a credential's own id path.
        assert!(
            !changes_monitoring_config("/api/v1/credentials/order"),
            "the credential order is read by no rebuild"
        );
        // ADR-210 stage 2: fetching now writes nothing.
        assert!(!changes_monitoring_config(
            "/api/v1/nodes/00000000-0000-4000-8000-000000000001/config-backup/fetch"
        ));
        // ADR-222 and ADR-210 stage 6: a save, automatic save and the schedule are read by no
        // rebuild.
        assert!(!changes_monitoring_config(
            "/api/v1/nodes/00000000-0000-4000-8000-000000000001/config-backup/save"
        ));
        assert!(!changes_monitoring_config(
            "/api/v1/config-backups/auto-save"
        ));
        assert!(!changes_monitoring_config("/api/v1/config-backup-schedule"));
        // ADR-210 stage 4: testing the Git destination writes nothing; saving it stays dirty.
        assert!(!changes_monitoring_config(
            "/api/v1/config-backup-remote/test"
        ));
        assert!(changes_monitoring_config("/api/v1/config-backup-remote"));
        // ADR-210: reading a secret back writes nothing.
        assert!(
            !changes_monitoring_config(
                "/api/v1/credentials/00000000-0000-4000-8000-000000000001/reveal"
            ),
            "revealing a credential is read by no rebuild"
        );
        for dirty in [
            "/api/v1/credentials",
            "/api/v1/credentials/00000000-0000-4000-8000-000000000001",
        ] {
            assert!(
                changes_monitoring_config(dirty),
                "{dirty} changes a credential"
            );
        }
    }

    #[test]
    fn previewing_a_rename_to_the_device_name_does_not_dirty_the_config_generation() {
        assert!(!changes_monitoring_config(
            "/api/v1/nodes/name-from-device/preview"
        ));
        assert!(changes_monitoring_config("/api/v1/nodes/name-from-device"));
    }

    #[test]
    fn proposing_a_move_does_not_dirty_the_config_generation_but_making_one_does() {
        assert!(
            !changes_monitoring_config("/api/v1/nodes/move-preview"),
            "the preview writes nothing and must not invalidate"
        );
        assert!(
            !changes_monitoring_config("/api/v1/nodes/move-preview/subtree"),
            "the subtree preview writes nothing and must not invalidate"
        );
        assert!(
            changes_monitoring_config("/api/v1/nodes/move"),
            "a move changes which folder a node's thresholds and pool come from"
        );
    }

    /// 🚨 A manual poll dispatches existing checks and must not rebuild the fleet (ADR-124 Inc.12).
    ///
    /// Invisible to the mechanical check below, like the two previews: the handler demands
    /// `ManageConfig`. **Both spellings are asserted** — the single-node form was not exempt until
    /// Inc.12, and it is the button an operator presses right after every other edit on the Nodes
    /// screen, so every press re-resolved the poll specs for the whole fleet.
    #[test]
    fn polling_now_does_not_dirty_the_config_generation() {
        for path in [
            "/api/v1/nodes/poll",
            "/api/v1/nodes/11111111-1111-4111-8111-111111111111/poll",
        ] {
            assert!(
                !changes_monitoring_config(path),
                "{path} dispatches existing checks and must not invalidate"
            );
        }
        // The neighbouring node routes still do: the exemption is the path ending in `/poll`, not
        // everything under `/nodes/`.
        assert!(changes_monitoring_config("/api/v1/nodes/pool"));
        assert!(changes_monitoring_config(
            "/api/v1/nodes/11111111-1111-4111-8111-111111111111/pool"
        ));
    }

    /// 🚨 Sorting a folder writes rows and still must not rebuild the fleet (ADR-130 decision 4).
    ///
    /// Invisible to the mechanical check below for the same reason `/nodes/move-preview` is: the
    /// handler demands `ManageConfig`. The difference is that this one genuinely writes — so the
    /// only thing keeping it exempt is the fact that no rebuilder reads `sort_order`, and the only
    /// thing recording that fact is this test.
    /// Sorting skips the config generation but not the browsers: the tree's order is what it
    /// changes (ADR-019 Inc.2). Every other exempt path stays silent on the change feed.
    #[test]
    fn sorting_a_folder_still_tells_the_open_trees() {
        assert!(changes_what_the_tree_draws("/api/v1/node-groups/abc/sort"));
        assert!(!changes_what_the_tree_draws("/api/v1/preferences"));
        assert!(!changes_what_the_tree_draws("/api/v1/nodes/poll"));
        assert!(!changes_what_the_tree_draws(
            "/api/v1/netbox/servers/abc/sync"
        ));
        // Never both: a path that bumps the generation already publishes through `bump()`.
        assert!(!changes_monitoring_config("/api/v1/node-groups/abc/sort"));
    }

    #[test]
    fn sorting_a_folder_does_not_dirty_the_config_generation() {
        assert!(
            !changes_monitoring_config("/api/v1/node-groups/abc/sort"),
            "sort_order is display order; no rebuild reads it"
        );
        // The prefix/suffix match must not swallow its neighbours, which do invalidate.
        assert!(changes_monitoring_config(
            "/api/v1/node-groups/abc/placement"
        ));
        assert!(changes_monitoring_config("/api/v1/node-groups/abc/pool"));
        assert!(changes_monitoring_config("/api/v1/node-groups/abc"));
    }

    /// Placing boxes on the network map is drawn, not monitored (ADR-274): it must not re-resolve
    /// the fleet on every drag, and it must still tell the other open maps to re-read.
    #[test]
    fn placing_boxes_on_the_map_does_not_dirty_the_config_generation() {
        assert!(!changes_monitoring_config("/api/v1/topology/map/placement"));
        assert!(changes_what_the_tree_draws(
            "/api/v1/topology/map/placement"
        ));
        // The decisions about links beside it change the graph the alert grouping reads.
        assert!(changes_monitoring_config("/api/v1/topology/link-overrides"));
        assert!(!changes_what_the_tree_draws(
            "/api/v1/topology/link-overrides"
        ));
    }

    /// ADR-210 stage 13: switching config backup on node after node must not rebuild the fleet's
    /// poll specs each time, and an open Config tab must still hear about it.
    #[test]
    fn config_backup_settings_tell_the_screens_without_rebuilding_the_fleet() {
        let node = "/api/v1/nodes/00000000-0000-4000-8000-000000000001";
        for path in [
            format!("{node}/config-backup"),
            format!("{node}/config-backup/rescan"),
            "/api/v1/config-backups/switch".to_owned(),
        ] {
            assert!(
                !changes_monitoring_config(&path),
                "{path} is read by no rebuild"
            );
            assert!(
                changes_what_the_tree_draws(&path),
                "{path} changes what an open Config tab shows"
            );
        }
        // The look before the switch writes nothing, and a fetch, a save or a test asked for is no
        // setting, so nobody hears about them.
        for path in [
            "/api/v1/config-backups/plan",
            "/api/v1/config-backups/fetch",
            "/api/v1/config-backups/try-now",
            "/api/v1/config-backups/save",
            "/api/v1/config-backups/search",
            "/api/v1/config-rules/test",
            "/api/v1/config-backups/auto-save/test",
        ] {
            assert!(!changes_monitoring_config(path) && !changes_what_the_tree_draws(path));
        }
        // The node itself, and the sibling whose name only starts the same, are not swallowed.
        for path in [
            node.to_owned(),
            format!("{node}/bindings"),
            "/api/v1/config-backup-remote".to_owned(),
        ] {
            assert!(
                changes_monitoring_config(&path),
                "{path} must still rebuild"
            );
        }
        // A fetch is not a setting: it stays silent on both.
        assert!(!changes_what_the_tree_draws(&format!(
            "{node}/config-backup/fetch"
        )));
    }

    /// Both integrations' "Sync now" only record a request; the sync loop that serves it bumps the
    /// generation itself when something it writes changes. Nothing else keeps these exempt.
    #[test]
    fn asking_an_integration_to_sync_does_not_dirty_the_config_generation() {
        assert!(!changes_monitoring_config("/api/v1/meraki/orgs/abc/sync"));
        assert!(!changes_monitoring_config(
            "/api/v1/netbox/servers/abc/sync"
        ));
        assert!(!changes_monitoring_config(
            "/api/v1/census/servers/abc/sync"
        ));
        assert!(!changes_monitoring_config("/api/v1/cloud/orgs/abc/sync"));
        assert!(!changes_monitoring_config("/api/v1/cloud/orgs/discover"));
        assert!(changes_monitoring_config("/api/v1/cloud/orgs/abc"));
        assert!(changes_monitoring_config("/api/v1/census/servers/abc"));
        assert!(changes_monitoring_config("/api/v1/census/servers"));
        // "Test connection" writes nothing. Neither handler's permission says so, so nothing else
        // would notice one of these being counted.
        assert!(!changes_monitoring_config("/api/v1/netbox/test"));
        assert!(!changes_monitoring_config("/api/v1/census/test"));
        // The suffix match must not swallow the writes beside them, which do invalidate.
        assert!(changes_monitoring_config("/api/v1/netbox/servers/abc"));
        assert!(changes_monitoring_config("/api/v1/netbox/servers"));
        assert!(changes_monitoring_config("/api/v1/meraki/orgs/abc"));
    }

    /// A route registered with a mutating method whose handler asks only for a **read** permission
    /// is by definition not a config write, so it must not dirty the generation.
    ///
    /// This is the one part of the exception list that can be mechanized. The judgement the doc
    /// comment describes — "does the rebuild read what this writes?" — cannot be, because a config
    /// *test* legitimately demands `ManageConfig` while writing nothing; those four had drifted out
    /// of the list for exactly that reason and were only found by measuring a live deployment.
    /// `POST /api/v1/node-names` is the case this test would have caught for free: a `RequireView`
    /// batch id→name lookup that is a POST only because the id list is too long for a query string,
    /// firing on every table that shows a node reference.
    ///
    /// Deliberately source-text and deliberately skip-on-unknown, in the same shape as
    /// `openapi.rs::every_documented_body_is_the_type_its_handler_returns`: a handler whose guards
    /// this cannot parse is skipped rather than failed, and the count is asserted so "the parser
    /// stopped matching" cannot masquerade as "everything is exempt".
    #[test]
    fn every_read_shaped_write_route_is_exempt_from_the_dirty_signal() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api");
        let mut examined = 0usize;
        let mut offenders = Vec::new();

        for entry in std::fs::read_dir(&dir).expect("read src/api") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).expect("read module");

            for chunk in src.split(".route(").skip(1) {
                let Some(route) = chunk.split('"').nth(1) else {
                    continue;
                };
                // `audit_mw` never reaches these two families, so they are not this list's business.
                if !route.starts_with("/api/v1/")
                    || route.starts_with("/api/v1/auth/")
                    || route.starts_with("/api/v1/ingest/")
                {
                    continue;
                }
                let head = &chunk[..chunk.len().min(400)];
                for verb in ["post(", "put(", "delete(", "patch("] {
                    let Some(handler) = head.split(verb).nth(1).and_then(|r| r.split(')').next())
                    else {
                        continue;
                    };
                    let handler = handler.trim();
                    // The signature runs to the `{` that opens the body — the same cut
                    // `openapi.rs` makes. Stopping at a newline instead would silently mis-read
                    // every single-line signature (a third of them) by scanning into the body.
                    let Some(sig) = src
                        .split_once(&format!("async fn {handler}("))
                        .and_then(|(_, s)| s.split_once('{'))
                        .map(|(s, _)| s)
                    else {
                        continue; // handler lives in another module, or an unparsed shape
                    };
                    let mut guards: Vec<String> = sig
                        .match_indices("Require")
                        .map(|(i, _)| {
                            sig[i..]
                                .chars()
                                .take_while(char::is_ascii_alphanumeric)
                                .collect()
                        })
                        .collect();
                    if sig.contains(": Caller") {
                        guards.push("Caller".to_owned());
                    }
                    if guards.is_empty() {
                        continue; // no permission guard at all — nothing to conclude
                    }
                    examined += 1;
                    let read_only = guards.iter().all(|g| g == "RequireView" || g == "Caller");
                    if read_only && changes_monitoring_config(route) {
                        offenders.push(format!("{verb}…) {route} → {handler} {guards:?}"));
                    }
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "these mutating routes need only a read permission, so they write no config — add them \
             to changes_monitoring_config's exception list: {offenders:#?}"
        );
        // A floor, not the exact count: new endpoints land here all the time, but a parser that
        // silently stopped matching would report zero offenders out of zero routes and pass.
        assert!(
            examined >= 30,
            "only examined {examined} mutating routes — the signature parser has probably drifted"
        );
    }

    // ── AI-assisted RCA (ADR-029) ────────────────────────────────────────────

    #[tokio::test]
    async fn rca_endpoints_are_absent_by_default_rather_than_half_working() {
        // The most important property of this feature: an installation that has configured no
        // provider makes no outbound call and exposes no half-enabled surface. With no
        // orchestrator every RCA route answers 503 — and it *answers*, so the routes are
        // registered (a 404 here would mean a path typo, which this also catches).
        let (state, token) = state_with_role_token(yagra_common::Role::Admin);
        let app = router(state);
        let node = Uuid::nil();
        let cases: Vec<(&str, String, Option<String>)> = vec![
            ("GET", "/api/v1/llm/config".to_owned(), None),
            (
                "PUT",
                "/api/v1/llm/config".to_owned(),
                Some(r#"{"provider":"claude","model":"m","api_key":"k"}"#.to_owned()),
            ),
            ("POST", "/api/v1/llm/test".to_owned(), Some("{}".to_owned())),
            (
                "POST",
                "/api/v1/rca".to_owned(),
                Some(format!(r#"{{"node":"{node}","check":"{node}"}}"#)),
            ),
        ];
        for (method, uri, body) in cases {
            let mut req = Request::builder()
                .method(method)
                .uri(&uri)
                .header(AUTHORIZATION, format!("Bearer {token}"));
            if body.is_some() {
                req = req.header("content-type", "application/json");
            }
            let resp = app
                .clone()
                .oneshot(req.body(body.map_or(Body::empty(), Body::from)).unwrap())
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{method} {uri} must be unavailable — not enabled, not missing"
            );
        }
    }

    #[tokio::test]
    async fn an_anonymous_caller_cannot_learn_whether_ai_is_configured() {
        // Authorization is checked before availability in these handlers, so an unauthenticated
        // prober gets a flat 401 rather than a 503-vs-200 that would tell them whether this
        // installation has an LLM wired up and which vendor it is.
        let (state, _token) = state_with_role_token(yagra_common::Role::Admin);
        let resp = router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/v1/llm/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn generating_an_explanation_needs_more_than_view() {
        // Generation spends money and sends the incident to a third party, so a Viewer cannot
        // trigger it. The 403 lands before any store or provider work.
        let (state, token) = state_with_role_token(yagra_common::Role::Viewer);
        let node = Uuid::nil();
        let resp = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rca")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"node":"{node}","check":"{node}"}}"#
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(body_json(resp).await["error"]["code"], "forbidden");
    }

    #[tokio::test]
    async fn an_operator_may_generate_but_not_configure() {
        // The permission split. The people carrying the pager can ask for an explanation
        // (AckAlerts ⇒ 503: authorized, merely unconfigured), while choosing the vendor and
        // holding its credential stays with an admin (ManageConfig ⇒ 403 for an operator).
        let (state, token) = state_with_role_token(yagra_common::Role::Operator);
        let app = router(state);
        let node = Uuid::nil();
        let generate = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rca")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"node":"{node}","check":"{node}"}}"#
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(generate.status(), StatusCode::SERVICE_UNAVAILABLE);

        let configure = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/llm/config")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"provider":"claude","model":"m"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(configure.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_stored_report_is_no_longer_readable_by_id() {
        // `GET /api/v1/rca/{id}` was removed: nothing ever called it — the modal renders the report
        // returned by the `POST` that generated it, and there is no history view to open one from.
        // It now 404s like any other unrouted path, which is what this pins; the report itself is
        // still stored and still comes back from `POST /api/v1/rca` (its cache hit re-serves it).
        let (state, token) = state_with_role_token(yagra_common::Role::Viewer);
        let resp = router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/rca/{}", Uuid::nil()))
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_bootstrap_config_reports_rca_as_off() {
        // The WebUI hides the "Explain this incident" action on this flag, so an operator is never
        // offered a button that can only 503.
        let app = router(state_with(Arc::new(InMemorySink::default())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(body_json(resp).await["rca_enabled"], false);
    }

    /// ADR-217: the routes that hand oxidized plaintext secrets are not on the northbound port, and
    /// the internal port is not a second way into the API. "Not 404" is the assertion on the side
    /// that serves a route, because what it answers (401, 503, 200) depends on the state, not on the
    /// edge.
    #[tokio::test]
    async fn internal_routes_answer_on_the_internal_listener_alone() {
        async fn status(listener: Listener, method: &str, path: &str) -> StatusCode {
            let app = listener.edge(router(super::tests_support::public_state()));
            app.oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        }
        let internal = [
            ("GET", "/internal/oxidized/nodes"),
            ("POST", "/internal/oxidized/events"),
            ("GET", "/internal/oxidized/push"),
            ("POST", "/internal/oxidized/push"),
        ];
        for (method, path) in internal {
            assert_eq!(
                status(Listener::Public, method, path).await,
                StatusCode::NOT_FOUND,
                "{method} {path} on the northbound port"
            );
            assert_ne!(
                status(Listener::Internal, method, path).await,
                StatusCode::NOT_FOUND,
                "{method} {path} on the internal port"
            );
        }
        // Spellings that do not start with `/internal/` must not reach those handlers either.
        for path in [
            "//internal/oxidized/nodes",
            "/api/../internal/oxidized/nodes",
            "/%69nternal/oxidized/nodes",
        ] {
            assert_eq!(
                status(Listener::Public, "GET", path).await,
                StatusCode::NOT_FOUND,
                "{path} on the northbound port"
            );
        }
        assert_eq!(
            status(Listener::Public, "GET", "/healthz").await,
            StatusCode::OK
        );
        for path in ["/healthz", "/api/v1/nodes", "/internal/../api/v1/nodes"] {
            assert_eq!(
                status(Listener::Internal, "GET", path).await,
                StatusCode::NOT_FOUND,
                "{path} on the internal port"
            );
        }
    }
}
