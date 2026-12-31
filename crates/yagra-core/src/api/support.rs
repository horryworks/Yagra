// SPDX-License-Identifier: AGPL-3.0-only
//! The support files (ADR-045, ADR-297): the Support screen's four routes, which make a file, show
//! what is in it and hand it over, and the older one-request download — the endpoints whose job
//! is to be useful to somebody who cannot reach this deployment at all.
//!
//! The collection logic, the redaction scan and the archive format live in
//! [`yagra_ops::support_bundle`]; this module is the seam that reads the running system. It exists as
//! its own domain rather than inside `api/system.rs` because the guard is different, and that
//! difference is the interesting part:
//!
//! # Three permissions, not one
//!
//! The bundle is the union of things three separate surfaces answer — configuration
//! (`ManageSystem`), whether stored credentials still decrypt (`ManageCredentials`), and who did
//! what (`ViewAudit`). So the handler demands **all three**, in its signature, rather than picking
//! the loosest and calling it an admin endpoint.
//!
//! Picking one would have made this a privilege-escalation path: a `ManageSystem` administrator could
//! download the audit log and the credential report through a route whose name says neither. The
//! union costs nothing today — only Admin holds all three — and is what keeps that true if a role
//! ever holds one without the others, which is the whole reason those permissions are separate
//! (`api-conventions.md`).
//!
//! # Degrade, never fail
//!
//! Every section is collected independently and a failure records an omission instead of aborting.
//! A bundle is requested *because* something is broken; refusing to produce one because the
//! forwarding subsystem is unreachable would withhold the evidence at the exact moment it is
//! wanted. A file a secret is found in is left out and named, never the whole bundle.
//! What is collected is `support_collect.rs`; the scan is [`yagra_ops::support_bundle`].

use super::error::{ApiError, ApiResult};
use super::extract::{
    Admin, Caller, Leader, RequireManageCredentials, RequireManageSystem, RequireViewAudit,
};
use super::support_collect::{build, Ask};
use super::support_device::{self, DeviceRequest};
use super::ApiState;
use axum::{
    async_trait,
    extract::{FromRequestParts, Path, Query, State},
    http::{
        header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE},
        request::Parts,
        StatusCode,
    },
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use yagra_base::wall_clock::{local_date, parse_zone, zone_name, zone_or_utc};
use yagra_ops::support_bundle::{
    BundleError, BundleFile, Finished, DEFAULT_SINCE_HOURS, MAX_SINCE_HOURS,
};
use yagra_ops::support_files::{Ready, SupportFailure, SupportFile, SupportFileKind, Ticket};
use yagra_ops::support_send::{Outline, SupportFact, SupportText};

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    support_bundle,
    start_support_file,
    get_support_file,
    download_support_file,
    discard_support_file
))]
pub(super) struct Doc;

/// The support routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/v1/system/support-bundle", get(support_bundle))
        .route("/api/v1/system/support-files", post(start_support_file))
        .route(
            "/api/v1/system/support-files/:id",
            get(get_support_file).delete(discard_support_file),
        )
        .route(
            "/api/v1/system/support-files/:id/archive",
            get(download_support_file),
        )
}

/// How far back to reach for log files, and which node the bundle is being taken *about*.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct BundleQuery {
    /// Hours of log history to carry. Clamped to `[1, 168]`; the appender's own retention is
    /// usually the tighter bound.
    since_hours: Option<u32>,
    /// The node this bundle is about. When set, the archive gains a `node/` section describing
    /// exactly that node: what it is and which poller holds it, its stored interface rows, the
    /// metrics it is configured to collect, which of those are actually arriving, and its alerts.
    ///
    /// Omitting it is not an error — the rest of the bundle is unchanged, and the manifest names
    /// this parameter so a reader who needed the section learns it exists.
    node_id: Option<uuid::Uuid>,
}

