// SPDX-License-Identifier: AGPL-3.0-only
//! Notification channels and the routing rules that pick which alerts reach them.
//!
//! `ManageSystem` throughout, reads included (ADR-057): a channel holds a sealed credential and a rule
//! decides who gets woken up.
//!
//! **The URL validation here is a security boundary, not a typo check.** Core holds the database
//! and the KEK, and it is core that makes the outbound request on every alert. So a `ManageConfig`
//! user must not be able to aim a channel at `http://169.254.169.254/…` and have core fetch cloud
//! metadata for them ([`validate_webhook_url`]), nor point a *sealed vendor credential* at a server
//! of their choosing ([`validate_vendor_url`], exact-host allowlist). The delivery path re-checks
//! resolved addresses as well — defence in depth, since DNS can change between the two.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, RequireManageSystem};
use super::util::{CreatedId, EnabledBody};
use super::ApiState;
use crate::alerts::notifications::{ChannelConfig, ChannelKind};
use crate::alerts::notify_render::ChannelTemplate;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yagra_common::{is_ssrf_blocked, NotifyEvent, PreviewSample, Severity};

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_notification_channels,
    create_notification_channel,
    set_notification_channel_enabled,
    delete_notification_channel,
    set_notification_template,
    test_notification_channel,
    preview_notification_template,
    list_template_variables,
    get_builtin_template,
    list_routing_rules,
    list_node_tags,
    register_node_tag,
    list_registered_tags,
    rename_node_tag,
    delete_node_tag,
    get_notification_default_route,
    create_routing_rule,
    set_routing_rule_enabled,
    set_routing_rule_order,
    preview_routing_rule,
    update_routing_rule,
    delete_routing_rule,
    get_routing_catch_all,
    set_routing_catch_all,
    get_routing_coverage,
    list_notification_deliveries
))]
pub(super) struct Doc;

/// The notification routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/notification-channels",
            get(list_notification_channels).post(create_notification_channel),
        )
        // Both static siblings of `:id` below; the router prefers a literal segment, the same way
        // `/meraki/orgs/discover` sits beside `/meraki/orgs/:id`.
        .route(
            "/api/v1/notification-channels/preview",
            post(preview_notification_template),
        )
        .route(
            "/api/v1/notification-channels/template-variables",
            get(list_template_variables),
        )
        .route(
            "/api/v1/notification-channels/builtin-template",
            get(get_builtin_template),
        )
        .route(
            "/api/v1/notification-deliveries",
            get(list_notification_deliveries),
        )
        .route(
            "/api/v1/notification-default-route",
            get(get_notification_default_route),
        )
        .route(
            "/api/v1/notification-channels/:id",
            put(set_notification_channel_enabled).delete(delete_notification_channel),
        )
        // No matching GET: a channel's template comes back on the list, so the editor opens with
        // no extra round trip and the ledger gains no read that MCP would then have to answer for.
        .route(
            "/api/v1/notification-channels/:id/template",
            put(set_notification_template),
        )
        .route(
            "/api/v1/notification-channels/:id/test",
            post(test_notification_channel),
        )
        .route(
            "/api/v1/routing-rules",
            get(list_routing_rules).post(create_routing_rule),
        )
        .route(
            "/api/v1/node-tags",
            get(list_node_tags).post(register_node_tag),
        )
        .route("/api/v1/registered-tags", get(list_registered_tags))
        .route("/api/v1/node-tags/rename", post(rename_node_tag))
        .route("/api/v1/node-tags/delete", post(delete_node_tag))
        // Registered beside `/:id`, which matchit lets a fixed segment win over.
        .route("/api/v1/routing-rules/order", put(set_routing_rule_order))
        .route("/api/v1/routing-rules/preview", get(preview_routing_rule))
        .route(
            "/api/v1/routing-rules/:id",
            put(set_routing_rule_enabled).delete(delete_routing_rule),
        )
        // Beside `/:id` the way a channel's `/template` is: `PUT /:id` already means "switch it on
        // or off" to every API client, so the edit gets its own path rather than a second meaning.
        .route(
            "/api/v1/routing-rules/:id/definition",
            put(update_routing_rule),
        )
        .route(
            "/api/v1/routing-catch-all",
            get(get_routing_catch_all).put(set_routing_catch_all),
        )
        .route("/api/v1/routing-coverage", get(get_routing_coverage))
}

/// Exact-host allowlists for the fixed-vendor channels.
///
/// Exact match, never suffix match: suffix matching is how allowlist bypasses happen, because
/// `events.pagerduty.com.attacker.io` ends with nothing the naive check looks for but resolves
/// wherever the attacker likes.
const PAGERDUTY_HOSTS: &[&str] = &["events.pagerduty.com", "events.eu.pagerduty.com"];
const JSM_HOSTS: &[&str] = &[
    "api.atlassian.com",
    "api.opsgenie.com",
    "api.eu.opsgenie.com",
];

/// Validate a fixed-vendor API URL: https only, host exactly in that vendor's allowlist.
///
/// Stricter than the generic webhook check because the credential is sealed and sent on every
/// alert: without the allowlist, a `ManageConfig` user could point a PagerDuty routing key at a
/// server they control and harvest it.
fn validate_vendor_url(url: &str, allowed_hosts: &[&str]) -> Result<(), &'static str> {
    let url = url.trim();
    if url.is_empty() {
        return Err("API URL required");
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| "API URL is not a valid URL")?;
    if parsed.scheme() != "https" {
        return Err("API URL must be https");
    }
    let Some(host) = parsed.host_str() else {
        return Err("API URL must have a host");
    };
    if !allowed_hosts.contains(&host) {
        return Err("API URL host is not an allowed vendor endpoint");
    }
    Ok(())
}

/// Validate a notification-webhook URL at the API edge (SSRF).
///
/// Private ranges are deliberately *allowed* — an internal collector is a legitimate webhook target.
/// What is refused is the escalation surface: loopback, link-local (which is where cloud metadata
/// lives), multicast and unspecified. `host_ip` unwraps the IPv6 bracket form, so `[::ffff:169.254.
/// 169.254]` is caught too.
fn validate_webhook_url(url: &str) -> Result<(), &'static str> {
    let url = url.trim();
    if url.is_empty() {
        return Err("webhook url required");
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| "webhook url is not a valid URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("webhook url scheme must be http or https");
    }
    let Some(host) = parsed.host_str() else {
        return Err("webhook url must have a host");
    };
    if let Some(ip) = yagra_common::host_ip(host) {
        if is_ssrf_blocked(ip) {
            return Err("webhook url target is not allowed (loopback / link-local / metadata)");
        }
    }
    Ok(())
}

/// Validate a channel's connection config at the API edge.
///
/// Exhaustive on purpose. A `_ =>` arm here fails **open**: a fifth channel kind would be accepted
/// unvalidated, and the first delivery attempt would be the first check the operator ever gets.
/// Every arm has to say what it accepts, even when the answer is "anything".
fn validate_channel_config(c: &ChannelConfig) -> Result<(), &'static str> {
    match c {
        ChannelConfig::Webhook { url } => validate_webhook_url(url),
        ChannelConfig::Email { host, from, to, .. } => {
            if host.trim().is_empty() || from.trim().is_empty() || to.trim().is_empty() {
                return Err("email host/from/to required");
            }
            // No host allow-list, unlike PagerDuty and JSM below: an SMTP relay is site-local by
            // nature, so there is no vendor endpoint to pin it to.
            Ok(())
        }
        ChannelConfig::PagerDuty {
            routing_key,
            api_url,
        } => {
            if routing_key.trim().is_empty() {
                return Err("PagerDuty routing key required");
            }
            match api_url.as_deref() {
                None => Ok(()),
                Some(url) => validate_vendor_url(url, PAGERDUTY_HOSTS),
            }
        }
        ChannelConfig::Jsm { api_url, api_key } => {
            if api_key.trim().is_empty() {
                return Err("JSM API key required");
            }
            validate_vendor_url(api_url, JSM_HOSTS)
        }
    }
}

/// The severities a rule or a coverage query may name, as a sentence (`info, warning, critical or
/// unreachable`), built from `Severity::ALL` so a new one cannot be left out of the error text.
pub(crate) fn severity_tokens() -> String {
    super::util::token_list(Severity::ALL.iter().map(Severity::as_str))
}

/// Parse a routing rule's optional severity (absent = any). `Err` ⇒ unknown token.
///
/// A rule takes its severity and every one above it (ADR-277 Inc.2), so `info` takes every alert —
/// the same as naming none — and is stored as none (decision 13): one spelling for "every alert",
/// and the editor, which no longer offers Info, can show the rule as it is.
fn parse_severity_opt(s: Option<&str>) -> Result<Option<Severity>, ()> {
    match s {
        None => Ok(None),
        // Operator input: an unrecognised value is a rejection, never a silent default — a routing
        // rule that quietly matched a different severity than the one typed is a missed page.
        Some(raw) => match Severity::from_token(raw) {
            Some(Severity::Info) => Ok(None),
            Some(s) => Ok(Some(s)),
            None => Err(()),
        },
    }
}

#[utoipa::path(
    get, path = "/api/v1/notification-channels", tag = "notifications",
    responses(
        (status = 200, description = "Every channel, without its sealed connection config", body = Vec<crate::alerts::notifications::ChannelSummary>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_notification_channels(
    _guard: RequireManageSystem,
    admin: Admin,
) -> ApiResult<Json<Vec<crate::alerts::notifications::ChannelSummary>>> {
    let list = admin.notifications.list_channels().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list notification channels",
            "failed to list notification channels",
        )
    })?;
    Ok(Json(list))
}

/// Create-channel body: a name plus the (secret-bearing) connection config, tagged by `kind`.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CreateChannel {
    name: String,
    config: ChannelConfig,
}

#[utoipa::path(
    post, path = "/api/v1/notification-channels", tag = "notifications",
    request_body = CreateChannel,
    responses(
        (status = 201, description = "Channel created", body = CreatedId),
        (status = 400, description = "Empty name, or a connection config whose URL fails the SSRF / vendor-allowlist check", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn create_notification_channel(
    _guard: RequireManageSystem,
    admin: Admin,
    Json(body): Json<CreateChannel>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_channel",
            "name must not be empty",
        ));
    }
    validate_channel_config(&body.config)
        .map_err(|msg| ApiError::bad_request("invalid_channel", msg))?;
    let id = admin
        .notifications
        .create_channel(name, &body.config)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create notification channel",
                "failed to create notification channel",
            )
        })?;
    Ok((StatusCode::CREATED, Json(CreatedId { id })))
}

#[utoipa::path(
    put, path = "/api/v1/notification-channels/{id}", tag = "notifications",
    params(("id" = Uuid, Path, description = "Channel id")),
    request_body = EnabledBody,
    responses(
        (status = 204, description = "Channel enabled or disabled"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such channel", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_notification_channel_enabled(
    _guard: RequireManageSystem,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<EnabledBody>,
) -> ApiResult<StatusCode> {
    match admin
        .notifications
        .set_channel_enabled(id, body.enabled)
        .await
    {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "channel_not_found",
            format!("no channel {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "update notification channel",
            "failed to update notification channel",
        )),
    }
}

#[utoipa::path(
    delete, path = "/api/v1/notification-channels/{id}", tag = "notifications",
    params(("id" = Uuid, Path, description = "Channel id")),
    responses(
        (status = 204, description = "Channel deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such channel", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_notification_channel(
    _guard: RequireManageSystem,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    match admin.notifications.delete_channel(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "channel_not_found",
            format!("no channel {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "delete notification channel",
            "failed to delete notification channel",
        )),
    }
}

/// A channel's notification-template override. Both fields are replaced together; `null` or blank
/// on a field restores Yagra's built-in wording for it.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct TemplateBody {
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    body: Option<String>,
    /// Whether line breaks and indentation around the tags are layout rather than text (ADR-199):
    /// the indentation at the start of each line is not sent, a line holding only `{% … %}` tags
    /// or `{# … #}` comments is not sent, and in the subject no line break is sent. Absent means
    /// `false`, which sends every character as written.
    #[serde(default)]
    free_layout: bool,
}

impl TemplateBody {
    // Blank collapses to "built-in". An empty string is a template that renders to nothing, which
    // is a subject line an operator could set by clearing the field and then wonder where their
    // notifications went; the database column keeps NULL as the only "no override" value.
    fn into_template(self) -> ChannelTemplate {
        fn meaningful(s: Option<String>) -> Option<String> {
            s.filter(|s| !s.trim().is_empty())
        }
        let subject = meaningful(self.subject);
        let body = meaningful(self.body);
        ChannelTemplate {
            // Nothing to lay out is the built-in, and the built-in has one spelling.
            free_layout: self.free_layout && (subject.is_some() || body.is_some()),
            subject,
            body,
        }
    }
}

/// Replace a channel's notification template.
///
/// A template that does not compile is rejected here rather than at delivery time — the operator is
/// still looking at the field. The renderer additionally falls back to the built-in format if a
/// stored template fails while an alert is being sent, so a broken template can never swallow a
/// notification.
#[utoipa::path(
    put, path = "/api/v1/notification-channels/{id}/template", tag = "notifications",
    params(("id" = Uuid, Path, description = "Channel id")),
    request_body = TemplateBody,
    responses(
        (status = 204, description = "Template saved (or cleared, restoring the built-in wording)"),
        (status = 400, description = "The template does not compile, or is longer than the accepted maximum", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such channel", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_notification_template(
    _guard: RequireManageSystem,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<TemplateBody>,
) -> ApiResult<StatusCode> {
    let template = body.into_template();
    check_template_size(&template)?;
    crate::alerts::notify_render::validate(&template).map_err(|e| {
        ApiError::bad_request(
            "invalid_template",
            format!("{} template: {}", e.field.as_str(), e.message),
        )
    })?;
    match admin
        .notifications
        .set_channel_template(id, &template)
        .await
    {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "channel_not_found",
            format!("no channel {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "update notification template",
            "failed to update notification template",
        )),
    }
}

/// What a test send did (ADR-192). A failure is reported **in the 200 response**, as the template
/// preview does: the request worked, and what it found out is that the channel does not.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(super) struct ChannelTestResult {
    /// Whether the channel accepted the test notification.
    delivered: bool,
    /// Whether the incident the test opened was closed again. `null` for a channel kind with no
    /// incident (webhook, email), and when the delivery itself failed.
    closed: Option<bool>,
    /// The first failure, as the channel reported it. Never contains the channel's URL.
    error: Option<String>,
}

/// Send one test notification through a channel, now (ADR-192).
///
/// The template preview's sample alert, rendered with this channel's template, with `[TEST] ` at
/// the start of the subject. A webhook or PagerDuty body also carries `"test": true`; a JSM or
/// email body, which is text, starts with a line saying it is a test. Sent once, with no retry,
/// and recorded in the delivery log like any other delivery.
/// A PagerDuty or JSM channel then closes the incident it opened, so the on-call is notified once
/// and nothing is left open. Works on a disabled channel, so one can be checked before it is
/// switched on.
#[utoipa::path(
    post, path = "/api/v1/notification-channels/{id}/test", tag = "notifications",
    params(("id" = Uuid, Path, description = "Channel id")),
    responses(
        (status = 200, description = "The test was attempted; whether the channel accepted it is in the body", body = ChannelTestResult),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such channel", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn test_notification_channel(
    _guard: RequireManageSystem,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ChannelTestResult>> {
    let open = admin
        .notifications
        .open_channel(id)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "open notification channel",
                "failed to read notification channel",
            )
        })?
        .ok_or_else(|| ApiError::not_found("channel_not_found", format!("no channel {id}")))?;
    let kind = open.config.kind();
    let Some(channel) = crate::alerts::notify::build_channel(&open.config) else {
        // Only an email channel can fail to build: its stored addresses did not parse. The same
        // channel is silently skipped by the routing snapshot, which is worth saying here.
        return Ok(Json(ChannelTestResult {
            delivered: false,
            closed: None,
            error: Some("the stored SMTP host or addresses could not be parsed".to_owned()),
        }));
    };
    let webui_url = admin.repo.get_webui_url().await;
    let notification =
        crate::alerts::notify::test_notification(kind, &open.template, webui_url.as_deref());
    let started_at = chrono::Utc::now();
    let started = std::time::Instant::now();
    // Spawned, then awaited: a PagerDuty or JSM test opens a real incident and closes it seconds
    // later. Run inside this request's future, a closed tab or a dropped connection in that pause
    // would cancel the close and leave the incident paging the on-call. A spawned task finishes
    // whether or not anyone is still waiting for the answer.
    let outcome = tokio::spawn(async move {
        crate::alerts::notify::send_test(
            channel.as_ref(),
            &notification,
            crate::alerts::notify::test_close_delay(kind),
        )
        .await
    })
    .await
    .map_err(|e| {
        ApiError::from_internal(
            &e,
            "notification channel test task",
            "the test send stopped unexpectedly",
        )
    })?;
    tracing::info!(
        channel = %id,
        delivered = outcome.delivered,
        closed = ?outcome.closed,
        "notification channel test sent"
    );
    // Written here rather than through the notifier's queue: a test is one operator action, and
    // the row should be on the delivery log by the time the dialog shows the result (ADR-195).
    let records = test_records(&open, &outcome, started_at, started);
    if let Err(e) = admin.deliveries.insert(&records).await {
        tracing::warn!(error = %e, channel = %id, "recording the test send in the delivery log failed");
    }
    Ok(Json(ChannelTestResult {
        delivered: outcome.delivered,
        closed: outcome.closed,
        error: outcome.error,
    }))
}

