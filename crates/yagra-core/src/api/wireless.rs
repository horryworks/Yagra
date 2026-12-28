// SPDX-License-Identifier: AGPL-3.0-only
//! Wireless controllers and the access points they report (ADR-064).
//!
//! The AP list, across every controller or narrowed to one. It is built from the inventories
//! controllers publish on each poll, so an AP appears here as soon as a controller's AP walk has
//! run — before, and whether or not, anyone imports it as a node.
//!
//! Two writes (ADR-064 increment B2): a controller's import settings, and importing one AP by hand.
//! Neither has an MCP tool — MCP stays read-only (ADR-042). What they change is read back through
//! the AP list and the node detail's `wireless` field, which MCP does see.
//!
//! **Scoping is by the reporting controller, in the SQL.** An AP has no node of its own until it is
//! imported, so what bounds it is the controllers that report it: an AP is listed when a controller
//! the caller can see reports it (`WirelessRepo::list_page`). The REST handler and the MCP tool call
//! the same [`wireless_ap_page`], so neither can forget the predicate.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, RequireView, Scoped, VisibleNode};
use super::util::CreatedId;
use super::ApiState;
use crate::topology::wireless::{
    ApFilter, ApRow, ControllerRow, ControllerSettings, ImportOne, WirelessRepo,
};
use axum::{
    extract::{Path, Query},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yagra_common::WlanApState;

/// Default page size for the AP list.
const AP_DEFAULT_LIMIT: i64 = 200;
/// Hard cap on the page size (api-conventions): the most APs one controller may report, so a whole
/// controller fits one page. Derived, not restated — the two must move together.
const AP_MAX_LIMIT: i64 = yagra_common::MAX_APS_PER_CONTROLLER_HARD as i64;
/// The longest search string accepted, in characters.
const AP_SEARCH_MAX_CHARS: usize = 64;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(list_wireless_aps, import_wireless_ap, set_wireless_controller))]
pub(super) struct Doc;

/// The wireless routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/wireless/aps", get(list_wireless_aps))
        .route(
            "/api/v1/wireless/aps/:ap_id/import",
            post(import_wireless_ap),
        )
        .route(
            "/api/v1/nodes/:node_id/wireless-controller",
            put(set_wireless_controller),
        )
}

/// One access point.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct WirelessApRow {
    /// Stable id, derived from the MAC address. The same AP keeps it when the controller serving it
    /// changes.
    pub ap_id: Uuid,
    /// MAC address, lower-case and colon-separated.
    pub mac: String,
    /// The AP's name on its controller.
    pub name: Option<String>,
    pub serial: Option<String>,
    /// Model, as the controller spells it.
    pub model: Option<String>,
    /// Software version.
    pub sw_version: Option<String>,
    /// Management address. `null` when the controller reports none, which it does for an AP that is
    /// down.
    pub ip: Option<String>,
    /// The AP's static address, while the AP is in service from a different one — a Cisco AP that
    /// cannot join its controller from its static address restarts as a DHCP client. `null` when
    /// the AP is where it should be, has no static address, or its controller does not say. An AP
    /// whose static address is switched off is compared with its last one for a day.
    pub static_ip_moved_from: Option<String>,
    /// The vendor's own grouping of APs (a Huawei AP group).
    pub vendor_group: Option<String>,
    /// What the serving controller says: `associated` (in service), `backup` (a standby controller's
    /// view) or `not_associated` (down, not yet joined, or failing). `null` for a state this server
    /// version does not recognise.
    pub state: Option<WlanApState>,
    /// The controller's own word for the state (`normal`, `fault`, `standby`).
    pub run_state: String,
    /// Wireless clients online through this AP, as the serving controller reports it.
    pub clients: Option<i32>,
    /// The AP's node, once it has been imported as one.
    pub node_id: Option<Uuid>,
    /// The node of the controller serving this AP: the last one to report it in service.
    pub controller_node_id: Option<Uuid>,
    /// When a controller first reported this AP (RFC 3339).
    pub first_seen: String,
    /// When a controller last reported this AP (RFC 3339). It stops advancing when no controller
    /// reports the AP any more; the AP is never removed.
    pub last_seen: String,
    /// When a controller last reported this AP in service (RFC 3339). `null` if it never has been.
    pub last_associated_at: Option<String>,
    /// What each controller that reports this AP says, the serving controller first. Two entries
    /// for an AP behind an HA pair.
    pub reported_by: Vec<WirelessApSighting>,
}

/// One controller's view of one access point.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct WirelessApSighting {
    /// The reporting controller's node.
    pub controller_node_id: Option<Uuid>,
    pub state: Option<WlanApState>,
    pub run_state: String,
    pub clients: Option<i32>,
    /// When this controller last reported the AP (RFC 3339).
    pub last_seen: String,
    /// When this controller last reported the AP in service (RFC 3339).
    pub last_associated_at: Option<String>,
}

