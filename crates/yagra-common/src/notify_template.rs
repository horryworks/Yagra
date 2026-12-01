// SPDX-License-Identifier: AGPL-3.0-only
//! The variable set a notification template may reference (ADR-039).
//!
//! An operator's subject/body override is rendered against exactly this vocabulary and nothing
//! else. Keeping the list here — rather than beside the renderer, or beside the UI's variable
//! palette — is the whole point: a template is written once and then executed months later during
//! an outage, so a variable that quietly stops being provided is a message that quietly stops
//! saying what it used to.
//!
//! Three properties this module exists to hold:
//!
//! **The context carries no secrets.** SNMP communities, v3 credentials, device logins and API
//! tokens never appear here (ADR-018, `security.md`). A template is operator-authored text that
//! renders into an email or an outbound webhook, which makes the context an export path;
//! `every_exposed_key_is_a_declared_variable` is what keeps a future field from riding along.
//!
//! **An absent fact is *undefined*, never a placeholder.** Optional values are skipped during
//! serialization rather than serialized as `null`, so minijinja sees an undefined name: `{{ value }}`
//! renders empty, `{{ value | default("n/a") }}` works, and `{% if value %}` branches. Serializing
//! `None` would print the literal `none` into somebody's email.
//!
//! **The list is the contract.** [`TEMPLATE_VARIABLES`] drives the API's variable catalogue and
//! therefore the WebUI palette. It is not documentation *about* the context; it is checked against
//! the context by the tests below.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Which point in an alert's life produced this notification.
///
/// Templates branch on it — a resolve usually wants different wording from a fire — so it is a
/// variable rather than a separate template field for each point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotifyEvent {
    /// A new problem alert fired.
    Fire,
    /// A previously-firing alert recovered.
    Resolve,
    /// A still-active alert was rolled up under an upstream root cause, so its incident is closed
    /// even though the node has not recovered.
    Suppress,
    /// More down nodes were rolled up into an outage whose border already paged (ADR-270): the
    /// same incident, told who is in it now.
    Update,
}

impl NotifyEvent {
    /// Every event, in lifecycle order.
    pub const ALL: [NotifyEvent; 4] = [
        NotifyEvent::Fire,
        NotifyEvent::Update,
        NotifyEvent::Resolve,
        NotifyEvent::Suppress,
    ];

    /// Stable lowercase token — the value of the `event` template variable.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            NotifyEvent::Fire => "fire",
            NotifyEvent::Resolve => "resolve",
            NotifyEvent::Suppress => "suppress",
            NotifyEvent::Update => "update",
        }
    }

    /// The inverse of [`Self::as_str`]: an exact token, or `None`.
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

impl fmt::Display for NotifyEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One name a notification template may reference.
#[derive(Debug, Clone, Copy, Serialize, utoipa::ToSchema)]
pub struct TemplateVariable {
    /// The name to write between `{{ }}`.
    pub name: &'static str,
    /// What the value means.
    pub description: &'static str,
    /// Whether every alert carries it. A variable that is not always present is *undefined* when
    /// absent: it renders as empty text, and `{{ name | default("…") }}` supplies a fallback.
    pub always_present: bool,
}

