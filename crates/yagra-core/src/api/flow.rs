// SPDX-License-Identifier: AGPL-3.0-only
//! Traffic-flow analysis endpoints (ADR-031).
//!
//! Six aggregations over the flow store — trend series, top talkers, conversations, top ports,
//! protocols and top AS — each served twice: scoped to one exporter node
//! (`/nodes/:node_id/flow/*`) and fleet-wide across every exporter (`/flow/*`). The two differ
//! only in whether a node scope is supplied, so [`run_flow_agg`] is the single body and the
//! handlers exist purely because the routes need different extractors.
//!
//! Flow monitoring is opt-in: with no ClickHouse flow store configured, `ApiState::flows` is
//! `None` and every endpoint here answers `503 flow_unavailable` rather than pretending to have
//! no data.
//!
//! This is the first domain extracted from the old single-file `api.rs`, and the shape the rest
//! follow: handlers take their auth guard as an extractor ([`RequireView`]) and return
//! [`ApiResult`], and the module owns its own [`Router`], merged by [`super::router`].

use super::extract::{RequireView, Scoped, VisibleNode};
use super::{ApiError, ApiResult, ApiState, DEFAULT_RANGE_SECS};
use crate::passive::flowstore::{
    FlowAsAgg, FlowConversation, FlowDetail, FlowExporterAgg, FlowPoint, FlowPortAgg, FlowProtoAgg,
    FlowTalker,
};
use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use uuid::Uuid;

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_node_flow_series,
    get_node_flow_top_talkers,
    get_node_flow_conversations,
    get_node_flow_top_ports,
    get_node_flow_protocols,
    get_node_flow_top_as,
    get_flow_series,
    get_flow_top_talkers,
    get_flow_conversations,
    get_flow_top_ports,
    get_flow_protocols,
    get_flow_top_as,
    get_flow_exporters,
    get_flow_top_flows
))]
pub(super) struct Doc;

/// The flow routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        // Per-node: one exporter's traffic.
        .route(
            "/api/v1/nodes/:node_id/flow/series",
            get(get_node_flow_series),
        )
        .route(
            "/api/v1/nodes/:node_id/flow/top-talkers",
            get(get_node_flow_top_talkers),
        )
        .route(
            "/api/v1/nodes/:node_id/flow/conversations",
            get(get_node_flow_conversations),
        )
        .route(
            "/api/v1/nodes/:node_id/flow/top-ports",
            get(get_node_flow_top_ports),
        )
        .route(
            "/api/v1/nodes/:node_id/flow/protocols",
            get(get_node_flow_protocols),
        )
        .route(
            "/api/v1/nodes/:node_id/flow/top-as",
            get(get_node_flow_top_as),
        )
        // Fleet-wide (all exporters) — the dashboard's Traffic-flow widgets.
        .route("/api/v1/flow/series", get(get_flow_series))
        .route("/api/v1/flow/top-talkers", get(get_flow_top_talkers))
        .route("/api/v1/flow/conversations", get(get_flow_conversations))
        .route("/api/v1/flow/top-ports", get(get_flow_top_ports))
        .route("/api/v1/flow/protocols", get(get_flow_protocols))
        .route("/api/v1/flow/top-as", get(get_flow_top_as))
        // Fleet-wide and per exporter — the Flows screen (ADR-282). No per-node twin: on one node
        // the exporter is already fixed, and its Flow tab reads the six above.
        .route("/api/v1/flow/exporters", get(get_flow_exporters))
        .route("/api/v1/flow/top-flows", get(get_flow_top_flows))
}

/// Time-window + limit query for the flow endpoints. `from`/`to` are Unix seconds (defaulting to
/// the trailing hour); `limit` caps top-N rows. `proto`/`port`/`peer`/`asn` are drill-down filters,
/// each a comma-separated set, and `dir` selects the AS side for the top-AS endpoint. Every value is
/// parsed into a strong type here, so no untrusted string reaches the store query.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
// ⚠️ The `///` comments below are published **verbatim** in the OpenAPI document and reach every
// generated client and the public API reference, so they describe the contract and nothing else.
// Design rationale stays in `//` comments (`openapi-publishes-internal-docs`). They are also the
// only place a client learns that these four take a *set* — a struct-level doc comment is not
// published by `IntoParams`, which is why widening them without these would have been invisible.
pub(super) struct FlowRangeQuery {
    /// Window start, Unix seconds. Defaults to one hour before `to`.
    from: Option<i64>,
    /// Window end, Unix seconds. Defaults to now.
    to: Option<i64>,
    /// Maximum rows for a top-N aggregation. Clamped to 1..=1000.
    limit: Option<u32>,
    /// IP protocol numbers to include, comma-separated (`6` or `6,17`). At most 8; a value that is
    /// not a protocol number is rejected rather than ignored.
    proto: Option<String>,
    /// Destination ports to include, comma-separated (`443` or `80,443`). At most 8; a value that is
    /// not a port is rejected rather than ignored.
    port: Option<String>,
    /// Peer addresses to include, comma-separated. A row matches when one of these is its source
    /// **or** its destination. At most 8; a value that is not an IP address is rejected.
    peer: Option<String>,
    /// AS numbers to include, comma-separated. A row matches when one of these is its source or
    /// destination AS; `0` is the unknown-AS bucket. At most 8; a non-numeric value is rejected.
    asn: Option<String>,
    /// Which AS side `top-as` aggregates on: `src`, or `dst` (the default).
    dir: Option<String>,
}

