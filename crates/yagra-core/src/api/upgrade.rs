// SPDX-License-Identifier: AGPL-3.0-only
//! What this deployment is running, and how far back it can be taken — Settings ▸ Upgrade (ADR-050).
//!
//! One read and two writes. The read answers three questions a closed-network operator otherwise
//! cannot ask at all: which binary is *actually* running, how much schema this database carries,
//! and whether returning to an earlier version is still possible. The writes hand a release to the
//! privileged updater — by tag from a registry, or as an uploaded archive for a site that can reach
//! no registry at all.
//!
//! **`ManageSystem`, not `View`, on the read.** The obvious reading is that a version number is a
//! health counter, and ADR-050 first said so. It is not: this answers with build provenance, the
//! registry the updater pulls from, resolved digests and the store images the target compose pins.
//! That is deployment configuration, which is exactly the argument `mcp/folded.rs` already records
//! for putting the `forwarding` section behind the same permission rather than `View`, and the same
//! bar `/settings/tls` sits at. (It read `ManageConfig` until ADR-057 split that permission; the
//! bar did not move, the name did — `ManageConfig` is now Operator-held.)
//!
//! **Provenance stops being bundle-only here.** `source_ref` and `build_profile` distinguish a
//! release build from a `/flashdeploy` build of the same commit, and until now the only way to read
//! them was a support bundle behind three permissions. A green pipeline has shipped a stale binary
//! in this repository before (ADR-036); the commit alone does not settle the question, so the
//! answer needs to be reachable without taking an archive. `GET /api/v1/version` keeps its
//! contract — public, one field — deliberately untouched.

use async_trait::async_trait;
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, FromRequestParts, Query, State},
    http::{request::Parts, StatusCode},
    routing::{get, post},
    Json, Router,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use utoipa::OpenApi;

use super::error::{ApiError, ApiResult};
use super::extract::{Admin, Caller, Leader, RequireManageSystem, Upgrade};
use super::{AdminState, ApiState};
use yagra_ops::upgrade::{AvailableVersions, BundleError, Command, RunStatus, SchemaState};

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(OpenApi)]
#[openapi(paths(
    get_upgrade,
    apply_upgrade,
    check_upgrades,
    align_pollers,
    upload_bundle,
    set_upgrade_enabled
))]
pub(super) struct Doc;

/// The upgrade routes, merged into `/api/v1` by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/system/upgrade",
            get(get_upgrade).post(apply_upgrade),
        )
        .route("/api/v1/system/upgrade/check", post(check_upgrades))
        .route("/api/v1/system/upgrade/pollers", post(align_pollers))
        .route(
            "/api/v1/system/upgrade/enabled",
            axum::routing::put(set_upgrade_enabled),
        )
        .merge(
            Router::new()
                .route("/api/v1/system/upgrade/bundle", post(upload_bundle))
                // Its own sub-router so the disabled limit reaches this route and nothing else.
                // The body is a multi-gigabyte image archive streamed straight to disk, so axum's
                // 2 MiB default would refuse it before the handler ran. The real bound is
                // `YAGRA_UPGRADE_BUNDLE_MAX_BYTES`, enforced chunk by chunk as the bytes land,
                // ahead of a free-space check made before any of them do.
                .layer(DefaultBodyLimit::disable()),
        )
}

/// The authorization both write paths require, as one extractor.
///
/// `ManageSystem`: an upgrade replaces the process that holds the KEK, installs a new composition
/// and restarts the deployment — the definition of changing the deployment rather than the
/// monitoring it performs. `Leader` because two cores must not both rewrite the compose project.
///
/// One type rather than three parameters repeated on each handler, so the rule and its **order**
/// are written once: permissions first, availability after, which is what keeps an unauthenticated
/// caller from learning whether this core is the leader.
///
/// 🚨 **This pair used to read `ManageConfig` *and* `ManageCredentials`**, with a note saying the
/// conjunction bought nothing while both resolved to Admin and existed for the day they came
/// apart. ADR-057 is that day — it moved both down to Operator, so leaving the conjunction here
/// would have handed every operator the upgrade button. The note was right, and re-reading it was
/// the only thing that caught it: nothing here fails to compile when a permission changes hands.
pub(crate) struct UpgradeWrite;

#[async_trait]
impl FromRequestParts<ApiState> for UpgradeWrite {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        RequireManageSystem::from_request_parts(parts, st).await?;
        Leader::from_request_parts(parts, st).await?;
        Ok(Self)
    }
}

/// The authorization for asking the updater to re-read the registry.
///
/// The same `ManageSystem` as [`UpgradeWrite`], and no longer weaker than it. It once differed by
/// omitting `ManageCredentials`, which distinguished "installs nothing" from "replaces the process
/// holding the KEK" — a distinction ADR-057 dissolved by making both halves of that conjunction
/// Operator-held. The endpoint is still what it was: it refreshes the cache `GET` serves, so
/// whoever can see the upgrade page can update what they are seeing, and that page is now
/// `ManageSystem`.
///
/// `Leader` stays. Two cores sharing a hand-off volume must not both write a request file, and a
/// standby has no business talking to the registry on the deployment's behalf.
pub(crate) struct UpgradeCheck;

#[async_trait]
impl FromRequestParts<ApiState> for UpgradeCheck {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &ApiState) -> Result<Self, Self::Rejection> {
        RequireManageSystem::from_request_parts(parts, st).await?;
        Leader::from_request_parts(parts, st).await?;
        Ok(Self)
    }
}

/// Which binary is running.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct RunningBuild {
    /// The crate version this core was compiled from.
    core_version: String,
    /// The commit the image was built from (`/etc/yagra-source-ref`); `null` outside a container.
    source_ref: Option<String>,
    /// `release` or `ci-fast` (`/etc/yagra-build-profile`); `null` outside a container.
    // The pair matters together: a release and a flash build of the same commit are different
    // binaries sharing a source ref (ADR-036).
    build_profile: Option<String>,
    /// The container's hostname, which is how a replica identifies itself in the logs.
    hostname: Option<String>,
    /// Seconds since this process started.
    uptime_seconds: u64,
}

/// Whether the privileged updater container is deployed, and whether it is alive.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct UpdaterInfo {
    /// Whether this deployment has an upgrade mechanism at all — that is, whether the host wired
    /// the hand-off directory in. `false` describes how the deployment was installed rather than
    /// anything that went wrong: upgrading from the WebUI needs a container composition that
    /// carries the privileged updater alongside core, so a native installation, or a composition
    /// that does not ship it, cannot offer it. The command-line upgrade path is unaffected.
    installed: bool,
    /// Whether the updater has ever reported. Meaningful only where `installed` is true, and there
    /// it means the container is missing or has not finished starting — a fault, not a property of
    /// the deployment.
    present: bool,
    /// Whether its last report is recent enough for it to be considered alive.
    // `installed` → `present` → `fresh` narrow in that order, and each boundary is one the operator
    // acts on differently: nothing to run here / it should be running and is not / it ran and
    // stopped. Collapsing any pair would make the UI guess which of two situations it is in.
    fresh: bool,
    /// The image repository it is pinned to. Fixed by the host environment and not settable over
    /// this API.
    repo: Option<String>,
    /// Unix seconds of its last report.
    last_seen: Option<i64>,
    /// How often it re-checks the registry, in seconds.
    check_interval_secs: Option<u64>,
    /// Whether it will install an uploaded image archive. Off unless the host's compose file turns
    /// it on — it is the only path that can bring an image this deployment never named onto the
    /// host, so it is gated separately from the mechanism as a whole (ADR-050 Increment 3).
    allow_bundle: bool,
    /// The largest archive core will accept, in bytes. Present whenever `allow_bundle` is, so the
    /// UI can refuse an oversized file before spending an hour uploading it.
    bundle_max_bytes: Option<u64>,
    /// Whether the sidecar has seen the switch turned off. Distinct from `upgrade_enabled`, which
    /// is what this deployment *stored*: while the two disagree the change has not reached the
    /// sidecar yet, which takes at most one of its beats.
    paused: bool,
}