/// Every variable a notification template may reference (ADR-039).
///
/// The list an operator sees in the editor comes from here, so this is the one place a variable is
/// named — adding a field to the context without adding it here fails
/// `every_exposed_key_is_a_declared_variable`.
pub const TEMPLATE_VARIABLES: &[TemplateVariable] = &[
    TemplateVariable {
        name: "event",
        description: "Which point in the alert's life this is: fire, update (more nodes were \
                      grouped into an outage that already paged), resolve, or suppress.",
        always_present: true,
    },
    TemplateVariable {
        name: "subject_kind",
        description: "What the alert is about: `node`, or `pool` when Yagra is reporting that one \
                      of its own poller pools has stopped polling its nodes.",
        always_present: true,
    },
    TemplateVariable {
        name: "subject_name",
        description: "The subject's name — the node's display name, or the poller pool's name. \
                      Prefer this over node_name in a template that should read correctly for \
                      both kinds.",
        always_present: true,
    },
    TemplateVariable {
        name: "node_id",
        description:
            "The node's UUID, which survives a rename and is what an external tool should \
                      correlate on. For a non-node subject this is the subject's own identifier \
                      (`pool:<name>`), never a made-up UUID.",
        always_present: true,
    },
    TemplateVariable {
        name: "node_name",
        description: "The node's display name. Falls back to the UUID if the name cannot be read, \
                      and to the subject's identifier when the alert is not about a node.",
        always_present: true,
    },
    TemplateVariable {
        name: "node_label",
        description: "The node as the built-in text names it: its display name, with its address in brackets when the address differs from the name, e.g. core-sw-01 (192.0.2.11). Computed by Yagra, so a template need not compare node_name with node_address itself.",
        always_present: true,
    },
    TemplateVariable {
        name: "node_address",
        description: "The node's monitored address.",
        always_present: false,
    },
    TemplateVariable {
        name: "group",
        description: "The name of the inventory folder the node belongs to.",
        always_present: false,
    },
    TemplateVariable {
        name: "profile",
        description: "The name of the monitoring profile bound to the node.",
        always_present: false,
    },
    TemplateVariable {
        name: "tags",
        description: "The node's tags, as a list of labels — write `{{ tags | join(', ') }}` to \
                      print them, `{% if 'JAPAN' in tags %}` to branch on one, or \
                      `{{ tags | tojson }}` to put them all into a JSON body. Includes the labels \
                      the node inherits from its inventory folder and everything above it, so a \
                      label hung on one folder reaches every alert raised beneath it. Empty when \
                      the node carries none, and empty rather than absent when the alert is not \
                      about a node at all.",
        always_present: true,
    },
    TemplateVariable {
        name: "check_id",
        description: "The UUID of the check that fired.",
        always_present: true,
    },
    TemplateVariable {
        name: "dedup_key",
        description: "Stable identity for this alert, unchanged between its fire and its resolve. \
                      The same value Yagra sends as the PagerDuty dedup key and the JSM alias.",
        always_present: true,
    },
    TemplateVariable {
        name: "severity",
        description: "How serious the alert is: info, warning, critical, or unreachable (the node \
                      does not answer at all).",
        always_present: true,
    },
    TemplateVariable {
        name: "state",
        description: "The node state that committed: ok, warning, critical, unknown, unreachable, \
                      or maintenance.",
        always_present: true,
    },
    TemplateVariable {
        name: "metric",
        description: "The metric that breached, e.g. icmp_rtt_ms. Absent for an up/down \
                      (liveness) alert, which measures no metric.",
        always_present: false,
    },
    TemplateVariable {
        name: "title",
        description: "What the alert is called, in plain English — SNMP not responding rather than snmp_up, Node not responding for an up/down alert (ADR-196). The metric itself when Yagra has no name for it.",
        always_present: false,
    },
    TemplateVariable {
        name: "alert_label",
        description: "The alert as the built-in subject names it: its title, then the port it is about (on GigabitEthernet0/7, or on ifIndex 7 when the name is not known), then the table row in square brackets. Absent when the alert has no title.",
        always_present: false,
    },
    TemplateVariable {
        name: "value",
        description: "The observed sample that committed the transition. A number, so it can be \
                      compared and formatted. Absent unless a threshold was crossed.",
        always_present: false,
    },
    TemplateVariable {
        name: "threshold",
        description: "The bound that was crossed for this severity. Absent unless a threshold was \
                      crossed.",
        always_present: false,
    },
    TemplateVariable {
        name: "direction",
        description: "Which way the metric crossed its bound: above or below. Absent unless a \
                      threshold was crossed.",
        always_present: false,
    },
    TemplateVariable {
        name: "ifindex",
        description: "The SNMP ifIndex of the port that breached, for a metric collected once per \
                      interface. Absent when the alert is about the node as a whole. It is the \
                      index the device files the row under, not a front-panel position.",
        always_present: false,
    },
    TemplateVariable {
        name: "if_name",
        description: "The name of the port that breached, such as GigabitEthernet0/7, as the interface inventory calls it when the notification is sent. Absent when the alert is about no port or the port's name is not known.",
        always_present: false,
    },
    TemplateVariable {
        name: "row_name",
        description: "The name of the table row that breached — a memory pool, a CPU or a sensor, \
                      such as I/O or MPU Board 0 — for a metric collected once per row. Absent \
                      when the alert is about the node as a whole or about a port, or when the \
                      row has no name.",
        always_present: false,
    },
    TemplateVariable {
        name: "at",
        description: "When the transition committed, as an RFC 3339 timestamp in UTC.",
        always_present: true,
    },
    TemplateVariable {
        name: "at_unix_ms",
        description: "The same instant as milliseconds since the Unix epoch, for arithmetic.",
        always_present: true,
    },
    TemplateVariable {
        name: "flapping",
        description: "True if the node has been changing state rapidly, so this alert is damped.",
        always_present: true,
    },
    TemplateVariable {
        name: "root_cause_id",
        description:
            "The UUID of the upstream node this alert is attributed to. Absent unless the \
                      alert was rolled up.",
        always_present: false,
    },
    TemplateVariable {
        name: "root_cause_name",
        description: "The display name of that upstream node. Absent unless the alert was rolled \
                      up.",
        always_present: false,
    },
    TemplateVariable {
        name: "grouped_count",
        description: "How many other down nodes are grouped into this outage, so they were not \
                      paged on their own. 0 on every alert that is not an outage's border.",
        always_present: true,
    },
    TemplateVariable {
        name: "grouped_nodes",
        description: "Those nodes, as a list written the way node_label writes one node — write \
                      `{{ grouped_nodes | join(', ') }}` to print them. At most 200; \
                      grouped_count says how many there are in all. Empty when there are none.",
        always_present: true,
    },
    TemplateVariable {
        name: "node_url",
        description: "A link to the node's page in Yagra's WebUI. Absent until an administrator \
                      sets the WebUI address (Settings > Monitoring defaults), and for an alert \
                      that is not about a node.",
        always_present: false,
    },
    TemplateVariable {
        name: "yagra_url",
        description: "The address of Yagra's WebUI, with no trailing slash. Absent until an \
                      administrator sets it (Settings > Monitoring defaults).",
        always_present: false,
    },
];