/// Keyset cursor for the next page.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct WirelessApCursor {
    /// Pass back as `after_key`.
    pub key: String,
    /// Pass back as `after_id`.
    pub ap_id: Uuid,
}

/// What a controller's last complete AP inventory said about the controller itself, and how its
/// access points are imported as nodes.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct WirelessControllerSummary {
    /// The controller's node.
    pub node_id: Uuid,
    /// The vendor dialect its AP table was read in. `null` until an inventory has arrived.
    pub flavor: Option<yagra_common::WlanFlavor>,
    /// How many APs its last inventory carried.
    pub aps_reported: i32,
    /// Set when the controller reported more APs than one inventory may carry: how many it
    /// reported. The list then holds only the first ones by MAC address.
    pub aps_truncated_at: Option<i32>,
    /// When its last complete inventory arrived (RFC 3339). `null` if none has.
    pub last_inventory_at: Option<String>,
    /// Whether access points this controller reports become nodes. On by default for a controller
    /// Yagra has just started reading; only APs that have been in service at least once are
    /// imported automatically.
    pub import_aps: bool,
    /// The most access points this controller imports (1–2048).
    pub max_aps: i32,
    /// The folder imported AP nodes are filed in. `null` ⇒ the folder this controller is in. No
    /// folder is created for them.
    pub ap_group_id: Option<Uuid>,
    /// How many access points the `max_aps` cap left out on the last import pass.
    pub aps_over_cap: i32,
}

/// What a node is to the wireless inventory.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeWireless {
    /// Set when the node is a wireless controller that has reported an AP inventory or been given
    /// import settings.
    pub controller: Option<WirelessControllerSummary>,
    /// Set when the node is an imported access point: its entry in the AP list. The controllers in
    /// it are limited to the ones the caller can see.
    pub ap: Option<WirelessApRow>,
}

/// One page of access points, ordered by name.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct WirelessApPage {
    pub aps: Vec<WirelessApRow>,
    /// `null` ⇒ this was the last page.
    pub next: Option<WirelessApCursor>,
    /// The controller named by `controller_node_id`, when one was named, the caller can see it,
    /// and it has either reported an inventory or had its import settings saved (then
    /// `last_inventory_at` is `null`). `null` otherwise.
    pub controller: Option<WirelessControllerSummary>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct WirelessApsQuery {
    /// Only APs this controller node reports.
    #[serde(default)]
    controller_node_id: Option<Uuid>,
    /// Only APs in this state: `associated`, `backup` or `not_associated`.
    #[serde(default)]
    state: Option<String>,
    /// A case-insensitive substring of the name, MAC address, IP address or model (at most 64
    /// characters). Matched literally.
    #[serde(default)]
    search: Option<String>,
    /// Page size, 1–2048 (default 200).
    #[serde(default)]
    limit: Option<i64>,
    /// Keyset cursor: `next.key` from the previous page. Pair with `after_id`.
    #[serde(default)]
    after_key: Option<String>,
    /// Keyset cursor: `next.ap_id` from the previous page. Pair with `after_key`.
    #[serde(default)]
    after_id: Option<Uuid>,
}

