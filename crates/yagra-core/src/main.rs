// SPDX-License-Identifier: AGPL-3.0-only
//! Yagra-core — Core/API.
//!
//! Orchestration, scheduling, and the northbound REST API (`/api/v1`, ADR-008/019) the
//! WebUI and external automation consume. Dispatches polling jobs to workers
//! (Yagra-poller) through the bus (Yagra-bus, ADR-003) and owns metadata-store
//! interaction (PostgreSQL) and the TSDB write/read path (VictoriaMetrics).
//!
//! Two run modes (see [`config`]): **live** when the store/bus URLs are present (real
//! PostgreSQL + NATS + VictoriaMetrics), else an in-memory **skeleton** so a bare
//! `cargo run` still serves the API.

// Global allocator (default-on `mimalloc` feature; `--no-default-features` gives the system one
// back). Core allocates short-lived buffers across dozens of Tokio workers for weeks, which is the
// shape glibc's per-thread arenas handle worst: measured on 50k nodes, its resident set climbed
// +162 MiB over 20 minutes and kept going, where this one moved +6 MiB at identical throughput.
// The full comparison is in the workspace Cargo.toml.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL_ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod account;
mod alerts;
mod analysis;
mod api;
mod certs;
mod config;
mod config_bundle;
mod discover;
mod events;
mod fleet;
mod inventory;
mod mcp;
// ⚠️ **This line used to live at the bottom of the file, and the position was load-bearing.**
// Twenty-one files in this crate computed "production code" as everything above the first test
// attribute, so a test-only `mod` declaration at the top of a file truncated their view to its
// imports — both of this file's structural tests failed the moment this sat here. ADR-091 moved
// all twenty-one onto `module_source`, which removes each test-only item instead of cutting at
// the first, so the constraint is gone and this line has come home to prove it.
#[cfg(test)]
mod module_source;
mod monitors;
mod oxidized;
mod passive;
// The source-text checks whose claim is about the whole program, reading core's tree and the
// crates split out of it together (ADR-202 Inc.5).
#[cfg(test)]
mod program_guards;
mod rca;
mod reports;
mod runtime;
mod scheduler;
mod topology;
mod tsdb;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use yagra_telemetry::{shutdown_signal, spawn_cancellable, CancellationToken};

use account::dashboard::{DashboardRepo, PublicDashboardRepo, SharedDashboardRepo};
use account::preferences::UserPrefsRepo;
use alerts::history::AlertHistoryStore;
use alerts::maintenance::MaintenanceRepo;
use alerts::notifications::NotificationRepo;
use alerts::thresholds::ThresholdStore;
use alerts::{AlertManager, Notifier};
use api::{AdminState, ApiState};
use axum::routing::get;
use config::Config;
use discover::collection::CollectionRepo;
use discover::discovery::DiscoveryRunner;
use discover::mib::MibRepo;
use fleet::coordinator::Coordinator;
use fleet::pollers::PollerRepo;
use fleet::volatile::VolatileStore;
use passive::flowstore::{ChStore, FlowRow, FlowStore};
use passive::logstore::{LogStore, VlStore};
use tsdb::sink::InMemorySink;
use tsdb::store::{MetricStore, VmStore};
use uuid::Uuid;
use yagra_auth::audit::AuditRepo;
use yagra_auth::auth::{LoginThrottle, SessionStore, UserStore};
use yagra_auth::{apitokens, auth, ldap, oidc};
use yagra_base::repo::{NodeListing, NodeRepo, StaticNodeList};
use yagra_base::secrets::CredentialStore;
use yagra_base::{config_gen, groups, neighbors, repo, secrets};
use yagra_bus::{NatsBus, PollResult, DEFAULT_POOL};
use yagra_ops::{device_reads, poller_logs, relocation, support_bundle, support_requests, upgrade};
use yagra_telemetry::prometheus::{Handle as PrometheusHandle, Recorder as PrometheusRecorder};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Before anything that could reach a TLS library — `healthcheck` included, since it makes an
    // HTTPS request. Two crypto providers are enabled in this dependency graph, so rustls installs
    // no default and `async_nats` panics building its own client config the moment the bus URL is
    // `tls://` (ADR-065 Inc.5 bug 3).
    yagra_bus::install_tls_crypto_provider();

    // Container HEALTHCHECK entry point: `yagra-core healthcheck` probes our own `/healthz` and
    // exits 0 (healthy) / 1 (not). Dependency-free (reqwest is already linked), so the slim runtime
    // image needs no curl/wget. Handled before any store/bus wiring so it's cheap and side-effect-free.
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        std::process::exit(run_healthcheck().await);
    }

    // `yagra-core migrations` prints the migration set THIS binary embeds, as JSON, and exits.
    // No database, no telemetry, no config — deliberately, because the caller runs it inside the
    // *target* image (`docker run --rm ghcr.io/…/yagra-core:vX migrations`) to learn what an
    // upgrade would apply, before anything is touched (ADR-050 decision 6). Sits beside
    // `healthcheck` and before any wiring for the same reason: cheap and side-effect-free.
    if std::env::args().nth(1).as_deref() == Some("migrations") {
        print_embedded_migrations();
        return Ok(());
    }

    // `yagra-core bus-cert` establishes the TLS material the NATS bus serves and exits (ADR-065).
    // Run as a one-shot by the composition BEFORE the bus starts, which is the whole reason it is a
    // subcommand rather than something core does at startup: core needs the bus, so core cannot be
    // the thing that prepares it. Same pattern as `kek-init` / `tls-init`, and it reuses this
    // image so there is no second place the certificate rules live.
    //
    // Unlike the two probes above this one is NOT side-effect-free — it writes a database row and
    // two files. It is still handled here, before telemetry and any wiring, because everything
    // below it needs a bus.
    if std::env::args().nth(1).as_deref() == Some("bus-cert") {
        let _telemetry = yagra_telemetry::init("yagra-bus-cert");
        return run_bus_cert().await;
    }

    // `yagra-core verify-secrets` counts the sealed rows this deployment holds and how many of
    // them the mounted KEK opens, prints one line of JSON, and exits (ADR-121 decision 6). It is
    // the verdict a *restored* deployment needs — "did the key travel with the database" — and it
    // answers it without HTTP, a token, or a running core, which is why it is a subcommand rather
    // than an endpoint: the caller is a shell script on a host where nothing is logged in yet.
    // `scripts/yagra-restore-verify.sh` reads it too, replacing a `wget` the runtime image has no
    // client for. Read-only and side-effect-free: it never migrates.
    if std::env::args().nth(1).as_deref() == Some("verify-secrets") {
        let _telemetry = yagra_telemetry::init("yagra-verify-secrets");
        std::process::exit(run_verify_secrets().await);
    }

    // `yagra-core oxidized-config` writes the bundled oxidized's configuration file and source
    // token into the shared directory, then exits (ADR-210 stage 2). oxidized reads its
    // configuration only when it starts, so the composition runs this before oxidized and oxidized
    // waits for it. No database and no bus: the file names nothing a store holds.
    if std::env::args().nth(1).as_deref() == Some("oxidized-config") {
        let _telemetry = yagra_telemetry::init("yagra-oxidized-config");
        return run_oxidized_config();
    }

    // Structured logs + optional OpenTelemetry span export (self-observability). The guard flushes
    // spans at shutdown, so keep it alive for the whole process (`main` awaits the run loop below).
    let _telemetry = yagra_telemetry::init("yagra-core");
    // Before anything opens a listener.
    raise_open_file_limit();

    // Self-observability (ADR / monitoring-conventions): install the Prometheus recorder
    // up front so `metrics::counter!` calls anywhere are captured; `/metrics` renders it.
    let metrics = PrometheusRecorder::new()
        .with_buckets(
            rca::orchestrator::LLM_LATENCY_METRIC,
            rca::orchestrator::LLM_LATENCY_BUCKETS_MS,
        )
        .install()
        .map_err(|e| anyhow::anyhow!("install Prometheus recorder: {e}"))?;
    // After the recorder, or the zero goes nowhere (ADR-158).
    yagra_telemetry::register_panic_counter_at_zero();

    match Config::from_env() {
        Some(cfg) => run_live(cfg, metrics).await,
        None => run_skeleton(metrics).await,
    }
}

/// How many files and sockets core asks to be allowed to hold at once. The config-backup relay
/// listens on two ports for every node it covers, all the time (`oxidized/relay.rs`), so the count
/// grows with the inventory: this covers the relay's whole port range (40,000) with room left.
const OPEN_FILES_WANTED: u64 = 65_536;

/// Raise core's own limit on open files (ADR-210 stage 12). Docker's default of 1024 ran out on a
/// PoC deployment at 488 nodes with config backup on, and core then accepted no connection at all:
/// no WebUI, no health check, no metric writes. Core starts either way; a limit that stayed low is
/// logged, because what it causes later does not name it.
fn raise_open_file_limit() {
    match yagra_hoststats::raise_open_file_limit(OPEN_FILES_WANTED) {
        Ok(Some(limit)) if limit.now < OPEN_FILES_WANTED => tracing::warn!(
            limit = limit.now,
            wanted = OPEN_FILES_WANTED,
            "the open-file limit could not be raised as far as wanted; config backup on many nodes may use it up"
        ),
        Ok(Some(limit)) => {
            tracing::info!(before = limit.before, limit = limit.now, "open-file limit");
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "the open-file limit could not be raised"),
    }
}

/// Probe our own `/healthz` for the container HEALTHCHECK. Returns a process exit code: 0 when the
/// endpoint answers 2xx, 1 otherwise. Derives the port from the configured API address (default
/// 8080) so a custom `YAGRA_API_ADDR` still works.
async fn run_healthcheck() -> i32 {
    let addr = config::api_addr_from_env();
    let port = addr.rsplit(':').next().unwrap_or("8080");
    let url = format!("http://127.0.0.1:{port}/healthz");
    let client = match yagra_base::http::builder(
        Duration::from_secs(3),
        yagra_base::http::Redirects::Follow,
    )
    .build()
    {
        Ok(c) => c,
        Err(_) => return 1,
    };
    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => 0,
        _ => 1,
    }
}

/// Print the embedded migration set as one JSON object on stdout (`yagra-core migrations`).
///
/// The checksum is included because it is what distinguishes "this version is already applied" from
/// "this version was applied from *different* SQL" — the second is the case an upgrade planner must
/// never wave through, and sqlx reports it as `VersionMismatch` rather than a missing version.
fn print_embedded_migrations() {
    let migrator = repo::embedded_migrations();
    let migrations: Vec<serde_json::Value> = migrator
        .iter()
        .map(|m| {
            let checksum: String = m.checksum.iter().map(|b| format!("{b:02x}")).collect();
            serde_json::json!({
                "version": m.version,
                "description": m.description.as_ref(),
                "checksum": checksum,
            })
        })
        .collect();
    let doc = serde_json::json!({
        "core_version": env!("CARGO_PKG_VERSION"),
        "migrations": migrations,
    });
    println!("{doc}");
}

/// `yagra-core bus-cert` — establish the bus's TLS material, then exit (ADR-065).
///
/// Reads `YAGRA_DATABASE_URL`, `YAGRA_KEK_FILE` and `YAGRA_BUS_TLS_DIR`; extra subject alternative
/// names come from `YAGRA_BUS_TLS_SANS`. Idempotent: with a valid certificate already stored it only
/// rewrites the files, which is what makes running it on every `up` correct rather than wasteful.
///
/// **It applies migrations, and that is deliberate rather than incidental.** The table it needs is
/// created by a migration, migrations are applied by core, core waits for the bus, and the bus waits
/// for this — so somebody in that cycle has to be able to bring the schema forward. It is the same
/// binary and the same embedded set, and sqlx takes an advisory lock, so core applying them a moment
/// later is a no-op rather than a race. The practical consequence worth knowing: on a fresh
/// deployment the migrations are applied by *this* container, so a failure here reads as
/// "bus-cert-init failed" rather than "core failed".
///
/// Every failure is fatal. This is a one-shot the composition waits on with
/// `service_completed_successfully`, so exiting non-zero stops the bus from starting against a
/// half-written volume — which is the outcome an operator can diagnose, unlike a bus that comes up
/// serving nothing.
async fn run_bus_cert() -> anyhow::Result<()> {
    let db = std::env::var("YAGRA_DATABASE_URL")
        .map_err(|_| anyhow::anyhow!("YAGRA_BUS_TLS needs YAGRA_DATABASE_URL"))?;
    let dir = yagra_common::env::path("YAGRA_BUS_TLS_DIR")
        .ok_or_else(|| anyhow::anyhow!("YAGRA_BUS_TLS_DIR is not set — nowhere to write to"))?;

    let kek = secrets::load_key_provider()?;
    let repo = repo::NodeRepo::connect(&db).await?;
    repo.migrate().await?;

    let bus_tls = certs::bus_cert::BusTlsRepo::new(repo.pool(), kek.clone(), Some(dir.clone()));
    bus_tls
        .ensure_ready(&certs::bus_cert::configured_names())
        .await?;
    // The configuration travels with the image exactly as the composition does (ADR-050 decision 5),
    // so this is a copy on every run rather than a create-if-absent: an upgrade that changes the
    // file must not leave the previous release's copy in place.
    bus_tls.install_server_conf(std::path::Path::new(certs::bus_cert::CONF_IN_IMAGE))?;

    // The Auth Callout account key, and the block that names its public half (ADR-065 Inc.7).
    // Written HERE, in the same run from the same image as the file that includes it — that is the
    // whole design. Routing the issuer through `.env` would make it one value two files have to
    // agree about across an upgrade, and the composition defaults it to the *empty string* rather
    // than leaving it unset, so a disagreement is a bus that will not start.
    //
    // Unconditional, including on a deployment whose bus never leaves the host: it costs one row
    // and one file nats only reads with `-c`. The alternative — generating the key at the moment
    // the switch is pressed — puts a key generation inside the one request an operator is already
    // watching restart their monitoring.
    let callout = certs::bus_callout::BusCalloutRepo::new(repo.pool(), kek, Some(dir));
    let identity = callout.ensure_ready(&config::callout_account()).await?;
    callout.install_conf(&identity)?;

    tracing::info!("bus TLS material is ready");
    Ok(())
}

/// `yagra-core oxidized-config` — write the bundled oxidized's configuration (ADR-210 stage 2).
///
/// The directory comes from `YAGRA_OXIDIZED_HOME`; with it unset there is nothing to configure and
/// this succeeds, so a deployment that removed oxidized does not fail its start-up on this step.
fn run_oxidized_config() -> anyhow::Result<()> {
    let Ok(home) = std::env::var(oxidized::HOME_ENV) else {
        tracing::info!("YAGRA_OXIDIZED_HOME is unset; no oxidized configuration written");
        return Ok(());
    };
    oxidized::config::write(
        std::path::Path::new(&home),
        oxidized::config::SOURCE_URL,
        oxidized::config::EVENTS_URL,
        oxidized::config::PUSH_URL,
        oxidized::config::SAVE_URL,
    )?;
    tracing::info!(
        %home,
        revision = oxidized::config::CONFIG_REVISION,
        "oxidized configuration written"
    );
    Ok(())
}

/// `yagra-core verify-secrets` — can this deployment's KEK still open what it has stored?
///
/// Prints one line of JSON on stdout and returns a process exit code: `0` when every sealed row
/// opened, `1` when some did not, `2` when the question could not be asked at all (no database
/// URL, unreadable KEK, a table that would not read). **The three are deliberately distinct**: a
/// restore script that treats "could not ask" as "all good" is exactly the failure this exists to
/// prevent, and `decryptable < total` is the shape a lost KEK takes — not an error.
///
/// It applies no migrations, unlike `bus-cert` above. The caller has just restored a dump, and the
/// only honest answer about *that* database is one taken without changing it.
async fn run_verify_secrets() -> i32 {
    let Ok(db) = std::env::var("YAGRA_DATABASE_URL") else {
        eprintln!("verify-secrets needs YAGRA_DATABASE_URL");
        return 2;
    };
    let kek = match secrets::load_key_provider() {
        Ok(k) => k,
        Err(e) => {
            eprintln!("verify-secrets could not load the KEK: {e:#}");
            return 2;
        }
    };
    let repo = match repo::NodeRepo::connect(&db).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("verify-secrets could not reach the database: {e:#}");
            return 2;
        }
    };
    let report = match secrets::count_sealed(&repo.pool(), kek).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("verify-secrets could not read a sealed table: {e:#}");
            return 2;
        }
    };
    println!("{}", report.to_json());
    i32::from(report.decryptable() < report.total())
}

