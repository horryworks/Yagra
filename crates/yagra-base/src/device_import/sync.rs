// SPDX-License-Identifier: AGPL-3.0-only
//! Running an integration's inventory syncs (ADR-164, shared since ADR-299): why one failed, when
//! the next is due, and the ones in flight.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Why a sync failed. Stored on the organization's row as its token and shown to an operator, so
/// every variant is a closed fact and none carries upstream text — a Dashboard error body can quote
/// the request, and the request carries the key.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
// The published name is the one API clients already have; the wire is what they read.
#[schema(as = MerakiSyncFailure)]
pub enum SyncFailure {
    /// The organization's stored API key or token could not be opened (deleted, wrong kind, unreadable).
    Credential,
    /// The stored address or key cannot be used to build a request.
    Config,
    /// 401/403 — the key was refused, or has no access to this organization.
    Auth,
    /// The service's API answered 429.
    RateLimited,
    /// The service's API answered an error status.
    Upstream,
    /// The service's API could not be reached.
    Unreachable,
    /// The answer could not be read.
    Malformed,
    /// A listing did not run to its end.
    Truncated,
    /// The sync did not finish inside its time limit.
    Timeout,
    /// Yagra could not read or write its own database.
    Internal,
    /// A **collect** was sent and nothing came back before its lease ran out (ADR-164 decision 18): a
    /// poller from before the collect report existed failed silently, the Meraki pool has no live
    /// poller, or a poller died mid-collect. The inventory sync never produces this one — it runs
    /// in this process and always has an answer of its own.
    NoAnswer,
    /// No poller of the pool can run the collect: none is online, or one is too old for it
    /// (ADR-299). Nothing was sent.
    NoPoller,
}

// A token this build does not know — written by a newer core — reads as `Internal` rather than as
// "no failure": the row still says the sync failed.
crate::stored_enum::token_enum!(SyncFailure, Internal, "last_sync_error", [
    Credential => "credential",
    Config => "config",
    Auth => "auth",
    RateLimited => "rate_limited",
    Upstream => "upstream",
    Unreachable => "unreachable",
    Malformed => "malformed",
    Truncated => "truncated",
    Timeout => "timeout",
    Internal => "internal",
    NoAnswer => "no_answer",
    NoPoller => "no_poller",
]);

/// Why a sync did not produce a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncError {
    /// Every lane this sync may take is held by a collect or another sync (ADR-169). Nothing was
    /// attempted and nothing was recorded.
    Busy,
    /// The sync ran and failed; the reason is on the organization's row.
    Failed(SyncFailure),
}

/// When each organization is next due. Success is read from the row (`last_sync_at`), so a manual
/// sync and a failover are both honoured; a **failure** is remembered here, because a failed sync
/// deliberately leaves `last_sync_at` alone — and without this the loop would retry a refused key
/// or a rate-limited organization every tick, which is the opposite of backing off.
#[derive(Default)]
pub struct SyncSchedule {
    failed_at: HashMap<Uuid, Instant>,
}

impl SyncSchedule {
    /// Whether `org`, synced once `every` and last at `last_sync_at`, should be synced now. The
    /// caller holds `every` to its own floor.
    #[must_use]
    pub fn is_due(
        &self,
        org: Uuid,
        every: Duration,
        last_sync_at: Option<DateTime<Utc>>,
        now_utc: DateTime<Utc>,
        now: Instant,
    ) -> bool {
        if self
            .failed_at
            .get(&org)
            .is_some_and(|&failed| now.saturating_duration_since(failed) < every)
        {
            return false;
        }
        last_sync_at.is_none_or(|last| {
            // A `last_sync_at` ahead of this clock reads as "just now", not as overdue.
            now_utc
                .signed_duration_since(last)
                .to_std()
                .unwrap_or_default()
                >= every
        })
    }

    /// A sync of `org` failed at `now`: wait one full interval before trying again.
    pub fn failed(&mut self, org: Uuid, now: Instant) {
        self.failed_at.insert(org, now);
    }

