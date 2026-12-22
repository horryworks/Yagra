// SPDX-License-Identifier: AGPL-3.0-only
//! Yagra Census — read-only place-tree and prefix import (ADR-286 Inc.1).
//!
//! Seven routes, the NetBox set's shape (`api/netbox.rs`): list / create / update / delete a
//! configured server, test a connection before it is saved, ask for a sync now, and preview what a
//! shallower folder depth would remove. Reads are `View`, writes are `ManageConfig`. Everything
//! but the list refuses a folder-scoped caller ([`tree_sync_is_deployment_wide`]).
//!
//! The same three guards as NetBox, through the same code: [`yagra_netbox::validate_base_url`]
//! (SSRF), [`yagra_netbox::validate_ca_pem`] (a key pasted as a certificate), and
//! [`upstream_error`] (upstream detail is logged, never returned — it could carry the token).
//!
//! Two differences. The token is **optional** (Census has none to give yet). And a save that makes
//! the depth shallower **removes folders** — the preview route is what the settings page reads to
//! say how many, at the moment of the save (ADR-286 decision 4).

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, RequireView, Scoped};
use super::scope::tree_sync_is_deployment_wide;
use super::ApiState;
use axum::{
    extract::{Path, Query},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yagra_base::secrets::KIND_CENSUS_TOKEN;
use yagra_census::{
    CensusClient, CensusRepo, CensusServer, DepthRemoval, FolderDepth, ServerSettings,
};

/// Bounds on the operator-set cadence — the NetBox form's contract.
const MIN_INTERVAL_SECS: i32 = 60;
const MAX_INTERVAL_SECS: i32 = 86_400;

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_census_servers,
    create_census_server,
    update_census_server,
    delete_census_server,
    test_census_connection,
    sync_census_server,
    census_depth_preview
))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/census/servers",
            get(list_census_servers).post(create_census_server),
        )
        .route(
            "/api/v1/census/servers/:id",
            axum::routing::put(update_census_server).delete(delete_census_server),
        )
        .route("/api/v1/census/servers/:id/sync", post(sync_census_server))
        .route(
            "/api/v1/census/servers/:id/depth-preview",
            get(census_depth_preview),
        )
        .route("/api/v1/census/test", post(test_census_connection))
}

/// How deep the Census place tree becomes folders (ADR-286 decision 4). Everything down to Site
/// always does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CensusFolderDepth {
    Site,
    Building,
    Room,
}

impl CensusFolderDepth {
    const fn domain(self) -> FolderDepth {
        match self {
            Self::Site => FolderDepth::Site,
            Self::Building => FolderDepth::Building,
            Self::Room => FolderDepth::Room,
        }
    }

    const fn of(d: FolderDepth) -> Self {
        match d {
            FolderDepth::Site => Self::Site,
            FolderDepth::Building => Self::Building,
            FolderDepth::Room => Self::Room,
        }
    }
}

fn upstream_error(what: &str, e: &anyhow::Error) -> ApiError {
    tracing::warn!(error = %e, "census {what} failed");
    ApiError::bad_gateway(
        "census_upstream",
        format!("the Yagra Census {what} call failed; see the core log for detail"),
    )
}

fn no_server(id: Uuid) -> ApiError {
    ApiError::not_found(
        "census_server_not_found",
        format!("no Yagra Census server {id}"),
    )
}

fn internal(what: &'static str) -> impl Fn(anyhow::Error) -> ApiError {
    move |e| {
        ApiError::from_internal(
            e.as_ref(),
            what,
            "the Yagra Census settings could not be read or written",
        )
    }
}

/// A token as it will be sent, or `None` for "no token": empty after trimming is no token.
fn token_of(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|t| !t.is_empty())
}

