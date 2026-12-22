// SPDX-License-Identifier: AGPL-3.0-only
//! NetBox — read-only site-hierarchy import (ADR-100 Inc.1).
//!
//! Seven routes: list / create / update / delete a configured server, test a connection before it
//! is saved, ask for a sync now, and list the NetBox fields that could supply a site code. Reads are
//! `View`, writes are `ManageConfig` — the same split as `api/meraki.rs`, because this is the same
//! kind of thing: an external system Yagra reads to decide what it monitors. As there, every write
//! refuses a folder-scoped caller ([`tree_sync_is_deployment_wide`]).
//!
//! # Why the field list is served twice
//!
//! Decision 9 lets an operator choose which NetBox field prefixes a Site's folder name, and the
//! choices come from that NetBox. **The two surfaces exist because the two moments have different
//! inputs, not because one was forgotten**: while a server is being *added* the base URL and token
//! are in the request, so [`test_netbox_connection`] can answer alongside the probe; once it is
//! *saved* the token is gone from the browser for good, so only
//! [`netbox_site_fields`] — which opens the sealed credential — can answer. Folding them into one
//! endpoint would mean a body that is valid two ways, which is worse than two endpoints that are
//! each valid one way.
//!
//! # Three guards protect the operator, and each one has a different failure it prevents
//!
//! - **[`yagra_netbox::validate_base_url`]** — the base URL is operator-entered, which no other
//!   integration's is (Meraki pins an allow-list of vendor hosts; ADR-034 made BigQuery's a
//!   constant). Without it, anyone who can reach this endpoint could point core at a server they
//!   control and have it deliver the API token there. The rule lives in `netbox.rs` and is called
//!   from here rather than restated, because a second copy of a URL check is exactly the shape
//!   this workspace has already shipped a hole in (`extensibility.md` §3).
//! - **[`yagra_netbox::validate_ca_pem`]** — a pasted CA lands in a plaintext, API-readable
//!   column, so a private key pasted into that box would be published. Refused, never stripped.
//! - **[`upstream_error`]** — a NetBox error body can quote the request, and the request carries
//!   the `Authorization: Token …` header. So upstream detail is logged and never returned.
//!
//! # What is not here
//!
//! No write ever reaches NetBox. There is no handler that could: the only client is
//! `NetboxClient`, whose every method is a `GET`.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, RequireView, Scoped};
use super::scope::tree_sync_is_deployment_wide;
use super::ApiState;
use axum::{
    extract::Path,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yagra_base::secrets::KIND_NETBOX_TOKEN;
use yagra_netbox::{self as netbox, NetboxClient, NetboxRepo, NetboxServer};

/// Bounds on the operator-set sync cadence. The floor is not the same as
/// `netbox::MIN_SYNC_INTERVAL`'s: that one is a safety net inside the loop, this one is the form's
/// contract, and a value refused here can still arrive from a config import.
const MIN_INTERVAL_SECS: i32 = 60;
const MAX_INTERVAL_SECS: i32 = 86_400;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_netbox_servers,
    create_netbox_server,
    update_netbox_server,
    delete_netbox_server,
    test_netbox_connection,
    sync_netbox_server,
    netbox_site_fields
))]
pub(super) struct Doc;

/// The NetBox routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/netbox/servers",
            get(list_netbox_servers).post(create_netbox_server),
        )
        .route(
            "/api/v1/netbox/servers/:id",
            axum::routing::put(update_netbox_server).delete(delete_netbox_server),
        )
        .route("/api/v1/netbox/servers/:id/sync", post(sync_netbox_server))
        .route(
            "/api/v1/netbox/servers/:id/site-fields",
            get(netbox_site_fields),
        )
        .route("/api/v1/netbox/test", post(test_netbox_connection))
}

/// A NetBox call failed. **The upstream detail is logged, never returned** — a NetBox error body
/// can echo the request, and the request carries the API token.
fn upstream_error(what: &str, e: &anyhow::Error) -> ApiError {
    tracing::warn!(error = %e, "netbox {what} failed");
    ApiError::bad_gateway(
        "netbox_upstream",
        format!("the NetBox {what} call failed; see the core log for detail"),
    )
}

fn no_server(id: Uuid) -> ApiError {
    ApiError::not_found("netbox_server_not_found", format!("no NetBox server {id}"))
}

/// The token as it will actually be sent, or a 400 if there is nothing to send.
///
/// 🚨 **Trim once, here, and use the result** — the three call sites disagreed before this existed:
/// `update` trimmed, `create` and `test` validated `trim()` and then used the **untrimmed** string.
/// A token pasted with a trailing newline was therefore sealed with the newline, and every later
/// sync failed with *"NetBox refused the API token"* — a message that sends the operator to check a
/// token that looks, and is, correct. The WebUI trims before sending, so this was reachable only
/// from a REST or MCP client; the asymmetry between the three handlers is the tell that it was
/// nobody's decision.
fn validated_token(raw: &str) -> Result<&str, ApiError> {
    let token = raw.trim();
    if token.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_token",
            "token must not be empty",
        ));
    }
    Ok(token)
}

/// The prefix-source setting as it will be stored, or a 400.
///
/// Empty and absent both mean **no prefix**, so a form that clears the box clears the setting.
/// Anything [`netbox::SiteIdField::parse`] cannot read is refused **here**, at the edge — a bad
/// value that only surfaced during the next hourly sync would fail an hour later, in a log, far
/// from the person who typed it. That is decision 8's rule about the pasted CA, applied to the
/// one other operator-supplied string this integration takes.
fn validated_site_id_field(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    netbox::SiteIdField::parse(v)
        .map(|f| Some(f.as_stored()))
        .ok_or_else(|| {
            ApiError::bad_request(
                "invalid_site_id_field",
                "site_id_field must be slug, facility, description, or cf:<custom field name>",
            )
        })
}