/// The state of the upgrade mechanism and of this deployment's schema.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct UpgradeStatusResponse {
    /// Whether an upgrade can be requested from here — the updater is deployed, alive, **and** the
    /// operator's switch is on. When `false`, this response describes only what is installed.
    enabled: bool,
    /// The operator's switch, as stored by this deployment. Separate from `enabled`, which also
    /// depends on the updater being alive: this one says what was *chosen*, and it is what the
    /// toggle in Settings ▸ Upgrade reflects.
    upgrade_enabled: bool,
    /// The updater container's own state.
    updater: UpdaterInfo,
    /// The running build.
    current: RunningBuild,
    /// Applied migrations and the compatibility floor they imply.
    schema: SchemaState,
    /// Releases the updater last saw in the registry; `null` when it has never looked. Carries the
    /// raw list and why it may be empty — `offers` is the part a page should render.
    available: Option<AvailableVersions>,
    /// The moves this deployment could make, each with its direction and whether it is allowed.
    /// Excludes the running version. Empty when the updater has found nothing.
    offers: Vec<yagra_ops::upgrade::ReleaseOffer>,
    /// The most recent run, finished or in flight; `null` when none has ever been requested.
    last_run: Option<RunStatus>,
    /// Everything this deployment is made of — core and every poller — with what each runs and
    /// whether an upgrade can move it (ADR-051 Inc.6).
    ///
    /// Replaces the two fields that answered the same question from opposite ends (`pollers`, which
    /// said who an upgrade carried and who it stranded, and `poller_alignment`, which said who was
    /// off core's build). They were views of one table and could disagree about which poller a row
    /// was; a selection dialog needs the table.
    ///
    /// **There is no "nobody asked" state here.** The old `pollers` field was `null` until the
    /// central updater named its own compose project, because without that list core cannot tell a
    /// co-located poller from a remote one. That is now a property of a *row* (`co_located`), so a
    /// deployment with no central updater still gets a full list — and still gets the button, since
    /// aligning remote sites touches nothing on this host.
    components: Vec<yagra_ops::upgrade::ComponentRow>,
    /// The poller convergence this core is running, or the last one it ran; `null` when it has run
    /// none (ADR-051 Inc.6).
    ///
    /// **The half of an upgrade that had no progress at all.** core's own run reports through
    /// `last_run` and ends at `verify`; everything after that — a site pulling over a WAN link, one
    /// container recreated at a time per pool — was invisible, so an operator who pressed the button
    /// watched a page that did not change for as long as half an hour.
    ///
    /// Kept after it finishes, which is what puts **"this site did not come back"** on a screen for
    /// the first time: a site killed by its own upgrade drops off the live registry, so it used to
    /// vanish from the list and the deployment reported itself aligned.
    ///
    /// ⚠️ In memory, so a core restart loses it — and under HA only the leader has one.
    poller_convergence: Option<yagra_ops::poller_upgrade::Convergence>,
}

/// A request to move this deployment to a particular release.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct ApplyUpgrade {
    /// The release tag to move to, e.g. `v0.2.2`. Must be a published release tag; the repository
    /// it is fetched from is fixed by the deployment and cannot be set here.
    target_tag: String,
    /// Whether to replace core, the WebUI and the co-located poller — everything in core's own
    /// compose project. Defaults to **true**, which is what a request that omits it has always
    /// meant, so an older client and the MCP surface keep working unchanged.
    ///
    /// `false` moves only the pollers named below, and then `target_tag` must be the version this
    /// core is already running: N/N-1 promises new-core-with-old-poller and says nothing about the
    /// reverse (ADR-009), so a poller may not be sent to a release core has not reached.
    #[serde(default = "yes")]
    include_core: bool,
    /// Which remote-site pollers to move. **Absent means every poller that can move**, which is
    /// what this route did before the field existed; an empty array means none.
    ///
    /// That distinction is the reason this is nullable rather than a plain list: `[]` and "not
    /// specified" have to be different answers, or unchecking every row would silently upgrade the
    /// whole fleet.
    ///
    /// Ids that name nothing are ignored. Core is not addressable here — it is moved by
    /// `include_core`, so naming it in this list does nothing.
    #[serde(default)]
    pollers: Option<Vec<String>>,
}

/// `serde(default)` needs a function, and the default for `include_core` is not `bool`'s.
const fn yes() -> bool {
    true
}

/// The release tag for the version this core is running.
///
/// 🚨 A *running version* is spelled bare (`0.3.4`); a *release tag* carries the `v` (`v0.3.4`).
/// The difference is invisible everywhere on this side: `movable_to`, `version_matches` and the
/// WebUI's `rowPlan` all strip the prefix before comparing, so a bare value crosses the whole core
/// without meeting anything that objects. The poller's validator is the first thing that does, and
/// it refuses — after the run has been accepted, opened a window and started reporting progress.
///
/// Both doors build the tag here rather than trusting the spelling that arrived, so a caller cannot
/// choose one the far end will not accept.
fn own_release_tag() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

/// The accepted run.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct RunAccepted {
    /// Correlation id for this run; it appears on the status the updater writes.
    id: String,
    /// The release the run targets.
    target_tag: String,
    /// Always `null` since ADR-050 Inc.9: the fleet-wide maintenance window is no longer opened
    /// when the run is accepted, but when it reaches its restart, after the backup. The field is
    /// kept so a client that reads it still parses the response.
    maintenance_window_id: Option<String>,
}

/// What this deployment is running, and how far back it can be taken.
#[utoipa::path(
    get, path = "/api/v1/system/upgrade", tag = "system",
    responses(
        (status = 200, description = "The running build, the applied schema, and the compatibility floor", body = UpgradeStatusResponse),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no metadata store", body = super::error::ErrorBody),
    ),
)]
async fn get_upgrade(
    _guard: RequireManageSystem,
    upgrade: Upgrade,
    admin: Admin,
    State(st): State<ApiState>,
) -> ApiResult<Json<UpgradeStatusResponse>> {
    upgrade_status(
        &upgrade,
        st.started,
        &yagra_ops::upgrade::poller_builds(&*admin.coordinator),
    )
    .await
    .map(Json)
    .map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "read the migration history",
            "failed to read the migration history",
        )
    })
}

/// The updater sidecar's own state, from its heartbeat.
///
/// Split out of [`upgrade_status`] because the relocation page asks exactly the same question
/// about exactly the same container (ADR-121): it is one sidecar, and two screens describing its
/// health from two hand-written copies would eventually describe it differently.
pub(crate) fn updater_info(
    upgrade: &yagra_ops::upgrade::UpgradeRepo,
    beat: Option<&yagra_ops::upgrade::UpdaterHeartbeat>,
    fresh: bool,
) -> UpdaterInfo {
    UpdaterInfo {
        installed: upgrade.installed(),
        present: beat.is_some(),
        fresh,
        repo: beat.map(|h| h.repo.clone()),
        last_seen: beat.map(|h| h.written_at),
        check_interval_secs: beat.map(|h| h.check_interval_secs),
        allow_bundle: beat.is_some_and(|h| h.allow_bundle),
        bundle_max_bytes: beat
            .filter(|h| h.allow_bundle)
            .map(|_| upgrade.bundle_max_bytes()),
        paused: beat.is_some_and(|h| h.paused),
    }
}

/// The body of [`get_upgrade`], shared with `get_system_health(section="upgrade")`.
///
/// Split out rather than duplicated so the MCP surface answers with the REST route's own type —
/// which is what lets `mcp/folded.rs` check this branch's schema against the published contract
/// instead of against a hand-built canary (ADR-042).
pub(crate) async fn upgrade_status(
    upgrade: &yagra_ops::upgrade::UpgradeRepo,
    started: std::time::SystemTime,
    fleet: &[yagra_ops::upgrade::PollerBuild],
) -> anyhow::Result<UpgradeStatusResponse> {
    let schema = upgrade.schema_state().await?;
    let switched_on = upgrade.enabled().await;
    let available = upgrade.available();
    let p = yagra_ops::support_bundle::provenance(started);
    let beat = upgrade.heartbeat();
    let now = super::util::now_unix_s();
    let fresh = beat.as_ref().is_some_and(|h| {
        yagra_ops::upgrade::heartbeat_is_fresh(h.written_at, h.check_interval_secs, now)
    });
    // Whether the central updater has named the pollers in its own compose project. `None` is not
    // "no co-located poller" — it is "core cannot tell", which is why co-location is a property of a
    // row rather than a shape of the whole answer (ADR-051 Inc.6).
    let local = beat.as_ref().and_then(|h| h.local_pollers.as_ref());
    let mechanism_ready = beat.is_some() && fresh && switched_on;
    let components = yagra_ops::upgrade::components(
        fleet,
        local.map(Vec::as_slice),
        p.core_version,
        mechanism_ready,
    );
    Ok(UpgradeStatusResponse {
        enabled: mechanism_ready,
        upgrade_enabled: switched_on,
        updater: updater_info(upgrade, beat.as_ref(), fresh),
        current: RunningBuild {
            core_version: p.core_version.to_owned(),
            source_ref: p.source_ref,
            build_profile: p.build_profile,
            hostname: p.hostname,
            uptime_seconds: p.uptime_seconds,
        },
        available: available.clone(),
        offers: yagra_ops::upgrade::release_offers(
            available.as_ref().map_or(&[], |a| a.releases.as_slice()),
            p.core_version,
            schema.compat.as_ref(),
            // Only pollers this operation leaves behind can be stranded on an unsupported version,
            // and an unreported project means an empty slice — the gate stays open rather than
            // guessing (see `PollerUpgradePlan`).
            &components
                .iter()
                .filter(|r| r.kind == yagra_ops::upgrade::ComponentKind::Poller && !r.upgradable)
                .filter_map(|r| r.version.clone())
                .collect::<Vec<_>>(),
        ),
        components,
        poller_convergence: yagra_ops::poller_upgrade::snapshot(),
        schema,
        last_run: upgrade.last_run(),
    })
}

