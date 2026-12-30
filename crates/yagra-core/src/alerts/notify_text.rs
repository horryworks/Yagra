// SPDX-License-Identifier: AGPL-3.0-only
//! The built-in notification a **person** reads: JSM's alert and an email (ADR-194).
//!
//! Webhook and PagerDuty are read by programs, so their built-in body is the alert as JSON
//! (`alerts/notify.rs::json_notification`) and stays byte-identical; since ADR-196 their one-line
//! summary is this module's [`subject`]. JSM shows its `description` as plain
//! text and an email body is plain text, so for those two the JSON reached the reader verbatim.
//! This module writes what they get instead: a title naming the device, a body of one fact per
//! line, and JSM's `details` (its "extra properties" table).
//!
//! **Plain `format!`, never a template** (ADR-039 decision 3): this is also what a broken template
//! falls back to, and a fallback that runs through the machinery that just failed is not one.
//!
//! Everything here is pure. The facts are resolved by the caller; when they could not be, the
//! caller passes the facts `context_for` builds from the alert alone, which name the node by id.

use yagra_alert::{Alert, Subject};
use yagra_common::{AlertFacts, NotifyEvent};

/// The longest value put into one JSM `details` entry. JSM caps the whole map at 8,000 characters;
/// seventeen keys at this length, with their names, stay inside it.
pub(crate) const DETAIL_VALUE_MAX_CHARS: usize = 450;

/// Prefix of the test notification's text body (ADR-192 decision 1 / ADR-194 decision 5).
pub(crate) const TEST_BODY_LINE: &str = "This is a test notification from Yagra.";

/// A number as a person writes it: `97`, not `97.0`; `0.25`, not `0.25000000000000006`.
pub(crate) fn fmt_num(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.0}")
    } else {
        let s = format!("{v:.3}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        s.to_owned()
    }
}

/// A value of `metric` as a person reads it. A metric counted in seconds is a length of time, so
/// `1432330666` becomes `45y 152d 21h`: its three largest non-zero units, truncated, with the sign
/// kept (a clock behind the poller is negative). Under a minute it stays a number of seconds,
/// `-0.37s`. Everything else is [`fmt_num`].
pub(crate) fn fmt_metric_value(metric: &str, v: f64) -> String {
    use crate::tsdb::metric_meaning::{metric_unit, MetricUnit};
    if metric_unit(metric) != Some(MetricUnit::Counted("seconds")) || !v.is_finite() {
        return fmt_num(v);
    }
    let sign = if v < 0.0 { "-" } else { "" };
    let abs = v.abs();
    if abs < 60.0 {
        return format!("{sign}{}s", fmt_num(abs));
    }
    const UNITS: [(&str, u64); 5] = [
        ("y", 365 * 86_400),
        ("d", 86_400),
        ("h", 3_600),
        ("m", 60),
        ("s", 1),
    ];
    // Truncated, never rounded up: 3599 seconds is `59m 59s`, never `60m`. The three units from the
    // largest one present, a zero among them left out (`2h 5s`, not `2h 0m 5s`).
    let mut rest = abs.floor() as u64;
    let first = UNITS
        .iter()
        .position(|(_, secs)| rest >= *secs)
        .unwrap_or(UNITS.len() - 1);
    let mut parts = Vec::new();
    for (name, secs) in &UNITS[first..(first + 3).min(UNITS.len())] {
        let n = rest / secs;
        rest -= n * secs;
        if n > 0 {
            parts.push(format!("{n}{name}"));
        }
    }
    format!("{sign}{}", parts.join(" "))
}

/// The port as a person finds it: its name with the index beside it, or the index alone when the
/// name is not known (ADR-196 decision 6).
fn port(facts: &AlertFacts) -> Option<String> {
    let i = facts.ifindex?;
    Some(match facts.if_name.as_deref() {
        Some(name) => format!("{name} (ifIndex {i})"),
        None => format!("ifIndex {i}"),
    })
}

/// `: SNMP not responding`, `: Inbound utilization on Gi0/3`, or nothing for an alert with no name.
///
/// The numbers stay in the body and the details. Here they would not survive the editor's draft:
/// a template prints `97.0` where a person writes `97`, and the draft has to render this exactly.
fn breach_clause(facts: &AlertFacts) -> String {
    facts
        .alert_label()
        .map(|label| format!(": {label}"))
        .unwrap_or_default()
}

