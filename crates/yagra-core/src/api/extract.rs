// SPDX-License-Identifier: AGPL-3.0-only
//! Auth and availability guards as axum extractors.
//!
//! A guard you must remember to write is a guard you can forget to write. These were hand-copied
//! prologues at the top of nearly every handler — 154 `let Some(admin) = st.admin.as_ref() else {
//! return unavailable(); };`, 106 `if let Some(resp) = authorize(&st, &headers, …) { return resp; }`
//! and 77 `require_view(…)` — which meant omitting one was a silent authorization hole rather than a
//! compile error. Worse, they had drifted out of order: 101 handlers checked skeleton-mode
//! availability *before* authenticating and 46 authenticated first, so the same anonymous request
//! got `503 admin_unavailable` from one endpoint and `401 unauthorized` from the next.
//!
//! As extractors the guard is part of the handler's *signature*: a handler that takes
//! [`RequireManageUsers`] cannot run unauthorized, and one that takes [`Admin`] cannot run in
//! skeleton mode. Extractors run in argument order, and every guarded handler lists its permission
//! guard before [`Admin`], so the ordering question is answered once, here:
//!
//! **authenticate first, then report availability.** An unauthenticated caller learns only that it
//! is unauthenticated — never which subsystems this deployment happens to have configured.

use super::{ApiError, ApiState};
use axum::{
    async_trait,
    extract::FromRequestParts,
    http::{request::Parts, HeaderMap},
};
use std::sync::Arc;
use yagra_common::{Permission, TokenSurface};

/// Extract the `Authorization: Bearer <token>` value, if present.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// May *this* request be served without a credential (ADR-123 decision 5)?
///
/// Three conditions, all required, and each is a way the old `bool` was too broad:
///
/// 1. **No bearer at all.** A caller presenting a credential goes through the normal path, so an
///    expired token is answered `401` rather than being quietly upgraded to anonymous access — and
///    a Viewer scoped to one group never gets the whole fleet back because the deployment happens
///    to be public. (The old check ignored the header entirely; only `Scoped` looked.)
/// 2. **The switch is on and this route is on the public board's allow-list.** Not "this is a read"
///    — the previous implementation opened all 76 `RequireView` endpoints, which is how the node
///    list and the event log were public on a deployment that only meant to show one board.
/// 3. **The route pattern is known.** `MatchedPath` is the pattern axum resolved, never the
///    concrete path — and in axum 0.7 it is the pattern as *registered*
///    (`/api/v1/nodes/:node_id/interfaces`), not the OpenAPI document’s `{node_id}`. Its absence
///    — a request that matched no route, or a nested router that did not record one — is refused
///    rather than guessed at: the allow-list is keyed by pattern, and comparing a concrete path
///    against it would silently never match anyway.
///
///    🚨 That last sentence describes the failure this check had for its whole first increment,
///    one level up: the allow-list was built from the OpenAPI spelling and compared against this
///    one, so every parameterized route was refused however the board was composed. The
///    conversion now happens where the table is read (`public_access::widget_route_table`).
///    ⚠️ It cannot be checked from *this* module: `MatchedPath`’s constructor is private to
///    axum, so parts built by hand never carry one and every test here is structurally blind
///    to condition 3. The pair that covers it drives the real router and lives with the
///    feature — `api::public_dashboard`’s `…opens_the_parameterized_route…` and its refusing
///    twin.
pub(crate) fn public_route_allowed(parts: &Parts, st: &ApiState) -> bool {
    if bearer(&parts.headers).is_some() {
        return false;
    }
    let Some(matched) = parts.extensions.get::<axum::extract::MatchedPath>() else {
        return false;
    };
    crate::api::public_access::current(&st.public_access)
        .allows(parts.method.as_str(), matched.as_str())
}

/// What a valid bearer token turned out to be.
///
/// Two credentials reach `/api/v1` now: an interactive **session** from `POST /auth/login`, and a
/// long-lived **API token** owned by an account. They authenticate the same routes but are not
/// interchangeable — an API token has no interactive identity, so anything account-scoped
/// ([`Caller`]) is closed to it, and it may not administer users.
#[derive(Clone)]
pub(crate) enum Authenticated {
    /// An interactive login.
    Session(yagra_auth::auth::Session),
    /// A personal access token, resolved together with the account it acts as.
    Token(yagra_auth::apitokens::TokenAuth),
}

impl Authenticated {
    /// Role and scope, however the caller authenticated.
    pub(crate) fn principal(&self) -> &yagra_common::Principal {
        match self {
            Self::Session(s) => &s.principal,
            Self::Token(t) => &t.principal,
        }
    }

    /// How this caller is written into the audit log.
    pub(crate) fn audit_actor(&self) -> String {
        match self {
            Self::Session(s) => s.username.clone(),
            Self::Token(t) => t.audit_actor(),
        }
    }
}

