// SPDX-License-Identifier: AGPL-3.0-only
//! Saved checks over every backed-up configuration (ADR-301 stage 2): the rules, and the nodes that
//! do not meet them. The checking is `oxidized/rules.rs`.
//!
//! `ManageConfig` on every route, like the text of a configuration: an answer shows its lines, always
//! with secrets blanked. The rules are the deployment's own; what they found is kept to the folders
//! the caller can see, the counts included.

use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yagra_base::config_rule::{ConfigRule, ConfigRuleSpec, VerdictCounts};
use yagra_common::Severity;

use super::config_search::ConfigSearchLine;
use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, Scoped, VisibleNode};
use super::scope::{require_fleet_wide, NodeScope};
use super::util::CreatedId;
use super::{AdminState, ApiState};
use crate::mcp::config_text::RULES_REVISION;
use crate::oxidized::rules::{self, LineMatch, LineProblem, Matcher, Reach};

/// An Operator holds ManageConfig and can be restricted to folders; a rule reaches past them, and
/// can raise alerts there.
const SCOPED_WRITE: &str =
    "a config rule applies across folders, so an account restricted to folders cannot change one";

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_config_rules,
    create_config_rule,
    update_config_rule,
    delete_config_rule,
    try_config_rule,
    config_rule_violations,
    node_config_rules
))]
pub(super) struct Doc;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/config-rules",
            get(list_config_rules).post(create_config_rule),
        )
        .route(
            "/api/v1/config-rules/:id",
            put(update_config_rule).delete(delete_config_rule),
        )
        .route("/api/v1/config-rules/test", post(try_config_rule))
        .route(
            "/api/v1/config-rules/:id/violations",
            get(config_rule_violations),
        )
        .route(
            "/api/v1/nodes/:node_id/config-rules",
            get(node_config_rules),
        )
}

/// Nodes one answer carries over REST.
const MAX_NODES: u32 = 500;
/// Lines shown per node.
const LINES_PER_NODE: usize = 5;

/// A saved rule and how the nodes the caller can see stand.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigRuleView {
    #[serde(flatten)]
    pub rule: ConfigRule,
    #[serde(flatten)]
    pub counts: ConfigRuleCounts,
}

/// How many nodes each answer holds for. A node that is not backed up is in none of them.
#[derive(Debug, Clone, Copy, Default, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigRuleCounts {
    pub passed: i64,
    pub violations: i64,
    /// Nodes whose answer is hidden behind a blanked secret: neither a pass nor a violation.
    pub undecided: i64,
    /// Nodes the rule is about with no answer yet: nothing of theirs is stored, or the check has not
    /// come round since the rule changed.
    pub not_checked: i64,
}

/// A node that does not meet a rule.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigRuleNode {
    pub node_id: Uuid,
    pub name: String,
    /// The folder it is in; `null` at the root.
    pub group_id: Option<Uuid>,
    /// `true`: the answer is hidden behind a blanked secret. `false`: a violation.
    pub undecided: bool,
    /// The first five lines the answer comes from. Empty when a line is missing.
    pub lines: Vec<ConfigSearchLine>,
}

/// The nodes that do not meet one rule.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigRuleViolations {
    /// Violations first, then the undecided, each by name. At most 500: the counts say how many
    /// there are.
    pub nodes: Vec<ConfigRuleNode>,
    pub violations: i64,
    pub undecided: i64,
}

/// A rule one node does not meet.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct NodeConfigRule {
    #[serde(flatten)]
    pub rule: ConfigRule,
    /// `true`: the answer is hidden behind a blanked secret. `false`: a violation.
    pub undecided: bool,
    /// The first five lines the answer comes from. Empty when a line is missing.
    pub lines: Vec<ConfigSearchLine>,
}

fn bad(why: impl Into<String>) -> ApiError {
    ApiError::bad_request("invalid_config_rule", why.into())
}