/// Validate the fields a create and an update share, so the two cannot drift apart.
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
    let base = netbox::validate_base_url(base_url)
        .map_err(|e| ApiError::bad_request(e.code(), e.message()))?;
    if let Some(pem) = ca_cert_pem {
        netbox::validate_ca_pem(pem).map_err(|m| ApiError::bad_request("invalid_ca_cert", m))?;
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

/// A configured server as the API exposes it.
///
/// 🚨 **`credential_id` is here but the token is not, and cannot be** — the token lives sealed in
/// `credentials` and this type has no field that could carry it. `ca_cert_pem` *is* returned, on
/// purpose: a CA certificate is public-key material, and an operator who cannot read back what
/// they pasted cannot tell a stored certificate from a lost one.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct NetboxServerView {
    id: Uuid,
    name: String,
    base_url: String,
    credential_id: Uuid,
    ca_cert_pem: Option<String>,
    enabled: bool,
    sync_interval_secs: i32,
    /// Which NetBox field prefixes a Site's folder name, or `null` for none. Encoded as stored:
    /// a built-in name, or `cf:` and a custom field's key.
    site_id_field: Option<String>,
    /// `netbox-version` learned from the last successful connection, so the screen can state the
    /// supported range rather than guessing at it.
    api_version: Option<String>,
    last_sync_at: Option<String>,
    last_sync_ok: Option<bool>,
    last_sync_error: Option<String>,
    /// Folders this server owns that the last successful run no longer synced: NetBox no longer
    /// lists the object, or lists the site as anything but Active (ADR-100 decision 11). **Never
    /// auto-deleted** (decision 5) — surfaced so the operator can decide.
    missing_folders: usize,
    /// A "Sync now" not finished yet, or a run in flight; `null` when neither (ADR-172 decision 1).
    sync: Option<NetboxSyncView>,
    /// Active sites the last successful run wrote as folders, or `null` before one has run. A site
    /// in any other status is not counted (ADR-100 decision 11).
    last_sync_sites: Option<i32>,
    /// Of those, how many had no usable Site ID. `0` when no Site ID field is configured —
    /// nothing was asked for, so nothing is missing.
    last_sync_sites_without_site_id: Option<i32>,
}

/// "Sync now" and the run it starts, as the row holds them (ADR-172 decision 1).
#[derive(Debug, Default, Serialize, utoipa::ToSchema)]
pub(crate) struct NetboxSyncView {
    /// When "Sync now" asked; `null` when nothing is asked for. A second press keeps the first time.
    requested_at: Option<String>,
    /// When the run in flight began; `null` while the request waits for the leader's loop.
    started_at: Option<String>,
}

impl NetboxSyncView {
    fn of(s: &NetboxServer) -> Option<Self> {
        if s.sync_requested_at.is_none() && s.sync_started_at.is_none() {
            return None;
        }
        Some(Self {
            requested_at: s.sync_requested_at.map(|t| t.to_rfc3339()),
            started_at: s.sync_started_at.map(|t| t.to_rfc3339()),
        })
    }
}

fn view(s: &NetboxServer, missing: usize) -> NetboxServerView {
    NetboxServerView {
        id: s.id,
        name: s.name.clone(),
        base_url: s.base_url.clone(),
        credential_id: s.credential_id,
        ca_cert_pem: s.ca_cert_pem.clone(),
        enabled: s.enabled,
        sync_interval_secs: s.sync_interval_secs,
        site_id_field: s.site_id_field.clone(),
        api_version: s.api_version.clone(),
        last_sync_at: s.last_sync_at.map(|t| t.to_rfc3339()),
        last_sync_ok: s.last_sync_ok,
        last_sync_error: s.last_sync_error.clone(),
        missing_folders: missing,
        sync: NetboxSyncView::of(s),
        last_sync_sites: s.last_sync_sites,
        last_sync_sites_without_site_id: s.last_sync_sites_without_site_id,
    }
}

#[utoipa::path(
    get, path = "/api/v1/netbox/servers", tag = "netbox",
    responses(
        (status = 200, description = "Every configured NetBox server. The API token is never included; the CA certificate is, because it is not a secret", body = Vec<NetboxServerView>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_netbox_servers(
    _guard: RequireView,
    admin: Admin,
) -> ApiResult<Json<Vec<NetboxServerView>>> {
    Ok(Json(server_views(&admin.netbox).await?))
}

/// The configured servers as the API exposes them — the seam both edges call, so `get_config`'s
/// `netbox` section and this route cannot answer differently (ADR-042 read parity).
pub(crate) async fn server_views(repo: &NetboxRepo) -> Result<Vec<NetboxServerView>, ApiError> {
    let servers = repo.list().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list netbox servers",
            "failed to list NetBox servers",
        )
    })?;
    let mut out = Vec::with_capacity(servers.len());
    for s in &servers {
        let missing = repo.count_missing(s.id).await.map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "count netbox missing folders",
                "failed to read NetBox folder state",
            )
        })?;
        out.push(view(s, missing));
    }
    Ok(out)
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct CreateNetboxServerReq {
    name: String,
    /// The NetBox base URL, e.g. `https://netbox.example.com`. Validated against the SSRF policy
    /// before the token is ever sent to it.
    base_url: String,
    /// The API token. **Sealed on arrival and never returned by any endpoint.**
    token: String,
    /// PEM for a private CA, when NetBox is not signed by a publicly trusted one.
    #[serde(default)]
    ca_cert_pem: Option<String>,
    #[serde(default = "default_interval")]
    sync_interval_secs: i32,
    /// Which NetBox field prefixes a Site's folder name: `slug`, `facility`, `description`, or
    /// `cf:<custom field name>`. Absent or empty means no prefix, which is the default.
    #[serde(default)]
    site_id_field: Option<String>,
}