/// The values a notification template renders against.
///
/// Flat by design: nested objects would let a template reach into a shape that then cannot change,
/// and every name here has to survive being written into somebody's template a year ago.
///
/// `Option` means *undefined*, not `null` — see the module docs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlertFacts {
    /// Lifecycle point (`fire` / `resolve` / `suppress`).
    pub event: NotifyEvent,
    /// What the alert is about: `node`, or `pool` for one of Yagra's own poller pools (ADR-009).
    pub subject_kind: String,
    /// The subject's display name — the node's name, or the pool's. Always present, which is what
    /// makes it the field a template should use when it must read correctly for both kinds.
    pub subject_name: String,
    /// The node's UUID, as text. For a non-node subject this is the subject's own identifier
    /// (`pool:<name>`) rather than a nil or invented UUID — see `notify_facts::context_for`.
    pub node_id: String,
    /// The node's display name, or the UUID when it could not be resolved.
    pub node_name: String,
    /// The node's monitored address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_address: Option<String>,
    /// The inventory folder's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The monitoring profile's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The check's UUID, as text.
    pub check_id: String,
    /// Stable alert identity, shared with the vendor dedup key / alias.
    pub dedup_key: String,
    /// `info` / `warning` / `critical` / `unreachable`.
    pub severity: String,
    /// `ok` / `warning` / `critical` / `unknown` / `unreachable` / `maintenance`.
    pub state: String,
    // The liveness sentinel is an internal check name, not a metric; the builder leaves this
    // `None` for an up/down alert rather than printing `__liveness__` into an operator's email.
    // Same call the RCA prompt makes (`rca/prompt.rs`).
    /// The metric that breached; `None` for a liveness alert.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metric: Option<String>,
    /// What the alert is called, in English (ADR-196) — the name a person reads instead of
    /// `metric`. Present for a liveness alert too ("Node not responding"), where `metric` is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The observed sample that committed the transition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// The bound crossed for this severity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    /// `above` / `below`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// The SNMP ifIndex of the port that breached, for a per-interface metric (ADR-076).
    //
    // The number rather than the port's name, because the alert engine has no inventory to
    // resolve one from and a name resolved later would be the name at *send* time, not at
    // breach time. The API responses carry the name beside this for display; a template that
    // wants to read like an operator does should print both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ifindex: Option<u32>,
    /// That port's name (`ifName`), as the interface inventory calls it at **send** time
    /// (ADR-196 decision 6) — see `ifindex` above for why the number is kept beside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub if_name: Option<String>,
    /// The name of the table row that breached — a memory pool, a CPU, a sensor — for a metric
    /// collected once per row (ADR-143). The name the row had when the alert fired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_name: Option<String>,
    /// RFC 3339 UTC timestamp of the transition.
    pub at: String,
    /// The same instant in milliseconds since the Unix epoch.
    pub at_unix_ms: i64,
    /// Whether the node is flapping.
    pub flapping: bool,
    /// The upstream node this alert is attributed to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_cause_id: Option<String>,
    /// That upstream node's display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_cause_name: Option<String>,
    /// The node's page in the WebUI (ADR-260): `{yagra_url}/nodes/{node_id}`. `None` when no
    /// WebUI address is set, or when the subject is not a node. Filled by the caller
    /// (`notify_facts::with_links`), never by `context_for`, which has no settings to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_url: Option<String>,
    /// The WebUI address an administrator set (ADR-260), with no trailing slash. `None` until one
    /// is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yagra_url: Option<String>,
    /// The node's **effective** labels (ADR-135 inc. 2): its own plus every one it inherits from
    /// its inventory folder and that folder's ancestors, minus any it excludes. Empty when it
    /// carries none, or when the subject is not a node.
    ///
    /// A flat list, so the "flat by design" rule above is no longer bent here at all — the map
    /// this used to be was the one nested value in this type, and its justification (the keys are
    /// the operator's own, so Yagra can never rename them) went away with the keys.
    ///
    /// 🚨 **Always present, never `Option`.** The renderer runs minijinja in `Lenient` mode, where
    /// an undefined *name* renders as empty text but **iterating or indexing undefined is an
    /// error** — so an `Option` would make `{% for t in tags %}` blow up the whole template (and
    /// fall back to the built-in text) on every node that has no labels, which is most of them.
    /// An empty list makes the same expression render nothing, which is what a reader expects.
    ///
    /// ⚠️ **A template written against the old map shape fails *quietly* rather than loudly.**
    /// `{{ tags.region }}` was an attribute access on a map; against a sequence Lenient resolves
    /// it to undefined and renders **empty text**. So an operator who wrote one gets a blank where
    /// a value used to be, with nothing in the logs. That is why this shipped with a release note
    /// rather than only a type change.
    #[serde(default)]
    pub tags: Vec<String>,
    /// How many down nodes are rolled up into this outage (ADR-270): 0 unless this is a border's
    /// fire or update. Counts every member, also past [`GROUPED_NODES_MAX`].
    #[serde(default)]
    pub grouped_count: usize,
    /// Those nodes, each written as [`Self::node_label`] writes one (`ap-01 (192.0.2.21)`), in the
    /// order the engine gives them, at most [`GROUPED_NODES_MAX`]. Strings rather than objects, by
    /// the "flat by design" rule above; and always present, for the reason `tags` is.
    #[serde(default)]
    pub grouped_nodes: Vec<String>,
}