/// Live mode: PostgreSQL + NATS + VictoriaMetrics, real ICMP polling end to end.
async fn run_live(cfg: Config, metrics: PrometheusHandle) -> anyhow::Result<()> {
    tracing::info!(
        interval = cfg.poll_interval_secs,
        "Yagra-core starting (live mode)"
    );

    // The KEK, before anything that seals or opens a secret. Loaded once and shared by all five
    // envelope stores (credentials, notification channels, forwarding destinations, OIDC, LLM
    // config). A configured-but-unreadable key file fails startup here rather than later and
    // silently: booting on a substituted key leaves every stored credential undecryptable while
    // the deployment looks healthy (ADR-018/ADR-040).
    let kek = secrets::load_key_provider()?;

    // Metadata store: connect, migrate, seed demo inventory if empty.
    let repo = Arc::new(NodeRepo::connect(&cfg.database_url).await?);
    repo.migrate().await?;
    repo.seed_demo_nodes_if_empty().await?;
    repo.seed_builtin_profiles().await?;
    // Seed the runtime-settings singleton, honoring YAGRA_POLL_INTERVAL_SECS and
    // YAGRA_FLOW_RETENTION_DAYS as the *initial* defaults on first boot only (ON CONFLICT DO
    // NOTHING preserves later UI edits). After this the DB value is authoritative and the
    // scheduler / prune loops re-read it each round.
    repo.seed_app_settings(cfg.poll_interval_secs, cfg.flow_retention_days)
        .await?;
    let mib = Arc::new(MibRepo::new(repo.pool()));
    mib.seed_builtin().await?;

    // Device classification: the operator-editable rules that map a discovered device's
    // sysObjectID / sysDescr to a suggested profile. Loaded into an in-memory classifier that
    // discovery consults per candidate; reloaded on a refresh loop + after a rule edit.
    let classification = Arc::new(discover::classification::ClassificationRepo::new(
        repo.pool(),
    ));
    let classifier = Arc::new(discover::classification::Classifier::empty());
    if let Err(e) = classifier.reload(&classification).await {
        tracing::warn!(error = %e, "failed to load classification rules; discovery will use the generic fallback");
    }

    // Every node's effective poll interval, as the scheduler last resolved it (ADR-144). Made before
    // the two readers that size a `rate()` window, a dwell or a flap window from it. Only the
    // leader's scheduler publishes, so until its first rebuild — and on a standby — every reader
    // answers exactly as it did before the handle existed.
    let poll_intervals = yagra_common::poll_interval::PollIntervals::unknown();
    // Vendor no-reading placeholders by metric name (ADR-156). Published by the config load below and
    // the leader's refresh loop; read by both result consumers before they store or judge a sample.
    let no_reading = yagra_alert::no_reading::NoReadingHandle::default();

    // TSDB + bus.
    let store: Arc<dyn MetricStore> =
        Arc::new(VmStore::new(cfg.tsdb_url.clone()).with_poll_intervals(poll_intervals.clone()));
    let bus = Arc::new(connect_bus(&cfg.bus_url).await?);

    // Event log store (ADR-024, 4th data class). Optional: when a URL is set, passive events are
    // searched from and written to VictoriaLogs and PostgreSQL keeps only alert-linked rows; when
    // unset, events stay entirely in PostgreSQL (backward-compatible).
    let logs: Option<Arc<dyn LogStore>> = cfg
        .logs_url
        .as_deref()
        .map(|u| Arc::new(VlStore::new(u)) as Arc<dyn LogStore>);
    if logs.is_some() {
        tracing::info!("VictoriaLogs event log store enabled");
    }

    // Flow store (ADR-031, the 5th store — traffic-flow tier). Optional/default-OFF: when a
    // ClickHouse URL is set, core subscribes to `yagra.flows`, writes flow records, and serves the
    // flow-query API; when unset the flow receiver is disabled and the API returns 503. On the read
    // side this client is on `ApiState` for all cores; the writer runs leader-only (in `leader_work`).
    // Retention comes from the database, not from `cfg`: YAGRA_FLOW_RETENTION_DAYS only seeds the
    // settings row on first boot (above), and after that the operator's value is authoritative.
    // Constructing from `cfg` here would make every restart quietly revert an edit made in the UI.
    let flow_retention_days = repo.get_retention_settings().await.flow_days;
    let flows: Option<Arc<dyn FlowStore>> = cfg
        .flow_url
        .as_deref()
        .map(|u| Arc::new(ChStore::with_retention(u, flow_retention_days)) as Arc<dyn FlowStore>);
    if flows.is_some() {
        tracing::info!(
            retention_days = flow_retention_days,
            "ClickHouse flow store enabled (ADR-031)"
        );
    }

    // Offline IP→ASN table for flow AS enrichment (ADR-031 Increment 3), behind a hot-swappable
    // handle shared by the flow writer (IP→AS) and the flow API (AS→name). Opt-in/default-OFF;
    // `passive::ipasn::open` carries what a missing or empty dataset does. The reloader starts below, once
    // the shutdown token exists.
    let ipasn: crate::passive::ipasn::IpAsnHandle =
        passive::ipasn::open(cfg.ipasn_db_path.as_deref());

    // Alert engine + notifier (env default route + DB channels/rules, ADR-015) + history.
    let alerts = Arc::new(alerts::manager_with(poll_intervals.clone()));
    let notifier = Arc::new(Notifier::from_env());
    let notifications = Arc::new(NotificationRepo::new(repo.pool(), kek.clone()));
    // Delivery hours (ADR-226): the schedules, the default zone, and what is held outside them.
    let delivery_hours = Arc::new(alerts::delivery_hours::DeliveryHoursRepo::new(repo.pool()));
    let deliveries = Arc::new(alerts::notification_log::DeliveryLogRepo::new(repo.pool()));
    let history = Arc::new(AlertHistoryStore::new(repo.pool()));
    // Give the engine back what it knew before this process started (ADR-097). Awaited here, and
    // here rather than in a task, because it has to finish before the first poll result arrives:
    // afterwards a still-broken check would already have re-fired, which is the duplicate incident
    // this exists to stop. It is idempotent and never overwrites, so it cannot undo an observation.
    alerts::restore::restore(&alerts, &history).await;
    // What each vendor-table row is called (ADR-143), for the same reason and at the same moment:
    // a rule scoped to a row name only matches a named row, and the poller re-reads names hourly, so
    // an engine that started without them would judge every row by the unnamed rule for that hour.
    alerts::restore::restore_row_names(&alerts, &repo).await;

    // Result consumer: bus → TSDB + alert engine (+ history + notifications + interface
    // inventory upsert).
    // Self-monitoring counters for the poll loop, shared by the consumer + scheduler and read by
    // the poller-health endpoint.
    let scheduler_stats = Arc::new(scheduler::SchedulerStats::default());
    // Cisco Meraki: org/device stores (metadata in Postgres) + the per-lane single-flight tracker
    // (ADR-169; shared by the Meraki scheduler and the result consumer, which clears a lane on the
    // collect's first result). Read-only integration.
    let meraki_orgs = Arc::new(yagra_meraki::MerakiOrgRepo::new(repo.pool()));
    let netbox = Arc::new(yagra_netbox::NetboxRepo::new(repo.pool()));
    let census = Arc::new(yagra_census::CensusRepo::new(repo.pool()));
    let cloud_orgs = Arc::new(yagra_cloud::CloudOrgRepo::new(repo.pool()));
    let cloud_inventory = Arc::new(yagra_cloud::inventory::CloudInventoryRepo::new(repo.pool()));
    let meraki_devices = Arc::new(yagra_meraki::MerakiDeviceRepo::new(repo.pool()));
    let cloud_devices = Arc::new(yagra_cloud::devices::CloudDeviceRepo::new(repo.pool()));
    let cloud_collects = Arc::new(yagra_cloud::collect::CloudCollects::default());
    let org_collected =
        inventory::org_collected::OrgCollected::new(meraki_devices.clone(), cloud_devices.clone());
    let meraki_inflight = Arc::new(yagra_meraki::MerakiInflight::new());

    // Distributed poller pool (ADR-009/020): the coordinator is core's live poller registry +
    // working-set publisher. Its Redis mirror (from config, independent of live/skeleton) and
    // durable PG inventory are best-effort — their loss only degrades observability (ADR-017); the
    // in-memory registry is the source of truth. Constructed before the result consumer so the
    // consumer can attribute results to their poller.
    let volatile = Arc::new(VolatileStore::from_optional_url(cfg.redis_url.as_deref()));
    // Auto-registration is turned OFF exactly when the bus already refuses an unregistered id — i.e.
    // when Auth Callout governs this bus (ADR-065 Inc.3). Keeping the two conditions the same one is
    // deliberate: with the callout off, refusing to create a row would make a poller invisible while
    // it happily polled, and with it on, creating one is what made "delete this poller" not stick.
    //
    // ⚠️ Inc.7 changed what "configured" means. It used to read `nats_callout_seed_file.is_some()`,
    // an env var the shipped composition never set — so this gate had never once closed in
    // production. It now asks `certs::authcallout::is_governed`, the same question the responder asks, so
    // the two cannot answer differently. The visible consequence on an existing deployment that has
    // already accepted remote pollers: a heartbeat from an id with no inventory row stops creating
    // one. That is the intended behaviour and it is new behaviour.
    let poller_registration_gated =
        certs::authcallout::is_governed(cfg.nats_poller_password.as_deref());
    let poller_repo =
        Arc::new(PollerRepo::new(repo.pool()).with_auto_register(!poller_registration_gated));
    let coordinator = Arc::new(Coordinator::new(
        bus.clone(),
        volatile,
        Some(poller_repo.clone()),
        scheduler_stats.clone(),
        Some(store.clone()),
    ));
    // Graceful shutdown: one token fans SIGTERM/Ctrl-C out to every background loop below and the
    // HTTP server, so a rolling upgrade drains in-flight work instead of being killed mid-write
    // (ADR-017). `serve` (end of `run`) installs the signal handler that cancels this token.
    let shutdown = CancellationToken::new();

    // The notification delivery log (ADR-195): the writer needs the shutdown token so it can flush
    // on the way down, which is why it is attached here and not where the notifier is built. On
    // every core; `alerts::notification_log::start` carries why.
    notifier.set_delivery_log(alerts::notification_log::start(
        deliveries.clone(),
        &shutdown,
    ));

    // IP→ASN periodic reloader (ADR-031). Nothing starts unless a dataset and a non-zero interval
    // are both configured; on every core when they are. `passive::ipasn::start_reload` carries why.
    passive::ipasn::start_reload(
        ipasn.clone(),
        cfg.ipasn_db_path.as_deref(),
        cfg.ipasn_reload_secs,
        &shutdown,
    );

    // HA leader election (ADR-016): every leader-only background task (coordinator consumers, the
    // result-ingest → alert/notify/persist chain, the event pipeline, the schedulers, and the
    // config/retention/routing refresh loops) is deferred into `leader_work` below and spawned only
    // once this core holds the advisory lock. Read-only priming (event/alert/routing config) stays
    // inline so the API serves complete config from its first request, on the leader and standbys
    // alike. When HA is off, `leader_work` runs inline before `serve` — byte-identical to pre-HA.

    // Core self-observability (monitoring-conventions): the cache the System Health page reads, and
    // the sampler that fills it. On every core; `tsdb::host_collector::start` carries why.
    let core_host: tsdb::host_collector::CoreHostSample = Arc::new(std::sync::Mutex::new(None));
    tsdb::host_collector::start(
        store.clone(),
        core_host.clone(),
        repo.pool().clone(),
        bus.byte_counters(),
        &shutdown,
    );

    // Per-poller NATS credential scoping via Auth Callout (ADR-030, wired up by ADR-065 Inc.7). A
    // no-op on a bus the callout does not govern; on every core when it does. `certs::authcallout::start`
    // carries why it is queue-subscribed.
    //
    // The key comes from the row the `bus-cert` one-shot established — the same run that wrote the
    // broker's `callout.conf`, so the issuer NATS trusts and the key core signs with cannot come
    // from different places. A mounted `YAGRA_NATS_CALLOUT_SEED_FILE` still wins, for a deployment
    // that set one up under ADR-030 before this existed.
    let callout_seed = match cfg.nats_callout_seed_file.as_deref() {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| tracing::error!(error = %e, path, "auth-callout: cannot read the mounted seed file"))
            .ok(),
        None => certs::bus_callout::BusCalloutRepo::new(repo.pool(), kek.clone(), None)
            .load_seed()
            .await
            .map_err(|e| tracing::error!(error = %e, "auth-callout: cannot read the stored account key"))
            .ok()
            .flatten(),
    };
    certs::authcallout::start(
        callout_seed,
        &cfg.nats_callout_account,
        cfg.nats_poller_password.clone(),
        bus.client(),
        poller_repo.clone(),
        &shutdown,
    );

    // Discovery: a runner that publishes sweep jobs (shared with the API) + a consumer that folds
    // results back in — the consumer is leader-only (spawned in `leader_work`).
    let discovery = Arc::new(DiscoveryRunner::new(bus.clone(), classifier.clone()));

    // Passive events (Phase 2): syslog/traps arrive from pollers on `yagra.events`,
    // webhooks via the ingest endpoint. The engine matches rules and raises alerts
    // through the same alert/notify/history pipeline as poll results.
    // Persistence is split off the matcher's hot path (ADR-024): the engine matches (in-memory,
    // synchronous) and hands each event to the batch writer over a bounded channel, which fans it
    // out to PostgreSQL and/or the log store. The writer takes the shutdown token directly (not
    // `spawn_cancellable`) so it can do a best-effort final flush on cancel rather than being
    // dropped mid-batch.
    let events_repo = Arc::new(events::EventRepo::new(repo.pool()));
    let (persist_tx, persist_rx) =
        tokio::sync::mpsc::channel::<events::PersistRecord>(events::PERSIST_CHANNEL_CAP);
    // Alert side effects (history + notification) for matched events also run off the matcher's hot
    // path (S10) so an event storm doesn't serialize DB round-trips / vendor delivery on the single
    // matcher. Unlike the persist queue this never sheds (audit trail + FIFO fire→resolve order).
    let (event_action_tx, event_action_rx) =
        tokio::sync::mpsc::channel::<events::QueuedAction>(events::ACTION_CHANNEL_CAP);
    let event_engine = Arc::new(events::EventEngine::new(
        events_repo.clone(),
        alerts.clone(),
        Arc::new(alerts::sink::RecordingSink::new(
            history.clone(),
            notifier.clone(),
            "an event alert",
        )),
        Some(persist_tx),
        Some(event_action_tx),
    ));
    // Priming: load the rule/address snapshot now so the API's webhook/rule-test endpoints read a
    // populated engine from the first request (also refreshed by the leader's 30s loop). The event
    // consumer, TTL sweeper, and the persist/action writers are leader-only (spawned in
    // `leader_work`); `persist_rx`/`event_action_rx` are held for it.
    event_engine.reload(&repo).await;

    // Credential store, shared by the API admin and the scheduler's SNMP resolution.
    let creds = Arc::new(CredentialStore::new(repo.pool(), kek.clone()));
    // The Meraki inventory sync (ADR-164). Built once and shared: the leader's periodic loop and
    // the "Sync now" endpoint must go through the same lanes, which live in this value.
    let meraki_inventory = Arc::new(yagra_meraki::inventory::MerakiInventoryRepo::new(
        repo.pool(),
    ));
    // Shared group repo: maintenance folder-group scopes and the analysis runner all expand a
    // group to its subtree, AdminState serves group CRUD, and a Meraki import reads the folders'
    // IP ranges — one hierarchy, read in several places.
    let group_repo = Arc::new(groups::GroupRepo::new(repo.pool()));
    // What a Meraki import resolves before it writes (ADR-164 Inc.4). One value, because the
    // sync's automatic import and the API's manual one must file a device the same way.
    let meraki_import = Arc::new(yagra_meraki::import::ImportResolver::new(
        group_repo.clone(),
        repo.clone(),
    ));
    // Where Dashboard API requests physically go. Only a lab build has a reader for anything but
    // "the host each URL names" (ADR-166), and it refuses to start on a malformed value.
    #[cfg(feature = "lab-meraki-mock")]
    let meraki_wire = yagra_transport::WireOrigin::meraki_from_env()?;
    #[cfg(not(feature = "lab-meraki-mock"))]
    let meraki_wire = None;
    let meraki_sync = Arc::new(yagra_meraki::sync::MerakiSync::new(
        meraki_orgs.clone(),
        meraki_inventory.clone(),
        creds.clone(),
        Arc::new(yagra_meraki::sync::DashboardApi::new(meraki_wire)),
        meraki_inflight.clone(),
        meraki_import.clone(),
        Arc::new(neighbors::NeighborRepo::new(repo.pool())),
    ));
    // The same for the cloud services (ADR-299).
    #[cfg(feature = "lab-mist-mock")]
    let mist_wire = yagra_transport::WireOrigin::mist_from_env()?;
    #[cfg(not(feature = "lab-mist-mock"))]
    let mist_wire = None;
    let cloud_sync = Arc::new(yagra_cloud::sync::CloudSync::new(
        cloud_orgs.clone(),
        cloud_inventory.clone(),
        creds.clone(),
        Arc::new(yagra_cloud::sync::ServiceApi::new(mist_wire)),
        Arc::new(yagra_cloud::import::CloudImporter::new(
            repo.pool(),
            group_repo.clone(),
            repo.clone(),
        )),
        cloud_collects.clone(),
    ));

    // SNMP v2c (ADR-021): community is resolved per node from its bound credential; an env
    // community is a fallback for nodes without one. What to collect comes from the node's
    // resolved collection set (per-node/profile), falling back to the built-in catalog.
    let env_community = std::env::var("YAGRA_SNMP_COMMUNITY")
        .ok()
        .filter(|c| !c.is_empty());
    let collection = Arc::new(CollectionRepo::new(repo.pool()));
    // URL monitors: per-node HTTP/HTTPS check configs. Shared by the dispatcher (a node with one
    // becomes an HTTP-only poll) and the admin API (CRUD).
    let url_checks = Arc::new(monitors::url_check::UrlCheckRepo::new(repo.pool()));
    let dns_checks = Arc::new(monitors::dns_check::DnsCheckRepo::new(repo.pool()));
    let neighbor_repo = Arc::new(neighbors::NeighborRepo::new(repo.pool()));
    let l3_repo = Arc::new(topology::l3::L3Repo::new(repo.pool()));
    let vlan_repo = Arc::new(topology::vlans::VlanRepo::new(repo.pool()));
    let arp_repo = Arc::new(discover::arp::ArpRepo::new(repo.pool()));
    let location_repo = Arc::new(discover::fdb::EndpointLocationRepo::new(repo.pool()));
    let routing_repo = Arc::new(topology::l3_routing::RoutingRepo::new(repo.pool()));
    let discovered_repo = Arc::new(discover::arp::DiscoveredRepo::new(repo.pool()));
    let topo_link_repo = Arc::new(topology::topology_links::TopoLinkRepo::new(repo.pool()));
    let link_override_repo = Arc::new(topology::link_overrides::LinkOverrideRepo::new(repo.pool()));

    // Wireless controllers and their APs (ADR-064): written by the result-ingest metadata tier, read
    // by the AP list, and asked by the dispatcher which nodes are APs it must not poll.
    let wireless_repo = Arc::new(topology::wireless::WirelessRepo::new(repo.pool()));

    // Poll dispatcher: turns a node into bus jobs (ICMP + SNMP, or HTTP for URL monitors, or DNS for
    // DNS monitors). Shared by the periodic scheduler and the on-demand "poll now" API action so
    // both build jobs the same way.
    let dispatcher = Arc::new(scheduler::PollDispatcher::new(
        scheduler::PollDispatcherStores {
            bus: bus.clone(),
            creds: creds.clone(),
            collection: collection.clone(),
            url_checks: url_checks.clone(),
            dns_checks: dns_checks.clone(),
            org_collected: org_collected.clone(),
            wireless: wireless_repo.clone(),
            settings: repo.clone(),
            l3: l3_repo.clone(),
            env_community: env_community.clone(),
            interval_secs: cfg.poll_interval_secs,
        },
    ));

    // Scheduler + Meraki scheduler are leader-only (spawned in `leader_work`). Collects route to the
    // configured Meraki pool (env `YAGRA_MERAKI_POOL`, default `default`); resolve it here so the
    // value is available to `leader_work`.
    let meraki_pool =
        yagra_common::env::nonempty("YAGRA_MERAKI_POOL").unwrap_or_else(|| DEFAULT_POOL.to_owned());
    // The same for the other cloud services (ADR-299).
    let cloud_pool =
        yagra_common::env::nonempty("YAGRA_CLOUD_POOL").unwrap_or_else(|| DEFAULT_POOL.to_owned());

    // Thresholds + maintenance windows: snapshot into the alert engine now, then refresh
    // periodically so edits (and window start/end boundaries) take effect without a restart.
    let thresholds = Arc::new(ThresholdStore::new(repo.pool()));
    let maintenance = Arc::new(MaintenanceRepo::new(repo.pool()));
    // Priming: snapshot the alert config now so `GET /alerts` reads populated thresholds/topology
    // from the first request. The 30s refresh loop that follows edits is leader-only (`leader_work`).
    // A failed priming load leaves the engine with its empty starting config rather than
    // installing a degraded one (ADR-080 decision 3); the leader's 30s refresh installs the real one.
    // Refusing to start would be worse — a transient query failure right after migrations would
    // take monitoring down.
    //
    // 🚨 This line used to say "nothing is active at boot, so an empty ruleset cannot resolve
    // anything", and `restore` above made that false: the active set is already seeded from
    // `alert_history` by the time this runs. An empty ruleset then reads as "the liveness rule was
    // deleted", which closes every restored outage on the first poll and leaves nothing that could
    // re-open it. The engine tells a config it has never loaded from one with no rules in it
    // (ADR-160 decision 6); this comment is the reason that distinction has to exist.
    match alerts::config::load_alert_config(
        &alerts::config::LiveConfigSources {
            repo: repo.clone(),
            thresholds: thresholds.clone(),
            groups: group_repo.clone(),
            links: topo_link_repo.clone(),
        },
        &maintenance,
        &group_repo,
        &repo,
    )
    .await
    {
        Ok((config, markers)) => {
            alerts.set_config(config);
            no_reading.publish(markers);
        }
        Err(e) => {
            metrics::counter!("yagra_alert_config_load_failures_total").increment(1);
            tracing::error!(error = %e, "priming the alert config failed; retrying on the refresh loop");
        }
    }

    // Notification templates (ADR-039) interpolate node names, groups and profiles, none of which
    // an `Alert` carries. Wired once, here, because it needs the write side; a skeleton-mode core
    // never reaches this and renders ids instead. It is only consulted when a channel actually has
    // a template, so a deployment with none issues no extra query.
    notifier.set_facts_source(Arc::new(alerts::notify_facts::CachedNodeFacts::new(
        repo.clone(),
        group_repo.clone(),
    )));

    // Notification routing priming: load the DB channels/rules into the notifier now (env
    // channels stay always-on). The periodic refresh loop is leader-only (`leader_work`).
    alerts::config::load_routing(&notifier, &notifications, &repo, &group_repo).await;
    alerts::config::load_webui_url(&notifier, &repo).await;
    notifier.set_held_store(delivery_hours.clone());
    let notify_retries = Arc::new(alerts::notify_retry::RetryRepo::new(repo.pool()));
    notifier.set_retry_store(notify_retries.clone());
    alerts::config::load_hours(
        &notifier,
        &delivery_hours,
        &repo,
        &group_repo,
        &mut alerts::config::HoursCache::default(),
    )
    .await;

    // Write side (inventory + encrypted credentials + users + thresholds), sharing the pool.
    let users = Arc::new(UserStore::new(repo.pool()));
    // Bootstrap admin on a fresh database. `auth::ensure_bootstrap_admin` carries the rule that the
    // generated password is disclosed to the log exactly once, on purpose.
    auth::ensure_bootstrap_admin(&users).await?;
    // Troubleshoot analysis runner (ADR-022): read-only background diagnostics. Reads VictoriaMetrics
    // plus, for the event/flow analyses (ADR-024/031 increment), the passive-event store and the flow
    // store (both read-only + admission-bounded — still a "read"). The orphan-reconcile (fail jobs
    // left `running` by a previous process) is a leader-only DB mutation — deferred to `leader_work`
    // so a standby never fails the live leader's in-flight jobs; `analysis_repo` is held for it. The
    // runner itself serves the API on all cores.
    let analysis_repo = Arc::new(analysis::AnalysisRepo::new(repo.pool()));
    // `group_repo` is created earlier (shared with maintenance scope resolution); `events_repo`,
    // `flows` (None when the flow tier is off), and `ipasn` are shared with the API/ingest paths.
    let analysis = Arc::new(analysis::AnalysisRunner::new(
        analysis_repo.clone(),
        analysis::AnalysisStores {
            store: store.clone(),
            nodes: repo.clone(),
            groups: group_repo.clone(),
            events: events_repo.clone(),
            logs: logs.clone(),
            flows: flows.clone(),
            ipasn: ipasn.clone(),
            links: topo_link_repo.clone(),
        },
    ));

    // Reports (Dashboard → Reports): a TSDB+PostgreSQL-read background generator in core (mirrors the
    // analysis runner). Fail any run left `running` by a previous process, then build the runner over
    // the same store/inventory/alert/history seams. A 60s loop fires due schedules.
    let reports_repo = Arc::new(reports::ReportsRepo::new(repo.pool()));
    // Orphan reconcile + the 60s schedule-firing loop are leader-only (deferred to `leader_work`);
    // `reports_repo` / `reports` are held for it. The runner serves the API on all cores.
    let reports = Arc::new(reports::ReportRunner::new(
        reports_repo.clone(),
        store.clone(),
        repo.clone(),
        alerts.clone(),
        history.clone(),
        notifications.clone(),
    ));

    // ── HA leader election (ADR-016) ────────────────────────────────────────────────────────────
    // Forwarding ("tee", ADR-034): received syslog/traps are also relayed to external collectors.
    // The store backs Settings ▸ Forwarding on every core; the dispatcher is leader-only (below) so
    // a passive core never double-sends. With no destinations configured this is inert.
    let forward_store = Arc::new(passive::forward_store::ForwardStore::new(
        repo.pool(),
        kek.clone(),
    ));
    let (forward_handle, forward_runner) = passive::forward::prepare(forward_store.clone());

    // AI-assisted RCA store (ADR-029). Built here rather than beside the orchestrator below because
    // two things need it: `AdminState` (Settings ▸ AI, on every core) and the leader's retention
    // loop (`runtime::retention::Subject::RcaReports`, leader-only like every other prune).
    let llm_repo = Arc::new(rca::store::RcaRepo::new(repo.pool(), kek.clone()));

    // `is_leader` drives `/readyz` and the `yagra_core_is_leader` gauge. With HA off this core is
    // always the leader (ready); with HA on it flips true only once the advisory lock is won.
    let is_leader = Arc::new(AtomicBool::new(!cfg.enable_ha));
    metrics::gauge!("yagra_core_is_leader").set(if cfg.enable_ha { 0.0 } else { 1.0 });

    // Every leader-only background task, deferred so it starts exactly once — the moment this core
    // holds the advisory lock (immediately when HA is off). `LeaderTasks` holds *clones* so
    // `AdminState`/`ApiState` below keep their own handles; the single-owner resources (the two
    // channel receivers, the forwarding runner, the Meraki pool name) move in, because only the
    // leader drains/runs them. Bus subscriptions happen inside `run`, so a standby never subscribes.
    // On a standby none of this runs, which is why the event-webhook/close API handlers 503 rather
    // than enqueue to an undrained channel.
    // Built here rather than beside the RCA orchestrator: the result-ingest writer records the
    // renames it makes on its own (ADR-208), so the leader's tasks need it too.
    let audit_repo = Arc::new(AuditRepo::new(repo.pool()));
    // Config backup (ADR-210 stage 2): the store every core reads, and the bundled oxidized when
    // this deployment has one. With `YAGRA_OXIDIZED_URL` unset the feature is off and the API
    // answers 503 for what needs oxidized.
    let config_backup = Arc::new(yagra_base::config_backup::ConfigBackupRepo::new(
        repo.pool(),
    ));
    let config_rules = Arc::new(yagra_base::config_rule::ConfigRuleRepo::new(repo.pool()));
    let config_saves = Arc::new(yagra_base::config_save::ConfigSaveRepo::new(repo.pool()));
    // What the save script last saw about each device it can compare (ADR-222 decision 4). One
    // instance: the result pipeline reads it, and the save report writes a confirmed save into it.
    let config_unsaved = Arc::new(tsdb::config_unsaved::UnsavedCache::default());
    let oxidized_settings = oxidized::Settings::from_env();
    let oxidized_client = oxidized_settings
        .as_ref()
        .map(|s| Arc::new(oxidized::client::OxidizedClient::new(&s.url)));
    // The poller a node's login goes through comes from the coordinator (ADR-210 stage 5).
    let config_relay = oxidized::relay::Relay::new(coordinator.clone());
    let leader_tasks = LeaderTasks {
        waited_as_standby: cfg.enable_ha,
        config_relay: config_relay.clone(),
        oxidized_host: oxidized_settings
            .as_ref()
            .and_then(|s| oxidized::relay::host_of(&s.url)),
        config_backup: config_backup.clone(),
        config_rules: config_rules.clone(),
        config_saves: config_saves.clone(),
        config_unsaved: config_unsaved.clone(),
        oxidized: oxidized_client.clone(),
        llm: llm_repo.clone(),
        audit: audit_repo.clone(),
        deliveries: deliveries.clone(),
        shutdown: shutdown.clone(),
        bus: bus.clone(),
        coordinator: coordinator.clone(),
        notifier: notifier.clone(),
        store: store.clone(),
        repo: repo.clone(),
        history: history.clone(),
        alerts: alerts.clone(),
        scheduler_stats: scheduler_stats.clone(),
        poll_intervals: poll_intervals.clone(),
        no_reading: no_reading.clone(),
        meraki_inflight: meraki_inflight.clone(),
        meraki_devices: meraki_devices.clone(),
        org_collected: org_collected.clone(),
        meraki_orgs: meraki_orgs.clone(),
        meraki_inventory: meraki_inventory.clone(),
        meraki_sync: meraki_sync.clone(),
        netbox: netbox.clone(),
        census: census.clone(),
        cloud_sync: cloud_sync.clone(),
        cloud_orgs: cloud_orgs.clone(),
        cloud_devices: cloud_devices.clone(),
        cloud_collects,
        cloud_pool,
        meraki_pool,
        flow_system_log_days: cfg.flow_system_log_days,
        creds: creds.clone(),
        dispatcher: dispatcher.clone(),
        discovery: discovery.clone(),
        event_engine: event_engine.clone(),
        events: events_repo.clone(),
        persist_rx,
        event_action_rx,
        logs: logs.clone(),
        flows: flows.clone(),
        ipasn: ipasn.clone(),
        thresholds: thresholds.clone(),
        maintenance: maintenance.clone(),
        groups: group_repo.clone(),
        classifier: classifier.clone(),
        classification: classification.clone(),
        notifications: notifications.clone(),
        notify_retries,
        delivery_hours: delivery_hours.clone(),
        analysis_repo: analysis_repo.clone(),
        analysis: analysis.clone(),
        reports_repo: reports_repo.clone(),
        reports: reports.clone(),
        dns_checks: dns_checks.clone(),
        neighbors: neighbor_repo.clone(),
        l3: l3_repo.clone(),
        vlans: vlan_repo.clone(),
        arp: arp_repo.clone(),
        locations: location_repo.clone(),
        routing: routing_repo.clone(),
        discovered: discovered_repo.clone(),
        wireless: wireless_repo.clone(),
        topology_links: topo_link_repo.clone(),
        link_overrides: link_override_repo.clone(),
        pollers: poller_repo.clone(),
        forward_handle: forward_handle.clone(),
        forward_runner: Some(forward_runner),
    };
    let leader_work = leader_tasks.run();

    // AI-assisted RCA (ADR-029). The store backs Settings ▸ AI; the orchestrator serves the
    // on-demand endpoint. Present on every core, leader or not: generating an explanation is a read
    // plus one outbound call, so there is nothing for a standby to double-do. With no config row
    // (the default) the orchestrator answers 503 and nothing leaves the building.
    let rca = Some(Arc::new(rca::orchestrator::RcaOrchestrator::new(
        llm_repo.clone(),
        repo.clone(),
        alerts.clone(),
        analysis.clone(),
        audit_repo.clone(),
        group_repo.clone(),
    )));

    let admin = Some(Arc::new(AdminState {
        config_backup,
        config_rules,
        config_saves: config_saves.clone(),
        config_unsaved,
        oxidized: oxidized_settings
            .zip(oxidized_client)
            .map(|(settings, client)| {
                Arc::new(api::config_backup::OxidizedHandle { settings, client })
            }),
        config_remote: Arc::new(yagra_base::config_remote::RemoteRepo::new(repo.pool())),
        config_relay,
        repo: repo.clone(),
        creds,
        users,
        thresholds,
        collection,
        notifications,
        delivery_hours: delivery_hours.clone(),
        deliveries,
        notify_default_route: notifier.default_route_kinds().to_vec(),
        mib,
        discovery,
        maintenance: maintenance.clone(),
        classification,
        classifier,
        groups: group_repo,
        audit: audit_repo.clone(),
        dashboards: Arc::new(DashboardRepo::new(repo.pool())),
        shared_dashboard: Arc::new(SharedDashboardRepo::new(repo.pool())),
        public_dashboard: Arc::new(PublicDashboardRepo::new(repo.pool())),
        prefs: Arc::new(UserPrefsRepo::new(repo.pool())),
        pins: Arc::new(inventory::pins::UserPinsRepo::new(repo.pool())),
        scheduler_stats: scheduler_stats.clone(),
        dispatcher,
        analysis,
        reports,
        reports_repo: reports_repo.clone(),
        url_checks,
        dns_checks,
        neighbors: neighbor_repo.clone(),
        l3: l3_repo.clone(),
        vlans: vlan_repo.clone(),
        // Read by the map for where each node's default route points (ADR-191 Inc.10). It adds no
        // endpoint: the answer reaches the API as a node's role on `/topology/map`, so the route
        // ledger gains no line and the MCP gap does not move (ADR-042).
        routing: routing_repo.clone(),
        arp: arp_repo.clone(),
        locations: location_repo.clone(),
        discovered: discovered_repo.clone(),
        wireless: wireless_repo.clone(),
        topology_links: topo_link_repo.clone(),
        link_overrides: link_override_repo.clone(),
        meraki_orgs,
        meraki_inventory,
        meraki_import,
        meraki_sync,
        netbox: netbox.clone(),
        census: census.clone(),
        cloud_orgs,
        cloud_inventory,
        cloud_sync,
        cloud_devices,
        meraki_devices,
        org_collected,
        fleet_watch_inputs: Default::default(),
        events: events_repo,
        coordinator: coordinator.clone(),
        pollers: poller_repo.clone(),
        api_tokens: Arc::new(apitokens::ApiTokenStore::new(
            repo.pool().clone(),
            cfg.pat_oidc_idle_days,
        )),
        forward: forward_store,
        forward_handle,
        llm: llm_repo,
        config_bundle: Arc::new(config_bundle::ConfigBundleRepo::new(repo.pool().clone())),
        support: Arc::new(support_bundle::SupportRepo::new(repo.pool().clone())),
        support_files: yagra_ops::support_files::SupportFiles::default(),
        support_sender: Arc::new(support_requests::SupportSender::new(
            support_requests::SupportRequestRepo::new(repo.pool().clone(), kek.clone()),
            yagra_ops::support_send::Intake::default(),
            yagra_ops::support_github::Github::default(),
            cfg.enable_support_send,
            support_bundle::is_development_build(),
        )),
    }));
    // Session store, plus the three revocation tasks when a signing key is mounted. On every core;
    // `auth::start_sessions` carries the fail-closed rule and why none of it is leader-gated.
    let sessions = auth::start_sessions(
        cfg.session_key_file.as_deref(),
        cfg.enable_ha,
        repo.pool(),
        bus.clone(),
        &shutdown,
    )
    .await?;
    // External-IdP login (OIDC, ADR-010 Phase 3): provider store (envelope-encrypted secret) + the
    // in-memory in-flight authorization map.
    let oidc = Some(Arc::new(oidc::OidcRepo::new(repo.pool(), kek.clone())));
    let oidc_flight = Arc::new(oidc::OidcFlight::new());
    // Directory login (LDAP/AD, ADR-041): the single configuration row, with the service account's
    // bind password sealed by the same KEK. No in-flight map — there is no redirect leg.
    let ldap = Some(Arc::new(ldap::LdapRepo::new(repo.pool(), kek.clone())));
    // The WebUI's own TLS certificate (ADR-044). Same KEK as every other secret.
    let webtls = certs::webtls::open(repo.pool(), kek.clone());
    // The bus's certificate (ADR-065). Written by the `bus-cert` one-shot before this process
    // starts; core holds the repo so Settings ▸ Pollers can show what remote sites must pin and mint
    // a replacement covering a new site's address. Core deliberately runs no renewal timer for it —
    // see `bus_cert`'s module doc: a new bus certificate disconnects every site until each is given
    // the new one, so it is an operator action rather than a background chore.
    let bus_tls = certs::bus_cert::open(repo.pool(), kek.clone());

    // ⚠️ Built before `repo` is erased to `Arc<dyn NodeListing>` below, which moves it.
    let upgrade = upgrade::open(repo.pool());
    // Whatever SSH credentials a relocation staged on the hand-off volume, gone (ADR-121). The
    // relocation container's own `trap` removes them on every path it can reach, but a core killed
    // between writing them and the sidecar picking the request up reaches none of those paths —
    // and what would be left behind is an operator's password to another server. This is a `remove`
    // on a directory that is almost always absent, so it costs nothing to be sure.
    relocation::clear_secrets(&upgrade);
    // Settle the run that replaced the previous process, sweep abandoned archives, republish the
    // switch. On every core; `upgrade::start` carries why, and why it is not awaited.
    upgrade::start(
        &upgrade,
        upgrade::SettleHandles {
            audit: audit_repo.clone(),
            maintenance: maintenance.clone(),
            bus: bus.clone(),
            coordinator: coordinator.clone(),
            pollers: poller_repo.clone(),
            is_leader: is_leader.clone(),
        },
        &shutdown,
    )
    .await;

    // Give the pollers inside this composition their inventory rows (ADR-065 Inc.8).
    //
    // Not a background task and deliberately awaited: it is one INSERT ... ON CONFLICT DO NOTHING
    // per co-located poller, and everything downstream reads that table. On every core, because
    // it is idempotent and a passive core that is promoted must not first discover its own poller
    // is missing.
    //
    // The switch does this too, at the moment auto-registration stops. This covers every LATER
    // moment: an upgrade reinstalls the composition from the target image without anyone pressing
    // the switch, so a poller id that moved would otherwise be neither refused by the bus (it is
    // on the bypassed static account) nor registered by anything. Measured cost of getting that
    // wrong: a poller polling 11 nodes that no page in the product lists.
    match fleet::pollers::register_local(&poller_repo, &upgrade).await {
        Ok(Some((created, known))) => {
            tracing::info!(created, known, "adopted the pollers this deployment owns")
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "could not adopt the co-located pollers"),
    }

    // Support-log retrieval from remote-site pollers (ADR-045 Inc.4). Process-lifetime subscriber,
    // on every core; `poller_logs::start` carries why it is neither per-bundle nor leader-gated.
    let poller_log_collector = poller_logs::start(bus.clone(), &shutdown).await;
    // The same, for a device support request (ADR-297 stage 4).
    let device_read_collector = device_reads::start(bus.clone(), &shutdown).await;

    // What an anonymous request may reach (ADR-123). Starts **closed** and is filled in by the
    // refresh task, which also keeps a standby core in step — see `api::public_access::start` for
    // why that task is every-core rather than leader-gated.
    let public_access = api::public_access::handle(api::public_access::PublicAccess::closed());
    api::public_access::start(
        public_access.clone(),
        repo.clone(),
        Arc::new(PublicDashboardRepo::new(repo.pool())),
        &shutdown,
    );

    let nodes: Arc<dyn NodeListing> = repo;
    let state = ApiState {
        store,
        logs,
        flows,
        ipasn: ipasn.clone(),
        host_sample: core_host,
        nodes,
        alerts,
        admin,
        sessions,
        login_throttle: Arc::new(LoginThrottle::new()),
        history: Some(history),
        event_engine: Some(event_engine),
        public_access,
        is_leader: is_leader.clone(),
        ldap,
        oidc,
        oidc_flight,
        enable_mcp: cfg.enable_mcp,
        rca,
        webtls: Some(webtls.clone()),
        bus_tls: Some(bus_tls),
        upgrade: Some(upgrade),
        upgrade_bus: Some(bus.clone()),
        metrics: Some(metrics.clone()),
        started: std::time::SystemTime::now(),
        poller_logs: Some(poller_log_collector),
        device_reads: Some(device_read_collector),
    };

    // A fresh install's one NetFlow close (ADR-278 Inc.2). On every core; `start` carries why.
    if let (Some(admin), Some(upgrade)) = (state.admin.clone(), state.upgrade.clone()) {
        api::flow_reception::start(admin, upgrade, shutdown.clone());
    }

    // Materialize the WebUI certificate BEFORE the listener binds, and keep it renewed. Both halves
    // run on every core; `certs::webtls::materialize_and_renew` carries the reason.
    certs::webtls::materialize_and_renew(webtls.clone(), &shutdown).await;

    // Leader-only work starts now (HA off) or the moment this core wins the advisory lock (HA on).
    // The election itself lives in `leader.rs` — see `run_leader_work` for the standby behaviour.
    runtime::leader::run_leader_work(
        cfg.enable_ha,
        &cfg.database_url,
        cfg.core_id.as_deref(),
        is_leader.clone(),
        &shutdown,
        leader_work,
    )
    .await?;

    serve(
        state,
        &cfg.api_addr,
        cfg.internal_addr.as_deref(),
        metrics,
        shutdown,
    )
    .await
}