/// Resolve the request's bearer token **once**, for everything downstream.
///
/// Session tokens verify in memory, so the guards used to resolve one independently in every
/// extractor and again in `audit_mw` and nobody noticed the repetition. An API token is a database
/// round-trip, which makes repetition both wasteful and — worse — divergent: `audit_mw` looked
/// bearers up in the *session* store alone, so a mutating call authenticated by a token would have
/// been recorded as anonymous. One resolution, stashed in the request extensions, keeps the actor
/// and the authorization decision reading the same credential.
///
/// This deliberately **does not reject**. A missing or invalid token leaves the extension absent and
/// the extractors answer `401`/`403` in their own order, so the "authenticate before reporting
/// availability" rule (`api-conventions.md`) stays where it is enforced today.
pub(crate) async fn resolve_auth(st: &ApiState, headers: &HeaderMap) -> Option<Authenticated> {
    let token = bearer(headers)?;
    if yagra_auth::apitokens::is_api_token_shape(token) {
        // API tokens live in PostgreSQL, so they exist in live mode only.
        let admin = st.admin.as_ref()?;
        return admin
            .api_tokens
            .verify(token, TokenSurface::Rest)
            .await
            .map(Authenticated::Token);
    }
    st.sessions.lookup(token).map(Authenticated::Session)
}

/// The caller's audit label, resolved earlier in the request by [`resolve_auth`].
pub(crate) fn current_actor(parts: &Parts) -> Option<String> {
    parts
        .extensions
        .get::<Authenticated>()
        .map(Authenticated::audit_actor)
}

/// Who to record on a row this handler writes — a report definition's author, an analysis job's
/// requester, an RCA's asker.
///
/// A handler argument rather than a `HeaderMap` plus a lookup, for the reason the rest of this
/// module exists: the lookup used to read the *session* store directly, so the same call made with
/// an API token recorded nobody. Taking the resolved answer means a handler cannot ask the wrong
/// question.
///
/// Never rejects — authorization is the `Require*` guard's job, and a public-dashboard read has no
/// actor to name. `None` is "we genuinely do not know", which callers render as they see fit.
pub struct Actor(pub Option<String>);

#[async_trait]
impl FromRequestParts<ApiState> for Actor {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &ApiState) -> Result<Self, Self::Rejection> {
        Ok(Self(current_actor(parts)))
    }
}

/// Permissions an API token may never exercise, however privileged its owner.
///
/// Minting a token is a user-management act — it hands out an identity. A token that could mint
/// another would be able to issue its own successor, which quietly defeats both expiry and the
/// owner binding: revoke the credential you know about and the one it made lives on. So user
/// administration stays something a person does while signed in.
///
/// Reading a credential back is here for a different reason (ADR-210): a token is unattended and
/// copyable, so one that could reveal would let whoever holds it walk off with every device login
/// in a loop, and the audit log would name only the token's owner. A person reads a secret, one
/// at a time, while signed in.
///
/// Saving a device's configuration (ADR-222 decision 5) for the same reason: it is the one write
/// Yagra makes to a device, and a person makes it, one device at a time.
const TOKEN_DENIED_PERMISSIONS: [Permission; 3] = [
    Permission::ManageUsers,
    Permission::RevealCredentials,
    Permission::SaveDeviceConfig,
];

/// What a token is told when [`TOKEN_DENIED_PERMISSIONS`] refuses it.
fn token_denied_message(perm: Permission) -> &'static str {
    match perm {
        Permission::RevealCredentials => {
            "an API token cannot read a credential back — sign in to do this"
        }
        Permission::SaveDeviceConfig => {
            "an API token cannot save a device's configuration — sign in to do this"
        }
        _ => "an API token cannot administer users — sign in to do this",
    }
}

/// The permission a [`Require`] guard demands. Implemented by the marker types below so the
/// permission is part of the handler's type, visible in its signature.
pub trait RequiredPermission: Send + Sync + 'static {
    const PERMISSION: Permission;
    /// When true, the guard is skipped in public-dashboard mode (read-only endpoints are open).
    /// Only [`ViewPerm`] sets this — a write must stay authenticated on a public deployment.
    const OPEN_ON_PUBLIC_DASHBOARD: bool = false;
}

/// Read access. Granted to every role, and skipped entirely in public-dashboard mode.
pub struct ViewPerm;
impl RequiredPermission for ViewPerm {
    const PERMISSION: Permission = Permission::View;
    const OPEN_ON_PUBLIC_DASHBOARD: bool = true;
}

/// Manage user accounts and roles.
pub struct ManageUsersPerm;
impl RequiredPermission for ManageUsersPerm {
    const PERMISSION: Permission = Permission::ManageUsers;
}

/// Change monitoring configuration: inventory writes, bindings, thresholds, and operator actions
/// like an out-of-schedule poll. The broadest write permission in the vocabulary.
///
/// Held by Operator and up since ADR-057 — before that it was Admin-only, which made an operator
/// unable to add a node. Anything that changes the *deployment* rather than what it watches takes
/// [`ManageSystemPerm`] instead; the two are the halves this one used to be.
pub struct ManageConfigPerm;
impl RequiredPermission for ManageConfigPerm {
    const PERMISSION: Permission = Permission::ManageConfig;
}

/// Change the deployment itself, or send its data somewhere else (ADR-057).
///
/// The test for this marker rather than [`ManageConfigPerm`] is **not** "is it dangerous" — plenty
/// of `ManageConfig` writes are (deleting a node loses its history). It is *what the act touches*:
/// forwarding and notification delivery send content — log bodies, which routinely carry
/// credentials — off the box; TLS, upgrade, retention, the AI provider, the configuration bundle,
/// the support bundle and the poller inventory change the deployment rather than the monitoring it
/// performs. An operator runs the monitoring; an administrator owns the deployment.
pub struct ManageSystemPerm;
impl RequiredPermission for ManageSystemPerm {
    const PERMISSION: Permission = Permission::ManageSystem;
}