/// `1 node` / `3 nodes`.
fn nodes(n: usize) -> String {
    if n == 1 {
        "1 node".to_owned()
    } else {
        format!("{n} nodes")
    }
}

/// ` (+3 nodes grouped)` on a border's title, nothing on any other (ADR-270 decision 1).
fn grouped_clause(facts: &AlertFacts) -> String {
    if facts.grouped_count == 0 {
        String::new()
    } else {
        format!(" (+{} grouped)", nodes(facts.grouped_count))
    }
}

/// The title. The pool and Meraki organization sentences are the JSON built-in's, with the
/// subject's name in place of its id.
#[must_use]
pub(crate) fn subject(alert: &Alert, facts: &AlertFacts) -> String {
    let name = &facts.subject_name;
    match (&alert.subject, facts.event) {
        (Subject::Node(_), NotifyEvent::Fire) => {
            format!(
                "{} is {}{}{}",
                facts.node_label(),
                facts.state,
                breach_clause(facts),
                grouped_clause(facts)
            )
        }
        (Subject::Node(_), NotifyEvent::Update) => format!(
            "update: {} is {}, now with {} grouped",
            facts.node_label(),
            facts.state,
            nodes(facts.grouped_count)
        ),
        (Subject::Node(_), NotifyEvent::Resolve) => {
            format!("resolved: {} recovered", facts.node_label())
        }
        (Subject::Node(_), NotifyEvent::Suppress) => match facts.root_cause_name.as_deref() {
            Some(root) => format!(
                "rolled up: {} suppressed under upstream {root}",
                facts.node_label()
            ),
            None => format!(
                "rolled up: {} suppressed under upstream",
                facts.node_label()
            ),
        },
        (Subject::Pool(_), NotifyEvent::Fire) => {
            format!("poller pool \"{name}\" has no live poller — its nodes are not being monitored")
        }
        (Subject::Pool(_), NotifyEvent::Resolve) => {
            format!("resolved: poller pool \"{name}\" has a live poller again")
        }
        (Subject::Pool(_), NotifyEvent::Suppress) => {
            format!("rolled up: poller pool \"{name}\" suppressed")
        }
        // Unreachable: only a node's liveness alert has members (ADR-270). Spelled out for the
        // reason the pool's roll-up is.
        (Subject::Pool(_), NotifyEvent::Update) => {
            format!("update: poller pool \"{name}\" has no live poller")
        }
        (Subject::MerakiOrg(_), NotifyEvent::Fire) => format!(
            "Meraki organization {name}: the Dashboard API is not answering — its devices' states \
             are the last ones collected"
        ),
        (Subject::MerakiOrg(_), NotifyEvent::Resolve) => {
            format!("resolved: Meraki organization {name} is being collected again")
        }
        (Subject::MerakiOrg(_), NotifyEvent::Suppress) => {
            format!("rolled up: Meraki organization {name} suppressed")
        }
        // Unreachable, as the pool's update is.
        (Subject::MerakiOrg(_), NotifyEvent::Update) => {
            format!("update: Meraki organization {name}: the Dashboard API is not answering")
        }
        (Subject::CloudOrg(_), event) => cloud_org_title(name, event),
        (Subject::ConfigRemote, event) => config_remote_title(event),
    }
}

/// A cloud organization's title (ADR-299), by its name or, in the JSON built-in, by its id.
#[must_use]
pub(crate) fn cloud_org_title(org: &str, event: NotifyEvent) -> String {
    match event {
        NotifyEvent::Fire => format!(
            "Cloud organization {org}: its service is not answering — its devices' states are the \
             last ones collected"
        ),
        NotifyEvent::Resolve => {
            format!("resolved: cloud organization {org} is being collected again")
        }
        // Unreachable, as the config-backup destination's are.
        NotifyEvent::Suppress => format!("rolled up: cloud organization {org} suppressed"),
        NotifyEvent::Update => {
            format!("update: cloud organization {org}: its service is not answering")
        }
    }
}

