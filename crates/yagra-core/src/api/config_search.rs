// SPDX-License-Identifier: AGPL-3.0-only
//! Search the newest backed-up configuration of every node at once (ADR-301).
//!
//! `POST /api/v1/config-backups/search`, `ManageConfig` like the text of one version. It reads the
//! copies `oxidized/copies.rs` keeps, whose secrets were blanked before they were stored: a search
//! over the text itself would let a caller find a secret by trying values.
//!
//! A `POST` although it changes nothing, so the words searched for stay out of the web server's log.
//! `/mcp`'s `search_node_configs` runs the same [`search`].

use axum::{routing::post, Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, Scoped};
use super::scope::NodeScope;
use super::ApiState;
use crate::mcp::config_text::{redact_line, RULES_REVISION};

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(search_configs))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/v1/config-backups/search", post(search_configs))
}

const MIN_CHARS: usize = 2;
const MAX_CHARS: usize = 200;
/// Nodes one answer carries over REST.
const MAX_NODES: u32 = 500;
/// Matching lines shown per node.
const LINES_PER_NODE: usize = 5;

/// Searches running at once in this process. Each reads every stored configuration, so a third
/// waits rather than taking another database connection and another CPU for seconds.
static RUNNING: Semaphore = Semaphore::const_new(2);

/// Wait for a turn to read every stored configuration: one limit for the search and for trying a
/// config rule.
pub(super) async fn turn() -> Result<SemaphorePermit<'static>, ApiError> {
    RUNNING.acquire().await.map_err(|e| {
        ApiError::from_internal(
            &e,
            "wait to read device configurations",
            "failed to search the configurations",
        )
    })
}

/// What to look for.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct ConfigSearchBody {
    /// The words to find in one line, 2 to 200 characters, upper and lower case alike. Taken
    /// literally: no wildcards and no regular expression.
    query: String,
}

/// One matching line.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigSearchLine {
    /// The line's position in the configuration, from 1.
    pub n: usize,
    /// The line, with secrets replaced by `<redacted>`.
    pub text: String,
}

/// One node whose newest configuration matches.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigSearchNode {
    pub node_id: Uuid,
    pub name: String,
    /// The folder it is in; `null` at the root.
    pub group_id: Option<Uuid>,
    /// How many of its lines match.
    pub matched_lines: usize,
    /// The first five of them.
    pub lines: Vec<ConfigSearchLine>,
}

/// What a search over the newest configurations found.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigSearchResult {
    /// The matching nodes, by name. At most 500: `matched_nodes` says how many there are.
    pub nodes: Vec<ConfigSearchNode>,
    pub matched_nodes: i64,
    /// Nodes backed up whose newest configuration was searched.
    pub searched: i64,
    /// Nodes backed up that were not searched, because no configuration of theirs is stored yet.
    /// They are not nodes without a match.
    pub not_searched: i64,
    /// The words look for a secret's value. Secrets are blanked before the search, so finding
    /// nothing does not mean the value is not in use.
    pub asks_for_secret: bool,
}

fn bad_query(why: &str) -> ApiError {
    ApiError::bad_request("invalid_config_search", why)
}

/// The words to find, trimmed, or why they cannot be searched for.
fn checked(query: &str) -> Result<&str, ApiError> {
    let q = query.trim();
    if !(MIN_CHARS..=MAX_CHARS).contains(&q.chars().count()) {
        return Err(bad_query("query must be 2 to 200 characters"));
    }
    if q.chars().any(char::is_control) {
        return Err(bad_query("query must be one line of text"));
    }
    Ok(q)
}

/// Search what `scope` can see, with at most `limit` nodes in the answer. The caller has already
/// checked `ManageConfig`.
pub(crate) async fn search(
    admin: &super::AdminState,
    scope: &NodeScope,
    query: &str,
    limit: u32,
) -> ApiResult<ConfigSearchResult> {
    let query = checked(query)?;
    let line_match = regex::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()
        .map_err(|_| bad_query("query cannot be searched for"))?;
    let failed = |e: anyhow::Error| {
        ApiError::from_internal(
            e.as_ref(),
            "search device configurations",
            "failed to search the configurations",
        )
    };
    let _turn = turn().await?;
    let groups = scope.group_filter();
    let coverage = admin
        .config_backup
        .copy_coverage(groups, RULES_REVISION)
        .await
        .map_err(failed)?;
    let mut nodes = Vec::new();
    let matched_nodes = admin
        .config_backup
        .search_copies(query, groups, RULES_REVISION, i64::from(limit), |hit| {
            let mut matched_lines = 0;
            let mut lines = Vec::new();
            for (i, text) in hit.body.lines().enumerate() {
                if line_match.is_match(text) {
                    matched_lines += 1;
                    if lines.len() < LINES_PER_NODE {
                        lines.push(ConfigSearchLine {
                            n: i + 1,
                            text: text.to_owned(),
                        });
                    }
                }
            }
            nodes.push(ConfigSearchNode {
                node_id: hit.node_id,
                name: hit.name,
                group_id: hit.group_id,
                matched_lines,
                lines,
            });
        })
        .await
        .map_err(failed)?;
    Ok(ConfigSearchResult {
        nodes,
        matched_nodes,
        searched: coverage.searched,
        not_searched: coverage.not_searched,
        asks_for_secret: redact_line(query).1,
    })
}

