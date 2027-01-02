// SPDX-License-Identifier: AGPL-3.0-only
//! Shared test fixtures for the API modules.
//!
//! Skeleton-mode [`ApiState`] builders, so each domain module's tests (and the cross-cutting
//! [`super::extract`] / [`super::route_table`] ones) construct state the same way instead of each
//! repeating the ~20-field literal. Compiled only under `cfg(test)`.

use super::ApiState;
use crate::tsdb::sink::InMemorySink;
use crate::tsdb::store::MetricStore;
use std::sync::Arc;
use yagra_auth::auth::{LoginThrottle, SessionStore};
use yagra_base::repo::StaticNodeList;

/// Skeleton-mode state with `public_dashboard` set as given and no write side.
///
/// ⚠️ `public_dashboard = true` builds the **unrestricted** surface
/// ([`crate::api::public_access::PublicAccess::skeleton_open`]), not a board-derived one. That keeps the
/// twenty "…is closed even on a public dashboard" tests measuring what they were written to
/// measure — that a *write* guard stays shut when reads are open — without each of them having to
/// compose a board carrying the widget that happens to read the route under test.
///
/// 🚨 So a test built from this fixture proves **nothing** about ADR-123's allow-list. That the
/// anonymous surface is limited to the public board's routes is tested where the derivation lives
/// (`public_access.rs`) and end-to-end in `api/public_dashboard.rs`; a passing test here means
/// "closed even when everything readable is open", which is the stronger claim for a write and no
/// claim at all for a read.
fn base(store: Arc<dyn MetricStore>, public_dashboard: bool) -> ApiState {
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
        public_access: crate::api::public_access::handle(if public_dashboard {
            crate::api::public_access::PublicAccess::skeleton_open()
        } else {
            crate::api::public_access::PublicAccess::closed()
        }),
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
        // No Prometheus recorder is installed in the test binary, so the support bundle records
        // the scrape as an omission rather than carrying one.
        metrics: None,
        started: std::time::SystemTime::now(),
        poller_logs: None,
        device_reads: None,
    }
}

/// Public-dashboard state: read endpoints are open, so a test can exercise a route without
/// minting a token first.
pub(crate) fn public_state() -> ApiState {
    base(Arc::new(InMemorySink::default()), true)
}

/// Auth-required state: every endpoint, including reads, needs a valid session. Mint a token off
/// `state.sessions` for the role under test.
pub(crate) fn private_state() -> ApiState {
    base(Arc::new(InMemorySink::default()), false)
}

/// A saved public board carrying exactly `types`, in the v2 layout shape the WebUI writes.
///
/// Only `type` is read out of a layout by [`crate::api::public_access::derive`], so the widgets carry
/// nothing else. Shared with `public_access.rs`’s own tests rather than written twice — the two
/// would drift on the layout shape, which is the one thing the derivation actually parses.
pub(crate) fn public_board(types: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "version": 2,
        "boards": [{
            "id": "b1",
            "name": "Public",
            "widgets": types.iter().enumerate()
                .map(|(i, t)| serde_json::json!({ "instanceId": format!("w{i}"), "type": t }))
                .collect::<Vec<_>>(),
        }],
    })
}

/// Skeleton state whose anonymous surface is **derived from a board** carrying `types`.
///
/// 🚨 The other half of [`public_state`], and the half that was missing. `public_state` builds
/// the *unrestricted* surface, so every router-level "an anonymous caller reaches this" test in
/// this crate has been measuring `skeleton_open`, never [`crate::api::public_access::derive`] — and
/// the derivation is where ADR-123 actually lives. A parameterized route was closed to every
/// anonymous visitor for the whole of increment 1 with all of those tests green, because none of
/// them went through the code that builds the allow-list.
///
/// Drive the real router with this: what a `MatchedPath` is spelled like is a fact about axum,
/// and a test that asserts it directly is a second copy of that belief rather than a check on it.
pub(crate) fn public_board_state(types: &[&str]) -> ApiState {
    let st = base(Arc::new(InMemorySink::default()), true);
    crate::api::public_access::store(
        &st.public_access,
        crate::api::public_access::PublicAccess::derive(true, Some(&public_board(types))),
    );
    st
}

// ── Live mode: the write side, over a real PostgreSQL (ADR-115) ─────────────────────────────────

