// SPDX-License-Identifier: AGPL-3.0-only
//! Flow reception, as Settings ▸ Monitoring defaults shows it (ADR-278): one switch for sFlow
//! (UDP 6343) and one for NetFlow / IPFIX (UDP 2055).
//!
//! Each switch opens or closes two things at once: the co-located poller's listener (`*_BIND`) and
//! the host port it is published on (`*_PUBLISH`). Both live in the host's `.env`, which only the
//! updater sidecar can write, so turning one over is a hand-off to the updater exactly like
//! "Accept remote pollers" (`api/bus.rs`, ADR-065): a fleet-wide window first, then the request,
//! and the poller is recreated.
//!
//! The two kinds differ in one thing, their default. The composition keeps sFlow closed and
//! NetFlow open, because NetFlow was open on every deployment before the switch existed and an
//! upgrade must not stop it (ADR-278 Inc.2). A fresh install is the exception: the settings row the
//! seeder creates starts with NetFlow off and one close pending (the column defaults migration
//! `0199` set), and [`start`] closes its NetFlow once, as soon as the updater can be asked.
//!
//! ## What the GET reports
//!
//! Core cannot see either variable, so `enabled` is the switch as an operator last set it, stored
//! in `app_settings`. What actually listens is reported beside it, counted from the pollers'
//! heartbeats (`listening_pollers`), because that is the half that can disagree: a poller that
//! failed to bind, or one whose `.env` an operator edited by hand.
//!
//! ## Who may turn it
//!
//! Reading is `View` — whether this deployment receives flows is a fact about its monitoring.
//! Changing it is `ManageSystem`, the same as the bus switch: the request reaches the container
//! that holds the Docker socket.

use std::sync::Arc;
use std::time::Duration;

use axum::{routing::get, Json, Router};
use serde::{Deserialize, Serialize};
use utoipa::OpenApi;

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, Caller, RequireManageSystem, RequireView, Upgrade};
use super::{AdminState, ApiState};
use yagra_ops::upgrade::{Command, UpdaterHeartbeat, UpgradeRepo};

#[derive(OpenApi)]
#[openapi(paths(get_sflow, set_sflow, get_netflow, set_netflow))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/settings/sflow", get(get_sflow).put(set_sflow))
        .route(
            "/api/v1/settings/netflow",
            get(get_netflow).put(set_netflow),
        )
}

/// How long the watcher below waits for the updater to finish before it stops watching. The change
/// recreates one container; the fleet-wide window's own bound is the backstop past this.
const SETTLE_WAIT: Duration = Duration::from_secs(300);
const SETTLE_TICK: Duration = Duration::from_secs(2);
/// How often [`start`] looks for a fresh install's pending NetFlow close.
const PENDING_TICK: Duration = Duration::from_secs(30);

/// Which flow protocol a switch is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reception {
    Sflow,
    Netflow,
}

impl Reception {
    fn command(self) -> Command {
        match self {
            Self::Sflow => Command::Sflow,
            Self::Netflow => Command::Netflow,
        }
    }

    /// The prefix a poller's heartbeat gives this kind's bound listener (`flow.rs` in the poller).
    /// ⚠️ NetFlow's is `flow:`, which `sflow:` does not start with, so the two never count each
    /// other.
    fn listener_prefix(self) -> &'static str {
        match self {
            Self::Sflow => "sflow:",
            Self::Netflow => "flow:",
        }
    }

    fn declared_by(self, heartbeat: &UpdaterHeartbeat) -> bool {
        match self {
            Self::Sflow => heartbeat.sflow,
            Self::Netflow => heartbeat.netflow,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Sflow => "sFlow",
            Self::Netflow => "NetFlow",
        }
    }

    fn unsupported_code(self) -> &'static str {
        match self {
            Self::Sflow => "sflow_unsupported",
            Self::Netflow => "netflow_unsupported",
        }
    }

    async fn stored(self, admin: &AdminState) -> bool {
        match self {
            Self::Sflow => admin.repo.get_sflow_enabled().await,
            Self::Netflow => admin.repo.get_netflow_enabled().await,
        }
    }

    async fn store(self, admin: &AdminState, enabled: bool) -> anyhow::Result<()> {
        match self {
            Self::Sflow => admin.repo.set_sflow_enabled(enabled).await,
            Self::Netflow => admin.repo.set_netflow_enabled(enabled).await,
        }
    }
}

