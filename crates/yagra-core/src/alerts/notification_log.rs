// SPDX-License-Identifier: AGPL-3.0-only
//! The notification delivery log (ADR-195): one row per delivery, saying whether it arrived and,
//! when it did not, on whose side it failed.
//!
//! Before this nothing about an individual delivery was kept. Two Prometheus series counted
//! outcomes per channel, and the reason a page failed was matched as `Err(_)` and dropped inside
//! the dispatcher's retry loop - so an operator whose JSM never paged could not tell a wrong key
//! from a Yagra fault from a network that ate the request.
//!
//! Three parts, kept apart so the notifier never waits on PostgreSQL:
//! - [`DeliveryLog`], the sender the notifier holds. Recording is a `try_send`: a full queue drops
//!   the row and counts it, because a page must never wait on its own audit trail (ADR-104).
//! - [`start`], the writer task that drains that queue in batches through `batch_writer::run`.
//! - [`DeliveryLogRepo`], the table: the batch insert, the page read, the retention prune.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yagra_alert::{Attempt, DeliveryFailure, FailureSide};
use yagra_common::{NotifyEvent, Severity};

use crate::alerts::notifications::ChannelKind;
use crate::runtime::keyset_sort::{check_cursor, PageOrder};

// The three enums below derive `ToSchema`, so their doc comments are published to API clients.
// Each is both a column value and a JSON tag; `token_enum!` gives them one token list, and
// `tokens_and_serde_agree` pins that list to serde's spelling.

/// What a delivery was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryEvent {
    /// An alert fired.
    Fire,
    /// An alert recovered; for PagerDuty and JSM this closes the incident.
    Resolve,
    /// An alert was rolled up under an upstream root cause; its incident is closed.
    Suppress,
    /// More down nodes were grouped into an outage that already paged; added to its incident.
    Update,
    /// A test notification sent from the channel list.
    Test,
    /// The close that follows a PagerDuty or JSM test notification.
    TestClose,
    /// Written by a newer core with a kind this one does not know.
    Unknown,
}

yagra_base::stored_enum::token_enum!(DeliveryEvent, Unknown, "notification_deliveries.event", [
    Fire => "fire",
    Resolve => "resolve",
    Suppress => "suppress",
    Update => "update",
    Test => "test",
    TestClose => "test_close",
    Unknown => "unknown",
]);

impl From<NotifyEvent> for DeliveryEvent {
    fn from(e: NotifyEvent) -> Self {
        match e {
            NotifyEvent::Fire => Self::Fire,
            NotifyEvent::Resolve => Self::Resolve,
            NotifyEvent::Suppress => Self::Suppress,
            NotifyEvent::Update => Self::Update,
        }
    }
}

/// Whether a delivery arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryResult {
    /// The receiving service accepted it, possibly after retries.
    Delivered,
    /// It did not arrive, and is not being sent again.
    Failed,
    /// It has not arrived yet, and will be sent again.
    Retrying,
    /// It did not arrive, and is no longer owed: its alert closed, changed severity or was rolled
    /// into an outage, a newer notification took its place, or its channel was deleted.
    Withdrawn,
    /// Written by a newer core with a result this one does not know.
    Unknown,
}

yagra_base::stored_enum::token_enum!(DeliveryResult, Unknown, "notification_deliveries.result", [
    Delivered => "delivered",
    Failed => "failed",
    Retrying => "retrying",
    Withdrawn => "withdrawn",
    Unknown => "unknown",
]);

/// Where a failed delivery failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliverySide {
    /// Stopped inside Yagra before anything was sent: the target address was refused, or the
    /// request or the message could not be built.
    Yagra,
    /// Sent, but nothing answered: a timeout, a refused connection, DNS, TLS.
    Network,
    /// The receiving service answered and refused: an HTTP status outside 2xx, or an SMTP reply
    /// code. `status` and usually `response` say why.
    Remote,
    /// Written by a newer core with a side this one does not know. `serde(other)` because the
    /// side is also read back through serde inside `attempt_log` (JSONB): without it, one
    /// unfamiliar side would empty that row's whole attempt log.
    #[serde(other)]
    Unknown,
}

yagra_base::stored_enum::token_enum!(DeliverySide, Unknown, "notification_deliveries.side", [
    Yagra => "yagra",
    Network => "network",
    Remote => "remote",
    Unknown => "unknown",
]);

impl From<FailureSide> for DeliverySide {
    fn from(s: FailureSide) -> Self {
        match s {
            FailureSide::Yagra => Self::Yagra,
            FailureSide::Network => Self::Network,
            FailureSide::Remote => Self::Remote,
        }
    }
}

