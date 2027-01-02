// SPDX-License-Identifier: AGPL-3.0-only
//! The newest configuration of each backed-up node, secrets blanked, and the search over it
//! (ADR-301).
//!
//! What is stored is already blanked, so nothing here can be asked for a secret. Who blanks it is
//! core's `oxidized/copies.rs`; `rules` is the revision of the rules it used, and a row written
//! under another revision is neither searched nor counted as searched.

use futures::TryStreamExt;
use sqlx::Row;
use uuid::Uuid;

use crate::config_backup::ConfigBackupRepo;
use crate::repo::scope_predicate;

/// A node whose copy is missing, of an older version, or blanked under other rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyDue {
    pub node_id: Uuid,
    /// The version to copy.
    pub oid: String,
}

/// One node whose configuration holds the words searched for.
#[derive(Debug, Clone)]
pub struct CopyHit {
    pub node_id: Uuid,
    pub name: String,
    pub group_id: Option<Uuid>,
    /// Its whole configuration, secrets blanked.
    pub body: String,
}

/// How much of the fleet a search can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyCoverage {
    /// Nodes backed up with a copy to search.
    pub searched: i64,
    /// Nodes backed up without one: never fetched, or not copied yet.
    pub not_searched: i64,
}

/// `text` as an `ILIKE` pattern that finds it anywhere, its own `%`, `_` and `\` taken literally.
fn contains_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('%');
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

