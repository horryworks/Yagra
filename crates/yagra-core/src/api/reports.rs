// SPDX-License-Identifier: AGPL-3.0-only
//! Scheduled and on-demand reports (Dashboard ▸ Reports).
//!
//! A **shared resource**, like the Shared Dashboard: everyone reads, only `ManageConfig` writes.
//! Three nouns — a *definition* is a reusable template carrying an opaque `spec`, a *schedule* fires
//! one on a preset cadence, and a *run* is a saved generated report. Generation itself happens in
//! core as a background task; `run_now` returns the row immediately and the run progresses over SSE.
//!
//! **The reads degrade differently on purpose**, and the difference is the contract:
//! - the section catalog is static, so it answers fully even in skeleton mode;
//! - list endpoints answer an empty array — "no reports" is true when there is no database;
//! - single-item reads answer 404 — "no report run 123" is also true, and is what the viewer needs
//!   in order to show its not-found state rather than an error.
//!
//! The `spec` is stored without interpretation, so it is validated at the edge for the two things
//! the server *can* be responsible for: it is a JSON object within the shared document cap, and
//! every section kind it names is one this build knows how to render. A spec naming an unknown
//! section would otherwise be saved happily and fail at generation time, long after the operator
//! left the builder.

use super::error::{ApiError, ApiResult};
use super::extract::{Actor, Admin, ReadsRouting, RequireManageConfig, RequireView, Scoped};
use super::scope::NodeScope;
use super::util::{CreatedId, MAX_JSON_DOC_BYTES};
use super::ApiState;
use crate::reports::{self, ScheduleInput};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures::stream::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::convert::Infallible;
use uuid::Uuid;

/// Max bytes for a report definition `spec` — the shared cap on an opaque operator-authored JSON
/// document. This read `= MAX_DASHBOARD_BYTES` while the dashboard block owned that constant, which
/// is why it is now expressed against the shared one.
const MAX_REPORT_SPEC_BYTES: usize = MAX_JSON_DOC_BYTES;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_report_sections,
    list_report_definitions,
    create_report_definition,
    update_report_definition,
    delete_report_definition,
    run_report_definition,
    list_report_runs,
    get_report_run,
    delete_report_run,
    export_report_run,
    list_report_schedules,
    create_report_schedule,
    update_report_schedule,
    delete_report_schedule,
    send_report_schedule,
    stream_report_runs
))]
pub(super) struct Doc;

/// The report routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/reports/sections", get(list_report_sections))
        .route(
            "/api/v1/reports/definitions",
            get(list_report_definitions).post(create_report_definition),
        )
        .route(
            "/api/v1/reports/definitions/:id",
            axum::routing::put(update_report_definition).delete(delete_report_definition),
        )
        .route(
            "/api/v1/reports/definitions/:id/run",
            post(run_report_definition),
        )
        .route("/api/v1/reports/runs", get(list_report_runs))
        .route(
            "/api/v1/reports/runs/:id",
            get(get_report_run).delete(delete_report_run),
        )
        .route("/api/v1/reports/runs/:id/export", get(export_report_run))
        .route(
            "/api/v1/reports/schedules",
            get(list_report_schedules).post(create_report_schedule),
        )
        .route(
            "/api/v1/reports/schedules/:id",
            axum::routing::put(update_report_schedule).delete(delete_report_schedule),
        )
        .route(
            "/api/v1/reports/schedules/:id/send",
            post(send_report_schedule),
        )
        .route("/api/v1/stream/report-runs", get(stream_report_runs))
}

/// `{"ok": true}` — the body of a successful mutation that has nothing else to say.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct Ok_ {
    ok: bool,
}

impl Ok_ {
    fn yes() -> Json<Self> {
        Json(Self { ok: true })
    }
}

/// The section catalog that drives the builder. Static, so it answers fully in skeleton mode.
#[utoipa::path(
    get, path = "/api/v1/reports/sections", tag = "reports",
    responses(
        (status = 200, description = "Every section kind this build can render", body = Vec<reports::SectionDef>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
    ),
)]
async fn list_report_sections(_guard: RequireView) -> Json<Vec<reports::SectionDef>> {
    Json(reports::section_catalog())
}

/// Validate a report definition `spec`.
///
/// Two checks the server can actually be responsible for: the document is an object within the
/// shared size cap, and every section kind it names is one this build can render. The second is the
/// one that matters — an unknown kind would otherwise be stored happily and fail at generation
/// time, long after whoever wrote it has left the builder.
fn validate_report_spec(spec: &Value) -> Result<(), ApiError> {
    if !spec.is_object() {
        return Err(ApiError::bad_request(
            "invalid_spec",
            "report spec must be a JSON object",
        ));
    }
    if serde_json::to_vec(spec).map_or(usize::MAX, |v| v.len()) > MAX_REPORT_SPEC_BYTES {
        return Err(ApiError::payload_too_large(
            "spec_too_large",
            format!("report spec exceeds {MAX_REPORT_SPEC_BYTES} bytes"),
        ));
    }
    if let Some(sections) = spec.get("sections").and_then(|s| s.as_array()) {
        for sec in sections {
            let kind = sec.get("kind").and_then(|k| k.as_str()).unwrap_or("");
            if !reports::is_known_section(kind) {
                return Err(ApiError::bad_request(
                    "unknown_section",
                    format!("unknown report section kind {kind:?}"),
                ));
            }
        }
    }
    Ok(())
}

