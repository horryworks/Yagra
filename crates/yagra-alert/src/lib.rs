// SPDX-License-Identifier: AGPL-3.0-only
//! Yagra-alert — alert engine.
//!
//! Turns a stream of raw evaluated states into a clean alert signal: dwell-time
//! hysteresis ([`hysteresis`]), flapping detection ([`flapping`]), and dedup/grouping
//! ([`alert`]). Dependency suppression (parent-down roll-up) is computed against the
//! topology and recorded as an alert's `root_cause`. Escalation/on-call is
//! external — Yagra produces the quality signal and forwards its lifecycle (ADR-015).
//!
//! Since ADR-202 Inc.4 this crate holds the engine itself, not only its primitives:
//! [`rules`] (which threshold applies, and the check ids), [`engine`] (`AlertManager`: dwell,
//! flapping, suppression, maintenance, the SSE streams), [`reported`] (whether anyone still reports
//! a node Yagra never polls) and [`no_reading`] (the vendor placeholder filter at ingest). All of it
//! is in-memory and reaches no store, so it is tested here without a database and without
//! `yagra-core`. What reads and writes the stores — the config load, delivery, history, the watch
//! loops — stays in core's `alerts/`.

pub mod action;
pub mod alert;
pub mod engine;
pub mod no_reading;
pub mod notify;
pub mod reported;
pub mod rules;
#[cfg(any(test, feature = "test-util"))]
pub mod testkit;

// The dwell and flap primitives are `CheckState`'s internals, not part of this crate's surface:
// `CheckState::new` takes primitives and nothing outside constructs either directly. Their tests
// are the load-bearing hysteresis/flap coverage — the modules stay, only the export narrows.
mod flapping;
mod hysteresis;

use flapping::FlapDetector;
use hysteresis::DwellTracker;

pub use alert::{Alert, Breach, DedupKey, Subject, SubjectKind};
pub use notify::{
    Attempt, DeliveryFailure, DispatchOutcome, DispatchReport, Dispatcher, FailureSide,
    Notification, NotifyChannel, NotifyError, Redelivered, Redelivery, ResolveSent, Retry,
    RetryPolicy,
};

use yagra_common::{CheckId, NodeId, NodeState};

/// A committed state transition for one check, with whether the check is flapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    /// The newly committed state.
    pub state: NodeState,
    /// Whether the check is flapping as of the transition.
    pub flapping: bool,
}

impl Transition {
    /// Build an [`Alert`] for this transition if the committed state warrants one.
    ///
    /// `Ok`/`Unknown`/`Maintenance` produce no alert (they carry no severity). A problem
    /// state produces an alert tagged with the supplied `root_cause` (from dependency
    /// analysis) and flapping flag.
    #[must_use]
    pub fn to_alert(
        self,
        subject: Subject,
        check: CheckId,
        at_unix_ms: i64,
        root_cause: Option<NodeId>,
    ) -> Option<Alert> {
        self.state.severity().map(|severity| Alert {
            subject,
            check,
            severity,
            state: self.state,
            at_unix_ms,
            root_cause,
            flapping: self.flapping,
            // Descriptive context is filled in by the engine (it knows the metric/breach/port).
            metric: String::new(),
            breach: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        })
    }
}

/// The committed state of one check: dwell hysteresis plus flapping detection.
///
/// Feed raw per-sample states (e.g. from threshold evaluation) and timestamps; it emits a
/// [`Transition`] only when the committed state actually changes, tagged with the current
/// flapping status.
#[derive(Debug, Clone)]
pub struct CheckState {
    dwell: DwellTracker,
    flap: FlapDetector,
}

impl CheckState {
    /// New check state starting in `initial`, requiring `dwell` consecutive samples to
    /// flip, and flagged as flapping at `flap_threshold`+ transitions per `flap_window_ms`.
    #[must_use]
    pub fn new(initial: NodeState, dwell: u32, flap_window_ms: i64, flap_threshold: usize) -> Self {
        Self {
            dwell: DwellTracker::new(initial, dwell),
            flap: FlapDetector::new(flap_window_ms, flap_threshold),
        }
    }

    /// New check state holding a value **read back from persisted history** rather than seeded —
    /// see [`hysteresis::DwellTracker::restored`]. The flap detector starts empty either way: its
    /// window is a property of the running process, and a restart genuinely has no flap history.
    #[must_use]
    pub fn restored(
        state: NodeState,
        dwell: u32,
        flap_window_ms: i64,
        flap_threshold: usize,
    ) -> Self {
        Self {
            dwell: DwellTracker::restored(state, dwell),
            flap: FlapDetector::new(flap_window_ms, flap_threshold),
        }
    }

    /// The currently committed state, seed or not.
    ///
    /// ⚠️ Anything that *displays* a state wants [`Self::observed`] — see ADR-097.
    #[must_use]
    pub const fn committed(&self) -> NodeState {
        self.dwell.committed()
    }

    /// The committed state **iff it was observed** — `None` while this check still holds the seed
    /// it was constructed with. See [`hysteresis::DwellTracker::observed`].
    #[must_use]
    pub const fn observed(&self) -> Option<NodeState> {
        self.dwell.observed()
    }

