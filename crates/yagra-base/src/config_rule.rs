// SPDX-License-Identifier: AGPL-3.0-only
//! Saved checks over the backed-up configurations (ADR-301 stage 2): the rules, and what each node's
//! newest check said.
//!
//! The comparison itself, and when a node is checked again, are core's `oxidized/rules.rs`.

use std::collections::HashMap;

use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;
use yagra_common::Severity;

use crate::config_backup::Platform;
use crate::repo::scope_predicate;

/// What a rule looks for and where. The part a person writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ConfigRuleSpec {
    pub name: String,
    /// A rule switched off checks nothing and closes its alerts.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The words of one line, taken literally, upper and lower case alike.
    pub line: String,
    /// `true`: a configuration without the line is a violation. `false`: one with it is.
    pub must_exist: bool,
    /// `true`: the line starts with these words (indentation aside) and they end where a word ends,
    /// so `vlan 1` is not `vlan 10` and `ip http server` is not `no ip http server`.
    /// `false`: the words may stand anywhere in the line.
    #[serde(default = "yes")]
    pub from_line_start: bool,
    /// The models to check, as oxidized names them (`ios`, `vrp`). Empty: every model.
    #[serde(default)]
    pub models: Vec<String>,
    /// The folder to check, with every folder below it. `null`: every node.
    #[serde(default)]
    pub group_id: Option<Uuid>,
    /// `warning` or `critical` raises an alert for each node in violation. `null`: only listed.
    #[serde(default)]
    pub severity: Option<Severity>,
}

const fn yes() -> bool {
    true
}

/// A saved rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ConfigRule {
    pub id: Uuid,
    #[serde(flatten)]
    pub spec: ConfigRuleSpec,
}

/// A node switched on for config backup, as the rules see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckNode {
    pub node_id: Uuid,
    pub group_id: Option<Uuid>,
    /// The model it is fetched with; `None` when none is known.
    pub model: Option<String>,
    /// The version its copy holds, when that was blanked under the rules asked about.
    pub copied_oid: Option<String>,
}

/// One node's blanked configuration.
#[derive(Debug, Clone)]
pub struct CheckBody {
    pub node_id: Uuid,
    pub oid: String,
    pub body: String,
}

/// What one check of a node said.
#[derive(Debug, Clone)]
pub struct CheckedNode {
    pub node_id: Uuid,
    pub checked_with: Uuid,
    /// Every rule that reached it: `Some(passed)`, or `None` when it could not be told.
    pub verdicts: Vec<(Uuid, Option<bool>)>,
}

/// How many nodes each answer holds for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VerdictCounts {
    pub passed: i64,
    pub violations: i64,
    pub undecided: i64,
}

/// A node that did not pass a rule.
#[derive(Debug, Clone)]
pub struct NotPassed {
    pub node_id: Uuid,
    pub name: String,
    pub group_id: Option<Uuid>,
    /// `false`: a violation. `true`: it could not be told.
    pub undecided: bool,
    /// Its blanked configuration, when there is one to show lines from.
    pub body: Option<String>,
}

/// The config rules and their results.
#[derive(Clone)]
pub struct ConfigRuleRepo {
    pool: PgPool,
}

const COLUMNS: &str =
    "id, name, enabled, line, must_exist, from_line_start, models, group_id, severity";

fn rule_of(r: &sqlx::postgres::PgRow) -> anyhow::Result<ConfigRule> {
    let severity: Option<String> = r.try_get("severity")?;
    Ok(ConfigRule {
        id: r.try_get("id")?,
        spec: ConfigRuleSpec {
            name: r.try_get("name")?,
            enabled: r.try_get("enabled")?,
            line: r.try_get("line")?,
            must_exist: r.try_get("must_exist")?,
            from_line_start: r.try_get("from_line_start")?,
            models: r.try_get("models")?,
            group_id: r.try_get("group_id")?,
            severity: severity.as_deref().and_then(Severity::from_token),
        },
    })
}