/// All report definitions. Empty in skeleton mode — "no templates" is the truth when there is no
/// database, and the builder renders its empty state rather than an error.
#[utoipa::path(
    get, path = "/api/v1/reports/definitions", tag = "reports",
    responses(
        (status = 200, description = "Every report definition; empty in skeleton mode", body = Vec<reports::ReportDefinition>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
    ),
)]
async fn list_report_definitions(
    _guard: RequireView,
    State(st): State<ApiState>,
) -> ApiResult<Json<Vec<reports::ReportDefinition>>> {
    // Not the `Admin` extractor: skeleton mode has no definition store, so "no templates" is the
    // truthful answer here, and the builder renders its empty state instead of an error.
    let Some(admin) = st.admin.as_ref() else {
        return Ok(Json(Vec::new()));
    };
    let defs = admin.reports_repo.list_definitions().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list report definitions",
            "failed to list report definitions",
        )
    })?;
    Ok(Json(defs))
}

/// The not-found error both single-item definition reads answer with.
fn no_definition(id: Uuid) -> ApiError {
    ApiError::not_found("definition_not_found", format!("no report definition {id}"))
}

/// The not-found error the run reads answer with.
fn no_run(id: Uuid) -> ApiError {
    ApiError::not_found("run_not_found", format!("no report run {id}"))
}

/// Create/update body for a report definition.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct ReportDefinitionBody {
    name: String,
    description: Option<String>,
    spec: Value,
}

/// Validate the name and spec shared by create and update, so the two cannot diverge on what they
/// accept.
fn checked_definition(body: &ReportDefinitionBody) -> Result<&str, ApiError> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_name",
            "report name is required",
        ));
    }
    validate_report_spec(&body.spec)?;
    Ok(name)
}

#[utoipa::path(
    post, path = "/api/v1/reports/definitions", tag = "reports",
    request_body = ReportDefinitionBody,
    responses(
        (status = 200, description = "The created definition", body = reports::ReportDefinition),
        (status = 400, description = "The name is blank, the spec is not an object, or it names a section kind this build cannot render", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 413, description = "The spec exceeds the shared JSON-document cap", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn create_report_definition(
    _guard: RequireManageConfig,

    admin: Admin,
    actor: Actor,
    Json(body): Json<ReportDefinitionBody>,
) -> ApiResult<Json<reports::ReportDefinition>> {
    let name = checked_definition(&body)?;
    let user = actor.0;
    let def = admin
        .reports_repo
        .create_definition(
            name,
            body.description.as_deref(),
            &body.spec,
            user.as_deref(),
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create report definition",
                "failed to create report definition",
            )
        })?;
    Ok(Json(def))
}

#[utoipa::path(
    put, path = "/api/v1/reports/definitions/{id}", tag = "reports",
    params(("id" = Uuid, Path, description = "Report definition id")),
    request_body = ReportDefinitionBody,
    responses(
        (status = 200, description = "Definition updated", body = Ok_),
        (status = 400, description = "The name is blank, the spec is not an object, or it names a section kind this build cannot render", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such definition", body = super::error::ErrorBody),
        (status = 413, description = "The spec exceeds the shared JSON-document cap", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn update_report_definition(
    _guard: RequireManageConfig,

    admin: Admin,
    actor: Actor,
    Path(id): Path<Uuid>,
    Json(body): Json<ReportDefinitionBody>,
) -> ApiResult<Json<Ok_>> {
    let name = checked_definition(&body)?;
    let user = actor.0;
    let updated = admin
        .reports_repo
        .update_definition(
            id,
            name,
            body.description.as_deref(),
            &body.spec,
            user.as_deref(),
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "update report definition",
                "failed to update report definition",
            )
        })?;
    if updated {
        Ok(Ok_::yes())
    } else {
        Err(no_definition(id))
    }
}

/// Delete a definition. Schedules cascade; **saved runs are kept** with a null `definition_id` — a
/// generated report is evidence of what the fleet looked like, and deleting the template it came
/// from should not destroy that.
#[utoipa::path(
    delete, path = "/api/v1/reports/definitions/{id}", tag = "reports",
    params(("id" = Uuid, Path, description = "Report definition id")),
    responses(
        (status = 204, description = "Definition deleted; its schedules cascade, its saved runs are kept"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such definition", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn delete_report_definition(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let deleted = admin
        .reports_repo
        .delete_definition(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "delete report definition",
                "failed to delete report definition",
            )
        })?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_definition(id))
    }
}

/// Generate a report from a definition now. Returns the run row immediately; it progresses over SSE.
#[utoipa::path(
    post, path = "/api/v1/reports/definitions/{id}/run", tag = "reports",
    params(("id" = Uuid, Path, description = "Report definition id")),
    responses(
        (status = 200, description = "The freshly created run, still generating", body = reports::ReportRun),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such definition", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn run_report_definition(
    _guard: RequireManageConfig,

    admin: Admin,
    actor: Actor,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<reports::ReportRun>> {
    let user = actor.0;
    admin
        .reports
        .run_now(id, reports::ReportRunTrigger::Manual, user)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "run report",
                "failed to start report generation",
            )
        })?
        .map(Json)
        .ok_or_else(|| no_definition(id))
}

/// Refuse a group-scoped caller any report artefact (ADR-014).
///
/// **A report has no node scope to filter by, and this is structural rather than an omission.** A
/// definition's `spec` is a list of section kinds with settings — "top 10 talkers", "alert summary",
/// "capacity outlook" — every one of them a fleet-wide aggregate, and a run is the *rendered output*
/// of those sections: HTML and a JSON blob with no node attribution left in it. There is nothing in
/// a saved run that says which nodes it covered, so there is no honest filter to apply. Handing a
/// scoped caller the document anyway would show them the whole fleet; handing them an empty list
/// would claim no reports exist, which is false and hides that they are being restricted.
///
/// So it refuses, with a code the UI can render as "reports are fleet-wide" — the same fail-closed
/// shape `POST /api/v1/api-tokens` and `/mcp` already use. Making reports scopable means giving a
/// *definition* a scope and resolving it at generation time; that is a feature, not a filter.
fn reports_are_fleet_wide(scope: &NodeScope) -> Result<(), ApiError> {
    super::scope::require_fleet_wide(
        scope,
        "reports are rendered fleet-wide and carry no per-node attribution, so they cannot be \
         narrowed to a group-scoped account",
    )
}