/// Why a delivery went to the channel it went to (ADR-269 decision 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryRoute {
    /// The routing rule that decided sent it here: the first matching rule open at the time. A
    /// fire held until a rule opened and sent then is this too.
    Rule,
    /// No rule decided, so the catch-all's channels took it.
    CatchAll,
    /// A rule wanted it held, the held store could not take it, and it went to every matching
    /// rule's channels at once rather than being lost.
    HoldFailed,
    /// A resolve or roll-up, sent to the channels of every rule that matches the alert now.
    ClosingRule,
    /// Sent because this channel holds the alert's incident: a resolve or roll-up when no rule
    /// matches any more, and every update (ADR-270), which goes only where the fire went.
    OpenIncident,
    /// The environment default route (`YAGRA_WEBHOOK_URL` / `YAGRA_SMTP_*`), which hears every
    /// alert whatever the rules say.
    DefaultRoute,
    /// A test notification sent from the channel list.
    Test,
    /// Written by a newer core with a reason this one does not know.
    Unknown,
}

yagra_base::stored_enum::token_enum!(DeliveryRoute, Unknown, "notification_deliveries.route", [
    Rule => "rule",
    CatchAll => "catch_all",
    HoldFailed => "hold_failed",
    ClosingRule => "closing_rule",
    OpenIncident => "open_incident",
    DefaultRoute => "default_route",
    Test => "test",
    Unknown => "unknown",
]);

/// A routing rule behind a delivery, with its name when the delivery was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DeliveryRule {
    pub id: Uuid,
    /// The rule's name at delivery time; it may since have been renamed or deleted.
    pub name: String,
}

/// One delivery, as the notifier hands it over. Not the API shape: see [`DeliveryRow`].
#[derive(Debug, Clone)]
pub(crate) struct DeliveryRecord {
    pub at: DateTime<Utc>,
    /// `None` for the environment default route (`YAGRA_WEBHOOK_URL` / `YAGRA_SMTP_*`).
    pub channel_id: Option<Uuid>,
    /// The channel's kind when the delivery was made, kept because the channel may be deleted.
    pub channel_kind: Option<ChannelKind>,
    /// The channel's name when the delivery was made; `None` for the default route.
    pub channel_name: Option<String>,
    /// Where it was sent, secrets left out (`notifications::ChannelConfig::destination`).
    pub destination: Option<String>,
    /// Why it was sent to this channel.
    pub route: DeliveryRoute,
    /// The routing rules behind `route`; empty for the catch-all, the default route and a test.
    pub route_rules: Vec<DeliveryRule>,
    pub event: DeliveryEvent,
    /// The alert's subject as its stable text (a node UUID, `pool:<name>`, ...).
    pub subject: String,
    /// The check the alert is about (ADR-270); `None` for a test notification.
    pub check_id: Option<Uuid>,
    /// The node, when the subject is one.
    pub node_id: Option<Uuid>,
    /// The subject's display name, when the notifier had resolved it.
    pub subject_name: Option<String>,
    pub severity: Option<Severity>,
    pub delivered: bool,
    /// The waiting notification this delivery left behind (ADR-295), when it is to be sent again.
    /// That is what updates this row later.
    pub retry_id: Option<Uuid>,
    /// Whether that waiting notification is known to be kept. `false` beside a `retry_id` means the
    /// store did not answer in time: the row reads as failed until the next attempt updates it.
    pub kept: bool,
    /// Wall time for the whole delivery, retries and backoff included.
    pub duration: Duration,
    /// Every call made to the channel, oldest first.
    pub attempts: Vec<Attempt>,
}

/// One call to the channel inside a delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DeliveryAttempt {
    /// When it was made (RFC 3339). Absent for the attempts that directly followed the first one,
    /// and on rows written before it was kept.
    #[serde(default)]
    pub at: Option<String>,
    /// How long the channel took to answer, in milliseconds.
    pub duration_ms: i64,
    /// Where it failed; absent when this attempt succeeded.
    pub side: Option<DeliverySide>,
    /// The status the receiving service answered with, when it answered.
    pub status: Option<i32>,
    /// Why it failed, in one line.
    pub error: Option<String>,
}

