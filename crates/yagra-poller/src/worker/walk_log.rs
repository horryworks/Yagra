// SPDX-License-Identifier: AGPL-3.0-only
//! Says, at the default log level, that a walk stopped answering or answered with nothing (ADR-045).
//!
//! The physical-layer and adjacency walks are best effort: one that fails, or succeeds with no rows,
//! leaves a column blank or a tab on its last reading and raises nothing. At `debug` the reason never
//! reached a poller log anybody could download, and the level cannot be raised without a restart.
//!
//! **A line per change, never per poll.** Every walk starts out assumed to be answering, so a walk a
//! device does not support is written once per poller start, and once more if it begins to answer.
//!
//! ⚠️ **No answer at all is never a line, and never an empty answer.** That is a node being down,
//! which has its own alert, and one line per walk of every node in an outage would bury the log. The
//! walkers say it two ways: an instance walk as `Err(Silent)`, a table walk as `Ok` with no rows and
//! [`Truncation::Silent`]. [`walked`] and [`failed`] take both.

use super::*;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Instant;
use yagra_transport::{InstanceWalk, TableWalk, Truncation};

/// How one walk of one node ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    Rows,
    Empty,
    /// Something was heard, but not the whole answer.
    Partial,
    Failed,
}

/// A walk nobody has mentioned for this long belongs to a node that left this poller. Longer than
/// two rounds of the slowest walk.
const FORGET_AFTER: Duration = Duration::from_secs(6 * 3600);

/// The walks that are not answering. One entry per node and walk, dropped when it answers again or
/// when nothing mentions it any more.
#[derive(Default)]
struct Quiet {
    entries: HashMap<(NodeId, &'static str), (Ended, Instant)>,
    last_prune: Option<Instant>,
}

impl Quiet {
    /// Records how the walk ended; whether that differs from last time.
    ///
    /// `walk` names the walk, or is the column it starts from where a node may run several of a kind.
    fn changed(&mut self, node: NodeId, walk: &'static str, ended: Ended, now: Instant) -> bool {
        self.prune(now);
        let before = match ended {
            Ended::Rows => self.entries.remove(&(node, walk)),
            Ended::Empty | Ended::Partial | Ended::Failed => {
                self.entries.insert((node, walk), (ended, now))
            }
        };
        before.map_or(Ended::Rows, |(e, _)| e) != ended
    }