/// Access points reported by the wireless controllers Yagra monitors.
///
/// Built from each controller's AP table on every poll, so an AP is listed whether or not it has
/// been imported as a node. An AP behind an HA pair appears once: `state` and `clients` are what the
/// controller serving it says, and `reported_by` shows every controller's view. An AP that no
/// controller reports any more stays in the list with its `last_seen` ageing.
#[utoipa::path(
    get, path = "/api/v1/wireless/aps", tag = "wireless",
    params(WirelessApsQuery),
    responses(
        (status = 200, description = "One page of access points, ordered by name", body = WirelessApPage),
        (status = 400, description = "Unknown state, search longer than 64 characters, or only one half of the cursor", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_wireless_aps(
    _guard: RequireView,
    Scoped(scope): Scoped,
    admin: Admin,
    Query(q): Query<WirelessApsQuery>,
) -> ApiResult<Json<WirelessApPage>> {
    let request = WirelessApRequest::parse(
        q.controller_node_id,
        q.state.as_deref(),
        q.search.as_deref(),
        q.after_key,
        q.after_id,
        q.limit,
    )?;
    Ok(Json(wireless_ap_page(&admin, &scope, request).await?))
}

/// A validated AP list request — what both surfaces hand [`wireless_ap_page`].
#[derive(Debug)]
pub(crate) struct WirelessApRequest {
    filter: ApFilter,
    after: Option<(String, Uuid)>,
    limit: i64,
}

impl WirelessApRequest {
    /// Validate the raw parameters. An unknown state or an over-long search is refused rather than
    /// ignored: widening a filter the caller asked for answers a different question.
    pub(crate) fn parse(
        controller_node: Option<Uuid>,
        state: Option<&str>,
        search: Option<&str>,
        after_key: Option<String>,
        after_id: Option<Uuid>,
        limit: Option<i64>,
    ) -> Result<Self, ApiError> {
        let state = match state.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(token) => Some(WlanApState::from_token(token).ok_or_else(|| {
                ApiError::bad_request(
                    "invalid_state",
                    "state must be associated, backup or not_associated",
                )
            })?),
        };
        let search = search.map(str::trim).filter(|s| !s.is_empty());
        if search.is_some_and(|s| s.chars().count() > AP_SEARCH_MAX_CHARS) {
            return Err(ApiError::bad_request(
                "invalid_search",
                format!("search must be at most {AP_SEARCH_MAX_CHARS} characters"),
            ));
        }
        let after = match (after_key, after_id) {
            (Some(key), Some(id)) => Some((key, id)),
            (None, None) => None,
            _ => {
                return Err(ApiError::bad_request(
                    "invalid_cursor",
                    "after_key and after_id must be given together",
                ))
            }
        };
        Ok(Self {
            filter: ApFilter {
                controller_node,
                state,
                search: search.map(str::to_owned),
                ..ApFilter::default()
            },
            after,
            limit: super::util::page_limit(limit, AP_DEFAULT_LIMIT, AP_MAX_LIMIT),
        })
    }
}

/// One page of APs — the seam REST and MCP share (api-conventions).
pub(crate) async fn wireless_ap_page(
    admin: &super::AdminState,
    scope: &super::scope::NodeScope,
    request: WirelessApRequest,
) -> ApiResult<WirelessApPage> {
    let WirelessApRequest {
        filter,
        after,
        limit,
    } = request;
    let filter_controller = filter.controller_node;
    let rows = admin
        .wireless
        .list_page(scope.group_filter(), &filter, after, limit)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "list wireless aps",
                "failed to list access points",
            )
        })?;
    // A cursor only when the page came back full — a short page is the end of the list.
    let next = rows
        .last()
        .filter(|_| i64::try_from(rows.len()).unwrap_or(0) == limit)
        .map(|r| WirelessApCursor {
            key: WirelessRepo::sort_key(r),
            ap_id: r.ap_id,
        });
    // Only for a controller the caller can see: the summary names a node, and a scoped caller must
    // not learn that a controller outside its folders exists by asking for it.
    let controller = match filter_controller {
        Some(node) if scope_allows_node(admin, scope, node).await? => {
            read_controller(admin, node).await?.map(controller_dto)
        }
        _ => None,
    };
    Ok(WirelessApPage {
        controller,
        aps: rows.into_iter().map(ap_dto).collect(),
        next,
    })
}

fn rfc(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339()
}

/// One stored AP as the API shows it.
fn ap_dto(r: ApRow) -> WirelessApRow {
    // The same question the fan-out's metric asks, and only of an AP in service, as there.
    let moved = r.state == Some(WlanApState::Associated)
        && yagra_common::ap_address_changed(r.ip, r.static_ip_enabled, r.static_ip) == Some(true);
    WirelessApRow {
        static_ip_moved_from: r.static_ip.filter(|_| moved).map(|ip| ip.to_string()),
        ap_id: r.ap_id,
        mac: r.mac,
        name: r.name,
        serial: r.serial,
        model: r.model,
        sw_version: r.sw_version,
        ip: r.ip.map(|ip| ip.to_string()),
        vendor_group: r.vendor_group,
        state: r.state,
        run_state: r.run_state,
        clients: r.clients,
        node_id: r.node_id,
        controller_node_id: r.owner_node_id,
        first_seen: rfc(r.first_seen),
        last_seen: rfc(r.last_seen),
        last_associated_at: r.last_associated_at.map(rfc),
        reported_by: r
            .sightings
            .into_iter()
            .map(|s| WirelessApSighting {
                controller_node_id: s.controller_node_id,
                state: s.state,
                run_state: s.run_state,
                clients: s.clients,
                last_seen: rfc(s.last_seen),
                last_associated_at: s.last_associated_at.map(rfc),
            })
            .collect(),
    }
}

/// One stored controller as the API shows it.
fn controller_dto(c: ControllerRow) -> WirelessControllerSummary {
    WirelessControllerSummary {
        node_id: c.node_id,
        flavor: c.flavor,
        aps_reported: c.aps_reported,
        aps_truncated_at: c.aps_truncated_at,
        last_inventory_at: c.last_inventory_at.map(rfc),
        import_aps: c.import_aps,
        max_aps: c.max_aps,
        ap_group_id: c.ap_group_id,
        aps_over_cap: c.aps_over_cap,
    }
}

