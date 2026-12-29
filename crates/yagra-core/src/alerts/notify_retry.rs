// SPDX-License-Identifier: AGPL-3.0-only
//! Notifications that did not arrive, sent again until they do or are no longer owed (ADR-295).
//!
//! [`super::Notifier`] tries a notification up to three times in about two seconds. One that still
//! failed, for a reason that may pass, is kept here: a row in PostgreSQL, so a restart does not
//! lose it. The leader's [`run_retry_loop`] sends it again.
//!
//! What keeps a page from arriving late or out of order:
//! - **A fire is sent only while its alert is open**, asked under the channel's own lock right
//!   before the request ([`still_owed`]).
//! - **A resolve withdraws the waiting fires first**, then goes out as always. The two take the
//!   same lock, so the fire either went out before it or never goes out.
//! - **A waiting resolve is dropped once its alert is open again**, or it would close an incident
//!   that is open.
//!
//! What keeps an outage of the receiving service from spreading: nothing here is awaited by the
//! delivery worker, no lock is held between attempts, and a failing target gets one probe a round.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;
use yagra_alert::{Alert, Attempt, DispatchOutcome, DispatchReport, Redelivered, Retry, Subject};
use yagra_common::{CheckId, NodeId, Severity};

use crate::alerts::delivery_hours::HeldEvent;
use crate::alerts::notification_log::{attempt_entry, failure_of, millis, DeliveryResult};
use crate::alerts::notify::DefaultRouteKind;

/// How often the leader looks for something to send again.
const TICK: Duration = Duration::from_secs(15);
/// The wait after the first failure; it doubles up to [`WAIT_MAX`].
const WAIT_FIRST_SECS: i64 = 30;
/// The longest wait between two rounds to a target that keeps failing.
const WAIT_MAX_SECS: i64 = 300;
/// The longest wait a target can ask for with `Retry-After`.
const ASKED_WAIT_MAX_SECS: i64 = 900;
/// How long a fire is owed. After a day nobody is helped by the page.
const FIRE_KEPT_HOURS: i64 = 24;
/// How long a resolve is owed. Longer than a fire: it wakes nobody, and without it the incident
/// stays open.
const CLOSE_KEPT_DAYS: i64 = 7;
/// Requests to one target in one round, so what an outage left does not arrive all at once.
const ROUND_MAX: usize = 20;
/// A round to one target starts no further request after this long. One [`TICK`], because the next
/// round waits for the slowest target of this one.
const ROUND_TIME: Duration = TICK;
/// Failures in a row that end a round: the target is down again.
const ROUND_FAILURES: u32 = 2;
/// Rows read per target in one round, most severe first. The rest wait for a later round.
const READ_PER_TARGET: i64 = 500;

const M_RETRY: &str = "yagra_notification_retry_total";
const M_PENDING: &str = "yagra_notification_retry_pending";

/// The wait after `failures` failures in a row.
fn wait_after(failures: u32) -> chrono::Duration {
    let doublings = failures.saturating_sub(1).min(8);
    chrono::Duration::seconds((WAIT_FIRST_SECS << doublings).min(WAIT_MAX_SECS))
}

/// Who a notification is owed to. The environment default route is one target per kind, so a
/// failing email does not post the webhook again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum RetryTarget {
    Channel(Uuid),
    Default(DefaultRouteKind),
}

impl RetryTarget {
    fn channel_id(self) -> Option<Uuid> {
        match self {
            Self::Channel(id) => Some(id),
            Self::Default(_) => None,
        }
    }

    fn from_stored(s: &str) -> Option<Self> {
        match s {
            "default:webhook" => Some(Self::Default(DefaultRouteKind::Webhook)),
            "default:email" => Some(Self::Default(DefaultRouteKind::Email)),
            id => Uuid::parse_str(id).ok().map(Self::Channel),
        }
    }
}

impl fmt::Display for RetryTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Channel(id) => write!(f, "{id}"),
            Self::Default(DefaultRouteKind::Webhook) => f.write_str("default:webhook"),
            Self::Default(DefaultRouteKind::Email) => f.write_str("default:email"),
        }
    }
}

/// One notification owed to one target.
#[derive(Debug, Clone)]
pub(crate) struct RetryRow {
    pub id: Uuid,
    pub target: RetryTarget,
    pub event: HeldEvent,
    /// The alert as it was when the notification failed.
    pub alert: Alert,
    pub created_at: DateTime<Utc>,
    pub last_attempt_at: DateTime<Utc>,
    /// Rounds that failed, the first delivery included.
    pub attempts: u32,
}

impl RetryRow {
    /// A notification that has just failed for the first time.
    pub(crate) fn new(
        target: RetryTarget,
        event: HeldEvent,
        alert: &Alert,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            target,
            event,
            alert: alert.clone(),
            created_at: now,
            last_attempt_at: now,
            attempts: 1,
        }
    }

    fn due(&self, now: DateTime<Utc>) -> bool {
        now >= self.last_attempt_at + wait_after(self.attempts)
    }
}

/// A check's latest row in the alert history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LastTransition {
    /// Open and paging: neither resolved nor grouped into an outage.
    pub open: bool,
    pub severity: Option<Severity>,
    pub at_unix_ms: i64,
}

/// What one pass of [`RetryStore::sweep`] found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Swept {
    /// Notifications given up because they were owed for too long.
    pub expired: u64,
    /// Notifications still waiting.
    pub waiting: u64,
}

/// Where what is owed is kept. A trait so the ordering rules are tested without a database;
/// [`RetryRepo`] is the real one.
#[async_trait::async_trait]
pub(crate) trait RetryStore: Send + Sync {
    /// Keep one notification, replacing what the same target was owed about the same alert.
    async fn put(&self, row: &RetryRow) -> anyhow::Result<()>;
    /// Withdraw every fire waiting for this alert, at any severity.
    async fn clear_fires(&self, subject: &Subject, check: CheckId) -> anyhow::Result<()>;
    /// What is owed to every target but `except`, at most [`READ_PER_TARGET`] rows for each, most
    /// severe first.
    async fn list(&self, except: &[RetryTarget]) -> anyhow::Result<Vec<RetryRow>>;
    /// Whether this notification is still owed.
    async fn exists(&self, id: Uuid) -> anyhow::Result<bool>;
    /// It was sent again and failed again: keep it, and say so in the delivery log.
    async fn failed(&self, id: Uuid, at: DateTime<Utc>, attempt: &Attempt) -> anyhow::Result<()>;
    /// It is no longer owed: forget it, and settle its delivery-log row as `result`.
    async fn finish(
        &self,
        id: Uuid,
        result: DeliveryResult,
        sent: Option<(DateTime<Utc>, &Attempt)>,
    ) -> anyhow::Result<()>;
    /// The latest thing the alert history says about a check.
    async fn last_transition(&self, check: CheckId) -> anyhow::Result<Option<LastTransition>>;
    /// Give up what has been owed too long, and settle the log rows of what was withdrawn.
    async fn sweep(&self, now: DateTime<Utc>) -> anyhow::Result<Swept>;
}

/// [`RetryStore`] in PostgreSQL.
pub struct RetryRepo {
    pool: PgPool,
}

