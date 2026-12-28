// SPDX-License-Identifier: AGPL-3.0-only
//! Threshold rules (Alerting ▸ Thresholds) — scope-based warning/critical bounds.
//!
//! Every endpoint is `ManageConfig`: a threshold decides when the fleet pages someone, so reading
//! the ruleset is as sensitive as writing it. Resolution (most-specific-wins, ADR-013) lives in
//! `yagra_common`; this module is only the CRUD surface over [`crate::alerts::thresholds::ThresholdStore`].
//!
//! **The list is capped.** Thresholds are the one configuration table that grows with the fleet —
//! a node-level override is per (node × metric), so tens of thousands of nodes means a response
//! nobody can render. The cap is explicit in the payload (`total` / `truncated`) rather than a
//! silent prefix, because a silently short list reads as "these are all the rules", which is
//! exactly the wrong belief to hold about alerting configuration.

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, RequireManageConfig, Scoped, VisibleNode};
use super::util::{normalize_search, CreatedId};
use super::{is_valid_metric_name, ApiState};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yagra_common::{Direction, IfIndex, NodeId, ScopeLevel, ThresholdBounds};

/// Maximum rules returned by one list call. Matches the poller drill-down's cap: enough that no
/// real hand-authored ruleset is ever truncated, small enough that a fleet-scale accident is a
/// slow page rather than an unusable one.
const THRESHOLDS_MAX: i64 = 500;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_thresholds,
    list_interface_thresholds,
    list_node_thresholds,
    create_threshold,
    update_threshold,
    delete_threshold
))]
pub(super) struct Doc;

/// The threshold routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/thresholds",
            get(list_thresholds).post(create_threshold),
        )
        .route(
            "/api/v1/thresholds/:id",
            put(update_threshold).delete(delete_threshold),
        )
        .route(
            "/api/v1/nodes/:node_id/interfaces/:ifindex/thresholds",
            get(list_interface_thresholds),
        )
        .route(
            "/api/v1/nodes/:node_id/thresholds",
            get(list_node_thresholds),
        )
}

/// A capped page of threshold rules.
///
/// `total` is the count of rules **matching the filter**, not `items.len()`, so the UI can say *how
/// many* it is not showing. `truncated` is derived rather than left to the client comparing the
/// two — a client that forgets the comparison shows a complete-looking list.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ThresholdPage {
    items: Vec<yagra_common::StoredThreshold>,
    /// Rules matching the filter, ignoring the cap.
    total: i64,
    /// Whether `items` is a prefix of the matching rules rather than all of them.
    truncated: bool,
    /// For each rule in `items` that is overridden somewhere: on how many nodes a narrower rule on
    /// the same metric applies instead. A rule overridden nowhere has no entry.
    ///
    /// Filled only when the request asks with `overridden=true`; empty otherwise, because the count
    /// walks the whole fleet and a caller that wants only `total` should not pay for it.
    ///
    /// Counted across the whole fleet, regardless of the filter and the cap. The unit is the node:
    /// a node counts once even when the narrower rule covers only some of its ports or table rows.
    /// Rules at the same scope level combine rather than override, so they do not count against
    /// each other — except folder rules, where only the nearest folder's is in force, so a parent
    /// folder's rule counts as overridden on the nodes a child folder's rule reaches. Which nodes a
    /// profile, label or folder holds is read from the alert engine's copy, which can be up to
    /// about 30 seconds old.
    overridden: std::collections::BTreeMap<Uuid, u32>,
    /// For each port-level rule in `items` whose port has a known name: the scope id
    /// (`<node-uuid>:<ifindex>`) mapped to the port's name (`ifName`), read from the interface
    /// inventory the same way an alert's `if_name` is (ADR-196 decision 6). A port with no known
    /// name has no entry and is shown by its ifIndex.
    port_names: std::collections::BTreeMap<String, String>,
}

/// `?limit=` plus the filters, all optional.
///
/// The two enums are parsed at the edge, and an unknown token is a `400` rather than a filter
/// silently dropped. Dropping one would *widen* the answer — the operator asked for node-level
/// rules and would be shown every rule in the fleet, believing the narrower thing.
///
/// Since ADR-053 Inc.4b they are comma-separated strings rather than typed serde fields, so several
/// values can be named at once; the parse moved from serde to [`super::util::parse_set`]. The
/// rejection property is unchanged, which is the half that matters.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct ThresholdQuery {
    limit: Option<i64>,
    /// Case-insensitive substring of the metric name.
    q: Option<String>,
    /// Comma-separated scope levels (`global` | `profile` | `group_id` | `node` | `interface`);
    /// empty or absent means every level.
    scope_level: Option<String>,
    /// Only rules whose targets include this profile, folder or node id.
    scope_id: Option<Uuid>,
    /// Case-insensitive substring of a target's name: the profile, folder or node a rule names, or
    /// the node or port name of a port rule. A rule on every node names nothing and never matches.
    /// A caller restricted to folders matches only the names inside them.
    scope_name: Option<String>,
    /// Case-insensitive substring of the sentence saying what the metric measures, in English or
    /// Japanese. A metric with no such sentence never matches.
    meaning: Option<String>,
    /// Fewest breaches in a row the rule waits for (`dwell_samples`), inclusive.
    dwell_min: Option<i32>,
    /// Most breaches in a row the rule waits for (`dwell_samples`), inclusive.
    dwell_max: Option<i32>,
    /// Comma-separated directions (`above` | `below`); empty or absent means both.
    direction: Option<String>,
    /// `true` to fill `overridden`. Off by default: the count walks every node.
    overridden: Option<bool>,
}

#[utoipa::path(
    get, path = "/api/v1/thresholds", tag = "thresholds",
    params(ThresholdQuery),
    responses(
        (status = 200, description = "A capped page of matching rules, with the matching total", body = ThresholdPage),
        (status = 400, description = "`scope_level` or `direction` names a value outside its vocabulary", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig — the ruleset decides when the fleet pages someone", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode has no write side", body = super::error::ErrorBody),
    ),
)]
async fn list_thresholds(
    _guard: RequireManageConfig,
    scope: Scoped,
    State(st): State<ApiState>,
    Query(q): Query<ThresholdQuery>,
    admin: Admin,
) -> ApiResult<Json<ThresholdPage>> {
    let metric = normalize_search(q.q.as_deref());
    // Both vocabularies rendered from the enums rather than written out. The level list said
    // "global, profile, group or node" — four of six, unchanged since ADR-075 added `group_id`
    // and ADR-076 added `interface` — so an operator who asked for a port rule was told that
    // level did not exist (ADR-079).
    let levels = super::util::parse_set(
        "scope_level",
        q.scope_level.as_deref(),
        &super::util::token_list(yagra_common::ScopeLevel::ALL.iter().map(|l| l.as_str())),
        yagra_common::ScopeLevel::from_token,
    )?;
    let directions = super::util::parse_set(
        "direction",
        q.direction.as_deref(),
        &super::util::token_list(yagra_common::Direction::ALL.iter().map(|d| d.as_str())),
        yagra_common::Direction::from_token,
    )?;
    let scope_id = q.scope_id.map(|id| id.to_string());
    let scope_name = normalize_search(q.scope_name.as_deref());
    let meaning = normalize_search(q.meaning.as_deref())
        .map(|term| crate::tsdb::metric_meaning::metrics_meaning_like(&term));
    Ok(Json(
        threshold_page(
            &admin,
            &st.alerts,
            q.limit,
            &crate::alerts::thresholds::ThresholdFilter {
                metric: metric.as_deref(),
                level: &levels,
                direction: &directions,
                scope_id: scope_id.as_deref(),
                scope_name: scope_name.as_deref(),
                meaning: meaning.as_deref(),
                dwell_min: q.dwell_min,
                dwell_max: q.dwell_max,
                visible_groups: scope.group_filter(),
            },
            q.overridden.unwrap_or(false),
        )
        .await?,
    ))
}