/// One flow protocol's reception.
//
// Every `///` here is published verbatim to API clients; rationale goes in `//` notes.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ReceptionSettings {
    /// The switch as an operator last set it. When it is on, the poller listens and the port is
    /// published on every host address; when off, the port is published on loopback only. Until a
    /// change has been applied the two can differ; `listening_pollers` is what is listening now.
    pub enabled: bool,
    /// How many online pollers this switch reconfigures (the ones beside core, not a remote site's)
    /// report a listener for this protocol right now.
    //
    // Remote pollers are left out because the switch never touches them: counting one made a
    // switch turned off read "1 poller listening" for good. An updater too old to name its pollers
    // cannot run the switch either, and then every online poller is counted.
    pub listening_pollers: u32,
    /// Whether the switch can be operated. `false` means the updater sidecar that performs it is
    /// not deployed, is switched off, has stopped reporting, or is too old to know this change.
    pub can_switch: bool,
}

/// Turn reception on or off.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct ReceptionRequest {
    /// `true` opens the port and the listener; `false` closes both.
    pub enabled: bool,
}

/// What a switch returns.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ReceptionAccepted {
    /// Identifier for this change, matching the run reported by the upgrade status endpoint.
    pub id: String,
    /// The fleet-wide maintenance window opened while the poller is recreated, or `null` if one
    /// could not be opened.
    pub maintenance_window_id: Option<String>,
}

/// Whether this deployment receives sFlow, and how many pollers are listening.
#[utoipa::path(
    get, path = "/api/v1/settings/sflow", tag = "settings",
    responses(
        (status = 200, description = "The sFlow switch and the pollers listening", body = ReceptionSettings),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_sflow(
    _guard: RequireView,
    admin: Admin,
    upgrade: Option<Upgrade>,
) -> ApiResult<Json<ReceptionSettings>> {
    Ok(Json(
        current(Reception::Sflow, &admin, upgrade.as_deref()).await,
    ))
}

/// Whether this deployment receives NetFlow / IPFIX, and how many pollers are listening.
#[utoipa::path(
    get, path = "/api/v1/settings/netflow", tag = "settings",
    responses(
        (status = 200, description = "The NetFlow switch and the pollers listening", body = ReceptionSettings),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_netflow(
    _guard: RequireView,
    admin: Admin,
    upgrade: Option<Upgrade>,
) -> ApiResult<Json<ReceptionSettings>> {
    Ok(Json(
        current(Reception::Netflow, &admin, upgrade.as_deref()).await,
    ))
}

/// The switch, the listeners and whether the switch can move — the seam both edges call (REST
/// here, MCP's `get_config`).
pub(crate) async fn current(
    kind: Reception,
    admin: &AdminState,
    upgrade: Option<&UpgradeRepo>,
) -> ReceptionSettings {
    let views = admin.coordinator.poller_views(std::time::Instant::now());
    let local = upgrade
        .and_then(|u| u.heartbeat())
        .and_then(|h| h.local_pollers);
    ReceptionSettings {
        enabled: kind.stored(admin).await,
        listening_pollers: listening(
            kind,
            views
                .iter()
                .filter(|v| is_switched_here(&v.id, local.as_deref()))
                .map(|v| (v.online, v.listeners.as_slice())),
        ),
        can_switch: switch_ready(kind, upgrade).await,
    }
}

/// Whether the switch reconfigures poller `id`: one in the updater's own compose project. With no
/// list (an updater too old to report one) every poller counts, since none can be told apart.
fn is_switched_here(id: &str, local: Option<&[String]>) -> bool {
    local.is_none_or(|l| l.iter().any(|x| x == id))
}

/// Online pollers that report a bound listener of this kind.
fn listening<'a>(kind: Reception, views: impl Iterator<Item = (bool, &'a [String])>) -> u32 {
    let prefix = kind.listener_prefix();
    let n = views
        .filter(|(online, listeners)| *online && listeners.iter().any(|l| l.starts_with(prefix)))
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Can the switch be operated right now: the updater is reachable and says it knows the command.
async fn switch_ready(kind: Reception, upgrade: Option<&UpgradeRepo>) -> bool {
    match upgrade {
        Some(u) => {
            super::upgrade::reachable(u, chrono::Utc::now().timestamp())
                .await
                .is_ok()
                && u.heartbeat().is_some_and(|h| kind.declared_by(&h))
        }
        None => false,
    }
}

/// Turn sFlow reception on or off.
///
/// The poller is recreated, so its polling stops for as long as that takes. A fleet-wide
/// maintenance window is opened first.
#[utoipa::path(
    put, path = "/api/v1/settings/sflow", tag = "settings",
    request_body = ReceptionRequest,
    responses(
        (status = 202, description = "Accepted; the poller is being recreated", body = ReceptionAccepted),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "An upgrade or another change is already running", body = super::error::ErrorBody),
        (status = 503, description = "No updater is deployed, it is switched off, it has stopped reporting, or it is too old to change sFlow (`sflow_unsupported`)", body = super::error::ErrorBody),
    ),
)]
async fn set_sflow(
    _guard: RequireManageSystem,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
    Json(body): Json<ReceptionRequest>,
) -> ApiResult<(axum::http::StatusCode, Json<ReceptionAccepted>)> {
    switch(Reception::Sflow, upgrade, admin, caller, body.enabled).await
}