/// How many grouped nodes a notification names (ADR-270 decision 1). An outage behind one border
/// can be a whole site, and a page that lists thousands is unreadable and past what JSM keeps;
/// `grouped_count` still says how many there are.
pub const GROUPED_NODES_MAX: usize = 200;

/// `name (address)` when the address says something the name does not, else the name: how the
/// built-in text writes a node (ADR-199).
#[must_use]
pub fn node_label_of(name: &str, address: Option<&str>) -> String {
    match address {
        Some(addr) if !addr.is_empty() && addr != name => format!("{name} ({addr})"),
        _ => name.to_owned(),
    }
}

/// The values Yagra computes from [`AlertFacts`] rather than reads (ADR-199): the phrases the
/// built-in text is assembled from, offered to a template so it does not have to rebuild them out
/// of comparisons and nested conditions.
///
/// Computed when a template is rendered, never stored beside the facts: `if_name` is filled in
/// after [`AlertFacts`] is built (`notify_facts::context_for`), so a label stored at build time
/// would name no port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DerivedFacts {
    /// See [`AlertFacts::node_label`].
    pub node_label: String,
    /// See [`AlertFacts::alert_label`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alert_label: Option<String>,
}

impl AlertFacts {
    /// `core-sw-01 (192.0.2.11)`: the name, with the address in brackets only when it says
    /// something the name does not.
    #[must_use]
    pub fn node_label(&self) -> String {
        node_label_of(&self.node_name, self.node_address.as_deref())
    }

    /// `Inbound utilization on Gi0/7`, `Memory pool usage [I/O]`: the alert's title (ADR-196) and
    /// where on the device it is. `None` for an alert with no title.
    #[must_use]
    pub fn alert_label(&self) -> Option<String> {
        let mut out = self.title.clone()?;
        match (self.if_name.as_deref(), self.ifindex) {
            (Some(name), Some(_)) => out.push_str(&format!(" on {name}")),
            (None, Some(i)) => out.push_str(&format!(" on ifIndex {i}")),
            (_, None) => {}
        }
        if let Some(row) = self.row_name.as_deref() {
            out.push_str(&format!(" [{row}]"));
        }
        Some(out)
    }