const fn default_interval() -> i32 {
    3600
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CreatedNetboxServer {
    id: Uuid,
}

#[utoipa::path(
    post, path = "/api/v1/netbox/servers", tag = "netbox",
    request_body = CreateNetboxServerReq,
    responses(
        (status = 201, description = "The server was registered and its token sealed", body = CreatedNetboxServer),
        (status = 400, description = "Empty name or token, a base_url that is malformed or refused by the SSRF policy, an invalid CA certificate, or an out-of-range interval", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn create_netbox_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<CreateNetboxServerReq>,
) -> ApiResult<(StatusCode, Json<CreatedNetboxServer>)> {
    tree_sync_is_deployment_wide(&scope)?;
    let token = validated_token(&body.token)?;
    let base = validated_common(
        &body.name,
        &body.base_url,
        body.ca_cert_pem.as_deref(),
        body.sync_interval_secs,
    )?;
    let site_id_field = validated_site_id_field(body.site_id_field.as_deref())?;

    // Sealed through the production writer, so the envelope-encryption columns have one author
    // (ADR-018). The plaintext exists only in this frame.
    let secret = serde_json::json!({ "token": token }).to_string();
    let credential_id = admin
        .creds
        .create(
            &format!("NetBox: {}", body.name.trim()),
            KIND_NETBOX_TOKEN,
            secret.as_bytes(),
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "seal netbox token",
                "failed to store the NetBox token",
            )
        })?;

    let id = admin
        .netbox
        .create(
            body.name.trim(),
            &base,
            credential_id,
            body.ca_cert_pem.as_deref(),
            body.sync_interval_secs,
            site_id_field.as_deref(),
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create netbox server",
                "failed to register the NetBox server",
            )
        })?;
    Ok((StatusCode::CREATED, Json(CreatedNetboxServer { id })))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct UpdateNetboxServerReq {
    name: String,
    base_url: String,
    /// A replacement token. Omitted (or null) leaves the sealed one alone — which is what lets the
    /// settings form round-trip without the browser ever holding the token.
    #[serde(default)]
    token: Option<String>,
    /// Three-state, and it has to be: absent leaves the stored CA alone, `null` clears it, a string
    /// replaces it. Without the middle state there is no way to remove a certificate short of
    /// deleting the server.
    #[serde(default, deserialize_with = "super::util::deserialize_some")]
    ca_cert_pem: Option<Option<String>>,
    enabled: bool,
    #[serde(default = "default_interval")]
    sync_interval_secs: i32,
    /// ⚠️ **Two-state, and this is a full-document `PUT`**: omitting it clears the setting, the
    /// same way omitting `enabled` would. `ca_cert_pem` above is three-state only because the
    /// browser never holds the certificate it needs to preserve; this value it does hold.
    #[serde(default)]
    site_id_field: Option<String>,
}

#[utoipa::path(
    put, path = "/api/v1/netbox/servers/{id}", tag = "netbox",
    params(("id" = Uuid, Path, description = "The server id")),
    request_body = UpdateNetboxServerReq,
    responses(
        (status = 204, description = "Updated"),
        (status = 400, description = "A field failed validation (see the create route), or `token_required_for_new_address`: base_url names a different scheme, host or port and no replacement token was sent — the stored token is never sent to a new address", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn update_netbox_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateNetboxServerReq>,
) -> ApiResult<StatusCode> {
    tree_sync_is_deployment_wide(&scope)?;
    let ca = body.ca_cert_pem.as_ref().and_then(|o| o.as_deref());
    let base = validated_common(&body.name, &body.base_url, ca, body.sync_interval_secs)?;
    let site_id_field = validated_site_id_field(body.site_id_field.as_deref())?;

    let existing = admin
        .netbox
        .get(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "read netbox server",
                "failed to read the server",
            )
        })?
        .ok_or_else(|| no_server(id))?;

    let new_token = body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());

    // 🚨 **A new address needs the token typed again** (ADR-178 decision 3). Otherwise pointing the
    // server at a host the caller controls delivers the sealed token there on the next sync — and
    // `ManageConfig` is an Operator's, while no Operator can read a stored token. Compared on the
    // origin only, so moving a NetBox to another path on the same host still round-trips.
    if new_token.is_none() && netbox::origin_of(&base) != netbox::origin_of(&existing.base_url) {
        return Err(ApiError::bad_request(
            "token_required_for_new_address",
            "base_url points at a different host; enter the API token again to send it there",
        ));
    }

    // A replacement token becomes a new sealed credential rather than an in-place rewrite: the
    // store's `create` is the only writer of the envelope columns, and the old row stays until an
    // operator removes it, so a mistyped replacement is recoverable.
    let credential_id = match new_token {
        Some(token) => {
            let secret = serde_json::json!({ "token": token }).to_string();
            admin
                .creds
                .create(
                    &format!("NetBox: {}", body.name.trim()),
                    KIND_NETBOX_TOKEN,
                    secret.as_bytes(),
                )
                .await
                .map_err(|e| {
                    ApiError::from_internal(
                        e.as_ref(),
                        "seal netbox token",
                        "failed to store the NetBox token",
                    )
                })?
        }
        None => existing.credential_id,
    };

    let ca_arg = body.ca_cert_pem.as_ref().map(|o| o.as_deref());
    match admin
        .netbox
        .update(
            id,
            yagra_netbox::ServerUpdate {
                name: body.name.trim(),
                base_url: &base,
                credential_id,
                ca_cert_pem: ca_arg,
                enabled: body.enabled,
                sync_interval_secs: body.sync_interval_secs,
                site_id_field: site_id_field.as_deref(),
            },
        )
        .await
    {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(no_server(id)),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "update netbox server",
            "failed to update the NetBox server",
        )),
    }
}

#[utoipa::path(
    delete, path = "/api/v1/netbox/servers/{id}", tag = "netbox",
    params(("id" = Uuid, Path, description = "The server id")),
    responses(
        (status = 204, description = "Removed. The folders it created are kept — disconnecting an integration never restructures the monitoring tree"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_netbox_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    tree_sync_is_deployment_wide(&scope)?;
    match admin.netbox.delete(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(no_server(id)),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "delete netbox server",
            "failed to remove the NetBox server",
        )),
    }
}

/// A built-in Site field that can supply a code — the closed half of `site_id_field`'s values.
///
/// 🚨 **This type exists so the set reaches TypeScript.** `web/src/types/api.ts` pins its own
/// picker list to `components['schemas']['SiteIdBuiltIn']` with `satisfies`, which turns "the
/// form offers exactly what the parser accepts" into a compile error instead of a convention. The
/// established pattern next door (`LINK_SOURCES` and friends) is a bare `as const` with no link
/// back to Rust; that is a duplicated constant list of the kind `extensibility.md` §3 warns about,
/// and one line of `satisfies` avoids inheriting it.
///
/// The fourth form, `cf:<key>`, is not a member: its key belongs to the NetBox being read, so it
/// cannot be a compile-time set anywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SiteIdBuiltIn {
    Slug,
    Facility,
    Description,
}