/// `503` when flow monitoring is disabled (no ClickHouse flow store configured).
fn flow_unavailable() -> ApiError {
    ApiError::unavailable(
        "flow_unavailable",
        "flow monitoring is not enabled (no ClickHouse flow store configured)",
    )
}

/// Refuse a group-scoped caller the **fleet-wide** aggregations (ADR-014).
///
/// ⚠️ The plan for this pass assumed these could be over-fetched and post-filtered like the TSDB
/// rankings. They cannot, and the reason is worth recording so nobody re-derives it: every fleet
/// aggregation here is a `GROUP BY` on something that is *not* the exporter — `GROUP BY dst_port`,
/// `GROUP BY addr`, `GROUP BY src, dst` — so ClickHouse collapses across exporters and **no
/// `node_id` survives into the row**. There is nothing left to filter on. (`FlowTalker`,
/// `FlowPortAgg`, `FlowProtoAgg`, `FlowAsAgg`, `FlowConversation` and `FlowPoint` all carry no node
/// field; that is the check.)
///
/// Pushing the restriction *down* instead — `node_id IN (…)` — would mean resolving the caller's
/// scope to a node-id list whose size is unbounded by anything, which is the full-fleet enumeration
/// `api/scope.rs` exists to avoid.
///
/// So a scoped caller is refused the roll-up and keeps `/nodes/{node_id}/flow/*`, which is
/// `NodeScoped` and is where flow analysis is actually done — you look at one exporter.
pub(crate) fn fleet_flow_is_unattributed(scope: &super::scope::NodeScope) -> Result<(), ApiError> {
    super::scope::require_fleet_wide(
        scope,
        "fleet-wide flow aggregates are grouped by address, port, protocol or AS, so no exporter \
         attribution survives to filter on; query a specific node's flow instead",
    )
}

/// Refuse a group-scoped caller one fleet-wide aggregation, with the reason that is true for it.
///
/// The six grouped by address, port, protocol or AS lose the exporter, which is what
/// [`fleet_flow_is_unattributed`] says. The two per-exporter lists (ADR-282) keep it, so that
/// sentence would be false for them; they are refused because narrowing a top-N the store has
/// already cut returns a short list that reads as complete.
pub(crate) fn fleet_flow_refusal(
    scope: &super::scope::NodeScope,
    agg: FlowAgg,
) -> Result<(), ApiError> {
    match agg {
        FlowAgg::Series
        | FlowAgg::TopTalkers
        | FlowAgg::Conversations
        | FlowAgg::TopPorts
        | FlowAgg::Protocols
        | FlowAgg::TopAs => fleet_flow_is_unattributed(scope),
        FlowAgg::Exporters | FlowAgg::TopFlows => super::scope::require_fleet_wide(
            scope,
            "the fleet-wide per-exporter lists are a top-N cut across every exporter, so narrowing \
             them to the folders you can see would show a short list as if it were complete; \
             query a specific node's flow instead",
        ),
    }
}

/// Map a flow-store error to a `500` without leaking the internal error to the client
/// (security.md).
fn flow_query_failed(what: &str, e: &anyhow::Error) -> ApiError {
    tracing::warn!(error = %e, "flow {what} query failed");
    ApiError::internal("flow query failed")
}

/// The window and row-limit rule **both** flow surfaces share: seconds → milliseconds, a default
/// trailing window, and the `1..=1000` clamp.
///
/// Extracted because the MCP surface had its own copy that read `limit.unwrap_or(100)` with **no
/// clamp at all**, while this file's own test calls an unbounded top-N a DoS vector. The surface
/// with no human in the loop was the one without the cap — which is the usual direction for a
/// duplicated bound (`extensibility.md` §3).
///
/// `default_limit` stays a parameter because the two edges legitimately differ: a dashboard table
/// wants 20 rows, a model orienting itself wants more context. The *clamp* is what must be shared.
pub(crate) fn flow_window(
    from_s: Option<i64>,
    to_s: Option<i64>,
    limit: Option<u32>,
    default_limit: u32,
) -> (i64, i64, u32) {
    let to = to_s.unwrap_or_else(super::now_unix_s);
    let from = from_s.unwrap_or(to - DEFAULT_RANGE_SECS);
    (
        from.saturating_mul(1000),
        to.saturating_mul(1000),
        limit
            .unwrap_or(default_limit)
            .clamp(1, crate::passive::flowstore::FLOW_QUERY_LIMIT_MAX),
    )
}