/// A downloadable archive of this deployment's logs and status.
///
/// Written for a deployment behind an air gap: every entry is text, `MANIFEST.json` lists what is
/// carried **and what is deliberately not**, and a redaction scan leaves out any file that holds a
/// secret, naming it and the rule there. Making it asks the cloud service of up to five connected
/// Juniper Mist organizations one page of each listing.
#[utoipa::path(
    get, path = "/api/v1/system/support-bundle", tag = "system",
    params(BundleQuery),
    responses(
        (status = 200, description = "A gzipped tar of JSON and text files: build provenance, every system-health section, the environment allow-list, applied migrations, table sizes, active alerts and their recent history, notification deliveries and routing, maintenance windows, config-backup attempts, cloud organizations, the audit tail, the Prometheus scrape, and rotated log files — core's, any co-located poller's, and any remote-site poller's that answered a request on the bus within the collection deadline. With `node_id`, also a `node/` section describing that one node — its inventory row and owning poller, its stored interface rows, the metrics it is configured to collect, which of those are arriving, and its alerts. A file that matches the redaction scan is left out — see MANIFEST.json's `omitted` and `redaction` sections", content_type = "application/gzip"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit", body = super::error::ErrorBody),
        (status = 500, description = "The archive could not be assembled", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn support_bundle(
    _cfg: RequireManageSystem,
    _creds: RequireManageCredentials,
    _audit: RequireViewAudit,
    admin: Admin,
    State(st): State<ApiState>,
    Query(q): Query<BundleQuery>,
) -> ApiResult<Response> {
    let hours = q
        .since_hours
        .unwrap_or(DEFAULT_SINCE_HOURS)
        .clamp(1, MAX_SINCE_HOURS);
    let now = chrono::Utc::now();
    let ask = Ask {
        hours,
        node_id: q.node_id,
        first: Vec::new(),
    };
    let archive = build(&st, &admin, ask, now, |_| {})
        .await
        .map_err(to_api_error)?
        .archive;

    let stamp = now.format("%Y%m%dT%H%M%SZ");
    tracing::info!(
        bytes = archive.len(),
        window_hours = hours,
        node_id = ?q.node_id,
        "support bundle exported"
    );
    Ok(archive_response(
        &format!("yagra-support-{stamp}.tar.gz"),
        archive,
    ))
}

/// Who may make a support file: the bundle's three permissions, then the leader, because the file
/// lives in the memory of the core that made it.
pub(crate) struct SupportAccess;

#[async_trait]
impl FromRequestParts<ApiState> for SupportAccess {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        RequireManageSystem::from_request_parts(parts, st).await?;
        RequireManageCredentials::from_request_parts(parts, st).await?;
        RequireViewAudit::from_request_parts(parts, st).await?;
        Leader::from_request_parts(parts, st).await?;
        Ok(Self)
    }
}

/// The longest description a report may carry, in characters.
const MAX_WHAT_CHARS: usize = 4000;
/// How far a browser's clock may run ahead of core's before "since" counts as the future.
const CLOCK_SKEW_MINUTES: i64 = 5;
/// The longest a field the browser says about itself may be, in characters.
const MAX_CLIENT_CHARS: usize = 512;

/// What to make a support file about.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SupportFileRequest {
    /// Something in Yagra went wrong.
    Problem(ProblemReport),
    /// A device should be monitored better. Core has the node's poller read what the device
    /// answers, which takes up to ten minutes.
    Device(DeviceRequest),
}

/// What part of Yagra a report is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProblemArea {
    /// Alerts and their notifications.
    Alerts,
    /// Values and graphs.
    Values,
    /// Finding and adding nodes.
    Discovery,
    /// How a screen looks or behaves.
    Display,
    Upgrade,
    Other,
}

impl ProblemArea {
    /// What the developers read.
    const fn name(self) -> &'static str {
        match self {
            Self::Alerts => "Alerts and notifications",
            Self::Values => "Values and graphs",
            Self::Discovery => "Finding and adding nodes",
            Self::Display => "Display",
            Self::Upgrade => "Upgrade",
            Self::Other => "Other",
        }
    }
}

/// What went wrong, as the person who saw it says it.
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct ProblemReport {
    /// What part of Yagra it is about.
    area: ProblemArea,
    /// What happened, in the person's own words. At most 4000 characters.
    what: String,
    /// When it started. Logs are carried from an hour before this, for at most the last 168 hours.
    since: DateTime<Utc>,
    /// The node it happened to. Absent when it is not about one node.
    node_id: Option<uuid::Uuid>,
    /// What the browser says about itself.
    client: Option<ClientInfo>,
}