/// Move this deployment to a different release.
///
/// Hands the request to the privileged updater container and returns immediately — the work
/// outlives this process, which restarts partway through. Poll `GET` for the outcome.
#[utoipa::path(
    post, path = "/api/v1/system/upgrade", tag = "system",
    request_body = ApplyUpgrade,
    responses(
        (status = 202, description = "Accepted; the updater will carry it out", body = RunAccepted),
        (status = 400, description = "Not a published release tag", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "A run is already in flight", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no updater (`upgrade_unsupported`), the mechanism is switched off (`upgrade_disabled`), the updater is not running (`upgrade_unavailable`), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn apply_upgrade(
    _auth: UpgradeWrite,
    admin: Admin,
    caller: Option<Caller>,
    State(st): State<ApiState>,
    Json(body): Json<ApplyUpgrade>,
) -> ApiResult<(StatusCode, Json<RunAccepted>)> {
    let tag = body.target_tag.trim();
    let now = super::util::now_unix_s();
    let by = caller.map_or_else(|| "unknown".to_owned(), |c| c.0.username.clone());
    let id = yagra_ops::upgrade::new_run_id();

    if !body.include_core {
        // Pollers only. Nothing on this host restarts, so the central updater is not needed — and
        // demanding it would refuse the operation on exactly the deployments that have remote sites
        // and no updater of their own. This is why the `Upgrade` extractor is not in the signature:
        // absence is a normal branch here, the same judgement `POST /auth/login` makes about
        // `Ldap`.
        if tag.trim_start_matches('v') != env!("CARGO_PKG_VERSION") {
            return Err(ApiError::bad_request(
                "core_not_on_target",
                "a poller may only be moved to the release this core is running; upgrade core first",
            ));
        }
        // The check above is v-agnostic on purpose — it asks *which release*, and the WebUI holds
        // that as core's running version, which is spelled without the `v`. What goes on the bus
        // must be the tag, so shadow the caller's spelling here and let nothing below reach it.
        let tag = own_release_tag();
        let bus = st.upgrade_bus.clone().ok_or_else(|| {
            ApiError::unavailable(
                "bus_unavailable",
                "this deployment has no bus, so no poller can be reached",
            )
        })?;
        start_convergence(&admin, bus, &tag, &id, &by, body.pollers.as_deref()).await?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(RunAccepted {
                id,
                target_tag: tag,
                // None, and not a failure to open one: no container on this host is recreated, so
                // there is nothing here to silence.
                maintenance_window_id: None,
            }),
        ));
    }

    let upgrade = st.upgrade.clone().ok_or_else(ApiError::admin_unavailable)?;
    preflight(&upgrade, tag, now).await?;
    // 🚨 Record the selection **before** handing the request over, because after that this process
    // has seconds to live. The core that converges the pollers is the one that comes back, and
    // without this file it recomputes the targets itself — moving the very rows the operator
    // unchecked. Best effort: a failure here costs the selection, not the upgrade, and losing it
    // degrades to "move every poller that can move", which is what this route did before the field
    // existed.
    if let Some(sel) = body.pollers.as_deref() {
        if let Err(e) = upgrade.write_poller_selection(&id, sel) {
            tracing::warn!(
                error = %e, run = %id,
                "could not record which pollers this upgrade may move; every poller that can move will be upgraded"
            );
        }
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(dispatch(&upgrade, &admin, Command::Apply, &id, tag, &by, now).await?),
    ))
}

/// Ask the updater to re-read the registry's release list now.
///
/// The list is otherwise refreshed on the sidecar's own clock — every 24 hours by default — so the
/// hour a release is published is the hour the picker is guaranteed to be out of date. Accepted and
/// carried out asynchronously; the answer arrives as a newer `available.written_at` on `GET`.
///
/// Changes nothing about this deployment: no image is installed, no container restarts, and the
/// repository queried is fixed by the host, not by this request.
#[utoipa::path(
    post, path = "/api/v1/system/upgrade/check", tag = "system",
    responses(
        (status = 202, description = "Accepted; the updater will re-read the registry within a few seconds"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "An upgrade is already in flight", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no updater (`upgrade_unsupported`), the mechanism is switched off (`upgrade_disabled`), the updater is not running (`upgrade_unavailable`), or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn check_upgrades(_auth: UpgradeCheck, upgrade: Upgrade) -> ApiResult<StatusCode> {
    let now = super::util::now_unix_s();
    reachable(&upgrade, now).await?;
    // Not through `dispatch`: that opens the fleet-wide maintenance window first, because core is
    // about to stop. Nothing stops here — and a window opened for a refresh would never be closed,
    // since `settle_finished_run` waits on a `status.json` this command deliberately never writes.
    // The fleet would go silent for the 900-second bound over a button that reads a tag list.
    //
    // That is not left to discipline: `dispatch` needs `Admin` for the maintenance repo, and this
    // handler does not take one. Routing this through it means adding a parameter, which is a
    // decision rather than an oversight.
    upgrade
        .request(
            Command::Refresh,
            &yagra_ops::upgrade::new_run_id(),
            None,
            "",
            now,
        )
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "ask the updater to re-read the registry",
                "failed to ask the updater to re-read the registry",
            )
        })?;
    Ok(StatusCode::ACCEPTED)
}

/// What an align request set in motion.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct AlignAccepted {
    /// Correlation id, shared with every site's own audit line for this operation.
    id: String,
    /// The release every target is being moved to — this core's own build.
    target_tag: String,
    /// The pollers commands were published for, in the order the queues will take them, and what
    /// each was running when the button was pressed.
    ///
    /// **No progress here, deliberately**: nothing has reached a site yet, so any report these
    /// pollers carry belongs to an earlier run and echoing it would put a stale "installing" in the
    /// acknowledgement of a command that has only just been published. Poll
    /// `GET /api/v1/system/upgrade` for how each site is getting on.
    pollers: Vec<yagra_ops::upgrade::PollerLag>,
    /// Pools that will have no live poller for the length of one recreate. Named so an operator
    /// reads it before the alert does; not a refusal (ADR-051 decision 13).
    dark_pools: Vec<String>,
}

/// Bring every self-upgrading poller onto this core's build.
///
/// The half of ADR-051 that was missing: commands went out only as the tail of core's own upgrade,
/// so a site stood up afterwards — or one that failed and was fixed, or one that only enabled its
/// updater today — stayed on its old build until the *next* release. This is the same convergence,
/// with an operator as its trigger instead of a finished run.
///
/// **core is not touched.** No image is pulled here, no container of this deployment restarts, and
/// no maintenance window opens: the work happens at the sites, one poller at a time per pool, and
/// `pool_coverage` is what would notice if a pool went quiet. That is also why this route does not
/// take the [`Upgrade`] extractor — a deployment with no central updater at all can still align its
/// remote sites.
///
/// ⚠️ **A poller ahead of this core is moved back.** That is the point rather than an oversight:
/// N/N-1 promises new-core-with-old-poller and says nothing about the reverse (ADR-009), so a
/// poller ahead of core is the unsupported skew. Pollers hold no state, so it costs a recreate.
#[utoipa::path(
    post, path = "/api/v1/system/upgrade/pollers", tag = "system",
    responses(
        (status = 202, description = "Accepted; the pollers are converging, one at a time per pool", body = AlignAccepted),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "A poller convergence is already running (`convergence_in_flight`), or every poller is already on this build (`pollers_aligned`)", body = super::error::ErrorBody),
        (status = 503, description = "This core is not the leader, or this deployment has no bus (`bus_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn align_pollers(
    _guard: RequireManageSystem,
    _leader: Leader,
    admin: Admin,
    caller: Option<Caller>,
    State(st): State<ApiState>,
) -> ApiResult<(StatusCode, Json<AlignAccepted>)> {
    let bus = st.upgrade_bus.clone().ok_or_else(|| {
        ApiError::unavailable(
            "bus_unavailable",
            "this deployment has no bus, so no poller can be reached",
        )
    })?;
    let tag = own_release_tag();
    let id = yagra_ops::upgrade::new_run_id();
    let by = caller.map_or_else(|| "unknown".to_owned(), |c| c.0.username.clone());
    // No selection: this route is "bring everything that can move onto my build", which is what it
    // has always meant. `POST /system/upgrade` with `include_core: false` is the same call with one,
    // and they share `start_convergence` so the two doors cannot come to disagree about who moves.
    let started = start_convergence(&admin, bus, &tag, &id, &by, None).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(AlignAccepted {
            id,
            target_tag: tag,
            pollers: started.pollers,
            dark_pools: started.dark_pools,
        }),
    ))
}

/// What a convergence was started with, for whichever route asked for it.
struct Converging {
    pollers: Vec<yagra_ops::upgrade::PollerLag>,
    dark_pools: Vec<String>,
}

