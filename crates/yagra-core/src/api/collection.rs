// SPDX-License-Identifier: AGPL-3.0-only
//! What Yagra actually collects from a device: per-node collection items, the reusable templates a
//! profile attaches, and the interface inventory those items populate.
//!
//! Every write is `ManageConfig`, and so is every *read* except the interface list — a collection
//! set is monitoring configuration, not fleet status. The interface list is the exception because
//! it is device state an operator looks at, not a setting.
//!
//! **Every item carries an OID and a metric name that leave this process.** The metric name is
//! interpolated into TSDB queries and the OID is handed to SNMP, so both are validated at the edge
//! by [`validate_item`] before anything is stored — once a row exists, nothing revalidates it.
//!
//! Utilization is **derived here at read time, never stored** (ADR-012): pollers write raw counters
//! and rates come from the TSDB's `rate()`, which handles counter wrap and resets. Interface rows
//! join the stored metadata with those query-time values.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, ListSlot, RequireManageConfig, RequireView, Scoped, VisibleNode};
use super::util::{now_unix_s, page_limit, CreatedId};
use super::{is_valid_metric_name, is_valid_oid, ApiState};
use crate::discover::collection::CreateTemplateOutcome;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;
use yagra_common::{
    resolve_collection_set, OpticalFlavor, ScopedCollectionItem, METRIC_CISCO_TEMP_C,
    METRIC_IF_RX_POWER_DBM, METRIC_IF_TX_POWER_DBM,
};

// The staleness window lives with the column it describes (`repo::interfaces`), because it is one
// half of an invariant whose other half is the lazy-touch window the writer uses — see
// `INTERFACE_TOUCH_SECS`. This edge and the MCP node-status tool both read the same constant.
use yagra_base::repo::INTERFACE_STALE_SECS;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_node_collection,
    create_node_collection,
    delete_collection_item,
    list_node_interfaces,
    list_fleet_interfaces,
    list_collection_templates,
    create_collection_template,
    delete_collection_template,
    list_template_items,
    create_template_item,
    delete_template_item,
    list_profile_templates,
    set_profile_templates
))]
pub(super) struct Doc;

/// The collection routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/nodes/:node_id/collection",
            get(list_node_collection).post(create_node_collection),
        )
        .route(
            "/api/v1/collection/:item_id",
            delete(delete_collection_item),
        )
        .route("/api/v1/nodes/interfaces", get(list_fleet_interfaces))
        .route(
            "/api/v1/nodes/:node_id/interfaces",
            get(list_node_interfaces),
        )
        .route(
            "/api/v1/collection-templates",
            get(list_collection_templates).post(create_collection_template),
        )
        .route(
            "/api/v1/collection-templates/:id",
            delete(delete_collection_template),
        )
        .route(
            "/api/v1/collection-templates/:id/items",
            get(list_template_items).post(create_template_item),
        )
        .route(
            "/api/v1/collection-templates/:id/items/:item_id",
            delete(delete_template_item),
        )
        .route(
            "/api/v1/profiles/:id/templates",
            get(list_profile_templates).put(set_profile_templates),
        )
}

/// Create body for a collection item — the same shape whether it lands on a node or a template.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CreateCollectionItem {
    metric_name: String,
    oid: String,
    collection: String,
    metric_kind: String,
    enabled: Option<bool>,
}

/// Reject an item body at the edge.
///
/// One function for both creators on purpose: the node and template paths write into the same
/// table and feed the same poller, so an item that is unacceptable on one must be unacceptable on
/// the other. Two copies would eventually disagree, and the looser one becomes the way in.
fn validate_item(body: &CreateCollectionItem) -> Result<(), ApiError> {
    if !is_valid_metric_name(&body.metric_name) {
        return Err(ApiError::bad_request(
            "invalid_metric_name",
            "metric_name must be a valid identifier",
        ));
    }
    // The liveness sentinel is a *check* name, not a metric, and the two share an identity space:
    // `check_id` is a hash of `(node, name)`, so a collected metric spelled this way would land on
    // the node's liveness check state and have its samples fight the reachability outcome for the
    // same dwell window. Nothing downstream would report an error — the node would just start
    // flipping. Refuse it here, where the operator can be told why (ADR-075).
    if body.metric_name == crate::alerts::LIVENESS {
        return Err(ApiError::bad_request(
            "reserved_metric_name",
            "that name is reserved for the built-in reachability check",
        ));
    }
    if !is_valid_oid(&body.oid) {
        return Err(ApiError::bad_request(
            "invalid_oid",
            "oid must be a dotted numeric OID",
        ));
    }
    if !matches!(body.collection.as_str(), "scalar" | "table" | "optical")
        || !matches!(body.metric_kind.as_str(), "gauge" | "counter")
    {
        return Err(ApiError::bad_request(
            "invalid_collection_item",
            "collection must be scalar|table|optical and metric_kind gauge|counter",
        ));
    }
    // An optical item is not free-form: its OID selects a vendor dialect the poller implements,
    // and its metric name says which of the two readings it publishes (ADR-062). Both are refused
    // at the edge rather than accepted and ignored — an item that is stored, listed in the
    // collection editor and silently never collected is the worst of the three outcomes.
    if body.collection == "optical" {
        if OpticalFlavor::from_root(&body.oid).is_none() {
            return Err(ApiError::bad_request(
                "unknown_optical_dialect",
                "oid must be the entry OID of a supported optical MIB",
            ));
        }
        // The correlated Cisco table carries one reading that is not a port's: the chassis
        // temperature (ADR-070 decision 2). It is permitted **only** for that dialect, because
        // only that walk produces rows with no interface behind them — allowing it everywhere
        // would let an operator configure an item the poller can never publish, which is the
        // "stored, listed, silently never collected" outcome this whole block exists to prevent.
        let permitted: &[&str] = match OpticalFlavor::from_root(&body.oid) {
            Some(OpticalFlavor::CiscoEntitySensor) => &[
                METRIC_IF_RX_POWER_DBM,
                METRIC_IF_TX_POWER_DBM,
                METRIC_CISCO_TEMP_C,
            ],
            _ => &[METRIC_IF_RX_POWER_DBM, METRIC_IF_TX_POWER_DBM],
        };
        if !permitted.contains(&body.metric_name.as_str()) {
            return Err(ApiError::bad_request(
                "invalid_optical_metric",
                "an optical item must be named if_rx_power_dbm or if_tx_power_dbm \
                 (or cisco_temp_c, for the Cisco sensor dialect)",
            ));
        }
        if body.metric_kind != "gauge" {
            return Err(ApiError::bad_request(
                "invalid_optical_metric",
                "optical power is a gauge, never a counter",
            ));
        }
    }
    Ok(())
}