/// The sending half of the leader's one notification delivery queue
/// (`LeaderTasks::spawn_delivery_worker`).
type DeliveryQueue = tokio::sync::mpsc::Sender<crate::alerts::NotifyAction>;

/// Everything the leader-only background work needs, and the work itself.
///
/// This used to be an 828-line `run_live` whose leader half was a single async block preceded by
/// 31 anonymous `let x = x.clone();` lines. Adding one background task meant four coordinated
/// edits — a clone in that prologue, a spawn buried in a ~200-line block, a free `run_*` fn, and
/// often a new `AdminState` field — with nothing naming what the block actually started.
///
/// Now the dependencies are named fields (documented once, here) and the work is grouped by
/// pipeline into the methods below. Adding a task is: add a field if it needs a new handle, and a
/// spawn in the method whose pipeline it belongs to.
///
/// **Ownership is the interesting part.** Most fields are `Arc` clones, so `ApiState`/`AdminState`
/// keep their own handles and both sides stay live. Four are *moved* in because they are
/// single-owner and only the leader may have them: the two channel receivers (a second drainer
/// would silently split the stream), the forwarding runner, and the Meraki pool name.
struct LeaderTasks {
    /// HA is on, so this core may have waited while another one led and what it read at start-up may
    /// be old (ADR-296 decision 6).
    waited_as_standby: bool,
    /// Cancelled on shutdown; every spawned task is cancellable on it.
    shutdown: CancellationToken,
    bus: Arc<NatsBus>,
    coordinator: Arc<Coordinator>,
    notifier: Arc<Notifier>,
    store: Arc<dyn MetricStore>,
    repo: Arc<NodeRepo>,
    history: Arc<AlertHistoryStore>,
    alerts: Arc<AlertManager>,
    /// The audit log: the result-ingest writer records a name it changed to follow a device's
    /// `sysName` (ADR-208).
    audit: Arc<AuditRepo>,
    scheduler_stats: Arc<scheduler::SchedulerStats>,
    /// Published into by the scheduler after every rebuild whose reads all succeeded (ADR-144).
    poll_intervals: yagra_common::poll_interval::PollIntervals,
    /// Vendor no-reading placeholders (ADR-156): published by the config refresh, read by both result
    /// consumers.
    no_reading: yagra_alert::no_reading::NoReadingHandle,
    meraki_inflight: Arc<yagra_meraki::MerakiInflight>,
    meraki_devices: Arc<yagra_meraki::MerakiDeviceRepo>,
    /// Nodes a cloud organization collector polls, so no pool poller does.
    org_collected: inventory::org_collected::OrgCollected,
    meraki_orgs: Arc<yagra_meraki::MerakiOrgRepo>,
    /// The organizations' device listings: the topology derivation reads each bound device's MAC
    /// from it (ADR-191 Inc.7).
    meraki_inventory: Arc<yagra_meraki::inventory::MerakiInventoryRepo>,
    /// The Meraki inventory sync (ADR-164). Leader-only, and for a stronger reason than NetBox's:
    /// an organization's lanes live in this process, so two cores syncing would each believe they
    /// held one alone.
    meraki_sync: Arc<yagra_meraki::sync::MerakiSync>,
    /// Configured NetBox deployments (ADR-100). Leader-only: two cores syncing one server would
    /// write the same folders twice — idempotent, but twice the load on someone else's NetBox.
    netbox: Arc<yagra_netbox::NetboxRepo>,
    /// Configured Yagra Census deployments (ADR-286). Leader-only for NetBox's reason.
    census: Arc<yagra_census::CensusRepo>,
    /// The cloud-managed organizations and their sync (ADR-299).
    cloud_sync: Arc<yagra_cloud::sync::CloudSync>,
    cloud_orgs: Arc<yagra_cloud::CloudOrgRepo>,
    cloud_devices: Arc<yagra_cloud::devices::CloudDeviceRepo>,
    cloud_collects: Arc<yagra_cloud::collect::CloudCollects>,
    /// Which poller pool their collects are published to.
    cloud_pool: String,
    /// Which poller pool Meraki collection jobs are published to (moved: read once at startup).
    meraki_pool: String,
    /// Retention for ClickHouse's own system logs (ADR-031 Inc.4); `0` leaves `system.*` alone.
    /// Leader-only like the rest of this struct, which is what keeps two cores from racing the
    /// same `ALTER`.
    flow_system_log_days: u32,
    creds: Arc<CredentialStore>,
    dispatcher: Arc<scheduler::PollDispatcher>,
    discovery: Arc<DiscoveryRunner>,
    event_engine: Arc<events::EventEngine>,
    events: Arc<events::EventRepo>,
    /// Passive-event persistence queue (moved — exactly one drainer).
    persist_rx: tokio::sync::mpsc::Receiver<events::PersistRecord>,
    /// Passive-event side-effect queue: history + notify (moved — exactly one drainer).
    event_action_rx: tokio::sync::mpsc::Receiver<events::QueuedAction>,
    logs: Option<Arc<dyn LogStore>>,
    flows: Option<Arc<dyn FlowStore>>,
    ipasn: passive::ipasn::IpAsnHandle,
    thresholds: Arc<ThresholdStore>,
    maintenance: Arc<MaintenanceRepo>,
    groups: Arc<groups::GroupRepo>,
    classifier: Arc<discover::classification::Classifier>,
    classification: Arc<discover::classification::ClassificationRepo>,
    notifications: Arc<NotificationRepo>,
    /// Notifications to send again (ADR-295), drained by the retry loop.
    notify_retries: Arc<alerts::notify_retry::RetryRepo>,
    /// Delivery hours (ADR-226): read by the routing refresh, drained by the release loop.
    delivery_hours: Arc<alerts::delivery_hours::DeliveryHoursRepo>,
    analysis_repo: Arc<analysis::AnalysisRepo>,
    analysis: Arc<analysis::AnalysisRunner>,
    reports_repo: Arc<reports::ReportsRepo>,
    reports: Arc<reports::ReportRunner>,
    dns_checks: Arc<monitors::dns_check::DnsCheckRepo>,
    neighbors: Arc<neighbors::NeighborRepo>,
    l3: Arc<topology::l3::L3Repo>,
    vlans: Arc<topology::vlans::VlanRepo>,
    arp: Arc<discover::arp::ArpRepo>,
    locations: Arc<discover::fdb::EndpointLocationRepo>,
    routing: Arc<topology::l3_routing::RoutingRepo>,
    discovered: Arc<discover::arp::DiscoveredRepo>,
    /// Wireless controllers' AP inventories (ADR-064), written by the result-ingest metadata tier.
    wireless: Arc<topology::wireless::WirelessRepo>,
    topology_links: Arc<topology::topology_links::TopoLinkRepo>,
    link_overrides: Arc<topology::link_overrides::LinkOverrideRepo>,
    /// Durable poller inventory — where the pollers are, which is what roots the derived dependency
    /// graph (ADR-043 I2). Also the home of `monitoring_gaps`, which the retention loop prunes.
    pollers: Arc<PollerRepo>,
    /// Generated LLM root-cause reports — held only so the retention loop can prune them
    /// (`runtime::retention::Subject::RcaReports`); generating one is not a leader task.
    llm: Arc<rca::store::RcaRepo>,
    /// The notification delivery log - held only so the retention loop can prune it
    /// (`runtime::retention::Subject::NotificationDeliveries`); writing it is the notifier's.
    deliveries: Arc<alerts::notification_log::DeliveryLogRepo>,
    /// Config backup (ADR-210 stage 2): where the status loop records what oxidized reported.
    config_backup: Arc<yagra_base::config_backup::ConfigBackupRepo>,
    config_rules: Arc<yagra_base::config_rule::ConfigRuleRepo>,
    config_saves: Arc<yagra_base::config_save::ConfigSaveRepo>,
    /// Shared with `AdminState`: the refresh loop and the save report both write it.
    config_unsaved: Arc<tsdb::config_unsaved::UnsavedCache>,
    /// The bundled oxidized; `None` when this deployment has none, and the loop does not start.
    oxidized: Option<Arc<oxidized::client::OxidizedClient>>,
    /// The config-backup relay (ADR-210 stage 5), and the host oxidized's connections come from.
    config_relay: Arc<oxidized::relay::Relay>,
    oxidized_host: Option<String>,
    forward_handle: passive::forward::ForwardHandle,
    /// The forwarding dispatcher itself (moved — leader-only so a standby never double-sends).
    forward_runner: Option<passive::forward::ForwardRunner>,
}