/// How many values one drill-down set may carry.
///
/// ⚠️ **Not the same bound, or the same reason, as the 32-token cap on the event filters.** There the
/// limit defends request size; here each extra value widens an `IN (…)` that ClickHouse evaluates
/// over the fact table, so the cost is the *query*. Eight is what the UI can show and well past what
/// a drill-down means — a filter naming a hundred ports is not a drill-down.
const FLOW_FILTER_MAX: usize = 8;

/// Parse one comma-separated drill-down set into strong values.
///
/// **Every token must parse, or the request is a 400** (ADR-053 Inc.8, decision Q). This used to drop
/// what it could not read, which meant `port=abc` returned the *unfiltered* top-N — an answer to a
/// question nobody asked, presented as the answer. Silently widening a filter is the failure this
/// ADR exists to remove, so the flow endpoints now follow the same rule the event and alert filters
/// do. An absent parameter is still "no filter"; an empty one (`port=`) is too.
fn flow_filter_set<T: std::str::FromStr>(
    raw: Option<&str>,
    what: &str,
) -> Result<Vec<T>, ApiError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for tok in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let v = tok.parse::<T>().map_err(|_| {
            ApiError::bad_request(
                "invalid_filter",
                format!("`{what}` does not accept the value `{tok}`"),
            )
        })?;
        out.push(v);
    }
    if out.len() > FLOW_FILTER_MAX {
        return Err(ApiError::bad_request(
            "invalid_filter",
            format!("`{what}` accepts at most {FLOW_FILTER_MAX} values"),
        ));
    }
    Ok(out)
}

/// Build a validated [`crate::passive::flowstore::FlowQuery`] from a request. `node_id` is `Some` (from the
/// path) for a per-node query or `None` for the fleet-wide (all-exporters) endpoints; the window is
/// converted to ms and the limit clamped — no untrusted string ever reaches the store query.
fn flow_query_params(
    node_id: Option<Uuid>,
    q: &FlowRangeQuery,
) -> Result<crate::passive::flowstore::FlowQuery, ApiError> {
    let (from_unix_ms, to_unix_ms, limit) = flow_window(q.from, q.to, q.limit, 20);
    Ok(crate::passive::flowstore::FlowQuery {
        node_id,
        from_unix_ms,
        to_unix_ms,
        limit,
        // Parsed into strong types here and nowhere else — `flowstore::flow_filters_sql`
        // interpolates these directly and is safe only because they are numbers and `IpAddr`.
        proto: flow_filter_set(q.proto.as_deref(), "proto")?,
        dst_port: flow_filter_set(q.port.as_deref(), "port")?,
        peer: flow_filter_set(q.peer.as_deref(), "peer")?,
        asn: flow_filter_set(q.asn.as_deref(), "asn")?,
    })
}

/// Which AS side the top-AS endpoint aggregates on (`dir=src`; default destination).
fn flow_as_dir(q: &FlowRangeQuery) -> crate::passive::flowstore::AsDir {
    match q.dir.as_deref() {
        Some("src") => crate::passive::flowstore::AsDir::Src,
        _ => crate::passive::flowstore::AsDir::Dst,
    }
}

/// Fill conversation `*_as_name` fields from the hot-swappable IP→ASN table (a reloader may swap it
/// concurrently, so snapshot once). Names are resolved here, never stored (flowstore.rs leaves them
/// `None`).
pub(crate) fn resolve_conversation_as_names(
    st: &ApiState,
    rows: &mut [crate::passive::flowstore::FlowConversation],
) {
    let db = st.ipasn.read().unwrap().clone();
    if let Some(db) = &db {
        for r in rows.iter_mut() {
            if r.src_asn != 0 {
                r.src_as_name = db.name_of(r.src_asn).map(str::to_owned);
            }
            if r.dst_asn != 0 {
                r.dst_as_name = db.name_of(r.dst_asn).map(str::to_owned);
            }
        }
    }
}

/// Fill the destination AS name of each per-exporter flow (ADR-282), as
/// [`resolve_conversation_as_names`] does for a conversation.
fn resolve_flow_detail_as_names(st: &ApiState, rows: &mut [FlowDetail]) {
    let db = st.ipasn.read().unwrap().clone();
    if let Some(db) = &db {
        for r in rows.iter_mut() {
            if r.dst_asn != 0 {
                r.dst_as_name = db.name_of(r.dst_asn).map(str::to_owned);
            }
        }
    }
}

/// Fill AS-aggregate `name` fields from the hot-swappable IP→ASN table.
pub(crate) fn resolve_as_names(st: &ApiState, rows: &mut [crate::passive::flowstore::FlowAsAgg]) {
    let db = st.ipasn.read().unwrap().clone();
    if let Some(db) = &db {
        for r in rows.iter_mut() {
            if r.asn != 0 {
                r.name = db.name_of(r.asn).map(str::to_owned);
            }
        }
    }
}