/// Turn NetFlow / IPFIX reception on or off.
///
/// The poller is recreated, so its polling stops for as long as that takes. A fleet-wide
/// maintenance window is opened first.
#[utoipa::path(
    put, path = "/api/v1/settings/netflow", tag = "settings",
    request_body = ReceptionRequest,
    responses(
        (status = 202, description = "Accepted; the poller is being recreated", body = ReceptionAccepted),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "An upgrade or another change is already running", body = super::error::ErrorBody),
        (status = 503, description = "No updater is deployed, it is switched off, it has stopped reporting, or it is too old to change NetFlow (`netflow_unsupported`)", body = super::error::ErrorBody),
    ),
)]
async fn set_netflow(
    _guard: RequireManageSystem,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
    Json(body): Json<ReceptionRequest>,
) -> ApiResult<(axum::http::StatusCode, Json<ReceptionAccepted>)> {
    switch(Reception::Netflow, upgrade, admin, caller, body.enabled).await
}

async fn switch(
    kind: Reception,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
    enabled: bool,
) -> ApiResult<(axum::http::StatusCode, Json<ReceptionAccepted>)> {
    let by = caller
        .as_ref()
        .map_or_else(|| "unknown".to_owned(), |c| c.0.username.clone());
    // What the deployment runs until the updater reports otherwise: the switch as last set.
    let before = kind.stored(&admin.0).await;
    let (id, window) = change(kind, upgrade.0, admin.0, by.clone(), enabled, before)
        .await
        .map_err(|f| f.error)?;
    tracing::warn!(run = %id, kind = kind.name(), enabled, by = %by, "flow reception change requested; the poller will restart");
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(ReceptionAccepted {
            id,
            maintenance_window_id: window.map(|w| w.to_string()),
        }),
    ))
}

/// Why [`change`] did not finish, and whether the updater had already been asked by then.
struct ChangeFailed {
    error: ApiError,
    /// `true` once the request is with the updater: the change goes ahead whatever this caller
    /// does next, so a caller that would retry must not.
    handed_off: bool,
}

impl ChangeFailed {
    fn before_hand_off(error: ApiError) -> Self {
        Self {
            error,
            handed_off: false,
        }
    }
}