impl SiteIdBuiltIn {
    /// The wire form of one built-in field, or `None` for a custom field.
    ///
    /// ⚠️ Built from [`netbox::SiteIdField::BUILT_INS`] rather than from a second list here, and
    /// the count is asserted by `every_built_in_field_reaches_the_wire`: a variant added to the
    /// parser and not to this match would otherwise be **silently filtered out** by the
    /// `filter_map` below, leaving a field the API accepts but the form never offers.
    fn of(f: &netbox::SiteIdField) -> Option<Self> {
        match f {
            netbox::SiteIdField::Slug => Some(Self::Slug),
            netbox::SiteIdField::Facility => Some(Self::Facility),
            netbox::SiteIdField::Description => Some(Self::Description),
            netbox::SiteIdField::Custom(_) => None,
        }
    }
}

/// One NetBox custom field that could supply a site code.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct SiteIdCustomField {
    /// Store this verbatim in `site_id_field`.
    value: String,
    /// NetBox's own label for the field, or its key when NetBox has no label. **Not
    /// translatable** — it is this deployment's own wording.
    label: String,
}

/// What an operator may choose as the source of a Site's code.
///
/// 🚨 **Only the custom fields are listed here, deliberately.** The built-in Site fields are a
/// closed set the WebUI already knows, so it can label them in the viewer's language; returning
/// English labels from the API would put untranslatable words in a Japanese form. The API's job is
/// the half that is unknowable from the code — what this particular NetBox has been given.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct SiteIdFieldChoices {
    /// 🚨 `false` means the token **may not read** `/api/extras/custom-fields/` — not that this
    /// NetBox has none. The form offers a type-it-in box in that case, and collapsing the two
    /// would leave the operator reading "there are no custom fields here" and never finding it.
    /// This is the same distinction, for the same reason, that [`TestNetboxResult`] draws between
    /// `reachable` and `authenticated`.
    custom_fields_readable: bool,
    custom_fields: Vec<SiteIdCustomField>,
    /// The built-in Site fields, so the set has exactly one author. The WebUI labels these itself
    /// (they are a closed set, so the labels are translatable) and renders them without waiting
    /// for this call; what it takes from here is the guarantee that its list is the whole list.
    built_ins: Vec<SiteIdBuiltIn>,
}

/// Fold NetBox's answer into the form's choices. `None` = we were refused the listing.
fn site_id_choices(defs: Option<Vec<netbox::CustomFieldDef>>) -> SiteIdFieldChoices {
    let built_ins = netbox::SiteIdField::BUILT_INS
        .iter()
        .filter_map(SiteIdBuiltIn::of)
        .collect();
    match defs {
        None => SiteIdFieldChoices {
            custom_fields_readable: false,
            custom_fields: Vec::new(),
            built_ins,
        },
        Some(list) => SiteIdFieldChoices {
            custom_fields_readable: true,
            custom_fields: list
                .into_iter()
                .map(|d| SiteIdCustomField {
                    value: netbox::SiteIdField::Custom(d.name.clone()).as_stored(),
                    label: if d.label.trim().is_empty() {
                        d.name
                    } else {
                        d.label
                    },
                })
                .collect(),
            built_ins,
        },
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct TestNetboxReq {
    base_url: String,
    token: String,
    #[serde(default)]
    ca_cert_pem: Option<String>,
}

/// What a connection test found.
///
/// 🚨 The two booleans are separate **because a single 403 cannot tell them apart**, and that is
/// the whole value of this endpoint. NetBox requires authentication on `/api/status/`, but it sends
/// its `API-Version` header on every response *including* the unauthenticated refusal — so
/// `reachable && !authenticated` means "right address, wrong token", while `!reachable` means "not
/// a NetBox, or not that address". Collapsing them sends the operator to check the wrong field.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct TestNetboxResult {
    /// Something at that URL answered as a NetBox API.
    reachable: bool,
    /// …and it accepted the token.
    authenticated: bool,
    /// The `API-Version` header (e.g. `4.6`), present even when the token was refused.
    api_version: Option<String>,
    /// The full `netbox-version` (e.g. `4.6.9`), available only once authenticated.
    netbox_version: Option<String>,
    /// The site-code sources this NetBox offers, or `null` when the token was refused — there is
    /// nothing to list if we never got in. This rides along with the probe because pressing "test
    /// connection" is the only moment an *unsaved* server's token exists on the server side.
    site_id_fields: Option<SiteIdFieldChoices>,
}

#[utoipa::path(
    post, path = "/api/v1/netbox/test", tag = "netbox",
    request_body = TestNetboxReq,
    responses(
        (status = 200, description = "The probe ran. Check `reachable` and `authenticated` — a refused token is a 200 here, not an error, because the operator needs to see which of the two fields is wrong", body = TestNetboxResult),
        (status = 400, description = "base_url is malformed or refused by the SSRF policy, or the CA certificate is invalid", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 502, description = "The NetBox call failed; the detail is logged, never returned", body = super::error::ErrorBody),
    ),
)]
async fn test_netbox_connection(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    _admin: Admin,
    Json(body): Json<TestNetboxReq>,
) -> ApiResult<Json<TestNetboxResult>> {
    tree_sync_is_deployment_wide(&scope)?;
    // The same trim `create` seals with, so a token that tests clean cannot then be stored dirty.
    let token = validated_token(&body.token)?;
    let base = netbox::validate_base_url(&body.base_url)
        .map_err(|e| ApiError::bad_request(e.code(), e.message()))?;
    if let Some(pem) = body.ca_cert_pem.as_deref() {
        netbox::validate_ca_pem(pem).map_err(|m| ApiError::bad_request("invalid_ca_cert", m))?;
    }
    let client = NetboxClient::new(&base, token, body.ca_cert_pem.as_deref())
        .map_err(|e| upstream_error("client setup", &e))?;
    let probe = client
        .probe()
        .await
        .map_err(|e| upstream_error("status", &e))?;
    // Only asked once the token is known good: a 403 on the definitions listing has two meanings
    // (no permission for it, or no permission at all), and asking after a refused token would make
    // "not readable" the answer for a server whose real problem is the token.
    let site_id_fields = if probe.authenticated {
        Some(site_id_choices(
            client
                .site_custom_fields()
                .await
                .map_err(|e| upstream_error("custom fields", &e))?,
        ))
    } else {
        None
    };
    Ok(Json(TestNetboxResult {
        reachable: probe.api_version.is_some(),
        authenticated: probe.authenticated,
        api_version: probe.api_version,
        netbox_version: probe.netbox_version,
        site_id_fields,
    }))
}