/// A capped page of rules — the seam both edges call.
///
/// The cap and the `truncated` derivation live here rather than in the handler so the MCP tool
/// cannot serve an uncapped list, and cannot report a complete-looking one either. `truncated` is
/// the load-bearing half: a silently short ruleset reads as "these are all the rules", which is
/// exactly the wrong belief to hold about alerting configuration.
///
/// **Both edges pass a filter, and the paragraph that used to stand here was wrong** (ADR-079).
/// It said `get_config(kind=thresholds)` is a configuration dump whose callers ask "what is the
/// ruleset" rather than "show me the CPU ones", making the filters a UI narrowing rather than a
/// question MCP could not otherwise answer. Reading what the screen actually does refutes it:
/// `ThresholdsPage` issues **three** calls per page load and only one is the visible page — the
/// other two ask for a `total` (*is there any reachability rule* / *how many port rules are
/// hidden*), which are questions, not slices, and `/mcp` could ask neither.
///
/// The cap is what turns that from awkward into wrong: the page is ordered **broadest scope**
/// first, so a ruleset past 500 rows hides its node- and interface-level rules completely, and
/// those are the ones that grow with the fleet.
pub(crate) async fn threshold_page(
    admin: &super::AdminState,
    alerts: &std::sync::Arc<crate::alerts::AlertManager>,
    limit: Option<i64>,
    filter: &crate::alerts::thresholds::ThresholdFilter<'_>,
    count_overrides: bool,
) -> ApiResult<ThresholdPage> {
    let limit = super::util::page_limit(limit, THRESHOLDS_MAX, THRESHOLDS_MAX);
    let (items, total) = admin
        .thresholds
        .list_page(limit, filter)
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "list thresholds", "failed to list thresholds")
        })?;
    let truncated = total > i64::try_from(items.len()).unwrap_or(i64::MAX);
    if truncated {
        tracing::info!(total, limit, "threshold list capped to the page limit");
    }
    // Asked for by the one call that shows the badge. The screen's two `total`-only questions and
    // the profile list used to pay a full read and a fleet walk each and throw the answer away.
    let overridden = if count_overrides {
        overridden_on_page(admin, alerts, &items).await?
    } else {
        std::collections::BTreeMap::new()
    };
    let port_names = rule_port_names(admin, &items).await;
    Ok(ThresholdPage {
        items,
        total,
        truncated,
        overridden,
        port_names,
    })
}

/// The names of the ports the port-level rules on one page target, keyed by scope id. Through the
/// one lookup the alert surfaces use, so a rule and the alert it raises name the port alike.
async fn rule_port_names(
    admin: &super::AdminState,
    items: &[yagra_common::StoredThreshold],
) -> std::collections::BTreeMap<String, String> {
    let ports: Vec<(Uuid, u32)> = items
        .iter()
        .filter(|r| r.level == yagra_common::ScopeLevel::Interface)
        .flat_map(|r| r.scope_ids.iter())
        .filter_map(|id| yagra_common::parse_interface_scope_id(id))
        .collect();
    super::alerts::port_names_of(admin, ports)
        .await
        .into_iter()
        .map(|((node, ifindex), name)| (yagra_common::interface_scope_id(node, ifindex), name))
        .collect()
}

/// The override counts for the rules on one page (ADR-200 Inc.29).
///
/// Counted over **every** rule, read fresh — the filter and the cap decide what is shown, not what
/// can override it, and a rule saved a second ago must count. The count walks the fleet, so it runs
/// off the async workers; an empty page skips both the read and the walk.
async fn overridden_on_page(
    admin: &super::AdminState,
    alerts: &std::sync::Arc<crate::alerts::AlertManager>,
    items: &[yagra_common::StoredThreshold],
) -> ApiResult<std::collections::BTreeMap<Uuid, u32>> {
    if items.is_empty() {
        return Ok(std::collections::BTreeMap::new());
    }
    let all = admin.thresholds.list_all().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "count overridden thresholds",
            "failed to list thresholds",
        )
    })?;
    let engine = std::sync::Arc::clone(alerts);
    let counts = tokio::task::spawn_blocking(move || engine.overridden_counts(&all))
        .await
        .map_err(|e| {
            ApiError::from_internal(
                &e,
                "count overridden thresholds",
                "failed to list thresholds",
            )
        })?;
    Ok(items
        .iter()
        .filter_map(|t| counts.get(&t.id).map(|n| (t.id, *n)))
        .collect())
}

/// One rule that reaches a port, and whether it is the one in force there.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct MatchingThreshold {
    /// The stored rule, in the same shape the rules list serves.
    pub(crate) rule: yagra_common::StoredThreshold,
    /// Whether this rule sits at the **winning** scope level for its metric — the most specific
    /// level that reaches this port, and among folder-group rules only the nearest group in the
    /// chain (ADR-013 + ADR-075 decision 11).
    ///
    /// Several rules can carry `true` for one metric at once: the engine merges rules at the
    /// winning level by keeping the more restrictive bound of each severity. So this means "this
    /// rule contributes to the effective bound", not "this rule *is* the effective bound".
    pub(crate) in_force: bool,
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/interfaces/{ifindex}/thresholds", tag = "thresholds",
    params(
        ("node_id" = Uuid, Path, description = "Node id"),
        ("ifindex" = u32, Path, description = "SNMP ifIndex of the interface"),
    ),
    responses(
        (status = 200, description = "Every rule that reaches this port, from any scope level, most specific first, each flagged with whether it is in force", body = Vec<MatchingThreshold>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or one outside the caller's folders", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode has no write side", body = super::error::ErrorBody),
    ),
)]
/// The threshold rules that reach one port (ADR-076 decision 11).
///
/// A port is governed by rules at five scope levels, and the narrow ones are usually not where the
/// interesting rule lives — a fleet-wide "any link over 90%" is a global rule, and a page that
/// listed only the port's own rules would show an empty list about a port that is alerting.
///
/// Rules come from PostgreSQL on every call rather than from the alert engine's snapshot, which
/// refreshes on the config generation: a rule saved a second ago is not in that snapshot, and the
/// operator who just pressed Save is precisely the caller of this endpoint. The node's own
/// metadata (profile, folder chain) does come from the snapshot — it is what decides
/// whether a broad rule reaches this node, and it does not change under the operator's hand.
async fn list_interface_thresholds(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    State(st): State<ApiState>,
    Path((node_id, ifindex)): Path<(Uuid, u32)>,
    admin: Admin,
) -> ApiResult<Json<Vec<MatchingThreshold>>> {
    Ok(Json(
        interface_thresholds(&st, &admin.0, node_id, ifindex).await?,
    ))
}