/// What a rule looks for, checked and tidied.
fn checked_line(line: &str) -> Result<String, ApiError> {
    match rules::line_problem(line) {
        None => Ok(line.trim().to_owned()),
        Some(LineProblem::Length) => Err(bad("line must be 2 to 200 characters")),
        Some(LineProblem::NotOneLine) => Err(bad("line must be one line of text")),
        Some(LineProblem::Secret) => Err(ApiError::bad_request(
            "config_rule_names_secret",
            "line names the value of a secret; secrets are blanked before the check, so it can \
             never be found",
        )),
    }
}

fn checked(mut spec: ConfigRuleSpec) -> Result<ConfigRuleSpec, ApiError> {
    spec.name = super::util::bounded_name(&spec.name, 120, "invalid_config_rule")?.to_owned();
    spec.line = checked_line(&spec.line)?;
    checked_target(&mut spec)?;
    Ok(spec)
}

fn checked_target(spec: &mut ConfigRuleSpec) -> Result<(), ApiError> {
    if let Some(m) = spec
        .models
        .iter()
        .find(|m| !yagra_common::oxidized_model::is_model(m))
    {
        return Err(bad(format!("unknown model {m:?}")));
    }
    spec.models.sort_unstable();
    spec.models.dedup();
    match spec.severity {
        None | Some(Severity::Warning | Severity::Critical) => Ok(()),
        Some(Severity::Info | Severity::Unreachable) => {
            Err(bad("severity must be warning, critical or null"))
        }
    }
}

fn no_rule(id: Uuid) -> ApiError {
    ApiError::not_found("config_rule_not_found", format!("no config rule {id}"))
}

fn failed(what: &'static str) -> impl Fn(anyhow::Error) -> ApiError {
    move |e| ApiError::from_internal(e.as_ref(), what, "failed to read or write the config rules")
}

/// A folder that does not exist, or was just deleted, is the caller's mistake.
fn write_failed(what: &'static str) -> impl Fn(anyhow::Error) -> ApiError {
    move |e| {
        let fk = e
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .is_some_and(|db| db.is_foreign_key_violation());
        if fk {
            return ApiError::bad_request(
                "unknown_target",
                "the folder the rule names does not exist",
            );
        }
        failed(what)(e)
    }
}

/// Every rule, with how the nodes `scope` can see stand.
pub(crate) async fn list(admin: &AdminState, scope: &NodeScope) -> ApiResult<Vec<ConfigRuleView>> {
    let failed = failed("list config rules");
    let groups = scope.group_filter();
    let all = admin.config_rules.list().await.map_err(&failed)?;
    let edges = admin.groups.cached_edges().await.map_err(&failed)?;
    let nodes = admin
        .config_rules
        .check_nodes(groups, RULES_REVISION)
        .await
        .map_err(&failed)?;
    let about = Reach::new(all.clone(), &edges).sizes(&nodes);
    let said = admin.config_rules.counts(groups).await.map_err(&failed)?;
    Ok(all
        .into_iter()
        .map(|rule| {
            let counts = match about.get(&rule.id) {
                Some(about) => {
                    let VerdictCounts {
                        passed,
                        violations,
                        undecided,
                    } = said.get(&rule.id).copied().unwrap_or_default();
                    ConfigRuleCounts {
                        passed,
                        violations,
                        undecided,
                        not_checked: (about - passed - violations - undecided).max(0),
                    }
                }
                // Switched off: it is about no node, whatever its last check said.
                None => ConfigRuleCounts::default(),
            };
            ConfigRuleView { rule, counts }
        })
        .collect())
}

/// The lines of a node's blanked configuration its answer comes from.
fn lines_of(spec: &ConfigRuleSpec, undecided: bool, body: Option<&str>) -> Vec<ConfigSearchLine> {
    let kind = if undecided {
        LineMatch::Hidden
    } else {
        LineMatch::Yes
    };
    Matcher::new(spec)
        .lines(body.unwrap_or_default(), kind, LINES_PER_NODE)
        .into_iter()
        .map(|(n, text)| ConfigSearchLine { n, text })
        .collect()
}

