// SPDX-License-Identifier: AGPL-3.0-only
//! The core⇄poller bus, as an operator sees it (ADR-065) — Settings ▸ Pollers.
//!
//! Four endpoints: read the certificate remote sites must pin, mint a replacement covering a new
//! site's address, restart the bus so it serves that replacement, and turn acceptance of
//! remote-site pollers on or off.
//!
//! ## Why this is a screen at all
//!
//! Job messages carry **plaintext device credentials** (ADR-020), so a bus that leaves the host has
//! to be TLS-encrypted and authenticated before it does. The shipped procedure for that was an
//! `openssl` invocation, a hand edit of two blocks in `docker-compose.deploy.yml`, and one shared
//! password copied to every site — and the hand edits are **erased by the next upgrade** (ADR-050
//! decision 5 reinstalls the composition from the target image), after which the central stack keeps
//! working and only the remote sites go silent. Moving the whole thing behind these endpoints is
//! what removes the class of failure, not just the typing.
//!
//! ## All four take `RequireManageSystem`
//!
//! This is deployment infrastructure, the same class as TLS and upgrades — and the switch reaches
//! the updater sidecar, which holds the Docker socket. An Admin is unscoped by construction, so
//! there is nothing for group scoping to narrow. Authorization runs **before** availability
//! (`Require*` first, then the extractors) so an unauthenticated prober cannot learn from the
//! difference between 401 and 503 whether this deployment has a bus certificate store.
//!
//! ## The response carries the certificate and never the key
//!
//! Same asymmetry as `api/webtls.rs`, and here it is the point rather than a nicety: the certificate
//! **is** what a remote site needs as its `YAGRA_BUS_CA_FILE`, so it has to come back and be
//! copyable. The private key has no such use and never leaves the server.

use axum::{
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use utoipa::OpenApi;

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, BusTls, Caller, RequireManageSystem, Upgrade};
use super::ApiState;
use crate::certs::bus_cert::BusTlsView;
use crate::certs::server_cert::CertError;
use yagra_ops::upgrade::Command;

#[derive(OpenApi)]
#[openapi(paths(get_bus, regenerate_bus_cert, restart_bus, set_bus_remote))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/settings/bus", get(get_bus))
        .route(
            "/api/v1/settings/bus/certificate",
            post(regenerate_bus_cert),
        )
        .route("/api/v1/settings/bus/restart", post(restart_bus))
        .route("/api/v1/settings/bus/remote", put(set_bus_remote))
}

/// How many characters the generated bus passwords carry.
///
/// 32 characters of `[A-Za-z0-9]` is ~190 bits. They are typed by nobody — the poller's arrives in a
/// generated `.env` — so there is no length worth trading entropy for, and the ceiling is the
/// updater request file's own 128-byte field cap.
const BUS_SECRET_LEN: usize = 32;

/// The bus, as Settings ▸ Pollers shows it.
//
// Every `///` in this file is published verbatim to API clients and into the generated site
// reference, so rationale goes in `//` notes like this one.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct BusResponse {
    /// The certificate the bus serves, or `null` if none has been established yet.
    // `null` rather than a 404: a deployment whose bus-cert one-shot has not run has none, and the
    // card should render its waiting state rather than an error.
    certificate: Option<BusTlsView>,
    /// Whether this core is talking to the bus over TLS, which is what accepting remote-site
    /// pollers requires.
    // Derived from core's own connection rather than from a stored setting, deliberately: it reports
    // what is *running*. A stored flag would keep saying "on" after an upgrade reverted the
    // composition, which is precisely the failure this feature exists to remove.
    remote_enabled: bool,
    /// Whether the switch below can be operated. `false` means the updater sidecar that performs it
    /// is not deployed, is switched off, or has stopped reporting — the certificate is still
    /// readable, but turning remote acceptance on or off needs a shell on the host.
    can_switch: bool,
    /// Whether the bus can be restarted from here so that it serves a reissued certificate.
    /// `false` in every case `can_switch` is, and also when this deployment's updater is too old
    /// to know the operation.
    can_restart: bool,
}

/// Which names a regenerated bus certificate should cover.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct BusCertRegenerate {
    /// Hostnames and IP addresses remote pollers will dial, added to the deployment's internal
    /// defaults. A poller's connection fails unless the exact address it dials is present, so this
    /// is the field that decides whether a new site can connect.
    #[serde(default)]
    names: Vec<String>,
}

