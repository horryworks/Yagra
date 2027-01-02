// SPDX-License-Identifier: AGPL-3.0-only
//! MCP server (ADR-028, Phase 4 inward-facing AI tool surface).
//!
//! Exposes yagra-core's **read** seams to an MCP client (Claude Code/Desktop, an oncall operator's
//! AI client, or later the internal RCA agent of ADR-029) over **Streamable HTTP**. The transport is
//! an [`rmcp`] `StreamableHttpService` mounted into the existing axum `serve()` at `/mcp`. **On by
//! default since ADR-028 Increment 3** — `YAGRA_ENABLE_MCP=false`
//! ([`crate::config::Config::enable_mcp`]) unmounts the route, and a request then 404s. What makes
//! defaulting it on safe is the paragraph below, not the flag: `/mcp` opens no new authentication
//! edge, it shares the API port and the bearer gate the REST surface on it already has.
//!
//! **Auth** is enforced in [`mcp_auth_mw`] before any tool runs: a valid bearer token (an API token,
//! [`yagra_auth::apitokens`], or a session token, [`yagra_auth::auth`]) with `View`. MCP is **always
//! authenticated even under `public_dashboard`** — an AI surface must never be anonymous.
//!
//! **Group-scoped principals are admitted** (WS-F, closed). They were refused here until every tool
//! filtered, because admitting one would have handed it the whole fleet — the refusal *was* the
//! enforcement. Each tool now resolves the caller's scope from the identity below
//! ([`tools::YagraMcp::scope_for`]) and applies the same rule its REST counterpart does. Note what
//! that trade means: a tool that forgets to ask now fails **open**, where before it could not,
//! which is why `tools/guards.rs` pins "every tool takes a `RequestContext`" with a test — taking one is
//! the only way a tool body can reach the caller at all.
//!
//! The authenticated principal is propagated to tool bodies as an [`McpIdentity`] in the request
//! extensions (WS-D): rmcp forwards the HTTP request `Parts` into each tool's `RequestContext`, so a
//! **write** tool reads it back and enforces its own [`Permission`]
//! (`open_maintenance`→`ManageMaintenance`, `poll_now`→`ManageConfig`) and records an audit entry. So
//! a Viewer token is read-only; an Operator/Admin token can also act. There are still **no
//! device-configuration tools** (monitoring lane, ADR-015/029), and no credential/secret is ever
//! placed in a tool result (ADR-018; enforced structurally in [`dto`] + its canary test).

// What `get_node_config` does to a configuration before a client sees it (ADR-210 stage 10), and
// since ADR-222 Inc.12 what the save report's comparison goes through before it is stored.
pub(crate) mod config_text;
mod dto;
pub(crate) mod folded;
// Test-only, like `api/route_table.rs`: the one accessor every source-text check reads the tool
// surface through, so the ADR-086 split cannot leave a reader pointed at a fraction of it.
#[cfg(test)]
pub(crate) mod tool_source;
// `pub(crate)` since ADR-028 WS-G: the RCA agent calls the tool bodies in-process, which is the
// reuse `tools/mod.rs`'s doc has promised since Increment 1. It reaches `*_in(params, &NodeScope)`
// and `YagraMcp::tool_router()`, never `ToolRouter::call` — rmcp's `RequestContext` needs a `Peer`
// whose constructor is crate-private, so there is no way to fabricate a session and no reason to.
pub(crate) mod tools;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{Implementation, ProtocolVersion, ServerCapabilities, ServerInfo};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::{tool_handler, ServerHandler};
use tokio_util::sync::CancellationToken;
use yagra_common::{Permission, Principal, TokenSurface};

use crate::api::ApiState;