/// The browser the report was written in.
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct ClientInfo {
    user_agent: String,
    /// The language the WebUI is shown in.
    language: String,
    /// The version of the WebUI that is loaded.
    web_version: String,
    /// The zone the WebUI shows times in. The file is dated in it; UTC when absent or unknown.
    time_zone: Option<String>,
}

impl ClientInfo {
    pub(super) fn cut(&mut self) {
        for s in [
            &mut self.user_agent,
            &mut self.language,
            &mut self.web_version,
        ] {
            *s = s.chars().take(MAX_CLIENT_CHARS).collect();
        }
        // A name of the zone database, or nothing: it is not free text.
        self.time_zone = self
            .time_zone
            .take()
            .and_then(|z| parse_zone(&z))
            .map(|tz| zone_name(&tz).to_owned());
    }
}

/// The day `now` is where the person asking is.
fn day_of(client: Option<&ClientInfo>, now: DateTime<Utc>) -> NaiveDate {
    local_date(
        &zone_or_utc(client.and_then(|c| c.time_zone.as_deref())),
        now,
    )
}

/// The part of a support file that may be shown to anybody. An allow-list: a field is here because
/// somebody decided it says nothing about the network, so the free text is not.
#[derive(Serialize)]
pub(super) struct PublicSummary<'a> {
    pub receipt: &'a str,
    pub kind: SupportFileKind,
    pub generated_at: DateTime<Utc>,
    pub yagra_version: &'a str,
    /// What the device is. Only in a device support request.
    #[serde(flatten)]
    pub device: Option<PublicDevice<'a>>,
}

/// What a device is, without which one it is.
#[derive(Serialize)]
pub(super) struct PublicDevice<'a> {
    pub vendor: Option<&'a str>,
    pub model: Option<&'a str>,
    pub sys_object_id: Option<&'a str>,
    pub os_version: Option<&'a str>,
}

/// The longest title and the longest value the developers' intake takes, in characters.
pub(super) const MAX_TITLE_CHARS: usize = 200;
const MAX_FACT_CHARS: usize = 500;

/// The facts a request carries: those with a value, cut to what the intake takes.
pub(super) fn facts<'a>(
    named: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> Vec<SupportFact> {
    named
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?.trim())))
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| SupportFact::new(name, cut_to(value, MAX_FACT_CHARS)))
        .collect()
}