impl LeaderTasks {
    /// A sink for one alert source: this struct's history handle plus the shared delivery queue.
    ///
    /// The `subject` is what its failure log says — a shared message across the sources would tell
    /// an operator that *something* failed to record and not which loop. Nothing is stored: a sink
    /// is a history clone, a queue sender and a `&'static str`, and giving each source its own is
    /// what lets it be named (ADR-092).
    ///
    /// Delivery goes through `delivery`, the queue [`Self::spawn_delivery_worker`] drains, never
    /// through the notifier itself: a watch loop that awaited a slow channel stopped evaluating for
    /// as long as the channel was slow (`alerts::sink::QueuedNotifier` has the measured case).
    fn alert_sink(
        &self,
        delivery: &DeliveryQueue,
        subject: &'static str,
    ) -> Arc<dyn yagra_alert::action::AlertSink> {
        Arc::new(alerts::sink::RecordingSink::new(
            self.history.clone(),
            Arc::new(alerts::sink::QueuedNotifier::new(delivery.clone())),
            subject,
        ))
    }

    /// The one notification delivery worker: a bounded queue with a single ordered consumer, fed
    /// by the poll-result matcher and by every leader watch loop's sink, so a slow vendor endpoint
    /// no longer holds a watch loop's evaluation for as long as it is slow. One consumer for all
    /// of them keeps a fire ahead of the resolve that follows it whichever path produced each.
    ///
    /// ⚠️ One consumer is also head-of-line: a burst from one source (a utilisation sweep firing
    /// on many ports) delays every other source's notification behind it, and a queue filled to
    /// its 1024 makes the senders - the poll-result matcher included - wait for room. Splitting
    /// the consumer by check would keep the per-check order and remove the wait; it is a decision
    /// of its own and has not been taken.
    fn spawn_delivery_worker(&self) -> DeliveryQueue {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<crate::alerts::NotifyAction>(1024);
        let notifier = self.notifier.clone();
        spawn_cancellable(&self.shutdown, async move {
            while let Some(action) = rx.recv().await {
                notifier.handle(action).await;
            }
        });
        tx
    }

    /// Start every leader-only pipeline. Returns once they are all spawned (they run until the
    /// shutdown token fires); an `Err` means a bus subscription failed, which the caller treats as
    /// a failed promotion and restarts for.
    ///
    /// Order matters in one place only: the ingest pipeline creates the writer channels that the
    /// backfill consumer clones, so those two live in the same method.
    async fn run(mut self) -> anyhow::Result<()> {
        if self.waited_as_standby {
            // Before anything can observe a result or an event. The rules too: a rule made while
            // this core waited must not read as a deleted one (ADR-296).
            alerts::restore::reread_on_promotion(&self.alerts, &self.history).await;
            self.event_engine.reload(&self.repo).await;
        }
        self.spawn_coordinator().await?;
        let delivery = self.spawn_delivery_worker();
        self.spawn_result_ingest(delivery.clone()).await?;
        self.spawn_discovery_and_forwarding().await?;
        self.spawn_event_pipeline().await?;
        self.spawn_flow_pipeline().await?;
        self.spawn_schedulers();
        self.spawn_refresh_loops(&delivery);
        // Config backup (ADR-210 stages 2, 3 and 6). Leader-only for the reasons
        // `oxidized/status.rs`, `oxidized/rotation.rs` and `oxidized/schedule.rs` give.
        if let Some(client) = self.oxidized.clone() {
            let copy_client = client.clone();
            let turns = oxidized::rotation::Turns::default();
            spawn_cancellable(
                &self.shutdown,
                oxidized::status::run_status_loop(
                    client.clone(),
                    self.config_backup.clone(),
                    self.config_saves.clone(),
                ),
            );
            spawn_cancellable(
                &self.shutdown,
                oxidized::rotation::run_rotation_loop(
                    client.clone(),
                    self.config_backup.clone(),
                    self.creds.clone(),
                    self.config_relay.clone(),
                    self.alerts.clone(),
                    turns.clone(),
                ),
            );
            spawn_cancellable(
                &self.shutdown,
                oxidized::schedule::run_schedule_loop(
                    client,
                    self.config_backup.clone(),
                    self.config_saves.clone(),
                    self.creds.clone(),
                    self.config_relay.clone(),
                    self.alerts.clone(),
                    turns,
                ),
            );
            // The newest configurations, secrets blanked, for the search, and the saved rules over
            // them (ADR-301).
            spawn_cancellable(
                &self.shutdown,
                oxidized::copies::run_copy_loop(
                    copy_client,
                    self.config_backup.clone(),
                    self.config_rules.clone(),
                    self.alerts.clone(),
                    self.alert_sink(&delivery, "a config-rule transition"),
                ),
            );
            // A node switched on and not fetched for two days (ADR-240). Only where oxidized runs:
            // without it nothing fetches, and every node switched on would page.
            spawn_cancellable(
                &self.shutdown,
                oxidized::stale::run_stale_alert_watch(
                    self.config_backup.clone(),
                    self.alerts.clone(),
                    self.alert_sink(&delivery, "a config-backup stale transition"),
                ),
            );
            self.spawn_config_relay().await?;
        }
        self.reconcile_orphaned_jobs().await;
        Ok(())
    }

    /// The config-backup relay (ADR-210 stage 5): the listeners oxidized logs in through, and the
    /// pollers' replies. Leader-only because the coordinator that names each node's poller is.
    async fn spawn_config_relay(&self) -> anyhow::Result<()> {
        let Some(host) = self.oxidized_host.clone() else {
            tracing::warn!("config relay: the oxidized URL names no host; no relay started");
            return Ok(());
        };
        let replies = Box::pin(self.bus.subscribe_relay_to_core().await?);
        spawn_cancellable(
            &self.shutdown,
            oxidized::relay::run_reply_loop(self.config_relay.clone(), replies),
        );
        let relay_bus: Arc<dyn yagra_bus::RelayBus> = self.bus.clone();
        spawn_cancellable(
            &self.shutdown,
            oxidized::relay::run_listeners(
                self.config_relay.clone(),
                self.config_backup.clone(),
                relay_bus,
                host,
                std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
            ),
        );
        Ok(())
    }