/// `?resolved=true` returns the effective set rather than the node's own overrides.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct CollectionQuery {
    resolved: Option<bool>,
}

/// The two shapes `GET /nodes/:id/collection` answers with, as one type.
///
/// `#[serde(untagged)]`, so the bytes are the same bare array either arm always sent — the union
/// exists because the response shape depends on a *query parameter*, which OpenAPI cannot express,
/// and an undescribed body pushed the difference onto the client to guess. The stored view carries
/// item ids and scope; the resolved view is the poller's effective set and has neither.
#[derive(Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub(crate) enum NodeCollection {
    /// Default: the node's own overrides, each with its id and scope.
    Stored(Vec<crate::discover::collection::StoredCollectionItem>),
    /// `?resolved=true`: the effective set after profile defaults, as the poller sees it.
    Resolved(Vec<yagra_common::CollectionItem>),
}

/// A node's collection items: its own overrides, or — with `?resolved=true` — the effective set
/// after the profile's defaults are overridden by them. The resolved view is what the poller sees.
#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/collection", tag = "collection",
    params(("node_id" = Uuid, Path, description = "Node id"), CollectionQuery),
    responses(
        (status = 200, description = "The node's own stored items, or — with `?resolved=true` — the effective set the poller sees, which carries no item ids", body = NodeCollection),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node (resolved view only)", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn list_node_collection(
    _guard: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
    Query(q): Query<CollectionQuery>,
) -> ApiResult<Json<NodeCollection>> {
    Ok(Json(
        node_collection(&admin, node_id, q.resolved.unwrap_or(false)).await?,
    ))
}

/// A node's collection set — the seam both edges call.
///
/// `resolved` picks the arm: `false` is the node's own stored overrides, `true` is the effective
/// set after profile defaults, which is what the poller actually collects. The two are a `#[serde(untagged)]`
/// union rather than two functions because the shape depends on an argument, and a caller that
/// cannot tell them apart is the bug this type exists to prevent.
pub(crate) async fn node_collection(
    admin: &super::AdminState,
    node_id: Uuid,
    resolved: bool,
) -> ApiResult<NodeCollection> {
    if !resolved {
        let list = admin
            .collection
            .list_items("node", node_id)
            .await
            .map_err(|e| {
                ApiError::from_internal(
                    e.as_ref(),
                    "list node collection",
                    "failed to list collection set",
                )
            })?;
        return Ok(NodeCollection::Stored(list));
    }
    let scoped = resolved_node_items(admin, node_id).await?;
    Ok(NodeCollection::Resolved(resolve_collection_set(&scoped)))
}

/// Every enabled item that applies to a node — its profile's sets plus its own overrides — each
/// tagged with its scope and the set it came from, **before** resolution. 404s an unknown node.
///
/// The metric inventory reads this rather than `node_collection(.., true)` because it needs the
/// set each winner came from (ADR-046 Inc.9), which the resolved `CollectionItem`s do not carry.
/// Both then resolve with the one rule, `yagra_common::resolve_scoped`.
pub(crate) async fn resolved_node_items(
    admin: &super::AdminState,
    node_id: Uuid,
) -> ApiResult<Vec<ScopedCollectionItem>> {
    let node = admin
        .repo
        .get_node(node_id)
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "get node", "failed to load node"))?;
    let profile = node
        .ok_or_else(|| ApiError::not_found("node_not_found", format!("no node {node_id}")))?
        .profile
        .map(|p| p.0);
    admin
        .collection
        .list_items_for_node(node_id, profile)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "resolve collection",
                "failed to resolve collection set",
            )
        })
}

#[utoipa::path(
    post, path = "/api/v1/nodes/{node_id}/collection", tag = "collection",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = CreateCollectionItem,
    responses(
        (status = 201, description = "Item created", body = CreatedId),
        (status = 400, description = "The metric name is not an identifier, the OID is not dotted-numeric, or collection/metric_kind is out of vocabulary", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "The node is outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn create_node_collection(
    _guard: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
    Json(body): Json<CreateCollectionItem>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    validate_item(&body)?;
    let id = admin
        .collection
        .create_item(
            "node",
            node_id,
            &body.metric_name,
            &body.oid,
            &body.collection,
            &body.metric_kind,
            body.enabled.unwrap_or(true),
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create collection item",
                "failed to create collection item",
            )
        })?;
    Ok((StatusCode::CREATED, Json(CreatedId { id })))
}

#[utoipa::path(
    delete, path = "/api/v1/collection/{item_id}", tag = "collection",
    params(("item_id" = Uuid, Path, description = "Collection item id")),
    responses(
        (status = 204, description = "Item deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such collection item", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn delete_collection_item(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(item_id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    match admin.collection.delete_item(item_id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "collection_item_not_found",
            format!("no collection item {item_id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "delete collection item",
            "failed to delete collection item",
        )),
    }
}

/// Create-template body.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CreateTemplate {
    name: String,
    description: Option<String>,
}

/// Replace-all body for a profile's attached templates.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct SetProfileTemplates {
    template_ids: Vec<Uuid>,
}

#[utoipa::path(
    get, path = "/api/v1/collection-templates", tag = "collection",
    responses(
        (status = 200, description = "Every collection template with its item count", body = Vec<crate::discover::collection::TemplateSummary>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn list_collection_templates(
    _guard: RequireManageConfig,
    admin: Admin,
) -> ApiResult<Json<Vec<crate::discover::collection::TemplateSummary>>> {
    let list = admin.collection.list_templates().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list templates",
            "failed to list collection templates",
        )
    })?;
    Ok(Json(list))
}

#[utoipa::path(
    post, path = "/api/v1/collection-templates", tag = "collection",
    request_body = CreateTemplate,
    responses(
        (status = 201, description = "Template created", body = CreatedId),
        (status = 400, description = "The template name is blank", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 409, description = "A template with that name already exists", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn create_collection_template(
    _guard: RequireManageConfig,
    admin: Admin,
    Json(body): Json<CreateTemplate>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "template name must not be empty",
        ));
    }
    match admin
        .collection
        .create_template(name, body.description.as_deref())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create template",
                "failed to create collection template",
            )
        })? {
        CreateTemplateOutcome::Created(id) => Ok((StatusCode::CREATED, Json(CreatedId { id }))),
        CreateTemplateOutcome::NameTaken => Err(ApiError::conflict(
            "template_name_taken",
            "a template with that name already exists",
        )),
    }
}