/// The seam both edges call — REST above, and the `get_interface_thresholds` MCP tool.
///
/// One function rather than two, for the reason ADR-042 exists: the two surfaces must not come to
/// disagree about which rules reach a port. The scope and permission guards stay with each edge,
/// because they are expressed differently there (extractors vs. an explicit scope check).
pub(crate) async fn interface_thresholds(
    st: &ApiState,
    admin: &super::AdminState,
    node_id: Uuid,
    ifindex: u32,
) -> ApiResult<Vec<MatchingThreshold>> {
    let candidates = admin
        .thresholds
        .candidates_for_interface(node_id, ifindex)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "list interface thresholds",
                "failed to list threshold rules for this interface",
            )
        })?;
    Ok(st
        .alerts
        .interface_matching_rules(&candidates, NodeId::from(node_id), IfIndex(ifindex))
        .into_iter()
        .map(|(rule, in_force)| MatchingThreshold { rule, in_force })
        .collect())
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/thresholds", tag = "thresholds",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "Every rule on a node-wide metric that reaches this node, from any scope level, most specific first, each flagged with whether it is in force. Per-interface metrics are answered per port by the interface route", body = Vec<MatchingThreshold>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node, or one outside the caller's folders", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode has no write side", body = super::error::ErrorBody),
    ),
)]
/// The threshold rules that reach one node's node-wide metrics (ADR-229 decision 5).
///
/// The node's half of [`list_interface_thresholds`], read the same way: rules fresh from
/// PostgreSQL, the node's profile and folder chain from the engine's snapshot. A rule with a row
/// pattern is listed with that pattern; which rows it covers is not resolved here.
async fn list_node_thresholds(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    State(st): State<ApiState>,
    Path(node_id): Path<Uuid>,
    admin: Admin,
) -> ApiResult<Json<Vec<MatchingThreshold>>> {
    Ok(Json(node_thresholds(&st, &admin.0, node_id).await?))
}

/// The seam both edges call for one node - REST above, and `get_interface_thresholds` with no
/// `ifindex`. One function for the reason [`interface_thresholds`] is one.
pub(crate) async fn node_thresholds(
    st: &ApiState,
    admin: &super::AdminState,
    node_id: Uuid,
) -> ApiResult<Vec<MatchingThreshold>> {
    let candidates = admin
        .thresholds
        .candidates_for_node(node_id)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "list node thresholds",
                "failed to list threshold rules for this node",
            )
        })?;
    Ok(st
        .alerts
        .node_matching_rules(&candidates, NodeId::from(node_id))
        .into_iter()
        .map(|(rule, in_force)| MatchingThreshold { rule, in_force })
        .collect())
}

/// Whether the built-in catalog declares `metric` a raw counter. Pure (no store) so the
/// rejection below is testable without a database; custom collection items are the async
/// half, via [`crate::discover::collection::CollectionRepo::metric_declared_counter`].
fn is_builtin_counter(metric: &str) -> bool {
    match yagra_common::builtin_metric_kind(metric) {
        Some(yagra_common::MetricKind::Counter) => true,
        Some(yagra_common::MetricKind::Gauge) | None => false,
    }
}

/// A threshold rule as the caller states it — the body of both `POST` and `PUT`.
///
/// One type for both, the shape `ProfileBody` already uses. Two would be two validators, and this
/// repo has paid for that: URL-check and DNS-check CRUD were two copies of one writer, so the "a
/// node is exactly one kind" rule shipped enforced on only one of them.
#[derive(Deserialize, utoipa::ToSchema)]
pub(super) struct ThresholdBody {
    scope_level: String,
    /// The rule’s target when it has exactly one. Superseded by `scope_ids`, which wins if both
    /// are sent; still accepted so that a client written against the earlier shape keeps working.
    #[serde(default)]
    scope_id: Option<String>,
    /// Every profile, folder group or node the rule applies to — `scope_level` says which of those
    /// they are. Omit it (or send an empty list) for a `global` rule, which applies to every node.
    /// At most 32, no repeats; an `interface` rule names exactly one port.
    #[serde(default)]
    scope_ids: Option<Vec<String>>,
    metric: String,
    /// Which way the rule’s `warning`/`critical` bounds trip. Superseded by the four
    /// `*_below`/`*_above` bounds, which win if any of them is sent; still accepted so that a
    /// client written against the earlier shape keeps working.
    direction: String,
    /// The primary side’s warning bound, read through `direction`. See the four bounds below.
    warning: Option<f64>,
    /// The primary side’s critical bound, read through `direction`. See the four bounds below.
    critical: Option<f64>,
    /// Value at/below which the node is `Warning`. Send this and `warning_above` together to
    /// alert outside a band — a dark optical link **and** an overdriven one, from one rule.
    #[serde(default)]
    warning_below: Option<f64>,
    /// Value at/below which the node is `Critical`.
    #[serde(default)]
    critical_below: Option<f64>,
    /// Value at/above which the node is `Warning`.
    #[serde(default)]
    warning_above: Option<f64>,
    /// Value at/above which the node is `Critical`.
    #[serde(default)]
    critical_above: Option<f64>,
    dwell_samples: Option<i32>,
    /// Apply the rule only to the rows of a table metric whose name matches — a memory pool (`I/O`),
    /// a board (`MPU Board *`). Case-insensitive; `*` matches any run of characters. Omit it for
    /// every row. At the same scope, a rule with a pattern wins for the rows it matches, so a looser
    /// bound for one pool can sit beside the rule for all of them. Not allowed on an `interface`
    /// rule, which already names one port.
    #[serde(default)]
    row_match: Option<String>,
}

/// Most targets one rule may name (ADR-078 decision 3).
///
/// The largest built-in fan-out is four (the Huawei VRP profiles), so this is room rather than a
/// constraint. It exists because [`yagra_alert::rules::threshold_applies`] walks the set for every
/// sample: an unbounded list is a per-poll cost an operator can set from a text field.
/// ⚠️ Not measured — chosen as headroom over the built-ins. Someone wanting more targets than
/// this wants a folder group, which is one target that grows on its own.
const MAX_SCOPE_IDS: usize = 32;

/// A body that passed the checks that need no I/O, with the target set already normalized.
#[derive(Debug)]
struct ParsedThreshold<'a> {
    scope_level: &'a str,
    /// Owned rather than borrowed: the set is *derived* from the body (either field may have
    /// supplied it) rather than being one of its strings.
    scope_ids: Vec<String>,
    /// The four bounds, already folded from whichever shape the body used (ADR-081).
    bounds: ThresholdBounds,
    /// The row-name pattern, trimmed and validated (ADR-143). `None` for every row.
    row_match: Option<String>,
}