/// The delivery-log rows for one test send: the send, and the close that followed it on a
/// PagerDuty or JSM channel. The subject is `test` - the sample alert names no real node.
fn test_records(
    open: &crate::alerts::notifications::OpenChannel,
    outcome: &crate::alerts::notify::TestDelivery,
    at: chrono::DateTime<chrono::Utc>,
    started: std::time::Instant,
) -> Vec<crate::alerts::notification_log::DeliveryRecord> {
    use crate::alerts::notification_log::{DeliveryEvent, DeliveryRecord, DeliveryRoute};
    let destination = crate::alerts::notify::destination_of(&open.config);
    let row = |event, attempt: &yagra_alert::Attempt, at| DeliveryRecord {
        at,
        channel_id: Some(open.id),
        channel_kind: Some(open.config.kind()),
        channel_name: Some(open.name.clone()),
        destination: destination.clone(),
        route: DeliveryRoute::Test,
        route_rules: Vec::new(),
        event,
        subject: "test".to_owned(),
        check_id: None,
        node_id: None,
        subject_name: None,
        severity: None,
        delivered: attempt.failure.is_none(),
        retry_id: None,
        kept: false,
        duration: attempt.duration,
        attempts: vec![attempt.clone()],
    };
    let mut out = vec![row(DeliveryEvent::Test, &outcome.send, at)];
    if let Some(close) = &outcome.close {
        // The close happened after the send and the pause; its own start is the elapsed time
        // minus its own duration.
        let since_start = started.elapsed().saturating_sub(close.duration);
        let close_at = at + chrono::Duration::from_std(since_start).unwrap_or_default();
        out.push(row(DeliveryEvent::TestClose, close, close_at));
    }
    out
}

/// A page of the notification delivery log, newest first, with the filters the delivery-log table
/// offers.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct DeliveryQuery {
    /// Max rows (1–500, default 100).
    limit: Option<i64>,
    /// Keyset cursor, first half: the last row's `at`, as an RFC 3339 timestamp. Send with
    /// `before_id`.
    before: Option<String>,
    /// Keyset cursor, second half: the same row's `id`.
    before_id: Option<i64>,
    /// Only deliveries at or after this RFC 3339 timestamp.
    since: Option<String>,
    /// Only deliveries at or before this RFC 3339 timestamp.
    until: Option<String>,
    /// Comma-separated channel ids, and/or `default` for the environment default route. Empty or
    /// absent means every channel.
    channel: Option<String>,
    /// Comma-separated results (`delivered`, `failed`, `retrying`, `withdrawn`); empty or absent
    /// means all.
    result: Option<String>,
    /// Comma-separated sides a failure happened on (`yagra`, `network`, `remote`); empty or absent
    /// means every side. A delivered row has no side, so naming any side excludes it.
    side: Option<String>,
    /// Comma-separated kinds (`fire`, `update`, `resolve`, `suppress`, `test`, `test_close`);
    /// empty or absent means every kind.
    event: Option<String>,
    /// Only deliveries about this subject, as rows store it (a node's UUID).
    subject: Option<String>,
    /// Only deliveries about this check: with `subject`, one alert's deliveries.
    check_id: Option<Uuid>,
    /// The column to order by, instead of newest first: `channel`, `route`, `subject`, `event`, `result`, `side`, `status`, `attempts`, `duration`, or `at` for time. Rows with the same
    /// value stay newest first, and rows with none come last. Page with both halves of the cursor
    /// from the last row, keeping `sort` and `dir` the same.
    sort: Option<String>,
    /// `asc` (the default) or `desc`, with `sort`.
    dir: Option<String>,
}

/// The raw, unvalidated filter fields, as either surface receives them.
#[derive(Default)]
pub(crate) struct DeliveryFilterInput<'a> {
    pub limit: Option<i64>,
    pub before: Option<&'a str>,
    pub before_id: Option<i64>,
    pub since: Option<&'a str>,
    pub until: Option<&'a str>,
    pub channel: Option<&'a str>,
    pub result: Option<&'a str>,
    pub side: Option<&'a str>,
    pub event: Option<&'a str>,
    pub subject: Option<&'a str>,
    pub check_id: Option<Uuid>,
    pub sort: Option<&'a str>,
    pub dir: Option<&'a str>,
}

/// The notification delivery log (ADR-195): one row per delivery, saying whether it
/// arrived and, when it did not, whether Yagra, the network or the receiving service failed.
///
/// A failed row carries the status the receiving service answered with and the start of its
/// answer, with the channel's URL, host and key replaced by `<redacted>`.
#[utoipa::path(
    get, path = "/api/v1/notification-deliveries", tag = "notifications",
    params(DeliveryQuery),
    responses(
        (status = 200, description = "One page of deliveries, newest first unless `sort` names a column", body = Vec<crate::alerts::notification_log::DeliveryRow>),
        (status = 400, description = "A cursor or range bound is not RFC 3339, the cursor is half a pair or, with `sort`, names a row that is gone, a filter, `sort` or `dir` names a value that is not listed, or `dir` came without `sort`", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode) and keeps no delivery log", body = super::error::ErrorBody),
    ),
)]
// No `Admin` extractor, for the reason `list_audit` gives: the filter is validated first, so a
// malformed request answers 400 on a deployment that keeps no log. `delivery_page` resolves the
// write side itself, after the parse.
async fn list_notification_deliveries(
    _guard: RequireManageSystem,
    Query(q): Query<DeliveryQuery>,
    State(st): State<ApiState>,
) -> ApiResult<Json<Vec<crate::alerts::notification_log::DeliveryRow>>> {
    Ok(Json(
        delivery_page(
            &st,
            DeliveryFilterInput {
                limit: q.limit,
                before: q.before.as_deref(),
                before_id: q.before_id,
                since: q.since.as_deref(),
                until: q.until.as_deref(),
                channel: q.channel.as_deref(),
                result: q.result.as_deref(),
                side: q.side.as_deref(),
                event: q.event.as_deref(),
                subject: q.subject.as_deref(),
                check_id: q.check_id,
                sort: q.sort.as_deref(),
                dir: q.dir.as_deref(),
            },
        )
        .await?,
    ))
}

/// One entry of the `channel` filter.
enum ChannelPick {
    Id(Uuid),
    DefaultRoute,
}

/// A page of the delivery log - shared by `GET /api/v1/notification-deliveries` and the MCP
/// `get_notification_deliveries` tool, so the two cannot validate differently.
pub(crate) async fn delivery_page(
    st: &ApiState,
    input: DeliveryFilterInput<'_>,
) -> Result<Vec<crate::alerts::notification_log::DeliveryRow>, ApiError> {
    use super::util::ts_param as ts;
    use crate::alerts::notification_log::{
        DeliveryEvent, DeliveryFilter, DeliveryResult, DeliverySide, DeliverySort, DEFAULT_LIMIT,
    };
    use yagra_base::stored_enum::{filter_token_list, parse_filter_token};

    let before = super::util::keyset_cursor(input.before, input.before_id, "before")?;
    let picks = super::util::parse_set(
        "channel",
        input.channel,
        "channel ids or `default`",
        |t| match t {
            "default" => Some(ChannelPick::DefaultRoute),
            _ => Uuid::parse_str(t).ok().map(ChannelPick::Id),
        },
    )?;
    let mut channels = Vec::new();
    let mut default_route = false;
    for p in picks {
        match p {
            ChannelPick::Id(id) => channels.push(id),
            ChannelPick::DefaultRoute => default_route = true,
        }
    }
    let filter = DeliveryFilter {
        before,
        since: ts(input.since, "since", "invalid_filter")?,
        until: ts(input.until, "until", "invalid_filter")?,
        channels,
        default_route,
        results: super::util::parse_set(
            "result",
            input.result,
            &filter_token_list(
                DeliveryResult::ALL,
                DeliveryResult::Unknown,
                DeliveryResult::as_str,
            ),
            |t| {
                parse_filter_token(
                    DeliveryResult::ALL,
                    DeliveryResult::Unknown,
                    DeliveryResult::as_str,
                    t,
                )
            },
        )?,
        sides: super::util::parse_set(
            "side",
            input.side,
            &filter_token_list(
                DeliverySide::ALL,
                DeliverySide::Unknown,
                DeliverySide::as_str,
            ),
            |t| {
                parse_filter_token(
                    DeliverySide::ALL,
                    DeliverySide::Unknown,
                    DeliverySide::as_str,
                    t,
                )
            },
        )?,
        events: super::util::parse_set(
            "event",
            input.event,
            &filter_token_list(
                DeliveryEvent::ALL,
                DeliveryEvent::Unknown,
                DeliveryEvent::as_str,
            ),
            |t| {
                parse_filter_token(
                    DeliveryEvent::ALL,
                    DeliveryEvent::Unknown,
                    DeliveryEvent::as_str,
                    t,
                )
            },
        )?,
        // An empty `subject` is no filter, as every other set here is.
        subject: input
            .subject
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        check_id: input.check_id,
        order: super::util::page_order(
            input.sort,
            input.dir,
            (input.before.is_some(), input.before_id.is_some()),
            DeliverySort::TOKENS,
            DeliverySort::from_token,
        )?,
        limit: input.limit.unwrap_or(DEFAULT_LIMIT),
    };
    // Availability after the parse - see `list_notification_deliveries`.
    let Some(admin) = st.admin.as_ref() else {
        return Err(ApiError::admin_unavailable());
    };
    admin.deliveries.list(&filter).await.map_err(|e| {
        super::util::page_error(
            &e,
            "list notification deliveries",
            "failed to list the notification delivery log",
        )
    })
}

/// Longest template *source* accepted, per field. Matches the table CHECKs in migration 0063, and
/// is deliberately looser than the cap on rendered output — a template can reasonably be longer
/// than what it produces.
const MAX_SUBJECT_SOURCE: usize = 4000;
const MAX_BODY_SOURCE: usize = 64_000;

/// Reject an over-long template at the edge, so the table CHECK is never what the operator sees.
fn check_template_size(template: &ChannelTemplate) -> Result<(), ApiError> {
    for (label, source, cap) in [
        ("subject", template.subject.as_deref(), MAX_SUBJECT_SOURCE),
        ("body", template.body.as_deref(), MAX_BODY_SOURCE),
    ] {
        if source.is_some_and(|s| s.chars().count() > cap) {
            return Err(ApiError::bad_request(
                "invalid_template",
                format!("{label} template is longer than the {cap}-character maximum"),
            ));
        }
    }
    Ok(())
}

/// A template to render against a representative alert.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct PreviewRequest {
    /// The channel kind the template is for. Decides whether the body has to be valid JSON.
    kind: ChannelKind,
    /// Which point in an alert's life to render: `fire`, `resolve`, `suppress`, or `update`.
    #[serde(default = "default_event")]
    event: NotifyEvent,
    /// Which representative alert to render against: `threshold` (a port over its threshold, every
    /// optional variable present — the default) or `liveness` (a node that stopped answering, with
    /// no metric, value, threshold, direction or port).
    #[serde(default)]
    sample: PreviewSample,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    body: Option<String>,
    /// As on the saved template: line breaks and indentation around the tags are layout.
    #[serde(default)]
    free_layout: bool,
}

fn default_event() -> NotifyEvent {
    NotifyEvent::Fire
}

/// What the template produces, or what stopped it.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(super) struct PreviewResult {
    /// The rendered subject. Yagra's built-in wording when the subject is not overridden, or when
    /// rendering it failed — which is exactly what would be sent.
    subject: String,
    /// The rendered body, under the same rule.
    body: String,
    /// One entry per field that could not be rendered and fell back. Empty on success.
    problems: Vec<PreviewProblem>,
    /// Whether the rendered body parses as JSON. `null` when this channel kind sends the body as
    /// plain text, where the question does not apply.
    #[serde(skip_serializing_if = "Option::is_none")]
    json_valid: Option<bool>,
}

/// One field that could not be used.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(super) struct PreviewProblem {
    /// `subject` or `body`.
    field: String,
    /// `compile`, `render`, `too_large`, or `not_json`.
    reason: String,
    /// The engine's message, including the offending line where it knows it.
    message: String,
}

/// Render a template against a representative alert, without saving anything.
///
/// A template is code that first runs during an outage, so being able to see its output while
/// writing it is part of the feature rather than a convenience. Takes no channel id, so a template
/// can be checked before the channel it belongs to exists.
///
/// Problems come back **in the 200 response**, not as a 400: they are notes about the text being
/// typed, and a failed request would render as "the preview is broken" instead.
#[utoipa::path(
    post, path = "/api/v1/notification-channels/preview", tag = "notifications",
    request_body = PreviewRequest,
    responses(
        (status = 200, description = "What this template would send; a template that cannot be used is reported in-band alongside the built-in text that would go instead", body = PreviewResult),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
    ),
)]
async fn preview_notification_template(
    _guard: RequireManageSystem,
    State(st): State<ApiState>,
    Json(req): Json<PreviewRequest>,
) -> Json<PreviewResult> {
    // The address this deployment links to, so the preview shows the link a real alert would
    // carry - or none, when none is set (ADR-260). Skeleton mode has no settings and links nowhere.
    let webui_url = match st.admin.as_ref() {
        Some(admin) => admin.repo.get_webui_url().await,
        None => None,
    };
    let needs_json = crate::alerts::notify_render::body_must_be_json(req.kind);
    // The same sample alert, the same context builder and the same built-in wording the delivery
    // path uses — a preview that agreed only with a second copy of the rules would be worthless.
    let (alert, resolved) = crate::alerts::notify_facts::preview_sample(req.sample);
    let mut facts = crate::alerts::notify_facts::context_for(&alert, req.event, &resolved);
    facts.if_name = crate::alerts::notify_facts::preview_port_name(req.sample);
    crate::alerts::notify_facts::with_links(&mut facts, &alert, webui_url.as_deref());
    let builtin = crate::alerts::builtin_for_kind(req.kind, &alert, req.event, Some(&facts));
    let template = TemplateBody {
        subject: req.subject,
        body: req.body,
        free_layout: req.free_layout,
    }
    .into_template();
    let rendered = crate::alerts::notify_render::render_with_fallback(
        Some(&template),
        &facts,
        needs_json,
        &builtin.summary,
        &builtin.payload,
    );
    Json(PreviewResult {
        json_valid: needs_json
            .then(|| serde_json::from_str::<serde_json::Value>(&rendered.body).is_ok()),
        problems: rendered
            .failures
            .iter()
            .map(|f| PreviewProblem {
                field: f.field.as_str().to_owned(),
                reason: f.kind.as_str().to_owned(),
                message: f.message.clone(),
            })
            .collect(),
        subject: rendered.subject,
        body: rendered.body,
    })
}

/// Every variable a notification template can reference.
///
/// Served rather than documented so the editor's list and the renderer's context cannot disagree —
/// they are the same list.
#[utoipa::path(
    get, path = "/api/v1/notification-channels/template-variables", tag = "notifications",
    responses(
        (status = 200, description = "The template variables, with what each one means and whether every alert carries it", body = Vec<yagra_common::TemplateVariable>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
    ),
)]
async fn list_template_variables(
    _guard: RequireManageSystem,
) -> Json<Vec<yagra_common::TemplateVariable>> {
    Json(yagra_common::TEMPLATE_VARIABLES.to_vec())
}

/// One lifecycle point's built-in subject, written as a template.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(super) struct BuiltinSubjectTemplate {
    /// `fire`, `resolve`, or `suppress`.
    event: NotifyEvent,
    /// The template that renders Yagra's built-in subject for a node alert at this point.
    subject: String,
    /// The template that renders Yagra's built-in body for a node alert at this point (ADR-197).
    /// `null` for webhook and PagerDuty, whose built-in body is the whole alert as JSON and is
    /// not a template.
    body: Option<String>,
}

/// Which channel kind's built-in subject to describe.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct BuiltinTemplateQuery {
    /// The channel kind. JSM and email name the node in their built-in subject; webhook and
    /// PagerDuty carry its id. Omitted means webhook, which is what this endpoint described before
    /// the parameter existed.
    kind: Option<ChannelKind>,
}

/// Yagra's built-in subject and body for a node alert, written as templates, once per lifecycle
/// point.
///
/// The template editor shows this text for a channel that has no template, so an operator sees
/// what is sent today and can start from it. Rendering it produces exactly the built-in subject and
/// body for that channel kind. A poller pool's and a Meraki organization's alerts have built-in
/// wording of their own, which is not described here. Webhook and PagerDuty have no body template:
/// their built-in body is the whole alert as JSON.
#[utoipa::path(
    get, path = "/api/v1/notification-channels/builtin-template", tag = "notifications",
    params(BuiltinTemplateQuery),
    responses(
        (status = 200, description = "The built-in subject and body of a node alert as templates, for `fire`, `resolve`, `suppress` and `update`", body = Vec<BuiltinSubjectTemplate>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
    ),
)]
async fn get_builtin_template(
    _guard: RequireManageSystem,
    Query(q): Query<BuiltinTemplateQuery>,
) -> Json<Vec<BuiltinSubjectTemplate>> {
    let kind = q.kind.unwrap_or(ChannelKind::Webhook);
    Json(
        NotifyEvent::ALL
            .into_iter()
            .map(|event| BuiltinSubjectTemplate {
                event,
                subject: crate::alerts::builtin_subject_template_for(kind, event).to_owned(),
                body: crate::alerts::builtin_body_template_for(kind, event),
            })
            .collect(),
    )
}