/// Instructions shown to the MCP client at `initialize` — sets expectations for the model.
///
/// ⚠️ **Published verbatim to every client**, so a tool named here that does not exist is a wrong
/// specification shipped with confidence. `every_tool_named_in_the_instructions_exists` pins the
/// names; nothing pins the prose around them, so keep the claims narrow.
const INSTRUCTIONS: &str = "Yagra network-monitoring MCP. Read tools query live node status, alerts, \
    metrics (per node and per interface), fleet rankings, topology, CDP/LLDP adjacency, traffic \
    flows, and passive events (syslog/traps/webhooks), and run on-demand Troubleshoot analyses \
    (anomaly/correlation/capacity/flap). Two write tools act on the monitoring system — \
    open a maintenance window (open_maintenance) or trigger an immediate poll (poll_now); each \
    needs an authorized token and is audited. Yagra records no acknowledgement and no mute: a \
    maintenance window is the one way to silence alerts. There are still no \
    tools that configure or change network devices, or change Yagra's own configuration. Start with \
    get_fleet_summary, then drill in with list_nodes / get_node_status / get_active_alerts / \
    query_metrics / search_events. Metric names differ per device, so call list_node_metrics before \
    query_metrics rather than guessing one: it says which metrics a node has, whether each is \
    flowing, and how each must be read. To find what is worst across the fleet use top_metrics \
    (nodes) or \
    top_interfaces (interfaces); for one link's history — throughput, errors, and optical light \
    level — use get_interface_series; for what a node is \
    cabled to use get_neighbors; for which IP addresses each port carries (every one, secondaries \
    included) read the interfaces in get_node_status; for where things are filed use \
    list_node_groups. Before concluding \
    a fleet is healthy, check list_suppressions — a silenced fleet looks quiet. For how alerting has \
    behaved over time use alert_trends, and to find what diagnostics have turned up across runs use \
    search_analysis_findings. Use run_analysis for deeper diagnosis (poll a long run with \
    get_analysis_findings), and run_rca to have a configured LLM explain one incident. Before \
    trusting any of the above, check get_system_health — if a poller is offline or a store is \
    unreachable, missing data means missing collection rather than a healthy quiet, and its \
    monitoring_gaps section names the windows where that was true. get_audit says who changed \
    what. A device's backed-up configuration, with secrets blanked, is get_node_config, and \
    search_node_configs finds the devices whose configuration holds some words; both answer with \
    text only where an Admin has switched that on. list_config_violations names the devices that \
    break a saved check over those configurations. To see how Yagra itself is set up — thresholds, event_rules, config_rules, \
    notification_channels, routing_rules, notification_default_route, delivery_hours, profiles, \
    node_collection, forward_destinations, \
    report_definitions and the deployment settings — use get_config; its `kind` argument selects \
    one, and each kind demands the permission the WebUI demands for the same screen. Node ids are \
    UUIDs; timestamps are RFC 3339 or Unix seconds per tool.";

/// The MCP server handler: holds the shared read state and the macro-generated tool router. Cheap to
/// clone (the state is all `Arc`s); a fresh instance is created per session by the transport factory.
#[derive(Clone)]
pub struct YagraMcp {
    /// Shared read seams (inventory, metrics, alerts, flows, …). The tools in [`tools`] wrap these.
    state: ApiState,
    /// Tool dispatch table generated by `#[tool_router]` (see [`tools`]).
    tool_router: ToolRouter<YagraMcp>,
}

/// The authenticated MCP caller, propagated to tool bodies (WS-D). `mcp_auth_mw` inserts this into
/// the HTTP request extensions after authentication; rmcp forwards the request `Parts` into each
/// tool's `RequestContext`, so a write tool reads it back to enforce a [`Permission`] and to attribute
/// its audit entry. `Clone` is required for storage in `http::Extensions`.
#[derive(Debug, Clone)]
pub(crate) struct McpIdentity {
    /// The resolved principal (role + scope) — write tools check `principal.can(perm)`.
    pub principal: Principal,
    /// A human-facing actor label for audit attribution: a session's username, or an API token's
    /// `owner (token:name)`. Never a secret (not the raw token).
    pub actor: String,
}

// `router = self.tool_router` dispatches through the router built once in `YagraMcp::new` (the
// default would rebuild it on every call).
#[tool_handler(router = self.tool_router)]
impl ServerHandler for YagraMcp {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::from_build_env())
            .with_protocol_version(ProtocolVersion::LATEST)
            .with_instructions(INSTRUCTIONS.to_owned())
    }
}

