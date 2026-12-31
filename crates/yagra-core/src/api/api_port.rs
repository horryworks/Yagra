// SPDX-License-Identifier: AGPL-3.0-only
//! Whether the API also answers over plain HTTP (ADR-044 Inc.4) — Settings ▸ API / MCP ▸ API access — and
//! the authenticated copy of `/metrics` a scraper moves to when it does not.
//!
//! The WebUI's address always serves the API over HTTPS. Core's own port serves it too, unencrypted,
//! and is published on every host address unless `YAGRA_API_BIND` says otherwise. That variable lives
//! in the host's `.env`, which only the updater sidecar can write, so changing it is a hand-off like
//! the bus switch (`api/bus.rs`): a fleet-wide window first, then the request. **Core itself is
//! recreated**, so the booting core settles the run, and this one only when it is still here.
//!
//! The state is read from the environment and stored nowhere: a second copy could disagree with what
//! the composition really published.

use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
use serde::{Deserialize, Serialize};
use utoipa::OpenApi;

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, Caller, RequireManageSystem, RequireView, Scoped, Upgrade};
use super::scope::require_fleet_wide;
use super::ApiState;
use crate::certs::webtls::{api_port, api_port_is_public};
use yagra_ops::upgrade::{Command, UpgradeRepo};

#[derive(OpenApi)]
#[openapi(paths(get_api_port, set_api_port, prometheus_metrics))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/settings/api-port",
            get(get_api_port).put(set_api_port),
        )
        .route("/api/v1/metrics/prometheus", get(prometheus_metrics))
}

/// How the API can be reached besides HTTPS.
//
// Every `///` here is published verbatim to API clients; rationale goes in `//` notes.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ApiPortSettings {
    /// Whether the API also answers over plain, unencrypted HTTP on `port` from other hosts. HTTPS
    /// on the WebUI's address is always available.
    pub http_open: bool,
    /// The host port that serves plain HTTP. When `http_open` is `false` it answers only on the
    /// server itself.
    pub port: u16,
    /// Whether this can be changed here. `false` means the updater sidecar that performs the change
    /// is not deployed, is switched off, has stopped reporting, or is too old to know it.
    pub can_switch: bool,
}

/// Open or close the plain HTTP port.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct ApiPortRequest {
    /// `true` publishes the port on every host address; `false` leaves it on the server itself only.
    pub http_open: bool,
}

/// What a change returns.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ApiPortAccepted {
    /// Identifier for this change, matching the run reported by the upgrade status endpoint.
    pub id: String,
    /// The fleet-wide maintenance window opened while core restarts, or `null` if one could not be
    /// opened.
    pub maintenance_window_id: Option<String>,
}

/// Whether the API also answers over plain HTTP.
#[utoipa::path(
    get, path = "/api/v1/settings/api-port", tag = "settings",
    responses(
        (status = 200, description = "Whether the plain HTTP port is open, and whether it can be changed", body = ApiPortSettings),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
    ),
)]
async fn get_api_port(
    _guard: RequireManageSystem,
    upgrade: Option<Upgrade>,
) -> Json<ApiPortSettings> {
    Json(current(upgrade.as_deref()).await)
}

/// The seam both edges call (REST here, MCP's `get_config`).
pub(crate) async fn current(upgrade: Option<&UpgradeRepo>) -> ApiPortSettings {
    let can_switch = match upgrade {
        Some(u) => {
            super::upgrade::reachable(u, chrono::Utc::now().timestamp())
                .await
                .is_ok()
                && knows_api_port(u)
        }
        None => false,
    };
    ApiPortSettings {
        http_open: api_port_is_public(),
        port: api_port(),
        can_switch,
    }
}

/// Does the running updater say it can change this?
fn knows_api_port(upgrade: &UpgradeRepo) -> bool {
    upgrade.heartbeat().is_some_and(|h| h.api_port)
}