/// Turn acceptance of remote-site pollers on or off.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct BusRemoteRequest {
    /// `true` encrypts and authenticates the bus and publishes its port; `false` returns it to the
    /// internal-only plaintext bus and stops every remote poller from connecting.
    enabled: bool,
    /// Hostnames and IP addresses remote pollers will dial. Used to reissue the certificate before
    /// the bus restarts, so the names are already right when it comes back. Ignored when disabling.
    #[serde(default)]
    names: Vec<String>,
}

/// What the switch returns. The poller secret appears **once**.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct BusRemoteAccepted {
    /// Identifier for this change, matching the run reported by the upgrade status endpoint.
    id: String,
    /// The fleet-wide maintenance window opened for the duration, or `null` if one could not be
    /// opened. Monitoring stops for as long as the bus is being recreated.
    maintenance_window_id: Option<String>,
    /// The bootstrap secret a remote poller presents when it connects, shown **once**. Store it
    /// now — it is written into the deployment's environment and is never returned again.
    // Deliberately the same shape as a personal access token: generated here, displayed once, never
    // readable afterwards. The alternative — an endpoint that returns it on demand — would be a
    // secret any Admin session could re-read at any time, which is worse than the copy the operator
    // makes deliberately. `null` when disabling, where there is nothing to hand out.
    poller_secret: Option<String>,
    /// The certificate a remote poller must pin as its `YAGRA_BUS_CA_FILE`, in PEM. `null` when
    /// disabling.
    ca_certificate: Option<String>,
}

/// What restarting the bus returns.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct BusRestartAccepted {
    /// Identifier for this change, matching the run reported by the upgrade status endpoint.
    id: String,
    /// The fleet-wide maintenance window opened for the duration, or `null` if one could not be
    /// opened. Monitoring stops for as long as the bus is being recreated.
    maintenance_window_id: Option<String>,
}

/// The bus certificate and whether this deployment accepts remote-site pollers.
#[utoipa::path(
    get, path = "/api/v1/settings/bus", tag = "pollers",
    responses(
        (status = 200, description = "The bus certificate and the remote-acceptance state", body = BusResponse),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no bus certificate store", body = super::error::ErrorBody),
    ),
)]
async fn get_bus(
    _guard: RequireManageSystem,
    bus: BusTls,
    upgrade: Option<Upgrade>,
) -> ApiResult<Json<BusResponse>> {
    let certificate = bus.view().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "read the bus certificate",
            "failed to read the bus certificate",
        )
    })?;
    let can_switch = switch_ready(upgrade.as_deref()).await;
    Ok(Json(BusResponse {
        certificate,
        remote_enabled: remote_enabled(),
        can_switch,
        can_restart: can_switch && upgrade.as_deref().is_some_and(knows_restart),
    }))
}

/// Mint a new bus certificate covering the given names.
#[utoipa::path(
    post, path = "/api/v1/settings/bus/certificate", tag = "pollers",
    request_body = BusCertRegenerate,
    responses(
        (status = 200, description = "Generated and written; the body is the new certificate's details", body = BusResponse),
        (status = 400, description = "A supplied name is not a usable hostname or IP address", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no bus certificate store", body = super::error::ErrorBody),
    ),
)]
async fn regenerate_bus_cert(
    _guard: RequireManageSystem,
    bus: BusTls,
    upgrade: Option<Upgrade>,
    caller: Option<Caller>,
    Json(body): Json<BusCertRegenerate>,
) -> ApiResult<Json<BusResponse>> {
    let names = merge_names(&body.names);
    let by = caller.map(|c| c.0.user_id);
    let certificate = bus.reissue(&names, by).await.map_err(to_api_error)?;
    // No restart here, and no file written either — both are honest rather than lazy.
    // `bus-cert-init` is the only writer of the volume (core mounts it read-only), so the stored
    // row moves ahead of the file and `materialized` reports the gap until the stack is recreated.
    // That changes nothing for the bus: `nats-server` reads its certificate at startup, so it kept
    // serving the previous one until recreation regardless. The card says so; the switch recreates.
    tracing::warn!(
        fingerprint = %certificate.fingerprint_sha256,
        sans = ?certificate.sans,
        "the bus certificate was reissued — every remote poller must be given the new one, and the \
         bus serves it only after it is restarted"
    );
    let can_switch = switch_ready(upgrade.as_deref()).await;
    Ok(Json(BusResponse {
        certificate: Some(certificate),
        remote_enabled: remote_enabled(),
        can_switch,
        can_restart: can_switch && upgrade.as_deref().is_some_and(knows_restart),
    }))
}