fn cut_to(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// A request in words, from its title, its body and what may be published with them.
pub(super) fn outline(
    title: &str,
    body: String,
    public: Vec<SupportFact>,
    private: Vec<SupportFact>,
    client: Option<&ClientInfo>,
) -> Outline {
    let mut private_facts = private;
    private_facts.extend(facts([("Browser", client.map(|c| c.user_agent.as_str()))]));
    Outline {
        text: SupportText {
            title: cut_to(title, MAX_TITLE_CHARS),
            body,
            facts: public,
        },
        private_facts,
        group_key: None,
        language: client
            .map(|c| cut_to(&c.language, 20))
            .filter(|l| !l.is_empty()),
    }
}

impl ProblemReport {
    /// What the developers are told in words. Never the node: its name is the operator's.
    fn outline(&self) -> Outline {
        let first = self.what.lines().next().unwrap_or_default().trim();
        outline(
            first,
            self.what.clone(),
            facts([
                ("Area", Some(self.area.name())),
                ("Yagra", Some(env!("CARGO_PKG_VERSION"))),
            ]),
            facts([("Since", Some(&*self.since.to_rfc3339()))]),
            self.client.as_ref(),
        )
    }

    fn check(&mut self, now: DateTime<Utc>) -> ApiResult<()> {
        self.what = self.what.trim().to_owned();
        if self.what.is_empty() || self.what.chars().count() > MAX_WHAT_CHARS {
            return Err(ApiError::bad_request(
                "invalid_what",
                format!("what must be 1 to {MAX_WHAT_CHARS} characters"),
            ));
        }
        if self.since > now + chrono::Duration::minutes(CLOCK_SKEW_MINUTES) {
            return Err(ApiError::bad_request(
                "since_in_future",
                "since must not be in the future",
            ));
        }
        if let Some(c) = &mut self.client {
            c.cut();
        }
        Ok(())
    }

    /// Hours of log history: from an hour before it started until now.
    fn hours(&self, now: DateTime<Utc>) -> u32 {
        let minutes = (now - self.since).num_minutes().max(0) + 60;
        u32::try_from((minutes + 59) / 60)
            .unwrap_or(MAX_SINCE_HOURS)
            .clamp(1, MAX_SINCE_HOURS)
    }
}

pub(super) fn json_file(
    path: &str,
    description: &str,
    value: &impl Serialize,
) -> Result<BundleFile, BundleError> {
    Ok(BundleFile {
        path: path.to_owned(),
        description: description.to_owned(),
        bytes: serde_json::to_vec_pretty(value)?,
    })
}

async fn make_problem_file(
    st: ApiState,
    admin: std::sync::Arc<super::AdminState>,
    report: ProblemReport,
    now: DateTime<Utc>,
    ticket: Ticket,
) -> Result<Finished, BundleError> {
    let receipt = ticket.receipt();
    let first = vec![
        json_file(
            "report.json",
            "What the person who reported it entered",
            &report,
        )?,
        json_file(
            "public.json",
            "The only part of this file that may be made public",
            &PublicSummary {
                receipt: &receipt,
                kind: SupportFileKind::Problem,
                generated_at: now,
                yagra_version: env!("CARGO_PKG_VERSION"),
                device: None,
            },
        )?,
    ];
    let ask = Ask {
        hours: report.hours(now),
        node_id: report.node_id,
        first,
    };
    build(&st, &admin, ask, now, move |s| ticket.step(s)).await
}

/// Start making a support file.
///
/// Core keeps one file at a time, in memory, for thirty minutes. Poll `GET` for how far it is; the
/// answer lists what is in the file once it is ready. A caller's earlier file is replaced.
#[utoipa::path(
    post, path = "/api/v1/system/support-files", tag = "system",
    request_body = SupportFileRequest,
    responses(
        (status = 202, description = "Started", body = SupportFile),
        (status = 400, description = "No description, one that is too long, a start in the future, or a device request that names no maker", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit, or the caller is an API token", body = super::error::ErrorBody),
        (status = 404, description = "The node does not exist", body = super::error::ErrorBody),
        (status = 409, description = "Somebody else's file is being made, or a file is being sent or its issue posted", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn start_support_file(
    _guard: SupportAccess,
    admin: Admin,
    Caller(session): Caller,
    State(st): State<ApiState>,
    Json(req): Json<SupportFileRequest>,
) -> ApiResult<(StatusCode, Json<SupportFile>)> {
    let now = Utc::now();
    let files = admin.support_files.clone();
    let by = session.username.as_str();
    let made = match req {
        SupportFileRequest::Problem(mut report) => {
            report.check(now)?;
            let asked_on = day_of(report.client.as_ref(), now);
            files.start(
                SupportFileKind::Problem,
                by,
                asked_on,
                move |ticket| async move {
                    let outline = report.outline();
                    let made = make_problem_file(st, admin.0, report, now, ticket)
                        .await
                        .map_err(not_assembled)?;
                    tracing::info!(bytes = made.archive.len(), "support file made");
                    Ok(Ready::new(made, outline))
                },
            )
        }
        SupportFileRequest::Device(mut request) => {
            let node = support_device::check(&mut request, &admin).await?;
            let asked_on = day_of(request.client.as_ref(), now);
            files.start(SupportFileKind::Device, by, asked_on, move |ticket| {
                support_device::make(st, admin.0, node, request, now, ticket)
            })
        }
    };
    made.map(|f| (StatusCode::ACCEPTED, Json(f))).map_err(|_| {
        ApiError::conflict(
            "support_file_busy",
            "a support file is being made or sent; try again when it is finished",
        )
    })
}

/// An archive that could not be put together: the detail goes to the log.
pub(super) fn not_assembled(e: BundleError) -> SupportFailure {
    tracing::error!(error = %e, "support file: assembly failed");
    SupportFailure::Internal
}

pub(super) fn no_such_file() -> ApiError {
    ApiError::not_found(
        "support_file_gone",
        "this support file is no longer held; make it again",
    )
}

/// How far a support file is, and what is in it once it is ready.
#[utoipa::path(
    get, path = "/api/v1/system/support-files/{id}", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    responses(
        (status = 200, description = "The file's state", body = SupportFile),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit", body = super::error::ErrorBody),
        (status = 404, description = "Core does not hold it: it was discarded, replaced or older than thirty minutes, or core restarted", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn get_support_file(
    _guard: SupportAccess,
    admin: Admin,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<SupportFile>> {
    admin
        .support_files
        .view(id)
        .map(Json)
        .ok_or_else(no_such_file)
}

/// Download a finished support file.
#[utoipa::path(
    get, path = "/api/v1/system/support-files/{id}/archive", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    responses(
        (status = 200, description = "A gzipped tar of JSON and text files", content_type = "application/gzip"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit", body = super::error::ErrorBody),
        (status = 404, description = "There is no finished file with this id", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn download_support_file(
    _guard: SupportAccess,
    admin: Admin,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Response> {
    let (name, ready) = admin.support_files.download(id).ok_or_else(no_such_file)?;
    Ok(archive_response(&name, ready.archive.clone()))
}

/// Stop making a support file, or discard a finished one.
#[utoipa::path(
    delete, path = "/api/v1/system/support-files/{id}", tag = "system",
    params(("id" = uuid::Uuid, Path, description = "The file's id")),
    responses(
        (status = 204, description = "Stopped and discarded"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks any of ManageSystem, ManageCredentials or ViewAudit", body = super::error::ErrorBody),
        (status = 404, description = "Core does not hold it", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn discard_support_file(
    _guard: SupportAccess,
    admin: Admin,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<StatusCode> {
    if admin.support_files.discard(id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_such_file())
    }
}

/// An archive as a download. Never cached: it holds logs and the audit log.
fn archive_response(name: &str, archive: Vec<u8>) -> Response {
    (
        [
            (CONTENT_TYPE, "application/gzip".to_owned()),
            (CACHE_CONTROL, "no-store".to_owned()),
            (
                CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        archive,
    )
        .into_response()
}

/// Map assembly failures onto the API envelope.
///
/// Neither says what failed: the detail goes to the log.
fn to_api_error(e: BundleError) -> ApiError {
    match e {
        BundleError::Archive(e) => ApiError::from_internal(
            &e,
            "support bundle",
            "failed to assemble the support bundle",
        ),
        BundleError::Serialize(e) => ApiError::from_internal(
            &e,
            "support bundle",
            "failed to assemble the support bundle",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::router;
    use crate::api::tests_support::{self, private_state, public_state};
    use axum::body::Body;
    use axum::http::{header::AUTHORIZATION, Request};
    use tower::ServiceExt;
    use uuid::Uuid;
    use yagra_common::{Principal, Role, Scope};

    const PATH: &str = "/api/v1/system/support-bundle";

    async fn send(st: ApiState, token: Option<&str>) -> Response {
        let mut b = Request::builder().uri(PATH);
        if let Some(t) = token {
            b = b.header(AUTHORIZATION, format!("Bearer {t}"));
        }
        router(st)
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    /// Gated before the store is consulted: an anonymous caller learns only that it is
    /// unauthenticated, never whether this deployment has an inventory (api-conventions).
    #[tokio::test]
    async fn anonymous_is_refused_and_told_only_that() {
        assert_eq!(
            send(private_state(), None).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    /// `public_dashboard` opens reads. This is a read, and it must stay shut anyway — a bundle is
    /// the whole configuration plus the audit log, which is not dashboard material.
    #[tokio::test]
    async fn a_public_dashboard_does_not_open_the_bundle() {
        assert_eq!(
            send(public_state(), None).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    /// The union guard, which is the design decision this module exists for. Viewer and Operator
    /// are refused with **403** rather than 401 — the two must stay distinguishable — and since
    /// ADR-057 the Operator case is the interesting one: that role now holds `ManageCredentials`,
    /// one of the three this endpoint demands, and is still refused because the bundle also carries
    /// the deployment's own state and the audit log. A union guard is only worth writing when its
    /// members can come apart, and they now have.
    #[tokio::test]
    async fn a_role_short_of_any_one_permission_gets_403() {
        let st = private_state();
        for role in [Role::Viewer, Role::Operator] {
            let token = st
                .sessions
                .issue(Uuid::new_v4(), Principal::new(role, Scope::All), "u");
            assert_eq!(
                send(st.clone(), Some(&token)).await.status(),
                StatusCode::FORBIDDEN,
                "{role:?} must not be able to download a support bundle"
            );
        }
    }

    /// Authorization is proved before availability is reported: an Admin on a skeleton deployment
    /// gets 503 (no write side), not 200 and not 403. Ordering is the security property — an
    /// unauthenticated caller must never learn which subsystems exist.
    #[tokio::test]
    async fn an_admin_on_a_skeleton_deployment_gets_503_not_403() {
        let st = private_state();
        let token = st
            .sessions
            .issue(Uuid::new_v4(), Principal::new(Role::Admin, Scope::All), "a");
        assert_eq!(
            send(st, Some(&token)).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    /// An I/O or serialization failure reveals nothing about itself (security.md).
    #[test]
    fn an_internal_failure_reveals_nothing_about_itself() {
        let err = to_api_error(BundleError::Archive(std::io::Error::other(
            "/var/lib/yagra/secret-path exploded",
        )));
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!err.message().contains("secret-path"));
    }

    /// Assembly runs on the blocking pool, so a panic in it arrives as a `JoinError` rather than
    /// unwinding the handler. It must land on the same silent 500 as any other I/O failure — a
    /// panic message is the one internal string most likely to carry a path or a fragment of the
    /// very log the redaction scan exists to keep out of the response.
    #[tokio::test]
    async fn a_panic_while_assembling_is_a_silent_500_too() {
        let join_err = tokio::task::spawn_blocking(|| panic!("/var/lib/yagra/kek.bin exploded"))
            .await
            .expect_err("the task panicked, so the join must fail");
        let err = to_api_error(BundleError::Archive(std::io::Error::other(join_err)));
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!err.message().contains("kek.bin"));
    }

    fn report(what: &str, since: DateTime<Utc>) -> ProblemReport {
        ProblemReport {
            area: ProblemArea::Values,
            what: what.to_owned(),
            since,
            node_id: None,
            client: None,
        }
    }

    /// 16:30 UTC is already the next day in Tokyo, and the file is named for the reader's day.
    #[test]
    fn a_file_is_dated_where_the_person_is() {
        let now: DateTime<Utc> = "2026-01-01T16:30:00Z".parse().unwrap();
        let day = |zone: Option<&str>| {
            let mut c = ClientInfo {
                user_agent: String::new(),
                language: "ja".into(),
                web_version: String::new(),
                time_zone: zone.map(str::to_owned),
            };
            c.cut();
            (day_of(Some(&c), now).to_string(), c.time_zone)
        };
        assert_eq!(
            day(Some("Asia/Tokyo")),
            ("2026-01-02".into(), Some("Asia/Tokyo".into()))
        );
        assert_eq!(day(Some("not a zone")), ("2026-01-01".into(), None));
        assert_eq!(day(None), ("2026-01-01".into(), None));
        assert_eq!(day_of(None, now).to_string(), "2026-01-01");
    }

    /// The first line is the title, and nothing that is not the person's own words or the version
    /// may be published.
    #[test]
    fn a_report_is_told_in_its_own_words() {
        let mut r = report(
            "it broke\nand then again",
            "2026-01-01T00:00:00Z".parse().unwrap(),
        );
        r.node_id = Some(Uuid::nil());
        r.client = Some(ClientInfo {
            user_agent: "Browser 1".into(),
            language: "ja".into(),
            web_version: "1".into(),
            time_zone: Some("Asia/Tokyo".into()),
        });
        let o = r.outline();
        assert_eq!(o.text.title, "it broke");
        assert_eq!(o.text.body, "it broke\nand then again");
        let names = |f: &[SupportFact]| f.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&o.text.facts), ["Area", "Yagra"]);
        assert_eq!(names(&o.private_facts), ["Since", "Browser"]);
        assert_eq!(o.language.as_deref(), Some("ja"));
        assert_eq!(o.group_key, None);
        assert!(!format!("{o:?}").contains(&Uuid::nil().to_string()));

        r.what = "x".repeat(MAX_WHAT_CHARS);
        assert_eq!(r.outline().text.title.len(), MAX_TITLE_CHARS);
    }

    #[test]
    fn logs_reach_back_to_an_hour_before_it_started() {
        let now = Utc::now();
        for (minutes, hours) in [(0, 1), (1, 2), (60, 2), (61, 3), (100_000, MAX_SINCE_HOURS)] {
            let r = report("x", now - chrono::Duration::minutes(minutes));
            assert_eq!(r.hours(now), hours, "{minutes} minutes ago");
        }
        assert_eq!(
            report("x", now + chrono::Duration::minutes(2)).hours(now),
            1
        );
    }

    #[test]
    fn a_report_needs_words_and_a_start_that_has_happened() {
        let now = Utc::now();
        assert!(report("it broke", now).check(now).is_ok());
        assert!(report("it broke", now + chrono::Duration::minutes(4))
            .check(now)
            .is_ok());
        for (what, since, code) in [
            (" \n", now, "invalid_what"),
            (&*"x".repeat(MAX_WHAT_CHARS + 1), now, "invalid_what"),
            (
                "it broke",
                now + chrono::Duration::minutes(6),
                "since_in_future",
            ),
        ] {
            assert_eq!(report(what, since).check(now).unwrap_err().code(), code);
        }
    }

    /// `public.json` is what a public ticket may carry, so its keys are pinned.
    #[test]
    fn the_public_summary_holds_only_the_agreed_fields() {
        let device = PublicDevice {
            vendor: Some("Acme"),
            model: None,
            sys_object_id: None,
            os_version: None,
        };
        for (device, want) in [
            (
                None,
                &["generated_at", "kind", "receipt", "yagra_version"][..],
            ),
            (
                Some(device),
                &[
                    "generated_at",
                    "kind",
                    "model",
                    "os_version",
                    "receipt",
                    "sys_object_id",
                    "vendor",
                    "yagra_version",
                ],
            ),
        ] {
            let v = serde_json::to_value(PublicSummary {
                receipt: "7K3F-9Q2M",
                kind: SupportFileKind::Problem,
                generated_at: Utc::now(),
                yagra_version: "1.0.0",
                device,
            })
            .unwrap();
            let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, want);
        }
    }

    #[tokio::test]
    async fn every_support_file_route_is_shut_to_the_wrong_caller() {
        let st = private_state();
        let operator = tests_support::token(&st, Role::Operator);
        let one = format!("{FILES}/{}", Uuid::new_v4());
        for (method, path) in [
            ("POST", FILES.to_owned()),
            ("GET", one.clone()),
            ("GET", format!("{one}/archive")),
            ("DELETE", one),
        ] {
            for (token, want) in [
                (None, StatusCode::UNAUTHORIZED),
                (Some(operator.as_str()), StatusCode::FORBIDDEN),
            ] {
                let status = tests_support::status_of(st.clone(), method, &path, token).await;
                assert_eq!(status, want, "{method} {path}");
            }
        }
    }

    const FILES: &str = "/api/v1/system/support-files";

    /// Made, looked at, downloaded and discarded, through the router. The archive carries what was
    /// entered, and the summary that may be public does not.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_support_file_is_made_downloaded_and_discarded(pool: sqlx::PgPool) {
        use std::io::Read;

        let st = tests_support::live_state(pool).await;
        let token = tests_support::token(&st, Role::Admin);
        let body = serde_json::json!({
            "kind": "problem",
            "area": "values",
            "what": "the graphs went blank",
            "since": Utc::now() - chrono::Duration::hours(1),
        });
        let (status, made) = tests_support::send(&st, "POST", FILES, &token, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{made}");
        let one = format!("{FILES}/{}", made["id"].as_str().unwrap());

        let mut seen = serde_json::Value::Null;
        for _ in 0..600 {
            let (status, v) = tests_support::send(&st, "GET", &one, &token, None).await;
            assert_eq!(status, StatusCode::OK);
            seen = v;
            if seen["state"] != "making" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(seen["state"], "ready", "{seen}");
        let listed: Vec<&str> = seen["contents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert_eq!(listed[..2], ["report.json", "public.json"]);
        assert!(listed.contains(&"alerts/history.json"), "{listed:?}");

        let res = router(st.clone())
            .oneshot(
                Request::builder()
                    .uri(format!("{one}/archive"))
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[CACHE_CONTROL], "no-store");
        let gz = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(&gz[..])
            .read_to_end(&mut tar)
            .unwrap();
        let text = String::from_utf8_lossy(&tar);
        assert_eq!(text.matches("the graphs went blank").count(), 1);
        assert!(text.contains(made["receipt"].as_str().unwrap()));

        for want in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
            let (status, _) = tests_support::send(&st, "DELETE", &one, &token, None).await;
            assert_eq!(status, want);
        }
    }
}
