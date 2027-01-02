// SPDX-License-Identifier: AGPL-3.0-only
//! Checks every backed-up configuration against the saved rules (ADR-301 stage 2): a line that must
//! be there, or must not be.
//!
//! It runs on the leader, in the loop that keeps the copies ([`super::copies`]), right after them.
//! A node is read again only when its version, the blanking rules, or the config rules that reach it
//! moved since its last check; [`tick`] answers how many it read.
//!
//! It reads the blanked copy, so a line can end in `<redacted>`. When what is left of such a line
//! agrees with the rule as far as it goes, the answer is "cannot be told", neither a pass nor a
//! violation. ⚠️ A line blanked whole leaves nothing to agree with and is not noticed.
//!
//! An alert closes on evidence only: a newer check passed, or the rule no longer asks about the node
//! (deleted, switched off, set to list only, another folder or model, backup switched off). "Cannot
//! be told", no answer yet, and a read that failed all leave it open.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::Notify;
use uuid::Uuid;
use yagra_alert::action::AlertSink;
use yagra_base::config_rule::{CheckNode, CheckedNode, ConfigRule, ConfigRuleRepo, ConfigRuleSpec};
use yagra_base::groups::group_subtree;
use yagra_common::{CheckId, NodeId, Severity};

use crate::alerts::AlertManager;
use crate::mcp::config_text::{redact_line, REDACTED, RULES_REVISION};

/// Bump when the comparison below changes its answer for a configuration it already read, so every
/// node is read again.
const MATCH_REVISION: u32 = 1;

/// Configurations read into memory at once.
const CHUNK: usize = 100;

/// Raised when a person changed a rule, so this core's next check does not wait for the minute. On
/// a standby core nobody waits on it, and the leader's own minute covers the change.
static CHANGED: Notify = Notify::const_new();

pub(crate) fn wake() {
    CHANGED.notify_one();
}

pub(crate) async fn changed() {
    CHANGED.notified().await;
}

/// Why some words cannot be a rule's line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineProblem {
    /// Not 2 to 200 characters.
    Length,
    /// More than one line, or a control character.
    NotOneLine,
    /// It names a secret's value, which is blanked before the check: it could never be found.
    Secret,
}

/// What is wrong with `line` as the words of a rule. The API and the configuration bundle both ask.
pub(crate) fn line_problem(line: &str) -> Option<LineProblem> {
    let line = line.trim();
    if !(2..=200).contains(&line.chars().count()) {
        Some(LineProblem::Length)
    } else if line.chars().any(char::is_control) {
        Some(LineProblem::NotOneLine)
    } else if line.to_lowercase().contains(REDACTED) || redact_line(line).1 {
        Some(LineProblem::Secret)
    } else {
        None
    }
}

/// How one line compares with a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineMatch {
    Yes,
    /// It agrees up to a blanked secret, which hides the rest.
    Hidden,
    No,
}

/// The words of a rule, ready to compare.
#[derive(Debug, Clone)]
pub(crate) struct Matcher {
    want: String,
    from_start: bool,
}

impl Matcher {
    pub(crate) fn new(rule: &ConfigRuleSpec) -> Self {
        Self {
            want: rule.line.trim().to_lowercase(),
            from_start: rule.from_line_start,
        }
    }

    /// Compare one line, already in lower case.
    fn line(&self, line: &str) -> LineMatch {
        let line = if self.from_start {
            line.trim_start()
        } else {
            line
        };
        if self.hits(line) {
            LineMatch::Yes
        } else if self.may_hide(line) {
            LineMatch::Hidden
        } else {
            LineMatch::No
        }
    }

    fn hits(&self, line: &str) -> bool {
        if !self.from_start {
            return line.contains(&self.want);
        }
        line.strip_prefix(self.want.as_str())
            // `;` ends a word too: it closes a Junos statement.
            .is_some_and(|rest| {
                rest.chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || c == ';')
            })
    }

    fn may_hide(&self, line: &str) -> bool {
        line.match_indices(REDACTED).any(|(at, _)| {
            let seen = &line[..at];
            if self.from_start {
                !seen.is_empty() && self.want.len() > seen.len() && self.want.starts_with(seen)
            } else {
                self.want
                    .char_indices()
                    .skip(1)
                    .any(|(k, _)| seen.ends_with(&self.want[..k]))
            }
        })
    }

    /// The first `show` lines of `body` that compare as `kind`, with their positions from 1.
    pub(crate) fn lines(&self, body: &str, kind: LineMatch, show: usize) -> Vec<(usize, String)> {
        body.lines()
            .enumerate()
            .filter(|(_, text)| self.line(&text.to_lowercase()) == kind)
            .take(show)
            .map(|(i, text)| (i + 1, text.to_owned()))
            .collect()
    }
}