/// React to an alert now — close an event alert, run a Troubleshoot analysis or an RCA. An
/// operational reaction rather than a configuration change; the name predates ADR-233/234.
pub struct AckAlertsPerm;
impl RequiredPermission for AckAlertsPerm {
    const PERMISSION: Permission = Permission::AckAlerts;
}

/// Open or close maintenance windows — planned suppression.
pub struct ManageMaintenancePerm;
impl RequiredPermission for ManageMaintenancePerm {
    const PERMISSION: Permission = Permission::ManageMaintenance;
}

/// Create, edit or remove stored monitoring credentials.
///
/// Its own permission rather than `ManageConfig`: these are the SNMP communities, SNMPv3 USM
/// documents and device logins the whole fleet is polled with, so holding them is a strictly
/// larger power than editing what gets polled.
pub struct ManageCredentialsPerm;
impl RequiredPermission for ManageCredentialsPerm {
    const PERMISSION: Permission = Permission::ManageCredentials;
}

/// Read a stored device credential's secret back in plaintext (ADR-210).
///
/// Its own permission rather than [`ManageCredentialsPerm`]: replacing a secret and reading one
/// back are different trusts — an Operator holds the first, only an Admin the second (ADR-210
/// stage 8). API tokens never hold it
/// ([`TOKEN_DENIED_PERMISSIONS`]).
pub struct RevealCredentialsPerm;
impl RequiredPermission for RevealCredentialsPerm {
    const PERMISSION: Permission = Permission::RevealCredentials;
}

/// Save a device's running configuration as its startup configuration (ADR-222). Admin only, and
/// never an API token ([`TOKEN_DENIED_PERMISSIONS`]).
pub struct SaveDeviceConfigPerm;
impl RequiredPermission for SaveDeviceConfigPerm {
    const PERMISSION: Permission = Permission::SaveDeviceConfig;
}

/// Read the audit log — who did what, across the whole system, including actions taken in domains
/// the caller cannot otherwise see. Its own permission rather than `ManageConfig` for that reason.
pub struct ViewAuditPerm;
impl RequiredPermission for ViewAuditPerm {
    const PERMISSION: Permission = Permission::ViewAudit;
}

/// A handler argument that proves the caller holds `P`. Rejects with `401` when there is no valid
/// session and `403` when the session's role lacks the permission.
pub struct Require<P: RequiredPermission>(pub std::marker::PhantomData<P>);

/// Read-gated: open in public-dashboard mode, otherwise any authenticated role.
pub type RequireView = Require<ViewPerm>;
/// Write-gated on user administration.
pub type RequireManageUsers = Require<ManageUsersPerm>;
/// Write-gated on monitoring configuration.
pub type RequireManageConfig = Require<ManageConfigPerm>;
/// Write-gated on the deployment itself, and on anything that leaves it.
pub type RequireManageSystem = Require<ManageSystemPerm>;
/// Gated on reacting to an alert now (see [`AckAlertsPerm`]).
pub type RequireAckAlerts = Require<AckAlertsPerm>;
/// Gated on maintenance-window management.
pub type RequireManageMaintenance = Require<ManageMaintenancePerm>;
/// Gated on managing stored monitoring credentials.
pub type RequireManageCredentials = Require<ManageCredentialsPerm>;
/// Gated on reading a stored credential's secret back.
pub type RequireRevealCredentials = Require<RevealCredentialsPerm>;
/// Gated on reading the audit log.
pub type RequireViewAudit = Require<ViewAuditPerm>;
/// Gated on saving a device's configuration.
pub type RequireSaveDeviceConfig = Require<SaveDeviceConfigPerm>;

#[async_trait]
impl<P: RequiredPermission> FromRequestParts<ApiState> for Require<P> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        if P::OPEN_ON_PUBLIC_DASHBOARD && public_route_allowed(parts, st) {
            return Ok(Self(std::marker::PhantomData));
        }
        let Some(auth) = parts.extensions.get::<Authenticated>() else {
            return Err(ApiError::unauthorized());
        };
        // An API token is refused the user-administration and reveal permissions before its role
        // is even consulted, so an Admin-role token is still not a way to mint another credential
        // or to read one back.
        if matches!(auth, Authenticated::Token(_))
            && TOKEN_DENIED_PERMISSIONS.contains(&P::PERMISSION)
        {
            return Err(ApiError::forbidden_code(
                "token_not_permitted",
                token_denied_message(P::PERMISSION),
            ));
        }
        if auth.principal().can(P::PERMISSION) {
            Ok(Self(std::marker::PhantomData))
        } else {
            Err(ApiError::forbidden())
        }
    }
}