/// Hand one switch to the updater: check it can be asked, open the window, write the request,
/// record the switch, and watch the run to its end. Returns the run id and the window. Shared by
/// the two PUTs and by [`start`]'s one close of a fresh install's NetFlow.
///
/// `before` is what the deployment runs until the updater reports: a run that fails puts the
/// stored switch back to it, so the screen never shows a position the poller is not in.
async fn change(
    kind: Reception,
    upgrade: Arc<UpgradeRepo>,
    admin: Arc<AdminState>,
    by: String,
    enabled: bool,
    before: bool,
) -> Result<(String, Option<uuid::Uuid>), ChangeFailed> {
    super::upgrade::reachable(&upgrade, chrono::Utc::now().timestamp())
        .await
        .map_err(ChangeFailed::before_hand_off)?;
    // An updater that predates this command writes a rejection into the upgrade screen's file
    // rather than ignoring it, so it is never asked (ADR-278 decision 3).
    if !upgrade.heartbeat().is_some_and(|h| kind.declared_by(&h)) {
        return Err(ChangeFailed::before_hand_off(ApiError::unavailable(
            kind.unsupported_code(),
            "this deployment's updater is too old to change flow reception; upgrade first",
        )));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let run_id = id.clone();

    // In a task of its own for the reason `api/bus.rs` gives (ADR-172 decision 4): once the window
    // exists, a closed tab must not be able to leave it with no request behind it.
    let work = async move {
        let window = super::upgrade::hand_off(
            Arc::clone(&upgrade),
            Arc::clone(&admin.maintenance),
            super::upgrade::Handoff {
                window_name: format!(
                    "{} {} reception",
                    if enabled { "Opening" } else { "Closing" },
                    kind.name()
                ),
                window_at: super::upgrade::WindowAt::HandOff,
                command: kind.command(),
                id: run_id.clone(),
                tag: None,
                by,
                now: chrono::Utc::now().timestamp(),
                extra: vec![(
                    "reception_mode".to_owned(),
                    if enabled { "on" } else { "off" }.to_owned(),
                )],
                what: "hand the flow reception change to the updater",
            },
        )
        .await
        .map_err(ChangeFailed::before_hand_off)?;
        // Unlike the bus change, this core is not restarted, so no booting core will settle the run.
        // Watch it here: close the window and write the audit row as soon as the updater reports,
        // and put the switch back if the run failed. Started before the store below, so a store
        // that fails still leaves the run watched.
        let watched = Arc::clone(&admin);
        tokio::spawn(async move {
            let outcome =
                settle_when_done(&upgrade, &watched.audit, &*watched.maintenance, &run_id).await;
            if outcome == Some(false) {
                put_back(kind, &watched, before, &run_id).await;
            }
        });
        // Recorded once the request is with the updater: a refused hand-off leaves the switch
        // where it was, which is also where the deployment still is.
        kind.store(&admin, enabled)
            .await
            .map_err(|e| ChangeFailed {
                error: ApiError::from_internal(
                    e.as_ref(),
                    "store the flow reception switch",
                    "failed to store the flow reception switch",
                ),
                handed_off: true,
            })?;
        Ok::<_, ChangeFailed>(window)
    };
    let window = tokio::spawn(work).await.map_err(|e| ChangeFailed {
        error: ApiError::from_internal(
            &e,
            "change flow reception",
            "failed to hand the flow reception change to the updater",
        ),
        // A panic in the task cannot say how far it got; claiming the hand-off happened is the
        // answer that never asks the updater twice.
        handed_off: true,
    })??;
    Ok((id, window))
}

/// Put the stored switch back to what the deployment still runs, after a run that failed.
async fn put_back(kind: Reception, admin: &AdminState, before: bool, run: &str) {
    match kind.store(admin, before).await {
        Ok(()) => tracing::warn!(
            run = %run,
            kind = kind.name(),
            enabled = before,
            "the flow reception change failed; the switch is back where the poller still is"
        ),
        Err(e) => tracing::warn!(
            run = %run,
            error = %e,
            "the flow reception change failed and the switch could not be put back"
        ),
    }
}

/// Close a fresh install's NetFlow once (ADR-278 Inc.2 decision 9).
///
/// A fresh install's settings row starts with one close pending (migration `0199`'s column
/// defaults; an existing deployment's row has none). This loop waits until the updater declares
/// `netflow`, then takes the pending close and hands it over. It stops once nothing is pending on
/// two reads 30 seconds apart — on an existing deployment, half a minute after start.
///
/// **Safe on every core**, which is why it is not a leader task: the pending close is taken by one
/// `UPDATE … RETURNING`, so of two cores asking at once exactly one goes on to the hand-off, and a
/// hand-off that fails puts the close back for the next tick. The spawned loop ends on `shutdown`.
pub(crate) fn start(
    admin: Arc<AdminState>,
    upgrade: Arc<UpgradeRepo>,
    shutdown: yagra_telemetry::CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            if !admin.repo.netflow_close_pending().await {
                // Re-read once more after a pause before giving up: a read that failed answers
                // `false`, and a fresh install must not lose its close to one bad read.
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(PENDING_TICK) => {}
                }
                if !admin.repo.netflow_close_pending().await {
                    return;
                }
            }
            if switch_ready(Reception::Netflow, Some(&upgrade)).await {
                close_fresh_netflow(&admin, &upgrade).await;
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(PENDING_TICK) => {}
            }
        }
    });
}