/// The config-backup destination's title (ADR-210 stage 4 decision 33). The same in the JSON
/// built-in and here: there is one destination, so nothing needs resolving.
#[must_use]
pub(crate) fn config_remote_title(event: NotifyEvent) -> String {
    match event {
        NotifyEvent::Fire => {
            "config backups are not reaching their Git destination — they are kept on the box only"
                .to_owned()
        }
        NotifyEvent::Resolve => {
            "resolved: config backups are reaching their Git destination again".to_owned()
        }
        // Unreachable today: the alert is raised with no root cause, and roll-ups walk nodes.
        NotifyEvent::Suppress => "rolled up: config backup Git destination suppressed".to_owned(),
        // Unreachable for the same reason: only a node's outage has members (ADR-270).
        NotifyEvent::Update => {
            "update: config backups are not reaching their Git destination".to_owned()
        }
    }
}

/// The body: the title, a blank line, then one fact per line. A fact the alert does not carry is
/// left out rather than printed empty.
#[must_use]
pub(crate) fn body(alert: &Alert, facts: &AlertFacts) -> String {
    let mut lines: Vec<(&str, String)> = Vec::new();
    match &alert.subject {
        Subject::Node(_) => lines.push(("Node", facts.node_label())),
        Subject::Pool(_) => lines.push(("Poller pool", facts.subject_name.clone())),
        Subject::MerakiOrg(_) => lines.push(("Meraki organization", facts.subject_name.clone())),
        Subject::CloudOrg(_) => lines.push(("Cloud organization", facts.subject_name.clone())),
        Subject::ConfigRemote => lines.push(("Destination", facts.subject_name.clone())),
    }
    if let Some(g) = &facts.group {
        lines.push(("Folder", g.clone()));
    }
    if let Some(p) = &facts.profile {
        lines.push(("Profile", p.clone()));
    }
    if let Some(t) = &facts.title {
        lines.push(("Alert", t.clone()));
    }
    // The raw metric stays: it is what a rule names and what a mail filter written before ADR-196
    // matched in the title.
    if let Some(m) = &facts.metric {
        let mut v = m.clone();
        if let Some(value) = facts.value {
            v.push_str(&format!(" = {}", fmt_metric_value(m, value)));
        }
        if let (Some(dir), Some(t)) = (facts.direction.as_deref(), facts.threshold) {
            v.push_str(&format!(" (threshold: {dir} {})", fmt_metric_value(m, t)));
        }
        lines.push(("Metric", v));
    }
    if let Some(p) = port(facts) {
        lines.push(("Port", p));
    }
    if let Some(r) = &facts.row_name {
        lines.push(("Row", r.clone()));
    }
    lines.push(("Severity", facts.severity.clone()));
    lines.push(("State", facts.state.clone()));
    lines.push(("Since", facts.at.clone()));
    if !facts.tags.is_empty() {
        lines.push(("Tags", facts.tags.join(", ")));
    }
    if let Some(root) = &facts.root_cause_name {
        lines.push(("Rolled up under", root.clone()));
    }
    if facts.flapping {
        lines.push(("Flapping", "yes".to_owned()));
    }
    // ADR-270: the nodes grouped into this outage, one per line under their count. Marked with
    // "- " rather than indented, because free layout (ADR-199) strips an indent from a laid-out copy.
    if facts.grouped_count > 0 {
        let mut v = nodes(facts.grouped_count);
        for n in &facts.grouped_nodes {
            v.push_str(&format!("\n- {n}"));
        }
        let more = facts
            .grouped_count
            .saturating_sub(facts.grouped_nodes.len());
        if more > 0 {
            v.push_str(&format!("\n- ... and {more} more"));
        }
        lines.push(("Grouped", v));
    }
    lines.push(("Alert key", facts.dedup_key.clone()));
    if matches!(alert.subject, Subject::Node(_)) {
        lines.push(("Node ID", facts.node_id.clone()));
    }
    // Last, so the link is where a reader's eye ends up. Only once a WebUI address is set
    // (ADR-260), and only for a node: the other subjects have no page of that shape.
    if let Some(url) = &facts.node_url {
        lines.push(("Yagra", url.clone()));
    }

    let mut out = subject(alert, facts);
    out.push_str("\n\n");
    for (label, value) in lines {
        out.push_str(&format!("{:<10} {value}\n", format!("{label}:")));
    }
    out
}

