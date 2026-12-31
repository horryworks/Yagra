// SPDX-License-Identifier: AGPL-3.0-only
//! Alert identity: dedup and grouping keys.
//!
//! Dedup collapses duplicate alerts for the same `(subject, check, severity)`; grouping rolls
//! related alerts up under their root-cause node so a parent outage shows as one incident
//! plus its children, not N pages (ADR-015). The alert *lifecycle* is then forwarded to an
//! external tool — Yagra owns the quality, not the escalation.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use yagra_common::{CheckId, Direction, IfIndex, NodeId, NodeState, Severity};

/// Prefix distinguishing a pool subject from a node subject in the flat string form.
///
/// A `NodeId` renders as a bare hyphenated UUID, which contains no `:`, so the two forms
/// cannot collide in either direction.
const POOL_PREFIX: &str = "pool:";

/// Prefix that marks a Meraki-organization subject in its flat string form (ADR-164 decision 18).
///
/// Whether it is checked before or after the pool prefix is irrelevant — neither is a prefix of the
/// other — but a pool may be *named* anything, including `meraki_org:…`; that name is still read as
/// a pool because it arrives behind `pool:`.
const MERAKI_ORG_PREFIX: &str = "meraki_org:";

/// The same for another cloud service's organization (ADR-299).
const CLOUD_ORG_PREFIX: &str = "cloud_org:";

/// The flat form of the config-backup destination subject (ADR-210 stage 4 decision 33). There is
/// one destination per deployment, so the subject carries nothing and its flat form is a word, not
/// a prefix. It contains `_` and no `-`, so it cannot be read as a UUID, and it is not a prefix of
/// either form above.
const CONFIG_REMOTE_FORM: &str = "config_remote";

/// Namespace for the UUIDv5 identities non-node subjects are stored under.
///
/// A fixed literal rather than a derived value so it is `const` and can never move: every row in
/// `alert_history` written for a pool is keyed by a name hashed under this, so changing it would
/// orphan every stored pool alert. The bytes spell
/// `YAGRA_SUBJECT_ID`, which is only a mnemonic — nothing reads them back.
const SUBJECT_NAMESPACE: uuid::Uuid =
    uuid::Uuid::from_u128(0x5941_4752_415f_5355_424a_4543_545f_4944);

/// Which kind of thing an alert is about: a monitored `node`; a poller `pool`, when Yagra is
/// reporting on its own polling coverage; a `meraki_org`, when the Dashboard API has stopped
/// answering the collects of a whole Cisco Meraki organization; a `cloud_org`, when another cloud
/// service has stopped answering for a whole organization; or a `config_remote`, when config backups
/// cannot be pushed to their Git repository.
//
// This doc comment is published verbatim to API clients (ADR-035), so the internal note goes here:
// the value is both a database column and a JSON field, produced by two different mechanisms, and
// `every_subject_kind_round_trips_through_its_token_and_through_serde` is what pins them together
// (`testing.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubjectKind {
    /// A monitored node.
    Node,
    /// A poller pool.
    Pool,
    /// A Cisco Meraki organization (ADR-164 decision 18).
    MerakiOrg,
    /// An organization of another cloud service (ADR-299).
    CloudOrg,
    /// The Git repository config backups are pushed to (ADR-210 stage 4 decision 33).
    ConfigRemote,
}

impl SubjectKind {
    /// Every kind, for exhaustive iteration in tests and UI enumerations.
    ///
    /// 🚨 **The compiler does not check this list**, and leaving a kind out is not cosmetic:
    /// [`Self::from_token`] walks it, so a kind missing here is a stored row nothing can read
    /// back. Such an alert is never restored after a restart, which means nothing owns it and
    /// nothing can close it. `every_subject_kind_is_listed` is what holds the list to the enum.
    pub const ALL: [Self; 5] = [
        Self::Node,
        Self::Pool,
        Self::MerakiOrg,
        Self::CloudOrg,
        Self::ConfigRemote,
    ];

    /// The stored/serialized token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Pool => "pool",
            Self::MerakiOrg => "meraki_org",
            Self::CloudOrg => "cloud_org",
            Self::ConfigRemote => "config_remote",
        }
    }

    /// Parse a stored token. `None` for anything a newer core may have written.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == token)
    }
}