/// Restart the bus so that it serves the stored certificate.
///
/// A reissued certificate is stored at once and served only after the bus has been restarted. This
/// restarts it and changes nothing else: the certificate is not reissued again, and the secret
/// pollers connect with stays the same. The bus, this core and the co-located poller are recreated,
/// so monitoring stops for as long as that takes. A fleet-wide maintenance window is opened first.
// Its own operation rather than `PUT …/remote` with `enabled: true`, which reissues the certificate
// and draws a new shared secret: pressed after a reissue, that would void the file the operator had
// just handed to the sites, and cut off every site on the shared secret (ADR-065 Inc.11).
#[utoipa::path(
    post, path = "/api/v1/settings/bus/restart", tag = "pollers",
    responses(
        (status = 202, description = "Accepted; the bus is being recreated and this core will restart", body = BusRestartAccepted),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "An upgrade or another bus change is already running", body = super::error::ErrorBody),
        (status = 503, description = "No updater is deployed, it is switched off, or it is too old to restart the bus (`bus_restart_unsupported`)", body = super::error::ErrorBody),
    ),
)]
async fn restart_bus(
    _guard: RequireManageSystem,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
) -> ApiResult<(axum::http::StatusCode, Json<BusRestartAccepted>)> {
    let now = chrono::Utc::now().timestamp();
    super::upgrade::reachable(&upgrade, now).await?;
    if !knows_restart(&upgrade) {
        return Err(ApiError::unavailable(
            "bus_restart_unsupported",
            "this deployment's updater is too old to restart the bus; upgrade first",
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
            window_name: "Restarting the bus".to_owned(),
            window_at: super::upgrade::WindowAt::HandOff,
            command: Command::Bus,
            id: id.clone(),
            tag: None,
            by: by.clone(),
            now,
            extra: vec![("bus_mode".to_owned(), "restart".to_owned())],
            what: "hand the bus restart to the updater",
        },
    )
    .await?;
    super::upgrade::settle_if_this_core_stays(upgrade.0, admin.0, id.clone());
    tracing::warn!(run = %id, by = %by, "bus restart requested; the bus and core will restart");
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(BusRestartAccepted {
            id,
            maintenance_window_id: window.map(|w| w.to_string()),
        }),
    ))
}