/// The synchronous half of validating a rule — shared by create and update.
///
/// The counter check is **not** here: it reads the stored collection items, so it is async and
/// stays in the handlers, which call it in the same order on both paths.
fn parse_threshold_body(body: &ThresholdBody) -> ApiResult<ParsedThreshold<'_>> {
    if !is_valid_metric_name(&body.metric) {
        return Err(ApiError::bad_request(
            "invalid_metric_name",
            "metric must be a valid identifier",
        ));
    }
    // The vocabulary comes from the enum, not from a list of literals repeated here — a new
    // `ScopeLevel` variant would otherwise be rejected by an edge nobody remembered to widen.
    let Some(level) = ScopeLevel::from_token(&body.scope_level) else {
        // The message lists the vocabulary from the enum rather than spelling it out: the literal
        // that used to be here still read "global|profile|group|group_id|node" after a sixth level
        // existed, so the error told the caller a valid value was invalid.
        return Err(ApiError::bad_request(
            "invalid_threshold",
            format!(
                "scope_level must be one of {}",
                ScopeLevel::ALL.map(ScopeLevel::as_str).join("|")
            ),
        ));
    };
    // Same reasoning as the level above: two tokens, one enum that already knows them.
    let Some(direction) = Direction::from_token(&body.direction) else {
        return Err(ApiError::bad_request(
            "invalid_threshold",
            format!(
                "direction must be one of {}",
                Direction::ALL.map(Direction::as_str).join("|")
            ),
        ));
    };
    let bounds = parse_bounds(body, direction)?;
    // A `global` rule targets the whole fleet, so it has nothing to point at (ADR-075). Pinning
    // the set empty here rather than trusting the caller is what keeps `AlertConfig::applies`
    // able to ignore it for this level: two global rules that differed only in a stray target
    // would both apply, look identical in the list, and be impossible to tell apart.
    //
    // `scope_ids` wins over `scope_id` when both arrive, and `scope_id` alone still works — it is
    // what a caller written before ADR-078 sends, and refusing those would break the contract for
    // no gain (the single-target case is exactly a set of one).
    let scope_ids: Vec<String> = if level == ScopeLevel::Global {
        Vec::new()
    } else {
        match (&body.scope_ids, &body.scope_id) {
            (Some(ids), _) => ids.iter().map(|s| s.trim().to_owned()).collect(),
            (None, Some(one)) => vec![one.trim().to_owned()],
            (None, None) => Vec::new(),
        }
    };
    if level != ScopeLevel::Global {
        if scope_ids.is_empty() {
            return Err(ApiError::bad_request(
                "invalid_scope_id",
                "a rule at this scope level must name at least one target",
            ));
        }
        if scope_ids.len() > MAX_SCOPE_IDS {
            return Err(ApiError::bad_request(
                "invalid_scope_id",
                format!("a rule may name at most {MAX_SCOPE_IDS} targets"),
            ));
        }
        // A repeated target is not merely redundant: the rule would be listed as covering N
        // things while covering N-1, which is the kind of quiet miscount an operator only finds
        // when the one they thought they added never fires.
        let mut seen = std::collections::BTreeSet::new();
        if !scope_ids.iter().all(|s| seen.insert(s.as_str())) {
            return Err(ApiError::bad_request(
                "invalid_scope_id",
                "the same target is named twice",
            ));
        }
        // One port of one node. Every screen that creates one picks a single port — the port
        // being looked at (ADR-076 Inc.5), or one picked node by node (ADR-209) — so accepting a
        // set here would be a shape only a hand-written call can produce, with no screen able to
        // show or edit it.
        if level == ScopeLevel::Interface && scope_ids.len() != 1 {
            return Err(ApiError::bad_request(
                "invalid_scope_id",
                "an interface rule names exactly one port",
            ));
        }
    }
    // The id's *shape* is checked here, and was not before. An unparseable id is not a rule that
    // does something slightly wrong — `AlertConfig::applies` compares it against a uuid or a tag
    // and simply never matches, so the rule is created, listed, and silently evaluates for no
    // node at all (the `StoredThreshold` docs say so). Since ADR-075 Inc.3 the WebUI picks these
    // from a list, so a malformed one now only arrives from a hand-written call.
    for scope_id in &scope_ids {
        let scope_id = scope_id.as_str();
        match level {
            ScopeLevel::Global => {}
            ScopeLevel::Profile | ScopeLevel::FolderGroup | ScopeLevel::Node => {
                if Uuid::parse_str(scope_id).is_err() {
                    return Err(ApiError::bad_request(
                        "invalid_scope_id",
                        "scope_id must be a uuid for the profile, group_id and node levels",
                    ));
                }
            }
            // One port of one node (ADR-076), spelled `<node-uuid>:<ifindex>`. Parsed through the one
            // codec the alert engine's `applies` also uses, so "the API accepted it" and "the engine
            // can match it" cannot come apart.
            ScopeLevel::Interface => {
                if yagra_common::parse_interface_scope_id(scope_id).is_none() {
                    return Err(ApiError::bad_request(
                        "invalid_scope_id",
                        "scope_id must be <node-uuid>:<ifindex> for the interface level",
                    ));
                }
            }
        }
    }
    // ADR-143: which rows the rule reaches — blank means every row — through the one validator the
    // bundle importer also uses, which refuses a pattern on an interface rule as well.
    let row_match = yagra_common::row_names::row_match_for_level(level, body.row_match.as_deref())
        .map_err(|e| {
            ApiError::bad_request(
                "invalid_row_match",
                match e {
                    yagra_common::row_names::RowMatchError::TooLong => format!(
                        "row_match may be at most {} characters",
                        yagra_common::row_names::ROW_MATCH_MAX_CHARS
                    ),
                    yagra_common::row_names::RowMatchError::ControlCharacter => {
                        "row_match must not contain control characters".to_owned()
                    }
                    yagra_common::row_names::RowMatchError::OnInterfaceRule => {
                        "an interface rule already names one port and cannot carry a row pattern"
                            .to_owned()
                    }
                },
            )
        })?;
    Ok(ParsedThreshold {
        scope_level: &body.scope_level,
        scope_ids,
        bounds,
        row_match,
    })
}

/// Fold whichever shape the body used into the four bounds, and refuse the ones that cannot mean
/// anything (ADR-081).
///
/// Two shapes are accepted on purpose. A client written before ADR-081 sends
/// `direction` + `warning` + `critical`; one written after sends any of the four bounds. When both
/// arrive the four win — they are the more expressive statement, and silently merging them with a
/// `direction` that contradicts them is how a rule ends up meaning neither thing.
fn parse_bounds(body: &ThresholdBody, direction: Direction) -> ApiResult<ThresholdBounds> {
    let explicit = ThresholdBounds {
        warning_below: body.warning_below,
        critical_below: body.critical_below,
        warning_above: body.warning_above,
        critical_above: body.critical_above,
    };
    let bounds = if explicit.is_empty() {
        ThresholdBounds::from_legacy(direction, body.warning, body.critical)
    } else {
        explicit
    };

    // A rule with no bound is stored, listed, and silently inert — the exact shape ADR-081 exists
    // to stop. It was always creatable (a body with both bounds null) and was always refused
    // nowhere; refusing it here is the half of ADR-081 that needs no new column.
    //
    // 🚨 **Except for liveness, where bound-less is the correct shape and not an accident.**
    // `__liveness__` asks "did the node answer", not "is a number out of range" — the engine
    // decides it from the poll outcome and never calls `evaluate` on it, which is why `repo.rs`
    // seeds it with both bounds null. ADR-075 made that row retunable, per-scope overridable and
    // deletable, so an operator editing its dwell posts exactly this body; refusing it would break
    // the one rule the whole fleet's paging hangs off. It is the only bound-less rule in the
    // built-in set (`snmp_up` carries `critical 0.5`), so this is one named exemption rather than
    // a category.
    if bounds.is_empty() && body.metric != crate::alerts::LIVENESS {
        return Err(ApiError::bad_request(
            "invalid_threshold",
            "a rule must name at least one bound",
        ));
    }

    // The band must have an inside. `warning_below >= warning_above` means every value breaches
    // from one side or the other, so the rule is permanently in alarm — which reads to the
    // operator as a broken metric rather than as a rule they mis-typed.
    for (below, above, which) in [
        (bounds.warning_below, bounds.warning_above, "warning"),
        (bounds.critical_below, bounds.critical_above, "critical"),
        (
            bounds.critical_below,
            bounds.warning_above,
            "critical_below/warning_above",
        ),
        (
            bounds.warning_below,
            bounds.critical_above,
            "warning_below/critical_above",
        ),
    ] {
        if let (Some(lo), Some(hi)) = (below, above) {
            if lo >= hi {
                return Err(ApiError::bad_request(
                    "invalid_threshold",
                    format!(
                        "{which}: the lower bound ({lo}) must be below the upper bound ({hi}), \
                         or every value breaches"
                    ),
                ));
            }
        }
    }

    // Within one side, `warning` must trip no later than `critical`, or the warning is
    // unreachable: `evaluate` tests critical first, so a warning that sits further into breach
    // than its own critical can never be the answer. Not checked before ADR-081 either — the
    // difference is that four bounds make it two ways to get wrong instead of one.
    if let (Some(w), Some(c)) = (bounds.warning_above, bounds.critical_above) {
        if w > c {
            return Err(ApiError::bad_request(
                "invalid_threshold",
                format!("warning_above ({w}) must not be above critical_above ({c})"),
            ));
        }
    }
    if let (Some(w), Some(c)) = (bounds.warning_below, bounds.critical_below) {
        if w < c {
            return Err(ApiError::bad_request(
                "invalid_threshold",
                format!("warning_below ({w}) must not be below critical_below ({c})"),
            ));
        }
    }
    Ok(bounds)
}

