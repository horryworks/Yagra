// SPDX-License-Identifier: AGPL-3.0-only
//! Who gets told — the delivery half of the alert module (ADR-083).
//!
//! Routing rules, template selection, and the four channels (Webhook / PagerDuty / JSM /
//! Email) with their vendor wire formats and the SSRF guard. Takes a [`super::NotifyAction`] and
//! turns it into an outbound request; **it holds no engine state**, which is the property that made
//! ADR-083's split provably behaviour-free and the one to preserve. (It calls one pure function of
//! the engine crate, `members_by_border`.)
//!
//! The neighbouring notification modules and what each owns: [`crate::alerts::notifications`] the stored
//! channel and routing rows, [`crate::alerts::notify_facts`] the facts a template may reference,
//! [`crate::alerts::notify_render`] the rendering itself. This module is the dispatcher over them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use uuid::Uuid;
use yagra_alert::{
    Alert, DedupKey, DeliveryFailure, DispatchOutcome, DispatchReport, Dispatcher, Notification,
    NotifyChannel, NotifyError, Redelivered, Redelivery, ResolveSent, RetryPolicy, Subject,
};
use yagra_common::{
    is_ssrf_blocked, AlertFacts, CheckId, Direction, NodeId, NotifyEvent, Severity,
};

use crate::alerts::delivery_hours::{HeldEvent, HeldRow, HeldStore};
use crate::alerts::notification_log::{DeliveryLog, DeliveryRecord, DeliveryRoute, DeliveryRule};
use crate::alerts::notifications::{ChannelConfig, ChannelKind, OpenChannel, RoutingRule};
use crate::alerts::notify_facts::{context_for, node_ids_for, with_links, AlertFactsSource};
use crate::alerts::notify_render::{body_must_be_json, render_with_fallback, ChannelTemplate};
use crate::alerts::notify_retry::{RetryRow, RetryStore, RetryTarget};
use crate::alerts::rule_time::{decide_at, next_change, RouteNow, RuleClock};

use super::NotifyAction;

/// A Webhook [`NotifyChannel`]: POSTs the alert JSON to a configured URL.
pub struct WebhookChannel {
    http: reqwest::Client,
    url: String,
    secrets: Secrets,
}

impl WebhookChannel {
    #[must_use]
    pub fn new(url: String) -> Self {
        // A webhook endpoint that 30x-redirects to a loopback/metadata address is an escalation
        // vector, so core never follows a redirect on the notification path.
        Self {
            http: hardened_client(),
            secrets: Secrets::of_url(&url),
            url,
        }
    }
}

/// Whether a webhook target must be refused (SSRF, runtime/defense-in-depth alongside the API-edge
/// [`crate::api`] check). An IP-literal host is judged directly; a hostname is resolved and refused
/// only if **every** answer is blocked. A DNS failure is *not* treated as blocked — the POST then
/// fails naturally and is reported as a delivery error.
async fn webhook_target_blocked(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return true;
    };
    if let Some(ip) = yagra_common::host_ip(host) {
        return is_ssrf_blocked(ip);
    }
    let port = url
        .port_or_known_default()
        .unwrap_or(if url.scheme() == "https" { 443 } else { 80 });
    match tokio::net::lookup_host((host, port)).await {
        Ok(addrs) => {
            let addrs: Vec<_> = addrs.collect();
            !addrs.is_empty() && addrs.iter().all(|a| is_ssrf_blocked(a.ip()))
        }
        Err(_) => false,
    }
}

#[async_trait]
impl NotifyChannel for WebhookChannel {
    async fn deliver(&self, notification: &Notification) -> Result<(), NotifyError> {
        // SSRF guard at delivery time (the API edge validates the configured URL, but DNS can
        // change between config and delivery): refuse a target whose every resolved address is
        // blocked before any request leaves core.
        if let Ok(url) = reqwest::Url::parse(&self.url) {
            if webhook_target_blocked(&url).await {
                return Err(
                    DeliveryFailure::yagra("webhook target address is not allowed (SSRF)").into(),
                );
            }
        }
        let resp = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .body(notification.payload.clone())
            .send()
            .await
            .map_err(delivery_error)?;
        // No `Retry-After` here, unlike the vendor channels: a webhook's 429 waits the ordinary
        // backoff, and a longer wait would only lengthen ADR-104's worst case.
        if resp.status().is_success() {
            return Ok(());
        }
        Err(refusal(resp, &self.secrets).await.into())
    }

    /// A webhook hears an update as one more POST: its body says `"event": "update"` and carries
    /// every node now rolled up into the outage (ADR-270 decision 3).
    async fn deliver_update(
        &self,
        notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        self.deliver(notification).await?;
        Ok(ResolveSent::Sent)
    }
}

/// The dedup identity string sent to lifecycle-aware vendors: PagerDuty `dedup_key` and
/// JSM `alias`. Stable across restarts (check ids are UUIDv5), so a resolve always finds
/// the incident its fire created.
///
/// `pub(crate)` because a notification template exposes it as `{{ dedup_key }}` (ADR-039): an
/// operator correlating what Yagra sent with what the vendor shows needs the same string, and two
/// spellings of it would drift.
pub(crate) fn dedup_string(key: &yagra_alert::DedupKey) -> String {
    // `Subject`'s Display renders a node as a bare UUID, so a node alert's dedup string is
    // byte-identical to what it was before subjects existed — an incident opened by an older
    // core still closes. A pool renders as `pool:<name>`.
    format!(
        "yagra:{}:{}:{}",
        key.subject,
        key.check,
        key.severity.as_str()
    )
}

/// The outbound client every notification channel uses: bounded timeout, **no redirect
/// following** (SSRF). A build failure keeps the no-redirect policy — see [`yagra_base::http::client`],
/// which is where that became true; the fallback that used to be written here followed redirects.
fn hardened_client() -> reqwest::Client {
    yagra_base::http::client(
        std::time::Duration::from_secs(10),
        yagra_base::http::Redirects::None,
    )
}

/// A failed HTTP delivery as the text an operator may read (ADR-192).
///
/// **The URL is taken out first.** reqwest's `Display` names the URL it was sending to, and a
/// webhook URL routinely carries its own secret (`.../hooks/T0/B0/XXXX`): the configured URL is
/// sealed at rest and never returned by the API, so it must not come back through an error message
/// either - nor go into a log line. The source chain is then appended, because the top-level text
/// alone ("error sending request") does not say whether DNS, the TCP connect or TLS was the part
/// that failed, which is the one thing an operator testing a channel needs to know.
///
/// **The host is then taken out of the chain**, because a cause can name it on its own: rustls's
/// "certificate not valid for name \"hooks.example.com\"" is the host the sealed URL points at.
///
/// **Which side failed** (ADR-195 decision 1): a request that could not be built is Yagra's; one
/// that carries a status was answered by the remote; everything else - a timeout, a refused
/// connection, DNS, TLS - never got an answer, which is the network between the two.
fn delivery_error(e: reqwest::Error) -> NotifyError {
    use std::error::Error as _;
    let host = e
        .url()
        .and_then(|u| u.host_str())
        .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_owned())
        .filter(|h| !h.is_empty());
    let status = e.status().map(|s| s.as_u16());
    let builder = e.is_builder();
    let timeout = e.is_timeout();
    let e = e.without_url();
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    if let Some(host) = host {
        text = text.replace(&host, "<host>");
    }
    if timeout && !text.contains("timed out") {
        text.push_str(" (timed out)");
    }
    let failure = if builder {
        DeliveryFailure::yagra(text)
    } else if status.is_some() {
        DeliveryFailure::remote(status, text, None)
    } else {
        DeliveryFailure::network(text)
    };
    failure.into()
}

/// The longest `destination` the delivery log keeps; an email's recipient list is the one that can
/// run long.
const DESTINATION_MAX: usize = 256;

/// Where a channel sends, with every secret left out (ADR-269 decision 2): a webhook's scheme and
/// host (its path and query are often the key), a vendor API's scheme, host and path with every
/// token-like segment replaced, an email's recipients. Never a key, a password, a query string or
/// a login in the URL. `None` for an address that does not parse.
pub(crate) fn destination_of(config: &ChannelConfig) -> Option<String> {
    let text = match config {
        ChannelConfig::Webhook { url } => url_origin(url)?,
        ChannelConfig::PagerDuty { api_url, .. } => {
            url_without_tokens(api_url.as_deref().unwrap_or(PAGERDUTY_DEFAULT_URL))?
        }
        ChannelConfig::Jsm { api_url, .. } => url_without_tokens(api_url)?,
        ChannelConfig::Email { to, .. } => to.trim().to_owned(),
    };
    (!text.is_empty()).then(|| text.chars().take(DESTINATION_MAX).collect())
}

/// A URL's scheme, host and port - nothing of its login, path or query.
fn url_origin(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    })
}

/// [`url_origin`] and the path, each token-like segment replaced by `...` (the rule
/// [`Secrets::of_url`] redacts by). Used only for the vendor APIs, whose path is the API's own.
fn url_without_tokens(url: &str) -> Option<String> {
    let origin = url_origin(url)?;
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let path: Vec<&str> = parsed
        .path_segments()
        .map(|segments| {
            segments
                .filter(|seg| !seg.is_empty())
                .map(|seg| if looks_like_a_token(seg) { "..." } else { seg })
                .collect()
        })
        .unwrap_or_default();
    Some(if path.is_empty() {
        origin
    } else {
        format!("{origin}/{}", path.join("/"))
    })
}

/// The strings a channel must never let out through a delivery log's response text: its URL, the
/// host it points at, a webhook's path tokens, a vendor key, an SMTP login (ADR-195 decision 2).
/// The host does reach the log, in a column of its own (`destination`, which ADR-269 decision 2
/// shows to Admins); it is still blanked here, inside text a remote wrote.
///
/// A remote's error body is the reason this exists. Some services echo the request back when they
/// refuse it, and the request carried the key in a header or the routing key in the body.
#[derive(Debug, Clone, Default)]
pub(crate) struct Secrets(Vec<String>);

/// Which path segments are treated as tokens: `/hooks/T0/B0/XXXX`-style URLs put the secret in the
/// path. A segment this long is a token; so is a shorter one of at least [`TOKEN_WITH_DIGIT_MIN`]
/// characters that contains a digit. The API's own words (`v2`, `alerts`, `services`) stay readable.
const TOKEN_MIN: usize = 16;
const TOKEN_WITH_DIGIT_MIN: usize = 8;

fn looks_like_a_token(segment: &str) -> bool {
    let len = segment.chars().count();
    len >= TOKEN_MIN || (len >= TOKEN_WITH_DIGIT_MIN && segment.chars().any(|c| c.is_ascii_digit()))
}

impl Secrets {
    /// The secrets in a URL: the whole URL, its host, its query, and every long path segment.
    pub(crate) fn of_url(url: &str) -> Self {
        let mut out = Self::default();
        out.push(url);
        if let Ok(parsed) = reqwest::Url::parse(url) {
            if let Some(host) = parsed.host_str() {
                out.push(host.trim_start_matches('[').trim_end_matches(']'));
            }
            if let Some(query) = parsed.query() {
                out.push(query);
            }
            if let Some(segments) = parsed.path_segments() {
                for seg in segments {
                    if looks_like_a_token(seg) {
                        out.push(seg);
                    }
                }
            }
        }
        out
    }

    /// The same, plus one more secret (a key, a password).
    pub(crate) fn with(mut self, secret: &str) -> Self {
        self.push(secret);
        self
    }

    fn push(&mut self, secret: &str) {
        let secret = secret.trim();
        if !secret.is_empty() {
            self.0.push(secret.to_owned());
        }
    }

    /// `text` with every secret replaced. Longest first, so a URL is replaced whole before its
    /// host would leave the rest of it behind.
    pub(crate) fn redact(&self, text: &str) -> String {
        let mut secrets: Vec<&String> = self.0.iter().collect();
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let mut out = text.to_owned();
        for secret in secrets {
            out = out.replace(secret.as_str(), "<redacted>");
        }
        out
    }
}

/// How much of a refusal's body is read off the wire. The rest is never downloaded, so a remote
/// answering with megabytes costs nothing.
const RESPONSE_READ_MAX_BYTES: usize = 4096;
/// How much of it is kept, in characters (ADR-195 decision 2).
pub(crate) const RESPONSE_KEEP_MAX_CHARS: usize = 512;

/// A non-2xx answer as a [`DeliveryFailure`]: the status, and the start of what the remote said,
/// with this channel's secrets taken out.
///
/// The body is where a vendor says *why* - "Key format is not valid", "Invalid routing key" -
/// which is the difference between "JSM refused" and "JSM refused because the key is wrong".
async fn refusal(mut resp: reqwest::Response, secrets: &Secrets) -> DeliveryFailure {
    let status = resp.status();
    let mut body = Vec::new();
    while body.len() < RESPONSE_READ_MAX_BYTES {
        match resp.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) | Err(_) => break,
        }
    }
    body.truncate(RESPONSE_READ_MAX_BYTES);
    let failure = DeliveryFailure::remote(
        Some(status.as_u16()),
        format!("unexpected status {status}"),
        response_excerpt(&body, secrets),
    );
    if http_status_may_pass(status) {
        failure.retry_later(None)
    } else {
        failure
    }
}

/// Whether an HTTP refusal is the remote's state rather than its judgement of the request: too
/// busy, too slow, or broken. Every other 4xx would be refused the same way later (ADR-295).
fn http_status_may_pass(status: reqwest::StatusCode) -> bool {
    status.is_server_error()
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// The kept part of a response body: valid text, control characters flattened, secrets taken out,
/// then cut at [`RESPONSE_KEEP_MAX_CHARS`]. Redacting before cutting, so a secret straddling the
/// cut cannot leave its first half behind. `None` for an empty body.
pub(crate) fn response_excerpt(body: &[u8], secrets: &Secrets) -> Option<String> {
    let text: String = String::from_utf8_lossy(body)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = secrets.redact(text.trim());
    if text.is_empty() {
        return None;
    }
    Some(truncate_chars(&text, RESPONSE_KEEP_MAX_CHARS))
}

/// Map a vendor API response to the channel result. A 429 carries its `Retry-After` in the failure,
/// and the dispatcher waits it out between attempts rather than inside one (ADR-295).
/// `also_ok` admits one vendor-specific extra status (e.g. JSM close → 404 = already
/// closed, which must read as success for idempotency).
async fn vendor_response(
    resp: reqwest::Response,
    also_ok: Option<reqwest::StatusCode>,
    secrets: &Secrets,
) -> Result<(), NotifyError> {
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let wait_secs = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(2);
        let mut failure = refusal(resp, secrets).await;
        "rate limited (429)".clone_into(&mut failure.message);
        return Err(failure
            .retry_later(Some(std::time::Duration::from_secs(wait_secs)))
            .into());
    }
    if status.is_success() || also_ok.is_some_and(|s| s == status) {
        return Ok(());
    }
    Err(refusal(resp, secrets).await.into())
}

/// PagerDuty Events API v2 [`NotifyChannel`]: `trigger` on fire, `resolve` on recovery,
/// correlated by `dedup_key`. The routing key is a secret — never logged.
pub struct PagerDutyChannel {
    http: reqwest::Client,
    url: String,
    routing_key: String,
    secrets: Secrets,
}

/// Default (US) Events API v2 endpoint; EU tenants override via the channel config.
const PAGERDUTY_DEFAULT_URL: &str = "https://events.pagerduty.com/v2/enqueue";

impl PagerDutyChannel {
    #[must_use]
    pub fn new(routing_key: String, api_url: Option<String>) -> Self {
        let url = api_url.unwrap_or_else(|| PAGERDUTY_DEFAULT_URL.to_owned());
        Self {
            http: hardened_client(),
            secrets: Secrets::of_url(&url).with(&routing_key),
            url,
            routing_key,
        }
    }

    async fn send_event(
        &self,
        action: &str,
        notification: &Notification,
        with_payload: bool,
    ) -> Result<(), NotifyError> {
        if let Ok(url) = reqwest::Url::parse(&self.url) {
            if webhook_target_blocked(&url).await {
                return Err(DeliveryFailure::yagra(
                    "PagerDuty target address is not allowed (SSRF)",
                )
                .into());
            }
        }
        let body = pagerduty_body(&self.routing_key, action, notification, with_payload);
        let resp = self
            .http
            .post(&self.url)
            .json(&body)
            .send()
            .await
            .map_err(delivery_error)?;
        vendor_response(resp, None, &self.secrets).await
    }
}

/// The Events API v2 request body (pure — unit-tested against the wire contract).
fn pagerduty_body(
    routing_key: &str,
    action: &str,
    notification: &Notification,
    with_payload: bool,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "routing_key": routing_key,
        "event_action": action,
        "dedup_key": dedup_string(&notification.dedup_key),
    });
    if with_payload {
        // custom_details carries the full alert JSON (payload is pre-rendered JSON text).
        let mut details: serde_json::Value =
            serde_json::from_str(&notification.payload).unwrap_or(serde_json::Value::Null);
        // The node's effective labels, under a namespaced key so a PagerDuty event rule can match
        // on them — `custom_details.yagra_tags contains JAPAN` (ADR-135 inc. 2).
        //
        // 🚨 **This was an object keyed by tag name until ADR-135 inc. 2 and is now an array.**
        // A rule written against `custom_details.yagra_tags.region` stops matching, the incident
        // is still created, and it routes to the default — no error anywhere. Nothing in this
        // repository can detect that, which is why it is in the release notes; the lab has no
        // PagerDuty channel to observe it on (ADR-083's remnant).
        //
        // ⚠️ **Only when the body is a JSON object.** The body may be an operator's template
        // output, which is theirs; inserting into a scalar or an array would mean replacing what
        // they wrote rather than adding beside it. A template that wants tags in some other shape
        // already has the `{{ tags }}` variable.
        if !notification.tags.is_empty() {
            if let Some(obj) = details.as_object_mut() {
                obj.insert(
                    "yagra_tags".to_owned(),
                    serde_json::json!(notification.tags),
                );
            }
        }
        body["payload"] = serde_json::json!({
            "summary": truncate_chars(&notification.summary, 1024),
            "source": notification.dedup_key.subject.to_string(),
            "severity": pagerduty_severity(notification.severity),
            "custom_details": details,
        });
        // The incident's "View in Yagra" link (ADR-260). Outside the payload, so it is added
        // whether the payload is the built-in JSON or an operator's template.
        if let Some(link) = &notification.link {
            body["client"] = serde_json::Value::from("Yagra");
            body["client_url"] = serde_json::Value::from(link.as_str());
        }
    }
    body
}

#[async_trait]
impl NotifyChannel for PagerDutyChannel {
    async fn deliver(&self, notification: &Notification) -> Result<(), NotifyError> {
        self.send_event("trigger", notification, true).await
    }

    async fn deliver_resolve(
        &self,
        notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        // Resolve needs only the dedup_key; PD ignores unknown keys (idempotent).
        self.send_event("resolve", notification, false).await?;
        Ok(ResolveSent::Sent)
    }

    // No `deliver_update` (ADR-270 decision 3): the Events API adds to an alert only through
    // another `trigger` on its `dedup_key`, and when a person has resolved the incident by hand
    // that trigger opens it again and pages. The trait's default sends nothing, so the members
    // PagerDuty hears about are the ones the border's own fire carried.
}

/// JSM Alerts (Opsgenie-compatible) [`NotifyChannel`]: create alert on fire (dedup via
/// `alias`), close-by-alias on recovery. The GenieKey is a secret — never logged.
pub struct JsmChannel {
    http: reqwest::Client,
    api_url: String,
    api_key: String,
    secrets: Secrets,
}

impl JsmChannel {
    #[must_use]
    pub fn new(api_url: String, api_key: String) -> Self {
        let api_url = api_url.trim_end_matches('/').to_owned();
        Self {
            http: hardened_client(),
            // The JSM API URL is a public endpoint and its path is the API's own, so only the host
            // and the key are secret here - but `of_url` costs nothing to apply uniformly.
            secrets: Secrets::of_url(&api_url).with(&api_key),
            api_url,
            api_key,
        }
    }

    async fn guard(&self, url: &str) -> Result<(), NotifyError> {
        if let Ok(url) = reqwest::Url::parse(url) {
            if webhook_target_blocked(&url).await {
                return Err(
                    DeliveryFailure::yagra("JSM target address is not allowed (SSRF)").into(),
                );
            }
        }
        Ok(())
    }
}

#[async_trait]
impl NotifyChannel for JsmChannel {
    async fn deliver(&self, notification: &Notification) -> Result<(), NotifyError> {
        let url = format!("{}/alerts", self.api_url);
        self.guard(&url).await?;
        let resp = self
            .http
            .post(&url)
            .header("authorization", format!("GenieKey {}", self.api_key))
            .json(&jsm_create_body(notification))
            .send()
            .await
            .map_err(delivery_error)?;
        vendor_response(resp, None, &self.secrets).await
    }

    async fn deliver_resolve(
        &self,
        notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        let url = jsm_close_url(&self.api_url, notification);
        self.guard(&url).await?;
        let resp = self
            .http
            .post(&url)
            .header("authorization", format!("GenieKey {}", self.api_key))
            .json(&serde_json::json!({ "source": "yagra" }))
            .send()
            .await
            .map_err(delivery_error)?;
        // 404 = no open alert with that alias (already closed / never created) — success,
        // so a resolve is idempotent and never dangles on retry.
        vendor_response(resp, Some(reqwest::StatusCode::NOT_FOUND), &self.secrets).await?;
        Ok(ResolveSent::Sent)
    }

    /// A note on the open alert, by alias (ADR-270 decision 3): the summary line, then the body
    /// with every node now rolled up into the outage.
    async fn deliver_update(
        &self,
        notification: &Notification,
    ) -> Result<ResolveSent, NotifyError> {
        let url = jsm_alias_url(&self.api_url, notification, "notes");
        self.guard(&url).await?;
        let resp = self
            .http
            .post(&url)
            .header("authorization", format!("GenieKey {}", self.api_key))
            .json(&jsm_note_body(notification))
            .send()
            .await
            .map_err(delivery_error)?;
        vendor_response(resp, None, &self.secrets).await?;
        Ok(ResolveSent::Sent)
    }
}

/// JSM holds at most this many characters in one note.
pub(crate) const JSM_NOTE_MAX_CHARS: usize = 25_000;

/// The JSM/Opsgenie add-note body (pure — unit-tested against the wire contract).
fn jsm_note_body(notification: &Notification) -> serde_json::Value {
    let text = format!("{}\n\n{}", notification.summary, notification.payload);
    serde_json::json!({
        "note": truncate_chars(&text, JSM_NOTE_MAX_CHARS),
        "source": "yagra",
    })
}

/// The PagerDuty Events v2 `severity` for an alert (ADR-277 decision 4, user decision).
///
/// PagerDuty accepts only `critical`, `error`, `warning` and `info`, so Yagra's four rungs map
/// onto them one to one with `Critical` moved down a step: node-down is the one PagerDuty calls
/// `critical`. Sending `severity.as_str()` would hand it `unreachable`, which it refuses.
#[must_use]
fn pagerduty_severity(severity: Severity) -> &'static str {
    match severity {
        Severity::Unreachable => "critical",
        Severity::Critical => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    }
}

/// The JSM priority for an alert (ADR-277 decision 4, user decision): node-down is P1 and
/// `Critical` moved down to P2, so the two are told apart on the on-call side too.
#[must_use]
fn jsm_priority(severity: Severity) -> &'static str {
    match severity {
        Severity::Unreachable => "P1",
        Severity::Critical => "P2",
        Severity::Warning => "P3",
        Severity::Info => "P5",
    }
}

/// JSM cuts an alert's title (`message`) at this many characters. The template editor shows the cut
/// at the same place (`web/src/pages/templateModel.ts::JSM_MESSAGE_MAX_CHARS`), which
/// `the_editor_cuts_a_jsm_title_where_the_channel_does` pins.
pub(crate) const JSM_MESSAGE_MAX_CHARS: usize = 130;

/// The JSM/Opsgenie create-alert body (pure — unit-tested against the wire contract).
fn jsm_create_body(notification: &Notification) -> serde_json::Value {
    let priority = jsm_priority(notification.severity);
    let mut body = serde_json::json!({
        "message": truncate_chars(&notification.summary, JSM_MESSAGE_MAX_CHARS),
        "alias": dedup_string(&notification.dedup_key),
        "priority": priority,
        "description": truncate_chars(&notification.payload, JSM_DESCRIPTION_MAX_CHARS),
        "source": "yagra",
    });
    // JSM's own `tags` field, which its alert policies and routing rules match on natively — so
    // "page the Japan rota for anything tagged JAPAN" is written over there, where the on-call
    // rota already lives (ADR-015, ADR-135 decision 8). The field was simply empty until there was
    // a way to put a label on a node.
    //
    // ✅ **This is the one surface the inc. 2 reshape makes simpler rather than more awkward.**
    // Opsgenie tags have always been a flat list of strings, so the old shape had to flatten a map
    // into `region=JAPAN` first; a label goes in as itself. ⚠️ A JSM policy matching the literal
    // `region=JAPAN` must be changed to match `JAPAN`.
    //
    // Omitted entirely when there are none: an empty array is a field the API has to be told to
    // ignore.
    let tags = jsm_tags(&notification.tags);
    if !tags.is_empty() {
        body["tags"] = serde_json::json!(tags);
    }
    // JSM's "extra properties" table: what the alert is about, one fact per row, which its rules
    // can also match on (ADR-194 decision 3). Sent whether or not the channel has a template.
    if !notification.details.is_empty() {
        let details: serde_json::Map<String, serde_json::Value> = notification
            .details
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect();
        body["details"] = serde_json::Value::Object(details);
    }
    body
}

/// JSM keeps at most this many tags on an alert (the Opsgenie-compatible API's documented limit).
pub(crate) const JSM_TAGS_MAX: usize = 20;
/// ...each at most this many characters long.
pub(crate) const JSM_TAG_MAX_CHARS: usize = 50;
/// JSM's `description` holds at most this many characters.
pub(crate) const JSM_DESCRIPTION_MAX_CHARS: usize = 15_000;

/// The node's tags as JSM can hold them (ADR-194 decision 4): a tag longer than
/// [`JSM_TAG_MAX_CHARS`] is left out, and the first [`JSM_TAGS_MAX`] of the rest are kept.
///
/// ⚠️ **Left out, never shortened.** A shortened tag is a different tag, and the reason these go
/// to JSM at all is that its rules match on them: `TOKYO-NETWORK-…` cut short could page whichever
/// rota owns the prefix. The node's own labels come first in the list (`tagres`), so the ones
/// dropped by the count are inherited ones. What JSM itself does past its limits is undocumented.
fn jsm_tags(tags: &[String]) -> Vec<&str> {
    let fitting: Vec<&str> = tags
        .iter()
        .map(String::as_str)
        .filter(|t| t.chars().count() <= JSM_TAG_MAX_CHARS)
        .collect();
    let too_long = tags.len() - fitting.len();
    let over_count = fitting.len().saturating_sub(JSM_TAGS_MAX);
    if too_long + over_count > 0 {
        metrics::counter!(M_JSM_TAGS_DROPPED).increment((too_long + over_count) as u64);
        tracing::warn!(
            too_long,
            over_count,
            kept = fitting.len().min(JSM_TAGS_MAX),
            "some of the node's tags were not sent to JSM: it holds {JSM_TAGS_MAX} tags of up to \
             {JSM_TAG_MAX_CHARS} characters"
        );
    }
    fitting.into_iter().take(JSM_TAGS_MAX).collect()
}

/// Counter for node tags left off a JSM alert because they would not fit its limits (ADR-194).
const M_JSM_TAGS_DROPPED: &str = "yagra_notification_jsm_tags_dropped_total";

/// The JSM/Opsgenie close-by-alias URL.
///
/// The alias is percent-encoded as one path segment. A node alias is UUID hex, dashes and
/// colons, none of which that encoding touches — so the URL is byte-identical to the one an
/// older core built, and an incident opened before this change still closes.
//
// It stopped being safe to interpolate raw once a pool subject entered the alias: a pool name is
// operator-authored free text and may hold a space or a `/`, which would silently address the
// wrong resource or produce an unparseable URL — and a close that never lands is the dangling
// incident `Dispatcher::dispatch_resolve` exists to prevent. `Url::path_segments_mut` is the url
// crate reqwest already carries; no new dependency.
fn jsm_close_url(api_url: &str, notification: &Notification) -> String {
    jsm_alias_url(api_url, notification, "close")
}

/// `{api}/alerts/{alias}/{action}?identifierType=alias`, the alias encoded as [`jsm_close_url`]
/// says.
fn jsm_alias_url(api_url: &str, notification: &Notification, action: &str) -> String {
    let alias = dedup_string(&notification.dedup_key);
    let encoded = reqwest::Url::parse(api_url)
        .ok()
        .and_then(|mut url| {
            url.path_segments_mut().ok()?.pop_if_empty().push(&alias);
            Some(url)
        })
        .and_then(|url| {
            url.path_segments()?
                .next_back()
                .map(std::borrow::ToOwned::to_owned)
        })
        // A non-base or unparseable `api_url` is a misconfiguration the delivery guard already
        // rejects; fall back to the raw alias rather than dropping the close.
        .unwrap_or(alias);
    format!("{api_url}/alerts/{encoded}/{action}?identifierType=alias")
}

/// Clip to at most `max` characters on a char boundary (vendor field limits).
fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((idx, _)) => text[..idx].to_owned(),
        None => text.to_owned(),
    }
}

/// An email [`NotifyChannel`] over SMTP (`lettre`, async + rustls).
pub struct EmailChannel {
    mailer: lettre::AsyncSmtpTransport<lettre::Tokio1Executor>,
    from: lettre::message::Mailbox,
    to: lettre::message::Mailbox,
    /// The SMTP host and login, kept out of a failure's text (ADR-195). v0.3.43's `/verify` noted
    /// that an SMTP error was the one delivery error not redacted like an HTTP one.
    secrets: Secrets,
}

impl EmailChannel {
    /// Build from explicit SMTP params. Returns `None` if host/from/to are malformed.
    pub fn new(
        host: &str,
        port: Option<u16>,
        from: &str,
        to: &str,
        user: Option<&str>,
        pass: Option<&str>,
    ) -> Option<Self> {
        use lettre::transport::smtp::authentication::Credentials;
        if host.is_empty() {
            return None;
        }
        let from = from.parse().ok()?;
        let to = to.parse().ok()?;
        let mut builder = lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::relay(host).ok()?;
        if let Some(port) = port {
            builder = builder.port(port);
        }
        let mut secrets = Secrets::default().with(host);
        if let (Some(user), Some(pass)) = (user, pass) {
            builder = builder.credentials(Credentials::new(user.to_owned(), pass.to_owned()));
            secrets = secrets.with(user).with(pass);
        }
        Some(Self {
            mailer: builder.build(),
            from,
            to,
            secrets,
        })
    }