/// Turn acceptance of remote-site pollers on or off.
///
/// The bus, this core and the co-located poller are all recreated, so monitoring stops for as long
/// as that takes. A fleet-wide maintenance window is opened first.
#[utoipa::path(
    put, path = "/api/v1/settings/bus/remote", tag = "pollers",
    request_body = BusRemoteRequest,
    responses(
        (status = 202, description = "Accepted; the bus is being recreated and this core will restart", body = BusRemoteAccepted),
        (status = 400, description = "Enabling without an address remote pollers can dial", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "An upgrade or another bus change is already running", body = super::error::ErrorBody),
        (status = 503, description = "No updater is deployed, or it is switched off", body = super::error::ErrorBody),
    ),
)]
async fn set_bus_remote(
    _guard: RequireManageSystem,
    bus: BusTls,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
    Json(body): Json<BusRemoteRequest>,
) -> ApiResult<(axum::http::StatusCode, Json<BusRemoteAccepted>)> {
    // The updater's own four refusals, verbatim from the upgrade path — including the 409 that
    // stops a second click from recreating the stack underneath the first. Shared rather than
    // re-derived: a second copy is how one path ends up missing one of them.
    super::upgrade::reachable(&upgrade, chrono::Utc::now().timestamp()).await?;

    let by = caller
        .as_ref()
        .map_or_else(|| "unknown".to_owned(), |c| c.0.username.clone());
    let id = uuid::Uuid::new_v4().to_string();

    let names = merge_names(&body.names);
    if body.enabled && body.names.iter().all(|n| n.trim().is_empty()) {
        return Err(ApiError::bad_request(
            "missing_address",
            "give the hostname or IP address remote pollers will dial — their connection fails \
             unless it is in the certificate",
        ));
    }

    // 🚨 Everything from the first write on runs in a task of its own (ADR-172 decision 4). A tab
    // closed mid-way used to drop the handler wherever it stood: a reissued certificate the running
    // bus does not serve, or — worse — a fleet-wide maintenance window with no request behind it,
    // pausing every judgement for the window's whole bound with nothing to close it. The task finishes the
    // change whoever is left waiting for the answer.
    let enabled = body.enabled;
    let by_id = caller.as_ref().map(|c| c.0.user_id);
    let (bus, upgrade, admin) = (bus.0, upgrade.0, admin.0);
    let (run_id, run_by) = (id.clone(), by.clone());
    let change = async move {
        // Reissue BEFORE the bus restarts, so the certificate it comes back serving already covers
        // the site. Doing it afterwards would need a second restart, and the operator would have
        // watched monitoring stop twice for one change.
        let (poller_secret, ca_certificate, extra) = if enabled {
            let cert = bus.reissue(&names, by_id).await.map_err(to_api_error)?;
            // 🚨 Before the bus changes, not after: turning this on also turns poller
            // auto-registration off (ADR-065 Inc.7), because from then on the Auth Callout is what
            // refuses an id nobody registered. The pollers inside this composition bypass the
            // callout on a static account, so they are never refused — they would simply stop
            // being able to *appear*. On a fresh deployment where this switch is the first thing
            // pressed, that is a fleet with no poller rows and therefore no assignments, on a
            // deployment that has just been told the change succeeded.
            //
            // The updater is the only thing that knows which ids are local; core cannot work it
            // out, because nothing on the bus says which compose project a poller belongs to.
            // Failure is logged and ignored: this is preparation for the change, not the change.
            //
            // WARNING: this moment is necessary and NOT sufficient (ADR-065 Inc.8). It adopts the
            // ids that exist right now; an upgrade later replaces the composition without anyone
            // pressing this switch, so `run_live` runs the same adoption at every start.
            match crate::fleet::pollers::register_local(&admin.pollers, &upgrade).await {
                Ok(Some((created, known))) => tracing::info!(
                    created,
                    known,
                    "registered the pollers this deployment owns, before the callout refuses unknown ids"
                ),
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    error = %e,
                    "could not pre-register the co-located pollers; one never seen stays hidden"
                ),
            }
            let core_secret = random_secret();
            let poller_secret = random_secret();
            (
                Some(poller_secret.clone()),
                Some(cert.certificate),
                vec![
                    ("bus_mode".to_owned(), "on".to_owned()),
                    ("bus_core_password".to_owned(), core_secret),
                    ("bus_poller_password".to_owned(), poller_secret),
                ],
            )
        } else {
            (None, None, vec![("bus_mode".to_owned(), "off".to_owned())])
        };

        let window = super::upgrade::hand_off(
            std::sync::Arc::clone(&upgrade),
            std::sync::Arc::clone(&admin.maintenance),
            super::upgrade::Handoff {
                window_name: if enabled {
                    "Enabling remote pollers"
                } else {
                    "Disabling remote pollers"
                }
                .to_owned(),
                // Nothing long runs before this restart, so the window opens at the hand-off
                // (ADR-050 Inc.9, decision 31).
                window_at: super::upgrade::WindowAt::HandOff,
                command: Command::Bus,
                id: run_id.clone(),
                tag: None,
                by: run_by,
                now: chrono::Utc::now().timestamp(),
                extra,
                what: "hand the bus change to the updater",
            },
        )
        .await?;
        super::upgrade::settle_if_this_core_stays(upgrade, admin, run_id);
        Ok::<_, ApiError>((window, poller_secret, ca_certificate))
    };
    let (window, poller_secret, ca_certificate) = tokio::spawn(change).await.map_err(|e| {
        ApiError::from_internal(
            &e,
            "change remote-poller acceptance",
            "failed to hand the bus change to the updater",
        )
    })??;
    tracing::warn!(
        run = %id, enabled = body.enabled, by = %by,
        "remote-poller acceptance change requested; the bus and core will restart"
    );

    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(BusRemoteAccepted {
            id,
            maintenance_window_id: window.map(|w| w.to_string()),
            poller_secret,
            ca_certificate,
        }),
    ))
}

/// Can the switch be operated right now?
///
/// The same question [`set_bus_remote`] refuses on, asked without a reason string — the card draws
/// the control from this, and refusing with a message is the `PUT`'s job. `Option` because a
/// deployment with no updater can still read its certificate and hand it to a site that was
/// configured from the command line; only the switch needs the sidecar.
async fn switch_ready(upgrade: Option<&yagra_ops::upgrade::UpgradeRepo>) -> bool {
    match upgrade {
        Some(u) => super::upgrade::reachable(u, chrono::Utc::now().timestamp())
            .await
            .is_ok(),
        None => false,
    }
}