/// The caller's authenticated **session** — for handlers that need *who* is asking, not merely
/// whether they may.
///
/// Deliberately **not** open in public-dashboard mode, unlike [`RequireView`]: an endpoint scoped to
/// "this account" (My Dashboard) has no meaning without an account, and an anonymous public-mode
/// visitor would otherwise share one nameless layout with every other visitor.
///
/// For the same reason it is closed to an **API token**. A token is an unattended credential: it has
/// an owner, but no interactive identity to scope a saved layout to, and no person present to be
/// asked. The handlers that take this — a personal dashboard, "who am I", the issuer recorded on a
/// new token — are all things a script has no business doing on someone's behalf, so a token gets a
/// typed `403` rather than a silent stand-in identity.
///
/// It demands only [`Permission::View`], so a handler needing a stronger permission *and* the
/// username lists its `Require*` guard first and this second.
pub struct Caller(pub yagra_auth::auth::Session);

#[async_trait]
impl FromRequestParts<ApiState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &ApiState) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Authenticated>() {
            Some(Authenticated::Session(s)) if s.principal.can(Permission::View) => {
                Ok(Self(s.clone()))
            }
            Some(Authenticated::Session(_)) => Err(ApiError::forbidden()),
            Some(Authenticated::Token(_)) => Err(ApiError::forbidden_code(
                "session_required",
                "this endpoint identifies the signed-in account, so an API token cannot use it",
            )),
            None => Err(ApiError::unauthorized()),
        }
    }
}

/// The live write side. Extracting it replaces the `let Some(admin) = st.admin.as_ref() else {…}`
/// prologue: a handler that needs the inventory/credential stores simply takes this, and skeleton
/// mode rejects it with `503 admin_unavailable` before the body runs.
///
/// List it *after* a `Require*` guard in the argument list so an unauthenticated caller cannot use
/// the 503-vs-401 difference to probe which subsystems a deployment has configured.
pub struct Admin(pub Arc<super::AdminState>);

#[async_trait]
impl FromRequestParts<ApiState> for Admin {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        st.admin
            .as_ref()
            .map(|a| Self(a.clone()))
            .ok_or_else(ApiError::admin_unavailable)
    }
}

impl std::ops::Deref for Admin {
    type Target = super::AdminState;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The OIDC provider store — present only when this deployment persists SSO configuration.
///
/// Its own extractor rather than a field read inside each handler, for the same reason as [`Admin`]:
/// six handlers each opened with the identical `let Some(oidc) = st.oidc.as_ref() else { … }`, and
/// the one that forgets it does not fail to compile.
pub struct Oidc(pub Arc<yagra_auth::oidc::OidcRepo>);

#[async_trait]
impl FromRequestParts<ApiState> for Oidc {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        st.oidc
            .as_ref()
            .map(|o| Self(o.clone()))
            .ok_or_else(ApiError::admin_unavailable)
    }
}

impl std::ops::Deref for Oidc {
    type Target = yagra_auth::oidc::OidcRepo;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The WebUI's TLS certificate store (ADR-044) — absent only in skeleton mode.
pub struct WebTls(pub Arc<crate::certs::webtls::WebTlsRepo>);

#[async_trait]
impl FromRequestParts<ApiState> for WebTls {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        st.webtls
            .as_ref()
            .map(|t| Self(t.clone()))
            .ok_or_else(ApiError::admin_unavailable)
    }
}

impl std::ops::Deref for WebTls {
    type Target = crate::certs::webtls::WebTlsRepo;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The bus's TLS certificate store (ADR-065) — absent only in skeleton mode.
pub struct BusTls(pub Arc<crate::certs::bus_cert::BusTlsRepo>);

#[async_trait]
impl FromRequestParts<ApiState> for BusTls {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        st.bus_tls
            .as_ref()
            .map(|t| Self(t.clone()))
            .ok_or_else(ApiError::admin_unavailable)
    }
}

impl std::ops::Deref for BusTls {
    type Target = crate::certs::bus_cert::BusTlsRepo;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The migration-history reader behind the upgrade view (ADR-050) — absent only in skeleton mode.
pub struct Upgrade(pub Arc<yagra_ops::upgrade::UpgradeRepo>);

#[async_trait]
impl FromRequestParts<ApiState> for Upgrade {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        st.upgrade
            .as_ref()
            .map(|u| Self(u.clone()))
            .ok_or_else(ApiError::admin_unavailable)
    }
}

impl std::ops::Deref for Upgrade {
    type Target = yagra_ops::upgrade::UpgradeRepo;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The LDAP/AD directory store — present only when this deployment persists directory
/// configuration (ADR-041).
///
/// The twin of [`Oidc`], and used only by the three Settings handlers. **`POST /auth/login`
/// deliberately does not take it**: this rejects with a 503 when absent, so putting it in that
/// signature would make every deployment without a directory unable to log in at all. That handler
/// reads `st.ldap` directly, because absence there is a normal branch rather than an error.
pub struct Ldap(pub Arc<yagra_auth::ldap::LdapRepo>);

#[async_trait]
impl FromRequestParts<ApiState> for Ldap {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        st.ldap
            .as_ref()
            .map(|l| Self(l.clone()))
            .ok_or_else(ApiError::admin_unavailable)
    }
}

impl std::ops::Deref for Ldap {
    type Target = yagra_auth::ldap::LdapRepo;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The passive-event engine — present only when event ingestion is configured.
///
/// Its own extractor for the same reason as [`Admin`]: four handlers opened with the identical
/// `let Some(engine) = st.event_engine.as_ref() else { … }`.
pub struct Events(pub Arc<crate::events::EventEngine>);

#[async_trait]
impl FromRequestParts<ApiState> for Events {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        st.event_engine
            .as_ref()
            .map(|e| Self(e.clone()))
            .ok_or_else(ApiError::admin_unavailable)
    }
}