/// JSM's `details` ("extra properties"), in a fixed order. Keys with no value are left out, and
/// each value is cut at [`DETAIL_VALUE_MAX_CHARS`] - which a `node_url` never reaches, because the
/// WebUI address is capped well below it (`api/webui_url.rs::MAX_WEBUI_URL_LEN`), so a link is
/// never cut into a broken one.
#[must_use]
pub(crate) fn details(facts: &AlertFacts) -> Vec<(String, String)> {
    let num = |v: Option<f64>| v.map(fmt_num);
    // ADR-270: `3: ap-01 (192.0.2.21), ...`, cut at the cap like every value here - the body
    // carries the whole list.
    let grouped = (facts.grouped_count > 0).then(|| {
        format!(
            "{}: {}",
            facts.grouped_count,
            facts.grouped_nodes.join(", ")
        )
    });
    let pairs: [(&str, Option<String>); 18] = [
        ("node", Some(facts.subject_name.clone())),
        ("address", facts.node_address.clone()),
        ("folder", facts.group.clone()),
        ("profile", facts.profile.clone()),
        ("alert", facts.title.clone()),
        ("metric", facts.metric.clone()),
        ("value", num(facts.value)),
        ("threshold", num(facts.threshold)),
        ("direction", facts.direction.clone()),
        ("port", facts.if_name.clone()),
        ("ifindex", facts.ifindex.map(|i| i.to_string())),
        ("row", facts.row_name.clone()),
        ("severity", Some(facts.severity.clone())),
        ("state", Some(facts.state.clone())),
        ("node_id", Some(facts.node_id.clone())),
        ("subject_kind", Some(facts.subject_kind.clone())),
        ("node_url", facts.node_url.clone()),
        ("grouped", grouped),
    ];
    pairs
        .into_iter()
        .filter_map(|(k, v)| {
            let v = v.filter(|v| !v.is_empty())?;
            Some((
                k.to_owned(),
                v.chars().take(DETAIL_VALUE_MAX_CHARS).collect(),
            ))
        })
        .collect()
}

/// The draft the template editor opens a JSM or email channel on: [`subject`] for a node alert,
/// written as a template (ADR-194 decision 6). Rendering it gives exactly what [`subject`] gives —
/// `alerts/notify.rs::every_builtin_subject_template_renders_the_builtin_subject` pins the two
/// together.
#[must_use]
pub(crate) const fn node_subject_template(event: NotifyEvent) -> &'static str {
    match event {
        NotifyEvent::Fire => concat!(
            "{{ node_label }} is {{ state }}",
            "{% if alert_label is defined %}: {{ alert_label }}{% endif %}",
            "{% if grouped_count == 1 %} (+1 node grouped)",
            "{% elif grouped_count %} (+{{ grouped_count }} nodes grouped){% endif %}"
        ),
        NotifyEvent::Update => concat!(
            "update: {{ node_label }} is {{ state }}, now with ",
            "{% if grouped_count == 1 %}1 node{% else %}{{ grouped_count }} nodes{% endif %}",
            " grouped"
        ),
        NotifyEvent::Resolve => "resolved: {{ node_label }} recovered",
        NotifyEvent::Suppress => concat!(
            "rolled up: {{ node_label }} suppressed under upstream",
            "{% if root_cause_name is defined %} {{ root_cause_name }}{% endif %}"
        ),
    }
}