    /// Everything a template sees beyond the facts themselves.
    #[must_use]
    pub fn derived(&self) -> DerivedFacts {
        DerivedFacts {
            node_label: self.node_label(),
            alert_label: self.alert_label(),
        }
    }
}

/// The WebUI address the declared samples link to. The preview itself links to the address the
/// deployment has set, or to nothing; this one only makes the declared sample show every variable.
pub const SAMPLE_WEBUI_URL: &str = "https://yagra.example.com";

/// A representative alert for previewing a template before it is saved.
///
/// Fixed rather than sampled from live data: the preview has to work on a deployment with no
/// alerts, and an operator comparing two edits needs the input to have been the same both times.
/// Every optional variable is populated, so a preview shows the fullest form the template can take.
#[must_use]
pub fn sample_facts(event: NotifyEvent) -> AlertFacts {
    AlertFacts {
        event,
        subject_kind: "node".to_owned(),
        subject_name: "core-sw-01".to_owned(),
        node_id: "6f1c9d2a-0b3e-4a71-9c8d-2e5f7a1b4c60".to_owned(),
        node_name: "core-sw-01".to_owned(),
        node_address: Some("192.0.2.11".to_owned()),
        group: Some("Tokyo / Rack 3".to_owned()),
        profile: Some("Cisco switch".to_owned()),
        check_id: "b2a7e4c1-5d38-4f96-8a02-1c7d9e3b6f45".to_owned(),
        dedup_key: "yagra:6f1c9d2a-0b3e-4a71-9c8d-2e5f7a1b4c60:\
                    b2a7e4c1-5d38-4f96-8a02-1c7d9e3b6f45:critical"
            .to_owned(),
        severity: "critical".to_owned(),
        state: "critical".to_owned(),
        // A **per-interface** threshold breach, deliberately: this is now the fullest form an
        // alert can take (it is the only one that populates `ifindex` as well as the four breach
        // variables), and the doc above promises the sample shows the fullest form. It used to be
        // `icmp_rtt_ms above 200`, which cannot carry a port — leaving `ifindex` unrendered in
        // every preview, i.e. invisible to the operator writing the template that needs it.
        metric: Some("if_in_util_pct".to_owned()),
        title: Some("Inbound utilization".to_owned()),
        value: Some(94.2),
        threshold: Some(90.0),
        direction: Some("above".to_owned()),
        ifindex: Some(7),
        if_name: Some("GigabitEthernet0/7".to_owned()),
        // Absent, and necessarily: a port alert is not a table-row alert, and the two are never
        // both set on one alert. A template that wants either reads both.
        row_name: None,
        // `at` and `at_unix_ms` are the same instant, and the preview shows both — a mismatch is
        // the kind of thing an operator notices and then distrusts the whole preview over.
        // `the_preview_sample_states_one_instant_two_ways` pins them together.
        //
        // The offset is spelled `+00:00`, not `Z`, because that is what `chrono`'s `to_rfc3339`
        // emits on the real path: a sample that showed `Z` would advertise a format Yagra never
        // sends. `the_preview_sample_is_the_declared_sample` is what caught that.
        at: "2026-08-04T09:41:07+00:00".to_owned(),
        at_unix_ms: 1_785_836_467_000,
        flapping: false,
        root_cause_id: Some("d41f8b06-7c25-4e93-b0a8-5f6c2d19e874".to_owned()),
        root_cause_name: Some("edge-rtr-01".to_owned()),
        node_url: Some(format!(
            "{SAMPLE_WEBUI_URL}/nodes/6f1c9d2a-0b3e-4a71-9c8d-2e5f7a1b4c60"
        )),
        yagra_url: Some(SAMPLE_WEBUI_URL.to_owned()),
        // Two, not one: a template that writes `{{ tags | join(', ') }}` or `{{ tags | tojson }}`
        // renders differently for a one-element list than for a real one (the separator), and the
        // preview exists so the operator sees what will actually be sent.
        tags: vec!["JAPAN".to_owned(), "core".to_owned()],
        // A port's threshold alert groups nothing: only a node that is down is an outage's
        // border (ADR-270). The node-down sample carries them.
        grouped_count: 0,
        grouped_nodes: Vec::new(),
    }
}