/// `?limit=` plus the saved-runs filters, all optional.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct RunsQuery {
    limit: Option<i64>,
    /// Only runs generated from this report definition.
    definition_id: Option<Uuid>,
    /// Only runs in this state: `queued` | `running` | `succeeded` | `failed`.
    /// Note `succeeded`, not `done` — an *analysis* run uses the other word.
    state: Option<String>,
    /// Only runs created at or after this instant (RFC 3339).
    since: Option<String>,
}

/// Saved runs, newest first, optionally narrowed. Empty in skeleton mode.
///
/// Skeleton mode has no report store, so this answers an empty list rather than a 503 — the runs
/// list is one tab of a page that otherwise works. **The filter is validated before that early
/// return**, so a malformed one is a 400 on every deployment rather than an empty `200` on some.
#[utoipa::path(
    get, path = "/api/v1/reports/runs", tag = "reports",
    params(RunsQuery),
    responses(
        (status = 200, description = "Matching runs, newest first; empty in skeleton mode", body = Vec<reports::ReportRun>),
        (status = 400, description = "The state is outside its vocabulary, or `since` is not RFC 3339", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
    ),
)]
async fn list_report_runs(
    _guard: RequireView,
    Scoped(scope): Scoped,
    State(st): State<ApiState>,
    Query(q): Query<RunsQuery>,
) -> ApiResult<Json<Vec<reports::ReportRun>>> {
    let filter = parse_run_filter(q.definition_id, q.state.as_deref(), q.since.as_deref())?;
    Ok(Json(report_runs(&st, &scope, q.limit, &filter).await?))
}

/// Turn the query's strings into a [`reports::RunFilter`], rejecting anything outside its
/// vocabulary — shared by REST and the MCP `get_report_runs` tool, so the two cannot drift on what
/// they accept. (The events filter was validated in two places once, and the copy without the cap
/// was the MCP one.)
///
/// Rejected, never ignored: an unknown token dropped here widens the answer, and the operator who
/// asked for failed runs would be shown every run believing the narrower thing.
pub(crate) fn parse_run_filter(
    definition_id: Option<Uuid>,
    state: Option<&str>,
    since: Option<&str>,
) -> Result<reports::RunFilter, ApiError> {
    let state = match state {
        Some(s) => Some(
            yagra_base::stored_enum::parse_filter_token(
                reports::ReportRunState::ALL,
                reports::ReportRunState::Unknown,
                reports::ReportRunState::as_str,
                s,
            )
            .ok_or_else(|| {
                ApiError::bad_request(
                    "invalid_state",
                    format!(
                        "unknown run state; must be one of: {}",
                        yagra_base::stored_enum::filter_token_list(
                            reports::ReportRunState::ALL,
                            reports::ReportRunState::Unknown,
                            reports::ReportRunState::as_str,
                        )
                    ),
                )
            })?,
        ),
        None => None,
    };
    let since = super::util::ts_param(since, "since", "invalid_since")?;
    Ok(reports::RunFilter {
        definition_id,
        state,
        since,
    })
}

/// Saved report runs, newest first — shared by `GET /api/v1/reports/runs` and the MCP
/// `get_report_runs` tool (ADR-042 I3a).
///
/// ⚠️ **Refuses a group-scoped caller**, and the refusal is the first thing it does. Skeleton mode
/// answers an empty list rather than an error, which is the existing REST behaviour and is
/// preserved here so both surfaces agree.
pub(crate) async fn report_runs(
    st: &ApiState,
    scope: &super::scope::NodeScope,
    limit: Option<i64>,
    filter: &reports::RunFilter,
) -> Result<Vec<reports::ReportRun>, ApiError> {
    reports_are_fleet_wide(scope)?;
    let Some(admin) = st.admin.as_ref() else {
        return Ok(Vec::new());
    };
    let limit = super::util::page_limit(limit, 50, 500);
    admin
        .reports_repo
        .list_runs(limit, filter)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "list report runs", "failed to list report runs")
        })
}

/// One run with its rendered result (the viewer).
#[utoipa::path(
    get, path = "/api/v1/reports/runs/{id}", tag = "reports",
    params(("id" = Uuid, Path, description = "Report run id")),
    responses(
        (status = 200, description = "The run with its rendered result", body = reports::ReportRunDetail),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 404, description = "No such run, or skeleton mode", body = super::error::ErrorBody),
    ),
)]
async fn get_report_run(
    _guard: RequireView,
    Scoped(scope): Scoped,
    State(st): State<ApiState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<reports::ReportRunDetail>> {
    Ok(Json(report_run_detail(&st, &scope, id).await?))
}

/// One saved run with its rendered result — shared by `GET /api/v1/reports/runs/{id}` and the MCP
/// `get_report_runs(run_id=…)` tool (ADR-042 I3a). Refuses a group-scoped caller, like the list.
pub(crate) async fn report_run_detail(
    st: &ApiState,
    scope: &super::scope::NodeScope,
    id: Uuid,
) -> Result<reports::ReportRunDetail, ApiError> {
    reports_are_fleet_wide(scope)?;
    let admin = st.admin.as_ref().ok_or_else(|| no_run(id))?;
    admin
        .reports_repo
        .get_run_detail(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "get report run", "failed to load report run")
        })?
        .ok_or_else(|| no_run(id))
}