/// A configuration ready to be compared with many rules.
struct Prepared<'a> {
    text: &'a str,
    lines: Vec<&'a str>,
    /// The lines with a blanked part: few, and the only ones that can hide an answer.
    blanked: Vec<&'a str>,
}

impl<'a> Prepared<'a> {
    /// `lower` is the configuration in lower case.
    fn new(lower: &'a str) -> Self {
        let lines: Vec<&str> = lower.lines().map(str::trim_start).collect();
        Self {
            text: lower,
            blanked: lines
                .iter()
                .copied()
                .filter(|l| l.contains(REDACTED))
                .collect(),
            lines,
        }
    }

    /// Whether the configuration passes, or `None` when it cannot be told.
    fn passes(&self, m: &Matcher, must_exist: bool) -> Option<bool> {
        let there = if m.from_start {
            self.lines.iter().any(|l| m.hits(l))
        } else {
            // The words hold no line break, so finding them in the whole is finding them in a line.
            self.text.contains(&m.want)
        };
        if there {
            Some(must_exist)
        } else if self.blanked.iter().any(|l| m.may_hide(l)) {
            None
        } else {
            Some(!must_exist)
        }
    }
}

/// One rule and the nodes it is about.
struct Reaching {
    rule: ConfigRule,
    matcher: Matcher,
    /// The folders it covers; `None` for every node.
    folders: Option<HashSet<Uuid>>,
}

impl Reaching {
    fn covers(&self, node: &CheckNode) -> bool {
        let spec = &self.rule.spec;
        (spec.models.is_empty() || node.model.as_ref().is_some_and(|m| spec.models.contains(m)))
            && self
                .folders
                .as_ref()
                .is_none_or(|f| node.group_id.is_some_and(|g| f.contains(&g)))
    }
}

/// The rules switched on, with the folders each covers worked out.
pub(crate) struct Reach(Vec<Reaching>);

impl Reach {
    pub(crate) fn new(rules: Vec<ConfigRule>, edges: &[(Uuid, Option<Uuid>)]) -> Self {
        let mut trees: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
        Self(
            rules
                .into_iter()
                .filter(|r| r.spec.enabled)
                .map(|rule| Reaching {
                    matcher: Matcher::new(&rule.spec),
                    folders: rule.spec.group_id.map(|root| {
                        trees
                            .entry(root)
                            .or_insert_with(|| group_subtree(edges, root).into_iter().collect())
                            .clone()
                    }),
                    rule,
                })
                .collect(),
        )
    }

    /// How many of `nodes` each rule is about.
    pub(crate) fn sizes(&self, nodes: &[CheckNode]) -> HashMap<Uuid, i64> {
        self.0
            .iter()
            .map(|r| {
                let n = nodes.iter().filter(|n| r.covers(n)).count();
                (r.rule.id, i64::try_from(n).unwrap_or(i64::MAX))
            })
            .collect()
    }

    fn reaches_any(&self, node: &CheckNode) -> bool {
        self.0.iter().any(|r| r.covers(node))
    }

    /// Everything a node's answers depend on, as one id: a node whose id still matches is not read
    /// again.
    fn checked_with(&self, node: &CheckNode, oid: &str) -> Uuid {
        let mut all = format!("{MATCH_REVISION}\n{RULES_REVISION}\n{oid}\n");
        for r in self.0.iter().filter(|r| r.covers(node)) {
            let s = &r.rule.spec;
            all.push_str(&format!(
                "{} {} {} {}\n",
                r.rule.id, s.must_exist, s.from_line_start, s.line
            ));
        }
        Uuid::new_v5(&Uuid::NAMESPACE_OID, all.as_bytes())
    }