impl ConfigRuleRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Every rule, by name.
    pub async fn list(&self) -> anyhow::Result<Vec<ConfigRule>> {
        sqlx::query(&format!(
            "SELECT {COLUMNS} FROM config_rules ORDER BY lower(name), id"
        ))
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(rule_of)
        .collect()
    }

    pub async fn get(&self, id: Uuid) -> anyhow::Result<Option<ConfigRule>> {
        sqlx::query(&format!("SELECT {COLUMNS} FROM config_rules WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(rule_of)
            .transpose()
    }

    pub async fn create(&self, s: &ConfigRuleSpec) -> anyhow::Result<Uuid> {
        Ok(sqlx::query_scalar(
            "INSERT INTO config_rules \
               (name, enabled, line, must_exist, from_line_start, models, group_id, severity) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
        )
        .bind(&s.name)
        .bind(s.enabled)
        .bind(&s.line)
        .bind(s.must_exist)
        .bind(s.from_line_start)
        .bind(&s.models)
        .bind(s.group_id)
        .bind(s.severity.as_ref().map(Severity::as_str))
        .fetch_one(&self.pool)
        .await?)
    }

    /// Change a rule. When what it looks for changes, its results go in the same step: they answered
    /// another question, and its nodes read as not checked until the next check.
    pub async fn update(&self, id: Uuid, s: &ConfigRuleSpec) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(before) = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM config_rules WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .as_ref()
        .map(rule_of)
        .transpose()?
        else {
            return Ok(false);
        };
        sqlx::query(
            "UPDATE config_rules SET name = $2, enabled = $3, line = $4, must_exist = $5, \
               from_line_start = $6, models = $7, group_id = $8, severity = $9, updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(&s.name)
        .bind(s.enabled)
        .bind(&s.line)
        .bind(s.must_exist)
        .bind(s.from_line_start)
        .bind(&s.models)
        .bind(s.group_id)
        .bind(s.severity.as_ref().map(Severity::as_str))
        .execute(&mut *tx)
        .await?;
        let b = &before.spec;
        if (&b.line, b.must_exist, b.from_line_start) != (&s.line, s.must_exist, s.from_line_start)
        {
            sqlx::query("DELETE FROM config_rule_results WHERE rule_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn delete(&self, id: Uuid) -> anyhow::Result<bool> {
        let done = sqlx::query("DELETE FROM config_rules WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Every node in `groups` (every node for `None`) switched on for config backup. `rules` is the
    /// revision of the blanking rules in force.
    pub async fn check_nodes(
        &self,
        groups: Option<&[Uuid]>,
        rules: i32,
    ) -> anyhow::Result<Vec<CheckNode>> {
        sqlx::query(&format!(
            "SELECT n.id, n.group_id, b.model_override, p.name AS profile_name, n.sys_descr, \
                    c.version_oid \
             FROM node_config_backup b JOIN nodes n ON n.id = b.node_id \
             LEFT JOIN profiles p ON p.id = n.profile_id \
             LEFT JOIN node_config_copies c ON c.node_id = b.node_id AND c.rules = $1 \
             WHERE b.enabled AND {}",
            scope_predicate(2, "n.group_id")
        ))
        .bind(rules)
        .bind(groups)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| {
            let picked: Option<String> = r.try_get("model_override")?;
            let platform = Platform {
                profile_name: r.try_get("profile_name")?,
                sys_descr: r.try_get("sys_descr")?,
            };
            Ok(CheckNode {
                node_id: r.try_get("id")?,
                group_id: r.try_get("group_id")?,
                model: picked.or_else(|| platform.model().map(str::to_owned)),
                copied_oid: r.try_get("version_oid")?,
            })
        })
        .collect()
    }

    /// Every folder and its parent.
    pub async fn folder_edges(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>)>> {
        crate::groups::GroupRepo::new(self.pool.clone())
            .edges()
            .await
    }

    /// What each node was last checked with.
    pub async fn checked_with(&self) -> anyhow::Result<HashMap<Uuid, Uuid>> {
        sqlx::query("SELECT node_id, checked_with FROM config_rule_checks")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| Ok((r.try_get("node_id")?, r.try_get("checked_with")?)))
            .collect()
    }

    /// The blanked configurations of `nodes`.
    pub async fn bodies(&self, nodes: &[Uuid], rules: i32) -> anyhow::Result<Vec<CheckBody>> {
        sqlx::query(
            "SELECT node_id, version_oid, body FROM node_config_copies \
             WHERE node_id = ANY($1) AND rules = $2",
        )
        .bind(nodes)
        .bind(rules)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| {
            Ok(CheckBody {
                node_id: r.try_get("node_id")?,
                oid: r.try_get("version_oid")?,
                body: r.try_get("body")?,
            })
        })
        .collect()
    }

    /// Replace what the checks of these nodes said, in one step. A rule or a node deleted meanwhile
    /// is passed over.
    pub async fn store(&self, checked: &[CheckedNode]) -> anyhow::Result<()> {
        let nodes: Vec<Uuid> = checked.iter().map(|c| c.node_id).collect();
        let with: Vec<Uuid> = checked.iter().map(|c| c.checked_with).collect();
        let (mut on, mut rule, mut passed) = (Vec::new(), Vec::new(), Vec::new());
        for c in checked {
            for (r, p) in &c.verdicts {
                on.push(c.node_id);
                rule.push(*r);
                passed.push(*p);
            }
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM config_rule_results r WHERE r.node_id = ANY($1) AND NOT EXISTS \
               (SELECT 1 FROM unnest($2::uuid[], $3::uuid[]) AS t(node_id, rule_id) \
                WHERE t.node_id = r.node_id AND t.rule_id = r.rule_id)",
        )
        .bind(&nodes)
        .bind(&on)
        .bind(&rule)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO config_rule_results AS o (rule_id, node_id, passed) \
             SELECT t.rule_id, t.node_id, t.passed \
             FROM unnest($1::uuid[], $2::uuid[], $3::boolean[]) AS t(node_id, rule_id, passed) \
             JOIN config_rules r ON r.id = t.rule_id JOIN nodes n ON n.id = t.node_id \
             ON CONFLICT (rule_id, node_id) DO UPDATE SET passed = EXCLUDED.passed \
             WHERE o.passed IS DISTINCT FROM EXCLUDED.passed",
        )
        .bind(&on)
        .bind(&rule)
        .bind(&passed)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO config_rule_checks (node_id, checked_with) \
             SELECT t.node_id, t.checked_with \
             FROM unnest($1::uuid[], $2::uuid[]) AS t(node_id, checked_with) \
             JOIN nodes n ON n.id = t.node_id \
             ON CONFLICT (node_id) DO UPDATE SET checked_with = EXCLUDED.checked_with, \
               checked_at = now()",
        )
        .bind(&nodes)
        .bind(&with)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Forget the checks of these nodes: no rule reaches them, or they are no longer backed up.
    pub async fn forget(&self, nodes: &[Uuid]) -> anyhow::Result<()> {
        for table in ["config_rule_results", "config_rule_checks"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE node_id = ANY($1)"))
                .bind(nodes)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// How many of the nodes in `groups` each rule passed, failed and could not decide.
    pub async fn counts(
        &self,
        groups: Option<&[Uuid]>,
    ) -> anyhow::Result<HashMap<Uuid, VerdictCounts>> {
        sqlx::query(&format!(
            "SELECT r.rule_id, count(*) FILTER (WHERE r.passed) AS passed, \
                    count(*) FILTER (WHERE NOT r.passed) AS violations, \
                    count(*) FILTER (WHERE r.passed IS NULL) AS undecided \
             FROM config_rule_results r \
             JOIN node_config_backup b ON b.node_id = r.node_id AND b.enabled \
             JOIN nodes n ON n.id = r.node_id WHERE {} GROUP BY r.rule_id",
            scope_predicate(1, "n.group_id")
        ))
        .bind(groups)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| {
            Ok((
                r.try_get("rule_id")?,
                VerdictCounts {
                    passed: r.try_get("passed")?,
                    violations: r.try_get("violations")?,
                    undecided: r.try_get("undecided")?,
                },
            ))
        })
        .collect()
    }

    /// The nodes in `groups` that did not pass `rule`, violations first, then by name. Hands the
    /// first `limit` to `each` one at a time, so their configurations are never all in memory.
    pub async fn not_passed(
        &self,
        rule: Uuid,
        groups: Option<&[Uuid]>,
        rules: i32,
        limit: i64,
        mut each: impl FnMut(NotPassed) + Send,
    ) -> anyhow::Result<()> {
        let sql = format!(
            "SELECT n.id, n.name, n.group_id, (r.passed IS NULL) AS undecided, c.body \
             FROM config_rule_results r \
             JOIN node_config_backup b ON b.node_id = r.node_id AND b.enabled \
             JOIN nodes n ON n.id = r.node_id \
             LEFT JOIN node_config_copies c ON c.node_id = r.node_id AND c.rules = $3 \
             WHERE r.rule_id = $1 AND r.passed IS NOT TRUE AND {} \
             ORDER BY (r.passed IS NULL), lower(n.name), n.id LIMIT $4",
            scope_predicate(2, "n.group_id")
        );
        let mut rows = sqlx::query(&sql)
            .bind(rule)
            .bind(groups)
            .bind(rules)
            .bind(limit)
            .fetch(&self.pool);
        while let Some(r) = rows.try_next().await? {
            each(NotPassed {
                node_id: r.try_get("id")?,
                name: r.try_get("name")?,
                group_id: r.try_get("group_id")?,
                undecided: r.try_get("undecided")?,
                body: r.try_get("body")?,
            });
        }
        Ok(())
    }

    /// The rules one node did not pass, by name, with whether each could not be told.
    pub async fn not_passed_by(&self, node: Uuid) -> anyhow::Result<Vec<(ConfigRule, bool)>> {
        sqlx::query(
            "SELECT c.id, c.name, c.enabled, c.line, c.must_exist, c.from_line_start, c.models, \
                    c.group_id, c.severity, (r.passed IS NULL) AS undecided \
             FROM config_rule_results r JOIN config_rules c ON c.id = r.rule_id \
             JOIN node_config_backup b ON b.node_id = r.node_id AND b.enabled \
             WHERE r.node_id = $1 AND r.passed IS NOT TRUE \
             ORDER BY (r.passed IS NULL), lower(c.name), c.id",
        )
        .bind(node)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| Ok((rule_of(r)?, r.try_get("undecided")?)))
        .collect()
    }

    /// Every violation of the rules in `rules`, as (rule, node).
    pub async fn violations_of(&self, rules: &[Uuid]) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        sqlx::query(
            "SELECT rule_id, node_id FROM config_rule_results \
             WHERE rule_id = ANY($1) AND NOT passed",
        )
        .bind(rules)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| Ok((r.try_get("rule_id")?, r.try_get("node_id")?)))
        .collect()
    }

    /// Which of `pairs` (rule, node) passed.
    pub async fn passed_among(&self, pairs: &[(Uuid, Uuid)]) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        let (rules, nodes): (Vec<Uuid>, Vec<Uuid>) = pairs.iter().copied().unzip();
        sqlx::query(
            "SELECT r.rule_id, r.node_id FROM config_rule_results r \
             JOIN unnest($1::uuid[], $2::uuid[]) AS t(rule_id, node_id) \
               ON t.rule_id = r.rule_id AND t.node_id = r.node_id \
             WHERE r.passed",
        )
        .bind(&rules)
        .bind(&nodes)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| Ok((r.try_get("rule_id")?, r.try_get("node_id")?)))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_backup::ConfigBackupRepo;
    use crate::config_copy::CopyDue;

    fn spec(line: &str) -> ConfigRuleSpec {
        ConfigRuleSpec {
            name: format!("rule {line}"),
            enabled: true,
            line: line.to_owned(),
            must_exist: false,
            from_line_start: true,
            models: vec!["ios".to_owned()],
            group_id: None,
            severity: Some(Severity::Warning),
        }
    }

    async fn backed_up(pool: &PgPool, name: &str, last: u8, group: Option<Uuid>) -> Uuid {
        let node_id = crate::pgtest::node(pool, name, last, group).await;
        sqlx::query(
            "INSERT INTO node_config_backup (node_id, enabled, input, model_override) \
             VALUES ($1, true, 'ssh', 'ios')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("backup");
        let due = CopyDue {
            node_id,
            oid: "v1".to_owned(),
        };
        ConfigBackupRepo::new(pool.clone())
            .store_copy(&due, 1, "hostname x")
            .await
            .expect("copy");
        node_id
    }

    fn checked(node_id: Uuid, verdicts: &[(Uuid, Option<bool>)]) -> CheckedNode {
        CheckedNode {
            node_id,
            checked_with: Uuid::from_u128(1),
            verdicts: verdicts.to_vec(),
        }
    }

    /// A rule reads back as it was written, and its answers go only when the question changes.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_keeps_its_answers_until_it_asks_something_else(pool: PgPool) {
        let repo = ConfigRuleRepo::new(pool.clone());
        let node = backed_up(&pool, "sw-01", 1, None).await;
        let mut s = spec("ip http server");
        let id = repo.create(&s).await.expect("create");
        assert_eq!(repo.get(id).await.expect("get").expect("one").spec, s);
        repo.store(&[checked(node, &[(id, Some(false))])])
            .await
            .expect("store");

        s.name = "no plain HTTP".to_owned();
        s.severity = None;
        assert!(repo.update(id, &s).await.expect("rename"));
        assert_eq!(repo.list().await.expect("list")[0].spec, s);
        assert_eq!(repo.counts(None).await.expect("n")[&id].violations, 1);

        s.must_exist = true;
        assert!(repo.update(id, &s).await.expect("turn round"));
        assert!(repo.counts(None).await.expect("n").is_empty());

        assert!(repo.delete(id).await.expect("delete"));
        assert!(!repo.delete(id).await.expect("again"));
        assert!(!repo.update(id, &s).await.expect("gone"));
    }

    /// Storing replaces a node's answers, passes over a rule deleted meanwhile, and every read keeps
    /// to the folders asked about.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn answers_are_replaced_counted_and_kept_to_the_folders(pool: PgPool) {
        let repo = ConfigRuleRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "site-a").await;
        let a = backed_up(&pool, "sw-01", 1, Some(g)).await;
        let b = backed_up(&pool, "sw-02", 2, None).await;
        let r1 = repo.create(&spec("one")).await.expect("r1");
        let r2 = repo.create(&spec("two")).await.expect("r2");
        let gone = Uuid::from_u128(99);
        repo.store(&[
            checked(
                a,
                &[(r1, Some(false)), (r2, Some(true)), (gone, Some(true))],
            ),
            checked(b, &[(r1, None), (r2, Some(false))]),
        ])
        .await
        .expect("store");
        let n = |passed, violations, undecided| VerdictCounts {
            passed,
            violations,
            undecided,
        };
        let all = repo.counts(None).await.expect("all");
        assert_eq!((all[&r1], all[&r2]), (n(0, 1, 1), n(1, 1, 0)));
        let mine = repo.counts(Some(&[g])).await.expect("mine");
        assert_eq!((mine[&r1], mine[&r2]), (n(0, 1, 0), n(1, 0, 0)));
        assert!(repo.counts(Some(&[])).await.expect("none").is_empty());

        let mut seen = Vec::new();
        repo.not_passed(r1, None, 1, 10, |x| {
            seen.push((x.node_id, x.undecided, x.body.is_some()));
        })
        .await
        .expect("list");
        assert_eq!(seen, [(a, false, true), (b, true, true)]);
        let mut scoped = 0;
        repo.not_passed(r2, Some(&[g]), 1, 10, |_| scoped += 1)
            .await
            .expect("scoped");
        assert_eq!(scoped, 0, "the violation is on a node outside the folder");
        let by: Vec<_> = repo.not_passed_by(b).await.expect("by node");
        assert_eq!(
            by.iter().map(|(r, u)| (r.id, *u)).collect::<Vec<_>>(),
            [(r2, false), (r1, true)]
        );
        assert_eq!(repo.violations_of(&[r1]).await.expect("v"), [(r1, a)]);
        assert_eq!(
            repo.passed_among(&[(r2, a), (r2, b), (r1, b)])
                .await
                .expect("p"),
            [(r2, a)]
        );

        // A later check without r1 takes its answer away; forgetting takes the rest.
        repo.store(&[checked(a, &[(r2, Some(true))])])
            .await
            .expect("again");
        assert_eq!(repo.counts(None).await.expect("n")[&r1], n(0, 0, 1));
        repo.forget(&[a, b]).await.expect("forget");
        assert!(repo.counts(None).await.expect("n").is_empty());
        assert!(repo.checked_with().await.expect("w").is_empty());
    }

    /// Deleting the folder a rule is for deletes the rule: it must not widen to every node.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_goes_with_its_folder(pool: PgPool) {
        let repo = ConfigRuleRepo::new(pool.clone());
        let g = crate::pgtest::group(&pool, "site-a").await;
        let s = ConfigRuleSpec {
            group_id: Some(g),
            ..spec("one")
        };
        repo.create(&s).await.expect("create");
        sqlx::query("DELETE FROM node_groups WHERE id = $1")
            .bind(g)
            .execute(&pool)
            .await
            .expect("folder");
        assert!(repo.list().await.expect("list").is_empty());
    }

    /// The model is the one a person picked, else what the profile says; a copy blanked under other
    /// rules is no copy.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_is_read_with_its_model_and_its_copy(pool: PgPool) {
        let repo = ConfigRuleRepo::new(pool.clone());
        let node = backed_up(&pool, "sw-01", 1, None).await;
        let one = repo.check_nodes(None, 1).await.expect("nodes").remove(0);
        assert_eq!(one.node_id, node);
        assert_eq!(
            (one.model.as_deref(), one.copied_oid.as_deref()),
            (Some("ios"), Some("v1"))
        );
        let other = repo.check_nodes(None, 2).await.expect("nodes").remove(0);
        assert_eq!(other.copied_oid, None);
        assert!(repo.bodies(&[node], 2).await.expect("bodies").is_empty());
        assert_eq!(repo.bodies(&[node], 1).await.expect("bodies").len(), 1);
    }
}