/// One row of the delivery log (API shape).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct DeliveryRow {
    /// Row id; the second half of the paging cursor.
    pub id: i64,
    /// When the delivery started (RFC 3339). The first half of the paging cursor.
    pub at: String,
    /// The channel, or absent for the environment default route.
    pub channel_id: Option<Uuid>,
    /// The channel's current name, or its name at delivery time once the channel is deleted;
    /// absent for the default route.
    pub channel_name: Option<String>,
    /// The channel's kind when the delivery was made; for the default route, which of its two
    /// kinds (webhook or email) it was.
    pub channel_kind: Option<ChannelKind>,
    /// Where it was sent: scheme and host (for PagerDuty and JSM also the path, token-like parts
    /// replaced), or an email's recipients. Never a key. Absent on rows written before it was kept.
    pub destination: Option<String>,
    /// Why it was sent to this channel. Absent on rows written before it was kept.
    pub route: Option<DeliveryRoute>,
    /// The routing rules behind `route`, with their names at delivery time.
    pub route_rules: Vec<DeliveryRule>,
    pub event: DeliveryEvent,
    pub result: DeliveryResult,
    /// Where it last failed; absent for a delivered row.
    pub side: Option<DeliverySide>,
    /// The status of the last failed attempt, when the receiving service answered.
    pub status: Option<i32>,
    /// How many calls were made to the channel, the later ones included.
    pub attempts: i32,
    /// Wall time for the whole delivery, retries and backoff included, in milliseconds. A call made
    /// later adds its own time, not the wait before it.
    pub duration_ms: i64,
    /// The alert's subject as stored: a node UUID, `pool:<name>`, `meraki_org:<id>`, or `test`.
    pub subject: String,
    /// The check the alert was about (ADR-270); absent for a test and on rows written before it
    /// was kept.
    pub check_id: Option<Uuid>,
    /// The node the alert was about, when it was about one.
    pub node_id: Option<Uuid>,
    /// The subject's display name, when it was known at delivery time.
    pub subject_name: Option<String>,
    pub severity: Option<Severity>,
    /// Why the last attempt failed. Never contains the channel's URL or key.
    pub error: Option<String>,
    /// The start of what the receiving service answered (at most 512 characters), with the
    /// channel's URL, host and key replaced by `<redacted>`.
    pub response: Option<String>,
    /// The calls made to the channel, oldest first; at most the latest 20.
    pub attempt_log: Vec<DeliveryAttempt>,
}

/// Default / maximum page sizes.
pub const DEFAULT_LIMIT: i64 = 100;
pub const MAX_LIMIT: i64 = 500;

/// A column of the delivery log a page can be ordered by, time aside (ADR-228 Inc.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliverySort {
    Channel,
    Route,
    Subject,
    Event,
    Result,
    Side,
    Status,
    Attempts,
    Duration,
}

yagra_base::stored_enum::token_enum!(DeliverySort, [
    Channel => "channel",
    Route => "route",
    Subject => "subject",
    Event => "event",
    Result => "result",
    Side => "side",
    Status => "status",
    Attempts => "attempts",
    Duration => "duration",
]);

/// A validated page query. Built at the API edge by `api::notifications::delivery_page`.
#[derive(Debug, Default, Clone)]
pub struct DeliveryFilter {
    /// Keyset cursor: rows strictly before this `(at, id)`.
    pub before: Option<(DateTime<Utc>, i64)>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// Only these channels. Empty with `default_route` false means every channel.
    pub channels: Vec<Uuid>,
    /// Include the environment default route in a channel filter.
    pub default_route: bool,
    pub results: Vec<DeliveryResult>,
    pub sides: Vec<DeliverySide>,
    pub events: Vec<DeliveryEvent>,
    /// Only deliveries about this subject, as stored (a node's UUID) - with `check_id`, the
    /// deliveries of one alert, which is how History shows them (ADR-270).
    pub subject: Option<String>,
    /// Only deliveries about this check.
    pub check_id: Option<Uuid>,
    /// The order of the page. The cursor is read in the same order.
    pub order: PageOrder<DeliverySort>,
    /// Rows per page; clamped to `1..=MAX_LIMIT` by [`DeliveryLogRepo::list`].
    pub limit: i64,
}

/// The `WHERE` of a page. Every clause is always present with a `NULL` bind meaning "no filter",
/// the rule `audit.rs` states: a clause appended only when set is a branch that can be forgotten,
/// and forgetting one here fails open.
///
/// `$5`/`$6` are one filter: a channel set and whether the default route (no channel id) is in
/// it. `$5` is bound non-NULL whenever either half is set, so "default route only" is an empty
/// array plus `true`.
const DELIVERY_FILTER_WHERE: &str = "($1::timestamptz IS NULL OR (d.at, d.id) < ($1, $2::bigint)) \
     AND ($3::timestamptz IS NULL OR d.at >= $3) \
     AND ($4::timestamptz IS NULL OR d.at <= $4) \
     AND ($5::uuid[] IS NULL OR d.channel_id = ANY($5) OR ($6::boolean AND d.channel_id IS NULL)) \
     AND ($7::text[] IS NULL OR d.result = ANY($7)) \
     AND ($8::text[] IS NULL OR d.side = ANY($8)) \
     AND ($9::text[] IS NULL OR d.event = ANY($9)) \
     AND ($10::text IS NULL OR d.subject = $10) \
     AND ($11::uuid IS NULL OR d.check_id = $11)";

