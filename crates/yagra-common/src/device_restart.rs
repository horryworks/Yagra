// SPDX-License-Identifier: AGPL-3.0-only
//! Reading a device restart out of an uptime that went backwards (ADR-048).
//!
//! Core compares each uptime reading with the one before it and publishes [`METRIC`], so an ordinary
//! threshold rule raises the alert. The arithmetic is here; what is remembered per node is core's.
//!
//! ⚠️ **Never take the difference modulo 2^32.** That is right for an octet counter and wrong here:
//! a device up 1,000 seconds that restarted 5 seconds ago would read as 497 days of extra uptime.

/// The computed metric: `1` from a detected restart until the device has been up [`HOLD_TICKS`],
/// otherwise `0`.
pub const METRIC: &str = "device_restarted";

/// `hrSystemUptime.0` — how long the *host* has been up. Where a device answers it, it decides alone:
/// `sysUpTime` counts from the SNMP agent's start, so restarting `snmpd` resets that one only.
pub const HOST_UPTIME: &str = "hr_system_uptime_ticks";
/// The OID of [`HOST_UPTIME`] (HOST-RESOURCES-MIB).
pub const HOST_UPTIME_OID: &str = "1.3.6.1.2.1.25.1.1.0";

/// `snmpEngineTime.0` — seconds since the SNMP engine last started. A 31-bit count of seconds, so it
/// runs for 68 years where [`TICKS_WRAP`] ends `sysUpTime` at 497 days. For showing how long a
/// device has been up and never for deciding a restart: it also starts again when only the agent does.
pub const ENGINE_TIME: &str = "snmp_engine_time_seconds";
/// The OID of [`ENGINE_TIME`] (SNMP-FRAMEWORK-MIB).
pub const ENGINE_TIME_OID: &str = "1.3.6.1.6.3.10.2.1.3.0";

/// The built-in event rule on the `coldStart` trap (migration 0047), which reports the same restart
/// from the other side. Whichever of the two alerts opens first keeps the other quiet.
pub const COLD_START_RULE: uuid::Uuid =
    uuid::Uuid::from_u128(0xb000_0002_0000_4000_8000_0000_0000_0002);

/// How long after boot [`METRIC`] stays `1`: 30 minutes, the `coldStart` alert's own lifetime.
pub const HOLD_TICKS: f64 = 180_000.0;

/// A boot longer ago than this is not reported: 2 hours, which is past the longest poll interval
/// (one hour). An older one means nobody was watching, and it is history rather than news.
const RECENT_TICKS: f64 = 720_000.0;

/// Slack between the device's clock and two pollers' clocks: 2 minutes.
const TOLERANCE_TICKS: f64 = 12_000.0;

/// `TimeTicks` is a 32-bit counter of hundredths of a second; it wraps after about 497 days.
const TICKS_WRAP: f64 = 4_294_967_296.0;

/// The highest value `TimeTicks` can hold. Some agents stop here instead of wrapping: a Cisco
/// AireOS controller up 1,047 days still answered it.
const TICKS_MAX: f64 = TICKS_WRAP - 1.0;

/// One uptime reading and when it was taken.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// Hundredths of a second since the start being counted from.
    pub ticks: f64,
    /// When the poll read it.
    pub at_unix_ms: i64,
}

/// Whether the device started again between `prev` and `now`.
///
/// True only when the uptime went down **and** the boot it implies falls after `prev`. A frozen
/// uptime never goes down; a value a little lower on a long-running device implies a boot before
/// `prev`, which is a clock disagreement and not a restart.
#[must_use]
pub fn restarted(prev: Reading, now: Reading) -> bool {
    if now.at_unix_ms <= prev.at_unix_ms || now.ticks >= prev.ticks {
        return false;
    }
    #[allow(clippy::cast_precision_loss)]
    let elapsed = (now.at_unix_ms - prev.at_unix_ms) as f64 / 10.0;
    // The 497-day wrap. No lab device gets there, so only the test below exercises this line. A
    // reading of exactly the ceiling is a device that stops there, and that one never wraps.
    let wraps = prev.ticks < TICKS_MAX;
    if wraps && (now.ticks + TICKS_WRAP - prev.ticks - elapsed).abs() <= TOLERANCE_TICKS {
        return false;
    }
    now.ticks <= elapsed + TOLERANCE_TICKS && now.ticks <= RECENT_TICKS
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: f64 = 8_640_000.0;

    fn at(secs: i64, ticks: f64) -> Reading {
        Reading {
            ticks,
            at_unix_ms: 1_700_000_000_000 + secs * 1_000,
        }
    }

    #[test]
    fn an_uptime_that_went_back_to_near_zero_is_a_restart() {
        assert!(restarted(at(0, 100.0 * DAY), at(60, 2_000.0)));
        // Powered off for a day, then on for ten seconds.
        assert!(restarted(at(0, 100.0 * DAY), at(86_400, 1_000.0)));
    }

    #[test]
    fn an_uptime_that_grew_or_stood_still_is_not() {
        assert!(!restarted(at(0, 1_000.0), at(60, 7_000.0)));
        assert!(!restarted(at(0, 1_000.0), at(600, 1_000.0)));
    }

    #[test]
    fn a_small_step_back_on_a_running_device_is_not() {
        assert!(!restarted(at(0, 100.0 * DAY), at(60, 100.0 * DAY - 500.0)));
        // The other unit of an HA pair answering, itself up for ten days.
        assert!(!restarted(at(0, 100.0 * DAY), at(60, 10.0 * DAY)));
    }

    #[test]
    fn the_497_day_wrap_is_not() {
        assert!(!restarted(at(0, TICKS_WRAP - 3_000.0), at(60, 3_000.0)));
        // The same small reading, on a device nowhere near the ceiling.
        assert!(restarted(at(0, TICKS_WRAP / 2.0), at(60, 3_000.0)));
    }

    #[test]
    fn a_wrap_found_after_a_gap_is_not_either() {
        for secs in [60_i64, 300, 3_600, 3 * 86_400] {
            #[allow(clippy::cast_precision_loss)]
            let half = secs as f64 * 50.0;
            assert!(
                !restarted(at(0, TICKS_WRAP - half), at(secs, half)),
                "{secs} s"
            );
        }
    }

    #[test]
    fn a_device_stopped_at_the_ceiling_restarts_like_any_other() {
        // Stuck there, poll after poll.
        assert!(!restarted(at(0, TICKS_MAX), at(60, TICKS_MAX)));
        // Back up 30 seconds after the last reading, read a minute later.
        assert!(restarted(at(0, TICKS_MAX), at(90, 6_000.0)));
    }

    #[test]
    fn a_boot_hours_ago_found_after_a_gap_is_not_reported() {
        assert!(!restarted(at(0, 100.0 * DAY), at(86_400, DAY / 2.0)));
    }

    #[test]
    fn a_result_arriving_out_of_order_is_not() {
        assert!(!restarted(at(60, 7_000.0), at(0, 1_000.0)));
    }

    #[test]
    fn the_host_uptime_is_collected_under_this_name() {
        assert!(crate::collection::builtin_templates()
            .iter()
            .any(|t| t.items.iter().any(|i| i.metric_name == HOST_UPTIME
                && i.oid == HOST_UPTIME_OID
                && i.kind == crate::collection::CollectionKind::Scalar)));
    }
}