#[utoipa::path(
    post, path = "/api/v1/netbox/servers/{id}/sync", tag = "netbox",
    params(("id" = Uuid, Path, description = "The server id")),
    responses(
        (status = 202, description = "The sync is asked for — or already was. The leader runs it in the background, usually within five seconds; watch `sync` on the server, then `last_sync_at` / `last_sync_ok` / `last_sync_error` for how it ended", body = NetboxSyncView),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 409, description = "`netbox_server_paused`: the server is paused, so nothing would run the request", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn sync_netbox_server(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<(StatusCode, Json<NetboxSyncView>)> {
    tree_sync_is_deployment_wide(&scope)?;
    let internal = |e: anyhow::Error| {
        ApiError::from_internal(
            e.as_ref(),
            "netbox sync request",
            "failed to ask for the server to be synced",
        )
    };
    let server = admin
        .netbox
        .get(id)
        .await
        .map_err(internal)?
        .ok_or_else(|| no_server(id))?;
    // The loop never runs a paused server, so a request accepted here would wait for ever. Said as a
    // conflict so the operator learns which switch.
    if !server.enabled {
        return Err(ApiError::conflict(
            "netbox_server_paused",
            "this NetBox server is paused; resume it before syncing",
        ));
    }
    // Written rather than run (ADR-172 decision 1). The sync used to run inside this request, so a tab
    // closed or reloaded mid-sync dropped the handler: some folders written, the prefix sweep never
    // run, and neither success nor failure recorded. The leader's loop runs it now and records how
    // it ended on the row either way — so any core may take the request.
    if !admin.netbox.request_sync(id).await.map_err(internal)? {
        return Err(no_server(id));
    }
    let server = admin
        .netbox
        .get(id)
        .await
        .map_err(internal)?
        .ok_or_else(|| no_server(id))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(NetboxSyncView::of(&server).unwrap_or_default()),
    ))
}

