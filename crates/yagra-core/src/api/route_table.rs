// SPDX-License-Identifier: AGPL-3.0-only
//! The northbound API's method/path inventory, pinned by a test.
//!
//! `api.rs` was one 13.7k-line file whose `router()` was a single 393-line expression registering
//! every endpoint. Splitting that per domain means moving route registrations between files, and a
//! dropped `.route(...)` line would not fail to compile — the endpoint would simply 404 at runtime,
//! most likely noticed by a user rather than by CI.
//!
//! So the inventory is recorded here and checked three ways:
//!  1. every pair below is actually served by [`super::router`] (nothing was lost in a move),
//!  2. no pair is listed twice (a domain module was not merged in twice under a different path), and
//!  3. every pair is **described by the OpenAPI document** (ADR-035), which is what the WebUI's
//!     types and client are generated from — an endpoint missing from the document is invisible to
//!     TypeScript exactly as an endpoint missing from the router is invisible at runtime.
//!
//! Check 3 is why this ledger survived the move to generated contracts rather than being replaced
//! by it. `utoipa-axum` would have paired the route and its `#[utoipa::path]` in one call, but it is
//! built against axum 0.8; with plain utoipa the two declarations sit in the same file and nothing
//! in the language ties them together. This does.
//!
//! **This list is not a wish list — it is a ledger.** Adding an endpoint means adding its line
//! here in the same commit; deleting one means deleting its line, deliberately.
//!
//! ## The third column: what each route does about RBAC group scope (ADR-014)
//!
//! Scope filtering is the kind of thing that is applied to the twenty endpoints someone thought of
//! and silently missing from the twenty-first — and a miss fails **open**, returning the whole
//! fleet with no error anywhere. So it is not left to memory: every route carries a [`Scoping`]
//! rule, and the tests below check the handler's signature actually matches what its line claims.
//!
//! Adding the column was itself the mechanism. Widening the tuple made every line fail to compile
//! at once, which forced one deliberate pass over the whole surface with a human deciding each
//! entry, rather than a sweep that stops when the obvious ones are done. From here on a new
//! endpoint cannot be added without answering the question, because its ledger line does not
//! compile without a rule.
//!
//! ## The fourth column: can the MCP surface answer this? (ADR-042)
//!
//! Same shape, same reason, one increment later. The MCP tool surface started as a read-only
//! subset and `api-conventions.md` step 6 said "*if* AI clients should see it" for a year, so every
//! feature since was free to skip it. Each omission was individually reasonable; the sum was 110
//! GETs against 17 tools, with the missing ones including per-interface history, fleet-wide
//! rankings, CDP/LLDP adjacency, and listing the maintenance windows the MCP surface can itself
//! create.
//!
//! So the rule is now **read parity** — every read the WebUI can reach, `/mcp` can reach — and it
//! is recorded per route rather than remembered. [`Mcp::Pending`] is the honest landing place for a
//! gap and is ratcheted downward by `the_mcp_gap_only_moves_deliberately`.
//!
//! **Writes are out of scope by decision** (ADR-042 decision 6): MCP stays read-only, the write
//! surface is frozen at two tools (ADR-233 removed a third), and [`NO_MCP_WRITE`] is the one shared exemption.
//!
//! One caveat worth stating precisely, because someone will test it with `cargo check` and conclude
//! the mechanism is broken: this module is `#[cfg(test)]`, so "cannot be added without deciding"
//! binds under `cargo test` — which is what CI runs — not under `cargo build`. That has always been
//! true of the third column too.