    /// Build from env (`YAGRA_SMTP_HOST`, `_FROM`, `_TO`, optional `_PORT`/`_USER`/`_PASS`).
    /// Returns `None` if the required vars are missing or malformed.
    pub fn from_env() -> Option<Self> {
        let host = std::env::var("YAGRA_SMTP_HOST")
            .ok()
            .filter(|s| !s.is_empty())?;
        let from = std::env::var("YAGRA_SMTP_FROM").ok()?;
        let to = std::env::var("YAGRA_SMTP_TO").ok()?;
        let port = std::env::var("YAGRA_SMTP_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok());
        let user = yagra_common::env::nonempty("YAGRA_SMTP_USER");
        let pass = yagra_common::env::secret("YAGRA_SMTP_PASS");
        Self::new(&host, port, &from, &to, user.as_deref(), pass.as_deref())
    }
}

/// Build a live delivery channel from a stored channel config (None if email params are bad).
pub(crate) fn build_channel(config: &ChannelConfig) -> Option<Arc<dyn NotifyChannel>> {
    match config {
        ChannelConfig::Webhook { url } => {
            Some(Arc::new(WebhookChannel::new(url.clone())) as Arc<dyn NotifyChannel>)
        }
        ChannelConfig::Email {
            host,
            port,
            from,
            to,
            user,
            pass,
        } => EmailChannel::new(host, *port, from, to, user.as_deref(), pass.as_deref())
            .map(|c| Arc::new(c) as Arc<dyn NotifyChannel>),
        ChannelConfig::PagerDuty {
            routing_key,
            api_url,
        } => Some(
            Arc::new(PagerDutyChannel::new(routing_key.clone(), api_url.clone()))
                as Arc<dyn NotifyChannel>,
        ),
        ChannelConfig::Jsm { api_url, api_key } => {
            Some(Arc::new(JsmChannel::new(api_url.clone(), api_key.clone()))
                as Arc<dyn NotifyChannel>)
        }
    }
}

/// Prefix on a test notification's subject line (ADR-192 decision 1), so a person reading it on a
/// phone at 3am does not mistake it for the sample alert it describes.
pub(crate) const TEST_SUBJECT_PREFIX: &str = "[TEST] ";

/// What one test send did (ADR-192), and each call it made (ADR-195).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TestDelivery {
    /// Whether the channel accepted the notification.
    pub delivered: bool,
    /// Whether the incident the test opened was closed again. `None` for a channel with no
    /// incident to close (webhook, email), and when the delivery itself failed.
    pub closed: Option<bool>,
    /// The first failure, as text an operator may read - never carrying the channel's URL
    /// ([`delivery_error`]).
    pub error: Option<String>,
    /// The send, as the delivery log records it.
    pub send: yagra_alert::Attempt,
    /// The close, when one was attempted.
    pub close: Option<yagra_alert::Attempt>,
}

/// The test notification for a channel: the template preview's sample alert, rendered through the
/// channel's own template exactly as a real one would be, and marked as a test (ADR-192 decision 1).
///
/// Three marks, each where it can go without editing what an operator wrote:
/// - the subject line starts with [`TEST_SUBJECT_PREFIX`], templated or not;
/// - the **built-in** body gains `"test": true` (JSON) or a first line saying so (text). A
///   templated body is the operator's text and is left alone, so a webhook with a body template
///   carries no mark in its payload - the dialog says so;
/// - the check id is new on every call, so PagerDuty's `dedup_key` and JSM's `alias` never fold a
///   test into an incident opened by an earlier one.
///
/// `webui_url` is the address the deployment has set, so a test carries the link a real alert
/// would (ADR-260); `None` sends none, as a real alert would not.
pub(crate) fn test_notification(
    kind: ChannelKind,
    template: &ChannelTemplate,
    webui_url: Option<&str>,
) -> Notification {
    let (mut alert, resolved) =
        crate::alerts::notify_facts::preview_sample(yagra_common::PreviewSample::Threshold);
    alert.check = CheckId::from(Uuid::new_v4());
    let mut facts = context_for(&alert, NotifyEvent::Fire, &resolved);
    facts.if_name =
        crate::alerts::notify_facts::preview_port_name(yagra_common::PreviewSample::Threshold);
    with_links(&mut facts, &alert, webui_url);
    let builtin = builtin_for_kind(kind, &alert, NotifyEvent::Fire, Some(&facts));
    let builtin = Notification {
        payload: mark_as_test(kind, &builtin.payload),
        ..builtin
    };
    let mut n = if template.is_builtin() {
        builtin
    } else {
        // The same renderer `for_channel` uses, so a template that falls back on delivery falls
        // back here too - the test shows what a real alert would send, failures included.
        let rendered = render_with_fallback(
            Some(template),
            &facts,
            body_must_be_json(kind),
            &builtin.summary,
            &builtin.payload,
        );
        Notification {
            summary: rendered.subject,
            payload: rendered.body,
            ..builtin
        }
    };
    n.summary = format!("{TEST_SUBJECT_PREFIX}{}", n.summary);
    n
}

/// The test mark on a built-in body: `"test": true` added to the alert JSON, or a first line saying
/// so on the text a person reads (ADR-194 decision 5). A JSON body that is not an object comes back
/// unchanged - the built-in payload always is one, but this must not be the place that breaks it.
fn mark_as_test(kind: ChannelKind, payload: &str) -> String {
    if !body_must_be_json(kind) {
        return format!(
            "{}\n\n{payload}",
            crate::alerts::notify_text::TEST_BODY_LINE
        );
    }
    match serde_json::from_str::<serde_json::Value>(payload) {
        Ok(serde_json::Value::Object(mut obj)) => {
            obj.insert("test".to_owned(), serde_json::Value::Bool(true));
            serde_json::Value::Object(obj).to_string()
        }
        _ => payload.to_owned(),
    }
}

/// How long to wait before closing the incident a test opened, or `None` when the channel kind has
/// no incident to close (ADR-192 decision 2).
///
/// **JSM creates an alert asynchronously.** Its create call answers 202 before the alert exists,
/// and a close-by-alias that arrives first answers 404 - which [`JsmChannel::deliver_resolve`]
/// rightly reads as "already closed", so the test would report success and leave the alert open.
/// The pause is the guard; whether five seconds is enough is only known against a real tenant.
/// PagerDuty orders events per routing key, so its short pause is courtesy rather than correctness.
pub(crate) fn test_close_delay(kind: ChannelKind) -> Option<std::time::Duration> {
    match kind {
        ChannelKind::Webhook | ChannelKind::Email => None,
        ChannelKind::PagerDuty => Some(std::time::Duration::from_secs(2)),
        ChannelKind::Jsm => Some(std::time::Duration::from_secs(5)),
    }
}

/// Send one test notification, once, and close what it opened (ADR-192 decisions 2 and 3).
///
/// Deliberately **not** through a [`Dispatcher`]: no retry (the operator is waiting and wants the
/// first failure, not the fourth) and no dedup state left behind. `close_after` is
/// [`test_close_delay`] for the channel's kind; a test passes zero.
pub(crate) async fn send_test(
    channel: &dyn NotifyChannel,
    notification: &Notification,
    close_after: Option<std::time::Duration>,
) -> TestDelivery {
    let send = timed(channel.deliver(notification)).await;
    if let Some(f) = &send.failure {
        return TestDelivery {
            delivered: false,
            closed: None,
            error: Some(f.message.clone()),
            send,
            close: None,
        };
    }
    let Some(wait) = close_after else {
        return TestDelivery {
            delivered: true,
            closed: None,
            error: None,
            send,
            close: None,
        };
    };
    tokio::time::sleep(wait).await;
    let close = timed(channel.deliver_resolve(notification)).await;
    TestDelivery {
        delivered: true,
        closed: Some(close.failure.is_none()),
        error: close.failure.as_ref().map(|f| f.message.clone()),
        send,
        close: Some(close),
    }
}

/// One call to a channel, timed, as an [`yagra_alert::Attempt`].
async fn timed<T>(
    call: impl std::future::Future<Output = Result<T, NotifyError>>,
) -> yagra_alert::Attempt {
    let started = std::time::Instant::now();
    let result = call.await;
    yagra_alert::Attempt {
        duration: started.elapsed(),
        failure: result.err().map(NotifyError::into_failure),
    }
}

#[async_trait]
impl NotifyChannel for EmailChannel {
    async fn deliver(&self, notification: &Notification) -> Result<(), NotifyError> {
        use lettre::AsyncTransport;
        let email = lettre::Message::builder()
            .from(self.from.clone())
            .to(self.to.clone())
            .subject(notification.summary.clone())
            .body(notification.payload.clone())
            .map_err(|e| DeliveryFailure::yagra(self.secrets.redact(&e.to_string())))?;
        self.mailer
            .send(email)
            .await
            .map_err(|e| smtp_failure(&e, &self.secrets))?;
        Ok(())
    }
}

/// An SMTP failure as a [`DeliveryFailure`]: a reply code means the server answered and refused
/// (`Remote`, with the code as the status); anything else never reached a reply.
///
/// SMTP's 4xx is the temporary refusal and its 5xx the permanent one, the reverse of HTTP.
fn smtp_failure(e: &lettre::transport::smtp::Error, secrets: &Secrets) -> DeliveryFailure {
    smtp_refusal(
        e.status().map(|code| code.to_string()),
        secrets.redact(&e.to_string()),
    )
}

fn smtp_refusal(code: Option<String>, text: String) -> DeliveryFailure {
    match code {
        Some(code) => {
            let failure = DeliveryFailure::remote(code.parse::<u16>().ok(), text, None);
            if code.starts_with('4') {
                failure.retry_later(None)
            } else {
                failure
            }
        }
        None => DeliveryFailure::network(text),
    }
}

/// One kind of the environment default route, live.
#[derive(Clone)]
struct DefaultRoute {
    kind: DefaultRouteKind,
    dispatcher: Arc<Dispatcher<Arc<dyn NotifyChannel>>>,
    /// Where it sends, for the delivery log (ADR-269).
    destination: Option<String>,
}

/// A channel's notification-template override plus the one thing rendering needs to know about
/// the channel itself (ADR-039).
///
/// Held next to the dispatchers rather than inside the built [`NotifyChannel`] so a template edit
/// takes effect on the next routing refresh without rebuilding the channel — which would reset its
/// dedup state and re-page every active alert.
struct ChannelOverride {
    template: ChannelTemplate,
    /// Whether this channel carries the body as JSON (webhook/PagerDuty) — see
    /// [`crate::alerts::notify_render::body_must_be_json`].
    needs_json: bool,
}

/// One channel as [`Notifier::install_routing`] takes it: its id, the live channel (`None` when
/// the stored config could not be built), and the override that renders it (`None` = built-in).
///
/// Exists so that building a channel and installing it are separate steps: `build_channel` only
/// ever makes real HTTP/SMTP clients, which is why the 117 lines of [`Notifier::handle`] had no
/// test at all before ADR-104. A test hands these in directly.
struct BuiltChannel {
    id: Uuid,
    channel: Option<Arc<dyn NotifyChannel>>,
    over: Option<ChannelOverride>,
    /// Whether this channel reads the alert's resolved facts without being told to: PagerDuty and
    /// JSM put the node's tags on the wire (ADR-135), and JSM and email write their built-in text
    /// from the facts (ADR-194). Resolved here because it reads the stored config kind, which
    /// `install_routing` no longer has.
    reads_facts: bool,
    /// Whether this channel's built-in notification is the text a person reads rather than the
    /// alert as JSON (ADR-194) - see [`builtin_for_kind`].
    text_builtin: bool,
    /// The stored kind, for the delivery log (ADR-195). `None` only for a test's fake channel.
    kind: Option<ChannelKind>,
    /// The channel's name and where it sends, for the delivery log (ADR-269). `None` only for a
    /// test's fake channel.
    name: Option<String>,
    destination: Option<String>,
}

/// The live routing snapshot: the always-on env default route, the DB-configured channels
/// (each with its own dedup+retry dispatcher), and the rules that select channels per alert.
///
/// **Immutable, and shared as an `Arc`** (ADR-104). Delivery clones the `Arc` and drops the lock
/// guard before it awaits anything, so a wedged vendor endpoint cannot hold up the 30-second
/// refresh that installs a new channel. Replacing it is a whole-value swap:
/// see [`Notifier::install_routing`].
struct Routing {
    /// Env-configured channels (`YAGRA_WEBHOOK_URL`/`YAGRA_SMTP_*`) — fire for *every* alert,
    /// preserving the pre-routing behaviour. Empty if no env channel is set.
    ///
    /// One entry per kind, each with its own dispatcher: a mail server that is down neither keeps
    /// the webhook from being told nor makes it be told twice (ADR-295 decision 10).
    ///
    /// **Always the built-in format.** It has no channel id and no database row, so there is
    /// nothing for a per-channel override to hang off (ADR-039 decision 1); a deployment that
    /// wants templated notifications configures a channel in the UI.
    defaults: Vec<DefaultRoute>,
    /// DB channels by id, each with its own dedup state (preserved across config refresh).
    channels: HashMap<Uuid, Arc<Dispatcher<Arc<dyn NotifyChannel>>>>,
    /// Per-channel template overrides, for the channels that have one. Absent = built-in format.
    overrides: HashMap<Uuid, ChannelOverride>,
    /// Routing rules (severity → channel ids).
    rules: Vec<RoutingRule>,
    /// The channels whose built-in notification is text rather than JSON (ADR-194).
    text: HashSet<Uuid>,
    /// Each channel's kind, for the delivery log (ADR-195).
    kinds: HashMap<Uuid, ChannelKind>,
    /// Each channel's name and where it sends, for the delivery log (ADR-269).
    names: HashMap<Uuid, String>,
    destinations: HashMap<Uuid, String>,
}

impl Routing {
    /// Channel ids whose enabled routing rule matches this severity (a rule with no severity
    /// matches any) and this node (a rule naming no folder and no tag matches any node; otherwise
    /// the node must be inside one of its folders or carry one of its tags - ADR-259, ADR-262).
    ///
    /// `tags` is the subject node's effective labels, from the facts lookup; a subject that is not
    /// a node, or a lookup that found nothing, passes an empty slice. `node` is `None` for a
    /// subject that is not a node. `reach` is which nodes each rule's folders reach. Either way a
    /// subject that cannot be placed matches only the rules that name nothing - a failure
    /// narrows, never widens.
    ///
    /// One function rather than the three verbatim copies the fire / resolve / roll-up paths each
    /// carried — the set has to be identical across them or a resolve would go somewhere its fire
    /// did not (ADR-104 decision 5).
    fn matched(
        &self,
        severity: Severity,
        tags: &[String],
        node: Option<NodeId>,
        reach: &RuleReach,
    ) -> Vec<&RoutingRule> {
        self.rules
            .iter()
            .filter(|r| {
                r.enabled
                    && rule_matches_severity(r.severity, severity)
                    && rule_matches_target(r, tags, node, reach)
            })
            .collect()
    }

    /// The built-in notification this channel starts from: the text form for a JSM or email
    /// channel, the JSON form for the rest (ADR-194). `text` is `None` when no channel is text.
    fn builtin_for<'a>(
        &self,
        channel: Uuid,
        json: &'a Notification,
        text: Option<&'a Notification>,
    ) -> &'a Notification {
        match text {
            Some(t) if self.text.contains(&channel) => t,
            _ => json,
        }
    }
}

/// Counter for delivery itself (ADR-104 decision 4).
///
/// Before this, a [`DispatchOutcome`] only ever reached a `tracing::info!` — so "the PagerDuty
/// endpoint is wedged and every page is 31.5 seconds late" was invisible on the metrics endpoint,
/// which is the one place an operator would look for it.
const M_DISPATCH: &str = "yagra_notification_dispatch_total";
/// Notifications kept back because their node was outside its delivery hours (ADR-226), by event.
const M_HELD: &str = "yagra_notification_held_total";
/// Failed notifications that could not be kept to be sent again, or not in time to be sure
/// (ADR-295).
const M_RETRY_LOST: &str = "yagra_notification_retry_lost_total";
/// The longest the delivery worker waits for the retry store before it goes on without it.
const RETRY_STORE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// Wall time for one dispatch, including retries and backoff. See [`M_DISPATCH`].
const M_DELIVERY_SECONDS: &str = "yagra_notification_delivery_seconds";

/// The `outcome` label for one dispatch result: `delivered`, `suppressed` (a duplicate of a
/// still-active alert, so the channel was never called), `skipped` (a resolve on a channel that
/// has nothing to close, because it was never sent the alert) or `failed` (this round of attempts
/// did not arrive; it may still be sent again later, which `notify_retry` counts - ADR-295).
///
/// A named function rather than a `match` inside [`record_dispatch`] so the mapping is testable,
/// and exhaustive rather than wildcarded so a new outcome cannot be filed under whichever arm
/// happened to be last.
fn outcome_label(outcome: DispatchOutcome) -> &'static str {
    match outcome {
        DispatchOutcome::Delivered { .. } => "delivered",
        DispatchOutcome::Suppressed => "suppressed",
        DispatchOutcome::Skipped => "skipped",
        DispatchOutcome::Failed { .. } => "failed",
    }
}

/// Record one dispatch: its outcome and how long it took.
///
/// ⚠️ **`route` is `default:webhook`, `default:email` or a channel UUID, so this label is bounded
/// but not constant.**
/// Channels are operator-created and there are single digits of them in practice; a deployment
/// with hundreds would pay for it (`monitoring-conventions.md` — every label is a cardinality
/// cost). It is the useful grouping precisely because two PagerDuty channels are two on-call
/// rotations.
fn record_dispatch(
    route: &str,
    event: NotifyEvent,
    outcome: DispatchOutcome,
    started: std::time::Instant,
) {
    metrics::counter!(
        M_DISPATCH,
        "route" => route.to_owned(),
        "event" => event.as_str(),
        "outcome" => outcome_label(outcome),
    )
    .increment(1);
    metrics::histogram!(M_DELIVERY_SECONDS, "route" => route.to_owned())
        .record(started.elapsed().as_secs_f64());
}

/// One kind of channel the environment can configure as the default route (ADR-200 Inc.28).
///
/// A closed set of two, apart from [`ChannelKind`] on purpose: the environment knows only
/// `YAGRA_WEBHOOK_URL` and `YAGRA_SMTP_*`, so a type naming PagerDuty or JSM here would advertise
/// a default route nobody can configure. Reported by kind only — never the URL, host or address,
/// which are secrets like a channel's sealed config.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DefaultRouteKind {
    Webhook,
    Email,
}

impl DefaultRouteKind {
    /// The same kind as a stored channel names it, for the delivery log.
    fn channel_kind(self) -> ChannelKind {
        match self {
            Self::Webhook => ChannelKind::Webhook,
            Self::Email => ChannelKind::Email,
        }
    }
}

/// Forwards alert lifecycle to the configured channels with the engine's dedup + retry
/// (ADR-015). Channels + rules come from the database (refreshed periodically via
/// [`Self::set_routing`]); env channels remain an always-on default route.
///
/// # Nothing here waits on delivery (ADR-104)
///
/// [`Self::set_routing`] is **not `async`**, and that is the guarantee rather than a coincidence:
/// it cannot await, so "the config refresh is stuck behind a wedged vendor endpoint" is not a
/// state this type can be in. Until ADR-104 it took the same mutex that [`Self::handle`] held
/// across PagerDuty/JSM requests with retry and backoff — measured at up to 31.5 seconds per
/// notification, or 61.5 with a 429 — so an operator's routing edit waited out the vendor.
///
/// What is still serialized is one channel at a time, inside its own [`Dispatcher`], which is
/// where the dedup and ordering guarantees live. See that type's doc.
///
/// ⚠️ **One consequence to know.** A delivery that has already cloned the routing snapshot can
/// finish against a channel deleted a moment later; deletion no longer waits for it. The bound is
/// "the notifications already in flight", and waiting is the thing being removed.
pub struct Notifier {
    /// The routing snapshot. `std::sync::RwLock` deliberately: it is never held across an await,
    /// and making that impossible is the point.
    routing: RwLock<Arc<Routing>>,
    /// Resolves node names/group/profile for a template's context (ADR-039). `None` in skeleton
    /// mode and before startup wiring, in which case a template sees ids instead of names.
    facts: RwLock<Option<Arc<dyn AlertFactsSource>>>,
    /// Whether *any* channel currently has a template.
    ///
    /// Read without touching the routing snapshot so that a deployment with no templates — which
    /// is every deployment until someone writes one — does exactly what it did before this feature
    /// landed, including issuing no extra query to resolve names nobody is going to interpolate.
    any_templates: AtomicBool,
    /// Whether *any* channel reads the alert's facts by itself - a PagerDuty or JSM channel puts
    /// the node's tags on the wire (ADR-135), and a JSM or email channel writes its built-in text
    /// from them (ADR-194).
    ///
    /// 🚨 **This exists so tag-based paging works without anyone writing a template.** The facts
    /// lookup below is gated on [`Self::any_templates`], so a variable alone would have reached
    /// only the channels an operator had already customized — shipping the feature inert for
    /// everyone else, which is the failure mode ADR-135 was opened to fix rather than repeat.
    ///
    /// A deployment with only webhook channels still issues no extra query.
    any_facts_channel: AtomicBool,
    /// Whether any enabled routing rule names tags (ADR-259 decision 6). Such a rule is decided
    /// from the node's effective labels, which only the facts lookup knows — left out of the gate
    /// below, a deployment with only webhook channels would read every node as tagless and the
    /// rule would match nothing.
    any_tag_rules: AtomicBool,
    /// Where each delivery is recorded (ADR-195). Recording never waits: see [`DeliveryLog`].
    delivery_log: RwLock<Option<DeliveryLog>>,
    /// The side of its band each open threshold alert was last handed to the channels with.
    ///
    /// 🚨 A side change re-fires an open alert at the same severity, so it carries the same
    /// [`DedupKey`] as the fire already delivered, and every [`Dispatcher`] would suppress it as a
    /// duplicate: History and the WebUI said "above" while every channel stayed on "below". A fire
    /// whose side differs from the one recorded here clears the channels' dedup first, so it is
    /// delivered like an escalation. Cleared by a resolve or a roll-up; empty after a restart,
    /// which is right because the dispatchers' dedup state is empty then too.
    sides: std::sync::Mutex<HashMap<DedupKey, Side>>,
    /// Which kinds of channel make up the env default route, in the order [`Self::from_env`]
    /// adds them (ADR-200 Inc.28). Fixed for the process's life, like the route itself.
    default_kinds: Vec<DefaultRouteKind>,
    /// Each node's zone, for reading a routing rule's window in local time (ADR-262). Empty until
    /// the first refresh and on every deployment with no rule that has a window.
    clock: RwLock<Arc<RuleClock>>,
    /// The channels an alert goes to when no rule that matches it is open (ADR-262 decision 4).
    catch_all: RwLock<Arc<Vec<Uuid>>>,
    /// Which nodes each routing rule's folders reach (ADR-262). Empty until the first refresh and
    /// on every deployment with no rule that names a folder.
    rule_reach: RwLock<Arc<RuleReach>>,
    /// Where a notification outside its node's hours is kept until they open (ADR-226 decision
    /// 7). `None` in skeleton mode and in tests that do not ask, which holds nothing.
    held: RwLock<Option<Arc<dyn HeldStore>>>,
    /// Where a notification that did not arrive is kept to be sent again (ADR-295). `None` in
    /// skeleton mode and in tests that do not ask, which keeps nothing.
    retries: RwLock<Option<Arc<dyn RetryStore>>>,
    /// The WebUI address an administrator set (ADR-260), which every notification links to.
    /// `None` until one is set, and then nothing a notification carries changes at all.
    webui_url: RwLock<Option<Arc<str>>>,
}