#[utoipa::path(
    get, path = "/api/v1/netbox/servers/{id}/site-fields", tag = "netbox",
    params(("id" = Uuid, Path, description = "The server id")),
    responses(
        (status = 200, description = "The site-code sources this NetBox offers. Check `custom_fields_readable` before reading `custom_fields` as \"there are none\" — a token without `extras.view_customfield` gets `false` and an empty list", body = SiteIdFieldChoices),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such server", body = super::error::ErrorBody),
        (status = 502, description = "The NetBox call failed; the detail is logged, never returned", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn netbox_site_fields(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<SiteIdFieldChoices>> {
    let server = admin
        .netbox
        .get(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "read netbox server",
                "failed to read the server",
            )
        })?
        .ok_or_else(|| no_server(id))?;

    // The sealed token, opened here and nowhere else in this handler's frame. This is the whole
    // reason the route exists: the edit form cannot re-send a token it was never given, so the
    // only way to re-ask NetBox what fields it has is from the credential store.
    let token = netbox::resolve_netbox_token(&admin.creds, server.credential_id)
        .await
        .ok_or_else(|| {
            ApiError::bad_gateway(
                "netbox_credential_unusable",
                "the stored NetBox token could not be opened",
            )
        })?;
    let client = NetboxClient::new(&server.base_url, &token, server.ca_cert_pem.as_deref())
        .map_err(|e| upstream_error("client setup", &e))?;
    let defs = client
        .site_custom_fields()
        .await
        .map_err(|e| upstream_error("custom fields", &e))?;
    Ok(Json(site_id_choices(defs)))
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::*;
    use axum::http::StatusCode;

    /// The accepted-write test `api/guards.rs` demands of every domain that registers one.
    ///
    /// 🚨 It asserts **201**, not `is_success()`. Nine of the thirty-six endpoints measured in
    /// ADR-115 answer 204, and `is_success()` cannot tell the two apart — a suite that only knows
    /// "not an error" is how a documented status drifts from the served one.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_netbox_server_registration_is_accepted_and_lands_in_the_database(
        pool: sqlx::PgPool,
    ) {
        let st = live_state(pool.clone()).await;
        let token = token(&st, yagra_common::Role::Admin);

        let res = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &token,
            Some(serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.14:8000/",
                "token": "0123456789abcdef",
                "sync_interval_secs": 3600
            })),
        )
        .await;
        assert_eq!(res.0, StatusCode::CREATED, "body: {}", res.1);

        assert_eq!(yagra_base::pgtest::rows(&pool, "netbox_servers").await, 1);
        // The token must have been sealed, not stored beside the server row.
        assert_eq!(yagra_base::pgtest::rows(&pool, "credentials").await, 1);
        let kind: String = sqlx::query_scalar("SELECT kind FROM credentials")
            .fetch_one(&pool)
            .await
            .expect("kind");
        assert_eq!(kind, yagra_base::secrets::KIND_NETBOX_TOKEN);
        // …and no column anywhere holds it in the clear.
        let leaked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM netbox_servers \
             WHERE base_url LIKE '%0123456789abcdef%' OR name LIKE '%0123456789abcdef%'",
        )
        .fetch_one(&pool)
        .await
        .expect("leak check");
        assert_eq!(
            leaked, 0,
            "the token must never appear in a plaintext column"
        );
    }

    /// ADR-172 decision 1: "Sync now" writes a request and answers 202; it does not run the sync.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_sync_request_is_accepted_and_recorded_on_the_row(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Operator);
        let created = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &hdr,
            Some(serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.14:8000/",
                "token": "0123456789abcdef",
                "sync_interval_secs": 3600
            })),
        )
        .await;
        assert_eq!(created.0, StatusCode::CREATED, "body: {}", created.1);
        let id = created.1["id"].as_str().expect("id").to_owned();
        let path = format!("/api/v1/netbox/servers/{id}/sync");

        let first = send(&st, "POST", &path, &hdr, None).await;
        assert_eq!(first.0, StatusCode::ACCEPTED, "body: {}", first.1);
        let requested = first.1["requested_at"]
            .as_str()
            .expect("requested_at")
            .to_owned();
        assert!(
            first.1["started_at"].is_null(),
            "nothing runs it inside the request"
        );

        let second = send(&st, "POST", &path, &hdr, None).await;
        assert_eq!(second.0, StatusCode::ACCEPTED);
        assert_eq!(
            second.1["requested_at"].as_str(),
            Some(requested.as_str()),
            "a second press is the same request"
        );

        let listed = send(&st, "GET", "/api/v1/netbox/servers", &hdr, None).await;
        assert_eq!(listed.0, StatusCode::OK);
        assert_eq!(
            listed.1[0]["sync"], second.1,
            "the listing shows the request"
        );
        assert!(
            listed.1[0]["last_sync_at"].is_null() && listed.1[0]["last_sync_ok"].is_null(),
            "the endpoint must not have run the sync itself"
        );

        // A paused server: nothing would run the request, so it is refused rather than queued.
        sqlx::query("UPDATE netbox_servers SET enabled = FALSE, sync_requested_at = NULL")
            .execute(&pool)
            .await
            .expect("pause");
        let paused = send(&st, "POST", &path, &hdr, None).await;
        assert_eq!(paused.0, StatusCode::CONFLICT, "body: {}", paused.1);
        assert_eq!(paused.1["error"]["code"], "netbox_server_paused");
        let left: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT sync_requested_at FROM netbox_servers")
                .fetch_one(&pool)
                .await
                .expect("read");
        assert_eq!(left, None, "a refused request leaves nothing behind");

        let missing = send(
            &st,
            "POST",
            &format!("/api/v1/netbox/servers/{}/sync", uuid::Uuid::new_v4()),
            &hdr,
            None,
        )
        .await;
        assert_eq!(missing.0, StatusCode::NOT_FOUND);
    }

    /// ADR-178 decision 3: the stored token is never sent to a new host without being typed again, and
    /// the edits that do not change the host still round-trip without it.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_new_host_needs_the_token_typed_again(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Operator);
        let created = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &hdr,
            Some(serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.14:8000/",
                "token": "0123456789abcdef",
                "sync_interval_secs": 3600
            })),
        )
        .await;
        assert_eq!(created.0, StatusCode::CREATED, "body: {}", created.1);
        let id = created.1["id"].as_str().expect("id").to_owned();
        let path = format!("/api/v1/netbox/servers/{id}");
        let stored = |pool: sqlx::PgPool| async move {
            sqlx::query_as::<_, (String, uuid::Uuid)>(
                "SELECT base_url, credential_id FROM netbox_servers",
            )
            .fetch_one(&pool)
            .await
            .expect("row")
        };
        let (_, first_cred) = stored(pool.clone()).await;
        let edit = |base: &str, token: Option<&str>| {
            let mut b = serde_json::json!({
                "name": "lab",
                "base_url": base,
                "enabled": true,
                "sync_interval_secs": 3600
            });
            if let Some(t) = token {
                b["token"] = serde_json::json!(t);
            }
            b
        };

        // Another host, no token: refused, and nothing changes.
        let refused = send(
            &st,
            "PUT",
            &path,
            &hdr,
            Some(edit("http://198.51.100.7:8000", None)),
        )
        .await;
        assert_eq!(refused.0, StatusCode::BAD_REQUEST, "body: {}", refused.1);
        assert_eq!(refused.1["error"]["code"], "token_required_for_new_address");
        // A blank token is no token.
        let blank = send(
            &st,
            "PUT",
            &path,
            &hdr,
            Some(edit("http://198.51.100.7:8000", Some("  "))),
        )
        .await;
        assert_eq!(blank.0, StatusCode::BAD_REQUEST, "body: {}", blank.1);
        // Only the port differs: still another address.
        let port = send(
            &st,
            "PUT",
            &path,
            &hdr,
            Some(edit("http://10.0.0.14:8443", None)),
        )
        .await;
        assert_eq!(port.0, StatusCode::BAD_REQUEST, "body: {}", port.1);
        assert_eq!(
            stored(pool.clone()).await,
            ("http://10.0.0.14:8000".to_owned(), first_cred)
        );

        // Same host, a path added (ADR-178 decision 4): no token needed.
        let moved = send(
            &st,
            "PUT",
            &path,
            &hdr,
            Some(edit("http://10.0.0.14:8000/netbox/", None)),
        )
        .await;
        assert_eq!(moved.0, StatusCode::NO_CONTENT, "body: {}", moved.1);
        assert_eq!(
            stored(pool.clone()).await,
            ("http://10.0.0.14:8000/netbox".to_owned(), first_cred)
        );

        // Another host with the token typed again: accepted, under a new sealed credential.
        let accepted = send(
            &st,
            "PUT",
            &path,
            &hdr,
            Some(edit("http://198.51.100.7:8000", Some("fedcba9876543210"))),
        )
        .await;
        assert_eq!(accepted.0, StatusCode::NO_CONTENT, "body: {}", accepted.1);
        let (base, cred) = stored(pool.clone()).await;
        assert_eq!(base, "http://198.51.100.7:8000");
        assert_ne!(
            cred, first_cred,
            "the new address got the token typed for it"
        );
    }

    /// 🚨 The defect this pins was found while diagnosing a live "NetBox refused the API token"
    /// (2026-09-03). That one turned out to be a genuinely wrong token — but the diagnosis showed
    /// `create` and `test` validating `token.trim()` and then using the **untrimmed** string, while
    /// `update` trimmed. A token pasted with a trailing newline would have been sealed with it and
    /// then refused forever, with a message pointing at a token that is correct.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_token_is_sealed_trimmed_so_a_pasted_newline_cannot_break_every_later_sync(
        pool: sqlx::PgPool,
    ) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Admin);
        let res = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &hdr,
            Some(serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.1:8000/",
                "token": "  0123456789abcdef\n",
                "sync_interval_secs": 3600
            })),
        )
        .await;
        assert_eq!(res.0, StatusCode::CREATED, "body: {}", res.1);

        // Read the sealed document back through the production reader — asserting on the column
        // would only prove something was written, not that the right bytes were.
        let cred_id: uuid::Uuid = sqlx::query_scalar("SELECT credential_id FROM netbox_servers")
            .fetch_one(&pool)
            .await
            .expect("credential_id");
        let store =
            yagra_base::secrets::CredentialStore::new(pool.clone(), yagra_base::pgtest::kek());
        let (kind, bytes) = store.open(cred_id).await.expect("open").expect("row");
        assert_eq!(kind, yagra_base::secrets::KIND_NETBOX_TOKEN);
        // ⚠️ The raw document, not only the parsed token: since ADR-178 decision 6 `parse` trims too, so
        // on its own it would pass whether or not this endpoint did.
        let raw: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(
            raw["token"], "0123456789abcdef",
            "sealed trimmed, not trimmed on read"
        );
        let secret = yagra_base::secrets::NetboxTokenSecret::parse(&bytes).expect("parses");
        assert_eq!(
            secret.token, "0123456789abcdef",
            "the sealed token must be what will actually be sent, not what was pasted"
        );

        // …and the emptiness check still fires on something that is only whitespace.
        let res = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &hdr,
            Some(serde_json::json!({
                "name": "blank", "base_url": "http://10.0.0.2:8000/", "token": "   \n ",
                "sync_interval_secs": 3600
            })),
        )
        .await;
        assert_eq!(res.0, StatusCode::BAD_REQUEST, "body: {}", res.1);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_ssrf_policy_is_enforced_at_the_edge_and_private_addresses_still_work(
        pool: sqlx::PgPool,
    ) {
        let st = live_state(pool.clone()).await;
        let token = token(&st, yagra_common::Role::Admin);
        let body = |url: &str| {
            Some(serde_json::json!({
                "name": "x", "base_url": url, "token": "t", "sync_interval_secs": 3600
            }))
        };

        for blocked in [
            "http://127.0.0.1:8000/",
            "http://[::1]:8000/",
            "http://169.254.169.254/",
            "ftp://netbox.example.com/",
        ] {
            let res = send(&st, "POST", "/api/v1/netbox/servers", &token, body(blocked)).await;
            assert_eq!(
                res.0,
                StatusCode::BAD_REQUEST,
                "{blocked} must be refused before the token is sent anywhere: {}",
                res.1
            );
        }
        // The accept side. An NMS reaches inside the perimeter, so refusing RFC1918 would make the
        // feature useless — and "refuse everything" satisfies every assertion above on its own.
        let res = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &token,
            body("http://10.20.30.40:8000/"),
        )
        .await;
        assert_eq!(res.0, StatusCode::CREATED, "body: {}", res.1);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_private_key_pasted_into_the_certificate_box_is_refused(pool: sqlx::PgPool) {
        // It would land in a plaintext column this API returns. Refusing is the only safe answer:
        // silently stripping it leaves the operator believing a key they exposed is still private.
        let st = live_state(pool.clone()).await;
        let token = token(&st, yagra_common::Role::Admin);
        let kp = rcgen::KeyPair::generate().expect("keypair");
        let res = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &token,
            Some(serde_json::json!({
                "name": "x",
                "base_url": "http://10.0.0.1:8000/",
                "token": "t",
                "ca_cert_pem": kp.serialize_pem(),
                "sync_interval_secs": 3600
            })),
        )
        .await;
        assert_eq!(res.0, StatusCode::BAD_REQUEST, "body: {}", res.1);
        assert_eq!(yagra_base::pgtest::rows(&pool, "netbox_servers").await, 0);
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "credentials").await,
            0,
            "and nothing is sealed on the way to the refusal"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_listing_never_carries_the_token(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let token_hdr = token(&st, yagra_common::Role::Admin);
        send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &token_hdr,
            Some(serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.1:8000/",
                "token": "s3cr3t-token-value",
                "sync_interval_secs": 3600
            })),
        )
        .await;

        let res = send(&st, "GET", "/api/v1/netbox/servers", &token_hdr, None).await;
        assert_eq!(res.0, StatusCode::OK);
        assert!(
            !res.1.to_string().contains("s3cr3t-token-value"),
            "the API token must never be returned: {}",
            res.1
        );
        assert!(
            res.1.to_string().contains("credential_id"),
            "…only its reference"
        );
    }

    /// Every built-in the parser accepts must reach the wire, or the form cannot offer it.
    ///
    /// 🚨 [`SiteIdBuiltIn::of`] is a `filter_map`, so a variant added to
    /// [`yagra_netbox::SiteIdField`] and not to that match is **silently dropped** — the API would
    /// accept a field the picker never shows. The assertion counts what was mapped against what
    /// exists, which is the only form of this check that cannot pass by inspecting nothing.
    #[test]
    fn every_built_in_field_reaches_the_wire() {
        let choices = super::site_id_choices(Some(Vec::new()));
        assert_eq!(
            choices.built_ins.len(),
            yagra_netbox::SiteIdField::BUILT_INS.len(),
            "a built-in the parser accepts is missing from SiteIdBuiltIn::of"
        );
        assert!(
            choices.custom_fields_readable,
            "an empty list is still a list"
        );
    }

    /// 🚨 The distinction this pins is the one that makes the feature discoverable at all: a token
    /// without `extras.view_customfield` cannot list the definitions, and reporting that as "there
    /// are no custom fields" would leave the operator with an empty picker, no explanation, and no
    /// reason to look for the type-it-in box. Same split, same reason, as `reachable` /
    /// `authenticated` one screen earlier.
    #[test]
    fn being_refused_the_definitions_is_not_the_same_answer_as_there_being_none() {
        let refused = super::site_id_choices(None);
        assert!(!refused.custom_fields_readable);
        assert!(refused.custom_fields.is_empty());
        // Built-ins survive a refusal: they are known from the code, so the picker is never empty.
        assert_eq!(
            refused.built_ins.len(),
            yagra_netbox::SiteIdField::BUILT_INS.len()
        );

        let none = super::site_id_choices(Some(Vec::new()));
        assert!(none.custom_fields_readable);
        assert!(none.custom_fields.is_empty());
        assert_ne!(
            refused.custom_fields_readable, none.custom_fields_readable,
            "the two must be distinguishable from the response alone"
        );
    }

    /// A custom field with no label is offered under its key rather than as a blank row.
    #[test]
    fn a_custom_field_is_labelled_by_netbox_or_by_its_own_key() {
        let def = |name: &str, label: &str| yagra_netbox::CustomFieldDef {
            name: name.to_owned(),
            label: label.to_owned(),
            data_type: "string".to_owned(),
            object_types: vec!["dcim.site".to_owned()],
            content_types: vec![],
        };
        let c = super::site_id_choices(Some(vec![def("site_id", "Site ID"), def("code", "  ")]));
        let rendered: Vec<_> = c
            .custom_fields
            .iter()
            .map(|f| (f.value.as_str(), f.label.as_str()))
            .collect();
        assert_eq!(
            rendered,
            vec![("cf:site_id", "Site ID"), ("cf:code", "code")],
            "the stored value carries the cf: prefix; the label is NetBox's, or the key"
        );
    }

    /// The prefix source is stored on create, replaced on update, and refused when unreadable.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_site_id_field_is_stored_replaced_and_validated_at_the_edge(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let hdr = token(&st, yagra_common::Role::Admin);
        let body = |field: serde_json::Value| {
            serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.14:8000/",
                "token": "0123456789abcdef",
                "sync_interval_secs": 3600,
                "site_id_field": field
            })
        };

        // 🚨 Refused before anything is written. A value that only failed during the next hourly
        // sync would fail in a log, an hour later, nowhere near the person who typed it.
        for bad in ["cf:", "cf:site id", "name", "custom_fields.site_id"] {
            let res = send(
                &st,
                "POST",
                "/api/v1/netbox/servers",
                &hdr,
                Some(body(serde_json::json!(bad))),
            )
            .await;
            assert_eq!(res.0, StatusCode::BAD_REQUEST, "{bad} :: {}", res.1);
        }
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "netbox_servers").await,
            0,
            "a refused field must not leave a server row behind"
        );

        let res = send(
            &st,
            "POST",
            "/api/v1/netbox/servers",
            &hdr,
            Some(body(serde_json::json!("cf:site_id"))),
        )
        .await;
        assert_eq!(res.0, StatusCode::CREATED, "body: {}", res.1);
        let stored: Option<String> = sqlx::query_scalar("SELECT site_id_field FROM netbox_servers")
            .fetch_one(&pool)
            .await
            .expect("read back");
        assert_eq!(stored.as_deref(), Some("cf:site_id"));

        // An update replaces it outright — the form holds this value, so there is no third state.
        let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM netbox_servers")
            .fetch_one(&pool)
            .await
            .expect("id");
        let res = send(
            &st,
            "PUT",
            &format!("/api/v1/netbox/servers/{id}"),
            &hdr,
            Some(serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.14:8000/",
                "enabled": true,
                "sync_interval_secs": 3600,
                "site_id_field": "facility"
            })),
        )
        .await;
        assert_eq!(res.0, StatusCode::NO_CONTENT, "body: {}", res.1);
        let stored: Option<String> = sqlx::query_scalar("SELECT site_id_field FROM netbox_servers")
            .fetch_one(&pool)
            .await
            .expect("read back");
        assert_eq!(stored.as_deref(), Some("facility"));

        // Omitting it clears it, which is what a full-document PUT means here. Stated as a test
        // because it is the one behaviour of this field a REST client could be surprised by.
        let res = send(
            &st,
            "PUT",
            &format!("/api/v1/netbox/servers/{id}"),
            &hdr,
            Some(serde_json::json!({
                "name": "lab",
                "base_url": "http://10.0.0.14:8000/",
                "enabled": true,
                "sync_interval_secs": 3600
            })),
        )
        .await;
        assert_eq!(res.0, StatusCode::NO_CONTENT, "body: {}", res.1);
        let stored: Option<String> = sqlx::query_scalar("SELECT site_id_field FROM netbox_servers")
            .fetch_one(&pool)
            .await
            .expect("read back");
        assert_eq!(stored, None, "an omitted field clears the setting");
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
            "/api/v1/netbox/servers",
            &hdr,
            Some(body.clone()),
        )
        .await;
        assert_eq!(made.0, StatusCode::CREATED, "body: {}", made.1);
        let path = format!(
            "/api/v1/netbox/servers/{}",
            made.1["id"].as_str().expect("id")
        );
        let stored = || async {
            sqlx::query_scalar::<_, Option<String>>("SELECT ca_cert_pem FROM netbox_servers")
                .fetch_one(&pool)
                .await
                .expect("read")
        };

        body.as_object_mut().expect("object").remove("ca_cert_pem");
        let kept = send(&st, "PUT", &path, &hdr, Some(body.clone())).await;
        assert_eq!(kept.0, StatusCode::NO_CONTENT, "body: {}", kept.1);
        assert!(stored().await.is_some(), "absent keeps it");

        body["ca_cert_pem"] = serde_json::Value::Null;
        let cleared = send(&st, "PUT", &path, &hdr, Some(body)).await;
        assert_eq!(cleared.0, StatusCode::NO_CONTENT, "body: {}", cleared.1);
        assert_eq!(stored().await, None, "null clears it");
    }

    /// A caller restricted to folders can change nothing about a NetBox server: a sync writes at every site,
    /// and an Operator — who holds `ManageConfig` — can be restricted (ADR-014).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_folder_scoped_caller_is_refused_every_netbox_write(pool: sqlx::PgPool) {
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
            "/api/v1/netbox/servers",
            &admin,
            Some(body.clone()),
        )
        .await;
        assert_eq!(made.0, StatusCode::CREATED, "body: {}", made.1);
        let one = format!(
            "/api/v1/netbox/servers/{}",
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
                "/api/v1/netbox/servers".to_owned(),
                Some(body.clone()),
            ),
            ("PUT", one.clone(), Some(renamed)),
            ("DELETE", one.clone(), None),
            ("POST", format!("{one}/sync"), None),
            ("POST", "/api/v1/netbox/test".to_owned(), Some(body)),
        ] {
            let (status, answer) = send(&st, method, &path, &scoped, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
            assert_eq!(answer["error"]["code"], refusal, "{method} {path}");
        }
        // Refused means nothing happened: the one server is there, unrenamed and unasked.
        let left: Vec<(String, bool)> =
            sqlx::query_as("SELECT name, sync_requested_at IS NULL FROM netbox_servers")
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