/// What an alert is about.
///
/// Almost every alert is about a monitored node. Yagra also alerts on its **own** monitoring
/// coverage — a poller pool that has nodes but no live poller means those nodes are not being
/// polled at all — and that condition has no node to hang off.
//
// Why a sum type rather than a synthetic node id: `api/scope.rs`'s `allows_node` resolves a
// node's folder group through `AlertManager::node_folder_group`, which answers `None` for an id
// the config snapshot has never seen, and `ScopeSet::allows` is fail-closed. A synthetic id would
// therefore be refused for every group-scoped operator — hiding the alert from precisely the
// person responsible for the site that went dark — while remaining visible to unrestricted ones.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Subject {
    /// A monitored node.
    Node(NodeId),
    /// A poller pool, named. Used by coverage alerts about Yagra's own polling.
    Pool(String),
    /// A Cisco Meraki organization, by the id of its `meraki_orgs` row (ADR-164 decision 18). One alert
    /// stands for the whole organization when the Dashboard API stops answering its collects:
    /// the devices did not fail, so no node is what the alert is about.
    ///
    /// A specific variant rather than a general "integration" one on purpose — every exhaustive
    /// match below asks a question (who may see it, what it is called, where it is stored) whose
    /// answer differs per integration, and a general variant would answer them all once, wrongly
    /// for the next one. Identified by id rather than by name: a rename must not change the
    /// dedup key, or a renamed organization would leave one alert open and raise a second.
    MerakiOrg(uuid::Uuid),
    /// An organization of another cloud service, by the id of its `cloud_orgs` row (ADR-299). Like a
    /// Meraki one in everything but its words. One variant for every service: the answers to the
    /// matches below do not differ between them, and the organization's row names its service.
    CloudOrg(uuid::Uuid),
    /// The Git repository the deployment pushes its config backups to (ADR-210 stage 4 decision
    /// 33). One per deployment, so nothing identifies it: the push failing is about Yagra's own
    /// copy leaving the box, not about any device.
    ConfigRemote,
}

impl Subject {
    /// The node this is about, or `None` for a non-node subject.
    #[must_use]
    pub const fn node(&self) -> Option<NodeId> {
        match self {
            Self::Node(n) => Some(*n),
            Self::Pool(_) | Self::MerakiOrg(_) | Self::CloudOrg(_) | Self::ConfigRemote => None,
        }
    }

    /// Whether this subject is exactly `node`.
    #[must_use]
    pub fn is_node(&self, node: NodeId) -> bool {
        matches!(self, Self::Node(n) if *n == node)
    }

    /// The pool this is about, or `None` for a node subject.
    #[must_use]
    pub fn pool(&self) -> Option<&str> {
        match self {
            Self::Pool(p) => Some(p.as_str()),
            Self::Node(_) | Self::MerakiOrg(_) | Self::CloudOrg(_) | Self::ConfigRemote => None,
        }
    }

    /// The Meraki organization this is about, or `None` for any other subject.
    #[must_use]
    pub const fn meraki_org(&self) -> Option<uuid::Uuid> {
        match self {
            Self::MerakiOrg(org) => Some(*org),
            Self::Node(_) | Self::Pool(_) | Self::CloudOrg(_) | Self::ConfigRemote => None,
        }
    }

    /// The cloud organization this is about, or `None` for any other subject.
    #[must_use]
    pub const fn cloud_org(&self) -> Option<uuid::Uuid> {
        match self {
            Self::CloudOrg(org) => Some(*org),
            Self::Node(_) | Self::Pool(_) | Self::MerakiOrg(_) | Self::ConfigRemote => None,
        }
    }

    /// Which kind of subject this is.
    #[must_use]
    pub const fn kind(&self) -> SubjectKind {
        match self {
            Self::Node(_) => SubjectKind::Node,
            Self::Pool(_) => SubjectKind::Pool,
            Self::MerakiOrg(_) => SubjectKind::MerakiOrg,
            Self::CloudOrg(_) => SubjectKind::CloudOrg,
            Self::ConfigRemote => SubjectKind::ConfigRemote,
        }
    }

