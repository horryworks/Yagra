// SPDX-License-Identifier: AGPL-3.0-only
//! The fetches people asked for that wait for their turn (ADR-222 Inc.14): several nodes picked
//! under Nodes ▸ Config backups, and a "Poll now" on a node last read as unsaved.
//!
//! They are left waiting in the database (decision 41) rather than sent at once, so that hundreds
//! of nodes do not open hundreds of logins, and so that a restart or a failover forgets none. Only a
//! node whose login is known to work is asked for: trying unknown logins is the rotation's, under its
//! lockout limits.
//!
//! A save asked for with the fetch (Inc.15) has waited as long; its deadline starts here, and it ends
//! here when the fetch cannot be made.
//!
//! Run by the schedule's loop, for the reason `save_test.rs` gives: every hand-out counts the same
//! `concurrency` slots.

use chrono::{DateTime, Utc};
use uuid::Uuid;
use yagra_base::config_backup::ConfigBackupRepo;
use yagra_base::config_save::ConfigSaveRepo;
use yagra_base::secrets::CredentialStore;

use super::client::OxidizedClient;
use super::relay::Relay;
use super::schedule::{self, Candidate};

/// What to do about the waiting nodes now.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    /// Ask for these nodes' fetch.
    fetch: Vec<Uuid>,
    /// Cannot be asked for as things stand (no working login, no poller to carry it): stop waiting.
    /// The list's State column says why.
    drop: Vec<Uuid>,
}

/// The judgement, pure. `out` is how many fetches are out anywhere, and `slots` how many may be;
/// whoever has waited longest goes first.
fn plan(waiting: &[(DateTime<Utc>, &Candidate)], out: usize, slots: usize) -> Plan {
    let mut plan = Plan::default();
    let free = slots.max(1).saturating_sub(out);
    let mut order: Vec<_> = waiting.iter().filter(|(_, n)| !n.in_flight).collect();
    order.sort_by_key(|(at, n)| (*at, n.node_id));
    for (_, node) in order {
        if !node.eligible {
            plan.drop.push(node.node_id);
        } else if plan.fetch.len() < free {
            plan.fetch.push(node.node_id);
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
) {
    let unread = |e: anyhow::Error| {
        tracing::warn!(error = %e, "config backup: could not read the fetches asked for");
    };
    match repo.any_fetch_waiting().await {
        Ok(false) => return,
        Ok(true) => {}
        Err(e) => return unread(e),
    }
    let now = Utc::now();
    let (sched, cands, targets) = match schedule::read(repo, creds, relay, now).await {
        Ok(read) => read,
        Err(e) => return unread(e),
    };
    // `candidates_of` answers one entry per target, in the same order.
    let waiting: Vec<(DateTime<Utc>, &Candidate)> = targets
        .iter()
        .zip(&cands)
        .filter_map(|(t, c)| Some((t.fetch_asked_at?, c)))
        .collect();
    let out = cands.iter().filter(|c| c.in_flight).count();
    let plan = plan(&waiting, out, usize::from(sched.concurrency));
    for node in &plan.drop {
        tracing::info!(%node, "config backup: a fetch asked for cannot be made; it no longer waits");
    }
    // Before the fetch goes out: the script asks for the save as soon as it succeeds. A failure here
    // leaves the nodes waiting, for the next look.
    let settled = async {
        saves.start_deadline(&plan.fetch).await?;
        saves.abandon_waiting(&plan.drop).await
    };
    if let Err(e) = settled.await {
        return unread(e);
    }
    // One oxidized did not queue goes on waiting and is asked for again.
    let mut done = schedule::ask_fetches(client, repo, &targets, &plan.fetch, now).await;
    done.extend(plan.drop);
    if done.is_empty() {
        return;
    }
    if let Err(e) = repo.end_fetch_wait(&done).await {
        tracing::warn!(error = %e, "config backup: could not note the fetches handed over");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u128) -> Candidate {
        Candidate {
            node_id: Uuid::from_u128(n),
            eligible: true,
            in_flight: false,
            last_attempt_at: None,
            last_success_at: None,
        }
    }

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).expect("time")
    }

    /// The free slots go to the nodes that have waited longest, counting the fetches already out.
    #[test]
    fn the_longest_waiting_take_the_free_slots() {
        let nodes: Vec<Candidate> = (1..=4).map(node).collect();
        let waiting: Vec<_> = nodes
            .iter()
            .zip([30, 10, 20, 40])
            .map(|(n, s)| (at(s), n))
            .collect();
        let got = |out, slots| plan(&waiting, out, slots).fetch;
        assert_eq!(got(0, 2), vec![nodes[1].node_id, nodes[2].node_id]);
        assert_eq!(got(1, 2), vec![nodes[1].node_id]);
        assert!(got(2, 2).is_empty());
        assert_eq!(got(0, 8).len(), 4);
    }

    /// A node being fetched keeps waiting, because that fetch may have begun before the change the
    /// person wants to see; one that cannot be fetched stops waiting even while the slots are full.
    #[test]
    fn a_busy_node_waits_and_an_impossible_one_does_not() {
        let busy = Candidate {
            in_flight: true,
            ..node(1)
        };
        let lost = Candidate {
            eligible: false,
            ..node(2)
        };
        let got = plan(&[(at(0), &busy), (at(0), &lost)], 1, 1);
        assert_eq!(
            got,
            Plan {
                fetch: Vec::new(),
                drop: vec![lost.node_id]
            }
        );
    }
}