#[utoipa::path(
    delete, path = "/api/v1/collection-templates/{id}", tag = "collection",
    params(("id" = Uuid, Path, description = "Collection template id")),
    responses(
        (status = 204, description = "Template deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such template", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn delete_collection_template(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    match admin.collection.delete_template(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "template_not_found",
            format!("no template {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "delete template",
            "failed to delete collection template",
        )),
    }
}

#[utoipa::path(
    get, path = "/api/v1/collection-templates/{id}/items", tag = "collection",
    params(("id" = Uuid, Path, description = "Collection template id")),
    responses(
        (status = 200, description = "The template's items", body = Vec<crate::discover::collection::TemplateItem>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn list_template_items(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<crate::discover::collection::TemplateItem>>> {
    let list = admin
        .collection
        .list_template_items(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "list template items",
                "failed to list template items",
            )
        })?;
    Ok(Json(list))
}

#[utoipa::path(
    post, path = "/api/v1/collection-templates/{id}/items", tag = "collection",
    params(("id" = Uuid, Path, description = "Collection template id")),
    request_body = CreateCollectionItem,
    responses(
        (status = 201, description = "Item created", body = CreatedId),
        (status = 400, description = "The metric name is not an identifier, the OID is not dotted-numeric, or collection/metric_kind is out of vocabulary", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn create_template_item(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<CreateCollectionItem>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    validate_item(&body)?;
    let item_id = admin
        .collection
        .create_template_item(
            id,
            &body.metric_name,
            &body.oid,
            &body.collection,
            &body.metric_kind,
            body.enabled.unwrap_or(true),
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create template item",
                "failed to create template item",
            )
        })?;
    Ok((StatusCode::CREATED, Json(CreatedId { id: item_id })))
}

#[utoipa::path(
    delete, path = "/api/v1/collection-templates/{id}/items/{item_id}", tag = "collection",
    params(
        ("id" = Uuid, Path, description = "Collection template id"),
        ("item_id" = Uuid, Path, description = "Item id within that template"),
    ),
    responses(
        (status = 204, description = "Item deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such item in that template", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn delete_template_item(
    _guard: RequireManageConfig,
    admin: Admin,
    Path((id, item_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    match admin.collection.delete_template_item(id, item_id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "template_item_not_found",
            format!("no item {item_id} in template {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "delete template item",
            "failed to delete template item",
        )),
    }
}

#[utoipa::path(
    get, path = "/api/v1/profiles/{id}/templates", tag = "collection",
    params(("id" = Uuid, Path, description = "Device profile id")),
    responses(
        (status = 200, description = "The templates attached to this profile", body = Vec<crate::discover::collection::TemplateSummary>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn list_profile_templates(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<crate::discover::collection::TemplateSummary>>> {
    let list = admin
        .collection
        .list_profile_templates(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "list profile templates",
                "failed to list profile templates",
            )
        })?;
    Ok(Json(list))
}

#[utoipa::path(
    put, path = "/api/v1/profiles/{id}/templates", tag = "collection",
    params(("id" = Uuid, Path, description = "Device profile id")),
    request_body = SetProfileTemplates,
    responses(
        (status = 204, description = "The profile's attached templates now are exactly `template_ids`"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn set_profile_templates(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<SetProfileTemplates>,
) -> ApiResult<StatusCode> {
    admin
        .collection
        .set_profile_templates(id, &body.template_ids)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "set profile templates",
                "failed to set profile templates",
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
}

/// One interface row for the node-detail Interfaces tab: stored metadata joined with query-time
/// `rate()`/`latest()` metrics. Utilization is derived here and never stored (ADR-012).
///
/// The four `*_power_*_dbm` bounds are the transceiver's **own** acceptable window, as the module
/// reports it — not a threshold anyone configured in Yagra, and nothing alerts on them. They exist
/// so a client can say whether a light level is healthy, which a bare dBm figure cannot: −7 dBm is
/// fine on one module and failing on another. They are `null` for every interface that is not
/// optical, and also for optical ones whose vendor dialect publishes no thresholds — ENTITY-SENSOR
/// -MIB (RFC 3433) defines none at all, so a standards-based agent reports power without a window.
/// A pair the module reported implausibly (low above high, or outside a transceiver's physical
/// range) is dropped by the poller rather than passed on, because a wrong window accuses a healthy
/// link. Same units as the readings: dBm, normally negative (ADR-062 Inc.4).
///
/// `if_duplex` and `if_type` describe the physical link (ADR-063 Inc.1). `if_duplex` is `half` or
/// `full` as the device negotiated it, and `null` whenever that is not known — which covers a device
/// that does not implement EtherLike-MIB, a port that is down and so has negotiated nothing, and a
/// device answering `unknown`. ⚠️ Expect `null` on optical ports and do not read it as a fault:
/// IEEE 802.3 defines no half duplex above 1 Gbit/s, so there is nothing to negotiate. The field
/// earns its place on copper, where a duplex mismatch is a real misconfiguration. `if_type` is the
/// IANAifType integer (6 = ethernetCsmacd); it is what distinguishes "duplex does not apply to this
/// interface" — a loopback, a tunnel, a dialer — from "we could not read it".
///
/// `if_media` is the IEEE 802.3 designation (`1000BASE-T`, `10GBASE-SR`, …) when a source the
/// device answers names one, and `null` otherwise. While `oper_status` is present and not `1` (up),
/// a designation derived from the port's speed is withheld unless a transceiver was found, and
/// `if_duplex` is `null` (ADR-063 Inc.8). The stored value is unchanged; only what is served.
///
/// `addresses` lists every IP address configured on the interface — secondaries included — as
/// the device reports them in its IP address tables (ADR-157). Read from the hourly address walk
/// (ADR-043), so a change shows within an hour; empty until that walk has run, and for a port the
/// device reports no address on. An address the device attributes to no interface is not listed.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct InterfaceRow {
    ifindex: u32,
    if_name: Option<String>,
    if_alias: Option<String>,
    if_speed_bps: Option<i64>,
    if_duplex: Option<String>,
    if_type: Option<i32>,
    if_media: Option<String>,
    transceiver_model: Option<String>,
    oper_status: Option<f64>,
    in_bps: Option<f64>,
    out_bps: Option<f64>,
    in_util_pct: Option<f64>,
    out_util_pct: Option<f64>,
    rx_power_low_dbm: Option<f64>,
    rx_power_high_dbm: Option<f64>,
    tx_power_low_dbm: Option<f64>,
    tx_power_high_dbm: Option<f64>,
    last_seen_unix: Option<i64>,
    stale: bool,
    addresses: Vec<InterfaceAddress>,
    /// The port's mode and VLANs (ADR-201). `null` when the device's VLANs are not reported — the
    /// walk has not run yet, the device is of a make whose VLAN tables this build does not read, or
    /// the device answers none of those tables.
    vlan: Option<InterfaceVlan>,
}

/// One IP address configured on an interface, as the device reports it (ADR-157).
///
/// Every address the device lists is here, in a fixed order (IPv4 before IPv6, numeric within
/// each), so a secondary is as visible as the primary — SNMP does not say which is which.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct InterfaceAddress {
    /// The address itself, in its usual text form; never narrowed to IPv4.
    pub(crate) ip: String,
    /// Prefix length in bits (`24` for a /24). `null` when the device gave a mask or prefix that
    /// could not be decoded — the address is still real, only its network is unknown.
    pub(crate) prefix_len: Option<u8>,
}

impl InterfaceAddress {
    /// The API form of one stored address. The stored `0` is the poller's "could not decode"
    /// marker (`yagra_common::L3Address::prefix_len`), and it is the one thing this conversion
    /// translates: a client should read `null`, not remember that zero means unknown.
    pub(crate) fn from_l3(a: &yagra_common::L3Address) -> Self {
        Self {
            ip: a.ip.to_string(),
            prefix_len: (a.prefix_len != 0).then_some(a.prefix_len),
        }
    }
}

/// How a port forwards VLANs, as the Interfaces list shows it (ADR-201).
///
/// `member` is a port bundled into an aggregate (Eth-Trunk, Port-channel): its VLANs are the
/// aggregate's, named by [`InterfaceVlan::lag`]. `not_l2` is a port that does not switch — a routed
/// port, a stack port, a VLAN interface. `unknown` is a port the device answered for in a way this
/// build cannot place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InterfaceVlanMode {
    Access,
    Trunk,
    Hybrid,
    Member,
    NotL2,
    Unknown,
}

/// One inclusive VLAN range — `{first: 801, last: 869}`; a single VLAN has `first == last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct VlanSpan {
    pub(crate) first: u16,
    pub(crate) last: u16,
}

/// Another interface of the same node, by `ifindex` and by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct InterfaceRef {
    pub(crate) ifindex: u32,
    /// `ifName`, when the node has reported this interface's name.
    pub(crate) name: Option<String>,
}

/// A port's VLAN configuration, as the device reports it (ADR-201). Values are the configuration,
/// not the traffic: `native` is the configured native VLAN (Huawei's PVID) even when that VLAN is
/// not in `allowed`, and `allowed` is the trunk's allow list as written, including VLANs the device
/// has not created. Every VLAN (1-4094) is the single span `{first: 1, last: 4094}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct InterfaceVlan {
    pub(crate) mode: InterfaceVlanMode,
    /// Trunk and hybrid: the native VLAN. `null` when the device reports none.
    pub(crate) native: Option<u16>,
    /// Access: the port's VLAN.
    pub(crate) access_vlan: Option<u16>,
    /// Access: the voice VLAN (Cisco, Meraki), when one is configured.
    pub(crate) voice_vlan: Option<u16>,
    /// Trunk: the allowed VLANs.
    pub(crate) allowed: Vec<VlanSpan>,
    /// Hybrid: the VLANs sent untagged.
    pub(crate) untagged: Vec<VlanSpan>,
    /// Hybrid: the VLANs sent tagged.
    pub(crate) tagged: Vec<VlanSpan>,
    /// Member: the aggregate this port is bundled into.
    pub(crate) lag: Option<InterfaceRef>,
    /// An aggregate's member ports, in `ifindex` order. Empty for any other port.
    pub(crate) members: Vec<InterfaceRef>,
}

/// Each port's VLAN facts out of one node's stored snapshot — the join the Interfaces list and
/// `get_node_status` both perform (ADR-201), the twin of [`addresses_by_ifindex`].
pub(crate) struct VlanJoin {
    snapshot: Option<yagra_common::VlanSnapshot>,
    names: std::collections::BTreeMap<u32, Option<String>>,
    /// Each aggregate's member ports in `ifindex` order, built once so a list of N ports does not
    /// rescan the snapshot N times.
    members: std::collections::BTreeMap<u32, Vec<u32>>,
}

impl VlanJoin {
    /// `names` is every interface the node has, so a member can name its aggregate and an
    /// aggregate its members.
    pub(crate) fn new(
        snapshot: Option<yagra_common::VlanSnapshot>,
        metas: &[yagra_base::repo::InterfaceMeta],
    ) -> Self {
        let mut members: std::collections::BTreeMap<u32, Vec<u32>> =
            std::collections::BTreeMap::new();
        for p in snapshot.iter().flat_map(|s| &s.ports) {
            if let Some(lag) = p.lag_ifindex {
                members.entry(lag).or_default().push(p.ifindex);
            }
        }
        Self {
            snapshot,
            names: metas
                .iter()
                .filter_map(|m| Some((u32::try_from(m.ifindex).ok()?, m.if_name.clone())))
                .collect(),
            members,
        }
    }

    fn reference(&self, ifindex: u32) -> InterfaceRef {
        InterfaceRef {
            ifindex,
            name: self.names.get(&ifindex).cloned().flatten(),
        }
    }

    /// One port's VLAN facts.
    ///
    /// `None` when no snapshot was ever stored — the device has not been walked, or is of a make
    /// this build does not read — which the WebUI shows as "not reported". An **empty** snapshot
    /// answers `None` too: it is what a device that does not implement the vendor's VLAN tables
    /// sends (a firewall, a controller, or a switch whose SNMP view hides them — measured on the
    /// lab's recordings), and calling every one of its ports "not a switch port" would be a claim
    /// the walk never made. A port missing from a snapshot that does list ports answers `not_l2`:
    /// both SNMP dialects list every switch port, and the Meraki collect sends every port it lists
    /// (one whose configuration was not read as `unknown`), so it is one that does not switch (a
    /// routed port, a VLAN interface).
    pub(crate) fn for_port(&self, ifindex: u32) -> Option<InterfaceVlan> {
        use yagra_common::PortMode;
        let snapshot = self.snapshot.as_ref().filter(|s| !s.ports.is_empty())?;
        let spans = |r: &[yagra_common::VlanRange]| -> Vec<VlanSpan> {
            r.iter()
                .map(|&(first, last)| VlanSpan { first, last })
                .collect()
        };
        let members: Vec<InterfaceRef> = self
            .members
            .get(&ifindex)
            .into_iter()
            .flatten()
            .map(|&m| self.reference(m))
            .collect();
        let mut out = InterfaceVlan {
            mode: InterfaceVlanMode::NotL2,
            native: None,
            access_vlan: None,
            voice_vlan: None,
            allowed: Vec::new(),
            untagged: Vec::new(),
            tagged: Vec::new(),
            lag: None,
            members,
        };
        let Some(port) = snapshot.port(ifindex) else {
            return Some(out);
        };
        if let Some(lag) = port.lag_ifindex {
            out.mode = InterfaceVlanMode::Member;
            out.lag = Some(self.reference(lag));
            return Some(out);
        }
        match port.mode {
            PortMode::Access => {
                out.mode = InterfaceVlanMode::Access;
                out.access_vlan = port.access_vlan;
                out.voice_vlan = port.voice_vlan;
            }
            PortMode::Trunk => {
                out.mode = InterfaceVlanMode::Trunk;
                out.native = port.native;
                out.allowed = spans(&port.allowed);
            }
            PortMode::Hybrid => {
                out.mode = InterfaceVlanMode::Hybrid;
                out.native = port.native;
                out.untagged = spans(&port.untagged);
                out.tagged = spans(&port.tagged);
            }
            PortMode::NotL2 => out.mode = InterfaceVlanMode::NotL2,
            PortMode::Unknown => out.mode = InterfaceVlanMode::Unknown,
        }
        Some(out)
    }
}

/// The duplex and media one interface shows, given its live `oper_status` — the rule the Interfaces
/// list and `get_node_status` both apply (ADR-063 Inc.8 decision 1, `yagra_common::link_mode_shown`).
/// The stored row is not changed; only what is served.
pub(crate) fn shown_link_mode(
    meta: &yagra_base::repo::InterfaceMeta,
    oper_status: Option<f64>,
) -> (Option<String>, Option<String>) {
    let (duplex, media) = yagra_common::link_mode_shown(
        oper_status,
        meta.if_duplex.as_deref(),
        meta.if_media.as_deref(),
        meta.transceiver_model.as_deref(),
    );
    (duplex.map(str::to_owned), media.map(str::to_owned))
}

/// Each interface's addresses out of one node's stored address set, keyed by `ifIndex` — the
/// join the Interfaces list and `get_node_status` both perform (ADR-157 decision 3).
pub(crate) fn addresses_by_ifindex(
    snapshot: Option<&yagra_common::L3Snapshot>,
) -> std::collections::BTreeMap<u32, Vec<InterfaceAddress>> {
    snapshot
        .map(|s| {
            s.by_ifindex()
                .into_iter()
                .map(|(ifindex, list)| {
                    (
                        ifindex,
                        list.into_iter().map(InterfaceAddress::from_l3).collect(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Interfaces discovered on a node, with query-time utilization.
///
/// `View`, not `ManageConfig` — unlike the rest of this module. An interface list is device state
/// an operator reads, not a setting they author. Skeleton mode answers an empty list rather than
/// 503: the interface inventory is PostgreSQL-only, so "none known" is the truthful answer.
#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/interfaces", tag = "collection",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "Interfaces known for this node with query-time utilization; empty in skeleton mode", body = Vec<InterfaceRow>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
    ),
)]
async fn list_node_interfaces(
    _guard: RequireView,
    _visible: VisibleNode,
    State(st): State<ApiState>,
    Path(node_id): Path<Uuid>,
) -> ApiResult<Json<Vec<InterfaceRow>>> {
    let Some(admin) = st.admin.as_ref() else {
        return Ok(Json(Vec::new()));
    };
    let metas = admin.repo.list_interfaces(node_id).await.map_err(|e| {
        ApiError::from_internal(e.as_ref(), "list interfaces", "failed to list interfaces")
    })?;
    // The node's stored address set, once for the whole list (ADR-157). A read failure is a 500
    // like the metadata's own: answering the list with every address column blank would look
    // exactly like a device that reports none.
    let l3 = admin.l3.current(node_id).await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "read interface addresses",
            "failed to read interface addresses",
        )
    })?;
    let mut addresses = addresses_by_ifindex(l3.as_ref());
    // The node's stored port VLAN snapshot, once for the whole list (ADR-201), and a 500 on a
    // failed read for the same reason as the addresses: a blank VLAN column on every port would
    // read as a device whose VLANs are not reported.
    let vlans = admin.vlans.current(node_id).await.map_err(|e| {
        ApiError::from_internal(e.as_ref(), "read port VLANs", "failed to read port VLANs")
    })?;
    let vlans = VlanJoin::new(vlans, &metas);
    let now = now_unix_s();
    // One batched fetch for the whole node (3 TSDB round-trips), not 3 per interface — a 48-port
    // switch refreshing for every open client would otherwise be ~150 sequential queries.
    let live = st
        .store
        .node_interface_live(node_id, yagra_common::poll_interval::RATE_WINDOW_FLOOR_SECS)
        .await;
    let mut out = Vec::with_capacity(metas.len());
    for m in metas {
        let ifindex = u32::try_from(m.ifindex).unwrap_or(0);
        let l = live.get(&m.ifindex).copied().unwrap_or_default();
        // Octet counters come back as bytes/sec from rate(); ×8 ⇒ bits/sec.
        let in_bps = l.in_bps.map(|r| r * 8.0);
        let out_bps = l.out_bps.map(|r| r * 8.0);
        // A zero or absent speed means "unknown", not "0 bps" — dividing by it would report an
        // infinite utilization for an interface that simply never advertised its rate.
        let speed = m.if_speed.filter(|s| *s > 0);
        let util = |bps: Option<f64>| match (bps, speed) {
            (Some(b), Some(s)) => Some(b / s as f64 * 100.0),
            _ => None,
        };
        let stale = m.last_seen_s.is_none_or(|s| now - s > INTERFACE_STALE_SECS);
        // A down port negotiated nothing: hide what was derived rather than stated (ADR-063 Inc.8).
        let (if_duplex, if_media) = shown_link_mode(&m, l.oper_status);
        out.push(InterfaceRow {
            ifindex,
            if_name: m.if_name,
            if_alias: m.if_alias,
            if_speed_bps: m.if_speed,
            if_duplex,
            if_type: m.if_type,
            if_media,
            transceiver_model: m.transceiver_model,
            oper_status: l.oper_status,
            in_bps,
            out_bps,
            in_util_pct: util(in_bps),
            out_util_pct: util(out_bps),
            rx_power_low_dbm: m.rx_power_low_dbm,
            rx_power_high_dbm: m.rx_power_high_dbm,
            tx_power_low_dbm: m.tx_power_low_dbm,
            tx_power_high_dbm: m.tx_power_high_dbm,
            last_seen_unix: m.last_seen_s,
            stale,
            addresses: addresses.remove(&ifindex).unwrap_or_default(),
            vlan: vlans.for_port(ifindex),
        });
    }
    Ok(Json(out))
}

/// Keyset paging for the reads that carry what is *on* each node — its interfaces, its VLANs
/// (ADR-289). The page is counted in **nodes**, and is smaller than the node list's because one
/// node can carry hundreds of rows.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct NodeContentsQuery {
    /// `next_cursor` from the previous page; absent for the first.
    pub cursor: Option<Uuid>,
    /// Page size in nodes, 1–200 (default 50).
    pub limit: Option<i64>,
}

/// The most nodes one page of a [`NodeContentsQuery`] read carries.
const NODE_CONTENTS_MAX: i64 = 200;

/// One page of the nodes `scope` may see, by id, and the cursor for the next (`None` ⇒ last page).
/// Shared by the two reads that take a [`NodeContentsQuery`].
pub(crate) async fn node_contents_page(
    st: &ApiState,
    scope: &super::scope::NodeScope,
    q: &NodeContentsQuery,
) -> ApiResult<(Vec<yagra_common::Node>, Option<String>)> {
    let limit = page_limit(q.limit, 50, NODE_CONTENTS_MAX);
    // One row past the page, as `list_nodes` does, so the last full page says so itself.
    let mut nodes = st
        .nodes
        .list_page(scope.group_filter(), q.cursor, limit + 1)
        .await
        .map_err(|e| ApiError::from_internal(e.as_ref(), "list nodes", "failed to list nodes"))?;
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let has_more = nodes.len() > limit;
    nodes.truncate(limit);
    let next_cursor = nodes.last().filter(|_| has_more).map(|n| n.id.to_string());
    Ok((nodes, next_cursor))
}

/// One interface in the fleet-wide read (ADR-289): how it is configured, not how it is doing.
///
/// Every field means what the same field of `GET /api/v1/nodes/{node_id}/interfaces` means. That
/// read also gives live status, traffic, optical limits, duplex and media, which this one leaves
/// out: the last two are only served there once the port's live status is known.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct InterfaceConfigRow {
    ifindex: u32,
    if_name: Option<String>,
    if_alias: Option<String>,
    if_speed_bps: Option<i64>,
    /// The IANAifType integer (6 = ethernetCsmacd).
    if_type: Option<i32>,
    transceiver_model: Option<String>,
    last_seen_unix: Option<i64>,
    /// Not reported by the device for a while; it may no longer exist.
    stale: bool,
    /// Every IP address configured on the interface, secondaries included.
    addresses: Vec<InterfaceAddress>,
    /// The port's mode, VLANs and aggregate. `null` when the device's VLANs are not reported.
    vlan: Option<InterfaceVlan>,
}

/// One node and its interfaces.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeInterfaces {
    id: yagra_common::NodeId,
    name: String,
    /// In `ifindex` order. Empty for a node no interface is known on.
    interfaces: Vec<InterfaceConfigRow>,
}

