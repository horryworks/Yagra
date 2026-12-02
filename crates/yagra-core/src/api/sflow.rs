// SPDX-License-Identifier: AGPL-3.0-only
//! sFlow reception, as Settings ▸ Monitoring defaults shows it (ADR-278).
//!
//! One switch opens or closes two things at once: the co-located poller's sFlow listener
//! (`YAGRA_SFLOW_BIND`) and the host port it is published on (`YAGRA_SFLOW_PUBLISH`). Both live in
//! the host's `.env`, which only the updater sidecar can write, so turning it over is a hand-off to
//! the updater exactly like "Accept remote pollers" (`api/bus.rs`, ADR-065): a fleet-wide window
//! first, then the request, and the poller is recreated.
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
//! Reading is `View` — whether this deployment receives sFlow is a fact about its monitoring.
//! Changing it is `ManageSystem`, the same as the bus switch: the request reaches the container
//! that holds the Docker socket.

use std::sync::Arc;
use std::time::Duration;

use axum::{routing::get, Json, Router};
use serde::{Deserialize, Serialize};
use utoipa::OpenApi;

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, Caller, RequireManageSystem, RequireView, Upgrade};
use super::ApiState;
use yagra_ops::upgrade::Command;

#[derive(OpenApi)]
#[openapi(paths(get_sflow, set_sflow))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/v1/settings/sflow", get(get_sflow).put(set_sflow))
}

/// How long the watcher below waits for the updater to finish before it stops watching. The change
/// recreates one container; the fleet-wide window's own bound is the backstop past this.
const SETTLE_WAIT: Duration = Duration::from_secs(300);
const SETTLE_TICK: Duration = Duration::from_secs(2);

/// sFlow reception.
//
// Every `///` here is published verbatim to API clients; rationale goes in `//` notes.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct SflowSettings {
    /// Whether sFlow reception is switched on. When on, the poller listens on UDP 6343 and the
    /// port is published on every host address; when off, it is published on loopback only.
    pub enabled: bool,
    /// How many online pollers report an sFlow listener right now.
    pub listening_pollers: u32,
    /// Whether the switch can be operated. `false` means the updater sidecar that performs it is
    /// not deployed, is switched off, has stopped reporting, or is too old to know this change.
    pub can_switch: bool,
}

/// Turn sFlow reception on or off.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct SflowRequest {
    /// `true` opens the sFlow port and listener; `false` closes both.
    pub enabled: bool,
}

/// What the switch returns.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct SflowAccepted {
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
        (status = 200, description = "The sFlow switch and the pollers listening", body = SflowSettings),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_sflow(
    _guard: RequireView,
    admin: Admin,
    upgrade: Option<Upgrade>,
) -> ApiResult<Json<SflowSettings>> {
    Ok(Json(current(&admin, upgrade.as_deref()).await))
}

/// The switch, the listeners and whether the switch can move — the seam both edges call (REST
/// here, MCP's `get_config`).
pub(crate) async fn current(
    admin: &super::AdminState,
    upgrade: Option<&yagra_ops::upgrade::UpgradeRepo>,
) -> SflowSettings {
    let views = admin.coordinator.poller_views(std::time::Instant::now());
    SflowSettings {
        enabled: admin.repo.get_sflow_enabled().await,
        listening_pollers: listening(views.iter().map(|v| (v.online, v.listeners.as_slice()))),
        can_switch: switch_ready(upgrade).await,
    }
}