async fn read_controller(
    admin: &super::AdminState,
    node: Uuid,
) -> ApiResult<Option<ControllerRow>> {
    admin.wireless.controller(node).await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "read wireless controller",
            "failed to read the controller",
        )
    })
}

/// What `node` is to the wireless inventory, for the node detail — REST and MCP both (ADR-042).
///
/// Best effort, like the side-table reads beside it in the detail view: a failed read answers
/// `None` and is logged, rather than failing the whole page. The caller has already proved the node
/// visible. The AP's reporting controllers are narrowed to the ones the caller can see, so a scoped
/// caller does not learn a controller outside its folders from an AP inside them.
pub(crate) async fn node_wireless(
    st: &ApiState,
    admin: &super::AdminState,
    scope: &super::scope::NodeScope,
    node: Uuid,
) -> Option<NodeWireless> {
    let controller = match admin.wireless.controller(node).await {
        Ok(c) => c.map(controller_dto),
        Err(e) => {
            tracing::warn!(node = %node, error = %e, "wireless controller read failed");
            None
        }
    };
    let filter = ApFilter {
        node: Some(node),
        ..ApFilter::default()
    };
    let ap = match admin.wireless.list_page(None, &filter, None, 1).await {
        Ok(rows) => rows.into_iter().next().map(|mut r| {
            let visible = |n: Option<Uuid>| {
                n.is_some_and(|n| scope.allows_node(st, yagra_common::NodeId::from(n)))
            };
            r.sightings.retain(|s| visible(s.controller_node_id));
            if !visible(r.owner_node_id) {
                r.owner_node_id = None;
            }
            ap_dto(r)
        }),
        Err(e) => {
            tracing::warn!(node = %node, error = %e, "wireless AP read failed");
            None
        }
    };
    (controller.is_some() || ap.is_some()).then_some(NodeWireless { controller, ap })
}

/// How a controller's access points are imported.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct WirelessControllerSettingsBody {
    /// Whether access points this controller reports become nodes (on unless someone turned it
    /// off). Only APs that have been in service at least once are imported automatically;
    /// importing starts within a minute.
    import_aps: bool,
    /// The most access points this controller imports, 1–2048. Omitted ⇒ 1024.
    #[serde(default)]
    max_aps: Option<i32>,
    /// The folder to file imported AP nodes in. Omitted or `null` ⇒ the folder this controller is
    /// in; no folder is created. AP nodes already imported stay where they are.
    #[serde(default)]
    ap_group_id: Option<Uuid>,
}

/// Set how a wireless controller's access points are imported as nodes.
///
/// Import is off until switched on here. An imported AP is a node of kind `wireless_ap`: it is never
/// polled itself — the controller's AP walk reports it — and it goes down when the controller serving
/// it reports it down. A node deleted afterwards is not imported again automatically; use
/// `POST /api/v1/wireless/aps/{ap_id}/import` to bring it back.
#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/wireless-controller", tag = "wireless",
    params(("node_id" = Uuid, Path, description = "The controller's node id")),
    request_body = WirelessControllerSettingsBody,
    responses(
        (status = 200, description = "Settings stored; the controller as it now stands", body = WirelessControllerSummary),
        (status = 400, description = "max_aps outside 1–2048", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node or folder, or one outside the caller's scope", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_wireless_controller(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(node_id): Path<Uuid>,
    Json(body): Json<WirelessControllerSettingsBody>,
) -> ApiResult<Json<WirelessControllerSummary>> {
    let max_aps = body
        .max_aps
        .unwrap_or(yagra_common::MAX_APS_PER_CONTROLLER_DEFAULT as i32);
    if !(1..=yagra_common::MAX_APS_PER_CONTROLLER_HARD as i32).contains(&max_aps) {
        return Err(ApiError::bad_request(
            "invalid_max_aps",
            format!(
                "max_aps must be between 1 and {}",
                yagra_common::MAX_APS_PER_CONTROLLER_HARD
            ),
        ));
    }
    if let Some(group) = body.ap_group_id {
        // A folder outside the caller's scope would file APs where the caller cannot see them.
        super::scope::require_visible_group(&scope, group)?;
        let exists = admin.groups.exists(group).await.map_err(|e| {
            ApiError::from_internal(e.as_ref(), "check folder", "failed to check the folder")
        })?;
        if !exists {
            return Err(ApiError::not_found(
                "group_not_found",
                format!("no folder {group}"),
            ));
        }
    }
    let stored = admin
        .wireless
        .set_controller_settings(
            node_id,
            ControllerSettings {
                import_aps: body.import_aps,
                max_aps,
                ap_group_id: body.ap_group_id,
            },
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "store wireless controller settings",
                "failed to store the settings",
            )
        })?;
    let missing = || ApiError::not_found("node_not_found", format!("no node {node_id}"));
    if !stored {
        return Err(missing());
    }
    let controller = read_controller(&admin, node_id)
        .await?
        .ok_or_else(missing)?;
    Ok(Json(controller_dto(controller)))
}