/// The flow aggregations the API exposes. Adding one is a variant here, an arm in
/// [`flow_agg_rows`] and in [`FlowRows`], and its route line(s) in [`routes`]. The last two keep the
/// exporter in the row (ADR-282) and are served fleet-wide only.
#[derive(Clone, Copy)]
pub(crate) enum FlowAgg {
    Series,
    TopTalkers,
    Conversations,
    TopPorts,
    Protocols,
    TopAs,
    Exporters,
    TopFlows,
}

impl FlowAgg {
    /// Parse an aggregation name. Listed exhaustively rather than defaulted: this selects which
    /// store query runs, so an unrecognised value must be a rejection.
    pub(crate) fn parse(kind: &str) -> Result<Self, ApiError> {
        match kind {
            "series" => Ok(Self::Series),
            "talkers" | "top-talkers" => Ok(Self::TopTalkers),
            "conversations" => Ok(Self::Conversations),
            "ports" | "top-ports" => Ok(Self::TopPorts),
            "protocols" => Ok(Self::Protocols),
            "as" | "top-as" => Ok(Self::TopAs),
            "exporters" => Ok(Self::Exporters),
            "top-flows" | "flows" => Ok(Self::TopFlows),
            other => Err(ApiError::bad_request(
                "invalid_kind",
                format!(
                    "kind must be series|talkers|conversations|ports|protocols|as|exporters|\
                     top-flows, got {other:?}"
                ),
            )),
        }
    }
}

/// One aggregation's rows.
///
/// `#[serde(untagged)]` so it serialises as the bare array both surfaces already return — the REST
/// bytes are unchanged. This exists because [`flow_agg_rows`] must hand typed rows to a caller that
/// is not an axum handler: routing everything through `serde_json::Value` instead would reorder
/// REST's JSON keys, since `serde_json` here has no `preserve_order` and `Value::Object` is a
/// `BTreeMap`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum FlowRows {
    Series(Vec<crate::passive::flowstore::FlowPoint>),
    Talkers(Vec<crate::passive::flowstore::FlowTalker>),
    Conversations(Vec<crate::passive::flowstore::FlowConversation>),
    Ports(Vec<crate::passive::flowstore::FlowPortAgg>),
    Protocols(Vec<crate::passive::flowstore::FlowProtoAgg>),
    As(Vec<crate::passive::flowstore::FlowAsAgg>),
    Exporters(Vec<crate::passive::flowstore::FlowExporterAgg>),
    Flows(Vec<crate::passive::flowstore::FlowDetail>),
}

impl FlowRows {
    /// Render as the JSON array the REST endpoints return. Exhaustive on purpose — a `_ =>` arm
    /// here is how a seventh aggregation would ship serialising as the wrong shape.
    fn into_response(self) -> Response {
        match self {
            Self::Series(r) => Json(r).into_response(),
            Self::Talkers(r) => Json(r).into_response(),
            Self::Conversations(r) => Json(r).into_response(),
            Self::Ports(r) => Json(r).into_response(),
            Self::Protocols(r) => Json(r).into_response(),
            Self::As(r) => Json(r).into_response(),
            Self::Exporters(r) => Json(r).into_response(),
            Self::Flows(r) => Json(r).into_response(),
        }
    }
}

impl FlowAgg {
    /// Log label for a failed query, e.g. `flow fleet top-as query failed`.
    fn label(self, fleet: bool) -> &'static str {
        match (self, fleet) {
            (Self::Series, false) => "series",
            (Self::Series, true) => "fleet series",
            (Self::TopTalkers, false) => "top-talkers",
            (Self::TopTalkers, true) => "fleet top-talkers",
            (Self::Conversations, false) => "conversations",
            (Self::Conversations, true) => "fleet conversations",
            (Self::TopPorts, false) => "top-ports",
            (Self::TopPorts, true) => "fleet top-ports",
            (Self::Protocols, false) => "protocols",
            (Self::Protocols, true) => "fleet protocols",
            (Self::TopAs, false) => "top-as",
            (Self::TopAs, true) => "fleet top-as",
            (Self::Exporters, false) => "exporters",
            (Self::Exporters, true) => "fleet exporters",
            (Self::TopFlows, false) => "top-flows",
            (Self::TopFlows, true) => "fleet top-flows",
        }
    }
}

/// Run one flow aggregation over an optional node scope (`None` ⇒ fleet-wide). This is the body
/// all twelve `/flow/*` endpoints share: the flow-disabled gate, query validation, the store call,
/// AS-name resolution, and error mapping. It used to be written out twelve times — six per-node
/// handlers and their fleet twins, each differing only in `Some(node_id)` vs `None` and a log
/// string — so a fix to any of that had to be applied twelve times to stay consistent.
async fn run_flow_agg(
    st: &ApiState,
    node_id: Option<Uuid>,
    q: &FlowRangeQuery,
    agg: FlowAgg,
) -> ApiResult<Response> {
    let fq = flow_query_params(node_id, q)?;
    Ok(flow_agg_rows(st, &fq, flow_as_dir(q), agg)
        .await?
        .into_response())
}