/// Build the auth-gated MCP sub-router. `serve()` nests it at `/mcp`; every request first passes
/// [`mcp_auth_mw`], then the `StreamableHttpService` handles the MCP protocol (POST messages, GET SSE,
/// DELETE session end). The `cancel` token (a child of the server shutdown token) lets in-flight MCP
/// sessions drain on shutdown (ADR-017).
pub fn build_router(state: ApiState, cancel: CancellationToken) -> axum::Router {
    let factory_state = state.clone();
    // rmcp's StreamableHttpService ships DNS-rebinding protection that rejects any `Host` header not
    // in `allowed_hosts` (default `localhost`/`127.0.0.1`/`::1`) with 403. Yagra is reached at an
    // operator-chosen host (a LAN IP, a hostname behind a proxy), so the default would 403 every real
    // client. We rely on our own **mandatory Bearer auth** (`mcp_auth_mw`, which runs *before* this
    // service) as the actual gate — a DNS-rebinding attacker's browser can't supply a valid token, so
    // it's stopped at 401 regardless of Host. Default: disable the allowlist (accept any Host).
    // Operators who still want Host pinning set `YAGRA_MCP_ALLOWED_HOSTS` (comma-separated).
    let hosts = mcp_allowed_hosts();
    let config = StreamableHttpServerConfig::default().with_cancellation_token(cancel);
    let config = if hosts.is_empty() {
        config.disable_allowed_hosts()
    } else {
        config.with_allowed_hosts(hosts)
    };
    let service = StreamableHttpService::new(
        move || Ok(YagraMcp::new(factory_state.clone())),
        LocalSessionManager::default().into(),
        config,
    );
    axum::Router::new()
        .fallback_service(service)
        .layer(axum::middleware::from_fn_with_state(state, mcp_auth_mw))
}

/// Operator-configured `Host`-header allowlist for the MCP endpoint (`YAGRA_MCP_ALLOWED_HOSTS`,
/// comma-separated, e.g. `yagra.example.com,192.0.2.10:8080`). Empty/unset ⇒ the allowlist is
/// disabled and any Host is accepted (Bearer auth remains the gate — see `build_router`).
fn mcp_allowed_hosts() -> Vec<String> {
    yagra_common::env::list("YAGRA_MCP_ALLOWED_HOSTS")
}

/// Authenticate every `/mcp` request before the MCP protocol handler runs. A denial short-circuits
/// with the standard error envelope; on success the resolved [`McpIdentity`] is inserted into the
/// request extensions so tool bodies can read it (WS-D — rmcp forwards the request `Parts` into each
/// tool's `RequestContext`). The scope gate stays in [`authenticate`]; per-tool `Permission` checks
/// live in the write tools themselves.
async fn mcp_auth_mw(State(st): State<ApiState>, mut req: Request, next: Next) -> Response {
    let token = crate::api::bearer(req.headers()).map(str::to_owned);
    match authenticate(&st, token.as_deref()).await {
        Ok(identity) => {
            req.extensions_mut().insert(identity);
            next.run(req).await
        }
        Err(resp) => {
            metrics::counter!("yagra_mcp_auth_failures_total").increment(1);
            *resp
        }
    }
}