/// Validate what a create and an update share, so the two cannot drift apart.
fn validated_common(
    name: &str,
    base_url: &str,
    ca_cert_pem: Option<&str>,
    sync_interval_secs: i32,
) -> Result<String, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "name must not be empty",
        ));
    }
    let base = yagra_netbox::validate_base_url(base_url)
        .map_err(|e| ApiError::bad_request(e.code(), e.message()))?;
    if let Some(pem) = ca_cert_pem {
        yagra_netbox::validate_ca_pem(pem)
            .map_err(|m| ApiError::bad_request("invalid_ca_cert", m))?;
    }
    if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&sync_interval_secs) {
        return Err(ApiError::bad_request(
            "invalid_sync_interval",
            format!(
                "sync_interval_secs must be between {MIN_INTERVAL_SECS} and {MAX_INTERVAL_SECS}"
            ),
        ));
    }
    Ok(base)
}

/// Seal a token as a `census_token` credential.
async fn seal(admin: &Admin, name: &str, token: &str) -> Result<Uuid, ApiError> {
    let secret = serde_json::json!({ "token": token }).to_string();
    admin
        .creds
        .create(
            &format!("Yagra Census: {}", name.trim()),
            KIND_CENSUS_TOKEN,
            secret.as_bytes(),
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "seal census token",
                "failed to store the Yagra Census token",
            )
        })
}

/// A configured server as the API exposes it. The token is never here; whether there is one is.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CensusServerView {
    id: Uuid,
    name: String,
    base_url: String,
    /// Whether an API token is stored. The token itself is sealed and never returned.
    has_token: bool,
    ca_cert_pem: Option<String>,
    enabled: bool,
    sync_interval_secs: i32,
    folder_depth: CensusFolderDepth,
    /// Whether a Site's folder name starts with its Census site code.
    site_code_prefix: bool,
    last_sync_at: Option<String>,
    last_sync_ok: Option<bool>,
    last_sync_error: Option<String>,
    /// Folders this server made that its last successful run no longer saw. Never auto-deleted.
    missing_folders: usize,
    /// A "Sync now" not finished yet, or a run in flight; `null` when neither.
    sync: Option<CensusSyncView>,
    /// Active sites the last successful run wrote as folders, or `null` before one has run.
    last_sync_sites: Option<i32>,
    /// True while NetBox-made folders exist: this version cannot take them over yet, so no Census
    /// server syncs (ADR-286 Inc.1) — running would give a site one folder from each source.
    blocked_by_netbox: bool,
}

/// "Sync now" and the run it starts.
#[derive(Debug, Default, Serialize, utoipa::ToSchema)]
pub(crate) struct CensusSyncView {
    requested_at: Option<String>,
    started_at: Option<String>,
}

impl CensusSyncView {
    fn of(s: &CensusServer) -> Option<Self> {
        if s.sync_requested_at.is_none() && s.sync_started_at.is_none() {
            return None;
        }
        Some(Self {
            requested_at: s.sync_requested_at.map(|t| t.to_rfc3339()),
            started_at: s.sync_started_at.map(|t| t.to_rfc3339()),
        })
    }
}

/// The configured servers as the API exposes them — the one seam the route and `get_config`'s
/// `census_servers` kind both call (ADR-042 read parity).
pub(crate) async fn server_views(repo: &CensusRepo) -> Result<Vec<CensusServerView>, ApiError> {
    let servers = repo.list().await.map_err(internal("list census servers"))?;
    let blocked = repo
        .netbox_folders_present()
        .await
        .map_err(internal("read netbox folders"))?;
    let mut out = Vec::with_capacity(servers.len());
    for s in &servers {
        let missing = repo
            .count_missing(s.id)
            .await
            .map_err(internal("count census missing folders"))?;
        out.push(CensusServerView {
            id: s.id,
            name: s.name.clone(),
            base_url: s.base_url.clone(),
            has_token: s.credential_id.is_some(),
            ca_cert_pem: s.ca_cert_pem.clone(),
            enabled: s.enabled,
            sync_interval_secs: s.sync_interval_secs,
            folder_depth: CensusFolderDepth::of(s.depth()),
            site_code_prefix: s.site_code_prefix,
            last_sync_at: s.last_sync_at.map(|t| t.to_rfc3339()),
            last_sync_ok: s.last_sync_ok,
            last_sync_error: s.last_sync_error.clone(),
            missing_folders: missing,
            sync: CensusSyncView::of(s),
            last_sync_sites: s.last_sync_sites,
            blocked_by_netbox: blocked,
        });
    }
    Ok(out)
}