async fn close_fresh_netflow(admin: &Arc<AdminState>, upgrade: &Arc<UpgradeRepo>) {
    match admin.repo.claim_netflow_close().await {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            tracing::warn!(error = %e, "could not take the pending NetFlow close; asking again later");
            return;
        }
    }
    // `before` is `true` although the stored switch reads off: a fresh install starts with the
    // column off, but its composition receives NetFlow until this close is applied. So a run that
    // fails reads back as on, which is what the deployment is doing, and nothing asks again.
    match change(
        Reception::Netflow,
        Arc::clone(upgrade),
        Arc::clone(admin),
        "yagra".to_owned(),
        false,
        true,
    )
    .await
    {
        Ok((id, _)) => {
            tracing::info!(run = %id, "closing NetFlow reception on this fresh install (ADR-278 Inc.2)");
        }
        Err(ChangeFailed {
            error,
            handed_off: true,
        }) => {
            tracing::warn!(error = ?error, "the fresh install's NetFlow close was handed over but not recorded");
        }
        Err(ChangeFailed {
            error,
            handed_off: false,
        }) => {
            tracing::warn!(error = ?error, "the fresh install's NetFlow close was not handed over; asking again later");
            if let Err(e) = admin.repo.restore_netflow_close().await {
                tracing::warn!(error = %e, "could not put the pending NetFlow close back");
            }
        }
    }
}

/// Wait until the updater has reported an outcome for run `id`, then settle it. Returns whether the
/// run succeeded, or `None` when it reported nothing in time.
///
/// `settle_finished_run` settles whatever the last run is, so it is called only once that run is
/// ours and finished — before the updater picks the request up, the last run is the previous one,
/// already claimed, and settling then would return without closing anything.
async fn settle_when_done(
    upgrade: &UpgradeRepo,
    audit: &yagra_auth::audit::AuditRepo,
    maintenance: &dyn yagra_ops::UpgradeWindows,
    id: &str,
) -> Option<bool> {
    let deadline = tokio::time::Instant::now() + SETTLE_WAIT;
    while tokio::time::Instant::now() < deadline {
        if let Some(run) = upgrade.last_run().filter(|r| r.id == id && !r.is_running()) {
            upgrade.settle_finished_run(audit, maintenance).await;
            return Some(run_succeeded(&run.state));
        }
        tokio::time::sleep(SETTLE_TICK).await;
    }
    tracing::warn!(run = %id, "the flow reception change reported no outcome; its window expires on its own");
    None
}