/// Publish an upgrade to a set of remote-site pollers and start the convergence. core is untouched.
///
/// **One implementation, two doors.** `POST /system/upgrade` reaches it when `include_core` is
/// false, and `POST /system/upgrade/pollers` reaches it with no selection at all. That second route
/// predates the selection and is kept because removing it would break a published contract — but it
/// must not become a second answer to "which pollers move", which is the drift
/// `.claude/rules/extensibility.md` §3 is about.
///
/// `selected` is `None` for "every poller that can move". A poller already on `tag` is never in the
/// set whatever the caller asked for: recreating a container for no version change is exactly what
/// a second press would do, and [`yagra_ops::poller_upgrade::try_begin`] refuses that for the same
/// reason one layer down.
async fn start_convergence(
    admin: &Admin,
    bus: std::sync::Arc<dyn yagra_bus::UpgradeBus>,
    tag: &str,
    run_id: &str,
    by: &str,
    selected: Option<&[String]>,
) -> Result<Converging, ApiError> {
    // Unreachable from either door now that both call `own_release_tag`, and here anyway because
    // this is where a tag becomes a bus message: every site validates it with the same rule and
    // drops what it cannot parse, so a malformed one buys an accepted run that reports progress
    // and moves nothing — the most expensive way for this to fail.
    if !yagra_ops::upgrade::is_valid_tag(tag) {
        return Err(ApiError::bad_request(
            "invalid_tag",
            "not a release tag; a poller is moved to a published release, not to a bare version",
        ));
    }
    let fleet = yagra_ops::upgrade::poller_builds(&*admin.coordinator);
    // `local` is `None` here rather than the updater's list, and that is not a shortcut: this route
    // must work on a deployment with no central updater at all, and a co-located poller does not
    // advertise `CAP_SELF_UPGRADE` (only core is given `YAGRA_UPGRADE_DIR`), so `movable_to`
    // excludes it either way.
    let rows = yagra_ops::upgrade::components(&fleet, None, env!("CARGO_PKG_VERSION"), true);
    let chosen = yagra_ops::upgrade::movable_to(&rows, tag, selected);
    if chosen.is_empty() {
        // A 409 rather than an empty 202, because "nothing to do" and "done" are answers a page
        // must render differently — and because a 202 here would leave the operator watching for a
        // convergence that never started.
        return Err(ApiError::conflict(
            "pollers_aligned",
            "no poller that can replace itself is off this build",
        ));
    }
    // One lock with the post-upgrade convergence (ADR-051 Inc.4 decision 17). Held by the spawned
    // task, so it is released when that task ends however it ends.
    let lock = yagra_ops::poller_upgrade::try_begin().ok_or_else(|| {
        ApiError::conflict(
            "convergence_in_flight",
            "a poller upgrade is already running; wait for it to finish",
        )
    })?;
    let ids: Vec<&str> = chosen.iter().map(|r| r.id.as_str()).collect();
    let ack = Converging {
        // Down to id + version: what each site *does* next is answered by `GET`, from heartbeats
        // that have not arrived yet at this point in the request.
        pollers: chosen
            .iter()
            .map(|r| yagra_ops::upgrade::PollerLag {
                id: r.id.clone(),
                version: r.version.clone(),
            })
            .collect(),
        // Computed from what was actually chosen, not from everything that could move: a pool with
        // two pollers where only one was ticked does not go dark, and a warning that does not
        // follow the checkboxes reads the same when it matters as when it does not.
        dark_pools: yagra_ops::upgrade::dark_pools(&fleet, &ids),
    };
    let chosen_ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    let targets = yagra_ops::poller_upgrade::targets(&*admin.coordinator, &chosen_ids);
    let run = yagra_ops::poller_upgrade::Run {
        bus,
        coordinator: admin.coordinator.clone(),
        audit: admin.audit.clone(),
        tag: tag.to_owned(),
        run_id: run_id.to_owned(),
        requested_by: by.to_owned(),
    };
    // Detached from the request on purpose: a convergence outlives any sane HTTP timeout — the
    // prefetch budget alone is 15 minutes. Plain `tokio::spawn`, the same shape an analysis job and
    // a report run take when a handler starts them, and for the same reason: there is no useful
    // shutdown behaviour to attach. Killed mid-run, the sites already reached are on the new build
    // and the rest are on the old one, which is exactly where a failed convergence leaves them
    // anyway (decision 9). The lock moves into the task, so it is released however the task ends.
    //
    // Nobody is absent here: core has been running all along, so `movable_to` only ever names a
    // poller that is connected now (ADR-051 Inc.8 is about the moment right after a restart).
    tokio::spawn(async move {
        yagra_ops::poller_upgrade::converge(run, targets, Vec::new(), lock).await;
    });
    Ok(ack)
}

/// Where an uploaded archive is going.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub(crate) struct BundleQuery {
    /// The release the archive contains, e.g. `v0.2.2`. The updater checks it against the images
    /// the archive actually carries, so a bundle cannot quietly install a different version.
    target_tag: String,
}

/// Install a release from an uploaded image archive, for a site with no reachable registry.
///
/// The body is the output of `docker save` for the release's three images. Nothing else about the
/// upgrade changes: the same backup is taken, the same composition is installed from the target
/// image, and the same provenance check decides whether it worked. Returns as soon as the archive
/// is stored; poll `GET /api/v1/system/upgrade` for the outcome.
///
/// Accepting archives is opt-in on the deployment and off by default, so this answers `503` until
/// an operator has turned it on at the host.
// Why it is separately gated: every other route here names a tag, and the repository it is fetched
// from is fixed by the host, so the set of images that can reach this machine is bounded. `docker
// load` installs whatever the archive carries. That is the only widening in the feature, hence its
// own environment variable rather than a ride on the sidecar being enabled at all.
#[utoipa::path(
    post, path = "/api/v1/system/upgrade/bundle", tag = "system",
    params(BundleQuery),
    request_body(
        content = Vec<u8>,
        description = "A `docker save` archive holding the core, poller and web images for the target release",
        content_type = "application/octet-stream",
    ),
    responses(
        (status = 202, description = "Archive stored; the updater will install it", body = RunAccepted),
        (status = 400, description = "Not a published release tag", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 409, description = "A run is already in flight", body = super::error::ErrorBody),
        (status = 413, description = "The archive is larger than this deployment accepts", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no updater (`upgrade_unsupported`), the mechanism is switched off (`upgrade_disabled`), the updater is not running (`upgrade_unavailable`) or does not accept archives (`bundle_not_allowed`), or this core is not the leader", body = super::error::ErrorBody),
        (status = 507, description = "Not enough free space to store the archive and unpack it", body = super::error::ErrorBody),
    ),
)]
async fn upload_bundle(
    _auth: UpgradeWrite,
    upgrade: Upgrade,
    admin: Admin,
    caller: Option<Caller>,
    Query(q): Query<BundleQuery>,
    headers: axum::http::HeaderMap,
    // Last: it consumes the request, so nothing can be extracted after it.
    body: Body,
) -> ApiResult<(StatusCode, Json<RunAccepted>)> {
    let tag = q.target_tag.trim().to_owned();
    let now = super::util::now_unix_s();
    preflight(&upgrade, &tag, now).await?;
    if !upgrade.heartbeat().is_some_and(|h| h.allow_bundle) {
        return Err(ApiError::unavailable(
            "bundle_not_allowed",
            "this deployment does not accept uploaded image archives; set \
             YAGRA_UPGRADE_ALLOW_BUNDLE on the updater to enable it",
        ));
    }

    // Refuse on the declared length before a byte is written. Advisory — a chunked upload declares
    // nothing and the per-chunk cap is what actually holds — but when it is present it turns an
    // hour-long upload that was always going to be refused into an immediate answer.
    let cap = upgrade.bundle_max_bytes();
    let declared = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if let Some(len) = declared {
        if len > cap {
            return Err(too_large(cap));
        }
        // A full Docker filesystem stops PostgreSQL, so this refusal protects the deployment rather
        // than the upload. Unmeasurable free space is not treated as no space.
        if let Some(free) = upgrade.free_bytes() {
            let need = yagra_ops::upgrade::bundle_space_needed(len);
            if free < need {
                tracing::warn!(
                    free,
                    need,
                    "refused an image archive for lack of disk space"
                );
                return Err(ApiError::insufficient_storage(
                    "insufficient_disk",
                    format!(
                        "this host has {} MiB free; storing the archive and unpacking it needs \
                         about {} MiB",
                        free / (1024 * 1024),
                        need / (1024 * 1024)
                    ),
                ));
            }
        }
    }

    // Whatever the last run left behind goes now: there is no run in flight (preflight said so),
    // so every archive still on disk is abandoned, and this is about to write another gigabyte.
    upgrade.prune_stale_bundles();

    let id = yagra_ops::upgrade::new_run_id();
    let mut sink = upgrade.begin_bundle(&id).await.map_err(bundle_error)?;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        // A dropped connection lands here. The partial file goes with `sink` (its `Drop`), so an
        // abandoned upload costs nothing beyond the transfer.
        let chunk = chunk.map_err(|e| {
            tracing::warn!(run = %id, error = %e, "image archive upload broke off");
            ApiError::bad_request("bundle_incomplete", "the upload did not complete")
        })?;
        sink.write(&chunk).await.map_err(bundle_error)?;
    }
    let bytes = sink.finish().await.map_err(bundle_error)?;

    let by = caller.map_or_else(|| "unknown".to_owned(), |c| c.0.username.clone());
    tracing::warn!(run = %id, target = %tag, bytes, by = %by, "image archive received");
    Ok((
        StatusCode::ACCEPTED,
        Json(dispatch(&upgrade.0, &admin, Command::Bundle, &id, &tag, &by, now).await?),
    ))
}

/// The operator's switch.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct UpgradeSwitch {
    /// Whether upgrading from the WebUI is permitted on this deployment.
    enabled: bool,
}

