// SPDX-License-Identifier: AGPL-3.0-only
//! Adding `device_restarted` to a poll result before it is stored and judged (ADR-048).
//!
//! Held in memory by the live result consumer alone. The first reading after core starts is only a
//! baseline, so a restart while core was down is missed rather than guessed at.

use std::collections::HashMap;

use yagra_bus::{PollResult, Sample};
use yagra_common::config_unsaved::UPTIME;
use yagra_common::device_restart::{
    self, Reading, COLD_START_RULE, HOLD_TICKS, HOST_UPTIME, METRIC,
};
use yagra_common::NodeId;

use crate::alerts::{check_id, AlertManager};
use crate::events::EVENT_METRIC_PREFIX;

/// How long a missing host uptime is waited for before `sysUpTime` decides instead: one hour. An
/// agent that has just started can answer before its host table does, and reading that poll by
/// `sysUpTime` would call an `snmpd` restart a device restart.
const HOST_UPTIME_WAIT_MS: i64 = 3_600_000;

/// How long a silent node's last reading is kept: 30 days, so a device powered off for a long
/// weekend is still recognised as restarted, and a deleted node does not stay for ever.
const FORGET_MS: i64 = 30 * 86_400_000;

/// How far ahead of core's clock a result may be stamped: 5 minutes. A poller whose clock is further
/// ahead would otherwise make every later, correct reading of the node look out of order.
const MAX_AHEAD_MS: i64 = 300_000;

#[derive(Default)]
struct Track {
    agent: Option<Reading>,
    host: Option<Reading>,
    /// What the metric says. `None` until it is known: a device already up less than
    /// [`HOLD_TICKS`] at the first reading may or may not have an open alert, and `0` would close it.
    restarted: Option<bool>,
    /// The current restart was already reported another way, or happened under maintenance.
    quiet: bool,
    last_ms: i64,
    /// Core's own time at the last reading. What is forgotten is decided by this and never by a
    /// poller's clock, so one wrong clock cannot drop other nodes' readings.
    seen_ms: i64,
}

/// The last uptime reading of every node.
#[derive(Default)]
pub(crate) struct RestartWatch {
    nodes: HashMap<NodeId, Track>,
}

impl RestartWatch {
    /// Append [`METRIC`] to a result carrying the node's uptime. Returns `true` when that sample is
    /// to be stored and **not** judged: the `coldStart` trap already raised the alert, or the
    /// restart was found inside an operator's maintenance window.
    pub(crate) fn add_to(&mut self, result: &mut PollResult, alerts: &AlertManager) -> bool {
        if result.observational || result.at_unix_ms <= 0 {
            return false;
        }
        let at_unix_ms = result.at_unix_ms;
        let core_ms = yagra_common::clock::now_unix_ms();
        if at_unix_ms > core_ms.saturating_add(MAX_AHEAD_MS) {
            return false;
        }
        let reading = |name: &str| {
            result
                .samples
                .iter()
                .find(|s| s.ifindex.is_none() && s.metric == name)
                .map(|s| Reading {
                    ticks: s.value,
                    at_unix_ms,
                })
        };
        let (agent, host) = (reading(UPTIME), reading(HOST_UPTIME));
        if agent.is_none() && host.is_none() {
            return false;
        }
        let node = result.node_id;
        // Swept each time the map doubles, so the cost stays constant per node added.
        if !self.nodes.contains_key(&node) && self.nodes.len().is_power_of_two() {
            self.nodes.retain(|_, t| core_ms - t.seen_ms < FORGET_MS);
        }
        let track = self.nodes.entry(node).or_default();
        if at_unix_ms <= track.last_ms {
            return false; // redelivered or out of order: it says nothing new
        }
        track.last_ms = at_unix_ms;
        track.seen_ms = core_ms;

        let prev_agent = track.agent;
        track.agent = agent.or(prev_agent);
        let (prev, now) = match (host, track.host) {
            (Some(now), prev) => {
                track.host = Some(now);
                (prev, now)
            }
            (None, Some(last)) if at_unix_ms - last.at_unix_ms < HOST_UPTIME_WAIT_MS => {
                return false;
            }
            (None, _) => {
                track.host = None;
                let Some(now) = agent else { return false };
                (prev_agent, now)
            }
        };

        if prev.is_some_and(|prev| device_restart::restarted(prev, now)) {
            track.restarted = Some(true);
            track.quiet = already_told(node, alerts);
            metrics::counter!("yagra_device_restarts_total").increment(1);
        } else if now.ticks >= HOLD_TICKS {
            track.restarted = Some(false);
            track.quiet = false;
        }
        let Some(restarted) = track.restarted else {
            return false;
        };
        let quiet = track.quiet;
        result
            .samples
            .push(Sample::gauge(METRIC, f64::from(u8::from(restarted))));
        quiet
    }
}