/// Online pollers that report a bound sFlow listener (`sflow:<addr>`, `flow.rs` in the poller).
fn listening<'a>(views: impl Iterator<Item = (bool, &'a [String])>) -> u32 {
    let n = views
        .filter(|(online, listeners)| *online && listeners.iter().any(|l| l.starts_with("sflow:")))
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Can the switch be operated right now: the updater is reachable and says it knows `sflow`.
async fn switch_ready(upgrade: Option<&yagra_ops::upgrade::UpgradeRepo>) -> bool {
    match upgrade {
        Some(u) => {
            super::upgrade::reachable(u, chrono::Utc::now().timestamp())
                .await
                .is_ok()
                && u.heartbeat().is_some_and(|h| h.sflow)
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
    request_body = SflowRequest,
    responses(
        (status = 202, description = "Accepted; the poller is being recreated", body = SflowAccepted),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "An upgrade or another change is already running", body = super::error::ErrorBody),
        (status = 503, description = "No updater is deployed, it is switched off, or it is too old to change sFlow (`sflow_unsupported`)", body = super::error::ErrorBody),
    ),
)]
async fn set_sflow(
    _guard: RequireManageSystem,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
    Json(body): Json<SflowRequest>,
) -> ApiResult<(axum::http::StatusCode, Json<SflowAccepted>)> {
    super::upgrade::reachable(&upgrade, chrono::Utc::now().timestamp()).await?;
    // An updater that predates this command writes a rejection into the upgrade screen's file
    // rather than ignoring it, so it is never asked (ADR-278 decision 3).
    if !upgrade.heartbeat().is_some_and(|h| h.sflow) {
        return Err(ApiError::unavailable(
            "sflow_unsupported",
            "this deployment's updater is too old to change sFlow reception; upgrade first",
        ));
    }

    let by = caller
        .as_ref()
        .map_or_else(|| "unknown".to_owned(), |c| c.0.username.clone());
    let id = uuid::Uuid::new_v4().to_string();
    let enabled = body.enabled;
    let (upgrade, admin) = (upgrade.0, admin.0);
    let (run_id, run_by) = (id.clone(), by.clone());

    // In a task of its own for the reason `api/bus.rs` gives (ADR-172 decision 4): once the window
    // exists, a closed tab must not be able to leave it with no request behind it.
    let change = async move {
        let window = super::upgrade::hand_off(
            Arc::clone(&upgrade),
            Arc::clone(&admin.maintenance),
            super::upgrade::Handoff {
                window_name: if enabled {
                    "Opening sFlow reception"
                } else {
                    "Closing sFlow reception"
                }
                .to_owned(),
                window_at: super::upgrade::WindowAt::HandOff,
                command: Command::Sflow,
                id: run_id.clone(),
                tag: None,
                by: run_by,
                now: chrono::Utc::now().timestamp(),
                extra: vec![(
                    "sflow_mode".to_owned(),
                    if enabled { "on" } else { "off" }.to_owned(),
                )],
                what: "hand the sFlow change to the updater",
            },
        )
        .await?;
        // Recorded once the request is with the updater: a refused hand-off leaves the switch
        // where it was, which is also where the deployment still is.
        admin.repo.set_sflow_enabled(enabled).await.map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "store the sFlow switch",
                "failed to store the sFlow switch",
            )
        })?;
        // Unlike the bus change, this core is not restarted, so no booting core will settle the run.
        // Watch it here: close the window and write the audit row as soon as the updater reports.
        let audit = Arc::clone(&admin.audit);
        let maintenance = Arc::clone(&admin.maintenance);
        tokio::spawn(async move {
            settle_when_done(&upgrade, &audit, &*maintenance, &run_id).await;
        });
        Ok::<_, ApiError>(window)
    };
    let window = tokio::spawn(change).await.map_err(|e| {
        ApiError::from_internal(
            &e,
            "change sFlow reception",
            "failed to hand the sFlow change to the updater",
        )
    })??;
    tracing::warn!(run = %id, enabled, by = %by, "sFlow reception change requested; the poller will restart");

    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(SflowAccepted {
            id,
            maintenance_window_id: window.map(|w| w.to_string()),
        }),
    ))
}