/// What a route does about the caller's group scope.
///
/// [`Self::Global`] and [`Self::Pending`] both carry a **reason string**, and it is required to be
/// non-empty. That is the whole defence against the lazy path: without it, `Global` would be the
/// variant that always compiles, and an unscoped node-returning endpoint would sail through review
/// looking considered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scoping {
    /// Addresses one node — or one stored row that names a node or a folder group as its target
    /// (a maintenance window). Takes `VisibleNode` (a `:node_id` path param) or checks the
    /// id it was handed against the caller's scope.
    ///
    /// Out of scope answers `404`, never `403` — see `extract::VisibleNode`.
    NodeScoped,
    /// The scope becomes a **predicate in the store query**, so the answer is already narrow when it
    /// arrives: `group_id = ANY(…)` against `nodes` for the SQL lists, or the caller's resolved
    /// node-id set for a store that has never heard of groups (`/events/stats`, both backends).
    GroupFiltered,
    /// Ranked, aggregated or streamed by something that does not know about groups (the alert
    /// engine, VictoriaMetrics, ClickHouse, VictoriaLogs), so the filter runs after the answer.
    PostFiltered,
    /// Refuses a group-scoped caller outright, because it cannot yet honour one. The same
    /// fail-closed shape `POST /api/v1/api-tokens` and `/mcp` already use, and for the same reason:
    /// a number that quietly covers the whole fleet is worse than a refusal.
    Refused(&'static str),
    /// ⚠️ **Not scoped yet** — the reason names what is missing. This exists so the gap lives in the
    /// ledger, where a reviewer sees it, instead of in a plan file nobody reads. The count is
    /// ratcheted by a test: it may go down, never up.
    ///
    /// **Currently unconstructed, and that is the goal state, not dead code.** Every route now has a
    /// real rule; this variant is the declared landing place for the next one that does not, so that
    /// adding an unscoped endpoint is a visible ledger entry with a written reason rather than a
    /// silently missing filter. Deleting it would remove the only honest way to record a gap and
    /// leave `Global` — which means "deliberately unscoped" — as the path of least resistance.
    #[allow(dead_code)]
    Pending(&'static str),
    /// Deliberately unscoped, with the reason recorded. Infrastructure, deployment-wide config,
    /// admin-only administration, or a resource with no node attribution at all.
    Global(&'static str),
}

// `Pending` is deliberately absent from this list while no route needs it — see its doc comment.
use Scoping::{Global, GroupFiltered, NodeScoped, PostFiltered, Refused};

/// Whether the MCP surface can answer the question this route answers (ADR-042).
///
/// The rule is **read parity**: every read reachable from the WebUI is reachable from `/mcp`. It
/// exists because the opposite was the default — `api-conventions.md` step 6 read "*if* AI clients
/// should see it" for a year, so each feature was free to skip MCP, and the surface drifted from "a
/// subset" into "whatever happened to get wired". Individually every omission was reasonable. The
/// sum was not: 110 GETs against 17 tools.
///
/// Every variant but [`Self::Tool`] carries a **non-empty reason**, for exactly the purpose
/// [`Scoping::Global`]'s does — without it the exemption is the variant that always compiles, and a
/// GET-only capability sails through review looking considered.
///
/// **Writes are out of scope by decision, not by backlog** (ADR-042 decision 6). MCP stays
/// read-only; the write surface is frozen at two ADR-028 WS-E tools (ADR-233 removed `ack_alert`). A new
/// `PUT`/`POST`/`DELETE` takes [`NO_MCP_WRITE`] and moves on — its `GET` counterpart does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mcp {
    /// An `#[tool]` under `mcp/tools/` answers this. The string is the **tool name**, which rmcp
    /// derives from the `async fn` name (no `name =` override exists today);
    /// `every_named_mcp_tool_exists` checks it against that source.
    ///
    /// **One tool may answer several routes.** The six `/flow/*` aggregations are one `top_flows`;
    /// `/nodes/:node_id/interfaces` is part of `get_node_status`. That is what parity means here —
    /// the same questions can be answered, not a 1:1 route map. A tool per endpoint would be ~60
    /// tools, and a model picks worse from a list that long.
    ///
    /// ⚠️ **What this variant does NOT assert: that the tool gives the same answer.** It is checked
    /// against the tool's existence and (for a folded read) its permission and response schema —
    /// never against the value. ADR-042 I4 found both failures behind a green column: a folded DTO
    /// that had dropped every field except identity, and `query_metrics` returning one arbitrary
    /// series out of sixteen as if it were the node's. Both were found by asking a live deployment
    /// the same question twice, which is the only thing that finds them.
    Tool(&'static str),
    /// Deliberately **no** tool, with the reason recorded: session plumbing, the contract document,
    /// the probes, machine-to-machine ingest, the caller's own UI layout, secret material, or a
    /// rendering of what other tools already answer.
    ///
    /// A reason that names its replacement (\"tools X and Y compose this\") is falsifiable and
    /// therefore worth more than one that asserts irrelevance.
    Exempt(&'static str),
    /// ⚠️ **A gap** — the reason names what is missing and which ADR-042 increment is expected to
    /// close it. Ratcheted by `the_mcp_gap_only_moves_deliberately`: the count may go down, never
    /// up.
    ///
    /// Unlike [`Scoping::Pending`], which is unconstructed because scoping is finished, this one
    /// starts high on purpose. The gap was always there; the column is what makes it visible.
    Pending(&'static str),
}

use Mcp::{Exempt, Pending, Tool};

/// Reasons reused across many admin-only configuration routes, so the ledger stays readable and the
/// same justification is not re-worded twenty times.
const ADMIN_CFG: Scoping = Global("admin-only configuration; an Admin is unscoped by construction");
const INFRA: Scoping = Global("infrastructure, not monitored-node data");
const DEPLOY_WIDE: Scoping = Global("deployment-wide, identical for every caller");
const ACCOUNT: Scoping = Global("account/session identity, not node data");
/// A **report** artefact. Refused to a group-scoped caller rather than filtered, because a saved run
/// is rendered output over fleet-wide sections and retains no node attribution to filter by — see
/// `api/reports.rs::reports_are_fleet_wide`.
const REPORT: Scoping = Refused(
    "a rendered report has no per-node attribution left to filter, so a scoped caller is refused \
     rather than shown the fleet or told there are no reports",
);
/// A number that was **already summed** before this endpoint saw it — the fleet state timeline
/// (snapshotted as `(ts, state, count)`) and fleet throughput (`sum()` inside VictoriaMetrics).
/// Neither retains a node id, so there is nothing to filter and nothing to join; narrowing them
/// means changing how they are *recorded*, which is a feature rather than a filter.
const PRE_AGGREGATED: Scoping = Refused(
    "the value arrives already summed with no per-node attribution, so it can be served whole or \
     not at all; a group-scoped caller gets the refusal rather than the fleet's numbers",
);

/// The **Meraki device list**. A read, and refused to a group-scoped caller all the same (ADR-164) —
/// see `api/meraki.rs::meraki_devices_are_deployment_wide`. The other Meraki reads are
/// `MERAKI_CONFIG_READ`: an organization's name and cadence are configuration, but this one is
/// inventory.
const MERAKI_DEVICES: Scoping = Refused(
    "the list names every device in a Meraki organization with its address, and an unimported \
     device is in no folder to be inside or outside of, so there is nothing to narrow it by",
);

/// A **subnet-overlap decision** (ADR-187): an exclusion rule or "this overlap is deliberate".
/// Both apply to every site, and a scoped caller sees only part of an overlap, so its decision
/// would silence the rest for sites it cannot see.
const OVERLAP_WRITE: Scoping = Refused(
    "subnet-overlap rules and acknowledgements apply to every site; a scoped caller sees only part \
     of an overlap and is refused",
);

/// A **missing-prefix mark** (ADR-170 Inc.4): "this site's gap is intentional". Refused to a
/// scoped caller for the overlap screen's reason, so the two screens offer their buttons to the
/// same people: the mark silences the gap for everyone who opens the site.
const GAP_MARK_WRITE: Scoping = Refused(
    "an intentional mark on a missing subnet applies to the whole site for every viewer; a scoped \
     caller is refused, as for subnet-overlap marks",
);

/// A **config rule write** (ADR-301). Refused to a group-scoped caller - see
/// `api/config_rules.rs`.
const CONFIG_RULE_WRITE: Scoping = Refused(
    "a config rule is checked on devices in every folder and can raise alerts there, so a scoped \
     caller is refused",
);

/// A **Meraki write**. Refused to a group-scoped caller (ADR-164) — see
/// `api/meraki.rs::meraki_is_deployment_wide`.
///
/// The nine lines older than ADR-164 read `ADMIN_CFG` until then, and that reason was false: the
/// handlers take `RequireManageConfig`, which an Operator holds, and an Operator can be scoped.
/// (`…/sync` arrived with the ADR and was never anything else.) The configuration reads are
/// `MERAKI_CONFIG_READ` — an organization's name and cadence are configuration, not monitored-node
/// data.
const MERAKI_WRITE: Scoping = Refused(
    "a Meraki organization is monitored as a whole, across every folder — importing files nodes \
     wherever they belong and deleting removes them from there — so a scoped caller is refused",
);

/// A **cloud-managed organization write** (ADR-299). Refused to a group-scoped caller — see
/// `api/cloud.rs::cloud_is_deployment_wide`.
const CLOUD_WRITE: Scoping = Refused(
    "a cloud-managed organization is monitored as a whole, across every folder, so a scoped caller \
     is refused",
);

/// A **NetBox or Yagra Census write** (and the Census depth preview, which counts nodes at every
/// site). Refused to a group-scoped caller — see `api/scope.rs::tree_sync_is_deployment_wide`.
const TREE_SYNC_WRITE: Scoping = Refused(
    "the integration writes folders and IP ranges at every site, so a scoped caller is refused",
);

/// A **NetBox or Yagra Census configuration read**.
const TREE_SYNC_READ: Scoping = Global(
    "an integration server's name, address and sync state are configuration, the same for every \
     caller; it names no node",
);

/// A **Meraki configuration read** — the organizations, one organization's networks, the polling
/// switch. Served whole to a group-scoped caller by decision (ADR-164 decision 9): an organization's
/// name, cadence, sync state and org-wide counts are the same for everyone, and the device list —
/// the one read that names equipment — is refused separately (`MERAKI_DEVICES`).
///
/// These three read `ADMIN_CFG` until /verify (2026-09-20), and that reason was false: the
/// handlers take `RequireView`, so every signed-in account reaches them, scoped or not.
const MERAKI_CONFIG_READ: Scoping = Global(
    "organization configuration and org-wide counts, identical for every caller; the device list \
     is the read that names equipment, and it is refused to a scoped caller on its own line",
);

/// A **credential write**. Refused to a group-scoped caller — see
/// `api/credentials.rs::credentials_are_deployment_wide`.
///
/// The three read `ADMIN_CFG` until /verify (2026-09-20), and that reason was false in the way
/// `MERAKI_WRITE`'s had been: the handlers take `RequireManageCredentials`, which an Operator
/// holds, and an Operator can be restricted to folders. The credentials are not in any folder, so
/// an account limited to one site could re-seal or delete what another site is polled with.
const CREDENTIAL_WRITE: Scoping = Refused(
    "monitoring credentials are shared by every folder — one key is what the devices of every \
     site are polled with — so a scoped caller may not create, change or delete one",
);

/// A **credential read**: the list the pickers are filled from, and the decrypt health. Served
/// whole to a group-scoped caller on purpose — the add-node and edit-node dialogs, the collection
/// tab and Discovery read the list to offer a credential for the caller's *own* nodes, and it
/// answers names and kinds, never a secret (ADR-018).
const CREDENTIAL_READ: Scoping = Global(
    "names and kinds of the shared credentials, never a secret; a scoped caller needs the list \
     to bind one to their own node, and there is no per-folder slice of it to narrow to",
);

/// The write routes. MCP is read-only and the write surface is frozen (ADR-042 decision 6).
///
/// **This is the only shared exemption, and that asymmetry is the design.** Making the write case
/// cheap is what keeps the column from being resented into uselessness; making the *read* case
/// cheap is what would kill it — a generic `TODO_MCP` would be the one spelling that requires no
/// thought, so it would become the only one anybody writes. Outside the three `PENDING_*` families
/// below, every read writes its own sentence.
const NO_MCP_WRITE: Mcp = Exempt(
    "MCP is read-only; the write surface is frozen at open_maintenance/poll_now \
     (ADR-042 decision 6, ADR-233)",
);

// `PENDING_CONFIG_READ` lived here and is gone: ADR-042 I3b shipped `get_config(kind=…)`, so all 28
// routes that carried it — thresholds, event rules, profiles, templates, classification rules, the
// MIB catalog, notification channels, forwarding destinations, Meraki, discovery, the per-node check
// configs and the OIDC/LDAP/retention/neighbour settings — now name a tool. Deleted rather than kept
// for the next occasion, same as `PENDING_INFRA` below: a shared `Pending` const outliving its
// family is how a gap stops being visible as one.
//
// The warning it carried survives in `mcp/folded.rs`, which is where it now does work rather than
// describing work: the permission is **not one value** across this family, and one permission for
// the whole tool would either hand the identity-provider configuration to any viewer or refuse a
// viewer most of the reads the UI already shows them.
//
// ⚠️ **The spread was restated here too, and this copy had rotted furthest** — it said
// `ManageConfig` ×14 and never mentioned `ManageSystem`, which four of the kinds have demanded
// since ADR-057. The numbers now live in `folded.rs` alone, where a test compares them against
// the table itself (ADR-079 decision 3). A third copy of a count is a third thing to forget.

/// The five SSE streams. Recorded as a gap rather than an exemption on purpose — `/mcp` declares
/// `enable_tools()` only, so there is no subscription transport, and that is a missing capability
/// rather than a decision. The polling tools answer the same questions one snapshot at a time.
const PENDING_STREAM: Mcp = Pending(
    "ADR-042: MCP declares enable_tools() only, so there is no subscription transport for a live \
     stream; the polling tools answer the same question one snapshot at a time",
);

// `PENDING_INFRA` lived here and is gone: ADR-042 I3a shipped `get_system_health`, so every route
// that carried it now names a tool. A shared `Pending` const outliving its family is how a gap
// stops being visible as one — the const is deleted rather than kept for the next occasion.

/// Every `(method, path, scoping, mcp)` the router serves, sorted by path. Axum path params keep
/// their `:name` form; the test substitutes a value that parses for every extractor in use.
pub(crate) const ROUTES: &[(&str, &str, Scoping, Mcp)] = &[
    (
        "GET",
        "/api/v1/alert-grouping",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/alert-grouping/level",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/alert-grouping/exceptions",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/alert-grouping/exceptions/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/alert-grouping/exceptions/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/alert-grouping/wait",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    ("GET", "/api/v1/alerts", PostFiltered, Tool("get_active_alerts")),
    (
        "GET",
        "/api/v1/alerts/calendar",
        GroupFiltered,
        Tool("alert_trends"),
    ),
    (
        "GET",
        "/api/v1/alerts/history",
        PostFiltered,
        Tool("get_alert_history"),
    ),
    (
        "GET",
        "/api/v1/alerts/top-nodes",
        PostFiltered,
        Tool("alert_trends"),
    ),
    (
        "GET",
        "/api/v1/alerts/transitions",
        PostFiltered,
        Tool("alert_trends"),
    ),
    (
        "GET",
        "/api/v1/analysis/findings",
        GroupFiltered,
        Tool("search_analysis_findings"),
    ),
    (
        "GET",
        "/api/v1/analysis/jobs",
        PostFiltered,
        Tool("list_analyses"),
    ),
    (
        "POST",
        "/api/v1/analysis/jobs",
        NodeScoped,
        // A read wearing POST: it changes no configuration and forces `notify = false` on the MCP
        // side. The ledger records the tool that exists, not the method it happens to use.
        Tool("run_analysis"),
    ),
    (
        "GET",
        "/api/v1/analysis/jobs/:id",
        NodeScoped,
        Tool("get_analysis_findings"),
    ),
    (
        "POST",
        "/api/v1/analysis/jobs/:id/cancel",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/analysis/jobs/:id/findings",
        PostFiltered,
        Tool("get_analysis_findings"),
    ),
    (
        "GET",
        "/api/v1/analysis/schedules",
        PostFiltered,
        // `list_analyses(kind="schedules")` — folded onto the runs list because both answer "what
        // analysis is there" and a schedule is what a run will be.
        Tool("list_analyses"),
    ),
    (
        "POST",
        "/api/v1/analysis/schedules",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/analysis/schedules/:id",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/analysis/schedules/:id",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/api-tokens",
        ADMIN_CFG,
        Exempt(
            "the token inventory is the credential material for this very surface; a client \
             enumerating the tokens that authenticate it is an access question, not a monitoring \
             one",
        ),
    ),
    ("POST", "/api/v1/api-tokens", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/api-tokens/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/api-tokens/revoked/:id", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/audit",
        Global(
            "admin-only, and audit rows carry no node attribution to filter on (ADR-014 non-goal)",
        ),
        Tool("get_audit"),
    ),
    (
        "GET",
        "/api/v1/audit/export.csv",
        Global(
            "admin-only, and audit rows carry no node attribution to filter on (ADR-014 non-goal)",
        ),
        // The same rows `get_audit` already answers, in a file format. An MCP client asking for
        // CSV would be asking this surface to render a spreadsheet for it, which is what the tool
        // result already is in a form a model can actually read.
        Exempt("the CSV rendering of get_audit's answer; the data is reachable via that tool"),
    ),
    ("POST", "/api/v1/auth/login", ACCOUNT, NO_MCP_WRITE),
    (
        "POST",
        "/api/v1/auth/initial-password",
        ACCOUNT,
        NO_MCP_WRITE,
    ),
    ("POST", "/api/v1/auth/logout", ACCOUNT, NO_MCP_WRITE),
    ("PUT", "/api/v1/auth/password", ACCOUNT, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/auth/me",
        ACCOUNT,
        Exempt(
            "an MCP caller arrives already authenticated by its own token, and its identity is in \
             every tool's RequestContext",
        ),
    ),
    (
        "GET",
        "/api/v1/auth/oidc/authorize",
        ACCOUNT,
        Exempt(
            "a browser redirect into an external IdP; a tool surface has no interactive login leg",
        ),
    ),
    ("POST", "/api/v1/auth/oidc/callback", ACCOUNT, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/classification-rules",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/classification-rules",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/classification-rules/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/classification-rules/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/reclassify",
        // `GroupFiltered`, not `ADMIN_CFG` like the rules beside it (ADR-140): every answer is a
        // node, and `manage_config` is Operator-held and an Operator can be scoped — the reason
        // `GET /discovery/scan/:id` gives.
        GroupFiltered,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/reclassify/apply",
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/reclassify/lock",
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/collection-templates",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/collection-templates",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/collection-templates/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/collection-templates/:id/items",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/collection-templates/:id/items",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/collection-templates/:id/items/:item_id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/collection/:item_id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/config",
        DEPLOY_WIDE,
        Tool("get_system_health"),
    ),
    ("PUT", "/api/v1/config", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/config/bundle",
        ADMIN_CFG,
        Exempt(
            "a whole-deployment configuration export is a migration artefact, not a question about \
             the network; every setting inside it is separately readable",
        ),
    ),
    ("POST", "/api/v1/config/bundle", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/credentials",
        CREDENTIAL_READ,
        Exempt(
            "the monitoring-credential inventory; ADR-018 keeps secret material out of every tool \
             result, and the operational question (is a credential failing) is credentials/health",
        ),
    ),
    ("POST", "/api/v1/credentials", CREDENTIAL_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/credentials/health",
        CREDENTIAL_READ,
        Tool("get_system_health"),
    ),
    (
        "PUT",
        "/api/v1/credentials/order",
        CREDENTIAL_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/credentials/:id",
        CREDENTIAL_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/credentials/:id",
        CREDENTIAL_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/credentials/:id/reveal",
        Refused(
            "monitoring credentials are shared by every folder, so a scoped caller could read \
             the login of a site it cannot see (ADR-210)",
        ),
        Exempt(
            "a secret in plaintext, which ADR-018 keeps out of every tool result; reading one back \
             is for a person signed in to the WebUI, never an AI client (ADR-210)",
        ),
    ),
    (
        "GET",
        "/api/v1/host-location",
        // The switches and the routers' ARP entries alike are narrowed in SQL by their node's folder.
        GroupFiltered,
        Tool("locate_host"),
    ),
    (
        "GET",
        "/api/v1/dashboard",
        Global("the caller's own widget layout; the widgets' queries are scoped individually"),
        Exempt(
            "widget layout is presentation, and every widget's underlying query is separately \
             reachable as its own tool",
        ),
    ),
    (
        "PUT",
        "/api/v1/dashboard",
        Global("the caller's own widget layout"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/delivery-hours",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/delivery-hours/default-time-zone",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/delivery-hours/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/discovered-endpoints",
        GroupFiltered,
        // Not folded into `get_topology`: a discovered endpoint is inventory, not graph structure —
        // it has no edges, deliberately (ADR-043 I3) — so `kind=` would be a switch between two
        // unrelated answers rather than the same question narrowed, which is the fold criterion.
        Tool("list_discovered_endpoints"),
    ),
    (
        "POST",
        "/api/v1/discovered-endpoints/:id/import",
        // `GroupFiltered` since ADR-179 Inc.2, where it used to claim `ADMIN_CFG`: `manage_config`
        // is held by a group-scoped Operator too, and the row is read through the list's own scope
        // predicate, so an id is actionable exactly when its row is listable.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/discovered-endpoints/:id/probe",
        // The same predicate as the import beside it — probing sends credentials at the address,
        // which is no less an action on the row than importing it.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/discovery/candidates",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/discovery/import",
        // `GroupFiltered` since ADR-131 decision 8, where it used to claim `ADMIN_CFG`. Two reasons.
        // `manage_config` is held by Operator and an Operator can be group-scoped, so "an Admin is
        // unscoped by construction" never described everyone who reaches this — the same defect
        // `PUT /nodes/:id/group` still carries. And `file_by_prefix` makes it load-bearing: without
        // the scope, the server would choose a destination folder from a table the caller is not
        // allowed to read, and file their nodes somewhere they cannot see them.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/discovery/import-preview",
        GroupFiltered,
        Exempt(
            "a proposal for a write, not an answer about the fleet: it says which folder's IP \
             range would claim each address a sweep just found, so the only thing to do with it \
             is press Import. MCP is read-only and cannot start a sweep, so the addresses this \
             needs do not exist on that surface — and the two facts it folds (a folder's \
             prefixes, an address) are already served by list_node_groups and get_config",
        ),
    ),
    ("POST", "/api/v1/discovery/scan", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/discovery/scan/:id",
        // `GroupFiltered` since ADR-139, where it used to claim `ADMIN_CFG`. The scan itself is the
        // caller's own sweep and needs no scope, but the response now says which candidates are
        // already device nodes — and a node outside the caller's folders is reported as taken with
        // its name and id withheld. `manage_config` is Operator-held and an Operator can be scoped,
        // the same reason `POST /discovery/import` gives below.
        GroupFiltered,
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/discovery/scans",
        ADMIN_CFG,
        // Folded rather than its own tool: `kind=discovery_scans` is the same question as
        // `kind=discovery_scan` without an id, which is the fold criterion.
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/discovery/scan/:id/cancel",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    ("POST", "/api/v1/dns-monitors", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/event-rules",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    ("POST", "/api/v1/event-rules", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/event-rules/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/event-rules/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("POST", "/api/v1/event-rules/test", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/event-sources",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    ("POST", "/api/v1/event-sources", ADMIN_CFG, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/event-sources/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    ("PUT", "/api/v1/event-sources/:id", ADMIN_CFG, NO_MCP_WRITE),
    (
        "POST",
        "/api/v1/event-sources/:id/rotate-token",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    ("GET", "/api/v1/events", PostFiltered, Tool("search_events")),
    (
        "GET",
        "/api/v1/events/stats",
        GroupFiltered,
        Tool("event_stats"),
    ),
    (
        "GET",
        "/api/v1/fleet/coverage",
        GroupFiltered,
        Tool("get_fleet_summary"),
    ),
    (
        "GET",
        "/api/v1/fleet/group-summary",
        PostFiltered,
        // `list_node_groups(include_state=true)` — the tally is joined onto the folder it belongs
        // to, because the bare `group_id → counts` map has no names for a model to reason with.
        Tool("list_node_groups"),
    ),
    (
        "GET",
        "/api/v1/fleet/state-history",
        PRE_AGGREGATED,
        Tool("fleet_state_history"),
    ),
    (
        "GET",
        "/api/v1/fleet/summary",
        PostFiltered,
        Tool("get_fleet_summary"),
    ),
    (
        "GET",
        "/api/v1/fleet/watch",
        GroupFiltered,
        Tool("get_fleet_summary"),
    ),
    // The fleet-wide flow aggregations. `top_flows` takes an optional `node_id` and mirrors the
    // REST refusal for a group-scoped caller when it is omitted (ADR-042 I1). `exporters` and
    // `top-flows` keep the exporter in the row (ADR-282) and are refused to a scoped caller all the
    // same — see `fleet_flow_endpoint!`.
    (
        "GET",
        "/api/v1/flow/conversations",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/flow/exporters",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/flow/protocols",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/flow/series",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/flow/top-as",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/flow/top-flows",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/flow/top-ports",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/flow/top-talkers",
        PRE_AGGREGATED,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/forwarding/destinations",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/forwarding/destinations",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/forwarding/destinations/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/forwarding/destinations/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/forwarding/destinations/:id/test",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/forwarding/status",
        ADMIN_CFG,
        Tool("get_system_health"),
    ),
    (
        "GET",
        "/api/v1/held-notifications",
        PostFiltered,
        Tool("list_suppressions"),
    ),
    (
        "POST",
        "/api/v1/ingest/webhook/:source_id",
        Global("token-authenticated ingest from a device, not a user-facing read"),
        Exempt("a device posts to this; it is machine-to-machine ingest, not a question anyone asks"),
    ),
    ("GET", "/api/v1/llm/config", ADMIN_CFG, Tool("get_config")),
    ("PUT", "/api/v1/llm/config", ADMIN_CFG, NO_MCP_WRITE),
    ("POST", "/api/v1/llm/test", ADMIN_CFG, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/maintenance-windows",
        // Clears the *ended* windows, and like its GET sibling it reads the rows and filters them
        // afterwards rather than pushing the scope into a store predicate.
        PostFiltered,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/maintenance-windows",
        PostFiltered,
        // The headline asymmetry ADR-042 was written over — open_maintenance could create a window
        // and nothing on this surface could read one back. Closed by I2.
        Tool("list_suppressions"),
    ),
    (
        "POST",
        "/api/v1/maintenance-windows",
        NodeScoped,
        Tool("open_maintenance"),
    ),
    (
        "POST",
        "/api/v1/maintenance-windows/bulk",
        // `GroupFiltered`, unlike the single-window `POST` above it, which is `NodeScoped` because
        // it addresses one stored row's target. This one names a set of nodes and pushes the
        // caller's scope into the store's `JOIN nodes`, which is what `GroupFiltered` describes
        // (ADR-124 Inc.11). A node outside the scope is not suppressed and not counted.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/maintenance/release",
        // Names a set of nodes and narrows it to the caller's scope in SQL before writing, the same
        // shape as the bulk create above (ADR-261 Inc.4).
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/maintenance-windows/:id",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/maintenance-windows/:id",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/maintenance-windows/:id/end",
        // Same row, same visibility rule as deleting it — `require_visible_window`.
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/maintenance-windows/:id/definition",
        // The row as it is (`require_visible_window`) and the target it will have (the create
        // path's node / folder check) must both be the caller's (ADR-261 Inc.5).
        NodeScoped,
        NO_MCP_WRITE,
    ),
    ("POST", "/api/v1/meraki/import", MERAKI_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/meraki/orgs",
        MERAKI_CONFIG_READ,
        Tool("get_config"),
    ),
    ("POST", "/api/v1/meraki/orgs", MERAKI_WRITE, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/meraki/orgs/:id",
        MERAKI_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/meraki/orgs/:id/devices",
        MERAKI_DEVICES,
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/meraki/orgs/:id/removal",
        MERAKI_WRITE,
        Exempt(
            "the counts a delete confirmation shows, and MCP has no tool that deletes an \
             organization; the nodes and folders themselves are in list_nodes and list_node_groups",
        ),
    ),
    (
        "PUT",
        "/api/v1/meraki/orgs/:id/cadence",
        MERAKI_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/meraki/orgs/:id/enabled",
        MERAKI_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/meraki/orgs/:id/import-settings",
        MERAKI_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/meraki/orgs/:id/networks",
        MERAKI_CONFIG_READ,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/meraki/orgs/:id/networks",
        MERAKI_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/meraki/orgs/:id/sync",
        MERAKI_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/meraki/orgs/discover",
        MERAKI_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/meraki/polling",
        MERAKI_CONFIG_READ,
        Tool("get_config"),
    ),
    ("PUT", "/api/v1/meraki/polling", MERAKI_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/metric-meanings",
        DEPLOY_WIDE,
        // The dictionary behind a bare metric name (ADR-079 decision 4). ⚠️ **The WebUI does not call
        // this** — it needs the sentence in the operator's language and during render, so it reads
        // the i18n bundle, whose English half is generated from the same Rust table. That makes the
        // OpenAPI document and this tool the documented consumers, which is the point: "what does
        // `icmp_loss_pct` measure" is a column on the alert-rules table, and before this route
        // `/mcp` had no way to ask it.
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/metrics/interface-delta",
        PostFiltered,
        // Folded: `rank_by = delta_up | delta_down`.
        Tool("top_interfaces"),
    ),
    (
        "GET",
        "/api/v1/metrics/interface-heatmap",
        PostFiltered,
        Exempt(
            "a links × time grid is the pre-joined rendering of two tools that both exist: \
             top_interfaces picks the links and returns (node_id, ifindex), get_interface_series \
             gives each one its history. A matrix shaped for cell-shading is a visualisation, not \
             an answer a model reads better than the two calls that compose it",
        ),
    ),
    (
        "GET",
        "/api/v1/metrics/interface-top",
        PostFiltered,
        Tool("top_interfaces"),
    ),
    (
        "GET",
        "/api/v1/metrics/throughput-range",
        PRE_AGGREGATED,
        Tool("fleet_throughput"),
    ),
    ("GET", "/api/v1/metrics/top", PostFiltered, Tool("top_metrics")),
    ("GET", "/api/v1/mib-catalog", ADMIN_CFG, Tool("get_config")),
    ("POST", "/api/v1/mib-catalog", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/mib-catalog/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("GET", "/api/v1/monitoring-gaps", INFRA, Tool("get_system_health")),
    (
        "GET",
        "/api/v1/netbox/servers",
        // Deployment-wide integration configuration, exactly like `meraki/orgs`: a NetBox server
        // is not node data, so there is no per-node slice to filter to.
        TREE_SYNC_READ,
        Tool("get_config"),
    ),
    ("POST", "/api/v1/netbox/servers", TREE_SYNC_WRITE, NO_MCP_WRITE),
    ("PUT", "/api/v1/netbox/servers/:id", TREE_SYNC_WRITE, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/netbox/servers/:id",
        TREE_SYNC_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/netbox/servers/:id/sync",
        TREE_SYNC_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/netbox/servers/:id/site-fields",
        TREE_SYNC_READ,
        // No tool, and the reason is falsifiable: this returns NetBox's own schema, which Yagra
        // stores nowhere. It exists to fill one picker on the settings form, and the choice it
        // informs — `site_id_field` — is already returned by `get_config(kind=netbox_servers)`.
        // A tool here would let a model enumerate a third party's custom fields and learn nothing
        // about the fleet.
        Exempt(
            "a live read of NetBox's own schema, held nowhere in Yagra; it fills one picker on \
             the settings form, and the choice it informs is returned by \
             get_config(kind=netbox_servers)",
        ),
    ),
    ("POST", "/api/v1/netbox/test", TREE_SYNC_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/census/servers",
        // Deployment-wide integration configuration, exactly like `netbox/servers`.
        TREE_SYNC_READ,
        Tool("get_config"),
    ),
    ("POST", "/api/v1/census/servers", TREE_SYNC_WRITE, NO_MCP_WRITE),
    ("PUT", "/api/v1/census/servers/:id", TREE_SYNC_WRITE, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/census/servers/:id",
        TREE_SYNC_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/census/servers/:id/sync",
        TREE_SYNC_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/census/servers/:id/depth-preview",
        TREE_SYNC_WRITE,
        // A dry run of one settings edit: it answers "what would this save remove" for the
        // confirmation on the form, and holds no state of its own. What it counts — the folders and
        // their nodes — is already readable through list_node_groups and list_nodes.
        Exempt(
            "a dry run of one settings edit for its confirmation; the folders and nodes it counts \
             are readable through list_node_groups and list_nodes",
        ),
    ),
    ("POST", "/api/v1/census/test", TREE_SYNC_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/cloud/providers",
        Global("the services this version can read and their public API hosts; it names nothing here"),
        Exempt(
            "the choices of the form that adds an organization, constants of the build; which \
             service and host each organization uses is in get_config(kind=cloud_orgs)",
        ),
    ),
    (
        "GET",
        "/api/v1/cloud/orgs",
        Global(
            "organization configuration and org-wide counts, identical for every caller; the \
             device list, which names equipment, is refused to a scoped caller",
        ),
        Tool("get_config"),
    ),
    ("POST", "/api/v1/cloud/orgs", CLOUD_WRITE, NO_MCP_WRITE),
    (
        "POST",
        "/api/v1/cloud/orgs/discover",
        CLOUD_WRITE,
        NO_MCP_WRITE,
    ),
    ("PUT", "/api/v1/cloud/orgs/:id", CLOUD_WRITE, NO_MCP_WRITE),
    ("DELETE", "/api/v1/cloud/orgs/:id", CLOUD_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/cloud/orgs/:id/removal",
        CLOUD_WRITE,
        Exempt(
            "the counts a delete confirmation shows, and MCP has no tool that deletes an \
             organization; the nodes and folders themselves are in list_nodes and list_node_groups",
        ),
    ),
    (
        "POST",
        "/api/v1/cloud/orgs/:id/sync",
        CLOUD_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/cloud/orgs/:id/devices",
        Refused(
            "the list names every device in an organization with its address, and one that is not \
             a node here is in no folder to be inside or outside of",
        ),
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/node-groups",
        GroupFiltered,
        Tool("list_node_groups"),
    ),
    ("POST", "/api/v1/node-groups", ADMIN_CFG, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/node-groups/:id",
        // `GroupFiltered`, for the reason `/prefixes` gives below: `manage_config` is held by a
        // group-scoped Operator too. Since ADR-174 this deletes every node beneath the folder, so
        // the `ADMIN_CFG` it used to claim would let one site's operator empty another site.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    ("PUT", "/api/v1/node-groups/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/node-groups/:id/geo", ADMIN_CFG, NO_MCP_WRITE),
    (
        "PUT",
        "/api/v1/node-groups/:id/time-zone",
        // `GroupFiltered` for the reason `/tags` gives: `manage_config` is held by a group-scoped
        // Operator too, and a folder's zone decides when every node beneath it pages (ADR-226).
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/node-groups/:id/placement",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/node-groups/:id/pool",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/node-groups/:id/prefix-gaps",
        GroupFiltered,
        Tool("get_prefix_gaps"),
    ),
    (
        "PUT",
        "/api/v1/node-groups/:id/prefixes",
        // `GroupFiltered`, deliberately not inheriting the `ADMIN_CFG` its siblings claim
        // (ADR-131 decision 8). `manage_config` is held by Operator too and an Operator can be
        // group-scoped, so "an Admin is unscoped by construction" does not describe everyone who
        // reaches this — and what it writes is exactly what `visible_groups` clears `prefixes` on
        // a breadcrumb ancestor to protect.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/node-groups/:id/notes",
        // `GroupFiltered` for the reason `/tags` gives: a group-scoped Operator holds
        // `manage_config` too, and must not write another site's note (ADR-239).
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/node-groups/:id/tags",
        // `GroupFiltered`, the same call `/prefixes` above makes and deliberately not the
        // `ADMIN_CFG` its `geo` / `pool` / `placement` siblings claim (ADR-131 decision 8).
        // `manage_config` is held by Operator too, an Operator can be group-scoped, and a folder's
        // labels reach every node beneath it — so an unscoped claim would let one site's operator
        // change another site's alert routing and maintenance coverage (ADR-135 inc. 2).
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/node-groups/:id/sort",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/node-names",
        GroupFiltered,
        Exempt(
            "a batch id→name resolver for the WebUI's table cells; tools resolve names internally \
             (YagraMcp::resolve_names) and never hand a bare id to the client",
        ),
    ),
    ("GET", "/api/v1/nodes", GroupFiltered, Tool("list_nodes")),
    ("POST", "/api/v1/nodes", ADMIN_CFG, NO_MCP_WRITE),
    (
        "POST",
        "/api/v1/nodes/move",
        // Scoped, unlike the single-node `PUT /nodes/:id/group` and `PUT /nodes/:id/placement`
        // beside it, which claim `ADMIN_CFG`. `manage_config` is held by Operator too and an
        // Operator can be group-scoped, so the claim is wrong there — a defect this route
        // deliberately does not inherit (ADR-124 decision 8). Since Inc.8 this route carries the
        // placement too, so no WebUI gesture reaches either of the older two; what is left of that
        // defect is an external client holding the published contract.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/move-by-prefix",
        // Scoped for the reason `/nodes/move` is: it is that route's several-destination form,
        // written in one transaction so a closed tab cannot leave the move half done (ADR-172
        // decision 2).
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/delete",
        // Scoped for the reason `/nodes/move` is (ADR-124 Inc.6): an Operator holds
        // `manage_config` and can be group-scoped, and a bulk delete that skipped the scope would
        // remove another site's inventory. The single-node `DELETE` below keeps its `ADMIN_CFG`
        // claim; that is decision 8's known gap, not a precedent.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/tags",
        // Scoped for the same reason `/nodes/move` above is, and deliberately not `ADMIN_CFG`:
        // this route relabels many nodes at once, so an unscoped claim would let one site's
        // group-scoped Operator label another site's inventory (ADR-135 decision 7).
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/poll",
        // `GroupFiltered`: the ids are narrowed by the store read that loads them, so a node
        // outside the caller's folders is neither polled nor counted (ADR-124 Inc.12). The
        // single-node `POST /nodes/:node_id/poll` is `NodeScoped` because it addresses one node by
        // path; this one names a set in the body.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/pool",
        // Scoped for the same reason `/nodes/move` and `/nodes/tags` are (ADR-124 Inc.10): an
        // Operator holds `manage_config` and can be group-scoped, and the pool decides which
        // poller reaches a device — so an unscoped claim would let one site's operator strand
        // another site's inventory on a poller that cannot see it. The single-node
        // `PUT /nodes/:node_id/pool` keeps its `ADMIN_CFG` claim; that is decision 8's known gap.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/name-from-device/preview",
        GroupFiltered,
        Exempt(
            "a proposal for a write, not an answer about the fleet: it says which selected nodes \
             would take their device's name (ADR-208 Inc.2), so the only thing to do with it is \
             press Rename, which MCP cannot. Each node's own sys_name is served by get_node_status",
        ),
    ),
    // Scoped for the reason `/nodes/pool` is: an Operator holds `manage_config` and can be
    // group-scoped, so an unscoped rename would reach another site's inventory.
    (
        "POST",
        "/api/v1/nodes/name-from-device",
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/move-preview",
        GroupFiltered,
        Exempt(
            "a proposal for a write, not an answer about the fleet: it tells the operator which \
             folder's IP range each selected node falls into, so the only thing to do with it is \
             press Move. MCP is read-only, so a tool here would end at a wall — and the two facts \
             it folds (a folder's prefixes, a node's address) are already served by \
             list_node_groups and list_nodes",
        ),
    ),
    (
        "POST",
        "/api/v1/nodes/move-preview/subtree",
        GroupFiltered,
        Exempt(
            "the same proposal as /nodes/move-preview, over a folder's subtree or the whole \
             inventory instead of a selection (ADR-176): the only thing to do with it is press \
             Move, which MCP cannot, and its facts are served by list_node_groups and list_nodes",
        ),
    ),
    ("DELETE", "/api/v1/nodes/:node_id", NodeScoped, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/nodes/:node_id",
        NodeScoped,
        Tool("get_node_status"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/assignment",
        NodeScoped,
        Tool("get_system_health"),
    ),
    // One node's availability graph (ADR-223). Its own tool rather than a field on
    // `get_node_status`: the period is a parameter, and the answer is a timeline, not a fact.
    (
        "GET",
        "/api/v1/nodes/:node_id/availability",
        NodeScoped,
        Tool("get_node_availability"),
    ),
    // Investigate (ADR-251): is anything on one node running out?
    (
        "GET",
        "/api/v1/nodes/:node_id/investigate/running-out",
        NodeScoped,
        Tool("investigate_node"),
    ),
    (
        "GET",
        "/api/v1/node-groups/:id/investigate/running-out",
        // Refuses a folder the caller cannot see; every node it reads is inside that folder.
        GroupFiltered,
        Tool("investigate_folder"),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/bindings",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    ("PUT", "/api/v1/nodes/:node_id/notes", NodeScoped, NO_MCP_WRITE),
    ("PUT", "/api/v1/nodes/:node_id/address", NodeScoped, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/nodes/:node_id/collection",
        NodeScoped,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/collection",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/dns-chain",
        NodeScoped,
        Tool("get_dns_chain"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/dns-chain/history",
        NodeScoped,
        Tool("get_dns_chain"),
    ),
    (
        "DELETE",
        "/api/v1/nodes/:node_id/dns-check",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/dns-check",
        NodeScoped,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/dns-check",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/flow/conversations",
        NodeScoped,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/flow/protocols",
        NodeScoped,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/flow/series",
        NodeScoped,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/flow/top-as",
        NodeScoped,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/flow/top-ports",
        NodeScoped,
        Tool("top_flows"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/flow/top-talkers",
        NodeScoped,
        Tool("top_flows"),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/group",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/interfaces",
        NodeScoped,
        // Folded: `NodeStatusDto` carries the interface list. Parity is about which questions can
        // be answered, so a route answered inside a larger tool is answered.
        //
        // ⚠️ This line was true of the route and false of the questions for as long as it existed.
        // `InterfaceDto` carried identity only — ifindex, name, alias, speed, last_seen — while the
        // REST row carries `oper_status`, both rates, both utilizations and `stale`. So "which port
        // on this node is down?" and "which one is busy?", the two questions the Interfaces tab
        // exists for, had no MCP answer while this column read green. Fixed in ADR-042 I4; the
        // lesson is that `Tool(…)` asserts a tool exists, never that it answers the same thing.
        Tool("get_node_status"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/vlans",
        NodeScoped,
        // Folded (ADR-257): `NodeStatusDto.vlans` is the same rows, built by the same
        // `api::vlans::node_vlans`, so the two cannot answer differently.
        Tool("get_node_status"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/interfaces/:ifindex/thresholds",
        NodeScoped,
        // Which threshold rules reach one port, from any of the five scope levels, each flagged
        // with whether it is in force (ADR-076 decision 11). A tool of its own rather than a branch of
        // `get_config`: that tool answers "what is configured" by kind, and this one answers "what
        // governs this port", which needs the node's profile and folder chain resolved
        // against the ruleset — an MCP client holding `get_config`'s output cannot do that itself.
        Tool("get_interface_thresholds"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/thresholds",
        NodeScoped,
        // The same question for the node's node-wide metrics (ADR-229). The same tool with
        // `ifindex` left out, rather than a new tool: a longer tool list makes a model pick worse.
        Tool("get_interface_thresholds"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/interfaces/:ifindex/series",
        NodeScoped,
        // `query_metrics` stays node-level (`SeriesKey::node`); this is its per-interface twin,
        // deliberately a second tool rather than an `ifindex` param, because the aligned answer
        // (ten series sharing one timestamp axis) is not what an extra parameter on `query_metrics`
        // would produce. Since ADR-042 I4 `query_metrics` refuses a per-interface counter outright
        // and names this tool, rather than answering with one arbitrary interface's series.
        // ⚠️ That count is prose and has been wrong before; the number the tool must actually keep
        // up with is pinned by `the_interface_series_description_names_every_series_it_returns`.
        Tool("get_interface_series"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/metrics",
        NodeScoped,
        // Not folded into `query_metrics`: that tool answers "what is this series doing", and this
        // one answers "which series exist" — the question a client has to settle first.
        Tool("list_node_metrics"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/metrics/:metric",
        NodeScoped,
        Tool("query_metrics"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/metrics/:metric/range",
        NodeScoped,
        Tool("query_metrics"),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/maintenance-exemption",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/neighbors",
        NodeScoped,
        Tool("get_neighbors"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/neighbors/history",
        NodeScoped,
        // Folded: `get_neighbors` returns the current adjacency and recent changes together, since
        // that is one troubleshooting question rather than two.
        Tool("get_neighbors"),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/placement",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/poll",
        NodeScoped,
        Tool("poll_now"),
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/rediscover",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-backup",
        NodeScoped,
        Tool("get_node_status"),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/config-backup",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-backup/versions",
        NodeScoped,
        Tool("get_node_config"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-backup/attempts",
        NodeScoped,
        Tool("get_node_config"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-backup/versions/:oid",
        NodeScoped,
        Tool("get_node_config"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-backup/diff",
        NodeScoped,
        Tool("get_node_config"),
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/config-backup/fetch",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/config-backup/cancel",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/config-backup/rescan",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/config-backup/save",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/config-backups/save",
        Global(
            "a save writes to devices through the CLI login every folder shares, so it is refused \
             to a caller restricted to folders",
        ),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/config-backups/auto-save/test",
        Global(
            "a test saves devices through the CLI login every folder shares, so it is refused to a \
             caller restricted to folders",
        ),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/config-backups/auto-save",
        Global(
            "automatic save writes to devices through the CLI login every folder shares, so it is \
             refused to a caller restricted to folders",
        ),
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/config-mcp-settings",
        Global(
            "the deployment's one switch for configuration text over MCP, refused to a caller \
             restricted to folders",
        ),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-backup/saves/:save_id/startup",
        NodeScoped,
        Exempt(
            "device configuration text kept before a save; ADR-210 stage 10 opened a version's \
             text, its diffs and the unsaved comparison to get_node_config and left this one off \
             (decision 82); that a save happened and how it ended are in get_node_status",
        ),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-backup/unsaved",
        NodeScoped,
        Tool("get_node_config"),
    ),
    (
        "GET",
        "/api/v1/config-backups",
        GroupFiltered,
        Tool("get_system_health"),
    ),
    (
        "POST",
        "/api/v1/config-backups/plan",
        GroupFiltered,
        Exempt(
            "the look before a write: which of these nodes would be switched on for config backup \
             and which still need a model, so the only thing to do with it is press Turn on, which \
             MCP cannot; one node's backup settings are in get_node_status",
        ),
    ),
    (
        "POST",
        "/api/v1/config-backups/switch",
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/config-backups/fetch",
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/config-backups/search",
        GroupFiltered,
        Tool("search_node_configs"),
    ),
    (
        "GET",
        "/api/v1/config-rules",
        GroupFiltered,
        Tool("get_config"),
    ),
    ("POST", "/api/v1/config-rules", CONFIG_RULE_WRITE, NO_MCP_WRITE),
    ("PUT", "/api/v1/config-rules/:id", CONFIG_RULE_WRITE, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/config-rules/:id",
        CONFIG_RULE_WRITE,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/config-rules/test",
        GroupFiltered,
        Exempt(
            "a check of a rule being typed into the dialog; search_node_configs finds the same \
             line across the fleet",
        ),
    ),
    (
        "GET",
        "/api/v1/config-rules/:id/violations",
        GroupFiltered,
        Tool("list_config_violations"),
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/config-rules",
        NodeScoped,
        Tool("list_config_violations"),
    ),
    (
        "POST",
        "/api/v1/config-backups/try-now",
        Global(
            "it spends failures of a CLI login every folder shares, so it is refused to a caller \
             restricted to folders",
        ),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/config-backup-schedule",
        Global(
            "the deployment's one config backup schedule; the run's node counts are answered only \
             to a fleet-wide caller",
        ),
        Tool("get_system_health"),
    ),
    (
        "PUT",
        "/api/v1/config-backup-schedule",
        Global("the deployment's one config backup schedule; refused to a folder-scoped caller"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/config-backup-remote",
        ADMIN_CFG,
        Exempt(
            "the settings form of the config backup destination (its URL and the public half of \
             its key); whether backups reach it is get_system_health's config_push section",
        ),
    ),
    ("PUT", "/api/v1/config-backup-remote", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/config-backup-remote", ADMIN_CFG, NO_MCP_WRITE),
    (
        "POST",
        "/api/v1/config-backup-remote/ssh-key",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/config-backup-remote/host-keys",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/config-backup-remote/test",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/config-backup-remote/status",
        DEPLOY_WIDE,
        Tool("get_system_health"),
    ),
    (
        "POST",
        "/api/v1/nodes/:node_id/rediscover/apply",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/rediscover/:scan_id",
        NodeScoped,
        Exempt(
            "a proposal for a write, not an answer about the fleet (ADR-186): it compares one node \
             with what a re-read of the device found, and the only thing to do with it is press \
             Apply. MCP is read-only and cannot start the re-read, so the scan id this needs does \
             not exist on that surface — the raw sweep is get_config(kind=discovery_scan) and the \
             node's stored identity is get_node_status",
        ),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/pool",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/status",
        NodeScoped,
        Tool("get_node_status"),
    ),
    (
        "DELETE",
        "/api/v1/nodes/:node_id/url-check",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/:node_id/url-check",
        NodeScoped,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/url-check",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/nodes/:node_id/wireless-controller",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/nodes/by-group",
        GroupFiltered,
        // Still deliberately not `Tool("list_nodes")` — the tree-grouped projection is not what
        // that tool returns, and claiming it would be the first dishonest line in this column.
        // Exempt instead, on the reassessment this line asked for: `list_node_groups` shipped in
        // I1 and gained the state tally in I2, so the two tools now carry every field this
        // projection has. Naming them makes the exemption falsifiable — delete either tool and
        // this reason becomes checkably wrong.
        Exempt(
            "the folder-grouped node tree is the pre-joined rendering of two tools that both \
             exist: list_node_groups gives the folders (with their tallies), list_nodes gives the \
             members and takes a group filter",
        ),
    ),
    (
        "GET",
        "/api/v1/nodes/search",
        GroupFiltered,
        Tool("list_nodes"),
    ),
    (
        "GET",
        "/api/v1/nodes/tag-suggestions",
        GroupFiltered,
        // ADR-265: the picker in the Nodes tree's filter. The question it serves, "which nodes
        // carry this tag", is `list_nodes(tag=...)`; the fleet-wide tag counts are
        // `get_config(kind=node_tags)`.
        Tool("list_nodes"),
    ),
    (
        "GET",
        "/api/v1/nodes/inventory",
        GroupFiltered,
        // ADR-249 decision 8. No WebUI screen reads this route — it exists so a script can stop
        // asking `/nodes/{node_id}` once per node — and every field it carries is answered by a
        // tool already. Naming them keeps the reason falsifiable.
        Exempt(
            "the bulk form of fields three tools already answer: get_node_status gives one node's \
             serial number, OS version, sysName and device class, list_nodes lists the fleet, and \
             list_wireless_aps gives each access point's serial and MAC",
        ),
    ),
    (
        "GET",
        "/api/v1/nodes/interfaces",
        GroupFiltered,
        // ADR-289 decision 6, for the reason `/nodes/inventory` above is exempt.
        Exempt(
            "the bulk form of fields one tool already answers: get_node_status gives one node's \
             interfaces with their addresses, VLANs and aggregates",
        ),
    ),
    (
        "GET",
        "/api/v1/nodes/vlans",
        GroupFiltered,
        // ADR-289 decision 6, likewise.
        Exempt(
            "the bulk form of fields one tool already answers: get_node_status gives one node's \
             VLANs with their names, states and gateways",
        ),
    ),
    (
        "GET",
        "/api/v1/nodes/duplicates",
        // `GroupFiltered`, like `/reclassify` (ADR-148): every answer is a node, and `manage_config`
        // is Operator-held and an Operator can be scoped.
        GroupFiltered,
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/notification-channels",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/notification-channels",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/notification-channels/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/notification-channels/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/notification-channels/:id/template",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/notification-channels/:id/test",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/notification-channels/preview",
        ADMIN_CFG,
        // A read wearing POST, and still no tool: it renders operator-supplied template text, and
        // MCP has no way to save one — the write surface is frozen (ADR-042 decision 6). A preview
        // of something you cannot then store is not a capability.
        Exempt(
            "renders a notification template the caller cannot save, since MCP has no write path \
             for one; the alert data it renders against is the fixed preview sample, not live \
             inventory",
        ),
    ),
    (
        "GET",
        "/api/v1/notification-channels/template-variables",
        ADMIN_CFG,
        // Documentation, in the same family as `/openapi.json`: a static catalogue of the names a
        // template may use. It names no node and no group, and it varies only with the Yagra
        // version.
        Exempt(
            "a static catalogue of notification-template variable names, closer to the contract \
             document than to monitoring data; it returns nothing about the fleet",
        ),
    ),
    (
        "GET",
        "/api/v1/notification-channels/builtin-template",
        ADMIN_CFG,
        // The same family as `template-variables` above: a constant of the Yagra version, the
        // built-in subject written as a template, served so the editor need not copy it.
        Exempt(
            "Yagra's built-in notification subject written as a template, a constant of the \
             version like the variable catalogue; it returns nothing about the fleet",
        ),
    ),
    (
        "GET",
        "/api/v1/notification-deliveries",
        // ManageSystem, so only an unscoped Admin reads it. Rows name alert subjects, but the
        // reader is unscoped by construction, as for every other notification route.
        ADMIN_CFG,
        Tool("get_notification_deliveries"),
    ),
    (
        "GET",
        "/api/v1/notification-default-route",
        // Kinds of channel only, read from this core's environment. Not `ADMIN_CFG`: an Admin
        // token can carry a group scope, and the answer is the same for it anyway.
        DEPLOY_WIDE,
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/openapi.json",
        Global("the API contract document itself"),
        Exempt("the REST contract document; an MCP client reads tools/list, not OpenAPI"),
    ),
    ("GET", "/api/v1/poller-health", INFRA, Tool("get_system_health")),
    ("GET", "/api/v1/pollers", INFRA, Tool("get_system_health")),
    ("DELETE", "/api/v1/pollers/:id", INFRA, NO_MCP_WRITE),
    // A write despite reading like a download: it mints a credential and stores its digest. The
    // archive is the *response*, not the resource, which is why there is no matching GET — the
    // token exists only at this instant and nothing can serve it a second time.
    ("POST", "/api/v1/pollers/:id/token", INFRA, NO_MCP_WRITE),
    ("DELETE", "/api/v1/pollers/:id/token", INFRA, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/pollers/:id/nodes",
        PostFiltered,
        Tool("get_system_health"),
    ),
    ("GET", "/api/v1/pools", INFRA, Tool("get_system_health")),
    // Describing a pool is deployment topology, like the poller inventory above it: ManageSystem,
    // global scope. Writes, so MCP stays out by decision (ADR-042) rather than by omission.
    ("POST", "/api/v1/pools", INFRA, NO_MCP_WRITE),
    ("PUT", "/api/v1/pools/:name", INFRA, NO_MCP_WRITE),
    ("DELETE", "/api/v1/pools/:name", INFRA, NO_MCP_WRITE),
    // Cover a pool that has lost its poller, and stop covering it (ADR-107 Inc.4). Both move
    // every node and folder the pool holds, which is the same blast radius as the poller move
    // below and takes the same ManageSystem + global scope: there is no narrower unit of "this
    // pool's members". Writes, so MCP stays out by decision.
    ("POST", "/api/v1/pools/:name/takeover", INFRA, NO_MCP_WRITE),
    ("POST", "/api/v1/pools/:name/restore", INFRA, NO_MCP_WRITE),
    // Move a poller to another pool (ADR-107 Inc.2). Core owns `pollers.pool`, so this takes
    // effect immediately and nothing at the site is touched. Refuses a build that cannot follow a
    // pool change, and refuses to strand the source pool's nodes unless the caller says so.
    ("PUT", "/api/v1/pollers/:id/pool", INFRA, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/preferences",
        Global("the caller's own WebUI preferences, keyed by the signed-in account; the document names no node and no group"),
        Exempt(
            "the caller's own WebUI chrome — an opaque blob the backend never parses, keyed by the \
             signed-in account; it describes no node, metric or alert, and an MCP client has no \
             viewport to apply it to",
        ),
    ),
    (
        "PUT",
        "/api/v1/preferences",
        Global("the caller's own WebUI preferences; the write can only ever reach the caller's own row"),
        NO_MCP_WRITE,
    ),
    // One account's pins on the inventory tree (ADR-146). Pinning checks the target against the
    // caller's scope; removing a pin cannot, and need not — it only ever reaches the caller's own row.
    (
        "GET",
        "/api/v1/pins",
        GroupFiltered,
        Exempt(
            "which nodes and folders one person keeps within reach of their own tree — navigation \
             state keyed by the signed-in account; every pinned node is itself readable through \
             list_nodes and get_node_status, and an MCP client has no tree to narrow",
        ),
    ),
    ("PUT", "/api/v1/pins/nodes/:node_id", NodeScoped, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/pins/nodes/:node_id",
        Global("removes one of the caller's own pins; the row can only ever be the caller's, and refusing one that fell out of scope would leave it counting against the cap"),
        NO_MCP_WRITE,
    ),
    ("PUT", "/api/v1/pins/groups/:group_id", NodeScoped, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/pins/groups/:group_id",
        Global("removes one of the caller's own pins; the row can only ever be the caller's, and refusing one that fell out of scope would leave it counting against the cap"),
        NO_MCP_WRITE,
    ),
    ("GET", "/api/v1/profiles", ADMIN_CFG, Tool("get_config")),
    ("POST", "/api/v1/profiles", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/profiles/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/profiles/:id", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/profiles/:id/templates",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/profiles/:id/templates",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/rca",
        NodeScoped,
        // A read wearing POST, like `POST /analysis/jobs` — it changes no configuration. What is
        // undecided is whether an MCP client (itself an LLM) should be able to spend a second LLM
        // call, rather than reading the findings and explaining them itself. ADR-042 OPEN (1).
        Tool("run_rca"),
    ),
    (
        "GET",
        "/api/v1/reports/definitions",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/reports/definitions",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/reports/definitions/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/reports/definitions/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/reports/definitions/:id/run",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/reports/runs",
        REPORT,
        Tool("get_report_runs"),
    ),
    (
        "DELETE",
        "/api/v1/reports/runs/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/reports/runs/:id",
        REPORT,
        Tool("get_report_runs"),
    ),
    (
        "GET",
        "/api/v1/reports/runs/:id/export",
        REPORT,
        Exempt(
            "a rendered byte stream (PDF/CSV) has no MCP transport; /reports/runs/{id} carries the \
             same content as structured sections",
        ),
    ),
    (
        "GET",
        "/api/v1/reports/schedules",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "POST",
        "/api/v1/reports/schedules",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/reports/schedules/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/reports/schedules/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/reports/schedules/:id/send",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/reports/sections",
        Global("a static catalog of report building blocks"),
        Exempt(
            "the building blocks for composing a report definition, which is a write this surface \
             does not offer; the catalog is only useful to something that can author one",
        ),
    ),
    (
        "GET",
        "/api/v1/roles",
        DEPLOY_WIDE,
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/routing-catch-all",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/routing-catch-all",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/routing-coverage",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "GET",
        "/api/v1/routing-rules",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    ("GET", "/api/v1/node-tags", ADMIN_CFG, Tool("get_config")),
    // ADR-263: rewrite one tag in every place it is named. ManageSystem, so only an unscoped Admin.
    ("POST", "/api/v1/node-tags/rename", ADMIN_CFG, NO_MCP_WRITE),
    // ADR-263 Inc.2: register a tag by name, and read the registered names back.
    ("POST", "/api/v1/node-tags", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/registered-tags",
        Global(
            "names an Admin registered for the whole deployment; says nothing about any node, so \
             there is nothing for a folder scope to narrow",
        ),
        Tool("get_config"),
    ),
    ("POST", "/api/v1/node-tags/delete", ADMIN_CFG, NO_MCP_WRITE),
    ("POST", "/api/v1/routing-rules", ADMIN_CFG, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/routing-rules/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    ("PUT", "/api/v1/routing-rules/:id", ADMIN_CFG, NO_MCP_WRITE),
    (
        "PUT",
        "/api/v1/routing-rules/order",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    // ADR-266 decision 6: the rule dialog's week for a draft nobody has saved. MCP has no tool that
    // makes a draft, and the saved rules' week, with the rule deciding each stretch, is
    // get_config(kind=routing_coverage).
    (
        "GET",
        "/api/v1/routing-rules/preview",
        ADMIN_CFG,
        Exempt(
            "answers about an unsaved draft of a rule, which no MCP tool can make; the saved \
             rules' week is get_config(kind=routing_coverage)",
        ),
    ),
    (
        "PUT",
        "/api/v1/routing-rules/:id/definition",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/ldap",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    ("PUT", "/api/v1/settings/ldap", ADMIN_CFG, NO_MCP_WRITE),
    (
        "POST",
        "/api/v1/settings/ldap/test",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/neighbors",
        Global("deployment-wide adjacency-collection policy; it names no node and no group"),
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/settings/neighbors",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/oidc",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    ("POST", "/api/v1/settings/oidc", ADMIN_CFG, NO_MCP_WRITE),
    (
        "DELETE",
        "/api/v1/settings/oidc/:id",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    ("PUT", "/api/v1/settings/oidc/:id", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/settings/retention",
        Global("deployment-wide retention policy; the same for every group, and it names no node"),
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/settings/retention",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/webui-url",
        Global("the deployment's own WebUI address, the same for every caller; it names no node"),
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/settings/webui-url",
        Refused(
            "the WebUI address is one setting for the whole deployment, so an account restricted \
             to folders is refused rather than allowed to change what every notification links to",
        ),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/sflow",
        Global("whether this deployment receives sFlow, the same for every caller; it names no node"),
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/settings/sflow",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/netflow",
        Global("whether this deployment receives NetFlow, the same for every caller; it names no node"),
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/settings/netflow",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/api-port",
        ADMIN_CFG,
        Tool("get_config"),
    ),
    (
        "PUT",
        "/api/v1/settings/api-port",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/metrics/prometheus",
        Refused(
            "the series cover the whole deployment and name no node to filter by, so an account \
             restricted to folders is refused",
        ),
        Exempt(
            "a scrape format for Prometheus; get_system_health answers what these series say about \
             Yagra's own condition",
        ),
    ),
    (
        "GET",
        "/api/v1/settings/bus",
        ADMIN_CFG,
        // Same argument as `/settings/tls` below, one component over: this is the deployment's own
        // key material and the state of its bus, not a fact about the monitored fleet. The question
        // a model would actually ask — "is a poller pool uncovered?" — is answered by the
        // system-health tool, which is where poller liveness already lives.
        Exempt(
            "the deployment's own bus TLS material and whether its bus is exposed. The certificate \
             is the thing a remote site pins, so publishing it over a tool surface widens who can \
             ask for it with no monitoring question answered in return",
        ),
    ),
    (
        "POST",
        "/api/v1/settings/bus/certificate",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/settings/bus/restart",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/settings/bus/remote",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/tls",
        ADMIN_CFG,
        // Written out rather than joining the config-read family, and I3b is why that mattered:
        // that family was deferred work and this one is a decision. Had it been filed with them it
        // would now be a `get_config` kind serving the deployment's TLS material, carried in by a
        // sweep rather than by anyone deciding.
        Exempt(
            "the deployment's own TLS material — the private key never leaves the server, and \
             certificate metadata answers no question about the monitored fleet that a model would \
             ask. Certificate *expiry* is a monitoring question and is answered by the system-health \
             tool, not by exposing this",
        ),
    ),
    ("PUT", "/api/v1/settings/tls", ADMIN_CFG, NO_MCP_WRITE),
    (
        "POST",
        "/api/v1/settings/tls/regenerate",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/shared-dashboard",
        Global("one admin-edited layout shown to everyone; its widgets' queries are scoped"),
        Exempt(
            "widget layout is presentation, and every widget's underlying query is separately \
             reachable as its own tool",
        ),
    ),
    (
        "PUT",
        "/api/v1/shared-dashboard",
        ADMIN_CFG,
        NO_MCP_WRITE,
    ),
    // The public board (ADR-123). 🚨 Its GET is the one route an **anonymous** caller reaches
    // whatever the board carries (`public_access::ALWAYS_OPEN`) — the page cannot draw itself
    // without knowing which widgets to place. Its PUT is `ManageSystem`, not the `ManageConfig`
    // its shared-board sibling takes: what this board carries decides which routes an
    // unauthenticated request may read.
    (
        "GET",
        "/api/v1/public-dashboard",
        Global("one board served to anonymous visitors; it names no node and no group"),
        Exempt(
            "widget layout is presentation, and every widget's underlying query is separately \
             reachable as its own tool",
        ),
    ),
    (
        "PUT",
        "/api/v1/public-dashboard",
        Global("one board served to anonymous visitors; it names no node and no group"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/settings/public-dashboard",
        Global("a deployment-wide switch; there is no per-group public dashboard to permit"),
        Exempt(
            "whether this deployment serves anonymous readers is a property of the deployment, \
             not a monitoring question an AI client asks",
        ),
    ),
    (
        "PUT",
        "/api/v1/settings/public-dashboard",
        Global("a deployment-wide switch; there is no per-group public dashboard to permit"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/stream/alerts",
        PostFiltered,
        PENDING_STREAM,
    ),
    (
        "GET",
        "/api/v1/stream/analysis",
        PostFiltered,
        PENDING_STREAM,
    ),
    (
        "GET",
        "/api/v1/stream/config",
        Refused(
            "the change feed says only that something changed anywhere in the configuration, and for a group-scoped account that includes its outside (ADR-014); refused, not filtered",
        ),
        PENDING_STREAM,
    ),
    (
        "GET",
        "/api/v1/stream/node-states",
        PostFiltered,
        PENDING_STREAM,
    ),
    ("GET", "/api/v1/stream/report-runs", REPORT, PENDING_STREAM),
    (
        "GET",
        "/api/v1/prefix-gaps",
        // `GroupFiltered` (ADR-170 Inc.2): only the sites of devices the caller can see, and a
        // range filed in a folder outside its scope is withheld — the folder pane's line.
        GroupFiltered,
        Tool("get_site_prefix_gaps"),
    ),
    ("PUT", "/api/v1/prefix-gaps/acks", GAP_MARK_WRITE, NO_MCP_WRITE),
    ("DELETE", "/api/v1/prefix-gaps/acks", GAP_MARK_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/subnet-overlaps",
        // `GroupFiltered` (ADR-187): computed across every site, then narrowed to the places a
        // caller may see; another site is counted, never named — ADR-170's line.
        GroupFiltered,
        Tool("get_subnet_overlaps"),
    ),
    ("PUT", "/api/v1/subnet-overlaps/acks", OVERLAP_WRITE, NO_MCP_WRITE),
    ("DELETE", "/api/v1/subnet-overlaps/acks", OVERLAP_WRITE, NO_MCP_WRITE),
    ("POST", "/api/v1/subnet-overlaps/rules", OVERLAP_WRITE, NO_MCP_WRITE),
    ("PUT", "/api/v1/subnet-overlaps/rules/:id", OVERLAP_WRITE, NO_MCP_WRITE),
    ("DELETE", "/api/v1/subnet-overlaps/rules/:id", OVERLAP_WRITE, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/suppression-exemptions",
        // Each row names one node, so the rows are read and filtered afterwards — the same shape as
        // the window list it belongs beside.
        PostFiltered,
        // Folded into the existing tool rather than given its own: "what is currently suppressing
        // alerts" and "which node has been taken out of that" are one question, and a model that
        // reads the first without the second concludes a released node is still silenced.
        Tool("list_suppressions"),
    ),
    (
        "GET",
        "/api/v1/system-health",
        Global("core's own health, not monitored-node data"),
        Tool("get_system_health"),
    ),
    (
        "GET",
        "/api/v1/system/hosts",
        Global("core and poller host metrics, not monitored nodes"),
        Tool("get_system_health"),
    ),
    (
        "GET",
        "/api/v1/system/hosts/:instance/metrics/range",
        Global("core and poller host metrics, not monitored nodes"),
        Tool("get_system_health"),
    ),
    (
        "GET",
        "/api/v1/system/upgrade",
        Global(
            "describes the deployment itself — which binary is running and how much schema it \
             carries — not monitored-node data, and it demands ManageSystem, whose holder is \
             unscoped by construction (ADR-014)",
        ),
        Tool("get_system_health"),
    ),
    (
        "POST",
        "/api/v1/system/upgrade",
        Global("replaces every container in the deployment; there is no narrower unit of it"),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/upgrade/check",
        Global("refreshes the deployment's own view of what releases exist; there is no per-group release list"),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/upgrade/pollers",
        Global(
            "moves every self-upgrading poller in the fleet onto this core's build; a poller pool \
             is not a node group, and a scoped operator has no slice of it to be given",
        ),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/upgrade/bundle",
        Global("installs an uploaded release across every container in the deployment"),
        NO_MCP_WRITE,
    ),
    (
        "PUT",
        "/api/v1/system/upgrade/enabled",
        Global("a deployment-wide switch; there is no per-group upgrade to permit or refuse"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/system/relocation",
        Global(
            "describes a one-off export of the deployment itself; it demands ManageSystem, whose \
             holder is unscoped by construction (ADR-014)",
        ),
        Exempt(
            "it reports the progress of a privileged export of this deployment's own secrets, not \
             anything about the monitored network. The one question it shares with \
             get_system_health(section=upgrade) — which build is running, and whether the updater \
             is alive — is already answered there",
        ),
    ),
    (
        "GET",
        "/api/v1/system/relocation/log",
        Global("the progress text of that same export; the same holder, unscoped for the same reason"),
        Exempt(
            "free text written by a shell procedure here and by a restore script on another host; \
             nothing in it is a question about the monitored network, and a model given it would \
             be reading a transcript rather than an answer",
        ),
    ),
    (
        "POST",
        "/api/v1/system/relocation",
        Global("moves the whole deployment to another server; there is no narrower unit of it"),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/relocation/archive",
        Global("the response is the KEK and every stored credential in one file"),
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/system/relocation",
        Global("removes the deployment-wide archive; there is no per-group slice of it"),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/support-files",
        Global("a diagnostic file about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/system/support-files/:id",
        Global("a diagnostic file about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        Exempt("the progress and file list of an archive a person is making in the WebUI; what the archive says is already a tool, section by section"),
    ),
    (
        "GET",
        "/api/v1/system/support-files/:id/archive",
        Global("a diagnostic file about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        Exempt("a gzipped tar has no MCP transport"),
    ),
    (
        "DELETE",
        "/api/v1/system/support-files/:id",
        Global("a diagnostic file about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/support-files/:id/send",
        Global("sends a diagnostic file about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/support-files/:id/github",
        Global("asks for permission to publish a support request about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/system/support-files/:id/github",
        Global("forgets that permission; it demands the support bundle's three permissions, whose holder is unscoped"),
        NO_MCP_WRITE,
    ),
    (
        "POST",
        "/api/v1/system/support-files/:id/issue",
        Global("publishes a support request about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/system/support-requests",
        Global("what an administrator sent to the developers about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        Exempt("correspondence between a person and the developers of Yagra; it says nothing about the network that is monitored"),
    ),
    (
        "GET",
        "/api/v1/system/support-requests/:id",
        Global("what the developers replied about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        Exempt("correspondence between a person and the developers of Yagra; it says nothing about the network that is monitored"),
    ),
    (
        "POST",
        "/api/v1/system/support-requests/:id/messages",
        Global("a message to the developers about the deployment itself; it demands the support bundle's three permissions, whose holder is unscoped"),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/system/support-bundle",
        Global(
            "a diagnostic snapshot of the deployment itself; it demands ManageSystem + \
             ManageCredentials + ViewAudit, and a caller holding all three is unscoped by \
             construction (ADR-014)",
        ),
        Exempt(
            "a gzipped tar has no MCP transport, and every section inside it is already a tool: \
             get_system_health covers health/*, get_active_alerts covers alerts/, get_audit covers \
             audit/. What has no tool is the archive, not the answers",
        ),
    ),
    ("GET", "/api/v1/thresholds", ADMIN_CFG, Tool("get_config")),
    ("POST", "/api/v1/thresholds", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/thresholds/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/thresholds/:id", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/topology/links",
        // Both endpoints must be visible, not either — a link with one visible end would tell a
        // scoped operator that a node exists outside their scope.
        GroupFiltered,
        // Folded rather than given its own tool: `get_topology(kind="links")` answers this. Both
        // branches take the same `cursor`+`limit` and return a keyset page of graph structure,
        // which is ADR-042's fold criterion — a model picks worse from a longer tool list.
        Tool("get_topology"),
    ),
    (
        "GET",
        "/api/v1/topology/map",
        // Same rule as `/topology/links`: a link is drawn only when both of its ends are visible,
        // and a folder outside the caller's scope is refused with 404 (ADR-191).
        GroupFiltered,
        // Folded: `get_topology(kind="map", group=…)` answers this with the same assembly.
        Tool("get_topology"),
    ),
    (
        "PUT",
        "/api/v1/topology/map/placement",
        // A group-scoped Operator holds `manage_config` too, and may place only the levels of the
        // folders they can see; the whole network is refused to them (ADR-274).
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/topology/link-overrides",
        // Both endpoints visible, exactly as for the links themselves — a decision naming a node
        // the caller cannot see would disclose that the node exists.
        GroupFiltered,
        // Folded on the same criterion: `get_topology(kind="overrides")`. "Why is this edge here"
        // and "what did an operator decide about it" are one question a model asks together.
        Tool("get_topology"),
    ),
    (
        "POST",
        "/api/v1/topology/link-overrides",
        // The body names both endpoints, so the handler takes `Scoped` and checks each itself
        // (`scope::require_visible_node`) rather than relying on a path param.
        NodeScoped,
        NO_MCP_WRITE,
    ),
    (
        "DELETE",
        "/api/v1/topology/link-overrides/:id",
        NodeScoped,
        NO_MCP_WRITE,
    ),
    ("POST", "/api/v1/url-monitors", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/users",
        ADMIN_CFG,
        Exempt(
            "an API token is refused ManageUsers before its role is consulted \
             (extract::TOKEN_DENIED_PERMISSIONS), so a user-administration read is unreachable for \
             the token-authenticated case this surface exists for",
        ),
    ),
    ("POST", "/api/v1/users", ADMIN_CFG, NO_MCP_WRITE),
    ("DELETE", "/api/v1/users/:id", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/users/:id/enabled", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/users/:id/password", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/users/:id/role", ADMIN_CFG, NO_MCP_WRITE),
    ("PUT", "/api/v1/users/:id/scope", ADMIN_CFG, NO_MCP_WRITE),
    (
        "GET",
        "/api/v1/version",
        DEPLOY_WIDE,
        Tool("get_system_health"),
    ),
    (
        "POST",
        "/api/v1/wireless/aps/:ap_id/import",
        // The AP must be one the list would show this caller: reported by a controller it can see.
        GroupFiltered,
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/api/v1/wireless/aps",
        // An AP has no node until it is imported, so the predicate joins through the controllers
        // that report it: listed when a controller the caller can see reports it (ADR-064).
        GroupFiltered,
        Tool("list_wireless_aps"),
    ),
    (
        "GET",
        "/healthz",
        Global("unauthenticated liveness probe"),
        Exempt("an unauthenticated container probe; /mcp is never anonymous"),
    ),
    (
        "GET",
        "/readyz",
        Global("unauthenticated readiness probe"),
        Exempt("an unauthenticated container probe; /mcp is never anonymous"),
    ),
    (
        "POST",
        "/internal/oxidized/events",
        Global(
            "the bundled oxidized's report of how each fetch ended, for oxidized alone, behind the \
             source token rather than a person's session (ADR-210 stage 3)",
        ),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/internal/oxidized/push",
        Global(
            "the bundled oxidized's push script asking whether to push config backups, for \
             oxidized alone, behind the source token rather than a person's session (ADR-210 \
             stage 4)",
        ),
        Exempt(
            "the config backup destination's token or private key in plaintext for one push; \
             ADR-018 keeps secret material out of every tool result",
        ),
    ),
    (
        "POST",
        "/internal/oxidized/push",
        Global(
            "the bundled oxidized's push script reporting how a push went, for oxidized alone, \
             behind the source token (ADR-210 stage 4)",
        ),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/internal/oxidized/save",
        Global(
            "the bundled oxidized's save script asking what to do after a fetch, for oxidized \
             alone, behind the source token rather than a person's session (ADR-222)",
        ),
        Exempt(
            "a device login in plaintext for the bundled oxidized; ADR-018 keeps secret material \
             out of every tool result",
        ),
    ),
    (
        "POST",
        "/internal/oxidized/save",
        Global(
            "the bundled oxidized's save script reporting how a save or check went, for oxidized \
             alone, behind the source token (ADR-222)",
        ),
        NO_MCP_WRITE,
    ),
    (
        "GET",
        "/internal/oxidized/nodes",
        Global(
            "the bundled oxidized's node list: every node it fetches, for oxidized alone, behind the              source token rather than a person's session (ADR-210)",
        ),
        Exempt(
            "device logins in plaintext for the bundled oxidized; ADR-018 keeps secret material out              of every tool result",
        ),
    ),
];

/// Every `#[tool]` name the `mcp/tools/` surface declares.
///
/// Source-text, like `openapi.rs`'s body guard and `registered_handlers` below, and partial in the
/// same deliberate way: an attribute shape this cannot parse is skipped rather than failed, and the
/// callers assert a floor so "the parser stopped matching" cannot pass for "all clear".
///
/// Note the trick this does **not** need: `mcp/tools/guards.rs::every_tool_takes_a_request_context` assembles
/// its needles at runtime because it reads its own file, where a literal would match itself and pass
/// forever. This reads a different file, so a literal is correct here — copying the workaround would
/// be cargo-culting a fix for a problem this code does not have.
///
/// Outside `mod tests` (though still test-only, since this whole module is `#[cfg(test)]`) because
/// `mcp/mod.rs` needs it too: the instructions string names tools, and one parser for "what tools
/// exist" is the point of having a parser at all.
pub(crate) fn declared_mcp_tools() -> std::collections::BTreeSet<String> {
    let src = crate::mcp::tool_source::tool_surface();
    let mut out = std::collections::BTreeSet::new();
    // `#[tool_router]` and `#[tool_handler(…)]` do not match this needle, so they cost nothing.
    for chunk in src.split("#[tool(").skip(1) {
        let Some((attr, after)) = chunk.split_once(")]") else {
            continue;
        };
        // rmcp derives the tool name from the fn name unless the attribute overrides it.
        // Nothing does today; parse it anyway rather than fail on a legitimate rmcp feature.
        let name = match attr
            .split_once("name = \"")
            .and_then(|(_, r)| r.split_once('"'))
        {
            Some((n, _)) => n.to_owned(),
            None => {
                let Some((_, sig)) = after.split_once("async fn ") else {
                    continue;
                };
                let Some(n) = sig.split('(').next() else {
                    continue;
                };
                n.trim().to_owned()
            }
        };
        if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            out.insert(name);
        }
    }
    // The floor lives **inside** the function, not only in the test below it, so that every caller
    // inherits it (ADR-086). The caller that needs it most is
    // `mcp/tools/guards.rs::every_tool_wrapper_declares_its_own_name`, which asserts its own count equals
    // this one — and both counts are derived from the same source text, so a surface read only in
    // part shrinks both sides and they go on agreeing. A floor on one side is what turns that from
    // a silent pass into a failure. 36 tools are declared today; 34 is a floor, so removing a tool
    // stays a decision rather than a build break.
    assert!(
        out.len() >= 34,
        "only {} MCP tools were parsed out of the surface; either the parser stopped matching \
         or the surface was read in part - every check that compares against this count would now \
         agree with it and prove nothing",
        out.len()
    );
    out
}

/// One MCP tool's `description` string, as the client receives it (ADR-062 Inc.5).
///
/// The sibling above throws the attribute away after reading the name; this keeps it. That text is
/// the **only** artifact an AI client consults before choosing a tool, and nothing else in the
/// build can see it — the route ledger notices a missing *route*, and the canary notices a
/// forbidden *key*, but a result that grew a field its description never mentions is invisible to
/// both. ADR-062 shipped exactly that: two optical arrays returned by `get_interface_series` and
/// named in no description, with every test green.
///
/// Returns `None` for an unknown tool or one declared without a description. Rust's ``-newline
/// continuation is undone here so a caller can search for a phrase without caring where the source
/// happened to wrap; the result is whitespace-normalized for the same reason.
pub(crate) fn declared_mcp_tool_description(tool: &str) -> Option<String> {
    let src = crate::mcp::tool_source::tool_surface();
    for chunk in src.split("#[tool(").skip(1) {
        let Some((attr, after)) = chunk.split_once(")]") else {
            continue;
        };
        let Some((_, sig)) = after.split_once("async fn ") else {
            continue;
        };
        if sig.split('(').next().map(str::trim) != Some(tool) {
            continue;
        }
        let Some((_, rest)) = attr.split_once("description = \"") else {
            continue;
        };
        // The closing quote is the last one in the attribute — `rsplit`, not a match on `"\n`, so
        // an escaped quote inside the prose cannot truncate the text we hand the assertion.
        let Some((raw, _)) = rest.rsplit_once('"') else {
            continue;
        };
        // A `` at end of line eats the newline *and* the next line's indentation, so the compiled
        // string has none of it. Reproduce that by collapsing all runs of whitespace.
        return Some(raw.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{declared_mcp_tools, Mcp, Scoping, NO_MCP_WRITE, ROUTES};
    use crate::api::{router, tests_support::public_state};
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    /// Fill axum path params with values that parse for every extractor the API uses today
    /// (`Uuid`, `IfIndex`/`u32`, and free-form string segments).
    fn concrete(path: &str) -> String {
        path.split('/')
            .map(|seg| match seg.strip_prefix(':') {
                None => seg.to_owned(),
                Some(name) if name.contains("ifindex") || name.contains("index") => "1".to_owned(),
                Some(name) if name.contains("id") => {
                    "00000000-0000-0000-0000-000000000000".to_owned()
                }
                Some(_) => "x".to_owned(),
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    #[tokio::test]
    async fn every_listed_route_is_served() {
        // A route that is registered answers *something* — including its own typed 404, which
        // carries the ADR-019 envelope. Axum's fallback for an unrouted path answers 404 with an
        // EMPTY body, and a wrong method answers 405. That is the discriminator: a 404 with no
        // body means the route is genuinely missing, not that the resource wasn't found.
        let mut missing = Vec::new();
        for (method, path, _, _) in ROUTES {
            let app = router(public_state());
            let req = Request::builder()
                .method(*method)
                .uri(concrete(path))
                .header("content-type", "application/json")
                // A body for the mutating verbs; handlers may still reject it as malformed, which
                // is fine — we only care that routing reached a handler at all.
                .body(Body::from("{}"))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            // 4 MiB: `/api/v1/openapi.json` is one of the routes, and it passed 1 MiB with ADR-286.
            let body = to_bytes(resp.into_body(), 4 << 20).await.unwrap();
            let unrouted = status == StatusCode::NOT_FOUND && body.is_empty();
            if unrouted || status == StatusCode::METHOD_NOT_ALLOWED {
                missing.push(format!("{method} {path} → {status}"));
            }
        }
        assert!(missing.is_empty(), "routes not served: {missing:#?}");
    }

    /// The paths the OpenAPI document describes, in ledger form (`{id}` → `:id`).
    fn documented() -> std::collections::BTreeSet<(String, String)> {
        let doc = crate::api::openapi::document();
        let mut out = std::collections::BTreeSet::new();
        for (path, item) in &doc.paths.paths {
            let ledger_path = crate::api::route_path::from_openapi(path);
            for (method, op) in [
                ("GET", &item.get),
                ("PUT", &item.put),
                ("POST", &item.post),
                ("DELETE", &item.delete),
                ("PATCH", &item.patch),
                ("HEAD", &item.head),
            ] {
                if op.is_some() {
                    out.insert((method.to_owned(), ledger_path.clone()));
                }
            }
        }
        out
    }

    #[test]
    fn every_listed_route_is_described_by_the_openapi_document() {
        // The WebUI's types and client are generated from this document, so an endpoint absent from
        // it cannot be called from TypeScript at all — the generated `paths` type simply has no key
        // for it. That is a compile error rather than a 404, but it is the same class of loss, and
        // like a dropped `.route()` it produces no Rust compile error on its own.
        let documented = documented();
        let missing: Vec<_> = ROUTES
            .iter()
            .filter(|(m, p, _, _)| !documented.contains(&((*m).to_owned(), (*p).to_owned())))
            .map(|(m, p, _, _)| (m, p))
            .collect();
        assert!(
            missing.is_empty(),
            "routes served but absent from the OpenAPI document \
             (add `#[utoipa::path]` and list the handler in the domain's `Doc`): {missing:#?}"
        );
    }

    #[test]
    fn the_openapi_document_describes_nothing_the_router_does_not_serve() {
        // The other direction, and the one the ledger test alone cannot catch: a stale
        // `#[utoipa::path]` left behind after its route moved or was deleted generates a TypeScript
        // method for an endpoint that answers 404. A client written against it fails at runtime,
        // which is exactly the failure mode this whole mechanism exists to remove.
        let served: std::collections::BTreeSet<_> = ROUTES
            .iter()
            .map(|(m, p, _, _)| ((*m).to_owned(), (*p).to_owned()))
            .collect();
        let extra: Vec<_> = documented()
            .into_iter()
            .filter(|r| !served.contains(r))
            .collect();
        assert!(extra.is_empty(), "documented but not served: {extra:#?}");
    }

    #[test]
    fn the_ledger_has_no_duplicates() {
        // Keyed on (method, path) only: two lines for the same endpoint are a duplicate however
        // they classify it — and if they classified it *differently*, that is worse, not exempt.
        let mut seen = std::collections::BTreeSet::new();
        let dupes: Vec<_> = ROUTES
            .iter()
            .filter(|(m, p, _, _)| !seen.insert((*m, *p)))
            .collect();
        assert!(dupes.is_empty(), "duplicate route entries: {dupes:?}");
    }

    // ── The scoping column, checked against the handlers ──────────────────────

    /// `(method, path) → (module, handler fn name)`, parsed out of every `routes()` in `api/`.
    ///
    /// Source-text, like `openapi.rs`'s body guard, and partial in the same deliberate way: a
    /// registration shape this cannot parse is skipped rather than failed, and the callers assert a
    /// floor on how many they compared so "the parser stopped matching" cannot pass for "all clear".
    fn registered_handlers() -> std::collections::BTreeMap<(String, String), (String, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api");
        let mut out = std::collections::BTreeMap::new();
        for entry in std::fs::read_dir(&dir).expect("read src/api") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let file = path
                .file_name()
                .and_then(|f| f.to_str())
                .unwrap_or("?")
                .to_owned();
            let src = std::fs::read_to_string(&path).expect("read module");
            for chunk in src.split(".route(").skip(1) {
                // The route path is the first string literal after `.route(`.
                let Some(rest) = chunk.split_once('"').map(|(_, r)| r) else {
                    continue;
                };
                let Some((route_path, after)) = rest.split_once('"') else {
                    continue;
                };
                if !route_path.starts_with('/') {
                    continue;
                }
                // Then the `method(handler)` pairs, up to the end of this registration. Bounded by
                // the next `.route(` (already handled by the split) and by the `routes()` fn end.
                let reg = after.split("\n}").next().unwrap_or(after);
                for (verb, method) in [
                    ("get(", "GET"),
                    ("post(", "POST"),
                    ("put(", "PUT"),
                    ("delete(", "DELETE"),
                    ("patch(", "PATCH"),
                ] {
                    let mut cursor = reg;
                    while let Some((_, tail)) = cursor.split_once(verb) {
                        let name: String = tail
                            .chars()
                            .take_while(|c| c.is_alphanumeric() || *c == '_')
                            .collect();
                        if !name.is_empty() {
                            out.insert(
                                (method.to_owned(), route_path.to_owned()),
                                (file.clone(), name),
                            );
                        }
                        cursor = tail;
                    }
                }
            }
        }
        out
    }

    /// The parameter list of `async fn <name>` in `api/<file>`, or `None` if it cannot be found.
    ///
    /// Handlers generated by a macro (the twelve flow endpoints) are declared as `async fn $node_fn`
    /// and cannot be located by name — those are skipped, which is why the floor assertions matter.
    /// The text between a handler's parentheses — its argument list, which the guards below read to
    /// see which extractors it takes.
    ///
    /// 🚨 **Matched by counting parentheses, not by finding the first `)`.** The first-`)` version
    /// truncated the argument list at any `)` inside it — including one in a `// comment` on an
    /// argument, which is exactly where a reason for an extractor belongs. The failure was at least
    /// loud (a truncated list contains fewer extractor names, so the guard reports the handler as
    /// missing one) but it accused the wrong thing: the handler was correct and the reader was not.
    /// Found when a comment reading `(ADR-125)` cost two handlers their `Scoped`.
    fn handler_signature(file: &str, name: &str) -> Option<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/api")
            .join(file);
        let src = std::fs::read_to_string(path).ok()?;
        let needle = format!("async fn {name}(");
        let (_, after) = src.split_once(&needle)?;
        let mut depth = 1usize;
        for (i, c) in after.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(after[..i].to_owned());
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// A route that says it is node-scoped must actually take the guard that enforces it.
    ///
    /// This is the half of the mechanism the ledger alone cannot provide: a line can *claim*
    /// `NodeScoped` while the handler quietly returns the node to anyone. Path-param routes take
    /// `VisibleNode`; the operator writes that name their target in the body take `Scoped` and check
    /// it themselves (`scope::require_visible_node`), which is what the second arm allows.
    #[test]
    fn every_node_scoped_route_takes_a_scope_guard() {
        let handlers = registered_handlers();
        let mut checked = 0usize;
        let mut wrong = Vec::new();
        for (method, path, scoping, _) in ROUTES {
            if *scoping != Scoping::NodeScoped {
                continue;
            }
            let Some((file, name)) = handlers.get(&((*method).to_owned(), (*path).to_owned()))
            else {
                continue; // macro-generated or an unparsed registration shape
            };
            let Some(sig) = handler_signature(file, name) else {
                continue;
            };
            checked += 1;
            let guarded = sig.contains("VisibleNode") || sig.contains("Scoped");
            if !guarded {
                wrong.push(format!("{method} {path} → {file}::{name}"));
            }
        }
        assert!(
            checked >= 15,
            "only checked {checked} node-scoped handlers — the parser stopped matching"
        );
        assert!(
            wrong.is_empty(),
            "ledger says NodeScoped but the handler takes no scope guard:\n  {}",
            wrong.join("\n  ")
        );
    }

    /// Same, for the list/aggregate rules: the handler must take `Scoped`.
    #[test]
    fn every_filtered_route_takes_the_scope_extractor() {
        let handlers = registered_handlers();
        let mut checked = 0usize;
        let mut wrong = Vec::new();
        for (method, path, scoping, _) in ROUTES {
            if !matches!(
                scoping,
                Scoping::GroupFiltered | Scoping::PostFiltered | Scoping::Refused(_)
            ) {
                continue;
            }
            let Some((file, name)) = handlers.get(&((*method).to_owned(), (*path).to_owned()))
            else {
                continue;
            };
            let Some(sig) = handler_signature(file, name) else {
                continue;
            };
            checked += 1;
            if !sig.contains("Scoped") {
                wrong.push(format!("{method} {path} → {file}::{name}"));
            }
        }
        assert!(
            checked >= 10,
            "only checked {checked} filtered handlers — the parser stopped matching"
        );
        assert!(
            wrong.is_empty(),
            "ledger says the route is scope-filtered but the handler never asks for the scope:\n  {}",
            wrong.join("\n  ")
        );
    }

    /// Every deliberate exemption states why, in the ledger, where a reviewer sees it.
    ///
    /// Cheap, and the point is not the assertion — it is that `Global` cannot be the variant that
    /// always compiles. Without a required reason it would be, and an unscoped node-returning
    /// endpoint would look reviewed.
    #[test]
    fn every_unscoped_route_states_why() {
        let mut silent = Vec::new();
        for (method, path, scoping, _) in ROUTES {
            let reason = match scoping {
                Scoping::Global(r) | Scoping::Pending(r) | Scoping::Refused(r) => *r,
                _ => continue,
            };
            if reason.trim().len() < 20 {
                silent.push(format!("{method} {path}"));
            }
        }
        assert!(
            silent.is_empty(),
            "these routes opt out of scoping without saying why: {silent:#?}"
        );
    }

    /// **A ratchet.** The `Pending` entries are the scoping work that is designed but not built;
    /// this pins how many there are, so finishing one means lowering the number and adding a new
    /// unscoped endpoint fails until someone either scopes it or argues it down in review.
    ///
    /// Deliberately an equality, not a `<=`: an upper bound lets the count drift down silently and
    /// then quietly absorb a new gap under the old ceiling.
    #[test]
    fn the_unscoped_route_count_only_moves_deliberately() {
        let pending = ROUTES
            .iter()
            .filter(|(_, _, s, _)| matches!(s, Scoping::Pending(_)))
            .count();
        assert_eq!(
            pending, 0,
            "the number of not-yet-scoped routes changed — if you scoped one, lower this; \
             if you added one, scope it instead"
        );
    }

    // ── Every route has a caller, or says why it has none (ADR-150 decision 4(d)) ──────────

    /// Routes the WebUI never calls, and why each one exists anyway.
    ///
    /// The question `CLAUDE.md`'s "Has API Boundary" asks — *is any endpoint dead: defined but
    /// called by neither the WebUI nor documented external automation* — was answered by reading
    /// 300 operations by hand on every `/verify`. This asks it of the tree: a route's OpenAPI
    /// spelling must appear in `web/src` as a path literal (a plain string or a template with
    /// `${…}` in a parameter slot), or its line must be here with a reason.
    ///
    /// **A reason is not a way to keep a route.** The reasons below describe callers that are not
    /// a browser. A route with no caller of any kind is a finding for a person — deleting an
    /// endpoint is an API change (`/release-full` §2a) — and does not belong in this list.
    ///
    /// Note what is *not* here: `POST /api/v1/ingest/webhook/{source_id}` is machine-to-machine
    /// ingest, but `EventSourcesPage` prints the URL for the operator to paste into the device,
    /// so the tree names it and the check is satisfied — a literal that is *shown* counts the
    /// same as one that is *sent*, because both mean the WebUI knows the route exists.
    const ROUTES_WITHOUT_A_WEBUI_CALLER: &[(&str, &str, &str)] = &[
        (
            "GET",
            "/api/v1/system/support-bundle",
            "a script that fetches a bundle in one request, documented in RELEASE_NOTES; the WebUI \
             uses support-files since ADR-297",
        ),
        (
            "GET",
            "/api/v1/metrics/prometheus",
            "a Prometheus server scrapes it over HTTPS with an API token (ADR-044 Inc.4)",
        ),
        (
            "GET",
            "/healthz",
            "liveness probe — compose healthchecks and orchestrators call it, never a browser",
        ),
        (
            "POST",
            "/internal/oxidized/events",
            "the bundled oxidized's hook (ADR-210 stage 3) - oxidized posts each fetch's result \
             with the source token, never a browser",
        ),
        (
            "GET",
            "/internal/oxidized/push",
            "the bundled oxidized's push script (ADR-210 stage 4) - it asks with the source token, \
             never a browser",
        ),
        (
            "POST",
            "/internal/oxidized/push",
            "the bundled oxidized's push script (ADR-210 stage 4) - it reports with the source \
             token, never a browser",
        ),
        (
            "GET",
            "/internal/oxidized/save",
            "the bundled oxidized's save script (ADR-222) - it asks with the source token, never \
             a browser",
        ),
        (
            "POST",
            "/internal/oxidized/save",
            "the bundled oxidized's save script (ADR-222) - it reports with the source token, \
             never a browser",
        ),
        (
            "GET",
            "/internal/oxidized/nodes",
            "the bundled oxidized's HTTP source (ADR-210) - oxidized calls it with the source token, \
             never a browser",
        ),
        (
            "GET",
            "/readyz",
            "readiness probe — the load balancer or orchestrator in front of an HA pair \
             (docker-compose.ha.yml); 200 only on the leader, never a browser",
        ),
        (
            "GET",
            "/api/v1/openapi.json",
            "the contract itself; the WebUI's types are generated from the committed copy \
             (ADR-035), so nothing in the bundle fetches it",
        ),
        (
            "GET",
            "/api/v1/metric-meanings",
            "the WebUI reads the i18n bundle whose English half is generated from the same Rust \
             table (ADR-079 決定 4); the OpenAPI document and `get_config(kind=metric_meanings)` \
             are its documented consumers — see this route's own ledger comment",
        ),
        (
            "PUT",
            "/api/v1/nodes/:node_id/group",
            "the WebUI moved every move to `POST /nodes/move` in ADR-124 Inc.4 and `services/api.ts` \
             says the endpoint stays for external clients that hold it, with no second WebUI \
             client on purpose",
        ),
        (
            "PUT",
            "/api/v1/nodes/:node_id/placement",
            "the same move as its `/group` sibling, one increment later: ADR-124 増分 8 gave \
             `POST /nodes/move` the `before`/`after` hints, so the drag sends one request whether \
             it carries one node or thirty and `services/api.ts` has no client for this route",
        ),
        (
            "GET",
            "/api/v1/topology/links",
            "the network map reads one folder level from `/topology/map` since ADR-191; the flat \
             link list stays for the MCP `get_topology(kind=links)` branch and API clients that \
             page the whole graph",
        ),
        (
            "GET",
            "/api/v1/nodes/inventory",
            "a bulk read for scripts that reconcile the inventory against another system (ADR-249, \
             asked for by a NetBox reconcile job); the WebUI shows the same fields one node at a \
             time from `/nodes/{node_id}`",
        ),
        (
            "GET",
            "/api/v1/nodes/interfaces",
            "a bulk read for scripts that document or draw the network (ADR-289, GitHub issue 71); \
             the WebUI shows one node's ports from `/nodes/{node_id}/interfaces`",
        ),
        (
            "GET",
            "/api/v1/nodes/vlans",
            "a bulk read for scripts that document or draw the network (ADR-289, GitHub issue 71); \
             the WebUI shows one node's VLANs from `/nodes/{node_id}/vlans`",
        ),
    ];

    /// Every production `.ts`/`.tsx` under `web/src`, as `(relative path, text)`.
    ///
    /// Skips the generated `api/` (whose `schema.d.ts` names every path and would make every
    /// route look called) and `*.test.ts` (a test mentioning a path is not a caller).
    fn web_sources() -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).expect("read web/src") {
                let path = entry.expect("dir entry").path();
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_owned();
                if path.is_dir() {
                    if name != "api" {
                        walk(&path, root, out);
                    }
                } else if (name.ends_with(".ts") || name.ends_with(".tsx"))
                    && !name.ends_with(".test.ts")
                {
                    let rel = path
                        .strip_prefix(root)
                        .expect("under root")
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push((rel, std::fs::read_to_string(&path).expect("read source")));
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/src");
        let mut out = Vec::new();
        walk(&root, &root, &mut out);
        out.sort();
        out
    }

    /// Does any source mention this OpenAPI path as a literal the client would send?
    ///
    /// A `{param}` segment matches one path segment of anything — `${id}` in a template literal,
    /// `${encodeURIComponent(name)}`, or a value written out — and the path must end where a
    /// literal would: at a quote, a backtick, a query string, an appended `${…}` (the support
    /// bundle's optional query) or a line end. Without that boundary `/api/v1/nodes` is "called"
    /// wherever `/api/v1/nodes/{node_id}` is, and a dead list route hides behind its own detail
    /// route.
    fn is_called_from(sources: &[(String, String)], openapi_path: &str) -> bool {
        let pattern = openapi_path
            .split('/')
            .map(|seg| {
                if seg.starts_with('{') && seg.ends_with('}') {
                    "[^/'\"`?]+".to_owned()
                } else {
                    regex::escape(seg)
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        let re = regex::Regex::new(&format!("{pattern}(?:['\"`?$]|$)")).expect("a valid pattern");
        sources.iter().any(|(_, text)| re.is_match(text))
    }

    /// The matcher, proven on a positive and a negative before the tree is trusted to it.
    #[test]
    fn the_caller_matcher_sees_a_template_literal_and_refuses_a_prefix_match() {
        let fake = vec![(
            "services/api.ts".to_owned(),
            "get(`/api/v1/nodes/${id}/interfaces?limit=${n}`);\nget('/api/v1/alerts');\n\
             get(`/api/v1/system/support-bundle${qs ? `?${qs}` : ''}`);"
                .to_owned(),
        )];
        assert!(is_called_from(&fake, "/api/v1/nodes/{node_id}/interfaces"));
        assert!(is_called_from(&fake, "/api/v1/alerts"));
        assert!(is_called_from(&fake, "/api/v1/system/support-bundle"));
        // The list route is NOT called just because its detail route is.
        assert!(!is_called_from(&fake, "/api/v1/nodes"));
        assert!(!is_called_from(&fake, "/api/v1/nodes/{node_id}"));
        assert!(!is_called_from(&fake, "/api/v1/zzz"));
    }

    /// **The menu hides a screen exactly when the server would refuse the read that fills it**
    /// (ADR-304).
    ///
    /// `web/src/navAccess.json` says per screen which permissions it takes, and that is a second
    /// copy of something decided in a handler's signature. This reads the signature: the path the
    /// screen names, its `operationId`, `async fn <that>(`, and the guards in its arguments.
    #[test]
    fn every_menu_screen_needs_what_its_read_demands() {
        use crate::api::tests_support::{api_sources, guard_of, handler_args};
        use yagra_common::Permission;
        let menu: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../web/src/navAccess.json"),
            )
            .expect("the menu's permissions"),
        )
        .expect("JSON");
        let doc = serde_json::to_value(super::super::openapi::document()).expect("document");
        let sources = api_sources();
        let mut compared = 0usize;
        for (screen, entry) in menu.as_object().expect("an object") {
            let mut needs: Vec<&str> = entry["needs"]
                .as_array()
                .expect("needs")
                .iter()
                .map(|p| p.as_str().expect("a permission key"))
                .collect();
            let Some(read) = entry["reads"].as_str() else {
                assert!(
                    needs.is_empty(),
                    "{screen} names no read to take {needs:?} from"
                );
                continue;
            };
            // A search is a read sent as a POST, so its words stay out of the web server's log.
            let verb = if read.ends_with("/search") {
                "post"
            } else {
                "get"
            };
            let handler = doc["paths"][read][verb]["operationId"]
                .as_str()
                .unwrap_or_else(|| panic!("{screen} reads {read}, which no {verb} answers"));
            // A fleet-wide flow handler is written by a macro, so its name is not in front of its
            // arguments; the macro's own signature is what it takes.
            let args = handler_args(&sources, handler)
                .or_else(|| {
                    handler
                        .starts_with("get_flow_")
                        .then(|| handler_args(&sources, "$fleet_fn"))?
                })
                .unwrap_or_else(|| panic!("no `async fn {handler}(` under api/"));
            let mut demanded: Vec<&str> = Permission::ALL
                .iter()
                .filter(|p| **p != Permission::View)
                // `SupportAccess` is the one guard that stands for several.
                .filter(|p| {
                    args.contains(guard_of(**p))
                        || (args.contains("SupportAccess")
                            && matches!(
                                p,
                                Permission::ManageSystem
                                    | Permission::ManageCredentials
                                    | Permission::ViewAudit
                            ))
                })
                .map(|p| p.key())
                .collect();
            needs.sort_unstable();
            demanded.sort_unstable();
            assert_eq!(
                needs, demanded,
                "{screen}: navAccess.json on the left, the guard of `{handler}` on the right"
            );
            compared += 1;
        }
        assert!(compared >= 45, "compared only {compared} screens");
    }

    #[test]
    fn every_route_has_a_webui_caller_or_states_why() {
        let sources = web_sources();
        assert!(
            sources.len() > 100,
            "read only {} files under web/src — the walk drifted",
            sources.len()
        );
        assert!(ROUTES.len() > 150, "the ledger has {} routes", ROUTES.len());

        let mut uncalled = Vec::new();
        for (method, path, _, _) in ROUTES {
            let openapi = super::super::route_path::to_openapi(path);
            let exempt = ROUTES_WITHOUT_A_WEBUI_CALLER
                .iter()
                .any(|(m, p, _)| m == method && p == path);
            if !exempt && !is_called_from(&sources, &openapi) {
                uncalled.push(format!("{method} {openapi}"));
            }
        }
        assert!(
            uncalled.is_empty(),
            "no path literal in web/src reaches these routes. If a caller that is not a browser \
             exists, add the route to ROUTES_WITHOUT_A_WEBUI_CALLER with what calls it; if none \
             does, this is a dead endpoint to report, not to exempt: {uncalled:#?}"
        );
    }

    /// The exemption list is an exemption list, so it needs the same hygiene as the others: every
    /// entry names a route the ledger serves, gives a reason, and is still uncalled — a route that
    /// gained a WebUI caller leaves the list, so the list never becomes a place for stale claims.
    #[test]
    fn every_uncalled_route_exemption_is_still_true() {
        let sources = web_sources();
        for (method, path, why) in ROUTES_WITHOUT_A_WEBUI_CALLER {
            assert!(
                ROUTES.iter().any(|(m, p, _, _)| m == method && p == path),
                "ROUTES_WITHOUT_A_WEBUI_CALLER names `{method} {path}`, which the ledger does not \
                 serve"
            );
            assert!(
                why.trim().len() >= 20,
                "`{method} {path}` is exempt without saying what calls it"
            );
            let openapi = super::super::route_path::to_openapi(path);
            assert!(
                !is_called_from(&sources, &openapi),
                "`{method} {path}` is exempt as having no WebUI caller, but web/src now names it — \
                 drop the entry"
            );
        }
    }

    // ── The MCP column, checked against the tool source (ADR-042) ─────────────

    /// Tools with no REST counterpart, and why.
    ///
    /// This lives here rather than under `mcp/tools/` on purpose: "which surface answers what" is this
    /// file's subject, and a second list over there would be a second ledger.
    const MCP_ONLY_TOOLS: &[(&str, &str)] = &[(
        "flow_fanout",
        "per-source fan-out (distinct destinations and destination ports per source, for scan and \
         worm triage) is an aggregation no REST endpoint exposes, so no route line can claim it",
    )];

    /// How many routes are recorded as an MCP gap (ADR-042).
    ///
    /// **Deliberately an equality, not a `<=`** — an upper bound lets the count drift down silently
    /// and then absorb a new gap under the old ceiling. Same reasoning as
    /// `the_unscoped_route_count_only_moves_deliberately`, with one difference: `Scoping::Pending`
    /// sits at 0 because scoping is finished, while this starts high and falls per increment.
    ///
    /// The number counts **routes**, where the v0.1.20 audit that prompted ADR-042 counted
    /// **capabilities** (~30). One capability is routinely 2–4 routes — neighbours is 2, Meraki is
    /// 3 — so the two figures are not meant to reconcile.
    ///
    /// **Since I3b the remaining ones are the `/stream/*` SSE routes (five since ADR-019 Inc.2 added
    /// `/stream/config`), and they are a different kind
    /// of number.** Every earlier value was a backlog that the next increment would spend down;
    /// this one is not, because MCP declares `enable_tools()` and there is no subscription
    /// transport to write a tool against. It stays `Pending` rather than becoming `Exempt` because
    /// it is a missing capability rather than a decision — but nothing is planned to move it, so a
    /// reader should not take a non-zero count as work in flight.
    const MCP_PENDING: usize = 5;

    #[test]
    fn every_named_mcp_tool_exists() {
        let tools = declared_mcp_tools();
        assert!(
            tools.len() >= 34,
            "only parsed {} #[tool] declarations — the parser drifted",
            tools.len()
        );

        let mut named = 0usize;
        let mut missing = Vec::new();
        for (method, path, _, mcp) in ROUTES {
            let Mcp::Tool(name) = mcp else { continue };
            named += 1;
            if !tools.contains(*name) {
                missing.push(format!("{method} {path} → {name}"));
            }
        }
        // The second floor is the load-bearing one. Without it, mass-converting `Tool(…)` lines to
        // `Pending(…)` to make a build green would leave this test passing while the gap silently
        // grew — which is the exact regression the column exists to prevent. Raise it as increments
        // land; it is a floor, so shipping tools never trips it.
        assert!(
            named >= 100,
            "only {named} ledger lines name a tool — the column is being emptied"
        );
        assert!(
            missing.is_empty(),
            "the ledger names a tool the mcp/tools/ surface does not declare:\n  {}",
            missing.join("\n  ")
        );
    }

    /// The other direction, and the more interesting failure: **a tool ships while its route's
    /// ledger line still says `Pending`**, so the gap count never falls and nobody notices the work
    /// is done.
    #[test]
    fn every_mcp_tool_is_claimed_by_a_route_or_declared_mcp_only() {
        let claimed: std::collections::BTreeSet<&str> = ROUTES
            .iter()
            .filter_map(|(_, _, _, m)| match m {
                Mcp::Tool(n) => Some(*n),
                _ => None,
            })
            .collect();
        let orphans: Vec<_> = declared_mcp_tools()
            .into_iter()
            .filter(|t| {
                !claimed.contains(t.as_str()) && !MCP_ONLY_TOOLS.iter().any(|(n, _)| n == t)
            })
            .collect();
        assert!(
            orphans.is_empty(),
            "these tools exist but no ledger line names them — if a route one answers still says \
             Pending, flip it (and lower MCP_PENDING); if it genuinely has no REST counterpart, add \
             it to MCP_ONLY_TOOLS with a reason: {orphans:?}"
        );
    }

    /// The MCP-only list is an exemption list, so it needs the same hygiene as the others:
    /// its entries must still exist, and each must say why.
    #[test]
    fn the_mcp_only_list_stays_current() {
        let tools = declared_mcp_tools();
        for (name, reason) in MCP_ONLY_TOOLS {
            assert!(
                tools.contains(*name),
                "MCP_ONLY_TOOLS names `{name}`, which the mcp/tools/ surface no longer declares"
            );
            assert!(
                reason.trim().len() >= 20,
                "MCP_ONLY_TOOLS entry `{name}` does not say why it has no REST counterpart"
            );
        }
    }

    #[test]
    fn the_mcp_gap_only_moves_deliberately() {
        let pending = ROUTES
            .iter()
            .filter(|(_, _, _, m)| matches!(m, Mcp::Pending(_)))
            .count();
        assert_eq!(
            pending, MCP_PENDING,
            "the number of reads with no MCP tool changed — if you shipped a tool, flip its ledger \
             line to Mcp::Tool and lower MCP_PENDING; if you added a read endpoint, give it a tool \
             or argue the Pending up in review"
        );
    }

    /// Mirror of `every_unscoped_route_states_why`, for the fourth column.
    #[test]
    fn every_mcp_exemption_states_why() {
        let mut silent = Vec::new();
        for (method, path, _, mcp) in ROUTES {
            let reason = match mcp {
                Mcp::Exempt(r) | Mcp::Pending(r) => *r,
                Mcp::Tool(_) => continue,
            };
            if reason.trim().len() < 20 {
                silent.push(format!("{method} {path}"));
            }
        }
        assert!(
            silent.is_empty(),
            "these routes opt out of MCP without saying why: {silent:#?}"
        );
    }

    /// The one shared exemption is for **writes**. Pasting it onto a GET is how this column dies:
    /// it is the only spelling that requires no thought, so it is the only one that needs a guard.
    ///
    /// Note what this does *not* assert: that no non-GET route may be `Pending`. Reads wearing POST
    /// are real here — `POST /analysis/jobs` and `POST /rca` change no configuration — and they
    /// belong in the gap count like any other read.
    #[test]
    fn the_write_exemption_is_only_used_on_writes() {
        let wrong: Vec<_> = ROUTES
            .iter()
            .filter(|(m, _, _, mcp)| *m == "GET" && *mcp == NO_MCP_WRITE)
            .map(|(m, p, _, _)| format!("{m} {p}"))
            .collect();
        assert!(
            wrong.is_empty(),
            "these reads are marked with the read-only-surface exemption, which is for writes; \
             give them a tool or their own reason: {wrong:#?}"
        );
    }
}
