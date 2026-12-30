// SPDX-License-Identifier: AGPL-3.0-only
//! The seeded default alert rules: one `const` table, and the tests that keep it honest.
//!
//! Separated from [`super::seed`], which writes it, on the line that separates a `const` from the
//! `async fn` that inserts it. The three tests below are about **this table's agreement with the
//! built-in catalogue** and need no database, which is why they can sit beside the data rather than
//! beside the writer.
//!
//! ⚠️ Each row's offset is its PRIMARY KEY, so the table is append-only in normal use — see the
//! note on [`DefaultThreshold`].

// Only the settings struct: `retention::Row` would collide with `sqlx::Row` above.

// (offset, profiles, metric, direction, warning, critical, dwell_samples)
//
// `profiles` names the built-in profiles the rule targets. **An empty slice means
// `global`** — every node, whatever it is.
//
// 🚨 ADR-078 decision 1: a vendor metric belongs on that vendor’s profiles, not on every
// node. ADR-077 put all 21 of them at `global` and argued that it changed nothing about
// *who fires* — which is true, since a node that does not collect `cisco_cpu_5min` never
// evaluates the rule. What it missed is that the screen then tells the operator a
// Cisco-only rule applies to the whole fleet, which is false and makes a 30-row list
// unreadable. ADR-075 decision 1 (a profile rule cannot reach a node with no profile) is
// still true; it is the argument for the four `global` rows below, not for these.
//
// ⚠️ The profile names are literals, and `builtin_profiles()` is where they really live.
// `the_seeded_vendor_defaults_target_exactly_the_profiles_that_collect_them` pins the
// two together, so a profile that later gains one of these templates fails the build
// instead of quietly falling outside its own default rule.
const CISCO_IOS: &[&str] = &[
    "Cisco IOS/IOS-XE router",
    "Cisco Catalyst switch (IOS/IOS-XE)",
];

// Every Cisco profile that attaches a health template. `cpmCPUTotal5minRev` and the enhanced
// memory pool are both on it, so `cisco_cpu_5min` and `cisco_cemp_mem_used_pct` reach FIVE
// profiles rather than the two `CISCO_IOS` does. Counting by hand got this wrong;
// `the_seeded_vendor_defaults_target_exactly_the_profiles_that_collect_them` is what said so,
// which is the whole reason that test exists rather than a careful reading of the catalogue.
const CISCO_HEALTH: &[&str] = &[
    "Cisco IOS/IOS-XE router",
    "Cisco IOS-XR router",
    "Cisco Catalyst switch (IOS/IOS-XE)",
    "Cisco Nexus switch (NX-OS)",
    "Cisco ASA firewall",
];

const CISCO_SENSORS: &[&str] = &["Cisco IOS-XR router", "Cisco Nexus switch (NX-OS)"];

const NXOS: &[&str] = &["Cisco Nexus switch (NX-OS)"];

const JUNIPER: &[&str] = &[
    "Juniper MX router",
    "Juniper EX/QFX switch",
    "Juniper SRX firewall",
];

const HUAWEI: &[&str] = &[
    "Huawei NE/AR router",
    "Huawei CloudEngine switch",
    "Huawei USG firewall",
    "Huawei wireless controller",
];

// The profiles that walk a wireless controller's AP table (ADR-064). The Cisco one since Inc.F;
// migration 0128 adds it to the row an existing deployment already holds.
const WLAN_CONTROLLERS: &[&str] = &["Huawei wireless controller", "Cisco wireless controller"];

// The profiles whose AP table lists only joined APs, and so publish how many are missing (ADR-064
// Inc.F, F10).
const CISCO_WLAN_CONTROLLERS: &[&str] = &["Cisco wireless controller"];

const FORTINET: &[&str] = &["Fortinet FortiGate"];

// The profiles fetched with a model whose running and startup configurations the save script
// compares (ADR-222): the Huawei ones on `vrp`, and since ADR-222 Inc.12 the Nexus on `nxos`. The
// wireless controller joined in ADR-210 stage 11 and the Nexus in Inc.12; migrations 0180 and 0181
// add each to the row an existing deployment already holds, so a new entry here goes at the end.
const UNSAVED_BY_CLI: &[&str] = &[
    "Huawei NE/AR router",
    "Huawei CloudEngine switch",
    "Huawei USG firewall",
    "Huawei wireless controller",
    "Cisco Nexus switch (NX-OS)",
];

const PANOS: &[&str] = &["Palo Alto PAN-OS firewall"];