    /// A sync of `org` succeeded: its row carries the time from here on.
    pub fn succeeded(&mut self, org: Uuid) {
        self.failed_at.remove(&org);
    }
}

/// The syncs a sync loop has in flight: at most one per organization. Dropping it aborts them
/// all, so the loop being cancelled leaves no sync running behind it — and the drop guard each one
/// holds gives its lane back.
#[derive(Default)]
pub struct RunningSyncs {
    set: tokio::task::JoinSet<Result<(), SyncError>>,
    orgs: HashMap<tokio::task::Id, Running>,
}

struct Running {
    org: Uuid,
    /// Whether it is the read "Sync now" asked for.
    requested: bool,
    handle: tokio::task::AbortHandle,
}

/// A sync that ended without an answer: stopped on purpose ([`RunningSyncs::stop_unless`]) or
/// panicked. What it may have left on the organization's row is the loop's to clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndedUnanswered {
    pub org: Uuid,
    pub requested: bool,
    /// Stopped on purpose, rather than panicked.
    pub stopped: bool,
}

impl RunningSyncs {
    /// Start `sync` for `org`. The caller has checked [`Self::contains`].
    ///
    /// Its report is dropped: the loop needs only how the sync ended, and a report's facts are
    /// already on the organization's row.
    pub fn spawn<F, R>(&mut self, org: Uuid, requested: bool, sync: F)
    where
        F: std::future::Future<Output = Result<R, SyncError>> + Send + 'static,
        R: Send,
    {
        let handle = self.set.spawn(async move { sync.await.map(|_| ()) });
        self.orgs.insert(
            handle.id(),
            Running {
                org,
                requested,
                handle,
            },
        );
    }

    /// Whether `org` has a sync in flight.
    #[must_use]
    pub fn contains(&self, org: Uuid) -> bool {
        self.orgs.values().any(|r| r.org == org)
    }

    /// Stop every sync whose organization is not in `keep` — paused, deleted, or every one while
    /// the integration is switched off (ADR-164 decision 38). A stopped sync's transaction rolls back and
    /// its drop guard gives the lane back; [`Self::reap`] reports it as stopped.
    pub fn stop_unless(&mut self, keep: &HashSet<Uuid>) {
        for r in self.orgs.values() {
            if !keep.contains(&r.org) {
                r.handle.abort();
            }
        }
    }