/// One keyset page of the fleet-wide interface read.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeInterfacesPage {
    nodes: Vec<NodeInterfaces>,
    /// Pass back as `cursor` for the next page; `null` ⇒ this was the last one.
    next_cursor: Option<String>,
}

/// Every node's interfaces with their addresses and VLANs, one page of nodes at a time, ordered by
/// node id (ADR-289).
///
/// For a script that documents or draws the network. Join on the node id with
/// `GET /api/v1/nodes/inventory`, `GET /api/v1/nodes/vlans` and `GET /api/v1/topology/links`. For
/// live status and traffic, read `GET /api/v1/nodes/{node_id}/interfaces`.
#[utoipa::path(
    get, path = "/api/v1/nodes/interfaces", tag = "collection",
    params(NodeContentsQuery),
    responses(
        (status = 200, description = "One page of nodes, each with its interfaces; a node with none is listed with an empty array", body = NodeInterfacesPage),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks the View permission", body = super::error::ErrorBody),
        (status = 503, description = "Too many inventory reads in flight — retry shortly (`list_busy`), or this deployment has no inventory store", body = super::error::ErrorBody),
    ),
)]
async fn list_fleet_interfaces(
    _perm: RequireView,
    _seat: ListSlot,
    Scoped(scope): Scoped,
    admin: Admin,
    State(st): State<ApiState>,
    Query(q): Query<NodeContentsQuery>,
) -> ApiResult<Json<NodeInterfacesPage>> {
    let (nodes, next_cursor) = node_contents_page(&st, &scope, &q).await?;
    let ids: Vec<Uuid> = nodes.iter().map(|n| n.id.as_uuid()).collect();
    // One read per store for the whole page, never one per node. A failed read is a 500 for the
    // reason the per-node list gives: a blank column would read as a device that reports none.
    let (mut metas, l3, vlans) = tokio::try_join!(
        admin.repo.interfaces_for(&ids),
        admin.l3.current_for(&ids),
        admin.vlans.current_for(&ids),
    )
    .map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "read fleet interfaces",
            "failed to read interfaces",
        )
    })?;
    let l3: HashMap<Uuid, _> = l3.into_iter().collect();
    let mut vlans: HashMap<Uuid, _> = vlans.into_iter().collect();
    let now = now_unix_s();
    let nodes = nodes
        .into_iter()
        .map(|n| {
            let id = n.id.as_uuid();
            let metas = metas.remove(&id).unwrap_or_default();
            let mut addresses = addresses_by_ifindex(l3.get(&id));
            let vlans = VlanJoin::new(vlans.remove(&id), &metas);
            let interfaces = metas
                .into_iter()
                .map(|m| {
                    let ifindex = u32::try_from(m.ifindex).unwrap_or(0);
                    InterfaceConfigRow {
                        ifindex,
                        stale: m.last_seen_s.is_none_or(|s| now - s > INTERFACE_STALE_SECS),
                        if_name: m.if_name,
                        if_alias: m.if_alias,
                        if_speed_bps: m.if_speed,
                        if_type: m.if_type,
                        transceiver_model: m.transceiver_model,
                        last_seen_unix: m.last_seen_s,
                        addresses: addresses.remove(&ifindex).unwrap_or_default(),
                        vlan: vlans.for_port(ifindex),
                    }
                })
                .collect();
            NodeInterfaces {
                id: n.id,
                name: n.name,
                interfaces,
            }
        })
        .collect();
    Ok(Json(NodeInterfacesPage { nodes, next_cursor }))
}