/// Turn upgrading from the WebUI on or off for this deployment.
///
/// The updater container ships with the deployment and holds the Docker socket; this decides
/// whether it may be asked to do anything. Off means no upgrade can be requested and the updater
/// stops contacting the registry — it does **not** remove the container or its socket, which is a
/// change to the composition.
///
/// Stored in the database, so it survives the upgrades it governs, and it is the only switch
/// reachable without a shell on the host.
// Deliberately narrower than it looks: this can withdraw a capability the host granted and restore
// it, never widen it. Whether an *uploaded* archive may be installed stays a host-side environment
// variable for that reason — see ADR-050 decision 1.
#[utoipa::path(
    put, path = "/api/v1/system/upgrade/enabled", tag = "system",
    request_body = UpgradeSwitch,
    responses(
        (status = 204, description = "Stored; the updater picks it up within one of its beats"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageSystem", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no metadata store, or this core is not the leader", body = super::error::ErrorBody),
    ),
)]
async fn set_upgrade_enabled(
    _auth: UpgradeWrite,
    upgrade: Upgrade,
    Json(body): Json<UpgradeSwitch>,
) -> ApiResult<StatusCode> {
    upgrade.set_enabled(body.enabled).await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "store the upgrade switch",
            "failed to store the upgrade switch",
        )
    })?;
    // Worth a line of its own: `audit_mw` records that the endpoint was called, and this records
    // which way it went — the two together are what an operator needs after the fact.
    tracing::warn!(
        enabled = body.enabled,
        "upgrading from the WebUI was switched"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `413`, worded the same wherever it comes from.
fn too_large(cap: u64) -> ApiError {
    ApiError::payload_too_large(
        "bundle_too_large",
        format!(
            "the archive is larger than the {} MiB this deployment accepts; raise \
             YAGRA_UPGRADE_BUNDLE_MAX_BYTES if that is deliberate",
            cap / (1024 * 1024)
        ),
    )
}

/// `503` for a deployment that was never given an upgrade mechanism, worded the same wherever it
/// comes from.
///
/// Distinct from `upgrade_unavailable`, which means the mechanism exists and its updater is not
/// answering. The two call for opposite things — one is how the deployment was installed and the
/// operator should reach for the command line, the other is a container to go and look at — so a
/// client that branches on the code can say which.
fn unsupported() -> ApiError {
    ApiError::unavailable(
        "upgrade_unsupported",
        "this deployment cannot be upgraded from the WebUI: it was not installed with the \
         privileged updater alongside core. Upgrade it from the command line instead",
    )
}

/// Map a staging failure onto the status the UI branches on, keeping the I/O cause in the log.
fn bundle_error(e: BundleError) -> ApiError {
    match e {
        BundleError::TooLarge { cap } => too_large(cap),
        // Staging is refused for exactly one reason: there is no hand-off directory to stage into.
        // That is the deployment-shape case by construction, never a stopped sidecar.
        BundleError::Disabled => unsupported(),
        // Both of these are core's own doing — the id it minted, or a volume it cannot write.
        // Neither tells the client anything useful, and the I/O text must not reach it.
        BundleError::BadRunId | BundleError::Io(_) => ApiError::from_internal(
            &e,
            "stage the uploaded image archive",
            "failed to store the uploaded image archive",
        ),
    }
}

/// The checks both request paths share: a real tag, a live updater, nothing already running.
///
/// One function rather than two copies because the *order* is the security-relevant part — the tag
/// is validated before anything acts on it — and because a second copy is how one of them ends up
/// missing the 409 (extensibility.md §3).
async fn preflight(
    upgrade: &yagra_ops::upgrade::UpgradeRepo,
    tag: &str,
    now: i64,
) -> Result<(), ApiError> {
    if !yagra_ops::upgrade::is_valid_tag(tag) {
        return Err(ApiError::bad_request(
            "invalid_tag",
            "target_tag must be a published release tag such as v0.2.2",
        ));
    }
    reachable(upgrade, now).await
}

/// Is there a live, permitted updater with nothing already in flight?
///
/// The part of [`preflight`] that is not about a tag, so the check that names no release can share
/// it. Kept as one function for the reason `preflight` gives: a second copy is how one path ends up
/// missing the 409.
///
/// `pub(super)` because `api/bus.rs` asks the same question for the same reason (ADR-065): turning
/// remote-poller acceptance on ends in the same `docker compose up -d` through the same sidecar, so
/// it needs the same four refusals — and each of the four carries a *different* operator-facing
/// message. Re-deriving them there would be four chances to say something less useful, plus the 409
/// that stops two concurrent recreations of the same stack.
pub(super) async fn reachable(
    upgrade: &yagra_ops::upgrade::UpgradeRepo,
    now: i64,
) -> Result<(), ApiError> {
    // First, because it outranks every check below it. The switch defaults to on, so a deployment
    // with no mechanism at all would otherwise fall through to `upgrade_unavailable` and be told
    // its updater is not running — naming a container it was never given, and sending the operator
    // to look for it.
    if !upgrade.installed() {
        return Err(unsupported());
    }
    // The operator's switch, checked here rather than only in the sidecar. The sidecar refuses too,
    // but that is defence in depth: this is the enforcement, because it is the only point that
    // cannot be reached by writing to the shared volume.
    if !upgrade.enabled().await {
        return Err(ApiError::unavailable(
            "upgrade_disabled",
            "upgrading from the WebUI is switched off for this deployment; turn it on in \
             Settings ▸ Upgrade",
        ));
    }
    let ready = upgrade.heartbeat().is_some_and(|h| {
        yagra_ops::upgrade::heartbeat_is_fresh(h.written_at, h.check_interval_secs, now)
    });
    if !ready {
        return Err(ApiError::unavailable(
            "upgrade_unavailable",
            "this deployment's updater is not running; check the container alongside core",
        ));
    }
    // One run at a time. The updater would serialize them anyway, but a 409 tells the operator why
    // their second click did nothing instead of silently queueing a second restart.
    if upgrade.last_run().is_some_and(|r| r.is_running()) {
        return Err(ApiError::conflict(
            "upgrade_in_progress",
            "an upgrade is already running",
        ));
    }
    // The other direction of the same rule (ADR-121). A relocation drives `docker compose` on this
    // deployment too — it stops the event and flow stores to copy them — and it runs in a
    // container an `up -d --remove-orphans` would kill. The relocation edge refuses the mirror
    // case, so neither can start on top of the other.
    if yagra_ops::relocation::is_running(upgrade) {
        return Err(ApiError::conflict(
            "relocation_in_progress",
            "a relocation is running; wait for it to finish",
        ));
    }
    Ok(())
}

/// When a hand-off opens its fleet-wide window (ADR-050 Inc.9, decisions 28 and 31).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowAt {
    /// Before the request is written. For a run with nothing long ahead of its restart — the bus
    /// change, which only reissues a certificate first.
    HandOff,
    /// When the run reaches its restart step, after the backup. For an upgrade, whose backup can
    /// take most of an hour while core runs normally.
    Restart,
}

/// What a hand-off to the updater needs, owned, so it can run in a task the request cannot cancel.
pub(super) struct Handoff {
    /// The fleet-wide window's name, as the Maintenance page lists it.
    pub(super) window_name: String,
    /// When that window opens.
    pub(super) window_at: WindowAt,
    pub(super) command: Command,
    pub(super) id: String,
    pub(super) tag: Option<String>,
    pub(super) by: String,
    pub(super) now: i64,
    pub(super) extra: Vec<(String, String)>,
    /// What the error log says failed, e.g. "hand the upgrade request to the updater".
    pub(super) what: &'static str,
}

/// Open the bounded maintenance window, then hand the request over — **in a task of its own**.
///
/// Shared so the upgrade and the bus change cannot drift on the order. It matters for a
/// [`WindowAt::HandOff`] run: core stops moments after the request file appears, so the window has
/// to exist first or it never will. A [`WindowAt::Restart`] run (an upgrade) opens it later, when
/// the updater reaches its restart and waits for core's answer (ADR-050 Inc.9).
///
/// 🚨 In a task of its own because of what the request can no longer do once the window exists
/// (ADR-172 decision 4). A tab closed while the window's `INSERT` was in flight used to drop the
/// handler there: a fleet-wide window with no request behind it, pausing every judgement for the
/// window's whole bound with nothing to close it. The task finishes the hand-off whoever is left
/// waiting.
///
/// Nothing here closes the window on success — this process will not be alive to. The core that
/// comes back does that once the run reports an outcome
/// ([`yagra_ops::upgrade::UpgradeRepo::settle_finished_run`]); the `ends_at` written here is the
/// backstop for the run that never reports at all.
pub(super) async fn open_window_then_request(
    upgrade: Arc<yagra_ops::upgrade::UpgradeRepo>,
    maintenance: Arc<crate::alerts::maintenance::MaintenanceRepo>,
    handoff: Handoff,
) -> Result<Option<uuid::Uuid>, ApiError> {
    tokio::spawn(hand_off(upgrade, maintenance, handoff))
        .await
        .map_err(|e| {
            ApiError::from_internal(
                &e,
                "hand a run to the updater",
                "failed to hand the request to the updater",
            )
        })?
}