impl Notifier {
    /// Build a notifier with the env default route (a Webhook via `YAGRA_WEBHOOK_URL` and/or
    /// email via `YAGRA_SMTP_*`). DB channels/rules are layered on later via `set_routing`.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_defaults(
            std::env::var("YAGRA_WEBHOOK_URL").ok(),
            EmailChannel::from_env(),
            std::env::var("YAGRA_SMTP_TO").ok(),
        )
    }

    /// The default route from what the environment said: a webhook, an email, both or neither.
    fn from_defaults(
        webhook: Option<String>,
        email: Option<EmailChannel>,
        email_to: Option<String>,
    ) -> Self {
        let mut routes = Vec::new();
        let route = |kind, channel: Arc<dyn NotifyChannel>, destination: Option<String>| {
            tracing::info!(?kind, "alert notifier default route enabled");
            DefaultRoute {
                kind,
                dispatcher: Arc::new(Dispatcher::new(channel, RetryPolicy::default())),
                destination: destination.map(|d| d.chars().take(DESTINATION_MAX).collect()),
            }
        };
        if let Some(url) = webhook.filter(|u| !u.is_empty()) {
            let origin = url_origin(&url);
            routes.push(route(
                DefaultRouteKind::Webhook,
                Arc::new(WebhookChannel::new(url)),
                origin,
            ));
        }
        if let Some(email) = email {
            let to = email_to
                .map(|to| to.trim().to_owned())
                .filter(|to| !to.is_empty());
            routes.push(route(DefaultRouteKind::Email, Arc::new(email), to));
        }
        Self::with_routes(routes)
    }

    /// A notifier over a given default route, with no DB channels or rules yet.
    ///
    /// Split out of [`Self::from_env`] for the same reason as [`Self::install_routing`]: `from_env`
    /// reads process-wide environment variables, so a test cannot choose a default route without
    /// changing what every other test in the process sees.
    ///
    /// ⚠️ **A fixture builds its notifier here, never through [`Self::from_env`].** That
    /// reader takes `YAGRA_WEBHOOK_URL` / `YAGRA_SMTP_*` from the process environment, so a
    /// developer who happens to have one exported would make a test deliver a real webhook or a
    /// real mail. `with_default(None)` has no route at all and so cannot (`api::tests_support`).
    ///
    /// The one channel stands for the environment's webhook; a test that wants both kinds builds
    /// through [`Self::with_default_kinds`].
    #[cfg(test)]
    pub(crate) fn with_default(default: Option<Arc<dyn NotifyChannel>>) -> Self {
        Self::with_default_kinds(
            default
                .map(|c| (DefaultRouteKind::Webhook, c))
                .into_iter()
                .collect(),
        )
    }

    /// [`Self::with_default`], one channel for each kind the default route is made of.
    #[cfg(test)]
    pub(crate) fn with_default_kinds(
        defaults: Vec<(DefaultRouteKind, Arc<dyn NotifyChannel>)>,
    ) -> Self {
        Self::with_routes(
            defaults
                .into_iter()
                .map(|(kind, channel)| DefaultRoute {
                    kind,
                    dispatcher: Arc::new(Dispatcher::new(channel, RetryPolicy::default())),
                    destination: None,
                })
                .collect(),
        )
    }

    fn with_routes(defaults: Vec<DefaultRoute>) -> Self {
        Self {
            default_kinds: defaults.iter().map(|d| d.kind).collect(),
            routing: RwLock::new(Arc::new(Routing {
                defaults,
                channels: HashMap::new(),
                overrides: HashMap::new(),
                rules: Vec::new(),
                text: HashSet::new(),
                kinds: HashMap::new(),
                names: HashMap::new(),
                destinations: HashMap::new(),
            })),
            facts: RwLock::new(None),
            any_templates: AtomicBool::new(false),
            any_facts_channel: AtomicBool::new(false),
            any_tag_rules: AtomicBool::new(false),
            webui_url: RwLock::new(None),
            delivery_log: RwLock::new(None),
            sides: std::sync::Mutex::new(HashMap::new()),
            clock: RwLock::new(Arc::new(RuleClock::default())),
            catch_all: RwLock::new(Arc::new(Vec::new())),
            rule_reach: RwLock::new(Arc::new(RuleReach::new())),
            held: RwLock::new(None),
            retries: RwLock::new(None),
        }
    }

    /// The kinds of channel the env default route is made of — empty when it has none. This
    /// core's own environment: under HA each core reads its own, and only the leader delivers.
    #[must_use]
    pub fn default_route_kinds(&self) -> &[DefaultRouteKind] {
        &self.default_kinds
    }

    /// Attach the delivery log (ADR-195). Called once at startup, after the shutdown token
    /// exists; until then, and on a core with no write side, deliveries are not recorded.
    pub fn set_delivery_log(&self, log: DeliveryLog) {
        *self
            .delivery_log
            .write()
            .expect("notifier delivery log lock poisoned") = Some(log);
    }

    /// Attach the source that resolves node names/group/profile for a template's context
    /// (ADR-039). Called once at startup; a core with no write side never calls it and its
    /// templates render ids instead of names.
    pub fn set_facts_source(&self, source: Arc<dyn AlertFactsSource>) {
        *self.facts.write().expect("notifier facts lock poisoned") = Some(source);
    }

    /// Replace the WebUI address notifications link to (ADR-260). Read again on every routing
    /// refresh, so a change reaches the next notification within one refresh.
    pub fn set_webui_url(&self, url: Option<String>) {
        *self
            .webui_url
            .write()
            .expect("notifier webui lock poisoned") = url.map(Arc::from);
    }

    /// The WebUI address, cloned out of the lock — never held across an await.
    fn webui_url(&self) -> Option<Arc<str>> {
        self.webui_url
            .read()
            .expect("notifier webui lock poisoned")
            .clone()
    }

    /// Replace the DB routing snapshot. Channels that still exist keep their dispatcher (so the
    /// periodic refresh doesn't reset dedup and re-page active alerts); new channels get a
    /// fresh dispatcher; removed channels are dropped.
    ///
    /// A channel's **connection config** is treated as immutable — changing it means delete +
    /// recreate, because the live channel object is what holds it. Its **notification template**
    /// is not: it lives beside the dispatcher rather than inside the channel, so it is replaced
    /// wholesale here and an edit takes effect on the next refresh with no restart and without
    /// resetting dedup (ADR-039).
    ///
    /// **Not `async` since ADR-104** — see the type doc.
    pub fn set_routing(&self, channels: Vec<OpenChannel>, rules: Vec<RoutingRule>) {
        let built = channels
            .into_iter()
            .map(|ch| {
                // `needs_json` reads the stored config, so it is resolved here, on the side that
                // still has one — `install_routing` sees only built channels.
                let over = if ch.template.is_builtin() {
                    None
                } else {
                    Some(ChannelOverride {
                        needs_json: body_must_be_json(ch.config.kind()),
                        template: ch.template,
                    })
                };
                BuiltChannel {
                    id: ch.id,
                    name: Some(ch.name),
                    destination: destination_of(&ch.config),
                    channel: build_channel(&ch.config),
                    over,
                    reads_facts: reads_facts(ch.config.kind()),
                    text_builtin: !body_must_be_json(ch.config.kind()),
                    kind: Some(ch.config.kind()),
                }
            })
            .collect();
        self.install_routing(built, rules);
    }

    /// Install an already-built routing snapshot, carrying over the dispatcher of every channel
    /// that survives so its dedup state is not reset.
    ///
    /// Split out of [`Self::set_routing`] so a test can hand in fake channels (ADR-104
    /// decision 3). The write lock spans the read of the previous value so two concurrent
    /// installs cannot each build from the same predecessor; it still cannot be blocked by
    /// delivery, which never holds this lock across an await.
    fn install_routing(&self, channels: Vec<BuiltChannel>, rules: Vec<RoutingRule>) {
        let mut slot = self
            .routing
            .write()
            .expect("notifier routing lock poisoned");
        let mut next = HashMap::new();
        let mut overrides = HashMap::new();
        let mut fact_channels = HashSet::new();
        let mut text = HashSet::new();
        let mut kinds = HashMap::new();
        let mut names = HashMap::new();
        let mut destinations = HashMap::new();
        for built in channels {
            if let Some(kind) = built.kind {
                kinds.insert(built.id, kind);
            }
            if let Some(name) = built.name {
                names.insert(built.id, name);
            }
            if let Some(destination) = built.destination {
                destinations.insert(built.id, destination);
            }
            if let Some(over) = built.over {
                overrides.insert(built.id, over);
            }
            if built.reads_facts {
                fact_channels.insert(built.id);
            }
            if built.text_builtin {
                text.insert(built.id);
            }
            if let Some(existing) = slot.channels.get(&built.id) {
                next.insert(built.id, Arc::clone(existing)); // preserve dedup
            } else if let Some(channel) = built.channel {
                next.insert(
                    built.id,
                    Arc::new(Dispatcher::new(channel, RetryPolicy::default())),
                );
            }
        }
        // Only keep an override for a channel that actually has a live dispatcher, so the flag
        // below cannot be set by a channel whose config failed to build.
        overrides.retain(|id, _| next.contains_key(id));
        fact_channels.retain(|id| next.contains_key(id));
        text.retain(|id| next.contains_key(id));
        kinds.retain(|id, _| next.contains_key(id));
        names.retain(|id, _| next.contains_key(id));
        destinations.retain(|id, _| next.contains_key(id));
        self.any_templates
            .store(!overrides.is_empty(), Ordering::Relaxed);
        self.any_facts_channel
            .store(!fact_channels.is_empty(), Ordering::Relaxed);
        self.any_tag_rules.store(
            rules.iter().any(|r| r.enabled && !r.tags.is_empty()),
            Ordering::Relaxed,
        );
        *slot = Arc::new(Routing {
            defaults: slot.defaults.clone(),
            channels: next,
            overrides,
            rules,
            text,
            kinds,
            names,
            destinations,
        });
    }

    /// Replace which nodes each rule's folders reach (ADR-262), refreshed alongside routing. Not
    /// `async`, for the reason [`Self::set_routing`] is not.
    pub fn set_rule_reach(&self, reach: RuleReach) {
        *self
            .rule_reach
            .write()
            .expect("notifier rule-reach lock poisoned") = Arc::new(reach);
    }

    /// The current rule-reach snapshot. One `Arc` clone; never held across an await.
    fn rule_reach(&self) -> Arc<RuleReach> {
        Arc::clone(
            &self
                .rule_reach
                .read()
                .expect("notifier rule-reach lock poisoned"),
        )
    }

    /// Attach the store held notifications are kept in (ADR-226). Called once at startup by a core
    /// with a write side.
    pub fn set_held_store(&self, store: Arc<dyn HeldStore>) {
        *self.held.write().expect("notifier held lock poisoned") = Some(store);
    }

    /// Attach the store a failed notification is kept in to be sent again (ADR-295). Called once at
    /// startup by a core with a write side.
    pub(crate) fn set_retry_store(&self, store: Arc<dyn RetryStore>) {
        *self.retries.write().expect("notifier retry lock poisoned") = Some(store);
    }

    fn retry_store(&self) -> Option<Arc<dyn RetryStore>> {
        self.retries
            .read()
            .expect("notifier retry lock poisoned")
            .clone()
    }

    /// Replace the zones a rule's window is read in (refreshed alongside routing). Not `async`,
    /// for the reason [`Self::set_routing`] is not.
    pub fn set_clock(&self, clock: RuleClock) {
        *self.clock.write().expect("notifier clock lock poisoned") = Arc::new(clock);
    }

    /// The current zones. One `Arc` clone; never held across an await.
    pub fn clock(&self) -> Arc<RuleClock> {
        Arc::clone(&self.clock.read().expect("notifier clock lock poisoned"))
    }

    /// Whether an enabled routing rule has a window - the one case the zones are worth reading.
    pub fn any_timed_rule(&self) -> bool {
        self.routing()
            .rules
            .iter()
            .any(|r| r.enabled && r.when.mode != crate::alerts::notifications::WhenMode::Always)
    }

    /// Replace the catch-all's channels (refreshed alongside routing).
    pub fn set_catch_all(&self, channels: Vec<Uuid>) {
        *self
            .catch_all
            .write()
            .expect("notifier catch-all lock poisoned") = Arc::new(channels);
    }

    fn catch_all(&self) -> Arc<Vec<Uuid>> {
        Arc::clone(
            &self
                .catch_all
                .read()
                .expect("notifier catch-all lock poisoned"),
        )
    }

    fn held_store(&self) -> Option<Arc<dyn HeldStore>> {
        self.held
            .read()
            .expect("notifier held lock poisoned")
            .clone()
    }

    /// The current routing snapshot. Clones one `Arc` and releases the lock — never held across
    /// an await.
    fn routing(&self) -> Arc<Routing> {
        Arc::clone(&self.routing.read().expect("notifier routing lock poisoned"))
    }

    /// Resolve the template context for an alert, or `None` when nothing would read it.
    ///
    /// Deliberately **before** the routing snapshot is read: this is the one part of delivery that
    /// touches the database, and there is no reason for it to be inside anything.
    ///
    /// ⚠️ **Four things read it, not one.** A channel template interpolates it; since ADR-135 a
    /// PagerDuty or JSM channel puts its `tags` on the wire whether or not anyone wrote a
    /// template; since ADR-194 a JSM or email channel writes its built-in text from it; and since
    /// ADR-259 a routing rule that names tags is decided from its `tags`. A deployment with none
    /// of those still issues no query at all, which is the property this gate has always been for.
    ///
    /// The one exception is a set WebUI address (ADR-260): every channel then carries a link, and
    /// a link needs only the alert, so a deployment that reads nothing else gets the facts
    /// `context_for` builds from the alert alone — still without a query.
    async fn context(&self, alert: &Alert, event: NotifyEvent) -> Option<AlertFacts> {
        let webui = self.webui_url();
        if !self.any_templates.load(Ordering::Relaxed)
            && !self.any_facts_channel.load(Ordering::Relaxed)
            && !self.any_tag_rules.load(Ordering::Relaxed)
        {
            return webui.map(|base| {
                let mut facts = context_for(alert, event, &HashMap::new());
                with_links(&mut facts, alert, Some(&base));
                facts
            });
        }
        // Every subject renders through a template now. The vocabulary carries `subject_kind` and
        // an always-present `subject_name` so a template can read correctly for both kinds; a
        // template written before those existed still renders, because `node_id`/`node_name` fall
        // back to the subject's own identifier rather than to a nil UUID (`notify_facts`).
        let source = self
            .facts
            .read()
            .expect("notifier facts lock poisoned")
            .clone();
        let resolved = match &source {
            Some(src) => src.facts(&node_ids_for(alert)).await,
            None => HashMap::new(),
        };
        let mut facts = context_for(alert, event, &resolved);
        // `context_for` is pure, so the port's name is asked for here (ADR-196 decision 6).
        if let (Some(node), Some(ifindex), Some(src)) = (alert.node(), alert.ifindex, &source) {
            facts.if_name = src.port_name(node.as_uuid(), ifindex.0).await;
        }
        // An organization is identified by id and carries no name, so `context_for` — which
        // is pure — can only call it by its flat form. The page that wakes someone should say
        // which organization (ADR-164 decision 18).
        if let Some(src) = &source {
            if let Some(name) = src.org_name(&alert.subject).await {
                facts.subject_name.clone_from(&name);
                facts.node_name = name;
            }
        }
        with_links(&mut facts, alert, webui.as_deref());
        Some(facts)
    }

    /// Apply one notify action (deliver a fire, or resolve/clear a recovered alert).
    ///
    /// **Holds no lock across delivery** (ADR-104): the routing snapshot is one `Arc` clone taken
    /// before anything is awaited. What serializes is one channel at a time,
    /// inside its own [`Dispatcher`].
    ///
    /// ⚠️ This still awaits its caller. A wedged vendor endpoint no longer blocks other channels,
    /// other callers, or the config refresh — but the single-consumer notification worker that
    /// feeds this is still one action at a time, so its bounded queue can still fill. Giving each
    /// channel its own queue would need a policy for a full queue, and dropping a page is worse
    /// than delaying one; deliberately left out (ADR-104 decision 6).
    pub async fn handle(&self, action: NotifyAction) {
        self.handle_at(action, chrono::Utc::now()).await;
    }

    /// [`Self::handle`] at a given instant, so a test can stand inside or outside a rule's hours.
    async fn handle_at(&self, action: NotifyAction, now: chrono::DateTime<chrono::Utc>) {
        self.withdraw_waiting_fires(&action).await;
        if self.settle_held(&action, now).await {
            return;
        }
        match action {
            NotifyAction::Supersede(old) => self.supersede(old, now).await,
            action => {
                self.deliver_at(action, now, false).await;
            }
        }
    }

    /// An end takes back the fires still waiting to be sent again, before the end itself goes out
    /// (ADR-295 decision 6). The end is still sent: a fire that timed out may have arrived.
    ///
    /// Bounded, because this is the delivery worker's own time. If it cannot be done the retry loop
    /// still asks whether the alert is open before it sends anything.
    async fn withdraw_waiting_fires(&self, action: &NotifyAction) {
        let alert = match action {
            // A waiting fire at the severity the alert no longer has is withdrawn when its turn
            // comes (`notify_retry::still_owed`); withdrawing here would take the new one too.
            NotifyAction::Fire(_)
            | NotifyAction::Update(_)
            | NotifyAction::Regroup(_)
            | NotifyAction::Supersede(_) => return,
            NotifyAction::Resolve(a) | NotifyAction::Suppress(a) => a,
        };
        let Some(store) = self.retry_store() else {
            return;
        };
        let clear = store.clear_fires(&alert.subject, alert.check);
        match tokio::time::timeout(RETRY_STORE_WAIT, clear).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not withdraw a notification waiting to be sent again");
            }
            Err(_) => {
                tracing::warn!("withdrawing a notification waiting to be sent again timed out");
            }
        }
    }

    /// Settle what is held for an alert that has ended (resolve or roll-up), and say whether that
    /// was all there was to do.
    ///
    /// An end whose fire is still held reaches nobody, because its fire never did (ADR-226 decision
    /// 8, kept by ADR-262) - except a channel that does hold the incident, which is closed. A close
    /// that was waiting for the held fire (ADR-015 Inc.1) goes out now: that fire never will.
    async fn settle_held(&self, action: &NotifyAction, now: chrono::DateTime<chrono::Utc>) -> bool {
        let (alert, event) = match action {
            // An update reaches only a channel that heard the fire, so a held fire leaves it
            // nowhere to go by itself (`Dispatcher::dispatch_update`).
            // A move between outages is delivered nowhere at all.
            NotifyAction::Fire(_)
            | NotifyAction::Update(_)
            | NotifyAction::Regroup(_)
            | NotifyAction::Supersede(_) => return false,
            NotifyAction::Resolve(a) => (a, NotifyEvent::Resolve),
            NotifyAction::Suppress(a) => (a, NotifyEvent::Suppress),
        };
        let Some(store) = self.held_store() else {
            return false;
        };
        let rows = match store.held_for(&alert.subject, alert.check).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "could not read held notifications; delivering");
                return false;
            }
        };
        let key = alert.dedup_key();
        let (mut fire_held, mut was_sent) = (false, false);
        let mut ends = Vec::new();
        for row in rows {
            let id = row.id;
            match row.event {
                HeldEvent::Fire => fire_held = true,
                // This alert's own incident was open: the end being handled closes it.
                HeldEvent::Resolve | HeldEvent::Suppress if row.alert.dedup_key() == key => {
                    was_sent = true;
                }
                HeldEvent::Resolve => {
                    ends.push((id, NotifyAction::Resolve(row.alert)));
                    continue;
                }
                HeldEvent::Suppress => {
                    ends.push((id, NotifyAction::Suppress(row.alert)));
                    continue;
                }
            }
            forget_held(store.as_ref(), id).await;
        }
        // Forgotten only once handled: a core that stops in between sends it after it starts.
        for (id, end) in ends {
            self.deliver_at(end, now, false).await;
            forget_held(store.as_ref(), id).await;
        }
        if !fire_held || was_sent {
            return false;
        }
        self.close_where_open(alert, event).await;
        tracing::debug!(subject = %alert.subject, "held fire dropped with its resolve");
        true
    }

    /// Close the incident an alert opened at the severity it no longer has (ADR-015 Inc.1). `old`
    /// is the alert as it was; the fire at the new severity was handled just before.
    ///
    /// While that new fire is held, the old incident is the only one anybody has: its close is
    /// held too and goes out right after the fire, or with the alert's end if that comes first.
    async fn supersede(&self, old: Alert, now: chrono::DateTime<chrono::Utc>) {
        let key = old.dedup_key();
        let held = match self.held_store() {
            Some(store) => match store.held_for(&old.subject, old.check).await {
                Ok(rows) => Some((store, rows)),
                Err(e) => {
                    tracing::warn!(error = %e, "could not read held notifications; closing now");
                    None
                }
            },
            None => None,
        };
        // The old severity's own fire was still held, so rules sent it nowhere.
        let mut never_sent = false;
        if let Some((store, rows)) = held {
            let (own, others): (Vec<&HeldRow>, Vec<&HeldRow>) =
                rows.iter().partition(|r| r.alert.dedup_key() == key);
            let close_held = own.iter().any(|r| r.event != HeldEvent::Fire);
            for row in own.iter().filter(|r| r.event == HeldEvent::Fire) {
                never_sent = !close_held;
                forget_held(store.as_ref(), row.id).await;
            }
            if let Some(fire) = others.iter().find(|r| r.event == HeldEvent::Fire) {
                let routing = self.routing();
                // The default route hears every fire at once, so nothing waits for it.
                for d in &routing.defaults {
                    d.dispatcher.mark_resolved(&key).await;
                }
                let mut somebody_has_it = !never_sent;
                for d in routing.channels.values() {
                    somebody_has_it = somebody_has_it || d.is_active(&key).await;
                }
                if !somebody_has_it {
                    self.forget_side(&old);
                    return;
                }
                // The incident stays open, and so does what is known about its side.
                if close_held {
                    return;
                }
                match store.hold(HeldEvent::Resolve, &old, fire.release_at).await {
                    Ok(()) => return,
                    Err(e) => {
                        tracing::warn!(error = %e, "could not hold a close; sending it now");
                    }
                }
            }
            // The close goes out below, so one that was waiting for this severity's own held fire
            // has nothing left to do.
            for row in own.iter().filter(|r| r.event != HeldEvent::Fire) {
                forget_held(store.as_ref(), row.id).await;
            }
        }
        if never_sent {
            self.close_where_open(&old, NotifyEvent::Resolve).await;
        } else {
            self.deliver_at(NotifyAction::Supersede(old), now, false)
                .await;
        }
    }

    /// Close `alert`'s incident only on the channels known to hold it, and forget it on the rest.
    async fn close_where_open(&self, alert: &Alert, event: NotifyEvent) {
        self.forget_side(alert);
        let facts = self.context(alert, event).await;
        self.close(
            &self.routing(),
            alert,
            event,
            facts.as_ref(),
            CloseTo::Holding,
            "alert resolve dispatched",
        )
        .await;
    }

    /// Send what was held whose rules have opened at `now` (ADR-262 decision 4).
    ///
    /// A held fire goes out only if its alert is still open and not rolled up - and then as the
    /// alert is **now**, so a severity that rose overnight is the one sent, to the rules open now.
    /// One whose rules are all still closed stays held. A held end (written by an earlier version,
    /// which held resolves too) goes out as it was, unless the same alert is open again, in which
    /// case it is stale and dropped. A row is removed once handled.
    pub async fn release(
        &self,
        rows: Vec<HeldRow>,
        active: &[Alert],
        now: chrono::DateTime<chrono::Utc>,
    ) {
        let Some(store) = self.held_store() else {
            return;
        };
        let mut sent: HashSet<(String, yagra_common::CheckId)> = HashSet::new();
        // Alerts whose fire stays held; a close waiting for that fire stays with it.
        let mut waiting: HashSet<(String, yagra_common::CheckId)> = HashSet::new();
        let mut members: Option<HashMap<NodeId, Vec<NodeId>>> = None;
        // Fires first, so an alert's new incident is open before the one it replaces is closed.
        let (fires, ends): (Vec<HeldRow>, Vec<HeldRow>) =
            rows.into_iter().partition(|r| r.event == HeldEvent::Fire);
        for row in fires.into_iter().chain(ends) {
            let about = (row.alert.subject.to_string(), row.alert.check);
            match row.event {
                HeldEvent::Fire => {
                    let live = active
                        .iter()
                        .find(|a| a.subject == row.alert.subject && a.check == row.alert.check);
                    if let Some(a) = live {
                        if a.root_cause.is_none()
                            && !sent.contains(&(a.subject.to_string(), a.check))
                        {
                            // As the outage is now (ADR-270): the open alert does not keep its
                            // members, the other alerts' `root_cause` does.
                            let mut fire = a.clone();
                            let members = members.get_or_insert_with(|| members_by_border(active));
                            fire.grouped = grouped_in(members, a);
                            if !self.deliver_at(NotifyAction::Fire(fire), now, true).await {
                                waiting.insert(about);
                                continue;
                            }
                            sent.insert((a.subject.to_string(), a.check));
                        }
                    }
                }
                HeldEvent::Resolve | HeldEvent::Suppress if waiting.contains(&about) => continue,
                // A held end whose alert is open again under the same identity is stale: sending
                // it would close the incident of an alert that is open.
                HeldEvent::Resolve | HeldEvent::Suppress
                    if active.iter().any(|a| {
                        a.dedup_key() == row.alert.dedup_key() && a.root_cause.is_none()
                    }) => {}
                HeldEvent::Resolve => {
                    self.deliver_at(NotifyAction::Resolve(row.alert), now, true)
                        .await;
                }
                HeldEvent::Suppress => {
                    self.deliver_at(NotifyAction::Suppress(row.alert), now, true)
                        .await;
                }
            }
            forget_held(store.as_ref(), row.id).await;
        }
    }

    /// Deliver one notify action at `now` to where it goes then (ADR-262 decision 4), and say
    /// whether it was handled. A fire the first open matching rule holds, or whose matching rules
    /// are all closed with no catch-all, is held (ADR-262 decision 14) - or, when `releasing` (the
    /// morning's pass over what was held), left where it is and answered `false`.
    ///
    /// 🚨 **A failed hold delivers.** If the held store cannot take the row, the fire goes to every
    /// matching sending rule's channels now (a holding rule names none): a page at night is a
    /// nuisance, a page lost is an outage
    /// nobody hears about.
    async fn deliver_at(
        &self,
        action: NotifyAction,
        now: chrono::DateTime<chrono::Utc>,
        releasing: bool,
    ) -> bool {
        // Resolving names is I/O, so it happens first. A rolled-up alert pays for a
        // lookup it will not use, which the facts cache makes negligible and which is worth not
        // restructuring the suppression checks around.
        let facts = match &action {
            NotifyAction::Fire(a) => self.context(a, NotifyEvent::Fire).await,
            NotifyAction::Resolve(a) | NotifyAction::Supersede(a) => {
                self.context(a, NotifyEvent::Resolve).await
            }
            NotifyAction::Suppress(a) => self.context(a, NotifyEvent::Suppress).await,
            NotifyAction::Update(a) => self.context(a, NotifyEvent::Update).await,
            // A member moved from one outage to another (ADR-270 Inc.4) never paged: nothing to
            // close and nothing to send. The new border's incident hears of it as an update.
            NotifyAction::Regroup(_) => return true,
        };
        let routing = self.routing();
        match action {
            NotifyAction::Regroup(_) => {}
            NotifyAction::Update(alert) => {
                self.update(&routing, &alert, facts.as_ref()).await;
            }
            NotifyAction::Fire(alert) => {
                // Suppressed downstream alert: it's attributed to an upstream root cause and
                // rolled into that incident, so we don't page for it separately (the root
                // cause's own alert — root_cause: None — is what notifies). It still fired
                // for the UI/history; only the duplicate notification is suppressed.
                if let Some(root) = alert.root_cause {
                    tracing::debug!(subject = %alert.subject, %root, "suppressing downstream alert notification (rolled up under root cause)");
                    return true;
                }
                let reach = self.rule_reach();
                let rules = routing.matched(
                    alert.severity,
                    tags_of(facts.as_ref()),
                    alert.subject.node(),
                    &reach,
                );
                let clock = self.clock();
                let catch_all = self.catch_all();
                let node = alert.subject.node();
                // Only a channel this notifier would dispatch to hears the alert: a switched-off
                // one is not in `routing.channels`, and counting it would keep the alert from the
                // catch-all and from being held.
                let hears = |id: &Uuid| routing.channels.contains_key(id);
                let decision = decide_at(&rules, &catch_all, &hears, &clock, node, now);
                let mut held = false;
                // The channels it goes to now, and why it goes to each (ADR-269).
                let (matched, why): (BTreeSet<Uuid>, FireRoute) = match decision.route {
                    RouteNow::Held if releasing => return false,
                    RouteNow::Held => {
                        let until = next_change(&rules, &catch_all, &hears, &clock, node, now);
                        let sending = || -> BTreeSet<Uuid> {
                            rules
                                .iter()
                                .filter(|r| !r.hold)
                                .flat_map(|r| r.channel_ids.iter().copied())
                                .collect()
                        };
                        match self.held_store() {
                            Some(store) => match store.hold(HeldEvent::Fire, &alert, until).await {
                                Ok(()) => {
                                    held = true;
                                    self.hold_close_of_open_incident(
                                        store.as_ref(),
                                        &routing,
                                        &alert,
                                        until,
                                    )
                                    .await;
                                    metrics::counter!(M_HELD, "event" => HeldEvent::Fire.as_str())
                                        .increment(1);
                                    tracing::info!(subject = %alert.subject, "notification held until a routing rule opens");
                                    // The environment's default route still hears it now: it
                                    // is sent every alert, whatever the rules say. No channel is
                                    // sent to, so the reason beside the empty set is never read.
                                    (BTreeSet::new(), FireRoute::CatchAll)
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "could not hold a notification; delivering it now");
                                    (sending(), FireRoute::HoldFailed)
                                }
                            },
                            None => (sending(), FireRoute::HoldFailed),
                        }
                    }
                    RouteNow::Rules(channels) => (channels, FireRoute::Rule(decision.rule)),
                    RouteNow::CatchAll(channels) => (channels, FireRoute::CatchAll),
                    RouteNow::Nowhere => (BTreeSet::new(), FireRoute::CatchAll),
                };
                let side = self.note_side(&alert, held);
                if side.changed {
                    for d in &routing.defaults {
                        d.dispatcher.mark_resolved(&alert.dedup_key()).await;
                    }
                }
                if side.repage {
                    // Only the channels this fire goes to forget it, so each is paged again. A
                    // channel the first side reached and no rule matches now - the node lost the
                    // tag its rule names - is not re-paged, and must stay marked as holding the
                    // incident, or the close skips it and its incident never closes (ADR-259
                    // decision 5).
                    let key = alert.dedup_key();
                    for (id, d) in &routing.channels {
                        if matched.contains(id) {
                            d.mark_resolved(&key).await;
                        }
                    }
                }
                let notification = with_subject_facts(
                    json_notification(&alert, NotifyEvent::Fire, facts.as_ref()),
                    facts.as_ref(),
                );
                let text = (!routing.text.is_empty())
                    .then(|| text_notification(&alert, NotifyEvent::Fire, facts.as_ref()));
                let done = Delivered {
                    alert: &alert,
                    event: NotifyEvent::Fire,
                    facts: facts.as_ref(),
                    message: "alert notification dispatched",
                };
                for d in &routing.defaults {
                    let started = std::time::Instant::now();
                    let at = chrono::Utc::now();
                    let report = d.dispatcher.dispatch(notification.clone()).await;
                    self.after_dispatch(&done, d.target(), &report, at, started)
                        .await;
                }
                for id in matched.iter().copied() {
                    if let Some(d) = routing.channels.get(&id) {
                        let base = routing.builtin_for(id, &notification, text.as_ref());
                        let n = for_channel(id, &routing.overrides, facts.as_ref(), base);
                        let started = std::time::Instant::now();
                        let at = chrono::Utc::now();
                        let report = d.dispatch(n).await;
                        let (route, behind) = match why {
                            FireRoute::Rule(rule) => (
                                DeliveryRoute::Rule,
                                rules
                                    .iter()
                                    .filter(|r| Some(r.id) == rule)
                                    .map(|r| delivery_rule(r))
                                    .collect(),
                            ),
                            FireRoute::CatchAll => (DeliveryRoute::CatchAll, Vec::new()),
                            FireRoute::HoldFailed => {
                                (DeliveryRoute::HoldFailed, rules_naming(&rules, id))
                            }
                        };
                        let target = routing.channel_target(id, route, behind);
                        self.after_dispatch(&done, target, &report, at, started)
                            .await;
                    }
                }
            }
            // A severity the alert no longer has ends like a recovery: same channels, same close.
            NotifyAction::Resolve(alert) | NotifyAction::Supersede(alert) => {
                self.forget_side(&alert);
                // A root-cause-suppressed alert never delivered its fire, so there is no
                // remote incident to close — just clear local dedup (mirror of the fire path).
                if alert.root_cause.is_some() {
                    let key = alert.dedup_key();
                    for d in &routing.defaults {
                        d.dispatcher.mark_resolved(&key).await;
                    }
                    for d in routing.channels.values() {
                        d.mark_resolved(&key).await;
                    }
                    return true;
                }
                // Deliver the resolve to the same channels the fire was routed to (same
                // severity match) so lifecycle-aware channels (PagerDuty/JSM) close their
                // incident; webhook/email keep their no-op default.
                self.close(
                    &routing,
                    &alert,
                    NotifyEvent::Resolve,
                    facts.as_ref(),
                    CloseTo::Routed,
                    "alert resolve dispatched",
                )
                .await;
            }
            NotifyAction::Suppress(alert) => {
                self.forget_side(&alert);
                // A downstream alert that had been paging standalone is now rolled up under its
                // upstream root cause: close its remote incident so on-call isn't left with a
                // separate open page. Mirrors the (non-root-cause) resolve close path — the alert
                // itself stays live in the UI grouped under the root cause. Vendor resolves are
                // idempotent, so a repeat close is harmless.
                self.close(
                    &routing,
                    &alert,
                    NotifyEvent::Suppress,
                    facts.as_ref(),
                    CloseTo::Routed,
                    "downstream alert rolled up (incident closed)",
                )
                .await;
            }
        }
        true
    }

    /// A fire is held although a channel already has this alert's incident open (the value crossed
    /// to the other side of its band). Keep its close beside it, so that the alert's end closes
    /// the incident even after a restart has forgotten which channel has it. The release drops the
    /// close while the alert is open.
    async fn hold_close_of_open_incident(
        &self,
        store: &dyn HeldStore,
        routing: &Routing,
        alert: &Alert,
        until: Option<chrono::DateTime<chrono::Utc>>,
    ) {
        let key = alert.dedup_key();
        let mut open = false;
        for d in routing.channels.values() {
            open = open || d.is_active(&key).await;
        }
        if open {
            if let Err(e) = store.hold(HeldEvent::Resolve, alert, until).await {
                tracing::warn!(error = %e, "could not hold a close beside its fire");
            }
        }
    }

    /// Record the side `alert` is being delivered with, and say who has to be paged again because
    /// of it. `held` says that the rules' channels are not hearing it now. A breach-less alert
    /// (liveness) has no side and never changes one.
    fn note_side(&self, alert: &Alert, held: bool) -> SideChange {
        let Some(breach) = alert.breach.as_ref() else {
            return SideChange::default();
        };
        let direction = breach.direction;
        let mut sides = self.sides.lock().expect("notifier sides lock poisoned");
        let side = sides.entry(alert.dedup_key()).or_insert(Side {
            direction,
            unheard: false,
        });
        let changed = side.direction != direction;
        let repage = changed || side.unheard;
        *side = Side {
            direction,
            unheard: held && repage,
        };
        SideChange { changed, repage }
    }

    /// Drop the side recorded for `alert`: its incident is closing, so the next fire is new.
    fn forget_side(&self, alert: &Alert) {
        self.sides
            .lock()
            .expect("notifier sides lock poisoned")
            .remove(&alert.dedup_key());
    }

    /// Close a remote incident on the channels the fire was routed to, and clear local dedup on
    /// the rest.
    ///
    /// Resolve and roll-up were 32 identical lines apart from their log wording, which is why the
    /// wording is a parameter rather than a merged sentence: it is what an operator greps for, so
    /// both strings are preserved verbatim (ADR-104 decision 5).
    async fn close(
        &self,
        routing: &Routing,
        alert: &Alert,
        event: NotifyEvent,
        facts: Option<&AlertFacts>,
        to: CloseTo,
        message: &'static str,
    ) {
        let key = alert.dedup_key();
        let notification = with_subject_facts(json_notification(alert, event, facts), facts);
        let text = (!routing.text.is_empty()).then(|| text_notification(alert, event, facts));
        // The end goes out at once, whatever the hour (ADR-262 decision 4), to every channel of
        // every rule that matches - not to where a fire would go now. Asking the clock sent the
        // end to a night rule that never heard the day's fire, and, once a restart had forgotten
        // which channels hold the incident, kept it from the day rule's channel that does. A
        // channel that never heard the fire may get a close for nothing; that is the cheaper
        // mistake, because the other one leaves an incident open with nothing left to close it.
        // The catch-all is reached through `is_active` below: it only ever hears a fire no rule
        // could take.
        let reach = self.rule_reach();
        let rules = routing.matched(alert.severity, tags_of(facts), alert.subject.node(), &reach);
        let matched: BTreeSet<Uuid> = rules
            .iter()
            .filter(|r| !r.hold)
            .flat_map(|r| r.channel_ids.iter().copied())
            .collect();
        let done = Delivered {
            alert,
            event,
            facts,
            message,
        };
        for d in &routing.defaults {
            let started = std::time::Instant::now();
            let at = chrono::Utc::now();
            let report = d.dispatcher.dispatch_resolve(notification.clone()).await;
            self.after_dispatch(&done, d.target(), &report, at, started)
                .await;
        }
        for (id, d) in &routing.channels {
            // A channel the fire reached still gets the close when no rule matches any more — the
            // node lost the tag the rule names, say — or its remote incident stays open with
            // nothing left to close it (ADR-259 decision 5).
            let routed = matches!(to, CloseTo::Routed) && matched.contains(id);
            if routed || d.is_active(&key).await {
                let base = routing.builtin_for(*id, &notification, text.as_ref());
                let n = for_channel(*id, &routing.overrides, facts, base);
                let started = std::time::Instant::now();
                let at = chrono::Utc::now();
                let report = d.dispatch_resolve(n).await;
                let target = if matched.contains(id) {
                    routing.channel_target(
                        *id,
                        DeliveryRoute::ClosingRule,
                        rules_naming(&rules, *id),
                    )
                } else {
                    routing.channel_target(*id, DeliveryRoute::OpenIncident, Vec::new())
                };
                self.after_dispatch(&done, target, &report, at, started)
                    .await;
            } else {
                d.mark_resolved(&key).await;
            }
        }
    }

    /// Tell every channel holding the outage's incident who is in it now (ADR-270 decision 3).
    ///
    /// A channel is asked only if it was delivered the border's fire and has not been told it
    /// closed ([`Dispatcher::dispatch_update`]): there is no rule matching here, because the
    /// update adds to an incident that already exists wherever it was sent. A channel with
    /// nothing to send for it (email) answers `Skipped`, which records no row.
    async fn update(&self, routing: &Routing, alert: &Alert, facts: Option<&AlertFacts>) {
        let event = NotifyEvent::Update;
        let notification = with_subject_facts(json_notification(alert, event, facts), facts);
        let text = (!routing.text.is_empty()).then(|| text_notification(alert, event, facts));
        let done = Delivered {
            alert,
            event,
            facts,
            message: "outage update dispatched",
        };
        for d in &routing.defaults {
            let started = std::time::Instant::now();
            let at = chrono::Utc::now();
            if let Some(report) = d.dispatcher.dispatch_update(notification.clone()).await {
                self.after_dispatch(&done, d.target(), &report, at, started)
                    .await;
            }
        }
        for (id, d) in &routing.channels {
            let base = routing.builtin_for(*id, &notification, text.as_ref());
            let n = for_channel(*id, &routing.overrides, facts, base);
            let started = std::time::Instant::now();
            let at = chrono::Utc::now();
            if let Some(report) = d.dispatch_update(n).await {
                let target = routing.channel_target(*id, DeliveryRoute::OpenIncident, Vec::new());
                self.after_dispatch(&done, target, &report, at, started)
                    .await;
            }
        }
    }

    /// Everything that follows one dispatch: the two metrics, the log line, the row that has it
    /// sent again when it failed in a way that may pass (ADR-295), and the delivery-log row
    /// (ADR-195). `to` says which channel it was - none for the environment default route -
    /// and why it went there (ADR-269).
    ///
    /// One function rather than four copies, because the four used to be one `info!` each and
    /// now carry the failure's side and status too - the copies that drift are the ones nobody
    /// reads during an incident.
    async fn after_dispatch(
        &self,
        done: &Delivered<'_>,
        to: Target,
        report: &DispatchReport,
        at: chrono::DateTime<chrono::Utc>,
        started: std::time::Instant,
    ) {
        let channel = to.channel;
        let route = to
            .retry_target()
            .map_or_else(|| "default".to_owned(), |t| t.to_string());
        let outcome = report.outcome;
        record_dispatch(&route, done.event, outcome, started);
        match report.last_failure() {
            Some(f) if matches!(outcome, DispatchOutcome::Failed { .. }) => {
                tracing::warn!(
                    ?outcome,
                    subject = %done.alert.subject,
                    route = %route,
                    side = ?f.side,
                    status = ?f.status,
                    error = %f.message,
                    "{}", done.message
                );
            }
            _ => {
                tracing::info!(?outcome, subject = %done.alert.subject, route = %route, "{}", done.message);
            }
        }
        let delivered = match outcome {
            DispatchOutcome::Delivered { .. } => true,
            DispatchOutcome::Failed { .. } => false,
            // No request left: nothing was delivered or failed, so nothing to log (ADR-195
            // decision 4). A skipped resolve is a webhook or an email, which close nothing.
            DispatchOutcome::Suppressed | DispatchOutcome::Skipped => return,
        };
        // Before the log row, which names it: a log row waiting on nothing reads as withdrawn.
        let (retry_id, kept) = if report.worth_retrying() {
            self.keep_for_retry(done, to.retry_target(), at)
                .await
                .map_or((None, false), |(id, kept)| (Some(id), kept))
        } else {
            (None, false)
        };
        let log = self
            .delivery_log
            .read()
            .expect("notifier delivery log lock poisoned")
            .clone();
        if let Some(log) = log {
            log.record(DeliveryRecord {
                at,
                channel_id: channel,
                channel_kind: to.kind,
                channel_name: to.name,
                destination: to.destination,
                route: to.route,
                route_rules: to.rules,
                event: done.event.into(),
                subject: done.alert.subject.to_string(),
                check_id: Some(done.alert.check.as_uuid()),
                node_id: done.alert.node().map(|n| n.as_uuid()),
                subject_name: done
                    .facts
                    .map(|f| f.subject_name.clone())
                    .filter(|n| !n.is_empty()),
                severity: Some(done.alert.severity),
                delivered,
                retry_id,
                kept,
                duration: started.elapsed(),
                attempts: report.attempts.clone(),
            });
        }
    }

    /// Keep a failed notification to be sent again, and say under which id and whether the store
    /// confirmed it. `None` when it is not kept: an outage update, no store, or a store that could
    /// not take it - which loses it, as every failure did before ADR-295.
    ///
    /// A store that did not answer in time may still have taken it, so the id is handed out
    /// unconfirmed: without it the log row would say "failed" for good about a page sent later.
    async fn keep_for_retry(
        &self,
        done: &Delivered<'_>,
        target: Option<RetryTarget>,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Option<(Uuid, bool)> {
        let event = match done.event {
            NotifyEvent::Fire => HeldEvent::Fire,
            NotifyEvent::Resolve => HeldEvent::Resolve,
            NotifyEvent::Suppress => HeldEvent::Suppress,
            // A fire that is still owed names every node in the outage when it goes out. When the
            // fire did arrive, the nodes this update added are lost to the incident until the next
            // update or its close: accepted, the page itself was delivered (ADR-295).
            NotifyEvent::Update => return None,
        };
        let store = self.retry_store()?;
        let row = RetryRow::new(target?, event, done.alert, at);
        let unconfirmed = match tokio::time::timeout(RETRY_STORE_WAIT, store.put(&row)).await {
            Ok(Ok(())) => return Some((row.id, true)),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not keep a failed notification; it is lost");
                None
            }
            Err(_) => {
                tracing::warn!("keeping a failed notification timed out; it may be lost");
                Some((row.id, false))
            }
        };
        metrics::counter!(M_RETRY_LOST).increment(1);
        unconfirmed
    }

    fn dispatcher_for(
        routing: &Routing,
        target: RetryTarget,
    ) -> Option<&Arc<Dispatcher<Arc<dyn NotifyChannel>>>> {
        match target {
            RetryTarget::Channel(id) => routing.channels.get(&id),
            RetryTarget::Default(kind) => routing
                .defaults
                .iter()
                .find(|d| d.kind == kind)
                .map(|d| &d.dispatcher),
        }
    }

    /// Whether this core can send to `target` at the moment: a channel that is switched off, or
    /// not loaded yet, cannot be.
    pub(crate) fn has_target(&self, target: RetryTarget) -> bool {
        Self::dispatcher_for(&self.routing(), target).is_some()
    }

    /// Whether the last thing `target` did was fail in a way that may pass.
    pub(crate) fn is_failing(&self, target: RetryTarget) -> bool {
        Self::dispatcher_for(&self.routing(), target).is_some_and(|d| d.is_failing())
    }

    /// Send one notification to one target again, once, if `still_owed` says so under that target's
    /// lock ([`Dispatcher::redeliver`]). Written as it is now: the current template, names and
    /// link. `None` when this core has no such target.
    pub(crate) async fn redeliver_to<F, Fut>(
        &self,
        target: RetryTarget,
        event: HeldEvent,
        alert: &Alert,
        still_owed: F,
    ) -> Option<Redelivered>
    where
        F: FnOnce() -> Fut + Send,
        Fut: std::future::Future<Output = Option<bool>> + Send,
    {
        let (event, kind) = match event {
            HeldEvent::Fire => (NotifyEvent::Fire, Redelivery::Fire),
            HeldEvent::Resolve => (NotifyEvent::Resolve, Redelivery::Close),
            HeldEvent::Suppress => (NotifyEvent::Suppress, Redelivery::Close),
        };
        let facts = self.context(alert, event).await;
        let facts = facts.as_ref();
        let routing = self.routing();
        let dispatcher = Self::dispatcher_for(&routing, target)?;
        let json = with_subject_facts(json_notification(alert, event, facts), facts);
        let notification = match target {
            RetryTarget::Default(_) => json,
            RetryTarget::Channel(id) => {
                let text = routing
                    .text
                    .contains(&id)
                    .then(|| text_notification(alert, event, facts));
                let base = routing.builtin_for(id, &json, text.as_ref());
                for_channel(id, &routing.overrides, facts, base)
            }
        };
        Some(dispatcher.redeliver(notification, kind, still_owed).await)
    }
}