#[cfg(test)]
mod vlan_join_tests {
    use super::*;
    use yagra_common::{PortMode, PortVlan, VlanSnapshot};

    fn meta(ifindex: i32, name: &str) -> yagra_base::repo::InterfaceMeta {
        yagra_base::repo::InterfaceMeta {
            ifindex,
            if_name: Some(name.to_owned()),
            ..yagra_base::repo::InterfaceMeta::default()
        }
    }

    fn join() -> VlanJoin {
        let mut trunk = PortVlan::new(215, PortMode::Trunk);
        trunk.native = Some(1);
        trunk.allowed = vec![(700, 700), (801, 869)];
        let mut m1 = PortVlan::new(55, PortMode::NotL2);
        m1.lag_ifindex = Some(215);
        let mut m2 = PortVlan::new(159, PortMode::Trunk);
        m2.lag_ifindex = Some(215);
        let mut access = PortVlan::new(7, PortMode::Access);
        access.access_vlan = Some(875);
        let metas = [
            meta(215, "Eth-Trunk0"),
            meta(55, "XGE0/0/1"),
            meta(159, "XGE2/0/1"),
            meta(7, "GE0/0/2"),
            meta(40, "Vlanif875"),
        ];
        VlanJoin::new(Some(VlanSnapshot::new(vec![trunk, m1, m2, access])), &metas)
    }