/// The nodes `scope` can see that do not meet `id`.
pub(crate) async fn violations(
    admin: &AdminState,
    scope: &NodeScope,
    id: Uuid,
    limit: u32,
) -> ApiResult<ConfigRuleViolations> {
    let failed = failed("list config rule violations");
    let groups = scope.group_filter();
    let rule = admin
        .config_rules
        .get(id)
        .await
        .map_err(&failed)?
        .ok_or_else(|| no_rule(id))?;
    if !rule.spec.enabled {
        return Ok(ConfigRuleViolations {
            nodes: Vec::new(),
            violations: 0,
            undecided: 0,
        });
    }
    let counts = admin
        .config_rules
        .counts(groups)
        .await
        .map_err(&failed)?
        .get(&id)
        .copied()
        .unwrap_or_default();
    let mut nodes = Vec::new();
    admin
        .config_rules
        .not_passed(id, groups, RULES_REVISION, i64::from(limit), |n| {
            nodes.push(ConfigRuleNode {
                lines: lines_of(&rule.spec, n.undecided, n.body.as_deref()),
                node_id: n.node_id,
                name: n.name,
                group_id: n.group_id,
                undecided: n.undecided,
            });
        })
        .await
        .map_err(&failed)?;
    Ok(ConfigRuleViolations {
        nodes,
        violations: counts.violations,
        undecided: counts.undecided,
    })
}

/// The rules one node does not meet. The caller has already checked that the node is visible.
pub(crate) async fn node_rules(admin: &AdminState, node: Uuid) -> ApiResult<Vec<NodeConfigRule>> {
    let failed = failed("list a node's config rules");
    let mut found = admin
        .config_rules
        .not_passed_by(node)
        .await
        .map_err(&failed)?;
    found.retain(|(rule, _)| rule.spec.enabled);
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let bodies = admin
        .config_rules
        .bodies(&[node], RULES_REVISION)
        .await
        .map_err(&failed)?;
    let body = bodies.first().map(|b| b.body.as_str());
    Ok(found
        .into_iter()
        .map(|(rule, undecided)| NodeConfigRule {
            lines: lines_of(&rule.spec, undecided, body),
            rule,
            undecided,
        })
        .collect())
}