    /// The subject's **name**, for a subject that is named rather than identified. `None` for a
    /// node and for an organization: their names live in the inventory and are resolved from
    /// the id, so a rename reaches an alert that is already open.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Node(_) | Self::MerakiOrg(_) | Self::CloudOrg(_) | Self::ConfigRemote => None,
            Self::Pool(p) => Some(p.as_str()),
        }
    }

    /// The UUID this subject is **stored** under (`alert_history.node`).
    ///
    /// For a node it is the node id itself, so every existing row keeps its identity
    /// byte-for-byte. For anything else it is a stable v5 hash of the flat form
    /// under [`SUBJECT_NAMESPACE`], which buys two things at once:
    ///
    ///  - the columns stay `NOT NULL`, so an **N-1 core** rolled back onto this data still decodes
    ///    every row into its bare `Uuid` and renders the History page instead of failing it (a
    ///    nullable column would 500 the whole page for one row — ADR-017), and
    ///  - the migration that introduced subjects (0075) stayed additive.
    ///
    /// It is an **identity token, not a node reference**: `subject_kind` is what says whether the
    /// value names a node, and every read that means "a node" filters on that column rather than
    /// trusting this one to resolve.
    #[must_use]
    pub fn storage_id(&self) -> uuid::Uuid {
        match self {
            Self::Node(n) => n.as_uuid(),
            // Hashed from the flat form (`pool:<name>`), which already namespaces the pool's own
            // free-text name — see `Display`. Spelled per variant rather than through a wildcard so
            // a third subject kind has to decide this rather than inheriting it.
            Self::Pool(_) => uuid::Uuid::new_v5(&SUBJECT_NAMESPACE, self.to_string().as_bytes()),
            // The organization's own row id: it is already a UUID, and it is what
            // [`Self::from_storage`] needs back — a hash could not be reversed, and this subject
            // carries no name to rebuild itself from. It cannot be taken for a node: every read
            // that means "a node" filters on `subject_kind`, the check id is hashed from the flat
            // form (which is prefixed), and every key on a stored row includes that check id.
            Self::MerakiOrg(org) | Self::CloudOrg(org) => *org,
            // Hashed from its flat form like a pool: there is only one, and nothing to rebuild.
            Self::ConfigRemote => {
                uuid::Uuid::new_v5(&SUBJECT_NAMESPACE, CONFIG_REMOTE_FORM.as_bytes())
            }
        }
    }

    /// Rebuild a subject from its stored columns.
    ///
    /// `None` when the row cannot be read as a subject — an unknown `kind` (a newer core wrote it)
    /// or a `pool` row with no name. Callers degrade the row rather than failing the page, the same
    /// way an unrecognised severity token does.
    #[must_use]
    pub fn from_storage(kind: SubjectKind, id: uuid::Uuid, name: Option<&str>) -> Option<Self> {
        match kind {
            SubjectKind::Node => Some(Self::Node(NodeId::from(id))),
            SubjectKind::Pool => name
                .filter(|n| !n.is_empty())
                .map(|n| Self::Pool(n.to_owned())),
            SubjectKind::MerakiOrg => Some(Self::MerakiOrg(id)),
            SubjectKind::CloudOrg => Some(Self::CloudOrg(id)),
            SubjectKind::ConfigRemote => Some(Self::ConfigRemote),
        }
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // A bare UUID, byte-identical to what `NodeId` renders — this is what keeps the
            // wire form, the dedup string and every existing check id unchanged.
            Self::Node(n) => write!(f, "{n}"),
            Self::Pool(p) => write!(f, "{POOL_PREFIX}{p}"),
            Self::MerakiOrg(org) => write!(f, "{MERAKI_ORG_PREFIX}{org}"),
            Self::CloudOrg(org) => write!(f, "{CLOUD_ORG_PREFIX}{org}"),
            Self::ConfigRemote => f.write_str(CONFIG_REMOTE_FORM),
        }
    }
}

/// A subject string that is neither a UUID, a `pool:`-prefixed name nor an organization's prefixed id.
#[derive(Debug, thiserror::Error)]
#[error("not a valid alert subject: {0}")]
pub struct ParseSubjectError(String);