#[utoipa::path(
    delete, path = "/api/v1/reports/runs/{id}", tag = "reports",
    params(("id" = Uuid, Path, description = "Report run id")),
    responses(
        (status = 204, description = "Run deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such run", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn delete_report_run(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let deleted = admin.reports_repo.delete_run(id).await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "delete report run",
            "failed to delete report run",
        )
    })?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_run(id))
    }
}

/// Export-format query for a report run.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct ExportQuery {
    format: Option<String>,
}

/// Download a saved run as HTML / CSV / PDF.
///
/// Returns a raw `Response` rather than `Json<T>` — the body is a file with its own content type
/// and `Content-Disposition`, which is exactly the case `Json` cannot express.
///
/// HTML and CSV are rendered from the stored result; PDF is produced on demand. The run must have
/// succeeded: an unfinished or failed run has no rendered result, and that is a `409` (come back
/// later) rather than a 404 (it does not exist).
#[utoipa::path(
    get, path = "/api/v1/reports/runs/{id}/export", tag = "reports",
    params(("id" = Uuid, Path, description = "Report run id"), ExportQuery),
    responses(
        (status = 200, description = "The rendered report as an attachment, per `format`", content(
            (String = "text/html"),
            (String = "text/csv"),
            (String = "application/pdf"),
        )),
        (status = 400, description = "`format` is not html|csv|pdf", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 404, description = "No such run, or skeleton mode", body = super::error::ErrorBody),
        (status = 409, description = "The run has no rendered result yet (still running or failed)", body = super::error::ErrorBody),
        (status = 503, description = "PDF rendering is not available on this server", body = super::error::ErrorBody),
    ),
)]
async fn export_report_run(
    _guard: RequireView,
    Scoped(scope): Scoped,
    State(st): State<ApiState>,
    Path(id): Path<Uuid>,
    Query(q): Query<ExportQuery>,
) -> ApiResult<Response> {
    use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
    reports_are_fleet_wide(&scope)?;
    let admin = st.admin.as_ref().ok_or_else(|| no_run(id))?;
    let detail = admin
        .reports_repo
        .get_run_detail(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "export report run", "failed to load report run")
        })?
        .ok_or_else(|| no_run(id))?;
    let html = detail.result_html.clone().ok_or_else(|| {
        ApiError::conflict(
            "run_not_ready",
            "this report run has no rendered result (still running or failed)",
        )
    })?;
    let format = q.format.as_deref().unwrap_or("html");
    let stem = format!("report-{id}");
    let attachment = |ext: &str| {
        (
            CONTENT_DISPOSITION,
            format!("attachment; filename=\"{stem}.{ext}\""),
        )
    };
    Ok(match format {
        "html" => (
            [
                (CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
                attachment("html"),
            ],
            html,
        )
            .into_response(),
        "csv" => {
            let json = detail.result_json.unwrap_or(Value::Null);
            let csv = reports::result_json_to_csv(&json);
            (
                [
                    (CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
                    attachment("csv"),
                ],
                csv,
            )
                .into_response()
        }
        "pdf" => match html_to_pdf(&html).await {
            Ok(pdf) => (
                [
                    (CONTENT_TYPE, "application/pdf".to_owned()),
                    attachment("pdf"),
                ],
                pdf,
            )
                .into_response(),
            Err(e) => {
                // The renderer is an optional external binary, so its absence is a 503 about this
                // server — not a 500 about the request, which is fine as HTML or CSV.
                tracing::warn!(error = %e, "PDF render failed (wkhtmltopdf)");
                return Err(ApiError::unavailable(
                    "pdf_unavailable",
                    "PDF rendering is unavailable on this server",
                ));
            }
        },
        other => {
            return Err(ApiError::bad_request(
                "invalid_format",
                format!("format must be html|csv|pdf, got {other:?}"),
            ))
        }
    })
}

/// The renderer's arguments: what it may do, stated rather than defaulted.
const WKHTMLTOPDF_ARGS: [&str; 7] = [
    "--quiet",
    "--disable-local-file-access",
    "--disable-javascript",
    "--encoding",
    "utf-8",
    "-", // read HTML from stdin
    "-", // write PDF to stdout
];

/// Render HTML to PDF by piping it through `wkhtmltopdf`.
///
/// **The HTML goes in on stdin and the arguments are fixed**, so there is no command injection —
/// which matters because the HTML contains device-supplied strings. Errors if the binary is missing
/// or exits non-zero.
///
/// **Local file access is switched off explicitly.** `reports::render::render_document` emits a
/// self-contained document — inline `<style>`, inline SVG charts, no `<img>`, no `<link>`, no
/// `url()`, no `file://` — so nothing in a report needs to read the container's filesystem. This
/// used to pass `--enable-local-file-access` for no reason, which is the flag that turns an escape
/// bug in the (device-supplied) text of a report into a local-file read. Stated rather than left to
/// the default so it stays off if a future renderer version flips that default back.
///
/// **JavaScript is switched off too** (ADR-215 decision 1). A report has no `<script>`, so this
/// costs nothing; what it buys is that one missed escape in device-supplied text cannot run code in
/// a 2020 WebKit that will never be patched again — the engine behind CVE-2022-35583's SSRF.
async fn html_to_pdf(html: &str) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    let mut child = Command::new("wkhtmltopdf")
        .args(WKHTMLTOPDF_ARGS)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(html.as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let output = child.wait_with_output().await?;
    if !output.status.success() {
        anyhow::bail!("wkhtmltopdf exited with status {}", output.status);
    }
    Ok(output.stdout)
}

/// All schedules. Empty in skeleton mode.
#[utoipa::path(
    get, path = "/api/v1/reports/schedules", tag = "reports",
    responses(
        (status = 200, description = "Every schedule; empty in skeleton mode", body = Vec<reports::ReportSchedule>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
    ),
)]
async fn list_report_schedules(
    _guard: RequireView,
    State(st): State<ApiState>,
) -> ApiResult<Json<Vec<reports::ReportSchedule>>> {
    // Not the `Admin` extractor: skeleton mode has no scheduler to hold schedules, so an empty
    // list is the truth — a 503 would break a page that otherwise works.
    let Some(admin) = st.admin.as_ref() else {
        return Ok(Json(Vec::new()));
    };
    let list = admin.reports_repo.list_schedules().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list report schedules",
            "failed to list report schedules",
        )
    })?;
    Ok(Json(list))
}