    /// Whether the dwell is part-way through a run that would change the committed state — see
    /// [`hysteresis::DwellTracker::pending`].
    #[must_use]
    pub const fn pending(&self) -> bool {
        self.dwell.pending()
    }

    /// The state a pending run is heading for and its length so far — see
    /// [`hysteresis::DwellTracker::candidate`].
    #[must_use]
    pub const fn candidate(&self) -> Option<(NodeState, u32)> {
        self.dwell.candidate()
    }

    /// How many consecutive samples a flip needs now.
    #[must_use]
    pub const fn dwell(&self) -> u32 {
        self.dwell.dwell()
    }

    /// Re-point the dwell at what the check's rule says now — see
    /// [`hysteresis::DwellTracker::set_dwell`]. The flap detector is untouched: its window is a
    /// property of the engine, not of any one rule.
    pub fn set_dwell(&mut self, dwell: u32) {
        self.dwell.set_dwell(dwell);
    }

    /// Re-point the flap window at how far apart this check's samples are now — the twin of
    /// [`Self::set_dwell`] (ADR-144). A fixed window stops seeing flapping once polls are slow
    /// enough that the required transitions cannot fit inside it; see
    /// [`flapping::FlapDetector::set_window_ms`].
    pub fn set_flap_window_ms(&mut self, window_ms: i64) {
        self.flap.set_window_ms(window_ms);
    }

    /// Feed one raw sample observed at `now_ms`. Returns a [`Transition`] iff the
    /// committed state changed.
    pub fn observe(&mut self, raw: NodeState, now_ms: i64) -> Option<Transition> {
        let new_state = self.dwell.observe(raw)?;
        self.flap.record(now_ms);
        Some(Transition {
            state: new_state,
            flapping: self.flap.is_flapping(now_ms),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_common::Severity;

    #[test]
    fn no_transition_until_dwell_satisfied() {
        let mut cs = CheckState::new(NodeState::Ok, 2, 60_000, 5);
        assert_eq!(cs.observe(NodeState::Critical, 0), None); // 1st
        let t = cs.observe(NodeState::Critical, 1_000).unwrap(); // 2nd → commit
        assert_eq!(t.state, NodeState::Critical);
        assert!(!t.flapping);
    }

    #[test]
    fn transition_to_problem_yields_alert_with_severity() {
        let mut cs = CheckState::new(NodeState::Ok, 1, 60_000, 5);
        let node = NodeId::new();
        let check = CheckId::new();
        let t = cs.observe(NodeState::Unreachable, 0).unwrap();
        let alert = t
            .to_alert(Subject::Node(node), check, 0, Some(NodeId::new()))
            .unwrap();
        // Node-down has the top severity of its own (ADR-277), not critical's.
        assert_eq!(alert.severity, Severity::Unreachable);
        assert!(alert.root_cause.is_some());
    }

    #[test]
    fn recovery_to_ok_produces_no_alert() {
        let mut cs = CheckState::new(NodeState::Critical, 1, 60_000, 5);
        let t = cs.observe(NodeState::Ok, 0).unwrap();
        assert_eq!(t.state, NodeState::Ok);
        assert_eq!(
            t.to_alert(Subject::Node(NodeId::new()), CheckId::new(), 0, None),
            None
        );
    }

    #[test]
    fn churn_marks_later_transitions_as_flapping() {
        // dwell 1, flapping at 3 transitions within 10s.
        let mut cs = CheckState::new(NodeState::Ok, 1, 10_000, 3);
        let a = cs.observe(NodeState::Critical, 1_000).unwrap();
        let b = cs.observe(NodeState::Ok, 2_000).unwrap();
        let c = cs.observe(NodeState::Critical, 3_000).unwrap();
        assert!(!a.flapping); // 1 transition
        assert!(!b.flapping); // 2 transitions
        assert!(c.flapping); // 3 transitions in window → flapping
    }

    /// Why the flap window grows with the poll interval (ADR-144): with a three-sample dwell and a
    /// 300-second poll, a transition needs 900 seconds, so five of them span 3,600 seconds. The
    /// fixed ten-minute window could never hold five, and neither can one sized to only half the
    /// span; twenty polls (6,000 seconds) can.
    #[test]
    fn a_flap_window_sized_to_the_poll_interval_sees_what_a_fixed_one_misses() {
        let fifth_transition = |window_ms: i64| {
            let mut cs = CheckState::new(NodeState::Ok, 3, 600_000, 5);
            cs.set_flap_window_ms(window_ms);
            let mut at_ms = 0;
            let mut raw = NodeState::Critical;
            let mut last = None;
            for _ in 0..5 {
                for _ in 0..3 {
                    at_ms += 300_000;
                    if let Some(t) = cs.observe(raw, at_ms) {
                        last = Some(t);
                    }
                }
                raw = if raw == NodeState::Critical {
                    NodeState::Ok
                } else {
                    NodeState::Critical
                };
            }
            last.expect("every third poll commits a transition")
        };
        assert!(fifth_transition(6_000_000).flapping, "twenty 300s polls");
        assert!(!fifth_transition(3_000_000).flapping, "half the span");
        assert!(!fifth_transition(600_000).flapping, "the old fixed window");
    }
}