/// The body of [`open_window_then_request`], for a caller that is already inside a task of its
/// own (the bus change, which reissues a certificate first). Returns the window's id, when one was
/// opened.
///
/// Three things happen in a fixed order: the request is **checked** (so one the updater would
/// refuse refuses here, before anything is opened), the window is **opened**, and the request is
/// **written**. If the write fails the window is closed at once — before ADR-172 it stayed open
/// for its whole bound behind a 500. For a [`WindowAt::Restart`] run the second step is instead a
/// watch started after the write, which opens the window when the run reaches its restart.
pub(super) async fn hand_off(
    upgrade: Arc<yagra_ops::upgrade::UpgradeRepo>,
    maintenance: Arc<crate::alerts::maintenance::MaintenanceRepo>,
    h: Handoff,
) -> Result<Option<uuid::Uuid>, ApiError> {
    let extra: Vec<(&str, &str)> = h
        .extra
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let refused = |e: anyhow::Error| {
        ApiError::from_internal(e.as_ref(), h.what, format!("failed to {}", h.what))
    };
    upgrade
        .check_request(h.command, &h.id, h.tag.as_deref(), &extra)
        .map_err(refused)?;

    // Failure is not fatal: a run that goes noisily is better than one that does not go.
    let window = match h.window_at {
        WindowAt::HandOff => maintenance
            .open_upgrade_window(&h.window_name)
            .await
            .map_err(|e| tracing::warn!(error = %e, "could not open the maintenance window"))
            .ok(),
        WindowAt::Restart => None,
    };

    if let Err(e) = upgrade.request_with(h.command, &h.id, h.tag.as_deref(), &h.by, h.now, &extra) {
        // No run will report, so nothing else would close this window before its backstop — and
        // while it is open the engine judges nothing, fleet-wide.
        if let Some(w) = window {
            if let Err(close) = maintenance.abandon_upgrade_window(w).await {
                tracing::warn!(
                    error = %close, window = %w,
                    "the request was not written and its maintenance window could not be closed"
                );
            }
        }
        return Err(refused(e));
    }
    if h.window_at == WindowAt::Restart {
        // This process lives until the run's compose step recreates it, which is exactly the
        // moment the watch is waiting for, so the watch ends on its own: it opens the window and
        // answers, or the run fails before restarting, or its bounds run out.
        let (id, name) = (h.id.clone(), h.window_name.clone());
        tokio::spawn(async move {
            upgrade
                .open_window_before_restart(&id, &name, &*maintenance)
                .await;
        });
    }
    Ok(window)
}

/// How long [`settle_when_done`] waits for the updater before it stops watching. These changes
/// recreate a container or two; the fleet-wide window's own bound is the backstop past this.
const SETTLE_WAIT: Duration = Duration::from_secs(300);
const SETTLE_TICK: Duration = Duration::from_secs(2);

/// Wait until the updater has reported an outcome for run `id`, then settle it: close its window and
/// write its audit row. Returns whether the run succeeded, or `None` when it reported nothing in
/// time.
///
/// `settle_finished_run` settles whatever the last run is, so it is called only once that run is
/// ours and finished — before the updater picks the request up, the last run is the previous one,
/// already claimed, and settling then would return without closing anything.
pub(super) async fn settle_when_done(
    upgrade: &yagra_ops::upgrade::UpgradeRepo,
    admin: &AdminState,
    id: &str,
) -> Option<bool> {
    let deadline = tokio::time::Instant::now() + SETTLE_WAIT;
    while tokio::time::Instant::now() < deadline {
        if let Some(run) = upgrade.last_run().filter(|r| r.id == id && !r.is_running()) {
            upgrade
                .settle_finished_run(&admin.audit, &*admin.maintenance)
                .await;
            return Some(run_succeeded(&run.state));
        }
        tokio::time::sleep(SETTLE_TICK).await;
    }
    tracing::warn!(run = %id, "the change reported no outcome; its window expires on its own");
    None
}

/// Whether a finished run's `state` means the change was applied. `failed` and `rejected` both mean
/// the deployment still runs what it ran before.
fn run_succeeded(state: &str) -> bool {
    state == "succeeded"
}

/// Watch a change that recreates this core, for the times it does not: refused by the updater,
/// failed before its restart, or already what the deployment runs. No core boots then, so nobody
/// else would close the fleet-wide window, and nothing would be judged until it expired. When core
/// is recreated this task goes with it and the core that boots settles the run; a run is claimed
/// once, so the two cannot both do it.
pub(super) fn settle_if_this_core_stays(
    upgrade: Arc<yagra_ops::upgrade::UpgradeRepo>,
    admin: Arc<AdminState>,
    id: String,
) {
    tokio::spawn(async move { settle_when_done(&upgrade, &admin, &id).await });
}