/// Import one access point as a node now.
///
/// Whatever its state, whether or not its controller imports automatically, and even if its node was
/// deleted before — asking for one AP is the decision the importer otherwise waits for. The node's id
/// is derived from the AP's MAC address, so an AP imported again gets back the node id, and the
/// history, it had.
#[utoipa::path(
    post, path = "/api/v1/wireless/aps/{ap_id}/import", tag = "wireless",
    params(("ap_id" = Uuid, Path, description = "The access point's id, from the AP list")),
    responses(
        (status = 201, description = "The AP's new node", body = CreatedId),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such access point, or none a controller in the caller's scope reports", body = super::error::ErrorBody),
        (status = 409, description = "The access point is already a node (`ap_already_imported`), no controller in the caller's scope that reports it is monitored any more (`ap_has_no_controller`), or that controller files access points in a folder outside the caller's scope (`ap_destination_out_of_scope`)", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn import_wireless_ap(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(ap_id): Path<Uuid>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    let missing = || ApiError::not_found("ap_not_found", format!("no access point {ap_id}"));
    // Visible exactly when the AP list would show it to this caller.
    let filter = ApFilter {
        ap: Some(ap_id),
        ..ApFilter::default()
    };
    let visible = admin
        .wireless
        .list_page(scope.group_filter(), &filter, None, 1)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "read access point",
                "failed to read the access point",
            )
        })?;
    if visible.is_empty() {
        return Err(missing());
    }
    let outcome = admin
        .wireless
        .import_one(ap_id, scope.group_filter(), chrono::Utc::now())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "import access point",
                "failed to import the access point",
            )
        })?;
    match outcome {
        ImportOne::Imported(id) => Ok((StatusCode::CREATED, Json(CreatedId { id }))),
        // An AP node's id *is* the AP id, so naming it discloses nothing. What changes for a node
        // outside the scope is the advice: the list showed it unimported (`list_page` blanks a
        // `node_id` the caller cannot open), and "already node X" would send them to a 404.
        ImportOne::AlreadyImported(node) => Err(ApiError::conflict(
            "ap_already_imported",
            if visible.first().is_some_and(|r| r.node_id == Some(node)) {
                format!("access point {ap_id} is already node {node}")
            } else {
                format!("access point {ap_id} is already monitored, as a node outside your scope")
            },
        )),
        ImportOne::NoController => Err(ApiError::conflict(
            "ap_has_no_controller",
            "no controller that reports this access point is monitored any more",
        )),
        ImportOne::OutOfScope => Err(ApiError::conflict(
            "ap_destination_out_of_scope",
            "its controller files access points in a folder outside your scope",
        )),
        ImportOne::NotFound => Err(missing()),
    }
}