/// Create/update body for a schedule (preset cadence).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct ReportScheduleBody {
    definition_id: Uuid,
    frequency: String,
    /// The one day a `weekly` schedule fires on, 0=Sun … 6=Sat; used when `days_of_week` is absent.
    day_of_week: Option<i16>,
    /// The weekdays a `daily` schedule runs on, 0=Sun … 6=Sat (ADR-279); the other days are
    /// skipped, and absent or all seven is every day. An empty list is 400. Given for a `weekly`
    /// schedule, its first day is the one day it fires on.
    #[serde(default)]
    days_of_week: Option<Vec<i16>>,
    day_of_month: Option<i16>,
    at_hour: i16,
    at_minute: i16,
    /// The IANA zone the day and time are a wall time in. Absent or null means UTC.
    #[serde(default)]
    time_zone: Option<String>,
    enabled: Option<bool>,
    /// The notification channels (webhook or email) a scheduled run is sent to (ADR-279). Absent
    /// leaves them as they are. Changing them needs ManageSystem: they decide what leaves the
    /// deployment.
    #[serde(default)]
    channel_ids: Option<Vec<Uuid>>,
    /// The language the sent message is written in. Absent means English.
    #[serde(default)]
    message_language: Option<reports::MessageLanguage>,
}

/// How many channels one schedule may name.
const SCHEDULE_CHANNELS_MAX: usize = 20;

/// Validate a schedule body into a [`ScheduleInput`] plus its first `next_run_at`.
///
/// The frequency is rejected outright, but the day/hour/minute fields are **clamped** rather than
/// rejected — a `day_of_month` of 31 is a reasonable thing for a form to send and there is a
/// defensible answer (28, so it fires every month including February), whereas an unknown frequency
/// has no defensible answer at all.
fn parse_schedule_body(
    body: ReportScheduleBody,
) -> Result<(ScheduleInput, chrono::DateTime<chrono::Utc>), ApiError> {
    // `Unknown` is a *storage* degradation, never something an operator may pick — accepting it
    // here would let a client write a cadence the scheduler then silently treats as daily.
    let cadence = super::util::parse_cadence(super::util::CadenceBody {
        frequency: body.frequency,
        day_of_week: body.day_of_week,
        days_of_week: body.days_of_week,
        day_of_month: body.day_of_month,
        at_hour: body.at_hour,
        at_minute: body.at_minute,
        time_zone: body.time_zone.clone(),
    })?;
    let channel_ids = match body.channel_ids {
        Some(ids) => {
            let mut ids = ids;
            ids.sort_unstable();
            ids.dedup();
            if ids.len() > SCHEDULE_CHANNELS_MAX {
                return Err(ApiError::bad_request(
                    "too_many_channels",
                    format!("a schedule names at most {SCHEDULE_CHANNELS_MAX} channels"),
                ));
            }
            Some(ids)
        }
        None => None,
    };
    let input = ScheduleInput {
        definition_id: body.definition_id,
        frequency: cadence.frequency,
        day_of_week: cadence.first_weekday(),
        days_of_week: cadence.weekday_set(),
        day_of_month: cadence.day_of_month,
        at_hour: cadence.at_hour,
        at_minute: cadence.at_minute,
        time_zone: super::util::stored_time_zone(body.time_zone.as_deref()),
        enabled: body.enabled.unwrap_or(true),
        channel_ids,
        message_language: body
            .message_language
            .unwrap_or(reports::MessageLanguage::En),
    };
    let next = crate::runtime::cadence::compute_next_run(&cadence, chrono::Utc::now());
    Ok((input, next))
}

/// Refuse a change to a schedule's channels by a caller without ManageSystem (ADR-279 decision
/// 9). `stored` is what the schedule names now (empty for a new one). Sending the list back
/// unchanged is not a change, so an Operator's dialog that echoes it still saves; the stored list
/// is then left alone.
fn check_channel_change(
    input: &mut ScheduleInput,
    stored: &[Uuid],
    may_change: bool,
) -> Result<(), ApiError> {
    let Some(wanted) = &input.channel_ids else {
        return Ok(());
    };
    let mut current = stored.to_vec();
    current.sort_unstable();
    if *wanted == current {
        input.channel_ids = None;
        return Ok(());
    }
    if may_change {
        Ok(())
    } else {
        Err(ApiError::forbidden())
    }
}

#[utoipa::path(
    post, path = "/api/v1/reports/schedules", tag = "reports",
    request_body = ReportScheduleBody,
    responses(
        (status = 201, description = "Schedule created", body = CreatedId),
        (status = 400, description = "`frequency` is not daily|weekly|monthly, `days_of_week` is empty, or more than 20 channels", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or names channels without ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn create_report_schedule(
    _guard: RequireManageConfig,

    admin: Admin,
    actor: Actor,
    ReadsRouting(may_send): ReadsRouting,
    Json(body): Json<ReportScheduleBody>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    let (mut input, next) = parse_schedule_body(body)?;
    check_channel_change(&mut input, &[], may_send)?;
    let user = actor.0;
    let id = admin
        .reports_repo
        .create_schedule(&input, next, user.as_deref())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create report schedule",
                "failed to create report schedule",
            )
        })?;
    Ok((StatusCode::CREATED, Json(CreatedId { id })))
}