/// The upgrade's hand-off: [`open_window_then_request`] with its name and its log line.
async fn dispatch(
    upgrade: &Arc<yagra_ops::upgrade::UpgradeRepo>,
    admin: &Admin,
    command: Command,
    id: &str,
    tag: &str,
    by: &str,
    now: i64,
) -> Result<RunAccepted, ApiError> {
    let window = open_window_then_request(
        Arc::clone(upgrade),
        Arc::clone(&admin.maintenance),
        Handoff {
            window_name: format!("Upgrade to {tag}"),
            window_at: WindowAt::Restart,
            command,
            id: id.to_owned(),
            tag: Some(tag.to_owned()),
            by: by.to_owned(),
            now,
            extra: Vec::new(),
            what: "hand the upgrade request to the updater",
        },
    )
    .await?;
    tracing::warn!(
        run = %id, target = tag, command = command.as_str(), by = %by,
        "upgrade requested; core will restart"
    );

    Ok(RunAccepted {
        id: id.to_owned(),
        target_tag: tag.to_owned(),
        maintenance_window_id: window.map(|w| w.to_string()),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_succeeded_run_counts_as_applied() {
        assert!(super::run_succeeded("succeeded"));
        for state in ["failed", "rejected", "running", ""] {
            assert!(!super::run_succeeded(state), "{state}");
        }
    }

    /// A body that names only a tag still means what it always meant: everything.
    ///
    /// 🚨 N/N-1 rests on `#[serde(default)]` discipline and nothing lints it
    /// (`.claude/rules/extensibility.md` §6). Two fields were added to this body; an older client,
    /// the MCP surface and every script that has ever posted `{"target_tag": …}` send neither. If
    /// `include_core` stopped defaulting to true, the whole upgrade would become a poller-only one
    /// and core would never move — silently, with a 202 in hand.
    ///
    /// The empty list is asserted beside it because it is the distinction that made this field
    /// nullable: `[]` and "not specified" have to be different answers, or unticking every row in
    /// the dialog would upgrade the whole fleet.
    #[test]
    fn an_apply_body_without_the_selection_still_means_everything() {
        let bare: super::ApplyUpgrade =
            serde_json::from_str(r#"{"target_tag":"v9.9.9"}"#).expect("parse");
        assert!(bare.include_core, "an omitted include_core moves core");
        assert!(
            bare.pollers.is_none(),
            "an omitted list moves every poller that can move"
        );

        let none: super::ApplyUpgrade =
            serde_json::from_str(r#"{"target_tag":"v9.9.9","pollers":[]}"#).expect("parse");
        assert_eq!(
            none.pollers,
            Some(Vec::new()),
            "an empty list moves no poller, and must not read as an omitted one"
        );

        let explicit: super::ApplyUpgrade = serde_json::from_str(
            r#"{"target_tag":"v9.9.9","include_core":false,"pollers":["edge-1"]}"#,
        )
        .expect("parse");
        assert!(!explicit.include_core);
        assert_eq!(explicit.pollers, Some(vec!["edge-1".to_owned()]));
    }

    /// What core puts on the bus must be a tag every site will accept.
    ///
    /// 🚨 **Only one end of this is strict, and it is the far one.** Core compares versions
    /// v-agnostically everywhere — the `include_core` check strips the prefix, so does
    /// `movable_to`, so does `version_matches`, so does the WebUI's `rowPlan` — so a bare
    /// `0.3.4` travels the entire core side without meeting anything that objects, and a request
    /// carrying one is answered 202. The poller's `is_release_tag` requires the `v` and drops the
    /// command; the run then reports a site that "did not come back" from an upgrade it never
    /// started.
    ///
    /// Not hypothetical. The poller-only door handed `start_convergence` the caller's spelling and
    /// the WebUI sends core's *running version*, so a site logged `refusing an upgrade command with
    /// an invalid release tag tag=0.3.3` twice while Settings ▸ Upgrade reported the failure — with
    /// 2,718 backend tests green, because every one of them compares the two forms as equal.
    #[test]
    fn the_tag_a_poller_is_sent_is_one_a_poller_accepts() {
        assert!(
            yagra_ops::upgrade::is_valid_tag(&super::own_release_tag()),
            "both doors send this, and every site checks it with this same rule"
        );
        // The needle that would have caught the bug: what the WebUI actually holds is not a tag.
        assert!(
            !yagra_ops::upgrade::is_valid_tag(env!("CARGO_PKG_VERSION")),
            "a running version is not a release tag — forwarding one is the failure this pins"
        );
    }

    use super::super::tests_support::{private_state, public_state};
    use super::ApiState;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use yagra_common::{Principal, Role, Scope};
    use yagra_ops::upgrade::BundleError;

    /// Every route this module serves, with a body that would be valid if the caller got that far.
    ///
    /// Listed rather than derived so a route added without a decision about who may reach it shows
    /// up as a missing row here — the whole surface is one permission pair, and the cost of getting
    /// that wrong on *this* feature is host root (ADR-050).
    const ROUTES: &[(&str, &str, &str)] = &[
        ("GET", "/api/v1/system/upgrade", ""),
        (
            "POST",
            "/api/v1/system/upgrade",
            r#"{"target_tag":"v0.2.2"}"#,
        ),
        ("POST", "/api/v1/system/upgrade/check", ""),
        (
            "POST",
            "/api/v1/system/upgrade/bundle?target_tag=v0.2.2",
            "not-really-a-tar",
        ),
        (
            "PUT",
            "/api/v1/system/upgrade/enabled",
            r#"{"enabled":false}"#,
        ),
    ];

    fn request(method: &str, uri: &str, body: &str, token: Option<&str>) -> Request<Body> {
        let mut b = Request::builder().uri(uri).method(method);
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        if !body.is_empty() {
            b = b.header("content-type", "application/json");
        }
        b.body(Body::from(body.to_owned())).expect("request")
    }

    async fn call(
        st: ApiState,
        method: &str,
        uri: &str,
        body: &str,
        token: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let res = super::super::router(st)
            .oneshot(request(method, uri, body, token))
            .await
            .expect("response");
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 1 << 20).await.expect("body");
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    fn token_for(st: &ApiState, role: Role) -> String {
        st.sessions
            .issue(uuid::Uuid::new_v4(), Principal::new(role, Scope::All), "u")
    }

    /// Authentication runs before the mechanism is looked at, on reads as well as writes.
    ///
    /// The read is included deliberately, and so is `public_state`: `public_dashboard` opens reads
    /// of *monitoring data*, and this read is not that — it answers with build provenance, the
    /// registry the updater pulls from, resolved digests and the images the target composition
    /// pins. An anonymous caller must learn only that it is unauthenticated, never whether this
    /// deployment has an updater installed.
    #[tokio::test]
    async fn every_upgrade_route_is_gated_before_the_mechanism_is_consulted() {
        for st in [private_state, public_state] {
            for (method, uri, body) in ROUTES {
                let (status, json) = call(st(), method, uri, body, None).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
                assert_eq!(json["error"]["code"], "unauthorized", "{method} {uri}");
            }
        }
    }

    /// 403, not 401 — the two have to stay distinguishable, or an operator cannot tell "sign in"
    /// from "your role cannot do this".
    ///
    /// 🚨 It covers the **GET** as well, and that is not incidental: `UpgradePage` draws no
    /// `useCan`, because a refused read makes it render `LoadBlockNotice` instead of the whole
    /// screen, so `Upgrade now` and `Upload bundle` are never mounted for a caller who could not
    /// press them (ADR-056 decision 2). Loosening this read — "let an operator see which version
    /// is running" is the plausible request — would put those controls in front of them. The
    /// version alone is already readable: `GET /api/v1/version` needs nothing, and
    /// `get_system_health(section=version)` serves it over MCP.
    #[tokio::test]
    async fn neither_viewer_nor_operator_may_reach_the_upgrade_surface() {
        for role in [Role::Viewer, Role::Operator] {
            for (method, uri, body) in ROUTES {
                let st = private_state();
                let token = token_for(&st, role);
                let (status, _) = call(st, method, uri, body, Some(&token)).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{role:?} on {method} {uri}");
            }
        }
    }

    /// The answer the 401s above must *not* have been.
    ///
    /// Skeleton mode carries no `UpgradeRepo`, so an authorized admin reaches the availability
    /// guard and gets the typed 503. Distinguishing this from the 401 is the whole point of the
    /// extractor ordering rule (`api-conventions.md`).
    #[tokio::test]
    async fn an_authorized_admin_gets_the_typed_unavailable_when_no_mechanism_is_installed() {
        for (method, uri, body) in ROUTES {
            let st = private_state();
            let token = token_for(&st, Role::Admin);
            let (status, json) = call(st, method, uri, body, Some(&token)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {uri}");
            assert_eq!(json["error"]["code"], "admin_unavailable", "{method} {uri}");
        }
    }

    /// `Leader` sits inside `UpgradeWrite`, so it is checked *before* the mechanism is looked at.
    ///
    /// The two 503s carry different codes, which is what makes this observable: a standby answers
    /// `not_leader` where a leaderless-but-configured deployment would answer `admin_unavailable`.
    /// Reversing the order would make a standby report the deployment's configuration instead.
    #[tokio::test]
    async fn a_write_is_refused_for_leadership_before_the_mechanism_is_looked_at() {
        for (method, uri, body) in ROUTES.iter().filter(|(m, ..)| *m != "GET") {
            let st = private_state();
            st.is_leader
                .store(false, std::sync::atomic::Ordering::Release);
            let token = token_for(&st, Role::Admin);
            let (status, json) = call(st, method, uri, body, Some(&token)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {uri}");
            assert_eq!(json["error"]["code"], "not_leader", "{method} {uri}");
        }
        // The read is not leader-gated: asking a standby what it is running is a fair question, and
        // refusing it would make the standby the harder of the two to diagnose.
        let st = private_state();
        st.is_leader
            .store(false, std::sync::atomic::Ordering::Release);
        let token = token_for(&st, Role::Admin);
        let (_, json) = call(st, "GET", "/api/v1/system/upgrade", "", Some(&token)).await;
        assert_ne!(json["error"]["code"], "not_leader");
    }

    /// Each staging failure maps to the status the page branches on.
    ///
    /// `Disabled` is the one worth pinning, and it now renders as `upgrade_unsupported` — not
    /// `upgrade_disabled`, and no longer `upgrade_unavailable` either. All three are 503 and all
    /// three mean something different to the operator: "this deployment has no updater at all" vs
    /// "there is one and you switched it off" vs "there is one and it stopped answering". The page
    /// offers a different next step for each, so collapsing any pair sends someone to look for a
    /// container that was never there.
    #[test]
    fn every_staging_failure_maps_to_the_status_the_page_branches_on() {
        let cases = [
            (
                BundleError::TooLarge { cap: 4 << 30 },
                StatusCode::PAYLOAD_TOO_LARGE,
                "bundle_too_large",
            ),
            (
                BundleError::Disabled,
                StatusCode::SERVICE_UNAVAILABLE,
                "upgrade_unsupported",
            ),
            (
                BundleError::BadRunId,
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
            ),
            (
                BundleError::Io(std::io::Error::other("no space left on device")),
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
            ),
        ];
        for (err, status, code) in cases {
            let mapped = super::bundle_error(err);
            assert_eq!(mapped.status(), status, "{code}");
            assert_eq!(mapped.code(), code);
        }
    }

    /// A refusal tells the operator the cap, and tells them nothing about the filesystem.
    ///
    /// The archive path is the one place in this feature where an OS error text is within reach of
    /// a response — `BundleError::Io` wraps a real `io::Error`, and its `Display` deliberately drops
    /// the cause. This is the assertion that keeps it dropped (security.md).
    #[test]
    fn a_refusal_names_the_cap_and_never_the_filesystem() {
        let cap = 4u64 << 30;
        let too_large = super::too_large(cap);
        assert!(
            too_large.message().contains("4096 MiB"),
            "the cap has to be in the message, or the operator cannot act on it: {}",
            too_large.message()
        );

        let leaked = "no space left on device";
        let io = super::bundle_error(BundleError::Io(std::io::Error::other(leaked)));
        assert!(
            !io.message().contains(leaked),
            "an OS error text reached the client: {}",
            io.message()
        );
    }

    /// A repo with no hand-off directory, for the two tests below.
    ///
    /// `connect_lazy` builds a handle without touching the network — but it does spawn the pool's
    /// reaper, so every caller has to be a `#[tokio::test]`. Nothing here reaches the database:
    /// `installed()` reads a field, and `reachable()` refuses before the one query it would
    /// otherwise run.
    fn repo(dir: Option<std::path::PathBuf>) -> yagra_ops::upgrade::UpgradeRepo {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/yagra-test-no-such-db")
            .expect("a lazy handle needs no server");
        yagra_ops::upgrade::UpgradeRepo::new(
            pool,
            dir,
            yagra_ops::upgrade::DEFAULT_BUNDLE_MAX_BYTES,
        )
    }

    /// The hand-off directory is what says this deployment has a mechanism at all.
    #[tokio::test]
    async fn a_deployment_with_no_hand_off_directory_reports_no_mechanism() {
        assert!(!repo(None).installed());
        assert!(repo(Some(std::path::PathBuf::from("/data/upgrade"))).installed());
    }

    /// Not being installed outranks every other refusal, and says so in its own code.
    ///
    /// The ordering is the assertion, and this test can make it because of how the *other* checks
    /// fail here: with no database, `enabled()` fail-closes to `false`, so a `reachable()` that
    /// consulted the switch first would answer `upgrade_disabled`. Getting `upgrade_unsupported`
    /// is therefore proof the installed check ran ahead of it — which is what stops a deployment
    /// that was never given an updater being told to go and look at one.
    #[tokio::test]
    async fn a_deployment_with_no_mechanism_is_refused_as_unsupported_not_as_switched_off() {
        let err = super::reachable(&repo(None), 1_760_000_000)
            .await
            .expect_err("a deployment with no mechanism cannot be upgraded from here");
        assert_eq!(err.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.code(), "upgrade_unsupported");
        // The operator is pointed at the command line, not at a container that does not exist.
        assert!(
            !err.message().contains("not running"),
            "an uninstalled deployment must not be described as a stopped updater: {}",
            err.message()
        );
    }
    // ── An accepted write (ADR-115) ──────────────────────────────────────────────────

    /// The upgrade switch is written, and the store agrees in both directions.
    ///
    /// Both directions because an idempotent write and a dead one look the same from one call —
    /// see `closing-a-check-must-be-tested-with-reopening`.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_upgrade_switch_moves_and_moves_back(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let tok = token(&st, yagra_common::Role::Admin);
        let repo = st.upgrade.clone().expect("live state");

        let (status, body) = send(
            &st,
            "PUT",
            "/api/v1/system/upgrade/enabled",
            &tok,
            Some(serde_json::json!({ "enabled": false })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
        assert!(!repo.enabled().await);

        let (status, body) = send(
            &st,
            "PUT",
            "/api/v1/system/upgrade/enabled",
            &tok,
            Some(serde_json::json!({ "enabled": true })),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::NO_CONTENT, "{body}");
        assert!(repo.enabled().await);
    }
}

#[cfg(test)]
mod hand_off_tests {
    use super::{hand_off, Handoff, WindowAt};
    use crate::alerts::maintenance::MaintenanceRepo;
    use std::sync::Arc;
    use yagra_ops::upgrade::{Command, UpgradeRepo};

    fn bus_change(id: &str) -> Handoff {
        Handoff {
            window_name: "Enabling remote pollers".to_owned(),
            window_at: WindowAt::HandOff,
            command: Command::Bus,
            id: id.to_owned(),
            tag: None,
            by: "admin".to_owned(),
            now: chrono::Utc::now().timestamp(),
            extra: vec![("bus_mode".to_owned(), "on".to_owned())],
            what: "hand the bus change to the updater",
        }
    }

    /// ADR-172 decision 4: a request the updater never receives must not leave the fleet paused.
    ///
    /// Before, a failed write answered 500 and the fleet-wide window it had just opened stayed open
    /// for its whole bound — every judgement paused, with nothing that would ever close it.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_request_that_cannot_be_written_closes_the_window_it_opened(pool: sqlx::PgPool) {
        let maintenance = Arc::new(MaintenanceRepo::new(pool.clone()));
        // A hand-off directory that does not exist: every check passes, the write fails.
        let missing = std::env::temp_dir().join(format!("yagra-handoff-{}", uuid::Uuid::new_v4()));
        let upgrade = Arc::new(UpgradeRepo::new(pool.clone(), Some(missing), 0));

        let id = yagra_ops::upgrade::new_run_id();
        let refused = hand_off(upgrade, Arc::clone(&maintenance), bus_change(&id)).await;
        assert!(refused.is_err(), "the write failed, so the hand-off failed");

        let windows = maintenance.list_windows().await.expect("list");
        assert_eq!(
            windows.len(),
            1,
            "the window was opened before the write, as it must be"
        );
        assert!(
            !windows[0].active,
            "…and closed when the write failed, instead of pausing the fleet for its whole bound"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_written_request_leaves_its_window_open(pool: sqlx::PgPool) {
        let maintenance = Arc::new(MaintenanceRepo::new(pool.clone()));
        let dir = std::env::temp_dir().join(format!("yagra-handoff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let upgrade = Arc::new(UpgradeRepo::new(pool.clone(), Some(dir.clone()), 0));

        let id = yagra_ops::upgrade::new_run_id();
        let window = hand_off(upgrade, Arc::clone(&maintenance), bus_change(&id))
            .await
            .expect("hand-off");
        let request = std::fs::read_to_string(dir.join("request")).expect("request written");
        let _ = std::fs::remove_dir_all(&dir);

        assert!(request.contains("bus_mode=on"), "{request}");
        let windows = maintenance.list_windows().await.expect("list");
        assert_eq!(windows.len(), 1);
        assert_eq!(Some(windows[0].id), window);
        // Still its whole bound long, i.e. not closed (closing moves `ends_at` to now). Not read as
        // `active`, which compares the host clock's `starts_at` with PostgreSQL's `now()` and
        // failed 4 runs in 5 on a Windows workstation where those are two clocks.
        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).expect("rfc3339");
        assert_eq!(
            (at(&windows[0].ends_at) - at(&windows[0].starts_at)).num_seconds(),
            yagra_ops::upgrade::MAINTENANCE_WINDOW_SECS,
            "the core that comes back closes it; closing it here would unpause the fleet mid-restart"
        );
    }

    /// A request the updater would refuse is refused before the window is opened.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_request_that_fails_its_checks_opens_no_window(pool: sqlx::PgPool) {
        let maintenance = Arc::new(MaintenanceRepo::new(pool.clone()));
        let dir = std::env::temp_dir().join(format!("yagra-handoff-{}", uuid::Uuid::new_v4()));
        let upgrade = Arc::new(UpgradeRepo::new(pool.clone(), Some(dir), 0));
        let mut bad = bus_change(&yagra_ops::upgrade::new_run_id());
        bad.extra = vec![("bus_mode".to_owned(), "on\nforged=1".to_owned())];

        assert!(hand_off(upgrade, Arc::clone(&maintenance), bad)
            .await
            .is_err());
        assert!(
            maintenance.list_windows().await.expect("list").is_empty(),
            "nothing is opened for a request that was never going to be written"
        );
    }

    /// ADR-050 Inc.9: an upgrade's window opens at its restart, not at the click.
    ///
    /// On a PoC deployment the backup ran 40 minutes, so a window opened at the click had paused
    /// every judgement while core ran normally and expired 26 minutes before the restart. Here the
    /// run sits in `backup` (no window), then reaches `compose` — and only then is the window
    /// opened and the updater answered with this run's id.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_upgrade_opens_its_window_when_the_run_reaches_its_restart(pool: sqlx::PgPool) {
        let maintenance = Arc::new(MaintenanceRepo::new(pool.clone()));
        let dir = std::env::temp_dir().join(format!("yagra-handoff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("dir");
        let upgrade = Arc::new(UpgradeRepo::new(pool.clone(), Some(dir.clone()), 0));
        let id = yagra_ops::upgrade::new_run_id();
        let status = |step: &str| {
            let body = format!(
                r#"{{"id":"{id}","command":"apply","target":"v9.9.9","state":"running","step":"{step}","message":"","started_at":1,"finished_at":null,"requested_by":"admin"}}"#
            );
            std::fs::write(dir.join("status.json"), body).expect("status");
        };

        let window = hand_off(
            Arc::clone(&upgrade),
            Arc::clone(&maintenance),
            Handoff {
                window_name: "Upgrade to v9.9.9".to_owned(),
                window_at: WindowAt::Restart,
                command: Command::Apply,
                id: id.clone(),
                tag: Some("v9.9.9".to_owned()),
                by: "admin".to_owned(),
                now: chrono::Utc::now().timestamp(),
                extra: Vec::new(),
                what: "hand the upgrade request to the updater",
            },
        )
        .await
        .expect("hand-off");
        assert_eq!(window, None, "the click opens nothing");

        status("backup");
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        assert!(
            maintenance.list_windows().await.expect("list").is_empty(),
            "the backup runs with core up; pausing the fleet through it is what Inc.9 removed"
        );
        assert!(!dir.join(yagra_ops::upgrade::RESTART_WINDOW_FILE).exists());

        status("compose");
        let answer = dir.join(yagra_ops::upgrade::RESTART_WINDOW_FILE);
        let mut answered = None;
        for _ in 0..50 {
            if let Ok(body) = std::fs::read_to_string(&answer) {
                answered = Some(body);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let windows = maintenance.list_windows().await.expect("list");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            answered.as_deref(),
            Some(id.as_str()),
            "the updater is answered with its run id"
        );
        assert_eq!(windows.len(), 1, "the restart opened exactly one window");
        assert_eq!(windows[0].name, "Upgrade to v9.9.9");
        // Not `active`: that is `starts_at <= now()` in PostgreSQL, and on a Windows workstation the
        // start comes from the host clock while `now()` is WSL's, a few milliseconds apart. What
        // this increment decided is the bound, so assert that (ADR-050 Inc.9 decision 30).
        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).expect("rfc3339");
        assert_eq!(
            (at(&windows[0].ends_at) - at(&windows[0].starts_at)).num_seconds(),
            yagra_ops::upgrade::MAINTENANCE_WINDOW_SECS,
            "the window opened at the restart lasts at most five minutes"
        );
    }
}