impl RetryRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl RetryStore for RetryRepo {
    async fn put(&self, row: &RetryRow) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO notification_retries \
               (id, target, channel_id, event, subject, check_id, severity, alert, created_at, \
                last_attempt_at, attempts) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
             ON CONFLICT (target, subject, check_id, severity) DO UPDATE SET \
               id = EXCLUDED.id, event = EXCLUDED.event, alert = EXCLUDED.alert, \
               created_at = EXCLUDED.created_at, last_attempt_at = EXCLUDED.last_attempt_at, \
               attempts = EXCLUDED.attempts",
        )
        .bind(row.id)
        .bind(row.target.to_string())
        .bind(row.target.channel_id())
        .bind(row.event.as_str())
        .bind(row.alert.subject.to_string())
        .bind(row.alert.check.as_uuid())
        .bind(row.alert.severity.as_str())
        .bind(serde_json::to_value(&row.alert)?)
        .bind(row.created_at)
        .bind(row.last_attempt_at)
        .bind(i32::try_from(row.attempts).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn clear_fires(&self, subject: &Subject, check: CheckId) -> anyhow::Result<()> {
        sqlx::query(
            "DELETE FROM notification_retries \
             WHERE subject = $1 AND check_id = $2 AND event = $3",
        )
        .bind(subject.to_string())
        .bind(check.as_uuid())
        .bind(HeldEvent::Fire.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list(&self, except: &[RetryTarget]) -> anyhow::Result<Vec<RetryRow>> {
        let except: Vec<String> = except.iter().map(ToString::to_string).collect();
        let by_severity: Vec<&str> = Severity::ALL.iter().rev().map(|s| s.as_str()).collect();
        let rows = sqlx::query(
            "SELECT id, target, event, alert, created_at, last_attempt_at, attempts FROM ( \
               SELECT *, row_number() OVER ( \
                 PARTITION BY target \
                 ORDER BY array_position($1::text[], severity), created_at, id) AS place \
               FROM notification_retries WHERE target <> ALL($3::text[])) r \
             WHERE place <= $2 ORDER BY target, place",
        )
        .bind(by_severity)
        .bind(READ_PER_TARGET)
        .bind(except)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id: Uuid = row.try_get("id")?;
            let target: String = row.try_get("target")?;
            let alert: serde_json::Value = row.try_get("alert")?;
            // A row another version wrote in a shape this one cannot read costs that row, not the
            // whole round.
            let (Some(target), Ok(alert)) = (
                RetryTarget::from_stored(&target),
                serde_json::from_value(alert),
            ) else {
                tracing::warn!(%id, "a notification waiting to be sent again could not be read; giving it up");
                self.finish(id, DeliveryResult::Failed, None).await?;
                continue;
            };
            out.push(RetryRow {
                id,
                target,
                event: HeldEvent::from_stored(&row.try_get::<String, _>("event")?),
                alert,
                created_at: row.try_get("created_at")?,
                last_attempt_at: row.try_get("last_attempt_at")?,
                attempts: u32::try_from(row.try_get::<i32, _>("attempts")?).unwrap_or(1),
            });
        }
        Ok(out)
    }

    async fn exists(&self, id: Uuid) -> anyhow::Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM notification_retries WHERE id = $1)")
                .bind(id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    async fn failed(&self, id: Uuid, at: DateTime<Utc>, attempt: &Attempt) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE notification_retries \
             SET last_attempt_at = $2, attempts = attempts + 1 WHERE id = $1",
        )
        .bind(id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        log_attempt(&mut tx, id, DeliveryResult::Retrying, at, attempt).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn finish(
        &self,
        id: Uuid,
        result: DeliveryResult,
        sent: Option<(DateTime<Utc>, &Attempt)>,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM notification_retries WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if let Some((at, attempt)) = sent {
            log_attempt(&mut tx, id, result, at, attempt).await?;
        } else {
            sqlx::query("UPDATE notification_deliveries SET result = $2 WHERE retry_id = $1")
                .bind(id)
                .bind(result.as_str())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn last_transition(&self, check: CheckId) -> anyhow::Result<Option<LastTransition>> {
        let row = sqlx::query(&format!(
            "SELECT NOT resolved AND NOT rolled_up AND root_cause IS NULL AS open, severity, \
                    at_unix_ms \
             FROM alert_history WHERE check_id = $1 ORDER BY {} LIMIT 1",
            super::history::latest_order_by()
        ))
        .bind(check.as_uuid())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let severity: String = row.try_get("severity")?;
            Ok(LastTransition {
                open: row.try_get("open")?,
                severity: Severity::ALL.into_iter().find(|s| s.as_str() == severity),
                at_unix_ms: row.try_get("at_unix_ms")?,
            })
        })
        .transpose()
    }

    async fn sweep(&self, now: DateTime<Utc>) -> anyhow::Result<Swept> {
        let expired: i64 = sqlx::query_scalar(
            "WITH gone AS ( \
               DELETE FROM notification_retries \
               WHERE created_at < CASE WHEN event = $1 THEN $2 ELSE $3 END RETURNING id), \
             settled AS ( \
               UPDATE notification_deliveries d SET result = $4 FROM gone \
               WHERE d.retry_id = gone.id) \
             SELECT count(*) FROM gone",
        )
        .bind(HeldEvent::Fire.as_str())
        .bind(now - chrono::Duration::hours(FIRE_KEPT_HOURS))
        .bind(now - chrono::Duration::days(CLOSE_KEPT_DAYS))
        .bind(DeliveryResult::Failed.as_str())
        .fetch_one(&self.pool)
        .await?;
        // Whatever forgot the row - a resolve, a newer notification, a deleted channel - left the
        // log saying it is still waiting.
        sqlx::query(
            "UPDATE notification_deliveries d SET result = $1 \
             WHERE d.result = 'retrying' \
               AND NOT EXISTS (SELECT 1 FROM notification_retries r WHERE r.id = d.retry_id)",
        )
        .bind(DeliveryResult::Withdrawn.as_str())
        .execute(&self.pool)
        .await?;
        let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM notification_retries")
            .fetch_one(&self.pool)
            .await?;
        Ok(Swept {
            expired: u64::try_from(expired).unwrap_or(0),
            waiting: u64::try_from(waiting).unwrap_or(0),
        })
    }
}

/// How many attempts a delivery-log row keeps; the oldest go first. `attempts` counts them all.
const LOG_ATTEMPTS_KEPT: i32 = 20;

/// Add one later attempt to the delivery-log row of `id` and set its result. A delivered row names
/// no failure, as one delivered at once does not; a failed one names the latest.
async fn log_attempt(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    result: DeliveryResult,
    at: DateTime<Utc>,
    attempt: &Attempt,
) -> anyhow::Result<()> {
    let (side, status, error, response) = failure_of(attempt.failure.as_ref());
    sqlx::query(
        "UPDATE notification_deliveries SET result = $2, side = $3, status = $4, error = $5, \
           response = $6, attempts = attempts + 1, duration_ms = duration_ms + $7, \
           attempt_log = CASE WHEN jsonb_array_length(attempt_log) >= $8 \
                              THEN attempt_log - 0 ELSE attempt_log END || $9::jsonb \
         WHERE retry_id = $1",
    )
    .bind(id)
    .bind(result.as_str())
    .bind(side)
    .bind(status)
    .bind(error)
    .bind(response)
    .bind(millis(attempt.duration))
    .bind(LOG_ATTEMPTS_KEPT)
    .bind(serde_json::to_value([attempt_entry(attempt, Some(at))])?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// How a failing target is paced. In memory: a restart tries again at once, which is right because
/// nothing says the target is still down.
#[derive(Debug, Clone, Copy)]
struct Pace {
    failures: u32,
    next_at: DateTime<Utc>,
}

/// A notification that was delivered while the store could not be told so.
struct Unsettled {
    id: Uuid,
    at: DateTime<Utc>,
    attempt: Option<Attempt>,
}

/// What the loop remembers between rounds.
#[derive(Default)]
pub(crate) struct Memory {
    /// Every failing target's [`Pace`].
    paces: HashMap<RetryTarget, Pace>,
    /// Delivered, but still in the table: never sent again, and settled as soon as the store
    /// answers.
    unsettled: Vec<Unsettled>,
}

/// What a round asks the alert engine, anew each time: what is owed depends on now, not on when the
/// round began.
pub(crate) trait OpenAlerts: Send + Sync {
    /// The open alert of a check.
    fn open(&self, check: CheckId) -> Option<Alert>;
    /// The nodes rolled up into `border`'s outage, when it is one (ADR-270).
    fn members(&self, border: &Alert) -> Vec<NodeId>;
    /// Whether nothing is to be said about this node now.
    fn in_maintenance(&self, node: NodeId) -> bool;
}

impl OpenAlerts for super::AlertManager {
    fn open(&self, check: CheckId) -> Option<Alert> {
        self.open_alert(check)
    }

    fn members(&self, border: &Alert) -> Vec<NodeId> {
        border
            .node()
            .filter(|_| border.metric == super::LIVENESS)
            .map(|node| self.grouped_under(node))
            .unwrap_or_default()
    }

    fn in_maintenance(&self, node: NodeId) -> bool {
        Self::in_maintenance(self, node, Utc::now().timestamp_millis())
    }
}

/// What is known about whether a notification is still owed.
enum Owed {
    /// Send this alert.
    Yes(Box<Alert>),
    No,
    /// Not to be decided now: it could not be read, or its node is in maintenance.
    Unknown,
}

/// Whether `row` is still owed, and the alert to send if so.
///
/// The engine's open alerts answer first. It may not know an alert that is open - a standby that
/// was just promoted restored its alerts when it started - so a fire it does not list is looked up
/// in the history before it is withdrawn.
///
/// A fire waits while its node is in a maintenance window, and goes out afterwards if its alert is
/// still open (ADR-295 Inc.2). A close does not wait: it wakes nobody.
async fn still_owed(store: &dyn RetryStore, open: &dyn OpenAlerts, row: &RetryRow) -> Owed {
    let silenced = |node| open.in_maintenance(node);
    if row.event == HeldEvent::Fire && row.alert.node().is_some_and(silenced) {
        return Owed::Unknown;
    }
    match store.exists(row.id).await {
        Ok(true) => {}
        Ok(false) => return Owed::No,
        Err(e) => {
            tracing::warn!(error = %e, "could not read whether a notification is still owed");
            return Owed::Unknown;
        }
    }
    let live = open
        .open(row.alert.check)
        .filter(|a| a.subject == row.alert.subject);
    let pages_as_before = |a: &Alert| a.root_cause.is_none() && a.severity == row.alert.severity;
    match (row.event, live) {
        (HeldEvent::Fire, Some(a)) if pages_as_before(&a) => return Owed::Yes(Box::new(a)),
        // Rolled into an outage, or at another severity: that is another notification's to say.
        (HeldEvent::Fire, Some(_)) => return Owed::No,
        (HeldEvent::Resolve | HeldEvent::Suppress, Some(a)) if pages_as_before(&a) => {
            return Owed::No
        }
        (HeldEvent::Resolve | HeldEvent::Suppress, Some(_)) => {
            return Owed::Yes(Box::new(row.alert.clone()))
        }
        (_, None) => {}
    }
    let last = match store.last_transition(row.alert.check).await {
        Ok(last) => last,
        Err(e) => {
            tracing::warn!(error = %e, "could not read whether an alert is still open");
            return Owed::Unknown;
        }
    };
    let open_as_before = |t: &LastTransition| t.open && t.severity == Some(row.alert.severity);
    let owed = match (row.event, last) {
        (HeldEvent::Fire, Some(t)) => open_as_before(&t),
        // Nothing says it closed, and nothing says it is open: neither page nor forget.
        (HeldEvent::Fire, None) => return Owed::Unknown,
        // Only a fire recorded after this close failed says the alert opened again; an older one
        // is the fire this close ends.
        (HeldEvent::Resolve | HeldEvent::Suppress, Some(t)) => {
            !(open_as_before(&t) && t.at_unix_ms > row.created_at.timestamp_millis())
        }
        (HeldEvent::Resolve | HeldEvent::Suppress, None) => true,
    };
    if owed {
        Owed::Yes(Box::new(row.alert.clone()))
    } else {
        Owed::No
    }
}

/// What became of one notification a round looked at.
enum Outcome {
    Delivered,
    /// Asked and refused for good: the target is up, and this notification is given up.
    Refused,
    /// Failed in a way that may pass; the wait the target asked for, when it said.
    Failing(Option<Duration>),
    /// Nothing was asked of the target: withdrawn, or not to be decided now.
    Other,
    /// This core has no such channel at the moment, so nothing was tried.
    NoTarget,
}

/// One round: send again what is due, each target on its own (ADR-295 decisions 2 and 8).
pub(crate) async fn retry_round(
    notifier: &super::Notifier,
    store: &dyn RetryStore,
    open: &dyn OpenAlerts,
    memory: &mut Memory,
    now: DateTime<Utc>,
) {
    // First, or the sweep's reading of the log would come before the truth about these.
    let mut unsettled = Vec::new();
    for u in std::mem::take(&mut memory.unsettled) {
        let sent = u.attempt.as_ref().map(|a| (u.at, a));
        if !settle(store, u.id, DeliveryResult::Delivered, sent).await {
            unsettled.push(u);
        }
    }
    memory.unsettled = unsettled;
    let paces = &mut memory.paces;
    match store.sweep(now).await {
        Ok(swept) => {
            metrics::gauge!(M_PENDING).set(swept.waiting as f64);
            if swept.expired > 0 {
                metrics::counter!(M_RETRY, "route" => "all", "outcome" => "expired")
                    .increment(swept.expired);
                tracing::warn!(
                    notifications = swept.expired,
                    "gave up on notifications that could not be delivered"
                );
            }
            if swept.waiting == 0 {
                paces.clear();
                return;
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to tidy the notifications waiting to be sent again");
            return;
        }
    }
    // A target that is still to be left alone: its rows are not even read.
    let resting: Vec<RetryTarget> = paces
        .iter()
        .filter(|(target, pace)| now < pace.next_at && notifier.is_failing(**target))
        .map(|(target, _)| *target)
        .collect();
    let rows = match store.list(&resting).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read the notifications waiting to be sent again");
            return;
        }
    };
    let mut by_target: BTreeMap<RetryTarget, Vec<RetryRow>> = BTreeMap::new();
    for row in rows {
        if memory.unsettled.iter().all(|u| u.id != row.id) {
            by_target.entry(row.target).or_default().push(row);
        }
    }
    paces.retain(|target, _| by_target.contains_key(target) || resting.contains(target));
    let round = Round {
        notifier,
        store,
        open,
        unsettled: Mutex::default(),
    };
    let rounds = by_target.into_iter().map(|(target, rows)| {
        let pace = paces.get(&target).copied();
        let round = &round;
        async move { (target, round.target(target, rows, pace, now).await) }
    });
    for (target, pace) in futures::future::join_all(rounds).await {
        match pace {
            Some(pace) => paces.insert(target, pace),
            None => paces.remove(&target),
        };
    }
    let new = round.unsettled.into_inner();
    memory
        .unsettled
        .extend(new.expect("unsettled lock poisoned"));
}

/// What every target's share of one round works with.
struct Round<'a> {
    notifier: &'a super::Notifier,
    store: &'a dyn RetryStore,
    open: &'a dyn OpenAlerts,
    unsettled: Mutex<Vec<Unsettled>>,
}

impl Round<'_> {
    /// One target's share, and how it is paced from here (`None` while it is answering).
    async fn target(
        &self,
        target: RetryTarget,
        mut rows: Vec<RetryRow>,
        pace: Option<Pace>,
        now: DateTime<Utc>,
    ) -> Option<Pace> {
        let started = std::time::Instant::now();
        let clock = || now + chrono::Duration::from_std(started.elapsed()).unwrap_or_default();
        let failing = self.notifier.is_failing(target);
        let pace = pace.or_else(|| {
            // First seen failing: wait from the latest failure, not from this round.
            let last = rows.iter().map(|r| r.last_attempt_at).max()?;
            failing.then(|| Pace {
                failures: 1,
                next_at: last + wait_after(1),
            })
        });
        let mut requests = 0;
        if failing {
            if pace.is_some_and(|p| now < p.next_at) {
                return pace;
            }
            // One probe. The one tried longest ago, so a notification the target refuses every time
            // cannot be the only thing it is ever asked with. One for which nothing was asked says
            // nothing about the target, so the next is tried instead.
            rows.sort_by_key(|r| Reverse((r.last_attempt_at, r.created_at)));
            loop {
                if started.elapsed() >= ROUND_TIME {
                    return pace;
                }
                let Some(row) = rows.pop() else {
                    return pace;
                };
                match self.resend(&row, clock()).await {
                    Outcome::Delivered | Outcome::Refused => break,
                    Outcome::Failing(asked) => return Some(next_pace(pace, asked, now)),
                    Outcome::Other => {}
                    Outcome::NoTarget => return pace,
                }
            }
            requests += 1;
        } else {
            rows.retain(|r| r.due(now));
        }
        rows.sort_by_key(|r| (Reverse(r.alert.severity), r.created_at));
        let mut failures = 0;
        for row in &rows {
            if requests >= ROUND_MAX || started.elapsed() >= ROUND_TIME {
                break;
            }
            match self.resend(row, clock()).await {
                // A refusal is a request too: the limit is on what the target is asked.
                Outcome::Delivered | Outcome::Refused => {
                    requests += 1;
                    failures = 0;
                }
                Outcome::Failing(asked) => {
                    requests += 1;
                    failures += 1;
                    if failures >= ROUND_FAILURES || asked.is_some() {
                        return Some(next_pace(None, asked, now));
                    }
                }
                Outcome::Other => {}
                Outcome::NoTarget => break,
            }
        }
        None
    }

    /// Send one notification again if it is still owed, and record what came of it.
    async fn resend(&self, row: &RetryRow, now: DateTime<Utc>) -> Outcome {
        if !self.notifier.has_target(row.target) {
            return Outcome::NoTarget;
        }
        let mut alert = match still_owed(self.store, self.open, row).await {
            Owed::Yes(alert) => alert,
            Owed::No => return self.withdraw(row).await,
            Owed::Unknown => return Outcome::Other,
        };
        if row.event == HeldEvent::Fire {
            // The outage as it is now (ADR-270), not as it was when the page failed.
            alert.grouped = self.open.members(&alert);
        }
        // Asked once more under the channel's lock: the alert may have closed since.
        let ask = || async {
            match still_owed(self.store, self.open, row).await {
                Owed::Yes(_) => Some(true),
                Owed::No => Some(false),
                Owed::Unknown => None,
            }
        };
        let sent = self
            .notifier
            .redeliver_to(row.target, row.event, &alert, ask)
            .await;
        match sent {
            None => Outcome::NoTarget,
            Some(Redelivered::Unknown) => Outcome::Other,
            Some(Redelivered::Stale) => self.withdraw(row).await,
            Some(Redelivered::Sent(report)) => self.record(row, &report, now).await,
        }
    }

    async fn withdraw(&self, row: &RetryRow) -> Outcome {
        count(row, "withdrawn");
        settle(self.store, row.id, DeliveryResult::Withdrawn, None).await;
        Outcome::Other
    }

    /// Store what one request came to.
    async fn record(&self, row: &RetryRow, report: &DispatchReport, now: DateTime<Utc>) -> Outcome {
        let attempt = report.attempts.last();
        match (report.outcome, attempt) {
            (DispatchOutcome::Delivered { .. }, _) => {
                count(row, "delivered");
                tracing::info!(subject = %row.alert.subject, target = %row.target, "a notification that had failed was delivered");
                let sent = attempt.map(|a| (now, a));
                if !settle(self.store, row.id, DeliveryResult::Delivered, sent).await {
                    let mut unsettled = self.unsettled.lock().expect("unsettled lock poisoned");
                    unsettled.push(Unsettled {
                        id: row.id,
                        at: now,
                        attempt: attempt.cloned(),
                    });
                }
                Outcome::Delivered
            }
            (DispatchOutcome::Failed { .. }, Some(attempt)) => {
                count(row, "failed");
                let failure = attempt.failure.as_ref();
                tracing::warn!(
                    subject = %row.alert.subject,
                    target = %row.target,
                    error = failure.map_or("", |f| f.message.as_str()),
                    "sending a notification again failed"
                );
                match failure.map(|f| f.retry) {
                    Some(Retry::Later { after }) => {
                        if let Err(e) = self.store.failed(row.id, now, attempt).await {
                            tracing::warn!(error = %e, "could not record a failed notification attempt");
                        }
                        Outcome::Failing(after)
                    }
                    // Refused for good since: the key was changed, say. Trying on would not help.
                    Some(Retry::Never) | None => {
                        let sent = Some((now, attempt));
                        settle(self.store, row.id, DeliveryResult::Failed, sent).await;
                        Outcome::Refused
                    }
                }
            }
            // The channel has nothing to send for it, so nothing was owed.
            (DispatchOutcome::Failed { .. } | DispatchOutcome::Skipped, _)
            | (DispatchOutcome::Suppressed, _) => self.withdraw(row).await,
        }
    }
}