/// Whether raising an alert for this restart would only repeat, or ignore, something known.
fn already_told(node: NodeId, alerts: &AlertManager) -> bool {
    // An operator's window only. The pause an upgrade opens says nothing about this device.
    if alerts.operator_window_nodes().contains(&node) {
        return true;
    }
    let cold_start = check_id(node, &format!("{EVENT_METRIC_PREFIX}{COLD_START_RULE}"));
    // A rule an operator raised above the trap's severity still has something to add.
    alerts
        .open_severity(cold_start)
        .is_some_and(|told| alerts.severity_for(node, METRIC, 1.0) <= Some(told))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use yagra_common::{NodeState, Severity};

    const START: i64 = 1_700_000_000_000;

    fn poll(node: NodeId, minute: i64, uptimes: &[(&str, f64)]) -> PollResult {
        let mut r = PollResult::new(
            uuid::Uuid::nil(),
            node,
            START + minute * 60_000,
            yagra_bus::CheckOutcome::Reachable,
        );
        r.samples = uptimes.iter().map(|(m, v)| Sample::gauge(*m, *v)).collect();
        r
    }

    /// The fleet-wide rule on [`METRIC`], with these warning and critical bounds.
    pub(crate) fn rule(
        warning: Option<f64>,
        critical: Option<f64>,
    ) -> yagra_common::StoredThreshold {
        yagra_common::StoredThreshold::new(
            uuid::Uuid::nil(),
            yagra_common::ScopeLevel::Global,
            Vec::new(),
            yagra_common::ThresholdRule::new(
                METRIC,
                yagra_common::ThresholdBounds::above(warning, critical),
                1,
            ),
        )
    }

    fn value(r: &PollResult) -> Option<f64> {
        r.samples
            .iter()
            .find(|s| s.metric == METRIC)
            .map(|s| s.value)
    }

    /// Feed uptimes in minutes, one poll a minute, and read back the metric each time.
    fn run(uptimes: &[&[(&str, f64)]]) -> Vec<Option<f64>> {
        let (mut watch, alerts, node) = (
            RestartWatch::default(),
            crate::alerts::new_manager(),
            NodeId::new(),
        );
        uptimes
            .iter()
            .zip(0..)
            .map(|(u, minute)| {
                let ticks: Vec<(&str, f64)> = u.iter().map(|(m, v)| (*m, v * 6_000.0)).collect();
                let mut r = poll(node, minute, &ticks);
                assert!(!watch.add_to(&mut r, &alerts));
                value(&r)
            })
            .collect()
    }

    #[test]
    fn a_reset_uptime_reads_one_and_the_first_reading_is_only_a_baseline() {
        assert_eq!(
            run(&[&[(UPTIME, 9_000.0)], &[(UPTIME, 0.5)], &[(UPTIME, 1.5)]]),
            [Some(0.0), Some(1.0), Some(1.0)]
        );
    }

    /// Right after core starts, a device up two minutes may have an alert open from before. A `0`
    /// would close it on no evidence.
    #[test]
    fn a_device_already_freshly_booted_at_the_first_reading_says_nothing() {
        assert_eq!(run(&[&[(UPTIME, 2.0)], &[(UPTIME, 3.0)]]), [None, None]);
        assert_eq!(
            run(&[&[(UPTIME, 29.5)], &[(UPTIME, 30.5)]]),
            [None, Some(0.0)]
        );
    }

    #[test]
    fn restarting_only_the_snmp_agent_is_not_a_device_restart() {
        assert_eq!(
            run(&[
                &[(UPTIME, 9_000.0), (HOST_UPTIME, 9_000.0)],
                // The host table is not up yet: nothing is concluded from `sysUpTime` alone.
                &[(UPTIME, 0.1)],
                &[(UPTIME, 1.1), (HOST_UPTIME, 9_002.0)],
            ]),
            [Some(0.0), None, Some(0.0)]
        );
    }

    #[test]
    fn a_host_restart_first_seen_without_its_host_uptime_is_still_found() {
        assert_eq!(
            run(&[
                &[(UPTIME, 9_000.0), (HOST_UPTIME, 9_000.0)],
                &[(UPTIME, 0.1)],
                &[(UPTIME, 1.1), (HOST_UPTIME, 1.4)],
            ]),
            [Some(0.0), None, Some(1.0)]
        );
    }

    /// One reading stamped by a clock far ahead neither hides the node's next restart nor makes core
    /// forget the other nodes.
    #[test]
    fn a_poller_clock_far_ahead_changes_nothing() {
        let (mut watch, alerts) = (RestartWatch::default(), crate::alerts::new_manager());
        let (node, other) = (NodeId::new(), NodeId::new());
        for n in [node, other] {
            watch.add_to(&mut poll(n, 0, &[(UPTIME, 90_000_000.0)]), &alerts);
        }
        for n in [node, NodeId::new()] {
            let mut ahead = poll(n, 0, &[(UPTIME, 90_000_000.0)]);
            ahead.at_unix_ms = yagra_common::clock::now_unix_ms() + 365 * 86_400_000;
            assert!(!watch.add_to(&mut ahead, &alerts));
            assert_eq!(value(&ahead), None);
        }
        for n in [node, other] {
            let mut r = poll(n, 1, &[(UPTIME, 3_000.0)]);
            watch.add_to(&mut r, &alerts);
            assert_eq!(value(&r), Some(1.0));
        }
    }

    #[test]
    fn it_returns_to_zero_after_thirty_minutes_up() {
        let (mut watch, alerts, node) = (
            RestartWatch::default(),
            crate::alerts::new_manager(),
            NodeId::new(),
        );
        for (minute, ticks, want) in [
            (0, 90_000_000.0, 0.0),
            (1, 3_000.0, 1.0),
            (29, 171_000.0, 1.0),
            (31, 183_000.0, 0.0),
        ] {
            let mut r = poll(node, minute, &[(UPTIME, ticks)]);
            watch.add_to(&mut r, &alerts);
            assert_eq!(value(&r), Some(want), "minute {minute}");
        }
    }

    /// An open `coldStart` alert keeps the restart quiet, but not when the restart rule is the more
    /// severe of the two.
    #[test]
    fn an_open_cold_start_alert_keeps_a_no_more_severe_restart_quiet() {
        for (told, bounds, quiet) in [
            (Severity::Warning, (Some(1.0), None), true),
            (Severity::Warning, (None, Some(1.0)), false),
            (Severity::Critical, (None, Some(1.0)), true),
        ] {
            let alerts = crate::alerts::new_manager();
            alerts.set_config(crate::alerts::AlertConfig::new(
                vec![rule(bounds.0, bounds.1)],
                HashMap::new(),
            ));
            let node = NodeId::new();
            let metric = format!("{EVENT_METRIC_PREFIX}{COLD_START_RULE}");
            let _ = alerts.raise_event_alert(yagra_alert::Alert {
                subject: yagra_alert::Subject::Node(node),
                check: check_id(node, &metric),
                severity: told,
                state: NodeState::Warning,
                at_unix_ms: START,
                root_cause: None,
                flapping: false,
                metric,
                breach: None,
                ifindex: None,
                row: None,
                row_name: None,
                notify_held_until: None,
                snmp_failure: None,
                grouped: Vec::new(),
            });
            let mut watch = RestartWatch::default();
            watch.add_to(&mut poll(node, 0, &[(UPTIME, 90_000_000.0)]), &alerts);
            let mut r = poll(node, 1, &[(UPTIME, 3_000.0)]);
            assert_eq!(watch.add_to(&mut r, &alerts), quiet, "{told:?} {bounds:?}");
            assert_eq!(value(&r), Some(1.0), "the reading is stored either way");
        }
    }
}
