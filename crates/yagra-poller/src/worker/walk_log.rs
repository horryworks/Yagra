// SPDX-License-Identifier: AGPL-3.0-only
//! Says, at the default log level, that a walk stopped answering or answered with nothing (ADR-045).
//!
//! The physical-layer and adjacency walks are best effort: one that fails, or succeeds with no rows,
//! leaves a column blank or a tab on its last reading and raises nothing. At `debug` the reason never
//! reached a poller log anybody could download, and the level cannot be raised without a restart.
//!
//! **A line per change, never per poll.** Every walk starts out assumed to be answering, so a
//! device that has nothing to say is written once per poller start, and once more if it begins to.

use super::*;
use std::sync::{LazyLock, Mutex, PoisonError};

/// How one walk of one node ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    Rows,
    Empty,
    Failed,
}

/// The walks that are not answering. One entry per node and walk, dropped when it answers again.
#[derive(Default)]
struct Quiet(HashMap<(NodeId, &'static str), Ended>);

impl Quiet {
    /// Records how the walk ended; whether that differs from last time.
    ///
    /// `walk` names the walk, or is the column it starts from where a node may run several of a kind.
    fn changed(&mut self, node: NodeId, walk: &'static str, ended: Ended) -> bool {
        let before = match ended {
            Ended::Rows => self.0.remove(&(node, walk)),
            Ended::Empty | Ended::Failed => self.0.insert((node, walk), ended),
        };
        before.unwrap_or(Ended::Rows) != ended
    }
}

static QUIET: LazyLock<Mutex<Quiet>> = LazyLock::new(Mutex::default);

fn changed(job: &PollJob, walk: &'static str, ended: Ended) -> bool {
    QUIET
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .changed(job.node_id, walk, ended)
}

/// The walk was answered, with or without rows.
pub(super) fn answered(job: &PollJob, walk: &'static str, has_rows: bool) {
    let ended = if has_rows { Ended::Rows } else { Ended::Empty };
    if !changed(job, walk, ended) {
        return;
    }
    if has_rows {
        tracing::info!(node_id = %job.node_id, walk, "snmp walk answers again");
    } else {
        tracing::info!(node_id = %job.node_id, walk, "snmp walk succeeded with no rows");
    }
}

/// The walk was answered, where having no rows is an ordinary answer (ADR-038, ADR-043): a device
/// with no neighbours or no routing peers is not worth a line, so only a failure is ever reported.
pub(super) fn completed(job: &PollJob, walk: &'static str) {
    answered(job, walk, true);
}

/// The walk failed. A device that said nothing at all stays at `debug`: that is a node being down,
/// which has its own alert, and one line per walk of every node in an outage would bury the log.
pub(super) fn failed(job: &PollJob, walk: &'static str, err: &TransportError) {
    let down = matches!(
        err,
        TransportError::Silent(_) | TransportError::HandshakeTimeout(_)
    );
    if !down && changed(job, walk, Ended::Failed) {
        tracing::warn!(node_id = %job.node_id, walk, error = %err, "snmp walk failed");
    } else {
        tracing::debug!(job_id = %job.job_id, walk, error = %err, "snmp walk failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn a_walk_is_reported_when_it_changes_and_not_while_it_stays() {
        let mut q = Quiet::default();
        let node = NodeId::from(Uuid::from_u128(1));
        let other = NodeId::from(Uuid::from_u128(2));
        assert!(
            !q.changed(node, "media", Ended::Rows),
            "answering is the norm"
        );
        assert!(
            q.changed(node, "media", Ended::Empty),
            "the first empty answer"
        );
        assert!(!q.changed(node, "media", Ended::Empty), "still empty");
        assert!(q.changed(node, "optical", Ended::Empty), "another walk");
        assert!(q.changed(other, "media", Ended::Empty), "another node");
        assert!(q.changed(node, "media", Ended::Failed), "empty to failing");
        assert!(q.changed(node, "media", Ended::Rows), "answering again");
        assert!(!q.changed(node, "media", Ended::Rows));
        assert_eq!(q.0.len(), 2, "an answering walk is not remembered");
    }
}