#[utoipa::path(
    post, path = "/api/v1/config-backups/search", tag = "nodes",
    request_body = ConfigSearchBody,
    responses(
        (status = 200, description = "The nodes the caller can see whose newest backed-up configuration holds the words in one line. Secrets are blanked before the search, so a secret's value is never found. It changes nothing", body = ConfigSearchResult),
        (status = 400, description = "Fewer than 2 or more than 200 characters, or more than one line (`invalid_config_search`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn search_configs(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<ConfigSearchBody>,
) -> ApiResult<Json<ConfigSearchResult>> {
    Ok(Json(search(&admin, &scope, &body.query, MAX_NODES).await?))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::api::tests_support::{live_state, scoped_token, send, token};
    use axum::http::StatusCode;
    use serde_json::json;
    use yagra_base::config_copy::CopyDue;
    use yagra_common::Role;

    const PATH: &str = "/api/v1/config-backups/search";

    /// A node switched on for config backup, with a copy made from `text` when there is one.
    pub(crate) async fn backed_up(
        pool: &sqlx::PgPool,
        name: &str,
        last: u8,
        group: Option<Uuid>,
        text: Option<&str>,
    ) -> Uuid {
        let node_id = yagra_base::pgtest::node(pool, name, last, group).await;
        sqlx::query(
            "INSERT INTO node_config_backup (node_id, enabled, input) VALUES ($1, true, 'ssh')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("backup");
        if let Some(text) = text {
            yagra_base::config_backup::ConfigBackupRepo::new(pool.clone())
                .store_copy(
                    &CopyDue {
                        node_id,
                        oid: "v1".to_owned(),
                    },
                    RULES_REVISION,
                    &crate::oxidized::copies::searchable(text),
                )
                .await
                .expect("copy");
        }
        node_id
    }

    #[test]
    fn words_that_cannot_be_searched_for_are_refused() {
        assert_eq!(checked("  ntp ").ok(), Some("ntp"));
        for bad in ["", " a ", "a\nb", &"x".repeat(201)] {
            assert!(checked(bad).is_err(), "{bad:?}");
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_search_names_the_lines_and_never_finds_a_secret(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let text = "hostname sw-01\nsnmp-server community hunter2 RO\nline vty 0 4\n \
                    transport input TELNET ssh\n-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n\
                    -----END RSA PRIVATE KEY-----";
        let a = backed_up(&pool, "sw-01", 1, None, Some(text)).await;
        backed_up(&pool, "sw-02", 2, None, Some("transport input ssh")).await;
        backed_up(&pool, "sw-03", 3, None, None).await;
        let op = token(&st, Role::Operator);

        let ask = |q: &str| json!({ "query": q });
        let (status, body) = send(&st, "POST", PATH, &op, Some(ask("input telnet"))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["matched_nodes"], 1);
        assert_eq!(
            (&body["searched"], &body["not_searched"]),
            (&json!(2), &json!(1))
        );
        assert_eq!(body["nodes"][0]["node_id"], a.to_string());
        assert_eq!(
            body["nodes"][0]["lines"],
            json!([{ "n": 4, "text": " transport input TELNET ssh" }])
        );
        assert_eq!(body["asks_for_secret"], false);

        // The line is found, the value is not; asking for the value says why.
        let (_, body) = send(&st, "POST", PATH, &op, Some(ask("snmp-server community"))).await;
        assert_eq!(body["matched_nodes"], 1);
        assert!(!body.to_string().contains("hunter2"), "{body}");
        for secret in ["hunter2", "MIIabc"] {
            let (_, body) = send(&st, "POST", PATH, &op, Some(ask(secret))).await;
            assert_eq!(body["matched_nodes"], 0, "{body}");
        }
        let (_, body) = send(&st, "POST", PATH, &op, Some(ask("community hunter2"))).await;
        assert_eq!(body["asks_for_secret"], true);

        let (status, body) = send(&st, "POST", PATH, &op, Some(ask("x"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "invalid_config_search");
        let viewer = token(&st, Role::Viewer);
        let (status, _) = send(&st, "POST", PATH, &viewer, Some(ask("telnet"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_caller_limited_to_a_folder_learns_nothing_of_the_others(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let mine = yagra_base::pgtest::group(&pool, "site-a").await;
        let other = yagra_base::pgtest::group(&pool, "site-b").await;
        backed_up(&pool, "sw-01", 1, Some(mine), Some("ntp server 192.0.2.1")).await;
        backed_up(&pool, "sw-02", 2, Some(other), Some("ntp server 192.0.2.1")).await;
        backed_up(&pool, "sw-03", 3, Some(other), None).await;
        backed_up(&pool, "sw-04", 4, None, Some("ntp server 192.0.2.1")).await;
        let q = Some(json!({ "query": "ntp server" }));
        let (status, body) = send(&st, "POST", PATH, &scoped_token(&st, &[mine]), q).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["nodes"].as_array().map(Vec::len), Some(1));
        assert_eq!(body["nodes"][0]["name"], "sw-01");
        assert_eq!(
            [
                &body["matched_nodes"],
                &body["searched"],
                &body["not_searched"]
            ],
            [&json!(1), &json!(1), &json!(0)]
        );
    }
}