/// Run one flow aggregation and return its typed rows.
///
/// The half of [`run_flow_agg`] that is not axum: the flow-disabled gate, the store call, AS-name
/// resolution and error mapping. ADR-042's `top_flows` tool calls this rather than re-implementing
/// the six-arm dispatch, which is what it did before — and that copy had already lost the `asn != 0`
/// short-circuit in the name fill. Harmless today only because `IpAsnDb::from_tsv` drops `asn = 0`
/// rows, so `name_of(0)` is `None` either way; it is the shape of the divergence that matters, not
/// this instance of it.
pub(crate) async fn flow_agg_rows(
    st: &ApiState,
    fq: &crate::passive::flowstore::FlowQuery,
    dir: crate::passive::flowstore::AsDir,
    agg: FlowAgg,
) -> ApiResult<FlowRows> {
    let store = st.flows.clone().ok_or_else(flow_unavailable)?;
    let what = agg.label(fq.node_id.is_none());
    Ok(match agg {
        FlowAgg::Series => {
            let sq = crate::passive::flowstore::FlowSeriesQuery {
                node_id: fq.node_id,
                from_unix_ms: fq.from_unix_ms,
                to_unix_ms: fq.to_unix_ms,
                proto: fq.proto.clone(),
            };
            FlowRows::Series(
                store
                    .series(&sq)
                    .await
                    .map_err(|e| flow_query_failed(what, &e))?,
            )
        }
        FlowAgg::TopTalkers => FlowRows::Talkers(
            store
                .top_talkers(fq)
                .await
                .map_err(|e| flow_query_failed(what, &e))?,
        ),
        FlowAgg::Conversations => {
            let mut rows = store
                .top_conversations(fq)
                .await
                .map_err(|e| flow_query_failed(what, &e))?;
            resolve_conversation_as_names(st, &mut rows);
            FlowRows::Conversations(rows)
        }
        FlowAgg::TopPorts => FlowRows::Ports(
            store
                .top_ports(fq)
                .await
                .map_err(|e| flow_query_failed(what, &e))?,
        ),
        FlowAgg::Protocols => FlowRows::Protocols(
            store
                .top_protocols(fq)
                .await
                .map_err(|e| flow_query_failed(what, &e))?,
        ),
        FlowAgg::TopAs => {
            let mut rows = store
                .top_as(fq, dir)
                .await
                .map_err(|e| flow_query_failed(what, &e))?;
            resolve_as_names(st, &mut rows);
            FlowRows::As(rows)
        }
        FlowAgg::Exporters => FlowRows::Exporters(
            store
                .top_exporters(fq)
                .await
                .map_err(|e| flow_query_failed(what, &e))?,
        ),
        FlowAgg::TopFlows => {
            let mut rows = store
                .top_flow_details(fq)
                .await
                .map_err(|e| flow_query_failed(what, &e))?;
            resolve_flow_detail_as_names(st, &mut rows);
            FlowRows::Flows(rows)
        }
    })
}

/// Define the per-node and fleet handler pair for one aggregation. Both are thin: they exist only
/// because the two routes need different extractors (`Path<Uuid>` vs none). `RequireView` is an
/// argument, so neither can be wired up without its read guard.
///
/// The `#[utoipa::path]` lives here too (ADR-035). [`run_flow_agg`] erases to `Response` because the
/// six aggregations return six row types, but each *handler* has exactly one, so the row type is a
/// macro parameter and the document names the real shape rather than an opaque body. The two paths
/// and the row type are `tt`/`ident` fragments deliberately: any other fragment kind arrives wrapped
/// in invisible delimiters, which the attribute parser does not see through.
macro_rules! flow_endpoints {
    ($node_fn:ident, $fleet_fn:ident, $agg:expr, $node_path:tt, $fleet_path:tt, $row:ident, $desc:tt) => {
        #[doc = concat!("`GET ", $node_path, "` — for one exporter node.")]
        #[utoipa::path(
            get, path = $node_path, tag = "flow",
            params(("node_id" = Uuid, Path, description = "Exporter node id"), FlowRangeQuery),
            responses(
                (status = 200, description = $desc, body = Vec<$row>),
                (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
                (status = 403, description = "Role lacks the read permission", body = super::error::ErrorBody),
                (status = 503, description = "Flow monitoring is not enabled (no flow store configured)", body = super::error::ErrorBody),
            ),
        )]
        // One guard here covers all six per-node flow routes — the macro is why the pair was
        // deduplicated in the first place, and it pays off again: there is no sixth copy to forget.
        async fn $node_fn(
            _view: RequireView,
            _visible: VisibleNode,
            State(st): State<ApiState>,
            Path(node_id): Path<Uuid>,
            Query(q): Query<FlowRangeQuery>,
        ) -> ApiResult<Response> {
            run_flow_agg(&st, Some(node_id), &q, $agg).await
        }

        #[doc = concat!("`GET ", $fleet_path, "` — fleet-wide, across every exporter.")]
        #[utoipa::path(
            get, path = $fleet_path, tag = "flow",
            params(FlowRangeQuery),
            responses(
                (status = 200, description = $desc, body = Vec<$row>),
                (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
                (status = 403, description = "Role lacks the read permission", body = super::error::ErrorBody),
                (status = 503, description = "Flow monitoring is not enabled (no flow store configured)", body = super::error::ErrorBody),
            ),
        )]
        async fn $fleet_fn(
            _view: RequireView,
            Scoped(scope): Scoped,
            State(st): State<ApiState>,
            Query(q): Query<FlowRangeQuery>,
        ) -> ApiResult<Response> {
            fleet_flow_is_unattributed(&scope)?;
            run_flow_agg(&st, None, &q, $agg).await
        }
    };
}