    /// Coordinator registry: poller heartbeats + working-set snapshot requests (ADR-009/020).
    async fn spawn_coordinator(&self) -> anyhow::Result<()> {
        let hb = Box::pin(self.bus.subscribe_heartbeats().await?);
        spawn_cancellable(
            &self.shutdown,
            self.coordinator.clone().run_heartbeat_consumer(hb),
        );
        let sr = Box::pin(self.bus.subscribe_sync_requests().await?);
        spawn_cancellable(
            &self.shutdown,
            self.coordinator.clone().run_sync_request_consumer(sr),
        );
        Ok(())
    }

    /// Poll-result ingestion (ADR-025): the async batch writers, the single in-memory matcher
    /// (which hands its notifications to [`Self::spawn_delivery_worker`]'s queue), and the
    /// store-and-forward backfill consumer.
    ///
    /// These are one method because they share channels: the matcher hands off to the VM/PG
    /// writers, and the backfill consumer reuses those same writers via cloned senders (it imports
    /// metrics at their original timestamp but must NEVER run alert evaluation — replayed samples
    /// would re-fire dwell-based alerts as a flood).
    async fn spawn_result_ingest(&self, notify_tx: DeliveryQueue) -> anyhow::Result<()> {
        let vm = tsdb::result_ingest::start_vm_writers(self.store.clone(), self.shutdown.clone());
        let (meta_tx, meta_rx) = tokio::sync::mpsc::channel::<tsdb::result_ingest::MetaRecord>(
            tsdb::result_ingest::RESULT_PERSIST_CHANNEL_CAP,
        );
        let (history_tx, history_rx) = tokio::sync::mpsc::channel::<
            tsdb::result_ingest::HistoryRecord,
        >(tsdb::result_ingest::RESULT_PERSIST_CHANNEL_CAP);
        // Who serves each imported AP, restored before either consumer takes a result (ADR-064 B2):
        // a standby's view arriving first after a promotion must meet the owner the last leader
        // recorded, not an empty map that would let it take the AP down. A failed read starts empty
        // and the upkeep loop retries it — the cost is APs publishing nothing until it succeeds.
        let ap_fanout = Arc::new(topology::wireless_fanout::ApFanout::new());
        // What the save script last saw about each device it can compare (ADR-222 decision 4),
        // re-read on a timer and added to that device's results as `config_unsaved_seconds`.
        let unsaved = self.config_unsaved.clone();
        spawn_cancellable(
            &self.shutdown,
            tsdb::config_unsaved::run_refresh(unsaved.clone(), self.config_saves.clone()),
        );
        match self.wireless.ap_bindings().await {
            Ok(bindings) => {
                ap_fanout.install(&bindings);
                // When each AP was last served, and by which controller (ADR-064 Inc.G, G7): what
                // lets an AP whose controller was already silent when this core came up still say
                // why it reads `unknown`. The same rows, read once — no query of its own.
                self.alerts.seed_reports(bindings.iter().filter_map(|b| {
                    b.owner.map(|o| {
                        (
                            yagra_common::NodeId::from(b.node_id),
                            yagra_common::NodeId::from(o.controller),
                            o.last_associated_at.timestamp_millis(),
                        )
                    })
                }));
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not restore wireless AP bindings; retrying in the background");
            }
        }
        spawn_cancellable(
            &self.shutdown,
            topology::wireless_fanout::run_upkeep(ap_fanout.clone(), self.wireless.clone()),
        );
        tokio::spawn(tsdb::result_ingest::run_pg_writer(
            meta_rx,
            history_rx,
            tsdb::result_ingest::MetaStores {
                repo: self.repo.clone(),
                dns: self.dns_checks.clone(),
                neighbors: self.neighbors.clone(),
                l3: self.l3.clone(),
                vlans: self.vlans.clone(),
                arp: self.arp.clone(),
                locations: self.locations.clone(),
                routing: self.routing.clone(),
                wireless: self.wireless.clone(),
                classifier: self.classifier.clone(),
                alerts: self.alerts.clone(),
                replaced: self.alert_sink(&notify_tx, "a device-replaced transition"),
                audit: self.audit.clone(),
            },
            self.history.clone(),
            self.shutdown.clone(),
        ));
        {
            let results = Box::pin(self.bus.subscribe_results().await?);
            spawn_cancellable(
                &self.shutdown,
                tsdb::result_ingest::consume_results(
                    results,
                    self.no_reading.clone(),
                    self.alerts.clone(),
                    notify_tx,
                    vm.clone(),
                    meta_tx.clone(),
                    history_tx,
                    self.history.clone(),
                    self.scheduler_stats.clone(),
                    tsdb::result_ingest::OrgCollects {
                        meraki: self.meraki_inflight.clone(),
                        cloud: self.cloud_collects.clone(),
                    },
                    self.coordinator.clone(),
                    ap_fanout.clone(),
                    unsaved.clone(),
                ),
            );
        }
        {
            let backfill = Box::pin(self.bus.subscribe_results_backfill().await?);
            spawn_cancellable(
                &self.shutdown,
                tsdb::result_ingest::consume_results_backfill(
                    backfill,
                    self.no_reading.clone(),
                    vm,
                    meta_tx,
                    ap_fanout,
                ),
            );
        }
        Ok(())
    }

    /// Discovery-result folding (swept devices classified back into the inventory) and the
    /// forwarding dispatcher (ADR-034), which owns the per-destination sender tasks and reloads
    /// them on every config change.
    async fn spawn_discovery_and_forwarding(&mut self) -> anyhow::Result<()> {
        let results = Box::pin(self.bus.subscribe_discovery_results().await?);
        spawn_cancellable(&self.shutdown, self.discovery.clone().run_consumer(results));

        // Taken, not cloned: the dispatcher owns the per-destination sender tasks, and a second
        // one would double-send every relayed datagram.
        if let Some(runner) = self.forward_runner.take() {
            tokio::spawn(runner.run(self.shutdown.clone()));
        }
        Ok(())
    }

    /// Passive-event pipeline (ADR-024): the bus consumer (which tees to the forwarder before rule
    /// matching), the TTL sweeper, and the two writers that drain the match stage's queues.
    async fn spawn_event_pipeline(&mut self) -> anyhow::Result<()> {
        let stream = Box::pin(self.bus.subscribe_events().await?);
        spawn_cancellable(
            &self.shutdown,
            events::consume_events(
                stream,
                self.event_engine.clone(),
                Some(self.forward_handle.clone()),
            ),
        );
        spawn_cancellable(
            &self.shutdown,
            events::run_ttl_sweeper(self.event_engine.clone()),
        );

        let (persist_rx, event_action_rx) = self.take_event_queues();
        tokio::spawn(events::run_persist_writer(
            persist_rx,
            self.events.clone(),
            self.logs.clone(),
            self.shutdown.clone(),
        ));
        tokio::spawn(events::run_event_action_writer(
            event_action_rx,
            self.history.clone(),
            self.notifier.clone(),
            self.shutdown.clone(),
        ));
        Ok(())
    }

    /// Take the two single-owner event queues out of `self`. They are replaced with closed stubs:
    /// draining a queue twice would silently split the event stream, so the receiver must not be
    /// reachable again after this.
    fn take_event_queues(
        &mut self,
    ) -> (
        tokio::sync::mpsc::Receiver<events::PersistRecord>,
        tokio::sync::mpsc::Receiver<events::QueuedAction>,
    ) {
        let (_, closed_persist) = tokio::sync::mpsc::channel(1);
        let (_, closed_action) = tokio::sync::mpsc::channel(1);
        (
            std::mem::replace(&mut self.persist_rx, closed_persist),
            std::mem::replace(&mut self.event_action_rx, closed_action),
        )
    }

    /// Traffic-flow pipeline (ADR-031/034). Two independent halves:
    ///
    ///  - **Storage** — only when ClickHouse is configured (default-OFF). Match/persist are split
    ///    (S27) so a slow ClickHouse cannot stall the `yagra.flows` subscription into a silent
    ///    NATS slow-consumer drop; leader-only, so exactly one writer persists.
    ///  - **Verbatim relay** — subscribed unconditionally, because forwarding raw flow datagrams
    ///    is useful without a flow store, and cheap when unused (`offer_flow` returns after one
    ///    relaxed load when no flow destination exists).
    async fn spawn_flow_pipeline(&self) -> anyhow::Result<()> {
        if let Some(flow_store) = self.flows.clone() {
            // Beside the pipeline, not before it: a ClickHouse that is slow to start (a host reboot)
            // must not hold back what this function starts next.
            spawn_cancellable(
                &self.shutdown,
                passive::flow_ingest::prepare_flow_store(
                    flow_store.clone(),
                    self.flow_system_log_days,
                ),
            );
            let (flow_tx, flow_rx) = tokio::sync::mpsc::channel::<FlowRow>(
                passive::flow_ingest::FLOW_PERSIST_CHANNEL_CAP,
            );
            tokio::spawn(passive::flow_ingest::run_flow_writer(
                flow_rx,
                flow_store,
                self.shutdown.clone(),
            ));
            let flow_stream = Box::pin(self.bus.subscribe_flows().await?);
            spawn_cancellable(
                &self.shutdown,
                passive::flow_ingest::consume_flows(
                    flow_stream,
                    flow_tx,
                    self.repo.clone(),
                    // The same book the event matcher reads, so the interface lists are read once
                    // for both (ADR-245 decision 3).
                    self.event_engine.address_book(),
                    self.ipasn.clone(),
                ),
            );
        }
        let raw_flows = Box::pin(self.bus.subscribe_raw_flows().await?);
        spawn_cancellable(
            &self.shutdown,
            passive::flow_ingest::consume_raw_flows(raw_flows, self.forward_handle.clone()),
        );
        Ok(())
    }

    /// The two dispatch loops: the per-node scheduler (working-set syncs + jittered dispatch) and
    /// the Meraki collection scheduler.
    fn spawn_schedulers(&mut self) {
        spawn_cancellable(
            &self.shutdown,
            scheduler::run_scheduler(
                self.repo.clone(),
                self.groups.clone(),
                self.dispatcher.clone(),
                self.scheduler_stats.clone(),
                scheduler::CollectedElsewhere {
                    orgs: self.org_collected.clone(),
                    wireless: self.wireless.clone(),
                },
                self.coordinator.clone(),
                self.poll_intervals.clone(),
            ),
        );
        spawn_cancellable(
            &self.shutdown,
            run_meraki_scheduler(MerakiScheduler {
                orgs: self.meraki_orgs.clone(),
                devices: self.meraki_devices.clone(),
                creds: self.creds.clone(),
                bus: self.bus.clone(),
                inflight: self.meraki_inflight.clone(),
                settings: self.repo.clone(),
                coordinator: self.coordinator.clone(),
                pool: std::mem::take(&mut self.meraki_pool),
            }),
        );
        // The Meraki inventory sync (ADR-164). Shares `meraki_inflight` with the scheduler above, so
        // the two never hold one organization at once; the loop decides which are due.
        spawn_cancellable(
            &self.shutdown,
            yagra_meraki::sync::run_sync_loop(self.meraki_sync.clone(), self.repo.clone()),
        );
        // NetBox's folder-tree pull (ADR-100 Inc.1). Leader-only for the reason the field's doc
        // gives; the loop itself decides which servers are due.
        spawn_cancellable(
            &self.shutdown,
            yagra_netbox::run_sync_loop(self.netbox.clone(), self.creds.clone()),
        );
        // Yagra Census's folder-tree pull (ADR-286 Inc.1). Leader-only for the same reason.
        spawn_cancellable(
            &self.shutdown,
            yagra_census::run_sync_loop(self.census.clone(), self.creds.clone()),
        );
        // The cloud-managed organizations' inventory sync (ADR-299). Leader-only for the same reason.
        spawn_cancellable(
            &self.shutdown,
            yagra_cloud::sync::run_sync_loop(self.cloud_sync.clone()),
        );
    }

    /// The periodic reload loops that pick up operator config edits, plus the report schedule
    /// firing loop.
    fn spawn_refresh_loops(&self, delivery: &DeliveryQueue) {
        spawn_cancellable(
            &self.shutdown,
            alerts::config::run_alert_config_refresh(
                self.alerts.clone(),
                self.repo.clone(),
                self.thresholds.clone(),
                self.maintenance.clone(),
                self.groups.clone(),
                self.classifier.clone(),
                self.classification.clone(),
                self.event_engine.clone(),
                self.topology_links.clone(),
                self.no_reading.clone(),
                self.alert_sink(delivery, "a grouping change"),
            ),
        );
        spawn_cancellable(
            &self.shutdown,
            run_fleet_health_timeline(TimelineSources {
                repo: self.repo.clone(),
                alerts: self.alerts.clone(),
                history: self.history.clone(),
                events: self.events.clone(),
                dns_checks: self.dns_checks.clone(),
                neighbors: self.neighbors.clone(),
                l3: self.l3.clone(),
                analyses: self.analysis_repo.clone(),
                rca_reports: self.llm.clone(),
                pollers: self.pollers.clone(),
                deliveries: self.deliveries.clone(),
            }),
        );
        spawn_cancellable(
            &self.shutdown,
            run_topology_derivation(TopologyStores {
                repo: self.repo.clone(),
                l3: self.l3.clone(),
                neighbors: self.neighbors.clone(),
                routing: self.routing.clone(),
                links: self.topology_links.clone(),
                overrides: self.link_overrides.clone(),
                meraki_inventory: self.meraki_inventory.clone(),
            }),
        );
        spawn_cancellable(
            &self.shutdown,
            run_endpoint_discovery(EndpointSweepStores {
                arp: self.arp.clone(),
                locations: self.locations.clone(),
                neighbors: self.neighbors.clone(),
                routing: self.routing.clone(),
                events: self.events.clone(),
                discovered: self.discovered.clone(),
            }),
        );
        spawn_cancellable(
            &self.shutdown,
            run_routing_refresh(
                self.notifier.clone(),
                self.notifications.clone(),
                self.repo.clone(),
                self.groups.clone(),
                self.delivery_hours.clone(),
            ),
        );
        // Held notifications go out when their hours open (ADR-226). Leader-only because only the
        // leader delivers; the rows wait in PostgreSQL through a failover.
        spawn_cancellable(
            &self.shutdown,
            alerts::delivery_hours::run_release_loop(
                self.notifier.clone(),
                self.delivery_hours.clone(),
                self.alerts.clone(),
            ),
        );
        // Notifications that did not arrive are sent again (ADR-295). Leader-only for the same
        // reason, and its own task so a target that is down never holds up the next page.
        spawn_cancellable(
            &self.shutdown,
            alerts::notify_retry::run_retry_loop(
                self.notifier.clone(),
                self.notify_retries.clone(),
                self.alerts.clone(),
            ),
        );
        // Per-interface bandwidth utilisation (ADR-076). Leader-only for the same reason pool
        // coverage is: the engine's check state is process-local and two evaluators would double
        // every notification.
        spawn_cancellable(
            &self.shutdown,
            tsdb::interface_util::run_interface_utilization_watch(
                self.store.clone(),
                self.repo.clone(),
                self.alerts.clone(),
                self.alert_sink(delivery, "an interface-utilisation transition"),
            ),
        );
        // Node-level derived metrics (ADR-105) — memory, disk, swap and load percentages that no
        // device reports directly. Leader-only for the same reason the two loops around it are.
        spawn_cancellable(
            &self.shutdown,
            tsdb::derived::run_derived_metric_watch(
                self.store.clone(),
                self.alerts.clone(),
                self.alert_sink(delivery, "a derived-metric transition"),
            ),
        );
        // Nodes that have been deleted (ADR-097 Increment 4). Nothing polls a node that no longer
        // exists, so no other path can ever close its alert — before this, deleting a node left its
        // incident open in the external tool for good and its state in the fleet tally until the
        // next restart. Leader-only for the same reason the two loops above are.
        spawn_cancellable(
            &self.shutdown,
            alerts::deleted::run_deleted_node_watch(
                self.alerts.clone(),
                self.alert_sink(delivery, "a deleted-node resolution"),
            ),
        );
        // Notifications held for a failing neighbour (ADR-236 Inc.2): released when the neighbour
        // comes back or the wait runs out, neither of which any poll of the held node reports.
        // The same tick sends an outage's update once its minute of gathering is over (ADR-270).
        // Leader-only for the same reason the loops above are.
        spawn_cancellable(
            &self.shutdown,
            alerts::held::run_held_release_watch(
                self.alerts.clone(),
                self.alert_sink(delivery, "a held notification's release"),
            ),
        );
        // APs whose controller stopped reporting them, and ones it reported again (ADR-064 Inc.G):
        // told to the node-state stream, since going stale is not a transition anything observes.
        // Leader-only because the ledger it reads is filled by the leader's ingest.
        spawn_cancellable(
            &self.shutdown,
            yagra_alert::reported::run_report_watch(self.alerts.clone()),
        );
        // Checks nothing is evaluating any more (ADR-097 Increment 6). Two shapes with one owner:
        // a collected metric whose threshold rule was deleted — which the poll path was believed to
        // close and never did — and a metric that simply stopped arriving because the check that
        // produced it was removed. Leader-only for the same reason as every loop above it.
        spawn_cancellable(
            &self.shutdown,
            alerts::stale::run_stale_check_watch(
                self.alerts.clone(),
                self.store.clone(),
                Arc::new(self.org_collected.clone()),
                self.alert_sink(delivery, "a stale-check resolution"),
            ),
        );
        spawn_cancellable(
            &self.shutdown,
            fleet::pool_coverage::run_pool_coverage_watch(
                self.coordinator.clone(),
                self.repo.clone(),
                self.org_collected.clone(),
                self.groups.clone(),
                self.alerts.clone(),
                self.alert_sink(delivery, "a pool-coverage transition"),
            ),
        );
        // Whether the Dashboard API is answering each Meraki organization (ADR-164 decision 18). Leader-
        // only because it raises alerts and reads a record only the leader's result stream feeds;
        // it shares `meraki_inflight` with the collect scheduler and the sync above.
        spawn_cancellable(
            &self.shutdown,
            yagra_meraki::health::run_meraki_collect_watch(
                self.meraki_orgs.clone(),
                self.repo.clone(),
                self.meraki_inflight.clone(),
                self.alerts.clone(),
                self.alert_sink(delivery, "a meraki collect transition"),
            ),
        );
        // Whether the other cloud services' devices are up, and whether each service answers
        // (ADR-299). Leader-only: two cores would ask twice and page twice.
        let (coordinator, pool) = (self.coordinator.clone(), self.cloud_pool.clone());
        let (pick_from, pick_pool) = (coordinator.clone(), pool.clone());
        spawn_cancellable(
            &self.shutdown,
            yagra_cloud::collect::CloudCollector {
                orgs: self.cloud_orgs.clone(),
                devices: self.cloud_devices.clone(),
                creds: self.creds.clone(),
                bus: self.bus.clone(),
                collects: self.cloud_collects.clone(),
                pool: self.cloud_pool.clone(),
                pollers_can: Arc::new(move |provider| {
                    coordinator.pollers_support(
                        Some(&pool),
                        yagra_bus::cloud_collect_cap(provider),
                        std::time::Instant::now(),
                    )
                }),
                pick_poller: Arc::new(move |provider| {
                    let caps = [
                        yagra_bus::CAP_COLLECT_PARTS,
                        yagra_bus::cloud_collect_cap(provider),
                    ];
                    pick_from.pick_poller(&pick_pool, &caps, std::time::Instant::now())
                }),
                alerts: self.alerts.clone(),
                sink: self.alert_sink(delivery, "a cloud collect transition"),
            }
            .run(),
        );
        // Whether config backups are reaching their Git destination (ADR-210 stage 4). Leader-only
        // because it raises an alert; the pushes report to any core, through the database.
        spawn_cancellable(
            &self.shutdown,
            oxidized::push::run_push_alert_watch(
                Arc::new(yagra_base::config_remote::RemoteRepo::new(self.repo.pool())),
                self.alerts.clone(),
                self.alert_sink(delivery, "a config-backup push transition"),
            ),
        );
        // Report schedule-firing loop (60s tick, advances `next_run_at`, prunes runs).
        spawn_cancellable(
            &self.shutdown,
            run_report_scheduler(
                self.reports.clone(),
                self.reports_repo.clone(),
                self.repo.clone(),
            ),
        );
        // Analysis schedule-firing loop (60s tick) — same cadence maths, different admission rules.
        spawn_cancellable(
            &self.shutdown,
            run_analysis_scheduler(self.analysis.clone()),
        );
    }