/// Every border's rolled-up down nodes among `active`: the engine's own answer, so a fire sent
/// later from what is open names the members the engine would have put on it (ADR-270). Built
/// once per release pass, so a morning that releases many held fires reads `active` once, not
/// once each.
fn members_by_border(active: &[Alert]) -> HashMap<NodeId, Vec<NodeId>> {
    yagra_alert::engine::members_by_border(active)
}

/// What `border`'s fire carries, read from [`members_by_border`]: its members when it is a
/// liveness alert, nothing otherwise.
fn grouped_in(members: &HashMap<NodeId, Vec<NodeId>>, border: &Alert) -> Vec<NodeId> {
    if border.metric != crate::alerts::LIVENESS {
        return Vec::new();
    }
    border
        .node()
        .and_then(|n| members.get(&n))
        .cloned()
        .unwrap_or_default()
}

/// Forget one held notification that has been handled.
async fn forget_held(store: &dyn HeldStore, id: i64) {
    if let Err(e) = store.remove(id).await {
        tracing::warn!(error = %e, id, "could not forget a held notification");
    }
}

/// The side of its band an alert was last delivered with.
#[derive(Debug, Clone, Copy)]
struct Side {
    direction: Direction,
    /// The fire for this side was held, so the channels that have the incident do not know it.
    unheard: bool,
}

/// Who a fire has to page again although they have the alert's incident open.
#[derive(Debug, Clone, Copy, Default)]
struct SideChange {
    /// The default route, which hears every fire at once.
    changed: bool,
    /// The channels the rules send this fire to.
    repage: bool,
}

/// Which channels a close goes to.
#[derive(Debug, Clone, Copy)]
enum CloseTo {
    /// Every channel a matching rule names, and every other one known to hold the incident.
    Routed,
    /// Only the channels known to hold it: the fire is known to have gone to no other.
    Holding,
}

/// What every dispatch of one notify action shares, for [`Notifier::after_dispatch`].
struct Delivered<'a> {
    alert: &'a Alert,
    event: NotifyEvent,
    facts: Option<&'a AlertFacts>,
    /// The log wording, which an operator greps for and so is kept verbatim (ADR-104 decision 5).
    message: &'static str,
}

/// Why a fire goes to the channels it goes to, decided once per fire (ADR-269).
#[derive(Debug, Clone, Copy)]
enum FireRoute {
    /// The rule that decided (`rule_time::Decision::rule`).
    Rule(Option<Uuid>),
    /// The catch-all's channels.
    CatchAll,
    /// A hold that could not be stored: every matching sending rule's channels.
    HoldFailed,
}

/// Which channel a delivery went to and why, for its delivery-log row (ADR-269).
struct Target {
    /// `None` for the environment default route.
    channel: Option<Uuid>,
    /// Which kind of the default route it was, when it was that.
    default: Option<DefaultRouteKind>,
    kind: Option<ChannelKind>,
    name: Option<String>,
    destination: Option<String>,
    route: DeliveryRoute,
    rules: Vec<DeliveryRule>,
}

impl Target {
    /// The same target as a waiting notification names it.
    fn retry_target(&self) -> Option<RetryTarget> {
        self.channel
            .map(RetryTarget::Channel)
            .or(self.default.map(RetryTarget::Default))
    }
}

impl DefaultRoute {
    /// The environment default route, which hears every alert whatever the rules say.
    fn target(&self) -> Target {
        Target {
            channel: None,
            default: Some(self.kind),
            kind: Some(self.kind.channel_kind()),
            name: None,
            destination: self.destination.clone(),
            route: DeliveryRoute::DefaultRoute,
            rules: Vec::new(),
        }
    }
}

impl Routing {
    /// Channel `id`, reached for `route` through `rules`.
    fn channel_target(&self, id: Uuid, route: DeliveryRoute, rules: Vec<DeliveryRule>) -> Target {
        Target {
            channel: Some(id),
            default: None,
            kind: self.kinds.get(&id).copied(),
            name: self.names.get(&id).cloned(),
            destination: self.destinations.get(&id).cloned(),
            route,
            rules,
        }
    }
}

/// A rule as the delivery log names it: its id and its name now.
fn delivery_rule(rule: &RoutingRule) -> DeliveryRule {
    DeliveryRule {
        id: rule.id,
        name: rule.name.clone(),
    }
}

/// The sending rules among `rules` that name `channel` - the ones a close or a failed hold
/// reached it through.
fn rules_naming(rules: &[&RoutingRule], channel: Uuid) -> Vec<DeliveryRule> {
    rules
        .iter()
        .filter(|r| !r.hold && r.channel_ids.contains(&channel))
        .map(|r| delivery_rule(r))
        .collect()
}

/// The subject node's effective labels, for [`Routing::matched`] — empty when nothing was
/// resolved, which matches only the rules that name no tags.
fn tags_of(facts: Option<&AlertFacts>) -> &[String] {
    facts.map_or(&[], |f| f.tags.as_slice())
}

/// Hang the subject node's tags (ADR-135) and the alert's facts as key/value pairs (ADR-194) on a
/// notification.
///
/// Applied to the **built-in** notification, before `for_channel` renders any template, because
/// `for_channel` carries every field it does not rewrite through from the built-in — so doing it
/// here means the tags reach a templated channel and an untemplated one identically.
///
/// `None` facts is the ordinary case on a deployment with no PagerDuty, JSM or email channel and
/// no template: nothing is resolved, so there is nothing to hang.
fn with_subject_facts(n: Notification, facts: Option<&AlertFacts>) -> Notification {
    match facts {
        Some(f) => n
            .with_tags(f.tags.clone())
            .with_details(crate::alerts::notify_text::details(f))
            .with_link(f.node_url.clone()),
        None => n,
    }
}

/// Whether a channel of this kind reads the alert's facts with no template (see
/// [`Notifier::any_facts_channel`]).
fn reads_facts(kind: ChannelKind) -> bool {
    match kind {
        ChannelKind::PagerDuty | ChannelKind::Jsm | ChannelKind::Email => true,
        ChannelKind::Webhook => false,
    }
}

/// The built-in notification for a channel of this kind (ADR-194): the alert as JSON for the
/// channels a program reads (webhook, PagerDuty), the text a person reads for JSM and email.
/// Delivery, the template preview and the test send all start here, so the three cannot disagree.
pub(crate) fn builtin_for_kind(
    kind: ChannelKind,
    alert: &Alert,
    event: NotifyEvent,
    facts: Option<&AlertFacts>,
) -> Notification {
    if body_must_be_json(kind) {
        with_subject_facts(json_notification(alert, event, facts), facts)
    } else {
        text_notification(alert, event, facts)
    }
}

/// The text built-in (`notify_text`). With no resolved facts it still renders, naming the node by
/// id: the facts `context_for` builds from the alert alone. A notification is never dropped for
/// want of a name.
fn text_notification(
    alert: &Alert,
    event: NotifyEvent,
    facts: Option<&AlertFacts>,
) -> Notification {
    let fallback;
    let facts = match facts {
        Some(f) => f,
        None => {
            fallback = context_for(alert, event, &HashMap::new());
            &fallback
        }
    };
    with_subject_facts(
        Notification::for_alert(
            alert,
            crate::alerts::notify_text::subject(alert, facts),
            crate::alerts::notify_text::body(alert, facts),
        ),
        Some(facts),
    )
}

/// The editor's draft subject for a channel of this kind (ADR-039 Inc.2, ADR-194 decision 6).
#[must_use]
pub(crate) const fn builtin_subject_template_for(
    kind: ChannelKind,
    event: NotifyEvent,
) -> &'static str {
    match kind {
        ChannelKind::Webhook | ChannelKind::PagerDuty => builtin_node_subject_template(event),
        ChannelKind::Jsm | ChannelKind::Email => {
            crate::alerts::notify_text::node_subject_template(event)
        }
    }
}

/// The editor's draft body for a channel of this kind (ADR-197 decision 2): the text body for
/// JSM and email, and `None` for webhook and PagerDuty, whose built-in body is the whole alert as
/// JSON and has no template.
#[must_use]
pub(crate) fn builtin_body_template_for(kind: ChannelKind, event: NotifyEvent) -> Option<String> {
    match kind {
        ChannelKind::Webhook | ChannelKind::PagerDuty => None,
        ChannelKind::Jsm | ChannelKind::Email => {
            Some(crate::alerts::notify_text::node_body_template(event))
        }
    }
}

/// The built-in notification with no facts resolved — a node is named by its id. See
/// [`json_notification`]. Test vocabulary: every production path passes the facts it has.
#[cfg(test)]
pub(crate) fn builtin_notification(alert: &Alert, event: NotifyEvent) -> Notification {
    json_notification(alert, event, None)
}

/// The built-in notification a program reads: the whole alert as JSON, and a one-line summary.
///
/// **The payload is unchanged by ADR-196; the summary is not.** A node's summary used to be
/// `node <uuid> is critical`, which is what PagerDuty showed the person it paged. It is now the
/// same title JSM and email carry (`notify_text::subject`): the node's name when the facts were
/// resolved, its id when they were not, and the alert's name either way.
///
/// **Deliberately a `format!` and not a built-in template** (ADR-039 decision 3). This is what
/// every failure path lands on, so it must not depend on the machinery that just failed.
fn json_notification(
    alert: &Alert,
    event: NotifyEvent,
    facts: Option<&AlertFacts>,
) -> Notification {
    let summary = match (&alert.subject, event) {
        (Subject::Node(_), _) => {
            let fallback;
            let facts = match facts {
                Some(f) => f,
                None => {
                    fallback = context_for(alert, event, &HashMap::new());
                    &fallback
                }
            };
            crate::alerts::notify_text::subject(alert, facts)
        }
        (Subject::Pool(pool), NotifyEvent::Fire) => {
            format!("poller pool \"{pool}\" has no live poller — its nodes are not being monitored")
        }
        (Subject::Pool(pool), NotifyEvent::Resolve) => {
            format!("resolved: poller pool \"{pool}\" has a live poller again")
        }
        // Unreachable today — a pool alert is raised through `raise_event_alert`, which sets
        // `root_cause: None`, and the link graph a roll-up walks is a graph of nodes. Spelled
        // out anyway so a future suppression path cannot silently emit node-shaped wording.
        (Subject::Pool(pool), NotifyEvent::Suppress) => {
            format!("rolled up: poller pool \"{pool}\" suppressed")
        }
        // Unreachable: only a node's liveness alert has members (ADR-270).
        (Subject::Pool(pool), NotifyEvent::Update) => {
            format!("update: poller pool \"{pool}\" has no live poller")
        }
        // Like a node, an organization is named by id here: the built-in text has only the alert
        // to go on, and a templated channel gets the name through `notify_facts` (`subject_name`).
        (Subject::MerakiOrg(org), NotifyEvent::Fire) => format!(
            "Meraki organization {org}: the Dashboard API is not answering — its devices' states \
             are the last ones collected"
        ),
        (Subject::MerakiOrg(org), NotifyEvent::Resolve) => {
            format!("resolved: Meraki organization {org} is being collected again")
        }
        // Unreachable today, for the reason the pool arm gives. Spelled out for the same one.
        (Subject::MerakiOrg(org), NotifyEvent::Suppress) => {
            format!("rolled up: Meraki organization {org} suppressed")
        }
        // Unreachable, as the pool's update is.
        (Subject::MerakiOrg(org), NotifyEvent::Update) => {
            format!("update: Meraki organization {org}: the Dashboard API is not answering")
        }
        (Subject::CloudOrg(org), event) => {
            crate::alerts::notify_text::cloud_org_title(&org.to_string(), event)
        }
        (Subject::ConfigRemote, event) => crate::alerts::notify_text::config_remote_title(event),
    };
    let payload = with_grouped_names(
        with_node_url(
            serde_json::to_string(alert).unwrap_or_else(|_| "{}".to_owned()),
            facts.and_then(|f| f.node_url.as_deref()),
        ),
        alert,
        event,
        facts,
    );
    Notification::for_alert(alert, summary, payload)
}

/// The built-in alert JSON with `event` and the grouped nodes' names added (ADR-270), when the
/// alert has members on a fire or an update. `grouped` is ids; a program reading the page wants
/// names too, and an update is told apart from the fire it adds to by `"event": "update"`.
/// Untouched otherwise, so every other alert's body is byte-identical to before.
///
/// Both lists stop at [`yagra_common::GROUPED_NODES_MAX`] and `grouped_count` says how many there
/// are: an outage of thousands of nodes would otherwise grow the body past what a channel takes
/// (PagerDuty refuses an event over 512 KB). Facts that could not be read name each member by id,
/// as the built-in text does, rather than dropping the fields.
fn with_grouped_names(
    payload: String,
    alert: &Alert,
    event: NotifyEvent,
    facts: Option<&AlertFacts>,
) -> String {
    if alert.grouped.is_empty() || !yagra_common::grouped_event(event) {
        return payload;
    }
    let fallback;
    let facts = match facts {
        Some(f) => f,
        None => {
            fallback = context_for(alert, event, &HashMap::new());
            &fallback
        }
    };
    match serde_json::from_str::<serde_json::Value>(&payload) {
        Ok(serde_json::Value::Object(mut obj)) => {
            if let Some(serde_json::Value::Array(ids)) = obj.get_mut("grouped") {
                ids.truncate(yagra_common::GROUPED_NODES_MAX);
            }
            obj.insert("event".to_owned(), serde_json::Value::from(event.as_str()));
            obj.insert(
                "grouped_count".to_owned(),
                serde_json::Value::from(facts.grouped_count),
            );
            obj.insert(
                "grouped_nodes".to_owned(),
                serde_json::json!(facts.grouped_nodes),
            );
            serde_json::Value::Object(obj).to_string()
        }
        _ => payload,
    }
}

/// The built-in alert JSON with the node's page added at the top as `node_url` (ADR-260), when
/// there is one. Without a link the text comes back untouched, byte for byte: a deployment that
/// has not set a WebUI address sends exactly what it sent before.
fn with_node_url(payload: String, node_url: Option<&str>) -> String {
    let Some(url) = node_url else {
        return payload;
    };
    match serde_json::from_str::<serde_json::Value>(&payload) {
        Ok(serde_json::Value::Object(mut obj)) => {
            obj.insert("node_url".to_owned(), serde_json::Value::from(url));
            serde_json::Value::Object(obj).to_string()
        }
        _ => payload,
    }
}

/// The built-in subject of a **node** alert, written as a notification template (ADR-039 Inc.2).
///
/// The editor opens a channel that has no template on this text, as a draft the operator can edit,
/// so they start from what is sent today instead of an empty field. Since ADR-196 it is one draft
/// for all four kinds, because every kind's built-in subject is the same sentence
/// (`notify_text::subject`, which `notify_text::node_subject_template` writes as a template). It is
/// served rather than copied into the WebUI because a second copy in another language would drift
/// from the wording with nothing to notice.
/// `every_builtin_subject_template_renders_the_builtin_subject` pins the two together.
///
/// Node alerts only: a poller pool's and a Meraki organization's built-in wording are separate
/// sentences, and they keep being sent as long as the operator saves the draft untouched — the
/// editor stores no template in that case.
#[must_use]
pub(crate) const fn builtin_node_subject_template(event: NotifyEvent) -> &'static str {
    crate::alerts::notify_text::node_subject_template(event)
}

/// Counter for a template that could not be used and fell back to the built-in format (ADR-039).
///
/// The `reason` label is the point: `compile` means a template stored before it could be validated,
/// `render` a runtime failure, `too_large` an output past the cap, and `not_json` a body a JSON
/// channel would have mangled. They send an operator to four different places.
const M_TEMPLATE_ERR: &str = "yagra_notification_template_errors_total";

/// What one channel actually receives: its template's output, or — if it has no template, or the
/// template could not be used — the built-in text unchanged.
///
/// **This function cannot fail.** A template is operator-authored text that runs for the first time
/// during an outage; letting a mistake in it swallow the page would make the feature worse than not
/// having it (ADR-039 decision 5). Fallback is per field, so a typo in the body does not also
/// discard a subject that was written correctly.
fn for_channel(
    channel: Uuid,
    overrides: &HashMap<Uuid, ChannelOverride>,
    facts: Option<&AlertFacts>,
    builtin: &Notification,
) -> Notification {
    let (Some(over), Some(facts)) = (overrides.get(&channel), facts) else {
        return builtin.clone();
    };
    let rendered = render_with_fallback(
        Some(&over.template),
        facts,
        over.needs_json,
        &builtin.summary,
        &builtin.payload,
    );
    for failure in &rendered.failures {
        metrics::counter!(M_TEMPLATE_ERR, "reason" => failure.kind.as_str()).increment(1);
        tracing::warn!(
            channel = %channel,
            field = failure.field.as_str(),
            reason = failure.kind.as_str(),
            detail = %failure.message,
            "notification template unusable; sent the built-in format instead"
        );
    }
    Notification {
        summary: rendered.subject,
        payload: rendered.body,
        ..builtin.clone()
    }
}

/// Match a routing rule's severity against an alert's (separate fn for unit testing). A rule with
/// no severity takes every alert; one with a severity takes that severity and every one above it
/// ([`Severity::routes_to`], ADR-277 Inc.2).
#[must_use]
fn rule_matches_severity(rule_severity: Option<Severity>, alert_severity: Severity) -> bool {
    rule_severity.is_none_or(|s| s.routes_to(alert_severity))
}

/// Which nodes each routing rule's folders reach, by rule id (ADR-262): every node filed in one
/// of the rule's folders or any folder beneath them. A rule naming no folder is absent.
pub type RuleReach = HashMap<Uuid, HashSet<NodeId>>;

/// Match a routing rule against the subject (ADR-262 decisions 1 and 10): the rule's folders and
/// tags (one or all of them, by `tag_match`, ADR-267), joined by its `join`, through
/// [`crate::alerts::applies_to::reaches`]. A subject that is
/// not a node matches only the rule that names nothing.
#[must_use]
fn rule_matches_target(
    rule: &RoutingRule,
    node_tags: &[String],
    node: Option<NodeId>,
    reach: &RuleReach,
) -> bool {
    crate::alerts::applies_to::reaches(
        &rule.group_ids,
        &rule.tags,
        rule.join,
        rule.tag_match,
        || node.is_some_and(|n| reach.get(&rule.id).is_some_and(|set| set.contains(&n))),
        node_tags,
    )
}

/// Which nodes each rule's folders reach (ADR-262): `nodes` is every node's own folder, `edges`
/// the folder tree. Pure, so the refresh that calls it and the coverage that will share it agree.
#[must_use]
pub fn rule_reach(
    rules: &[RoutingRule],
    nodes: &[(NodeId, Option<Uuid>)],
    edges: &[(Uuid, Option<Uuid>)],
) -> RuleReach {
    let mut out = RuleReach::new();
    for r in rules.iter().filter(|r| !r.group_ids.is_empty()) {
        let folders: HashSet<Uuid> = r
            .group_ids
            .iter()
            .flat_map(|g| yagra_base::groups::group_subtree(edges, *g))
            .collect();
        let reached = nodes
            .iter()
            .filter(|(_, g)| g.is_some_and(|g| folders.contains(&g)))
            .map(|(n, _)| *n)
            .collect();
        out.insert(r.id, reached);
    }
    out
}

#[cfg(test)]
mod template_tests {
    use super::*;
    use crate::alerts::notify_facts::tests::threshold_alert;
    use crate::alerts::notify_render::FailureKind;
    use yagra_common::{sample_facts, NodeId};

    fn over(subject: Option<&str>, body: Option<&str>, needs_json: bool) -> ChannelOverride {
        ChannelOverride {
            template: ChannelTemplate {
                free_layout: false,
                subject: subject.map(str::to_owned),
                body: body.map(str::to_owned),
            },
            needs_json,
        }
    }

    /// The editor's draft is [`builtin_node_subject_template`], and it is only honest if rendering
    /// it sends exactly what no template sends. Rendered through the real renderer against every
    /// preview sample, so a reworded `format!` or a renamed variable fails here, not in an inbox.
    ///
    /// Per channel kind since ADR-194, and against unresolved facts too, where the name is the id.
    /// Since ADR-196 all four kinds share one draft, so this is what holds them to it.
    #[test]
    fn every_builtin_subject_template_renders_the_builtin_subject() {
        let mut compared = 0;
        for kind in [
            ChannelKind::Webhook,
            ChannelKind::Email,
            ChannelKind::PagerDuty,
            ChannelKind::Jsm,
        ] {
            for sample in yagra_common::PreviewSample::ALL {
                let (alert, resolved) = crate::alerts::notify_facts::preview_sample(sample);
                for resolved in [resolved, HashMap::new()] {
                    for event in NotifyEvent::ALL {
                        let mut facts = context_for(&alert, event, &resolved);
                        facts.if_name = crate::alerts::notify_facts::preview_port_name(sample);
                        let template = ChannelTemplate {
                            free_layout: false,
                            subject: Some(builtin_subject_template_for(kind, event).to_owned()),
                            body: None,
                        };
                        let rendered =
                            render_with_fallback(Some(&template), &facts, false, "FELL BACK", "{}");
                        assert!(rendered.failures.is_empty(), "{:?}", rendered.failures);
                        assert_eq!(
                            rendered.subject,
                            builtin_for_kind(kind, &alert, event, Some(&facts)).summary,
                            "the {kind:?} {} {} draft does not render the built-in subject",
                            sample.as_str(),
                            event.as_str()
                        );
                        compared += 1;
                    }
                }
            }
        }
        assert_eq!(
            compared, 64,
            "4 kinds x 2 samples x resolved or not x 4 points"
        );
    }