impl FromStr for Subject {
    type Err = ParseSubjectError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(pool) = s.strip_prefix(POOL_PREFIX) {
            return if pool.is_empty() {
                Err(ParseSubjectError(s.to_owned()))
            } else {
                Ok(Self::Pool(pool.to_owned()))
            };
        }
        // 🚨 Not compiler-demanded: a prefix forgotten here still builds, and then the flat form
        // this type itself writes cannot be read back — by a peer core.
        type Build = fn(uuid::Uuid) -> Subject;
        let orgs: [(&str, Build); 2] = [
            (MERAKI_ORG_PREFIX, Self::MerakiOrg),
            (CLOUD_ORG_PREFIX, Self::CloudOrg),
        ];
        for (prefix, build) in orgs {
            if let Some(org) = s.strip_prefix(prefix) {
                return uuid::Uuid::parse_str(org)
                    .map(build)
                    .map_err(|_| ParseSubjectError(s.to_owned()));
            }
        }
        if s == CONFIG_REMOTE_FORM {
            return Ok(Self::ConfigRemote);
        }
        uuid::Uuid::parse_str(s)
            .map(|u| Self::Node(NodeId::from(u)))
            .map_err(|_| ParseSubjectError(s.to_owned()))
    }
}

// Serialized as a flat string so a node subject is byte-identical to the `NodeId` it replaced.
// A client that only ever saw node alerts therefore reads exactly what it read before; the
// `subject_kind` / `subject_name` fields beside it are what let a client tell the two apart.
impl Serialize for Subject {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Subject {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// Dedup key: two alerts with the same key are the same alert.
//
// No longer `Copy`: `Subject::Pool` owns its name. `Hash + Eq` are what `Dispatcher`'s
// `HashSet<DedupKey>` needs, and both survive.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DedupKey {
    /// What the alert is about.
    pub subject: Subject,
    /// The check that fired.
    pub check: CheckId,
    /// Severity of the alert.
    pub severity: Severity,
}

/// Numeric breach detail for a threshold alert (absent for a liveness up/down alert).
/// Carried for the history log + notification payload — not part of alert identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Breach {
    /// Observed sample value that committed the transition.
    pub value: f64,
    /// The bound crossed for the committed severity, if the rule defines one at that level.
    pub threshold: Option<f64>,
    /// Which way the metric crossed its bound.
    pub direction: Direction,
}