/// [`body`] for a node alert, written as a template (ADR-197 decision 1): the draft the template
/// editor shows a JSM or email channel that has none, and what "edit a copy" puts in the code
/// editor. `alerts/notify.rs::every_builtin_body_template_renders_the_builtin_body` pins the two
/// together, so a line added to [`body`] and not here fails a test rather than an inbox.
///
/// Built with the same `{:<10}` padding [`body`] uses, so the column cannot drift by a space.
#[must_use]
pub(crate) fn node_body_template(event: NotifyEvent) -> String {
    fn line(label: &str, value: &str) -> String {
        format!("{:<10} {value}\n", format!("{label}:"))
    }
    fn when(cond: &str, label: &str, value: &str) -> String {
        format!("{{% if {cond} %}}{}{{% endif %}}", line(label, value))
    }
    let mut out = String::from(node_subject_template(event));
    out.push_str("\n\n");
    out.push_str(&line("Node", "{{ node_label }}"));
    out.push_str(&when("group is defined", "Folder", "{{ group }}"));
    out.push_str(&when("profile is defined", "Profile", "{{ profile }}"));
    out.push_str(&when("title is defined", "Alert", "{{ title }}"));
    out.push_str(&when(
        "metric is defined",
        "Metric",
        "{{ metric }}{% if value is defined %} = {{ value | number }}{% endif %}\
         {% if direction is defined and threshold is defined %} \
         (threshold: {{ direction }} {{ threshold | number }}){% endif %}",
    ));
    out.push_str(&when(
        "ifindex is defined",
        "Port",
        "{% if if_name is defined %}{{ if_name }} (ifIndex {{ ifindex }})\
         {% else %}ifIndex {{ ifindex }}{% endif %}",
    ));
    out.push_str(&when("row_name is defined", "Row", "{{ row_name }}"));
    out.push_str(&line("Severity", "{{ severity }}"));
    out.push_str(&line("State", "{{ state }}"));
    out.push_str(&line("Since", "{{ at }}"));
    out.push_str(&when("tags", "Tags", "{{ tags | join(\", \") }}"));
    out.push_str(&when(
        "root_cause_name is defined",
        "Rolled up under",
        "{{ root_cause_name }}",
    ));
    out.push_str(&when("flapping", "Flapping", "yes"));
    out.push_str(&when(
        "grouped_count",
        "Grouped",
        "{% if grouped_count == 1 %}1 node{% else %}{{ grouped_count }} nodes{% endif %}\
         {% for n in grouped_nodes %}\n- {{ n }}{% endfor %}\
         {% if grouped_count > grouped_nodes | length %}\n- ... and \
         {{ grouped_count - grouped_nodes | length }} more{% endif %}",
    ));
    out.push_str(&line("Alert key", "{{ dedup_key }}"));
    out.push_str(&line("Node ID", "{{ node_id }}"));
    out.push_str(&when("node_url is defined", "Yagra", "{{ node_url }}"));
    // minijinja drops one trailing newline from what it renders, and [`body`] ends in one.
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notify_facts::{context_for, preview_sample};
    use std::collections::HashMap;
    use yagra_common::PreviewSample;

    #[test]
    fn numbers_read_the_way_a_person_writes_them() {
        assert_eq!(fmt_num(97.0), "97");
        assert_eq!(fmt_num(0.25), "0.25");
        assert_eq!(fmt_num(-3.5), "-3.5");
        assert_eq!(fmt_num(1.0 / 3.0), "0.333");
        assert_eq!(fmt_num(f64::NAN), "NaN");
    }

    /// A clock decades out read `1.3G` on the alert list and `1432330665.782` in the mail. A
    /// metric counted in seconds is a length of time, and reads as one.
    #[test]
    fn a_value_in_seconds_reads_as_a_length_of_time() {
        let m = "device_clock_offset_seconds";
        assert_eq!(fmt_metric_value(m, 1_432_330_665.78), "45y 152d 21h");
        assert_eq!(fmt_metric_value(m, -828_285_645.13), "-26y 96d 15h");
        assert_eq!(fmt_metric_value(m, 60.0), "1m");
        assert_eq!(fmt_metric_value(m, 3_599.0), "59m 59s");
        assert_eq!(fmt_metric_value(m, 7_205.0), "2h 5s");
        assert_eq!(fmt_metric_value(m, -0.369_8), "-0.37s");
        assert_eq!(
            fmt_metric_value("config_unsaved_seconds", 90_000.0),
            "1d 1h"
        );
        // Any other unit is still a plain number.
        assert_eq!(fmt_metric_value("cpu_percent", 97.0), "97");
        assert_eq!(
            fmt_metric_value("not_a_metric", 1_432_330_665.0),
            "1432330665"
        );
    }

    #[test]
    fn a_threshold_title_names_the_device_and_the_metric() {
        let (alert, resolved) = preview_sample(PreviewSample::Threshold);
        let facts = context_for(&alert, NotifyEvent::Fire, &resolved);
        let s = subject(&alert, &facts);
        assert!(s.starts_with(&format!("{} (", facts.node_name)), "{s}");
        // The alert's name and the port's, never the raw metric (ADR-196).
        assert_eq!(
            s,
            "core-sw-01 (192.0.2.11) is critical: Inbound utilization on ifIndex 7"
        );
        assert!(!s.contains(facts.metric.as_deref().unwrap()), "{s}");
        let mut named = facts.clone();
        named.if_name = Some("Gi0/7".to_owned());
        assert!(subject(&alert, &named).ends_with("Inbound utilization on Gi0/7"));
        assert!(body(&alert, &named).contains("Port:      Gi0/7 (ifIndex 7)"));
        assert!(
            !s.contains(&facts.node_id),
            "the title names, never the uuid: {s}"
        );
    }

    #[test]
    fn an_unresolved_node_is_named_by_its_id_and_nothing_is_invented() {
        let (alert, _) = preview_sample(PreviewSample::Liveness);
        let facts = context_for(&alert, NotifyEvent::Fire, &HashMap::new());
        let s = subject(&alert, &facts);
        assert_eq!(
            s,
            format!(
                "{} is {}: Node not responding (+2 nodes grouped)",
                facts.node_id, facts.state
            )
        );
        let b = body(&alert, &facts);
        assert!(!b.contains("Folder:") && !b.contains("Profile:"), "{b}");
    }

    #[test]
    fn the_body_is_text_with_one_fact_per_line_and_never_json() {
        for sample in PreviewSample::ALL {
            let (alert, resolved) = preview_sample(sample);
            for event in NotifyEvent::ALL {
                let facts = context_for(&alert, event, &resolved);
                let b = body(&alert, &facts);
                assert!(
                    serde_json::from_str::<serde_json::Value>(&b).is_err(),
                    "{b}"
                );
                assert!(b.starts_with(&subject(&alert, &facts)), "{b}");
                assert!(
                    b.contains(&format!("Node:      {}", facts.node_name)),
                    "{b}"
                );
                assert!(b.contains(&facts.dedup_key), "{b}");
                assert!(!b.contains(": \n"), "no empty fact: {b}");
            }
        }
    }

    #[test]
    fn details_carry_the_facts_and_leave_out_what_is_absent() {
        let (alert, resolved) = preview_sample(PreviewSample::Threshold);
        let facts = context_for(&alert, NotifyEvent::Fire, &resolved);
        let d: HashMap<_, _> = details(&facts).into_iter().collect();
        assert_eq!(d["node"], facts.node_name);
        assert_eq!(d["address"], facts.node_address.clone().unwrap());
        assert_eq!(d["metric"], facts.metric.clone().unwrap());
        assert_eq!(d["subject_kind"], "node");

        let (alert, _) = preview_sample(PreviewSample::Liveness);
        let bare = context_for(&alert, NotifyEvent::Fire, &HashMap::new());
        let keys: Vec<String> = details(&bare).into_iter().map(|(k, _)| k).collect();
        for absent in ["address", "folder", "metric", "value", "threshold"] {
            assert!(!keys.iter().any(|k| k == absent), "{absent} in {keys:?}");
        }
    }

    /// A link appears in the body and the details only once an address is set (ADR-260), so a
    /// deployment that never sets one reads exactly what it read before.
    #[test]
    fn the_link_is_the_last_line_and_a_detail_only_when_an_address_is_set() {
        let (alert, resolved) = preview_sample(PreviewSample::Threshold);
        let mut facts = context_for(&alert, NotifyEvent::Fire, &resolved);
        let without = body(&alert, &facts);
        assert!(!without.contains("Yagra:"), "{without}");
        assert!(!details(&facts).iter().any(|(k, _)| k == "node_url"));

        crate::alerts::notify_facts::with_links(&mut facts, &alert, Some("https://example.com"));
        let url = facts.node_url.clone().expect("a node alert links");
        let with = body(&alert, &facts);
        assert_eq!(
            with.lines().last(),
            Some(format!("Yagra:     {url}").as_str()),
            "{with}"
        );
        assert!(
            with.starts_with(without.trim_end()),
            "only a line is added: {with}"
        );
        let d: HashMap<_, _> = details(&facts).into_iter().collect();
        assert_eq!(d["node_url"], url);
    }

    #[test]
    fn a_detail_value_is_cut_to_its_cap() {
        let (alert, resolved) = preview_sample(PreviewSample::Threshold);
        let mut facts = context_for(&alert, NotifyEvent::Fire, &resolved);
        facts.group = Some("あ".repeat(DETAIL_VALUE_MAX_CHARS + 10));
        let d: HashMap<_, _> = details(&facts).into_iter().collect();
        assert_eq!(d["folder"].chars().count(), DETAIL_VALUE_MAX_CHARS);
    }
}