impl ConfigBackupRepo {
    /// The nodes to copy, given the revision of the blanking rules now in force.
    pub async fn copies_due(&self, rules: i32) -> anyhow::Result<Vec<CopyDue>> {
        let rows = sqlx::query(
            "SELECT b.node_id, b.last_version_oid FROM node_config_backup b \
             LEFT JOIN node_config_copies c ON c.node_id = b.node_id \
             WHERE b.enabled AND b.last_version_oid IS NOT NULL \
               AND (c.node_id IS NULL OR c.version_oid <> b.last_version_oid OR c.rules <> $1) \
             ORDER BY b.node_id",
        )
        .bind(rules)
        .fetch_all(self.pool())
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(CopyDue {
                    node_id: r.try_get("node_id")?,
                    oid: r.try_get("last_version_oid")?,
                })
            })
            .collect()
    }

    /// Store a node's blanked configuration. A node deleted meanwhile is skipped.
    pub async fn store_copy(&self, due: &CopyDue, rules: i32, body: &str) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO node_config_copies (node_id, version_oid, rules, body) \
             SELECT id, $2, $3, $4 FROM nodes WHERE id = $1 \
             ON CONFLICT (node_id) DO UPDATE SET version_oid = EXCLUDED.version_oid, \
               rules = EXCLUDED.rules, body = EXCLUDED.body, copied_at = now()",
        )
        .bind(due.node_id)
        .bind(&due.oid)
        .bind(rules)
        // PostgreSQL text holds no NUL, and a device that prints one must not be left out for it.
        .bind(body.replace('\0', ""))
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Drop the copies of nodes that are no longer backed up.
    pub async fn drop_unused_copies(&self) -> anyhow::Result<u64> {
        Ok(sqlx::query(
            "DELETE FROM node_config_copies c WHERE NOT EXISTS \
               (SELECT 1 FROM node_config_backup b WHERE b.node_id = c.node_id AND b.enabled)",
        )
        .execute(self.pool())
        .await?
        .rows_affected())
    }

    /// How many of the nodes in `groups` (every node for `None`) a search can see.
    pub async fn copy_coverage(
        &self,
        groups: Option<&[Uuid]>,
        rules: i32,
    ) -> anyhow::Result<CopyCoverage> {
        let row = sqlx::query(&format!(
            "SELECT count(c.node_id) AS searched, count(*) - count(c.node_id) AS not_searched \
             FROM node_config_backup b JOIN nodes n ON n.id = b.node_id \
             LEFT JOIN node_config_copies c ON c.node_id = b.node_id AND c.rules = $1 \
             WHERE b.enabled AND {}",
            scope_predicate(2, "n.group_id")
        ))
        .bind(rules)
        .bind(groups)
        .fetch_one(self.pool())
        .await?;
        Ok(CopyCoverage {
            searched: row.try_get("searched")?,
            not_searched: row.try_get("not_searched")?,
        })
    }

    /// The nodes in `groups` whose configuration holds `text`, upper and lower case alike, by name.
    /// Hands the first `limit` to `each` one at a time, so their configurations are never all in
    /// memory, and answers how many there are in all.
    pub async fn search_copies(
        &self,
        text: &str,
        groups: Option<&[Uuid]>,
        rules: i32,
        limit: i64,
        mut each: impl FnMut(CopyHit) + Send,
    ) -> anyhow::Result<i64> {
        let sql = format!(
            "SELECT n.id, n.name, n.group_id, c.body, count(*) OVER () AS matched \
             FROM node_config_copies c \
             JOIN node_config_backup b ON b.node_id = c.node_id AND b.enabled \
             JOIN nodes n ON n.id = c.node_id \
             WHERE c.rules = $1 AND {} AND c.body ILIKE $3 \
             ORDER BY lower(n.name), n.id LIMIT $4",
            scope_predicate(2, "n.group_id")
        );
        let mut rows = sqlx::query(&sql)
            .bind(rules)
            .bind(groups)
            .bind(contains_pattern(text))
            .bind(limit)
            .fetch(self.pool());
        let mut matched = 0;
        while let Some(r) = rows.try_next().await? {
            matched = r.try_get("matched")?;
            each(CopyHit {
                node_id: r.try_get("id")?,
                name: r.try_get("name")?,
                group_id: r.try_get("group_id")?,
                body: r.try_get("body")?,
            });
        }
        Ok(matched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    #[test]
    fn the_words_searched_for_are_never_wildcards() {
        assert_eq!(contains_pattern(r"a%b_c\d"), r"%a\%b\_c\\d%");
    }

    async fn backed_up(pool: &PgPool, name: &str, last: u8, oid: Option<&str>) -> Uuid {
        let node = crate::pgtest::node(pool, name, last, None).await;
        sqlx::query(
            "INSERT INTO node_config_backup (node_id, enabled, input, last_version_oid) \
             VALUES ($1, true, 'ssh', $2)",
        )
        .bind(node)
        .bind(oid)
        .execute(pool)
        .await
        .expect("backup");
        node
    }

    async fn find(repo: &ConfigBackupRepo, text: &str, rules: i32) -> Vec<String> {
        let mut names = Vec::new();
        let n = repo
            .search_copies(text, None, rules, 100, |h| names.push(h.name))
            .await
            .expect("search");
        assert_eq!(usize::try_from(n).unwrap(), names.len());
        names
    }

    /// A copy is due until it is of the newest version under the rules in force, and one written
    /// under other rules is neither searched nor counted as searched.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_copy_follows_the_version_the_rules_and_the_switch(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let a = backed_up(&pool, "sw-01", 1, Some("v1")).await;
        backed_up(&pool, "sw-02", 2, None).await;
        let due = repo.copies_due(1).await.expect("due");
        assert_eq!(
            due,
            vec![CopyDue {
                node_id: a,
                oid: "v1".to_owned()
            }]
        );
        repo.store_copy(&due[0], 1, "line vty 0 4\n transport input TELNET\0\n")
            .await
            .expect("store");
        assert!(repo.copies_due(1).await.expect("due").is_empty());
        assert_eq!(find(&repo, "input telnet", 1).await, ["sw-01"]);
        assert!(find(&repo, "input%telnet", 1).await.is_empty());
        assert!(find(&repo, "input_telnet", 1).await.is_empty());
        let seen = |searched, not_searched| CopyCoverage {
            searched,
            not_searched,
        };
        assert_eq!(repo.copy_coverage(None, 1).await.expect("n"), seen(1, 1));

        // Other rules: due again, and out of the search until written.
        assert_eq!(repo.copies_due(2).await.expect("due").len(), 1);
        assert!(find(&repo, "telnet", 2).await.is_empty());
        assert_eq!(repo.copy_coverage(None, 2).await.expect("n"), seen(0, 2));

        // A newer version: due again, still searched meanwhile.
        sqlx::query("UPDATE node_config_backup SET last_version_oid = 'v2' WHERE node_id = $1")
            .bind(a)
            .execute(&pool)
            .await
            .expect("version");
        assert_eq!(repo.copies_due(1).await.expect("due")[0].oid, "v2");
        assert_eq!(find(&repo, "telnet", 1).await, ["sw-01"]);

        // Switched off: not searched, and the copy goes.
        sqlx::query("UPDATE node_config_backup SET enabled = false WHERE node_id = $1")
            .bind(a)
            .execute(&pool)
            .await
            .expect("off");
        assert!(find(&repo, "telnet", 1).await.is_empty());
        assert!(repo.copies_due(1).await.expect("due").is_empty());
        assert_eq!(repo.drop_unused_copies().await.expect("drop"), 1);
    }

    /// More nodes match than are handed back: the count still says how many.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_search_past_the_limit_still_counts_every_node(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        for i in 1..=3u8 {
            backed_up(&pool, &format!("sw-0{i}"), i, Some("v")).await;
        }
        for d in repo.copies_due(1).await.expect("due") {
            repo.store_copy(&d, 1, "ntp server 192.0.2.1")
                .await
                .expect("store");
        }
        let mut names = Vec::new();
        let n = repo
            .search_copies("ntp", None, 1, 2, |h| names.push(h.name))
            .await
            .expect("search");
        assert_eq!(
            (n, names),
            (3, vec!["sw-01".to_owned(), "sw-02".to_owned()])
        );
    }
}