/// Live-mode state over the database the test harness handed us — the half [`base`] leaves out.
///
/// [`public_state`] and [`private_state`] are *skeleton* mode: `admin` is `None`, so the 193
/// handlers that take [`super::extract::Admin`] answer `503` and their bodies never run. Measured
/// on 2026-09-01, that left the whole `api/` suite asserting refusals — 401 ninety-six times, 503
/// sixty-nine, 403 forty-nine — against **no** `201` and **no** `202` anywhere, while the handlers
/// return twenty-nine and nine of them. This builds the other half, so a write can be *accepted*.
///
/// ## What is faked — and this is the whole list
///
/// Six handles cannot come from a pool. They are named here rather than left to be discovered,
/// because the compiler cannot tell a field wired differently from production from one wired the
/// same: it only insists every field is named, since [`super::AdminState`] has no `Default`.
///
/// | handle | stand-in | what a test therefore may not conclude |
/// |---|---|---|
/// | the bus | `InMemoryBus` | a published job reaches no poller; "poll now" means "the job was built" |
/// | the TSDB | [`InMemorySink`] | a metric read answers *empty*, not *wrong* — never read one as a fact |
/// | Redis | `VolatileStore::disabled` | the liveness mirror is a no-op; PostgreSQL still holds the durable copy |
/// | the KEK | `StaticKeyProvider::single` | a sealed value round-trips inside this test and nowhere else |
/// | the notifier | `Notifier::with_default(None)` | nothing is delivered — see below |
/// | the Meraki Dashboard | [`EmptyDashboard`] | a key sees no organizations and every organization holds no devices; what a sync *finds* is `meraki/sync.rs`'s to test, and onboarding brings its own through [`live_state_with_dashboard`] |
///
/// 🚨 **The notifier is never `Notifier::from_env()`.** That reader takes `YAGRA_WEBHOOK_URL` and
/// `YAGRA_SMTP_*` from the process environment, so a developer who happens to have one exported
/// would make these tests deliver a real webhook or a real mail. `with_default(None)` has no route
/// at all and therefore cannot. Everything else here is the production type over `pool`.
///
/// ## Seeded like boot, minus the demo nodes
///
/// `run_live` seeds four things before it serves. This does three of them, in the same order:
/// built-in profiles, `app_settings`, and the MIB catalogue. It deliberately skips
/// `seed_demo_nodes_if_empty` — that one inserts three nodes, and a fixture starting with three
/// nodes cannot express "the inventory is empty", which is where most of these tests begin.
///
/// ## What it does not start
///
/// No background task. Every constructor below spawns nothing (`forward::prepare` hands back a
/// runner that is dropped here, the coordinator sweeps only when told), so a test is
/// deterministic. The handlers that *do* spawn — report generation, analysis jobs, discovery
/// sweeps — are still asynchronous: assert the accepted `202` and the row that records it, not the
/// outcome.
pub(crate) async fn live_state(pool: sqlx::PgPool) -> ApiState {
    live_state_with(pool, None, None, None, Vec::new(), None, None).await
}

/// [`live_state`], talking to a Meraki Dashboard the test supplies instead of [`EmptyDashboard`].
///
/// For the onboarding endpoints, whose subject *is* what the Dashboard answers: which
/// organizations a key can see, and which key it was handed (ADR-164 Inc.6). An empty Dashboard
/// can show that a request was accepted, never that a saved key was the one that was used.
pub(crate) async fn live_state_with_dashboard(
    pool: sqlx::PgPool,
    dashboard: Arc<dyn yagra_meraki::sync::MerakiDirectory>,
) -> ApiState {
    live_state_with(pool, None, None, Some(dashboard), Vec::new(), None, None).await
}

/// [`live_state`], talking to a cloud service the test supplies (ADR-299).
pub(crate) async fn live_state_with_cloud(
    pool: sqlx::PgPool,
    service: Arc<dyn yagra_cloud::sync::CloudDirectory>,
) -> ApiState {
    live_state_with(pool, None, None, None, Vec::new(), None, Some(service)).await
}

/// The cloud service every other live fixture talks to: it cannot be reached. Never the real one,
/// for [`EmptyDashboard`]'s reason.
struct NoCloud;

#[async_trait::async_trait]
impl yagra_cloud::sync::CloudDirectory for NoCloud {
    async fn organizations(
        &self,
        _: yagra_common::cloud::CloudProvider,
        _: &str,
        _: &str,
    ) -> Result<Vec<yagra_transport::CloudOrgInfo>, yagra_transport::CloudFetchError> {
        Err(yagra_transport::CloudFetchError::Network)
    }
    async fn organization(
        &self,
        _: yagra_common::cloud::CloudProvider,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<yagra_transport::CloudOrgInfo, yagra_transport::CloudFetchError> {
        Err(yagra_transport::CloudFetchError::Network)
    }
    async fn inventory(
        &self,
        _: &yagra_cloud::CloudOrg,
        _: &str,
    ) -> Result<yagra_transport::CloudInventory, yagra_transport::CloudFetchError> {
        Err(yagra_transport::CloudFetchError::Network)
    }
    async fn usage(
        &self,
        _: &yagra_cloud::CloudOrg,
        _: &str,
    ) -> Result<yagra_transport::CloudUsage, yagra_transport::CloudFetchError> {
        Err(yagra_transport::CloudFetchError::Network)
    }
    async fn shapes(
        &self,
        _: &yagra_cloud::CloudOrg,
        _: &str,
    ) -> Result<Vec<yagra_transport::ReadShape>, yagra_transport::CloudFetchError> {
        Err(yagra_transport::CloudFetchError::Network)
    }
}

/// The Meraki Dashboard the live fixture talks to: reachable, and empty.
///
/// 🚨 Never the real `DashboardApi`. A test that pressed "Sync now" would otherwise send a request
/// to `api.meraki.com` from whatever machine runs the suite. It answers a *complete* empty listing
/// rather than an error so the endpoint's accepted path is reachable; it therefore says nothing
/// about what a sync does with devices, which `meraki/sync.rs` tests against its own fake.
pub(crate) struct EmptyDashboard;

#[async_trait::async_trait]
impl yagra_meraki::sync::MerakiDirectory for EmptyDashboard {
    /// No organizations either: a key this Dashboard accepts, that can see nothing.
    async fn organizations(
        &self,
        _base_url: &str,
        _api_key: &str,
    ) -> Result<Vec<yagra_transport::MerakiOrgInfo>, yagra_transport::TransportError> {
        Ok(Vec::new())
    }