const NETSNMP: &[&str] = &["Linux server (Net-SNMP)"];

const UPS: &[&str] = &["APC UPS", "Generic UPS (RFC1628)"];

// ⚠️ These five are placeholders resolved by
// `the_seeded_vendor_defaults_target_exactly_the_profiles_that_collect_them`, which derives the
// real answer from `builtin_profiles()` x `builtin_templates()` and prints it on a mismatch.
// The profiles that collect a BGP peer table.
const BGP: &[&str] = &[
    "Cisco IOS-XR router",
    "Cisco IOS/IOS-XE router",
    "Generic router",
    "Huawei NE/AR router",
    "Juniper MX router",
    "Nokia SR router",
];

// The profiles whose health template reads a clock source (ADR-280).
const DEVICE_CLOCK: &[&str] = &[
    "Cisco IOS/IOS-XE router",
    "Cisco Catalyst switch (IOS/IOS-XE)",
    "Cisco Nexus switch (NX-OS)",
    "Huawei NE/AR router",
    "Huawei CloudEngine switch",
    "Huawei USG firewall",
    "Huawei wireless controller",
];

/// The device clock on a Cisco wireless controller (ADR-280 decision 7). A rule of its own rather
/// than a ninth name in [`DEVICE_CLOCK`]: that row is `ON CONFLICT DO NOTHING`, so a target added to
/// it would never reach a deployment that has already seeded it.
const DEVICE_CLOCK_CISCO_WLC: &[&str] = &["Cisco wireless controller"];

/// CPU and memory of a Cisco wireless controller (ADR-298 decision 6). Rows of their own for the
/// reason [`DEVICE_CLOCK_CISCO_WLC`] is one: the Cisco rows were seeded before this profile
/// collected these metrics.
const HEALTH_CISCO_WLC: &[&str] = &["Cisco wireless controller"];

const FLEET: &[&str] = &[];

/// One seeded default: (offset, target profiles, metric, direction, warning, critical, dwell).
///
/// ⚠️ The offset is the row's PRIMARY KEY (`SeedRange::DefaultThresholds`), so this table is
/// append-only in normal use. Offsets 4-23 were re-pointed exactly once, by migration 0097's range
/// delete — the mechanism that exists precisely because `ON CONFLICT DO NOTHING` cannot update a
/// row it has already written.
type DefaultThreshold = (
    usize,
    &'static [&'static str],
    &'static str,
    &'static str,
    Option<f64>,
    Option<f64>,
    i32,
);