flow_endpoints!(
    get_node_flow_series,
    get_flow_series,
    FlowAgg::Series,
    "/api/v1/nodes/{node_id}/flow/series",
    "/api/v1/flow/series",
    FlowPoint,
    "Traffic trend: bytes and packets per protocol per 5-minute bucket"
);
flow_endpoints!(
    get_node_flow_top_talkers,
    get_flow_top_talkers,
    FlowAgg::TopTalkers,
    "/api/v1/nodes/{node_id}/flow/top-talkers",
    "/api/v1/flow/top-talkers",
    FlowTalker,
    "Host addresses ranked by traffic"
);
flow_endpoints!(
    get_node_flow_conversations,
    get_flow_conversations,
    FlowAgg::Conversations,
    "/api/v1/nodes/{node_id}/flow/conversations",
    "/api/v1/flow/conversations",
    FlowConversation,
    "Source→destination pairs ranked by traffic, AS names resolved"
);
flow_endpoints!(
    get_node_flow_top_ports,
    get_flow_top_ports,
    FlowAgg::TopPorts,
    "/api/v1/nodes/{node_id}/flow/top-ports",
    "/api/v1/flow/top-ports",
    FlowPortAgg,
    "Destination ports ranked by traffic"
);
flow_endpoints!(
    get_node_flow_protocols,
    get_flow_protocols,
    FlowAgg::Protocols,
    "/api/v1/nodes/{node_id}/flow/protocols",
    "/api/v1/flow/protocols",
    FlowProtoAgg,
    "IP protocols ranked by traffic"
);
flow_endpoints!(
    get_node_flow_top_as,
    get_flow_top_as,
    FlowAgg::TopAs,
    "/api/v1/nodes/{node_id}/flow/top-as",
    "/api/v1/flow/top-as",
    FlowAsAgg,
    "Autonomous systems ranked by traffic, names resolved"
);

/// Define a **fleet-only** handler for one aggregation whose rows keep the exporter (ADR-282). The
/// same guard, scope refusal and body as the fleet half of [`flow_endpoints!`]; there is no per-node
/// twin. `openapi.rs` reads these invocations as it reads the paired ones.
macro_rules! fleet_flow_endpoint {
    ($fleet_fn:ident, $agg:expr, $fleet_path:tt, $row:ident, $desc:tt) => {
        #[doc = concat!("`GET ", $fleet_path, "` — fleet-wide, one row per exporter.")]
        #[utoipa::path(
            get, path = $fleet_path, tag = "flow",
            params(FlowRangeQuery),
            responses(
                (status = 200, description = $desc, body = Vec<$row>),
                (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
                (status = 403, description = "Role lacks the read permission, or the caller is limited to some folders", body = super::error::ErrorBody),
                (status = 503, description = "Flow monitoring is not enabled (no flow store configured)", body = super::error::ErrorBody),
            ),
        )]
        async fn $fleet_fn(
            _view: RequireView,
            Scoped(scope): Scoped,
            State(st): State<ApiState>,
            Query(q): Query<FlowRangeQuery>,
        ) -> ApiResult<Response> {
            // ADR-282 decision 4: refused to a scoped caller like the six fleet aggregations, even
            // though these rows carry a node id — with a reason of its own, because "no exporter
            // attribution survives" is not true here.
            fleet_flow_refusal(&scope, $agg)?;
            run_flow_agg(&st, None, &q, $agg).await
        }
    };
}