#[utoipa::path(
    get, path = "/api/v1/config-rules", tag = "nodes",
    responses(
        (status = 200, description = "The saved checks over device configurations, by name, each with how many of the nodes the caller can see passed, violate it, could not be decided, and were not checked", body = Vec<ConfigRuleView>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_config_rules(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
) -> ApiResult<Json<Vec<ConfigRuleView>>> {
    Ok(Json(list(&admin, &scope).await?))
}

#[utoipa::path(
    post, path = "/api/v1/config-rules", tag = "nodes",
    request_body = ConfigRuleSpec,
    responses(
        (status = 201, description = "Rule created. It is checked within a minute", body = CreatedId),
        (status = 400, description = "A field is outside its accepted range (`invalid_config_rule`), the line names a secret's value (`config_rule_names_secret`), or the folder does not exist (`unknown_target`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn create_config_rule(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<ConfigRuleSpec>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    require_fleet_wide(&scope, SCOPED_WRITE)?;
    let id = admin
        .config_rules
        .create(&checked(body)?)
        .await
        .map_err(write_failed("create a config rule"))?;
    rules::wake();
    Ok((StatusCode::CREATED, Json(CreatedId { id })))
}

#[utoipa::path(
    put, path = "/api/v1/config-rules/{id}", tag = "nodes",
    params(("id" = Uuid, Path, description = "Config rule id")),
    request_body = ConfigRuleSpec,
    responses(
        (status = 204, description = "Rule updated. When what it looks for changed, its nodes read as not checked until the next check, within a minute"),
        (status = 400, description = "A field is outside its accepted range (`invalid_config_rule`), the line names a secret's value (`config_rule_names_secret`), or the folder does not exist (`unknown_target`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such config rule", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn update_config_rule(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<ConfigRuleSpec>,
) -> ApiResult<StatusCode> {
    require_fleet_wide(&scope, SCOPED_WRITE)?;
    let found = admin
        .config_rules
        .update(id, &checked(body)?)
        .await
        .map_err(write_failed("update a config rule"))?;
    if !found {
        return Err(no_rule(id));
    }
    rules::wake();
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete, path = "/api/v1/config-rules/{id}", tag = "nodes",
    params(("id" = Uuid, Path, description = "Config rule id")),
    responses(
        (status = 204, description = "Rule deleted. Its open alerts close within a minute"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig, or the account is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such config rule", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn delete_config_rule(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    require_fleet_wide(&scope, SCOPED_WRITE)?;
    let found = admin
        .config_rules
        .delete(id)
        .await
        .map_err(failed("delete a config rule"))?;
    if !found {
        return Err(no_rule(id));
    }
    rules::wake();
    Ok(StatusCode::NO_CONTENT)
}

/// A rule to try before it is saved.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct ConfigRuleTry {
    /// The words of one line, 2 to 200 characters.
    line: String,
    must_exist: bool,
    from_line_start: bool,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    group_id: Option<Uuid>,
}

#[utoipa::path(
    post, path = "/api/v1/config-rules/test", tag = "nodes",
    request_body = ConfigRuleTry,
    responses(
        (status = 200, description = "How the nodes the caller can see would stand under this rule. It saves nothing and raises nothing", body = ConfigRuleCounts),
        (status = 400, description = "A field is outside its accepted range (`invalid_config_rule`), or the line names a secret's value (`config_rule_names_secret`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn try_config_rule(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<ConfigRuleTry>,
) -> ApiResult<Json<ConfigRuleCounts>> {
    let failed = failed("try a config rule");
    let mut spec = ConfigRuleSpec {
        name: String::new(),
        enabled: true,
        line: checked_line(&body.line)?,
        must_exist: body.must_exist,
        from_line_start: body.from_line_start,
        models: body.models,
        group_id: body.group_id,
        severity: None,
    };
    checked_target(&mut spec)?;
    let _turn = super::config_search::turn().await?;
    let edges = admin.groups.cached_edges().await.map_err(&failed)?;
    let p = rules::preview(&admin.config_rules, spec, &edges, scope.group_filter())
        .await
        .map_err(&failed)?;
    Ok(Json(ConfigRuleCounts {
        passed: p.passed,
        violations: p.violations,
        undecided: p.undecided,
        not_checked: p.not_checked,
    }))
}

#[utoipa::path(
    get, path = "/api/v1/config-rules/{id}/violations", tag = "nodes",
    params(("id" = Uuid, Path, description = "Config rule id")),
    responses(
        (status = 200, description = "The nodes the caller can see that do not meet the rule, with the lines the answer comes from, secrets blanked", body = ConfigRuleViolations),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such config rule", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn config_rule_violations(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ConfigRuleViolations>> {
    Ok(Json(violations(&admin, &scope, id, MAX_NODES).await?))
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/config-rules", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "The config rules this node does not meet, violations first. Empty when it meets every rule, or none was checked", body = Vec<NodeConfigRule>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or it is outside the caller's folders", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn node_config_rules(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
) -> ApiResult<Json<Vec<NodeConfigRule>>> {
    Ok(Json(node_rules(&admin, node_id).await?))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::alerts::AlertManager;
    use crate::api::config_search::tests::backed_up;
    use crate::api::tests_support::{live_state, scoped_token, send, token};
    use serde_json::{json, Value};
    use yagra_common::Role;

    const PATH: &str = "/api/v1/config-rules";

    struct Quiet;

    #[async_trait::async_trait]
    impl yagra_alert::action::AlertSink for Quiet {
        async fn dispatch(&self, _: yagra_alert::action::NotifyAction) {}
    }

    /// One look of the leader's check.
    pub(crate) async fn check(st: &ApiState) {
        let alerts = AlertManager::new(crate::tsdb::metric_meaning::alert_title_of);
        let admin = st.admin.as_ref().expect("live mode");
        rules::tick(&admin.config_rules, &alerts, &Quiet)
            .await
            .expect("check");
    }

    fn no_telnet() -> Value {
        json!({ "name": " no telnet ", "line": " transport input telnet ", "must_exist": false })
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_is_saved_checked_listed_changed_and_deleted(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let bad = "hostname sw-01\nsnmp-server community hunter2 RO\nline vty 0 4\n \
                   transport input TELNET";
        let a = backed_up(&pool, "sw-01", 1, None, Some(bad)).await;
        backed_up(&pool, "sw-02", 2, None, Some("hostname sw-02")).await;
        backed_up(&pool, "sw-03", 3, None, None).await;
        let op = token(&st, Role::Operator);

        // Trying it says what saving it will, and saves nothing.
        let t = json!({ "line": "transport input telnet", "must_exist": false, "from_line_start": true });
        let (status, body) = send(&st, "POST", &format!("{PATH}/test"), &op, Some(t)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let counts = json!({ "passed": 1, "violations": 1, "undecided": 0, "not_checked": 1 });
        assert_eq!(body, counts);
        let (_, body) = send(&st, "GET", PATH, &op, None).await;
        assert_eq!(body, json!([]));

        let (status, body) = send(&st, "POST", PATH, &op, Some(no_telnet())).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["id"].as_str().expect("id").to_owned();
        let (_, body) = send(&st, "GET", PATH, &op, None).await;
        assert_eq!(body[0]["not_checked"], 3, "nothing is checked yet: {body}");
        check(&st).await;
        let (_, body) = send(&st, "GET", PATH, &op, None).await;
        assert_eq!(
            body,
            json!([{
                "id": id, "name": "no telnet", "enabled": true, "line": "transport input telnet",
                "must_exist": false, "from_line_start": true, "models": [], "group_id": null,
                "severity": null, "passed": 1, "violations": 1, "undecided": 0, "not_checked": 1,
            }])
        );

        let (status, body) = send(&st, "GET", &format!("{PATH}/{id}/violations"), &op, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let line = json!([{ "n": 4, "text": " transport input TELNET" }]);
        assert_eq!(body["nodes"][0]["node_id"], a.to_string());
        assert_eq!(body["nodes"][0]["lines"], line);
        assert_eq!(
            (&body["violations"], &body["undecided"]),
            (&json!(1), &json!(0))
        );
        let of_node = format!("/api/v1/nodes/{a}/config-rules");
        let (status, body) = send(&st, "GET", &of_node, &op, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body[0]["name"], &body[0]["lines"]),
            (&json!("no telnet"), &line)
        );

        // The other way round: the node without the line is the violation, and has no line to show.
        let mut turned = no_telnet();
        turned["must_exist"] = json!(true);
        let one = format!("{PATH}/{id}");
        let (status, _) = send(&st, "PUT", &one, &op, Some(turned)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        check(&st).await;
        let (_, body) = send(&st, "GET", &format!("{one}/violations"), &op, None).await;
        assert_eq!(body["nodes"][0]["name"], "sw-02");
        assert_eq!(body["nodes"][0]["lines"], json!([]));

        // Switched off, it is about no node at once, before the next check.
        let mut off = no_telnet();
        off["enabled"] = json!(false);
        send(&st, "PUT", &one, &op, Some(off)).await;
        let (_, body) = send(&st, "GET", PATH, &op, None).await;
        assert_eq!(
            (&body[0]["violations"], &body[0]["not_checked"]),
            (&json!(0), &json!(0))
        );

        let (status, _) = send(&st, "DELETE", &one, &op, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        for (method, body) in [("DELETE", None), ("PUT", Some(no_telnet()))] {
            let (status, _) = send(&st, method, &one, &op, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method}");
        }
        let (status, _) = send(&st, "GET", &format!("{one}/violations"), &op, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_that_could_not_work_is_refused(pool: sqlx::PgPool) {
        let st = live_state(pool).await;
        let op = token(&st, Role::Operator);
        for (field, value, code) in [
            ("name", json!(" "), "invalid_config_rule"),
            ("line", json!("x"), "invalid_config_rule"),
            (
                "line",
                json!("snmp-server community public"),
                "config_rule_names_secret",
            ),
            ("models", json!(["nonesuch"]), "invalid_config_rule"),
            ("severity", json!("unreachable"), "invalid_config_rule"),
            ("group_id", json!(Uuid::from_u128(5)), "unknown_target"),
        ] {
            let mut body = no_telnet();
            body[field] = value;
            let (status, answer) = send(&st, "POST", PATH, &op, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {answer}");
            assert_eq!(answer["error"]["code"], code, "{field}");
        }
        let viewer = token(&st, Role::Viewer);
        for (method, path, body) in [
            ("GET", PATH.to_owned(), None),
            ("POST", PATH.to_owned(), Some(no_telnet())),
            ("GET", format!("{PATH}/{}/violations", Uuid::nil()), None),
        ] {
            let (status, _) = send(&st, method, &path, &viewer, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_caller_limited_to_a_folder_learns_nothing_of_the_others(pool: sqlx::PgPool) {
        let st = live_state(pool.clone()).await;
        let mine = yagra_base::pgtest::group(&pool, "site-a").await;
        let other = yagra_base::pgtest::group(&pool, "site-b").await;
        let bad = Some("transport input telnet");
        backed_up(&pool, "sw-01", 1, Some(mine), bad).await;
        let hidden = backed_up(&pool, "sw-02", 2, Some(other), bad).await;
        backed_up(&pool, "sw-03", 3, Some(other), None).await;
        backed_up(&pool, "sw-04", 4, None, bad).await;
        let op = token(&st, Role::Operator);
        let (_, body) = send(&st, "POST", PATH, &op, Some(no_telnet())).await;
        let id = body["id"].as_str().expect("id").to_owned();
        check(&st).await;
        let me = scoped_token(&st, &[mine]);
        let (_, body) = send(&st, "GET", PATH, &me, None).await;
        assert_eq!(
            (&body[0]["violations"], &body[0]["not_checked"]),
            (&json!(1), &json!(0))
        );
        let (_, body) = send(&st, "GET", &format!("{PATH}/{id}/violations"), &me, None).await;
        assert_eq!(body["nodes"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            (&body["nodes"][0]["name"], &body["violations"]),
            (&json!("sw-01"), &json!(1))
        );
        let t = json!({ "line": "transport input telnet", "must_exist": false, "from_line_start": true });
        let (_, body) = send(&st, "POST", &format!("{PATH}/test"), &me, Some(t)).await;
        assert_eq!(
            (&body["violations"], &body["not_checked"]),
            (&json!(1), &json!(0))
        );
        let path = format!("/api/v1/nodes/{hidden}/config-rules");
        let (status, _) = send(&st, "GET", &path, &me, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // A rule reaches past the folder, so changing one is not theirs, even for their own folder.
        let mut in_mine = no_telnet();
        in_mine["group_id"] = json!(mine);
        let one = format!("{PATH}/{id}");
        for (method, path, body) in [
            ("POST", PATH, Some(in_mine.clone())),
            ("PUT", one.as_str(), Some(in_mine)),
            ("DELETE", one.as_str(), None),
        ] {
            let (status, body) = send(&st, method, path, &me, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {body}");
            assert_eq!(body["error"]["code"], format!("{}_unsupported", "scope"));
        }
        let (_, body) = send(&st, "GET", PATH, &op, None).await;
        assert_eq!(body.as_array().map(Vec::len), Some(1), "nothing changed");
    }
}