/// Open or close the plain HTTP port.
///
/// Yagra core restarts, so everyone signs in again and monitoring stops for as long as that takes. A
/// fleet-wide maintenance window is opened first. If the change fails, the previous setting is put
/// back.
#[utoipa::path(
    put, path = "/api/v1/settings/api-port", tag = "settings",
    request_body = ApiPortRequest,
    responses(
        (status = 202, description = "Accepted; this core will restart", body = ApiPortAccepted),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "An upgrade or another change is already running", body = super::error::ErrorBody),
        (status = 503, description = "No updater is deployed, it is switched off, it has stopped reporting, or it is too old for this change (`api_port_unsupported`)", body = super::error::ErrorBody),
    ),
)]
async fn set_api_port(
    _guard: RequireManageSystem,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
    Json(body): Json<ApiPortRequest>,
) -> ApiResult<(StatusCode, Json<ApiPortAccepted>)> {
    let now = chrono::Utc::now().timestamp();
    super::upgrade::reachable(&upgrade, now).await?;
    // An updater that predates the command writes a rejection into the upgrade screen's file rather
    // than ignoring it, so it is never asked (ADR-278 decision 3).
    if !knows_api_port(&upgrade) {
        return Err(ApiError::unavailable(
            "api_port_unsupported",
            "this deployment's updater is too old to open or close the HTTP port; upgrade first",
        ));
    }
    let by = caller
        .as_ref()
        .map_or_else(|| "unknown".to_owned(), |c| c.0.username.clone());
    let id = uuid::Uuid::new_v4().to_string();
    let window = super::upgrade::open_window_then_request(
        std::sync::Arc::clone(&upgrade.0),
        std::sync::Arc::clone(&admin.maintenance),
        super::upgrade::Handoff {
            window_name: if body.http_open {
                "Opening the HTTP API port"
            } else {
                "Closing the HTTP API port"
            }
            .to_owned(),
            window_at: super::upgrade::WindowAt::HandOff,
            command: Command::ApiPort,
            id: id.clone(),
            tag: None,
            by: by.clone(),
            now,
            extra: vec![(
                "reception_mode".to_owned(),
                if body.http_open { "on" } else { "off" }.to_owned(),
            )],
            what: "hand the HTTP port change to the updater",
        },
    )
    .await?;
    super::upgrade::settle_if_this_core_stays(upgrade.0, admin.0, id.clone());
    tracing::warn!(run = %id, http_open = body.http_open, by = %by, "HTTP API port change requested; core will restart");
    Ok((
        StatusCode::ACCEPTED,
        Json(ApiPortAccepted {
            id,
            maintenance_window_id: window.map(|w| w.to_string()),
        }),
    ))
}