/// Does the running updater say it knows how to restart the bus without changing it?
fn knows_restart(upgrade: &yagra_ops::upgrade::UpgradeRepo) -> bool {
    upgrade.heartbeat().is_some_and(|h| h.bus_restart)
}

/// Is this core's own bus connection encrypted?
///
/// Reads `YAGRA_BUS_URL`, which the composition sets per service. Reporting the running state rather
/// than a stored intent is the whole point — see [`BusResponse::remote_enabled`].
fn remote_enabled() -> bool {
    crate::config::bus_url_from_env()
        .unwrap_or_default()
        .trim()
        .starts_with("tls://")
}

/// Operator-supplied names plus the internal defaults, deduplicated.
///
/// The defaults are never dropped: without `nats` in the SAN list the co-located core and poller
/// stop being able to reach their own bus the moment TLS comes on, which reads as "the switch broke
/// everything" rather than "one name is missing".
fn merge_names(supplied: &[String]) -> Vec<String> {
    let mut names = crate::certs::bus_cert::default_names();
    for n in supplied.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        if !names.iter().any(|existing| existing == n) {
            names.push(n.to_owned());
        }
    }
    names
}

/// A bus password: `[A-Za-z0-9]`, and **the first character is always a letter**.
///
/// The charset is not aesthetic. The value travels through the updater's `key=value` request file
/// and is then written into a `.env` the shell reads, so anything a shell or a parser could treat
/// specially is one place for the two to disagree. Alphanumerics cannot.
///
/// 🚨 **The leading letter is a third reader, and it is the one that had never been tried.** The
/// `.env` value is substituted into `nats-server.conf` as `password: $YAGRA_NATS_POLLER_PASSWORD`,
/// and nats-server **parses what it substitutes**. A value starting with a digit begins a number
/// and then hits a letter, so the server refuses to start; a value that is *all* digits parses as
/// an integer and crashes it on the type assertion. Measured on a lab deployment, 2026-08-25:
///
/// | drawn | nats-server |
/// |---|---|
/// | `1t1iwRhYTBq3xyPqOAKx4rgd` | `variable reference … could not be parsed` |
/// | `Xt1iwRhYTBq3xyPqOAKx4rgd` | starts |
/// | `9999999999999999` | `interface conversion: interface {} is int64, not string` |
///
/// Uniform over 62 characters that is a **10/62 chance per password**, two passwords per switch —
/// so roughly **three in ten** attempts to accept remote pollers would have left the bus dead, with
/// core retrying a DNS name that has no container behind it. Nothing had ever run this
/// configuration, so nothing had ever drawn from it.
fn random_secret() -> String {
    use rand::Rng;
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    std::iter::once(LETTERS[rng.gen_range(0..LETTERS.len())] as char)
        .chain((1..BUS_SECRET_LEN).map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char))
        .collect()
}