    /// Runs at most once per [`FORGET_AFTER`], so it costs nothing on the per-walk path.
    fn prune(&mut self, now: Instant) {
        let last = *self.last_prune.get_or_insert(now);
        if now.saturating_duration_since(last) < FORGET_AFTER {
            return;
        }
        self.last_prune = Some(now);
        self.entries
            .retain(|_, (_, seen)| now.saturating_duration_since(*seen) < FORGET_AFTER);
    }
}

static QUIET: LazyLock<Mutex<Quiet>> = LazyLock::new(Mutex::default);

fn changed(job: &PollJob, walk: &'static str, ended: Ended) -> bool {
    QUIET
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .changed(job.node_id, walk, ended, Instant::now())
}

/// What the log needs to know about a walk that came back.
pub(super) struct Heard {
    any_rows: bool,
    /// Every column was read to its end, so having no rows is the device's own answer.
    whole: bool,
    silent: bool,
}

impl<R> From<&TableWalk<R>> for Heard {
    fn from(w: &TableWalk<R>) -> Self {
        Self {
            any_rows: !w.rows.is_empty(),
            whole: w.every_column_answered(),
            silent: w.rows.is_empty() && w.stopped == Some(Truncation::Silent),
        }
    }
}

impl From<&InstanceWalk> for Heard {
    fn from(w: &InstanceWalk) -> Self {
        Self {
            any_rows: !w.rows.is_empty(),
            whole: w.every_column_answered && !w.broke_off,
            // A silent device is an `Err` on this path.
            silent: false,
        }
    }
}

/// A walk whose rows are an optional reading: any row is an answer, and a part of one is not worth a
/// line, because its reading is drawn from what did arrive.
pub(super) fn walked<'a, W>(job: &PollJob, walk: &'static str, w: &'a W)
where
    Heard: From<&'a W>,
{
    let heard = Heard::from(w);
    if heard.silent {
        tracing::debug!(job_id = %job.job_id, walk, "snmp walk got no answer");
    } else if heard.any_rows || heard.whole {
        answered(job, walk, heard.any_rows);
    } else {
        unfinished(job, walk, 0, true);
    }
}

/// The walk was answered to its end, with or without rows.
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
/// with no neighbours or no routing peers is not worth a line, so an empty one is never reported.
///
/// `refused` is [`InstanceWalk::broke_off`]: the device answered a column with an error. The rows may
/// still be used, and the log says that some were refused.
pub(super) fn completed(job: &PollJob, walk: &'static str, refused: bool) {
    if !refused {
        answered(job, walk, true);
    } else if changed(job, walk, Ended::Failed) {
        tracing::warn!(node_id = %job.node_id, walk, "the device answered part of an snmp walk with an error");
    }
}

/// The walk stopped before its end, so what it read is not used; what core has stored is kept.
///
/// `heard` is whether the device said anything at all. ⚠️ An instance walk of **one** column cannot
/// tell: a silent device comes back as `Ok` with no rows, because it takes two columns in a row
/// before the walker calls it silent.
pub(super) fn unfinished(job: &PollJob, walk: &'static str, rows: usize, heard: bool) {
    if heard && changed(job, walk, Ended::Partial) {
        tracing::warn!(node_id = %job.node_id, walk, rows, "snmp walk did not finish; its result is not used");
    } else {
        tracing::debug!(job_id = %job.job_id, walk, rows, "snmp walk did not finish");
    }
}

/// The walk failed. No answer at all stays at `debug` (see the module doc).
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

/// How a walk is recorded for a node: `None` while it answers, or was never judged.
#[cfg(test)]
pub(super) fn recorded(node: NodeId, walk: &'static str) -> Option<Ended> {
    QUIET
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entries
        .get(&(node, walk))
        .map(|(e, _)| *e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn a_walk_is_reported_when_it_changes_and_not_while_it_stays() {
        let mut q = Quiet::default();
        let now = Instant::now();
        let node = NodeId::from(Uuid::from_u128(1));
        let other = NodeId::from(Uuid::from_u128(2));
        let mut c = |n, w, e| q.changed(n, w, e, now);
        assert!(!c(node, "media", Ended::Rows), "answering is the norm");
        assert!(c(node, "media", Ended::Empty), "the first empty answer");
        assert!(!c(node, "media", Ended::Empty), "still empty");
        assert!(c(node, "optical", Ended::Empty), "another walk");
        assert!(c(other, "media", Ended::Empty), "another node");
        assert!(c(node, "media", Ended::Partial), "empty to cut short");
        assert!(c(node, "media", Ended::Failed), "cut short to failing");
        assert!(c(node, "media", Ended::Rows), "answering again");
        assert!(!c(node, "media", Ended::Rows));
        assert_eq!(q.entries.len(), 2, "an answering walk is not remembered");
    }

    #[test]
    fn a_node_nothing_mentions_any_more_is_forgotten() {
        let mut q = Quiet::default();
        let start = Instant::now();
        let gone = NodeId::from(Uuid::from_u128(1));
        let here = NodeId::from(Uuid::from_u128(2));
        q.changed(gone, "media", Ended::Empty, start);
        q.changed(here, "media", Ended::Empty, start);
        q.changed(here, "media", Ended::Empty, start + FORGET_AFTER / 2);
        assert_eq!(q.entries.len(), 2);
        q.changed(here, "media", Ended::Empty, start + FORGET_AFTER);
        assert_eq!(q.entries.len(), 1, "only the node still polled is kept");
    }
}