/// Update a schedule. Recomputes `next_run_at` from the new cadence, so an edit takes effect at the
/// next fire rather than at the old one.
#[utoipa::path(
    put, path = "/api/v1/reports/schedules/{id}", tag = "reports",
    params(("id" = Uuid, Path, description = "Report schedule id")),
    request_body = ReportScheduleBody,
    responses(
        (status = 200, description = "Schedule updated and `next_run_at` recomputed", body = Ok_),
        (status = 400, description = "`frequency` is not daily|weekly|monthly, `days_of_week` is empty, or more than 20 channels", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or changes the channels without ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such schedule", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn update_report_schedule(
    _guard: RequireManageConfig,

    admin: Admin,
    actor: Actor,
    ReadsRouting(may_send): ReadsRouting,
    Path(id): Path<Uuid>,
    Json(body): Json<ReportScheduleBody>,
) -> ApiResult<Json<Ok_>> {
    let (mut input, next) = parse_schedule_body(body)?;
    if input.channel_ids.is_some() {
        let stored = admin
            .reports_repo
            .get_schedule(id)
            .await
            .map_err(|e| {
                ApiError::from_internal(
                    e.as_ref(),
                    "read report schedule",
                    "failed to update report schedule",
                )
            })?
            .ok_or_else(|| no_schedule(id))?;
        check_channel_change(&mut input, &stored.channel_ids, may_send)?;
    }
    let user = actor.0;
    let updated = admin
        .reports_repo
        .update_schedule(id, &input, next, user.as_deref())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "update report schedule",
                "failed to update report schedule",
            )
        })?;
    if updated {
        Ok(Ok_::yes())
    } else {
        Err(no_schedule(id))
    }
}

fn no_schedule(id: Uuid) -> ApiError {
    ApiError::not_found("schedule_not_found", format!("no report schedule {id}"))
}

#[utoipa::path(
    delete, path = "/api/v1/reports/schedules/{id}", tag = "reports",
    params(("id" = Uuid, Path, description = "Report schedule id")),
    responses(
        (status = 204, description = "Schedule deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such schedule", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn delete_report_schedule(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let deleted = admin.reports_repo.delete_schedule(id).await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "delete report schedule",
            "failed to delete report schedule",
        )
    })?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_schedule(id))
    }
}

/// Generate a schedule's report now and send it to the schedule's channels, as a firing would
/// (ADR-279 decision 7). For trying a schedule's channels without waiting for the morning. The
/// schedule's next run is not moved.
#[utoipa::path(
    post, path = "/api/v1/reports/schedules/{id}/send", tag = "reports",
    params(("id" = Uuid, Path, description = "Report schedule id")),
    responses(
        (status = 200, description = "The freshly created run, still generating; it is sent when done", body = reports::ReportRun),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such schedule, or its definition is gone", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn send_report_schedule(
    _guard: RequireManageConfig,
    admin: Admin,
    actor: Actor,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<reports::ReportRun>> {
    let schedule = admin
        .reports_repo
        .get_schedule(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "read report schedule", "failed to send report")
        })?
        .ok_or_else(|| no_schedule(id))?;
    admin
        .reports
        .run_for_schedule(&schedule, reports::ReportRunTrigger::Manual, actor.0)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "send report",
                "failed to start report generation",
            )
        })?
        .map(Json)
        .ok_or_else(|| no_definition(schedule.definition_id))
}

/// Live report-run status stream: each event is the run JSON with its current state and progress.
///
/// A lagged subscriber gets a `resync` event rather than a dropped connection, so the client knows
/// to refetch instead of silently showing a stale run forever.
#[utoipa::path(
    get, path = "/api/v1/stream/report-runs", tag = "reports",
    responses(
        (status = 200, description = "Server-sent event stream; each `data` is a run JSON, and a `resync` event means the subscriber lagged", content_type = "text/event-stream"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks View", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode: no write side", body = super::error::ErrorBody),
    ),
)]
async fn stream_report_runs(_guard: RequireView, Scoped(scope): Scoped, admin: Admin) -> Response {
    // Same rule as the run reads. A stream is not exempt because it is a stream: each frame is a
    // run row, and a scoped caller has no business tracking the progress of a fleet-wide report.
    if let Err(e) = reports_are_fleet_wide(&scope) {
        return e.into_response();
    }
    let stream = tokio_stream::wrappers::BroadcastStream::new(admin.reports.subscribe())
        .filter_map(|r| async move {
            match r {
                Ok(json) => Some(Ok::<_, Infallible>(Event::default().data(json))),
                Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(n)) => {
                    Some(Ok(Event::default().event("resync").data(n.to_string())))
                }
            }
        });
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(test)]
mod tests {
    /// The two things the PDF renderer is never allowed to do, held where a flag change would have
    /// to delete them (ADR-215 decision 1). `wkhtmltopdf` is abandoned upstream, so its defaults
    /// are not something to rely on — and an `--enable-*` added later would silently undo either.
    #[test]
    fn the_pdf_renderer_reads_no_local_file_and_runs_no_script() {
        assert!(super::WKHTMLTOPDF_ARGS.contains(&"--disable-local-file-access"));
        assert!(super::WKHTMLTOPDF_ARGS.contains(&"--disable-javascript"));
        assert!(
            !super::WKHTMLTOPDF_ARGS
                .iter()
                .any(|a| a.starts_with("--enable")),
            "{:?}",
            super::WKHTMLTOPDF_ARGS
        );
    }