impl std::ops::Deref for Events {
    type Target = crate::events::EventEngine;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The caller's resolved group-visibility scope (ADR-014), for a handler that lists or aggregates
/// node-associated data.
///
/// Taking this proves the handler *asked*; what it does with the answer is still its own business,
/// which is why the route ledger records a scoping rule per endpoint and a test checks the two
/// agree. Extracting it and then ignoring it is the one failure this cannot catch on its own.
///
/// Gated like [`RequireView`], **not** like [`Caller`]: an anonymous visitor reaching a route the
/// public board opened resolves to [`NodeScope::All`]. Making this the stricter of the two would
/// take the public dashboard offline rather than scope it.
///
/// ⚠️ Since ADR-123 that is narrower than it sounds. The anonymous caller only gets here at all if
/// [`public_route_allowed`] said this exact route is on the board's allow-list, so "all nodes" is
/// bounded by what the admin put on the board — a fleet-wide summary widget, not a way to page
/// through the inventory. There is deliberately no per-group public scope: see
/// [`crate::api::public_access`]'s property 2.
pub struct Scoped(pub super::scope::NodeScope);

/// Whether the caller may read notification routing (`ManageSystem`, ADR-057), for a `View` read
/// that carries routing facts beside what anyone may see: the channels an alert about a site goes
/// to (ADR-262 decision 9) are named only to a caller who could read the rules that send there.
/// Never refuses; an anonymous or public-board caller reads `false`.
pub struct ReadsRouting(pub bool);

#[async_trait]
impl FromRequestParts<ApiState> for ReadsRouting {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &ApiState) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<Authenticated>().is_some_and(
            |auth| auth.principal().can(Permission::ManageSystem),
        )))
    }
}

/// Whether the caller may read the audit log (`ViewAudit`), for an answer that quotes it beside what
/// the caller may see: an AI explanation names who made a change only to them (ADR-172 increment 3).
/// Never refuses.
pub struct ReadsAudit(pub bool);

#[async_trait]
impl FromRequestParts<ApiState> for ReadsAudit {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &ApiState) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<Authenticated>().is_some_and(
            |auth| auth.principal().can(Permission::ViewAudit),
        )))
    }
}

#[async_trait]
impl FromRequestParts<ApiState> for Scoped {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        if public_route_allowed(parts, st) {
            return Ok(Self(super::scope::NodeScope::All));
        }
        // Read the credential `resolve_auth_mw` already resolved, exactly like `Require<P>` — never
        // the session store directly. This asked `st.sessions.authorize` at first, which meant an
        // **API token** — a credential the REST edge accepts — resolved to nothing here, so every
        // endpoint taking this guard answered `401` to a token that `Require<P>` had just accepted.
        // The same mistake `audit_mw` made and the reason this extension exists: one resolution per
        // request, read by everything that needs an answer about the caller.
        let Some(auth) = parts.extensions.get::<Authenticated>() else {
            return Err(ApiError::unauthorized());
        };
        if !auth.principal().can(Permission::View) {
            return Err(ApiError::forbidden());
        }
        Ok(Self(super::scope::resolve(st, auth.principal()).await?))
    }
}

impl std::ops::Deref for Scoped {
    type Target = super::scope::NodeScope;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A `:node_id` path parameter the caller is allowed to see, for a handler addressing one node.
///
/// **Out of scope answers `404 node_not_found`, not `403`.** A 403 confirms the node exists, which
/// turns every per-node route into an id-enumeration oracle for a scoped operator — and node ids
/// are the handles that appear in alerts, MCP tools and RCA requests, so they are guessable from
/// things a scoped user legitimately holds. 404 is also the answer this API already gives when the
/// inventory cannot answer at all (`api/nodes.rs`), so the WebUI's existing branch is unchanged.
///
/// Visibility is resolved from the alert engine's fleet-wide node metadata rather than a query, so
/// this costs a hash lookup. A node the snapshot has not seen yet is treated as **not** visible —
/// see [`crate::alerts::AlertManager::node_folder_group`].
///
/// Carries no value on purpose. It is a **proof**, not an accessor: every handler that takes it
/// already extracts the id it needs from its own `Path` (often as part of a multi-param tuple), and
/// a second copy of the same id in the signature is one more thing that can be used instead of the
/// one that was parsed. `_visible: VisibleNode` in an argument list reads as what it is — the guard
/// ran.
pub struct VisibleNode;

#[async_trait]
impl FromRequestParts<ApiState> for VisibleNode {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        let Scoped(scope) = Scoped::from_request_parts(parts, st).await?;
        // `Path` reads the captured params out of the request extensions without consuming them,
        // so a handler may still extract its own `Path<…>` (including a multi-param tuple).
        let params =
            axum::extract::Path::<std::collections::HashMap<String, String>>::from_request_parts(
                parts, st,
            )
            .await
            .map(|p| p.0)
            .unwrap_or_default();
        // A route with no `:node_id`, or an unparseable one, is a mistake rather than a request to
        // honour — fail closed with the same 404 rather than waving it through. The route ledger's
        // `every_node_scoped_route_takes_the_visible_node_extractor` is what catches it at build
        // time; this is the runtime backstop.
        let node = params
            .get("node_id")
            .and_then(|v| uuid::Uuid::parse_str(v).ok())
            .map(yagra_common::NodeId::from)
            .ok_or_else(|| ApiError::not_found("node_not_found", "no such node"))?;
        if scope.allows_node(st, node) {
            Ok(Self)
        } else {
            Err(ApiError::not_found(
                "node_not_found",
                format!("no node {}", node.as_uuid()),
            ))
        }
    }
}