#[utoipa::path(
    get, path = "/api/v1/census/servers", tag = "census",
    responses(
        (status = 200, description = "Every configured Yagra Census server. The API token is never included", body = Vec<CensusServerView>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_census_servers(
    _guard: RequireView,
    admin: Admin,
) -> ApiResult<Json<Vec<CensusServerView>>> {
    Ok(Json(server_views(&admin.census).await?))
}

const fn default_interval() -> i32 {
    3600
}

const fn default_depth() -> CensusFolderDepth {
    CensusFolderDepth::Site
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct CreateCensusServerReq {
    name: String,
    /// The Census WebUI or API address, e.g. `https://census.example.com`. A pasted `/api/...`
    /// path is cut off. Checked against the SSRF policy before anything is sent to it.
    base_url: String,
    /// The API token, when Census asks for one. Sealed on arrival and never returned.
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    ca_cert_pem: Option<String>,
    #[serde(default = "default_interval")]
    sync_interval_secs: i32,
    #[serde(default = "default_depth")]
    folder_depth: CensusFolderDepth,
    #[serde(default)]
    site_code_prefix: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CreatedCensusServer {
    id: Uuid,
}

#[utoipa::path(
    post, path = "/api/v1/census/servers", tag = "census",
    request_body = CreateCensusServerReq,
    responses(
        (status = 201, description = "Registered, and its token (if any) sealed", body = CreatedCensusServer),
        (status = 400, description = "Empty name, a base_url that is malformed or refused by the SSRF policy, an invalid CA certificate, or an out-of-range interval", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn create_census_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<CreateCensusServerReq>,
) -> ApiResult<(StatusCode, Json<CreatedCensusServer>)> {
    tree_sync_is_deployment_wide(&scope)?;
    let base = validated_common(
        &body.name,
        &body.base_url,
        body.ca_cert_pem.as_deref(),
        body.sync_interval_secs,
    )?;
    let credential_id = match token_of(body.token.as_deref()) {
        Some(t) => Some(seal(&admin, &body.name, t).await?),
        None => None,
    };
    let id = admin
        .census
        .create(&ServerSettings {
            name: body.name.trim(),
            base_url: &base,
            credential_id,
            ca_cert_pem: Some(body.ca_cert_pem.as_deref()),
            enabled: true,
            sync_interval_secs: body.sync_interval_secs,
            folder_depth: body.folder_depth.domain(),
            site_code_prefix: body.site_code_prefix,
        })
        .await
        .map_err(internal("create census server"))?;
    Ok((StatusCode::CREATED, Json(CreatedCensusServer { id })))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct UpdateCensusServerReq {
    name: String,
    base_url: String,
    /// A replacement token. Omitted or empty keeps the stored one.
    #[serde(default)]
    token: Option<String>,
    /// Forget the stored token, so requests go without one. Ignored when `token` is sent.
    #[serde(default)]
    remove_token: bool,
    /// Three-state, as NetBox's: absent keeps the stored CA, `null` clears it, a string replaces it.
    #[serde(default, deserialize_with = "super::util::deserialize_some")]
    ca_cert_pem: Option<Option<String>>,
    enabled: bool,
    #[serde(default = "default_interval")]
    sync_interval_secs: i32,
    /// ⚠️ A full-document `PUT`: omitting it sets Site. A shallower depth than the stored one
    /// **removes** the Building / Room folders this server made, moving their nodes up. What was
    /// set on those folders (event rules, IP ranges typed by hand) goes with them; read
    /// `GET …/depth-preview` first to say how many.
    #[serde(default = "default_depth")]
    folder_depth: CensusFolderDepth,
    #[serde(default)]
    site_code_prefix: bool,
}

/// What a save removed, so the page can say it.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CensusDepthRemoval {
    /// Folders removed (or that would be): Building / Room folders this server made.
    folders: u64,
    /// Nodes in them, moved (or to be moved) up to the nearest folder that stays.
    nodes: u64,
}

impl From<DepthRemoval> for CensusDepthRemoval {
    fn from(d: DepthRemoval) -> Self {
        Self {
            folders: d.folders,
            nodes: d.nodes,
        }
    }
}

#[utoipa::path(
    put, path = "/api/v1/census/servers/{id}", tag = "census",
    params(("id" = Uuid, Path, description = "The server id")),
    request_body = UpdateCensusServerReq,
    responses(
        (status = 200, description = "Updated. `folders` / `nodes` say what a shallower depth removed — both 0 otherwise", body = CensusDepthRemoval),
        (status = 400, description = "A field failed validation, or `token_required_for_new_address`: base_url names a different scheme, host or port while a token is stored and no replacement was sent — the stored token is never sent to a new address", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn update_census_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateCensusServerReq>,
) -> ApiResult<Json<CensusDepthRemoval>> {
    tree_sync_is_deployment_wide(&scope)?;
    let ca = body.ca_cert_pem.as_ref().and_then(|o| o.as_deref());
    let base = validated_common(&body.name, &body.base_url, ca, body.sync_interval_secs)?;
    let existing = admin
        .census
        .get(id)
        .await
        .map_err(internal("read census server"))?
        .ok_or_else(|| no_server(id))?;
    let new_token = token_of(body.token.as_deref());
    let keeps_token = new_token.is_none() && !body.remove_token && existing.credential_id.is_some();
    // 🚨 A stored token is never sent to a new address (ADR-178 decision 3, NetBox's rule).
    if keeps_token && yagra_netbox::origin_of(&base) != yagra_netbox::origin_of(&existing.base_url)
    {
        return Err(ApiError::bad_request(
            "token_required_for_new_address",
            "base_url points at a different host; enter the API token again to send it there",
        ));
    }
    let credential_id = match new_token {
        Some(t) => Some(seal(&admin, &body.name, t).await?),
        None if body.remove_token => None,
        None => existing.credential_id,
    };
    let removed = admin
        .census
        .update(
            id,
            &ServerSettings {
                name: body.name.trim(),
                base_url: &base,
                credential_id,
                ca_cert_pem: body.ca_cert_pem.as_ref().map(|o| o.as_deref()),
                enabled: body.enabled,
                sync_interval_secs: body.sync_interval_secs,
                folder_depth: body.folder_depth.domain(),
                site_code_prefix: body.site_code_prefix,
            },
        )
        .await
        .map_err(internal("update census server"))?
        .ok_or_else(|| no_server(id))?;
    if removed.folders > 0 {
        tracing::info!(
            server = %id,
            folders = removed.folders,
            nodes = removed.nodes,
            "census: a shallower folder depth removed folders and moved their nodes up"
        );
    }
    Ok(Json(removed.into()))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub(crate) struct DepthPreviewQuery {
    /// The depth the form is about to save.
    folder_depth: CensusFolderDepth,
}

#[utoipa::path(
    get, path = "/api/v1/census/servers/{id}/depth-preview", tag = "census",
    params(("id" = Uuid, Path, description = "The server id"), DepthPreviewQuery),
    responses(
        (status = 200, description = "What saving this depth would remove: folders below it that this server made, and the nodes in them that would move up", body = CensusDepthRemoval),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn census_depth_preview(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
    Query(q): Query<DepthPreviewQuery>,
) -> ApiResult<Json<CensusDepthRemoval>> {
    tree_sync_is_deployment_wide(&scope)?;
    admin
        .census
        .get(id)
        .await
        .map_err(internal("read census server"))?
        .ok_or_else(|| no_server(id))?;
    let d = admin
        .census
        .preview_depth(id, q.folder_depth.domain())
        .await
        .map_err(internal("preview census depth"))?;
    Ok(Json(d.into()))
}

#[utoipa::path(
    delete, path = "/api/v1/census/servers/{id}", tag = "census",
    params(("id" = Uuid, Path, description = "The server id")),
    responses(
        (status = 204, description = "Removed. The folders it created are kept, now hand-maintained; the IP ranges it wrote go with it"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_census_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    tree_sync_is_deployment_wide(&scope)?;
    match admin.census.delete(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(no_server(id)),
        Err(e) => Err(internal("delete census server")(e)),
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct TestCensusReq {
    base_url: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    ca_cert_pem: Option<String>,
}

/// What a connection test found. `reachable` without `authenticated` is "right address, needs a
/// token"; neither is "not a Yagra Census, or not that address".
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct TestCensusResult {
    reachable: bool,
    authenticated: bool,
    /// Census's version, when it said.
    version: Option<String>,
}

#[utoipa::path(
    post, path = "/api/v1/census/test", tag = "census",
    request_body = TestCensusReq,
    responses(
        (status = 200, description = "The probe ran. Check `reachable` and `authenticated`", body = TestCensusResult),
        (status = 400, description = "base_url is malformed or refused by the SSRF policy, or the CA certificate is invalid", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 502, description = "The Census call failed; the detail is logged, never returned", body = super::error::ErrorBody),
    ),
)]
async fn test_census_connection(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    _admin: Admin,
    Json(body): Json<TestCensusReq>,
) -> ApiResult<Json<TestCensusResult>> {
    tree_sync_is_deployment_wide(&scope)?;
    let base = yagra_netbox::validate_base_url(&body.base_url)
        .map_err(|e| ApiError::bad_request(e.code(), e.message()))?;
    if let Some(pem) = body.ca_cert_pem.as_deref() {
        yagra_netbox::validate_ca_pem(pem)
            .map_err(|m| ApiError::bad_request("invalid_ca_cert", m))?;
    }
    let client = CensusClient::new(
        &base,
        token_of(body.token.as_deref()),
        body.ca_cert_pem.as_deref(),
    )
    .map_err(|e| upstream_error("client setup", &e))?;
    let p = client
        .probe()
        .await
        .map_err(|e| upstream_error("about", &e))?;
    Ok(Json(TestCensusResult {
        reachable: p.reachable,
        authenticated: p.authenticated,
        version: p.version,
    }))
}

#[utoipa::path(
    post, path = "/api/v1/census/servers/{id}/sync", tag = "census",
    params(("id" = Uuid, Path, description = "The server id")),
    responses(
        (status = 202, description = "The sync is asked for — or already was. The leader runs it in the background, usually within five seconds", body = CensusSyncView),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 409, description = "`census_server_paused`: the server is paused. `census_blocked_by_netbox`: NetBox-made folders exist, and this version cannot take them over yet", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn sync_census_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<(StatusCode, Json<CensusSyncView>)> {
    tree_sync_is_deployment_wide(&scope)?;
    let server = admin
        .census
        .get(id)
        .await
        .map_err(internal("census sync request"))?
        .ok_or_else(|| no_server(id))?;
    if !server.enabled {
        return Err(ApiError::conflict(
            "census_server_paused",
            "this Yagra Census server is paused; resume it before syncing",
        ));
    }
    if admin
        .census
        .netbox_folders_present()
        .await
        .map_err(internal("read netbox folders"))?
    {
        return Err(ApiError::conflict(
            "census_blocked_by_netbox",
            "NetBox folders exist; this version cannot take them over from NetBox yet",
        ));
    }
    if !admin
        .census
        .request_sync(id)
        .await
        .map_err(internal("census sync request"))?
    {
        return Err(no_server(id));
    }
    let server = admin
        .census
        .get(id)
        .await
        .map_err(internal("census sync request"))?
        .ok_or_else(|| no_server(id))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(CensusSyncView::of(&server).unwrap_or_default()),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::*;
    use super::*;

    #[test]
    fn every_depth_reaches_the_wire_and_back() {
        for d in FolderDepth::ALL {
            let api = CensusFolderDepth::of(*d);
            assert_eq!(api.domain(), *d);
            assert_eq!(
                serde_json::to_value(api).expect("serializes"),
                serde_json::json!(d.as_str())
            );
        }
    }

    #[test]
    fn an_empty_token_is_no_token() {
        assert_eq!(token_of(Some("  \n")), None);
        assert_eq!(token_of(Some(" t ")), Some("t"));
        assert_eq!(token_of(None), None);
    }

    async fn create(st: &ApiState, hdr: &str, body: serde_json::Value) -> String {
        let res = send(st, "POST", "/api/v1/census/servers", hdr, Some(body)).await;
        assert_eq!(res.0, StatusCode::CREATED, "body: {}", res.1);
        res.1["id"].as_str().expect("id").to_owned()
    }

    /// The accepted-write test `api/guards.rs` demands: 201, the row, the token sealed and only
    /// sealed — and a server with no token is a server with no credential.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_census_server_registration_is_accepted_with_or_without_a_token(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Admin);
        create(
            &st,
            &hdr,
            serde_json::json!({
                "name": "lab",
                "base_url": "http://192.0.2.10:8280/api/v1/places",
                "token": "0123456789abcdef",
                "folder_depth": "building",
                "site_code_prefix": true
            }),
        )
        .await;
        create(
            &st,
            &hdr,
            serde_json::json!({ "name": "open", "base_url": "http://192.0.2.11:8280" }),
        )
        .await;
        assert_eq!(yagra_base::pgtest::rows(&pool, "census_servers").await, 2);
        let kind: String = sqlx::query_scalar("SELECT kind FROM credentials")
            .fetch_one(&pool)
            .await
            .expect("one credential");
        assert_eq!(kind, KIND_CENSUS_TOKEN);
        let leaked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM census_servers WHERE base_url LIKE '%0123456789abcdef%'",
        )
        .fetch_one(&pool)
        .await
        .expect("leak check");
        assert_eq!(leaked, 0);

        let listed = send(&st, "GET", "/api/v1/census/servers", &hdr, None).await;
        assert_eq!(listed.0, StatusCode::OK);
        let lab = &listed.1[0];
        assert_eq!(
            lab["base_url"], "http://192.0.2.10:8280",
            "the pasted API path is cut off"
        );
        assert_eq!(lab["has_token"], true);
        assert_eq!(lab["folder_depth"], "building");
        assert_eq!(lab["blocked_by_netbox"], false);
        assert_eq!(listed.1[1]["has_token"], false);
        assert_eq!(listed.1[1]["folder_depth"], "site");
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_sync_request_is_accepted_and_refused_while_paused_or_netbox_folders_exist(
        pool: sqlx::PgPool,
    ) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Operator);
        let id = create(
            &st,
            &hdr,
            serde_json::json!({ "name": "lab", "base_url": "http://192.0.2.10:8280" }),
        )
        .await;
        let path = format!("/api/v1/census/servers/{id}/sync");
        let first = send(&st, "POST", &path, &hdr, None).await;
        assert_eq!(first.0, StatusCode::ACCEPTED, "body: {}", first.1);
        assert!(first.1["requested_at"].is_string());

        let nb = yagra_base::pgtest::netbox_server(&pool, "nb").await;
        let g = yagra_base::pgtest::group(&pool, "NetBox site").await;
        sqlx::query(
            "INSERT INTO netbox_groups (server_id, object_kind, object_id, group_id) \
             VALUES ($1, 'site', 1, $2)",
        )
        .bind(nb)
        .bind(g)
        .execute(&pool)
        .await
        .expect("netbox folder");
        let blocked = send(&st, "POST", &path, &hdr, None).await;
        assert_eq!(blocked.0, StatusCode::CONFLICT, "body: {}", blocked.1);
        assert_eq!(blocked.1["error"]["code"], "census_blocked_by_netbox");
        let listed = send(&st, "GET", "/api/v1/census/servers", &hdr, None).await;
        assert_eq!(listed.1[0]["blocked_by_netbox"], true);

        sqlx::query("DELETE FROM netbox_groups")
            .execute(&pool)
            .await
            .expect("clear");
        sqlx::query("UPDATE census_servers SET enabled = FALSE")
            .execute(&pool)
            .await
            .expect("pause");
        let paused = send(&st, "POST", &path, &hdr, None).await;
        assert_eq!(paused.0, StatusCode::CONFLICT);
        assert_eq!(paused.1["error"]["code"], "census_server_paused");
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_stored_token_is_never_sent_to_a_new_address_unless_it_is_removed(
        pool: sqlx::PgPool,
    ) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Admin);
        let id = create(
            &st,
            &hdr,
            serde_json::json!({ "name": "lab", "base_url": "http://192.0.2.10:8280", "token": "tok" }),
        )
        .await;
        let path = format!("/api/v1/census/servers/{id}");
        let moved = serde_json::json!({
            "name": "lab", "base_url": "http://198.51.100.10:8280", "enabled": true
        });
        let refused = send(&st, "PUT", &path, &hdr, Some(moved.clone())).await;
        assert_eq!(refused.0, StatusCode::BAD_REQUEST, "body: {}", refused.1);
        assert_eq!(refused.1["error"]["code"], "token_required_for_new_address");

        let mut without = moved;
        without["remove_token"] = serde_json::json!(true);
        let ok = send(&st, "PUT", &path, &hdr, Some(without)).await;
        assert_eq!(ok.0, StatusCode::OK, "body: {}", ok.1);
        let cred: Option<Uuid> = sqlx::query_scalar("SELECT credential_id FROM census_servers")
            .fetch_one(&pool)
            .await
            .expect("read");
        assert_eq!(cred, None);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_shallower_depth_is_previewed_then_removes_what_the_preview_said(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Admin);
        let id = create(
            &st,
            &hdr,
            serde_json::json!({
                "name": "lab", "base_url": "http://192.0.2.10:8280", "folder_depth": "building"
            }),
        )
        .await;
        let sid: Uuid = id.parse().expect("uuid");
        let place = |n: u128, parent: Option<u128>, level: &str| yagra_census::CensusPlace {
            id: Uuid::from_u128(n),
            parent_id: parent.map(Uuid::from_u128),
            level: level.to_owned(),
            name: format!("{level}-{n}"),
            site_code: None,
            status: None,
            time_zone: None,
            latitude: None,
            longitude: None,
        };
        let places = vec![place(1, None, "site"), place(2, Some(1), "building")];
        let repo = yagra_census::CensusRepo::new(pool.clone());
        yagra_census::apply(
            &repo,
            sid,
            yagra_census::ApplyOptions {
                depth: FolderDepth::Building,
                site_code_prefix: false,
            },
            &places,
            &[],
        )
        .await
        .expect("apply");
        let building = yagra_census::place_group_id(sid, Uuid::from_u128(2));
        yagra_base::pgtest::node(&pool, "sw", 1, Some(building)).await;

        let preview = send(
            &st,
            "GET",
            &format!("/api/v1/census/servers/{id}/depth-preview?folder_depth=site"),
            &hdr,
            None,
        )
        .await;
        assert_eq!(preview.0, StatusCode::OK, "body: {}", preview.1);
        assert_eq!(preview.1, serde_json::json!({ "folders": 1, "nodes": 1 }));

        let saved = send(
            &st,
            "PUT",
            &format!("/api/v1/census/servers/{id}"),
            &hdr,
            Some(serde_json::json!({
                "name": "lab", "base_url": "http://192.0.2.10:8280", "enabled": true,
                "folder_depth": "site"
            })),
        )
        .await;
        assert_eq!(saved.0, StatusCode::OK, "body: {}", saved.1);
        assert_eq!(saved.1, preview.1);
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "nodes").await,
            1,
            "the node stays"
        );
    }

    /// The form sends `null` for an emptied certificate box, and an update that names no
    /// certificate must keep it — three states, and plain serde reads two of them alike.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_null_certificate_clears_it_and_an_absent_one_keeps_it(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Admin);
        let pem = rcgen::generate_simple_self_signed(vec!["ca.example.com".to_owned()])
            .expect("certificate")
            .cert
            .pem();
        let mut body = serde_json::json!({
            "name": "lab", "base_url": "http://192.0.2.10:8280", "token": "tok",
            "ca_cert_pem": pem, "enabled": true, "sync_interval_secs": 3600
        });
        let made = send(
            &st,
            "POST",
            "/api/v1/census/servers",
            &hdr,
            Some(body.clone()),
        )
        .await;
        assert_eq!(made.0, StatusCode::CREATED, "body: {}", made.1);
        let path = format!(
            "/api/v1/census/servers/{}",
            made.1["id"].as_str().expect("id")
        );
        let stored = || async {
            sqlx::query_scalar::<_, Option<String>>("SELECT ca_cert_pem FROM census_servers")
                .fetch_one(&pool)
                .await
                .expect("read")
        };

        body.as_object_mut().expect("object").remove("ca_cert_pem");
        let kept = send(&st, "PUT", &path, &hdr, Some(body.clone())).await;
        assert_eq!(kept.0, StatusCode::OK, "body: {}", kept.1);
        assert!(stored().await.is_some(), "absent keeps it");

        body["ca_cert_pem"] = serde_json::Value::Null;
        let cleared = send(&st, "PUT", &path, &hdr, Some(body)).await;
        assert_eq!(cleared.0, StatusCode::OK, "body: {}", cleared.1);
        assert_eq!(stored().await, None, "null clears it");
    }

    /// A caller restricted to folders can change nothing about a Yagra Census server: a sync writes at every site,
    /// and an Operator — who holds `ManageConfig` — can be restricted (ADR-014).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_folder_scoped_caller_is_refused_every_census_write(pool: sqlx::PgPool) {
        use crate::api::tests_support::scoped_token;
        let st = live_state(pool.clone()).await;
        let admin = token(&st, yagra_common::Role::Admin);
        let body = serde_json::json!({
            "name": "lab", "base_url": "http://192.0.2.10:8280", "token": "tok",
            "enabled": true, "sync_interval_secs": 3600
        });
        let made = send(
            &st,
            "POST",
            "/api/v1/census/servers",
            &admin,
            Some(body.clone()),
        )
        .await;
        assert_eq!(made.0, StatusCode::CREATED, "body: {}", made.1);
        let one = format!(
            "/api/v1/census/servers/{}",
            made.1["id"].as_str().expect("id")
        );
        let folder = yagra_base::pgtest::group(&pool, "Branch").await;
        let scoped = scoped_token(&st, &[folder]);
        // Assembled, so `scope.rs::no_handler_spells_the_scope_refusal_by_hand` does not count it.
        let refusal = format!("{}_unsupported", "scope");
        let mut renamed = body.clone();
        renamed["name"] = serde_json::json!("changed");
        for (method, path, body) in [
            (
                "POST",
                "/api/v1/census/servers".to_owned(),
                Some(body.clone()),
            ),
            ("PUT", one.clone(), Some(renamed)),
            ("DELETE", one.clone(), None),
            ("POST", format!("{one}/sync"), None),
            ("POST", "/api/v1/census/test".to_owned(), Some(body)),
            (
                "GET",
                format!("{one}/depth-preview?folder_depth=site"),
                None,
            ),
        ] {
            let (status, answer) = send(&st, method, &path, &scoped, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
            assert_eq!(answer["error"]["code"], refusal, "{method} {path}");
        }
        // Refused means nothing happened: the one server is there, unrenamed and unasked.
        let left: Vec<(String, bool)> =
            sqlx::query_as("SELECT name, sync_requested_at IS NULL FROM census_servers")
                .fetch_all(&pool)
                .await
                .expect("read");
        assert_eq!(left, vec![("lab".to_owned(), true)]);
        // And it is the scope that was refused, not the role: an unrestricted Operator is served.
        let operator = token(&st, yagra_common::Role::Operator);
        let gone = send(&st, "DELETE", &one, &operator, None).await;
        assert_eq!(gone.0, StatusCode::NO_CONTENT, "body: {}", gone.1);
    }
}
