// SPDX-License-Identifier: AGPL-3.0-only
//! The one save that shows automatic save works on a device, made when it is switched on rather than
//! on the day something is first left unsaved (ADR-222 Inc.13).
//!
//! A node switched on is left *waiting* in the database (decision 30). The save itself is made by the
//! save script after the next fetch that succeeds, whoever asked for that fetch
//! (`api/config_save.rs`), so a device still looking for its login is tested in the very login that
//! first works (decision 31). What is here is the other half: asking for that fetch where the login is
//! known, and giving up when a fetch Yagra asked for did not lead to a save (decision 34).
//!
//! Run by the schedule's loop, before its own step, and never by a loop of its own: both hand out the
//! same `concurrency` slots, and two loops counting them at the same moment would hand out one twice
//! (decision 32).

use crate::alerts::AlertManager;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;
use yagra_base::config_backup::{ConfigBackupRepo, SaveTest};
use yagra_base::config_save::{ConfigSaveRepo, SaveFailure};
use yagra_base::secrets::CredentialStore;
use yagra_common::NodeId;

use super::client::OxidizedClient;
use super::relay::Relay;
use super::schedule::{self, Candidate};

/// How long after the fetch ended the save script has to ask what to do. It asks as its first act,
/// within a second or two; this only has to be longer than that and short enough to wait for.
const SCRIPT_GRACE: TimeDelta = TimeDelta::minutes(2);

/// What to do about the waiting nodes now.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    /// Ask for these nodes' fetch.
    fetch: Vec<Uuid>,
    /// The fetch asked for did not lead to a save: record why and stop waiting.
    give_up: Vec<(Uuid, SaveFailure)>,
}

/// The judgement, pure and given the time. `waiting` pairs each waiting node with its schedule view;
/// `out` is how many fetches are out anywhere, and `slots` how many may be.
fn plan(
    waiting: &[(SaveTest, &Candidate)],
    out: usize,
    slots: usize,
    now: DateTime<Utc>,
    in_maintenance: impl Fn(Uuid) -> bool,
) -> Plan {
    let mut plan = Plan::default();
    let free = slots.max(1).saturating_sub(out);
    for (test, node) in waiting {
        if node.in_flight {
            continue;
        }
        match test.sent_at {
            Some(sent) => {
                let since = node.last_attempt_at.map_or(sent, |a| a.max(sent));
                if now - since >= SCRIPT_GRACE {
                    // Fetched, yet the script never asked: the hook did not run or could not
                    // reach core. Anything else is a fetch that failed.
                    let fetched = node.last_success_at.is_some_and(|t| t >= sent);
                    let why = if fetched {
                        SaveFailure::Other
                    } else {
                        SaveFailure::NotFetched
                    };
                    plan.give_up.push((node.node_id, why));
                }
            }
            // A node with no working login is the rotation's: the login it finds is the test's.
            None if node.eligible && plan.fetch.len() < free && !in_maintenance(node.node_id) => {
                plan.fetch.push(node.node_id);
            }
            None => {}
        }
    }
    plan
}