/// Which representative alert a template preview renders against (ADR-039 Inc.2).
///
/// Two, because the one thing a single sample cannot show is a template meeting an alert that
/// lacks a fact: the editor's "leave this line out when the value is missing" exists for exactly
/// that alert, and an operator cannot trust it without seeing it happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSample {
    /// A per-interface threshold breach, with every optional fact present ([`sample_facts`]).
    #[default]
    Threshold,
    /// An up/down alert: no metric, value, threshold, direction or port
    /// ([`liveness_sample_facts`]).
    Liveness,
}

impl PreviewSample {
    /// Every sample, in the order the editor offers them.
    pub const ALL: [PreviewSample; 2] = [PreviewSample::Threshold, PreviewSample::Liveness];

    /// Stable lowercase token, the same spelling serde uses.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            PreviewSample::Threshold => "threshold",
            PreviewSample::Liveness => "liveness",
        }
    }
}

/// The node-down alert a template preview renders against: the same node as [`sample_facts`],
/// reported unreachable, with none of the breach facts an up/down alert never carries.
///
/// Production code, unlike [`minimal_facts`]: the preview serves it. It keeps the node's address,
/// folder, profile, labels and upstream, because those are facts a real node-down alert has —
/// only what a liveness check cannot measure is absent.
#[must_use]
pub fn liveness_sample_facts(event: NotifyEvent) -> AlertFacts {
    AlertFacts {
        state: "unreachable".to_owned(),
        // Node-down is the one alert with the top severity (ADR-277), so its preview shows it and
        // the dedup key it really sends.
        severity: "unreachable".to_owned(),
        dedup_key: "yagra:6f1c9d2a-0b3e-4a71-9c8d-2e5f7a1b4c60:\
                    b2a7e4c1-5d38-4f96-8a02-1c7d9e3b6f45:unreachable"
            .to_owned(),
        metric: None,
        // An up/down alert has no metric but does have a name.
        title: Some("Node not responding".to_owned()),
        value: None,
        threshold: None,
        direction: None,
        ifindex: None,
        if_name: None,
        row_name: None,
        // Two, for the reason `tags` has two: a `join` renders differently for one. Only on a
        // fire and an update, the two notifications a border's members ride on (ADR-270).
        grouped_count: if grouped_event(event) { 2 } else { 0 },
        grouped_nodes: if grouped_event(event) {
            vec![
                "ap-01 (192.0.2.21)".to_owned(),
                "ap-02 (192.0.2.22)".to_owned(),
            ]
        } else {
            Vec::new()
        },
        ..sample_facts(event)
    }
}

/// Whether a notification at `event` names the nodes grouped into its outage (ADR-270): a fire
/// and an update do; a resolve and a roll-up close something and name none.
#[must_use]
pub const fn grouped_event(event: NotifyEvent) -> bool {
    matches!(event, NotifyEvent::Fire | NotifyEvent::Update)
}

/// The declared facts of one preview sample.
#[must_use]
pub fn preview_facts(event: NotifyEvent, sample: PreviewSample) -> AlertFacts {
    match sample {
        PreviewSample::Threshold => sample_facts(event),
        PreviewSample::Liveness => liveness_sample_facts(event),
    }
}

/// The same alert with every optional fact absent — a liveness fire on a node with no group,
/// no profile and no upstream. Used by the tests to prove which variables survive that.
#[must_use]
pub fn minimal_facts(event: NotifyEvent) -> AlertFacts {
    AlertFacts {
        node_address: None,
        group: None,
        profile: None,
        metric: None,
        title: None,
        value: None,
        threshold: None,
        direction: None,
        ifindex: None,
        if_name: None,
        row_name: None,
        root_cause_id: None,
        root_cause_name: None,
        node_url: None,
        yagra_url: None,
        // Empty rather than inherited from the sample. `tags` is always *present*, so this is not
        // an "optional fact" in the serialization sense — but a node with no folder is exactly the
        // node that inherits no labels either, and this fixture is what proves
        // `{% for t in tags %}` renders nothing instead of erroring on one (see the field's doc).
        tags: Vec::new(),
        // Empty for the reason `tags` is: a node that is no outage's border, the common case.
        grouped_count: 0,
        grouped_nodes: Vec::new(),
        ..sample_facts(event)
    }
}