#[utoipa::path(
    get, path = "/api/v1/routing-rules", tag = "notifications",
    responses(
        (status = 200, description = "Every routing rule and the channels it fans out to", body = Vec<crate::alerts::notifications::RoutingRule>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_routing_rules(
    _guard: RequireManageSystem,
    admin: Admin,
) -> ApiResult<Json<Vec<crate::alerts::notifications::RoutingRule>>> {
    let list = admin.notifications.list_rules().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "list routing rules",
            "failed to list routing rules",
        )
    })?;
    Ok(Json(list))
}

/// The tags nodes carry, for the routing rule's tag picker (ADR-259 Inc.2).
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
pub(super) struct NodeTagsQuery {
    /// Tags whose reach to count: how many nodes carry one of them (or every one, by
    /// `reach_tag_match`). Separated by a
    /// newline (`%0A`), which no tag can contain — a tag refuses control characters, while a comma
    /// is legal inside one. Absent = no reach in the reply.
    reach: Option<String>,
    /// Folders whose reach to count with `reach`: a node inside one of them, at any depth, counts
    /// too (ADR-262). Comma-separated ids; one that does not parse is ignored.
    reach_groups: Option<String>,
    /// How `reach` and `reach_groups` combine when both are given: `or` (the default) or `and`
    /// (ADR-262 decision 10), the way a rule or an exception naming them would.
    reach_join: Option<crate::alerts::applies_to::Join>,
    /// How the `reach` tags combine among themselves: `any` (the default) or `all` (ADR-267), the
    /// way a rule or an exception naming them would.
    reach_tag_match: Option<crate::alerts::applies_to::TagMatch>,
}

/// One tag some node carries, and on how many nodes.
#[derive(Debug, Default, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub(crate) struct NodeTag {
    /// The tag as nodes carry it, case included.
    tag: String,
    /// How many nodes carry it among their effective labels (their own plus their folders',
    /// minus the ones they refuse). `0` for a tag only a rule, an exception or a refusal names.
    nodes: u64,
    /// How many nodes carry it among their own labels (ADR-263).
    own: u64,
    /// How many folders carry it, handing it to everything beneath them.
    folders: u64,
    /// How many nodes and folders refuse to inherit it.
    refusals: u64,
    /// How many notification routing rules name it.
    rules: u64,
    /// How many alert-grouping exceptions name it.
    exceptions: u64,
    /// An Admin registered it by name (ADR-263 Inc.2). A registered tag nothing carries is listed
    /// with every count at zero.
    registered: bool,
}

/// The tags in use on this deployment's nodes (ADR-259 Inc.2).
#[derive(Debug, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub(crate) struct NodeTags {
    /// Every tag named anywhere — carried by a node or a folder, refused, named by a routing rule
    /// or a grouping exception, or registered by name (ADR-263 Inc.2) — most-carried first, then
    /// by name (ADR-263). A tag no node carries has `nodes` 0 and sorts last.
    tags: Vec<NodeTag>,
    /// How many nodes a setting naming the `reach` tags and the `reach_groups` folders, joined by
    /// `reach_join`, reaches, each node counted once. Absent when the request named neither.
    #[serde(skip_serializing_if = "Option::is_none")]
    reach: Option<u64>,
    /// How the two lists overlap, whatever the join. Present only when the request named both
    /// folders and tags.
    #[serde(skip_serializing_if = "Option::is_none")]
    reach_parts: Option<ReachParts>,
    /// The zones the reached nodes keep time in, so a rule's hours can be read as they will be
    /// applied (ADR-262 decision 11): each node's nearest folder that sets a zone, else the
    /// deployment's default zone. Most nodes first, then by name. Absent when the request named
    /// neither tags nor folders.
    #[serde(skip_serializing_if = "Option::is_none")]
    reach_zones: Option<Vec<ReachZone>>,
}

/// One zone some reached nodes keep time in (ADR-262 decision 11).
#[derive(Debug, Clone, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub(crate) struct ReachZone {
    /// The IANA zone name.
    zone: String,
    /// How many of the reached nodes keep time in it.
    nodes: u64,
    /// `true` when these nodes have no folder that sets a zone and fall back to the deployment's
    /// default.
    default: bool,
}

/// How a pick of folders and a pick of tags overlap (ADR-262 decision 10).
#[derive(Debug, Default, Clone, Copy, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub(crate) struct ReachParts {
    /// Nodes inside one of the folders.
    by_folder: u64,
    /// Nodes carrying one of the tags.
    by_tag: u64,
    /// Nodes that are both.
    both: u64,
}

/// Who a reach question asks about: tags a node may carry, and folders it may sit in (already
/// expanded to every folder beneath them).
#[derive(Default)]
struct Reach {
    tags: Vec<String>,
    /// `None` when the question named no folder.
    folders: Option<std::collections::HashSet<Uuid>>,
    join: crate::alerts::applies_to::Join,
    tag_match: crate::alerts::applies_to::TagMatch,
    /// Each folder's zone: its own or its nearest ancestor's.
    zones: std::collections::HashMap<Uuid, String>,
    /// The zone a node with no zoned folder keeps time in.
    default_zone: String,
}

/// The zone a node in `group` keeps time in, and whether it is the default (ADR-262 decision 11).
fn zone_of(reach: &Reach, group: Option<Uuid>) -> (String, bool) {
    group.and_then(|g| reach.zones.get(&g)).map_or_else(
        || (reach.default_zone.clone(), true),
        |z| (z.clone(), false),
    )
}

/// Count the effective tags over every node, and the reach of `reach`. Pure, so the counting is
/// tested without a database.
fn count_node_tags(
    rows: &[yagra_base::repo::NodeLabelRow],
    resolver: &crate::inventory::tagres::TagResolver,
    reach: Option<&Reach>,
) -> NodeTags {
    let mut counts: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut reached = 0u64;
    let mut parts = ReachParts::default();
    let mut zones: std::collections::HashMap<(String, bool), u64> =
        std::collections::HashMap::new();
    for row in rows {
        let tags = resolver.effective_parts(row.group_id, &row.tags, &row.tags_excluded);
        if let Some(want) = reach {
            let by_folder = want
                .folders
                .as_ref()
                .map(|set| row.group_id.is_some_and(|g| set.contains(&g)));
            let by_tag = (!want.tags.is_empty())
                .then(|| crate::alerts::applies_to::carries(&tags, &want.tags, want.tag_match));
            if crate::alerts::applies_to::joined(by_folder, by_tag, want.join) {
                reached += 1;
                *zones.entry(zone_of(want, row.group_id)).or_default() += 1;
            }
            let (f, t) = (by_folder == Some(true), by_tag == Some(true));
            parts.by_folder += u64::from(f);
            parts.by_tag += u64::from(t);
            parts.both += u64::from(f && t);
        }
        for t in tags {
            *counts.entry(t).or_default() += 1;
        }
    }
    let mut tags: Vec<NodeTag> = counts
        .into_iter()
        .map(|(tag, nodes)| NodeTag {
            tag,
            nodes,
            ..NodeTag::default()
        })
        .collect();
    tags.sort_by(|a, b| b.nodes.cmp(&a.nodes).then_with(|| a.tag.cmp(&b.tag)));
    NodeTags {
        tags,
        reach: reach.map(|_| reached),
        reach_parts: reach
            .filter(|r| r.folders.is_some() && !r.tags.is_empty())
            .map(|_| parts),
        reach_zones: reach.map(|_| {
            let mut list: Vec<ReachZone> = zones
                .into_iter()
                .map(|((zone, default), nodes)| ReachZone {
                    zone,
                    nodes,
                    default,
                })
                .collect();
            list.sort_by(|a, b| b.nodes.cmp(&a.nodes).then_with(|| a.zone.cmp(&b.zone)));
            list
        }),
    }
}

/// The `reach` parameter split into tags: trimmed, blanks dropped.
fn reach_tags(raw: &str) -> Vec<String> {
    raw.split('\n')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The tags in use or registered, with how many nodes carry each, so a routing rule can name a
/// tag that exists rather than one typed from memory (ADR-259 Inc.2, ADR-263 Inc.2). Counted over every node's effective
/// labels, the same set a rule is matched against. `reach` (tags, combined by `reach_tag_match`)
/// and `reach_groups` (folders), joined by `reach_join`, add how many nodes such a setting reaches,
/// split by part, and the zones those nodes keep time in.
#[utoipa::path(
    get, path = "/api/v1/node-tags", tag = "notifications",
    params(NodeTagsQuery),
    responses(
        (status = 200, description = "Tags in use or registered, most-carried first", body = NodeTags),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_node_tags(
    _guard: RequireManageSystem,
    admin: Admin,
    Query(q): Query<NodeTagsQuery>,
) -> ApiResult<Json<NodeTags>> {
    Ok(Json(
        node_tags_in(
            &admin,
            q.reach.as_deref(),
            q.reach_groups.as_deref(),
            q.reach_join.unwrap_or_default(),
            q.reach_tag_match.unwrap_or_default(),
        )
        .await?,
    ))
}

/// What `GET /api/v1/node-tags` answers, shared with the MCP `get_config(kind=node_tags)`.
pub(crate) async fn node_tags_in(
    admin: &super::AdminState,
    reach: Option<&str>,
    reach_groups: Option<&str>,
    join: crate::alerts::applies_to::Join,
    tag_match: crate::alerts::applies_to::TagMatch,
) -> ApiResult<NodeTags> {
    let fail = |e: anyhow::Error| {
        ApiError::from_internal(e.as_ref(), "list node tags", "failed to list node tags")
    };
    let rows = admin.repo.label_rows().await.map_err(fail)?;
    let folders = admin.groups.tag_rows().await.map_err(fail)?;
    let edges: Vec<(Uuid, Option<Uuid>)> = folders.iter().map(|f| (f.0, f.1)).collect();
    let resolver = crate::inventory::tagres::TagResolver::build(folders);
    let asked = reach.is_some() || reach_groups.is_some();
    // The zones are read only for a reach question: the tag list alone needs none.
    let (zones, default_zone) = if asked {
        let rows = admin.groups.time_zone_rows().await.map_err(fail)?;
        let default = admin.delivery_hours.default_zone().await.map_err(fail)?;
        (
            yagra_base::groups::resolve_nearest_ancestor(rows)
                .into_iter()
                .map(|(g, (zone, _))| (g, zone))
                .collect(),
            yagra_base::wall_clock::zone_name(&yagra_base::wall_clock::zone_or_utc(
                default.as_deref(),
            ))
            .to_owned(),
        )
    } else {
        (std::collections::HashMap::new(), String::new())
    };
    let reach = asked.then(|| Reach {
        tags: reach.map(reach_tags).unwrap_or_default(),
        folders: reach_groups
            .map(|raw| {
                raw.split(',')
                    .filter_map(|id| id.trim().parse::<Uuid>().ok())
                    .flat_map(|g| yagra_base::groups::group_subtree(&edges, g))
                    .collect::<std::collections::HashSet<Uuid>>()
            })
            .filter(|set| !set.is_empty()),
        join,
        tag_match,
        zones,
        default_zone,
    });
    let mut answer = count_node_tags(&rows, &resolver, reach.as_ref());
    let uses = yagra_base::tag_catalog::uses(&admin.repo.pool())
        .await
        .map_err(fail)?;
    with_places(&mut answer.tags, uses);
    Ok(answer)
}

/// Fill in where each tag is named, and add the tags no node carries but something still names
/// (ADR-263). Pure, so the merge is tested without a database. Re-sorts with the same order
/// `count_node_tags` uses, so a tag carried by nobody lands at the end.
fn with_places(
    tags: &mut Vec<NodeTag>,
    mut uses: std::collections::BTreeMap<String, yagra_base::tag_catalog::TagUses>,
) {
    let fill = |t: &mut NodeTag, u: yagra_base::tag_catalog::TagUses| {
        t.own = u.nodes;
        t.folders = u.folders;
        t.refusals = u.refusals;
        t.rules = u.rules;
        t.exceptions = u.exceptions;
        t.registered = u.registered;
    };
    for t in tags.iter_mut() {
        if let Some(u) = uses.remove(&t.tag) {
            fill(t, u);
        }
    }
    for (tag, u) in uses {
        let mut row = NodeTag {
            tag,
            ..NodeTag::default()
        };
        fill(&mut row, u);
        tags.push(row);
    }
    tags.sort_by(|a, b| b.nodes.cmp(&a.nodes).then_with(|| a.tag.cmp(&b.tag)));
}

/// The env-configured default notification route (ADR-200 Inc.28): whether it exists, and which
/// kinds of channel it is made of.
///
/// Kinds only, by design — the webhook URL, the mail server and the addresses are never returned,
/// for the same reason a channel's sealed config is not.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct NotificationDefaultRoute {
    /// Whether this core has a default route at all.
    configured: bool,
    /// The kinds of channel it sends to, in the order they are configured. Empty when not configured.
    kinds: Vec<crate::alerts::notify::DefaultRouteKind>,
}

impl NotificationDefaultRoute {
    /// The answer for a route made of `kinds`. One function, so the REST handler and
    /// `get_config(kind=notification_default_route)` cannot disagree about `configured`.
    pub(crate) fn of(kinds: &[crate::alerts::notify::DefaultRouteKind]) -> Self {
        Self {
            configured: !kinds.is_empty(),
            kinds: kinds.to_vec(),
        }
    }
}

/// What the site and node screens read to say where an alert goes now (ADR-262 decision 9): the
/// rules, the catch-all, the channel names, the folder tree and its zones, read once per request.
/// `Ok(None)` when no channel exists, which answers "nowhere" for every place without a judgement.
pub(crate) async fn place_routes(
    admin: &super::AdminState,
) -> anyhow::Result<Option<crate::alerts::rule_time::PlaceRoutes>> {
    let channels = admin.notifications.list_channels().await?;
    let catch_all = admin.notifications.catch_all().await?;
    if channels.iter().all(|c| !c.enabled) {
        return Ok(None);
    }
    let rules = admin.notifications.list_rules().await?;
    let rows = admin.groups.time_zone_rows().await?;
    let default =
        yagra_base::wall_clock::zone_or_utc(admin.delivery_hours.default_zone().await?.as_deref());
    let edges = rows.iter().map(|(g, p, _)| (*g, *p)).collect();
    let zones = yagra_base::groups::resolve_nearest_ancestor(rows)
        .into_iter()
        .filter_map(|(g, (name, owner))| {
            Some((g, (yagra_base::wall_clock::parse_zone(&name)?, owner)))
        })
        .collect();
    // A switched-off channel hears nothing, so it is not named as where an alert goes.
    let names = channels
        .into_iter()
        .filter(|c| c.enabled)
        .map(|c| (c.id, c.name))
        .collect();
    Ok(Some(crate::alerts::rule_time::PlaceRoutes {
        rules,
        catch_all,
        names,
        edges,
        zones,
        default,
    }))
}

/// Which severity the coverage is drawn for.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
pub(super) struct CoverageQuery {
    /// `unreachable` (the default), `critical`, `warning` or `info`: the severity of the alert
    /// whose week is drawn. A rule reaches alerts at its own severity and above (ADR-277).
    severity: Option<String>,
}

/// Where a deployment's alerts go across the week (ADR-262 decision 8).
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct RoutingCoverage {
    /// The severity it was drawn for.
    pub(crate) severity: Severity,
    /// The catch-all's channels, so a stretch drawn as `catch_all` can be named.
    pub(crate) catch_all: Vec<Uuid>,
    /// One per set of matching rules and zone, the most nodes first.
    pub(crate) rows: Vec<crate::alerts::rule_time::CoverageRow>,
    /// Rules whose alerts a lower-severity rule placed above them takes first, on the nodes both
    /// reach (ADR-277 Inc.2). The same whatever `severity` was asked; empty when the order is safe.
    pub(crate) taken_first: Vec<crate::alerts::rule_time::TakenFirst>,
}

/// What `GET /api/v1/routing-coverage` answers, shared with MCP `get_config(kind=routing_coverage)`.
/// Reads every node: an administrator's question, asked from one screen, never on a timer.
pub(crate) async fn coverage_in(
    admin: &super::AdminState,
    severity: Severity,
) -> ApiResult<RoutingCoverage> {
    let fail = |e: anyhow::Error| {
        ApiError::from_internal(
            e.as_ref(),
            "routing coverage",
            "failed to draw the coverage",
        )
    };
    let rules = admin.notifications.list_rules().await.map_err(fail)?;
    let (catch_all, enabled) = routing_listeners(admin).await.map_err(fail)?;
    let (nodes, edges) = coverage_nodes(admin).await.map_err(fail)?;
    let hears = |id: &Uuid| enabled.contains(id);
    Ok(RoutingCoverage {
        severity,
        rows: crate::alerts::rule_time::coverage(
            &rules, &catch_all, &hears, severity, &nodes, &edges,
        ),
        taken_first: crate::alerts::rule_time::taken_first(&rules, &hears, &nodes, &edges),
        catch_all,
    })
}

/// The catch-all's channels and the channels that are switched on. A switched-off channel hears
/// nothing, so a stretch sent only to one is not covered.
async fn routing_listeners(
    admin: &super::AdminState,
) -> anyhow::Result<(Vec<Uuid>, std::collections::HashSet<Uuid>)> {
    let catch_all = admin.notifications.catch_all().await?;
    let enabled = admin
        .notifications
        .list_channels()
        .await?
        .into_iter()
        .filter(|c| c.enabled)
        .map(|c| c.id)
        .collect();
    Ok((catch_all, enabled))
}

/// Every node as the week needs it - its folder, its effective tags and its zone's name - and the
/// folder tree. One reading shared by the coverage and the rule dialog's week, so the two cannot
/// place a node differently.
async fn coverage_nodes(
    admin: &super::AdminState,
) -> anyhow::Result<(
    Vec<crate::alerts::rule_time::CoverageNode>,
    Vec<(Uuid, Option<Uuid>)>,
)> {
    let nodes = admin.repo.list_nodes().await?;
    let rows = admin.groups.time_zone_rows().await?;
    let edges: Vec<(Uuid, Option<Uuid>)> = rows.iter().map(|(g, p, _)| (*g, *p)).collect();
    let zones = yagra_base::groups::resolve_nearest_ancestor(rows);
    let tags = super::util::tag_resolver(admin).await;
    let nodes = nodes
        .iter()
        .map(|n| {
            let group = n.group.map(|g| g.as_uuid());
            crate::alerts::rule_time::CoverageNode {
                id: n.id.as_uuid(),
                group,
                tags: tags.effective(n),
                zone: group.and_then(|g| zones.get(&g)).map(|(z, _)| z.clone()),
            }
        })
        .collect();
    Ok((nodes, edges))
}

/// A routing rule as the dialog has it before it is saved (ADR-266 decision 5). Every field is
/// optional and reads as the dialog's own default: no severity, every node, always open, sending.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
pub(super) struct RulePreviewQuery {
    /// The rule being edited: the draft takes its place in the order. Omitted for a new rule, which
    /// lists last.
    rule_id: Option<Uuid>,
    /// `unreachable`, `critical`, `warning` or `info`. Omitted = any severity, and the week is drawn
    /// for unreachable — node-down, the alert a person is woken for (ADR-277).
    severity: Option<String>,
    /// Tags the node must carry one of (or every one, by `tag_match`), one per line (the way
    /// `GET /node-tags` takes `reach`).
    tags: Option<String>,
    /// Folder ids the node must be inside one of, comma-separated.
    group_ids: Option<String>,
    /// How folders and tags combine when both are given: `or` (the default) or `and`.
    join: Option<crate::alerts::applies_to::Join>,
    /// How the tags combine among themselves: `any` (the default) or `all` (ADR-267).
    tag_match: Option<crate::alerts::applies_to::TagMatch>,
    /// `always` (the default), `during` or `outside`.
    mode: Option<crate::alerts::notifications::WhenMode>,
    /// ISO weekdays of the window, comma-separated (1 = Monday .. 7 = Sunday).
    days: Option<String>,
    /// Minutes after local midnight, 0 to 1439.
    start_minute: Option<u16>,
    /// Minutes after local midnight, 0 to 1439.
    end_minute: Option<u16>,
    /// `next_rule` (the default) or `hold`.
    when_closed: Option<crate::alerts::notifications::WhenClosed>,
    /// The rule holds instead of sending while open. Omitted = false.
    hold: Option<bool>,
    /// Channel ids, comma-separated.
    channel_ids: Option<String>,
}

/// Where the alerts of the nodes a draft rule reaches would go across the week (ADR-266 decision
/// 5).
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct RulePreview {
    /// The severity the week is drawn for: the draft's own, or unreachable (node-down) when it
    /// names none.
    severity: Severity,
    /// The id the draft's stretches carry in `rule_id`: the edited rule's, or the nil id for a new
    /// rule.
    rule_id: Uuid,
    /// The catch-all's channels, so a stretch drawn as `catch_all` can be named.
    catch_all: Vec<Uuid>,
    /// The zone a node whose folders name none keeps time in (a row whose `zone` is null).
    default_zone: String,
    /// One per set of deciding rules and zone among the nodes the draft reaches, the most nodes
    /// first. Empty when it reaches no node.
    rows: Vec<RulePreviewRow>,
}

/// One group of the nodes a draft reaches, and its week, judged every minute.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct RulePreviewRow {
    node_count: usize,
    /// The zone these nodes keep time in; `null` for the deployment's default.
    zone: Option<String>,
    /// The rules that decide for these nodes, in order, the draft among them.
    rule_ids: Vec<Uuid>,
    /// Stretches in minutes from Monday 00:00 local, each with the rule that decides.
    segments: Vec<crate::alerts::rule_time::CoverageSegment>,
    /// The minute of the week it is now in this zone, from Monday 00:00 local.
    now_minute: u16,
    /// The minute of the week at which where an alert goes next changes, from Monday 00:00 local;
    /// `null` when it does not change within a week.
    changes_at_minute: Option<u16>,
}