    /// The built-in body as a template renders the built-in body, byte for byte (ADR-197
    /// decision 1) — at every point in the alert's life, for both samples, with and without the
    /// node's facts resolved, and for an alert about a table row. Webhook and PagerDuty have no
    /// body template, and say so.
    #[test]
    fn every_builtin_body_template_renders_the_builtin_body() {
        let mut compared = 0;
        for kind in [ChannelKind::Webhook, ChannelKind::PagerDuty] {
            for event in NotifyEvent::ALL {
                assert_eq!(builtin_body_template_for(kind, event), None);
            }
        }
        for kind in [ChannelKind::Email, ChannelKind::Jsm] {
            for sample in yagra_common::PreviewSample::ALL {
                let (alert, resolved) = crate::alerts::notify_facts::preview_sample(sample);
                for resolved in [resolved, HashMap::new()] {
                    for event in NotifyEvent::ALL {
                        let mut base = context_for(&alert, event, &resolved);
                        base.if_name = crate::alerts::notify_facts::preview_port_name(sample);
                        // Every optional line, on and off: no port name beside an index, a row
                        // name, a flapping node, no labels.
                        let mut no_name = base.clone();
                        no_name.if_name = None;
                        let mut row = base.clone();
                        row.ifindex = None;
                        row.if_name = None;
                        row.row_name = Some("I/O".to_owned());
                        row.flapping = true;
                        row.tags = Vec::new();
                        row.threshold = Some(0.25);
                        for facts in [base, no_name, row] {
                            let template = ChannelTemplate {
                                free_layout: false,
                                subject: None,
                                body: builtin_body_template_for(kind, event),
                            };
                            let rendered = render_with_fallback(
                                Some(&template),
                                &facts,
                                false,
                                "",
                                "FELL BACK",
                            );
                            assert!(rendered.failures.is_empty(), "{:?}", rendered.failures);
                            assert_eq!(
                                rendered.body,
                                builtin_for_kind(kind, &alert, event, Some(&facts)).payload,
                                "the {kind:?} {} {} body draft does not render the built-in body",
                                sample.as_str(),
                                event.as_str()
                            );
                            compared += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(
            compared, 96,
            "2 kinds x 2 samples x resolved or not x 4 points x 3 shapes"
        );
    }

    /// The copy the code editor offers with free layout on (`templateDisplay.ts`'s
    /// `laidOutBuiltinSource`, ADR-199) sends the built-in text, at every point in the alert's life.
    ///
    /// The layout is written in TypeScript and rendered here, so the two meet in a committed file,
    /// `web/src/pages/laidOutBuiltin.json`, with one writer per half: this test writes `builtin`
    /// (what `GET …/builtin-template` serves), and `freeLayout.test.ts` writes `laid` (what the
    /// editor makes of it) and fails when the function no longer makes that. What this test proves
    /// is that [`crate::alerts::notify_render::lay_out`] turns `laid` back into the built-in, line breaks
    /// and all. Regenerate `builtin` with `UPDATE_LAID_OUT_BUILTIN=1`, then `laid` with
    /// `UPDATE_LAID_OUT_BUILTIN=1 npx vitest run src/pages/freeLayout.test.ts` in `web/`.
    #[test]
    fn the_laid_out_builtin_sends_the_builtin() {
        const KINDS: [ChannelKind; 2] = [ChannelKind::Email, ChannelKind::Jsm];
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../web/src/pages/laidOutBuiltin.json");
        let builtin_of = |kind: ChannelKind| {
            serde_json::Value::Array(
                NotifyEvent::ALL
                    .into_iter()
                    .map(|e| {
                        serde_json::json!({
                            "event": e.as_str(),
                            "subject": builtin_subject_template_for(kind, e),
                            "body": builtin_body_template_for(kind, e),
                        })
                    })
                    .collect(),
            )
        };
        let mut fixture: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        if std::env::var_os("UPDATE_LAID_OUT_BUILTIN").is_some() {
            for kind in KINDS {
                let entry = fixture
                    .as_object_mut()
                    .expect("the fixture is an object")
                    .entry(kind.as_str())
                    .or_insert_with(|| serde_json::json!({}));
                entry["builtin"] = builtin_of(kind);
            }
            let text = serde_json::to_string_pretty(&fixture).expect("serialize the fixture");
            std::fs::write(&path, format!("{text}\n")).expect("write laidOutBuiltin.json");
            return;
        }
        let mut compared = 0;
        for kind in KINDS {
            let entry = &fixture[kind.as_str()];
            assert_eq!(
                entry["builtin"],
                builtin_of(kind),
                "web/src/pages/laidOutBuiltin.json is stale for {kind:?}. Regenerate it with:\n    \
                 UPDATE_LAID_OUT_BUILTIN=1 cargo test -p yagra-core the_laid_out_builtin_sends_the_builtin\n\
                 then `UPDATE_LAID_OUT_BUILTIN=1 npx vitest run src/pages/freeLayout.test.ts` in web/."
            );
            let laid = |field: &str| {
                entry["laid"][field]
                    .as_str()
                    .unwrap_or_else(|| panic!("laidOutBuiltin.json has no {kind:?} laid {field}"))
                    .to_owned()
            };
            let template = ChannelTemplate {
                free_layout: true,
                subject: Some(laid("subject")),
                body: Some(laid("body")),
            };
            assert!(template.subject.as_deref().unwrap().contains("\n  "));
            for sample in yagra_common::PreviewSample::ALL {
                let (alert, resolved) = crate::alerts::notify_facts::preview_sample(sample);
                for event in NotifyEvent::ALL {
                    let mut facts = context_for(&alert, event, &resolved);
                    facts.if_name = crate::alerts::notify_facts::preview_port_name(sample);
                    let rendered =
                        render_with_fallback(Some(&template), &facts, false, "FELL", "FELL");
                    assert!(rendered.failures.is_empty(), "{:?}", rendered.failures);
                    let builtin = builtin_for_kind(kind, &alert, event, Some(&facts));
                    assert_eq!(rendered.subject, builtin.summary);
                    assert_eq!(rendered.body, builtin.payload);
                    compared += 1;
                }
            }
        }
        assert_eq!(compared, 16, "2 kinds x 2 samples x 4 points");
    }

    /// Webhook and PagerDuty are read by programs: the built-in payload is still the whole alert as
    /// JSON, byte for byte (ADR-194, ADR-196). The summary is what ADR-196 changed — it is the same
    /// title JSM and email carry, naming the node by id when no facts were resolved.
    ///
    /// Compared against `Alert`'s own serialization and `notify_text::subject`, not against
    /// `builtin_notification`, which is now this same function and would pass whatever it sent.
    #[test]
    fn a_program_reads_the_same_json_it_always_did() {
        let alert = threshold_alert(NodeId::new());
        let json = serde_json::to_string(&alert).expect("an alert serializes");
        for kind in [ChannelKind::Webhook, ChannelKind::PagerDuty] {
            for event in NotifyEvent::ALL {
                let n = builtin_for_kind(kind, &alert, event, None);
                assert_eq!(n.payload, json, "{kind:?} {event:?}");
                let facts = context_for(&alert, event, &HashMap::new());
                assert_eq!(
                    n.summary,
                    crate::alerts::notify_text::subject(&alert, &facts)
                );
            }
        }
    }

    /// JSM and email are read by people: the built-in body is text, never the alert JSON, and it
    /// is there even when no facts could be resolved.
    #[test]
    fn a_person_reads_text_even_with_no_facts() {
        let alert = threshold_alert(NodeId::new());
        for kind in [ChannelKind::Jsm, ChannelKind::Email] {
            for event in NotifyEvent::ALL {
                let n = builtin_for_kind(kind, &alert, event, None);
                assert!(
                    serde_json::from_str::<serde_json::Value>(&n.payload).is_err(),
                    "{kind:?} body is JSON: {}",
                    n.payload
                );
                assert!(n.payload.starts_with(&n.summary), "{}", n.payload);
            }
        }
    }

    /// The editor strikes through the part of a JSM title past the cut; it is only honest if the
    /// cut is the one this channel makes.
    #[test]
    fn the_editor_cuts_a_jsm_title_where_the_channel_does() {
        let ts = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../web/src/pages/templateModel.ts"),
        )
        .expect("web/src/pages/templateModel.ts");
        let line = ts
            .lines()
            .find(|l| l.starts_with("export const JSM_MESSAGE_MAX_CHARS"))
            .expect("JSM_MESSAGE_MAX_CHARS is declared in templateModel.ts");
        let value: usize = line
            .trim_end_matches(';')
            .rsplit('=')
            .next()
            .and_then(|v| v.trim().parse().ok())
            .expect("a plain number");
        assert_eq!(value, JSM_MESSAGE_MAX_CHARS);
    }

    /// The exact text every deployment receives today. **A change here is a change to every
    /// operator's inbox**, so it is pinned rather than described: the whole N-1 story of ADR-039
    /// is that a channel with no template sends what it sent before, byte for byte.
    ///
    /// ADR-196 changed it once, deliberately: the summary names the alert ("Ping response time")
    /// instead of saying only the state, and drops the `node ` prefix to read like the JSM and
    /// email title it now shares. The payload did not change.
    #[test]
    fn the_built_in_wording_is_unchanged_for_every_lifecycle_point() {
        let node = NodeId::new();
        let alert = threshold_alert(node);
        for (event, want) in [
            (
                NotifyEvent::Fire,
                format!("{node} is critical: Ping response time"),
            ),
            (NotifyEvent::Resolve, format!("resolved: {node} recovered")),
            (
                NotifyEvent::Suppress,
                format!("rolled up: {node} suppressed under upstream"),
            ),
        ] {
            let n = builtin_notification(&alert, event);
            assert_eq!(n.summary, want);
            // The payload has always been the whole alert as JSON.
            assert_eq!(n.payload, serde_json::to_string(&alert).unwrap());
            assert_eq!(n.dedup_key, alert.dedup_key());
            assert_eq!(n.severity, alert.severity);
        }
    }

    /// 🚨 **A PagerDuty or JSM channel makes the notifier resolve node facts even with no
    /// template anywhere** — which is what makes tag-based paging work out of the box (ADR-135
    /// decision 9). Without this, a `tags` variable would have reached only the deployments that
    /// had already written a template, i.e. almost none.
    ///
    /// Both directions, because the interesting failure is the gate being stuck open (a fact
    /// query per alert on every webhook-only deployment) as much as stuck shut.
    #[test]
    fn a_vendor_channel_opens_the_facts_gate_and_a_webhook_does_not() {
        use crate::alerts::notifications::ChannelConfig;
        let pagerduty = ChannelConfig::PagerDuty {
            routing_key: "rk".to_owned(),
            api_url: None,
        };
        let webhook = ChannelConfig::Webhook {
            url: "https://example.invalid/hook".to_owned(),
        };
        // An email channel writes its built-in text from the facts (ADR-194).
        let email = ChannelConfig::Email {
            host: "smtp.example.invalid".to_owned(),
            port: None,
            from: "yagra@example.com".to_owned(),
            to: "noc@example.com".to_owned(),
            user: None,
            pass: None,
        };
        for (config, want) in [(&webhook, false), (&pagerduty, true), (&email, true)] {
            let n = Notifier::with_default(None);
            n.set_routing(
                vec![OpenChannel {
                    id: Uuid::new_v4(),
                    name: "test".to_owned(),
                    // No template: this is the whole point — the gate must open on the channel
                    // KIND, not on anyone having customized it.
                    template: ChannelTemplate::default(),
                    config: config.clone(),
                }],
                Vec::new(),
            );
            assert!(!n.any_templates.load(Ordering::Relaxed), "no template");
            assert_eq!(
                n.any_facts_channel.load(Ordering::Relaxed),
                want,
                "{config:?} should {} open the facts gate",
                if want { "" } else { "not" }
            );
        }
    }

    /// A channel with no override gets the built-in notification untouched — same object, not a
    /// re-render that happens to agree.
    #[test]
    fn a_channel_without_a_template_receives_the_built_in_notification() {
        let id = Uuid::new_v4();
        let builtin = builtin_notification(&threshold_alert(NodeId::new()), NotifyEvent::Fire);
        let facts = sample_facts(NotifyEvent::Fire);
        assert_eq!(
            for_channel(id, &HashMap::new(), Some(&facts), &builtin),
            builtin
        );
    }

    #[test]
    fn a_template_replaces_the_subject_and_body_for_that_channel_only() {
        let templated = Uuid::new_v4();
        let plain = Uuid::new_v4();
        let mut overrides = HashMap::new();
        overrides.insert(
            templated,
            over(Some("{{ severity }} on {{ node_name }}"), None, false),
        );
        let builtin = builtin_notification(&threshold_alert(NodeId::new()), NotifyEvent::Fire);
        let facts = sample_facts(NotifyEvent::Fire);

        let a = for_channel(templated, &overrides, Some(&facts), &builtin);
        assert_eq!(a.summary, "critical on core-sw-01");
        assert_eq!(a.payload, builtin.payload, "the body was not overridden");

        let b = for_channel(plain, &overrides, Some(&facts), &builtin);
        assert_eq!(b, builtin, "one channel's template must not reach another");
    }

    /// The property the whole module is built around: a template that fails at render time costs
    /// the customisation, never the notification.
    #[test]
    fn a_failing_template_still_sends_the_built_in_text() {
        let id = Uuid::new_v4();
        let mut overrides = HashMap::new();
        overrides.insert(
            id,
            over(Some("{{ nope.attr }}"), Some("{{ also.bad }}"), false),
        );
        let builtin = builtin_notification(&threshold_alert(NodeId::new()), NotifyEvent::Fire);
        let out = for_channel(
            id,
            &overrides,
            Some(&sample_facts(NotifyEvent::Fire)),
            &builtin,
        );
        assert_eq!(out, builtin);
    }

    /// A JSON channel is the case where a "successful" render is still wrong: PagerDuty parses the
    /// body with `unwrap_or(Null)`, so an unescaped quote would page on-call with no detail.
    #[test]
    fn a_json_channel_rejects_a_body_that_is_not_json() {
        let id = Uuid::new_v4();
        let builtin = builtin_notification(&threshold_alert(NodeId::new()), NotifyEvent::Fire);
        let facts = sample_facts(NotifyEvent::Fire);

        let mut overrides = HashMap::new();
        overrides.insert(id, over(None, Some("{{ node_name }} is down"), true));
        assert_eq!(
            for_channel(id, &overrides, Some(&facts), &builtin).payload,
            builtin.payload
        );

        // The same template is fine where the body is plain text.
        let mut overrides = HashMap::new();
        overrides.insert(id, over(None, Some("{{ node_name }} is down"), false));
        assert_eq!(
            for_channel(id, &overrides, Some(&facts), &builtin).payload,
            "core-sw-01 is down"
        );
    }

    /// Without a facts source there is no context to render against, so the built-in text stands.
    /// A half-rendered notification full of blanks would be worse than the plain one.
    #[test]
    fn no_resolved_context_means_no_rendering() {
        let id = Uuid::new_v4();
        let mut overrides = HashMap::new();
        overrides.insert(id, over(Some("{{ node_name }}"), None, false));
        let builtin = builtin_notification(&threshold_alert(NodeId::new()), NotifyEvent::Fire);
        assert_eq!(for_channel(id, &overrides, None, &builtin), builtin);
    }

    /// Which channel kinds demand JSON is decided once, in `notify_render`, and read from there —
    /// `set_routing` must not grow a second opinion.
    #[test]
    fn the_json_rule_comes_from_the_channel_kind() {
        for (kind, want) in [
            (crate::alerts::notifications::ChannelKind::Webhook, true),
            (crate::alerts::notifications::ChannelKind::PagerDuty, true),
            (crate::alerts::notifications::ChannelKind::Jsm, false),
            (crate::alerts::notifications::ChannelKind::Email, false),
        ] {
            assert_eq!(body_must_be_json(kind), want);
        }
    }

    #[test]
    fn the_failure_reasons_are_the_metric_labels() {
        // Guards the label set the dashboards and the ADR name.
        assert_eq!(M_TEMPLATE_ERR, "yagra_notification_template_errors_total");
        assert_eq!(FailureKind::NotJson.as_str(), "not_json");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_alert::Retry;
    use yagra_common::{NodeId, NodeState};

    /// ADR-295 decision 1: which refusals are worth another try, and that HTTP and SMTP read the
    /// same digits the other way round.
    #[tokio::test]
    async fn only_a_passing_refusal_is_worth_another_try() {
        for (status, passes) in [
            (400, false),
            (401, false),
            (403, false),
            (404, false),
            (408, true),
            (429, true),
            (500, true),
            (503, true),
        ] {
            let f = refusal(synth_response(status, &[]), &Secrets::default()).await;
            assert_eq!(f.may_pass(), passes, "HTTP {status}");
        }
        for (code, passes) in [("421", true), ("451", true), ("535", false), ("550", false)] {
            let f = smtp_refusal(Some(code.to_owned()), "refused".to_owned());
            assert_eq!(f.may_pass(), passes, "SMTP {code}");
            assert_eq!(f.status, code.parse().ok());
        }
        assert!(smtp_refusal(None, "timed out".to_owned()).may_pass());
    }

    #[tokio::test]
    async fn vendor_response_handles_success_failure_429_and_extra_ok() {
        // 202 Accepted (both vendors' success status).
        assert!(
            vendor_response(synth_response(202, &[]), None, &Secrets::default())
                .await
                .is_ok()
        );
        // Hard failure surfaces as a delivery error (dispatcher retries).
        assert!(
            vendor_response(synth_response(400, &[]), None, &Secrets::default())
                .await
                .is_err()
        );
        // 429 hands its Retry-After on instead of waiting it out here.
        let start = std::time::Instant::now();
        let r = vendor_response(
            synth_response(429, &[("retry-after", "7")]),
            None,
            &Secrets::default(),
        )
        .await;
        let f = r.unwrap_err().into_failure();
        assert_eq!(f.message, "rate limited (429)");
        assert_eq!(f.status, Some(429));
        assert_eq!(
            f.retry,
            Retry::Later {
                after: Some(std::time::Duration::from_secs(7))
            }
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        // JSM close treats 404 (already closed) as success — resolve stays idempotent.
        let ok404 = vendor_response(
            synth_response(404, &[]),
            Some(reqwest::StatusCode::NOT_FOUND),
            &Secrets::default(),
        )
        .await;
        assert!(ok404.is_ok());
        assert!(
            vendor_response(synth_response(404, &[]), None, &Secrets::default())
                .await
                .is_err()
        );
    }

    #[test]
    fn the_built_in_wording_for_a_pool_names_the_pool_and_not_a_node() {
        let alert = match mgr_alert() {
            NotifyAction::Fire(a) => a,
            other => panic!("expected a fire, got {other:?}"),
        };
        for (event, expected) in [
            (
                NotifyEvent::Fire,
                "poller pool \"tokyo\" has no live poller",
            ),
            (
                NotifyEvent::Resolve,
                "resolved: poller pool \"tokyo\" has a live poller again",
            ),
        ] {
            let n = builtin_notification(&alert, event);
            assert!(n.summary.starts_with(expected), "got {:?}", n.summary);
            assert!(
                !n.summary.contains("node "),
                "a pool must not be described as a node: {:?}",
                n.summary
            );
        }
    }
    use yagra_alert::testkit::*;
    #[test]
    fn routing_rule_severity_match() {
        // None severity ⇒ matches every alert severity.
        assert!(rule_matches_severity(None, Severity::Critical));
        assert!(rule_matches_severity(None, Severity::Warning));
        // A specific severity matches itself and every one above it, never one below.
        assert!(rule_matches_severity(
            Some(Severity::Critical),
            Severity::Critical
        ));
        assert!(!rule_matches_severity(
            Some(Severity::Critical),
            Severity::Warning
        ));
        // ADR-277 Inc.2: a rule takes its severity and every one above it, so every "critical
        // goes to PagerDuty" rule written before node-down had a severity of its own still pages
        // for it, and an unreachable rule stays narrow.
        assert!(rule_matches_severity(
            Some(Severity::Critical),
            Severity::Unreachable
        ));
        assert!(rule_matches_severity(
            Some(Severity::Warning),
            Severity::Unreachable
        ));
        assert!(rule_matches_severity(
            Some(Severity::Unreachable),
            Severity::Unreachable
        ));
        assert!(!rule_matches_severity(
            Some(Severity::Unreachable),
            Severity::Critical
        ));
    }

    #[test]
    fn build_channel_makes_webhook() {
        let ch = build_channel(&ChannelConfig::Webhook {
            url: "http://example.test/hook".to_owned(),
        });
        assert!(ch.is_some());
    }

    #[test]
    fn build_channel_makes_pagerduty_and_jsm() {
        assert!(build_channel(&ChannelConfig::PagerDuty {
            routing_key: "rk".to_owned(),
            api_url: None,
        })
        .is_some());
        assert!(build_channel(&ChannelConfig::Jsm {
            api_url: "https://api.atlassian.com/jsm/ops/integration/v2".to_owned(),
            api_key: "key".to_owned(),
        })
        .is_some());
    }

    fn vendor_notification(severity: Severity) -> Notification {
        let alert = Alert {
            subject: Subject::Node(NodeId::from(Uuid::nil())),
            check: yagra_common::CheckId::from(Uuid::nil()),
            severity,
            state: NodeState::Critical,
            at_unix_ms: 1,
            root_cause: None,
            flapping: false,
            metric: "event:test".to_owned(),
            breach: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        };
        Notification::for_alert(&alert, "node down", r#"{"metric":"event:test"}"#)
    }

    #[test]
    fn every_severity_maps_onto_a_value_pagerduty_and_jsm_accept() {
        // PagerDuty Events v2 takes exactly these four; anything else is a 400 and an unsent page.
        const PAGERDUTY: [&str; 4] = ["critical", "error", "warning", "info"];
        for s in Severity::ALL {
            assert!(PAGERDUTY.contains(&pagerduty_severity(s)), "{s:?}");
            assert!(
                ["P1", "P2", "P3", "P4", "P5"].contains(&jsm_priority(s)),
                "{s:?}"
            );
        }
        // Node-down is the top on both sides, and the two tops differ from critical's.
        assert_eq!(pagerduty_severity(Severity::Unreachable), "critical");
        assert_eq!(pagerduty_severity(Severity::Critical), "error");
        assert_eq!(jsm_priority(Severity::Unreachable), "P1");
        assert_eq!(jsm_priority(Severity::Critical), "P2");
        // The payload says what Yagra calls it; only PagerDuty's own field is mapped.
        let body = pagerduty_body(
            "rk",
            "trigger",
            &vendor_notification(Severity::Unreachable),
            true,
        );
        assert_eq!(body["payload"]["severity"], "critical");
        assert!(body["dedup_key"]
            .as_str()
            .unwrap()
            .ends_with(":unreachable"));
    }

    #[test]
    fn pagerduty_body_matches_events_v2_contract() {
        let n = vendor_notification(Severity::Critical);
        let body = pagerduty_body("rk-secret", "trigger", &n, true);
        assert_eq!(body["routing_key"], "rk-secret");
        assert_eq!(body["event_action"], "trigger");
        let dedup = body["dedup_key"].as_str().unwrap();
        assert!(dedup.starts_with("yagra:"));
        assert!(dedup.ends_with(":critical"));
        assert_eq!(body["payload"]["summary"], "node down");
        // ADR-277 decision 4: `Critical` is PagerDuty's `error`; only node-down is its `critical`.
        assert_eq!(body["payload"]["severity"], "error");
        // custom_details is the parsed alert JSON, not a double-encoded string.
        assert_eq!(body["payload"]["custom_details"]["metric"], "event:test");

        // Resolve carries only the correlation fields (payload omitted).
        let resolve = pagerduty_body("rk-secret", "resolve", &n, false);
        assert_eq!(resolve["event_action"], "resolve");
        assert_eq!(resolve["dedup_key"], body["dedup_key"]);
        assert!(resolve.get("payload").is_none());
        // No tags on this node, so nothing is added — the key must be absent rather than an
        // empty object, since a PagerDuty event rule testing for it would then always match.
        assert!(body["payload"]["custom_details"]
            .get("yagra_tags")
            .is_none());
    }

    /// The node's labels reach PagerDuty in `custom_details`, which is what an event rule can
    /// route on (ADR-135 decision 9) — and the operator's own body is added to, never rewritten.
    ///
    /// 🚨 **This test is the only evidence the shape is right.** The lab has no PagerDuty channel
    /// (ADR-083's remnant), so nothing downstream of here has ever been observed.
    #[test]
    fn pagerduty_carries_the_nodes_tags_without_disturbing_the_body() {
        let n = vendor_notification(Severity::Critical).with_tags(vec!["JAPAN".to_owned()]);
        let body = pagerduty_body("rk-secret", "trigger", &n, true);
        // An ARRAY since ADR-135 inc. 2, not an object keyed by tag name. An event rule matches it
        // with `contains`.
        assert_eq!(
            body["payload"]["custom_details"]["yagra_tags"]
                .as_array()
                .expect("yagra_tags is an array")
                .iter()
                .map(|v| v.as_str().expect("a string"))
                .collect::<Vec<_>>(),
            vec!["JAPAN"]
        );
        // What the body already said is still there, untouched.
        assert_eq!(body["payload"]["custom_details"]["metric"], "event:test");

        // 🚨 A body that is not a JSON object is left completely alone: it belongs to whoever
        // wrote the template, and there is nowhere to add a key without replacing what they said.
        let mut scalar = n.clone();
        scalar.payload = r#""just a string""#.to_owned();
        let body = pagerduty_body("rk-secret", "trigger", &scalar, true);
        assert_eq!(body["payload"]["custom_details"], "just a string");
    }

    /// The node's labels reach JSM through **its own** `tags` field, the one its alert policies
    /// route on. It stays absent when there are none.
    ///
    /// Since ADR-135 inc. 2 they go in as themselves rather than as flattened `key=value` strings,
    /// which is what Opsgenie's field wanted all along. ⚠️ A policy matching `region=JAPAN` has to
    /// be changed to match `JAPAN`.
    #[test]
    fn jsm_carries_the_nodes_tags_in_its_native_field() {
        let n = vendor_notification(Severity::Critical)
            .with_tags(vec!["JAPAN".to_owned(), "core".to_owned()]);
        let body = jsm_create_body(&n);
        let sent: Vec<&str> = body["tags"]
            .as_array()
            .expect("tags is an array")
            .iter()
            .map(|v| v.as_str().expect("a string"))
            .collect();
        assert_eq!(sent, vec!["JAPAN", "core"]);

        assert!(
            jsm_create_body(&vendor_notification(Severity::Critical))
                .get("tags")
                .is_none(),
            "an unlabelled node must not send an empty tag list"
        );
    }

    /// JSM holds 20 tags of up to 50 characters (ADR-194 decision 4). A longer tag is left out
    /// rather than cut — a cut tag is a different tag, and JSM's rules match on them — and the
    /// first 20 that fit are kept, which are the node's own because those come first.
    #[test]
    fn jsm_tags_are_kept_within_its_limits_by_dropping_never_cutting() {
        let long = "x".repeat(JSM_TAG_MAX_CHARS + 1);
        let exact = "y".repeat(JSM_TAG_MAX_CHARS);
        let mut tags = vec![long.clone(), exact.clone()];
        tags.extend((0..25).map(|i| format!("t{i}")));
        let body = jsm_create_body(&vendor_notification(Severity::Critical).with_tags(tags));
        let sent: Vec<&str> = body["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(sent.len(), JSM_TAGS_MAX);
        assert_eq!(sent[0], exact, "a tag of exactly the limit is kept");
        assert!(
            !sent.iter().any(|t| t.starts_with('x')),
            "the long one is dropped"
        );
        assert_eq!(
            sent[JSM_TAGS_MAX - 1],
            "t18",
            "kept in order, the rest dropped"
        );
    }

    /// The alert's facts go to JSM's own "extra properties" field as strings, and a description
    /// longer than JSM holds is cut to fit.
    #[test]
    fn jsm_carries_the_facts_in_details_and_a_description_it_can_hold() {
        let n = vendor_notification(Severity::Critical).with_details(vec![
            ("node".to_owned(), "core-sw-01".to_owned()),
            ("address".to_owned(), "192.0.2.11".to_owned()),
        ]);
        let n = Notification {
            payload: "a".repeat(JSM_DESCRIPTION_MAX_CHARS + 5),
            ..n
        };
        let body = jsm_create_body(&n);
        assert_eq!(body["details"]["node"], "core-sw-01");
        assert_eq!(body["details"]["address"], "192.0.2.11");
        assert_eq!(
            body["description"].as_str().unwrap().chars().count(),
            JSM_DESCRIPTION_MAX_CHARS
        );
        assert!(
            jsm_create_body(&vendor_notification(Severity::Critical))
                .get("details")
                .is_none(),
            "no facts, no empty details"
        );
    }

    #[test]
    fn jsm_body_and_close_url_match_opsgenie_contract() {
        let n = vendor_notification(Severity::Warning);
        let body = jsm_create_body(&n);
        assert_eq!(body["message"], "node down");
        assert_eq!(body["priority"], "P3"); // warning → P3 (critical P1, info P5)
        assert_eq!(body["source"], "yagra");
        let alias = body["alias"].as_str().unwrap().to_owned();
        assert!(alias.starts_with("yagra:"));

        let url = jsm_close_url("https://api.atlassian.com/jsm/ops/integration/v2", &n);
        assert_eq!(
            url,
            format!(
                "https://api.atlassian.com/jsm/ops/integration/v2/alerts/{alias}/close?identifierType=alias"
            )
        );

        // Severity → priority mapping (ADR-277 decision 4): node-down is P1, critical P2.
        assert_eq!(
            jsm_create_body(&vendor_notification(Severity::Unreachable))["priority"],
            "P1"
        );
        assert_eq!(
            jsm_create_body(&vendor_notification(Severity::Critical))["priority"],
            "P2"
        );
        assert_eq!(
            jsm_create_body(&vendor_notification(Severity::Info))["priority"],
            "P5"
        );

        // JSM's message field caps at 130 chars.
        let mut long = vendor_notification(Severity::Warning);
        long.summary = "x".repeat(500);
        assert_eq!(
            jsm_create_body(&long)["message"].as_str().unwrap().len(),
            130
        );
    }

    fn synth_response(status: u16, headers: &[(&str, &str)]) -> reqwest::Response {
        let mut builder = axum::http::Response::builder().status(status);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        reqwest::Response::from(builder.body("").unwrap())
    }

    #[tokio::test]
    async fn webhook_target_blocked_for_metadata_literal_allows_private() {
        async fn blocked(u: &str) -> bool {
            webhook_target_blocked(&reqwest::Url::parse(u).unwrap()).await
        }
        // SSRF-escalation surface (resolved before any request leaves core).
        assert!(blocked("http://169.254.169.254/hook").await);
        assert!(blocked("http://127.0.0.1/hook").await);
        assert!(blocked("http://[::ffff:169.254.169.254]/").await);
        // A legitimate internal (private-range) webhook stays allowed.
        assert!(!blocked("http://10.0.0.5/hook").await);
    }

    #[test]
    fn a_node_dedup_string_is_unchanged_by_the_subject_split() {
        // The vendor-facing identity: PagerDuty's `dedup_key` and JSM's `alias`. A change here
        // silently orphans every incident opened by a previous release.
        let node = NodeId::from(Uuid::from_u128(7));
        let check = CheckId::from(Uuid::from_u128(8));
        let key = yagra_alert::DedupKey {
            subject: Subject::Node(node),
            check,
            severity: Severity::Critical,
        };
        assert_eq!(dedup_string(&key), format!("yagra:{node}:{check}:critical"));
    }

    /// A pool name may contain a space or a slash, which would break the close-by-alias URL. A
    /// close that never lands is the dangling incident the resolve path exists to prevent.
    #[test]
    fn the_jsm_close_url_encodes_a_pool_name_and_leaves_a_node_alias_alone() {
        let notification = |subject: Subject| Notification {
            dedup_key: yagra_alert::DedupKey {
                subject,
                check: CheckId::from(Uuid::from_u128(2)),
                severity: Severity::Critical,
            },
            severity: Severity::Critical,
            summary: String::new(),
            payload: String::new(),
            tags: Vec::new(),
            details: Vec::new(),
            link: None,
        };
        let node = NodeId::from(Uuid::from_u128(1));
        let url = jsm_close_url("https://api.example/v2", &notification(Subject::Node(node)));
        assert!(
            url.contains(&format!("yagra:{node}:")) && !url.contains('%'),
            "a node alias must be byte-identical to what an older core sent: {url}"
        );

        let url = jsm_close_url(
            "https://api.example/v2",
            &notification(Subject::Pool("tokyo dc/2".to_owned())),
        );
        assert!(
            url.contains("tokyo%20dc%2F2"),
            "pool name not encoded: {url}"
        );
    }

    /// ADR-270: an outage's update is a note on the JSM alert the fire opened, by the same alias,
    /// carrying the title line and the body with every grouped node.
    #[test]
    fn a_jsm_update_is_a_note_on_the_alert_by_alias() {
        let n = Notification {
            dedup_key: yagra_alert::DedupKey {
                subject: Subject::Node(NodeId::from(Uuid::from_u128(1))),
                check: yagra_common::CheckId::from(Uuid::from_u128(2)),
                severity: Severity::Critical,
            },
            severity: Severity::Critical,
            summary: "update: sw-01 is unreachable, now with 2 nodes grouped".to_owned(),
            payload: "Grouped:   2 nodes\n- ap-01\n- ap-02\n".to_owned(),
            tags: Vec::new(),
            details: Vec::new(),
            link: None,
        };
        let url = jsm_alias_url("https://api.example/v2", &n, "notes");
        assert_eq!(
            url,
            format!(
                "https://api.example/v2/alerts/{}/notes?identifierType=alias",
                dedup_string(&n.dedup_key)
            )
        );
        let body = jsm_note_body(&n);
        let note = body["note"].as_str().expect("a note");
        assert!(
            note.starts_with(&n.summary) && note.contains("- ap-02"),
            "{note}"
        );
        assert_eq!(body["source"], "yagra");
        // The close is the same URL with its own action, byte-identical to before.
        assert_eq!(
            jsm_close_url("https://api.example/v2", &n),
            url.replace("/notes?", "/close?")
        );
    }

    /// The webhook and PagerDuty body names the grouped nodes and says it is an update; an alert
    /// with no members sends the body it always sent.
    #[test]
    fn the_json_body_names_the_grouped_nodes_only_when_there_are_some() {
        let (alert, resolved) =
            crate::alerts::notify_facts::preview_sample(yagra_common::PreviewSample::Liveness);
        let facts = context_for(&alert, NotifyEvent::Update, &resolved);
        let n = json_notification(&alert, NotifyEvent::Update, Some(&facts));
        let body: serde_json::Value = serde_json::from_str(&n.payload).expect("json");
        assert_eq!(body["event"], "update");
        assert_eq!(body["grouped_count"], 2);
        assert_eq!(body["grouped_nodes"][1], "ap-02 (192.0.2.22)");
        assert_eq!(body["grouped"].as_array().map(Vec::len), Some(2));

        // Facts that could not be read still say it is an update, and name members by id.
        let n = json_notification(&alert, NotifyEvent::Update, None);
        let body: serde_json::Value = serde_json::from_str(&n.payload).expect("json");
        assert_eq!(body["event"], "update");
        assert_eq!(body["grouped_count"], 2);
        assert_eq!(
            body["grouped_nodes"][0],
            alert.grouped[0].as_uuid().to_string()
        );

        // A huge outage sends at most the cap of either list; the count says how many there are.
        let mut huge = alert.clone();
        huge.grouped = (0..yagra_common::GROUPED_NODES_MAX as u128 + 50)
            .map(|i| NodeId(Uuid::from_u128(10_000 + i)))
            .collect();
        let facts = context_for(&huge, NotifyEvent::Fire, &resolved);
        let n = json_notification(&huge, NotifyEvent::Fire, Some(&facts));
        let body: serde_json::Value = serde_json::from_str(&n.payload).expect("json");
        assert_eq!(body["grouped_count"], yagra_common::GROUPED_NODES_MAX + 50);
        assert_eq!(
            body["grouped"].as_array().map(Vec::len),
            Some(yagra_common::GROUPED_NODES_MAX)
        );
        assert_eq!(
            body["grouped_nodes"].as_array().map(Vec::len),
            Some(yagra_common::GROUPED_NODES_MAX)
        );

        let mut lone = alert.clone();
        lone.grouped.clear();
        let facts = context_for(&lone, NotifyEvent::Fire, &resolved);
        let n = json_notification(&lone, NotifyEvent::Fire, Some(&facts));
        assert_eq!(
            n.payload,
            serde_json::to_string(&lone).unwrap(),
            "no member, no change"
        );
    }

    /// The delivery metrics say what their docs say (ADR-104 decision 4).
    ///
    /// Same shape as `the_failure_reasons_are_the_metric_labels` above: the names are what an
    /// operator's dashboard and alert rules are written against, so renaming one is a breaking
    /// change to something outside this repository and should read as one in the diff.
    #[test]
    fn the_delivery_metrics_are_named_and_labelled_as_documented() {
        assert_eq!(M_DISPATCH, "yagra_notification_dispatch_total");
        assert_eq!(M_DELIVERY_SECONDS, "yagra_notification_delivery_seconds");
        assert_eq!(
            outcome_label(DispatchOutcome::Delivered { attempts: 1 }),
            "delivered"
        );
        assert_eq!(outcome_label(DispatchOutcome::Suppressed), "suppressed");
        assert_eq!(outcome_label(DispatchOutcome::Skipped), "skipped");
        assert_eq!(
            outcome_label(DispatchOutcome::Failed { attempts: 3 }),
            "failed"
        );
        // The `event` label comes from the shared vocabulary rather than a fourth spelling of it.
        assert_eq!(
            NotifyEvent::ALL.map(|e| e.as_str()),
            ["fire", "update", "resolve", "suppress"]
        );
    }

    fn mgr_alert() -> NotifyAction {
        manager()
            .raise_pool_coverage_alert("tokyo", 1_000)
            .expect("a fresh manager raises")
    }
}

/// What `Notifier::handle` actually does with an action — the 117 lines that had no test at all
/// until ADR-104, because `set_routing` could only build real HTTP/SMTP clients.
///
/// 🚨 **Every one of these asserts that something *arrives*, not only that something is
/// suppressed.** A suite of "nothing was delivered" claims is satisfied by a notifier that
/// delivers nothing at all (`rejection-only-tests-pass-when-everything-rejects`), and this file
/// installs fake channels, so that failure is one typo away rather than hypothetical.
///
/// 🚨 **And the fake must not be the thing under test.** The first version of
/// [`a_resolve_cannot_overtake_the_fire_it_resolves`] gated both deliveries on one mutex, so the
/// *fake* ordered them and the test stayed green with the dispatcher's lock released before
/// delivery — the exact defect it was written to catch. Each lifecycle point now has its own
/// release, and the test asserts the resolve never reaches the channel at all while the fire is in
/// flight, which is a fact about the lane rather than about the fixture.
#[cfg(test)]
mod delivery_tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;
    use yagra_alert::rules::check_id;
    use yagra_common::{NodeId, NodeState};

    /// The whole suite has a deadline: if delivery starts waiting on the routing snapshot again —
    /// the defect ADR-104 removed — these fail on the clock instead of hanging a CI run forever.
    const DEADLINE: Duration = Duration::from_secs(5);

    /// One channel's log of what it was handed, in order. `fire` is `deliver`, `close` is
    /// `deliver_resolve` (a recovery or a roll-up).
    #[derive(Default)]
    struct Seen(Vec<(&'static str, String)>);

    impl Seen {
        fn count(&self, kind: &str) -> usize {
            self.0.iter().filter(|(k, _)| *k == kind).count()
        }
        fn kinds(&self) -> Vec<&'static str> {
            self.0.iter().map(|(k, _)| *k).collect()
        }
    }

    type Log = Arc<Mutex<Seen>>;

    fn log() -> Log {
        Arc::new(Mutex::new(Seen::default()))
    }

    /// A channel that records what it receives and always succeeds.
    struct Recorder(Log);

    #[async_trait]
    impl NotifyChannel for Recorder {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            self.0.lock().unwrap().0.push(("fire", n.summary.clone()));
            Ok(())
        }
        async fn deliver_resolve(&self, n: &Notification) -> Result<ResolveSent, NotifyError> {
            self.0.lock().unwrap().0.push(("close", n.summary.clone()));
            Ok(ResolveSent::Sent)
        }
    }

    /// A vendor endpoint that has stopped answering: it announces its arrival, then does not
    /// return until the test releases it.
    ///
    /// Stands in for the real thing without paying its price — a wedged PagerDuty costs three
    /// attempts at a ten-second timeout plus 1.5s of backoff, which is why holding the routing
    /// snapshot across it mattered enough to be worth an ADR.
    ///
    /// ⚠️ **The two lifecycle points are released separately, on purpose.** One shared gate would
    /// serialize them here, and then this fixture — not the dispatcher — would be what keeps a
    /// fire ahead of its resolve.
    struct Gate {
        fire_gate: Arc<tokio::sync::Notify>,
        close_gate: Arc<tokio::sync::Notify>,
        arrived: tokio::sync::mpsc::UnboundedSender<&'static str>,
        seen: Log,
    }

    #[async_trait]
    impl NotifyChannel for Gate {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            let _ = self.arrived.send("fire");
            self.fire_gate.notified().await;
            self.seen
                .lock()
                .unwrap()
                .0
                .push(("fire", n.summary.clone()));
            Ok(())
        }
        async fn deliver_resolve(&self, n: &Notification) -> Result<ResolveSent, NotifyError> {
            let _ = self.arrived.send("close");
            self.close_gate.notified().await;
            self.seen
                .lock()
                .unwrap()
                .0
                .push(("close", n.summary.clone()));
            Ok(ResolveSent::Sent)
        }
    }

    fn built(id: Uuid, channel: impl NotifyChannel + 'static) -> BuiltChannel {
        BuiltChannel {
            id,
            channel: Some(Arc::new(channel)),
            over: None,
            reads_facts: false,
            text_builtin: false,
            kind: None,
            name: None,
            destination: None,
        }
    }

    /// An enabled rule sending `severity` (None = any) to one channel.
    fn rule(channel: Uuid, severity: Option<Severity>) -> RoutingRule {
        RoutingRule {
            id: Uuid::new_v4(),
            name: "test rule".to_owned(),
            enabled: true,
            severity,
            tags: Vec::new(),
            group_ids: Vec::new(),
            join: crate::alerts::applies_to::Join::Or,
            tag_match: crate::alerts::applies_to::TagMatch::Any,
            channel_ids: vec![channel],
            when: crate::alerts::notifications::RuleWhen::default(),
            hold: false,
            when_closed: crate::alerts::notifications::WhenClosed::NextRule,
        }
    }

    /// One enabled rule sending any severity to several channels. Since ADR-262 decision 14 only
    /// the first open matching rule sends, so fanning out to several channels is one rule's job.
    fn rule_to(channels: &[Uuid]) -> RoutingRule {
        RoutingRule {
            channel_ids: channels.to_vec(),
            ..rule(channels[0], None)
        }
    }

    /// An enabled rule sending any severity of a node carrying one of `tags` to one channel.
    fn tagged_rule(channel: Uuid, tags: &[&str]) -> RoutingRule {
        RoutingRule {
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            ..rule(channel, None)
        }
    }

    /// A facts source that knows one node, carrying the `JAPAN` label, and no other.
    fn japan_facts(node: NodeId) -> Arc<dyn AlertFactsSource> {
        Arc::new(crate::alerts::notify_facts::tests::FakeFacts::with(
            node.as_uuid(),
            "core-01",
        ))
    }

    /// A rule's tags alone, through the one matcher (ADR-259): no tags matches every subject,
    /// otherwise one shared tag is enough, compared exactly, case included.
    fn rule_matches_tags(rule_tags: &[String], node_tags: &[String]) -> bool {
        crate::alerts::applies_to::reaches(
            &[],
            rule_tags,
            crate::alerts::applies_to::Join::Or,
            crate::alerts::applies_to::TagMatch::Any,
            || false,
            node_tags,
        )
    }

    #[test]
    fn a_rule_with_tags_needs_one_of_them_and_one_without_needs_none() {
        let have = ["JAPAN".to_owned(), "core".to_owned()];
        assert!(rule_matches_tags(&[], &have), "no tags matches every node");
        assert!(rule_matches_tags(&[], &[]), "…and a subject with none");
        assert!(rule_matches_tags(
            &["APAC".to_owned(), "JAPAN".to_owned()],
            &have
        ));
        assert!(!rule_matches_tags(&["APAC".to_owned()], &have));
        assert!(
            !rule_matches_tags(&["japan".to_owned()], &have),
            "exact, case included"
        );
        assert!(
            !rule_matches_tags(&["JAPAN".to_owned()], &[]),
            "a subject with no tags never matches a rule that names one"
        );
    }

    /// ADR-267: the rule's own `tag_match` is what the notifier asks with. A rule asking for every
    /// tag passes over a node carrying only one of them; the same rule asking for any reaches it.
    #[test]
    fn a_rule_asking_for_every_tag_passes_over_a_node_carrying_one() {
        let channel = Uuid::new_v4();
        let all = RoutingRule {
            tag_match: crate::alerts::applies_to::TagMatch::All,
            ..tagged_rule(channel, &["core", "24x7"])
        };
        let any = RoutingRule {
            tag_match: crate::alerts::applies_to::TagMatch::Any,
            ..all.clone()
        };
        let node = Some(NodeId::new());
        let reach = RuleReach::new();
        let one = ["core".to_owned(), "tokyo".to_owned()];
        let both = ["24x7".to_owned(), "core".to_owned()];
        assert!(!rule_matches_target(&all, &one, node, &reach));
        assert!(rule_matches_target(&all, &both, node, &reach));
        assert!(rule_matches_target(&any, &one, node, &reach));
        assert!(
            !rule_matches_target(&all, &[], None, &reach),
            "a subject that is not a node matches only a rule naming nothing"
        );
    }

    /// ADR-262 decision 1: a rule names folders and tags together, and either reaches a node. A
    /// folder reaches every node filed beneath it, at any depth; a subject that is not a node, or
    /// a node nowhere in the reach, matches only a rule that names nothing.
    #[test]
    fn a_rule_reaches_a_node_by_folder_or_by_tag() {
        let channel = Uuid::new_v4();
        let (site, floor, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let edges = [(site, None), (floor, Some(site)), (other, None)];
        let (deep, beside, elsewhere) = (NodeId::new(), NodeId::new(), NodeId::new());
        let nodes = [
            (deep, Some(floor)),
            (beside, Some(other)),
            (elsewhere, None),
        ];
        let mixed = RoutingRule {
            group_ids: vec![site],
            join: crate::alerts::applies_to::Join::Or,
            tag_match: crate::alerts::applies_to::TagMatch::Any,
            ..tagged_rule(channel, &["core"])
        };
        let every = rule(channel, None);
        let reach = rule_reach(&[mixed.clone(), every.clone()], &nodes, &edges);
        assert_eq!(
            reach.get(&mixed.id),
            Some(&[deep].into_iter().collect()),
            "the floor beneath the site is reached, the folder beside it is not"
        );
        assert!(
            !reach.contains_key(&every.id),
            "a rule naming no folder has no reach row"
        );

        let core = ["core".to_owned()];
        assert!(
            rule_matches_target(&mixed, &[], Some(deep), &reach),
            "by folder"
        );
        assert!(
            rule_matches_target(&mixed, &core, Some(elsewhere), &reach),
            "by tag"
        );
        assert!(
            !rule_matches_target(&mixed, &[], Some(beside), &reach),
            "by neither"
        );
        assert!(
            !rule_matches_target(&mixed, &[], None, &reach),
            "not a node"
        );
        assert!(
            rule_matches_target(&every, &[], None, &reach),
            "a rule naming nothing"
        );
        assert!(
            !rule_matches_target(&mixed, &[], Some(deep), &RuleReach::new()),
            "with no reach resolved, a folder rule narrows rather than widens"
        );
    }

    /// The case ADR-259 exists for: a tagged rule pages only for nodes carrying the tag - and it
    /// works with no template and no JSM/email channel, where the facts would not otherwise be
    /// looked up at all. The untagged rule below it takes the rest: since ADR-262 decision 14 the
    /// first open matching rule decides alone, so it does not also page for the tagged node.
    #[tokio::test]
    async fn a_tagged_rule_pages_only_for_nodes_carrying_the_tag() {
        let (tagged, every) = (log(), log());
        let n = Notifier::with_default(None);
        let (id_t, id_e) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let japan = NodeId::new();
        n.set_facts_source(japan_facts(japan));
        n.install_routing(
            vec![
                built(id_t, Recorder(tagged.clone())),
                built(id_e, Recorder(every.clone())),
            ],
            vec![tagged_rule(id_t, &["JAPAN"]), rule(id_e, None)],
        );

        n.handle(NotifyAction::Fire(alert(japan, Severity::Critical, None)))
            .await;
        n.handle(NotifyAction::Fire(alert(
            NodeId::new(),
            Severity::Critical,
            None,
        )))
        .await;

        assert_eq!(
            tagged.lock().unwrap().count("fire"),
            1,
            "only the node carrying JAPAN reaches the tagged rule's channel"
        );
        assert_eq!(
            every.lock().unwrap().count("fire"),
            1,
            "the untagged rule below pages only for the node the tagged rule did not take"
        );
    }

    /// A node that loses the tag after its fire still has its incident closed on the channel the
    /// fire reached (ADR-259 decision 5); a node that never reached it is not closed there.
    #[tokio::test]
    async fn a_close_reaches_the_channel_the_fire_did_after_the_tag_is_gone() {
        let tagged = log();
        let n = Notifier::with_default(None);
        let id_t = Uuid::from_u128(1);
        let japan = NodeId::new();
        let other = NodeId::new();
        n.set_facts_source(japan_facts(japan));
        n.install_routing(
            vec![built(id_t, Recorder(tagged.clone()))],
            vec![tagged_rule(id_t, &["JAPAN"])],
        );
        n.handle(NotifyAction::Fire(alert(japan, Severity::Critical, None)))
            .await;
        n.handle(NotifyAction::Fire(alert(other, Severity::Critical, None)))
            .await;
        assert_eq!(tagged.lock().unwrap().kinds(), vec!["fire"]);

        // The label is removed: the facts no longer know the node at all.
        n.set_facts_source(japan_facts(NodeId::new()));
        n.handle(NotifyAction::Resolve(alert(
            japan,
            Severity::Critical,
            None,
        )))
        .await;
        n.handle(NotifyAction::Resolve(alert(
            other,
            Severity::Critical,
            None,
        )))
        .await;
        assert_eq!(
            tagged.lock().unwrap().kinds(),
            vec!["fire", "close"],
            "the fire's close arrives; the node that never paged here is not closed here"
        );
    }

    fn alert(node: NodeId, severity: Severity, root_cause: Option<NodeId>) -> Alert {
        Alert {
            subject: Subject::Node(node),
            check: check_id(node, "icmp_rtt_ms"),
            severity,
            state: NodeState::Critical,
            at_unix_ms: 0,
            root_cause,
            flapping: false,
            metric: "icmp_rtt_ms".to_owned(),
            breach: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        }
    }

    /// ADR-270: a fire released from a hold carries its outage's members, read from what is open
    /// in one pass for the whole release - each border's own down nodes, in id order, and nothing
    /// for an alert that is not an up/down one.
    #[test]
    fn a_released_fire_carries_the_members_read_once_from_what_is_open() {
        let liveness = |node: NodeId, root: Option<NodeId>| {
            let mut a = alert(node, Severity::Critical, root);
            a.metric = crate::alerts::LIVENESS.to_owned();
            a.check = check_id(node, crate::alerts::LIVENESS);
            a
        };
        let id = |n: u128| NodeId(Uuid::from_u128(n));
        let (border, other) = (id(1), id(2));
        let active = vec![
            liveness(border, None),
            liveness(id(12), Some(border)),
            liveness(id(11), Some(border)),
            liveness(id(21), Some(other)),
            // A down node's other alerts carry its own node (ADR-087): not a member of anything.
            liveness(id(30), Some(id(30))),
            // Only up/down alerts are members.
            alert(id(13), Severity::Critical, Some(border)),
        ];
        let members = members_by_border(&active);
        assert_eq!(grouped_in(&members, &active[0]), vec![id(11), id(12)]);
        assert_eq!(grouped_in(&members, &liveness(other, None)), vec![id(21)]);
        assert!(grouped_in(&members, &liveness(id(30), None)).is_empty());
        // A threshold alert on the border holds nobody.
        assert!(grouped_in(&members, &alert(border, Severity::Critical, None)).is_empty());
    }

    // -- A rule's hours (ADR-262, the hold and release of ADR-226) ------------------------------

    use crate::alerts::delivery_hours::{testkit::MemHeld, HeldEvent};
    use crate::alerts::notifications::{RuleWhen, WhenClosed, WhenMode};
    use chrono::TimeZone;

    /// The office's channel id, and a second channel the night rule or the catch-all sends to.
    const OFFICE: Uuid = Uuid::from_u128(0x0ff1ce);
    const NIGHT: Uuid = Uuid::from_u128(0x4e1647);
    const CATCH: Uuid = Uuid::from_u128(0xca7c4);

    /// A rule open on weekdays 08:30-17:20 (UTC: no node here has a zoned folder).
    fn office_rule(channel: Uuid) -> RoutingRule {
        RoutingRule {
            when: RuleWhen {
                mode: WhenMode::During,
                days: vec![1, 2, 3, 4, 5],
                start_minute: 8 * 60 + 30,
                end_minute: 17 * 60 + 20,
            },
            ..rule(channel, None)
        }
    }

    /// A notifier with one office-hours rule sending to `OFFICE`, holding into memory. Returns the
    /// office channel's log and the store.
    fn office_hours() -> (Notifier, Log, Arc<MemHeld>) {
        let office = log();
        let n = Notifier::with_default(None);
        let held = Arc::new(MemHeld::default());
        n.set_held_store(held.clone());
        n.install_routing(
            vec![built(OFFICE, Recorder(office.clone()))],
            vec![office_rule(OFFICE)],
        );
        (n, office, held)
    }

    /// Monday 2026-11-02 20:00 UTC: after hours.
    fn evening() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(2026, 11, 2, 20, 0, 0).unwrap()
    }
    /// Tuesday 2026-11-03 09:00 UTC: open.
    fn morning() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(2026, 11, 3, 9, 0, 0).unwrap()
    }

    async fn release_now(n: &Notifier, held: &MemHeld, active: &[Alert]) {
        let rows = held.list().await.unwrap();
        n.release(rows, active, morning()).await;
    }

    #[tokio::test]
    async fn a_fire_after_hours_is_held_and_sent_in_the_morning_if_still_open() {
        let node = NodeId::new();
        let (n, office, held) = office_hours();
        let a = alert(node, Severity::Critical, None);
        n.handle_at(NotifyAction::Fire(a.clone()), evening()).await;
        assert_eq!(
            office.lock().unwrap().count("fire"),
            0,
            "the closed rule's channel hears nothing at night"
        );
        assert_eq!(held.rows.lock().unwrap().len(), 1);
        assert_eq!(held.rows.lock().unwrap()[0].event, HeldEvent::Fire);

        // Still closed: a release pass at night sends nothing and keeps the row.
        let rows = held.list().await.unwrap();
        n.release(rows, std::slice::from_ref(&a), evening()).await;
        assert_eq!(office.lock().unwrap().count("fire"), 0);
        assert_eq!(held.rows.lock().unwrap().len(), 1);

        release_now(&n, &held, std::slice::from_ref(&a)).await;
        assert_eq!(
            office.lock().unwrap().count("fire"),
            1,
            "the morning delivers it once"
        );
        assert!(held.rows.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_problem_that_starts_and_ends_at_night_reaches_nobody() {
        let node = NodeId::new();
        let (n, office, held) = office_hours();
        let a = alert(node, Severity::Critical, None);
        n.handle_at(NotifyAction::Fire(a.clone()), evening()).await;
        n.handle_at(NotifyAction::Resolve(a), evening()).await;
        assert!(
            held.rows.lock().unwrap().is_empty(),
            "the resolve dropped the held fire"
        );
        release_now(&n, &held, &[]).await;
        assert!(
            office.lock().unwrap().0.is_empty(),
            "neither the fire nor its end was sent"
        );
    }

    /// ADR-262 decision 4 overrules ADR-226 decision 10: the end of an incident a channel holds
    /// goes out at once, at any hour, so the remote incident does not stay open until morning.
    #[tokio::test]
    async fn a_resolve_after_hours_closes_the_incident_at_once() {
        let node = NodeId::new();
        let (n, office, held) = office_hours();
        let a = alert(node, Severity::Critical, None);
        n.handle_at(NotifyAction::Fire(a.clone()), morning()).await;
        assert_eq!(
            office.lock().unwrap().count("fire"),
            1,
            "inside hours it goes straight out"
        );
        n.handle_at(NotifyAction::Resolve(a), evening()).await;
        assert_eq!(office.lock().unwrap().count("close"), 1);
        assert!(held.rows.lock().unwrap().is_empty(), "nothing was held");
    }

    /// A restart forgets which channels hold an incident, so the end goes to every channel of a
    /// rule that matches, whatever the hour - here the day rule's channel, at night, from a
    /// notifier that never saw the fire. A channel whose rule does not match hears nothing.
    #[tokio::test]
    async fn a_resolve_after_a_restart_still_reaches_the_rule_that_matched_at_any_hour() {
        let node = NodeId::new();
        let (office, other) = (log(), log());
        let n = Notifier::with_default(None);
        n.set_held_store(Arc::new(MemHeld::default()));
        n.install_routing(
            vec![
                built(OFFICE, Recorder(office.clone())),
                built(NIGHT, Recorder(other.clone())),
            ],
            // Node-down alone: a rule takes its severity and above (ADR-277 Inc.2), so this is the
            // one rule a critical alert does not match.
            vec![
                office_rule(OFFICE),
                rule(NIGHT, Some(Severity::Unreachable)),
            ],
        );
        let a = alert(node, Severity::Critical, None);
        n.handle_at(NotifyAction::Resolve(a), evening()).await;
        assert_eq!(
            office.lock().unwrap().count("close"),
            1,
            "the day rule matches, so its channel is closed even at night"
        );
        assert_eq!(
            other.lock().unwrap().count("close"),
            0,
            "a node-down rule does not match a critical alert"
        );
    }

    /// ADR-262 decision 4: what a night rule already sent is not sent again by the day rule in the
    /// morning, and a closed rule with a catch-all goes to the catch-all instead of being held.
    #[tokio::test]
    async fn a_night_rule_or_the_catch_all_takes_the_night_and_nothing_is_held() {
        let node = NodeId::new();
        let (office, night) = (log(), log());
        let n = Notifier::with_default(None);
        let held = Arc::new(MemHeld::default());
        n.set_held_store(held.clone());
        let night_rule = RoutingRule {
            when: RuleWhen {
                mode: WhenMode::Outside,
                ..office_rule(NIGHT).when
            },
            ..rule(NIGHT, None)
        };
        n.install_routing(
            vec![
                built(OFFICE, Recorder(office.clone())),
                built(NIGHT, Recorder(night.clone())),
            ],
            vec![office_rule(OFFICE), night_rule],
        );
        let a = alert(node, Severity::Critical, None);
        n.handle_at(NotifyAction::Fire(a.clone()), evening()).await;
        assert_eq!(
            night.lock().unwrap().count("fire"),
            1,
            "the night rule pages"
        );
        assert_eq!(office.lock().unwrap().count("fire"), 0);
        assert!(
            held.rows.lock().unwrap().is_empty(),
            "someone heard it, so nothing is held"
        );
        release_now(&n, &held, std::slice::from_ref(&a)).await;
        assert_eq!(
            office.lock().unwrap().count("fire"),
            0,
            "and the morning does not resend it"
        );

        // Only the office rule, and a catch-all: the night goes to the catch-all.
        let (office, catch) = (log(), log());
        let n = Notifier::with_default(None);
        let held = Arc::new(MemHeld::default());
        n.set_held_store(held.clone());
        n.install_routing(
            vec![
                built(OFFICE, Recorder(office.clone())),
                built(NIGHT, Recorder(catch.clone())),
            ],
            vec![office_rule(OFFICE)],
        );
        n.set_catch_all(vec![NIGHT]);
        n.handle_at(
            NotifyAction::Fire(alert(node, Severity::Critical, None)),
            evening(),
        )
        .await;
        assert_eq!(catch.lock().unwrap().count("fire"), 1);
        assert_eq!(office.lock().unwrap().count("fire"), 0);
        assert!(held.rows.lock().unwrap().is_empty());
    }

    /// ADR-266: an office-hours rule that holds while closed, above a rule that sends always. The
    /// evening's fire reaches neither that rule's channel nor the one below nor the catch-all; it
    /// is held and the morning sends it to the office rule. Saved as "next rule", the same evening
    /// fire goes to the rule below at once - what a PoC saw at 17:41.
    #[tokio::test]
    async fn an_office_rule_that_holds_after_hours_keeps_the_evening_fire_for_the_morning() {
        let node = NodeId::new();
        let install = |when_closed| {
            let (office, always, catch) = (log(), log(), log());
            let n = Notifier::with_default(None);
            let held = Arc::new(MemHeld::default());
            n.set_held_store(held.clone());
            n.install_routing(
                vec![
                    built(OFFICE, Recorder(office.clone())),
                    built(NIGHT, Recorder(always.clone())),
                    built(CATCH, Recorder(catch.clone())),
                ],
                vec![
                    RoutingRule {
                        when_closed,
                        ..office_rule(OFFICE)
                    },
                    rule(NIGHT, None),
                ],
            );
            n.set_catch_all(vec![CATCH]);
            (n, held, office, always, catch)
        };

        let (n, held, office, always, catch) = install(WhenClosed::Hold);
        let a = alert(node, Severity::Critical, None);
        n.handle_at(NotifyAction::Fire(a.clone()), evening()).await;
        for (log, who) in [
            (&office, "the office rule"),
            (&always, "the rule below"),
            (&catch, "the catch-all"),
        ] {
            assert_eq!(
                log.lock().unwrap().count("fire"),
                0,
                "{who} hears nothing at night"
            );
        }
        assert_eq!(held.rows.lock().unwrap().len(), 1, "the fire is held");
        release_now(&n, &held, std::slice::from_ref(&a)).await;
        assert_eq!(
            office.lock().unwrap().count("fire"),
            1,
            "the morning sends it to the office rule"
        );
        assert_eq!(always.lock().unwrap().count("fire"), 0);

        let (n, held, office, always, _) = install(WhenClosed::NextRule);
        n.handle_at(NotifyAction::Fire(a), evening()).await;
        assert_eq!(
            always.lock().unwrap().count("fire"),
            1,
            "passed over, the rule below sends it"
        );
        assert_eq!(office.lock().unwrap().count("fire"), 0);
        assert!(held.rows.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_held_fire_that_closed_is_not_sent() {
        let node = NodeId::new();
        let (n, office, held) = office_hours();
        let a = alert(node, Severity::Critical, None);
        n.handle_at(NotifyAction::Fire(a), evening()).await;
        release_now(&n, &held, &[]).await;
        assert_eq!(
            office.lock().unwrap().count("fire"),
            0,
            "no longer open in the morning"
        );
        assert!(held.rows.lock().unwrap().is_empty());
    }

    /// The environment's default route is sent every alert, whatever the rules say - held or not.
    #[tokio::test]
    async fn the_default_route_hears_a_held_fire_at_once() {
        let dflt = log();
        let n = Notifier::with_default(Some(Arc::new(Recorder(dflt.clone()))));
        let held = Arc::new(MemHeld::default());
        n.set_held_store(held.clone());
        n.install_routing(
            vec![built(OFFICE, Recorder(log()))],
            vec![office_rule(OFFICE)],
        );
        n.handle_at(
            NotifyAction::Fire(alert(NodeId::new(), Severity::Critical, None)),
            evening(),
        )
        .await;
        assert_eq!(dflt.lock().unwrap().count("fire"), 1);
        assert_eq!(held.rows.lock().unwrap().len(), 1);
    }

    /// A store that cannot take a row: the notification goes out now rather than being lost.
    struct BrokenHeld;

    #[async_trait]
    impl crate::alerts::delivery_hours::HeldStore for BrokenHeld {
        async fn hold(
            &self,
            _: HeldEvent,
            _: &Alert,
            _: Option<chrono::DateTime<chrono::Utc>>,
        ) -> anyhow::Result<()> {
            anyhow::bail!("the database said no")
        }
        async fn held_for(
            &self,
            _: &Subject,
            _: yagra_common::CheckId,
        ) -> anyhow::Result<Vec<crate::alerts::delivery_hours::HeldRow>> {
            Ok(Vec::new())
        }
        async fn list(&self) -> anyhow::Result<Vec<crate::alerts::delivery_hours::HeldRow>> {
            Ok(Vec::new())
        }
        async fn remove(&self, _: i64) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_notification_that_cannot_be_held_is_delivered() {
        let node = NodeId::new();
        let (n, office, _) = office_hours();
        n.set_held_store(Arc::new(BrokenHeld));
        n.handle_at(
            NotifyAction::Fire(alert(node, Severity::Critical, None)),
            evening(),
        )
        .await;
        assert_eq!(office.lock().unwrap().count("fire"), 1);
    }

    /// A channel that always refuses, the way JSM refuses a wrong key.
    struct Refuser;

    #[async_trait]
    impl NotifyChannel for Refuser {
        async fn deliver(&self, _: &Notification) -> Result<(), NotifyError> {
            Err(DeliveryFailure::remote(
                Some(401),
                "unexpected status 401",
                Some("bad key".to_owned()),
            )
            .into())
        }
    }

    /// ADR-200 Inc.28: the kinds a notifier was built with are the ones it reports, and a
    /// notifier built with no route reports none. Routing installs do not change them.
    #[test]
    fn a_notifier_reports_the_kinds_its_default_route_was_built_with() {
        assert!(Notifier::with_default(None)
            .default_route_kinds()
            .is_empty());
        let n = Notifier::with_default_kinds(vec![
            (DefaultRouteKind::Webhook, Arc::new(Recorder(log()))),
            (DefaultRouteKind::Email, Arc::new(Recorder(log()))),
        ]);
        n.install_routing(Vec::new(), Vec::new());
        assert_eq!(
            n.default_route_kinds(),
            [DefaultRouteKind::Webhook, DefaultRouteKind::Email]
        );
    }

    /// ADR-195: every dispatch that called a channel becomes one delivery-log row, saying which
    /// channel, whether it arrived, and - for a failure - on whose side; a suppressed duplicate
    /// called nothing and records nothing.
    #[tokio::test(start_paused = true)]
    async fn each_delivery_is_recorded_with_where_it_failed() {
        let (ok_log, _) = (log(), log());
        let n = Notifier::with_default(None);
        let (dlog, mut rx) = crate::alerts::notification_log::DeliveryLog::for_test();
        n.set_delivery_log(dlog);
        let (good, bad) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut refusing = built(bad, Refuser);
        refusing.kind = Some(ChannelKind::Jsm);
        n.install_routing(
            vec![built(good, Recorder(ok_log.clone())), refusing],
            vec![rule_to(&[good, bad])],
        );
        let node = NodeId::new();
        let fire = alert(node, Severity::Critical, None);
        n.handle(NotifyAction::Fire(fire.clone())).await;

        let mut rows = Vec::new();
        while let Ok(r) = rx.try_recv() {
            rows.push(r);
        }
        assert_eq!(rows.len(), 2, "one row per channel called");
        let ok = rows.iter().find(|r| r.channel_id == Some(good)).unwrap();
        assert!(ok.delivered);
        assert_eq!(ok.attempts.len(), 1);
        assert_eq!(ok.node_id, Some(node.as_uuid()));
        let failed = rows.iter().find(|r| r.channel_id == Some(bad)).unwrap();
        assert!(!failed.delivered);
        assert_eq!(failed.channel_kind, Some(ChannelKind::Jsm));
        assert_eq!(
            failed.attempts.len(),
            3,
            "the retry policy's three attempts"
        );
        let f = failed.attempts[2].failure.as_ref().unwrap();
        assert_eq!(f.side, yagra_alert::FailureSide::Remote);
        assert_eq!(f.response.as_deref(), Some("bad key"));

        // The same alert again: the good channel suppresses it as a duplicate and calls nothing,
        // so only the refusing channel (which never delivered, so has no dedup entry) is recorded.
        n.handle(NotifyAction::Fire(fire)).await;
        let mut again = Vec::new();
        while let Ok(r) = rx.try_recv() {
            again.push(r);
        }
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].channel_id, Some(bad));
    }

    /// ADR-269 decision 2: the delivery log keeps where a channel sends and never a secret - a
    /// webhook's path and query, a vendor key, a login in the URL, a token-like path segment.
    #[test]
    fn a_destination_names_where_it_went_and_no_secret() {
        let webhook = ChannelConfig::Webhook {
            url: "https://user:hunter2@hooks.example.com:8443/services/T0AAAA1/B0BBBB2/abcdefghijklmnopqrstuvwx?token=s3cret".to_owned(),
        };
        assert_eq!(
            destination_of(&webhook).as_deref(),
            Some("https://hooks.example.com:8443")
        );
        let pagerduty = ChannelConfig::PagerDuty {
            routing_key: "R0UTINGKEY0123456789abcdef".to_owned(),
            api_url: None,
        };
        assert_eq!(
            destination_of(&pagerduty).as_deref(),
            Some("https://events.pagerduty.com/v2/enqueue")
        );
        let jsm = ChannelConfig::Jsm {
            api_url: "https://api.atlassian.com/jsm/ops/integration/v2/".to_owned(),
            api_key: "0123abcd-key".to_owned(),
        };
        assert_eq!(
            destination_of(&jsm).as_deref(),
            Some("https://api.atlassian.com/jsm/ops/integration/v2")
        );
        let tokened = ChannelConfig::Jsm {
            api_url: "https://jsm.example.com/hook/a1b2c3d4e5/v2".to_owned(),
            api_key: "k".to_owned(),
        };
        assert_eq!(
            destination_of(&tokened).as_deref(),
            Some("https://jsm.example.com/hook/.../v2")
        );
        let email = ChannelConfig::Email {
            host: "smtp.example.com".to_owned(),
            port: None,
            from: "yagra@example.com".to_owned(),
            to: " noc@example.com ".to_owned(),
            user: Some("mailer".to_owned()),
            pass: Some("hunter2".to_owned()),
        };
        assert_eq!(destination_of(&email).as_deref(), Some("noc@example.com"));
        for config in [&webhook, &pagerduty, &jsm, &tokened, &email] {
            let text = destination_of(config).unwrap();
            for secret in [
                "hunter2",
                "s3cret",
                "R0UTINGKEY",
                "0123abcd",
                "a1b2c3d4e5",
                "mailer",
                "abcdefghij",
            ] {
                assert!(!text.contains(secret), "{text} carries {secret}");
            }
        }
        let broken = ChannelConfig::Webhook {
            url: "not a url".to_owned(),
        };
        assert_eq!(destination_of(&broken), None);
    }

    /// Every row a notifier records, drained.
    fn drain(rx: &mut tokio::sync::mpsc::Receiver<DeliveryRecord>) -> Vec<DeliveryRecord> {
        let mut rows = Vec::new();
        while let Ok(r) = rx.try_recv() {
            rows.push(r);
        }
        rows
    }

    /// ADR-269 decision 3: each row says why its channel was chosen - the deciding rule for a
    /// fire, the catch-all when no rule decided, every matching rule for a close, the incident it
    /// holds once no rule matches, and the default route for the environment's channel - and
    /// carries the channel's name and where it sends.
    #[tokio::test]
    async fn each_delivery_says_why_it_went_to_its_channel() {
        let (a_log, c_log, dflt) = (log(), log(), log());
        let n = Notifier::with_default(Some(Arc::new(Recorder(dflt.clone()))));
        let (dlog, mut rx) = crate::alerts::notification_log::DeliveryLog::for_test();
        n.set_delivery_log(dlog);
        let (a, catch) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let named = |id, name: &str, l: &Log| BuiltChannel {
            name: Some(name.to_owned()),
            destination: Some(format!("https://{name}.example.com")),
            kind: Some(ChannelKind::Jsm),
            ..built(id, Recorder(l.clone()))
        };
        let critical = RoutingRule {
            name: "Critical to A".to_owned(),
            ..rule(a, Some(Severity::Critical))
        };
        n.install_routing(
            vec![named(a, "a", &a_log), named(catch, "catch", &c_log)],
            vec![critical.clone()],
        );
        n.set_catch_all(vec![catch]);

        // A critical fire: the rule decides and sends to A; the default route hears it too.
        let node = NodeId::new();
        let fire = alert(node, Severity::Critical, None);
        n.handle(NotifyAction::Fire(fire.clone())).await;
        let rows = drain(&mut rx);
        assert_eq!(rows.len(), 2);
        let to_a = rows.iter().find(|r| r.channel_id == Some(a)).unwrap();
        assert_eq!(to_a.route, DeliveryRoute::Rule);
        assert_eq!(
            to_a.route_rules,
            vec![DeliveryRule {
                id: critical.id,
                name: "Critical to A".to_owned()
            }]
        );
        assert_eq!(to_a.channel_name.as_deref(), Some("a"));
        assert_eq!(to_a.destination.as_deref(), Some("https://a.example.com"));
        let dflt_row = rows.iter().find(|r| r.channel_id.is_none()).unwrap();
        assert_eq!(dflt_row.route, DeliveryRoute::DefaultRoute);
        assert!(dflt_row.route_rules.is_empty());
        assert_eq!(dflt_row.channel_name, None);

        // A warning no rule matches: the catch-all takes it.
        let other = alert(NodeId::new(), Severity::Warning, None);
        n.handle(NotifyAction::Fire(other)).await;
        let rows = drain(&mut rx);
        let to_catch = rows.iter().find(|r| r.channel_id == Some(catch)).unwrap();
        assert_eq!(to_catch.route, DeliveryRoute::CatchAll);
        assert!(to_catch.route_rules.is_empty());

        // The critical alert resolves while its rule still matches: a close through that rule.
        n.handle(NotifyAction::Resolve(fire.clone())).await;
        let rows = drain(&mut rx);
        let closed = rows.iter().find(|r| r.channel_id == Some(a)).unwrap();
        assert_eq!(closed.route, DeliveryRoute::ClosingRule);
        assert_eq!(closed.route_rules.len(), 1);
        assert_eq!(closed.route_rules[0].id, critical.id);

        // Fired again, then the rule stops matching before it resolves: A still holds the
        // incident, so the close goes there for that reason and names no rule.
        n.handle(NotifyAction::Fire(fire.clone())).await;
        drain(&mut rx);
        n.install_routing(
            vec![named(a, "a", &a_log), named(catch, "catch", &c_log)],
            vec![RoutingRule {
                // Raised to node-down alone, so it no longer takes this critical alert.
                severity: Some(Severity::Unreachable),
                ..critical.clone()
            }],
        );
        n.handle(NotifyAction::Resolve(fire)).await;
        let rows = drain(&mut rx);
        let closed = rows.iter().find(|r| r.channel_id == Some(a)).unwrap();
        assert_eq!(closed.route, DeliveryRoute::OpenIncident);
        assert!(closed.route_rules.is_empty());
    }

    /// ADR-270 Inc.4: a member moved from one outage to another is History's record and nothing
    /// else - no channel is paged or closed, and the delivery log gets no row.
    #[tokio::test]
    async fn a_move_between_outages_is_sent_nowhere() {
        let (ch, dflt) = (log(), log());
        let n = Notifier::with_default(Some(Arc::new(Recorder(dflt.clone()))));
        let (dlog, mut rx) = crate::alerts::notification_log::DeliveryLog::for_test();
        n.set_delivery_log(dlog);
        let a = Uuid::from_u128(1);
        n.install_routing(vec![built(a, Recorder(ch.clone()))], vec![rule(a, None)]);
        let node = NodeId::new();
        n.handle(NotifyAction::Fire(alert(node, Severity::Critical, None)))
            .await;
        assert_eq!(ch.lock().unwrap().kinds(), ["fire"]);
        drain(&mut rx);

        let moved = alert(node, Severity::Critical, Some(NodeId::new()));
        n.handle(NotifyAction::Regroup(moved)).await;
        assert_eq!(
            ch.lock().unwrap().kinds(),
            ["fire"],
            "no close, no second page"
        );
        assert_eq!(dflt.lock().unwrap().kinds(), ["fire"]);
        assert!(drain(&mut rx).is_empty(), "nothing to log");
    }

    /// A channel that tells an outage update from a fire.
    struct Updater(Log);

    #[async_trait]
    impl NotifyChannel for Updater {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            self.0.lock().unwrap().0.push(("fire", n.summary.clone()));
            Ok(())
        }
        async fn deliver_update(&self, n: &Notification) -> Result<ResolveSent, NotifyError> {
            self.0.lock().unwrap().0.push(("update", n.summary.clone()));
            Ok(ResolveSent::Sent)
        }
    }

    /// An email-shaped channel: an update has nothing to add to a message already sent.
    struct NoUpdate(Log);

    #[async_trait]
    impl NotifyChannel for NoUpdate {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            self.0.lock().unwrap().0.push(("fire", n.summary.clone()));
            Ok(())
        }
        async fn deliver_update(&self, _n: &Notification) -> Result<ResolveSent, NotifyError> {
            Ok(ResolveSent::NothingToSend)
        }
    }

    /// ADR-270 decision 3, through `Notifier::handle`: an outage update reaches only the channels
    /// holding the border's incident, is logged there as an `update` sent because of that open
    /// incident, and a channel with nothing to send for it (an email) leaves no row.
    #[tokio::test]
    async fn an_update_reaches_the_channels_holding_the_incident_and_is_logged_so() {
        let n = Notifier::with_default(None);
        let (dlog, mut rx) = crate::alerts::notification_log::DeliveryLog::for_test();
        n.set_delivery_log(dlog);
        let (paged, mail, other) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let (paged_log, mail_log, other_log) = (log(), log(), log());
        n.install_routing(
            vec![
                built(paged, Updater(paged_log.clone())),
                built(mail, NoUpdate(mail_log.clone())),
                built(other, Updater(other_log.clone())),
            ],
            // The first open rule that matches decides (ADR-262 decision 14), so one rule sends the
            // critical fire to both channels.
            vec![
                RoutingRule {
                    channel_ids: vec![paged, mail],
                    ..rule(paged, Some(Severity::Critical))
                },
                rule(other, Some(Severity::Warning)),
            ],
        );
        let border = alert(NodeId::new(), Severity::Critical, None);
        n.handle(NotifyAction::Fire(border.clone())).await;
        drain(&mut rx);

        n.handle(NotifyAction::Update(Alert {
            grouped: vec![NodeId::new()],
            ..border
        }))
        .await;
        assert_eq!(paged_log.lock().unwrap().kinds(), ["fire", "update"]);
        assert_eq!(
            mail_log.lock().unwrap().kinds(),
            ["fire"],
            "an email has nothing to add"
        );
        assert!(
            other_log.lock().unwrap().kinds().is_empty(),
            "never paged, so it holds no incident to add to"
        );
        let rows = drain(&mut rx);
        assert_eq!(
            rows.len(),
            1,
            "only the channel that sent the update is on the log"
        );
        assert_eq!(rows[0].channel_id, Some(paged));
        assert_eq!(
            rows[0].event,
            crate::alerts::notification_log::DeliveryEvent::Update
        );
        assert_eq!(rows[0].route, DeliveryRoute::OpenIncident);
        assert!(rows[0].delivered);
    }

    /// ADR-269 decision 3: a fire a rule wanted held, with nowhere to hold it, goes to every
    /// matching sending rule's channels at once, and its row names those rules.
    #[tokio::test]
    async fn a_hold_with_nowhere_to_keep_it_says_so() {
        let a_log = log();
        let n = Notifier::with_default(None);
        let (dlog, mut rx) = crate::alerts::notification_log::DeliveryLog::for_test();
        n.set_delivery_log(dlog);
        let a = Uuid::from_u128(1);
        let holding = RoutingRule {
            name: "Hold".to_owned(),
            hold: true,
            channel_ids: Vec::new(),
            ..rule(a, None)
        };
        let sending = RoutingRule {
            name: "Send to A".to_owned(),
            ..rule(a, None)
        };
        n.install_routing(
            vec![built(a, Recorder(a_log.clone()))],
            vec![holding, sending.clone()],
        );
        n.handle(NotifyAction::Fire(alert(
            NodeId::new(),
            Severity::Critical,
            None,
        )))
        .await;
        let rows = drain(&mut rx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].route, DeliveryRoute::HoldFailed);
        assert_eq!(
            rows[0].route_rules,
            vec![DeliveryRule {
                id: sending.id,
                name: "Send to A".to_owned()
            }]
        );
    }

    /// A webhook-shaped channel: it delivers a fire and keeps the trait's resolve, which sends
    /// nothing.
    struct FireOnly(Log);

    #[async_trait]
    impl NotifyChannel for FireOnly {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            self.0.lock().unwrap().0.push(("fire", n.summary.clone()));
            Ok(())
        }
    }

    /// A resolve is recorded only where a request left. A webhook or an email has no incident to
    /// close, so its resolve sends nothing — and used to be logged as `Delivered · 0 ms` all the
    /// same, which read as a recovery message that never existed.
    #[tokio::test]
    async fn a_resolve_is_recorded_only_on_a_channel_that_sent_one() {
        let n = Notifier::with_default(None);
        let (dlog, mut rx) = crate::alerts::notification_log::DeliveryLog::for_test();
        n.set_delivery_log(dlog);
        let (plain, closing) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let (plain_log, closing_log) = (log(), log());
        n.install_routing(
            vec![
                built(plain, FireOnly(plain_log.clone())),
                built(closing, Recorder(closing_log.clone())),
            ],
            vec![rule(plain, None), rule(closing, None)],
        );
        let fire = alert(NodeId::new(), Severity::Critical, None);
        n.handle(NotifyAction::Fire(fire.clone())).await;
        while rx.try_recv().is_ok() {}

        n.handle(NotifyAction::Resolve(fire)).await;
        let mut rows = Vec::new();
        while let Ok(r) = rx.try_recv() {
            rows.push(r);
        }
        assert_eq!(
            rows.len(),
            1,
            "only the channel that closed something is on the log"
        );
        assert_eq!(rows[0].channel_id, Some(closing));
        assert!(rows[0].delivered);
        assert_eq!(closing_log.lock().unwrap().count("close"), 1);
        assert_eq!(
            plain_log.lock().unwrap().count("fire"),
            1,
            "the fire still went out"
        );
    }

    #[tokio::test]
    async fn a_fire_reaches_the_default_route_and_every_channel_a_rule_matches() {
        let (dflt, a, b) = (log(), log(), log());
        let n = Notifier::with_default(Some(Arc::new(Recorder(dflt.clone()))));
        let (id_a, id_b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        n.install_routing(
            vec![
                built(id_a, Recorder(a.clone())),
                built(id_b, Recorder(b.clone())),
            ],
            vec![rule(id_a, Some(Severity::Critical))],
        );

        n.handle(NotifyAction::Fire(alert(
            NodeId::new(),
            Severity::Critical,
            None,
        )))
        .await;

        assert_eq!(
            dflt.lock().unwrap().count("fire"),
            1,
            "the env default route fires for every alert, rules or no rules"
        );
        assert_eq!(
            a.lock().unwrap().count("fire"),
            1,
            "a rule named channel A for this severity"
        );
        assert_eq!(
            b.lock().unwrap().count("fire"),
            0,
            "no rule named channel B, so it must not be paged"
        );
    }

    /// The environment may name a webhook, an email or both, and each is a route of its own.
    #[test]
    fn the_environment_gives_a_route_for_each_channel_it_names() {
        use DefaultRouteKind::{Email, Webhook};
        let hook = || Some("https://hooks.example.com/a".to_owned());
        let mail = || {
            EmailChannel::new(
                "mail.example.com",
                None,
                "a@example.com",
                "b@example.com",
                None,
                None,
            )
        };
        let routes = |webhook, email| {
            let n = Notifier::from_defaults(webhook, email, Some(" b@example.com ".to_owned()));
            let routing = n.routing();
            let routes = routing.defaults.iter();
            routes
                .map(|d| (d.kind, d.destination.clone().unwrap_or_default()))
                .collect::<Vec<_>>()
        };
        let webhook = (Webhook, "https://hooks.example.com".to_owned());
        let email = (Email, "b@example.com".to_owned());
        assert_eq!(routes(hook(), mail()), [webhook.clone(), email.clone()]);
        assert_eq!(routes(hook(), None), [webhook]);
        assert_eq!(routes(None, mail()), std::slice::from_ref(&email));
        assert_eq!(routes(Some(String::new()), mail()), [email]);
        assert!(routes(None, None).is_empty());
    }

    /// An open alert re-fired on the other side of its band reaches the channels again, although
    /// its dedup key is the one already delivered; the same side again stays a duplicate, and a
    /// breach-less alert is never re-delivered by this path.
    #[tokio::test]
    async fn a_side_change_is_delivered_again_and_the_same_side_is_not() {
        let (dflt, a) = (log(), log());
        let n = Notifier::with_default(Some(Arc::new(Recorder(dflt.clone()))));
        let id_a = Uuid::from_u128(1);
        n.install_routing(
            vec![built(id_a, Recorder(a.clone()))],
            vec![rule(id_a, None)],
        );
        let node = NodeId::new();
        let on = |direction| Alert {
            breach: Some(yagra_alert::Breach {
                value: 0.0,
                threshold: Some(1.0),
                direction,
            }),
            ..alert(node, Severity::Critical, None)
        };
        let fires = || {
            (
                dflt.lock().unwrap().count("fire"),
                a.lock().unwrap().count("fire"),
            )
        };

        n.handle(NotifyAction::Fire(on(Direction::Below))).await;
        assert_eq!(fires(), (1, 1), "the first fire");
        n.handle(NotifyAction::Fire(on(Direction::Below))).await;
        assert_eq!(fires(), (1, 1), "the same side again is a duplicate");
        n.handle(NotifyAction::Fire(on(Direction::Above))).await;
        assert_eq!(fires(), (2, 2), "the other side reaches every channel");
        n.handle(NotifyAction::Fire(on(Direction::Above))).await;
        assert_eq!(fires(), (2, 2), "and is itself deduplicated after that");

        // A resolve forgets the side, so the next incident starts clean on either side.
        n.handle(NotifyAction::Resolve(on(Direction::Above))).await;
        n.handle(NotifyAction::Fire(on(Direction::Below))).await;
        assert_eq!(fires(), (3, 3), "a new incident after the resolve");

        // The accept side's twin: no breach, no side, so a repeat stays suppressed.
        let other = alert(NodeId::new(), Severity::Critical, None);
        n.handle(NotifyAction::Fire(other.clone())).await;
        n.handle(NotifyAction::Fire(other)).await;
        assert_eq!(fires(), (4, 4), "a liveness repeat is still a duplicate");
    }

    /// A side change after the node lost its rule's tag must not cost the channel the first side
    /// reached its close (ADR-259 decision 5): the re-fire goes nowhere there, so that channel has
    /// to stay marked as holding the incident.
    #[tokio::test]
    async fn a_side_change_after_the_tag_is_gone_still_closes_where_the_fire_went() {
        let tagged = log();
        let n = Notifier::with_default(None);
        let id_t = Uuid::from_u128(1);
        let japan = NodeId::new();
        n.set_facts_source(japan_facts(japan));
        n.install_routing(
            vec![built(id_t, Recorder(tagged.clone()))],
            vec![tagged_rule(id_t, &["JAPAN"])],
        );
        let on = |direction| Alert {
            breach: Some(yagra_alert::Breach {
                value: 0.0,
                threshold: Some(1.0),
                direction,
            }),
            ..alert(japan, Severity::Critical, None)
        };
        n.handle(NotifyAction::Fire(on(Direction::Above))).await;
        assert_eq!(tagged.lock().unwrap().kinds(), vec!["fire"]);

        // The label is removed, then the value swings to the other side of the band.
        n.set_facts_source(japan_facts(NodeId::new()));
        n.handle(NotifyAction::Fire(on(Direction::Below))).await;
        n.handle(NotifyAction::Resolve(on(Direction::Below))).await;
        assert_eq!(
            tagged.lock().unwrap().kinds(),
            vec!["fire", "close"],
            "the incident the first side opened is closed, and nothing is re-paged there"
        );
    }

    /// A JSM or email channel receives the text built-in and a webhook beside it the JSON one, for
    /// the same alert (ADR-194) — and a template that cannot be used on the text channel falls
    /// back to the text, not to the JSON.
    #[tokio::test]
    async fn each_channel_starts_from_its_own_kind_of_built_in() {
        let (json_log, text_log, broken_log) = (log(), log(), log());
        let n = Notifier::with_default(None);
        let (json_id, text_id, broken_id) =
            (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let text = |id, l: &Log| BuiltChannel {
            reads_facts: true,
            text_builtin: true,
            ..built(id, Recorder(l.clone()))
        };
        let mut broken = text(broken_id, &broken_log);
        broken.over = Some(ChannelOverride {
            template: ChannelTemplate {
                free_layout: false,
                subject: Some("{{ nope.attr }}".to_owned()),
                body: None,
            },
            needs_json: false,
        });
        n.install_routing(
            vec![
                built(json_id, Recorder(json_log.clone())),
                text(text_id, &text_log),
                broken,
            ],
            vec![rule_to(&[json_id, text_id, broken_id])],
        );
        let node = NodeId::new();
        n.handle(NotifyAction::Fire(alert(node, Severity::Critical, None)))
            .await;

        let first = |l: &Log| l.lock().unwrap().0[0].1.clone();
        // No facts source is wired, so both name the node by its id — and, since ADR-196, the
        // program's summary and the person's title are the same sentence.
        let want = format!("{node} is critical: Ping response time");
        assert_eq!(first(&json_log), want);
        assert_eq!(first(&text_log), want);
        assert_eq!(first(&broken_log), want, "fell back to the text built-in");
    }

    #[tokio::test]
    async fn a_rolled_up_alert_does_not_page_but_its_roll_up_closes_the_incident() {
        let a = log();
        let n = Notifier::with_default(None);
        let id_a = Uuid::from_u128(1);
        n.install_routing(
            vec![built(id_a, Recorder(a.clone()))],
            vec![rule(id_a, None)],
        );
        let node = NodeId::new();
        let upstream = NodeId::new();

        // Attributed to an upstream root cause: it fired for the UI, but the page belongs to the
        // upstream incident.
        n.handle(NotifyAction::Fire(alert(
            node,
            Severity::Critical,
            Some(upstream),
        )))
        .await;
        assert_eq!(a.lock().unwrap().count("fire"), 0);

        // A roll-up of an alert that *had* been paging standalone still has to close it, or
        // on-call is left with a page nothing will ever resolve.
        n.handle(NotifyAction::Suppress(alert(
            node,
            Severity::Critical,
            Some(upstream),
        )))
        .await;
        assert_eq!(
            a.lock().unwrap().count("close"),
            1,
            "the roll-up closes the remote incident"
        );
    }

    /// A rule taken away while its incident is open no longer leaves that incident open: the
    /// channel the fire reached still gets the close (ADR-259 decision 5 — before it, B was
    /// skipped and its remote incident stayed open with nothing left to close it), and dedup is
    /// cleared so the alert can page there again.
    #[tokio::test]
    async fn a_resolve_reaches_every_channel_the_fire_did_and_clears_dedup() {
        let (a, b) = (log(), log());
        let n = Notifier::with_default(None);
        let (id_a, id_b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let both = || {
            vec![
                built(id_a, Recorder(a.clone())),
                built(id_b, Recorder(b.clone())),
            ]
        };
        n.install_routing(both(), vec![rule_to(&[id_a, id_b])]);
        let node = NodeId::new();
        let fire = || NotifyAction::Fire(alert(node, Severity::Critical, None));

        n.handle(fire()).await;
        assert_eq!(a.lock().unwrap().count("fire"), 1);
        assert_eq!(b.lock().unwrap().count("fire"), 1);
        // Still the same alert: dedup holds it back on both.
        n.handle(fire()).await;
        assert_eq!(a.lock().unwrap().count("fire"), 1, "deduped");
        assert_eq!(b.lock().unwrap().count("fire"), 1, "deduped");

        // Now only A is routed. B was handed the fire, so it is handed the close as well.
        n.install_routing(both(), vec![rule(id_a, None)]);
        n.handle(NotifyAction::Resolve(alert(node, Severity::Critical, None)))
            .await;
        assert_eq!(a.lock().unwrap().count("close"), 1, "A was routed");
        assert_eq!(
            b.lock().unwrap().count("close"),
            1,
            "B opened an incident for this alert, so it is closed there too"
        );

        n.install_routing(both(), vec![rule_to(&[id_a, id_b])]);
        n.handle(fire()).await;
        assert_eq!(
            a.lock().unwrap().count("fire"),
            2,
            "A re-pages after resolve"
        );
        assert_eq!(
            b.lock().unwrap().count("fire"),
            2,
            "B re-pages too — the close cleared its dedup"
        );
    }

    /// An incident channel that records the vendor key of every trigger and close.
    struct Keys(Log);

    #[async_trait]
    impl NotifyChannel for Keys {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            let key = dedup_string(&n.dedup_key);
            self.0.lock().unwrap().0.push(("fire", key));
            Ok(())
        }
        async fn deliver_resolve(&self, n: &Notification) -> Result<ResolveSent, NotifyError> {
            let key = dedup_string(&n.dedup_key);
            self.0.lock().unwrap().0.push(("close", key));
            Ok(ResolveSent::Sent)
        }
    }

    /// The incidents still open at the far end after everything in `log`, by the severity each
    /// was opened at.
    fn open_incidents(log: &Log) -> BTreeSet<String> {
        let mut open = BTreeSet::new();
        for (kind, key) in &log.lock().unwrap().0 {
            let severity = key.rsplit(':').next().unwrap().to_owned();
            match *kind {
                "fire" => open.insert(severity),
                _ => open.remove(&severity),
            };
        }
        open
    }

    /// The real engine feeding a notifier with one incident channel that hears every severity.
    struct Escalating {
        mgr: crate::alerts::AlertManager,
        notifier: Notifier,
        keys: Log,
        node: NodeId,
        at: i64,
        held: Arc<MemHeld>,
        now: chrono::DateTime<chrono::Utc>,
    }

    impl Escalating {
        fn new() -> Self {
            Self::under(rule(OFFICE, None))
        }

        fn under(rule: RoutingRule) -> Self {
            let keys = log();
            let held = Arc::new(MemHeld::default());
            let notifier = Self::notifier(&keys, &held, rule);
            Self {
                mgr: crate::alerts::new_manager(),
                notifier,
                keys,
                node: NodeId::new(),
                at: 0,
                held,
                now: morning(),
            }
        }

        fn notifier(keys: &Log, held: &Arc<MemHeld>, rule: RoutingRule) -> Notifier {
            let n = Notifier::with_default(None);
            n.set_held_store(held.clone());
            n.install_routing(vec![built(OFFICE, Keys(keys.clone()))], vec![rule]);
            n
        }

        /// A core restart: the engine gets its open alerts back, the notifier remembers nothing.
        fn restart(&mut self, rule: RoutingRule) {
            let mgr = crate::alerts::new_manager();
            mgr.restore(self.mgr.active_alerts());
            self.mgr = mgr;
            self.notifier = Self::notifier(&self.keys, &self.held, rule);
        }

        /// One pass of the release loop.
        async fn release(&self) {
            let rows = self.held.list().await.unwrap();
            self.notifier
                .release(rows, &self.mgr.active_alerts(), self.now)
                .await;
        }

        /// What the channel was sent, as `fire warning` / `close warning`.
        fn sent(&self) -> Vec<String> {
            let seen = self.keys.lock().unwrap();
            seen.0
                .iter()
                .map(|(kind, key)| format!("{kind} {}", key.rsplit(':').next().unwrap()))
                .collect()
        }

        /// The alert's severity becomes `to`, or it recovers.
        async fn becomes(&mut self, to: Option<Severity>) {
            self.at += 1;
            let mut a = alert(self.node, to.unwrap_or(Severity::Info), None);
            a.at_unix_ms = self.at;
            let actions = match to {
                Some(_) => self.mgr.raise_event_alert(a),
                None => self.mgr.resolve_event_alert(a.check).into_iter().collect(),
            };
            for action in actions {
                self.notifier.handle_at(action, self.now).await;
            }
        }
    }

    #[tokio::test]
    async fn an_escalated_alert_leaves_no_incident_open_once_it_recovers() {
        let mut e = Escalating::new();
        e.becomes(Some(Severity::Warning)).await;
        e.becomes(Some(Severity::Critical)).await;
        e.becomes(None).await;
        assert_eq!(open_incidents(&e.keys), BTreeSet::new());
    }

    #[tokio::test]
    async fn an_alert_that_rises_and_falls_back_leaves_no_incident_open() {
        let mut e = Escalating::new();
        e.becomes(Some(Severity::Warning)).await;
        e.becomes(Some(Severity::Critical)).await;
        e.becomes(Some(Severity::Warning)).await;
        assert_eq!(
            open_incidents(&e.keys),
            BTreeSet::from(["warning".to_owned()])
        );
        e.becomes(None).await;
        assert_eq!(open_incidents(&e.keys), BTreeSet::new());
    }

    /// The new incident opens before the old one closes, also when a restart in between left the
    /// notifier with no memory of the first.
    #[tokio::test]
    async fn the_old_severity_is_closed_after_the_new_one_fires_even_across_a_restart() {
        for restart in [false, true] {
            let mut e = Escalating::new();
            e.becomes(Some(Severity::Warning)).await;
            if restart {
                e.restart(rule(OFFICE, None));
            }
            e.becomes(Some(Severity::Critical)).await;
            assert_eq!(
                e.sent(),
                ["fire warning", "fire critical", "close warning"],
                "restart: {restart}"
            );
        }
    }

    /// A channel whose rule takes only one of the two severities.
    #[tokio::test]
    async fn an_incident_closes_when_the_alert_falls_to_a_severity_no_rule_takes() {
        let mut e = Escalating::under(rule(OFFICE, Some(Severity::Critical)));
        e.becomes(Some(Severity::Critical)).await;
        e.becomes(Some(Severity::Warning)).await;
        assert_eq!(e.sent(), ["fire critical", "close critical"]);
        e.becomes(None).await;
        assert_eq!(e.keys.lock().unwrap().count("fire"), 1);
    }

    /// An alert that got worse while its rule is closed keeps the incident it has until the
    /// morning's page is out.
    #[tokio::test]
    async fn an_incident_stays_open_while_the_worse_page_is_held() {
        for restart in [false, true] {
            let mut e = Escalating::under(office_rule(OFFICE));
            e.becomes(Some(Severity::Warning)).await;
            e.now = evening();
            e.becomes(Some(Severity::Critical)).await;
            if restart {
                e.restart(office_rule(OFFICE));
            }
            e.release().await;
            assert_eq!(e.sent(), ["fire warning"], "nothing changes at night");
            e.now = morning();
            e.release().await;
            assert_eq!(e.sent(), ["fire warning", "fire critical", "close warning"]);
            assert!(e.held.rows.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn an_incident_kept_for_a_held_page_closes_when_the_alert_recovers_at_night() {
        for restart in [false, true] {
            let mut e = Escalating::under(office_rule(OFFICE));
            e.becomes(Some(Severity::Warning)).await;
            e.now = evening();
            e.becomes(Some(Severity::Critical)).await;
            if restart {
                e.restart(office_rule(OFFICE));
            }
            e.becomes(None).await;
            assert_eq!(e.sent(), ["fire warning", "close warning"]);
            assert!(e.held.rows.lock().unwrap().is_empty());
        }
    }

    /// Up and down again at night: the first incident is still the right one, whatever is held.
    #[tokio::test]
    async fn an_incident_survives_a_night_that_ends_where_it_began() {
        for last in [Severity::Warning, Severity::Critical] {
            let mut e = Escalating::under(office_rule(OFFICE));
            e.becomes(Some(Severity::Warning)).await;
            e.now = evening();
            e.becomes(Some(Severity::Critical)).await;
            e.becomes(Some(Severity::Warning)).await;
            if last == Severity::Critical {
                e.becomes(Some(Severity::Critical)).await;
            }
            e.release().await;
            assert_eq!(e.sent(), ["fire warning"], "{last:?}");
            e.now = morning();
            e.release().await;
            assert_eq!(
                open_incidents(&e.keys),
                BTreeSet::from([last.as_str().to_owned()])
            );
            assert!(e.held.rows.lock().unwrap().is_empty());
            e.becomes(None).await;
            assert_eq!(open_incidents(&e.keys), BTreeSet::new());
        }
    }

    /// Opened and escalated within one night, the first severity reached nobody: nothing to close.
    #[tokio::test]
    async fn a_severity_that_was_only_ever_held_is_not_closed() {
        let mut e = Escalating::under(office_rule(OFFICE));
        e.now = evening();
        e.becomes(Some(Severity::Warning)).await;
        e.becomes(Some(Severity::Critical)).await;
        e.now = morning();
        e.release().await;
        assert_eq!(e.sent(), ["fire critical"]);
    }

    /// A fire delivered by day and held again at night (it crossed to the other side of its band)
    /// still has an incident for the recovery to close.
    #[tokio::test]
    async fn a_recovery_at_night_closes_an_incident_whose_second_page_is_held() {
        for restart in [false, true] {
            let mut e = Escalating::under(office_rule(OFFICE));
            let on = |direction| on_side(alert(e.node, Severity::Critical, None), direction);
            let (day, night) = (on(Direction::Below), on(Direction::Above));
            e.notifier
                .handle_at(NotifyAction::Fire(day), morning())
                .await;
            e.now = evening();
            e.notifier
                .handle_at(NotifyAction::Fire(night.clone()), e.now)
                .await;
            assert_eq!(e.sent(), ["fire critical"], "the second page is held");
            if restart {
                e.restart(office_rule(OFFICE));
            }
            e.notifier
                .handle_at(NotifyAction::Resolve(night), e.now)
                .await;
            assert_eq!(e.sent(), ["fire critical", "close critical"], "{restart}");
            assert!(e.held.rows.lock().unwrap().is_empty());
        }
    }

    fn on_side(a: Alert, direction: Direction) -> Alert {
        Alert {
            breach: Some(yagra_alert::Breach {
                value: 0.0,
                threshold: Some(1.0),
                direction,
            }),
            ..a
        }
    }

    /// The same night, but the alert is still open in the morning: its page goes out then, and the
    /// close kept beside it does not.
    #[tokio::test]
    async fn a_second_page_held_at_night_goes_out_in_the_morning() {
        for restart in [false, true] {
            let mut e = Escalating::under(office_rule(OFFICE));
            let on = |direction| on_side(alert(e.node, Severity::Critical, None), direction);
            let (day, night) = (on(Direction::Below), on(Direction::Above));
            e.notifier
                .handle_at(NotifyAction::Fire(day), morning())
                .await;
            e.notifier
                .handle_at(NotifyAction::Fire(night.clone()), evening())
                .await;
            if restart {
                e.restart(office_rule(OFFICE));
            }
            let rows = e.held.list().await.unwrap();
            e.notifier
                .release(rows, std::slice::from_ref(&night), morning())
                .await;
            assert_eq!(e.sent(), ["fire critical", "fire critical"], "{restart}");
            assert!(e.held.rows.lock().unwrap().is_empty());
            e.now = morning();
            e.notifier
                .handle_at(NotifyAction::Resolve(night), e.now)
                .await;
            assert_eq!(e.sent().last().unwrap(), "close critical");
        }
    }

    /// A severity that is over leaves no side behind, whichever way it ended.
    #[tokio::test]
    async fn a_severity_that_is_over_leaves_no_side_behind() {
        for at in [morning(), evening()] {
            let e = Escalating::under(office_rule(OFFICE));
            let on = |severity| on_side(alert(e.node, severity, None), Direction::Above);
            let (old, new) = (on(Severity::Warning), on(Severity::Critical));
            for action in [
                NotifyAction::Fire(old.clone()),
                NotifyAction::Fire(new.clone()),
                NotifyAction::Supersede(old),
            ] {
                e.notifier.handle_at(action, at).await;
            }
            let sides = e.notifier.sides.lock().unwrap();
            let left: Vec<_> = sides.keys().cloned().collect();
            assert_eq!(left, [new.dedup_key()], "{at}");
        }
    }

    /// Counts what is still held at each close.
    struct HeldAtClose(Arc<MemHeld>, Arc<std::sync::Mutex<Vec<usize>>>);

    #[async_trait]
    impl NotifyChannel for HeldAtClose {
        async fn deliver(&self, _: &Notification) -> Result<(), NotifyError> {
            Ok(())
        }
        async fn deliver_resolve(&self, _: &Notification) -> Result<ResolveSent, NotifyError> {
            let left = self.0.rows.lock().unwrap().len();
            self.1.lock().unwrap().push(left);
            Ok(ResolveSent::Sent)
        }
    }

    /// A core that stops while it sends a kept close still has that close when it starts again.
    #[tokio::test]
    async fn a_kept_close_is_forgotten_only_after_it_was_sent() {
        let held = Arc::new(MemHeld::default());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let n = Notifier::with_default(None);
        n.set_held_store(held.clone());
        n.install_routing(
            vec![built(OFFICE, HeldAtClose(held.clone(), seen.clone()))],
            vec![office_rule(OFFICE)],
        );
        let warning = alert(NodeId::new(), Severity::Warning, None);
        let mut critical = warning.clone();
        critical.severity = Severity::Critical;
        n.handle_at(NotifyAction::Fire(warning.clone()), morning())
            .await;
        n.handle_at(NotifyAction::Fire(critical.clone()), evening())
            .await;
        n.handle_at(NotifyAction::Supersede(warning), evening())
            .await;
        n.handle_at(NotifyAction::Resolve(critical), evening())
            .await;
        assert_eq!(
            seen.lock().unwrap().first(),
            Some(&1),
            "still held while sent"
        );
        assert!(held.rows.lock().unwrap().is_empty());
    }

    /// The missed page: a severity left marked as delivered is a duplicate the next time.
    #[tokio::test]
    async fn an_alert_that_escalated_once_pages_again_the_next_time() {
        let mut e = Escalating::new();
        e.becomes(Some(Severity::Critical)).await;
        e.becomes(Some(Severity::Warning)).await;
        e.becomes(None).await;
        let before = e.keys.lock().unwrap().count("fire");
        e.becomes(Some(Severity::Critical)).await;
        assert_eq!(e.keys.lock().unwrap().count("fire"), before + 1);
    }

    /// 🎯 **The property ADR-104 exists to buy**, stated as behaviour rather than as a grep over
    /// this file: with one channel wedged mid-delivery, the config refresh still applies and a
    /// notification bound for a different channel still goes out.
    ///
    /// Before ADR-104 all three of these waited on the same mutex the wedged delivery held, so an
    /// operator editing a channel waited out the vendor's whole retry budget first.
    #[tokio::test]
    async fn a_wedged_channel_blocks_neither_the_config_refresh_nor_another_channel() {
        let fire_gate = Arc::new(tokio::sync::Notify::new());
        let (tx, mut arrived) = tokio::sync::mpsc::unbounded_channel();
        let (a, b) = (log(), log());
        let (id_a, id_b) = (Uuid::from_u128(1), Uuid::from_u128(2));

        let n = Arc::new(Notifier::with_default(None));
        let install = |n: &Notifier| {
            n.install_routing(
                vec![
                    built(
                        id_a,
                        Gate {
                            fire_gate: Arc::clone(&fire_gate),
                            close_gate: Arc::new(tokio::sync::Notify::new()),
                            arrived: tx.clone(),
                            seen: a.clone(),
                        },
                    ),
                    built(id_b, Recorder(b.clone())),
                ],
                // Critical goes to the wedged channel, Warning to the healthy one, so the two
                // actions below are routed to different lanes.
                vec![
                    rule(id_a, Some(Severity::Critical)),
                    rule(id_b, Some(Severity::Warning)),
                ],
            );
        };
        install(&n);

        let wedged = tokio::spawn({
            let n = Arc::clone(&n);
            async move {
                n.handle(NotifyAction::Fire(alert(
                    NodeId::new(),
                    Severity::Critical,
                    None,
                )))
                .await;
            }
        });
        assert_eq!(
            arrived.recv().await,
            Some("fire"),
            "the wedged channel was called and has not returned"
        );

        tokio::time::timeout(DEADLINE, async {
            install(&n);
            n.handle(NotifyAction::Fire(alert(
                NodeId::new(),
                Severity::Warning,
                None,
            )))
            .await;
        })
        .await
        .expect("a wedged channel must not hold up routing or another channel");

        assert_eq!(
            b.lock().unwrap().count("fire"),
            1,
            "the healthy channel delivered while the other was still wedged"
        );
        assert_eq!(
            a.lock().unwrap().count("fire"),
            0,
            "…and the wedged one had not finished"
        );

        fire_gate.notify_one();
        tokio::time::timeout(DEADLINE, wedged)
            .await
            .expect("the wedged delivery finishes once its endpoint answers")
            .expect("the delivery task did not panic");
        assert_eq!(a.lock().unwrap().count("fire"), 1);
    }

    /// A fire is never overtaken by its own resolve, even when the fire is stuck in delivery.
    ///
    /// This is what the per-channel lock in [`Dispatcher`] buys, and it is the reason ADR-104 kept
    /// that lock across delivery instead of claiming the dedup key and releasing it.
    ///
    /// 🚨 **The load-bearing assertion is the middle one**, not the final ordering: with the lock
    /// released before delivery the resolve reaches the channel immediately, and the final order
    /// then depends only on which gate the test opens first. Asserting that it does not arrive at
    /// all is a fact about the lane. Verified by breaking it — see the module doc.
    #[tokio::test]
    async fn a_resolve_cannot_overtake_the_fire_it_resolves() {
        let fire_gate = Arc::new(tokio::sync::Notify::new());
        let close_gate = Arc::new(tokio::sync::Notify::new());
        let (tx, mut arrived) = tokio::sync::mpsc::unbounded_channel();
        let seen = log();
        let id_a = Uuid::from_u128(1);

        let n = Arc::new(Notifier::with_default(None));
        n.install_routing(
            vec![built(
                id_a,
                Gate {
                    fire_gate: Arc::clone(&fire_gate),
                    close_gate: Arc::clone(&close_gate),
                    arrived: tx,
                    seen: seen.clone(),
                },
            )],
            vec![rule(id_a, None)],
        );
        let node = NodeId::new();

        let fire = tokio::spawn({
            let n = Arc::clone(&n);
            async move {
                n.handle(NotifyAction::Fire(alert(node, Severity::Critical, None)))
                    .await;
            }
        });
        assert_eq!(arrived.recv().await, Some("fire"));

        let resolve = tokio::spawn({
            let n = Arc::clone(&n);
            async move {
                n.handle(NotifyAction::Resolve(alert(node, Severity::Critical, None)))
                    .await;
            }
        });
        // Long enough for the resolve to reach the channel if anything would let it. Time rather
        // than a signal because the property is an *absence*: there is nothing to wait for.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            arrived.try_recv().is_err(),
            "a resolve reached the channel while the fire it resolves was still in flight"
        );

        // Released in reverse, so nothing but the lane can be producing the order below.
        close_gate.notify_one();
        fire_gate.notify_one();
        tokio::time::timeout(DEADLINE, async {
            fire.await.expect("fire task");
            resolve.await.expect("resolve task");
        })
        .await
        .expect("both actions complete once the endpoint answers");

        assert_eq!(
            seen.lock().unwrap().kinds(),
            vec!["fire", "close"],
            "the lane delivered them in the order they arrived"
        );
    }
}

/// The test send (ADR-192): what it sends, and what it closes.
#[cfg(test)]
mod test_send_tests {
    use super::*;
    use std::sync::Mutex;

    /// A channel that records each call and fails the ones it is told to.
    struct Fake {
        calls: Mutex<Vec<&'static str>>,
        fail_fire: bool,
        fail_close: bool,
    }

    impl Fake {
        fn new(fail_fire: bool, fail_close: bool) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_fire,
                fail_close,
            }
        }
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl NotifyChannel for Fake {
        async fn deliver(&self, _: &Notification) -> Result<(), NotifyError> {
            self.calls.lock().unwrap().push("fire");
            if self.fail_fire {
                return Err(
                    DeliveryFailure::remote(Some(401), "unexpected status 401", None).into(),
                );
            }
            Ok(())
        }
        async fn deliver_resolve(&self, _: &Notification) -> Result<ResolveSent, NotifyError> {
            self.calls.lock().unwrap().push("close");
            if self.fail_close {
                return Err(DeliveryFailure::remote(Some(429), "rate limited (429)", None).into());
            }
            Ok(ResolveSent::Sent)
        }
    }

    fn template(subject: Option<&str>, body: Option<&str>) -> ChannelTemplate {
        ChannelTemplate {
            free_layout: false,
            subject: subject.map(str::to_owned),
            body: body.map(str::to_owned),
        }
    }

    #[test]
    fn the_built_in_test_is_marked_in_the_subject_and_in_the_json() {
        let n = test_notification(ChannelKind::Webhook, &ChannelTemplate::default(), None);
        assert!(n.summary.starts_with(TEST_SUBJECT_PREFIX), "{}", n.summary);
        let body: serde_json::Value = serde_json::from_str(&n.payload).unwrap();
        assert_eq!(body["test"], true, "{body}");
        // Still the alert JSON a real notification carries, with the mark beside it.
        assert!(body.get("severity").is_some(), "{body}");
    }

    #[test]
    fn the_built_in_test_is_marked_on_the_first_line_of_a_text_body() {
        for kind in [ChannelKind::Jsm, ChannelKind::Email] {
            let n = test_notification(kind, &ChannelTemplate::default(), None);
            assert!(n.summary.starts_with(TEST_SUBJECT_PREFIX), "{}", n.summary);
            assert!(
                n.payload.starts_with(&format!(
                    "{}\n\n",
                    crate::alerts::notify_text::TEST_BODY_LINE
                )),
                "{}",
                n.payload
            );
            assert!(
                n.summary.contains("core-sw-01"),
                "names the node: {}",
                n.summary
            );
        }
    }

    #[test]
    fn a_template_renders_the_test_and_its_body_is_left_alone() {
        let n = test_notification(
            ChannelKind::Email,
            &template(
                Some("{{ severity }} on {{ node_name }}"),
                Some("{{ node_name }} is down"),
            ),
            None,
        );
        assert_eq!(
            n.summary,
            format!("{TEST_SUBJECT_PREFIX}critical on core-sw-01")
        );
        // The operator's body is theirs: no `"test"` key is pushed into it.
        assert_eq!(n.payload, "core-sw-01 is down");
    }

    /// A subject-only template keeps the built-in body, so that body still carries the mark.
    #[test]
    fn a_subject_only_template_keeps_the_marked_built_in_body() {
        let n = test_notification(ChannelKind::PagerDuty, &template(Some("x"), None), None);
        assert_eq!(n.summary, format!("{TEST_SUBJECT_PREFIX}x"));
        let body: serde_json::Value = serde_json::from_str(&n.payload).unwrap();
        assert_eq!(body["test"], true);
    }

    /// A template that cannot be used falls back exactly as it would on a real alert — the test
    /// shows what would be sent, not a second opinion.
    #[test]
    fn a_broken_template_falls_back_to_the_marked_built_in_text() {
        let n = test_notification(
            ChannelKind::Webhook,
            &template(None, Some("{{ nope.attr }}")),
            None,
        );
        let body: serde_json::Value = serde_json::from_str(&n.payload).unwrap();
        assert_eq!(body["test"], true);
    }

    /// PagerDuty's `dedup_key` and JSM's `alias` come from this: two tests must not fold into one
    /// incident, nor into an incident a real alert opened.
    #[test]
    fn every_test_has_its_own_dedup_key() {
        let a = test_notification(ChannelKind::PagerDuty, &ChannelTemplate::default(), None);
        let b = test_notification(ChannelKind::PagerDuty, &ChannelTemplate::default(), None);
        assert_ne!(dedup_string(&a.dedup_key), dedup_string(&b.dedup_key));
        let (sample, _) =
            crate::alerts::notify_facts::preview_sample(yagra_common::PreviewSample::Threshold);
        assert_ne!(a.dedup_key, sample.dedup_key());
    }

    #[test]
    fn only_the_incident_kinds_close_what_they_opened() {
        assert_eq!(test_close_delay(ChannelKind::Webhook), None);
        assert_eq!(test_close_delay(ChannelKind::Email), None);
        assert!(test_close_delay(ChannelKind::PagerDuty).is_some());
        // JSM creates asynchronously; closing at once would 404 and leave the alert open.
        assert!(test_close_delay(ChannelKind::Jsm).unwrap() >= std::time::Duration::from_secs(3));
    }

    /// The test dialog warns that a test pages the on-call for exactly the kinds that close an
    /// incident here. `web/src/pages/channelTest.ts::INCIDENT_KINDS` is that list's copy; read it
    /// so the warning and the behaviour cannot drift. ⚠️ It parses one line, which says so.
    #[test]
    fn the_webuis_incident_kinds_are_the_kinds_a_test_closes() {
        let ts = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../web/src/pages/channelTest.ts"),
        )
        .expect("web/src/pages/channelTest.ts");
        let line = ts
            .lines()
            .find(|l| l.contains("export const INCIDENT_KINDS"))
            .expect("INCIDENT_KINDS is declared in channelTest.ts");
        let listed: Vec<&str> = line.split('\'').skip(1).step_by(2).collect();
        let ours: Vec<&str> = [
            ChannelKind::Webhook,
            ChannelKind::Email,
            ChannelKind::PagerDuty,
            ChannelKind::Jsm,
        ]
        .into_iter()
        .filter(|k| test_close_delay(*k).is_some())
        .map(|k| k.as_str())
        .collect();
        assert_eq!(listed, ours);
    }

    #[tokio::test]
    async fn an_incident_channel_is_fired_then_closed() {
        let ch = Fake::new(false, false);
        let n = test_notification(ChannelKind::PagerDuty, &ChannelTemplate::default(), None);
        let out = send_test(&ch, &n, Some(std::time::Duration::ZERO)).await;
        assert_eq!(ch.calls(), ["fire", "close"]);
        assert!(out.delivered);
        assert_eq!(out.closed, Some(true));
        assert_eq!(out.error, None);
        // Both calls are kept for the delivery log (ADR-195).
        assert!(out.send.failure.is_none());
        assert!(out.close.unwrap().failure.is_none());
    }

    #[tokio::test]
    async fn a_channel_with_no_incident_is_sent_once() {
        let ch = Fake::new(false, false);
        let n = test_notification(ChannelKind::Webhook, &ChannelTemplate::default(), None);
        let out = send_test(&ch, &n, None).await;
        assert_eq!(ch.calls(), ["fire"]);
        assert_eq!(out.closed, None);
        assert!(out.delivered);
    }

    /// One attempt, no retry, and nothing to close when nothing was opened.
    #[tokio::test]
    async fn a_failed_fire_is_reported_once_and_not_closed() {
        let ch = Fake::new(true, false);
        let n = test_notification(ChannelKind::Jsm, &ChannelTemplate::default(), None);
        let out = send_test(&ch, &n, Some(std::time::Duration::ZERO)).await;
        assert_eq!(ch.calls(), ["fire"]);
        assert!(!out.delivered);
        assert_eq!(out.closed, None);
        assert_eq!(out.error.as_deref(), Some("unexpected status 401"));
        assert_eq!(out.send.failure.unwrap().status, Some(401));
        assert!(out.close.is_none());
    }

    /// The page went out but the incident is still open: the operator has to be told, because
    /// someone now has to close it by hand.
    #[tokio::test]
    async fn a_failed_close_is_reported_as_delivered_but_still_open() {
        let ch = Fake::new(false, true);
        let n = test_notification(ChannelKind::PagerDuty, &ChannelTemplate::default(), None);
        let out = send_test(&ch, &n, Some(std::time::Duration::ZERO)).await;
        assert_eq!(ch.calls(), ["fire", "close"]);
        assert!(out.delivered);
        assert_eq!(out.closed, Some(false));
        assert_eq!(out.error.as_deref(), Some("rate limited (429)"));
    }

    /// reqwest names the URL in its `Display`; a webhook's URL is its secret.
    #[tokio::test]
    async fn a_delivery_error_does_not_carry_the_url() {
        let err = reqwest::Client::new()
            .post("http://hooks.nonexistent.invalid/s3cr3t-path")
            .send()
            .await
            .unwrap_err();
        assert!(err.to_string().contains("s3cr3t-path"), "premise: {err}");
        let failure = delivery_error(err).into_failure();
        // Nothing answered a name that does not resolve: the network's side, not the remote's.
        assert_eq!(failure.side, yagra_alert::FailureSide::Network);
        let text = failure.message;
        assert!(!text.contains("s3cr3t-path"), "{text}");
        assert!(!text.contains("nonexistent.invalid"), "{text}");
        assert!(!text.is_empty());
    }

    /// The other way a host gets out: rustls names the host it expected when the certificate is for
    /// another name, deep in the source chain the error text keeps on purpose.
    #[tokio::test]
    async fn a_certificate_for_another_name_does_not_carry_the_host() {
        use std::sync::Arc;
        let kp = rcgen::KeyPair::generate().expect("keypair");
        let cert = rcgen::CertificateParams::new(vec!["other.test".to_owned()])
            .expect("params")
            .self_signed(&kp)
            .expect("sign");
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(kp.serialize_der().into()),
        )
        .expect("server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((tcp, _)) = listener.accept().await {
                let _ = acceptor.accept(tcp).await;
            }
        });

        // Trusted, so the failure is the name and not the issuer.
        let client = reqwest::Client::builder()
            .add_root_certificate(reqwest::Certificate::from_pem(cert.pem().as_bytes()).unwrap())
            .build()
            .unwrap();
        let err = client
            .post(format!("https://localhost:{port}/s3cr3t-path"))
            .send()
            .await
            .unwrap_err();
        let failure = delivery_error(err).into_failure();
        assert_eq!(failure.side, yagra_alert::FailureSide::Network);
        let text = failure.message;
        // Premise: this is the name-mismatch failure, which is the one that names the host.
        assert!(text.contains("not valid for name"), "{text}");
        assert!(!text.contains("localhost"), "{text}");
        assert!(!text.contains("s3cr3t-path"), "{text}");
    }

    /// ADR-195 decision 2: a refusal keeps the start of what the remote said - that is where a
    /// vendor says why - with the channel's key, URL and host taken out first.
    #[tokio::test]
    async fn a_refusal_keeps_the_remotes_reason_without_the_channels_secrets() {
        let key = "0123456789abcdef-genie";
        let url = "https://api.example.com/v2/hooks/T0LONGTOKEN123";
        let secrets = Secrets::of_url(url).with(key);
        let body = format!(
            "{{\"message\":\"Key format is not valid\",\"echo\":\"GenieKey {key} for {url}\"}}"
        );
        let resp = synth(401, &body);
        let f = refusal(resp, &secrets).await;
        assert_eq!(f.side, yagra_alert::FailureSide::Remote);
        assert_eq!(f.status, Some(401));
        let excerpt = f.response.unwrap();
        assert!(excerpt.contains("Key format is not valid"), "{excerpt}");
        assert!(!excerpt.contains(key), "{excerpt}");
        assert!(!excerpt.contains("api.example.com"), "{excerpt}");
        assert!(!excerpt.contains("T0LONGTOKEN123"), "{excerpt}");
        assert!(excerpt.contains("<redacted>"), "{excerpt}");
    }

    #[test]
    fn a_long_answer_is_cut_and_an_empty_one_is_none() {
        let secrets = Secrets::default();
        let long = "x".repeat(5000);
        let cut = response_excerpt(long.as_bytes(), &secrets).unwrap();
        assert_eq!(cut.chars().count(), RESPONSE_KEEP_MAX_CHARS);
        assert_eq!(response_excerpt(b"  \n ", &secrets), None);
        // Control characters would break a one-line display; they are flattened.
        assert_eq!(
            response_excerpt(b"a\nb\tc", &secrets).as_deref(),
            Some("a b c")
        );
    }

    /// Short path segments are the API's own words and stay readable; long ones are tokens.
    #[test]
    fn only_long_path_segments_are_treated_as_secrets() {
        let s = Secrets::of_url("https://hooks.example.com/services/T0/B0/abcdefgh12345678");
        let out = s.redact("posted to /services/T0/B0/abcdefgh12345678 on hooks.example.com");
        assert!(out.contains("/services/T0/B0/"), "{out}");
        assert!(!out.contains("abcdefgh12345678"), "{out}");
        assert!(!out.contains("hooks.example.com"), "{out}");
    }

    /// A 2xx from the vendor is success, anything else is the remote's refusal; a 429 keeps its
    /// own message so the operator sees it was rate limiting.
    #[tokio::test]
    async fn a_vendor_refusal_is_the_remotes_side_with_its_status() {
        let secrets = Secrets::default();
        assert!(vendor_response(synth(202, ""), None, &secrets)
            .await
            .is_ok());
        let f = vendor_response(synth(403, "forbidden"), None, &secrets)
            .await
            .unwrap_err()
            .into_failure();
        assert_eq!(f.side, yagra_alert::FailureSide::Remote);
        assert_eq!(f.status, Some(403));
        assert_eq!(f.response.as_deref(), Some("forbidden"));
    }

    fn synth(status: u16, body: &str) -> reqwest::Response {
        reqwest::Response::from(
            axum::http::Response::builder()
                .status(status)
                .body(body.to_owned())
                .unwrap(),
        )
    }
}

/// ADR-260: the link to the node's page, on every channel kind once an address is set, and
/// nowhere when none is.
#[cfg(test)]
mod webui_link_tests {
    use super::*;
    use std::sync::Mutex;
    use yagra_common::{NodeId, NodeState, PreviewSample};

    const BASE: &str = "https://yagra.example.com";

    /// A channel that keeps what it was handed.
    struct Keep(Arc<Mutex<Vec<Notification>>>);

    #[async_trait]
    impl NotifyChannel for Keep {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            self.0.lock().unwrap().push(n.clone());
            Ok(())
        }
    }

    fn node_alert(node: NodeId) -> Alert {
        Alert {
            subject: Subject::Node(node),
            check: yagra_alert::rules::check_id(node, "icmp_rtt_ms"),
            severity: Severity::Critical,
            state: NodeState::Critical,
            at_unix_ms: 0,
            root_cause: None,
            flapping: false,
            metric: "icmp_rtt_ms".to_owned(),
            breach: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        }
    }

    #[test]
    fn every_builtin_kind_carries_the_link_once_an_address_is_set() {
        let (alert, resolved) =
            crate::alerts::notify_facts::preview_sample(PreviewSample::Liveness);
        let mut facts = context_for(&alert, NotifyEvent::Fire, &resolved);
        let mut linked = facts.clone();
        with_links(&mut linked, &alert, Some(BASE));
        let url = linked.node_url.clone().expect("a node alert links");
        for kind in [
            ChannelKind::Webhook,
            ChannelKind::PagerDuty,
            ChannelKind::Jsm,
            ChannelKind::Email,
        ] {
            with_links(&mut facts, &alert, None);
            let plain = builtin_for_kind(kind, &alert, NotifyEvent::Fire, Some(&facts));
            assert_eq!(plain.link, None, "{kind:?}");
            assert!(!plain.payload.contains(BASE), "{kind:?}: {}", plain.payload);

            let with = builtin_for_kind(kind, &alert, NotifyEvent::Fire, Some(&linked));
            assert_eq!(with.link.as_deref(), Some(url.as_str()), "{kind:?}");
            assert!(with.payload.contains(&url), "{kind:?}: {}", with.payload);
        }
        // The webhook's alert JSON gains one key, at the top, and nothing else changes.
        let plain = builtin_for_kind(
            ChannelKind::Webhook,
            &alert,
            NotifyEvent::Fire,
            Some(&facts),
        );
        let with = builtin_for_kind(
            ChannelKind::Webhook,
            &alert,
            NotifyEvent::Fire,
            Some(&linked),
        );
        let mut a: serde_json::Value = serde_json::from_str(&plain.payload).unwrap();
        let b: serde_json::Value = serde_json::from_str(&with.payload).unwrap();
        assert_eq!(b["node_url"], url.as_str());
        a["node_url"] = serde_json::Value::from(url.as_str());
        assert_eq!(a, b);
    }

    #[test]
    fn pagerduty_shows_the_link_as_its_client_url_on_a_trigger_only() {
        let (alert, resolved) =
            crate::alerts::notify_facts::preview_sample(PreviewSample::Threshold);
        let mut facts = context_for(&alert, NotifyEvent::Fire, &resolved);
        with_links(&mut facts, &alert, Some(BASE));
        let n = builtin_for_kind(
            ChannelKind::PagerDuty,
            &alert,
            NotifyEvent::Fire,
            Some(&facts),
        );
        let trigger = pagerduty_body("key", "trigger", &n, true);
        assert_eq!(trigger["client"], "Yagra");
        assert_eq!(
            trigger["client_url"],
            facts.node_url.clone().unwrap().as_str()
        );
        let resolve = pagerduty_body("key", "resolve", &n, false);
        assert!(resolve.get("client_url").is_none());

        with_links(&mut facts, &alert, None);
        let n = builtin_for_kind(
            ChannelKind::PagerDuty,
            &alert,
            NotifyEvent::Fire,
            Some(&facts),
        );
        assert!(pagerduty_body("key", "trigger", &n, true)
            .get("client_url")
            .is_none());
    }

    /// A deployment whose only channel is a webhook reads no facts at all; once an address is
    /// set it still gets the link, built from the alert alone.
    #[tokio::test]
    async fn a_webhook_only_deployment_links_without_reading_any_facts() {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let n = Notifier::with_default(Some(Arc::new(Keep(kept.clone()))));
        let node = NodeId::new();

        n.handle(NotifyAction::Fire(node_alert(node))).await;
        let first = kept.lock().unwrap().pop().expect("delivered");
        assert_eq!(first.link, None);
        assert!(!first.payload.contains("node_url"), "{}", first.payload);

        n.set_webui_url(Some(BASE.to_owned()));
        n.handle(NotifyAction::Resolve(node_alert(node))).await;
        let mut other = node_alert(NodeId::new());
        other.check = yagra_alert::rules::check_id(node, "icmp_loss_pct");
        let other_node = other.node().unwrap();
        n.handle(NotifyAction::Fire(other)).await;
        let linked = kept.lock().unwrap().pop().expect("delivered");
        let want = format!("{BASE}/nodes/{}", other_node.as_uuid());
        assert_eq!(linked.link.as_deref(), Some(want.as_str()));
        let body: serde_json::Value = serde_json::from_str(&linked.payload).unwrap();
        assert_eq!(body["node_url"], want.as_str());
    }
}