/// Proof that this core currently holds HA leadership (ADR-016).
///
/// Some pipelines exist only in the leader process: the event engine's persist and action channels
/// are drained by leader-only writers, and its active-alert map is fed by the leader-only event
/// pipeline. Serving those on a standby is not merely useless — ingesting there enqueues to a
/// channel nobody drains, which eventually blocks, and closing there acts on an empty map and
/// reports success. So the guard is a correctness requirement, not an optimization.
///
/// Answers `503 not_leader`, which `/readyz` lets a load balancer resolve to the right core.
pub struct Leader;

#[async_trait]
impl FromRequestParts<ApiState> for Leader {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        if st.is_leader.load(std::sync::atomic::Ordering::Acquire) {
            Ok(Self)
        } else {
            Err(ApiError::not_leader())
        }
    }
}

/// How many fleet-scale list reads may run at once (ADR-125).
///
/// Each one takes **four PostgreSQL connections concurrently** (`build_node_summaries`) from a pool
/// whose default is 20 and which the scheduler sweep and result ingest share. Eight seats is 32
/// concurrent connection requests at the peak — enough to queue, nowhere near the 5-second
/// `acquire_timeout` that turns a slow page into a 500.
const LIST_SEATS: usize = 8;

/// How long a request waits for a seat before being turned away. Short on purpose: the point is to
/// shed load quickly rather than to hold a caller open, and the browser's own queue is what smooths
/// the retry.
const LIST_SEAT_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Process-wide, because the resource it protects is process-wide — the one PostgreSQL pool every
/// core store shares. (`api/scope.rs` used to keep its folder-tree cache the same way; ADR-178
/// moved it onto `GroupRepo`, because a cache holds one database's contents and this holds none.)
static LIST_SEMAPHORE: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(LIST_SEATS));