/// One look at the waiting nodes.
pub(super) async fn tick(
    client: &OxidizedClient,
    repo: &ConfigBackupRepo,
    saves: &ConfigSaveRepo,
    creds: &CredentialStore,
    relay: &Relay,
    alerts: &AlertManager,
) {
    match repo.any_save_test().await {
        Ok(false) => return,
        Ok(true) => {}
        Err(e) => {
            tracing::warn!(error = %e, "config save: could not read the waiting tests");
            return;
        }
    }
    let now = Utc::now();
    let (sched, cands, targets) = match schedule::read(repo, creds, relay, now).await {
        Ok(read) => read,
        Err(e) => {
            tracing::warn!(error = %e, "config save: could not read the waiting tests");
            return;
        }
    };
    // `candidates_of` answers one entry per target, in the same order.
    let waiting: Vec<(SaveTest, &Candidate)> = targets
        .iter()
        .zip(&cands)
        .filter_map(|(t, c)| Some((t.save_test?, c)))
        .collect();
    let out = cands.iter().filter(|c| c.in_flight).count();
    let at = now.timestamp_millis();
    let plan = plan(&waiting, out, usize::from(sched.concurrency), now, |id| {
        alerts.in_maintenance(NodeId::from(id), at)
    });
    for (node, why) in plan.give_up {
        let recorded = match repo.end_save_test(node).await {
            // The script asked after all, in between: the outcome is its to report.
            Ok(false) => continue,
            Ok(true) => saves.record_auto(node, Some(why), None).await.map(|_| ()),
            Err(e) => Err(e),
        };
        match recorded {
            Ok(()) => {
                tracing::info!(%node, outcome = why.as_str(), "config save: the test of automatic save did not reach the save");
            }
            Err(e) => {
                tracing::warn!(%node, error = %e, "config save: could not record a failed test");
            }
        }
    }
    for node in schedule::ask_fetches(client, repo, &targets, &plan.fetch, now).await {
        if let Err(e) = repo.mark_save_test_sent(node, now).await {
            tracing::warn!(%node, error = %e, "config save: could not note a test's fetch");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    fn ago(minutes: i64) -> Option<DateTime<Utc>> {
        Some(now() - TimeDelta::minutes(minutes))
    }

    fn node(n: u128) -> Candidate {
        Candidate {
            node_id: Uuid::from_u128(n),
            eligible: true,
            in_flight: false,
            last_attempt_at: None,
            last_success_at: None,
        }
    }

    const NEW: SaveTest = SaveTest { sent_at: None };

    /// No more fetches are asked for than there are free slots, counting the ones already out.
    #[test]
    fn a_test_takes_only_a_free_slot() {
        let nodes: Vec<Candidate> = (1..=5).map(node).collect();
        let waiting: Vec<_> = nodes.iter().map(|n| (NEW, n)).collect();
        let got = |out, slots| plan(&waiting, out, slots, now(), |_| false).fetch.len();
        assert_eq!(got(0, 3), 3);
        assert_eq!(got(2, 3), 1);
        assert_eq!(got(3, 3), 0);
        assert_eq!(got(9, 3), 0);
        assert_eq!(got(0, 8), 5);
    }

    /// A node in a maintenance window, one still looking for its login and one being fetched wait:
    /// they are neither fetched nor given up.
    #[test]
    fn a_node_that_cannot_be_tested_now_waits() {
        let quiet = node(1);
        let searching = Candidate {
            eligible: false,
            last_attempt_at: ago(30),
            ..node(2)
        };
        let busy = Candidate {
            in_flight: true,
            ..node(3)
        };
        let sent = SaveTest { sent_at: ago(5) };
        let waiting = [(NEW, &quiet), (NEW, &searching), (sent, &busy)];
        let got = plan(&waiting, 1, 8, now(), |id| id == quiet.node_id);
        assert_eq!(got, Plan::default());
    }

    /// A fetch asked for that did not lead to a save is given up once, after the script had its
    /// time to ask, and says whether the fetch itself failed. It is never asked for again.
    #[test]
    fn a_fetch_that_did_not_reach_the_save_is_given_up() {
        let sent = SaveTest { sent_at: ago(5) };
        let failed = Candidate {
            last_attempt_at: ago(4),
            last_success_at: ago(1000),
            ..node(1)
        };
        let unasked = Candidate {
            last_attempt_at: ago(4),
            last_success_at: ago(4),
            ..node(2)
        };
        let just_ended = Candidate {
            last_attempt_at: ago(1),
            last_success_at: ago(1),
            ..node(3)
        };
        let waiting = [(sent, &failed), (sent, &unasked), (sent, &just_ended)];
        let got = plan(&waiting, 0, 8, now(), |_| false);
        assert_eq!(
            got.give_up,
            vec![
                (failed.node_id, SaveFailure::NotFetched),
                (unasked.node_id, SaveFailure::Other)
            ]
        );
        assert!(got.fetch.is_empty());
    }
}