    /// Fail analysis/report jobs a previous leader left `running`. Leader-only — a standby must
    /// never touch the live leader's in-flight jobs. Best-effort: a failure here is logged, not
    /// fatal, because it only affects the display state of already-dead jobs.
    async fn reconcile_orphaned_jobs(&self) {
        match self.analysis_repo.fail_orphans().await {
            Ok(n) if n > 0 => tracing::warn!(
                orphans = n,
                "failed analysis jobs left running by a previous process"
            ),
            Err(e) => tracing::warn!(error = %e, "failed to reconcile orphaned analysis jobs"),
            _ => {}
        }
        match self.reports_repo.fail_orphans().await {
            Ok(n) if n > 0 => tracing::warn!(
                orphans = n,
                "failed report runs left running by a previous process"
            ),
            Err(e) => tracing::warn!(error = %e, "failed to reconcile orphaned report runs"),
            _ => {}
        }
    }
}

/// Skeleton mode: serve the API over an in-memory sink seeded with one demo reading.
async fn run_skeleton(metrics: PrometheusHandle) -> anyhow::Result<()> {
    tracing::warn!("store/bus URLs not set — running in in-memory skeleton mode (no real polling)");
    let sink = Arc::new(InMemorySink::default());
    // Demo seed so the walking-skeleton WebUI shows data before real polling is wired.
    sink.ingest(&PollResult {
        samples: vec![yagra_bus::Sample::gauge("icmp_rtt_ms", 8.0)],
        ..PollResult::new(
            Uuid::nil(),
            yagra_common::NodeId::from(Uuid::nil()),
            0,
            yagra_bus::CheckOutcome::Reachable,
        )
    });
    let state = ApiState {
        store: sink,
        logs: None,
        flows: None,
        ipasn: crate::passive::ipasn::empty_handle(),
        host_sample: Arc::new(std::sync::Mutex::new(None)),
        nodes: Arc::new(StaticNodeList::demo()),
        alerts: Arc::new(crate::alerts::new_manager()),
        admin: None,
        sessions: Arc::new(SessionStore::new()),
        login_throttle: Arc::new(LoginThrottle::new()),
        history: None,
        event_engine: None,
        // Skeleton has no user store (login returns 503), so reads must stay open or the
        // dev dashboard would be unreachable. Auth gating applies in live mode.
        //
        // ⚠️ ADR-123 narrowed the live surface to the routes the public board declares, and this
        // is the one place that stays unrestricted — there is no database here to hold either the
        // switch or the board, so a derived surface would be empty and the dev stack would show
        // nothing. `skeleton_open`'s doc carries why that is safe: `admin: None` means every write
        // handler answers 503 before authorization is reached.
        public_access: api::public_access::handle(api::public_access::PublicAccess::skeleton_open()),
        // Skeleton has no directory store either; `login` treats that as "no directory configured"
        // rather than an error, so the local path is unaffected.
        ldap: None,
        // Skeleton has no leader election — always "ready".
        is_leader: Arc::new(AtomicBool::new(true)),
        // Skeleton has no metadata store, so no OIDC provider config.
        oidc: None,
        oidc_flight: Arc::new(oidc::OidcFlight::new()),
        // Skeleton has no API-token store (admin is None), so MCP has no PAT auth backend — leave it
        // off regardless of the flag. MCP is a live-mode feature (its tools read the live seams).
        enable_mcp: false,
        // No metadata store ⇒ nowhere to keep a provider config or a report; the RCA endpoints 503.
        rca: None,
        webtls: None,
        bus_tls: None,
        upgrade: None,
        upgrade_bus: None,
        metrics: Some(metrics.clone()),
        started: std::time::SystemTime::now(),
        poller_logs: None,
        device_reads: None,
    };
    // No internal listener: skeleton mode has no database, so no oxidized to serve (ADR-217).
    serve(
        state,
        config::DEFAULT_API_ADDR,
        None,
        metrics,
        CancellationToken::new(),
    )
    .await
}

/// Everything [`run_fleet_health_timeline`] snapshots or prunes.
///
/// A struct rather than a tenth parameter: `clippy::too_many_arguments` is a design signal, not a
/// lint to silence (coding-conventions), and this loop is where every PostgreSQL retention subject
/// bottoms out — so it grows every time ADR-040 gains a row.
struct TimelineSources {
    repo: Arc<NodeRepo>,
    alerts: Arc<AlertManager>,
    history: Arc<AlertHistoryStore>,
    events: Arc<events::EventRepo>,
    dns_checks: Arc<monitors::dns_check::DnsCheckRepo>,
    neighbors: Arc<neighbors::NeighborRepo>,
    l3: Arc<topology::l3::L3Repo>,
    analyses: Arc<analysis::AnalysisRepo>,
    rca_reports: Arc<rca::store::RcaRepo>,
    pollers: Arc<PollerRepo>,
    deliveries: Arc<alerts::notification_log::DeliveryLogRepo>,
}

/// Leader-only loop: snapshot the node-state counts every few minutes into PostgreSQL so the
/// dashboard can chart "degrading vs recovering" over time, and prune old state snapshots + alert
/// history + events past the retention window (the only place these tables are trimmed). Runs until
/// the shutdown token drops it. Spawned in `leader_work` (see `run_live`).
async fn run_fleet_health_timeline(sources: TimelineSources) {
    let TimelineSources {
        repo,
        alerts,
        history,
        events,
        dns_checks,
        neighbors,
        l3,
        analyses,
        rca_reports,
        pollers,
        deliveries,
    } = sources;
    // Built once: the sweep borrows these every tick rather than cloning ten Arcs per tick.
    let targets = runtime::retention_sweep::Targets {
        repo: repo.clone(),
        history,
        events,
        dns_checks,
        neighbors,
        l3,
        analyses,
        rca_reports,
        pollers,
        deliveries,
    };
    const SNAPSHOT_SECS: u64 = 300;
    loop {
        tokio::time::sleep(Duration::from_secs(SNAPSHOT_SECS)).await;
        // Re-read the operator's retention policy every tick (ADR-040), the same way the scheduler
        // re-reads the poll interval, so an edit in Settings applies on the next sweep without a
        // restart. A read failure degrades to the compiled defaults rather than skipping the prune.
        let retention = repo.get_retention_settings().await;
        // The **raw engine view**, deliberately — not the reconciled view the live surfaces show.
        //
        // `node_states()` only knows nodes the in-memory matcher has observed since this process
        // started, so for the first poll interval after a core restart a node that has not yet been
        // re-observed is simply absent here and lands in the timeline's `unknown` bucket. The live
        // surfaces (fleet summary, inventory, node detail) fill that window in from persisted state
        // so an operator is not told the fleet went dark because core was upgraded. This series
        // therefore *can* disagree with what those surfaces showed at the same instant, and that is
        // the choice: a historical record must say what was actually being monitored at that moment,
        // and during the post-restart window the honest answer is "core did not yet know". Back-
        // filling it from persisted state would make the timeline claim coverage that did not exist
        // and would erase the visible cost of a restart. If you are here because the dip looks like
        // a bug: it is the record of a real gap, and the reconciliation belongs on the live side.
        let states = alerts.node_states();
        let mut counts: HashMap<String, i64> = HashMap::new();
        for s in states.values() {
            *counts.entry(s.as_str().to_owned()).or_insert(0) += 1;
        }
        let snapshot: Vec<(String, i64)> = counts.into_iter().collect();
        if let Err(e) = repo.insert_state_snapshot(&snapshot).await {
            tracing::warn!(error = %e, "node-state snapshot failed");
        }
        runtime::retention_sweep::sweep(&targets, &retention).await;
    }
}

/// How often the derived connectivity graph is recomputed (ADR-043).
///
/// Slow on purpose: its inputs are walked hourly, so a tighter cycle would re-derive an unchanged
/// graph. The watermark check below usually makes even this a no-op.
const TOPO_DERIVE_INTERVAL_SECS: u64 = 300;

/// Leader-only loop: recompute the derived connectivity graph from the L2 and L3 observations
/// (ADR-043).
///
/// **Leader-only** because it is a whole-fleet read followed by a whole-table write; two cores doing
/// it concurrently would be pure waste (the upsert is idempotent, so it would not corrupt anything —
/// it would just double the load).
///
/// **Skipped when nothing moved.** The trigger is a watermark over the *observations* plus
/// `config_gen` (ADR-026), and it needs both: `config_gen` moves when an operator edits
/// configuration, which is exactly what a poll does not do — gating on it alone would leave the map
/// frozen while the network changed underneath it. Gating on the watermark alone would miss a node
/// being deleted or re-addressed by hand. The Meraki listing's MACs are an input too, with their
/// own generation (ADR-191 decision 27).
async fn run_topology_derivation(stores: TopologyStores) {
    type Watermark = Option<chrono::DateTime<chrono::Utc>>;
    let mut last_signal: Option<(u64, Watermark, Watermark, Watermark, u64)> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(TOPO_DERIVE_INTERVAL_SECS)).await;

        let l3_mark = stores.l3.observation_watermark().await.unwrap_or(None);
        let nb_mark = stores
            .neighbors
            .observation_watermark()
            .await
            .unwrap_or(None);
        // The third watermark, added with Increment 4: a point-to-point link appearing changes no
        // address and no CDP/LLDP row, so without this the map would not redraw for it.
        let rt_mark = stores.routing.observation_watermark().await.unwrap_or(None);
        // The fifth, added with ADR-191 decision 27: a Meraki device's MAC arriving or leaving the
        // listing changes none of the above, and the map matches unaddressed neighbours on it.
        let signal = (
            config_gen::current(),
            l3_mark,
            nb_mark,
            rt_mark,
            yagra_meraki::inventory::inventory_generation(),
        );
        if last_signal.as_ref() == Some(&signal) {
            metrics::counter!("yagra_topology_derive_skipped_total").increment(1);
            continue;
        }

        match derive_cycle(&stores).await {
            DeriveCycle::Derived { .. } => last_signal = Some(signal),
            // Not remembered: the same signal re-derives on the next tick.
            DeriveCycle::Incomplete => {}
        }
    }
}

/// The stores one derivation cycle reads and writes.
struct TopologyStores {
    repo: Arc<NodeRepo>,
    l3: Arc<topology::l3::L3Repo>,
    neighbors: Arc<neighbors::NeighborRepo>,
    routing: Arc<topology::l3_routing::RoutingRepo>,
    links: Arc<topology::topology_links::TopoLinkRepo>,
    overrides: Arc<topology::link_overrides::LinkOverrideRepo>,
    meraki_inventory: Arc<yagra_meraki::inventory::MerakiInventoryRepo>,
}

/// What one derivation cycle did.
#[derive(Debug, PartialEq, Eq)]
enum DeriveCycle {
    /// A read or the write failed. Nothing was written or pruned, and the loop does not remember
    /// the signal, so the next tick tries again.
    Incomplete,
    /// The graph was written and aged. A failed prune or run record is logged, not retried.
    Derived { links: usize },
}

/// Derive the connectivity graph once, write it, and prune what it no longer contains.
///
/// **Every input is read in full or the cycle does nothing** (ADR-158 B3). The prune deletes by
/// age — whatever this cycle did not refresh — so a cycle derived from a partial input deletes the
/// part it could not read. Two inputs used to degrade instead of failing: the inventory, read as an
/// empty fleet, and the operator's overrides, read as none. With inputs that move hourly, every
/// link is older than the prune window, so an unreadable inventory emptied the map, and unreadable
/// overrides deleted every pinned link and wrote every hidden one back. Both then held until an
/// observation next moved, because the cycle was remembered as done.
///
/// The cost is that a persistent failure of one read freezes the stored map as it was, with a
/// warning every tick. That is the honest state: the last graph derived from everything.
async fn derive_cycle(stores: &TopologyStores) -> DeriveCycle {
    let started = std::time::Instant::now();
    let nodes = match stores.repo.list_nodes().await {
        Ok(nodes) => nodes,
        Err(e) => {
            tracing::warn!(error = %e, "topology derivation: reading the inventory failed");
            return DeriveCycle::Incomplete;
        }
    };
    let inventory: Vec<(yagra_common::NodeId, std::net::IpAddr)> =
        nodes.iter().map(|n| (n.id, n.address)).collect();
    let l3_rows = match stores.l3.all_current().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "topology derivation: reading interface addresses failed");
            return DeriveCycle::Incomplete;
        }
    };
    let nb_rows = match stores.neighbors.all_current().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "topology derivation: reading adjacency failed");
            return DeriveCycle::Incomplete;
        }
    };
    let rt_rows = match stores.routing.all_current().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "topology derivation: reading routing adjacency failed");
            return DeriveCycle::Incomplete;
        }
    };
    let ovr = match stores.overrides.all().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "topology derivation: reading link overrides failed");
            return DeriveCycle::Incomplete;
        }
    };
    // Read in full like the rest (ADR-191 decision 26): a cycle without it would drop every link
    // matched by a listed MAC, and the prune would delete them.
    let chassis_macs: Vec<(String, Option<yagra_common::NodeId>)> = match stores
        .meraki_inventory
        .listed_mac_nodes()
        .await
    {
        Ok(rows) => rows
            .into_iter()
            .map(|(mac, id)| (mac, id.map(Into::into)))
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "topology derivation: reading the Meraki device MACs failed");
            return DeriveCycle::Incomplete;
        }
    };

    let out = yagra_topology::derive::derive_links(yagra_topology::derive::DeriveInput {
        nodes: &inventory,
        l3: &l3_rows,
        neighbors: &nb_rows,
        routing: &rt_rows,
        overrides: &ovr,
        chassis_macs: &chassis_macs,
    });

    if let Err(e) = stores.links.upsert_batch(&out.links).await {
        tracing::warn!(error = %e, "topology derivation: writing links failed");
        return DeriveCycle::Incomplete;
    }
    // Only prune once the write succeeded, so a failed cycle never deletes a live graph.
    match stores
        .links
        .prune_stale(i64::try_from(TOPO_DERIVE_INTERVAL_SECS).unwrap_or(i64::MAX))
        .await
    {
        Ok(n) if n > 0 => tracing::info!(removed = n, "pruned stale topology links"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "topology derivation: pruning stale links failed"),
    }
    if let Err(e) = stores
        .links
        .record_run(&out.summary, out.links.len(), &out.unsure)
        .await
    {
        tracing::warn!(error = %e, "topology derivation: recording the run failed");
    }
    // After the write, so the alert engine's refresh never reads a graph older than the one this
    // generation announces (ADR-236).
    topology::topology_links::note_derived(&out.links, &out.unsure);

    metrics::gauge!("yagra_topology_links_total").set(out.links.len() as f64);
    metrics::histogram!("yagra_topology_derive_seconds").record(started.elapsed().as_secs_f64());
    tracing::debug!(
        links = out.links.len(),
        unmatched_lldp = out.summary.unmatched_lldp_rows,
        oversized_segments = out.summary.oversized_segments,
        "derived the connectivity graph"
    );
    DeriveCycle::Derived {
        links: out.links.len(),
    }
}

/// The stores one endpoint sweep reads and writes (ADR-179).
struct EndpointSweepStores {
    arp: Arc<discover::arp::ArpRepo>,
    locations: Arc<discover::fdb::EndpointLocationRepo>,
    neighbors: Arc<neighbors::NeighborRepo>,
    routing: Arc<topology::l3_routing::RoutingRepo>,
    events: Arc<events::EventRepo>,
    discovered: Arc<discover::arp::DiscoveredRepo>,
}