/// Refuse a second rule for the same metric at the same scope (ADR-081 decision 4).
///
/// The rule this protects is `api-conventions`' own: a rule that exists and does nothing is worse
/// than one that was refused, because the operator has been told it is in place. Before ranges,
/// writing "below 10" and "above 90" as two rules at one scope was the *only* way to express a
/// band, and one of the two silently lost. Now one rule holds both, so the second is a mistake
/// rather than a workaround — and 409 says so at the moment it is made, naming the rule to edit.
async fn reject_duplicate_rule(
    admin: &super::AdminState,
    parsed: &ParsedThreshold<'_>,
    metric: &str,
    exclude: Option<Uuid>,
) -> ApiResult<()> {
    let existing = admin
        .thresholds
        .find_duplicate(
            parsed.scope_level,
            &parsed.scope_ids,
            metric,
            parsed.row_match.as_deref(),
            exclude,
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "check duplicate threshold",
                "failed to check for an existing rule",
            )
        })?;
    if let Some(id) = existing {
        return Err(ApiError::conflict(
            "duplicate_threshold",
            format!(
                "a rule for {metric} already exists at this scope ({id}). One rule can bound both \
                 sides — edit that one instead of adding a second"
            ),
        ));
    }
    Ok(())
}

/// Whether `metric` may not carry a threshold because its samples only ever increase.
///
/// A raw counter's sampled value rises until it wraps or the device reboots, so a fixed bound
/// cannot be evaluated against it: `above` latches permanently and `below` fires on every reset.
/// Rates come from the TSDB at query time (ADR-012). The engine also refuses to evaluate counter
/// samples, so this is the operator-facing half of one rule — and it is a `SELECT`, which is why
/// it is not part of [`parse_threshold_body`].
async fn reject_counter_metric(admin: &super::AdminState, metric: &str, op: &str) -> ApiResult<()> {
    // A derived metric is a gauge Yagra computes rather than collects, so it appears in neither
    // the built-in catalogue nor either item table. Answering from the derived lists first is what
    // stops the two database probes from running for it, and is also the only place that can
    // answer at all — `metric_declared_counter` would say "not a counter" for a typo just as
    // readily. Two lists because there are two dimensions: per port (ADR-076) and per node
    // (ADR-105).
    if yagra_common::derived_metric::derived_interface_metric_kind(metric).is_some()
        || yagra_common::derived_metric::derived_node_metric_kind(metric).is_some()
    {
        return Ok(());
    }
    let is_counter = is_builtin_counter(metric)
        || admin
            .collection
            .metric_declared_counter(metric)
            .await
            .map_err(|e| ApiError::from_internal(e.as_ref(), op, "failed to save threshold"))?;
    if is_counter {
        return Err(ApiError::bad_request(
            "counter_metric",
            "the metric is a raw counter; its sampled value only ever increases, so a fixed threshold cannot be evaluated against it",
        ));
    }
    Ok(())
}

#[utoipa::path(
    post, path = "/api/v1/thresholds", tag = "thresholds",
    request_body = ThresholdBody,
    responses(
        (status = 201, description = "Rule created", body = CreatedId),
        (status = 400, description = "The metric is not an identifier, scope_level/direction is outside its vocabulary, or the metric is a raw counter (a monotonic value has no meaningful fixed bound). A `global` rule ignores `scope_id` — it targets every node", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode has no write side", body = super::error::ErrorBody),
    ),
)]
async fn create_threshold(
    _guard: RequireManageConfig,
    admin: Admin,
    Json(body): Json<ThresholdBody>,
) -> ApiResult<(StatusCode, Json<CreatedId>)> {
    let p = parse_threshold_body(&body)?;
    reject_counter_metric(&admin, &body.metric, "create threshold").await?;
    reject_duplicate_rule(&admin, &p, &body.metric, None).await?;
    let id = admin
        .thresholds
        .create(crate::alerts::thresholds::ThresholdWrite {
            scope_level: p.scope_level,
            scope_ids: &p.scope_ids,
            metric: &body.metric,
            bounds: p.bounds,
            dwell_samples: body.dwell_samples.unwrap_or(3),
            row_match: p.row_match.as_deref(),
        })
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "create threshold", "failed to create threshold")
        })?;
    Ok((StatusCode::CREATED, Json(CreatedId { id })))
}

#[utoipa::path(
    put, path = "/api/v1/thresholds/{id}", tag = "thresholds",
    params(("id" = Uuid, Path, description = "Threshold rule id")),
    request_body = ThresholdBody,
    responses(
        (status = 204, description = "Rule updated"),
        (status = 400, description = "The metric is not an identifier, scope_level/direction is outside its vocabulary, or the metric is a raw counter. A `global` rule ignores `scope_id` — it targets every node", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such rule", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode has no write side", body = super::error::ErrorBody),
    ),
)]
async fn update_threshold(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
    Json(body): Json<ThresholdBody>,
) -> ApiResult<StatusCode> {
    let p = parse_threshold_body(&body)?;
    reject_counter_metric(&admin, &body.metric, "update threshold").await?;
    reject_duplicate_rule(&admin, &p, &body.metric, Some(id)).await?;
    let updated = admin
        .thresholds
        .update(
            id,
            crate::alerts::thresholds::ThresholdWrite {
                scope_level: p.scope_level,
                scope_ids: &p.scope_ids,
                metric: &body.metric,
                bounds: p.bounds,
                dwell_samples: body.dwell_samples.unwrap_or(3),
                row_match: p.row_match.as_deref(),
            },
        )
        .await
        .map_err(|e| {
            ApiError::from_internal(e.as_ref(), "update threshold", "failed to update threshold")
        })?;
    if updated {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(
            "threshold_not_found",
            format!("no threshold {id}"),
        ))
    }
}