/// The same alert about a **table row** instead of a port (ADR-143) — the one fact
/// [`sample_facts`] cannot carry, because a port alert and a row alert never share an alert.
///
/// The catalogue promises every variable resolves against *a* sample; `row_name` is the only one
/// whose sample has to be this one. The tests check the union of the two, so a variable that
/// resolves against neither still fails.
///
/// Test-only: the notification preview serves [`sample_facts`], and nothing in production asks
/// for a row-scoped sample. Behind `test-util` rather than in a test module because the renderer's
/// tests in `yagra-core` need it too.
#[cfg(any(test, feature = "test-util"))]
#[must_use]
pub fn sample_row_facts(event: NotifyEvent) -> AlertFacts {
    AlertFacts {
        metric: Some("cisco_mem_pool_used_pct".to_owned()),
        title: Some("Memory pool usage".to_owned()),
        value: Some(83.9),
        threshold: Some(80.0),
        direction: Some("above".to_owned()),
        ifindex: None,
        if_name: None,
        row_name: Some("I/O".to_owned()),
        ..sample_facts(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn object_keys(value: serde_json::Value) -> BTreeSet<String> {
        match value {
            serde_json::Value::Object(map) => map.keys().cloned().collect(),
            other => panic!("facts must serialize to an object, got {other:?}"),
        }
    }

    /// What a template sees: the facts and the values derived from them, as the renderer merges
    /// them (`notify_render::render_field`).
    fn keys(facts: &AlertFacts) -> BTreeSet<String> {
        let mut out = object_keys(serde_json::to_value(facts).expect("facts serialize"));
        let derived =
            object_keys(serde_json::to_value(facts.derived()).expect("derived serialize"));
        assert!(
            out.is_disjoint(&derived),
            "a derived value shadows a fact of the same name"
        );
        out.extend(derived);
        out
    }

    fn declared() -> BTreeSet<String> {
        TEMPLATE_VARIABLES
            .iter()
            .map(|v| v.name.to_owned())
            .collect()
    }

    #[test]
    fn every_event_round_trips_through_its_token_and_through_serde() {
        for e in NotifyEvent::ALL {
            assert_eq!(NotifyEvent::from_token(e.as_str()), Some(e));
            assert_eq!(
                serde_json::to_string(&e).unwrap(),
                format!("\"{}\"", e.as_str())
            );
        }
        assert_eq!(NotifyEvent::from_token("Fire"), None);
    }

    #[test]
    fn every_preview_sample_round_trips_through_its_token_and_through_serde() {
        for sample in PreviewSample::ALL {
            let json = serde_json::to_value(sample).expect("serializes");
            assert_eq!(json, serde_json::json!(sample.as_str()));
            let back: PreviewSample = serde_json::from_value(json).expect("deserializes");
            assert_eq!(back, sample);
        }
        assert_eq!(PreviewSample::default(), PreviewSample::Threshold);
    }

    /// The liveness sample exists to show a template meeting the facts an up/down alert lacks, so
    /// it must lack exactly those and keep everything else the node has.
    #[test]
    fn the_liveness_sample_lacks_only_what_a_liveness_check_cannot_measure() {
        let full = keys(&sample_facts(NotifyEvent::Fire));
        let live = keys(&liveness_sample_facts(NotifyEvent::Fire));
        let missing: BTreeSet<&str> = full.difference(&live).map(String::as_str).collect();
        assert_eq!(
            missing,
            BTreeSet::from([
                "direction",
                "if_name",
                "ifindex",
                "metric",
                "threshold",
                "value"
            ])
        );
        assert_eq!(
            liveness_sample_facts(NotifyEvent::Fire).state,
            "unreachable"
        );
        for event in NotifyEvent::ALL {
            assert_eq!(
                preview_facts(event, PreviewSample::Threshold),
                sample_facts(event)
            );
            assert_eq!(
                preview_facts(event, PreviewSample::Liveness),
                liveness_sample_facts(event)
            );
        }
    }

    #[test]
    fn the_labels_read_the_way_the_built_in_subject_writes_them() {
        let f = sample_facts(NotifyEvent::Fire);
        assert_eq!(f.node_label(), "core-sw-01 (192.0.2.11)");
        assert_eq!(
            f.alert_label().as_deref(),
            Some("Inbound utilization on GigabitEthernet0/7")
        );
        let unnamed = AlertFacts {
            if_name: None,
            ..f.clone()
        };
        assert_eq!(
            unnamed.alert_label().as_deref(),
            Some("Inbound utilization on ifIndex 7")
        );
        assert_eq!(
            sample_row_facts(NotifyEvent::Fire).alert_label().as_deref(),
            Some("Memory pool usage [I/O]")
        );
        let same = AlertFacts {
            node_address: Some("core-sw-01".to_owned()),
            ..f.clone()
        };
        assert_eq!(same.node_label(), "core-sw-01");
        let min = minimal_facts(NotifyEvent::Fire);
        assert_eq!(min.node_label(), "core-sw-01");
        assert_eq!(min.alert_label(), None);
    }

    /// The catalogue and the context are one list written twice unless this holds. A variable the
    /// palette offers but the context never provides renders as empty text and looks like a Yagra
    /// bug; a fact the context carries but the catalogue omits is undiscoverable.
    #[test]
    fn every_exposed_key_is_a_declared_variable() {
        let mut exposed = keys(&sample_facts(NotifyEvent::Fire));
        exposed.extend(keys(&sample_row_facts(NotifyEvent::Fire)));
        assert_eq!(exposed, declared());
    }

    /// The `always_present` flag is what the editor uses to tell an operator which names need a
    /// `| default(…)`. It is a claim about the data, so it is checked against the data.
    #[test]
    fn always_present_variables_survive_an_alert_with_nothing_optional() {
        let present = keys(&minimal_facts(NotifyEvent::Fire));
        for v in TEMPLATE_VARIABLES {
            assert_eq!(
                present.contains(v.name),
                v.always_present,
                "`{}` is declared always_present={} but is {} on a minimal alert",
                v.name,
                v.always_present,
                if present.contains(v.name) {
                    "present"
                } else {
                    "absent"
                }
            );
        }
    }

    /// An absent fact must reach the engine as *undefined*, not as `null`. `null` renders as the
    /// literal text `none`, which is what an operator would find in their inbox.
    #[test]
    fn an_absent_fact_is_omitted_rather_than_serialized_as_null() {
        let facts = minimal_facts(NotifyEvent::Resolve);
        let json = serde_json::to_value(&facts).unwrap();
        let derived = serde_json::to_value(facts.derived()).unwrap();
        for j in [&json, &derived] {
            assert!(
                !j.as_object().unwrap().values().any(|v| v.is_null()),
                "no context value may be null: {j}"
            );
        }
        assert!(json.get("value").is_none());
    }

    /// Numbers stay numbers: `{% if value > threshold %}` has to work, and a stringified value
    /// would compare lexicographically without anybody noticing.
    #[test]
    fn numeric_facts_serialize_as_numbers() {
        let json = serde_json::to_value(sample_facts(NotifyEvent::Fire)).unwrap();
        assert!(json["value"].is_number());
        assert!(json["threshold"].is_number());
        assert!(json["at_unix_ms"].is_number());
        assert!(json["flapping"].is_boolean());
    }

    /// Every variable has to be usable inside `{{ }}`, and every description has to say something.
    #[test]
    fn declared_variables_are_usable_names_with_real_descriptions() {
        let mut seen = BTreeSet::new();
        for v in TEMPLATE_VARIABLES {
            assert!(
                seen.insert(v.name),
                "`{}` is declared twice in TEMPLATE_VARIABLES",
                v.name
            );
            assert!(
                !v.name.is_empty()
                    && v.name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                    && !v.name.starts_with(|c: char| c.is_ascii_digit()),
                "`{}` is not a plain snake_case identifier",
                v.name
            );
            assert!(
                v.description.trim().len() >= 20,
                "`{}` does not describe what its value means",
                v.name
            );
            // A line break in the literal without its `\` keeps the next line's indentation.
            assert!(
                !v.description.contains("  "),
                "`{}`'s description carries a run of spaces: a continuation lost its `\\`",
                v.name
            );
        }
    }

    /// Keys that must NEVER reach a template (ADR-018 / `security.md`). Same list and same
    /// exact-match discipline as `mcp/dto.rs`'s canary — substring matching would flag `dedup_key`
    /// and get itself deleted. If a future field addition reintroduces one, this fails the build.
    const FORBIDDEN_KEYS: &[&str] = &[
        "credential",
        "community",
        "password",
        "token",
        "pool",
        "auth_key",
        "priv_key",
        "secret",
    ];

    /// The context is an export path — it renders straight into outbound email and webhooks, so a
    /// field that leaks here leaves the deployment. Checked against the serialized context rather
    /// than the catalogue, because the context is what actually ships.
    #[test]
    fn no_credential_material_is_reachable_from_a_template() {
        for event in NotifyEvent::ALL {
            for name in keys(&sample_facts(event)) {
                assert!(
                    !FORBIDDEN_KEYS.contains(&name.as_str()),
                    "forbidden key {name:?} is reachable from a notification template"
                );
            }
        }
    }
}