const DELIVERY_COLUMNS: &str =
    "d.id, d.at, d.channel_id, COALESCE(c.name, d.channel_name) AS channel_name, \
     d.channel_kind, d.destination, d.route, d.route_rules, d.event, \
     d.result, d.side, d.status, d.attempts, d.duration_ms, d.subject, d.node_id, \
     d.subject_name, d.severity, d.error, d.response, d.attempt_log, d.check_id";

const DELIVERY_FROM: &str = "notification_deliveries d \
     LEFT JOIN notification_channels c ON c.id = d.channel_id";

fn list_sql() -> String {
    format!(
        "SELECT {DELIVERY_COLUMNS} FROM {DELIVERY_FROM} \
         WHERE {DELIVERY_FILTER_WHERE} \
         ORDER BY d.at DESC, d.id DESC LIMIT $12"
    )
}

/// The statement behind a page in any other order: `$13` is the last row already held.
///
/// Each key is what the column draws. A row sent through several rules sorts by the first it lists,
/// and a node by its name now, falling back to the name kept with the delivery once it is deleted.
fn sorted_sql(order: PageOrder<DeliverySort>) -> String {
    use crate::runtime::keyset_sort::{rank, text, PageParts};
    let with_nodes = format!("{DELIVERY_FROM} LEFT JOIN nodes n ON n.id = d.node_id");
    let parts = |from| PageParts {
        columns: DELIVERY_COLUMNS,
        from,
        filters: DELIVERY_FILTER_WHERE,
        at: "d.at",
        id: "d.id",
        id_type: "bigint",
        limit: 12,
    };
    let (column, dir) = match order {
        PageOrder::Newest => return list_sql(),
        PageOrder::Oldest => return parts(DELIVERY_FROM).oldest(),
        PageOrder::By(column, dir) => (column, dir),
    };
    let key = match column {
        DeliverySort::Channel => text("COALESCE(c.name, d.channel_name)"),
        DeliverySort::Route => text("COALESCE(d.route_rules->0->>'name', d.route)"),
        DeliverySort::Subject => {
            let key = text("COALESCE(n.name, d.subject_name, d.subject)");
            return parts(&with_nodes).by(&key, dir);
        }
        DeliverySort::Event => rank("d.event", DeliveryEvent::TOKENS),
        DeliverySort::Result => rank("d.result", DeliveryResult::TOKENS),
        DeliverySort::Side => rank("d.side", DeliverySide::TOKENS),
        DeliverySort::Status => "d.status".to_owned(),
        DeliverySort::Attempts => "d.attempts".to_owned(),
        DeliverySort::Duration => "d.duration_ms".to_owned(),
    };
    parts(DELIVERY_FROM).by(&key, dir)
}

/// Bind `$1..=$11` of [`DELIVERY_FILTER_WHERE`], in the one order that matches it.
fn bind_filter<'q>(
    q: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    f: &'q DeliveryFilter,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    fn tokens<T: Copy>(set: &[T], token: impl Fn(T) -> &'static str) -> Option<Vec<&'static str>> {
        (!set.is_empty()).then(|| set.iter().map(|v| token(*v)).collect())
    }
    let channels = (!f.channels.is_empty() || f.default_route).then(|| f.channels.clone());
    // `$1`/`$2` are the newest-first cursor; any other order continues from `$13` instead.
    let newest = f.before.filter(|_| f.order.is_newest());
    q.bind(newest.map(|(at, _)| at))
        .bind(newest.map(|(_, id)| id))
        .bind(f.since)
        .bind(f.until)
        .bind(channels)
        .bind(f.default_route)
        .bind(tokens(&f.results, DeliveryResult::as_str))
        .bind(tokens(&f.sides, DeliverySide::as_str))
        .bind(tokens(&f.events, DeliveryEvent::as_str))
        .bind(f.subject.clone())
        .bind(f.check_id)
}

/// The columns derived from a record's attempts: the side, status, error and response of the
/// failure that decided it. `None`s for a delivered record - an earlier failed attempt stays in
/// the attempt log, but the row as a whole did not fail.
fn failure_columns(r: &DeliveryRecord) -> FailureColumns {
    if r.delivered {
        return failure_of(None);
    }
    failure_of(r.attempts.iter().rev().find_map(|a| a.failure.as_ref()))
}

/// The `side`, `status`, `error` and `response` columns.
pub(crate) type FailureColumns = (
    Option<&'static str>,
    Option<i32>,
    Option<String>,
    Option<String>,
);

/// One failure as the columns that describe it.
pub(crate) fn failure_of(failure: Option<&DeliveryFailure>) -> FailureColumns {
    match failure {
        Some(f) => (
            Some(DeliverySide::from(f.side).as_str()),
            f.status.map(i32::from),
            Some(f.message.clone()),
            f.response.clone(),
        ),
        None => (None, None, None, None),
    }
}