/// Resolve a bearer token to an [`McpIdentity`] permitted to use MCP, or an error `Response`. The
/// error is boxed for the reason `api/error.rs` states: an axum `Response` is large enough that
/// `clippy::result_large_err` refuses it as a bare `Err` variant. Routes
/// by token shape: a `yat_` API token → [`yagra_auth::apitokens::ApiTokenStore::verify`]; otherwise a
/// session token → [`yagra_auth::auth::SessionStore::authorize`]. Requires `View` and (Increment 1) global
/// scope.
async fn authenticate(st: &ApiState, token: Option<&str>) -> Result<McpIdentity, Box<Response>> {
    let Some(token) = token else {
        return Err(unauthorized("a valid bearer token is required"));
    };
    // The actor label is derived from the same resolution that authenticates, not from a second
    // lookup: a PAT used to be audited as the constant `mcp-token`, which named the surface rather
    // than anyone answerable for the call.
    let resolved = if yagra_auth::apitokens::is_api_token_shape(token) {
        // API tokens are backed by PostgreSQL (live mode only). Naming the surface is what keeps a
        // token minted for REST automation out of here, and vice versa.
        match st.admin.as_ref() {
            Some(admin) => admin
                .api_tokens
                .verify(token, TokenSurface::Mcp)
                .await
                .map(|auth| (auth.principal.clone(), auth.audit_actor())),
            None => None,
        }
    } else {
        st.sessions
            .authorize(Some(token), Permission::View)
            .ok()
            .map(|session| (session.principal, session.username))
    };
    let Some((principal, actor)) = resolved else {
        return Err(unauthorized("invalid or expired token"));
    };
    if !principal.can(Permission::View) {
        return Err(forbidden("this token lacks view permission"));
    }
    // A group-scoped principal is admitted (ADR-028 WS-F). This used to be refused here, because
    // the tools returned unfiltered data and admitting one would have handed it the fleet — the
    // refusal was the whole enforcement. Every tool now resolves the caller's scope from this
    // identity (`tools/mod.rs::scope_for`) and filters, so the gate that replaced it is per tool.
    //
    // ⚠️ Which means a tool that forgets to ask fails **open** now, where it could not before.
    // `mcp/tools/guards.rs` has a test asserting every `#[tool]` takes a `RequestContext`, since taking
    // one is the only way a body can reach the scope at all.
    Ok(McpIdentity { principal, actor })
}

fn unauthorized(message: &str) -> Box<Response> {
    Box::new(crate::api::error_response(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        message.to_owned(),
    ))
}