/// A comma-separated list of ids; a blank entry is skipped, a malformed one refused.
fn id_list(raw: Option<&str>, field: &str) -> ApiResult<Vec<Uuid>> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            Uuid::parse_str(s).map_err(|_| {
                ApiError::bad_request("invalid_rule", format!("{field} holds a malformed id"))
            })
        })
        .collect()
}

/// The minute of the week `at` falls on in `tz`, counted from Monday 00:00.
fn week_minute(tz: &yagra_base::wall_clock::Tz, at: chrono::DateTime<chrono::Utc>) -> u16 {
    use chrono::{Datelike, Timelike};
    let local = yagra_base::wall_clock::to_local(tz, at);
    let minutes =
        (local.weekday().number_from_monday() - 1) * 1440 + local.hour() * 60 + local.minute();
    u16::try_from(minutes).unwrap_or(0)
}

/// What `GET /api/v1/routing-rules/preview` answers for `q` at `now`.
async fn preview_in(
    admin: &super::AdminState,
    q: &RulePreviewQuery,
    now: chrono::DateTime<chrono::Utc>,
) -> ApiResult<RulePreview> {
    use crate::alerts::notifications::{RoutingRule, RuleWhen};
    let fail = |e: anyhow::Error| {
        ApiError::from_internal(
            e.as_ref(),
            "routing rule preview",
            "failed to draw the week",
        )
    };
    let draft_severity = parse_severity_opt(q.severity.as_deref()).map_err(|()| {
        ApiError::bad_request(
            "invalid_rule",
            format!("severity must be {}, or omitted", severity_tokens()),
        )
    })?;
    let days = q
        .days
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<u8>()
                .map_err(|_| ApiError::bad_request("invalid_rule", "days are ISO weekdays, 1 to 7"))
        })
        .collect::<ApiResult<Vec<u8>>>()?;
    let draft = RoutingRule {
        id: q.rule_id.unwrap_or_else(Uuid::nil),
        name: String::new(),
        enabled: true,
        severity: draft_severity,
        tags: super::nodes::validated_labels(
            q.tags.as_deref().map(reach_tags).unwrap_or_default(),
        )?,
        group_ids: id_list(q.group_ids.as_deref(), "group_ids")?,
        join: q.join.unwrap_or_default(),
        tag_match: q.tag_match.unwrap_or_default(),
        channel_ids: id_list(q.channel_ids.as_deref(), "channel_ids")?,
        when: checked_when(&RuleWhen {
            mode: q.mode.unwrap_or_default(),
            days,
            start_minute: q.start_minute.unwrap_or(0),
            end_minute: q.end_minute.unwrap_or(0),
        })?,
        hold: q.hold.unwrap_or(false),
        when_closed: q.when_closed.unwrap_or_default(),
    };
    let mut rules = admin.notifications.list_rules().await.map_err(fail)?;
    match q.rule_id {
        Some(id) => {
            let slot = rules
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or_else(|| ApiError::not_found("rule_not_found", format!("no rule {id}")))?;
            *slot = RoutingRule {
                name: slot.name.clone(),
                ..draft.clone()
            };
        }
        None => rules.push(draft.clone()),
    }
    // Node-down when the draft names none: the alert a person is woken for (ADR-277 decision 7).
    let severity = draft_severity.unwrap_or(Severity::Unreachable);
    let (catch_all, enabled) = routing_listeners(admin).await.map_err(fail)?;
    let hears = |id: &Uuid| enabled.contains(id);
    let (nodes, edges) = coverage_nodes(admin).await.map_err(fail)?;
    let mut chains: std::collections::HashMap<Uuid, Vec<Uuid>> = std::collections::HashMap::new();
    let reached: Vec<crate::alerts::rule_time::CoverageNode> = nodes
        .into_iter()
        .filter(|n| {
            let chain = n.group.map_or_else(Vec::new, |g| {
                chains
                    .entry(g)
                    .or_insert_with(|| {
                        let mut c = vec![g];
                        c.extend(yagra_base::groups::group_ancestors(&edges, g));
                        c
                    })
                    .clone()
            });
            crate::alerts::applies_to::reaches_chain(
                &draft.group_ids,
                &draft.tags,
                draft.join,
                draft.tag_match,
                &chain,
                &n.tags,
            )
        })
        .collect();
    let default = yagra_base::wall_clock::zone_or_utc(
        admin
            .delivery_hours
            .default_zone()
            .await
            .map_err(fail)?
            .as_deref(),
    );
    let rows = crate::alerts::rule_time::coverage_in_slots(
        &rules, &catch_all, &hears, severity, &reached, &edges, 1,
    )
    .into_iter()
    .map(|row| {
        let tz = row
            .zone
            .as_deref()
            .and_then(yagra_base::wall_clock::parse_zone)
            .unwrap_or_else(|| default.clone());
        let matched: Vec<&RoutingRule> = row
            .rule_ids
            .iter()
            .filter_map(|id| rules.iter().find(|r| r.id == *id))
            .collect();
        let clock =
            crate::alerts::rule_time::RuleClock::new(std::collections::HashMap::new(), tz.clone());
        let next =
            crate::alerts::rule_time::next_change(&matched, &catch_all, &hears, &clock, None, now);
        RulePreviewRow {
            node_count: row.node_count,
            zone: row.zone,
            rule_ids: row.rule_ids.clone(),
            segments: row.segments,
            now_minute: week_minute(&tz, now),
            changes_at_minute: next.map(|at| week_minute(&tz, at)),
        }
    })
    .collect();
    Ok(RulePreview {
        severity,
        rule_id: draft.id,
        catch_all,
        default_zone: yagra_base::wall_clock::zone_name(&default).to_owned(),
        rows,
    })
}

/// Where the alerts of the nodes a draft rule reaches would go across the week, with the draft
/// saved as it stands (ADR-266 decision 5).
///
/// The draft takes the edited rule's place in the order, or lists last when `rule_id` is omitted,
/// and is read as switched on. Only the nodes it reaches are drawn, grouped by the rules that decide
/// for them and the zone they keep time in, and each week is judged every minute so the edge of the
/// draft's hours is drawn where it is. Nothing is saved.
#[utoipa::path(
    get, path = "/api/v1/routing-rules/preview", tag = "notifications",
    params(RulePreviewQuery),
    responses(
        (status = 200, description = "The nodes the draft reaches, grouped by the rules that decide for them, and where their alerts go across the week", body = RulePreview),
        (status = 400, description = "A severity outside unreachable|critical|warning|info, a tag that is empty, too long or holds a control character, a malformed id, or a window with no weekday in 1..7 or a minute outside 0..1439 (`invalid_rule`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "`rule_id` names no rule (`rule_not_found`)", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn preview_routing_rule(
    _guard: RequireManageSystem,
    admin: Admin,
    Query(q): Query<RulePreviewQuery>,
) -> ApiResult<Json<RulePreview>> {
    Ok(Json(preview_in(&admin, &q, chrono::Utc::now()).await?))
}

#[utoipa::path(
    get, path = "/api/v1/routing-coverage", tag = "notifications",
    params(CoverageQuery),
    responses(
        (status = 200, description = "Every node grouped by the rules that match it, and where their alerts go across the week", body = RoutingCoverage),
        (status = 400, description = "A severity other than unreachable, critical, warning or info", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_routing_coverage(
    _guard: RequireManageSystem,
    admin: Admin,
    Query(q): Query<CoverageQuery>,
) -> ApiResult<Json<RoutingCoverage>> {
    let severity = match q.severity.as_deref() {
        None => Severity::Unreachable,
        Some(s) => Severity::from_token(s).ok_or_else(|| {
            ApiError::bad_request(
                "invalid_severity",
                format!("severity must be {}", severity_tokens()),
            )
        })?,
    };
    Ok(Json(coverage_in(&admin, severity).await?))
}

/// The catch-all (ADR-262 decision 4): the channels an alert goes to when no routing rule that
/// matches it is open, or no rule matches it at all.
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct RoutingCatchAll {
    /// Empty = none. Then an alert whose matching rules are all closed is held until one opens,
    /// and one no rule matches reaches no channel (the environment's default route still gets it).
    pub(crate) channel_ids: Vec<Uuid>,
}

/// What `GET /api/v1/routing-catch-all` answers, shared with MCP
/// `get_config(kind=routing_catch_all)` so the two cannot disagree.
pub(crate) async fn catch_all_in(admin: &super::AdminState) -> ApiResult<RoutingCatchAll> {
    let channel_ids = admin.notifications.catch_all().await.map_err(|e| {
        ApiError::from_internal(e.as_ref(), "read catch-all", "failed to read the catch-all")
    })?;
    Ok(RoutingCatchAll { channel_ids })
}

#[utoipa::path(
    get, path = "/api/v1/routing-catch-all", tag = "notifications",
    responses(
        (status = 200, description = "The channels an alert goes to when no matching rule is open", body = RoutingCatchAll),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_routing_catch_all(
    _guard: RequireManageSystem,
    admin: Admin,
) -> ApiResult<Json<RoutingCatchAll>> {
    Ok(Json(catch_all_in(&admin).await?))
}

#[utoipa::path(
    put, path = "/api/v1/routing-catch-all", tag = "notifications",
    request_body = RoutingCatchAll,
    responses(
        (status = 204, description = "The catch-all's channels are replaced"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_routing_catch_all(
    _guard: RequireManageSystem,
    admin: Admin,
    Json(body): Json<RoutingCatchAll>,
) -> ApiResult<StatusCode> {
    admin
        .notifications
        .set_catch_all(&body.channel_ids)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "set catch-all", "failed to set the catch-all")
        })?;
    Ok(StatusCode::NO_CONTENT)
}

/// The default notification route, set by `YAGRA_WEBHOOK_URL` and `YAGRA_SMTP_*` on the core.
///
/// It is sent every alert, whatever the routing rules say, so it is not a fallback for alerts no
/// rule matches. The answer is the environment of the core that answers: with two cores, each
/// reads its own, and only the leader delivers.
#[utoipa::path(
    get, path = "/api/v1/notification-default-route", tag = "notifications",
    responses(
        (status = 200, description = "Whether the default route is configured and which kinds of channel it sends to", body = NotificationDefaultRoute),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_notification_default_route(
    _guard: RequireManageSystem,
    admin: Admin,
) -> Json<NotificationDefaultRoute> {
    Json(NotificationDefaultRoute::of(&admin.notify_default_route))
}

/// Create-rule body: a name, an optional severity filter (absent = any), the folders and tags a
/// node must be inside or carry one of (ADR-259, ADR-262), and target channels. Editing a rule
/// takes the same body (ADR-193).
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct CreateRule {
    name: String,
    /// The lowest severity the rule takes: `unreachable`, `critical`, `warning` or `info`; it takes
    /// that one and every one above it (ADR-277). Absent or null = every alert. `info` also takes
    /// every alert, so it is stored as null and read back as null.
    severity: Option<String>,
    /// Only alerts on a node carrying at least one of these (or every one, by `tag_match`) among
    /// its effective labels (its own plus its folders', minus the ones it refuses) reach the rule's
    /// channels. Empty = every node. Compared exactly, case included. Omitted on an edit, the rule keeps the tags it has —
    /// a client that predates the field must not widen a rule by saving it.
    #[serde(default)]
    tags: Option<Vec<String>>,
    /// Only alerts on a node inside one of these folders, at any depth, reach the rule's channels
    /// (ADR-262). Both this and `tags` empty = every node. Omitted on an edit, the rule keeps the
    /// folders it has.
    #[serde(default)]
    group_ids: Option<Vec<Uuid>>,
    /// How `group_ids` and `tags` combine when both are given: `or` (either is enough) or `and`
    /// (the node must be inside one of the folders and carry one of the tags). Omitted on a
    /// create = `or`; omitted on an edit, the rule keeps its own.
    #[serde(default)]
    join: Option<crate::alerts::applies_to::Join>,
    /// How the `tags` combine among themselves (ADR-267): `any` (a node carrying one of them) or
    /// `all` (a node carrying every one). Omitted on a create = `any`; omitted on an edit, the rule
    /// keeps its own.
    #[serde(default)]
    tag_match: Option<crate::alerts::applies_to::TagMatch>,
    channel_ids: Vec<Uuid>,
    /// When the rule is open (ADR-262): `always`, or `during` / `outside` a weekly window read in
    /// the node's own zone. A window needs at least one ISO weekday (1 = Monday .. 7 = Sunday);
    /// minutes are after local midnight, below 1440. Omitted on an edit, the rule keeps its own.
    #[serde(default)]
    when: Option<crate::alerts::notifications::RuleWhen>,
    /// The rule sends nowhere: while it is the first open rule that matches an alert, the alert is
    /// held until another rule decides (ADR-262). `channel_ids` is then not read. Omitted on a
    /// create = false; omitted on an edit, the rule keeps its own.
    #[serde(default)]
    hold: Option<bool>,
    /// What the rule does while its `when` hours are closed (ADR-266): `next_rule` passes the
    /// alert on to the rules below and the catch-all, `hold` keeps it back until a rule that sends
    /// opens. A rule that is always open never reads it. Omitted on a create = `next_rule`; omitted
    /// on an edit, the rule keeps its own.
    #[serde(default)]
    when_closed: Option<crate::alerts::notifications::WhenClosed>,
}

/// A rule's definition after the edge's checks.
struct ParsedRule<'a> {
    name: &'a str,
    severity: Option<Severity>,
    /// `None` only when the body omitted the field.
    tags: Option<Vec<String>>,
    /// `None` only when the body omitted the field.
    when: Option<crate::alerts::notifications::RuleWhen>,
}

/// Check a rule's window (ADR-262): a window names a weekday, and its minutes fall inside a day.
/// `always` ignores the rest, which is stored as sent.
fn checked_when(
    when: &crate::alerts::notifications::RuleWhen,
) -> ApiResult<crate::alerts::notifications::RuleWhen> {
    use crate::alerts::notifications::WhenMode;
    if when.mode != WhenMode::Always {
        if when.days.is_empty() || when.days.iter().any(|d| !(1..=7).contains(d)) {
            return Err(ApiError::bad_request(
                "invalid_rule",
                "a window needs at least one weekday, each 1 (Monday) to 7 (Sunday)",
            ));
        }
        if when.start_minute > 1439 || when.end_minute > 1439 {
            return Err(ApiError::bad_request(
                "invalid_rule",
                "start_minute and end_minute are minutes after midnight, 0 to 1439",
            ));
        }
    }
    Ok(when.clone())
}

impl CreateRule {
    /// The checks a rule passes before it is stored, shared by create and edit so the two cannot
    /// accept different things. Tags go through the same validator a node's labels do, so a rule
    /// can name exactly what a node can carry.
    fn parse(&self) -> ApiResult<ParsedRule<'_>> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ApiError::bad_request(
                "invalid_rule",
                "name must not be empty",
            ));
        }
        let severity = parse_severity_opt(self.severity.as_deref()).map_err(|()| {
            ApiError::bad_request(
                "invalid_rule",
                format!("severity must be {}, or null", severity_tokens()),
            )
        })?;
        let tags = self
            .tags
            .clone()
            .map(super::nodes::validated_labels)
            .transpose()?;
        let when = self.when.as_ref().map(checked_when).transpose()?;
        Ok(ParsedRule {
            name,
            severity,
            tags,
            when,
        })
    }
}