pub(super) const DEFAULT_THRESHOLDS: [DefaultThreshold; 45] = [
    // ── Fleet-wide (ADR-075 + `icmp_rtt_ms`) ───────────────────────────────────
    // These four really do apply to every node, which is why the ADR-075 argument for
    // `global` holds for them and not for the vendor rows below.
    //
    // The node stopped answering. Dwell 3 is what the removed hard-coded constant was,
    // so an upgrade does not change how quickly an existing fleet pages.
    (
        0,
        FLEET,
        yagra_alert::rules::LIVENESS,
        "below",
        None,
        None,
        yagra_alert::rules::DEFAULT_LIVENESS_DWELL as i32,
    ),
    // The SNMP agent stopped answering while the device itself is fine. Two polls
    // rather than three: SNMP intervals are longer than ICMP, so three would be a long
    // wait, and a scalar GET is not lossy the way a single ping is.
    (
        1,
        FLEET,
        yagra_common::METRIC_SNMP_UP,
        "below",
        None,
        Some(0.5),
        2,
    ),
    // Degradation before the node is gone. Warning only — 100% loss is the reachability
    // rule’s job, and two criticals for one outage is a notification storm, which this
    // project treats as a bug rather than a feature. ⚠️ At 100% loss BOTH fire today
    // (this warning and that critical); removing the overlap needs a range bound
    // ("20% to 99%"), which the model cannot express yet — ADR-078 decision 5.
    (2, FLEET, "icmp_loss_pct", "above", Some(20.0), None, 3),
    // Slow, not gone. Warning only, same argument.
    (3, FLEET, "icmp_rtt_ms", "above", Some(500.0), None, 3),
    // ── Per-profile (ADR-077 bounds, ADR-078 scoping) ──────────────────────────
    // ⚠️ Bounds were chosen against measured fleet values (ADR-077 decision 5), not from
    // the MIB alone. Where a metric could not be measured the ADR says so.
    //
    // Linux CPU. ⚠️ This is the IDLE percentage, so it reads `below` — the one metric
    // in this table where up is healthy.
    (
        4,
        NETSNMP,
        "ucd_cpu_idle_pct",
        "below",
        Some(20.0),
        Some(10.0),
        3,
    ),
    (
        5,
        NETSNMP,
        "ucd_disk_used_pct",
        "above",
        Some(85.0),
        Some(95.0),
        2,
    ),
    // Cisco. Temperature bounds sit at 70/80 because the measured fleet maximum was
    // 54°C; 65 would have left six degrees of headroom on a device already at 59.
    (
        6,
        CISCO_HEALTH,
        "cisco_cpu_5min",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        7,
        CISCO_IOS,
        "cisco_env_temp",
        "above",
        Some(70.0),
        Some(80.0),
        2,
    ),
    (
        8,
        CISCO_SENSORS,
        "cisco_temp_c",
        "above",
        Some(70.0),
        Some(80.0),
        2,
    ),
    (9, NXOS, "nxos_cpu_util", "above", Some(80.0), Some(90.0), 3),
    (
        10,
        NXOS,
        "nxos_mem_util",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    // Juniper. Buffer utilisation runs high in normal operation, so it starts at 85.
    (
        11,
        JUNIPER,
        "juniper_cpu_1min",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        12,
        JUNIPER,
        "juniper_buffer_util",
        "above",
        Some(85.0),
        Some(95.0),
        3,
    ),
    (
        13,
        JUNIPER,
        "juniper_temp",
        "above",
        Some(70.0),
        Some(80.0),
        2,
    ),
    // Huawei VRP. 🚨 Memory is 85/95, not the 80/90 ADR-077 shipped: the real firewall
    // on the test deployment measured EXACTLY 80.0, and `above` is inclusive, so that
    // rule alerted continuously from the moment it shipped. CPU and temperature were
    // measured before choosing their bounds; memory was the one that was not.
    (
        14,
        HUAWEI,
        "huawei_cpu_usage",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        15,
        HUAWEI,
        "huawei_mem_usage",
        "above",
        Some(85.0),
        Some(95.0),
        3,
    ),
    (
        16,
        HUAWEI,
        "huawei_temp",
        "above",
        Some(70.0),
        Some(80.0),
        2,
    ),
    // FortiOS enters conserve mode around 80% memory, so warn before that.
    (
        17,
        FORTINET,
        "fortinet_cpu_usage",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        18,
        FORTINET,
        "fortinet_mem_usage",
        "above",
        Some(75.0),
        Some(85.0),
        3,
    ),
    (
        19,
        PANOS,
        "panos_session_util_pct",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    // UPS. Charge and runtime read `below` — falling is the fault.
    (
        20,
        UPS,
        "ups_charge_remaining_pct",
        "below",
        Some(50.0),
        Some(20.0),
        2,
    ),
    (
        21,
        UPS,
        "ups_minutes_remaining",
        "below",
        Some(30.0),
        Some(10.0),
        2,
    ),
    // `3 = batteryLow`, `4 = batteryDepleted` (RFC 1628), so the bound sits between
    // `2 = batteryNormal` and `3`. Critical only, and one breach: a depleted battery
    // is not a condition to wait three polls on.
    (22, UPS, "ups_battery_status", "above", None, Some(2.5), 1),
    (
        23,
        UPS,
        "ups_output_load_pct",
        "above",
        Some(80.0),
        Some(95.0),
        2,
    ),
    // ── The derived percentages (ADR-105) ─────────────────────────────────────
    // 🚨 Every row here is on a metric **Yagra computes rather than collects**, so it is evaluated
    // once a minute by `derived::run_derived_metric_watch` and its dwell counts minutes, not polls
    // — the same trade the four interface metrics make (ADR-076).
    //
    // 🚨 **A default ships only where nothing else already covers the same physical quantity on the
    // same device.** Four rows were written and then removed for failing that, which is worth
    // recording because each looked obviously right on its own:
    //   - `huawei_mem_used_pct` — `huawei_mem_usage` (offset 12) is the same memory read another
    //     way, and already pages at 85/95. Two rules would page twice for one condition, which
    //     `repo/mod.rs` calls a bug rather than a feature.
    //   - `ucd_cpu_used_pct` — `ucd_cpu_idle_pct` (offset 6) is the same CPU from the other side.
    //   - `hr_storage_used_pct` — on a Net-SNMP host `ucd_disk_used_pct` (offset 7) already covers
    //     the same filesystems. It would be right for the eighteen *other* Host-Resources
    //     profiles, and that is the follow-up: a default that must exclude the profiles another
    //     default already reaches needs a documented-subset rule in the consistency test below,
    //     which today demands exact equality.
    //   - `hr_processor_load` — every vendor CPU metric here already has a default, and fleet-wide
    //     it would double each of them on any device that answers `hrProcessorLoad` too.
    //
    // 80/90 unless the metric argues otherwise: they all answer "how much of this is in use", and
    // an operator who has to remember a different number per vendor has a worse product, not a
    // safer one.
    (
        24,
        CISCO_IOS,
        "cisco_mem_used_pct",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        25,
        CISCO_IOS,
        "cisco_cpu_mem_used_pct",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        26,
        CISCO_HEALTH,
        "cisco_cemp_mem_used_pct",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        27,
        NETSNMP,
        "ucd_mem_used_pct",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    // Swap is the exception, deliberately: a Linux host that has touched swap at all is usually
    // already in trouble, so the warning sits where "it started" rather than "it is nearly gone".
    (
        28,
        NETSNMP,
        "ucd_swap_used_pct",
        "above",
        Some(50.0),
        Some(80.0),
        3,
    ),
    // ⚠️ In hundredths, like `laLoadInt` itself: 100 means one runnable task per processor, which
    // is textbook "fully utilised", and 200 is twice that. Not measured against this fleet — there
    // is no Linux host running in the lab — but these two are the definition of the unit rather
    // than a guess about a workload.
    (
        29,
        NETSNMP,
        "ucd_load_per_core",
        "above",
        Some(100.0),
        Some(200.0),
        3,
    ),
    // ── Routing ───────────────────────────────────────────────────────────────
    // `bgpPeerState`: 1=idle 2=connect 3=active 4=opensent 5=openconfirm 6=established, so the
    // bound sits between openconfirm and established and "critical" means "this peer is not up".
    // Critical only — there is no degraded BGP session, it is either established or it is not.
    // Dwell 3 because the transient states are exactly what a session walks through while coming
    // back, and one poll of `active` during a normal reconvergence is not an incident.
    (30, BGP, "bgp_peer_state", "below", None, Some(5.5), 3),
    // ── Fleet-wide, appended after the vendor block (ADR-110 Increment 6) ──────
    //
    // The interface walk ran out of budget before it asked for the columns this node is
    // configured to collect. Warning, not critical: the device is answering — ICMP, the
    // scalar GET and the optical probe are all fine — and what is broken is the
    // *collection*, so paging someone at 3am would be wrong. But leaving it silent is
    // what this increment exists to stop: measured on a 229-port switch, 17 of 18
    // configured columns went unasked for 14 days while the node read `ok`.
    //
    // 🚨 **0.5, not 1.0.** `below` is inclusive (`value <= bound`), so 1.0 would fire on
    // every healthy node in the fleet — the bug migration 0030 fixed for `http_up`.
    //
    // ⚠️ **`FLEET`, and it has no choice.** A profile-scoped default must name profiles
    // that actually collect the metric, and this one is emitted by the poller with no
    // catalogue row behind it — exactly like `snmp_up` two rows above.
    //
    // Dwell 3 rather than `snmp_up`'s 2: one truncated walk can be a transient load spike
    // on the device, and unlike a scalar GET this is a long conversation with many ways to
    // lose a single round trip. Three consecutive polls is the device, not the moment.
    (
        31,
        FLEET,
        yagra_common::METRIC_SNMP_WALK_COMPLETE,
        "below",
        Some(0.5),
        None,
        3,
    ),
    // ── Per memory pool (ADR-143 decision 8) ───────────────────────────────────────
    // The one default written from a named row. A Catalyst 2960S's `I/O` pool sat at 83.8–83.9% for
    // a week (measured on the PoC fleet, 2026-09-15) because it holds the packet buffers the switch
    // pre-allocates, so offset 24's 80/90 paged about it without end while the pool that runs out
    // in an incident, `Processor`, sat at 56%. At the same profile scope this rule wins for `I/O`
    // alone (`yagra_alert::rules::prefer_row_rules`) and offset 24 keeps every other pool.
    //
    // ⚠️ Only this one. The other pools measured — an ASA's DP System memory at 14% and a Huawei's
    // MPU boards — gave no reason to move a bound, and a default not written from a measurement is
    // a guess.
    (
        32,
        CISCO_IOS,
        "cisco_mem_used_pct",
        "above",
        Some(90.0),
        Some(95.0),
        3,
    ),
    // ── Wireless controllers (ADR-064) ─────────────────────────────────────────
    // The AP walk did not get every column, so no AP inventory was published this poll and the AP
    // list stopped refreshing (decision 9b). The only signal that the AP data has stopped arriving —
    // nothing else changes on screen, because nothing is concluded from absence.
    //
    // Warning, and 0.5 with dwell 3, for offset 31's reasons: the controller itself is answering,
    // `below` is inclusive so 1.0 would fire on every healthy controller, and one incomplete walk can
    // be a moment of load. ⚠️ Profile-scoped rather than fleet-wide, unlike offset 31, because this
    // metric does have a catalogue row — the AP-table template — and a vendor metric belongs on the
    // profiles that collect it (ADR-078 decision 1).
    (
        33,
        WLAN_CONTROLLERS,
        yagra_common::METRIC_WLAN_AP_WALK_COMPLETE,
        "below",
        Some(0.5),
        None,
        3,
    ),
    // ADR-064 Inc.F, F10 (the user's decision of 2026-09-21): a Cisco controller missing one of
    // the APs it serves. 1 or more is a warning — the comparison is inclusive — after three polls
    // in a row. Only the Cisco profile publishes the count; a Huawei AC keeps its down APs in its
    // table, where each one's own liveness says so (and R11 keeps AC-wide defaults off Huawei).
    (
        34,
        CISCO_WLAN_CONTROLLERS,
        yagra_common::METRIC_WLAN_CONTROLLER_APS_MISSING,
        "above",
        Some(1.0),
        None,
        3,
    ),
    // ADR-222 decisions 3 and 12: a running configuration left unsaved for four hours since its
    // last change. The bound IS the grace — the value counts seconds, and `above` is inclusive, so a
    // saved device (0) never fires. It tells a person; it does not gate automatic save, which saves
    // whatever a fetch finds unsaved (decision 13). Dwell 2 so one odd reading after a reload does
    // not page. Only the IOS profiles collect the two CISCO-CONFIG-MAN-MIB inputs.
    (
        35,
        CISCO_IOS,
        yagra_common::config_unsaved::METRIC,
        "above",
        Some(14400.0),
        None,
        2,
    ),
    // ADR-222 decision 4: the same rule where the save script compares running with startup after
    // each fetch. The reading counts from when the two were first seen to differ, so a change is
    // noticed only at the next fetch; it is then added to each SNMP poll. The four hours are the same.
    (
        36,
        UNSAVED_BY_CLI,
        yagra_common::config_unsaved::METRIC,
        "above",
        Some(14400.0),
        None,
        2,
    ),
    // ADR-280 decision 4 (the user's decision of 2026-12-03): the device's clock a minute or more
    // ahead of the poller's, or (with the lower bound in `DEFAULT_LOWER_BOUNDS`) a minute or more
    // behind. Warning only, no critical. Dwell 2 so one slow round trip cannot page. Only the
    // profiles whose health template reads a clock source.
    (
        37,
        DEVICE_CLOCK,
        yagra_common::device_clock::METRIC,
        "above",
        Some(60.0),
        None,
        2,
    ),
    // ADR-280 decision 7: the same rule for the Cisco wireless controller profile, which gained the
    // clock after offset 37 had already been seeded on running deployments.
    (
        38,
        DEVICE_CLOCK_CISCO_WLC,
        yagra_common::device_clock::METRIC,
        "above",
        Some(60.0),
        None,
        2,
    ),
    // ── Fleet-wide: the device restarted (ADR-048) ──────────────────────────────────────
    // Core computes the metric from any node's uptime, so like offset 31 it has no profile to be
    // scoped by. Dwell 1: it is an event that has already happened, not a level to wait out.
    (
        39,
        FLEET,
        yagra_common::device_restart::METRIC,
        "above",
        Some(1.0),
        None,
        1,
    ),
    // ── Fleet-wide: an access point left its static address (ADR-064 Inc.I) ─────────────
    // Core computes it from the controller's AP table, so no profile collects it; only an imported
    // AP has the metric.
    (
        40,
        FLEET,
        yagra_common::METRIC_WLAN_AP_ADDRESS_CHANGED,
        "above",
        Some(1.0),
        None,
        2,
    ),
    // ── A Cisco wireless controller's CPU and memory (ADR-298 decision 6) ───────────────
    // AireOS answers the `cisco_wlc_*` pair and the Catalyst 9800 the IOS-XE pair, never both, so
    // one controller has one CPU rule and one memory rule.
    (
        41,
        HEALTH_CISCO_WLC,
        "cisco_wlc_cpu_usage",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    // 90/95, not 80/90: an access point running the controller was measured at 80% while healthy.
    (
        42,
        HEALTH_CISCO_WLC,
        "cisco_wlc_mem_used_pct",
        "above",
        Some(90.0),
        Some(95.0),
        3,
    ),
    (
        43,
        HEALTH_CISCO_WLC,
        "cisco_cpu_5min",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
    (
        44,
        HEALTH_CISCO_WLC,
        "cisco_cemp_mem_used_pct",
        "above",
        Some(80.0),
        Some(90.0),
        3,
    ),
];

/// The lower side of a seeded default that bounds both sides (ADR-081), by offset: (offset,
/// warning_below, critical_below). A row named here is written with all four bounds, its own
/// warning/critical becoming the `*_above` pair; every other row keeps the legacy three columns
/// only, read back through `read_bounds`' fallback.
///
/// A table of its own for the reason `DEFAULT_ROW_MATCHES` is: only the two device-clock rows need it.
const DEFAULT_LOWER_BOUNDS: &[(usize, Option<f64>, Option<f64>)] =
    &[(37, Some(-60.0), None), (38, Some(-60.0), None)];

/// The lower bounds of the seeded default at `offset`, if it is bounded on both sides.
pub(super) fn default_lower_bounds(offset: usize) -> Option<(Option<f64>, Option<f64>)> {
    DEFAULT_LOWER_BOUNDS
        .iter()
        .find(|(o, ..)| *o == offset)
        .map(|(_, warning, critical)| (*warning, *critical))
}

/// The row-name pattern each seeded default carries, by offset (ADR-143). Absent means every row.
///
/// A table of its own rather than an eighth tuple element: thirty-two rows would each have gained a
/// `None` for the sake of one pattern, and every one of them is a line to get wrong. The test below
/// pins every offset named here to a row that exists.
const DEFAULT_ROW_MATCHES: &[(usize, &str)] = &[(32, "I/O")];

/// The row-name pattern of the seeded default at `offset`, if it has one.
pub(super) fn default_row_match(offset: usize) -> Option<&'static str> {
    DEFAULT_ROW_MATCHES
        .iter()
        .find(|(o, _)| *o == offset)
        .map(|(_, pattern)| *pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every profile-scoped default targets exactly the profiles that collect its metric.
    ///
    /// The target lists in `DEFAULT_THRESHOLDS` are literals; the real answer lives in
    /// `builtin_profiles()` × `builtin_templates()`. That is a mirror, so it gets a test rather
    /// than care (`extensibility.md` §2) — and it drifts silently in both directions. A profile
    /// that later gains `Cisco IOS/IOS-XE health` would collect `cisco_cpu_5min` and have no
    /// default rule for it; a name that is renamed here is dropped at seed time with nothing but
    /// a log line to say so. Both look like "the alert just never fired".
    #[test]
    fn the_seeded_vendor_defaults_target_exactly_the_profiles_that_collect_them() {
        use std::collections::BTreeSet;
        let templates = yagra_common::builtin_templates();
        let profiles = yagra_common::builtin_profiles();
        let mut checked = 0usize;
        let mut wrong: Vec<String> = Vec::new();
        for (offset, targets, metric, ..) in DEFAULT_THRESHOLDS {
            if targets.is_empty() {
                continue; // a fleet-wide row — there is nothing to derive it from
            }
            // What a rule on this metric actually needs collected. For a collected metric that is
            // the metric itself; for a derived one (ADR-105) it is **every input of its formula**,
            // and the answer has to be computed at the profile rather than the template level —
            // `ucd_load_per_core` divides a UCD-SNMP-MIB reading by a HOST-RESOURCES-MIB row count,
            // so no single template carries it and a template-level fold would find nothing.
            // `config_unsaved_seconds` has two sources (ADR-222 decision 4), one row each: the
            // CISCO-CONFIG-MAN-MIB pair, or the save script's comparison for a model that has one.
            // A row is the second kind when its profiles are fetched with such a model.
            let compares = |profile: &str| {
                yagra_common::oxidized_model::model_for_profile(profile)
                    .is_some_and(yagra_common::config_save::compares)
            };
            let by_cli = metric == yagra_common::config_unsaved::METRIC
                && targets.iter().any(|t| compares(t));
            let needs: Vec<&str> = match yagra_common::derived_metric::derived_node_metric(metric) {
                Some(d) => {
                    let [a, b] = d.formula.inputs();
                    if a == b {
                        vec![a]
                    } else {
                        vec![a, b]
                    }
                }
                // Computed at ingest from two vendor scalars and `sysUpTime` (ADR-222); the
                // vendor pair is what narrows it to a profile.
                None if metric == yagra_common::config_unsaved::METRIC => vec![
                    yagra_common::config_unsaved::RUNNING_CHANGED,
                    yagra_common::config_unsaved::STARTUP_CHANGED,
                ],
                None => vec![metric],
            };
            let publishes = |profile: &yagra_common::BuiltinProfile, want: &str| {
                templates.iter().any(|t| {
                    profile.templates.contains(&t.name)
                        && t.items.iter().any(|i| i.metric_name == want)
                })
            };
            let want: BTreeSet<&str> = profiles
                .iter()
                .filter(|p| {
                    if by_cli {
                        compares(p.name)
                    } else {
                        needs.iter().all(|m| publishes(p, m))
                    }
                })
                .map(|p| p.name)
                .collect();
            assert!(
                !want.is_empty(),
                "offset {offset}: no built-in profile collects everything {metric} needs                  ({needs:?}), so this rule is inert"
            );
            // These metrics are split across two rows (ADR-280 decision 7, ADR-298 decision 6: a
            // profile that gained the metric after the first row was seeded gets a row of its own).
            // The rows must not overlap, and together they must name exactly the collecting
            // profiles. Other metrics keep one row per target set (several are deliberately
            // overlapping, e.g. a row-pattern variant), so the union is taken for these only.
            let split = [
                yagra_common::device_clock::METRIC,
                "cisco_cpu_5min",
                "cisco_cemp_mem_used_pct",
            ];
            let same_kind = |o: &usize, _t: &[&str], m: &str| {
                split.contains(&metric) && m == metric && *o != offset
            };
            let mut got: BTreeSet<&str> = targets.iter().copied().collect();
            for (o, t, m, ..) in &DEFAULT_THRESHOLDS {
                if same_kind(o, t, m) {
                    for name in *t {
                        assert!(
                            got.insert(name),
                            "offset {o} ({metric}) names {name}, which another row already targets"
                        );
                    }
                }
            }
            if got != want {
                // Report EVERY mismatch, not the first. A metric can be published by several
                // vendor templates (`cisco_cpu_5min` is on IOS, IOS-XR, NX-OS and ASA), so a
                // hand-written list is usually wrong in more than one place at a time and one
                // failure per run would mean one round trip per list.
                wrong.push(format!(
                    "offset {offset} ({metric}):\n     have {got:?}\n     want {want:?}"
                ));
            }
            checked += 1;
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // Load-bearing: without it, a loop that stopped matching would skip every assertion above
        // and report success about nothing.
        assert_eq!(
            checked, 38,
            "thirty-eight of the defaults are profile-scoped"
        );
    }

    /// The seeded defaults that are fleet-wide are the ones that really are.
    ///
    /// ADR-078 decision 1. The ADR-075 argument for `global` — a profile-scoped rule cannot reach a
    /// node with no profile — applies to a rule about whether the node answered at all, and not to
    /// one about a vendor’s CPU register. This pins which side each row is on, because the cheap
    /// mistake when adding the next default is to copy the row above it.
    ///
    /// ⚠️ ADR-105 wrote a fifth (`hr_processor_load`) and took it back out: the standard SNMP set
    /// carries it, so the honest target list is all 52 profiles — but every vendor CPU metric in
    /// this table already has a default, and a fleet-wide rule would double each of them on any
    /// device that answers `hrProcessorLoad` as well. See the note above offset 24.
    #[test]
    fn only_the_genuinely_fleet_wide_defaults_are_global() {
        let fleet: Vec<&str> = DEFAULT_THRESHOLDS
            .iter()
            .filter(|(_, targets, ..)| targets.is_empty())
            .map(|(_, _, metric, ..)| *metric)
            .collect();
        assert_eq!(
            fleet,
            vec![
                yagra_alert::rules::LIVENESS,
                yagra_common::METRIC_SNMP_UP,
                "icmp_loss_pct",
                "icmp_rtt_ms",
                // Appended after the vendor block, so it is last here rather than fifth — the
                // offset is a primary key and inserting it beside its neighbours would re-key
                // every vendor rule (ADR-110 Increment 6).
                yagra_common::METRIC_SNMP_WALK_COMPLETE,
                // Computed by core for every node that reports an uptime (ADR-048).
                yagra_common::device_restart::METRIC,
                // Computed by core for an imported access point (ADR-064 Inc.I).
                yagra_common::METRIC_WLAN_AP_ADDRESS_CHANGED,
            ]
        );
    }

    /// The seeded offsets are dense and start at zero — the id IS the offset.
    ///
    /// A gap would not fail anything at runtime; it would just waste an id. A DUPLICATE would
    /// silently drop a rule, because the second insert hits `ON CONFLICT (id) DO NOTHING` and the
    /// deployment ends up with one fewer default than the table lists.
    #[test]
    fn every_seeded_default_has_its_own_offset_and_they_are_dense() {
        let offsets: Vec<usize> = DEFAULT_THRESHOLDS.iter().map(|(o, ..)| *o).collect();
        assert_eq!(offsets, (0..DEFAULT_THRESHOLDS.len()).collect::<Vec<_>>());
    }

    /// Every two-sided default names a row that exists, whose own bounds are its `above` side, and
    /// whose lower bounds sit below its upper ones — a band, never an inside (ADR-081).
    #[test]
    fn every_two_sided_default_is_a_band_around_an_above_row() {
        assert_eq!(
            DEFAULT_LOWER_BOUNDS.len(),
            2,
            "two two-sided defaults: the device clock, in two rows (ADR-280)"
        );
        for (offset, warning_below, critical_below) in DEFAULT_LOWER_BOUNDS {
            let (_, _, metric, direction, warning, critical, _) = DEFAULT_THRESHOLDS
                .iter()
                .find(|(o, ..)| o == offset)
                .unwrap_or_else(|| {
                    panic!("lower bounds name offset {offset}, which does not exist")
                });
            assert_eq!(*direction, "above", "offset {offset} ({metric})");
            assert!(
                warning_below.is_some() || critical_below.is_some(),
                "offset {offset}: a lower side with no bound"
            );
            for low in [warning_below, critical_below].into_iter().flatten() {
                for high in [warning, critical].into_iter().flatten() {
                    assert!(low < high, "offset {offset}: {low} is not below {high}");
                }
            }
        }
        // ADR-280 decision 4: a minute either way, warning only.
        assert_eq!(default_lower_bounds(37), Some((Some(-60.0), None)));
        assert_eq!(default_lower_bounds(38), Some((Some(-60.0), None)));
    }

    /// Every row pattern names a seeded default that exists, is scoped to profiles (a fleet-wide
    /// rule has no business picking one vendor's pool), is about a metric collected once per table
    /// row, and has a sibling at the same scope without a pattern — the rule it narrows (ADR-143).
    #[test]
    fn every_seeded_row_pattern_narrows_a_default_that_exists() {
        // Written out, like the profile-scoped count above: the loop below checks nothing over an
        // empty table, and a new pattern should be a deliberate edit to this number. (Not
        // `!is_empty()`: clippy 1.90, which flash-verify runs, refuses that on a constant.)
        assert_eq!(
            DEFAULT_ROW_MATCHES.len(),
            1,
            "one seeded row pattern: the Cisco IOS I/O pool (ADR-143 decision 8)"
        );
        for (offset, pattern) in DEFAULT_ROW_MATCHES {
            let (_, targets, metric, ..) = DEFAULT_THRESHOLDS
                .iter()
                .find(|(o, ..)| o == offset)
                .unwrap_or_else(|| {
                    panic!("row pattern {pattern:?} names offset {offset}, which does not exist")
                });
            assert!(
                !targets.is_empty(),
                "offset {offset}: a row pattern on a fleet-wide rule"
            );
            let derived =
                yagra_common::derived_metric::derived_node_metric(metric).unwrap_or_else(|| {
                    panic!("offset {offset}: {metric} is not a derived node metric")
                });
            assert!(
                derived.per_row,
                "offset {offset}: {metric} has no rows to pick from"
            );
            assert!(
                DEFAULT_THRESHOLDS.iter().any(|(o, t, m, ..)| o != offset
                    && m == metric
                    && t == targets
                    && default_row_match(*o).is_none()),
                "offset {offset}: no unpatterned {metric} rule at the same scope for it to narrow"
            );
            assert_eq!(default_row_match(*offset), Some(*pattern));
        }
    }
}