    fn check(&self, node: &CheckNode, oid: &str, body: &str) -> CheckedNode {
        let lower = body.to_lowercase();
        let text = Prepared::new(&lower);
        CheckedNode {
            node_id: node.node_id,
            checked_with: self.checked_with(node, oid),
            verdicts: self
                .0
                .iter()
                .filter(|r| r.covers(node))
                .map(|r| (r.rule.id, text.passes(&r.matcher, r.rule.spec.must_exist)))
                .collect(),
        }
    }
}

/// Read and check `nodes`, handing over a chunk of answers at a time.
async fn check_all<F, Fut>(
    repo: &ConfigRuleRepo,
    reach: &Arc<Reach>,
    nodes: Vec<CheckNode>,
    mut each: F,
) -> anyhow::Result<()>
where
    F: FnMut(Vec<CheckedNode>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    for chunk in nodes.chunks(CHUNK) {
        let ids: Vec<Uuid> = chunk.iter().map(|n| n.node_id).collect();
        let bodies = repo.bodies(&ids, RULES_REVISION).await?;
        let by_id: HashMap<Uuid, CheckNode> =
            chunk.iter().map(|n| (n.node_id, n.clone())).collect();
        let reach = reach.clone();
        // Comparing reads every word of each configuration, which can be megabytes.
        let checked = tokio::task::spawn_blocking(move || {
            bodies
                .iter()
                .filter_map(|b| Some(reach.check(by_id.get(&b.node_id)?, &b.oid, &b.body)))
                .collect::<Vec<_>>()
        })
        .await?;
        each(checked).await?;
    }
    Ok(())
}

/// What a rule not saved yet would say of the nodes in `groups`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Preview {
    pub passed: i64,
    pub violations: i64,
    pub undecided: i64,
    pub not_checked: i64,
}

pub(crate) async fn preview(
    repo: &ConfigRuleRepo,
    spec: ConfigRuleSpec,
    edges: &[(Uuid, Option<Uuid>)],
    groups: Option<&[Uuid]>,
) -> anyhow::Result<Preview> {
    let rule = ConfigRule {
        id: Uuid::nil(),
        spec: ConfigRuleSpec {
            enabled: true,
            ..spec
        },
    };
    let reach = Arc::new(Reach::new(vec![rule], edges));
    let mut nodes = repo.check_nodes(groups, RULES_REVISION).await?;
    nodes.retain(|n| reach.reaches_any(n));
    let mut out = Preview {
        not_checked: i64::try_from(nodes.len())?,
        ..Preview::default()
    };
    nodes.retain(|n| n.copied_oid.is_some());
    check_all(repo, &reach, nodes, |checked| {
        for (_, passed) in checked.iter().flat_map(|c| &c.verdicts) {
            out.not_checked -= 1;
            match passed {
                Some(true) => out.passed += 1,
                Some(false) => out.violations += 1,
                None => out.undecided += 1,
            }
        }
        std::future::ready(Ok(()))
    })
    .await?;
    Ok(out)
}

/// What one look decides about one alert.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Raise {
        node: NodeId,
        rule: Uuid,
        name: String,
        severity: Severity,
    },
    Resolve(CheckId),
}

/// An open alert and the rule and node it is about; `None` when no rule that alerts reaches that
/// node any more.
type Open = (CheckId, Option<(Uuid, Uuid)>);

/// Decide from the open alerts, which of them passed, and the violations of the rules that alert.
fn steps(
    alerting: &HashMap<Uuid, (&str, Severity)>,
    open: &[Open],
    passed: &HashSet<(Uuid, Uuid)>,
    violations: &[(Uuid, Uuid)],
    in_maintenance: impl Fn(Uuid) -> bool,
) -> Vec<Step> {
    let closes = open
        .iter()
        .filter(|(_, about)| about.is_none_or(|a| passed.contains(&a)))
        .map(|(check, _)| Step::Resolve(*check));
    let opens = violations.iter().filter_map(|&(rule, node)| {
        let (name, severity) = alerting.get(&rule)?;
        (!in_maintenance(node)).then(|| Step::Raise {
            node: NodeId::from(node),
            rule,
            name: (*name).to_owned(),
            severity: *severity,
        })
    });
    closes.chain(opens).collect()
}