/// A single alert produced by the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Alert {
    /// What the alert is about: a node's UUID, or `pool:<name>` for a poller-pool alert.
    //
    // The wire name stays `node` and a node subject stays a bare UUID string, so every alert a
    // client saw before this field became a sum type is byte-identical. What changed is that the
    // value is no longer *always* a UUID — hence the documented type is now `String`, and every
    // response carrying an alert also carries a `subject_kind` (and a `subject_name` for a named
    // subject) beside it so a client branches on the kind instead of guessing from the shape.
    #[serde(rename = "node")]
    #[schema(value_type = String)]
    pub subject: Subject,
    /// The check that produced it.
    pub check: CheckId,
    /// Severity (derived from the committed state).
    pub severity: Severity,
    /// The committed state that triggered the alert.
    pub state: NodeState,
    /// When it fired (Unix ms, UTC).
    pub at_unix_ms: i64,
    /// The node whose outage this alert is rolled up into: the border of the outage it sits behind (ADR-236), or its own node for a down node's other alerts (ADR-087).
    pub root_cause: Option<NodeId>,
    /// Whether the underlying check is currently flapping.
    pub flapping: bool,
    /// Metric the check measured (e.g. `"icmp_rtt_ms"`; the liveness sentinel for up/down).
    /// Carried for the history log + notification payload so a human can read *what* fired —
    /// not part of alert identity (dedup/grouping ignore it).
    pub metric: String,
    /// Numeric breach detail for a threshold alert; `None` for a liveness alert.
    pub breach: Option<Breach>,
    /// The interface this alert is about, for a per-interface metric; `None` for a node-level one.
    //
    // Descriptive only — alert *identity* lives in [`Self::check`], which already namespaces the
    // port (`yagra_alert::rules::interface_check_id`). This field exists so History, the API and a
    // notification can say *which* port without re-deriving it from a hash that cannot be inverted.
    //
    // `#[serde(default)]` plus `skip_serializing_if` is what keeps N-1 safe in both directions: an
    // older core deserialising a newer alert ignores the key (`Alert` has no `deny_unknown_fields`),
    // and a newer core deserialising an older one gets `None` rather than a decode error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ifindex: Option<IfIndex>,
    /// The row of a vendor table this alert is about — a memory pool, a CPU, a sensor — as the row
    /// key its samples carry; `None` for an alert about the whole node or about a port.
    //
    // Descriptive only, like `ifindex`: identity is the check id (`metric@row`, ADR-143). A field of
    // its own rather than `ifindex` reused, because rule resolution reads `ifindex` as "which port"
    // and an interface-scoped rule on port 2 must never reach memory pool 2. Same N-1 attributes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<u32>,
    /// What that row was called when the alert fired (`I/O`, `MPU Board 0`); `None` when the row has
    /// no name yet or the alert is not about a row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_name: Option<String>,
    /// While set, this liveness alert is open and shown but its notification is being held until
    /// this instant (unix ms): a linked neighbour is failing and has not committed yet, and if it
    /// does, this alert is rolled up into it instead of paging (ADR-236 decision 10). Nothing has
    /// been sent or recorded for it while this is set.
    //
    // Same N-1 attributes as `ifindex`: an older reader ignores it, an older writer leaves it None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_held_until: Option<i64>,
    /// Why the SNMP GET that fired this `snmp_up` alert produced no value (ADR-268): the stage the
    /// poller named on that poll's result. `None` on every other alert, on one whose poller is too
    /// old to say, and on one restored from history after a restart — the reason is not stored.
    //
    // The reason of the poll that fired it, not the latest: an open alert is not rewritten while it
    // stays open. Same N-1 attributes as `ifindex`, and one more: a token this build does not know
    // (a newer core wrote it) reads as `None`, so it costs the reason and never the alert - a held
    // notification row that failed to decode would be dropped unsent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_snmp_failure"
    )]
    pub snmp_failure: Option<yagra_common::SnmpFailure>,
    /// The down nodes whose liveness alerts are rolled up into this one (ADR-270): set on a
    /// border's liveness fire and on the update sent when more join, empty everywhere else.
    //
    // Filled by the engine on the action it hands out, never kept on the alert held in `active` -
    // the members change while the border stays open, and the screen counts them for itself from
    // the other alerts' `root_cause`. Same N-1 attributes as `ifindex`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grouped: Vec<NodeId>,
}

/// [`Alert::snmp_failure`] read leniently (ADR-268): a token this build does not know is `None`.
fn lenient_snmp_failure<'de, D>(d: D) -> Result<Option<yagra_common::SnmpFailure>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let token: Option<String> = Option::deserialize(d)?;
    Ok(token
        .as_deref()
        .and_then(yagra_common::SnmpFailure::from_token))
}

impl Alert {
    /// The dedup key for this alert.
    #[must_use]
    pub fn dedup_key(&self) -> DedupKey {
        DedupKey {
            subject: self.subject.clone(),
            check: self.check,
            severity: self.severity,
        }
    }