/// A seat at the fleet-scale list reads. Held for the length of the handler and released when it
/// returns, because the permit lives in the extracted value.
///
/// 🚨 **This is deliberately NOT a `tower` layer over the router.** `/stream/*` and the alert SSE
/// hold a connection open for an hour (`web/nginx.conf` sets `proxy_read_timeout 1h`), so a
/// `ConcurrencyLimitLayer` on `/api/v1` would let a handful of subscribers occupy every permit
/// permanently and the whole API would stop answering. A `TimeoutLayer` would sever them outright.
/// The seats belong on the two handlers that are expensive and bounded, not on the surface.
///
/// ⚠️ **Why this exists when the WebUI already limits itself**: an N-1 WebUI still fires one request
/// per open folder, and nothing stops another client — or a script — from doing the same. A client
/// fix is not a server guarantee (`api-conventions.md`: an unbounded top-N is a DoS vector).
pub(crate) struct ListSlot(#[allow(dead_code)] tokio::sync::SemaphorePermit<'static>);

#[async_trait]
impl FromRequestParts<ApiState> for ListSlot {
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, _: &ApiState) -> Result<Self, Self::Rejection> {
        match tokio::time::timeout(LIST_SEAT_WAIT, LIST_SEMAPHORE.acquire()).await {
            // The semaphore is never closed — it is a `static` with no owner to close it — so the
            // inner error is unreachable. Treated as "busy" rather than unwrapped: a panic in an
            // extractor takes the connection down, and this one guards a hot path.
            Ok(Ok(permit)) => Ok(Self(permit)),
            Ok(Err(_)) | Err(_) => Err(ApiError::unavailable(
                "list_busy",
                "too many inventory reads in flight — retry shortly",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests_support::{private_state, public_state};
    use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
    use yagra_common::{Principal, Role, Scope};

    fn parts_with(token: Option<&str>) -> Parts {
        let mut headers = HeaderMap::new();
        if let Some(t) = token {
            headers.insert(
                axum::http::header::AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {t}")).unwrap(),
            );
        }
        let mut req = Request::new(());
        *req.headers_mut() = headers;
        req.into_parts().0
    }

    /// Request parts as a guard actually sees them: with the bearer already resolved into the
    /// extension, the way `resolve_auth_mw` does for every real request.
    ///
    /// The guards read that extension rather than the header, so parts carrying only an
    /// `Authorization` header are — correctly — anonymous. Building them through the same resolution
    /// the router uses keeps these tests testing the guard rather than the fixture.
    async fn resolved(st: &ApiState, token: Option<&str>) -> Parts {
        let mut parts = parts_with(token);
        if let Some(auth) = resolve_auth(st, &parts.headers).await {
            parts.extensions.insert(auth);
        }
        parts
    }

    /// A token-authenticated caller, without a database. `resolve_auth` needs `admin` for that, and
    /// these tests run in skeleton mode — so the resolution is injected directly, which is also the
    /// only way to exercise the token branch of the guards in a unit test at all.
    fn token_parts(role: Role, name: &str) -> Parts {
        let mut parts = parts_with(None);
        parts
            .extensions
            .insert(Authenticated::Token(yagra_auth::apitokens::TokenAuth {
                token_name: name.to_owned(),
                owner_username: "svc-ci".to_owned(),
                principal: Principal::new(role, Scope::All),
            }));
        parts
    }

    #[tokio::test]
    async fn a_request_with_no_matched_route_is_refused_even_on_a_public_deployment() {
        // ⚠️ This test used to read "view is open on a public dashboard", and asserted exactly
        // that: a bare `Parts` was admitted by `RequireView` whenever the deployment was public.
        // ADR-123 made that false on purpose — the anonymous surface is now keyed by **route**, so
        // a request whose route axum did not resolve has nothing to look up and is refused.
        //
        // It cannot be written the other way round here: `MatchedPath`'s constructor is private to
        // axum, so a test cannot hand one to an extractor. That is the same shape ADR-113 hit with
        // `rmcp::Peer`, and the same answer applies — the positive case is tested through the real
        // router, in `api/public_dashboard.rs` and `public_access.rs`. What stays testable at this
        // level is the refusal, and it is the half that must not regress.
        let public = public_state();
        let err = RequireView::from_request_parts(&mut parts_with(None), &public)
            .await
            .err()
            .expect("a request with no matched route has no allow-list entry to match");
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);

        let private = private_state();
        let err = RequireView::from_request_parts(&mut parts_with(None), &private)
            .await
            .err()
            .expect("a private deployment must not serve reads anonymously");
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_bearer_token_never_takes_the_anonymous_path() {
        // Condition 1 of `public_route_allowed`, and the one the old `bool` did not have: a caller
        // presenting a credential is answered by the normal path. Without this, an **expired**
        // token on a public deployment would be silently upgraded to anonymous access instead of
        // being told to sign in again — and a group-scoped Viewer would get `NodeScope::All` back
        // through `Scoped`, which is an ADR-014 scope escape.
        let public = public_state();
        let mut parts = parts_with(Some("nonsense-token"));
        assert!(!public_route_allowed(&parts, &public));
        let err = RequireView::from_request_parts(&mut parts, &public)
            .await
            .err()
            .expect("an unresolvable bearer must be refused, not treated as anonymous");
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_write_guard_stays_closed_even_on_a_public_dashboard() {
        // The public-dashboard escape hatch is for reads only — a write must never be anonymous.
        let public = public_state();
        let err = RequireManageUsers::from_request_parts(&mut parts_with(None), &public)
            .await
            .err()
            .expect("public-dashboard mode must not open write endpoints");
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_role_without_the_permission_is_403_not_401() {
        let st = private_state();
        let token = st.sessions.issue(
            uuid::Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        // The viewer authenticates fine (View passes) but cannot administer accounts. The two
        // failures must stay distinguishable: 401 means "who are you", 403 means "not allowed".
        assert!(
            RequireView::from_request_parts(&mut resolved(&st, Some(&token)).await, &st)
                .await
                .is_ok()
        );
        let err =
            RequireManageUsers::from_request_parts(&mut resolved(&st, Some(&token)).await, &st)
                .await
                .err()
                .expect("a viewer must not pass ManageUsers");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn caller_demands_a_real_session_even_on_a_public_dashboard() {
        // Ported from `require_session_gates_on_a_real_token`, which this extractor replaced.
        // "My Dashboard" is per-account, so unlike `RequireView` it stays closed in public mode —
        // otherwise every anonymous visitor would read and write one shared, nameless layout.
        let public = public_state();
        let err = Caller::from_request_parts(&mut parts_with(None), &public)
            .await
            .err()
            .expect("an account-scoped endpoint has no meaning without an account");
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);

        // A valid bearer yields the session, which is what scopes the layout to a username.
        let st = private_state();
        let token = st.sessions.issue(
            uuid::Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        let caller = Caller::from_request_parts(&mut resolved(&st, Some(&token)).await, &st)
            .await
            .expect("a valid token authorizes");
        assert_eq!(caller.0.username, "viewer1");
    }

    #[tokio::test]
    async fn admin_rejects_in_skeleton_mode() {
        let st = public_state();
        let err = Admin::from_request_parts(&mut parts_with(None), &st)
            .await
            .err()
            .expect("skeleton mode has no write side");
        assert_eq!(err.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.code(), "admin_unavailable");
    }

    // An API token authenticates the REST surface like a session does — that is the point of the
    // change. It reaches reads and ordinary writes on its (capped) role.
    #[tokio::test]
    async fn an_api_token_authorizes_reads_and_ordinary_writes() {
        let st = private_state();
        assert!(
            RequireView::from_request_parts(&mut token_parts(Role::Viewer, "ro"), &st)
                .await
                .is_ok()
        );
        assert!(
            RequireManageConfig::from_request_parts(&mut token_parts(Role::Admin, "ci"), &st)
                .await
                .is_ok(),
            "an admin-role token may reconfigure monitoring — what REST automation is for"
        );
        // And the role still gates it: a viewer token is read-only, exactly like a viewer session.
        let err =
            RequireManageConfig::from_request_parts(&mut token_parts(Role::Viewer, "ro"), &st)
                .await
                .err()
                .expect("a viewer token must not write");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    // Every guard must resolve the caller from the *same* credential. `Scoped` asked the session
    // store directly, so an API token — which `Require<P>` had just accepted — resolved to nothing
    // and every scoped endpoint (most of the read surface) answered 401 to it. Nothing caught it:
    // both guards were individually correct, and the sessions-only tests never presented a token.
    #[tokio::test]
    async fn a_token_resolves_a_scope_like_a_session_does() {
        let st = private_state();
        let scoped = Scoped::from_request_parts(&mut token_parts(Role::Viewer, "ro"), &st)
            .await
            .expect("an API token must reach a scoped read, not 401");
        assert!(
            scoped.0.is_all(),
            "an unrestricted token resolves to unrestricted visibility"
        );
        // A session reaches it too, and an anonymous caller still does not.
        let token = st.sessions.issue(
            uuid::Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "viewer1",
        );
        assert!(
            Scoped::from_request_parts(&mut resolved(&st, Some(&token)).await, &st)
                .await
                .is_ok()
        );
        let err = Scoped::from_request_parts(&mut parts_with(None), &st)
            .await
            .err()
            .expect("anonymous is refused on a private deployment");
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
    }

    // The one power a token never gets, however privileged its owner: minting another. Without this
    // an admin-role token could issue its own successor, and revoking the credential you know about
    // would leave the one it made behind.
    #[tokio::test]
    async fn an_api_token_cannot_administer_users_even_as_admin() {
        let st = private_state();
        let err = RequireManageUsers::from_request_parts(&mut token_parts(Role::Admin, "ci"), &st)
            .await
            .err()
            .expect("user administration is closed to tokens");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert_eq!(err.code(), "token_not_permitted");
    }

    // ADR-210: a token cannot read a credential back either, though its role could — a person
    // reads a secret, one at a time, while signed in. The message names the act it refused.
    #[tokio::test]
    async fn an_api_token_cannot_reveal_a_credential_even_as_admin() {
        let st = private_state();
        let err =
            RequireRevealCredentials::from_request_parts(&mut token_parts(Role::Admin, "ci"), &st)
                .await
                .err()
                .expect("reading a credential back is closed to tokens");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert_eq!(err.code(), "token_not_permitted");
        assert_eq!(
            token_denied_message(Permission::RevealCredentials),
            "an API token cannot read a credential back — sign in to do this"
        );
    }

    // Account-scoped endpoints have no meaning for an unattended credential. 403 rather than 401:
    // the caller *is* authenticated, it is simply not a person.
    #[tokio::test]
    async fn caller_is_closed_to_an_api_token() {
        let st = private_state();
        let err = Caller::from_request_parts(&mut token_parts(Role::Admin, "ci"), &st)
            .await
            .err()
            .expect("a token has no interactive identity");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert_eq!(err.code(), "session_required");
    }

    // Audit attribution has to name both the account and the credential. The account alone cannot
    // be told from an interactive login; the token alone loses who is answerable for it.
    #[tokio::test]
    async fn a_token_is_audited_by_its_owner_and_its_label() {
        let parts = token_parts(Role::Operator, "grafana");
        assert_eq!(
            current_actor(&parts).as_deref(),
            Some("svc-ci (token:grafana)")
        );

        let st = private_state();
        let token = st.sessions.issue(
            uuid::Uuid::new_v4(),
            Principal::new(Role::Viewer, Scope::All),
            "alice",
        );
        let session_parts = resolved(&st, Some(&token)).await;
        assert_eq!(current_actor(&session_parts).as_deref(), Some("alice"));

        // No credential, no actor — `audit_mw` renders that as the anonymous marker.
        assert_eq!(current_actor(&parts_with(None)), None);
    }

    /// 🚨 **A limiter with only passing examples is indistinguishable from no limiter.** This drives
    /// both directions: seats are handed out up to the budget, and the request past it is turned
    /// away with the typed 503 rather than queued forever (ADR-125).
    ///
    /// ⚠️ The permits are taken from the process-wide `static`, so this test holds every seat in the
    /// binary while it runs. It releases them before returning; a test that acquired one and left
    /// it would starve any other test that later needs one.
    #[tokio::test(start_paused = true)]
    async fn the_seats_are_finite_and_the_overflow_is_shed() {
        let st = private_state();

        let mut held = Vec::new();
        for i in 0..LIST_SEATS {
            let mut parts = parts_with(None);
            held.push(
                ListSlot::from_request_parts(&mut parts, &st)
                    .await
                    .unwrap_or_else(|_| panic!("seat {i} of {LIST_SEATS} should be free")),
            );
        }

        // One more than the budget: the wait elapses (time is paused, so this is instant and not a
        // real half-second) and the caller is told, in the shape the UI can branch on.
        let mut parts = parts_with(None);
        let err = ListSlot::from_request_parts(&mut parts, &st)
            .await
            .err()
            .expect("the seat past the budget must be refused");
        assert_eq!(err.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.code(), "list_busy");

        // Releasing one lets the next caller straight through — the limiter sheds, it does not latch.
        held.pop();
        let mut parts = parts_with(None);
        assert!(ListSlot::from_request_parts(&mut parts, &st).await.is_ok());
    }
}