/// Leader-only loop: turn what the fleet has seen — ARP caches, LLDP/CDP neighbours, OSPF/BGP
/// peers and syslog/trap senders no node claimed — into the discovered-endpoint table (ADR-043
/// Increment 3, widened by ADR-179).
///
/// **Leader-only** for the same reason the derivation is: a whole-fleet read followed by a
/// whole-table write, idempotent but pure waste if two cores do it.
///
/// **No longer free on a deployment that never enabled ARP** (ADR-179 decision 6). Neighbours are
/// walked by default, so a watermark is almost always present and the sweep reads the same tables
/// the topology derivation already reads on the same five-minute cycle. Nothing observed at all
/// still returns before reading anything.
///
/// **The trigger is the four watermarks alone**, unlike the derivation, which also watches
/// `config_gen`. `config_gen` would fire this on every unrelated configuration edit, and the thing
/// it would catch — a node created by hand, so that an endpoint is no longer unmonitored — is
/// already handled by [`discover::arp::DiscoveredRepo::reconcile_promotions`], which the sweep runs every pass
/// and the import handler runs immediately.
async fn run_endpoint_discovery(stores: EndpointSweepStores) {
    type Watermark = Option<chrono::DateTime<chrono::Utc>>;
    let mut last_signal: Option<(Watermark, Watermark, Watermark, Watermark)> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(
            discover::arp::ENDPOINT_SWEEP_INTERVAL_SECS,
        ))
        .await;

        // Before the watermarks, which an unchanged fleet stops at: ages pass whether or not
        // anything new was observed (ADR-303).
        match stores.locations.prune().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(removed = n, "removed host locations unseen for seven days"),
            Err(e) => tracing::warn!(error = %e, "pruning host locations failed"),
        }

        let signal = (
            stores.arp.observation_watermark().await.unwrap_or(None),
            stores
                .neighbors
                .observation_watermark()
                .await
                .unwrap_or(None),
            stores.routing.observation_watermark().await.unwrap_or(None),
            stores.events.senders_watermark().await.unwrap_or(None),
        );
        if signal == (None, None, None, None) {
            continue;
        }
        // `reconcile_promotions` still runs on an unchanged signal: a node added by hand does not
        // move it, and an endpoint that quietly became monitored must stop being listed as
        // unmonitored without waiting for the next walk.
        if let Err(e) = stores.discovered.reconcile_promotions().await {
            tracing::warn!(error = %e, "endpoint discovery: reconciling promotions failed");
        }
        if last_signal == Some(signal) {
            metrics::counter!("yagra_endpoint_sweep_skipped_total").increment(1);
            continue;
        }

        let started = std::time::Instant::now();
        // Every input is read in full or the cycle does nothing: the prune below deletes by age, so
        // a cycle built from a partial input would age out what it could not read.
        let summaries = match stores.arp.all_current().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "endpoint discovery: reading ARP observations failed");
                continue;
            }
        };
        let neighbors = match stores.neighbors.all_current().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "endpoint discovery: reading adjacency failed");
                continue;
            }
        };
        let routing = match stores.routing.all_current().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "endpoint discovery: reading routing adjacency failed");
                continue;
            }
        };
        let senders = match stores
            .events
            .unattributed_senders(discover::arp::MAX_DISCOVERED_ENDPOINTS)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "endpoint discovery: reading event senders failed");
                continue;
            }
        };
        // A failed address read must **skip the cycle**, never fall back to an empty set: an empty
        // "known" set means every monitored device's own addresses are reported as unmonitored
        // endpoints, which is a wrong answer written to a table an operator then reviews.
        let known = match stores.discovered.known_addresses().await {
            Ok(set) => set,
            Err(e) => {
                tracing::warn!(error = %e, "endpoint discovery: reading known addresses failed");
                continue;
            }
        };

        let found = discover::arp::candidates(
            &discover::arp::Signals {
                arp: &summaries,
                neighbors: &neighbors,
                routing: &routing,
                senders: &senders,
            },
            &known,
        );
        if let Err(e) = stores.discovered.upsert_batch(&found).await {
            tracing::warn!(error = %e, "endpoint discovery: writing endpoints failed");
            continue;
        }
        // Only prune once the write succeeded, so a failed cycle never ages out a live table.
        match stores
            .discovered
            .prune(
                discover::arp::DISCOVERED_RETENTION_SECS,
                discover::arp::MAX_DISCOVERED_ENDPOINTS,
            )
            .await
        {
            Ok(n) if n > 0 => tracing::info!(removed = n, "pruned discovered endpoints"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "endpoint discovery: pruning failed"),
        }
        // The senders table is this sweep's input, so it is bounded here — with the same window
        // and ceiling as the table it feeds.
        if let Err(e) = stores
            .events
            .prune_senders(
                discover::arp::DISCOVERED_RETENTION_SECS,
                discover::arp::MAX_DISCOVERED_ENDPOINTS,
            )
            .await
        {
            tracing::warn!(error = %e, "endpoint discovery: pruning event senders failed");
        }

        last_signal = Some(signal);
        metrics::gauge!("yagra_discovered_endpoints_total").set(found.len() as f64);
        metrics::histogram!("yagra_endpoint_sweep_seconds").record(started.elapsed().as_secs_f64());
        tracing::debug!(
            endpoints = found.len(),
            arp_nodes = summaries.len(),
            neighbor_nodes = neighbors.len(),
            routing_nodes = routing.len(),
            senders = senders.len(),
            "swept the fleet's observations for unmonitored endpoints"
        );
    }
}

/// Leader-only loop: reload notification routing (DB channels/rules), the WebUI address links are
/// built from (ADR-260) and delivery hours into the notifier every 30s so edits take effect without a restart (env channels stay always-on).
/// Runs until the shutdown token drops it. Spawned in `leader_work` (see `run_live`).
async fn run_routing_refresh(
    notifier: Arc<Notifier>,
    notifications: Arc<NotificationRepo>,
    repo: Arc<NodeRepo>,
    group_repo: Arc<groups::GroupRepo>,
    delivery_hours: Arc<alerts::delivery_hours::DeliveryHoursRepo>,
) {
    let mut hours = alerts::config::HoursCache::default();
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        alerts::config::load_routing(&notifier, &notifications, &repo, &group_repo).await;
        alerts::config::load_webui_url(&notifier, &repo).await;
        alerts::config::load_hours(&notifier, &delivery_hours, &repo, &group_repo, &mut hours)
            .await;
    }
}

/// What the Meraki collect scheduler reads and publishes through ([`run_meraki_scheduler`]).
struct MerakiScheduler {
    orgs: Arc<yagra_meraki::MerakiOrgRepo>,
    devices: Arc<yagra_meraki::MerakiDeviceRepo>,
    creds: Arc<CredentialStore>,
    bus: Arc<NatsBus>,
    inflight: Arc<yagra_meraki::MerakiInflight>,
    /// The deployment's settings — the global Meraki kill switch.
    settings: Arc<NodeRepo>,
    /// Which capabilities the pool's live pollers claim (ADR-167 decision 9).
    coordinator: Arc<Coordinator>,
    /// The pool Meraki collects are published to.
    pool: String,
}

/// Dispatch Cisco Meraki org-scoped collects in **two lanes per organization** (ADR-169): a fast
/// one for availability, uplink, traffic and a wireless round, a slow one for the switch ports and
/// the SSID read. Each lane holds one collect at a time, so an organization is asked by two
/// sessions at most, each paced at half its rate budget (`MerakiOrg::lane_rps`). Separate from the
/// per-node scheduler so that loop is untouched. Each short tick: honour the global kill switch,
/// then for every enabled org ask [`yagra_meraki::schedule::MerakiSchedule::plan`] what each free lane
/// sends, and dispatch it (serial→node_id map + monitored networks inlined). Tiers have their own
/// cadences (free of the per-node 1h cap); a collect's result clears its lane (a lease is the
/// backstop). An org with no imported devices of a kind is skipped to save budget.
///
/// The switch-port tier (ADR-167) is offered only to a pool whose every live poller claims
/// [`yagra_bus::CAP_MERAKI_SWITCH_PORTS`], carries the organization's switches alone, and asks for
/// the ports' configured names once an hour per organization — and on its first collect after this
/// core started. The wireless tier (ADR-168) is the same shape: [`yagra_bus::CAP_MERAKI_WIRELESS`],
/// the access points alone, and the SSIDs and radio settings every twenty minutes — read by a
/// collect of their own in the slow lane (`ssid_only`), which publishes no client count or
/// utilization, so the fast lane's wireless rounds keep their spacing (ADR-169 decision 2).
///
/// ⚠️ Every decision below is [`yagra_meraki::schedule::MerakiSchedule`]'s, which is what a test drives;
/// this loop reads the stores and publishes.
async fn run_meraki_scheduler(s: MerakiScheduler) {
    use std::time::Instant;
    use yagra_bus::{send_collect, CollectSent, PollJob, COLLECT_LEASE_MARGIN};
    use yagra_common::MerakiTier;
    use yagra_meraki::schedule::MerakiSchedule;
    use yagra_meraki::sync::MerakiSyncFailure;

    let MerakiScheduler {
        orgs: orgs_repo,
        devices,
        creds,
        bus,
        inflight,
        settings,
        coordinator,
        pool: meraki_pool,
    } = s;
    const TICK: Duration = Duration::from_secs(15);
    let mut schedule = MerakiSchedule::new();

    loop {
        tokio::time::sleep(TICK).await;
        // Global kill switch (safeguard): halt all Meraki polling instantly, without touching config.
        if !settings.get_meraki_polling_enabled().await {
            continue;
        }
        // A switch's LLDP/CDP neighbours follow the deployment's neighbour settings, the ones an SNMP
        // node's neighbour walk follows (ADR-181 decision 2). Read every tick so a change applies within
        // one; a failed read answers the defaults (on, hourly), never "off".
        let adjacency = settings.get_adjacency_settings().await;
        schedule.set_neighbor_interval(
            adjacency
                .neighbors_enabled
                .then(|| Duration::from_secs(u64::from(adjacency.neighbors_interval_secs))),
        );
        let orgs = match orgs_repo.list_enabled().await {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(error = %e, "meraki scheduler: listing orgs failed");
                continue;
            }
        };
        let now = Instant::now();
        // Which tiers this pool can run at all (ADR-167 decision 9, ADR-168 decision 7): asked once a tick,
        // since every organization's collect goes to the same pool.
        let caps = yagra_meraki::PoolCaps {
            switch_ports: coordinator.pollers_support(
                Some(&meraki_pool),
                yagra_bus::CAP_MERAKI_SWITCH_PORTS,
                now,
            ),
            wireless: coordinator.pollers_support(
                Some(&meraki_pool),
                yagra_bus::CAP_MERAKI_WIRELESS,
                now,
            ),
        };
        for org in orgs {
            // A tier switched off, or one no poller in the pool can run, is never asked about:
            // nothing will answer it again, so it must not go on showing — or holding open — a
            // failure from before (ADR-164 decision 35).
            let active = org.active_tiers();
            for tier in yagra_common::MerakiTier::ALL {
                if tier != yagra_common::MerakiTier::Inventory
                    && !(active.contains(&tier) && yagra_meraki::pool_can_run(tier, caps))
                {
                    inflight.health.set_idle(org.id, tier);
                }
            }
            let plan = schedule.plan(&org, now, caps, |lane| {
                !inflight.is_inflight(org.id, lane, now)
            });
            // What both lanes' collects share is read once, and only when one of them needs it.
            let mut watched: Option<Result<Vec<String>, yagra_meraki::NoCollect>> = None;
            let mut key: Option<Option<String>> = None;
            for work in plan.works() {
                let tier = work.tier;
                // The things below stop this collect before a job is sent, and no poller can
                // report any of them — so core counts them itself (ADR-164 decision 18), at the
                // collect's own rate rather than this loop's 15-second one.
                let cadence = Duration::from_secs(u64::from(org.tier_cadence(tier)));
                let core_failed = |schedule: &mut MerakiSchedule, why: MerakiSyncFailure| {
                    if schedule.count_core_failure(org.id, tier, cadence, now) {
                        inflight.health.set_active(org.id, tier);
                        inflight.health.record_failed(
                            org.id,
                            tier,
                            why,
                            fleet::pool_coverage::now_unix_ms(),
                        );
                    }
                };
                let device_refs = match devices.device_refs(org.id, tier).await {
                    Ok(d) if !d.is_empty() => d,
                    // No imported device is not a failure — there is nothing to ask about, and this
                    // organization is what "save the budget" was always for. For the switch-port
                    // tier it means no switch (ADR-167 decision 10), for a wireless round no access
                    // point (ADR-169 decision 3): the work is marked as having had its turn, or, never
                    // dispatched and so always the most overdue, it would be picked on every tick
                    // ahead of the work that does have something to ask.
                    Ok(_) => {
                        schedule.dispatched(org.id, &work, now);
                        inflight.health.set_idle(org.id, tier);
                        continue;
                    }
                    // A read of this core's own database that failed *is* a collect that did not
                    // happen, and nothing downstream will ever say so.
                    Err(e) => {
                        tracing::warn!(org = %org.org_id, error = %e, "meraki device refs load failed");
                        core_failed(&mut schedule, MerakiSyncFailure::Internal);
                        continue;
                    }
                };
                // Before the key is opened: an organization that watches nothing gets no collect,
                // and neither does a tick on which that could not be read (ADR-164 decision 16). An
                // empty list on the bus means "every network", so it must not be what either case
                // sends.
                if watched.is_none() {
                    let read = orgs_repo.monitored_network_ids(org.id).await;
                    if let Err(e) = &read {
                        tracing::warn!(org = %org.org_id, error = %e, "meraki watched networks load failed");
                    }
                    watched = Some(yagra_meraki::networks_to_collect(read));
                }
                let network_ids = match watched.clone().expect("read above") {
                    Ok(ids) => ids,
                    Err(why) => {
                        tracing::debug!(org = %org.org_id, ?why, "no meraki collect this tick");
                        // Watching nothing is a configuration, not a fault — decision 16 says such an
                        // organization is sent no collect, so there is nothing failing to report,
                        // and nothing will answer any of its tiers: an alert raised before must
                        // close on that (decision 35). A read that *failed* is the other thing
                        // entirely, and is counted.
                        if why == yagra_meraki::NoCollect::NothingWatched {
                            for idle in &active {
                                inflight.health.set_idle(org.id, *idle);
                            }
                        }
                        if why == yagra_meraki::NoCollect::Unreadable {
                            core_failed(&mut schedule, MerakiSyncFailure::Internal);
                        }
                        continue;
                    }
                };
                if key.is_none() {
                    key = Some(yagra_meraki::resolve_meraki_key(&creds, org.credential_id).await);
                }
                let Some(api_key) = key.clone().expect("read above") else {
                    tracing::warn!(org = %org.org_id, "meraki key unresolved; skipping");
                    // No job is sent, so no poller can report this: it is core that knows the
                    // organization's devices are not being asked about (ADR-164 decision 18).
                    core_failed(&mut schedule, MerakiSyncFailure::Credential);
                    continue;
                };
                let lane = work.lane();
                let job_id = Uuid::new_v4();
                let devices_sent = device_refs.len();
                let check = yagra_meraki::build_collect_check(
                    &org,
                    tier,
                    api_key,
                    device_refs,
                    network_ids,
                    work.slow,
                );
                // Longer than the poller may read, so a slow one has answered before the next is sent.
                let lease = check.budget() + COLLECT_LEASE_MARGIN;
                if !inflight.acquire_collect(org.id, lane, job_id, tier, lease, now) {
                    continue; // lost an acquire race
                }
                let job = PollJob::meraki_collect(job_id, check, org.tier_cadence(tier));
                // One poller by name, for an organization too large for one message (ADR-164 decision 44).
                let pick = || {
                    let mut caps = vec![yagra_bus::CAP_COLLECT_PARTS];
                    match tier {
                        MerakiTier::SwitchPorts => caps.push(yagra_bus::CAP_MERAKI_SWITCH_PORTS),
                        MerakiTier::Wireless => caps.push(yagra_bus::CAP_MERAKI_WIRELESS),
                        MerakiTier::Availability
                        | MerakiTier::Uplink
                        | MerakiTier::Traffic
                        | MerakiTier::Inventory => {}
                    }
                    coordinator.pick_poller(&meraki_pool, &caps, now)
                };
                match send_collect(bus.as_ref(), &meraki_pool, job, pick).await {
                    Ok(CollectSent::NoPoller) => {
                        inflight.complete(job_id);
                        tracing::warn!(
                            org = %org.org_id,
                            tier = tier.as_str(),
                            devices = devices_sent,
                            "no running poller can take a meraki collect sent in parts"
                        );
                        core_failed(&mut schedule, MerakiSyncFailure::NoPoller);
                    }
                    Ok(CollectSent::Whole | CollectSent::Parts(_)) => {
                        schedule.clear_core_failure(org.id, tier);
                        schedule.dispatched(org.id, &work, now);
                        inflight.health.set_active(org.id, tier);
                        metrics::counter!(
                            "yagra_meraki_collects_dispatched_total",
                            "lane" => lane.as_str()
                        )
                        .increment(1);
                        tracing::debug!(
                            org = %org.org_id,
                            tier = tier.as_str(),
                            lane = lane.as_str(),
                            "dispatched meraki collect"
                        );
                    }
                    Err(e) => {
                        // Release the lane so the next tick retries rather than waiting out the
                        // lease.
                        inflight.complete(job_id);
                        tracing::error!(
                            org = %org.org_id,
                            tier = tier.as_str(),
                            devices = devices_sent,
                            error = %e,
                            "meraki collect publish failed"
                        );
                        // No job went out, so no poller will ever report this one: core counts it,
                        // like the failures above (ADR-164 decision 36).
                        core_failed(&mut schedule, MerakiSyncFailure::Internal);
                    }
                }
            }
        }
    }
}