pub(crate) fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// One call to the channel as the log keeps it.
pub(crate) fn attempt_entry(a: &Attempt, at: Option<DateTime<Utc>>) -> DeliveryAttempt {
    DeliveryAttempt {
        at: at.map(|t| t.to_rfc3339()),
        duration_ms: millis(a.duration),
        side: a.failure.as_ref().map(|f| f.side.into()),
        status: a.failure.as_ref().and_then(|f| f.status.map(i32::from)),
        error: a.failure.as_ref().map(|f| f.message.clone()),
    }
}

/// A delivery's calls, the first with the time the delivery started. The ones after it followed
/// within seconds and were not timed on the clock.
fn attempt_log(started: DateTime<Utc>, attempts: &[Attempt]) -> Vec<DeliveryAttempt> {
    attempts
        .iter()
        .enumerate()
        .map(|(i, a)| attempt_entry(a, (i == 0).then_some(started)))
        .collect()
}

/// PostgreSQL-backed delivery log.
pub struct DeliveryLogRepo {
    pool: PgPool,
}

impl DeliveryLogRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Insert a batch. 22 columns ×[`WRITE_BATCH_MAX`] stays far under PostgreSQL's
    /// 65,535-parameter ceiling.
    pub(crate) async fn insert(&self, records: &[DeliveryRecord]) -> anyhow::Result<u64> {
        if records.is_empty() {
            return Ok(0);
        }
        let mut qb = sqlx::QueryBuilder::new(
            "INSERT INTO notification_deliveries \
             (at, channel_id, channel_kind, channel_name, destination, route, route_rules, \
              event, result, side, status, attempts, duration_ms, \
              subject, node_id, subject_name, severity, error, response, attempt_log, \
              check_id, retry_id) ",
        );
        qb.push_values(records, |mut b, r| {
            let (side, status, error, response) = failure_columns(r);
            let result = if r.delivered {
                DeliveryResult::Delivered
            } else if r.kept {
                DeliveryResult::Retrying
            } else {
                DeliveryResult::Failed
            };
            let log = serde_json::to_value(attempt_log(r.at, &r.attempts))
                .unwrap_or_else(|_| serde_json::Value::Array(Vec::new()));
            let rules = serde_json::to_value(&r.route_rules)
                .unwrap_or_else(|_| serde_json::Value::Array(Vec::new()));
            b.push_bind(r.at)
                .push_bind(r.channel_id)
                .push_bind(r.channel_kind.map(ChannelKind::as_str))
                .push_bind(r.channel_name.clone())
                .push_bind(r.destination.clone())
                .push_bind(r.route.as_str())
                .push_bind(rules)
                .push_bind(r.event.as_str())
                .push_bind(result.as_str())
                .push_bind(side)
                .push_bind(status)
                .push_bind(i32::try_from(r.attempts.len()).unwrap_or(i32::MAX))
                .push_bind(millis(r.duration))
                .push_bind(r.subject.clone())
                .push_bind(r.node_id)
                .push_bind(r.subject_name.clone())
                .push_bind(r.severity.map(|s| s.as_str()))
                .push_bind(error)
                .push_bind(response)
                .push_bind(log)
                .push_bind(r.check_id)
                .push_bind(r.retry_id);
        });
        let res = qb.build().execute(&self.pool).await?;
        Ok(res.rows_affected())
    }

    /// One page matching `filter`, newest first unless `filter.order` says otherwise.
    pub async fn list(&self, filter: &DeliveryFilter) -> anyhow::Result<Vec<DeliveryRow>> {
        let limit = filter.limit.clamp(1, MAX_LIMIT);
        let sql = sorted_sql(filter.order);
        let mut query = bind_filter(sqlx::query(&sql), filter).bind(limit);
        let last = filter.before.map(|(_, id)| id);
        if !filter.order.is_newest() {
            query = query.bind(last);
        }
        let rows = query.fetch_all(&self.pool).await?;
        if rows.is_empty() && !filter.order.is_newest() {
            check_cursor(&self.pool, "notification_deliveries", last).await?;
        }
        rows.into_iter().map(|row| read_row(&row)).collect()
    }

    /// Delete rows older than the retention window (`retention::Subject::NotificationDeliveries`).
    pub async fn prune_old(&self, older_than_secs: i64) -> anyhow::Result<u64> {
        let res = sqlx::query(
            "DELETE FROM notification_deliveries \
             WHERE at < now() - ($1::double precision * interval '1 second')",
        )
        .bind(older_than_secs as f64)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }
}

