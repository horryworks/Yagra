// SPDX-License-Identifier: AGPL-3.0-only
//! Devices managed by a cloud service (ADR-299) — which organizations are read, and what each one
//! holds. Juniper Mist is the first service. The sync itself is `yagra-cloud`'s.
//!
//! **A token leaves here only toward a host on the provider's own list** ([`region_host`]), checked
//! before the token is opened. A saved credential is opened only when its kind is that provider's
//! (`yagra_cloud::open_saved_token`). What the service says when it refuses goes to the log as a
//! closed word and never to the client.
//!
//! Every write also refuses a folder-scoped caller, for the reason a Meraki organization's do: an
//! organization is not inside anybody's folders.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, RequireView, Scoped};
use super::meraki::OrgRemovalPreview;
use super::ApiState;
use axum::{
    extract::Path,
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use yagra_base::device_import::state::DeviceState;
use yagra_base::device_import::sync::SyncFailure;
use yagra_base::secrets::cloud_token_kind;
use yagra_cloud::collect::CollectFailure;
use yagra_cloud::inventory::{CloudDeviceCounts, DeviceRecord};
use yagra_cloud::{CloudOrg, NewCloudOrg, OrgSettings, SavedTokenError, INTERVAL_SECS};
use yagra_common::cloud::{CloudDeviceKind, CloudProvider};
use yagra_transport::{CloudFetchError, CloudOrgInfo};

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_cloud_providers,
    discover_cloud_orgs,
    list_cloud_orgs,
    create_cloud_orgs,
    update_cloud_org,
    get_cloud_org_removal,
    delete_cloud_org,
    sync_cloud_org,
    list_cloud_devices
))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/cloud/providers", get(list_cloud_providers))
        .route(
            "/api/v1/cloud/orgs",
            get(list_cloud_orgs).post(create_cloud_orgs),
        )
        .route("/api/v1/cloud/orgs/discover", post(discover_cloud_orgs))
        .route(
            "/api/v1/cloud/orgs/:id",
            put(update_cloud_org).delete(delete_cloud_org),
        )
        .route("/api/v1/cloud/orgs/:id/removal", get(get_cloud_org_removal))
        .route("/api/v1/cloud/orgs/:id/sync", post(sync_cloud_org))
        .route("/api/v1/cloud/orgs/:id/devices", get(list_cloud_devices))
}

/// The most organizations one request may add. Each is asked for by id before it is stored.
const MAX_ORGS_PER_REQUEST: usize = 50;

/// The reason string is repeated by the route ledger's `CLOUD_WRITE` line.
fn cloud_is_deployment_wide(scope: &super::scope::NodeScope) -> Result<(), ApiError> {
    super::scope::require_fleet_wide(
        scope,
        "a cloud-managed organization is monitored as a whole, across every folder, so an account \
         restricted to folders cannot change it",
    )
}

fn no_org(id: Uuid) -> ApiError {
    ApiError::not_found("cloud_org_not_found", format!("no cloud organization {id}"))
}

fn internal(context: &'static str) -> impl Fn(anyhow::Error) -> ApiError {
    move |e| ApiError::from_internal(e.as_ref(), context, "failed to use the cloud organizations")
}

/// The host a request names, if it is one of the provider's own.
fn region_host(provider: CloudProvider, host: &str) -> Result<&str, ApiError> {
    let host = host.trim();
    if provider.is_api_host(host) {
        Ok(host)
    } else {
        Err(ApiError::bad_request(
            "invalid_api_host",
            format!("api_host is not one of {}'s API hosts", provider.label()),
        ))
    }
}

/// A failed read as an answer. `Auth` has a code of its own because it is the one the operator
/// fixes by pasting another token.
fn upstream_error(provider: CloudProvider, e: CloudFetchError) -> ApiError {
    tracing::warn!(
        provider = provider.as_str(),
        reason = e.token(),
        "cloud: asking for organizations failed"
    );
    match e {
        CloudFetchError::Auth(_) => ApiError::bad_gateway(
            "cloud_token_refused",
            format!("{} refused the API token", provider.label()),
        ),
        _ => ApiError::bad_gateway(
            "cloud_upstream_error",
            format!("the {} API call failed", provider.label()),
        ),
    }
}

/// Where a request's token comes from.
enum TokenSource {
    /// Typed. Sealed as a new credential if an organization is added with it.
    Typed(String),
    /// A credential of the provider's own kind already stored here.
    Saved(Uuid),
}