#[utoipa::path(
    post, path = "/api/v1/routing-rules", tag = "notifications",
    request_body = CreateRule,
    responses(
        (status = 201, description = "Rule created", body = CreatedId),
        (status = 400, description = "Empty name, a severity outside unreachable|critical|warning|info|null, a tag that is empty, too long or holds a control character, or a `when` window with no weekday in 1..7 or a minute outside 0..1439", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn create_routing_rule(
    _guard: RequireManageSystem,
    admin: Admin,
    Json(body): Json<CreateRule>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    let rule = body.parse()?;
    let id = admin
        .notifications
        .create_rule(
            rule.name,
            rule.severity,
            &crate::alerts::notifications::RuleTarget {
                tags: &rule.tags.unwrap_or_default(),
                group_ids: body.group_ids.as_deref().unwrap_or_default(),
                join: body.join.unwrap_or_default(),
                tag_match: body.tag_match.unwrap_or_default(),
            },
            &body.channel_ids,
            &rule.when.clone().unwrap_or_default(),
            crate::alerts::notifications::RuleHolding {
                while_open: body.hold.unwrap_or(false),
                when_closed: body.when_closed.unwrap_or_default(),
            },
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "create routing rule",
                "failed to create routing rule",
            )
        })?;
    Ok((StatusCode::CREATED, Json(CreatedId { id })))
}

#[utoipa::path(
    put, path = "/api/v1/routing-rules/{id}", tag = "notifications",
    params(("id" = Uuid, Path, description = "Routing rule id")),
    request_body = EnabledBody,
    responses(
        (status = 204, description = "Rule enabled or disabled"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such rule", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_routing_rule_enabled(
    _guard: RequireManageSystem,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<EnabledBody>,
) -> ApiResult<StatusCode> {
    match admin.notifications.set_rule_enabled(id, body.enabled).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "rule_not_found",
            format!("no rule {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "update routing rule",
            "failed to update routing rule",
        )),
    }
}

/// Replace a rule's name, severity filter, tags, folders and channels. Whether it is switched on is
/// left as it was, and so are its tags and folders when the body omits them.
#[utoipa::path(
    put, path = "/api/v1/routing-rules/{id}/definition", tag = "notifications",
    params(("id" = Uuid, Path, description = "Routing rule id")),
    request_body = CreateRule,
    responses(
        (status = 204, description = "Rule replaced; its enabled switch is unchanged, and so are its tags and folders when the body omits them"),
        (status = 400, description = "Empty name, a severity outside unreachable|critical|warning|info|null, a tag that is empty, too long or holds a control character, or a `when` window with no weekday in 1..7 or a minute outside 0..1439", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such rule", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn update_routing_rule(
    _guard: RequireManageSystem,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<CreateRule>,
) -> ApiResult<StatusCode> {
    let rule = body.parse()?;
    match admin
        .notifications
        .update_rule(
            id,
            &crate::alerts::notifications::RuleEdit {
                name: rule.name,
                severity: rule.severity,
                tags: rule.tags.as_deref(),
                group_ids: body.group_ids.as_deref(),
                join: body.join,
                tag_match: body.tag_match,
                channel_ids: &body.channel_ids,
                when: rule.when.as_ref(),
                hold: body.hold,
                when_closed: body.when_closed,
            },
        )
        .await
    {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "rule_not_found",
            format!("no rule {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "update routing rule",
            "failed to update routing rule",
        )),
    }
}

/// The most ids one order may name. Rules are written by an operator, so a real list is a
/// handful; the cap only bounds what one request can make the server sort and compare.
const RULE_ORDER_IDS_MAX: usize = 10_000;

/// The rules' order, first to last (ADR-262 decision 14).
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct RuleOrder {
    /// Every stored rule's id, each exactly once. The first one that matches an alert decides
    /// where it goes.
    ids: Vec<Uuid>,
}

/// Replace the order of the routing rules (ADR-262 decision 14).
///
/// Rules are read top to bottom, and the first enabled one whose severity and target match an
/// alert and whose hours are open alone decides where it goes: to its channels, or, for a
/// holding rule, nowhere until another rule decides. A rule whose hours are closed is passed
/// over. The body names **every** rule: one naming a different set - because a rule
/// was added or deleted after the caller read the list - is refused with 409 and changes nothing.
#[utoipa::path(
    put, path = "/api/v1/routing-rules/order", tag = "notifications",
    request_body = RuleOrder,
    responses(
        (status = 204, description = "Order replaced"),
        (status = 400, description = "An id appears twice, or more than 10,000 are named (`invalid_order`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "The ids are not exactly the stored rules - one was added or deleted since the list was read (`rule_order_stale`); nothing was changed", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn set_routing_rule_order(
    _guard: RequireManageSystem,
    admin: Admin,
    Json(body): Json<RuleOrder>,
) -> ApiResult<StatusCode> {
    if body.ids.len() > RULE_ORDER_IDS_MAX {
        return Err(ApiError::bad_request(
            "invalid_order",
            format!("an order names at most {RULE_ORDER_IDS_MAX} rules"),
        ));
    }
    let mut seen = std::collections::HashSet::with_capacity(body.ids.len());
    if !body.ids.iter().all(|id| seen.insert(*id)) {
        return Err(ApiError::bad_request(
            "invalid_order",
            "each rule may appear in the order once",
        ));
    }
    match admin.notifications.set_rule_order(&body.ids).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::conflict(
            "rule_order_stale",
            "the order does not name exactly the stored rules; reload the list and try again",
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "set routing rule order",
            "failed to save the routing rule order",
        )),
    }
}

#[utoipa::path(
    delete, path = "/api/v1/routing-rules/{id}", tag = "notifications",
    params(("id" = Uuid, Path, description = "Routing rule id")),
    responses(
        (status = 204, description = "Rule deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 404, description = "No such rule", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_routing_rule(
    _guard: RequireManageSystem,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    match admin.notifications.delete_rule(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "rule_not_found",
            format!("no rule {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "delete routing rule",
            "failed to delete routing rule",
        )),
    }
}

/// What a tag rename or delete changed, per place (ADR-263). All zero means the tag was named
/// nowhere, which is not an error.
#[derive(Debug, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub(crate) struct TagRewritten {
    /// Nodes whose own labels changed.
    nodes: u64,
    /// Nodes whose refusals changed.
    node_refusals: u64,
    /// Folders whose labels changed.
    folders: u64,
    /// Folders whose refusals changed.
    folder_refusals: u64,
    /// Routing rules whose tags changed.
    rules: u64,
    /// Grouping exceptions whose tags changed.
    exceptions: u64,
    /// Registered names changed: 1 when the tag was registered (ADR-263 Inc.2), else 0.
    registered: u64,
}

impl From<yagra_base::tag_catalog::TagRewrite> for TagRewritten {
    fn from(r: yagra_base::tag_catalog::TagRewrite) -> Self {
        Self {
            nodes: r.nodes,
            node_refusals: r.node_refusals,
            folders: r.folders,
            folder_refusals: r.folder_refusals,
            rules: r.rules,
            exceptions: r.exceptions,
            registered: r.registered,
        }
    }
}

/// Register one tag by name (ADR-263 Inc.2).
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct RegisterTagBody {
    /// The tag, as it will be offered. Held to the rules every tag field applies.
    tag: String,
}

/// The tags an Admin registered, by name: what the tag fields suggest (ADR-263 Inc.2).
#[derive(Debug, Serialize, PartialEq, Eq, utoipa::ToSchema)]
pub(crate) struct RegisteredTags {
    /// Registered tags, by name.
    tags: Vec<String>,
}

/// Register a tag by name, so the tag fields offer it before anything carries it (ADR-263 Inc.2).
/// Registering one that is already registered changes nothing and is not an error.
#[utoipa::path(
    post, path = "/api/v1/node-tags", tag = "notifications",
    request_body = RegisterTagBody,
    responses(
        (status = 204, description = "The tag is registered"),
        (status = 400, description = "An empty tag, one over 64 characters, or one carrying a control character", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn register_node_tag(
    _guard: RequireManageSystem,
    admin: Admin,
    Json(body): Json<RegisterTagBody>,
) -> ApiResult<StatusCode> {
    let tag = super::nodes::validated_labels(vec![body.tag])?
        .pop()
        .ok_or_else(|| ApiError::bad_request("invalid_tag", "a tag cannot be empty"))?;
    yagra_base::tag_catalog::register(&admin.repo.pool(), &tag)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "register tag", "failed to register the tag")
        })?;
    Ok(StatusCode::NO_CONTENT)
}

/// The registered tags, by name: what the node, folder and bulk tag fields suggest (ADR-263
/// Inc.2). ManageConfig, the permission those fields' writes need. Not narrowed by folder scope,
/// because a registered tag is a name chosen for the whole deployment and says nothing about a
/// node.
#[utoipa::path(
    get, path = "/api/v1/registered-tags", tag = "notifications",
    responses(
        (status = 200, description = "Registered tags, by name", body = RegisteredTags),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_registered_tags(
    _guard: RequireManageConfig,
    admin: Admin,
) -> ApiResult<Json<RegisteredTags>> {
    Ok(Json(registered_tags_in(&admin).await?))
}

/// What `GET /api/v1/registered-tags` answers, shared with the MCP `get_config(kind=registered_tags)`.
pub(crate) async fn registered_tags_in(admin: &super::AdminState) -> ApiResult<RegisteredTags> {
    let tags = yagra_base::tag_catalog::registered(&admin.repo.pool())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "list registered tags",
                "failed to list registered tags",
            )
        })?;
    Ok(RegisteredTags { tags })
}

/// Rename one tag everywhere it is named.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct RenameTagBody {
    /// The tag as it is stored now, case included. Not length-checked, so an old label the
    /// current rules would refuse can still be renamed away.
    from: String,
    /// The new name. When a row already carries it, the two become one.
    to: String,
}

/// Delete one tag everywhere it is named.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct DeleteTagBody {
    /// The tag as it is stored, case included.
    tag: String,
}

/// Rename a tag on every node, folder, refusal, routing rule and grouping exception at once
/// (ADR-263). Renaming onto a tag that already exists merges the two.
#[utoipa::path(
    post, path = "/api/v1/node-tags/rename", tag = "notifications",
    request_body = RenameTagBody,
    responses(
        (status = 200, description = "Renamed; how many rows changed in each place", body = TagRewritten),
        (status = 400, description = "`from` is empty, `to` is not a valid tag, or the two are the same", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn rename_node_tag(
    _guard: RequireManageSystem,
    admin: Admin,
    Json(body): Json<RenameTagBody>,
) -> ApiResult<Json<TagRewritten>> {
    // Matched as stored, not trimmed: a config bundle import writes labels verbatim, so a tag can
    // carry surrounding whitespace, and trimming it here would match nothing and answer 200.
    let from = body.from;
    if from.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_tag",
            "the tag to rename cannot be empty",
        ));
    }
    let to = super::nodes::validated_labels(vec![body.to])?
        .pop()
        .ok_or_else(|| ApiError::bad_request("invalid_tag", "a tag cannot be empty"))?;
    if to == from {
        return Err(ApiError::bad_request(
            "same_tag",
            "the new name is the same as the old one",
        ));
    }
    let done = yagra_base::tag_catalog::rename(&admin.repo.pool(), &from, &to)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "rename tag", "failed to rename the tag")
        })?;
    // The audit middleware records the method and path only; this says which tag and how far.
    tracing::info!(from = %from, to = %to, rows = done.total(), ?done, "tag rename");
    Ok(Json(done.into()))
}