fn read_row(row: &sqlx::postgres::PgRow) -> anyhow::Result<DeliveryRow> {
    let at: DateTime<Utc> = row.try_get("at")?;
    let kind: Option<String> = row.try_get("channel_kind")?;
    let side: Option<String> = row.try_get("side")?;
    let severity: Option<String> = row.try_get("severity")?;
    let log: serde_json::Value = row.try_get("attempt_log")?;
    let route: Option<String> = row.try_get("route")?;
    let rules: serde_json::Value = row.try_get("route_rules")?;
    Ok(DeliveryRow {
        id: row.try_get("id")?,
        at: at.to_rfc3339(),
        channel_id: row.try_get("channel_id")?,
        channel_name: row.try_get("channel_name")?,
        channel_kind: kind.as_deref().and_then(ChannelKind::from_token),
        destination: row.try_get("destination")?,
        route: route.as_deref().map(DeliveryRoute::from_stored),
        // A list this core cannot read shows as empty rather than failing the page.
        route_rules: serde_json::from_value(rules).unwrap_or_default(),
        event: DeliveryEvent::from_stored(&row.try_get::<String, _>("event")?),
        result: DeliveryResult::from_stored(&row.try_get::<String, _>("result")?),
        side: side.as_deref().map(DeliverySide::from_stored),
        status: row.try_get("status")?,
        attempts: row.try_get("attempts")?,
        duration_ms: row.try_get("duration_ms")?,
        subject: row.try_get("subject")?,
        check_id: row.try_get("check_id")?,
        node_id: row.try_get("node_id")?,
        subject_name: row.try_get("subject_name")?,
        severity: severity
            .as_deref()
            .and_then(|s| Severity::ALL.into_iter().find(|v| v.as_str() == s)),
        error: row.try_get("error")?,
        response: row.try_get("response")?,
        // A log this core cannot read (a newer shape) shows as empty rather than failing the page.
        attempt_log: serde_json::from_value(log).unwrap_or_default(),
    })
}

/// How many records may wait for the writer. A notification storm that outruns PostgreSQL loses
/// log rows past this, never notifications (ADR-195 decision 5).
pub(crate) const CHANNEL_CAP: usize = 4096;
/// Rows per insert.
pub(crate) const WRITE_BATCH_MAX: usize = 256;

/// Counter for a record that could not be queued - the log is missing a row the notifier made.
const M_DROPPED: &str = "yagra_notification_delivery_log_dropped_total";
/// Counter for a batch PostgreSQL refused - the log is missing that many rows.
const M_WRITE_FAILED: &str = "yagra_notification_delivery_log_write_failures_total";

/// The notifier's handle on the log. Cheap to clone; never waits.
#[derive(Clone)]
pub struct DeliveryLog {
    tx: tokio::sync::mpsc::Sender<DeliveryRecord>,
}

impl DeliveryLog {
    /// Queue one record. A full or closed queue drops it and counts it: the notifier calls this
    /// right after a delivery, and waiting here would put PostgreSQL in front of the next page.
    pub(crate) fn record(&self, r: DeliveryRecord) {
        if self.tx.try_send(r).is_err() {
            metrics::counter!(M_DROPPED).increment(1);
        }
    }

    /// A log whose records land in the returned receiver, for tests.
    #[cfg(test)]
    pub(crate) fn for_test() -> (Self, tokio::sync::mpsc::Receiver<DeliveryRecord>) {
        let (tx, rx) = tokio::sync::mpsc::channel(CHANNEL_CAP);
        (Self { tx }, rx)
    }
}