    #[test]
    fn an_aggregate_lists_its_members_by_name() {
        let v = join().for_port(215).unwrap();
        assert_eq!(v.mode, InterfaceVlanMode::Trunk);
        assert_eq!(v.native, Some(1));
        assert_eq!(
            v.allowed[1],
            VlanSpan {
                first: 801,
                last: 869
            }
        );
        let names: Vec<_> = v.members.iter().map(|m| m.name.as_deref()).collect();
        assert_eq!(names, vec![Some("XGE0/0/1"), Some("XGE2/0/1")]);
    }

    /// A member shows its aggregate, whatever mode the device gave the member itself (Huawei
    /// reports a member as not switching, Cisco repeats the aggregate's trunk settings on it).
    #[test]
    fn a_member_points_at_its_aggregate_whatever_its_own_mode() {
        for ifindex in [55, 159] {
            let v = join().for_port(ifindex).unwrap();
            assert_eq!(v.mode, InterfaceVlanMode::Member);
            assert_eq!(v.lag.unwrap().name.as_deref(), Some("Eth-Trunk0"));
            assert!(v.allowed.is_empty());
        }
    }

    #[test]
    fn a_port_missing_from_a_snapshot_is_not_l2_and_no_snapshot_is_not_reported() {
        assert_eq!(join().for_port(40).unwrap().mode, InterfaceVlanMode::NotL2);
        assert_eq!(join().for_port(7).unwrap().access_vlan, Some(875));
        assert!(VlanJoin::new(None, &[]).for_port(7).is_none());
    }