/// Count one notification a round settled or tried.
fn count(row: &RetryRow, outcome: &'static str) {
    metrics::counter!(M_RETRY, "route" => row.target.to_string(), "outcome" => outcome)
        .increment(1);
}

/// The pace after one more failed round.
fn next_pace(pace: Option<Pace>, asked: Option<Duration>, now: DateTime<Utc>) -> Pace {
    let failures = pace.map_or(0, |p| p.failures).saturating_add(1);
    let asked = asked
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
        .min(ASKED_WAIT_MAX_SECS);
    Pace {
        failures,
        next_at: now + wait_after(failures).max(chrono::Duration::seconds(asked)),
    }
}

/// Take a notification off what is owed, and say whether the store did.
async fn settle(
    store: &dyn RetryStore,
    id: Uuid,
    result: DeliveryResult,
    sent: Option<(DateTime<Utc>, &Attempt)>,
) -> bool {
    match store.finish(id, result, sent).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, "could not forget a notification that is no longer owed");
            false
        }
    }
}

/// Leader-only loop: every 15 seconds, send again what did not arrive. Spawned by
/// `LeaderTasks::spawn_refresh_loops`; runs until shutdown.
pub(crate) async fn run_retry_loop(
    notifier: Arc<super::Notifier>,
    store: Arc<RetryRepo>,
    alerts: Arc<super::AlertManager>,
) {
    let mut memory = Memory::default();
    loop {
        tokio::time::sleep(TICK).await;
        retry_round(
            &notifier,
            store.as_ref(),
            alerts.as_ref(),
            &mut memory,
            Utc::now(),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notification_log::{DeliveryFilter, DeliveryLogRepo, DeliveryRow};
    use crate::alerts::{Notifier, NotifyAction};
    use yagra_alert::rules::check_id;
    use yagra_alert::{DeliveryFailure, Notification, NotifyChannel, NotifyError, ResolveSent};
    use yagra_common::NodeState;

    const WEBHOOK: RetryTarget = RetryTarget::Default(DefaultRouteKind::Webhook);

    /// An in-memory [`RetryStore`]: what it holds, what each settled notification ended as, and
    /// what the history says.
    #[derive(Default)]
    struct Mem {
        rows: Mutex<Vec<RetryRow>>,
        ended: Mutex<Vec<DeliveryResult>>,
        history: Mutex<HashMap<CheckId, LastTransition>>,
        history_broken: std::sync::atomic::AtomicBool,
        /// Settling fails, as a database that went away after the request did.
        finish_broken: std::sync::atomic::AtomicBool,
        /// How many rows each `list` returned.
        listed: Mutex<Vec<usize>>,
    }

    /// The engine as a round asks it: what is open, and whether every node is in maintenance.
    #[derive(Default)]
    struct Open {
        alerts: Mutex<Vec<Alert>>,
        maintenance: std::sync::atomic::AtomicBool,
    }

    impl Open {
        fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, Vec<Alert>>> {
            self.alerts.lock()
        }
        fn maintenance(&self, on: bool) {
            self.maintenance
                .store(on, std::sync::atomic::Ordering::Relaxed);
        }
    }

    impl OpenAlerts for Open {
        fn open(&self, check: CheckId) -> Option<Alert> {
            let alerts = self.alerts.lock().unwrap();
            alerts.iter().find(|a| a.check == check).cloned()
        }
        fn members(&self, _: &Alert) -> Vec<NodeId> {
            Vec::new()
        }
        fn in_maintenance(&self, _: NodeId) -> bool {
            self.maintenance.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    impl Mem {
        fn len(&self) -> usize {
            self.rows.lock().unwrap().len()
        }
        fn ended(&self) -> Vec<DeliveryResult> {
            self.ended.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl RetryStore for Mem {
        async fn put(&self, row: &RetryRow) -> anyhow::Result<()> {
            let mut rows = self.rows.lock().unwrap();
            rows.retain(|r| r.target != row.target || r.alert.dedup_key() != row.alert.dedup_key());
            rows.push(row.clone());
            Ok(())
        }
        async fn clear_fires(&self, subject: &Subject, check: CheckId) -> anyhow::Result<()> {
            self.rows.lock().unwrap().retain(|r| {
                r.event != HeldEvent::Fire || r.alert.subject != *subject || r.alert.check != check
            });
            Ok(())
        }
        async fn list(&self, except: &[RetryTarget]) -> anyhow::Result<Vec<RetryRow>> {
            let mut rows = self.rows.lock().unwrap().clone();
            rows.retain(|r| !except.contains(&r.target));
            self.listed.lock().unwrap().push(rows.len());
            Ok(rows)
        }
        async fn exists(&self, id: Uuid) -> anyhow::Result<bool> {
            Ok(self.rows.lock().unwrap().iter().any(|r| r.id == id))
        }
        async fn failed(&self, id: Uuid, at: DateTime<Utc>, _: &Attempt) -> anyhow::Result<()> {
            for r in self.rows.lock().unwrap().iter_mut().filter(|r| r.id == id) {
                r.last_attempt_at = at;
                r.attempts += 1;
            }
            Ok(())
        }
        async fn finish(
            &self,
            id: Uuid,
            result: DeliveryResult,
            _: Option<(DateTime<Utc>, &Attempt)>,
        ) -> anyhow::Result<()> {
            anyhow::ensure!(
                !self
                    .finish_broken
                    .load(std::sync::atomic::Ordering::Relaxed),
                "the database said no"
            );
            self.rows.lock().unwrap().retain(|r| r.id != id);
            self.ended.lock().unwrap().push(result);
            Ok(())
        }
        async fn last_transition(&self, check: CheckId) -> anyhow::Result<Option<LastTransition>> {
            anyhow::ensure!(
                !self
                    .history_broken
                    .load(std::sync::atomic::Ordering::Relaxed),
                "the database said no"
            );
            Ok(self.history.lock().unwrap().get(&check).copied())
        }
        async fn sweep(&self, _: DateTime<Utc>) -> anyhow::Result<Swept> {
            Ok(Swept {
                expired: 0,
                waiting: self.len() as u64,
            })
        }
    }

    /// A receiving service whose answer the test sets.
    #[derive(Clone, Copy, PartialEq)]
    enum Answer {
        Accept,
        Down,
        Refuse,
    }

    #[derive(Clone)]
    struct Service {
        answer: Arc<Mutex<Answer>>,
        /// Every request, accepted or not.
        asked: Arc<Mutex<Vec<&'static str>>>,
        /// What it accepted, with the summary.
        got: Arc<Mutex<Vec<(&'static str, String)>>>,
        /// Held by a test that wants a request to stay in flight.
        gate: Arc<tokio::sync::Semaphore>,
    }

    impl Service {
        fn new(answer: Answer) -> Self {
            Self {
                answer: Arc::new(Mutex::new(answer)),
                asked: Arc::default(),
                got: Arc::default(),
                gate: Arc::new(tokio::sync::Semaphore::new(1)),
            }
        }
        fn set(&self, answer: Answer) {
            *self.answer.lock().unwrap() = answer;
        }
        fn asked(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
        fn got(&self) -> Vec<&'static str> {
            self.got.lock().unwrap().iter().map(|(k, _)| *k).collect()
        }
        async fn take(&self, kind: &'static str, n: &Notification) -> Result<(), NotifyError> {
            self.asked.lock().unwrap().push(kind);
            let _open = self.gate.acquire().await.unwrap();
            let answer = *self.answer.lock().unwrap();
            match answer {
                Answer::Accept => {
                    self.got.lock().unwrap().push((kind, n.summary.clone()));
                    Ok(())
                }
                Answer::Down => Err(DeliveryFailure::remote(Some(503), "busy", None)
                    .retry_later(None)
                    .into()),
                Answer::Refuse => Err(DeliveryFailure::remote(Some(401), "bad key", None).into()),
            }
        }
    }

    #[async_trait::async_trait]
    impl NotifyChannel for Service {
        async fn deliver(&self, n: &Notification) -> Result<(), NotifyError> {
            self.take("fire", n).await
        }
        async fn deliver_resolve(&self, n: &Notification) -> Result<ResolveSent, NotifyError> {
            self.take("close", n).await?;
            Ok(ResolveSent::Sent)
        }
    }

    fn alert(node: u128, severity: Severity) -> Alert {
        let node = NodeId(Uuid::from_u128(node));
        Alert {
            subject: Subject::Node(node),
            check: check_id(node, "icmp_rtt_ms"),
            severity,
            state: if severity == Severity::Warning {
                NodeState::Warning
            } else {
                NodeState::Critical
            },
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

    /// A notifier over `services`, its store, the open alerts and the pacing a loop would keep.
    struct Bench {
        notifier: Arc<Notifier>,
        store: Arc<Mem>,
        open: Open,
        memory: Memory,
        now: DateTime<Utc>,
    }

    impl Bench {
        fn over(services: Vec<(DefaultRouteKind, &Service)>) -> Self {
            let notifier = Notifier::with_default_kinds(
                services
                    .into_iter()
                    .map(|(k, s)| (k, Arc::new(s.clone()) as Arc<dyn NotifyChannel>))
                    .collect(),
            );
            let store = Arc::new(Mem::default());
            notifier.set_retry_store(store.clone());
            Self {
                notifier: Arc::new(notifier),
                store,
                open: Open::default(),
                memory: Memory::default(),
                now: Utc::now(),
            }
        }
        fn one(service: &Service) -> Self {
            Self::over(vec![(DefaultRouteKind::Webhook, service)])
        }
        async fn fire(&self, a: &Alert) {
            self.open.lock().unwrap().push(a.clone());
            self.notifier.handle(NotifyAction::Fire(a.clone())).await;
        }
        async fn resolve(&self, a: &Alert) {
            self.open.lock().unwrap().retain(|o| o.check != a.check);
            self.notifier.handle(NotifyAction::Resolve(a.clone())).await;
        }
        async fn round(&mut self, after_secs: i64) {
            self.now += chrono::Duration::seconds(after_secs);
            retry_round(
                &self.notifier,
                self.store.as_ref(),
                &self.open,
                &mut self.memory,
                self.now,
            )
            .await;
        }
    }

    #[test]
    fn the_wait_doubles_up_to_five_minutes() {
        let secs: Vec<i64> = (1..=7).map(|n| wait_after(n).num_seconds()).collect();
        assert_eq!(secs, [30, 60, 120, 240, 300, 300, 300]);
        assert_eq!(wait_after(u32::MAX).num_seconds(), 300);
    }

    #[test]
    fn a_target_reads_back_from_its_stored_text() {
        for t in [
            WEBHOOK,
            RetryTarget::Default(DefaultRouteKind::Email),
            RetryTarget::Channel(Uuid::from_u128(5)),
        ] {
            assert_eq!(RetryTarget::from_stored(&t.to_string()), Some(t));
        }
        assert_eq!(RetryTarget::from_stored("default:pager"), None);
    }

    /// The case ADR-295 exists for: down for minutes, then back. The page arrives once.
    #[tokio::test(start_paused = true)]
    async fn a_page_arrives_once_when_the_service_comes_back() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        let a = alert(1, Severity::Critical);
        b.fire(&a).await;
        assert_eq!(s.asked(), 3, "the ordinary three attempts");
        assert_eq!(b.store.len(), 1);

        b.round(20).await;
        assert_eq!(s.asked(), 3, "not due before 30 seconds");
        b.round(15).await;
        assert_eq!(s.asked(), 4, "one probe");
        b.round(15).await;
        assert_eq!(s.asked(), 4, "the wait grew");

        s.set(Answer::Accept);
        b.round(60).await;
        assert_eq!(s.got(), ["fire"]);
        assert_eq!(b.store.len(), 0);
        assert_eq!(b.store.ended(), [DeliveryResult::Delivered]);
        b.round(600).await;
        assert_eq!(s.got(), ["fire"], "once");

        // Known to be delivered, so its resolve closes it.
        b.resolve(&a).await;
        assert_eq!(s.got(), ["fire", "close"]);
    }

    /// Closed while waiting: the page never arrives; its resolve does, the fire having perhaps
    /// arrived unseen.
    #[tokio::test(start_paused = true)]
    async fn an_alert_that_closed_while_waiting_does_not_page() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        let a = alert(1, Severity::Critical);
        b.fire(&a).await;
        b.resolve(&a).await;
        {
            let rows = b.store.rows.lock().unwrap();
            assert_eq!(rows.len(), 1, "the failed resolve took the fire's place");
            assert_eq!(rows[0].event, HeldEvent::Resolve);
        }
        s.set(Answer::Accept);
        b.round(60).await;
        assert_eq!(s.got(), ["close"]);
    }

    /// The same when the resolve could not withdraw the fire: the engine is still asked.
    #[tokio::test(start_paused = true)]
    async fn a_fire_whose_alert_is_no_longer_open_is_withdrawn() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        let a = alert(1, Severity::Critical);
        b.fire(&a).await;
        b.open.lock().unwrap().clear();
        b.store.history.lock().unwrap().insert(
            a.check,
            LastTransition {
                open: false,
                severity: Some(a.severity),
                at_unix_ms: 5,
            },
        );
        s.set(Answer::Accept);
        b.round(60).await;
        assert!(s.got().is_empty());
        assert_eq!(b.store.ended(), [DeliveryResult::Withdrawn]);
    }

    /// At another severity, or rolled into an outage, the waiting page is not the one to send.
    #[tokio::test(start_paused = true)]
    async fn a_fire_whose_alert_changed_is_withdrawn() {
        for change in [
            (|a: &mut Alert| a.severity = Severity::Critical) as fn(&mut Alert),
            |a| a.root_cause = Some(NodeId(Uuid::from_u128(9))),
        ] {
            let s = Service::new(Answer::Down);
            let mut b = Bench::one(&s);
            b.fire(&alert(1, Severity::Warning)).await;
            change(&mut b.open.lock().unwrap()[0]);
            s.set(Answer::Accept);
            b.round(60).await;
            assert!(s.got().is_empty());
            assert_eq!(b.store.ended(), [DeliveryResult::Withdrawn]);
        }
    }

    /// ADR-015 Inc.1: a service that was down while an alert got worse hears of the severity it has
    /// now, and that the old one is over (the old page may have arrived before it timed out).
    #[tokio::test]
    async fn a_page_waiting_at_the_old_severity_is_never_sent() {
        let service = Service::new(Answer::Down);
        let mut b = Bench::one(&service);
        let (warning, critical) = (alert(1, Severity::Warning), alert(1, Severity::Critical));
        b.fire(&warning).await;
        b.open.lock().unwrap().clear();
        b.fire(&critical).await;
        b.notifier.handle(NotifyAction::Supersede(warning)).await;
        service.set(Answer::Accept);
        for _ in 0..3 {
            b.round(600).await;
        }
        assert_eq!(service.got().iter().filter(|k| **k == "fire").count(), 1);
        assert_eq!(service.got().iter().filter(|k| **k == "close").count(), 1);
        assert!(service
            .got
            .lock()
            .unwrap()
            .iter()
            .any(|(k, text)| *k == "fire" && text.to_lowercase().contains("critical")));
        assert_eq!(b.store.len(), 0);
    }

    /// A resolve handled while the fire is on its way again arrives after it, never before.
    #[tokio::test]
    async fn a_resolve_never_overtakes_its_fire() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        let a = alert(1, Severity::Critical);
        b.fire(&a).await;
        s.set(Answer::Accept);
        let asked = s.asked();

        // Hold the service: the fire is sent again and stays in flight.
        let hold = s.gate.clone().acquire_owned().await.unwrap();
        let notifier = b.notifier.clone();
        let round = async { b.round(60).await };
        let resolve = async {
            while s.asked() == asked {
                tokio::task::yield_now().await;
            }
            let resolve = notifier.handle(NotifyAction::Resolve(a.clone()));
            let release = async {
                for _ in 0..50 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(s.asked(), asked + 1, "the resolve waits for the fire");
                drop(hold);
            };
            tokio::join!(resolve, release);
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(round, resolve)
        })
        .await
        .expect("neither waits on the other for good");
        assert_eq!(s.got(), ["fire", "close"]);
    }

    /// A lost resolve is what leaves an incident open; it is sent later, and dropped instead when
    /// the alert has opened again.
    #[tokio::test(start_paused = true)]
    async fn a_failed_resolve_is_sent_later_unless_the_alert_reopened() {
        for reopened in [false, true] {
            let s = Service::new(Answer::Accept);
            let mut b = Bench::one(&s);
            let a = alert(1, Severity::Critical);
            b.fire(&a).await;
            s.set(Answer::Down);
            b.resolve(&a).await;
            assert_eq!(b.store.len(), 1);
            if reopened {
                b.open.lock().unwrap().push(a.clone());
            }
            s.set(Answer::Accept);
            b.round(60).await;
            let (got, ended): (&[&str], _) = if reopened {
                (&["fire"], DeliveryResult::Withdrawn)
            } else {
                (&["fire", "close"], DeliveryResult::Delivered)
            };
            assert_eq!(s.got(), got);
            assert_eq!(b.store.ended(), [ended]);
        }
    }

    /// A wrong key is not worth a queue - and a waiting page refused for good is given up.
    #[tokio::test(start_paused = true)]
    async fn a_refusal_for_good_is_not_tried_again() {
        let s = Service::new(Answer::Refuse);
        let mut b = Bench::one(&s);
        b.fire(&alert(1, Severity::Critical)).await;
        assert_eq!(b.store.len(), 0);

        s.set(Answer::Down);
        b.fire(&alert(2, Severity::Critical)).await;
        assert_eq!(b.store.len(), 1);
        s.set(Answer::Refuse);
        b.round(60).await;
        assert_eq!(b.store.ended(), [DeliveryResult::Failed]);
    }

    /// The limit is on what a service is asked, so a service that refuses everything is asked no
    /// more often than one that takes everything.
    #[tokio::test(start_paused = true)]
    async fn refusals_count_towards_the_requests_of_a_round() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        for n in 1..=50 {
            b.fire(&alert(n, Severity::Critical)).await;
        }
        s.set(Answer::Refuse);
        for left in [30, 10, 0] {
            let asked = s.asked();
            b.round(60).await;
            assert!(s.asked() - asked <= ROUND_MAX);
            assert_eq!(b.store.len(), left);
        }
    }

    /// ADR-295 Inc.2: nobody is paged about a device being worked on. The page goes out when the
    /// window ends, if its alert is still open.
    #[tokio::test(start_paused = true)]
    async fn a_waiting_page_waits_for_a_maintenance_window_to_end() {
        for closed_meanwhile in [false, true] {
            let s = Service::new(Answer::Down);
            let mut b = Bench::one(&s);
            let a = alert(1, Severity::Critical);
            b.fire(&a).await;
            s.set(Answer::Accept);
            b.open.maintenance(true);
            b.round(60).await;
            b.round(600).await;
            assert_eq!((s.got().len(), b.store.len()), (0, 1), "kept, not sent");
            if closed_meanwhile {
                b.resolve(&a).await;
            }
            b.open.maintenance(false);
            b.round(15).await;
            let expected = if closed_meanwhile { "close" } else { "fire" };
            assert_eq!(s.got(), [expected]);
        }
    }

    /// A close wakes nobody, so it does not wait for the window.
    #[tokio::test(start_paused = true)]
    async fn a_waiting_close_goes_out_during_maintenance() {
        let s = Service::new(Answer::Accept);
        let mut b = Bench::one(&s);
        let a = alert(1, Severity::Critical);
        b.fire(&a).await;
        s.set(Answer::Down);
        b.resolve(&a).await;
        b.open.maintenance(true);
        s.set(Answer::Accept);
        b.round(60).await;
        assert_eq!(s.got(), ["fire", "close"]);
    }

    /// The database went away between the request and the note that it arrived.
    #[tokio::test(start_paused = true)]
    async fn a_delivered_page_that_could_not_be_settled_is_not_sent_twice() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        b.fire(&alert(1, Severity::Critical)).await;
        s.set(Answer::Accept);
        let broken = |b: &Bench, on| {
            b.store
                .finish_broken
                .store(on, std::sync::atomic::Ordering::Relaxed);
        };
        broken(&b, true);
        b.round(60).await;
        b.round(600).await;
        assert_eq!(s.got(), ["fire"]);
        assert_eq!(b.store.len(), 1);
        broken(&b, false);
        b.round(15).await;
        assert_eq!(s.got(), ["fire"]);
        assert_eq!(b.store.ended(), [DeliveryResult::Delivered]);
    }

    /// While a target is left alone its rows are not read; its wait still grows afterwards.
    #[tokio::test(start_paused = true)]
    async fn a_resting_target_is_not_read() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        b.fire(&alert(1, Severity::Critical)).await;
        b.round(35).await;
        let asked = s.asked();
        for _ in 0..3 {
            b.round(15).await;
        }
        assert_eq!(s.asked(), asked);
        assert_eq!(*b.store.listed.lock().unwrap(), [1, 0, 0, 0]);
        b.round(20).await;
        assert_eq!(s.asked(), asked + 1);
        b.round(115).await;
        assert_eq!(s.asked(), asked + 1, "two minutes after the third failure");
        b.round(10).await;
        assert_eq!(s.asked(), asked + 2);
    }

    /// The email being down neither posts the webhook again nor keeps it from the next page.
    #[tokio::test(start_paused = true)]
    async fn one_target_down_leaves_the_other_alone() {
        let (hook, mail) = (Service::new(Answer::Accept), Service::new(Answer::Down));
        let mut b = Bench::over(vec![
            (DefaultRouteKind::Email, &mail),
            (DefaultRouteKind::Webhook, &hook),
        ]);
        b.fire(&alert(1, Severity::Critical)).await;
        b.round(60).await;
        let asked = mail.asked();
        b.fire(&alert(2, Severity::Critical)).await;
        assert_eq!(mail.asked(), asked + 1, "a failing target is asked once");
        assert_eq!(hook.got(), ["fire", "fire"], "each page once");
        mail.set(Answer::Accept);
        b.round(600).await;
        assert_eq!(mail.got(), ["fire", "fire"]);
        assert_eq!(hook.got().len(), 2);
    }

    /// A target that hangs holds up neither the other target's round nor a page to it.
    #[tokio::test]
    async fn a_hanging_target_holds_nobody_else_up() {
        let (hook, mail) = (Service::new(Answer::Down), Service::new(Answer::Down));
        let mut b = Bench::over(vec![
            (DefaultRouteKind::Webhook, &hook),
            (DefaultRouteKind::Email, &mail),
        ]);
        b.fire(&alert(1, Severity::Critical)).await;
        hook.set(Answer::Accept);
        mail.set(Answer::Accept);
        let hold = mail.gate.clone().acquire_owned().await.unwrap();
        let round = b.round(60);
        let watch = async {
            while hook.got().is_empty() {
                tokio::task::yield_now().await;
            }
            assert!(mail.got().is_empty(), "still hanging");
            drop(hold);
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(round, watch) })
            .await
            .expect("the webhook is not behind the email");
        assert_eq!(mail.got(), ["fire"]);
    }

    /// What a long outage left goes out most severe first, 20 a round.
    #[tokio::test(start_paused = true)]
    async fn a_backlog_goes_out_a_round_at_a_time_most_severe_first() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        for n in 1..=100 {
            let severity = if n > 90 {
                Severity::Critical
            } else {
                Severity::Warning
            };
            b.fire(&alert(n, severity)).await;
        }
        assert_eq!(b.store.len(), 100);
        s.set(Answer::Accept);
        b.round(60).await;
        assert_eq!(s.got().len(), 20);
        let critical = s.got.lock().unwrap()[1..]
            .iter()
            .take_while(|(_, text)| text.to_lowercase().contains("critical"))
            .count();
        assert_eq!(critical, 10, "after the probe, the critical ones");
        for sent in [40, 60, 80, 100] {
            b.round(15).await;
            assert_eq!(s.got().len(), sent);
        }
        assert_eq!(b.store.len(), 0);
    }

    /// An engine that does not know the alert (a promoted standby) asks the history: open is
    /// sent, unreadable or silent is neither sent nor forgotten.
    #[tokio::test(start_paused = true)]
    async fn the_history_answers_for_an_engine_that_does_not_know_the_alert() {
        let s = Service::new(Answer::Down);
        let mut b = Bench::one(&s);
        let a = alert(1, Severity::Critical);
        b.fire(&a).await;
        b.open.lock().unwrap().clear();
        s.set(Answer::Accept);
        b.round(60).await;
        assert_eq!((s.got().len(), b.store.len()), (0, 1), "no history row");
        b.store.history.lock().unwrap().insert(
            a.check,
            LastTransition {
                open: true,
                severity: Some(a.severity),
                at_unix_ms: 5,
            },
        );
        let broken = &b.store.history_broken;
        broken.store(true, std::sync::atomic::Ordering::Relaxed);
        b.round(15).await;
        assert_eq!((s.got().len(), b.store.len()), (0, 1), "unreadable");
        b.store
            .history_broken
            .store(false, std::sync::atomic::Ordering::Relaxed);
        b.round(15).await;
        assert_eq!(s.got(), ["fire"]);
    }

    // -- On a real PostgreSQL -------------------------------------------------------------------

    async fn log_rows(pool: &PgPool) -> Vec<DeliveryRow> {
        DeliveryLogRepo::new(pool.clone())
            .list(&DeliveryFilter {
                limit: 100,
                ..DeliveryFilter::default()
            })
            .await
            .unwrap()
    }

    /// Wait for the log writer, which is a task of its own.
    async fn log_with(pool: &PgPool, n: usize) -> Vec<DeliveryRow> {
        for _ in 0..200 {
            let rows = log_rows(pool).await;
            if rows.len() >= n {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the delivery log never reached {n} rows");
    }

    fn live(pool: &PgPool, s: &Service) -> (Notifier, Arc<RetryRepo>) {
        let n = Notifier::with_default(Some(Arc::new(s.clone())));
        let store = Arc::new(RetryRepo::new(pool.clone()));
        n.set_retry_store(store.clone());
        n.set_delivery_log(crate::alerts::notification_log::start(
            Arc::new(DeliveryLogRepo::new(pool.clone())),
            &tokio_util::sync::CancellationToken::new(),
        ));
        (n, store)
    }

    /// A core restarts while a page waits. The new one, whose engine does not know the alert yet,
    /// reads that it is open from the history and delivers it; the log has one row throughout.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_waiting_page_survives_a_restart(pool: PgPool) {
        let s = Service::new(Answer::Down);
        let a = alert(1, Severity::Critical);
        crate::alerts::history::AlertHistoryStore::new(pool.clone())
            .record(&a, false)
            .await
            .unwrap();
        let (first, _) = live(&pool, &s);
        first.handle(NotifyAction::Fire(a.clone())).await;
        let rows = log_with(&pool, 1).await;
        assert_eq!(rows[0].result, DeliveryResult::Retrying);
        assert_eq!((rows[0].attempts, rows[0].status), (3, Some(503)));
        drop(first);

        let (second, store) = live(&pool, &s);
        let mut memory = Memory::default();
        let later = |secs| Utc::now() + chrono::Duration::seconds(secs);
        retry_round(
            &second,
            store.as_ref(),
            &Open::default(),
            &mut memory,
            later(40),
        )
        .await;
        let rows = log_rows(&pool).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].result, DeliveryResult::Retrying);
        assert_eq!((rows[0].attempts, rows[0].attempt_log.len()), (4, 4));
        assert!(rows[0].attempt_log[3].at.is_some());

        s.set(Answer::Accept);
        retry_round(
            &second,
            store.as_ref(),
            &Open::default(),
            &mut memory,
            later(400),
        )
        .await;
        assert_eq!(s.got(), ["fire"]);
        let rows = log_rows(&pool).await;
        assert_eq!(rows.len(), 1, "one delivery, one row");
        assert_eq!(rows[0].result, DeliveryResult::Delivered);
        assert_eq!((rows[0].side, rows[0].error.as_deref()), (None, None));
        assert_eq!(rows[0].attempts, 5);
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "notification_retries").await,
            0
        );
    }

    /// The store's own rules: one row per target and alert, the newest wins; a resolve withdraws
    /// fires only; what is owed too long is given up, a resolve later than a fire; the log says
    /// which became of each.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_store_keeps_one_row_per_alert_and_gives_up_in_time(pool: PgPool) {
        let store = RetryRepo::new(pool.clone());
        let now = Utc::now();
        let (a, other) = (alert(1, Severity::Warning), alert(2, Severity::Critical));
        let old = RetryRow::new(WEBHOOK, HeldEvent::Fire, &a, now);
        let newer = RetryRow::new(WEBHOOK, HeldEvent::Fire, &a, now);
        store.put(&old).await.unwrap();
        store.put(&newer).await.unwrap();
        assert!(!store.exists(old.id).await.unwrap());
        assert!(store.exists(newer.id).await.unwrap());
        store
            .put(&RetryRow::new(WEBHOOK, HeldEvent::Resolve, &other, now))
            .await
            .unwrap();
        assert!(store.list(&[WEBHOOK]).await.unwrap().is_empty());
        let email = RetryTarget::Default(DefaultRouteKind::Email);
        let listed = store.list(&[email]).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].alert, other, "most severe first");
        assert_eq!(listed[1].target, WEBHOOK);

        store.clear_fires(&a.subject, a.check).await.unwrap();
        store
            .clear_fires(&other.subject, other.check)
            .await
            .unwrap();
        assert_eq!(store.list(&[]).await.unwrap().len(), 1, "the resolve stays");

        store.put(&newer).await.unwrap();
        let days = |n| now + chrono::Duration::days(n);
        let swept = store.sweep(days(2)).await.unwrap();
        assert_eq!((swept.expired, swept.waiting), (1, 1), "the fire is old");
        let swept = store.sweep(days(8)).await.unwrap();
        assert_eq!((swept.expired, swept.waiting), (1, 0), "now the resolve is");
    }

    /// A withdrawn notification's log row stops saying it is waiting, and a row this version
    /// cannot read is given up without stopping the rest.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_log_follows_what_became_of_a_waiting_page(pool: PgPool) {
        let s = Service::new(Answer::Down);
        let (n, store) = live(&pool, &s);
        let a = alert(1, Severity::Critical);
        n.handle(NotifyAction::Fire(a.clone())).await;
        n.handle(NotifyAction::Fire(alert(2, Severity::Critical)))
            .await;
        log_with(&pool, 2).await;
        sqlx::query(
            "UPDATE notification_retries SET alert = '{\"shape\":\"other\"}' WHERE subject = $1",
        )
        .bind(alert(2, Severity::Critical).subject.to_string())
        .execute(&pool)
        .await
        .unwrap();
        store.clear_fires(&a.subject, a.check).await.unwrap();
        store.sweep(Utc::now()).await.unwrap();
        assert!(store.list(&[]).await.unwrap().is_empty());
        let mut results: Vec<_> = log_rows(&pool).await.iter().map(|r| r.result).collect();
        results.sort_by_key(|r| r.as_str());
        assert_eq!(results, [DeliveryResult::Failed, DeliveryResult::Withdrawn]);
    }

    /// A store too slow to answer in time may still have kept the page. The log row has to follow it.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_page_kept_too_late_to_hear_of_is_still_followed_by_its_log_row(pool: PgPool) {
        let s = Service::new(Answer::Down);
        let (n, store) = live(&pool, &s);
        // The same key in an open transaction holds the insert while it runs, past the wait.
        let a = alert(1, Severity::Critical);
        let mut held = pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO notification_retries (id, target, event, subject, check_id, severity, \
               alert, created_at, last_attempt_at) \
             VALUES ($1, $2, 'fire', $3, $4, $5, '{}', now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(WEBHOOK.to_string())
        .bind(a.subject.to_string())
        .bind(a.check.as_uuid())
        .bind(a.severity.as_str())
        .execute(&mut *held)
        .await
        .unwrap();
        n.handle(NotifyAction::Fire(a)).await;
        held.rollback().await.unwrap();
        let mut waiting = store.list(&[]).await.unwrap();
        for _ in 0..100 {
            if !waiting.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            waiting = store.list(&[]).await.unwrap();
        }
        assert_eq!(waiting.len(), 1, "the page was kept after all");
        assert_eq!(log_with(&pool, 1).await[0].result, DeliveryResult::Failed);
        let attempt = Attempt {
            duration: Duration::from_millis(10),
            failure: Some(DeliveryFailure::network("timed out")),
        };
        store
            .failed(waiting[0].id, Utc::now(), &attempt)
            .await
            .unwrap();
        let row = &log_rows(&pool).await[0];
        assert_eq!((row.result, row.attempts), (DeliveryResult::Retrying, 4));
        store
            .finish(waiting[0].id, DeliveryResult::Delivered, None)
            .await
            .unwrap();
        assert_eq!(log_rows(&pool).await[0].result, DeliveryResult::Delivered);
    }

    /// A log row keeps the latest 20 attempts and counts them all; the latest history row is the
    /// one the restore reads.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_long_outage_does_not_grow_a_log_row_without_end(pool: PgPool) {
        let s = Service::new(Answer::Down);
        let (n, store) = live(&pool, &s);
        let mut a = alert(1, Severity::Critical);
        n.handle(NotifyAction::Fire(a.clone())).await;
        log_with(&pool, 1).await;
        let id = store.list(&[]).await.unwrap()[0].id;
        let attempt = Attempt {
            duration: Duration::from_millis(10),
            failure: Some(DeliveryFailure::network("timed out")),
        };
        for _ in 0..30 {
            store.failed(id, Utc::now(), &attempt).await.unwrap();
        }
        let row = &log_rows(&pool).await[0];
        assert_eq!((row.attempts, row.attempt_log.len()), (33, 20));
        assert_eq!(row.error.as_deref(), Some("timed out"));
        assert_eq!(store.list(&[]).await.unwrap()[0].attempts, 31);

        let history = crate::alerts::history::AlertHistoryStore::new(pool.clone());
        assert_eq!(store.last_transition(a.check).await.unwrap(), None);
        for (at, resolved) in [(10, false), (20, true), (30, false)] {
            a.at_unix_ms = at;
            history.record(&a, resolved).await.unwrap();
            let last = store.last_transition(a.check).await.unwrap().unwrap();
            assert_eq!((last.open, last.at_unix_ms), (!resolved, at));
            assert_eq!(last.severity, Some(Severity::Critical));
        }
    }
}