/// Start the writer and return the handle the notifier records through.
///
/// **Safe on every core**: it writes only what this core's own notifier delivers, and a standby
/// core delivers nothing, so its writer idles on an empty queue. On shutdown it writes what is
/// queued before returning (`batch_writer::run`).
pub(crate) fn start(repo: Arc<DeliveryLogRepo>, shutdown: &CancellationToken) -> DeliveryLog {
    let (tx, rx) = tokio::sync::mpsc::channel(CHANNEL_CAP);
    tokio::spawn(crate::tsdb::batch_writer::run(
        rx,
        WRITE_BATCH_MAX,
        crate::tsdb::batch_writer::FlushPolicy::EveryDrain,
        "notification_deliveries",
        shutdown.clone(),
        move |buf: &mut Vec<DeliveryRecord>| -> futures::future::BoxFuture<'_, ()> {
            let repo = repo.clone();
            Box::pin(async move {
                if let Err(e) = repo.insert(buf).await {
                    metrics::counter!(M_WRITE_FAILED).increment(buf.len() as u64);
                    tracing::warn!(error = %e, rows = buf.len(), "writing the notification delivery log failed");
                }
                buf.clear();
            })
        },
    ));
    DeliveryLog { tx }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(ms: u64, failure: Option<DeliveryFailure>) -> Attempt {
        Attempt {
            duration: Duration::from_millis(ms),
            failure,
        }
    }

    fn record(delivered: bool, attempts: Vec<Attempt>) -> DeliveryRecord {
        DeliveryRecord {
            at: Utc::now(),
            channel_id: Some(Uuid::from_u128(7)),
            channel_kind: Some(ChannelKind::Jsm),
            channel_name: Some("JSM night".to_owned()),
            destination: Some("https://api.atlassian.com/jsm/ops/integration/v2".to_owned()),
            route: DeliveryRoute::Rule,
            route_rules: vec![DeliveryRule {
                id: Uuid::from_u128(3),
                name: "Night".to_owned(),
            }],
            event: DeliveryEvent::Fire,
            subject: Uuid::from_u128(9).to_string(),
            check_id: Some(Uuid::from_u128(11)),
            node_id: Some(Uuid::from_u128(9)),
            subject_name: Some("sw-01".to_owned()),
            severity: Some(Severity::Critical),
            delivered,
            retry_id: None,
            kept: false,
            duration: Duration::from_millis(1600),
            attempts,
        }
    }

    #[test]
    fn tokens_and_serde_agree() {
        for v in DeliveryEvent::ALL {
            assert_eq!(serde_json::to_value(v).unwrap(), v.as_str(), "{v:?}");
        }
        for v in DeliveryResult::ALL {
            assert_eq!(serde_json::to_value(v).unwrap(), v.as_str(), "{v:?}");
        }
        for v in DeliverySide::ALL {
            assert_eq!(serde_json::to_value(v).unwrap(), v.as_str(), "{v:?}");
        }
        for v in DeliveryRoute::ALL {
            assert_eq!(serde_json::to_value(v).unwrap(), v.as_str(), "{v:?}");
        }
    }

    /// A side written by a newer core reads as `Unknown` instead of failing the attempt log.
    #[test]
    fn an_unfamiliar_side_reads_as_unknown() {
        let side: DeliverySide = serde_json::from_value(serde_json::json!("printer")).unwrap();
        assert_eq!(side, DeliverySide::Unknown);
    }

    /// A failed row carries the failure that decided it: the last one.
    #[test]
    fn a_failed_row_says_where_the_last_attempt_failed() {
        let r = record(
            false,
            vec![
                attempt(10_000, Some(DeliveryFailure::network("timed out"))),
                attempt(
                    80,
                    Some(DeliveryFailure::remote(
                        Some(401),
                        "unexpected status 401 Unauthorized",
                        Some("{\"message\":\"Key format is not valid\"}".to_owned()),
                    )),
                ),
            ],
        );
        let (side, status, error, response) = failure_columns(&r);
        assert_eq!(side, Some("remote"));
        assert_eq!(status, Some(401));
        assert_eq!(error.as_deref(), Some("unexpected status 401 Unauthorized"));
        assert!(response.unwrap().contains("Key format"));
        let log = attempt_log(r.at, &r.attempts);
        assert_eq!(log[0].side, Some(DeliverySide::Network));
        assert_eq!(log[0].duration_ms, 10_000);
        assert_eq!(log[1].status, Some(401));
    }

    /// Delivered after a retry: the row did not fail, so it names no side - but the earlier
    /// failure stays in the attempt log, which is where a flaky endpoint shows.
    #[test]
    fn a_delivered_row_keeps_its_earlier_failures_only_in_the_attempt_log() {
        let r = record(
            true,
            vec![
                attempt(
                    5,
                    Some(DeliveryFailure::remote(
                        Some(503),
                        "unexpected status 503",
                        None,
                    )),
                ),
                attempt(40, None),
            ],
        );
        assert_eq!(failure_columns(&r), (None, None, None, None));
        let log = attempt_log(r.at, &r.attempts);
        assert_eq!(log[0].status, Some(503));
        assert_eq!(log[1].side, None);
    }

    #[test]
    fn a_full_queue_drops_rather_than_waits() {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let log = DeliveryLog { tx };
        log.record(record(true, Vec::new()));
        // The second does not fit; `record` must return rather than block.
        log.record(record(true, Vec::new()));
    }

    use yagra_base::pgtest;

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn rows_round_trip_and_page_newest_first(pool: PgPool) {
        let repo = DeliveryLogRepo::new(pool.clone());
        // A minute back: the rows are stamped with this process's clock and pruned against the
        // database's `now()`, and the two can disagree by seconds, which left the newest row
        // "not yet older than now" and the prune below one short.
        let base = Utc::now() - chrono::Duration::seconds(60);
        let mut records = Vec::new();
        for i in 0..5_i64 {
            let mut r = record(
                i % 2 == 0,
                vec![attempt(
                    20,
                    (i % 2 == 1)
                        .then(|| DeliveryFailure::remote(Some(401), "unexpected status 401", None)),
                )],
            );
            r.at = base - chrono::Duration::seconds(i);
            records.push(r);
        }
        // One default-route row, to filter on.
        let mut dflt = record(true, vec![attempt(5, None)]);
        dflt.channel_id = None;
        dflt.channel_kind = None;
        dflt.channel_name = None;
        dflt.route = DeliveryRoute::DefaultRoute;
        dflt.route_rules = Vec::new();
        dflt.at = base - chrono::Duration::seconds(10);
        // About another alert of the same node (ADR-270), so the per-alert filter has one to
        // leave out.
        dflt.check_id = Some(Uuid::from_u128(12));
        records.push(dflt);
        assert_eq!(repo.insert(&records).await.unwrap(), 6);
        assert_eq!(pgtest::rows(&pool, "notification_deliveries").await, 6);

        let all = repo
            .list(&DeliveryFilter {
                limit: 100,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(all.len(), 6);
        assert!(all.windows(2).all(|w| w[0].at >= w[1].at), "newest first");
        // No such channel row exists - the deleted-channel case - so the name is the one kept
        // when the delivery was made, and where it went and why are read back as written.
        assert_eq!(all[0].channel_name.as_deref(), Some("JSM night"));
        assert_eq!(all[0].channel_kind, Some(ChannelKind::Jsm));
        assert_eq!(
            all[0].destination.as_deref(),
            Some("https://api.atlassian.com/jsm/ops/integration/v2")
        );
        assert_eq!(all[0].route, Some(DeliveryRoute::Rule));
        assert_eq!(all[0].route_rules.len(), 1);
        assert_eq!(all[0].route_rules[0].name, "Night");

        let failed = repo
            .list(&DeliveryFilter {
                results: vec![DeliveryResult::Failed],
                sides: vec![DeliverySide::Remote],
                limit: 100,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(failed.len(), 2);
        assert!(failed.iter().all(|r| r.status == Some(401)));

        let only_default = repo
            .list(&DeliveryFilter {
                default_route: true,
                limit: 100,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(only_default.len(), 1);
        assert_eq!(only_default[0].channel_id, None);
        assert_eq!(only_default[0].channel_name, None);
        assert_eq!(only_default[0].route, Some(DeliveryRoute::DefaultRoute));
        assert!(only_default[0].route_rules.is_empty());

        // One alert's deliveries: its subject and its check (ADR-270), what History reads.
        let one_alert = repo
            .list(&DeliveryFilter {
                subject: Some(Uuid::from_u128(9).to_string()),
                check_id: Some(Uuid::from_u128(11)),
                limit: 100,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(one_alert.len(), 5);
        assert!(one_alert
            .iter()
            .all(|r| r.check_id == Some(Uuid::from_u128(11))));
        let other_subject = repo
            .list(&DeliveryFilter {
                subject: Some(Uuid::from_u128(10).to_string()),
                limit: 100,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap();
        assert!(other_subject.is_empty());

        // The cursor resumes strictly after the last row of a page.
        let page1 = repo
            .list(&DeliveryFilter {
                limit: 2,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap();
        let last = page1.last().unwrap();
        let cursor = (
            DateTime::parse_from_rfc3339(&last.at)
                .unwrap()
                .with_timezone(&Utc),
            last.id,
        );
        let page2 = repo
            .list(&DeliveryFilter {
                before: Some(cursor),
                limit: 100,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(page2.len(), 4);
        assert!(page2.iter().all(|r| !page1.iter().any(|p| p.id == r.id)));

        // Every order, both ways, one row at a time: the same rows as one long page. Several rows
        // tie on most columns, and some have no value at all.
        use crate::runtime::keyset_sort::SortDir;
        let mut orders = vec![PageOrder::Oldest];
        for &key in DeliverySort::ALL {
            orders.extend([
                PageOrder::By(key, SortDir::Asc),
                PageOrder::By(key, SortDir::Desc),
            ]);
        }
        for order in orders {
            let ask = |before, limit| DeliveryFilter {
                order,
                before,
                limit,
                ..DeliveryFilter::default()
            };
            let whole: Vec<i64> = repo
                .list(&ask(None, 100))
                .await
                .unwrap()
                .iter()
                .map(|r| r.id)
                .collect();
            assert_eq!(whole.len(), 6, "{order:?}");
            let mut walked = Vec::new();
            let mut at = None;
            while let Some(r) = repo.list(&ask(at, 1)).await.unwrap().pop() {
                at = Some((
                    DateTime::parse_from_rfc3339(&r.at)
                        .unwrap()
                        .with_timezone(&Utc),
                    r.id,
                ));
                walked.push(r.id);
                assert!(walked.len() <= 6, "{order:?} repeats rows");
            }
            assert_eq!(walked, whole, "{order:?}");
        }

        // Nothing is older than a day, so a day's window deletes nothing; zero deletes everything.
        assert_eq!(repo.prune_old(86_400).await.unwrap(), 0);
        assert_eq!(repo.prune_old(0).await.unwrap(), 6);
    }
}