    /// A device that implements none of the vendor's VLAN tables sends an empty snapshot; its
    /// ports are not reported, not "not a switch port".
    #[test]
    fn an_empty_snapshot_reports_nothing_rather_than_n_a() {
        let join = VlanJoin::new(Some(VlanSnapshot::default()), &[meta(7, "Gi0/7")]);
        assert!(join.for_port(7).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::router;
    use crate::api::tests_support::{private_state, public_state, status_of};
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};

    const ID: &str = "00000000-0000-0000-0000-000000000001";

    fn body(metric: &str, oid: &str, collection: &str, metric_kind: &str) -> CreateCollectionItem {
        CreateCollectionItem {
            metric_name: metric.to_owned(),
            oid: oid.to_owned(),
            collection: collection.to_owned(),
            metric_kind: metric_kind.to_owned(),
            enabled: None,
        }
    }

    /// An optical item is refused unless it names a dialect the poller implements AND one of the
    /// two readings it can publish.
    ///
    /// Refusing at the edge rather than ignoring later is the whole point: an item that is stored,
    /// listed in the collection editor, and silently never collected is worse than a 400 — the
    /// operator has no way to tell it apart from a device that has no optics.
    #[test]
    fn an_optical_item_must_name_a_known_dialect_and_reading() {
        // The shape the built-in templates use.
        for metric in [METRIC_IF_RX_POWER_DBM, METRIC_IF_TX_POWER_DBM] {
            for flavor in OpticalFlavor::ALL {
                assert!(
                    validate_item(&body(metric, flavor.root_oid(), "optical", "gauge")).is_ok(),
                    "{metric} on {flavor:?} should be accepted"
                );
            }
        }

        let huawei = OpticalFlavor::Huawei.root_oid();
        // An OID that is a valid OID but not a dialect entry point.
        let err = validate_item(&body(
            METRIC_IF_RX_POWER_DBM,
            "1.3.6.1.4.1.9999.1",
            "optical",
            "gauge",
        ))
        .expect_err("unknown dialect must be refused");
        assert_eq!(err.code(), "unknown_optical_dialect");
        // A metric name the poller has no reading for.
        let err = validate_item(&body("if_optical_temperature", huawei, "optical", "gauge"))
            .expect_err("unknown reading must be refused");
        assert_eq!(err.code(), "invalid_optical_metric");
        // Optical power is a level, not an odometer — a counter would be served through rate().
        let err = validate_item(&body(METRIC_IF_RX_POWER_DBM, huawei, "optical", "counter"))
            .expect_err("a counter must be refused");
        assert_eq!(err.code(), "invalid_optical_metric");
    }

    /// The chassis temperature is accepted on the Cisco dialect **and refused on every other one**
    /// (ADR-070 decision 2).
    ///
    /// Both halves matter and for opposite reasons. Accepting it is what lets the built-in
    /// template survive a round trip through the collection editor at all. Refusing it elsewhere
    /// is what keeps the edge honest: no other dialect's walk produces a row with no interface
    /// behind it, so an item named this on a Huawei or Juniper node could never publish anything.
    #[test]
    fn the_chassis_temperature_is_a_cisco_only_optical_reading() {
        let cisco = OpticalFlavor::CiscoEntitySensor.root_oid();
        assert!(
            validate_item(&body(METRIC_CISCO_TEMP_C, cisco, "optical", "gauge")).is_ok(),
            "the built-in Cisco temperature template must validate"
        );
        for flavor in OpticalFlavor::ALL {
            if flavor == OpticalFlavor::CiscoEntitySensor {
                continue;
            }
            let err = validate_item(&body(
                METRIC_CISCO_TEMP_C,
                flavor.root_oid(),
                "optical",
                "gauge",
            ))
            .expect_err("a non-Cisco dialect must refuse a chassis temperature");
            assert_eq!(err.code(), "invalid_optical_metric", "{flavor:?}");
        }
        // A counter is still refused, dialect or not — the kind check runs after the name check.
        let err = validate_item(&body(METRIC_CISCO_TEMP_C, cisco, "optical", "counter"))
            .expect_err("a temperature is a gauge");
        assert_eq!(err.code(), "invalid_optical_metric");
    }

    /// The optical rules apply to optical items only — a table item pointed at the same OID is
    /// still an ordinary walk, and must not inherit the naming restriction.
    #[test]
    fn the_optical_rules_do_not_leak_onto_ordinary_items() {
        let oid = OpticalFlavor::Huawei.root_oid();
        assert!(validate_item(&body("huawei_something", oid, "table", "gauge")).is_ok());
        assert!(validate_item(&body("anything", "1.3.6.1.2.1.1.3.0", "scalar", "counter")).is_ok());
    }

    /// Every configuration route this module serves — the interface list is deliberately absent,
    /// since it is the one endpoint here gated on `View`.
    fn config_routes() -> Vec<(&'static str, String)> {
        vec![
            ("GET", format!("/api/v1/nodes/{ID}/collection")),
            ("POST", format!("/api/v1/nodes/{ID}/collection")),
            ("DELETE", format!("/api/v1/collection/{ID}")),
            ("GET", "/api/v1/collection-templates".to_owned()),
            ("POST", "/api/v1/collection-templates".to_owned()),
            ("DELETE", format!("/api/v1/collection-templates/{ID}")),
            ("GET", format!("/api/v1/collection-templates/{ID}/items")),
            ("POST", format!("/api/v1/collection-templates/{ID}/items")),
            (
                "DELETE",
                format!("/api/v1/collection-templates/{ID}/items/{ID}"),
            ),
            ("GET", format!("/api/v1/profiles/{ID}/templates")),
            ("PUT", format!("/api/v1/profiles/{ID}/templates")),
        ]
    }

    #[tokio::test]
    async fn collection_configuration_is_closed_to_anonymous_and_to_a_public_dashboard() {
        // Including the reads: what a device is polled for is configuration, and the OIDs in it
        // describe the fleet's internals.
        for (method, path) in config_routes() {
            assert_eq!(
                status_of(private_state(), method, &path, None).await,
                StatusCode::UNAUTHORIZED,
                "private {method} {path}"
            );
            assert_eq!(
                status_of(public_state(), method, &path, None).await,
                StatusCode::UNAUTHORIZED,
                "public {method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn a_viewer_cannot_change_what_is_collected_but_an_operator_can() {
        // What is collected is monitoring configuration, so since ADR-057 an operator changes it
        // and a viewer does not. 503 = past the guard, into skeleton mode.
        let st = private_state();
        for (role, want) in [
            (Role::Viewer, StatusCode::FORBIDDEN),
            (Role::Operator, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let token = st
                .sessions
                .issue(Uuid::new_v4(), Principal::new(role, Scope::All), "u");
            for (method, path) in config_routes() {
                assert_eq!(
                    status_of(st.clone(), method, &path, Some(&token)).await,
                    want,
                    "{role:?} {method} {path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_interface_list_reads_openly_and_is_empty_without_a_database() {
        // The one `View` endpoint here, and the one that answers 200 in skeleton mode: the
        // inventory is PostgreSQL-only, so "no interfaces known" is true rather than unavailable.
        let resp = router(public_state())
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/nodes/{ID}/interfaces"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!([])
        );
    }

    #[test]
    fn an_item_is_validated_the_same_way_for_a_node_and_for_a_template() {
        // Both creators call this. If they validated separately the looser one would become the
        // way to get a bad OID into the poller's job.
        let ok = |metric: &str, oid: &str| CreateCollectionItem {
            metric_name: metric.to_owned(),
            oid: oid.to_owned(),
            collection: "scalar".to_owned(),
            metric_kind: "gauge".to_owned(),
            enabled: None,
        };
        assert!(validate_item(&ok("if_in_octets", "1.3.6.1.2.1.2.2.1.10")).is_ok());

        // A metric name reaches a TSDB selector; an OID reaches SNMP.
        assert_eq!(
            validate_item(&ok("up} or vector(1) #", "1.3.6.1"))
                .unwrap_err()
                .code(),
            "invalid_metric_name"
        );
        assert_eq!(
            validate_item(&ok("ok_name", "1.3.6.x")).unwrap_err().code(),
            "invalid_oid"
        );

        let mut bad_kind = ok("ok_name", "1.3.6.1");
        bad_kind.metric_kind = "histogram".to_owned();
        assert_eq!(
            validate_item(&bad_kind).unwrap_err().code(),
            "invalid_collection_item"
        );
    }
    // ── An accepted write (ADR-115) ──────────────────────────────────────────────────

    /// A collection template is created on top of the seeded ones, not instead of them.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn creating_a_collection_template_adds_one_row(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let before = yagra_base::pgtest::rows(&pool, "collection_templates").await;
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/collection-templates",
            &tok,
            Some(serde_json::json!({ "name": "a template of my own" })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "collection_templates").await,
            before + 1
        );
    }

    // ── The interface list carries each port's addresses (ADR-157) ──────────────────

    /// The join the Interfaces tab draws: every stored address lands on the row with its
    /// `ifIndex`, in the snapshot's order, with the poller's zero prefix read back as `null` —
    /// and an address on an index that has no interface row is on no row at all.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn interfaces_carry_every_address_of_their_port(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use std::net::IpAddr;
        use yagra_base::repo::InterfaceUpsert;
        use yagra_common::{L3Address, L3Snapshot};

        let st = live_state(pool.clone()).await;
        let admin = st.admin.as_ref().expect("live state");
        let node = yagra_base::pgtest::node(&pool, "svi-switch", 1, None).await;
        let port = |ifindex: i32, name: &str| InterfaceUpsert {
            ifindex,
            if_name: Some(name.to_owned()),
            if_alias: None,
            if_speed: None,
            if_duplex: None,
            if_type: None,
            if_media: None,
            transceiver_model: None,
            rx_power_low_dbm: None,
            rx_power_high_dbm: None,
            tx_power_low_dbm: None,
            tx_power_high_dbm: None,
        };
        admin
            .repo
            .upsert_interfaces_batch(&[(node, port(71, "Vlanif100")), (node, port(81, "Vlanif91"))])
            .await
            .unwrap();
        // The PoC recording's shape in miniature: secondaries on 71, one whose prefix the agent
        // did not give, and one on an index the interface walk never reported (99).
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        admin
            .l3
            .record_observation(
                node,
                &L3Snapshot::new(vec![
                    L3Address::new(71, ip("10.221.1.254"), 24),
                    L3Address::new(71, ip("10.204.29.254"), 24),
                    L3Address::new(71, ip("fec0::a:0:0:4"), 0),
                    L3Address::new(99, ip("192.0.2.9"), 30),
                ]),
            )
            .await
            .unwrap();

        let tok = token(&st, yagra_common::Role::Viewer);
        let (status, body) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/{node}/interfaces"),
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        let rows = body.as_array().expect("a list");
        assert_eq!(rows.len(), 2, "{body}");
        let by_index = |i: u64| {
            rows.iter()
                .find(|r| r["ifindex"] == i)
                .unwrap_or_else(|| panic!("no row for ifindex {i}: {body}"))
        };
        assert_eq!(
            by_index(71)["addresses"],
            serde_json::json!([
                { "ip": "10.204.29.254", "prefix_len": 24 },
                { "ip": "10.221.1.254", "prefix_len": 24 },
                { "ip": "fec0::a:0:0:4", "prefix_len": null },
            ]),
            "every address of the port, canonical order, zero prefix read as null"
        );
        assert_eq!(by_index(81)["addresses"], serde_json::json!([]));
        assert!(
            !body.to_string().contains("192.0.2.9"),
            "an address on an index with no interface row is on no row: {body}"
        );
    }
}