/// Yagra's own metrics in the Prometheus text format, for a scraper that uses the HTTPS address.
///
/// The same text as `/metrics` on the plain HTTP port, which needs no credential. This one needs one:
/// give the scraper an API token with the Viewer role.
//
// The WebUI's address does not serve `/metrics` because nothing there authenticates it (ADR-044
// decision 13). A folder-scoped caller is refused: the series cover the whole deployment.
#[utoipa::path(
    get, path = "/api/v1/metrics/prometheus", tag = "metrics",
    responses(
        (status = 200, description = "Metrics in the Prometheus text exposition format", content_type = "text/plain", body = String),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "The caller is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 503, description = "This core records no metrics", body = super::error::ErrorBody),
    ),
)]
async fn prometheus_metrics(
    _guard: RequireView,
    Scoped(scope): Scoped,
    State(st): State<ApiState>,
) -> ApiResult<String> {
    require_fleet_wide(
        &scope,
        "these metrics cover the whole deployment, so an account restricted to folders cannot read them",
    )?;
    st.metrics
        .as_ref()
        .map(yagra_telemetry::prometheus::Handle::render)
        .ok_or_else(|| ApiError::unavailable("metrics_unavailable", "this core records no metrics"))
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::{
        live_state_with_upgrade_dir, private_state, public_state, send, token,
    };
    use axum::http::StatusCode;
    use yagra_common::{Principal, Role, Scope};

    const PORT: &str = "/api/v1/settings/api-port";
    const PROM: &str = "/api/v1/metrics/prometheus";

    #[tokio::test]
    async fn every_route_is_closed_to_a_visitor_even_on_a_public_deployment() {
        for st in [private_state(), public_state()] {
            for (method, path) in [("GET", PORT), ("PUT", PORT), ("GET", PROM)] {
                let body = (method == "PUT").then(|| serde_json::json!({"http_open": false}));
                let (status, _) = send(&st, method, path, "", body).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
            }
        }
    }

    #[tokio::test]
    async fn only_manage_system_may_read_or_change_the_port() {
        for role in [Role::Viewer, Role::Operator] {
            let st = private_state();
            let tok = token(&st, role);
            let (status, _) = send(&st, "GET", PORT, &tok, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role:?} GET");
            let body = Some(serde_json::json!({"http_open": false}));
            let (status, _) = send(&st, "PUT", PORT, &tok, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role:?} PUT");
        }
    }

    /// A Viewer reaches the handler (503: the fixture records nothing); the same role restricted to
    /// a folder is refused before it.
    #[tokio::test]
    async fn the_scrape_takes_any_role_but_no_folder_scope() {
        let st = private_state();
        let (status, json) = send(&st, "GET", PROM, &token(&st, Role::Viewer), None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{json}");
        assert_eq!(json["error"]["code"], "metrics_unavailable");

        let scoped = st.sessions.issue(
            uuid::Uuid::new_v4(),
            Principal::new(
                Role::Viewer,
                Scope::groups([uuid::Uuid::new_v4().to_string()]),
            ),
            "u",
        );
        let (status, json) = send(&st, "GET", PROM, &scoped, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{json}");
        let why = json["error"]["message"].as_str().unwrap_or_default();
        assert!(why.contains("restricted to folders"), "{json}");
    }

    /// The change, **accepted**: the updater is told the command and the mode and nothing else. One
    /// that does not declare the command is refused before anything is written.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn closing_the_port_is_accepted_and_handed_to_the_updater(pool: sqlx::PgPool) {
        let dir = std::env::temp_dir().join(format!("yagra-api-port-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("make the hand-off dir");
        let heartbeat = |declared: &str| {
            let now = super::super::util::now_unix_s();
            std::fs::write(
                dir.join("current.json"),
                format!(
                    r#"{{"written_at":{now},"repo":"ghcr.io/horryworks","check_interval_secs":86400,"allow_bundle":false,"paused":false,"local_pollers":[]{declared}}}"#
                ),
            )
            .expect("write the heartbeat");
        };
        heartbeat("");
        let st = live_state_with_upgrade_dir(pool, dir.clone()).await;
        let tok = token(&st, Role::Admin);
        let close = Some(serde_json::json!({"http_open": false}));
        let (status, json) = send(&st, "PUT", PORT, &tok, close.clone()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{json}");
        assert_eq!(json["error"]["code"], "api_port_unsupported");
        assert!(!dir.join("request").exists(), "an old updater was asked");
        let (_, json) = send(&st, "GET", PORT, &tok, None).await;
        assert_eq!(json["can_switch"], false);

        heartbeat(r#","api_port":true"#);
        let (_, json) = send(&st, "GET", PORT, &tok, None).await;
        assert_eq!(json["can_switch"], true);
        let (status, json) = send(&st, "PUT", PORT, &tok, close).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{json}");
        assert!(json["maintenance_window_id"].is_string(), "{json}");
        let request = std::fs::read_to_string(dir.join("request")).expect("request written");
        for line in ["command=api-port\n", "reception_mode=off\n"] {
            assert!(request.contains(line), "no `{line:?}`:\n{request}");
        }
        crate::api::tests_support::a_refused_run_gives_monitoring_back(&st, &dir, &json).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Core can only report the port's state if the composition passes the variable in. It did not
    /// until ADR-044 Inc.4, so a deployment that had closed the port was told it was open.
    #[test]
    fn the_composition_tells_core_how_its_port_is_published() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition");
        for line in [
            "\n      YAGRA_API_BIND: ${YAGRA_API_BIND:-}",
            "\n      YAGRA_API_PORT: ${YAGRA_API_PORT:-8080}",
        ] {
            assert!(
                compose.replace("\r\n", "\n").contains(line),
                "missing {line:?}"
            );
        }
    }

    /// The updater's half: closing writes loopback, opening removes the key, it is core that is
    /// recreated, and a failed change starts core again on the settings that worked. Without that
    /// last part a port already in use leaves the deployment with no core and no screen.
    #[test]
    fn the_updater_recreates_core_and_starts_it_again_after_a_failure() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition")
            .replace("\r\n", "\n");
        assert!(compose.contains(r#""api_port":true"#), "not declared");
        let body = compose
            .split_once("RECEPTION=$$(cat <<'RECEPTION'\n")
            .expect("the procedure opens")
            .1
            .split_once("\n        RECEPTION\n")
            .expect("the procedure closes")
            .0;
        assert!(body.contains(r#"api-port:off) set_env YAGRA_API_BIND "127.0.0.1" ;;"#));
        assert!(body.contains(r#"api-port:on) set_env YAGRA_API_BIND "" unset ;;"#));
        assert!(body.contains("api-port) SVC=core"));
        let (_, failure) = body
            .split_once(r#"recreate || { "#)
            .expect("the recreate has a failure branch");
        let restore = failure
            .find(r#"mv "$$PREV" "$$WORKDIR/.env""#)
            .expect("restores .env");
        let again = failure.find("recreate").expect("starts the service again");
        let settle = failure.find("settle failed").expect("reports the failure");
        assert!(restore < again && again < settle, "{failure}");
    }
}