    /// Hand every sync that has ended to `schedule`: a success hands the next one back to the row,
    /// a failure waits an interval, a busy lane asks again next tick. A sync that panicked counts as
    /// failed, so the loop backs off rather than asking again every fifteen seconds.
    ///
    /// Returns the syncs that ended with no answer — stopped on purpose, or panicked — whose
    /// "reading" the caller clears. A stopped one does not back off: it was the configuration that
    /// ended it, and the next sync is due when the organization is collected again.
    pub fn reap(&mut self, schedule: &mut SyncSchedule, now: Instant) -> Vec<EndedUnanswered> {
        let mut unanswered = Vec::new();
        while let Some(ended) = self.set.try_join_next_with_id() {
            let (id, outcome, stopped) = match ended {
                Ok((id, outcome)) => (id, Some(outcome), false),
                Err(e) => {
                    if !e.is_cancelled() {
                        tracing::warn!(error = %e, "inventory sync: a sync ended without an answer");
                    }
                    (e.id(), None, e.is_cancelled())
                }
            };
            let Some(running) = self.orgs.remove(&id) else {
                continue;
            };
            let org = running.org;
            match outcome {
                Some(Ok(_)) => schedule.succeeded(org),
                // A slow collect holds the organization. Not a failure: ask again next tick.
                Some(Err(SyncError::Busy)) => {}
                Some(Err(SyncError::Failed(_))) => schedule.failed(org, now),
                None => {
                    if !stopped {
                        schedule.failed(org, now);
                    }
                    unanswered.push(EndedUnanswered {
                        org,
                        requested: running.requested,
                        stopped,
                    });
                }
            }
        }
        unanswered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn every_failure_round_trips_through_its_token_and_through_serde() {
        for &f in SyncFailure::ALL {
            let json = serde_json::to_string(&f).expect("serialize");
            assert_eq!(json, format!("\"{}\"", f.as_str()), "{f:?}");
            assert_eq!(SyncFailure::from_stored(f.as_str()), f);
        }
        // A token from a newer core still reads as a failure, never as none.
        assert_eq!(
            SyncFailure::from_stored("quota_exhausted"),
            SyncFailure::Internal
        );
    }

    /// Never synced, so only the schedule can hold it back.
    fn is_due(schedule: &SyncSchedule, org: Uuid, now: Instant) -> bool {
        let t0 = DateTime::from_timestamp(1_800_000_000, 0).expect("in range");
        schedule.is_due(org, Duration::from_secs(300), None, t0, now)
    }

    /// The loop's side of "one sync per organization, side by side": both start without waiting for
    /// each other, a sync still running is not reaped, and each ending reaches the schedule — a
    /// failure backs off an interval, a busy lane is asked again next tick.
    #[tokio::test]
    async fn syncs_run_side_by_side_one_per_organization() {
        let failing = Uuid::from_u128(1);
        let busy = Uuid::from_u128(2);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut running = RunningSyncs::default();
        for (org, outcome) in [
            (
                failing,
                Err::<(), _>(SyncError::Failed(SyncFailure::Upstream)),
            ),
            (busy, Err(SyncError::Busy)),
        ] {
            let gate = gate.clone();
            running.spawn(org, false, async move {
                gate.acquire().await.expect("gate").forget();
                outcome
            });
        }
        assert!(running.contains(failing) && running.contains(busy));

        let mut schedule = SyncSchedule::default();
        let now = Instant::now();
        running.reap(&mut schedule, now);
        assert!(running.contains(failing), "a sync still running was reaped");

        gate.add_permits(2);
        tokio::time::timeout(Duration::from_secs(5), async {
            while running.contains(failing) || running.contains(busy) {
                tokio::time::sleep(Duration::from_millis(10)).await;
                running.reap(&mut schedule, now);
            }
        })
        .await
        .expect("both syncs ended");
        assert!(
            !is_due(&schedule, failing, now + Duration::from_secs(299)),
            "a failed sync did not back off"
        );
        assert!(
            is_due(&schedule, busy, now),
            "a busy lane was taken for a failure"
        );
    }

    /// 🚨 ADR-164 decision 38: pausing an organization (or switching the integration off) stops the sync
    /// already running for it. A whole read runs for up to half an hour, and it used to go on
    /// spending the organization's request budget to the end. The stop is reported, so the loop
    /// clears the "reading" it left, and it does not back off like a failure.
    #[tokio::test]
    async fn a_paused_organizations_running_sync_is_stopped_and_reported() {
        let paused = Uuid::from_u128(1);
        let kept = Uuid::from_u128(2);
        let mut running = RunningSyncs::default();
        for (org, requested) in [(paused, true), (kept, false)] {
            running.spawn(org, requested, async move {
                std::future::pending::<()>().await;
                Err::<(), _>(SyncError::Busy)
            });
        }
        running.stop_unless(&[kept].into_iter().collect());

        let mut schedule = SyncSchedule::default();
        let now = Instant::now();
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let ended = running.reap(&mut schedule, now);
                if !ended.is_empty() {
                    return ended;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the stopped sync ended");
        assert_eq!(
            ended,
            vec![EndedUnanswered {
                org: paused,
                requested: true,
                stopped: true
            }]
        );
        assert!(
            running.contains(kept),
            "the other organization's sync was stopped"
        );
        assert!(
            is_due(&schedule, paused, now),
            "a stop backed off like a failure"
        );
    }
}