/// Whether `node` is a node the caller may see.
async fn scope_allows_node(
    admin: &super::AdminState,
    scope: &super::scope::NodeScope,
    node: Uuid,
) -> ApiResult<bool> {
    if scope.group_filter().is_none() {
        return Ok(true);
    }
    let found = admin.repo.get_node(node).await.map_err(|e| {
        ApiError::from_internal(e.as_ref(), "read node", "failed to read the controller")
    })?;
    Ok(found.is_some_and(|n| scope.allows_group(n.group.map(|g| g.as_uuid()))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests_support::{live_state, private_state, scoped_token, send, token};
    use axum::http::StatusCode;
    use yagra_common::{ApMac, Role, WlanApObservation, WlanFlavor, WlanInventory};

    #[test]
    fn a_request_refuses_what_it_cannot_honour() {
        assert!(WirelessApRequest::parse(None, Some("up"), None, None, None, None).is_err());
        let long = "x".repeat(65);
        assert!(WirelessApRequest::parse(None, None, Some(&long), None, None, None).is_err());
        assert!(
            WirelessApRequest::parse(None, None, None, Some("k".into()), None, None).is_err(),
            "half a cursor would restart paging from the top forever"
        );
        let ok = WirelessApRequest::parse(None, Some(" backup "), Some("  "), None, None, Some(0))
            .expect("valid");
        assert_eq!(ok.filter.state, Some(WlanApState::Backup));
        assert_eq!(ok.filter.search, None, "a blank search is no search");
        assert_eq!(ok.limit, 1, "the limit is clamped, not refused");
        let big = WirelessApRequest::parse(None, None, None, None, None, Some(1_000_000)).unwrap();
        assert_eq!(big.limit, AP_MAX_LIMIT);
    }

    #[tokio::test]
    async fn the_ap_list_authenticates_before_reporting_anything_about_the_deployment() {
        let st = private_state();
        let (status, _) = send(&st, "GET", "/api/v1/wireless/aps", "not-a-token", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let viewer = token(&st, Role::Viewer);
        let (status, _) = send(&st, "GET", "/api/v1/wireless/aps", &viewer, None).await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "skeleton mode, after the guard"
        );
    }

    /// ADR-064 B2, accepted: an admin switches a controller's import on, imports a never-in-service
    /// AP by hand, and the node detail of both says what each one is.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_admin_switches_import_on_and_imports_an_ap_by_hand(pool: sqlx::PgPool) {
        let site = yagra_base::pgtest::group(&pool, "site").await;
        let wac = yagra_base::pgtest::node(&pool, "wac001", 1, Some(site)).await;
        let repo = WirelessRepo::new(pool.clone());
        let obs = |mac: u8, state: WlanApState| WlanApObservation {
            mac: ApMac::new([0, 0, 0, 0, 0, mac]),
            name: Some(format!("ap-{mac}")),
            serial: None,
            model: Some("AirEngine5776-26".into()),
            sw_version: None,
            ip: None,
            vendor_group: None,
            run_state: "fault".into(),
            state,
            clients: None,
            cpu_pct: None,
            mem_pct: None,
            temp_c: None,
            cpu_temp_c: None,
            power_state: None,
            static_ip_enabled: None,
            static_ip: None,
            radios: Vec::new(),
        };
        // A fault AP that has never been in service: the importer leaves it alone.
        let never = obs(9, WlanApState::NotAssociated);
        let never_id = yagra_common::ap_id(never.mac);
        repo.record_inventory(
            wac,
            &WlanInventory::bounded(WlanFlavor::Huawei, vec![never], 1024),
            chrono::Utc::now(),
        )
        .await
        .unwrap();

        let st = live_state(pool.clone()).await;
        let admin = token(&st, Role::Admin);
        let uri = format!("/api/v1/nodes/{wac}/wireless-controller");
        let (status, body) = send(
            &st,
            "PUT",
            &uri,
            &admin,
            Some(serde_json::json!({ "import_aps": true, "max_aps": 50 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["import_aps"], true);
        assert_eq!(body["max_aps"], 50);
        assert_eq!(body["aps_reported"], 1);

        let (status, _) = send(
            &st,
            "PUT",
            &uri,
            &admin,
            Some(serde_json::json!({ "import_aps": true, "max_aps": 4096 })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let viewer = token(&st, Role::Viewer);
        let (status, _) = send(
            &st,
            "PUT",
            &uri,
            &viewer,
            Some(serde_json::json!({ "import_aps": false })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let import = format!("/api/v1/wireless/aps/{never_id}/import");
        let (status, body) = send(&st, "POST", &import, &admin, None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["id"], never_id.to_string(), "the node id is the AP id");
        let (name, group, address): (String, Option<Uuid>, String) = sqlx::query_as(
            "SELECT n.name, n.group_id, host(n.address) FROM nodes n WHERE n.id = $1",
        )
        .bind(never_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(name, "ap-9");
        assert_eq!(
            address, "0.0.0.0",
            "a controller reported no address for it"
        );
        assert_eq!(
            group,
            Some(site),
            "the AP node is filed in the controller's own folder (ADR-064 B2 の手直し)"
        );

        let (status, body) = send(&st, "POST", &import, &admin, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "ap_already_imported");
        let unknown = format!("/api/v1/wireless/aps/{}/import", Uuid::new_v4());
        let (status, _) = send(&st, "POST", &unknown, &admin, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // In service away from its static address, it names the address it left (Inc.I).
        let mut moved = obs(9, WlanApState::Associated);
        moved.ip = Some("198.51.100.23".parse().unwrap());
        moved.static_ip_enabled = Some(true);
        moved.static_ip = Some("192.0.2.10".parse().unwrap());
        repo.record_inventory(
            wac,
            &WlanInventory::bounded(WlanFlavor::CiscoAirespace, vec![moved], 1024),
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        let (_, body) = send(&st, "GET", "/api/v1/wireless/aps", &admin, None).await;
        assert_eq!(body["aps"][0]["ip"], "198.51.100.23");
        assert_eq!(body["aps"][0]["static_ip_moved_from"], "192.0.2.10");

        // The imported AP's node detail says what it is.
        let (status, body) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/{never_id}"),
            &admin,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["kind"], "wireless_ap");
        assert_eq!(body["wireless"]["ap"]["mac"], "00:00:00:00:00:09");
        let (_, body) = send(&st, "GET", &format!("/api/v1/nodes/{wac}"), &admin, None).await;
        assert_eq!(body["wireless"]["controller"]["import_aps"], true);
        assert!(body["wireless"]["ap"].is_null());
    }

    /// End to end over a real database: a viewer reads a controller's APs, and a scoped caller reads
    /// only the APs a controller in its folders reports.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_viewer_lists_a_controllers_aps_and_a_scoped_caller_only_its_own(pool: sqlx::PgPool) {
        let mine = yagra_base::pgtest::group(&pool, "mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "theirs").await;
        let ours = yagra_base::pgtest::node(&pool, "wac-ours", 1, Some(mine)).await;
        let alien = yagra_base::pgtest::node(&pool, "wac-alien", 2, Some(theirs)).await;
        let repo = WirelessRepo::new(pool.clone());
        let obs = |mac: u8, name: &str| WlanApObservation {
            mac: ApMac::new([0, 0, 0, 0, 0, mac]),
            name: Some(name.into()),
            serial: None,
            model: Some("AirEngine5776-26".into()),
            sw_version: None,
            ip: Some("10.0.0.1".parse().unwrap()),
            vendor_group: None,
            run_state: "normal".into(),
            state: WlanApState::Associated,
            clients: Some(4),
            cpu_pct: None,
            mem_pct: None,
            temp_c: None,
            cpu_temp_c: None,
            power_state: None,
            static_ip_enabled: None,
            static_ip: None,
            radios: Vec::new(),
        };
        let now = chrono::Utc::now();
        repo.record_inventory(
            ours,
            &WlanInventory::bounded(
                WlanFlavor::Huawei,
                vec![obs(1, "ap-1"), obs(2, "ap-2")],
                1024,
            ),
            now,
        )
        .await
        .unwrap();
        repo.record_inventory(
            alien,
            &WlanInventory::bounded(WlanFlavor::Huawei, vec![obs(3, "ap-3")], 1024),
            now,
        )
        .await
        .unwrap();

        let st = live_state(pool).await;
        let viewer = token(&st, Role::Viewer);
        let (status, body) = send(&st, "GET", "/api/v1/wireless/aps", &viewer, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["aps"].as_array().map(Vec::len), Some(3));
        assert_eq!(body["aps"][0]["name"], "ap-1");
        assert_eq!(body["aps"][0]["state"], "associated");
        assert_eq!(body["aps"][0]["clients"], 4);
        assert_eq!(body["aps"][0]["controller_node_id"], ours.to_string());
        assert_eq!(
            body["aps"][0]["reported_by"].as_array().map(Vec::len),
            Some(1)
        );
        assert!(body["next"].is_null());
        assert!(body["controller"].is_null(), "no controller was named");

        let uri = format!("/api/v1/wireless/aps?controller_node_id={alien}");
        let (_, body) = send(&st, "GET", &uri, &viewer, None).await;
        assert_eq!(body["aps"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["controller"]["aps_reported"], 1);
        assert_eq!(body["controller"]["flavor"], "huawei");

        let scoped = scoped_token(&st, &[mine]);
        let (status, body) = send(&st, "GET", "/api/v1/wireless/aps", &scoped, None).await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = body["aps"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a["name"].as_str())
            .collect();
        assert_eq!(
            names,
            ["ap-1", "ap-2"],
            "an AP reported only outside the scope was listed"
        );
        // Naming a controller outside the scope returns neither its APs nor its summary.
        let uri = format!("/api/v1/wireless/aps?controller_node_id={alien}");
        let (_, body) = send(&st, "GET", &uri, &scoped, None).await;
        assert_eq!(body["aps"].as_array().map(Vec::len), Some(0));
        assert!(
            body["controller"].is_null(),
            "a controller outside the scope was described"
        );

        let (status, _) = send(&st, "GET", "/api/v1/wireless/aps?state=up", &viewer, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, page) = send(&st, "GET", "/api/v1/wireless/aps?limit=1", &viewer, None).await;
        let key = page["next"]["key"]
            .as_str()
            .expect("a full page has a cursor")
            .to_owned();
        let id = page["next"]["ap_id"].as_str().unwrap().to_owned();
        let uri = format!("/api/v1/wireless/aps?limit=1&after_key={key}&after_id={id}");
        let (_, next) = send(&st, "GET", &uri, &viewer, None).await;
        assert_eq!(next["aps"][0]["name"], "ap-2");
    }

    /// ADR-014 across an HA pair filed in two folders: a caller scoped to the standby's folder sees
    /// the AP, but neither the active member, nor a node filed beside it, nor a way to create one
    /// there. The case the single-controller test above cannot reach — every AP in it had one
    /// reporter.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_scoped_caller_neither_sees_nor_files_into_the_other_members_folder(
        pool: sqlx::PgPool,
    ) {
        let mine = yagra_base::pgtest::group(&pool, "mine").await;
        let theirs = yagra_base::pgtest::group(&pool, "theirs").await;
        let active = yagra_base::pgtest::node(&pool, "wac-active", 1, Some(theirs)).await;
        let standby = yagra_base::pgtest::node(&pool, "wac-standby", 2, Some(mine)).await;
        let repo = WirelessRepo::new(pool.clone());
        let obs = |mac: u8, state: WlanApState| WlanApObservation {
            mac: ApMac::new([0, 0, 0, 0, 0, mac]),
            name: Some(format!("ap-{mac}")),
            serial: None,
            model: None,
            sw_version: None,
            ip: None,
            vendor_group: None,
            run_state: "normal".into(),
            state,
            clients: None,
            cpu_pct: None,
            mem_pct: None,
            temp_c: None,
            cpu_temp_c: None,
            power_state: None,
            static_ip_enabled: None,
            static_ip: None,
            radios: Vec::new(),
        };
        let inv = |aps| WlanInventory::bounded(WlanFlavor::Huawei, aps, 1024);
        let now = chrono::Utc::now();
        // ap-1: served by the active, seen as backup by the standby. ap-2: the standby's alone.
        repo.record_inventory(active, &inv(vec![obs(1, WlanApState::Associated)]), now)
            .await
            .unwrap();
        repo.record_inventory(
            standby,
            &inv(vec![
                obs(1, WlanApState::Backup),
                obs(2, WlanApState::Associated),
            ]),
            now,
        )
        .await
        .unwrap();
        let ap1 = yagra_common::ap_id(ApMac::new([0, 0, 0, 0, 0, 1]));
        let ap2 = yagra_common::ap_id(ApMac::new([0, 0, 0, 0, 0, 2]));

        let st = live_state(pool.clone()).await;
        let admin = token(&st, Role::Admin);
        let scoped = scoped_token(&st, &[mine]);
        let row = |body: &serde_json::Value, name: &str| {
            body["aps"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["name"] == name)
                .cloned()
                .unwrap_or_else(|| panic!("{name} is not listed: {body}"))
        };

        // Unrestricted, the row names both members and the active one serves it.
        let (_, all) = send(&st, "GET", "/api/v1/wireless/aps", &admin, None).await;
        let ap = row(&all, "ap-1");
        assert_eq!(ap["controller_node_id"], active.to_string());
        assert_eq!(ap["reported_by"].as_array().map(Vec::len), Some(2));

        // Scoped to the standby's folder: the AP is listed, the active member is not named.
        let (status, body) = send(&st, "GET", "/api/v1/wireless/aps", &scoped, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let ap = row(&body, "ap-1");
        assert!(
            ap["controller_node_id"].is_null(),
            "the serving controller outside the scope was named: {ap}"
        );
        let reporters: Vec<&str> = ap["reported_by"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["controller_node_id"].as_str())
            .collect();
        assert_eq!(reporters, [standby.to_string()], "{ap}");
        assert_eq!(
            row(&body, "ap-2")["controller_node_id"],
            standby.to_string()
        );
        // Naming the out-of-scope member as a filter matches nothing, rather than confirming which
        // APs it reports.
        let uri = format!("/api/v1/wireless/aps?controller_node_id={active}");
        let (_, body) = send(&st, "GET", &uri, &scoped, None).await;
        assert_eq!(body["aps"].as_array().map(Vec::len), Some(0), "{body}");

        // An unrestricted import files ap-1 beside the member serving it — outside the scope.
        let import = |ap: Uuid| format!("/api/v1/wireless/aps/{ap}/import");
        let (status, body) = send(&st, "POST", &import(ap1), &admin, None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (_, body) = send(&st, "GET", "/api/v1/wireless/aps", &scoped, None).await;
        assert!(
            row(&body, "ap-1")["node_id"].is_null(),
            "a node outside the scope was named"
        );
        let (status, body) = send(&st, "POST", &import(ap1), &scoped, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "ap_already_imported");
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("outside your scope")),
            "the refusal pointed at a node the caller cannot open: {body}"
        );

        // The standby files into a folder the caller cannot see: refused, and nothing written.
        let settings = format!("/api/v1/nodes/{standby}/wireless-controller");
        let (status, body) = send(
            &st,
            "PUT",
            &settings,
            &admin,
            Some(serde_json::json!({ "import_aps": false, "ap_group_id": theirs })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = send(&st, "POST", &import(ap2), &scoped, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "ap_destination_out_of_scope");
        let node: Option<Uuid> =
            sqlx::query_scalar("SELECT node_id FROM wireless_aps WHERE ap_id = $1")
                .bind(ap2)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(node, None, "a refused import still created a node");

        // Filed beside the standby again, the same request is accepted, into the caller's folder.
        let (status, _) = send(
            &st,
            "PUT",
            &settings,
            &admin,
            Some(serde_json::json!({ "import_aps": false, "ap_group_id": null })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = send(&st, "POST", &import(ap2), &scoped, None).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let folder: Option<Uuid> = sqlx::query_scalar("SELECT group_id FROM nodes WHERE id = $1")
            .bind(ap2)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(folder, Some(mine));
    }
}