fleet_flow_endpoint!(
    get_flow_exporters,
    FlowAgg::Exporters,
    "/api/v1/flow/exporters",
    FlowExporterAgg,
    "Exporter nodes ranked by traffic, each with the start of its newest bucket in the window"
);
fleet_flow_endpoint!(
    get_flow_top_flows,
    FlowAgg::TopFlows,
    "/api/v1/flow/top-flows",
    FlowDetail,
    "Flows ranked by traffic, one row per exporter, source, destination, destination port and protocol"
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::router;
    use crate::api::tests_support::{private_state, public_state};
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    async fn get(st: ApiState, uri: &str) -> (StatusCode, serde_json::Value) {
        let resp = router(st)
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    #[tokio::test]
    async fn every_endpoint_reports_flow_monitoring_as_disabled_when_unconfigured() {
        // Default-OFF is the shipped state, so this is the answer most deployments give. It must
        // be a typed 503 the UI can distinguish from "configured, but no traffic seen".
        for uri in [
            "/api/v1/flow/series",
            "/api/v1/flow/top-talkers",
            "/api/v1/flow/conversations",
            "/api/v1/flow/top-ports",
            "/api/v1/flow/protocols",
            "/api/v1/flow/top-as",
            "/api/v1/flow/exporters",
            "/api/v1/flow/top-flows",
            "/api/v1/nodes/00000000-0000-0000-0000-000000000000/flow/series",
            "/api/v1/nodes/00000000-0000-0000-0000-000000000000/flow/top-as",
        ] {
            let (status, json) = get(public_state(), uri).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert_eq!(json["error"]["code"], "flow_unavailable", "{uri}");
        }
    }

    #[tokio::test]
    async fn reads_are_gated_before_the_flow_store_is_consulted() {
        // The guard must run first: an anonymous caller on a private deployment learns it is
        // unauthenticated, never whether this install happens to have a flow store configured.
        let (status, json) = get(private_state(), "/api/v1/flow/top-talkers").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "unauthorized");
    }

    #[test]
    fn the_window_defaults_to_the_trailing_hour_and_clamps_the_limit() {
        let q = FlowRangeQuery {
            from: None,
            to: Some(1_000_000),
            limit: Some(99_999),
            proto: None,
            port: None,
            peer: None,
            asn: None,
            dir: None,
        };
        let fq = flow_query_params(None, &q).expect("no filters to reject");
        assert_eq!(fq.to_unix_ms, 1_000_000_000);
        assert_eq!(fq.from_unix_ms, (1_000_000 - DEFAULT_RANGE_SECS) * 1000);
        assert_eq!(fq.limit, 1000, "an unbounded top-N would be a DoS vector");
        assert_eq!(fq.node_id, None);
    }

    /// A `FlowRangeQuery` with only the drill-down fields set — the rest defaulted.
    fn filters(
        proto: Option<&str>,
        port: Option<&str>,
        peer: Option<&str>,
        asn: Option<&str>,
    ) -> FlowRangeQuery {
        FlowRangeQuery {
            from: None,
            to: None,
            limit: None,
            proto: proto.map(str::to_owned),
            port: port.map(str::to_owned),
            peer: peer.map(str::to_owned),
            asn: asn.map(str::to_owned),
            dir: None,
        }
    }

    #[test]
    fn unparseable_filters_are_refused_rather_than_reaching_the_store() {
        // security.md: strong types at the edge — a junk value must not become a SQL predicate.
        //
        // ⚠️ This test used to assert the junk was **dropped**, and that was the bug: dropping it
        // returned the *unfiltered* top-N, so `port=not-a-port` answered a question nobody asked and
        // presented it as the answer. ADR-053 Inc.8 makes it a 400, which is the rule every other
        // filtered endpoint already follows.
        for (label, q) in [
            (
                "proto",
                filters(Some("'; DROP TABLE flows--"), None, None, None),
            ),
            ("port", filters(None, Some("not-a-port"), None, None)),
            ("peer", filters(None, None, Some("not-an-ip"), None)),
            ("asn", filters(None, None, None, Some("AS15169"))),
        ] {
            let err = flow_query_params(None, &q)
                .expect_err(&format!("`{label}` must refuse a value it cannot parse"));
            assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{label}");
        }
    }

    #[test]
    fn a_drill_down_takes_a_set_and_an_absent_one_narrows_nothing() {
        let fq = flow_query_params(None, &filters(Some("6,17"), Some("80, 443"), None, None))
            .expect("a well-formed set");
        assert_eq!(fq.proto, vec![6, 17]);
        assert_eq!(
            fq.dst_port,
            vec![80, 443],
            "surrounding space is not a value"
        );
        assert!(fq.peer.is_empty(), "an absent filter is the empty set");
        assert!(fq.asn.is_empty());

        // `port=` is "no filter", not "the empty-string port".
        let blank = flow_query_params(None, &filters(None, Some(""), None, None)).expect("blank");
        assert!(blank.dst_port.is_empty());
    }

    #[test]
    fn a_set_is_capped_because_each_value_widens_a_clickhouse_scan() {
        let too_many = (1..=FLOW_FILTER_MAX + 1)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let err = flow_query_params(None, &filters(None, Some(&too_many), None, None))
            .expect_err("past the cap");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        // Exactly at the cap is fine — an off-by-one here silently costs the operator a value.
        let at_cap = (1..=FLOW_FILTER_MAX)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            flow_query_params(None, &filters(None, Some(&at_cap), None, None))
                .expect("at the cap")
                .dst_port
                .len(),
            FLOW_FILTER_MAX
        );
    }

    #[test]
    fn the_as_direction_defaults_to_destination() {
        let with_dir = |dir: Option<&str>| FlowRangeQuery {
            from: None,
            to: None,
            limit: None,
            proto: None,
            port: None,
            peer: None,
            asn: None,
            dir: dir.map(str::to_owned),
        };
        assert!(matches!(
            flow_as_dir(&with_dir(Some("src"))),
            crate::passive::flowstore::AsDir::Src
        ));
        assert!(matches!(
            flow_as_dir(&with_dir(Some("bogus"))),
            crate::passive::flowstore::AsDir::Dst
        ));
        assert!(matches!(
            flow_as_dir(&with_dir(None)),
            crate::passive::flowstore::AsDir::Dst
        ));
    }

    /// A private deployment with an in-memory flow store holding two exporters' rows.
    async fn state_with_two_exporters() -> (ApiState, Uuid, Uuid) {
        use crate::passive::flowstore::{FlowRow, FlowStore, InMemoryFlowStore};
        let (a, b) = (Uuid::from_u128(11), Uuid::from_u128(12));
        let mk = |node: Uuid, src: &str, port: u16, bytes: u64, ts: i64| FlowRow {
            node_id: node,
            ts_unix_ms: ts,
            exporter_ip: "192.0.2.1".parse().unwrap(),
            if_index: 2,
            src_ip: src.parse().unwrap(),
            dst_ip: "198.51.100.7".parse().unwrap(),
            src_port: 40000,
            dst_port: port,
            proto: 6,
            tos: 0,
            src_as: 0,
            dst_as: 0,
            bytes,
            packets: bytes / 100,
            flows: 1,
        };
        let store = InMemoryFlowStore::default();
        store
            .insert_batch(&[
                mk(a, "10.0.0.2", 443, 5000, 10_000),
                mk(b, "10.0.0.2", 443, 700, 20_000),
                mk(b, "10.0.0.9", 22, 300, 30_000),
            ])
            .await
            .unwrap();
        let mut st = private_state();
        st.flows = Some(std::sync::Arc::new(store));
        (st, a, b)
    }

    #[tokio::test]
    async fn the_exporters_endpoint_answers_one_row_per_exporter() {
        use crate::api::tests_support::{send, token};
        let (st, a, b) = state_with_two_exporters().await;
        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, json) = send(
            &st,
            "GET",
            "/api/v1/flow/exporters?from=0&to=100",
            &viewer,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{json}");
        let rows = json.as_array().expect("a bare array");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["node_id"], a.to_string());
        assert_eq!(rows[0]["bytes"], 5000);
        assert_eq!(rows[1]["node_id"], b.to_string());
        assert_eq!(rows[1]["bytes"], 1000);
        assert_eq!(rows[1]["last_seen_unix_ms"], 30_000);
    }

    #[tokio::test]
    async fn the_top_flows_endpoint_keeps_the_exporter_and_takes_the_drill_downs() {
        use crate::api::tests_support::{send, token};
        let (st, a, b) = state_with_two_exporters().await;
        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, json) = send(
            &st,
            "GET",
            "/api/v1/flow/top-flows?from=0&to=100&port=443",
            &viewer,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{json}");
        let rows = json.as_array().expect("a bare array");
        // One flow, two exporters: two rows, and the port filter removed the ssh one.
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0]["node_id"].as_str(), rows[0]["dst_port"].as_u64()),
            (Some(a.to_string().as_str()), Some(443))
        );
        assert_eq!(rows[1]["node_id"], b.to_string());
        assert_eq!(rows[1]["src"], "10.0.0.2");
        assert_eq!(rows[1]["proto"], 6);
    }

    #[tokio::test]
    async fn a_caller_limited_to_some_folders_is_refused_the_per_exporter_lists() {
        use crate::api::tests_support::{scoped_token, send};
        let (st, _, _) = state_with_two_exporters().await;
        let scoped = scoped_token(&st, &[Uuid::new_v4()]);
        for uri in ["/api/v1/flow/exporters", "/api/v1/flow/top-flows"] {
            let (status, json) = send(&st, "GET", uri, &scoped, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
            // The reason must be true for a list that does carry the exporter.
            let msg = json["error"]["message"].as_str().unwrap_or_default();
            assert!(msg.contains("per-exporter"), "{uri}: {msg}");
            assert!(!msg.contains("no exporter attribution"), "{uri}: {msg}");
        }
    }

    #[test]
    fn the_two_per_exporter_kinds_parse() {
        assert!(matches!(
            FlowAgg::parse("exporters"),
            Ok(FlowAgg::Exporters)
        ));
        assert!(matches!(FlowAgg::parse("top-flows"), Ok(FlowAgg::TopFlows)));
        assert!(FlowAgg::parse("exporter").is_err());
    }

    #[test]
    fn the_fleet_label_distinguishes_the_two_scopes_in_logs() {
        assert_eq!(FlowAgg::TopAs.label(false), "top-as");
        assert_eq!(FlowAgg::TopAs.label(true), "fleet top-as");
    }
}