/// **Exactly one** of the two fields. Both is refused rather than resolved: whichever quietly won
/// would be the wrong one half the time.
fn token_source(token: Option<&str>, saved: Option<Uuid>) -> Result<TokenSource, ApiError> {
    match (token.map(str::trim).filter(|t| !t.is_empty()), saved) {
        (Some(_), Some(_)) => Err(ApiError::bad_request(
            "invalid_request",
            "send token or credential_id, not both",
        )),
        (Some(t), None) => Ok(TokenSource::Typed(t.to_owned())),
        (None, Some(id)) => Ok(TokenSource::Saved(id)),
        (None, None) => Err(ApiError::bad_request(
            "invalid_token",
            "token or credential_id is required",
        )),
    }
}

async fn resolve_token(
    admin: &super::AdminState,
    provider: CloudProvider,
    source: &TokenSource,
) -> Result<String, ApiError> {
    let id = match source {
        TokenSource::Typed(token) => return Ok(token.clone()),
        TokenSource::Saved(id) => *id,
    };
    yagra_cloud::open_saved_token(&admin.creds, id, provider)
        .await
        .map_err(|e| match e {
            SavedTokenError::NotFound => {
                ApiError::bad_request("invalid_credential", format!("no credential {id}"))
            }
            SavedTokenError::WrongKind => ApiError::bad_request(
                "invalid_credential",
                format!("credential {id} is not a {} API token", provider.label()),
            ),
            SavedTokenError::Unreadable(e) => ApiError::from_internal(
                e.as_ref(),
                "open saved cloud token",
                "failed to read the saved API token",
            ),
        })
}

/// Ask for one organization by its id.
async fn named_org(
    admin: &super::AdminState,
    provider: CloudProvider,
    host: &str,
    token: &str,
    org_id: &str,
) -> Result<CloudOrgInfo, ApiError> {
    admin
        .cloud_sync
        .directory()
        .organization(provider, host, token, org_id)
        .await
        .map_err(|e| match e {
            // An id that is not one, or that names nothing.
            CloudFetchError::Config | CloudFetchError::Status(400 | 404) => ApiError::bad_request(
                "unknown_org",
                "an organization id is not one this API token can see",
            ),
            e => upstream_error(provider, e),
        })
}

/// One API host of a service.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudRegionView {
    host: &'static str,
    /// The service's own name for the region.
    name: &'static str,
}

/// A cloud service Yagra can read devices from.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudProviderView {
    provider: CloudProvider,
    /// The credential kind that holds its API token.
    credential_kind: &'static str,
    /// Its API hosts. A token works only on the one its organization lives in.
    regions: Vec<CloudRegionView>,
}