    use super::*;
    use crate::api::router;
    use crate::api::tests_support::{private_state, public_state};
    use axum::body::{to_bytes, Body};
    use axum::http::{header::AUTHORIZATION, Request, StatusCode};
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};

    const ID: &str = "00000000-0000-0000-0000-000000000001";

    fn write_routes() -> Vec<(&'static str, String)> {
        vec![
            ("POST", "/api/v1/reports/definitions".to_owned()),
            ("PUT", format!("/api/v1/reports/definitions/{ID}")),
            ("DELETE", format!("/api/v1/reports/definitions/{ID}")),
            ("POST", format!("/api/v1/reports/definitions/{ID}/run")),
            ("DELETE", format!("/api/v1/reports/runs/{ID}")),
            ("POST", "/api/v1/reports/schedules".to_owned()),
            ("PUT", format!("/api/v1/reports/schedules/{ID}")),
            ("DELETE", format!("/api/v1/reports/schedules/{ID}")),
        ]
    }

    async fn send(
        st: ApiState,
        method: &str,
        path: &str,
        token: Option<&str>,
    ) -> axum::response::Response {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header(AUTHORIZATION, format!("Bearer {t}"));
        }
        router(st)
            .oneshot(b.body(Body::from("{}")).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn everyone_reads_and_operators_and_up_write() {
        for (method, path) in write_routes() {
            assert_eq!(
                send(private_state(), method, &path, None).await.status(),
                StatusCode::UNAUTHORIZED,
                "anon {method} {path}"
            );
            // Writes stay closed even on a public dashboard — a report is a shared resource.
            assert_eq!(
                send(public_state(), method, &path, None).await.status(),
                StatusCode::UNAUTHORIZED,
                "public {method} {path}"
            );
        }
        // A report definition is a saved question about the monitoring, so an operator writes
        // one and a viewer reads the results (ADR-057). 503 = past the guard, into skeleton mode.
        let st = private_state();
        for (role, want) in [
            (Role::Viewer, StatusCode::FORBIDDEN),
            (Role::Operator, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let token = st
                .sessions
                .issue(Uuid::new_v4(), Principal::new(role, Scope::All), "u");
            for (method, path) in write_routes() {
                assert_eq!(
                    send(st.clone(), method, &path, Some(&token)).await.status(),
                    want,
                    "{role:?} {method} {path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_section_catalog_is_static_and_answers_without_a_database() {
        // It drives the builder, so it has to work before anything else does.
        let resp = send(public_state(), "GET", "/api/v1/reports/sections", None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 256 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!json.as_array().expect("an array").is_empty());
    }

    #[tokio::test]
    async fn lists_are_empty_without_a_database_and_single_reads_are_404() {
        // The distinction is deliberate: "no reports exist" is true for a list, and "no report run
        // 123" is true for an item — the viewer needs the latter to show its not-found state.
        for path in [
            "/api/v1/reports/definitions",
            "/api/v1/reports/runs",
            "/api/v1/reports/schedules",
        ] {
            let resp = send(public_state(), "GET", path, None).await;
            assert_eq!(resp.status(), StatusCode::OK, "{path}");
            let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                serde_json::json!([]),
                "{path}"
            );
        }
        // `GET /reports/definitions/{id}` is deliberately absent from this list: it was removed
        // (nothing called it — the builder edits from the list it already has), so asserting a 404
        // on it would be asserting axum's unrouted 404, not a handler's typed one.
        for path in [
            format!("/api/v1/reports/runs/{ID}"),
            format!("/api/v1/reports/runs/{ID}/export"),
        ] {
            assert_eq!(
                send(public_state(), "GET", &path, None).await.status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
    }

    #[test]
    fn a_spec_naming_an_unknown_section_is_rejected_at_the_edge() {
        // Otherwise it stores fine and fails at generation time, long after the operator left.
        assert!(validate_report_spec(&serde_json::json!({ "sections": [] })).is_ok());
        let bad = serde_json::json!({ "sections": [{ "kind": "not-a-section" }] });
        assert_eq!(
            validate_report_spec(&bad).unwrap_err().code(),
            "unknown_section"
        );
        // Shape and size are the other two the server can be responsible for.
        assert_eq!(
            validate_report_spec(&serde_json::json!([]))
                .unwrap_err()
                .code(),
            "invalid_spec"
        );
        let huge = serde_json::json!({ "x": "y".repeat(MAX_REPORT_SPEC_BYTES) });
        assert_eq!(
            validate_report_spec(&huge).unwrap_err().code(),
            "spec_too_large"
        );
    }

    #[test]
    fn an_unknown_cadence_is_rejected_but_an_out_of_range_day_is_clamped() {
        let body = |freq: &str, dom: Option<i16>| ReportScheduleBody {
            definition_id: Uuid::nil(),
            frequency: freq.to_owned(),
            day_of_week: None,
            days_of_week: None,
            day_of_month: dom,
            at_hour: 99,
            at_minute: 99,
            time_zone: None,
            enabled: None,
            channel_ids: None,
            message_language: None,
        };
        assert_eq!(
            parse_schedule_body(body("yearly", None))
                .unwrap_err()
                .code(),
            "invalid_frequency"
        );
        // 31 clamps to 28 so a monthly report fires every month, February included, rather than
        // being rejected or silently skipping.
        let (input, _) = parse_schedule_body(body("monthly", Some(31))).unwrap();
        assert_eq!(input.day_of_month, Some(28));
        assert_eq!(input.at_hour, 23);
        assert_eq!(input.at_minute, 59);
        // A daily schedule carries neither day field.
        let (daily, _) = parse_schedule_body(body("daily", Some(5))).unwrap();
        assert_eq!(daily.day_of_month, None);
        assert_eq!(daily.day_of_week, None);
    }

    #[test]
    fn a_daily_schedule_keeps_its_days_and_a_weekly_one_keeps_one_day() {
        let body = |freq: &str, days: Option<Vec<i16>>| ReportScheduleBody {
            definition_id: Uuid::nil(),
            frequency: freq.to_owned(),
            day_of_week: Some(3),
            days_of_week: days,
            day_of_month: None,
            at_hour: 9,
            at_minute: 0,
            time_zone: Some("Asia/Tokyo".to_owned()),
            enabled: None,
            channel_ids: None,
            message_language: None,
        };
        // Daily on weekdays: the days are stored, and there is no single day.
        let (input, _) = parse_schedule_body(body("daily", Some(vec![5, 1, 2, 3, 4, 4]))).unwrap();
        assert_eq!(input.days_of_week, Some(vec![1, 2, 3, 4, 5]));
        assert_eq!(
            input.day_of_week, None,
            "an older core reads it as plain daily"
        );
        // Daily on every day is plain daily.
        let (all, _) = parse_schedule_body(body("daily", Some((0..7).collect()))).unwrap();
        assert_eq!(all.days_of_week, None);
        let (none, _) = parse_schedule_body(body("daily", None)).unwrap();
        assert_eq!(none.days_of_week, None);
        // Weekly fires on one day.
        let (weekly, _) = parse_schedule_body(body("weekly", None)).unwrap();
        assert_eq!(weekly.day_of_week, Some(3));
        assert_eq!(weekly.days_of_week, None);
        assert_eq!(
            parse_schedule_body(body("daily", Some(vec![7, -1])))
                .unwrap_err()
                .code(),
            "no_weekday"
        );
    }

    #[test]
    fn only_a_caller_who_may_send_changes_the_channels() {
        let input = |ids: Option<Vec<Uuid>>| ScheduleInput {
            definition_id: Uuid::nil(),
            frequency: crate::runtime::cadence::Cadence::Daily,
            day_of_week: None,
            days_of_week: None,
            day_of_month: None,
            at_hour: 9,
            at_minute: 0,
            time_zone: None,
            enabled: true,
            channel_ids: ids,
            message_language: reports::MessageLanguage::En,
        };
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        // An Operator's dialog echoes the stored list back: saved, and the list left alone.
        let mut echo = input(Some(vec![a, b]));
        check_channel_change(&mut echo, &[b, a], false).unwrap();
        assert_eq!(echo.channel_ids, None);
        // An Operator adding a channel is refused; an Admin is not.
        assert!(check_channel_change(&mut input(Some(vec![a])), &[], false).is_err());
        let mut admin = input(Some(vec![a]));
        check_channel_change(&mut admin, &[], true).unwrap();
        assert_eq!(admin.channel_ids, Some(vec![a]));
        // Not naming the channels at all is never a change.
        check_channel_change(&mut input(None), &[a], false).unwrap();
    }
    // ── An accepted write (ADR-115) ──────────────────────────────────────────────────

    /// A report definition is created and listed.
    ///
    /// `200`, not `201`: this endpoint answers with the created definition itself, which is
    /// what its `#[utoipa::path]` documents and therefore what the WebUI is generated against.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn creating_a_report_definition_stores_it_and_lists_it(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/reports/definitions",
            &tok,
            Some(serde_json::json!({
                "name": "monthly availability",
                "spec": { "sections": [] },
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(body["id"].is_string(), "{body}");
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "report_definitions").await,
            1
        );

        let (status, list) = send(&st, "GET", "/api/v1/reports/definitions", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{list}");
        assert!(list.to_string().contains("monthly availability"), "{list}");
    }

    /// A weekday-only daily schedule with a channel is saved by an Admin, read back with both, refused to an
    /// Operator who tries to change the channel, and "send now" starts a run tied to it (ADR-279).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_weekday_schedule_with_a_channel_is_saved_and_sent_now(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let admin_tok = token(&st, yagra_common::Role::Admin);
        let op_tok = token(&st, yagra_common::Role::Operator);
        let (_, def) = send(
            &st,
            "POST",
            "/api/v1/reports/definitions",
            &admin_tok,
            Some(serde_json::json!({
                "name": "morning",
                "spec": { "sections": [{ "kind": "down-nodes" }] },
            })),
        )
        .await;
        let channel = Uuid::from_u128(42);
        let body = |channels: Vec<Uuid>| {
            serde_json::json!({
                "definition_id": def["id"],
                "frequency": "daily",
                "days_of_week": [1, 2, 3, 4, 5],
                "at_hour": 9,
                "at_minute": 0,
                "time_zone": "Asia/Tokyo",
                "channel_ids": channels,
                "message_language": "ja",
            })
        };
        let (status, made) = send(
            &st,
            "POST",
            "/api/v1/reports/schedules",
            &admin_tok,
            Some(body(vec![channel])),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{made}");
        let id = made["id"].as_str().unwrap().to_owned();

        let (_, list) = send(&st, "GET", "/api/v1/reports/schedules", &admin_tok, None).await;
        assert_eq!(list[0]["days_of_week"], serde_json::json!([1, 2, 3, 4, 5]));
        assert_eq!(list[0]["channel_ids"], serde_json::json!([channel]));
        assert_eq!(list[0]["message_language"], "ja");

        let path = format!("/api/v1/reports/schedules/{id}");
        let (status, _) = send(&st, "PUT", &path, &op_tok, Some(body(Vec::new()))).await;
        assert_eq!(
            status,
            axum::http::StatusCode::FORBIDDEN,
            "an Operator may not take the channel off"
        );
        let (status, _) = send(&st, "PUT", &path, &op_tok, Some(body(vec![channel]))).await;
        assert_eq!(
            status,
            axum::http::StatusCode::OK,
            "echoing the list back is not a change"
        );

        let (status, run) = send(&st, "POST", &format!("{path}/send"), &op_tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{run}");
        assert_eq!(run["schedule_id"], serde_json::json!(id));
    }
}