/// Whether a finished run's `state` means the change was applied. `failed` and `rejected` both mean
/// the poller still runs what it ran before.
fn run_succeeded(state: &str) -> bool {
    state == "succeeded"
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::private_state;
    use super::Reception;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};

    const PATHS: [&str; 2] = ["/api/v1/settings/sflow", "/api/v1/settings/netflow"];

    fn req(method: &str, uri: &str, body: &str, token: Option<&str>) -> Request<Body> {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        b.body(Body::from(body.to_owned())).expect("request")
    }

    #[test]
    fn only_online_pollers_with_a_listener_of_that_kind_count() {
        let both = vec![
            "flow:0.0.0.0:2055".to_owned(),
            "sflow:0.0.0.0:6343".to_owned(),
        ];
        let netflow_only = vec!["flow:0.0.0.0:2055".to_owned()];
        let sflow_only = vec!["sflow:0.0.0.0:6343".to_owned()];
        let views = [
            (true, both.as_slice()),
            (false, both.as_slice()),
            (true, netflow_only.as_slice()),
            (true, sflow_only.as_slice()),
            (true, both.as_slice()),
        ];
        assert_eq!(super::listening(Reception::Sflow, views.into_iter()), 3);
        assert_eq!(super::listening(Reception::Netflow, views.into_iter()), 3);
        assert_eq!(
            super::listening(
                Reception::Netflow,
                [(true, sflow_only.as_slice())].into_iter()
            ),
            0,
            "an sFlow listener counted as NetFlow"
        );
        assert_eq!(super::listening(Reception::Sflow, std::iter::empty()), 0);
    }

    #[test]
    fn only_the_pollers_the_switch_recreates_are_counted() {
        let local = vec!["central".to_owned()];
        assert!(super::is_switched_here("central", Some(&local)));
        assert!(
            !super::is_switched_here("site-a", Some(&local)),
            "a remote-site poller was counted under a switch that never touches it"
        );
        assert!(
            super::is_switched_here("site-a", None),
            "an updater that names no pollers leaves every poller counted"
        );
        assert!(!super::is_switched_here("central", Some(&[])));
    }

    #[tokio::test]
    async fn every_route_is_gated_before_availability() {
        for uri in PATHS {
            for (method, body) in [("GET", ""), ("PUT", r#"{"enabled":true}"#)] {
                let app = super::super::router(private_state());
                let res = app
                    .oneshot(req(method, uri, body, None))
                    .await
                    .expect("response");
                assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method} {uri}");
            }
        }
    }

    #[tokio::test]
    async fn only_manage_system_may_turn_a_switch() {
        for uri in PATHS {
            for role in [Role::Viewer, Role::Operator] {
                let st = private_state();
                let token =
                    st.sessions
                        .issue(uuid::Uuid::new_v4(), Principal::new(role, Scope::All), "u");
                let app = super::super::router(st);
                let res = app
                    .oneshot(req("PUT", uri, r#"{"enabled":true}"#, Some(&token)))
                    .await
                    .expect("response");
                assert_eq!(res.status(), StatusCode::FORBIDDEN, "{role:?} {uri}");
            }
        }
    }

    // ── The accepted-write tests (ADR-115). They need a real database. ────────────────────────

    use super::super::tests_support::{live_state_with_upgrade_dir, send, token as issue_token};

    fn heartbeat(dir: &std::path::Path, declared: &str) {
        let now = super::super::util::now_unix_s();
        std::fs::write(
            dir.join("current.json"),
            format!(
                r#"{{"written_at":{now},"repo":"ghcr.io/horryworks","check_interval_secs":86400,"allow_bundle":false,"paused":false,"local_pollers":[]{declared}}}"#
            ),
        )
        .expect("write the heartbeat");
    }

    fn hand_off_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("yagra-{name}-api-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("make the hand-off dir");
        dir
    }

    /// The sFlow switch, **accepted**: the request the sidecar reads names the command and the mode
    /// and nothing else, and the stored switch reads back. An updater that does not declare the
    /// command is refused before anything is written.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn turning_sflow_on_is_accepted_and_handed_to_the_updater(pool: sqlx::PgPool) {
        let dir = hand_off_dir("sflow");
        heartbeat(&dir, "");
        let st = live_state_with_upgrade_dir(pool, dir.clone()).await;
        let token = issue_token(&st, Role::Admin);
        let on = Some(serde_json::json!({"enabled": true}));
        let (status, json) = send(&st, "PUT", PATHS[0], &token, on.clone()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{json}");
        assert_eq!(json["error"]["code"], "sflow_unsupported");
        assert!(!dir.join("request").exists(), "an old updater was asked");

        heartbeat(&dir, r#","sflow":true"#);
        let (status, json) = send(&st, "PUT", PATHS[0], &token, on).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{json}");
        let request =
            std::fs::read_to_string(dir.join("request")).expect("the request was written");
        for line in ["command=sflow\n", "reception_mode=on\n"] {
            assert!(request.contains(line), "no `{line:?}`:\n{request}");
        }

        let (status, json) = send(&st, "GET", PATHS[0], &token, None).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["enabled"], true);
        assert_eq!(json["can_switch"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The NetFlow switch, **accepted**, on a fresh database — whose settings row starts the way a
    /// fresh install's does: it starts off with a close pending, an operator's
    /// choice settles that, and an updater that knows only `sflow` is not asked about NetFlow.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn turning_netflow_off_is_accepted_and_settles_a_fresh_installs_close(
        pool: sqlx::PgPool,
    ) {
        let dir = hand_off_dir("netflow");
        heartbeat(&dir, r#","sflow":true"#);
        let st = live_state_with_upgrade_dir(pool, dir.clone()).await;
        let admin = st.admin.as_ref().expect("live state has an AdminState");
        assert!(
            !admin.repo.get_netflow_enabled().await,
            "a fresh install starts closed"
        );
        assert!(
            admin.repo.netflow_close_pending().await,
            "and owes one close"
        );

        let token = issue_token(&st, Role::Admin);
        let off = Some(serde_json::json!({"enabled": false}));
        let (status, json) = send(&st, "PUT", PATHS[1], &token, off.clone()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{json}");
        assert_eq!(json["error"]["code"], "netflow_unsupported");
        assert!(
            !dir.join("request").exists(),
            "an updater without `netflow` was asked"
        );

        heartbeat(&dir, r#","sflow":true,"netflow":true"#);
        let (status, json) = send(&st, "PUT", PATHS[1], &token, off).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{json}");
        let request =
            std::fs::read_to_string(dir.join("request")).expect("the request was written");
        for line in ["command=netflow\n", "reception_mode=off\n"] {
            assert!(request.contains(line), "no `{line:?}`:\n{request}");
        }
        assert!(
            !admin.repo.netflow_close_pending().await,
            "the operator's choice left the fresh install's close pending"
        );
        let (status, json) = send(&st, "GET", PATHS[1], &token, None).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["enabled"], false);
        assert_eq!(json["can_switch"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A change the updater reports as failed puts the stored switch back where the poller still
    /// is. Before, the switch kept the new position, so the screen read "on" over a poller that
    /// never opened the port - and a fresh install's failed NetFlow close read "off" over a port
    /// still published on every address.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_change_the_updater_reports_failed_puts_the_switch_back(pool: sqlx::PgPool) {
        let dir = hand_off_dir("sflow-failed");
        heartbeat(&dir, r#","sflow":true"#);
        let st = live_state_with_upgrade_dir(pool, dir.clone()).await;
        let token = issue_token(&st, Role::Admin);
        let (status, json) = send(
            &st,
            "PUT",
            PATHS[0],
            &token,
            Some(serde_json::json!({"enabled": true})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{json}");
        let run = json["id"].as_str().expect("a run id").to_owned();
        let admin = st.admin.as_ref().expect("live state has an AdminState");
        assert!(admin.repo.get_sflow_enabled().await, "recorded on hand-off");

        // The updater's RECEPTION script, ending the way a stale compose label ends it.
        let now = super::super::util::now_unix_s();
        std::fs::write(
            dir.join("status.json"),
            format!(
                r#"{{"id":"{run}","command":"sflow","target":null,"state":"failed","step":"compose","message":"docker compose up failed","started_at":{now},"finished_at":{now},"requested_by":"u"}}"#
            ),
        )
        .expect("write the status");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while admin.repo.get_sflow_enabled().await {
            assert!(
                std::time::Instant::now() < deadline,
                "a failed run left the switch on"
            );
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_succeeded_run_counts_as_applied() {
        assert!(super::run_succeeded("succeeded"));
        for state in ["failed", "rejected", "running", ""] {
            assert!(!super::run_succeeded(state), "{state}");
        }
    }

    /// The pending close is taken once however many callers race for it, and put back when the
    /// hand-off it was taken for did not happen — what lets [`super::start`] run on every core.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_fresh_installs_netflow_close_is_claimed_exactly_once(pool: sqlx::PgPool) {
        let repo = yagra_base::repo::NodeRepo::from_pool(pool);
        // The row a fresh install's first start seeds, as `main.rs` does before anything reads it.
        repo.seed_app_settings(300, 30).await.expect("seed");
        assert!(repo.netflow_close_pending().await);
        let (a, b) = tokio::join!(repo.claim_netflow_close(), repo.claim_netflow_close());
        let taken = [a.expect("claim"), b.expect("claim")];
        assert_eq!(taken.iter().filter(|t| **t).count(), 1, "{taken:?}");
        repo.restore_netflow_close().await.expect("restore");
        assert!(
            repo.netflow_close_pending().await,
            "a failed hand-off lost the close"
        );
        repo.set_netflow_enabled(true).await.expect("switch on");
        repo.restore_netflow_close().await.expect("restore");
        assert!(
            !repo.netflow_close_pending().await,
            "a close was put back over an operator who turned NetFlow on"
        );
    }
}