/// Open and close the alerts for what the answers say now.
async fn alert(
    repo: &ConfigRuleRepo,
    reach: &Reach,
    nodes: &[CheckNode],
    alerts: &AlertManager,
    sink: &dyn AlertSink,
) -> anyhow::Result<()> {
    let by_id: HashMap<Uuid, &CheckNode> = nodes.iter().map(|n| (n.node_id, n)).collect();
    let rules: HashMap<Uuid, &Reaching> = reach
        .0
        .iter()
        .filter(|r| r.rule.spec.severity.is_some())
        .map(|r| (r.rule.id, r))
        .collect();
    let asks = |rule: Uuid, node: Uuid| {
        rules
            .get(&rule)
            .zip(by_id.get(&node))
            .is_some_and(|(r, n)| r.covers(n))
    };
    let open: Vec<Open> = alerts
        .open_config_rule_alerts()
        .into_iter()
        .map(|(check, node)| {
            let about = rules
                .keys()
                .copied()
                .find(|rule| AlertManager::config_rule_check(node, *rule) == check)
                .map(|rule| (rule, node.as_uuid()))
                .filter(|&(rule, node)| asks(rule, node));
            (check, about)
        })
        .collect();
    if rules.is_empty() && open.is_empty() {
        return Ok(());
    }
    let about: Vec<(Uuid, Uuid)> = open.iter().filter_map(|(_, a)| *a).collect();
    let passed = repo.passed_among(&about).await?.into_iter().collect();
    let ids: Vec<Uuid> = rules.keys().copied().collect();
    let mut violations = repo.violations_of(&ids).await?;
    violations.retain(|&(rule, node)| asks(rule, node));
    let alerting: HashMap<Uuid, (&str, Severity)> = rules
        .iter()
        .filter_map(|(id, r)| Some((*id, (r.rule.spec.name.as_str(), r.rule.spec.severity?))))
        .collect();
    let at = chrono::Utc::now().timestamp_millis();
    for step in steps(&alerting, &open, &passed, &violations, |id| {
        alerts.in_maintenance(NodeId::from(id), at)
    }) {
        let actions = match step {
            Step::Raise {
                node,
                rule,
                name,
                severity,
            } => alerts.raise_config_rule_alert(node, rule, &name, severity, at),
            Step::Resolve(check) => alerts.resolve_event_alert(check).into_iter().collect(),
        };
        for action in actions {
            sink.dispatch(action).await;
        }
    }
    Ok(())
}