/// Fire due report schedules on a fixed tick, and prune old report runs hourly.
///
/// Each round: list schedules whose `next_run_at` has passed, enqueue a run for each (trigger =
/// scheduled), and advance `next_run_at` from the preset cadence. Generation is in-process in core
/// (no device I/O), so this loop only enqueues — the runner's background task does the work. Failures
/// degrade to a warn so one bad schedule never stalls the others.
async fn run_report_scheduler(
    reports: Arc<reports::ReportRunner>,
    repo: Arc<reports::ReportsRepo>,
    settings: Arc<NodeRepo>,
) {
    use chrono::Utc;
    const TICK_SECS: u64 = 60;
    // Prune ~hourly (every 60 ticks) rather than every minute.
    let mut tick: u64 = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(TICK_SECS)).await;
        tick = tick.wrapping_add(1);
        match repo.due_schedules().await {
            Ok(due) => {
                for sched in due {
                    let next = runtime::cadence::compute_next_run(
                        &runtime::cadence::Schedule {
                            frequency: sched.frequency,
                            weekdays: sched.days_of_week.clone(),
                            day_of_month: sched.day_of_month,
                            at_hour: sched.at_hour,
                            at_minute: sched.at_minute,
                            time_zone: yagra_base::wall_clock::zone_or_utc(
                                sched.time_zone.as_deref(),
                            ),
                        },
                        Utc::now(),
                    );
                    // Sent to the schedule's channels once it is generated (ADR-279).
                    let status = match reports
                        .run_for_schedule(&sched, reports::ReportRunTrigger::Scheduled, None)
                        .await
                    {
                        Ok(Some(_)) => reports::ReportScheduleStatus::Queued,
                        Ok(None) => reports::ReportScheduleStatus::MissingDefinition,
                        Err(e) => {
                            tracing::warn!(error = %e, schedule = %sched.id, "scheduled report failed to start");
                            reports::ReportScheduleStatus::Error
                        }
                    };
                    if let Err(e) = repo.mark_fired(sched.id, status, next).await {
                        tracing::warn!(error = %e, schedule = %sched.id, "failed to advance schedule");
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "report scheduler: due-query failed"),
        }
        if tick.is_multiple_of(60) {
            // Report runs have their own window (ADR-040): the artefacts are regenerable from their
            // definition, so lowering this must not be able to touch alert history. `settings` is
            // the NodeRepo purely as the app_settings reader — `repo` above is the report store.
            let secs = settings.get_retention_settings().await.report_run_secs();
            if let Err(e) = repo.prune_runs(secs).await {
                tracing::warn!(error = %e, "prune report runs failed");
            }
        }
    }
}

/// Fire due analysis schedules on a fixed tick.
///
/// The same shape as [`run_report_scheduler`] and the same cadence maths, with one difference that
/// is the whole reason it is a separate loop: **the analysis runner has admission control.**
/// `create` can refuse with `TooManyConcurrent` / `RateLimited`, which are transient. Treating a
/// refusal like a fire — stamping a status and advancing `next_run_at` — would skip the whole
/// period, so a daily 03:00 analysis that happened to collide with a busy minute would simply not
/// run that day, with a `last_status` nobody reads and an empty runs list that looks normal.
/// A refused schedule is therefore left due, and the next tick retries it a minute later.
///
/// Failures degrade to a warn so one bad schedule never stalls the others.
async fn run_analysis_scheduler(analysis: Arc<analysis::AnalysisRunner>) {
    const TICK_SECS: u64 = 60;
    let repo = analysis.repo();
    loop {
        tokio::time::sleep(Duration::from_secs(TICK_SECS)).await;
        let due = match repo.due_schedules().await {
            Ok(due) => due,
            Err(e) => {
                tracing::warn!(error = %e, "analysis scheduler: due-query failed");
                continue;
            }
        };
        for sched in due {
            // Re-validated at fire time rather than trusted as stored — the clamps are edge
            // validation, and a schedule saved before a bound moved must not keep firing outside
            // the new one.
            let params = match api::analysis::scheduled_params(&sched) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(
                        schedule = %sched.id, code = e.code(),
                        "scheduled analysis has params this build will not accept; skipping"
                    );
                    // Advance anyway: retrying an unacceptable row every minute would be a busy
                    // loop, and the status says why.
                    advance(&repo, &sched, analysis::AnalysisScheduleStatus::Error).await;
                    continue;
                }
            };
            match analysis.create(params, Some("scheduler".to_owned())).await {
                Ok(_) => advance(&repo, &sched, analysis::AnalysisScheduleStatus::Queued).await,
                Err(
                    analysis::CreateError::TooManyConcurrent(_)
                    | analysis::CreateError::RateLimited(_),
                ) => {
                    tracing::info!(
                        schedule = %sched.id,
                        "scheduled analysis deferred — the runner is at its admission limit; \
                         staying due for the next tick"
                    );
                    if let Err(e) = repo.mark_deferred(sched.id).await {
                        tracing::warn!(error = %e, schedule = %sched.id, "failed to defer schedule");
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, schedule = %sched.id, "scheduled analysis failed to start");
                    advance(&repo, &sched, analysis::AnalysisScheduleStatus::Error).await;
                }
            }
        }
    }
}

/// Stamp the outcome and move a schedule on to its next firing instant.
async fn advance(
    repo: &analysis::AnalysisRepo,
    sched: &analysis::AnalysisSchedule,
    status: analysis::AnalysisScheduleStatus,
) {
    let next = runtime::cadence::compute_next_run(
        &runtime::cadence::Schedule {
            frequency: sched.frequency,
            // Through the one rule (ADR-279 decision 10): only a weekly row names a day.
            weekdays: runtime::cadence::stored_weekdays(sched.frequency, sched.day_of_week, None),
            day_of_month: sched.day_of_month,
            at_hour: sched.at_hour,
            at_minute: sched.at_minute,
            time_zone: yagra_base::wall_clock::zone_or_utc(sched.time_zone.as_deref()),
        },
        chrono::Utc::now(),
    );
    if let Err(e) = repo.mark_fired(sched.id, status, next).await {
        tracing::warn!(error = %e, schedule = %sched.id, "failed to advance analysis schedule");
    }
}

/// Bind and serve the northbound API plus the Prometheus `/metrics` endpoint on `addr`, and
/// `/internal/*` alone on `internal_addr` when there is one (ADR-217).
async fn serve(
    state: ApiState,
    addr: &str,
    internal_addr: Option<&str>,
    metrics: PrometheusHandle,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    // MCP tool surface (ADR-028): on by default since Increment 3, so a deployment that 404s `/mcp`
    // did so by choice. Built before the router consumes `state`; the service shares the server
    // shutdown token (child) so in-flight MCP sessions drain on stop (ADR-017).
    let mcp_router = state
        .enable_mcp
        .then(|| mcp::build_router(state.clone(), shutdown.child_token()));
    // Both directions are logged, which they were not while the default was off. The absence of a
    // line used to mean "nobody turned it on"; now it would mean "this build predates the flip",
    // and an operator looking for /mcp after an upgrade cannot tell those apart from silence.
    if mcp_router.is_some() {
        tracing::info!("MCP server enabled — read-only tool surface at /mcp (ADR-028)");
    } else {
        tracing::info!("MCP server disabled by YAGRA_ENABLE_MCP — /mcp is not mounted (ADR-028)");
    }
    let mut app = api::router(state);
    if let Some(mcp_router) = mcp_router {
        app = app.nest("/mcp", mcp_router);
    }
    let app = app
        .route(
            "/metrics",
            get(move || {
                let handle = metrics.clone();
                async move { handle.render() }
            }),
        )
        // HTTP request tracing (self-observability): one span per request, exported over OTLP when
        // configured. INFO so it survives the default `info` filter; the northbound API is the
        // entry point of a request-driven trace (e.g. a "poll now" that fans out to the bus).
        .layer(
            tower_http::trace::TraceLayer::new_for_http().make_span_with(
                tower_http::trace::DefaultMakeSpan::new().level(tracing::Level::INFO),
            ),
        );
    // Turn SIGTERM/Ctrl-C into cancellation of the shared token: the background loops stop and the
    // server below leaves its accept loop, draining in-flight requests before returning (ADR-017).
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            tracing::info!("shutdown signal received — draining and stopping");
            shutdown.cancel();
        });
    }
    // Both listeners serve the same router; the edge decides which half each one answers, so the
    // route ledger stays one list (ADR-217).
    use std::future::IntoFuture as _;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "Yagra-core API listening on /api/v1 (+ /metrics)");
    let public = axum::serve(listener, api::Listener::Public.edge(app.clone()))
        .with_graceful_shutdown({
            let shutdown = shutdown.clone();
            async move { shutdown.cancelled().await }
        })
        .into_future();
    match internal_addr {
        Some(internal_addr) => {
            let listener = tokio::net::TcpListener::bind(internal_addr).await?;
            tracing::info!(addr = %internal_addr, "Yagra-core internal listener on /internal (ADR-217)");
            let internal = axum::serve(listener, api::Listener::Internal.edge(app))
                .with_graceful_shutdown(async move { shutdown.cancelled().await })
                .into_future();
            tokio::try_join!(public, internal)?;
        }
        None => {
            tracing::info!(
                "internal listener off (YAGRA_INTERNAL_ADDR empty) — /internal is not served"
            );
            public.await?;
        }
    }
    Ok(())
}

/// Connect to NATS with retry so startup ordering doesn't matter.
///
/// `YAGRA_BUS_CA_FILE` pins the bus's certificate, and core needs it for the same reason a remote
/// poller does: once the bus is TLS (ADR-065), the certificate is one Yagra minted and signed
/// itself, so it is in no container's trust store. Core reads the variable with the same
/// empty-means-unset rule the poller applies — the compose file always sets it and leaves it blank
/// on the plaintext single-node bus, so an empty string has to mean "no CA" rather than "a file
/// called nothing".
///
/// ⚠️ Core connected with **no** CA for the whole life of the remote-poller feature, which is why
/// the documented procedure told operators to add `YAGRA_BUS_CA_FILE` to core and then had core
/// ignore it. Turning TLS on would have left core unable to reach its own bus.
async fn connect_bus(url: &str) -> anyhow::Result<NatsBus> {
    const MAX_ATTEMPTS: u32 = 30;
    let ca = yagra_common::env::path("YAGRA_BUS_CA_FILE");
    yagra_common::retry::until_ready(
        yagra_common::retry::Budget {
            retries: MAX_ATTEMPTS,
            delay: Duration::from_secs(2),
        },
        |_| false,
        |e, attempt| tracing::warn!(error = %e, attempt, "NATS not ready; retrying in 2s"),
        || NatsBus::connect_opts(url, ca.as_deref()),
        tokio::time::sleep,
    )
    .await
    .map_err(|e| {
        anyhow::anyhow!(
            "NATS connect failed after {MAX_ATTEMPTS} attempts: {}",
            e.into_inner()
        )
    })
}

#[cfg(test)]
mod tests {

    /// This file's own source, for the structural assertions below.
    ///
    /// Read through [`module_source`], which removes each test-only item rather than truncating
    /// at the first one — so this file can grow a test-only declaration anywhere without quietly
    /// shortening what these tests read (ADR-089/090/091).
    fn production_source() -> String {
        crate::module_source::code("src", "main")
    }

    /// `run_live`'s body, from its signature to the closing brace at column 0.
    ///
    /// 🚨 **The floor is not decoration.** Everything below asks whether something is *absent* from
    /// this text, and an absence claim over an empty string is satisfied by nothing at all — the
    /// fifth-time failure ADR-089 named. So a caller that gets a slice which does not look like the
    /// wiring must fail here, loudly, rather than report "nothing wrong".
    fn run_live_body() -> String {
        let src = production_source();
        let from = src
            .split_once("async fn run_live(")
            .expect("run_live is declared in main.rs")
            .1;
        let body = match from.find("\n}\n") {
            Some(i) => &from[..i],
            None => from,
        };
        let lines = body.lines().count();
        assert!(
            lines >= 250,
            "run_live came back as {lines} lines — the slice is wrong, and every assertion over it \
             would pass for want of anything to check"
        );
        assert!(
            body.contains("let state = ApiState {"),
            "the slice does not contain the state it exists to build; it is not run_live's body"
        );
        body.to_owned()
    }

    /// **`run_live` wires; it does not start anything itself.**
    ///
    /// ADR-090's property. Every background task now starts inside the module that owns its
    /// subject — `passive::ipasn::start_reload`, `certs::authcallout::start`, `auth::start_sessions`,
    /// `upgrade::start`, `certs::webtls::materialize_and_renew`, `poller_logs::start`,
    /// `device_reads::start`, `tsdb::host_collector::start`, `runtime::leader::run_leader_work` — or in [`LeaderTasks`], which is the
    /// same rule for the leader-gated half. That is what makes "is this safe on every core?" a
    /// question with a written answer next to the loop, instead of a comment in the wiring.
    ///
    /// ⚠️ What this does **not** check is whether a given task is gated *correctly*. HA is off by
    /// default and the lab runs one core, so a mis-gated task is wrong only where nobody is
    /// looking. A grep over comments was considered and rejected: a noisy check gets ignored.
    ///
    /// The needles are assembled at runtime — literals would match this test's own source if the
    /// test tail ever stopped being cut.
    #[test]
    fn run_live_starts_no_task_of_its_own() {
        let body = run_live_body();
        for needle in [
            format!("tokio::{}", "spawn"),
            format!("spawn_{}(", "cancellable"),
        ] {
            assert_eq!(
                body.matches(needle.as_str()).count(),
                0,
                "run_live starts a task with `{needle}`; it belongs in the module that owns the \
                 subject, or in LeaderTasks if it is leader-gated (ADR-090)"
            );
        }
    }

    use std::sync::Arc;
    use yagra_base::pgtest;

    fn topology_stores(pool: &sqlx::PgPool) -> super::TopologyStores {
        super::TopologyStores {
            repo: Arc::new(pgtest::repo(pool.clone())),
            l3: Arc::new(crate::topology::l3::L3Repo::new(pool.clone())),
            neighbors: Arc::new(yagra_base::neighbors::NeighborRepo::new(pool.clone())),
            routing: Arc::new(crate::topology::l3_routing::RoutingRepo::new(pool.clone())),
            links: Arc::new(crate::topology::topology_links::TopoLinkRepo::new(
                pool.clone(),
            )),
            overrides: Arc::new(crate::topology::link_overrides::LinkOverrideRepo::new(
                pool.clone(),
            )),
            meraki_inventory: Arc::new(yagra_meraki::inventory::MerakiInventoryRepo::new(
                pool.clone(),
            )),
        }
    }

    /// Two nodes, a stored link between them last seen an hour ago — the state of every link after
    /// an hour in which no observation moved — and no observation that would derive it again.
    async fn an_hour_old_link(pool: &sqlx::PgPool) -> (uuid::Uuid, uuid::Uuid) {
        let a = pgtest::node(pool, "a", 1, None).await;
        let b = pgtest::node(pool, "b", 2, None).await;
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        sqlx::query(
            "INSERT INTO node_links (link_key, a_node, b_node, sources, first_seen, last_seen) \
             VALUES ($1, $2, $3, '{manual}', now() - interval '1 day', now() - interval '1 hour')",
        )
        .bind(format!("v1|n:{lo}|n:{hi}"))
        .bind(lo)
        .bind(hi)
        .execute(pool)
        .await
        .unwrap();
        (a, b)
    }

    async fn rename(pool: &sqlx::PgPool, from: &str, to: &str) {
        sqlx::query(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .execute(pool)
            .await
            .unwrap();
    }

    /// A failed inventory read used to be read as an empty fleet: the cycle derived nothing,
    /// "refreshed" nothing, and the prune right after it deleted every link older than fifteen
    /// minutes — which, with inputs that move hourly, is every link (ADR-158 B3).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_failed_inventory_read_neither_writes_nor_prunes_the_graph(pool: sqlx::PgPool) {
        an_hour_old_link(&pool).await;
        rename(&pool, "nodes", "nodes_unreadable").await;

        let outcome = super::derive_cycle(&topology_stores(&pool)).await;

        assert_eq!(outcome, super::DeriveCycle::Incomplete);
        assert_eq!(pgtest::rows(&pool, "node_links").await, 1);
        assert_eq!(pgtest::rows(&pool, "topology_derivation").await, 0);
    }

    /// A failed override read used to run the cycle without the operator's decisions: a pinned
    /// link was not re-emitted and was pruned, and a hidden one was written back onto the map. The
    /// cycle is now skipped and not remembered, so the next tick tries again.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_failed_override_read_is_not_remembered_and_prunes_nothing(pool: sqlx::PgPool) {
        let (a, b) = an_hour_old_link(&pool).await;
        crate::topology::link_overrides::LinkOverrideRepo::new(pool.clone())
            .upsert(
                a.into(),
                b.into(),
                yagra_common::LinkOverrideAction::Pin,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        rename(&pool, "link_overrides", "link_overrides_unreadable").await;

        let outcome = super::derive_cycle(&topology_stores(&pool)).await;

        assert_eq!(outcome, super::DeriveCycle::Incomplete);
        assert_eq!(
            pgtest::rows(&pool, "node_links").await,
            1,
            "the pinned link survived"
        );

        // Readable again: the pin is re-emitted, refreshed, and kept.
        rename(&pool, "link_overrides_unreadable", "link_overrides").await;
        let outcome = super::derive_cycle(&topology_stores(&pool)).await;
        assert_eq!(outcome, super::DeriveCycle::Derived { links: 1 });
        let fresh: bool =
            sqlx::query_scalar("SELECT last_seen > now() - interval '1 minute' FROM node_links")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(fresh);
    }

    /// The Meraki device MACs are an input like the others: unreadable, the cycle neither writes
    /// nor prunes, or every link matched by a listed MAC would be deleted (ADR-191 decision 26).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_failed_meraki_mac_read_neither_writes_nor_prunes_the_graph(pool: sqlx::PgPool) {
        an_hour_old_link(&pool).await;
        rename(&pool, "meraki_inventory", "meraki_inventory_unreadable").await;

        let outcome = super::derive_cycle(&topology_stores(&pool)).await;

        assert_eq!(outcome, super::DeriveCycle::Incomplete);
        assert_eq!(pgtest::rows(&pool, "node_links").await, 1);
        assert_eq!(pgtest::rows(&pool, "topology_derivation").await, 0);
    }

    /// The cycle that can read everything still prunes what nothing derives any more — the half
    /// that keeps the two refusals above from being "never prune".
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_whole_cycle_derives_and_prunes(pool: sqlx::PgPool) {
        an_hour_old_link(&pool).await;

        let outcome = super::derive_cycle(&topology_stores(&pool)).await;

        assert_eq!(outcome, super::DeriveCycle::Derived { links: 0 });
        assert_eq!(pgtest::rows(&pool, "node_links").await, 0);
        assert_eq!(pgtest::rows(&pool, "topology_derivation").await, 1);
    }
}