/// Wait until the updater has reported an outcome for run `id`, then settle it.
///
/// `settle_finished_run` settles whatever the last run is, so it is called only once that run is
/// ours and finished — before the updater picks the request up, the last run is the previous one,
/// already claimed, and settling then would return without closing anything.
async fn settle_when_done(
    upgrade: &yagra_ops::upgrade::UpgradeRepo,
    audit: &yagra_auth::audit::AuditRepo,
    maintenance: &dyn yagra_ops::UpgradeWindows,
    id: &str,
) {
    let deadline = tokio::time::Instant::now() + SETTLE_WAIT;
    while tokio::time::Instant::now() < deadline {
        if upgrade
            .last_run()
            .is_some_and(|r| r.id == id && !r.is_running())
        {
            upgrade.settle_finished_run(audit, maintenance).await;
            return;
        }
        tokio::time::sleep(SETTLE_TICK).await;
    }
    tracing::warn!(run = %id, "the sFlow change reported no outcome; its window expires on its own");
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::private_state;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};

    fn req(method: &str, body: &str, token: Option<&str>) -> Request<Body> {
        let mut b = Request::builder()
            .method(method)
            .uri("/api/v1/settings/sflow")
            .header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        b.body(Body::from(body.to_owned())).expect("request")
    }

    #[test]
    fn only_online_pollers_with_an_sflow_listener_count() {
        let on = vec![
            "netflow:0.0.0.0:2055".to_owned(),
            "sflow:0.0.0.0:6343".to_owned(),
        ];
        let netflow_only = vec!["netflow:0.0.0.0:2055".to_owned()];
        let views = [
            (true, on.as_slice()),
            (false, on.as_slice()),
            (true, netflow_only.as_slice()),
            (true, on.as_slice()),
        ];
        assert_eq!(super::listening(views.into_iter()), 2);
        assert_eq!(super::listening(std::iter::empty()), 0);
    }

    #[tokio::test]
    async fn both_routes_are_gated_before_availability() {
        for (method, body) in [("GET", ""), ("PUT", r#"{"enabled":true}"#)] {
            let app = super::super::router(private_state());
            let res = app
                .oneshot(req(method, body, None))
                .await
                .expect("response");
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method}");
        }
    }

    #[tokio::test]
    async fn only_manage_system_may_turn_the_switch() {
        for role in [Role::Viewer, Role::Operator] {
            let st = private_state();
            let token =
                st.sessions
                    .issue(uuid::Uuid::new_v4(), Principal::new(role, Scope::All), "u");
            let app = super::super::router(st);
            let res = app
                .oneshot(req("PUT", r#"{"enabled":true}"#, Some(&token)))
                .await
                .expect("response");
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{role:?}");
        }
    }

    // ── The accepted-write test (ADR-115). It needs a real database. ──────────────────────────

    use super::super::tests_support::{live_state_with_upgrade_dir, send, token as issue_token};

    fn heartbeat(dir: &std::path::Path, sflow: bool) {
        let now = super::super::util::now_unix_s();
        let extra = if sflow { r#","sflow":true"# } else { "" };
        std::fs::write(
            dir.join("current.json"),
            format!(
                r#"{{"written_at":{now},"repo":"ghcr.io/horryworks","check_interval_secs":86400,"allow_bundle":false,"paused":false,"local_pollers":[]{extra}}}"#
            ),
        )
        .expect("write the heartbeat");
    }

    /// The switch, **accepted**: the request the sidecar reads names the command and the mode and
    /// nothing else, and the stored switch reads back. An updater that does not declare the command
    /// is refused before anything is written.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn turning_sflow_on_is_accepted_and_handed_to_the_updater(pool: sqlx::PgPool) {
        let dir = std::env::temp_dir().join(format!("yagra-sflow-api-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("make the hand-off dir");

        heartbeat(&dir, false);
        let st = live_state_with_upgrade_dir(pool, dir.clone()).await;
        let token = issue_token(&st, Role::Admin);
        let (status, json) = send(
            &st,
            "PUT",
            "/api/v1/settings/sflow",
            &token,
            Some(serde_json::json!({"enabled": true})),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{json}");
        assert_eq!(json["error"]["code"], "sflow_unsupported");
        assert!(!dir.join("request").exists(), "an old updater was asked");

        heartbeat(&dir, true);
        let (status, json) = send(
            &st,
            "PUT",
            "/api/v1/settings/sflow",
            &token,
            Some(serde_json::json!({"enabled": true})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{json}");
        let request =
            std::fs::read_to_string(dir.join("request")).expect("the request was written");
        for line in ["command=sflow\n", "sflow_mode=on\n"] {
            assert!(request.contains(line), "no `{line:?}`:\n{request}");
        }

        let (status, json) = send(&st, "GET", "/api/v1/settings/sflow", &token, None).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["enabled"], true);
        assert_eq!(json["can_switch"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