#[utoipa::path(
    delete, path = "/api/v1/thresholds/{id}", tag = "thresholds",
    params(("id" = Uuid, Path, description = "Threshold rule id")),
    responses(
        (status = 204, description = "Rule deleted"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such rule", body = super::error::ErrorBody),
        (status = 503, description = "Skeleton mode has no write side", body = super::error::ErrorBody),
    ),
)]
async fn delete_threshold(
    _guard: RequireManageConfig,
    admin: Admin,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    match admin.thresholds.delete(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found(
            "threshold_not_found",
            format!("no threshold {id}"),
        )),
        Err(e) => Err(ApiError::from_internal(
            e.as_ref(),
            "delete threshold",
            "failed to delete threshold",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests_support::{private_state, public_state, status_with};
    use yagra_common::{Principal, Role, Scope};

    const ID: &str = "00000000-0000-0000-0000-000000000001";

    /// Every method/path this module serves, so the guard tests below cannot silently skip one.
    fn routes_under_test() -> Vec<(&'static str, String)> {
        vec![
            ("GET", "/api/v1/thresholds".to_owned()),
            ("POST", "/api/v1/thresholds".to_owned()),
            ("PUT", format!("/api/v1/thresholds/{ID}")),
            ("DELETE", format!("/api/v1/thresholds/{ID}")),
            // The per-port read is `ManageConfig` too, for the same reason the list is: it is the
            // ruleset, sliced. Listed here so the two guard tests below cover it without being
            // told about it separately — the failure they exist to catch is a route that answers
            // 503 before it answers 401, and a new route is exactly where that reappears.
            ("GET", format!("/api/v1/nodes/{ID}/interfaces/7/thresholds")),
        ]
    }

    async fn status_of(st: ApiState, method: &str, path: &str, token: Option<&str>) -> StatusCode {
        let body = matches!(method, "POST" | "PUT").then_some("{}");
        status_with(st, method, path, token, body).await
    }

    #[tokio::test]
    async fn an_anonymous_caller_is_told_it_is_anonymous_and_nothing_else() {
        // `Require*` before `Admin`: 401, never the 503 that would reveal whether this deployment
        // has a write side. All three answered 503 first before the migration.
        for (method, path) in routes_under_test() {
            assert_eq!(
                status_of(private_state(), method, &path, None).await,
                StatusCode::UNAUTHORIZED,
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn reading_thresholds_needs_manage_config_even_on_a_public_dashboard() {
        // Unlike most reads, the list is `ManageConfig`, not `View`: the ruleset is what decides
        // when the fleet pages someone, and a public dashboard must not expose it.
        assert_eq!(
            status_of(public_state(), "GET", "/api/v1/thresholds", None).await,
            StatusCode::UNAUTHORIZED,
        );
        // A viewer is refused the ruleset entirely; an operator owns it (ADR-057).
        let st = private_state();
        for (role, want) in [
            (Role::Viewer, StatusCode::FORBIDDEN),
            (Role::Operator, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let token = st
                .sessions
                .issue(Uuid::new_v4(), Principal::new(role, Scope::All), "u");
            for (method, path) in routes_under_test() {
                // 403, not 401 — "not allowed" and "not logged in" are different fixes.
                assert_eq!(
                    status_of(st.clone(), method, &path, Some(&token)).await,
                    want,
                    "{role:?} {method} {path}"
                );
            }
        }
    }

    #[test]
    fn builtin_counters_are_rejected_gauges_and_unknowns_pass() {
        // The catalog's counters can never take a threshold — the sampled value is monotonic.
        assert!(is_builtin_counter("if_hc_in_octets"));
        assert!(is_builtin_counter("if_out_errors"));
        // sysUpTime is deliberately a gauge: reboot detection via `below` must keep working.
        assert!(!is_builtin_counter("snmp_sys_uptime_ticks"));
        // A name outside the catalog is not rejected here — the stored-item check owns it.
        assert!(!is_builtin_counter("icmp_rtt_ms"));
    }

    /// A body naming one target through the **legacy** `scope_id` field, so every existing case
    /// below keeps testing the pre-ADR-078 shape a client may still send.
    fn body(scope_level: &str, scope_id: &str, metric: &str, direction: &str) -> ThresholdBody {
        ThresholdBody {
            scope_level: scope_level.to_owned(),
            scope_id: Some(scope_id.to_owned()),
            scope_ids: None,
            metric: metric.to_owned(),
            direction: direction.to_owned(),
            // ⚠️ Both bounds were `None` until ADR-081, which now refuses a rule that names none —
            // so these bodies would fail on the *bounds* check and never reach the scope checks
            // they exist to exercise. One critical bound keeps every case below about scope.
            warning: None,
            critical: Some(1.0),
            warning_below: None,
            critical_below: None,
            warning_above: None,
            critical_above: None,
            dwell_samples: None,
            row_match: None,
        }
    }

    /// A body naming a set through `scope_ids`, the shape the WebUI sends since ADR-078.
    fn body_multi(scope_level: &str, ids: &[&str]) -> ThresholdBody {
        ThresholdBody {
            scope_level: scope_level.to_owned(),
            scope_id: None,
            scope_ids: Some(ids.iter().map(|s| (*s).to_owned()).collect()),
            metric: "icmp_rtt_ms".to_owned(),
            direction: "above".to_owned(),
            warning: None,
            critical: Some(1.0),
            warning_below: None,
            critical_below: None,
            warning_above: None,
            critical_above: None,
            dwell_samples: None,
            row_match: None,
        }
    }

    #[test]
    fn a_global_rule_has_its_scope_id_pinned_empty_and_every_other_level_keeps_what_was_sent() {
        // The pinning half: a stray id on a global rule would produce two rules that both apply to
        // every node, look identical in the list, and cannot be told apart.
        let b = body("global", "not-a-real-id", "icmp_rtt_ms", "above");
        assert!(parse_threshold_body(&b).unwrap().scope_ids.is_empty());
        // The receiving half, and it is the one that makes the test mean something: a normalizer
        // that emptied every scope id would pass the assertion above while silently making every
        // profile/folder/node rule fleet-wide.
        let id = Uuid::from_u128(7).to_string();
        for (level, sent) in [
            ("profile", id.as_str()),
            ("group_id", id.as_str()),
            ("node", id.as_str()),
        ] {
            let b = body(level, sent, "icmp_rtt_ms", "above");
            let p = parse_threshold_body(&b).unwrap();
            assert_eq!(p.scope_ids, vec![sent.to_owned()], "{level}");
            assert_eq!(p.scope_level, level);
        }
    }

    #[test]
    fn a_scope_id_that_cannot_match_anything_is_refused_instead_of_stored() {
        // Before this check a malformed id was accepted, listed, and evaluated for no node at all
        // — `applies` compares it against a uuid and simply never matches. A rule that
        // exists and does nothing is worse than one that was refused, because the operator has
        // been told it is in place.
        let id = Uuid::from_u128(9).to_string();
        for level in ["profile", "group_id", "node"] {
            for bad in ["", "not-a-uuid", "00000000-0000-0000-0000"] {
                let err =
                    parse_threshold_body(&body(level, bad, "icmp_rtt_ms", "above")).unwrap_err();
                assert!(
                    format!("{err:?}").contains("invalid_scope_id"),
                    "{level} accepted {bad:?}"
                );
            }
            // The accepting side — without it, a validator that refused everything would pass.
            assert!(parse_threshold_body(&body(level, &id, "icmp_rtt_ms", "above")).is_ok());
        }
        // And `global` still keeps its exemption: it has nothing to point at.
        assert!(parse_threshold_body(&body("global", "", "icmp_rtt_ms", "above")).is_ok());
    }

    #[test]
    fn a_token_outside_either_vocabulary_is_refused_rather_than_quietly_defaulted() {
        // Dropping an unknown token would *widen* the rule: `parse_level` on the read side falls
        // back to `Profile`, so a rule stored with a level nobody admits would come back as a
        // profile rule with an empty scope id — inert, and indistinguishable from a typo.
        for (level, dir) in [
            ("galaxy", "above"),
            ("global", "sideways"),
            ("", "above"),
            ("node", ""),
            // The node-label level ADR-229 removed: a client still sending it is told so, never
            // stored a rule that would read back as an inert profile rule.
            ("group", "above"),
        ] {
            let b = body(level, "x", "icmp_rtt_ms", dir);
            let err = parse_threshold_body(&b).unwrap_err();
            assert!(
                format!("{err:?}").contains("invalid_threshold"),
                "{level}/{dir}"
            );
        }
        // A metric name that is not an identifier is refused by its own code, so the operator is
        // told which field is wrong.
        let b = body("node", "x", "not a metric", "above");
        let err = parse_threshold_body(&b).unwrap_err();
        assert!(format!("{err:?}").contains("invalid_metric_name"));
    }

    #[test]
    fn create_and_update_run_the_same_two_checks_in_the_same_order() {
        // Two writers of one rule is how the DNS/URL CRUD pair shipped with the "a node is exactly
        // one kind" guard on only one of them (extensibility.md §3). Both handlers must call the
        // shared validator *and* the counter check, and the counter check must come second — it is
        // a database round trip, and a malformed body should not cost one.
        const SRC: &str = include_str!("thresholds.rs");
        for handler in ["async fn create_threshold", "async fn update_threshold"] {
            let after = SRC.split_once(handler).expect("handler exists").1;
            let body = after.split_once("\n}").map_or(after, |(b, _)| b);
            let parse = body.find("parse_threshold_body(&body)").expect(handler);
            let counter = body.find("reject_counter_metric(").expect(handler);
            assert!(parse < counter, "{handler} must validate before it queries");
        }
    }

    /// ADR-078: a set of targets survives validation intact.
    #[test]
    fn a_multi_target_rule_keeps_every_target_it_was_given() {
        let a = Uuid::from_u128(11).to_string();
        let b = Uuid::from_u128(12).to_string();
        let sent = body_multi("profile", &[&a, &b]);
        let p = parse_threshold_body(&sent).unwrap();
        assert_eq!(p.scope_ids, vec![a.clone(), b.clone()]);
        // And the legacy single field still works, because that is what a caller written before
        // ADR-078 sends. `scope_ids` winning when both arrive is the other half of that rule.
        let mut legacy = body_multi("profile", &[&a]);
        legacy.scope_ids = None;
        legacy.scope_id = Some(b.clone());
        assert_eq!(parse_threshold_body(&legacy).unwrap().scope_ids, vec![b]);
    }

    /// Every way a target set can be wrong — plus one that is right, so "refuse everything" fails.
    #[test]
    fn a_target_set_is_refused_when_empty_duplicated_over_the_cap_or_a_pair_of_ports() {
        let id = Uuid::from_u128(13).to_string();
        let refused = |b: &ThresholdBody| {
            format!("{:?}", parse_threshold_body(b).unwrap_err()).contains("invalid_scope_id")
        };

        // Nothing named at a level that needs a target: the rule would be stored, listed, and
        // match no node — the failure ADR-075 decision 12 closed for the single-id case.
        assert!(refused(&body_multi("profile", &[])));

        // The same target twice would list as covering two things while covering one.
        assert!(refused(&body_multi("profile", &[&id, &id])));

        // Over the cap. `threshold_applies` walks this set for every sample.
        let many: Vec<String> = (0..=MAX_SCOPE_IDS)
            .map(|i| Uuid::from_u128(100 + i as u128).to_string())
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(refused(&body_multi("profile", &refs)));

        // Two ports in one rule. No screen can create or edit that shape, so accepting it would
        // store a rule only a hand-written call could have made and nothing can show.
        let ports = [
            format!("{}:7", Uuid::from_u128(14)),
            format!("{}:8", Uuid::from_u128(14)),
        ];
        assert!(refused(&body_multi(
            "interface",
            &[ports[0].as_str(), ports[1].as_str()]
        )));

        // The accepting side — without it every assertion above would pass on a validator that
        // refused everything.
        assert!(parse_threshold_body(&body_multi("profile", &[&id])).is_ok());
        assert!(parse_threshold_body(&body_multi("interface", &[ports[0].as_str()])).is_ok());
        // A `global` rule names nothing and is still fine — the emptiness check must not reach it.
        assert!(parse_threshold_body(&body_multi("global", &[])).is_ok());
    }

    #[test]
    fn the_page_limit_is_clamped_to_the_cap_in_both_directions() {
        // The clamp is the DoS guard: `?limit=` is operator-supplied, so an unbounded or zero/
        // negative value must never reach the query. Exercises the helper the handler calls, not a
        // copy of the expression (this test used to hold its own copy, which proved nothing).
        let clamp =
            |n: Option<i64>| super::super::util::page_limit(n, THRESHOLDS_MAX, THRESHOLDS_MAX);
        assert_eq!(clamp(None), THRESHOLDS_MAX);
        assert_eq!(clamp(Some(10)), 10);
        assert_eq!(clamp(Some(0)), 1);
        assert_eq!(clamp(Some(-5)), 1);
        assert_eq!(clamp(Some(i64::MAX)), THRESHOLDS_MAX);
    }

    #[test]
    fn truncation_is_derived_from_the_total_not_from_a_full_page() {
        // A page that happens to be exactly `limit` long is not truncated; the server says so
        // rather than leaving the client to infer it from `items.len() == limit`, which is wrong
        // whenever the ruleset is exactly the cap size.
        let truncated = |total: i64, got: usize| total > i64::try_from(got).unwrap_or(i64::MAX);
        assert!(!truncated(500, 500));
        assert!(truncated(501, 500));
        assert!(!truncated(0, 0));
    }
    // ── An accepted write (ADR-115) ──────────────────────────────────────────────────

    /// A threshold rule is created on top of the seeded ones.
    ///
    /// Node-scoped deliberately: `icmp_rtt_ms` already carries a **seeded global** rule, and a
    /// second rule at the same (level, targets, metric) is refused with `409` — which is
    /// ADR-081 working. A narrower scope is the shape an operator actually adds.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn creating_a_threshold_rule_adds_one_row(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let before = yagra_base::pgtest::rows(&pool, "thresholds").await;
        assert!(before > 0, "the seeded default rules are missing");
        let node = yagra_base::pgtest::node(&pool, "slow-link", 6, None).await;
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/thresholds",
            &tok,
            Some(serde_json::json!({
                "scope_level": "node",
                "scope_ids": [node.to_string()],
                "metric": "icmp_rtt_ms",
                "direction": "above",
                "warning": 120.0,
                "critical": 400.0,
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "thresholds").await,
            before + 1
        );
    }

    /// ADR-230 decision 3: `scope_id` keeps the rules whose targets include that id, and only
    /// those — what a profile's or a folder's "Threshold rules" link opens.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn scope_id_keeps_only_the_rules_naming_that_target(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let mine = yagra_base::pgtest::node(&pool, "mine", 6, None).await;
        let other = yagra_base::pgtest::node(&pool, "other", 6, None).await;
        for (node, metric) in [
            (mine, "icmp_rtt_ms"),
            (mine, "icmp_loss_pct"),
            (other, "icmp_rtt_ms"),
        ] {
            let (status, body) = send(
                &st,
                "POST",
                "/api/v1/thresholds",
                &tok,
                Some(serde_json::json!({
                    "scope_level": "node", "scope_ids": [node.to_string()],
                    "metric": metric, "direction": "above", "warning": 1.0,
                })),
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
        }
        let (status, page) = send(
            &st,
            "GET",
            &format!("/api/v1/thresholds?scope_id={mine}"),
            &tok,
            None,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{page}");
        assert_eq!(page["total"], 2, "{page}");
        let items = page["items"].as_array().unwrap();
        assert!(items
            .iter()
            .all(|r| r["scope_ids"] == serde_json::json!([mine.to_string()])));
    }

    /// ADR-230 Inc.2: the name, sentence and breach-count filters each narrow, against a real
    /// database. Every case also names a rule that must stay out, since a clause that is ignored
    /// would still return the one it is asked for.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_rule_is_found_by_its_targets_name_its_sentence_and_its_breaches(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, scoped_token, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        sqlx::query("DELETE FROM thresholds")
            .execute(&pool)
            .await
            .unwrap();
        let node = yagra_base::pgtest::node(&pool, "sw-01", 6, None).await;
        let other = yagra_base::pgtest::node(&pool, "ap_01", 6, None).await;
        let (folder, profile) = (Uuid::from_u128(0xf1), Uuid::from_u128(0xf2));
        sqlx::query("INSERT INTO node_groups (id, name, group_type) VALUES ($1, 'site-a', 'site')")
            .bind(folder)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO profiles (id, name) VALUES ($1, 'Lab switch')")
            .bind(profile)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO interfaces (node_id, ifindex, if_name) VALUES ($1, 3, 'Gi1/0/3')")
            .bind(other)
            .execute(&pool)
            .await
            .unwrap();
        for (level, targets, metric, dwell) in [
            ("global", vec![], "icmp_rtt_ms", 1),
            ("profile", vec![profile.to_string()], "icmp_rtt_ms", 2),
            ("group_id", vec![folder.to_string()], "icmp_rtt_ms", 3),
            ("node", vec![node.to_string()], "bgp_peer_state", 4),
            ("interface", vec![format!("{other}:3")], "if_in_util_pct", 5),
            // Not a UUID: an older row may hold one, and it must not fail the page.
            ("node", vec!["not-an-id".to_owned()], "acme_custom", 6),
        ] {
            sqlx::query(
                "INSERT INTO thresholds (id, scope_level, scope_id, scope_ids, metric, direction, \
                 warning, warning_above, dwell_samples) \
                 VALUES (gen_random_uuid(), $1, '', $2, $3, 'above', 1, 1, $4)",
            )
            .bind(level)
            .bind(targets)
            .bind(metric)
            .bind(dwell)
            .execute(&pool)
            .await
            .unwrap();
        }
        for (query, want) in [
            ("scope_name=LAB", vec![2]),
            ("scope_name=site-a", vec![3]),
            ("scope_name=sw-0", vec![4]),
            // By the node's name and by the port's; `_` is a character here, not a wildcard.
            ("scope_name=ap_0", vec![5]),
            ("scope_name=gi1%2F0", vec![5]),
            ("scope_name=sw_0", vec![]),
            ("scope_name=not-an-id", vec![]),
            ("meaning=established", vec![4]),
            ("meaning=no%20sentence%20says%20this", vec![]),
            ("dwell_min=5", vec![5, 6]),
            ("dwell_max=2", vec![1, 2]),
            ("dwell_min=3&dwell_max=4", vec![3, 4]),
            ("scope_level=node,interface&dwell_max=5", vec![4, 5]),
            ("scope_name=&meaning=", vec![1, 2, 3, 4, 5, 6]),
        ] {
            let (status, page) = send(
                &st,
                "GET",
                &format!("/api/v1/thresholds?{query}"),
                &tok,
                None,
            )
            .await;
            assert_eq!(status, axum::http::StatusCode::OK, "{query}: {page}");
            let mut got: Vec<i64> = page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["dwell_samples"].as_i64().unwrap())
                .collect();
            got.sort_unstable();
            assert_eq!(got, want, "{query}");
            assert_eq!(page["total"], want.len(), "{query}");
        }

        // A caller restricted to another folder cannot learn a name by guessing it; restricted to
        // the folder that holds the nodes, the same searches find the rules again.
        let elsewhere = Uuid::from_u128(0xf3);
        sqlx::query("INSERT INTO node_groups (id, name, group_type) VALUES ($1, 'site-b', 'site')")
            .bind(elsewhere)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE nodes SET group_id = $1")
            .bind(folder)
            .execute(&pool)
            .await
            .unwrap();
        for (groups, found) in [(elsewhere, 0), (folder, 1)] {
            let tok = scoped_token(&st, &[groups]);
            for name in ["site-a", "sw-01", "ap_01", "Gi1%2F0%2F3"] {
                let path = format!("/api/v1/thresholds?scope_name={name}");
                let (status, page) = send(&st, "GET", &path, &tok, None).await;
                assert_eq!(status, axum::http::StatusCode::OK, "{name}: {page}");
                assert_eq!(page["total"], found, "{name} seen from {groups}");
            }
        }
    }

    /// ADR-200 Inc.33: only a request that asks pays for the override count. The screen's two
    /// `total`-only questions and the profile list used to walk the fleet and discard the answer.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_override_count_is_filled_only_when_asked_for(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        use std::collections::HashMap;
        use yagra_common::NodeId;
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let node = yagra_base::pgtest::node(&pool, "slow-link", 6, None).await;
        st.alerts.set_config(crate::alerts::AlertConfig::new(
            Vec::new(),
            HashMap::from([(NodeId::from(node), crate::alerts::NodeMeta::default())]),
        ));
        let (status, out) = send(
            &st,
            "POST",
            "/api/v1/thresholds",
            &tok,
            Some(serde_json::json!({
                "scope_level": "node",
                "scope_ids": [node.to_string()],
                "metric": "icmp_rtt_ms",
                "direction": "above",
                "warning": 120.0,
                "critical": 400.0,
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{out}");

        let overridden = |page: &serde_json::Value| {
            page["overridden"]
                .as_object()
                .expect("overridden is always present")
                .len()
        };
        let path = "/api/v1/thresholds?q=icmp_rtt_ms";
        let (status, plain) = send(&st, "GET", path, &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{plain}");
        assert_eq!(overridden(&plain), 0, "not asked for, not counted: {plain}");

        let (status, asked) =
            send(&st, "GET", &format!("{path}&overridden=true"), &tok, None).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{asked}");
        assert_eq!(
            overridden(&asked),
            1,
            "the seeded global rule is overridden on the one node: {asked}"
        );
    }

    /// ADR-143: a rule naming a table row sits beside the rule for every row at the same scope —
    /// that pair is the whole point — while a second rule naming the same row is still the ADR-081
    /// duplicate, and a port rule cannot carry a pattern at all.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_row_pattern_is_stored_beside_the_rule_for_every_row(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let node = yagra_base::pgtest::node(&pool, "c2960s", 7, None).await;
        let body = |row_match: Option<&str>| {
            serde_json::json!({
                "scope_level": "node",
                "scope_ids": [node.to_string()],
                "metric": "cisco_mem_used_pct",
                "direction": "above",
                "warning_above": 80.0,
                "critical_above": 90.0,
                "row_match": row_match,
            })
        };
        let (status, out) = send(&st, "POST", "/api/v1/thresholds", &tok, Some(body(None))).await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{out}");
        let (status, out) = send(
            &st,
            "POST",
            "/api/v1/thresholds",
            &tok,
            Some(body(Some("  I/O "))),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED, "{out}");
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT row_match FROM thresholds WHERE metric = 'cisco_mem_used_pct' \
             AND row_match IS NOT NULL AND $1 = ANY(scope_ids)",
        )
        .bind(node.to_string())
        .fetch_one(&pool)
        .await
        .expect("the patterned rule");
        assert_eq!(stored.as_deref(), Some("I/O"), "stored trimmed");

        let (status, out) = send(
            &st,
            "POST",
            "/api/v1/thresholds",
            &tok,
            Some(body(Some("i/o"))),
        )
        .await;
        assert_eq!(
            status,
            axum::http::StatusCode::CREATED,
            "a different pattern is a different rule: {out}"
        );
        let (status, _) = send(
            &st,
            "POST",
            "/api/v1/thresholds",
            &tok,
            Some(body(Some("I/O"))),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CONFLICT);

        let (status, _) = send(
            &st,
            "POST",
            "/api/v1/thresholds",
            &tok,
            Some(serde_json::json!({
                "scope_level": "interface",
                "scope_ids": [format!("{node}:3")],
                "metric": "if_in_util_pct",
                "direction": "above",
                "warning": 80.0,
                "row_match": "I/O",
            })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    }
}