/// Map a store failure to a status.
///
/// Everything [`CertError`] describes is a name the operator typed, so it is a 400 carrying the
/// module's own text. Anything else is the database, and says nothing about itself (security.md).
fn to_api_error(e: anyhow::Error) -> ApiError {
    match e.downcast_ref::<CertError>() {
        Some(cert) => ApiError::bad_request("invalid_certificate", cert.to_string()),
        None => ApiError::from_internal(
            e.as_ref(),
            "store the bus certificate",
            "failed to store the bus certificate",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::{private_state, public_state};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};

    /// Every route this module serves, with a body that would be valid if the caller got that far.
    ///
    /// Listed rather than derived, for the same reason `api/upgrade.rs` lists its own: the whole
    /// surface is one permission pair, and one of these routes reaches a container holding the
    /// Docker socket.
    const ROUTES: &[(&str, &str, &str)] = &[
        ("GET", "/api/v1/settings/bus", ""),
        (
            "POST",
            "/api/v1/settings/bus/certificate",
            r#"{"names":["yagra.example.net"]}"#,
        ),
        ("POST", "/api/v1/settings/bus/restart", ""),
        (
            "PUT",
            "/api/v1/settings/bus/remote",
            r#"{"enabled":false,"names":[]}"#,
        ),
    ];

    fn req(method: &str, path: &str, body: &str, token: Option<&str>) -> Request<Body> {
        let mut b = Request::builder()
            .uri(path)
            .method(method)
            .header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        b.body(Body::from(body.to_owned())).expect("request")
    }

    // Authorization before availability, and closed even on a public dashboard: `public_dashboard`
    // opens reads of monitoring data, never the deployment's own key material or its stack.
    #[tokio::test]
    async fn every_bus_route_is_gated_before_availability() {
        for (method, path, body) in ROUTES {
            for st in [private_state(), public_state()] {
                let app = super::super::router(st);
                let res = app
                    .oneshot(req(method, path, body, None))
                    .await
                    .expect("response");
                assert_eq!(
                    res.status(),
                    StatusCode::UNAUTHORIZED,
                    "{method} {path} answered before authenticating"
                );
            }
        }
    }

    #[tokio::test]
    async fn only_manage_system_may_read_or_change_the_bus() {
        for (method, path, body) in ROUTES {
            for role in [Role::Viewer, Role::Operator] {
                let st = private_state();
                let token =
                    st.sessions
                        .issue(uuid::Uuid::new_v4(), Principal::new(role, Scope::All), "u");
                let app = super::super::router(st);
                let res = app
                    .oneshot(req(method, path, body, Some(&token)))
                    .await
                    .expect("response");
                assert_eq!(
                    res.status(),
                    StatusCode::FORBIDDEN,
                    "{method} {path} for {role:?} must be 403, not 401 — the two have to stay \
                     distinguishable, and an Operator manages monitoring, not the deployment"
                );
            }
        }
    }

    /// The defaults are what the co-located core and poller dial. Losing them to an operator's
    /// entry would take the deployment's own bus down while looking like a successful change.
    #[test]
    fn operator_names_are_added_to_the_internal_defaults_never_substituted() {
        let merged = super::merge_names(&["yagra.example.net".to_owned(), "  ".to_owned()]);
        assert!(merged.iter().any(|n| n == "nats"), "{merged:?}");
        assert!(
            merged.iter().any(|n| n == "yagra.example.net"),
            "{merged:?}"
        );
        assert!(
            !merged.iter().any(|n| n.trim().is_empty()),
            "a blank entry became a SAN: {merged:?}"
        );
        // Re-supplying a default must not duplicate it.
        let again = super::merge_names(&["nats".to_owned()]);
        assert_eq!(again.iter().filter(|n| *n == "nats").count(), 1);
    }

    /// The secret is written into a `key=value` file read as root and then into a `.env` a shell
    /// sources. A character either of them treats specially is one place for the two to disagree.
    ///
    /// 🚨 **And there is a third reader: `nats-server.conf` substitutes it and then _parses_ it.**
    /// A password starting with a digit stops the bus from starting at all — measured, and at
    /// 10/62 per password it is not a corner case but roughly three switch attempts in ten. The
    /// first character must be a letter, and 512 draws is enough that a regression from a uniform
    /// alphabet would have to be spectacularly unlucky to pass.
    #[test]
    fn a_generated_bus_secret_is_alphanumeric_and_long_enough() {
        for _ in 0..512 {
            let s = super::random_secret();
            assert_eq!(s.len(), super::BUS_SECRET_LEN);
            assert!(
                s.chars().all(|c| c.is_ascii_alphanumeric()),
                "generated `{s}`, which the request-file charset would refuse"
            );
            assert!(
                s.starts_with(|c: char| c.is_ascii_alphabetic()),
                "generated `{s}`; nats-server parses a digit-leading password as a number and \
                 refuses to start"
            );
        }
        // The rest of the value must still be drawn from the full alphabet — a fix that dropped
        // digits everywhere would satisfy the assertion above while quietly shrinking the keyspace.
        let drawn: String = (0..512).map(|_| super::random_secret()).collect();
        assert!(
            drawn.chars().any(|c| c.is_ascii_digit()),
            "no digit in 512 draws — the alphabet has been narrowed, not just its first character"
        );
        assert_ne!(
            super::random_secret(),
            super::random_secret(),
            "two draws were identical"
        );
    }

    /// The bus change must recreate **`web`**, and the reason is not that web reads any of the
    /// variables it rewrites — it reads none of them.
    ///
    /// Recreating core moves it to a new container address, and nginx used to look that up once, at
    /// startup: a `web` left running kept dialling the old one, so the page still loaded and every
    /// API call answered 502 (measured on a lab deployment, 2026-08-25). nginx looks the address up
    /// again now (`web/docker-entrypoint.d/35-yagra-upstream.sh`), but only on Docker's own DNS, so
    /// recreating it here stays as the certain way.
    #[test]
    fn the_bus_change_recreates_the_web_edge_that_caches_cores_address() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let line = compose
            .lines()
            .find(|l| l.contains("up -d $$FRESH bus-init"))
            .expect("the bus change still recreates the bus services");
        for svc in ["nats", "core", "poller", "web"] {
            assert!(
                line.contains(&format!(" {svc}")),
                "the bus change does not recreate `{svc}`. For `web` that is not an omission of \
                 something it reads — it is nginx holding core's previous address and answering \
                 502 to every API call afterwards. Offending line: {line}"
            );
        }
    }

    /// The updater's half of the restart (ADR-065 Inc.11): it declares the mode, accepts it, changes
    /// no variable for it, and forces the recreate. Without the force compose finds nothing changed
    /// and leaves the bus on the old certificate while the run reports success.
    #[test]
    fn the_updater_restarts_the_bus_without_changing_a_variable() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        assert!(compose.contains(r#""bus_restart":true"#), "not declared");
        assert!(
            compose.contains(r#"case "$$BUSMODE" in on|off|restart) ;;"#),
            "the updater refuses the mode core sends"
        );
        let arm = compose
            .split_once(r#"if [ "$$MODE" = "restart" ]; then"#)
            .expect("the bus script has a restart branch")
            .1
            .split_once(r#"elif [ "$$MODE" = "on" ]"#)
            .expect("…followed by the switch-on branch")
            .0;
        assert!(arm.contains("FRESH=--force-recreate"), "{arm}");
        assert!(!arm.contains("set_env"), "a restart rewrites .env: {arm}");
    }

    /// Neither change of the bus nor of flow reception may change the version. `.env` is not where it
    /// is: an upgrade and `/flashdeploy` both pass the tag on the command line. A restart that read
    /// `.env` brought a lab deployment up on an image three months old, and core stayed down.
    #[test]
    fn a_change_that_recreates_services_keeps_the_running_version() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script")
            .replace("\r\n", "\n");
        for name in ["BUS", "RECEPTION"] {
            let body = compose
                .split_once(&format!("{name}=$$(cat <<'{name}'\n"))
                .expect("the procedure opens")
                .1
                .split_once(&format!("\n        {name}\n"))
                .expect("the procedure closes")
                .0;
            let read = body
                .find(r#"IMG=$$(docker inspect -f '{{.Config.Image}}'"#)
                .unwrap_or_else(|| panic!("{name} does not read the running version"));
            let first_write = body
                .find("set_env YAGRA_")
                .expect("the procedure writes .env");
            assert!(
                read < first_write,
                "{name} writes .env before it can refuse"
            );
            let ups: Vec<&str> = body
                .lines()
                .filter(|l| l.contains(r#"( cd "$$WORKDIR" &&"#) && l.contains(" up -d "))
                .collect();
            assert_eq!(ups.len(), 1, "{name}: {ups:?}");
            assert!(
                ups[0].contains(
                    r#"YAGRA_IMAGE_REPO="$$REPO" YAGRA_IMAGE_TAG="$$TAG" YAGRA_PULL_POLICY=missing docker compose"#
                ),
                "{name} recreates services without naming the running version: {}",
                ups[0]
            );
        }
    }

    /// The mirror this feature creates: **core draws the password, the updater decides whether to
    /// install it.** Two expressions of one rule, in two languages, and nothing else compares them.
    ///
    /// The direction that fails silently is a generator drifting *wider* than the validator: every
    /// draw that happens to land outside is a switch the operator clicks and watches be rejected,
    /// with a message about a "malformed bus password" they did not type. The other direction is
    /// worse and is what bug 4 was — a validator wider than what nats-server can actually parse.
    ///
    /// So this runs the updater's **actual** regex, read out of the composition, over real draws.
    #[test]
    fn the_updater_accepts_every_password_core_can_draw() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        // Anchored on the *refusal*, then walked back to the test it belongs to — so this cannot
        // drift onto some other `grep -Eq` in the script and start pinning the wrong rule.
        let lines: Vec<&str> = compose.lines().collect();
        let refusal = lines
            .iter()
            .position(|l| l.contains(r#"reject "$$ID" "malformed bus password""#))
            .expect("the updater still refuses a malformed bus password");
        let line = lines[..refusal]
            .iter()
            .rposition(|l| l.contains("grep -Eq"))
            .map(|i| lines[i])
            .expect("the refusal is preceded by the test it belongs to");
        let pattern = line
            .split('\'')
            .nth(1)
            .expect("the check's pattern is single-quoted")
            .replace("$$", "$");
        let re = regex::Regex::new(&pattern)
            .unwrap_or_else(|e| panic!("the updater's pattern is not a regex: {pattern} — {e}"));

        for _ in 0..256 {
            let s = super::random_secret();
            assert!(
                re.is_match(&s),
                "the updater would refuse `{s}`, which core just drew (pattern {pattern})"
            );
        }
        // The accept side alone would pass against `.*`. These are the two shapes nats-server was
        // measured to reject, so the validator has to reject them too.
        for bad in ["1t1iwRhYTBq3xyPqOAKx4rgd", "9999999999999999"] {
            assert!(
                !re.is_match(bad),
                "the updater would install `{bad}`, and nats-server does not start with it \
                 (pattern {pattern})"
            );
        }
    }
    // ── An accepted write (ADR-115) ──────────────────────────────────────────────────

    /// Regenerating the bus certificate stores one, and stores exactly one.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn regenerating_the_bus_certificate_stores_it(pool: sqlx::PgPool) {
        use crate::api::tests_support::{account_token, live_state, send};
        let st = live_state(pool.clone()).await;
        // An account that exists: the row records who issued the certificate, and that column
        // is a foreign key into `users`. A session for an id with no row answers 500.
        let (tok, _) = account_token(&st, "fixture-admin", yagra_common::Role::Admin).await;
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/settings/bus/certificate",
            &tok,
            Some(serde_json::json!({ "names": ["yagra.invalid", "10.0.0.1"] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(yagra_base::pgtest::rows(&pool, "bus_tls_config").await, 1);
    }

    /// Restarting the bus is accepted, asks for a restart and nothing else, and leaves the stored
    /// certificate alone. An updater that does not declare the mode is never asked.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn restarting_the_bus_hands_over_a_restart_and_keeps_the_certificate(pool: sqlx::PgPool) {
        use crate::api::tests_support::{
            a_refused_run_gives_monitoring_back, account_token, live_state_with_upgrade_dir, send,
        };
        let dir = std::env::temp_dir().join(format!("yagra-bus-api-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("make the hand-off dir");
        let heartbeat = |declared: &str| {
            let now = chrono::Utc::now().timestamp();
            std::fs::write(
                dir.join("current.json"),
                format!(
                    r#"{{"written_at":{now},"repo":"r","check_interval_secs":86400,"allow_bundle":false,"paused":false,"local_pollers":[]{declared}}}"#
                ),
            )
            .expect("write the heartbeat");
        };
        heartbeat("");
        let st = live_state_with_upgrade_dir(pool, dir.clone()).await;
        let (tok, _) = account_token(&st, "fixture-admin", Role::Admin).await;
        let (status, reissued) = send(
            &st,
            "POST",
            "/api/v1/settings/bus/certificate",
            &tok,
            Some(serde_json::json!({ "names": ["yagra.invalid"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reissued}");
        assert_eq!(reissued["can_restart"], false);

        let path = "/api/v1/settings/bus/restart";
        let (status, body) = send(&st, "POST", path, &tok, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"]["code"], "bus_restart_unsupported");
        assert!(!dir.join("request").exists(), "an old updater was asked");

        heartbeat(r#","bus_restart":true"#);
        let (status, body) = send(&st, "POST", path, &tok, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert!(body["maintenance_window_id"].is_string(), "{body}");
        let request = std::fs::read_to_string(dir.join("request")).expect("request written");
        assert!(request.contains("command=bus\n"), "{request}");
        assert!(request.contains("bus_mode=restart\n"), "{request}");
        assert!(!request.contains("password"), "{request}");

        let (_, after) = send(&st, "GET", "/api/v1/settings/bus", &tok, None).await;
        assert_eq!(after["can_restart"], true);
        assert_eq!(
            after["certificate"]["fingerprint_sha256"],
            reissued["certificate"]["fingerprint_sha256"],
            "the restart reissued the certificate the sites were just given"
        );
        a_refused_run_gives_monitoring_back(&st, &dir, &body).await;

        // The switch hands over through the same procedure, and owes the same.
        let path = "/api/v1/settings/bus/remote";
        let off = Some(serde_json::json!({ "enabled": false, "names": [] }));
        let (status, body) = send(&st, "PUT", path, &tok, off).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        a_refused_run_gives_monitoring_back(&st, &dir, &body).await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