    async fn inventory(
        &self,
        _org: &yagra_meraki::MerakiOrg,
        _api_key: &str,
    ) -> Result<yagra_transport::MerakiInventory, yagra_transport::MerakiFetchError> {
        Ok(yagra_transport::MerakiInventory::default())
    }

    async fn ha_roles(
        &self,
        _org: &yagra_meraki::MerakiOrg,
        _api_key: &str,
    ) -> Result<Vec<(String, Option<yagra_common::MerakiHaRole>)>, yagra_transport::MerakiFetchError>
    {
        Ok(Vec::new())
    }

    /// Never asked: the listing holds no MX, so there is no network to read.
    async fn network_lans(
        &self,
        _org: &yagra_meraki::MerakiOrg,
        _api_key: &str,
        _network_ids: &[String],
        _budget: std::time::Duration,
        _rps: f64,
    ) -> Result<Vec<(String, yagra_transport::MerakiNetworkLan)>, yagra_transport::MerakiFetchError>
    {
        Ok(Vec::new())
    }

    /// Never asked: no MX of this fixture is a node.
    async fn device_neighbors(
        &self,
        _org: &yagra_meraki::MerakiOrg,
        _api_key: &str,
        _serials: &[String],
        _budget: std::time::Duration,
        _rps: f64,
    ) -> Result<
        Vec<(String, yagra_transport::MerakiDeviceNeighbors)>,
        yagra_transport::MerakiFetchError,
    > {
        Ok(Vec::new())
    }
}

/// [`live_state`], with a hand-off directory the upgrade and relocation mechanisms can use.
///
/// Its own entry point for the same reason [`live_state_with_env_community`] is: production reads
/// `YAGRA_UPGRADE_DIR` from the **process** environment, so a test cannot set it without setting
/// it for every test running beside it. Without this, `live_state`'s `UpgradeRepo` has no
/// directory, every write to those two mechanisms answers 503 `upgrade_unsupported`, and a suite
/// made only of refusals is exactly what `guards.rs` exists to stop (ADR-115/ADR-121).
pub(crate) async fn live_state_with_upgrade_dir(
    pool: sqlx::PgPool,
    dir: std::path::PathBuf,
) -> ApiState {
    live_state_with(pool, None, Some(dir), None, Vec::new(), None, None).await
}

/// The updater refuses the run `accepted` names, so this core is not recreated and no booting core
/// settles it. Its fleet-wide window has to be closed from here: until it is, nothing is judged.
pub(crate) async fn a_refused_run_gives_monitoring_back(
    st: &ApiState,
    dir: &std::path::Path,
    accepted: &serde_json::Value,
) {
    let run = accepted["id"].as_str().expect("a run id");
    let admin = st.admin.as_ref().expect("live state has an AdminState");
    let open = || async {
        let windows = admin.maintenance.active_windows().await;
        let windows = windows.expect("the open windows");
        windows
            .iter()
            .any(|w| w.0 == crate::alerts::maintenance::WindowScope::System)
    };
    assert!(open().await, "the change opened no window");
    let now = super::util::now_unix_s();
    std::fs::write(
        dir.join("status.json"),
        format!(
            r#"{{"id":"{run}","command":"bus","target":null,"state":"rejected","step":"request","message":"refused","started_at":{now},"finished_at":{now},"requested_by":"u"}}"#
        ),
    )
    .expect("write the status");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while open().await {
        assert!(
            std::time::Instant::now() < deadline,
            "a refused run left the fleet-wide window open"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let _ = std::fs::remove_file(dir.join("request"));
}

/// [`live_state`], with the deployment-wide SNMP community the scheduler falls back to.
///
/// Its own entry point rather than a parameter on `live_state` so no existing call site changes,
/// and because there is exactly one question it answers: **`YAGRA_SNMP_COMMUNITY` is read from the
/// process environment in production**, so a test cannot set it without setting it for every test
/// running beside it. Threading it through the fixture is what makes the fallback branch reachable
/// from a test at all — before this, `env_community` was hardcoded `None` here, and every
/// API- and MCP-level test of "is SNMP configured for this node?" was silently answering the
/// credential-only half of the rule (ADR-119).
pub(crate) async fn live_state_with_env_community(
    pool: sqlx::PgPool,
    env_community: Option<String>,
) -> ApiState {
    live_state_with(pool, env_community, None, None, Vec::new(), None, None).await
}

/// [`live_state`], reporting an env default notification route made of `kinds` (ADR-200 Inc.28).
///
/// Its own entry point for the same reason as the two above: production reads the route from
/// `YAGRA_WEBHOOK_URL` / `YAGRA_SMTP_*` in the **process** environment. Only the reported kinds
/// change; the notifier still has no route, so nothing is delivered.
pub(crate) async fn live_state_with_default_route(
    pool: sqlx::PgPool,
    kinds: Vec<crate::alerts::notify::DefaultRouteKind>,
) -> ApiState {
    live_state_with(pool, None, None, None, kinds, None, None).await
}

/// The relay route a live test state answers for every node: through one poller that carries it.
pub(crate) struct EveryNodeHasAPoller;

impl crate::oxidized::relay::Routes for EveryNodeHasAPoller {
    fn route(&self, _node: uuid::Uuid) -> crate::oxidized::relay::Route {
        crate::oxidized::relay::Route::Via("poller-1".to_owned())
    }
}

/// [`live_state`], with a bundled oxidized the test describes (ADR-210 stage 3).
///
/// Its own entry point so the source token's directory is the test's own: production reads it
/// from `YAGRA_OXIDIZED_HOME` in the process environment. The client points wherever the test
/// says; a test that never reaches oxidized can point it at a closed port.
pub(crate) async fn live_state_with_oxidized(
    pool: sqlx::PgPool,
    oxidized: Arc<super::config_backup::OxidizedHandle>,
) -> ApiState {
    live_state_with(pool, None, None, None, Vec::new(), Some(oxidized), None).await
}

/// The one live-mode builder the entry points above are shells over.
///
/// The first two options exist because production reads them from the **process** environment,
/// which a test cannot set for itself alone — see the doc comments above. The third replaces a
/// stand-in with the test's own; `None` is [`EmptyDashboard`], never the real API.
async fn live_state_with(
    pool: sqlx::PgPool,
    env_community: Option<String>,
    upgrade_dir: Option<std::path::PathBuf>,
    dashboard: Option<Arc<dyn yagra_meraki::sync::MerakiDirectory>>,
    notify_default_route: Vec<crate::alerts::notify::DefaultRouteKind>,
    oxidized: Option<Arc<super::config_backup::OxidizedHandle>>,
    cloud: Option<Arc<dyn yagra_cloud::sync::CloudDirectory>>,
) -> ApiState {
    use crate::alerts::Notifier;
    use crate::fleet::volatile::VolatileStore;
    use yagra_base::secrets::CredentialStore;

    let kek: yagra_base::secrets::Kek =
        Arc::new(yagra_secrets::StaticKeyProvider::single([7u8; 32]));
    // Erased once, here, so no call site below has to rely on a coercion firing in an inferred
    // position. The three trait objects are the same bus.
    let bus = Arc::new(yagra_bus::InMemoryBus::new(64));
    let sync_bus: Arc<dyn yagra_bus::SyncBus> = bus.clone();
    let discovery_bus: Arc<dyn yagra_bus::DiscoveryBus> = bus.clone();
    let upgrade_bus: Arc<dyn yagra_bus::UpgradeBus> = bus;
    let store: Arc<dyn MetricStore> = Arc::new(InMemorySink::default());
    let repo = Arc::new(yagra_base::repo::NodeRepo::from_pool(pool.clone()));

    // Boot's seeding, in boot's order. Demo nodes excluded — see the doc above.
    repo.seed_builtin_profiles().await.expect("seed profiles");
    repo.seed_app_settings(
        yagra_base::repo::DEFAULT_POLL_INTERVAL_SECS,
        crate::passive::flowstore::DEFAULT_FLOW_RETENTION_DAYS,
    )
    .await
    .expect("seed settings");
    let mib = Arc::new(crate::discover::mib::MibRepo::new(pool.clone()));
    mib.seed_builtin().await.expect("seed mib");

    let alerts = Arc::new(crate::alerts::new_manager());
    let history = Arc::new(crate::alerts::history::AlertHistoryStore::new(pool.clone()));
    let group_repo = Arc::new(yagra_base::groups::GroupRepo::new(pool.clone()));
    let events_repo = Arc::new(crate::events::EventRepo::new(pool.clone()));
    let poller_repo = Arc::new(crate::fleet::pollers::PollerRepo::new(pool.clone()));
    let l3_repo = Arc::new(crate::topology::l3::L3Repo::new(pool.clone()));
    let topo_link_repo = Arc::new(crate::topology::topology_links::TopoLinkRepo::new(
        pool.clone(),
    ));
    let scheduler_stats = Arc::new(crate::scheduler::SchedulerStats::default());
    let classifier = Arc::new(crate::discover::classification::Classifier::empty());
    let creds = Arc::new(CredentialStore::new(pool.clone(), kek.clone()));
    let collection = Arc::new(crate::discover::collection::CollectionRepo::new(
        pool.clone(),
    ));
    let url_checks = Arc::new(crate::monitors::url_check::UrlCheckRepo::new(pool.clone()));
    let dns_checks = Arc::new(crate::monitors::dns_check::DnsCheckRepo::new(pool.clone()));
    let meraki_devices = Arc::new(yagra_meraki::MerakiDeviceRepo::new(pool.clone()));
    let cloud_devices = Arc::new(yagra_cloud::devices::CloudDeviceRepo::new(pool.clone()));
    let org_collected = crate::inventory::org_collected::OrgCollected::new(
        meraki_devices.clone(),
        cloud_devices.clone(),
    );
    let meraki_orgs = Arc::new(yagra_meraki::MerakiOrgRepo::new(pool.clone()));
    let meraki_inventory = Arc::new(yagra_meraki::inventory::MerakiInventoryRepo::new(
        pool.clone(),
    ));
    let meraki_import = Arc::new(yagra_meraki::import::ImportResolver::new(
        group_repo.clone(),
        repo.clone(),
    ));
    let meraki_sync = Arc::new(yagra_meraki::sync::MerakiSync::new(
        meraki_orgs.clone(),
        meraki_inventory.clone(),
        creds.clone(),
        dashboard.unwrap_or_else(|| Arc::new(EmptyDashboard)),
        Arc::new(yagra_meraki::MerakiInflight::new()),
        meraki_import.clone(),
        Arc::new(yagra_base::neighbors::NeighborRepo::new(pool.clone())),
    ));
    let cloud_orgs = Arc::new(yagra_cloud::CloudOrgRepo::new(pool.clone()));
    let cloud_inventory = Arc::new(yagra_cloud::inventory::CloudInventoryRepo::new(
        pool.clone(),
    ));
    let cloud_sync = Arc::new(yagra_cloud::sync::CloudSync::new(
        cloud_orgs.clone(),
        cloud_inventory.clone(),
        creds.clone(),
        cloud.unwrap_or_else(|| Arc::new(NoCloud)),
        Arc::new(yagra_cloud::import::CloudImporter::new(
            pool.clone(),
            group_repo.clone(),
            repo.clone(),
        )),
        Arc::default(),
    ));
    let reports_repo = Arc::new(crate::reports::ReportsRepo::new(pool.clone()));
    let audit_repo = Arc::new(yagra_auth::audit::AuditRepo::new(pool.clone()));
    let forward_store = Arc::new(crate::passive::forward_store::ForwardStore::new(
        pool.clone(),
        kek.clone(),
    ));
    let llm_repo = Arc::new(crate::rca::store::RcaRepo::new(pool.clone(), kek.clone()));

    // The engine's two writer channels are `None`. Their readers are leader-only background tasks
    // in `run_live`, and starting them here would make a test concurrent with itself — so an event
    // that matches a rule is matched but not persisted. The events tests target rule and source
    // CRUD, which reach `EventRepo` directly.
    let event_engine = Arc::new(crate::events::EventEngine::new(
        events_repo.clone(),
        alerts.clone(),
        Arc::new(crate::alerts::sink::RecordingSink::new(
            history.clone(),
            Arc::new(Notifier::with_default(None)),
            "a test event alert",
        )),
        None,
        None,
    ));

    let analysis = Arc::new(crate::analysis::AnalysisRunner::new(
        Arc::new(crate::analysis::AnalysisRepo::new(pool.clone())),
        crate::analysis::AnalysisStores {
            store: store.clone(),
            nodes: repo.clone(),
            groups: group_repo.clone(),
            events: events_repo.clone(),
            logs: None,
            flows: None,
            ipasn: crate::passive::ipasn::empty_handle(),
            links: topo_link_repo.clone(),
        },
    ));

    let admin = Arc::new(super::AdminState {
        config_backup: Arc::new(yagra_base::config_backup::ConfigBackupRepo::new(
            pool.clone(),
        )),
        config_rules: Arc::new(yagra_base::config_rule::ConfigRuleRepo::new(pool.clone())),
        config_saves: Arc::new(yagra_base::config_save::ConfigSaveRepo::new(pool.clone())),
        config_unsaved: Arc::default(),
        // No oxidized unless the test hands one in (`live_state_with_oxidized`): its routes answer
        // 503 otherwise.
        oxidized,
        config_remote: Arc::new(yagra_base::config_remote::RemoteRepo::new(pool.clone())),
        // Every node goes through one poller: what a deployment whose pollers all carry the
        // relay answers (ADR-210 stage 5). The coordinator below has no live poller at all.
        config_relay: crate::oxidized::relay::Relay::new(Arc::new(EveryNodeHasAPoller)),
        repo: repo.clone(),
        creds: creds.clone(),
        users: Arc::new(yagra_auth::auth::UserStore::new(pool.clone())),
        thresholds: Arc::new(crate::alerts::thresholds::ThresholdStore::new(pool.clone())),
        collection: collection.clone(),
        notifications: Arc::new(crate::alerts::notifications::NotificationRepo::new(
            pool.clone(),
            kek.clone(),
        )),
        deliveries: Arc::new(crate::alerts::notification_log::DeliveryLogRepo::new(
            pool.clone(),
        )),
        delivery_hours: Arc::new(crate::alerts::delivery_hours::DeliveryHoursRepo::new(
            pool.clone(),
        )),
        notify_default_route,
        mib,
        discovery: Arc::new(crate::discover::discovery::DiscoveryRunner::new(
            discovery_bus,
            classifier.clone(),
        )),
        maintenance: Arc::new(crate::alerts::maintenance::MaintenanceRepo::new(
            pool.clone(),
        )),
        classification: Arc::new(crate::discover::classification::ClassificationRepo::new(
            pool.clone(),
        )),
        classifier,
        groups: group_repo.clone(),
        audit: audit_repo.clone(),
        dashboards: Arc::new(crate::account::dashboard::DashboardRepo::new(pool.clone())),
        shared_dashboard: Arc::new(crate::account::dashboard::SharedDashboardRepo::new(
            pool.clone(),
        )),
        public_dashboard: Arc::new(crate::account::dashboard::PublicDashboardRepo::new(
            pool.clone(),
        )),
        prefs: Arc::new(crate::account::preferences::UserPrefsRepo::new(
            pool.clone(),
        )),
        pins: Arc::new(crate::inventory::pins::UserPinsRepo::new(pool.clone())),
        scheduler_stats: scheduler_stats.clone(),
        dispatcher: Arc::new(crate::scheduler::PollDispatcher::new(
            crate::scheduler::PollDispatcherStores {
                bus: sync_bus.clone(),
                creds,
                collection,
                url_checks: url_checks.clone(),
                dns_checks: dns_checks.clone(),
                org_collected: org_collected.clone(),
                wireless: Arc::new(crate::topology::wireless::WirelessRepo::new(pool.clone())),
                settings: repo.clone(),
                l3: l3_repo.clone(),
                env_community,
                interval_secs: yagra_base::repo::DEFAULT_POLL_INTERVAL_SECS,
            },
        )),
        analysis: analysis.clone(),
        reports: Arc::new(crate::reports::ReportRunner::new(
            reports_repo.clone(),
            store.clone(),
            repo.clone(),
            alerts.clone(),
            history.clone(),
            // The same store the `notifications` handle above reads. A test that names a channel
            // in a schedule creates it itself, so nothing here can reach a real webhook unless a
            // test writes its URL.
            Arc::new(crate::alerts::notifications::NotificationRepo::new(
                pool.clone(),
                kek.clone(),
            )),
        )),
        reports_repo,
        url_checks,
        dns_checks,
        neighbors: Arc::new(yagra_base::neighbors::NeighborRepo::new(pool.clone())),
        l3: l3_repo,
        vlans: Arc::new(crate::topology::vlans::VlanRepo::new(pool.clone())),
        routing: Arc::new(crate::topology::l3_routing::RoutingRepo::new(pool.clone())),
        arp: Arc::new(crate::discover::arp::ArpRepo::new(pool.clone())),
        locations: Arc::new(crate::discover::fdb::EndpointLocationRepo::new(
            pool.clone(),
        )),
        discovered: Arc::new(crate::discover::arp::DiscoveredRepo::new(pool.clone())),
        wireless: Arc::new(crate::topology::wireless::WirelessRepo::new(pool.clone())),
        topology_links: topo_link_repo,
        link_overrides: Arc::new(crate::topology::link_overrides::LinkOverrideRepo::new(
            pool.clone(),
        )),
        meraki_orgs,
        meraki_inventory,
        meraki_import,
        meraki_sync,
        cloud_orgs,
        cloud_inventory,
        cloud_sync,
        cloud_devices,
        netbox: Arc::new(yagra_netbox::NetboxRepo::new(pool.clone())),
        census: Arc::new(yagra_census::CensusRepo::new(pool.clone())),
        meraki_devices,
        org_collected,
        fleet_watch_inputs: Default::default(),
        events: events_repo,
        coordinator: Arc::new(crate::fleet::coordinator::Coordinator::new(
            sync_bus,
            Arc::new(VolatileStore::disabled()),
            Some(poller_repo.clone()),
            scheduler_stats,
            Some(store.clone()),
        )),
        pollers: poller_repo,
        api_tokens: Arc::new(yagra_auth::apitokens::ApiTokenStore::new(
            pool.clone(),
            crate::config::DEFAULT_PAT_OIDC_IDLE_DAYS,
        )),
        forward: forward_store.clone(),
        // The runner half is dropped on purpose: nothing here delivers, which is the point.
        forward_handle: crate::passive::forward::prepare(forward_store).0,
        llm: llm_repo.clone(),
        config_bundle: Arc::new(crate::config_bundle::ConfigBundleRepo::new(pool.clone())),
        support: Arc::new(yagra_ops::support_bundle::SupportRepo::new(pool.clone())),
        support_files: yagra_ops::support_files::SupportFiles::default(),
        // Point at nothing: a test that sends brings its own, never the real ones.
        support_sender: Arc::new(yagra_ops::support_requests::SupportSender::new(
            yagra_ops::support_requests::SupportRequestRepo::new(pool.clone(), kek.clone()),
            yagra_ops::support_send::Intake::at("http://127.0.0.1:9"),
            yagra_ops::support_github::Github::at("http://127.0.0.1:9", "http://127.0.0.1:9"),
            true,
            false,
        )),
    });

    ApiState {
        store,
        logs: None,
        flows: None,
        ipasn: crate::passive::ipasn::empty_handle(),
        nodes: repo.clone(),
        alerts: alerts.clone(),
        host_sample: Arc::new(std::sync::Mutex::new(None)),
        admin: Some(admin),
        sessions: Arc::new(SessionStore::new()),
        login_throttle: Arc::new(LoginThrottle::new()),
        history: Some(history),
        event_engine: Some(event_engine),
        // Closed: `live_state` exists to test writes being *accepted* (ADR-115), and anonymous
        // access has nothing to do with that. A test that wants the public surface builds it with
        // `public_access::store` after the fact, so the board it derives from is explicit.
        public_access: crate::api::public_access::handle(
            crate::api::public_access::PublicAccess::closed(),
        ),
        is_leader: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        ldap: Some(Arc::new(yagra_auth::ldap::LdapRepo::new(
            pool.clone(),
            kek.clone(),
        ))),
        oidc: Some(Arc::new(yagra_auth::oidc::OidcRepo::new(
            pool.clone(),
            kek.clone(),
        ))),
        oidc_flight: Arc::new(yagra_auth::oidc::OidcFlight::new()),
        enable_mcp: false,
        rca: Some(Arc::new(crate::rca::orchestrator::RcaOrchestrator::new(
            llm_repo, repo, alerts, analysis, audit_repo, group_repo,
        ))),
        webtls: Some(crate::certs::webtls::open(pool.clone(), kek.clone())),
        bus_tls: Some(crate::certs::bus_cert::open(pool.clone(), kek)),
        // With a directory this is a real hand-off volume a write can be accepted into; without
        // one it is `open`'s environment read, which in the test binary means no mechanism at all.
        upgrade: Some(match upgrade_dir {
            Some(dir) => Arc::new(yagra_ops::upgrade::UpgradeRepo::new(
                pool,
                Some(dir),
                yagra_ops::upgrade::DEFAULT_BUNDLE_MAX_BYTES,
            )),
            None => yagra_ops::upgrade::open(pool),
        }),
        upgrade_bus: Some(upgrade_bus),
        // No Prometheus recorder in the test binary, and no bus collector: both are recorded as
        // omissions by the support bundle rather than faked into looking present.
        metrics: None,
        started: std::time::SystemTime::now(),
        poller_logs: None,
        device_reads: None,
    }
}

/// A bearer token for `role`, with fleet-wide scope.
///
/// One spelling of `sessions.issue(...)`, which is currently written out at 39 call sites across
/// 19 files. New tests use this; the existing 39 are deliberately left alone, because rewriting
/// them changes no behaviour and would bury the tests that do.
pub(crate) fn token(st: &ApiState, role: yagra_common::Role) -> String {
    st.sessions.issue(
        uuid::Uuid::new_v4(),
        yagra_common::Principal::new(role, yagra_common::Scope::All),
        "fixture",
    )
}

/// An Admin token that can see only `groups` — what a caller under ADR-014 group scoping presents.
///
/// Admin on purpose: the interesting question is whether *scope* narrows the answer, and a role
/// that cannot reach the endpoint would answer it with a 403 instead.
pub(crate) fn scoped_token(st: &ApiState, groups: &[uuid::Uuid]) -> String {
    st.sessions.issue(
        uuid::Uuid::new_v4(),
        yagra_common::Principal::new(
            yagra_common::Role::Admin,
            yagra_common::Scope::groups(groups.iter().map(ToString::to_string)),
        ),
        "scoped-fixture",
    )
}

/// One request against the whole router, as a browser would make it.
///
/// The full [`super::router`] rather than a domain's own `routes()`, so the request also passes
/// `audit_mw` — which is what writes the audit row a mutating call is supposed to leave, and what
/// bumps the process-wide config generation. A test that bypassed it would prove the handler and
/// not the endpoint.
///
/// Returns the status and the parsed body, or `Value::Null` for an empty one (a `204`).
pub(crate) async fn send(
    st: &ApiState,
    method: &str,
    uri: &str,
    bearer: &str,
    body: Option<serde_json::Value>,
) -> (axum::http::StatusCode, serde_json::Value) {
    use tower::ServiceExt as _;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {bearer}"),
        )
        .header(axum::http::header::CONTENT_TYPE, "application/json");
    let req = match body {
        Some(v) => req.body(axum::body::Body::from(v.to_string())),
        None => req.body(axum::body::Body::empty()),
    }
    .expect("request");
    let res = super::router(st.clone())
        .oneshot(req)
        .await
        .expect("response");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
        .await
        .expect("body");
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// One request through the whole router, answering only its status — the probe every domain's
/// refusal tests make (an anonymous caller, a role lacking the permission, an absent subsystem).
///
/// `token: None` sends no `Authorization` header at all, which [`send`] cannot express. `body:
/// Some(json)` sends it with `content-type: application/json`; `None` sends an empty body and no
/// content type. Domains differ on which verbs carry `{}`, and each keeps its own choice by passing
/// it here rather than by writing the request out again (ADR-202; `guards.rs` refuses a copy).
pub(crate) async fn status_with(
    st: ApiState,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> axum::http::StatusCode {
    use tower::ServiceExt as _;
    let mut req = axum::http::Request::builder().method(method).uri(path);
    if let Some(t) = token {
        req = req.header(axum::http::header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = match body {
        Some(json) => req
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(json.to_owned())),
        None => req.body(axum::body::Body::empty()),
    }
    .expect("request");
    super::router(st)
        .oneshot(req)
        .await
        .expect("response")
        .status()
}

/// [`status_with`] sending `{}` as JSON on every verb — what most domains' probes send.
pub(crate) async fn status_of(
    st: ApiState,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> axum::http::StatusCode {
    status_with(st, method, path, token, Some("{}")).await
}

/// A token for an account that actually exists in `users`, and its id.
///
/// [`token`] mints a session for a random uuid, which is enough for every permission check but not
/// for the handlers that look the account up — `PUT /dashboard`, `PUT /preferences` and
/// `POST /api-tokens` answer `404`/`400` for a caller whose row is missing. Those want this one.
pub(crate) async fn account_token(
    st: &ApiState,
    username: &str,
    role: yagra_common::Role,
) -> (String, uuid::Uuid) {
    let admin = st.admin.as_ref().expect("live state");
    let id = match admin
        .users
        .create(username, "correct horse battery staple", role.key())
        .await
        .expect("create user")
    {
        yagra_auth::auth::UserCreateOutcome::Created(id) => id,
        yagra_auth::auth::UserCreateOutcome::UsernameTaken => panic!("fixture reused a username"),
    };
    let tok = st.sessions.issue(
        id,
        yagra_common::Principal::new(role, yagra_common::Scope::All),
        username,
    );
    (tok, id)
}

/// Every `.rs` file directly under `api/`, as text. For the tests that read which guard a handler
/// takes, because that is in its signature and nowhere else.
pub(crate) fn api_sources() -> Vec<String> {
    std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/api"))
        .expect("api module directory")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .collect()
}

/// The start of `handler`'s argument list, as far as its first closing bracket: the guards come
/// first, so they are in it.
pub(crate) fn handler_args<'a>(sources: &'a [String], handler: &str) -> Option<&'a str> {
    let needle = format!("async fn {handler}(");
    sources
        .iter()
        .find_map(|src| src.split(&needle).nth(1)?.split(')').next())
}

/// The guard extractor that demands `p`.
pub(crate) fn guard_of(p: yagra_common::Permission) -> &'static str {
    use yagra_common::Permission;
    match p {
        Permission::View => "RequireView",
        Permission::AckAlerts => "RequireAckAlerts",
        Permission::ManageMaintenance => "RequireManageMaintenance",
        Permission::ManageConfig => "RequireManageConfig",
        Permission::ManageCredentials => "RequireManageCredentials",
        Permission::RevealCredentials => "RequireRevealCredentials",
        Permission::SaveDeviceConfig => "RequireSaveDeviceConfig",
        Permission::ManageSystem => "RequireManageSystem",
        Permission::ManageUsers => "RequireManageUsers",
        Permission::ViewAudit => "RequireViewAudit",
    }
}