/// One look: check what moved, then open and close alerts. Answers how many nodes were read.
pub(crate) async fn tick(
    repo: &ConfigRuleRepo,
    alerts: &AlertManager,
    sink: &dyn AlertSink,
) -> anyhow::Result<usize> {
    let reach = Arc::new(Reach::new(repo.list().await?, &repo.folder_edges().await?));
    let nodes = repo.check_nodes(None, RULES_REVISION).await?;
    let before = repo.checked_with().await?;
    let reached: HashSet<Uuid> = nodes
        .iter()
        .filter(|n| reach.reaches_any(n))
        .map(|n| n.node_id)
        .collect();
    let unused: Vec<Uuid> = before
        .keys()
        .copied()
        .filter(|n| !reached.contains(n))
        .collect();
    if !unused.is_empty() {
        repo.forget(&unused).await?;
    }
    let due: Vec<CheckNode> = nodes
        .iter()
        .filter(|n| reached.contains(&n.node_id))
        .filter(|n| {
            n.copied_oid
                .as_deref()
                .is_some_and(|oid| before.get(&n.node_id) != Some(&reach.checked_with(n, oid)))
        })
        .cloned()
        .collect();
    let read = due.len();
    check_all(repo, &reach, due, |checked| async move {
        repo.store(&checked).await
    })
    .await?;
    alert(repo, &reach, &nodes, alerts, sink).await?;
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::config_search::tests::backed_up;
    use sqlx::PgPool;
    use std::sync::Mutex;
    use yagra_alert::action::NotifyAction;

    fn spec(line: &str, must_exist: bool) -> ConfigRuleSpec {
        ConfigRuleSpec {
            name: format!("rule {line}"),
            enabled: true,
            line: line.to_owned(),
            must_exist,
            from_line_start: true,
            models: Vec::new(),
            group_id: None,
            severity: None,
        }
    }

    fn anywhere(line: &str) -> ConfigRuleSpec {
        ConfigRuleSpec {
            from_line_start: false,
            ..spec(line, false)
        }
    }

    /// `(rule, the line as stored, what it compares as)`.
    #[test]
    fn a_line_is_compared_from_its_first_word_to_the_end_of_a_word() {
        use LineMatch::{Hidden, No, Yes};
        for (rule, line, want) in [
            ("ip http server", "ip http server", Yes),
            ("ip http server", "no ip http server", No),
            ("IP HTTP server", " ip http SERVER ", Yes),
            ("vlan 1", "vlan 10", No),
            ("vlan 1", "vlan 1", Yes),
            ("vlan 1", "vlan 1,20", No),
            ("telnet", "        telnet;", Yes),
            ("transport input telnet", " transport input telnet ssh", Yes),
            (
                "snmp-server community",
                "snmp-server community <redacted>",
                Yes,
            ),
            ("archive server one", "archive <redacted>", Hidden),
            ("archive server one", "archive log <redacted>", No),
            // Nothing is left of the line to agree with.
            ("archive server one", "<redacted>", No),
        ] {
            let m = Matcher::new(&spec(rule, false));
            assert_eq!(m.line(&line.to_lowercase()), want, "{rule:?} / {line:?}");
            let body = format!("a\n{line}\nb").to_lowercase();
            let passes = Prepared::new(&body).passes(&m, false);
            let expected = match want {
                Yes => Some(false),
                No => Some(true),
                Hidden => None,
            };
            assert_eq!(passes, expected, "{rule:?} / {line:?}");
        }
    }

    #[test]
    fn words_anywhere_in_a_line_may_be_cut_short_by_a_secret() {
        use LineMatch::{Hidden, No, Yes};
        for (rule, line, want) in [
            ("http server", "no ip http server", Yes),
            ("vlan 1", "switchport access vlan 10", Yes),
            ("host 192.0.2.5", "snmp-server host <redacted>", Hidden),
            ("192.0.2.5", "snmp-server host <redacted>", No),
            ("日本 語", "description 日本 <redacted>", Hidden),
        ] {
            let m = Matcher::new(&anywhere(rule));
            assert_eq!(m.line(line), want, "{rule:?} / {line:?}");
        }
    }

    /// A line that is there answers the rule whatever else is blanked, and "must be there" reads the
    /// same lines the other way round.
    #[test]
    fn a_line_that_is_there_settles_it() {
        let body = "archive <redacted>\narchive server one";
        let m = Matcher::new(&spec("archive server one", true));
        assert_eq!(Prepared::new(body).passes(&m, true), Some(true));
        assert_eq!(Prepared::new(body).passes(&m, false), Some(false));
        assert_eq!(Prepared::new("hostname x").passes(&m, true), Some(false));
        assert_eq!(
            m.lines("hostname x\nArchive server ONE", LineMatch::Yes, 5),
            [(2, "Archive server ONE".to_owned())]
        );
    }

    #[test]
    fn a_line_that_could_never_be_found_is_named() {
        for ok in ["ip http server", "snmp-server community", "no service pad"] {
            assert_eq!(line_problem(ok), None, "{ok:?}");
        }
        for secret in [
            "snmp-server community public",
            "snmp-server host 192.0.2.1 public",
            "enable secret 9 abc",
            "logging <redacted>",
        ] {
            assert_eq!(
                line_problem(secret),
                Some(LineProblem::Secret),
                "{secret:?}"
            );
        }
        assert_eq!(line_problem(" a "), Some(LineProblem::Length));
        assert_eq!(line_problem(&"x".repeat(201)), Some(LineProblem::Length));
        assert_eq!(line_problem("one\ntwo"), Some(LineProblem::NotOneLine));
    }

    #[test]
    fn a_rule_reaches_the_folder_tree_and_the_models_it_names() {
        let (root, child, other) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let edges = [(root, None), (child, Some(root)), (other, None)];
        let rule = |models: &[&str], group_id| ConfigRule {
            id: Uuid::from_u128(9),
            spec: ConfigRuleSpec {
                models: models.iter().map(|m| (*m).to_owned()).collect(),
                group_id,
                ..spec("x y", true)
            },
        };
        let node = |group_id, model: Option<&str>| CheckNode {
            node_id: Uuid::from_u128(7),
            group_id,
            model: model.map(str::to_owned),
            copied_oid: None,
        };
        let covers = |r: ConfigRule, n: CheckNode| Reach::new(vec![r], &edges).reaches_any(&n);
        assert!(covers(rule(&[], None), node(None, None)));
        assert!(covers(rule(&[], Some(root)), node(Some(child), None)));
        assert!(!covers(rule(&[], Some(root)), node(Some(other), None)));
        assert!(!covers(rule(&[], Some(root)), node(None, None)));
        assert!(covers(rule(&["ios"], None), node(None, Some("ios"))));
        assert!(!covers(rule(&["ios"], None), node(None, Some("vrp"))));
        assert!(!covers(rule(&["ios"], None), node(None, None)));
        let mut off = rule(&[], None);
        off.spec.enabled = false;
        assert!(!covers(off, node(None, None)));
    }

    /// A window holds back a new alert; an open one closes only on a pass or when the rule stops
    /// asking.
    #[test]
    fn an_alert_closes_on_evidence_and_a_window_holds_back_a_new_one() {
        let (rule, a, b) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let check = |n: u128| CheckId::from(Uuid::from_u128(n));
        let alerting = HashMap::from([(rule, ("no telnet", Severity::Critical))]);
        let open = [
            (check(1), Some((rule, a))),
            (check(2), Some((rule, b))),
            (check(3), None),
        ];
        let passed = HashSet::from([(rule, b)]);
        assert_eq!(
            steps(&alerting, &open, &passed, &[], |_| false),
            [Step::Resolve(check(2)), Step::Resolve(check(3))]
        );
        let got = steps(&alerting, &[], &passed, &[(rule, a), (rule, b)], |n| n == a);
        assert_eq!(
            got,
            [Step::Raise {
                node: NodeId::from(b),
                rule,
                name: "no telnet".to_owned(),
                severity: Severity::Critical,
            }]
        );
    }

    #[derive(Default)]
    struct Said(Mutex<Vec<String>>);

    impl Said {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().expect("said"))
        }
    }

    #[async_trait::async_trait]
    impl AlertSink for Said {
        async fn dispatch(&self, action: NotifyAction) {
            let (what, a) = match action {
                NotifyAction::Fire(a) => ("fire", a),
                NotifyAction::Resolve(a) => ("resolve", a),
                other => panic!("not expected: {other:?}"),
            };
            self.0
                .lock()
                .expect("said")
                .push(format!("{what} {} {}", a.metric, a.severity));
        }
    }

    async fn recopy(pool: &PgPool, node_id: Uuid, oid: &str, text: &str) {
        yagra_base::config_backup::ConfigBackupRepo::new(pool.clone())
            .store_copy(
                &yagra_base::config_copy::CopyDue {
                    node_id,
                    oid: oid.to_owned(),
                },
                RULES_REVISION,
                &crate::oxidized::copies::searchable(text),
            )
            .await
            .expect("copy");
    }

    /// The whole life of a rule: what is read, what is not read again, and when its alert closes.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_is_read_when_something_moved_and_its_alert_closes_on_a_pass(pool: PgPool) {
        let repo = ConfigRuleRepo::new(pool.clone());
        let alerts = AlertManager::new(crate::tsdb::metric_meaning::alert_title_of);
        let said = Said::default();
        let folder = yagra_base::pgtest::group(&pool, "site-a").await;
        let telnet = "line vty 0 4\n transport input telnet";
        let node = backed_up(&pool, "sw-01", 1, Some(folder), Some(telnet)).await;
        backed_up(&pool, "sw-02", 2, None, Some("hostname sw-02")).await;
        backed_up(&pool, "sw-03", 3, None, None).await;
        macro_rules! look {
            () => {
                tick(&repo, &alerts, &said).await.expect("tick")
            };
        }
        assert_eq!(look!(), 0, "no rule: nothing is read");

        let mut rule = spec("transport input telnet", false);
        rule.name = "no telnet".to_owned();
        let id = repo.create(&rule).await.expect("create");
        assert_eq!(look!(), 2, "both nodes with a copy");
        let n = repo.counts(None).await.expect("counts")[&id];
        assert_eq!((n.passed, n.violations, n.undecided), (1, 1, 0));
        assert!(
            said.take().is_empty(),
            "a rule that only lists says nothing"
        );
        assert_eq!(look!(), 0, "nothing moved: nothing is read");

        // Alerting on: raised without reading anything again, and once.
        rule.severity = Some(Severity::Warning);
        assert!(repo.update(id, &rule).await.expect("update"));
        assert_eq!(look!(), 0);
        assert_eq!(said.take(), ["fire config_rule:no telnet warning"]);
        assert_eq!(look!(), 0);
        assert!(said.take().is_empty());

        // A core that restarts takes the open alert over: no second fire, and it can close it.
        let after = AlertManager::new(crate::tsdb::metric_meaning::alert_title_of);
        after.restore(alerts.active_alerts());
        tick(&repo, &after, &said).await.expect("tick");
        assert!(said.take().is_empty());

        // A newer version whose answer is hidden leaves it open; one that passes closes it.
        recopy(&pool, node, "v2", "transport input cipher x").await;
        sqlx::query(
            "UPDATE node_config_copies SET body = 'transport <redacted>' WHERE node_id = $1",
        )
        .bind(node)
        .execute(&pool)
        .await
        .expect("hidden");
        assert_eq!(look!(), 1, "only the node whose version moved");
        assert_eq!(repo.counts(None).await.expect("counts")[&id].undecided, 1);
        assert!(said.take().is_empty(), "cannot be told is not a pass");
        recopy(&pool, node, "v3", "transport input ssh").await;
        assert_eq!(look!(), 1);
        assert_eq!(said.take(), ["resolve config_rule:no telnet warning"]);

        // In violation again, then out of the rule's folder.
        recopy(&pool, node, "v4", telnet).await;
        look!();
        assert_eq!(said.take().len(), 1);
        rule.group_id = Some(folder);
        assert!(repo.update(id, &rule).await.expect("folder"));
        look!();
        assert!(said.take().is_empty(), "still asked about");
        sqlx::query("UPDATE nodes SET group_id = NULL WHERE id = $1")
            .bind(node)
            .execute(&pool)
            .await
            .expect("move");
        look!();
        assert_eq!(said.take(), ["resolve config_rule:no telnet warning"]);
        assert!(repo.counts(None).await.expect("counts").is_empty());

        // Back to every node, then the backup is switched off.
        rule.group_id = None;
        assert!(repo.update(id, &rule).await.expect("every node"));
        look!();
        assert_eq!(said.take().len(), 1);
        sqlx::query("UPDATE node_config_backup SET enabled = false WHERE node_id = $1")
            .bind(node)
            .execute(&pool)
            .await
            .expect("off");
        look!();
        assert_eq!(said.take(), ["resolve config_rule:no telnet warning"]);
    }

    /// Deleting the rule, switching it off, and setting it to list only each close its alert.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_that_stops_asking_closes_its_alert(pool: PgPool) {
        let repo = ConfigRuleRepo::new(pool.clone());
        let alerts = AlertManager::new(crate::tsdb::metric_meaning::alert_title_of);
        let said = Said::default();
        backed_up(&pool, "sw-01", 1, None, Some("ip http server")).await;
        let base = ConfigRuleSpec {
            severity: Some(Severity::Critical),
            ..spec("ip http server", false)
        };
        for how in ["list only", "off", "delete"] {
            let id = repo.create(&base).await.expect("create");
            tick(&repo, &alerts, &said).await.expect("tick");
            assert_eq!(said.take().len(), 1, "{how}");
            let done = match how {
                "delete" => repo.delete(id).await,
                "off" => {
                    let off = ConfigRuleSpec {
                        enabled: false,
                        ..base.clone()
                    };
                    repo.update(id, &off).await
                }
                _ => {
                    let listed = ConfigRuleSpec {
                        severity: None,
                        ..base.clone()
                    };
                    repo.update(id, &listed).await
                }
            };
            assert!(done.expect("change"));
            tick(&repo, &alerts, &said).await.expect("tick");
            let got = said.take();
            assert!(
                got.len() == 1 && got[0].starts_with("resolve"),
                "{how}: {got:?}"
            );
            repo.delete(id).await.expect("tidy");
        }
    }
}