/// Remove a tag from every node, folder, refusal, routing rule and grouping exception at once
/// (ADR-263). Refused while a routing rule or an exception would widen without it: one naming
/// this tag and no folder would reach every node, and one joining this tag to its folders by
/// `and` would reach the whole of those folders.
#[utoipa::path(
    post, path = "/api/v1/node-tags/delete", tag = "notifications",
    request_body = DeleteTagBody,
    responses(
        (status = 200, description = "Deleted; how many rows changed in each place", body = TagRewritten),
        (status = 400, description = "The tag is empty", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "A routing rule or a grouping exception would widen without this tag (its only tag, with no folder or joined to its folders by `and`); nothing was changed", body = super::error::ErrorBody),
        (status = 503, description = "This core has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_node_tag(
    _guard: RequireManageSystem,
    admin: Admin,
    Json(body): Json<DeleteTagBody>,
) -> ApiResult<Json<TagRewritten>> {
    // As stored, for the reason given in `rename_node_tag`.
    let tag = body.tag;
    if tag.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_tag",
            "a tag cannot be empty",
        ));
    }
    let outcome = yagra_base::tag_catalog::delete(&admin.repo.pool(), &tag)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "delete tag", "failed to delete the tag")
        })?;
    match outcome {
        yagra_base::tag_catalog::DeleteOutcome::Deleted(done) => {
            tracing::info!(tag = %tag, rows = done.total(), ?done, "tag delete");
            Ok(Json(done.into()))
        }
        yagra_base::tag_catalog::DeleteOutcome::Blocked(b) => Err(ApiError::conflict(
            "tag_still_targeted",
            format!(
                "{} routing rule(s) and {} grouping exception(s) would widen without this tag{}",
                b.rules.len(),
                b.exceptions,
                if b.rules.is_empty() {
                    String::new()
                } else {
                    format!(": {}", b.rules.join(", "))
                },
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::router;
    use crate::api::tests_support::{private_state, public_state, status_of};
    use axum::body::Body;
    use axum::http::{header::AUTHORIZATION, Request};
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};

    const ID: &str = "00000000-0000-0000-0000-000000000001";

    fn all_routes() -> Vec<(&'static str, String)> {
        vec![
            ("GET", "/api/v1/notification-channels".to_owned()),
            ("POST", "/api/v1/notification-channels".to_owned()),
            ("PUT", format!("/api/v1/notification-channels/{ID}")),
            ("DELETE", format!("/api/v1/notification-channels/{ID}")),
            (
                "PUT",
                format!("/api/v1/notification-channels/{ID}/template"),
            ),
            ("POST", format!("/api/v1/notification-channels/{ID}/test")),
            ("POST", "/api/v1/notification-channels/preview".to_owned()),
            (
                "GET",
                "/api/v1/notification-channels/template-variables".to_owned(),
            ),
            (
                "GET",
                "/api/v1/notification-channels/builtin-template".to_owned(),
            ),
            ("GET", "/api/v1/routing-rules".to_owned()),
            ("POST", "/api/v1/routing-rules".to_owned()),
            ("PUT", format!("/api/v1/routing-rules/{ID}")),
            ("PUT", format!("/api/v1/routing-rules/{ID}/definition")),
            ("DELETE", format!("/api/v1/routing-rules/{ID}")),
            ("GET", "/api/v1/notification-deliveries".to_owned()),
            ("GET", "/api/v1/notification-default-route".to_owned()),
        ]
    }

    /// ADR-195: a malformed delivery-log filter is the caller's bug whether or not this deployment
    /// keeps a log, so it is a 400 before availability is consulted; a well-formed one on a
    /// deployment with no write side is a 503, never an empty page.
    #[tokio::test]
    async fn the_delivery_log_validates_its_filter_before_saying_it_is_unavailable() {
        let st = private_state();
        let token = st
            .sessions
            .issue(Uuid::new_v4(), Principal::new(Role::Admin, Scope::All), "a");
        for bad in [
            "/api/v1/notification-deliveries?side=elsewhere",
            "/api/v1/notification-deliveries?result=unknown",
            "/api/v1/notification-deliveries?channel=not-a-uuid",
            "/api/v1/notification-deliveries?before=2026-10-04T00:00:00Z",
            "/api/v1/notification-deliveries?since=yesterday",
        ] {
            assert_eq!(
                status_of(st.clone(), "GET", bad, Some(&token)).await,
                StatusCode::BAD_REQUEST,
                "{bad}"
            );
        }
        assert_eq!(
            status_of(
                st,
                "GET",
                &format!(
                    "/api/v1/notification-deliveries?channel={ID},default&side=remote&event=fire,test"
                ),
                Some(&token)
            )
            .await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn channels_and_rules_are_closed_to_everyone_below_admin() {
        // Reads included: a channel row describes where alerts go and a rule says who is woken.
        for (method, path) in all_routes() {
            assert_eq!(
                status_of(private_state(), method, &path, None).await,
                StatusCode::UNAUTHORIZED,
                "anon {method} {path}"
            );
            assert_eq!(
                status_of(public_state(), method, &path, None).await,
                StatusCode::UNAUTHORIZED,
                "public {method} {path}"
            );
        }
        let st = private_state();
        for role in [Role::Viewer, Role::Operator] {
            let token = st
                .sessions
                .issue(Uuid::new_v4(), Principal::new(role, Scope::All), "u");
            for (method, path) in all_routes() {
                assert_eq!(
                    status_of(st.clone(), method, &path, Some(&token)).await,
                    StatusCode::FORBIDDEN,
                    "{role:?} {method} {path}"
                );
            }
        }
    }

    /// Send one request as an administrator and read the JSON it answers. Neither route below takes
    /// `Admin`, so skeleton mode serves them and no database is needed.
    async fn admin_json(
        method: &str,
        path: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let st = private_state();
        let token = st
            .sessions
            .issue(Uuid::new_v4(), Principal::new(Role::Admin, Scope::All), "u");
        let resp = router(st)
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("content-type", "application/json")
                    .header(AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    /// The editor's preview pane is this response, so it is checked through the router: the
    /// sample and the event it asked for, a blank field answered with the built-in text, and a
    /// line the template leaves out on the alert that lacks its value (ADR-039 Inc.2).
    #[tokio::test]
    async fn a_preview_renders_the_requested_sample_and_event() {
        let path = "/api/v1/notification-channels/preview";
        let body = "{{ subject_name }}
{% if metric is defined %}{{ metric }} = {{ value }}
{% endif %}at {{ at }}";
        let (status, out) = admin_json(
            "POST",
            path,
            serde_json::json!({ "kind": "jsm", "event": "resolve", "sample": "liveness",
                                "subject": null, "body": body }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            out["subject"], "resolved: core-sw-01 (192.0.2.11) recovered",
            "a blank subject is JSM's built-in text, which names the node (ADR-194)"
        );
        assert_eq!(
            out["body"],
            "core-sw-01
at 2026-08-04T09:41:07+00:00"
        );
        assert_eq!(out["problems"], serde_json::json!([]));
        assert!(out.get("json_valid").is_none(), "JSM's body is plain text");

        // No `sample`: the threshold breach, as every caller before the field existed received.
        let (_, out) = admin_json(
            "POST",
            path,
            serde_json::json!({ "kind": "jsm", "body": body }),
        )
        .await;
        assert_eq!(
            out["body"],
            "core-sw-01
if_in_util_pct = 94.2
at 2026-08-04T09:41:07+00:00"
        );
        assert_eq!(
            out["subject"],
            "core-sw-01 (192.0.2.11) is critical: Inbound utilization on GigabitEthernet0/7"
        );
    }

    /// The editor's insert list groups and names the variables from its own copy of their names
    /// (ADR-039 Inc.2). A variable added here and not there would be one an operator cannot insert;
    /// one there and not here would be a tag that renders empty.
    #[test]
    fn every_template_variable_is_one_the_editor_groups() {
        let ts = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../web/src/pages/templateVariables.ts"),
        )
        .expect("web/src/pages/templateVariables.ts");
        let start = ts
            .find("export const TEMPLATE_VARIABLE_NAMES = [")
            .expect("TEMPLATE_VARIABLE_NAMES is declared in templateVariables.ts");
        let block = &ts[start..];
        let block = &block[..block.find("] as const").expect("the array closes")];
        let listed: std::collections::BTreeSet<&str> =
            block.split('\'').skip(1).step_by(2).collect();
        let ours: std::collections::BTreeSet<&str> = yagra_common::TEMPLATE_VARIABLES
            .iter()
            .map(|v| v.name)
            .collect();
        assert!(listed.len() >= 20, "read too few names: {listed:?}");
        assert_eq!(
            listed, ours,
            "templateVariables.ts lists exactly the template variables"
        );
    }

    /// `templateForm.ts` copies two delivery facts the editor needs before it has asked the server
    /// anything (ADR-197 Inc.2): which kinds send a JSON body, and the keys of the built-in JSON,
    /// each of which has a sentence in both locales. Both are held here to the Rust they copy, so a
    /// fifth kind or a new `Alert` field fails the build instead of shipping a wrong editor.
    #[test]
    fn the_editors_template_forms_match_what_delivery_sends() {
        let ts = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../web/src/pages/templateForm.ts"),
        )
        .expect("web/src/pages/templateForm.ts");

        let forms = &ts[ts
            .find("export const TEMPLATE_FORMS")
            .expect("TEMPLATE_FORMS is declared")..];
        let forms = &forms[..forms.find("};").expect("the record closes")];
        for kind in [
            ChannelKind::Jsm,
            ChannelKind::Email,
            ChannelKind::Webhook,
            ChannelKind::PagerDuty,
        ] {
            let token = serde_json::to_value(kind).unwrap();
            let token = token.as_str().expect("a kind is a string token");
            let row = forms
                .lines()
                .find(|l| l.trim_start().starts_with(&format!("{token}: {{")))
                .unwrap_or_else(|| panic!("TEMPLATE_FORMS has no row for {token}"));
            let json = crate::alerts::notify_render::body_must_be_json(kind);
            assert!(
                row.contains(&format!("json: {json}")),
                "{token}: delivery says json = {json}, the editor's row is `{}`",
                row.trim()
            );
        }

        let keys = &ts[ts
            .find("export const BUILTIN_JSON_KEYS = [")
            .expect("BUILTIN_JSON_KEYS is declared")..];
        let keys = &keys[..keys.find("] as const").expect("the array closes")];
        let listed: Vec<&str> = keys.split('\'').skip(1).step_by(2).collect();
        // Every optional field filled, so a key `skip_serializing_if` would hide is still seen.
        let alert = yagra_alert::Alert {
            subject: yagra_alert::Subject::Node(yagra_common::NodeId::new()),
            check: yagra_common::CheckId::from(Uuid::nil()),
            severity: yagra_common::Severity::Critical,
            state: yagra_common::NodeState::Critical,
            at_unix_ms: 1,
            root_cause: Some(yagra_common::NodeId::new()),
            flapping: false,
            metric: "cpu_util".to_owned(),
            breach: Some(yagra_alert::Breach {
                value: 1.0,
                threshold: Some(0.5),
                direction: yagra_common::Direction::Above,
            }),
            ifindex: Some(yagra_common::IfIndex(1)),
            row: Some(1),
            row_name: Some("r".to_owned()),
            notify_held_until: None,
            snmp_failure: Some(yagra_common::SnmpFailure::NoAnswer),
            grouped: vec![yagra_common::NodeId::new()],
        };
        let written = serde_json::to_string(&alert).unwrap();
        let mut order: Vec<(usize, &str)> = listed
            .iter()
            .map(|k| {
                let at = written
                    .find(&format!("\"{k}\":"))
                    .unwrap_or_else(|| panic!("the built-in JSON has no `{k}`"));
                (at, *k)
            })
            .collect();
        order.sort_unstable();
        let in_written_order: Vec<&str> = order.into_iter().map(|(_, k)| k).collect();
        assert_eq!(
            listed, in_written_order,
            "BUILTIN_JSON_KEYS is in the order it is written"
        );
        let all = serde_json::to_value(&alert).unwrap();
        assert_eq!(
            all.as_object().unwrap().len(),
            listed.len(),
            "BUILTIN_JSON_KEYS names every key of the built-in JSON"
        );
    }

    /// The draft the editor opens on: one template per lifecycle point, in lifecycle order.
    #[tokio::test]
    async fn the_builtin_template_names_every_lifecycle_point() {
        let (status, out) = admin_json(
            "GET",
            "/api/v1/notification-channels/builtin-template",
            serde_json::Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let events: Vec<&str> = out
            .as_array()
            .expect("an array")
            .iter()
            .map(|e| e["event"].as_str().expect("event"))
            .collect();
        assert_eq!(events, ["fire", "update", "resolve", "suppress"]);
        // Since ADR-196 the webhook and PagerDuty summary is the same sentence JSM and email use.
        let fire = out[0]["subject"].as_str().expect("subject");
        assert!(fire.starts_with("{{ node_label }}"), "{fire}");
        // The webhook's built-in body is the alert as JSON, which is no template (ADR-197).
        assert!(out[0]["body"].is_null(), "{}", out[0]);

        // JSM and email name the node in their built-in title, so their draft does too (ADR-194).
        let (status, out) = admin_json(
            "GET",
            "/api/v1/notification-channels/builtin-template?kind=jsm",
            serde_json::Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let fire = out[0]["subject"].as_str().expect("subject");
        assert!(fire.starts_with("{{ node_label }}"), "{fire}");
        // Their built-in body is text, and it is a template too (ADR-197).
        let body = out[0]["body"].as_str().expect("body");
        assert!(body.contains("Severity:  {{ severity }}"), "{body}");
    }

    /// The contract the editor branches on: a template that does not compile is a **typed 400**
    /// with `invalid_template`, not a 500 out of migration 0063's CHECK and not a silent save that
    /// only fails months later when an alert fires.
    ///
    /// Asserted on the mapping rather than through the router because the handler takes `Admin`
    /// before its body, so a skeleton-mode request is answered 503 before validation is reached —
    /// which is the guard ordering `api-conventions.md` requires, not a bug.
    #[test]
    fn a_template_that_does_not_compile_maps_to_a_typed_400() {
        use axum::response::IntoResponse;
        let bad = ChannelTemplate {
            free_layout: false,
            subject: None,
            body: Some("{% if severity %}unclosed".to_owned()),
        };
        let err = crate::alerts::notify_render::validate(&bad).expect_err("must not compile");
        assert_eq!(err.field.as_str(), "body");
        let resp = ApiError::bad_request(
            "invalid_template",
            format!("{} template: {}", err.field.as_str(), err.message),
        )
        .into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        // …and a template that compiles is accepted, including the empty pair (= built-in).
        crate::alerts::notify_render::validate(&ChannelTemplate {
            free_layout: false,
            subject: Some("{{ severity }} {{ node_name }}".to_owned()),
            body: Some("{% if event == 'resolve' %}ok{% endif %}".to_owned()),
        })
        .expect("valid template");
        crate::alerts::notify_render::validate(&ChannelTemplate::default())
            .expect("empty is valid");
    }

    /// Blank is how an operator clears an override, and it has to mean "built-in" rather than
    /// "send an empty subject" — the second is a silent way to lose every notification's headline.
    #[test]
    fn a_blank_field_clears_the_override_rather_than_emptying_it() {
        let cleared = TemplateBody {
            free_layout: false,
            subject: Some("   ".to_owned()),
            body: Some(String::new()),
        }
        .into_template();
        assert!(cleared.is_builtin());

        let kept = TemplateBody {
            free_layout: false,
            subject: Some("{{ node_name }}".to_owned()),
            body: None,
        }
        .into_template();
        assert_eq!(kept.subject.as_deref(), Some("{{ node_name }}"));
        assert!(kept.body.is_none());
    }

    /// The edge rejects an over-long template so the operator sees a 400 naming the limit, not a
    /// 500 from migration 0063's CHECK.
    #[test]
    fn an_over_long_template_is_rejected_before_the_database_sees_it() {
        let too_long = ChannelTemplate {
            free_layout: false,
            subject: Some("x".repeat(MAX_SUBJECT_SOURCE + 1)),
            body: None,
        };
        assert!(check_template_size(&too_long).is_err());
        let ok = ChannelTemplate {
            free_layout: false,
            subject: Some("x".repeat(MAX_SUBJECT_SOURCE)),
            body: Some("y".repeat(MAX_BODY_SOURCE)),
        };
        assert!(check_template_size(&ok).is_ok());
    }

    /// The preview is a read: it must not dirty the config generation, or an operator typing a
    /// template would trigger a full-fleet rebuild on every keystroke-batch (S6).
    #[test]
    fn previewing_a_template_is_not_a_config_change() {
        assert!(!crate::api::changes_monitoring_config(
            "/api/v1/notification-channels/preview"
        ));
        // …but actually saving one is.
        assert!(crate::api::changes_monitoring_config(&format!(
            "/api/v1/notification-channels/{ID}/template"
        )));
    }

    #[test]
    fn webhook_url_validation_blocks_ssrf_targets() {
        // Allowed: public endpoints and legitimate internal (private-range) collectors.
        assert!(validate_webhook_url("https://hooks.example.com/abc").is_ok());
        assert!(validate_webhook_url("http://10.0.0.5:8080/notify").is_ok());
        // Rejected: the escalation surface — loopback, cloud metadata, and the v4-mapped form of it.
        assert!(validate_webhook_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_webhook_url("http://127.0.0.1/hook").is_err());
        assert!(validate_webhook_url("http://[::ffff:169.254.169.254]/").is_err());
        // Rejected: bad scheme / empty / hostless.
        assert!(validate_webhook_url("ftp://example.com/x").is_err());
        assert!(validate_webhook_url("   ").is_err());
        assert!(validate_webhook_url("not a url").is_err());
    }

    #[test]
    fn vendor_url_allowlist_is_exact_host_https_only() {
        // PagerDuty: both regions pass; http and lookalike hosts fail.
        assert!(
            validate_vendor_url("https://events.pagerduty.com/v2/enqueue", PAGERDUTY_HOSTS).is_ok()
        );
        assert!(validate_vendor_url(
            "https://events.eu.pagerduty.com/v2/enqueue",
            PAGERDUTY_HOSTS
        )
        .is_ok());
        assert!(
            validate_vendor_url("http://events.pagerduty.com/v2/enqueue", PAGERDUTY_HOSTS).is_err()
        );
        // Suffix tricks must fail — this is why the check is exact-match, not `ends_with`.
        assert!(validate_vendor_url(
            "https://events.pagerduty.com.attacker.io/v2/enqueue",
            PAGERDUTY_HOSTS
        )
        .is_err());
        assert!(validate_vendor_url("https://evil.example/v2/enqueue", PAGERDUTY_HOSTS).is_err());

        // JSM: Atlassian + Opsgenie hosts pass.
        assert!(validate_vendor_url(
            "https://api.atlassian.com/jsm/ops/integration/v2",
            JSM_HOSTS
        )
        .is_ok());
        assert!(validate_vendor_url("https://api.opsgenie.com/v2", JSM_HOSTS).is_ok());
        assert!(validate_vendor_url("https://api.eu.opsgenie.com/v2", JSM_HOSTS).is_ok());
        assert!(validate_vendor_url("https://api.atlassian.com.evil.io/v2", JSM_HOSTS).is_err());

        // PD/JSM channel configs route through validate_channel_config.
        assert!(validate_channel_config(&ChannelConfig::PagerDuty {
            routing_key: "rk".into(),
            api_url: None,
        })
        .is_ok());
        assert!(validate_channel_config(&ChannelConfig::PagerDuty {
            routing_key: "  ".into(),
            api_url: None,
        })
        .is_err());
        assert!(validate_channel_config(&ChannelConfig::Jsm {
            api_url: "https://api.atlassian.com/jsm/ops/integration/v2".into(),
            api_key: "k".into(),
        })
        .is_ok());
        assert!(validate_channel_config(&ChannelConfig::Jsm {
            api_url: "https://example.com/".into(),
            api_key: "k".into(),
        })
        .is_err());

        // Email: the arm that used to reach the fail-open wildcard. Accept side first — a
        // rejection-only check here would pass even if every config were refused.
        let email = |host: &str, from: &str, to: &str| ChannelConfig::Email {
            host: host.into(),
            port: None,
            from: from.into(),
            to: to.into(),
            user: None,
            pass: None,
        };
        assert!(validate_channel_config(&email("smtp.example", "a@example", "b@example")).is_ok());
        assert!(validate_channel_config(&email(" ", "a@example", "b@example")).is_err());
        assert!(validate_channel_config(&email("smtp.example", "", "b@example")).is_err());
        assert!(validate_channel_config(&email("smtp.example", "a@example", "  ")).is_err());
    }

    #[test]
    fn a_rule_severity_accepts_only_a_known_token_or_none() {
        assert_eq!(parse_severity_opt(None), Ok(None));
        assert_eq!(
            parse_severity_opt(Some("critical")),
            Ok(Some(Severity::Critical))
        );
        assert_eq!(
            parse_severity_opt(Some("warning")),
            Ok(Some(Severity::Warning))
        );
        // `info` takes every alert once a rule takes its severity and above (ADR-277 Inc.2), so it
        // is stored as the one spelling of "every alert".
        assert_eq!(parse_severity_opt(Some("info")), Ok(None));
        assert_eq!(
            parse_severity_opt(Some("unreachable")),
            Ok(Some(Severity::Unreachable))
        );
        // An unknown token is rejected rather than silently meaning "any" — a typo'd filter that
        // widened to every severity would page people for everything.
        assert_eq!(parse_severity_opt(Some("CRITICAL")), Err(()));
        assert_eq!(parse_severity_opt(Some("")), Err(()));
    }
    // ── An accepted write (ADR-115) ──────────────────────────────────────────────────

    /// A channel is created sealed: stored, listed, and its target never returned.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn creating_a_channel_stores_it_without_returning_its_config(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/notification-channels",
            &tok,
            Some(serde_json::json!({
                "name": "ops webhook",
                "config": { "kind": "webhook", "url": "http://10.0.0.9/hook/s3cr3t-path" },
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "notification_channels").await,
            1
        );

        let (status, list) = send(&st, "GET", "/api/v1/notification-channels", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{list}");
        assert!(
            !list.to_string().contains("s3cr3t-path"),
            "the list returned the channel's target"
        );
    }

    /// ADR-192: the test send is ACCEPTED (200) even when the channel cannot deliver — the failure
    /// is the answer, reported in the body — and the reason never carries the channel's URL, which
    /// is sealed at rest and never returned. `.invalid` is reserved (RFC 2606), so the lookup fails
    /// without anything leaving the machine. Works on a disabled channel, and an unknown id is 404.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn testing_a_channel_reports_the_failure_without_its_url(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, created) = send(
            &st,
            "POST",
            "/api/v1/notification-channels",
            &tok,
            Some(serde_json::json!({
                "name": "unreachable",
                "config": { "kind": "webhook", "url": "http://hooks.nonexistent.invalid/s3cr3t-path" },
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_owned();
        let (status, _) = send(
            &st,
            "PUT",
            &format!("/api/v1/notification-channels/{id}"),
            &tok,
            Some(serde_json::json!({ "enabled": false })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT);

        let (status, body) = send(
            &st,
            "POST",
            &format!("/api/v1/notification-channels/{id}/test"),
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["delivered"], false, "{body}");
        assert!(
            body["closed"].is_null(),
            "a webhook has no incident: {body}"
        );
        let error = body["error"].as_str().expect("a failure says why");
        assert!(!error.is_empty());
        for secret in ["s3cr3t-path", "nonexistent.invalid"] {
            assert!(
                !error.contains(secret),
                "the reason leaked {secret}: {error}"
            );
        }

        // ADR-195: the test is on the delivery log, as a failure on the network's side (the name
        // does not resolve, so nothing answered), with no secret in it either.
        let (status, log) = send(
            &st,
            "GET",
            &format!("/api/v1/notification-deliveries?channel={id}"),
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{log}");
        let rows = log.as_array().expect("a page is an array");
        assert_eq!(rows.len(), 1, "{log}");
        let row = &rows[0];
        assert_eq!(row["event"], "test", "{row}");
        assert_eq!(row["result"], "failed", "{row}");
        assert_eq!(row["side"], "network", "{row}");
        assert_eq!(row["channel_name"], "unreachable", "{row}");
        assert_eq!(row["channel_kind"], "webhook", "{row}");
        assert_eq!(row["attempts"], 1, "{row}");
        // ADR-269: the row says where it went - the scheme and host, never the path - and why.
        assert_eq!(
            row["destination"], "http://hooks.nonexistent.invalid",
            "{row}"
        );
        assert_eq!(row["route"], "test", "{row}");
        assert_eq!(row["route_rules"], serde_json::json!([]), "{row}");
        assert!(
            !log.to_string().contains("s3cr3t-path"),
            "the log leaked the path"
        );
        // The host is in `destination` and nowhere else: the error and the answer stay redacted.
        let mut rest = row.clone();
        rest.as_object_mut().unwrap().remove("destination");
        assert!(
            !rest.to_string().contains("nonexistent.invalid"),
            "the host leaked outside destination: {rest}"
        );
        // A filter naming no such side is refused, not answered with nothing.
        let (status, _) = send(
            &st,
            "GET",
            "/api/v1/notification-deliveries?side=elsewhere",
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
        // An operator may not read it (ManageSystem).
        let op = token(&st, yagra_common::Role::Operator);
        let (status, _) = send(&st, "GET", "/api/v1/notification-deliveries", &op, None).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);

        let (status, _) = send(
            &st,
            "POST",
            &format!("/api/v1/notification-channels/{}/test", Uuid::new_v4()),
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    }

    /// ADR-262 decision 14: the order is saved and listed, a rule created afterwards goes last, and
    /// an order naming a different set (stale, or with a duplicate) changes nothing.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_rule_order_is_saved_and_a_stale_one_changes_nothing(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use axum::http::StatusCode;
        let st = live_state(pool).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let mut ids = Vec::new();
        for name in ["a", "b", "c"] {
            let (status, created) = send(
                &st,
                "POST",
                "/api/v1/routing-rules",
                &tok,
                Some(serde_json::json!({ "name": name, "severity": null, "channel_ids": [] })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{created}");
            ids.push(created["id"].as_str().unwrap().to_owned());
        }
        let names = || async {
            let (_, list) = send(&st, "GET", "/api/v1/routing-rules", &tok, None).await;
            list.as_array()
                .unwrap()
                .iter()
                .map(|r| r["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(names().await, ["a", "b", "c"], "created last, listed last");

        let (status, body) = send(
            &st,
            "PUT",
            "/api/v1/routing-rules/order",
            &tok,
            Some(serde_json::json!({ "ids": [ids[2], ids[0], ids[1]] })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(names().await, ["c", "a", "b"]);

        let (status, _) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(serde_json::json!({ "name": "d", "severity": null, "channel_ids": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(names().await, ["c", "a", "b", "d"]);

        for (body, want, code) in [
            (
                serde_json::json!({ "ids": [ids[0]] }),
                StatusCode::CONFLICT,
                "rule_order_stale",
            ),
            (
                serde_json::json!({ "ids": [ids[0], ids[0], ids[1]] }),
                StatusCode::BAD_REQUEST,
                "invalid_order",
            ),
        ] {
            let (status, answer) = send(
                &st,
                "PUT",
                "/api/v1/routing-rules/order",
                &tok,
                Some(body.clone()),
            )
            .await;
            assert_eq!(status, want, "{body}: {answer}");
            assert_eq!(answer["error"]["code"].as_str(), Some(code), "{body}");
            assert_eq!(
                names().await,
                ["c", "a", "b", "d"],
                "{body} moved something"
            );
        }

        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, _) = send(
            &st,
            "PUT",
            "/api/v1/routing-rules/order",
            &viewer,
            Some(serde_json::json!({ "ids": [ids[0], ids[1], ids[2]] })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// ADR-193: a rule's definition is replaced in place — name, severity and channels — while
    /// its on/off switch stays where the operator left it. The checks are the create path's.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn editing_a_rule_replaces_its_definition_and_keeps_it_switched_off(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let mut channels = Vec::new();
        for name in ["first", "second"] {
            let (status, created) = send(
                &st,
                "POST",
                "/api/v1/notification-channels",
                &tok,
                Some(serde_json::json!({
                    "name": name,
                    "config": { "kind": "webhook", "url": "http://10.0.0.9/hook" },
                })),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::CREATED, "{created}");
            channels.push(created["id"].as_str().unwrap().to_owned());
        }
        let (status, created) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(serde_json::json!({
                "name": "everything", "severity": null, "channel_ids": [channels[0]],
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_owned();
        let (status, _) = send(
            &st,
            "PUT",
            &format!("/api/v1/routing-rules/{id}"),
            &tok,
            Some(serde_json::json!({ "enabled": false })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT);

        let path = format!("/api/v1/routing-rules/{id}/definition");
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({
                "name": "  criticals  ", "severity": "critical", "channel_ids": [channels[1]],
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
        let (status, list) = send(&st, "GET", "/api/v1/routing-rules", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{list}");
        let rule = &list[0];
        assert_eq!(rule["name"], "criticals", "{list}");
        assert_eq!(rule["severity"], "critical", "{list}");
        assert_eq!(
            rule["channel_ids"],
            serde_json::json!([channels[1]]),
            "{list}"
        );
        assert_eq!(
            rule["enabled"], false,
            "an edit switched the rule back on: {list}"
        );

        // The create path's checks, not a looser copy of them.
        for bad in [
            serde_json::json!({ "name": " ", "severity": null, "channel_ids": [] }),
            serde_json::json!({ "name": "x", "severity": "CRITICAL", "channel_ids": [] }),
        ] {
            let (status, body) = send(&st, "PUT", &path, &tok, Some(bad)).await;
            assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"]["code"], "invalid_rule", "{body}");
        }

        let (status, body) = send(
            &st,
            "PUT",
            &format!("/api/v1/routing-rules/{}/definition", Uuid::new_v4()),
            &tok,
            Some(serde_json::json!({ "name": "x", "severity": null, "channel_ids": [] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["error"]["code"], "rule_not_found", "{body}");
    }

    /// ADR-262: a rule keeps its window (an edit that omits it keeps it, a window naming no day is
    /// refused), and the catch-all's channels are written and read back.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_keeps_its_window_and_the_catch_all_is_set(pool: sqlx::PgPool) {
        let st = super::super::tests_support::live_state(pool).await;
        let tok = super::super::tests_support::token(&st, yagra_common::Role::Admin);
        let send = super::super::tests_support::send;
        let (status, ch) = send(
            &st,
            "POST",
            "/api/v1/notification-channels",
            &tok,
            Some(serde_json::json!({
                "name": "NOC mail",
                "config": { "kind": "webhook", "url": "http://10.0.0.9/hook" },
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{ch}");
        let ch = ch["id"].as_str().unwrap().to_owned();
        let window = serde_json::json!({
            "mode": "during", "days": [1, 2, 3, 4, 5], "start_minute": 510, "end_minute": 1040
        });
        let (status, created) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(serde_json::json!({ "name": "day", "channel_ids": [ch], "when": window })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_owned();
        let (status, _) = send(
            &st,
            "PUT",
            &format!("/api/v1/routing-rules/{id}/definition"),
            &tok,
            Some(serde_json::json!({ "name": "day desk", "channel_ids": [ch] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT);
        let (_, rules) = send(&st, "GET", "/api/v1/routing-rules", &tok, None).await;
        assert_eq!(rules[0]["name"], "day desk");
        assert_eq!(
            rules[0]["when"], window,
            "an edit without a window keeps it"
        );

        let (status, body) = send(
            &st,
            "PUT",
            &format!("/api/v1/routing-rules/{id}/definition"),
            &tok,
            Some(serde_json::json!({
                "name": "day", "channel_ids": [ch], "when": { "mode": "outside", "days": [] }
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            rules[0]["when_closed"], "next_rule",
            "a rule created without it passes a closed alert on, as before ADR-266"
        );

        // ADR-266: what the rule does while closed is written, kept by an edit that sends the
        // whole window without it, and changed by one that names it.
        let definition = format!("/api/v1/routing-rules/{id}/definition");
        let closed_now = || async {
            let (_, rules) = send(&st, "GET", "/api/v1/routing-rules", &tok, None).await;
            rules[0]["when_closed"].clone()
        };
        for (body, expected) in [
            (
                serde_json::json!({ "name": "day", "channel_ids": [ch], "when": window, "when_closed": "hold" }),
                "hold",
            ),
            (
                serde_json::json!({ "name": "day", "channel_ids": [ch], "when": window }),
                "hold",
            ),
            (
                serde_json::json!({ "name": "day", "channel_ids": [ch], "when_closed": "next_rule" }),
                "next_rule",
            ),
        ] {
            let (status, answer) = send(&st, "PUT", &definition, &tok, Some(body.clone())).await;
            assert_eq!(
                status,
                axum::http::StatusCode::NO_CONTENT,
                "{body} -> {answer}"
            );
            assert_eq!(closed_now().await, expected, "after {body}");
        }
        let (status, body) = send(
            &st,
            "PUT",
            &definition,
            &tok,
            Some(serde_json::json!({ "name": "day", "channel_ids": [ch], "when_closed": "drop" })),
        )
        .await;
        assert!(
            status.is_client_error(),
            "an unknown choice is refused: {body}"
        );

        let (status, _) = send(
            &st,
            "PUT",
            "/api/v1/routing-catch-all",
            &tok,
            Some(serde_json::json!({ "channel_ids": [ch] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT);
        let (status, read) = send(&st, "GET", "/api/v1/routing-catch-all", &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(read["channel_ids"], serde_json::json!([ch]));
    }

    /// ADR-266 decision 5: the dialog's week for a draft. Only the nodes the draft reaches are
    /// drawn, the edge of its hours lands on the minute, and the stretch after it says which rule
    /// decides: the rule below while the draft passes a closed alert on, the draft itself once it
    /// holds while closed. A new draft lists last, so a rule above that is always open takes every
    /// stretch from it - which the week shows rather than hides.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_draft_rule_week_draws_its_nodes_and_who_decides_each_stretch(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let site = yagra_base::pgtest::group(&pool, "Site A").await;
        yagra_base::pgtest::node(&pool, "ap1", 1, Some(site)).await;
        yagra_base::pgtest::node(&pool, "ap2", 2, Some(site)).await;
        yagra_base::pgtest::node(&pool, "core1", 3, None).await;
        let st = live_state(pool).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, ch) = send(
            &st,
            "POST",
            "/api/v1/notification-channels",
            &tok,
            Some(serde_json::json!({
                "name": "JSM",
                "config": { "kind": "webhook", "url": "http://10.0.0.9/hook" },
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{ch}");
        let ch = ch["id"].as_str().unwrap().to_owned();
        let mut ids = Vec::new();
        for name in ["Critical 8x5x5", "Critical"] {
            let (status, made) = send(
                &st,
                "POST",
                "/api/v1/routing-rules",
                &tok,
                Some(serde_json::json!({ "name": name, "channel_ids": [ch] })),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::CREATED, "{made}");
            ids.push(made["id"].as_str().unwrap().to_owned());
        }
        let (office, below) = (ids[0].clone(), ids[1].clone());

        let draft = |extra: &str| {
            format!(
                "/api/v1/routing-rules/preview?group_ids={site}&mode=during&days=1,2,3,4,5\
                 &start_minute=510&end_minute=1040&channel_ids={ch}{extra}"
            )
        };
        // Wednesday from 17:20, in minutes from Monday 00:00.
        let wed_evening = 2 * 1440 + 17 * 60 + 20;
        let decider_at = |body: &serde_json::Value, minute: u64| {
            body["rows"][0]["segments"]
                .as_array()
                .expect("segments")
                .iter()
                .find(|s| s["start"].as_u64() == Some(minute))
                .map(|s| (s["kind"].clone(), s["rule_id"].clone()))
        };
        let editing = format!("&rule_id={office}");
        let (status, passed) = send(&st, "GET", &draft(&editing), &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{passed}");
        assert_eq!(
            passed["rule_id"], office,
            "the edited rule's stretches carry its id"
        );
        assert_eq!(passed["rows"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            passed["rows"][0]["node_count"], 2,
            "the two nodes inside the folder, not the one outside"
        );
        assert_eq!(passed["default_zone"], "UTC");
        assert_eq!(
            decider_at(&passed, wed_evening - (17 * 60 + 20) + 8 * 60 + 30),
            Some((serde_json::json!("rules"), serde_json::json!(office))),
            "the draft decides from Wednesday 08:30"
        );
        assert_eq!(
            decider_at(&passed, wed_evening),
            Some((serde_json::json!("rules"), serde_json::json!(below))),
            "passed over at 17:20, the rule below decides"
        );
        assert!(passed["rows"][0]["now_minute"]
            .as_u64()
            .is_some_and(|m| m < 7 * 1440));

        let (status, held) = send(
            &st,
            "GET",
            &draft(&format!("{editing}&when_closed=hold")),
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{held}");
        assert_eq!(
            decider_at(&held, wed_evening),
            Some((serde_json::json!("held"), serde_json::json!(office))),
            "holding while closed, the draft keeps it from 17:20"
        );

        // A new rule lists last: the always-open rule above decides every stretch.
        let (status, new_rule) = send(&st, "GET", &draft(""), &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{new_rule}");
        assert_eq!(new_rule["rule_id"], Uuid::nil().to_string());
        let stretches = new_rule["rows"][0]["segments"]
            .as_array()
            .expect("segments");
        assert!(
            stretches
                .iter()
                .all(|s| s["rule_id"] == serde_json::json!(office)),
            "{new_rule}"
        );

        let (status, body) = send(
            &st,
            "GET",
            &format!("{}&rule_id={}", draft(""), Uuid::new_v4()),
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "{body}");
        let (status, body) = send(
            &st,
            "GET",
            "/api/v1/routing-rules/preview?mode=during&days=9",
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
    }

    /// ADR-259: a rule is created with tags (trimmed and de-duplicated the way a node's labels
    /// are), an edit that omits them keeps them, and a bad tag is refused with the node's code.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_is_created_with_tags_and_an_edit_without_them_keeps_them(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, created) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(serde_json::json!({
                "name": "rice", "severity": null,
                "tags": [" TeamA ", "TeamA", "APAC"], "channel_ids": [],
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_owned();
        let tags_now = || async {
            let (status, list) = send(&st, "GET", "/api/v1/routing-rules", &tok, None).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{list}");
            list.as_array().unwrap()[0]["tags"].clone()
        };
        assert_eq!(tags_now().await, serde_json::json!(["APAC", "TeamA"]));

        let path = format!("/api/v1/routing-rules/{id}/definition");
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "name": "rice", "severity": "critical", "channel_ids": [] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            tags_now().await,
            serde_json::json!(["APAC", "TeamA"]),
            "an edit that did not name tags widened the rule"
        );

        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "name": "rice", "severity": null, "tags": [" "], "channel_ids": [] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_tag", "{body}");
    }

    /// ADR-267: a rule asks for any of its tags unless told `all`; an edit that omits `tag_match`
    /// keeps the rule's own (an older client must not widen an "all" rule by saving it), and one
    /// that names it changes it.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_asking_for_every_tag_keeps_it_through_an_edit_that_omits_it(
        pool: sqlx::PgPool,
    ) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let create = |name: &str, tag_match: Option<&str>| {
            let mut body = serde_json::json!({
                "name": name, "severity": null, "tags": ["core", "24x7"], "channel_ids": [],
            });
            if let Some(m) = tag_match {
                body["tag_match"] = serde_json::json!(m);
            }
            body
        };
        let (status, plain) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(create("plain", None)),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{plain}");
        let (status, every) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(create("every", Some("all"))),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{every}");
        let every_id = every["id"].as_str().unwrap().to_owned();
        let list = || async {
            let (status, list) = send(&st, "GET", "/api/v1/routing-rules", &tok, None).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{list}");
            list
        };
        let match_of = |list: &serde_json::Value, name: &str| {
            list.as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == name)
                .expect("rule")["tag_match"]
                .clone()
        };
        let now = list().await;
        assert_eq!(match_of(&now, "plain"), "any", "omitted on a create = any");
        assert_eq!(match_of(&now, "every"), "all");

        let path = format!("/api/v1/routing-rules/{every_id}/definition");
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({ "name": "every", "severity": null, "channel_ids": [] })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            match_of(&list().await, "every"),
            "all",
            "an edit that did not name tag_match widened the rule"
        );
        let (status, body) = send(
            &st,
            "PUT",
            &path,
            &tok,
            Some(serde_json::json!({
                "name": "every", "severity": null, "channel_ids": [], "tag_match": "any",
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
        assert_eq!(match_of(&list().await, "every"), "any");
        let (status, _) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(create("bad", Some("most"))),
        )
        .await;
        assert!(
            status.is_client_error(),
            "an unknown tag_match is refused, got {status}"
        );
    }

    /// ADR-259 Inc.2: a tag is counted once per node that carries it among its effective labels —
    /// inherited from a folder two levels up counts, a node that refuses it does not — and the
    /// reach of several tags counts each node once.
    #[test]
    fn node_tags_count_effective_labels_and_reach_counts_each_node_once() {
        use yagra_base::repo::NodeLabelRow;
        let (region, site) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let resolver = crate::inventory::tagres::TagResolver::build(vec![
            (region, None, vec!["TeamA".to_owned()], vec![]),
            (site, Some(region), vec![], vec![]),
        ]);
        let row = |group, own: &[&str], refused: &[&str]| NodeLabelRow {
            group_id: group,
            tags: own.iter().map(|s| (*s).to_owned()).collect(),
            tags_excluded: refused.iter().map(|s| (*s).to_owned()).collect(),
        };
        let rows = [
            row(Some(site), &["core"], &[]),
            row(Some(site), &[], &[]),
            row(Some(site), &[], &["TeamA"]),
            row(None, &["core"], &[]),
        ];
        let reach = Reach {
            tags: vec!["TeamA".to_owned(), "core".to_owned()],
            zones: [(site, "Asia/Tokyo".to_owned())].into_iter().collect(),
            default_zone: "UTC".to_owned(),
            ..Reach::default()
        };
        let got = count_node_tags(&rows, &resolver, Some(&reach));
        assert_eq!(
            got.tags,
            vec![
                NodeTag {
                    tag: "TeamA".to_owned(),
                    nodes: 2,
                    ..NodeTag::default()
                },
                NodeTag {
                    tag: "core".to_owned(),
                    nodes: 2,
                    ..NodeTag::default()
                },
            ],
            "most-carried first, then by name"
        );
        assert_eq!(
            got.reach,
            Some(3),
            "the node carrying both counts once; the one refusing TeamA and carrying nothing else counts none"
        );
        // ADR-262 decision 11: the two reached nodes in `site` keep Tokyo time, the ungrouped one
        // falls back to the default.
        let zone = |z: &str, nodes, default| ReachZone {
            zone: z.to_owned(),
            nodes,
            default,
        };
        assert_eq!(
            count_node_tags(&rows, &resolver, Some(&reach)).reach_zones,
            Some(vec![zone("Asia/Tokyo", 2, false), zone("UTC", 1, true)]),
            "most nodes first, the default marked"
        );
        assert_eq!(count_node_tags(&rows, &resolver, None).reach, None);
        assert_eq!(count_node_tags(&rows, &resolver, None).reach_zones, None);
        // A folder reaches every node filed in it, and a node a tag also reaches counts once
        // (ADR-262): the three in `site`, plus the ungrouped node carrying `core`.
        let mixed = Reach {
            tags: vec!["core".to_owned()],
            folders: Some([site].into_iter().collect()),
            join: crate::alerts::applies_to::Join::Or,
            tag_match: crate::alerts::applies_to::TagMatch::Any,
            ..Reach::default()
        };
        let got = count_node_tags(&rows, &resolver, Some(&mixed));
        assert_eq!(got.reach, Some(4));
        let parts = ReachParts {
            by_folder: 3,
            by_tag: 2,
            both: 1,
        };
        assert_eq!(got.reach_parts, Some(parts), "how the two lists overlap");
        // ADR-262 decision 10: joined by `and`, only the node in `site` carrying `core` is reached,
        // and the overlap is the same whatever the join.
        let both = Reach {
            join: crate::alerts::applies_to::Join::And,
            ..mixed
        };
        let got = count_node_tags(&rows, &resolver, Some(&both));
        assert_eq!(got.reach, Some(1));
        assert_eq!(got.reach_parts, Some(parts));
        assert_eq!(
            count_node_tags(&rows, &resolver, Some(&reach)).reach_parts,
            None,
            "tags alone have nothing to overlap with"
        );
        // ADR-267: asking for every tag, only the node carrying both (core of its own, TeamA from
        // two folders up) is reached; the ungrouped `core` node and the inheriting one are not.
        let every = Reach {
            tag_match: crate::alerts::applies_to::TagMatch::All,
            ..reach
        };
        assert_eq!(
            count_node_tags(&rows, &resolver, Some(&every)).reach,
            Some(1)
        );
        assert_eq!(
            reach_tags(" TeamA \n\ncore\n"),
            vec!["TeamA".to_owned(), "core".to_owned()]
        );
    }

    /// ADR-259 Inc.2: the tag list is served to an Admin with the reach it was asked for, and
    /// refused to an Operator — the routing screen's own permission.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn node_tags_are_listed_for_an_admin_and_refused_to_an_operator(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let folder = yagra_base::pgtest::group(&pool, "Tokyo").await;
        assert!(yagra_base::groups::GroupRepo::new(pool.clone())
            .set_tags(folder, &["TeamA".to_owned()], &[])
            .await
            .expect("tags"));
        yagra_base::pgtest::node(&pool, "core-01", 1, Some(folder)).await;
        yagra_base::pgtest::node(&pool, "edge-01", 2, None).await;
        let st = live_state(pool).await;
        let admin = token(&st, yagra_common::Role::Admin);
        let (status, body) = send(
            &st,
            "GET",
            "/api/v1/node-tags?reach=TeamA%0Acore",
            &admin,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        // The reached node's folder sets no zone, so it keeps the deployment's default (ADR-262
        // decision 11) - UTC, since none is set either.
        assert_eq!(
            body,
            serde_json::json!({
                // ADR-263: where the tag is named. The folder carries it; no node does itself.
                "tags": [{
                    "tag": "TeamA", "nodes": 1, "own": 0, "folders": 1,
                    "refusals": 0, "rules": 0, "exceptions": 0, "registered": false,
                }],
                "reach": 1,
                "reach_zones": [{ "zone": "UTC", "nodes": 1, "default": true }],
            })
        );
        let operator = token(&st, yagra_common::Role::Operator);
        let (status, _) = send(&st, "GET", "/api/v1/node-tags", &operator, None).await;
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    }

    /// ADR-200 Inc.28: the default route is reported by kind, and `configured` follows the kinds.
    /// The three shapes an environment can produce: nothing, a webhook alone, both.
    #[test]
    fn the_default_route_is_reported_by_kind_only() {
        use crate::alerts::notify::DefaultRouteKind::{Email, Webhook};
        let cases: [(&[_], serde_json::Value); 3] = [
            (&[], serde_json::json!({ "configured": false, "kinds": [] })),
            (
                &[Webhook],
                serde_json::json!({ "configured": true, "kinds": ["webhook"] }),
            ),
            (
                &[Webhook, Email],
                serde_json::json!({ "configured": true, "kinds": ["webhook", "email"] }),
            ),
        ];
        for (kinds, want) in cases {
            let got = serde_json::to_value(NotificationDefaultRoute::of(kinds)).unwrap();
            assert_eq!(got, want, "{kinds:?}");
        }
    }

    /// ADR-200 Inc.28, through the router: the kinds a core's notifier reports are what an
    /// administrator reads, with the documented 200.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_default_route_answers_what_the_notifier_holds(pool: sqlx::PgPool) {
        use crate::alerts::notify::DefaultRouteKind::{Email, Webhook};
        use crate::api::tests_support::{live_state_with_default_route, send, token};
        let path = "/api/v1/notification-default-route";
        let st = live_state_with_default_route(pool, vec![Webhook, Email]).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, body) = send(&st, "GET", path, &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(
            body,
            serde_json::json!({ "configured": true, "kinds": ["webhook", "email"] })
        );
    }

    /// ADR-263: the list carries where each tag is named, and a tag nobody carries but a rule
    /// still names is listed last with `nodes` 0.
    #[test]
    fn the_tag_list_adds_where_each_tag_is_named() {
        use yagra_base::tag_catalog::TagUses;
        let mut tags = vec![NodeTag {
            tag: "core".to_owned(),
            nodes: 3,
            ..NodeTag::default()
        }];
        let uses = [
            (
                "core".to_owned(),
                TagUses {
                    nodes: 1,
                    folders: 1,
                    ..TagUses::default()
                },
            ),
            (
                "TeamA".to_owned(),
                TagUses {
                    rules: 2,
                    ..TagUses::default()
                },
            ),
        ]
        .into_iter()
        .collect();
        with_places(&mut tags, uses);
        assert_eq!(
            tags,
            vec![
                NodeTag {
                    tag: "core".to_owned(),
                    nodes: 3,
                    own: 1,
                    folders: 1,
                    ..NodeTag::default()
                },
                NodeTag {
                    tag: "TeamA".to_owned(),
                    rules: 2,
                    ..NodeTag::default()
                },
            ]
        );
    }

    /// ADR-263: a rename is accepted and reaches the node and the rule that named the tag; a
    /// delete that would widen that rule is refused and changes nothing; an Operator is refused.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_tag_is_renamed_everywhere_and_a_delete_that_widens_a_rule_is_refused(
        pool: sqlx::PgPool,
    ) {
        use crate::api::tests_support::{live_state, send, token};
        use axum::http::StatusCode;
        let node = yagra_base::pgtest::node(&pool, "core-01", 1, None).await;
        sqlx::query("UPDATE nodes SET tags = ARRAY['TeamA'] WHERE id = $1")
            .bind(node)
            .execute(&pool)
            .await
            .expect("label");
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let (status, created) = send(
            &st,
            "POST",
            "/api/v1/routing-rules",
            &tok,
            Some(serde_json::json!({
                "name": "team a", "severity": null, "channel_ids": [], "tags": ["TeamA"],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");

        let operator = token(&st, yagra_common::Role::Operator);
        let (status, _) = send(
            &st,
            "POST",
            "/api/v1/node-tags/rename",
            &operator,
            Some(serde_json::json!({ "from": "TeamA", "to": "TeamB" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, same) = send(
            &st,
            "POST",
            "/api/v1/node-tags/rename",
            &tok,
            Some(serde_json::json!({ "from": "TeamA", "to": " TeamA " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{same}");

        let (status, done) = send(
            &st,
            "POST",
            "/api/v1/node-tags/rename",
            &tok,
            Some(serde_json::json!({ "from": "TeamA", "to": "TeamB" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(
            (done["nodes"].as_u64(), done["rules"].as_u64()),
            (Some(1), Some(1))
        );
        let node_tags: Vec<String> = sqlx::query_scalar("SELECT tags FROM nodes WHERE id = $1")
            .bind(node)
            .fetch_one(&pool)
            .await
            .expect("node");
        assert_eq!(node_tags, vec!["TeamB".to_owned()]);

        let (status, listed) = send(&st, "GET", "/api/v1/node-tags", &tok, None).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert_eq!(listed["tags"][0]["tag"], "TeamB");
        assert_eq!(listed["tags"][0]["rules"], 1);

        let (status, refused) = send(
            &st,
            "POST",
            "/api/v1/node-tags/delete",
            &tok,
            Some(serde_json::json!({ "tag": "TeamB" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        let rule_tags: Vec<String> = sqlx::query_scalar("SELECT tags FROM routing_rules")
            .fetch_one(&pool)
            .await
            .expect("rule");
        assert_eq!(
            rule_tags,
            vec!["TeamB".to_owned()],
            "a refused delete writes nothing"
        );

        // A label written verbatim (a config bundle import does not trim) is matched as stored:
        // trimming the request would match nothing and answer 200 with every count zero.
        sqlx::query("UPDATE nodes SET tags = ARRAY[' padded'] WHERE id = $1")
            .bind(node)
            .execute(&pool)
            .await
            .expect("padded label");
        let (status, gone) = send(
            &st,
            "POST",
            "/api/v1/node-tags/delete",
            &tok,
            Some(serde_json::json!({ "tag": " padded" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{gone}");
        assert_eq!(gone["nodes"].as_u64(), Some(1), "{gone}");
    }

    /// ADR-263 Inc.2: an Admin's register is accepted and the tag is listed with nothing carrying
    /// it; registering it twice is still 204; an Operator may not register but may read the names
    /// the tag fields suggest, and a Viewer may read neither.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_tag_is_registered_by_an_admin_and_suggested_to_an_operator(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use axum::http::StatusCode;
        let st = live_state(pool).await;
        let admin = token(&st, yagra_common::Role::Admin);
        let operator = token(&st, yagra_common::Role::Operator);
        let viewer = token(&st, yagra_common::Role::Viewer);
        let body = || Some(serde_json::json!({ "tag": " TeamC " }));

        let (status, _) = send(&st, "POST", "/api/v1/node-tags", &operator, body()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, refused) = send(
            &st,
            "POST",
            "/api/v1/node-tags",
            &admin,
            Some(serde_json::json!({ "tag": "   " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        for _ in 0..2 {
            let (status, answer) = send(&st, "POST", "/api/v1/node-tags", &admin, body()).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        }

        let (status, listed) = send(&st, "GET", "/api/v1/node-tags", &admin, None).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert_eq!(
            listed["tags"],
            serde_json::json!([{
                "tag": "TeamC", "nodes": 0, "own": 0, "folders": 0,
                "refusals": 0, "rules": 0, "exceptions": 0, "registered": true,
            }]),
        );

        let (status, names) = send(&st, "GET", "/api/v1/registered-tags", &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{names}");
        assert_eq!(names, serde_json::json!({ "tags": ["TeamC"] }));
        let (status, _) = send(&st, "GET", "/api/v1/registered-tags", &viewer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}