    /// The node this alert is about, or `None` if its subject is not a node.
    #[must_use]
    pub const fn node(&self) -> Option<NodeId> {
        self.subject.node()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(node: NodeId, root: Option<NodeId>) -> Alert {
        Alert {
            subject: Subject::Node(node),
            check: CheckId::from(uuid_nil()),
            severity: Severity::Critical,
            state: NodeState::Critical,
            at_unix_ms: 0,
            root_cause: root,
            flapping: false,
            metric: "__liveness__".to_string(),
            breach: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        }
    }

    fn uuid_nil() -> uuid::Uuid {
        uuid::Uuid::nil()
    }

    #[test]
    fn dedup_key_ignores_timestamp_and_flapping() {
        let n = NodeId::new();
        let mut a = alert(n, None);
        let mut b = alert(n, None);
        a.at_unix_ms = 100;
        b.at_unix_ms = 999;
        b.flapping = true;
        assert_eq!(a.dedup_key(), b.dedup_key());
    }

    #[test]
    fn a_node_subject_is_wire_identical_to_the_node_id_it_replaced() {
        // Load-bearing: this is what lets `Alert` keep documenting the field as a `NodeId`, and
        // what stops every persisted/serialized node alert from changing shape. Do not "tidy"
        // `Subject`'s Serialize into a tagged enum without widening the API contract first.
        let n = NodeId::new();
        let subject = serde_json::to_string(&Subject::Node(n)).unwrap();
        assert_eq!(subject, serde_json::to_string(&n).unwrap());

        let a = alert(n, None);
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(v["node"], serde_json::Value::String(n.to_string()));
        assert!(v.get("subject").is_none(), "the wire field is still `node`");
    }

    /// ADR-268: an SNMP failure this build has no name for (a newer core wrote the row) costs the
    /// reason and not the alert. A held notification is stored as this JSON, and one that fails to
    /// decode is dropped unsent.
    #[test]
    fn an_snmp_failure_this_build_does_not_know_reads_as_none() {
        let mut a = alert(NodeId::new(), None);
        a.snmp_failure = Some(yagra_common::SnmpFailure::Refused);
        let mut v = serde_json::to_value(&a).unwrap();
        assert_eq!(v["snmp_failure"], "refused");
        assert_eq!(
            serde_json::from_value::<Alert>(v.clone())
                .unwrap()
                .snmp_failure,
            Some(yagra_common::SnmpFailure::Refused)
        );
        v["snmp_failure"] = serde_json::Value::from("a_newer_reason");
        let back = serde_json::from_value::<Alert>(v.clone()).expect("the alert still loads");
        assert_eq!(back.snmp_failure, None);
        assert_eq!(back.subject, a.subject);
        v["snmp_failure"] = serde_json::Value::Null;
        assert_eq!(
            serde_json::from_value::<Alert>(v).unwrap().snmp_failure,
            None
        );
    }

    #[test]
    fn an_alert_serialized_before_the_subject_split_still_deserializes() {
        // N-1: a node alert written by an older core (or sitting in a queue) must still load.
        let n = NodeId::new();
        let json = format!(
            r#"{{"node":"{n}","check":"{nil}","severity":"critical","state":"critical",
                 "at_unix_ms":7,"root_cause":null,"flapping":false,"metric":"__liveness__",
                 "breach":null}}"#,
            nil = uuid_nil()
        );
        let a: Alert = serde_json::from_str(&json).unwrap();
        assert_eq!(a.subject, Subject::Node(n));
        assert_eq!(a.node(), Some(n));
        assert_eq!(a.at_unix_ms, 7);
    }

    #[test]
    fn every_subject_round_trips_through_its_string_form() {
        for s in [
            Subject::Node(NodeId::new()),
            Subject::Pool("default".to_owned()),
            // Operator-authored, so it may carry anything a pool name may carry.
            Subject::Pool("tokyo-dc 2".to_owned()),
            Subject::Pool("pool:nested".to_owned()),
            // A pool may be *named* like the third subject's flat form; it arrives behind `pool:`.
            Subject::Pool("meraki_org:00000000-0000-0000-0000-000000000000".to_owned()),
            Subject::MerakiOrg(uuid::Uuid::from_u128(0xACE)),
            Subject::CloudOrg(uuid::Uuid::from_u128(0xACE)),
        ] {
            assert_eq!(s.to_string().parse::<Subject>().unwrap(), s, "{s}");
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(serde_json::from_str::<Subject>(&json).unwrap(), s, "{s}");
        }
    }

    #[test]
    fn a_pool_named_like_a_uuid_is_not_a_node() {
        // The prefix is what separates the two namespaces; a pool name is free text and could
        // otherwise impersonate a node id.
        let looks_like_a_node = NodeId::new().to_string();
        let s = Subject::Pool(looks_like_a_node.clone());
        assert_eq!(s.to_string().parse::<Subject>().unwrap(), s);
        assert_eq!(s.node(), None);
        // …and a bare uuid never reads back as a pool.
        assert!(matches!(
            looks_like_a_node.parse::<Subject>().unwrap(),
            Subject::Node(_)
        ));
    }

    #[test]
    fn a_subject_string_that_is_neither_is_refused() {
        for bad in ["", "not-a-uuid", POOL_PREFIX, "pool"] {
            assert!(bad.parse::<Subject>().is_err(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn a_node_subject_is_stored_under_its_own_id() {
        // Load-bearing for the migration: `alert_history.node` keeps exactly the values it
        // already holds for every node alert, so no row is re-keyed.
        let n = NodeId::new();
        assert_eq!(Subject::Node(n).storage_id(), n.as_uuid());
    }

    #[test]
    fn a_pool_storage_id_is_stable_and_distinct_per_pool() {
        // Stability is what makes a fire and its later resolve agree on one row. Recomputed
        // rather than asserted against a literal so the test states the property, not the digest —
        // but the namespace it hashes under must never change, which is why that constant is fixed.
        let a = Subject::Pool("tokyo".to_owned()).storage_id();
        assert_eq!(a, Subject::Pool("tokyo".to_owned()).storage_id());
        assert_ne!(a, Subject::Pool("osaka".to_owned()).storage_id());
        // …and a pool named like the flat form of another subject does not borrow its id.
        assert_ne!(a, Subject::Pool("pool:tokyo".to_owned()).storage_id());
    }

    #[test]
    fn a_pool_id_cannot_impersonate_the_node_whose_name_it_carries() {
        // A pool name is operator-authored free text, so it can be spelled as a node's UUID. The
        // id it is stored under must still not be that node's, or a pool alert would decorate
        // itself with that node's acknowledgement.
        let n = NodeId::new();
        let impostor = Subject::Pool(n.to_string());
        assert_ne!(impostor.storage_id(), n.as_uuid());
    }

    #[test]
    fn a_subject_round_trips_through_its_stored_columns() {
        for s in [
            Subject::Node(NodeId::new()),
            Subject::Pool("tokyo".to_owned()),
            Subject::Pool("dc 2/edge".to_owned()),
            // Identified by id and carrying no name: the stored id is all there is to read back.
            Subject::MerakiOrg(uuid::Uuid::from_u128(0xACE)),
            Subject::CloudOrg(uuid::Uuid::from_u128(0xACE)),
            Subject::ConfigRemote,
        ] {
            let restored = Subject::from_storage(s.kind(), s.storage_id(), s.name());
            assert_eq!(restored.as_ref(), Some(&s), "{s}");
        }
        // A pool row with no name cannot be read back — it degrades rather than inventing one.
        assert_eq!(
            Subject::from_storage(SubjectKind::Pool, uuid::Uuid::nil(), None),
            None
        );
        assert_eq!(
            Subject::from_storage(SubjectKind::Pool, uuid::Uuid::nil(), Some("")),
            None
        );
    }

    #[test]
    fn every_subject_kind_round_trips_through_its_token_and_through_serde() {
        // The token is a DB column and the serde tag is a JSON field; they are produced by two
        // different mechanisms and nothing else makes them agree (`testing.md`).
        for kind in SubjectKind::ALL {
            assert_eq!(SubjectKind::from_token(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_string(&kind).unwrap(),
                format!("\"{}\"", kind.as_str())
            );
        }
        assert_eq!(SubjectKind::from_token("cluster"), None);
    }

    /// 🚨 `SubjectKind::ALL` is a hand-written list the compiler never checks, and `from_token` walks
    /// it. A kind missing from it is a stored row nothing can read back: that alert is never
    /// restored after a restart, so nothing owns it and nothing can close it. The match has no
    /// wildcard, so a fourth kind stops compiling *here* until somebody lists it.
    #[test]
    fn every_subject_kind_is_listed() {
        for subject in [
            Subject::Node(NodeId::new()),
            Subject::Pool("tokyo".to_owned()),
            Subject::MerakiOrg(uuid::Uuid::from_u128(0xACE)),
            Subject::CloudOrg(uuid::Uuid::from_u128(0xACE)),
            Subject::ConfigRemote,
        ] {
            let kind = subject.kind();
            // The exhaustive match is the point: the token each kind is *stored* under, written
            // out by hand, so a new variant has to be given one here before this compiles.
            let stored_as = match kind {
                SubjectKind::Node => "node",
                SubjectKind::Pool => "pool",
                SubjectKind::MerakiOrg => "meraki_org",
                SubjectKind::CloudOrg => "cloud_org",
                SubjectKind::ConfigRemote => "config_remote",
            };
            assert!(
                SubjectKind::ALL.contains(&kind),
                "{kind:?} is not in SubjectKind::ALL, so a row stored with it can never be read back"
            );
            assert_eq!(kind.as_str(), stored_as);
            assert_eq!(SubjectKind::from_token(stored_as), Some(kind));
        }
        assert_eq!(SubjectKind::ALL.len(), 5);
    }

    /// The config-backup destination is one per deployment: its flat form is a word, it reads back
    /// from it, and it is stored under one fixed id no node can hold by accident (a v5 hash).
    #[test]
    fn the_config_backup_destination_is_read_back_from_the_form_it_is_written_in() {
        let subject = Subject::ConfigRemote;
        assert_eq!(subject.to_string(), "config_remote");
        assert_eq!("config_remote".parse::<Subject>().unwrap(), subject);
        assert_eq!(
            (
                subject.node(),
                subject.pool(),
                subject.name(),
                subject.meraki_org()
            ),
            (None, None, None, None)
        );
        assert_eq!(subject.storage_id(), Subject::ConfigRemote.storage_id());
        assert_eq!(subject.storage_id().get_version_num(), 5);
        assert!("config_remote:x".parse::<Subject>().is_err());
    }

    /// The third subject is addressed by the flat form this type itself writes — `FromStr` is an
    /// if-chain, not a match, so a forgotten prefix still builds and then a peer core cannot read
    /// back the alert it was just sent.
    #[test]
    fn a_meraki_organization_is_read_back_from_the_form_it_is_written_in() {
        let org = uuid::Uuid::from_u128(0xACE);
        let subject = Subject::MerakiOrg(org);
        assert_eq!(
            subject.to_string(),
            "meraki_org:00000000-0000-0000-0000-000000000ace"
        );
        assert_eq!(subject.to_string().parse::<Subject>().unwrap(), subject);
        assert_eq!(subject.meraki_org(), Some(org));
        assert_eq!(
            (subject.node(), subject.pool(), subject.name()),
            (None, None, None)
        );
        assert_eq!(
            subject.storage_id(),
            org,
            "stored under the organization's own row id"
        );
        assert!("meraki_org:not-a-uuid".parse::<Subject>().is_err());
        assert!("meraki_org:".parse::<Subject>().is_err());
    }

    /// A node and a Meraki organization could hold the same UUID (they are separate tables). They
    /// must still be two alerts: the dedup key carries the subject, and the flat form the check id
    /// is hashed from is prefixed.
    #[test]
    fn an_organization_cannot_impersonate_a_node_with_the_same_id() {
        let id = uuid::Uuid::from_u128(0xACE);
        let node = Subject::Node(NodeId::from(id));
        let org = Subject::MerakiOrg(id);
        assert_ne!(node, org);
        assert_ne!(node.to_string(), org.to_string());
        assert_ne!(node.kind(), org.kind());
        // Same storage id, so every read that means "a node" has to ask the kind — which is what
        // `from_storage` does.
        assert_eq!(node.storage_id(), org.storage_id());
        assert_eq!(
            Subject::from_storage(SubjectKind::Node, id, None),
            Some(node)
        );
        assert_eq!(
            Subject::from_storage(SubjectKind::MerakiOrg, id, None),
            Some(org)
        );
    }

    #[test]
    fn kind_and_name_agree_with_the_variant() {
        let n = NodeId::new();
        assert_eq!(Subject::Node(n).kind(), SubjectKind::Node);
        assert_eq!(Subject::Node(n).name(), None);
        assert_eq!(Subject::Pool("x".to_owned()).kind(), SubjectKind::Pool);
        assert_eq!(Subject::Pool("x".to_owned()).name(), Some("x"));
    }

    #[test]
    fn node_and_pool_subjects_never_share_a_dedup_key() {
        let n = NodeId::new();
        let mut a = alert(n, None);
        let mut b = alert(n, None);
        b.subject = Subject::Pool(n.to_string());
        assert_ne!(a.dedup_key(), b.dedup_key());
        a.subject = Subject::Pool("x".to_owned());
        b.subject = Subject::Pool("x".to_owned());
        assert_eq!(a.dedup_key(), b.dedup_key());
    }
}