fn forbidden(message: &str) -> Box<Response> {
    Box::new(crate::api::error_response(
        StatusCode::FORBIDDEN,
        "forbidden",
        message.to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **Every tool [`INSTRUCTIONS`] names actually exists.**
    ///
    /// That string is handed to every client at `initialize` and read as the specification of this
    /// surface, but it is prose: sixteen tool names were hard-coded in it with nothing pinning them
    /// to the `tools/` surface, so a rename or a removal would have shipped a wrong instruction to every AI
    /// client with no test failing. A model told to "use get_neighbors" for a tool that no longer
    /// exists does not fall back gracefully — it calls it, fails, and reasons from the failure.
    ///
    /// **One direction only.** The instructions are guidance, not a catalogue, so a tool that goes
    /// unmentioned is fine; a mentioned tool that does not exist is not.
    #[test]
    fn every_tool_named_in_the_instructions_exists() {
        // The same parser the route ledger uses, so there is one definition of "a declared tool".
        let declared = crate::api::route_table::declared_mcp_tools();
        assert!(
            declared.len() >= 34,
            "only found {} tool declarations; the parser drifted",
            declared.len()
        );
        // Tool names are the only lowercase_with_underscore words in the prose, which makes them
        // findable without a second list to keep in step. Since ADR-042 I3a a folded tool's
        // argument vocabulary — `monitoring_gaps`, `poller_nodes` — is published the same way and
        // is just as real, so those count as valid names too. What must not appear is a word that
        // *looks* like part of this surface and names nothing on it.
        let sections: Vec<&str> = crate::mcp::folded::FOLDED_READS
            .iter()
            .map(|f| f.arg)
            .collect();
        let named: Vec<&str> = INSTRUCTIONS
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| w.contains('_') && w.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .collect();
        assert!(
            named.len() >= 20,
            "only found {} tool-shaped words in the instructions; the parser drifted",
            named.len()
        );
        let missing: Vec<&&str> = named
            .iter()
            .filter(|w| !declared.contains(**w) && !sections.contains(*w))
            .collect();
        assert!(
            missing.is_empty(),
            "the MCP instructions name tools or sections that do not exist, and that text is \
             published verbatim to every client: {missing:?}"
        );
    }
    use std::sync::Arc;
    use yagra_auth::auth::{LoginThrottle, SessionStore};
    use yagra_common::{Principal, Role, Scope};

    /// A minimal state whose only wired pieces are the session store (for token auth) and the flag.
    /// `admin` is `None`, so PAT auth is unavailable — session tokens are the auth path under test.
    fn state_with_sessions(sessions: Arc<SessionStore>) -> ApiState {
        use crate::tsdb::sink::InMemorySink;
        use crate::tsdb::store::MetricStore;
        let store: Arc<dyn MetricStore> = Arc::new(InMemorySink::default());
        ApiState {
            store,
            logs: None,
            flows: None,
            ipasn: crate::passive::ipasn::empty_handle(),
            host_sample: Arc::new(std::sync::Mutex::new(None)),
            nodes: Arc::new(yagra_base::repo::StaticNodeList::demo()),
            alerts: Arc::new(crate::alerts::new_manager()),
            admin: None,
            sessions,
            login_throttle: Arc::new(LoginThrottle::new()),
            history: None,
            event_engine: None,
            public_access: crate::api::public_access::handle(
                crate::api::public_access::PublicAccess::closed(),
            ),
            is_leader: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            ldap: None,
            oidc: None,
            oidc_flight: Arc::new(yagra_auth::oidc::OidcFlight::new()),
            enable_mcp: true,
            rca: None,
            webtls: None,
            bus_tls: None,
            upgrade: None,
            upgrade_bus: None,
            metrics: None,
            started: std::time::SystemTime::now(),
            poller_logs: None,
            device_reads: None,
        }
    }

    #[tokio::test]
    async fn missing_token_is_unauthorized() {
        let st = state_with_sessions(Arc::new(SessionStore::new()));
        let resp = authenticate(&st, None).await.unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn invalid_token_is_unauthorized() {
        let st = state_with_sessions(Arc::new(SessionStore::new()));
        let resp = authenticate(&st, Some("not-a-real-token"))
            .await
            .unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn global_scope_viewer_session_is_accepted() {
        let sessions = Arc::new(SessionStore::new());
        let token = sessions.issue(
            uuid::Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        let st = state_with_sessions(sessions);
        let identity = authenticate(&st, Some(&token)).await.expect("accepted");
        assert_eq!(identity.principal.role, Role::Viewer);
        assert_eq!(
            identity.actor, "viewer1",
            "a session is audited by its username"
        );
    }

    #[test]
    fn write_tool_permission_gate_intent() {
        use yagra_common::Permission;
        // A Viewer (the recommended MCP token role) can read but not act.
        let viewer = Principal::new(Role::Viewer, Scope::All);
        assert!(viewer.can(Permission::View));
        assert!(
            !viewer.can(Permission::AckAlerts),
            "viewer cannot run_analysis"
        );
        assert!(
            !viewer.can(Permission::ManageMaintenance),
            "viewer cannot open_maintenance"
        );
        assert!(
            !viewer.can(Permission::ManageConfig),
            "viewer cannot poll_now"
        );
        // An Admin can drive every write tool.
        let admin = Principal::new(Role::Admin, Scope::All);
        assert!(admin.can(Permission::AckAlerts));
        assert!(admin.can(Permission::ManageMaintenance));
        assert!(admin.can(Permission::ManageConfig));
    }

    #[tokio::test]
    async fn a_group_scoped_token_is_admitted_and_keeps_its_scope() {
        // The inverse of what this asserted until WS-F closed. The scope must arrive at the tools
        // *intact*: this gate is no longer the enforcement, so silently widening it here — or
        // dropping it — would hand a scoped token the fleet with every tool believing it had asked.
        let sessions = Arc::new(SessionStore::new());
        let scope = Scope::groups(["3f1b4c9e-0000-4000-8000-000000000001"]);
        let token = sessions.issue(
            uuid::Uuid::new_v4(),
            Principal::new(Role::Operator, scope.clone()),
            "op1",
        );
        let st = state_with_sessions(sessions);
        let identity = authenticate(&st, Some(&token)).await.expect("admitted");
        assert_eq!(identity.principal.scope, scope);
    }
}