/// The cloud services this version can read, and where each one's API is.
#[utoipa::path(
    get, path = "/api/v1/cloud/providers", tag = "cloud",
    responses(
        (status = 200, description = "The services and their API hosts; the same on every deployment of this version", body = Vec<CloudProviderView>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
    ),
)]
async fn list_cloud_providers(_guard: RequireView) -> Json<Vec<CloudProviderView>> {
    Json(
        CloudProvider::ALL
            .iter()
            .map(|p| CloudProviderView {
                provider: *p,
                credential_kind: cloud_token_kind(*p),
                regions: p
                    .regions()
                    .iter()
                    .map(|r| CloudRegionView {
                        host: r.host,
                        name: r.name,
                    })
                    .collect(),
            })
            .collect(),
    )
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CloudDiscoverReq {
    provider: CloudProvider,
    /// One of the provider's API hosts (`GET /cloud/providers`).
    api_host: String,
    /// A token typed by the operator. Send this **or** `credential_id`, never both.
    #[serde(default)]
    token: Option<String>,
    /// A stored credential of the provider's own kind.
    #[serde(default)]
    credential_id: Option<Uuid>,
    /// Ask for this organization instead of for the ones the token lists. Some tokens list none.
    #[serde(default)]
    org_id: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudOrgOption {
    /// The service's own id.
    id: String,
    name: String,
    /// It is monitored here already; adding it again changes nothing.
    already_added: bool,
}

/// List the organizations a token can read. Read-only toward the service, and stores nothing.
#[utoipa::path(
    post, path = "/api/v1/cloud/orgs/discover", tag = "cloud",
    request_body = CloudDiscoverReq,
    responses(
        (status = 200, description = "The organizations the token can read. Empty when the token names none: send `org_id` then", body = Vec<CloudOrgOption>),
        (status = 400, description = "`invalid_api_host`, `invalid_token` (none sent), `invalid_request` (both sent), `invalid_credential`, or `unknown_org`", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 502, description = "The service refused the token (`cloud_token_refused`), or the call failed (`cloud_upstream_error`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn discover_cloud_orgs(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<CloudDiscoverReq>,
) -> ApiResult<Json<Vec<CloudOrgOption>>> {
    cloud_is_deployment_wide(&scope)?;
    let provider = body.provider;
    let source = token_source(body.token.as_deref(), body.credential_id)?;
    let host = region_host(provider, &body.api_host)?;
    let token = resolve_token(&admin, provider, &source).await?;
    let seen = match body.org_id.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => vec![named_org(&admin, provider, host, &token, id).await?],
        _ => admin
            .cloud_sync
            .directory()
            .organizations(provider, host, &token)
            .await
            .map_err(|e| upstream_error(provider, e))?,
    };
    let here = admin
        .cloud_orgs
        .list()
        .await
        .map_err(internal("list cloud orgs"))?;
    Ok(Json(
        seen.into_iter()
            .map(|o| CloudOrgOption {
                already_added: here
                    .iter()
                    .any(|h| h.provider == provider && h.org_id == o.id),
                id: o.id,
                name: o.name,
            })
            .collect(),
    ))
}

/// How many of an organization's devices are in each state.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudDeviceCountsView {
    /// Devices the service lists.
    seen: u32,
    /// Of those, the ones that are nodes here.
    monitored: u32,
    /// Nodes whose device the service no longer lists.
    missing: u32,
}

/// The token's request allowance, as the service last gave it.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudUsageView {
    /// Requests the token has made in the service's current period, by every program using it.
    requests: u32,
    limit: u32,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudOrgView {
    id: Uuid,
    provider: CloudProvider,
    /// The service's own id for it.
    org_id: String,
    name: String,
    api_host: String,
    enabled: bool,
    /// How often it is set to be read, in seconds.
    interval_secs: u32,
    /// How often it is read, in seconds, while that is less often than `interval_secs`: its token's
    /// hourly allowance of API requests would not last. `null` while it is read as set.
    slowed_to_secs: Option<u32>,
    /// Which stored credential holds its token. An id, never the token.
    credential_id: Uuid,
    /// When the last **successful** sync ran. A failed one does not move it.
    last_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    /// `null` until a sync has run.
    last_sync_ok: Option<bool>,
    /// Why the last sync failed; `null` after a success. A closed vocabulary, never upstream text.
    last_sync_error: Option<SyncFailure>,
    /// A sync was asked for and has not been answered yet.
    sync_requested: bool,
    /// How many sites it has.
    sites: u32,
    devices: CloudDeviceCountsView,
    /// `null` until the service has said.
    usage: Option<CloudUsageView>,
    /// Whether a new device becomes a node by itself.
    import_devices: bool,
    /// Whether a new node is filed in the folder whose IP range holds its address, before the
    /// organization's own folders are used.
    file_by_prefix: bool,
    /// The reads of its devices' states that are failing now; `null` while they succeed, or when
    /// none is sent.
    collect_failure: Option<CollectFailure>,
}

fn org_view(
    o: CloudOrg,
    devices: CloudDeviceCounts,
    sites: u32,
    slowed_to_secs: Option<u32>,
) -> CloudOrgView {
    CloudOrgView {
        id: o.id,
        provider: o.provider,
        org_id: o.org_id,
        name: o.name,
        api_host: o.api_host,
        enabled: o.enabled,
        interval_secs: o.interval_secs,
        slowed_to_secs,
        credential_id: o.credential_id,
        last_sync_at: o.last_sync_at,
        last_sync_ok: o.last_sync_ok,
        last_sync_error: o.last_sync_error,
        sync_requested: o.sync_requested_at.is_some(),
        sites,
        devices: CloudDeviceCountsView {
            seen: devices.seen,
            monitored: devices.monitored,
            missing: devices.missing,
        },
        usage: o.usage.map(|u| CloudUsageView {
            requests: u.requests,
            limit: u.limit,
        }),
        import_devices: o.import_devices,
        file_by_prefix: o.file_by_prefix,
        collect_failure: o.collect_failure,
    }
}

/// The cloud-managed organizations read here.
#[utoipa::path(
    get, path = "/api/v1/cloud/orgs", tag = "cloud",
    responses(
        (status = 200, description = "Every organization with its last sync and what it holds", body = Vec<CloudOrgView>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_cloud_orgs(_guard: RequireView, admin: Admin) -> ApiResult<Json<Vec<CloudOrgView>>> {
    Ok(Json(org_views(&admin).await?))
}

/// The seam REST and `get_config kind=cloud_orgs` both call.
pub(crate) async fn org_views(admin: &super::AdminState) -> ApiResult<Vec<CloudOrgView>> {
    let failed = internal("list cloud orgs");
    let orgs = admin.cloud_orgs.list().await.map_err(&failed)?;
    let devices = admin.cloud_inventory.counts().await.map_err(&failed)?;
    let sites = admin.cloud_inventory.site_counts().await.map_err(&failed)?;
    Ok(orgs
        .into_iter()
        .map(|o| {
            let id = o.id;
            org_view(
                o,
                devices.get(&id).copied().unwrap_or_default(),
                sites.get(&id).copied().unwrap_or_default(),
                admin.cloud_sync.slowed_to(id),
            )
        })
        .collect())
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CreateCloudOrgsReq {
    provider: CloudProvider,
    /// One of the provider's API hosts (`GET /cloud/providers`).
    api_host: String,
    /// A token typed by the operator, sealed as a new credential. Send this **or**
    /// `credential_id`.
    #[serde(default)]
    token: Option<String>,
    /// A stored credential of the provider's own kind, which the new organizations share.
    #[serde(default)]
    credential_id: Option<Uuid>,
    /// The service's own ids, at most 50.
    org_ids: Vec<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudOrgsCreated {
    created: u32,
    /// Asked for, and here already.
    already_added: u32,
}

/// Start reading organizations. The first sync of each runs within seconds.
#[utoipa::path(
    post, path = "/api/v1/cloud/orgs", tag = "cloud",
    request_body = CreateCloudOrgsReq,
    responses(
        (status = 201, description = "Added; one that was here already is counted and left as it is", body = CloudOrgsCreated),
        (status = 400, description = "`invalid_api_host`, `invalid_token` (none sent), `invalid_request` (both sent, or no or too many organizations), `invalid_credential`, or `unknown_org`. Nothing is stored", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 502, description = "The service refused the token (`cloud_token_refused`), or the call failed (`cloud_upstream_error`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn create_cloud_orgs(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<CreateCloudOrgsReq>,
) -> ApiResult<(StatusCode, Json<CloudOrgsCreated>)> {
    cloud_is_deployment_wide(&scope)?;
    let provider = body.provider;
    let asked: std::collections::BTreeSet<&str> = body
        .org_ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .collect();
    if asked.is_empty() || asked.len() > MAX_ORGS_PER_REQUEST {
        return Err(ApiError::bad_request(
            "invalid_request",
            format!("between 1 and {MAX_ORGS_PER_REQUEST} org_ids are required"),
        ));
    }
    let source = token_source(body.token.as_deref(), body.credential_id)?;
    let host = region_host(provider, &body.api_host)?;
    let token = resolve_token(&admin, provider, &source).await?;

    // Every one is asked for before any is stored: it proves the token can read each of them, and
    // gives the id and name as the service spells them.
    let mut orgs = Vec::with_capacity(asked.len());
    for id in asked {
        orgs.push(named_org(&admin, provider, host, &token, id).await?);
    }
    let failed = internal("create cloud orgs");
    let here = admin.cloud_orgs.list().await.map_err(&failed)?;
    let (known, fresh): (Vec<_>, Vec<_>) = orgs.into_iter().partition(|o| {
        here.iter()
            .any(|h| h.provider == provider && h.org_id == o.id)
    });
    let mut done = CloudOrgsCreated {
        created: 0,
        already_added: u32::try_from(known.len()).unwrap_or(u32::MAX),
    };
    let Some(first) = fresh.first() else {
        return Ok((StatusCode::CREATED, Json(done)));
    };
    let credential = match source {
        TokenSource::Saved(id) => id,
        TokenSource::Typed(_) => {
            let name = match fresh.len() {
                1 => format!("{} — {}", provider.label(), first.name),
                n => format!("{} — {} +{}", provider.label(), first.name, n - 1),
            };
            admin
                .creds
                .create(
                    &name,
                    cloud_token_kind(provider),
                    serde_json::json!({ "token": token }).to_string().as_bytes(),
                )
                .await
                .map_err(&failed)?
        }
    };
    for org in fresh {
        let new = NewCloudOrg {
            provider,
            org_id: org.id,
            name: org.name,
            api_host: host.to_owned(),
        };
        match admin
            .cloud_orgs
            .create(&new, credential)
            .await
            .map_err(&failed)?
        {
            Some(_) => done.created += 1,
            // Added by another request since the list was read.
            None => done.already_added += 1,
        }
    }
    Ok((StatusCode::CREATED, Json(done)))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct UpdateCloudOrgReq {
    /// Off sends the service nothing, and keeps what was read. A setting that is absent stays as it
    /// is; so does each one below.
    #[serde(default)]
    enabled: Option<bool>,
    /// How often it is read, in seconds: 60 to 3600.
    #[serde(default)]
    interval_secs: Option<u32>,
    /// Whether a new device becomes a node by itself.
    #[serde(default)]
    import_devices: Option<bool>,
    #[serde(default)]
    file_by_prefix: Option<bool>,
}

/// Change how an organization is read.
#[utoipa::path(
    put, path = "/api/v1/cloud/orgs/{id}", tag = "cloud",
    params(("id" = Uuid, Path, description = "Organization row id")),
    request_body = UpdateCloudOrgReq,
    responses(
        (status = 204, description = "Stored"),
        (status = 400, description = "`invalid_interval`", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such organization", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn update_cloud_org(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateCloudOrgReq>,
) -> ApiResult<StatusCode> {
    cloud_is_deployment_wide(&scope)?;
    if body
        .interval_secs
        .is_some_and(|s| !INTERVAL_SECS.contains(&s))
    {
        return Err(ApiError::bad_request(
            "invalid_interval",
            format!(
                "interval_secs must be between {} and {}",
                INTERVAL_SECS.start(),
                INTERVAL_SECS.end()
            ),
        ));
    }
    let to = OrgSettings {
        enabled: body.enabled,
        interval_secs: body.interval_secs,
        import_devices: body.import_devices,
        file_by_prefix: body.file_by_prefix,
    };
    if admin
        .cloud_orgs
        .update(id, to)
        .await
        .map_err(internal("update cloud org"))?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_org(id))
    }
}

/// What deleting this organization would take and leave. Changes nothing.
#[utoipa::path(
    get, path = "/api/v1/cloud/orgs/{id}/removal", tag = "cloud",
    params(("id" = Uuid, Path, description = "Organization row id")),
    responses(
        (status = 200, description = "Counts as of now", body = OrgRemovalPreview),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such organization", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_cloud_org_removal(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<OrgRemovalPreview>> {
    cloud_is_deployment_wide(&scope)?;
    let counts = admin
        .cloud_orgs
        .removal(id)
        .await
        .map_err(internal("plan cloud org removal"))?
        .ok_or_else(|| no_org(id))?;
    Ok(Json(counts.into()))
}

/// Delete an organization and its nodes, wherever they are filed (ADR-174).
///
/// Its folders go when they are left empty. A node the service did not import, and a folder a
/// person made, stay where they are, with the folders above them. `GET …/removal` gives the counts
/// first.
#[utoipa::path(
    delete, path = "/api/v1/cloud/orgs/{id}", tag = "cloud",
    params(("id" = Uuid, Path, description = "Organization row id")),
    responses(
        (status = 204, description = "Removed, with its nodes and the folders they leave empty. Other nodes, and folders a person made, stay. Its credential is kept"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such organization", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_cloud_org(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    cloud_is_deployment_wide(&scope)?;
    if admin
        .cloud_orgs
        .delete(id)
        .await
        .map_err(internal("delete cloud org"))?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_org(id))
    }
}

/// Ask for a sync now. It runs in the background; `sync_requested` on the organization clears when
/// it has.
#[utoipa::path(
    post, path = "/api/v1/cloud/orgs/{id}/sync", tag = "cloud",
    params(("id" = Uuid, Path, description = "Organization row id")),
    responses(
        (status = 202, description = "Asked for, or already was"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such organization", body = super::error::ErrorBody),
        (status = 409, description = "The organization is paused (`cloud_org_paused`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn sync_cloud_org(
    _guard: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    cloud_is_deployment_wide(&scope)?;
    let failed = internal("request a cloud sync");
    let org = admin
        .cloud_orgs
        .get(id)
        .await
        .map_err(&failed)?
        .ok_or_else(|| no_org(id))?;
    // Paused means "send the service nothing", and a button must not be a way round it.
    if !org.enabled {
        return Err(ApiError::conflict(
            "cloud_org_paused",
            "this organization is paused; resume it before syncing",
        ));
    }
    if admin.cloud_orgs.request_sync(id).await.map_err(&failed)? {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err(no_org(id))
    }
}

/// One device of an organization, as the last successful sync recorded it.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct CloudDeviceView {
    /// The service's own id for it.
    device_id: String,
    /// Empty when the service gives it none.
    name: String,
    /// `null` for a kind of device this version does not know; `reported_kind` has the service's
    /// word.
    kind: Option<CloudDeviceKind>,
    /// Present only when `kind` is `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reported_kind: Option<String>,
    model: Option<String>,
    serial: Option<String>,
    mac: Option<String>,
    /// `null` for a device assigned to no site.
    site_id: Option<String>,
    site_name: Option<String>,
    #[schema(value_type = Option<String>)]
    address: Option<std::net::IpAddr>,
    state: DeviceState,
    /// The node it is monitored as; `null` unless `state` is `monitored` or `missing`.
    node_id: Option<Uuid>,
    first_seen_at: chrono::DateTime<chrono::Utc>,
}

impl From<DeviceRecord> for CloudDeviceView {
    fn from(d: DeviceRecord) -> Self {
        let kind = d.kind();
        let about = d.described;
        Self {
            device_id: d.device_id,
            name: about.name,
            reported_kind: kind.is_none().then_some(about.kind),
            kind,
            model: about.model,
            serial: about.serial,
            mac: about.mac,
            site_id: about.site_id,
            site_name: d.site_name,
            address: about.address,
            state: d.state,
            node_id: d.node_id,
            first_seen_at: d.first_seen_at,
        }
    }
}

/// An organization's devices, monitored here or not.
#[utoipa::path(
    get, path = "/api/v1/cloud/orgs/{id}/devices", tag = "cloud",
    params(("id" = Uuid, Path, description = "Organization row id")),
    responses(
        (status = 200, description = "Its devices as the last successful sync recorded them", body = Vec<CloudDeviceView>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such organization", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_cloud_devices(
    _guard: RequireView,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<CloudDeviceView>>> {
    Ok(Json(device_views(&admin, &scope, id).await?))
}

/// The seam both surfaces call, so the scoped refusal is decided once.
pub(crate) async fn device_views(
    admin: &super::AdminState,
    scope: &super::scope::NodeScope,
    org: Uuid,
) -> ApiResult<Vec<CloudDeviceView>> {
    super::scope::require_fleet_wide(
        scope,
        "the list names every device in an organization with its address, and one that is not a \
         node here is in no folder, so an account restricted to folders cannot read it",
    )?;
    let failed = internal("list cloud devices");
    if admin.cloud_orgs.get(org).await.map_err(&failed)?.is_none() {
        return Err(no_org(org));
    }
    let devices = admin.cloud_inventory.devices(org).await.map_err(&failed)?;
    Ok(devices.into_iter().map(CloudDeviceView::from).collect())
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::{live_state_with_cloud, scoped_token, send, token};
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use yagra_cloud::sync::CloudDirectory;
    use yagra_common::Role;
    use yagra_transport::{
        CloudInventory, CloudListedDevice, CloudSiteInfo, CloudUsage, ReadShape,
    };

    const ORGS: &str = "/api/v1/cloud/orgs";

    /// A service with two organizations, remembering the tokens it was handed.
    #[derive(Default)]
    struct Service {
        tokens: Mutex<Vec<String>>,
    }

    fn orgs() -> Vec<CloudOrgInfo> {
        [("org-1", "Acme"), ("org-2", "Globex")]
            .map(|(id, name)| CloudOrgInfo {
                id: id.to_owned(),
                name: name.to_owned(),
            })
            .to_vec()
    }

    #[async_trait::async_trait]
    impl CloudDirectory for Service {
        async fn organizations(
            &self,
            _: CloudProvider,
            _: &str,
            token: &str,
        ) -> Result<Vec<CloudOrgInfo>, CloudFetchError> {
            self.tokens.lock().unwrap().push(token.to_owned());
            if token == "refused" {
                return Err(CloudFetchError::Auth(401));
            }
            Ok(orgs())
        }
        async fn organization(
            &self,
            _: CloudProvider,
            _: &str,
            token: &str,
            org_id: &str,
        ) -> Result<CloudOrgInfo, CloudFetchError> {
            self.tokens.lock().unwrap().push(token.to_owned());
            orgs()
                .into_iter()
                .find(|o| o.id == org_id)
                .ok_or(CloudFetchError::Status(404))
        }
        async fn inventory(
            &self,
            _: &CloudOrg,
            _: &str,
        ) -> Result<CloudInventory, CloudFetchError> {
            Ok(CloudInventory {
                requests: 0,
                sites: vec![CloudSiteInfo {
                    id: "site-a".to_owned(),
                    name: "Site A".to_owned(),
                }],
                devices: vec![CloudListedDevice {
                    id: "dev-1".to_owned(),
                    name: "ap-01".to_owned(),
                    serial: None,
                    mac: None,
                    model: Some("AP43".to_owned()),
                    kind: None,
                    raw_kind: "mxedge".to_owned(),
                    site_id: Some("site-a".to_owned()),
                    address: None,
                    connected: true,
                }],
            })
        }
        async fn usage(&self, _: &CloudOrg, _: &str) -> Result<CloudUsage, CloudFetchError> {
            Err(CloudFetchError::Network)
        }
        async fn shapes(&self, _: &CloudOrg, _: &str) -> Result<Vec<ReadShape>, CloudFetchError> {
            Ok(vec![ReadShape {
                read: "self",
                outcome: "ok",
                ..ReadShape::default()
            }])
        }
    }

    #[test]
    fn a_token_only_goes_to_the_providers_own_hosts() {
        assert!(region_host(CloudProvider::Mist, " api.eu.mist.com ").is_ok());
        for host in [
            "",
            "example.com",
            "api.mist.com.example.com",
            "https://api.mist.com",
            "api.mist.com:8443",
        ] {
            assert!(region_host(CloudProvider::Mist, host).is_err(), "{host}");
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn an_organization_is_added_read_changed_and_removed(pool: sqlx::PgPool) {
        let service = Arc::new(Service::default());
        let st = live_state_with_cloud(pool.clone(), service.clone()).await;
        let operator = token(&st, Role::Operator);

        let discover = format!("{ORGS}/discover");
        let base = json!({ "provider": "mist", "api_host": "api.mist.com" });
        let with = |extra: serde_json::Value| {
            let mut b = base.clone();
            b.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            Some(b)
        };
        let (status, body) = send(
            &st,
            "POST",
            &discover,
            &operator,
            with(json!({ "token": "typed" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().unwrap().len(), 2);
        assert_eq!(body[0]["already_added"], false);

        // Refusals: nothing is stored by any of them.
        for (extra, want, code) in [
            (json!({ "token": "refused" }), 502, "cloud_token_refused"),
            (json!({}), 400, "invalid_token"),
            (
                json!({ "token": "t", "api_host": "example.com" }),
                400,
                "invalid_api_host",
            ),
            (
                json!({ "token": "t", "org_id": "org-9" }),
                400,
                "unknown_org",
            ),
        ] {
            let (status, body) = send(&st, "POST", &discover, &operator, with(extra)).await;
            assert_eq!(status.as_u16(), want, "{body}");
            assert_eq!(body["error"]["code"], code);
        }
        let (status, body) = send(
            &st,
            "POST",
            ORGS,
            &operator,
            with(json!({ "token": "t", "org_ids": ["org-1", "org-9"] })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(yagra_base::pgtest::rows(&pool, "cloud_orgs").await, 0);
        assert_eq!(yagra_base::pgtest::rows(&pool, "credentials").await, 0);

        // Typed: sealed once. Then the second organization under the saved token.
        let (status, body) = send(
            &st,
            "POST",
            ORGS,
            &operator,
            with(json!({ "token": "typed", "org_ids": ["org-1"] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body, json!({ "created": 1, "already_added": 0 }));
        let (_, list) = send(&st, "GET", ORGS, &operator, None).await;
        let credential = list[0]["credential_id"].clone();
        assert!(!list.to_string().contains("typed"), "{list}");
        service.tokens.lock().unwrap().clear();
        let (status, body) = send(
            &st,
            "POST",
            ORGS,
            &operator,
            with(json!({ "credential_id": credential, "org_ids": ["org-1", "org-2"] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body, json!({ "created": 1, "already_added": 1 }));
        assert_eq!(*service.tokens.lock().unwrap(), ["typed", "typed"]);
        assert_eq!(yagra_base::pgtest::rows(&pool, "credentials").await, 1);

        // A sync, and what it recorded.
        let id = list[0]["id"].as_str().unwrap().to_owned();
        let one = format!("{ORGS}/{id}");
        let (status, _) = send(&st, "POST", &format!("{one}/sync"), &operator, None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let admin = st.admin.as_ref().unwrap();
        let org = admin
            .cloud_orgs
            .get(id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        admin.cloud_sync.sync_org(&org).await.expect("sync");
        let (status, devices) = send(&st, "GET", &format!("{one}/devices"), &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{devices}");
        assert_eq!(devices[0]["kind"], serde_json::Value::Null);
        assert_eq!(devices[0]["reported_kind"], "mxedge");
        assert_eq!(devices[0]["site_name"], "Site A");
        let (_, list) = send(&st, "GET", ORGS, &operator, None).await;
        assert_eq!(list[0]["devices"]["seen"], 1, "{list}");
        assert_eq!(list[0]["sites"], 1);
        assert_eq!(list[0]["sync_requested"], false);
        assert_eq!(list[0]["usage"], serde_json::Value::Null);

        // A problem report asks each, and says nothing of whose they are.
        let mut b = yagra_ops::support_bundle::BundleBuilder::new(1);
        super::super::support_cloud::add(&mut b, admin)
            .await
            .unwrap();
        let text = String::from_utf8(b.bytes_of("cloud/organizations.json").unwrap().to_vec());
        let text = text.unwrap();
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(file.as_array().unwrap().len(), 2, "{file}");
        assert_eq!(file[0]["reads"][0]["read"], "self");
        assert_eq!(file[0]["devices_listed"], 1);
        for no in ["Acme", "Globex", "org-1", "typed", id.as_str()] {
            assert!(!text.contains(no), "{no}: {text}");
        }

        // Paused: the button is refused, and the interval is held to its band.
        let put =
            |enabled: bool, secs: u32| Some(json!({ "enabled": enabled, "interval_secs": secs }));
        let (status, _) = send(&st, "PUT", &one, &operator, put(false, 30)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(&st, "PUT", &one, &operator, put(false, 600)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&st, "POST", &format!("{one}/sync"), &operator, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let asked = super::super::support_cloud::organizations(admin).await;
        let asked = serde_json::to_value(asked.unwrap()).unwrap();
        assert_eq!(asked[0]["reads"], json!([]), "a disabled one is left alone");
        assert_eq!(asked[1]["reads"][0]["outcome"], "ok");

        // What the request leaves out stays as it was.
        // The import settings alone: the pause and the interval above are another operator's. A limit an
        // earlier version took is read past.
        let more = json!({ "max_devices": 0, "import_devices": false });
        let (status, _) = send(&st, "PUT", &one, &operator, Some(more)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, list) = send(&st, "GET", ORGS, &operator, None).await;
        let row = list
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == id.as_str())
            .unwrap();
        assert_eq!(row["slowed_to_secs"], json!(null), "{row}");
        assert_eq!(row["enabled"], false);
        assert_eq!(row["interval_secs"], 600);
        assert_eq!(row["import_devices"], false);
        assert_eq!(row["file_by_prefix"], true);
        assert_eq!(row["collect_failure"], serde_json::Value::Null);

        // A problem report asks five, and says of the sixth that it did not.
        for n in 0..4 {
            let more = NewCloudOrg {
                provider: CloudProvider::Mist,
                org_id: format!("more-{n}"),
                name: format!("Zz {n}"),
                api_host: org.api_host.clone(),
            };
            let made = admin.cloud_orgs.create(&more, org.credential_id).await;
            assert!(made.expect("create").is_some());
        }
        let resumed = yagra_cloud::OrgSettings {
            enabled: Some(true),
            ..Default::default()
        };
        assert!(admin.cloud_orgs.update(org.id, resumed).await.unwrap());
        let asked = super::super::support_cloud::organizations(admin).await;
        let asked = serde_json::to_value(asked.unwrap()).unwrap();
        let skipped: Vec<bool> = asked
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["not_asked"].is_string())
            .collect();
        assert_eq!(skipped, [false, false, false, false, false, true]);

        let (status, _) = send(&st, "DELETE", &one, &operator, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&st, "DELETE", &one, &operator, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn a_folder_scoped_caller_may_neither_change_nor_list_devices(pool: sqlx::PgPool) {
        let service = Arc::new(Service::default());
        let st = live_state_with_cloud(pool, service.clone()).await;
        let scoped = scoped_token(&st, &[Uuid::from_u128(1)]);
        let id = Uuid::from_u128(2);
        let add = json!({ "provider": "mist", "api_host": "api.mist.com", "token": "t", "org_ids": ["org-1"] });
        for (method, path, body) in [
            ("POST", ORGS.to_owned(), Some(add.clone())),
            ("POST", format!("{ORGS}/discover"), Some(add)),
            (
                "PUT",
                format!("{ORGS}/{id}"),
                Some(json!({ "enabled": true, "interval_secs": 300 })),
            ),
            ("DELETE", format!("{ORGS}/{id}"), None),
            ("POST", format!("{ORGS}/{id}/sync"), None),
            ("GET", format!("{ORGS}/{id}/devices"), None),
        ] {
            let (status, answer) = send(&st, method, &path, &scoped, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
            // The scope's refusal, not the role's.
            let code = answer["error"]["code"].as_str().unwrap_or_default();
            assert!(code.starts_with("scope_"), "{method} {path}: {code}");
        }
        assert!(service.tokens.lock().unwrap().is_empty());
    }
}
