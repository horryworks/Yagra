// SPDX-License-Identifier: AGPL-3.0-only
//! Config backup through the bundled oxidized (ADR-210 stages 2 and 3).
//!
//! Per node, addressed by path (`NodeScoped`):
//!
//! - `GET …/config-backup` — what is configured, whether the node is fetched and why not, which
//!   login is being tried or has worked, when the next one may be, and the latest attempts. `View`.
//!   Logins are named by id: a credential's name is `ManageCredentials` reading, so the WebUI
//!   resolves names only for a caller who may list them.
//! - `PUT …/config-backup` — switch it on or off, the node's own order of CLI logins (or the try
//!   order of Credentials & secrets), which of them go over SSH, telnet or both, the model. `ManageConfig`, and switching it on
//!   also takes `ManageCredentials`, a signed-in person (never an API token) and a fleet-wide
//!   caller, because it hands logins to the node's address (ADR-210 stage 8, decision 73). oxidized is asked to re-read its node list straight after.
//! - `GET …/config-backup/versions` — the stored versions. `View`.
//! - `GET …/config-backup/versions/{oid}` and `GET …/config-backup/diff` — the text, and two
//!   versions side by side. **`ManageConfig`** (decision 10): oxidized's `remove_secret` is model by
//!   model and can miss one, so a Viewer does not read device configuration. Neither has an MCP
//!   tool, for the same reason (decision 16).
//! - `POST …/config-backup/fetch` — fetch now, with the node's next login, at once: a person's
//!   press does not wait for the lockout limits (stage 3 decision 25, the user's). `ManageConfig`.
//!
//! Fleet-wide, `GET /api/v1/config-backups`: every node switched on that the caller can see, with
//! its rotation and its last attempt — the Nodes ▸ Config backups list and the tree's marks. With
//! `state`, also the nodes switched off and those that could be (ADR-224).
//! `POST /api/v1/config-backups/switch` switches many at once, under the PUT's permissions, and
//! `POST /api/v1/config-backups/plan` says beforehand where the nodes named, or a folder's, stand.
//! `POST /api/v1/config-backups/fetch` asks for many nodes' fetch (ADR-222 Inc.14): `ManageConfig`,
//! only those whose login is known to work, a few at a time (`oxidized/asked.rs`).
//! `POST /api/v1/config-backups/try-now` sends nodes still looking for a login on past the limit
//! they share (ADR-240 decision 18), under what a rescan takes.
//!
//! And two routes for oxidized itself, outside `/api/v1`, both behind the source token the
//! one-shot `oxidized-config` wrote (compared in constant time). nginx forwards only `/api/` and
//! `/mcp`, so the TLS edge never serves them, and core's published port 8080 answers 404 for them:
//! they are served only on the internal listener, which the composition never publishes (ADR-217).
//! The token is what keeps out another container on the compose network.
//!
//! - `GET /internal/oxidized/nodes`, the HTTP source oxidized reads its node list from. **It returns
//!   device logins in plaintext** — the second reader of plaintext after
//!   `POST /credentials/{id}/reveal` (security.md). It is not audited per call (oxidized reads it
//!   every few minutes); `yagra_oxidized_source_reads_total` counts it instead.
//! - `POST /internal/oxidized/events`, where oxidized's hook reports how each fetch ended (stage 3
//!   decision 21). It takes the node, the event and oxidized's error type, never the message.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Form, Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yagra_base::config_backup::{
    Attempt, AttemptOutcome, BackupInput, FreshSettings, LoginProtocol, NodeConfigBackup,
    OverviewState, Protocol, Reach, Rotation, ScanMode,
};
use yagra_base::config_save::SaveRecord;
use yagra_common::NodeKind;

use super::config_save::MaySaveDevices;
use super::error::{ApiError, ApiResult};
use super::extract::{
    Actor, Admin, Caller, RequireManageConfig, RequireManageCredentials, RequireView, Scoped,
    VisibleNode,
};
use super::ApiState;
use crate::oxidized::{
    self,
    client::OxidizedClient,
    rotation::{self, Step},
    source::Readiness,
};

/// This domain's slice of the OpenAPI document (ADR-035), merged by [`super::openapi::document`].
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        get_config_backup,
        put_config_backup,
        list_versions,
        list_attempts,
        get_version,
        get_diff,
        fetch_now,
        cancel_fetch,
        rescan_logins,
        list_config_backups,
        plan_config_backups,
        switch_config_backups,
        fetch_config_backups,
        try_config_logins,
        get_schedule,
        put_schedule,
        oxidized_source,
        oxidized_event
    ),
    components(schemas(ListState))
)]
pub(super) struct Doc;

/// The config-backup routes, merged by [`super::router`].
pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/nodes/:node_id/config-backup",
            get(get_config_backup).put(put_config_backup),
        )
        .route(
            "/api/v1/nodes/:node_id/config-backup/versions",
            get(list_versions),
        )
        .route(
            "/api/v1/nodes/:node_id/config-backup/attempts",
            get(list_attempts),
        )
        .route(
            "/api/v1/nodes/:node_id/config-backup/versions/:oid",
            get(get_version),
        )
        .route("/api/v1/nodes/:node_id/config-backup/diff", get(get_diff))
        .route(
            "/api/v1/nodes/:node_id/config-backup/fetch",
            post(fetch_now),
        )
        .route(
            "/api/v1/nodes/:node_id/config-backup/cancel",
            post(cancel_fetch),
        )
        .route(
            "/api/v1/nodes/:node_id/config-backup/rescan",
            post(rescan_logins),
        )
        .route("/api/v1/config-backups", get(list_config_backups))
        .route("/api/v1/config-backups/plan", post(plan_config_backups))
        .route("/api/v1/config-backups/switch", post(switch_config_backups))
        .route("/api/v1/config-backups/fetch", post(fetch_config_backups))
        .route("/api/v1/config-backups/try-now", post(try_config_logins))
        .route(
            "/api/v1/config-backup-schedule",
            get(get_schedule).put(put_schedule),
        )
        .route("/internal/oxidized/nodes", get(oxidized_source))
        .route("/internal/oxidized/events", post(oxidized_event))
}

/// What this core holds to reach the bundled oxidized.
pub(crate) struct OxidizedHandle {
    pub settings: oxidized::Settings,
    pub client: Arc<OxidizedClient>,
}

fn no_oxidized() -> ApiError {
    ApiError::unavailable(
        "config_backup_unavailable",
        "this deployment has no config backup (YAGRA_OXIDIZED_URL is unset)",
    )
}

pub(super) fn oxidized_of(admin: &super::AdminState) -> Result<&OxidizedHandle, ApiError> {
    admin.oxidized.as_deref().ok_or_else(no_oxidized)
}

fn oxidized_failed(e: &anyhow::Error) -> ApiError {
    tracing::warn!(error = %e, "config backup: oxidized did not answer");
    ApiError::bad_gateway(
        "oxidized_unreachable",
        "the config backup service did not answer",
    )
}

fn read_failed(e: &anyhow::Error) -> ApiError {
    ApiError::from_internal(e.as_ref(), "config backup", "failed to read config backup")
}

/// What oxidized last reported.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct BackupStatusView {
    /// oxidized's word: `success`, `no_connection`, `fail`, `timelimit` or `never`.
    status: String,
    last_end: Option<DateTime<Utc>>,
    /// When Yagra last read it. Older than ten minutes means oxidized has not been answering.
    observed_at: DateTime<Utc>,
}

/// The part of a node's config backup MCP's `get_node_status` carries (ADR-210 decision 16).
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigBackupSummary {
    readiness: Readiness,
    /// oxidized's word for the last fetch; `null` ⇒ never reported.
    last_status: Option<String>,
    last_end: Option<DateTime<Utc>>,
    /// A login has fetched successfully and is the one used.
    login_confirmed: bool,
    /// How the newest login attempt ended; `null` ⇒ none yet.
    last_outcome: Option<AttemptOutcome>,
    /// The newest save Yagra made or was asked to make (ADR-222); `null` ⇒ none.
    last_save: Option<SaveRecord>,
    /// Yagra saves this node on its own after a fetch finds it unsaved (ADR-222 Inc.11).
    auto_save: bool,
    /// The one save that shows automatic save works is still to be made (Inc.13).
    auto_save_testing: bool,
    /// Running and startup differ, from the last time the save script compared them (Inc.9);
    /// `null` ⇒ they agreed, or this model is not compared over the command line.
    unsaved: Option<UnsavedView>,
}

/// A node the save script read as unsaved (ADR-222 Inc.9). Only a model compared over the command
/// line has one; a Cisco device read over SNMP does not.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct UnsavedView {
    /// The first time running and startup were seen to differ.
    since: DateTime<Utc>,
    /// When the script last compared them.
    checked_at: DateTime<Utc>,
    /// What the device printed for that comparison is kept, and
    /// `GET …/config-backup/unsaved` returns it.
    has_output: bool,
}

impl UnsavedView {
    fn of(state: Option<yagra_base::config_save::UnsavedState>) -> Option<Self> {
        let s = state?;
        Some(Self {
            since: s.since?,
            checked_at: s.checked_at,
            has_output: s.compare_output.is_some(),
        })
    }
}

impl ConfigBackupSummary {
    /// A populated instance, for the MCP result canary.
    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        Self {
            readiness: Readiness::Ready,
            last_status: Some("success".to_owned()),
            last_end: Some(DateTime::<Utc>::UNIX_EPOCH),
            login_confirmed: true,
            last_outcome: Some(AttemptOutcome::Success),
            last_save: Some(SaveRecord {
                id: Uuid::nil(),
                origin: yagra_base::config_save::SaveOrigin::Person,
                state: yagra_base::config_save::SaveState::Saved,
                failure: None,
                requested_at: DateTime::<Utc>::UNIX_EPOCH,
                finished_at: Some(DateTime::<Utc>::UNIX_EPOCH),
                kept_startup: true,
            }),
            auto_save: true,
            auto_save_testing: true,
            unsaved: Some(UnsavedView {
                since: DateTime::<Utc>::UNIX_EPOCH,
                checked_at: DateTime::<Utc>::UNIX_EPOCH,
                has_output: true,
            }),
        }
    }
}

/// Whether a node is fetched, read from the same stores the source reads.
async fn readiness_of(
    admin: &super::AdminState,
    node: Uuid,
    cfg: Option<&NodeConfigBackup>,
) -> anyhow::Result<Readiness> {
    let platform = admin.config_backup.platform(node).await?;
    let moved = admin.config_backup.address_changed(node).await?;
    let logins = rotation::cli_logins(&admin.creds).await?;
    let has = !rotation::candidates(cfg.and_then(|c| c.login_order.as_deref()), &logins).is_empty();
    Ok(oxidized::source::readiness(
        cfg,
        &platform,
        has,
        moved,
        &admin.config_relay.route(node),
    ))
}

/// The summary for one node, from the same reads the REST view makes. `None` when a read failed.
pub(crate) async fn summary_of(
    admin: &super::AdminState,
    node: Uuid,
) -> Option<ConfigBackupSummary> {
    let row = admin.config_backup.get_with_rotation(node).await.ok()?;
    let cfg = row.as_ref().map(|(c, _)| c.clone());
    let readiness = readiness_of(admin, node, cfg.as_ref()).await.ok()?;
    let status = admin.config_backup.status(node).await.ok()?;
    let last = admin.config_backup.attempts_of(node, 1).await.ok()?;
    let saves = admin.config_saves.recent(node).await.ok()?;
    let unsaved = admin.config_saves.unsaved_of(node).await.ok()?;
    let auto_save = admin.config_backup.auto_save_of(node).await.ok()?;
    let auto_save_testing = admin.config_backup.save_test_waiting(node).await.ok()?;
    Some(ConfigBackupSummary {
        readiness,
        last_status: status.as_ref().map(|s| s.status.clone()),
        last_end: status.and_then(|s| s.last_end),
        login_confirmed: row.is_some_and(|(_, r)| r.login_confirmed),
        last_outcome: last.first().map(|a| a.outcome),
        last_save: saves.into_iter().next(),
        auto_save,
        auto_save_testing,
        unsaved: UnsavedView::of(unsaved),
    })
}

/// One login attempt.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct AttemptView {
    at: DateTime<Utc>,
    /// The login tried; `null` when it has since been deleted.
    credential_id: Option<Uuid>,
    outcome: AttemptOutcome,
    /// For a success: whether a new version was stored. `null` otherwise.
    new_version: Option<bool>,
    /// The protocol it went over; `null` when that is not known (an attempt from before Yagra
    /// chose one per attempt, or a result Yagra was no longer waiting for).
    input: Option<Protocol>,
}

#[cfg(test)]
impl AttemptView {
    /// Every field filled, for the MCP canary.
    pub(crate) fn sample() -> Self {
        Self {
            at: Utc::now(),
            credential_id: Some(Uuid::nil()),
            outcome: AttemptOutcome::Success,
            new_version: Some(true),
            input: Some(Protocol::Ssh),
        }
    }
}

impl From<Attempt> for AttemptView {
    fn from(a: Attempt) -> Self {
        Self {
            at: a.at,
            credential_id: a.credential_id,
            outcome: a.outcome,
            new_version: a.new_version,
            input: a.input,
        }
    }
}

/// How many attempts the node view carries.
const VIEW_ATTEMPTS: i64 = 10;

/// One node's config backup.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigBackupView {
    enabled: bool,
    /// The node's own order of CLI logins; `null` means every CLI login in the try order.
    login_order: Option<Vec<Uuid>>,
    /// The logins this node tries, in order (`login_order` with deleted ones dropped, or every CLI
    /// login).
    candidates: Vec<Uuid>,
    /// The login handed to oxidized: the one being tried, or the one that works.
    credential_id: Option<Uuid>,
    /// `credential_id` has fetched successfully.
    login_confirmed: bool,
    /// Yagra asked oxidized for a fetch and has not heard how it ended.
    pending: bool,
    /// When the lockout limits allow the next try; `null` when one may be tried now, or none is due.
    try_after: Option<DateTime<Utc>>,
    /// What `try_after` waits for; `null` when it is `null`.
    wait_reason: Option<rotation::WaitReason>,
    /// How often the next login has failed across every node in the last hour, while that is what
    /// `wait_reason` names; `null` otherwise.
    login_failures: Option<usize>,
    /// The login tried next while none is known to work; `null` once one works, while a fetch is
    /// out, or when none is left.
    due_credential_id: Option<Uuid>,
    /// Every candidate failed in this pass, or the device did not answer for too long; nothing is
    /// tried until a fetch is asked for, the order changes, a CLI login is added or changed, or a
    /// device that did not answer is seen back by monitoring.
    exhausted: bool,
    /// The newest attempts, newest first.
    attempts: Vec<AttemptView>,
    /// How each login's newest try ended since the search last started over, one per login and
    /// protocol tried, so a login tried over SSH and telnet is listed twice (`attempts` is too short
    /// to say it for a node with many logins).
    login_results: Vec<AttemptView>,
    /// When a fetch last worked, from every attempt rather than the newest few; `null` when none
    /// has or the backup is switched off.
    last_success_at: Option<DateTime<Utc>>,
    /// The node has gone without a fetch that worked for longer than core allows, or its "config
    /// backup not fetched" alert is open and no fetch has worked since - the judgement that opens
    /// and closes that alert (ADR-240 decision 6), whether or not a maintenance window holds it
    /// back. `false` while switched off.
    stale: bool,
    /// How the device's command line is reached: `ssh_then_telnet` lets Yagra pick SSH or telnet
    /// for each attempt (ADR-242); `ssh` or `telnet` fixes it.
    input: BackupInput,
    /// The logins tried over one protocol alone; a login not listed is tried over both. Empty when
    /// `input` fixes one protocol.
    login_protocols: Vec<LoginProtocol>,
    /// The protocol of the login being tried or next due, or the one the working login goes over;
    /// `null` for an input this core does not know.
    protocol: Option<Protocol>,
    /// How fast it tries its logins: one set of lockout limits each (stage 3 decision 27).
    scan_mode: ScanMode,
    /// The model a person picked; `null` means "from the profile".
    model_override: Option<String>,
    /// The model the node's profile maps to, if any.
    profile_model: Option<String>,
    /// Whether it is fetched, or the one thing to fix.
    readiness: Readiness,
    status: Option<BackupStatusView>,
    /// The models a person may pick.
    models: Vec<String>,
    /// Whether this deployment has an oxidized at all.
    available: bool,
    /// Whether Yagra can save this node's model (ADR-222): the model it is fetched with has a
    /// save command in Yagra's table.
    save_supported: bool,
    /// Yagra saves it on its own after a fetch finds it unsaved (ADR-222 Inc.11). Switched with
    /// `POST /api/v1/config-backups/auto-save`.
    auto_save: bool,
    /// The one save that shows automatic save works is still to be made (Inc.13).
    auto_save_testing: bool,
    /// The newest saves, newest first.
    saves: Vec<SaveRecord>,
    /// Running and startup differ, from the save script's last comparison (Inc.9); `null` ⇒ they
    /// agreed, or this model is not compared over the command line.
    unsaved: Option<UnsavedView>,
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/config-backup", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "The node's config backup: configuration, whether it is fetched, the login being tried or that works, the latest attempts", body = ConfigBackupView),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_config_backup(
    _perm: RequireView,
    _visible: VisibleNode,
    admin: Admin,
    axum::extract::State(st): axum::extract::State<ApiState>,
    Path(node_id): Path<Uuid>,
) -> ApiResult<Json<ConfigBackupView>> {
    let repo = &admin.config_backup;
    let row = repo
        .get_with_rotation(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    let platform = repo.platform(node_id).await.map_err(|e| read_failed(&e))?;
    let status = repo.status(node_id).await.map_err(|e| read_failed(&e))?;
    let saves = admin
        .config_saves
        .recent(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    let unsaved = admin
        .config_saves
        .unsaved_of(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    let attempts = repo
        .attempts_of(node_id, VIEW_ATTEMPTS)
        .await
        .map_err(|e| read_failed(&e))?;
    let login_results = repo
        .login_results(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    let watched = repo
        .stale_watch_node(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    let logins = rotation::cli_logins(&admin.creds)
        .await
        .map_err(|e| read_failed(&e))?;
    let auto_save = repo
        .auto_save_of(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    let auto_save_testing = repo
        .save_test_waiting(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    let (cfg, rot) = row.unwrap_or((
        NodeConfigBackup {
            enabled: false,
            login_order: None,
            input: BackupInput::SshThenTelnet,
            login_protocols: Vec::new(),
            model_override: None,
            scan_mode: ScanMode::Normal,
        },
        yagra_base::config_backup::Rotation::default(),
    ));
    let candidates = rotation::candidates(cfg.login_order.as_deref(), &logins);
    let cfg_model_override = cfg.model_override.clone();
    let readiness = readiness_of(&admin, node_id, Some(&cfg))
        .await
        .map_err(|e| read_failed(&e))?;
    let now = Utc::now();
    let pending = rotation::in_flight(rot.requested_at, now);
    let step = if readiness == Readiness::Ready && !pending {
        rotation::step_of(repo, &admin.creds, &admin.config_relay, node_id, now)
            .await
            .map_err(|e| read_failed(&e))?
    } else {
        None
    };
    // Once a login works nothing is being looked for, so the limits hold nothing back: the scheduled
    // run and a person's fetch wait for neither.
    let search = step.filter(|_| !rotation::settled(&rot, &candidates));
    let due_credential_id = match search {
        Some(Step::Fetch(c, _) | Step::Wait { credential: c, .. }) => Some(c),
        Some(Step::Exhausted | Step::NoCandidate) | None => None,
    };
    let wait_reason = match search {
        Some(Step::Wait {
            credential, until, ..
        }) => {
            let hold = if rot.limit_lifted_at.is_some() {
                None
            } else {
                rotation::login_holds(repo, &admin.creds, &logins, now)
                    .await
                    .map_err(|e| read_failed(&e))?
                    .remove(&credential)
            };
            let last = attempts.first().filter(|a| rotation::still_says(&rot, a));
            let last = last.map(|a| a.outcome);
            Some((rotation::wait_reason(until, hold, last), hold))
        }
        // Due now, and the search starts nothing while another device's fetch is out.
        Some(Step::Fetch(..))
            if !rotation::may_reload(repo, now)
                .await
                .map_err(|e| read_failed(&e))? =>
        {
            Some((rotation::WaitReason::OtherBackup, None))
        }
        _ => None,
    };
    let login_failures = held_failures(wait_reason);
    let protocol = match step {
        Some(Step::Fetch(_, p) | Step::Wait { protocol: p, .. }) => Some(p),
        Some(Step::Exhausted | Step::NoCandidate) | None => cfg.protocol_now(&rot),
    };
    // A deleted login stays in the stored lists, and what is answered here is what a save sends back.
    let login_protocols = cfg
        .login_protocols
        .iter()
        .copied()
        .filter(|o| candidates.contains(&o.credential_id))
        .collect();
    Ok(Json(ConfigBackupView {
        enabled: cfg.enabled,
        login_order: cfg.login_order,
        candidates,
        credential_id: rot.credential_id,
        login_confirmed: rot.login_confirmed,
        pending,
        try_after: match search {
            Some(Step::Wait { until, .. }) => Some(until),
            _ => None,
        },
        wait_reason: wait_reason.map(|(r, _)| r),
        login_failures,
        due_credential_id,
        exhausted: step == Some(Step::Exhausted),
        attempts: attempts.into_iter().map(AttemptView::from).collect(),
        login_results: login_results.into_iter().map(AttemptView::from).collect(),
        last_success_at: watched.and_then(|w| w.last_success_at),
        stale: watched.is_some_and(|w| {
            let open = st
                .alerts
                .config_stale_alert_open(yagra_common::NodeId::from(node_id));
            oxidized::stale::is_stale(&w, now, open)
        }),
        input: cfg.input,
        login_protocols,
        protocol,
        scan_mode: cfg.scan_mode,
        model_override: cfg.model_override,
        profile_model: oxidized::source::model_of(None, &platform),
        readiness,
        status: status.map(|s| BackupStatusView {
            status: s.status,
            last_end: s.last_end,
            observed_at: s.observed_at,
        }),
        models: yagra_common::oxidized_model::MODELS
            .iter()
            .map(|m| (*m).to_owned())
            .collect(),
        available: admin.oxidized.is_some(),
        save_supported: oxidized::source::model_of(cfg_model_override.as_deref(), &platform)
            .is_some_and(|m| yagra_common::config_save::commands_for(&m).is_some()),
        auto_save,
        auto_save_testing,
        saves,
        unsaved: UnsavedView::of(unsaved),
    }))
}

/// A node's config-backup configuration.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct ConfigBackupBody {
    enabled: bool,
    /// The node's own order of CLI logins. Omitted or `null`: every CLI login, in the try order of
    /// Credentials & secrets.
    #[serde(default)]
    login_order: Option<Vec<Uuid>>,
    /// Deprecated: one login, read as `login_order: [credential_id]`. Refused together with
    /// `login_order`.
    #[serde(default)]
    credential_id: Option<Uuid>,
    input: BackupInput,
    /// The logins to try over one protocol alone, for `input` `ssh_then_telnet` (ADR-242). A login
    /// not listed is tried over both; leave a login out of `login_order` not to try it at all.
    /// Omitted: every login over both.
    #[serde(default)]
    login_protocols: Vec<LoginProtocol>,
    #[serde(default)]
    model_override: Option<String>,
    /// How fast it tries its logins. Omitted: `normal`.
    #[serde(default)]
    scan_mode: ScanMode,
}

/// The most logins one node's order may name.
const MAX_ORDER: usize = 200;

/// Refuse an order of logins a node may not be given: too long, a login named twice, or one that
/// is not a CLI login. The one check behind the PUT and the switch (ADR-240 Inc.2 decision 12).
async fn check_login_order(admin: &super::AdminState, order: &[Uuid]) -> ApiResult<()> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    if order.len() > MAX_ORDER {
        return Err(bad("too many logins in the order"));
    }
    let mut seen = std::collections::HashSet::new();
    if !order.iter().all(|id| seen.insert(*id)) {
        return Err(bad("a login appears twice in the order"));
    }
    let logins = rotation::cli_logins(&admin.creds)
        .await
        .map_err(|e| read_failed(&e))?;
    if !order.iter().all(|id| logins.contains(id)) {
        return Err(bad("every login in the order must be a CLI login"));
    }
    Ok(())
}

/// The logins held to one protocol, checked and in one stable order: they go with the automatic
/// search alone, each is named once, and each is a login that is tried (`order`, every CLI login when
/// it is `None`).
async fn check_login_protocols(
    admin: &super::AdminState,
    input: Option<BackupInput>,
    order: Option<&[Uuid]>,
    mut only: Vec<LoginProtocol>,
) -> ApiResult<Vec<LoginProtocol>> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    if only.is_empty() {
        return Ok(only);
    }
    if input != Some(BackupInput::SshThenTelnet) {
        return Err(bad("login_protocols goes with input ssh_then_telnet"));
    }
    if only.len() > MAX_ORDER {
        return Err(bad("too many logins in login_protocols"));
    }
    let mut seen = HashSet::new();
    if !only.iter().all(|o| seen.insert(o.credential_id)) {
        return Err(bad("a login appears twice in login_protocols"));
    }
    let logins = rotation::cli_logins(&admin.creds)
        .await
        .map_err(|e| read_failed(&e))?;
    let tried = rotation::candidates(order, &logins);
    if !only.iter().all(|o| tried.contains(&o.credential_id)) {
        return Err(bad("login_protocols names a login that is not tried"));
    }
    only.sort_by_key(|o| (o.protocol.as_str(), o.credential_id));
    Ok(only)
}

#[utoipa::path(
    put, path = "/api/v1/nodes/{node_id}/config-backup", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    request_body = ConfigBackupBody,
    responses(
        (status = 204, description = "Saved; the bundled oxidized is asked to re-read its node list. Changing the order starts the logins afresh, and so does switching it on unless a login had been found that works, which is kept. Changing which protocols they go over does too, unless the login that works may still go over the protocol it works over"),
        (status = 400, description = "An unknown input or model, a login that is not a CLI login, a repeated one, `login_protocols` with a fixed input or naming a login that is not tried, or both `login_order` and `credential_id` (`invalid_config_backup`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig; or the backup is switched on by an account restricted to folders (`scope_unsupported`), by a role without ManageCredentials, or by an API token (`login_not_permitted`)", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn put_config_backup(
    _perm: RequireManageConfig,
    // Optional: needed only to switch the backup on (below).
    hand_out: MayHandOutLogins,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(node_id): Path<Uuid>,
    Json(body): Json<ConfigBackupBody>,
) -> ApiResult<StatusCode> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    if body.input == BackupInput::Unknown {
        return Err(bad("input must be ssh, telnet or ssh_then_telnet"));
    }
    if body.scan_mode == ScanMode::Unknown {
        return Err(bad("scan_mode must be rapid, normal or slow"));
    }
    let model_override = body
        .model_override
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty());
    if let Some(m) = model_override.as_deref() {
        if !yagra_common::oxidized_model::is_model(m) {
            return Err(bad("model is not one Yagra offers"));
        }
    }
    let login_order = match (body.login_order, body.credential_id) {
        (Some(_), Some(_)) => return Err(bad("send login_order or credential_id, not both")),
        (Some(order), None) => Some(order),
        (None, Some(one)) => Some(vec![one]),
        (None, None) => None,
    };
    if let Some(order) = login_order.as_deref() {
        check_login_order(&admin, order).await?;
    }
    if body.enabled {
        refuse_scoped_login(&scope)?;
        hand_out.check()?;
    }
    let login_protocols = check_login_protocols(
        &admin,
        Some(body.input),
        login_order.as_deref(),
        body.login_protocols,
    )
    .await?;
    let mut before = admin
        .config_backup
        .get_with_rotation(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    // A login deleted since stays in the stored lists, and the GET a save starts from leaves it
    // out: compared as it is, saving any other setting would read as a change of protocols.
    if let Some((b, _)) = before
        .as_mut()
        .filter(|(b, _)| !b.login_protocols.is_empty())
    {
        let logins = rotation::cli_logins(&admin.creds)
            .await
            .map_err(|e| read_failed(&e))?;
        let tried = rotation::candidates(b.login_order.as_deref(), &logins);
        b.login_protocols
            .retain(|o| tried.contains(&o.credential_id));
    }
    let cfg = NodeConfigBackup {
        enabled: body.enabled,
        login_order,
        input: body.input,
        login_protocols,
        model_override,
        scan_mode: body.scan_mode,
    };
    let restart = before.as_ref().is_none_or(|(b, rot)| {
        restarts_logins(b.enabled, rot.login_confirmed, cfg.enabled)
            || b.login_order != cfg.login_order
            || protocols_restart(b, &cfg, rot)
    });
    let saved = admin
        .config_backup
        .put(node_id, &cfg, restart)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "save config backup",
                "failed to save config backup",
            )
        })?;
    if !saved {
        return Err(ApiError::not_found(
            "node_not_found",
            format!("no node {node_id}"),
        ));
    }
    reload_quietly(&admin).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Whether switching a node on starts its logins afresh (ADR-224 decision 8). A node switched back
/// on keeps the login that worked before it was switched off: searching again from the top of the
/// order would send every login ahead of it to the device and spend the lockout limits doing so.
/// One with no working login starts its pass again, as it always has. A changed order restarts
/// either way — that is decided beside this, by the caller.
fn restarts_logins(was_enabled: bool, login_confirmed: bool, enabled: bool) -> bool {
    !was_enabled && enabled && !login_confirmed
}

/// Whether a change of which protocols the logins go over starts them afresh (ADR-242 decision 11):
/// any change does, unless a login works and may still go over the protocol it works over.
fn protocols_restart(before: &NodeConfigBackup, after: &NodeConfigBackup, rot: &Rotation) -> bool {
    let works = rot.login_confirmed && before.protocol_now(rot) == after.protocol_now(rot);
    before.reach() != after.reach() && !works
}

/// A CLI login is shared by every folder, like every credential (`credentials_are_deployment_wide`).
/// A folder-scoped caller could otherwise switch the backup on for a node of theirs whose address
/// they control, and oxidized would hand that address the passwords. Switching off stays theirs.
fn refuse_scoped_login(scope: &super::scope::NodeScope) -> Result<(), ApiError> {
    super::scope::require_fleet_wide(
        scope,
        "a CLI login is shared by every folder, so an account restricted to folders cannot \
         switch config backup on",
    )
}

/// Whether this caller may hand a node's CLI logins to its address: switching the backup on, or
/// rescanning. It takes a role that manages credentials and a person signed in (ADR-210 stage 8,
/// decision 73). The API token refusal is the part that matters: a token is unattended and
/// copyable, and one that could switch backups on could hand every login out in a loop. Before
/// stage 8 this was `RevealCredentials`, which tokens never hold; that permission is the Admin's
/// alone now, and the Operator keeps this act.
///
/// Never rejects on its own: switching OFF needs neither, so the handler asks [`Self::check`] only
/// on the branch that hands logins out.
pub(super) struct MayHandOutLogins(bool);

#[axum::async_trait]
impl axum::extract::FromRequestParts<ApiState> for MayHandOutLogins {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        st: &ApiState,
    ) -> Result<Self, Self::Rejection> {
        let creds = RequireManageCredentials::from_request_parts(parts, st)
            .await
            .is_ok();
        let person = Caller::from_request_parts(parts, st).await.is_ok();
        Ok(Self(creds && person))
    }
}

impl MayHandOutLogins {
    /// The answer without refusing: changing a node's address asks it to decide whether the
    /// backup's lock moves with the address (ADR-281 decision 6).
    pub(super) fn allowed(&self) -> bool {
        self.0
    }

    fn check(&self) -> Result<(), ApiError> {
        if self.0 {
            return Ok(());
        }
        Err(ApiError::forbidden_code(
            "login_not_permitted",
            "switching config backup on hands CLI logins to the device; it needs the Manage \
             credentials permission and a signed-in person, never an API token",
        ))
    }
}

/// One stored version.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigVersion {
    pub(crate) oid: String,
    /// When it was stored. `null` when oxidized printed a time this could not read.
    pub(crate) stored_at: Option<DateTime<Utc>>,
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/config-backup/versions", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "Stored versions, newest first", body = Vec<ConfigVersion>),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see", body = super::error::ErrorBody),
        (status = 502, description = "The bundled oxidized did not answer (`oxidized_unreachable`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn list_versions(
    _perm: RequireView,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
) -> ApiResult<Json<Vec<ConfigVersion>>> {
    Ok(Json(versions_of(&admin, node_id).await?))
}

/// Where the next page of attempts starts.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct AttemptCursor {
    before_at: DateTime<Utc>,
    before_id: i64,
}

/// A page of a node's login attempts, newest first.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct AttemptsPage {
    pub(crate) attempts: Vec<AttemptView>,
    /// Pass both fields back to read the next page; `null` when this is the last one.
    pub(crate) next: Option<AttemptCursor>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct AttemptsQuery {
    /// Attempts to return (1-500, default 100).
    limit: Option<i64>,
    /// `next.before_at` of the page before, together with `before_id`.
    before_at: Option<String>,
    /// `next.before_id` of the page before, together with `before_at`.
    before_id: Option<i64>,
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/config-backup/attempts", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id"), AttemptsQuery),
    responses(
        (status = 200, description = "Every login attempt still on record, newest first: the login, the protocol it went over and how it ended. Attempts are kept 30 days, and for a node whose login works the last one of each login and protocol is kept longer", body = AttemptsPage),
        (status = 400, description = "Half a cursor, or one that is not a time (`invalid_cursor`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see", body = super::error::ErrorBody),
        (status = 503, description = "Inventory storage is unavailable (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_attempts(
    _perm: RequireView,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
    Query(q): Query<AttemptsQuery>,
) -> ApiResult<Json<AttemptsPage>> {
    let before = super::util::keyset_cursor(q.before_at.as_deref(), q.before_id, "before_at")?;
    Ok(Json(attempts_page(&admin, node_id, before, q.limit).await?))
}

/// One page of a node's attempts, shared with `/mcp`'s `get_node_config(view=attempts)`. The caller
/// has already checked the node's visibility.
pub(crate) async fn attempts_page(
    admin: &super::AdminState,
    node_id: Uuid,
    before: Option<(DateTime<Utc>, i64)>,
    limit: Option<i64>,
) -> ApiResult<AttemptsPage> {
    let limit = super::util::page_limit(limit, 100, 500);
    let rows = admin
        .config_backup
        .attempts_page(node_id, before, limit)
        .await
        .map_err(|e| read_failed(&e))?;
    let next = super::util::cursor_if_full(&rows, limit, |(id, a)| AttemptCursor {
        before_at: a.at,
        before_id: *id,
    });
    Ok(AttemptsPage {
        attempts: rows.into_iter().map(|(_, a)| a.into()).collect(),
        next,
    })
}

/// A node's stored versions, newest first — what `GET …/versions` answers, shared with `/mcp`'s
/// `get_node_config` (ADR-210 stage 10). The caller has already checked the node's visibility.
pub(crate) async fn versions_of(
    admin: &super::AdminState,
    node_id: Uuid,
) -> ApiResult<Vec<ConfigVersion>> {
    let ox = oxidized_of(admin)?;
    // 🚨 A node oxidized does not hold answers its history with a 500 (`NodeNotFound`), which read
    // as "the config backup service did not answer" under the table of every node not switched on
    // yet — measured on a lab deployment. So the answer is none, without asking, for a node not in
    // the list: one switched off, or one with no model or connection. A node still looking for a
    // login is in it, parked (`source::source_nodes`, stage 3 decision 26), so its versions show.
    let listed = admin
        .config_backup
        .get(node_id)
        .await
        .ok()
        .flatten()
        .filter(|c| c.enabled && c.input.protocol(None).is_some());
    let Some(cfg) = listed else {
        return Ok(Vec::new());
    };
    let platform = admin
        .config_backup
        .platform(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    if oxidized::source::model_of(cfg.model_override.as_deref(), &platform).is_none() {
        return Ok(Vec::new());
    }
    let versions = ox
        .client
        .versions(node_id)
        .await
        .map_err(|e| oxidized_failed(&e))?;
    Ok(versions
        .into_iter()
        .map(|v| ConfigVersion {
            stored_at: v.committed(),
            oid: v.oid,
        })
        .collect())
}

/// A Git object id: 40 lowercase hexadecimal characters. Checked before it reaches oxidized's
/// query string.
pub(super) fn check_oid(oid: &str) -> Result<(), ApiError> {
    if oid.len() == 40
        && oid
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err(ApiError::bad_request("invalid_oid", "not a version id"))
    }
}

/// One version's text.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigText {
    oid: String,
    text: String,
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/config-backup/versions/{oid}", tag = "nodes",
    params(
        ("node_id" = Uuid, Path, description = "Node id"),
        ("oid" = String, Path, description = "Version id from `…/versions`"),
    ),
    responses(
        (status = 200, description = "The stored configuration text", body = ConfigText),
        (status = 400, description = "Not a version id (`invalid_oid`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see, or not one of its versions (`config_version_not_found`)", body = super::error::ErrorBody),
        (status = 502, description = "The bundled oxidized did not answer (`oxidized_unreachable`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn get_version(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path((node_id, oid)): Path<(Uuid, String)>,
) -> ApiResult<Json<ConfigText>> {
    let text = version_text_of(&admin, node_id, &oid).await?;
    Ok(Json(ConfigText { oid, text }))
}

/// One version's text — what `GET …/versions/{oid}` answers, shared with `/mcp`'s
/// `get_node_config` (ADR-210 stage 10). Checks the id; the caller has already checked the
/// permission and the node's visibility.
pub(crate) async fn version_text_of(
    admin: &super::AdminState,
    node_id: Uuid,
    oid: &str,
) -> ApiResult<String> {
    check_oid(oid)?;
    let ox = oxidized_of(admin)?;
    ox.client
        .version_text(node_id, oid)
        .await
        .map_err(|e| oxidized_failed(&e))?
        .ok_or_else(no_such_version)
}

/// A version id that is not one of the node's versions (ADR-210 stage 9: oxidized's repository
/// also holds the fetched backup destination, whose commits are not any node's history).
fn no_such_version() -> ApiError {
    ApiError::not_found(
        "config_version_not_found",
        "not one of this node's versions",
    )
}

/// Which two versions to compare.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub(super) struct DiffQuery {
    /// The older version.
    from: String,
    /// The newer version.
    to: String,
}

/// How a line of a diff relates the two versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DiffLineKind {
    /// In both.
    Same,
    /// Only in the newer.
    Added,
    /// Only in the older.
    Removed,
}

/// One line of a diff.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct DiffLine {
    kind: DiffLineKind,
    text: String,
}

/// Two versions compared line by line.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigDiff {
    from: String,
    to: String,
    lines: Vec<DiffLine>,
}

/// The line diff of two texts. Pure, so the arithmetic is tested without oxidized.
fn diff_lines(old: &str, new: &str) -> Vec<DiffLine> {
    similar::TextDiff::from_lines(old, new)
        .iter_all_changes()
        .map(|c| DiffLine {
            kind: match c.tag() {
                similar::ChangeTag::Equal => DiffLineKind::Same,
                similar::ChangeTag::Insert => DiffLineKind::Added,
                similar::ChangeTag::Delete => DiffLineKind::Removed,
            },
            text: c.value().trim_end_matches(['\r', '\n']).to_owned(),
        })
        .collect()
}

#[utoipa::path(
    get, path = "/api/v1/nodes/{node_id}/config-backup/diff", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id"), DiffQuery),
    responses(
        (status = 200, description = "The two versions compared line by line", body = ConfigDiff),
        (status = 400, description = "Not a version id (`invalid_oid`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see, or not one of its versions (`config_version_not_found`)", body = super::error::ErrorBody),
        (status = 502, description = "The bundled oxidized did not answer (`oxidized_unreachable`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn get_diff(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
    Query(q): Query<DiffQuery>,
) -> ApiResult<Json<ConfigDiff>> {
    check_oid(&q.from)?;
    check_oid(&q.to)?;
    let ox = oxidized_of(&admin)?;
    let old = ox
        .client
        .version_text(node_id, &q.from)
        .await
        .map_err(|e| oxidized_failed(&e))?
        .ok_or_else(no_such_version)?;
    let new = ox
        .client
        .version_text(node_id, &q.to)
        .await
        .map_err(|e| oxidized_failed(&e))?
        .ok_or_else(no_such_version)?;
    Ok(Json(ConfigDiff {
        lines: diff_lines(&old, &new),
        from: q.from,
        to: q.to,
    }))
}

#[utoipa::path(
    post, path = "/api/v1/nodes/{node_id}/config-backup/fetch", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 202, description = "Asked; the bundled oxidized fetches the node now with its next login, without waiting for the lockout limits — they hold back only the automatic rotation. A pass in which every login failed starts again"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see", body = super::error::ErrorBody),
        (status = 409, description = "The node is not switched on or not ready, a fetch is already out for it, or the login it needs cannot be handed to oxidized while another node's fetch is out (`config_backup_not_ready`, `config_backup_pending`, `config_backup_busy`)", body = super::error::ErrorBody),
        (status = 502, description = "The bundled oxidized did not answer (`oxidized_unreachable`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn fetch_now(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    start_fetch(&admin, node_id).await?;
    Ok(StatusCode::ACCEPTED)
}

/// Ask oxidized to fetch one node now, with its next login and without waiting for the lockout
/// limits. Shared by **Fetch now** and the save button, whose save runs after this fetch succeeds
/// (ADR-222 decision 7). The errors are the ones `fetch_now` documents.
pub(super) async fn start_fetch(admin: &Admin, node_id: Uuid) -> ApiResult<()> {
    let ox = oxidized_of(admin)?;
    let repo = &admin.config_backup;
    let now = Utc::now();
    let rot = repo
        .get_with_rotation(node_id)
        .await
        .map_err(|e| read_failed(&e))?
        .map(|(_, r)| r);
    if rot
        .as_ref()
        .is_some_and(|r| rotation::in_flight(r.requested_at, now))
    {
        return Err(ApiError::conflict(
            "config_backup_pending",
            "a fetch is already out for this node",
        ));
    }
    let not_ready = || {
        ApiError::conflict(
            "config_backup_not_ready",
            "this node is not switched on for config backup, or has nothing to fetch with",
        )
    };
    let mut step = rotation::step_of(repo, &admin.creds, &admin.config_relay, node_id, now)
        .await
        .map_err(|e| read_failed(&e))?
        .ok_or_else(not_ready)?;
    if step == Step::Exhausted {
        // Asked for by a person: every login gets one more pass.
        repo.restart_round(node_id)
            .await
            .map_err(|e| read_failed(&e))?;
        step = rotation::step_of(repo, &admin.creds, &admin.config_relay, node_id, now)
            .await
            .map_err(|e| read_failed(&e))?
            .ok_or_else(not_ready)?;
    }
    match rotation::login_to_force(step) {
        Some((credential, protocol)) => {
            // A node fetched again with the login that already works, over the protocol it works
            // over, is in oxidized's list as it is, so it needs no reload. Any other login has to reach the list first, and the list
            // may not be read again while another fetch is out (`rotation::may_reload`).
            let reload = !rot.as_ref().is_some_and(|r| {
                r.login_confirmed
                    && r.credential_id == Some(credential)
                    && r.try_input.unwrap_or(Protocol::Ssh) == protocol
            });
            if reload
                && !rotation::may_reload(repo, now)
                    .await
                    .map_err(|e| read_failed(&e))?
            {
                return Err(ApiError::conflict(
                    "config_backup_busy",
                    "another node's fetch is out; this one can start when it has answered",
                ));
            }
            let started = repo
                .dispatch(
                    node_id,
                    credential,
                    protocol,
                    now,
                    now - rotation::REQUEST_TIMEOUT,
                )
                .await
                .map_err(|e| read_failed(&e))?;
            if !started {
                return Err(ApiError::conflict(
                    "config_backup_pending",
                    "a fetch is already out for this node",
                ));
            }
            let asked = async {
                if reload {
                    ox.client.reload().await?;
                }
                ox.client.fetch_now(node_id).await
            }
            .await;
            if let Err(e) = asked {
                // oxidized never got the request, so nothing may later count it as a login.
                repo.clear_request(node_id).await.ok();
                return Err(oxidized_failed(&e));
            }
            Ok(())
        }
        None => Err(not_ready()),
    }
}

#[utoipa::path(
    post, path = "/api/v1/nodes/{node_id}/config-backup/cancel", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 204, description = "The fetch that was out is cut: its relay connection is closed, a new one is refused until that fetch has reported (five minutes at most), and the attempt is recorded as `cancelled` — not counted as a refused login nor as a device that did not answer. A node still looking for a login tries the same one again after the interval a silent device gets; a node whose login works is fetched again in the next scheduled run"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see", body = super::error::ErrorBody),
        (status = 409, description = "No fetch is out for this node (`config_backup_not_pending`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn cancel_fetch(
    _perm: RequireManageConfig,
    _visible: VisibleNode,
    admin: Admin,
    Path(node_id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    oxidized_of(&admin)?;
    let repo = &admin.config_backup;
    let pending = repo
        .get_with_rotation(node_id)
        .await
        .map_err(|e| read_failed(&e))?
        .is_some_and(|(_, r)| rotation::in_flight(r.requested_at, Utc::now()));
    if !pending {
        return Err(ApiError::conflict(
            "config_backup_not_pending",
            "no fetch is out for this node",
        ));
    }
    admin.config_relay.cancel(node_id);
    repo.record_result(node_id, AttemptOutcome::Cancelled, None)
        .await
        .map_err(|e| read_failed(&e))?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post, path = "/api/v1/nodes/{node_id}/config-backup/rescan", tag = "nodes",
    params(("node_id" = Uuid, Path, description = "Node id")),
    responses(
        (status = 204, description = "The login that worked is forgotten and the node's logins are tried again from the top of its order, by the rotation and within the lockout limits; nothing is sent to the device by this call"),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig; or the caller lacks ManageCredentials or is an API token (`login_not_permitted`), or is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 404, description = "No such node the caller can see, or it has no config backup", body = super::error::ErrorBody),
    ),
)]
async fn rescan_logins(
    _perm: RequireManageConfig,
    // It hands the node's logins out again, so it takes what switching the backup on takes.
    hand_out: MayHandOutLogins,
    _visible: VisibleNode,
    Scoped(scope): Scoped,
    admin: Admin,
    Path(node_id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    refuse_scoped_login(&scope)?;
    hand_out.check()?;
    let found = admin
        .config_backup
        .forget_login(node_id)
        .await
        .map_err(|e| read_failed(&e))?;
    if found {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(
            "config_backup_not_found",
            "this node has no config backup",
        ))
    }
}

/// One node in the fleet-wide list.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigBackupRow {
    node_id: Uuid,
    name: String,
    /// The folder the node is filed in; `null` at the top level.
    group_id: Option<Uuid>,
    /// Whether it is fetched.
    enabled: bool,
    /// Whether it has settings; `false` for a node that was never switched on.
    configured: bool,
    /// The model it is fetched with: the one picked, else its profile's; `null` when neither names
    /// one, and then it cannot be switched on from the list.
    model: Option<String>,
    /// How it is reached; `null` until it has settings.
    input: Option<BackupInput>,
    /// The login being tried or that works.
    credential_id: Option<Uuid>,
    login_confirmed: bool,
    /// A fetch is out and not yet answered.
    pending: bool,
    /// It is still looking for its login and has at least one it has not tried in this pass, so a
    /// refused login is not the end of the search. `false` once every login has failed, when its
    /// login works, and when it is not fetched whatever its poller does (switched off, no model,
    /// its address changed).
    logins_left: bool,
    /// How many logins it tries, in order, until one works. While a login is still to be tried,
    /// those that go over the protocol the search is on.
    logins_total: usize,
    /// How many of them have failed in the current search. When SSH has failed every one, the
    /// search goes through them again over telnet and this counts from zero again; once nothing is
    /// left to try it is every one that failed. Read it while `login_confirmed` is `false`; once a
    /// login works, it still counts the ones that failed before it.
    logins_failed: usize,
    /// Every login was tried and the device refused each one. `false` when any of them failed
    /// another way (a timeout after login, a fetch that did not report back), since that login may
    /// be right. Over telnet a refusal cannot be told from another failure, so it reads `false`.
    logins_all_refused: bool,
    /// When the lockout limits next allow a try, as the leader last worked it out.
    try_after: Option<DateTime<Utc>>,
    /// What `try_after` waits for; `null` when it is `null`.
    wait_reason: Option<rotation::WaitReason>,
    /// How often the next login has failed across every node in the last hour, while that is what
    /// `wait_reason` names; `null` otherwise.
    login_failures: Option<usize>,
    /// The login tried next while `logins_left` is true; `null` otherwise, and while a fetch is
    /// out.
    due_credential_id: Option<Uuid>,
    /// The newest attempt; `null` when none has been made.
    last: Option<AttemptView>,
    /// When a fetch last succeeded.
    last_success_at: Option<DateTime<Utc>>,
    /// Whether a poller can carry the node's login session (ADR-210 stage 5 decision 48).
    poller: PollerReach,
    /// Yagra saves it on its own after a fetch finds it unsaved (ADR-222 Inc.11).
    auto_save: bool,
    /// The one save that shows automatic save works is still to be made (Inc.13).
    auto_save_testing: bool,
    /// A fetch someone asked for waits for its turn (Inc.14), or a login someone asked to have tried
    /// now does (ADR-240 decision 18).
    fetch_waiting: bool,
    /// Yagra has a save command for its model, so automatic save can be switched on once it is
    /// backed up (Inc.11 decision 16).
    save_supported: bool,
    /// The newest save Yagra made on its own; `null` when it has made none. A run that found
    /// nothing to save leaves no record (decision 13), so this is the last time it actually saved
    /// or failed to.
    last_auto_save: Option<SaveRecord>,
    /// The newest save, whoever asked for it, waiting and running ones included (Inc.15); `null`
    /// when there has been none.
    last_save: Option<SaveRecord>,
    /// When a save last succeeded, whoever asked for it and whatever has failed since; `null` when
    /// none has. A run that found nothing to save does not move it.
    last_saved_at: Option<DateTime<Utc>>,
}

/// Whether a node's config-backup login has a poller to go through (ADR-210 stage 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PollerReach {
    /// A live poller polls it and carries the relay.
    Ready,
    /// No live poller polls it.
    NoPoller,
    /// The poller that polls it predates the relay.
    PollerTooOld,
    /// The poller carries the relay and the bus refuses it the subscription.
    RelayRefused,
}

impl From<&oxidized::relay::Route> for PollerReach {
    fn from(r: &oxidized::relay::Route) -> Self {
        match r {
            oxidized::relay::Route::Via(_) => Self::Ready,
            oxidized::relay::Route::NoPoller => Self::NoPoller,
            oxidized::relay::Route::PollerTooOld => Self::PollerTooOld,
            oxidized::relay::Route::RelayRefused => Self::RelayRefused,
        }
    }
}

/// How often the login has failed across the fleet, when that is what the node waits for.
fn held_failures(
    waits: Option<(rotation::WaitReason, Option<rotation::LoginHold>)>,
) -> Option<usize> {
    match waits {
        Some((rotation::WaitReason::LoginLimit, Some(hold))) => Some(hold.failures),
        _ => None,
    }
}

/// Every node in `state` that the caller can see. Shared by REST and MCP (which asks for `On`).
pub(crate) async fn config_backup_rows(
    admin: &super::AdminState,
    scope: &super::scope::NodeScope,
    state: OverviewState,
) -> Result<Vec<ConfigBackupRow>, ApiError> {
    let now = Utc::now();
    let rows = admin
        .config_backup
        .overview(scope.group_filter(), state)
        .await
        .map_err(|e| read_failed(&e))?;
    let logins = rotation::cli_logins(&admin.creds)
        .await
        .map_err(|e| read_failed(&e))?;
    let mut last_save = admin
        .config_saves
        .last_saves()
        .await
        .map_err(|e| read_failed(&e))?;
    let last_saved_at = admin
        .config_saves
        .last_saved_at()
        .await
        .map_err(|e| read_failed(&e))?;
    let mut last_auto = admin
        .config_saves
        .last_auto_saves()
        .await
        .map_err(|e| read_failed(&e))?;
    // Read only when a row waits: most reads of this list find every login settled.
    let holds = if rows
        .iter()
        .any(|r| r.rotation.next_try_at.is_some_and(|t| t > now))
    {
        rotation::login_holds(&admin.config_backup, &admin.creds, &logins, now)
            .await
            .map_err(|e| read_failed(&e))?
    } else {
        std::collections::HashMap::new()
    };
    Ok(rows
        .into_iter()
        .map(|r| {
            let model = oxidized::source::model_of(
                r.config.as_ref().and_then(|c| c.model_override.as_deref()),
                &r.platform,
            );
            let save_supported = model
                .as_deref()
                .is_some_and(|m| yagra_common::config_save::commands_for(m).is_some());
            let cands = rotation::candidates(
                r.config.as_ref().and_then(|c| c.login_order.as_deref()),
                &logins,
            );
            let reach = r.config.as_ref().map_or(
                Reach {
                    input: BackupInput::SshThenTelnet,
                    only: &[],
                },
                NodeConfigBackup::reach,
            );
            let (next, tally) =
                rotation::progress(&r.rotation, reach, &cands, &r.failures, r.last.as_ref());
            let logins_left = r.config.as_ref().is_some_and(|c| {
                c.enabled
                    && !r.address_changed
                    && c.input != BackupInput::Unknown
                    && model.is_some()
                    && next.is_some()
            });
            let pending = rotation::in_flight(r.rotation.requested_at, now);
            let due_credential_id = next.map(|(c, _)| c).filter(|_| logins_left && !pending);
            let try_after = r.rotation.next_try_at.filter(|t| *t > now);
            let wait_reason = try_after.map(|until| {
                let hold = due_credential_id
                    .filter(|_| r.rotation.limit_lifted_at.is_none())
                    .and_then(|c| holds.get(&c).copied());
                let last = r.last.as_ref();
                let last = last.filter(|a| rotation::still_says(&r.rotation, a));
                let last = last.map(|a| a.outcome);
                (rotation::wait_reason(until, hold, last), hold)
            });
            // A node sent on past the limits waits for its turn as a fetch asked for does.
            let sent_on =
                logins_left && rotation::waits_its_turn(&r.rotation, &cands, r.last.as_ref(), now);
            ConfigBackupRow {
                node_id: r.node_id,
                name: r.name,
                group_id: r.group_id,
                enabled: r.config.as_ref().is_some_and(|c| c.enabled),
                configured: r.config.is_some(),
                model,
                input: r.config.as_ref().map(|c| c.input),
                credential_id: r.rotation.credential_id,
                login_confirmed: r.rotation.login_confirmed,
                pending,
                logins_left,
                logins_total: tally.total,
                logins_failed: tally.failed,
                logins_all_refused: tally.all_refused,
                try_after,
                wait_reason: wait_reason.map(|(why, _)| why),
                login_failures: held_failures(wait_reason),
                due_credential_id,
                last: r.last.map(AttemptView::from),
                last_success_at: r.last_success_at,
                poller: PollerReach::from(&admin.config_relay.route(r.node_id)),
                auto_save: r.auto_save,
                auto_save_testing: r.auto_save_testing,
                fetch_waiting: r.fetch_waiting || sent_on,
                save_supported,
                last_auto_save: last_auto.remove(&r.node_id),
                last_save: last_save.remove(&r.node_id),
                last_saved_at: last_saved_at.get(&r.node_id).copied(),
            }
        })
        .collect())
}

/// Which nodes the list answers (ADR-224 decision 3).
#[derive(Debug, Clone, Copy, Default, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ListState {
    /// Switched on: the answer from before `state` existed.
    #[default]
    On,
    /// Switched off, settings kept.
    Off,
    /// Never switched on, on a profile that names its model.
    Never,
    /// The three together.
    All,
}

impl From<ListState> for OverviewState {
    fn from(s: ListState) -> Self {
        match s {
            ListState::On => Self::On,
            ListState::Off => Self::Off,
            ListState::Never => Self::Never,
            ListState::All => Self::All,
        }
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub(super) struct ListQuery {
    /// `on` (the default), `off`, `never` or `all`.
    #[serde(default)]
    state: ListState,
}

#[utoipa::path(
    get, path = "/api/v1/config-backups", tag = "nodes",
    params(ListQuery),
    responses(
        (status = 200, description = "The nodes in `state` the caller can see, with their login and their last attempt. `on` (the default) is every node switched on for config backup", body = Vec<ConfigBackupRow>),
        (status = 400, description = "An unknown `state`", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn list_config_backups(
    _perm: RequireView,
    Scoped(scope): Scoped,
    admin: Admin,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Vec<ConfigBackupRow>>> {
    Ok(Json(
        config_backup_rows(&admin, &scope, q.state.into()).await?,
    ))
}

/// The nodes to fetch now (ADR-222 Inc.14 decision 42).
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct FetchBody {
    node_ids: Vec<Uuid>,
}

/// What asking for many fetches did.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct FetchResult {
    /// Now waiting for their fetch.
    asked: Vec<Uuid>,
    /// Named and visible to the caller, but not fetched: not backed up, no login known to work yet,
    /// or no poller to carry it.
    not_ready: Vec<Uuid>,
}

#[utoipa::path(
    post, path = "/api/v1/config-backups/fetch", tag = "nodes",
    request_body = FetchBody,
    responses(
        (status = 202, description = "Asked. As many at a time as the backup schedule allows, before the scheduled run's own. Only a node whose login is known to work is fetched: trying many unknown logins at once could lock an account they share. `POST /api/v1/nodes/{node_id}/config-backup/fetch` tries one node's next login", body = FetchResult),
        (status = 400, description = "No node, or more than 5,000 (`invalid_config_backup`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn fetch_config_backups(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<FetchBody>,
) -> ApiResult<(StatusCode, Json<FetchResult>)> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    if body.node_ids.is_empty() {
        return Err(bad("name at least one node"));
    }
    if body.node_ids.len() > MAX_SWITCH {
        return Err(bad("too many nodes in one request"));
    }
    oxidized_of(&admin)?;
    let mut ids: Vec<Uuid> = admin
        .repo
        .nodes_by_ids(&body.node_ids, scope.group_filter())
        .await
        .map_err(|e| read_failed(&e))?
        .iter()
        .map(|n| n.id.0)
        .collect();
    ids.sort_unstable();
    let (_, cands, _) = oxidized::schedule::read(
        &admin.config_backup,
        &admin.creds,
        &admin.config_relay,
        Utc::now(),
    )
    .await
    .map_err(|e| read_failed(&e))?;
    let ready: HashSet<Uuid> = cands
        .iter()
        .filter(|c| c.eligible)
        .map(|c| c.node_id)
        .collect();
    let (asked, not_ready): (Vec<Uuid>, Vec<Uuid>) =
        ids.into_iter().partition(|id| ready.contains(id));
    admin
        .config_backup
        .request_fetch(&asked)
        .await
        .map_err(|e| read_failed(&e))?;
    // The audit middleware records method and path only, so this line is what says how many.
    tracing::info!(
        asked = asked.len(),
        not_ready = not_ready.len(),
        "config backup: fetches asked for"
    );
    Ok((StatusCode::ACCEPTED, Json(FetchResult { asked, not_ready })))
}

/// What sending nodes on past the login limit did.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct TryNowResult {
    /// Their next login is tried without waiting for the limits.
    sent: Vec<Uuid>,
    /// Named and visible to the caller, but not looking for a login: not backed up, one works
    /// already, every one has failed, or no poller to carry it.
    not_searching: Vec<Uuid>,
}

#[utoipa::path(
    post, path = "/api/v1/config-backups/try-now", tag = "nodes",
    request_body = FetchBody,
    responses(
        (status = 202, description = "Sent on. Each node's next login is tried without waiting for the lockout limits, five nodes at a time, and until a login works or every one has failed the limit on one login's failures across every node does not hold it. The device's own limits still do. Every failure still counts, so a shared account with a wrong password can be locked by its authentication server", body = TryNowResult),
        (status = 400, description = "No node, or more than 5,000 (`invalid_config_backup`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig; or the caller lacks ManageCredentials or is an API token (`login_not_permitted`), or is restricted to folders (`scope_unsupported`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn try_config_logins(
    _perm: RequireManageConfig,
    // It spends failures of a login every node shares, so it takes what a rescan takes.
    hand_out: MayHandOutLogins,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<FetchBody>,
) -> ApiResult<(StatusCode, Json<TryNowResult>)> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    refuse_scoped_login(&scope)?;
    hand_out.check()?;
    if body.node_ids.is_empty() {
        return Err(bad("name at least one node"));
    }
    if body.node_ids.len() > MAX_SWITCH {
        return Err(bad("too many nodes in one request"));
    }
    oxidized_of(&admin)?;
    let ids: HashSet<Uuid> = admin
        .repo
        .nodes_by_ids(&body.node_ids, scope.group_filter())
        .await
        .map_err(|e| read_failed(&e))?
        .iter()
        .map(|n| n.id.0)
        .collect();
    let searching: HashSet<Uuid> = config_backup_rows(&admin, &scope, OverviewState::On)
        .await?
        .into_iter()
        .filter(|r| r.logins_left && matches!(r.poller, PollerReach::Ready))
        .map(|r| r.node_id)
        .collect();
    let mut ids: Vec<Uuid> = ids.into_iter().collect();
    ids.sort_unstable();
    let (sent, not_searching): (Vec<Uuid>, Vec<Uuid>) =
        ids.into_iter().partition(|id| searching.contains(id));
    admin
        .config_backup
        .lift_limit(&sent)
        .await
        .map_err(|e| read_failed(&e))?;
    // The audit middleware records method and path only, so this line is what says how many.
    tracing::info!(
        sent = sent.len(),
        not_searching = not_searching.len(),
        "config backup: nodes sent on past the login limit"
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(TryNowResult {
            sent,
            not_searching,
        }),
    ))
}

/// Ask for a fetch of those of `nodes` last read as unsaved, so the comparison is made again; how
/// many were (ADR-222 Inc.14 decision 38). Part of a poll that has already gone out, so a failure is
/// logged and the poll stands.
pub(super) async fn check_unsaved(admin: &super::AdminState, nodes: &[Uuid]) -> usize {
    if admin.oxidized.is_none() {
        return 0;
    }
    match admin.config_backup.request_unsaved_check(nodes).await {
        Ok(asked) => asked.len(),
        Err(e) => {
            tracing::warn!(error = %e, "config backup: could not ask for a check of unsaved nodes");
            0
        }
    }
}

/// The most nodes one switch may name.
const MAX_SWITCH: usize = 5_000;

/// Which nodes to look at: exactly one of the two.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct PlanBody {
    /// The nodes, by id.
    #[serde(default)]
    node_ids: Option<Vec<Uuid>>,
    /// Every node in this folder and the folders under it.
    #[serde(default)]
    group_id: Option<Uuid>,
}

/// Where one node stands before it is switched on.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct PlanNode {
    node_id: Uuid,
    name: String,
    /// Already switched on.
    enabled: bool,
    /// Whether it has settings, which it keeps when switched on.
    configured: bool,
    /// The model it would be fetched with; `null` when one has to be picked for it in the switch's
    /// `models`.
    model: Option<String>,
}

/// What switching a set of nodes on would meet.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigBackupPlan {
    /// The devices among them that the caller can see, by name.
    nodes: Vec<PlanNode>,
    /// How many of them are not devices with a command line (URL and DNS monitors, Meraki
    /// equipment, access points) and so are left out.
    not_devices: usize,
    /// The models a person may pick.
    models: Vec<String>,
    /// The ones among them Yagra has a save command for, so automatic save can be switched on.
    save_models: Vec<String>,
}

#[utoipa::path(
    post, path = "/api/v1/config-backups/plan", tag = "nodes",
    request_body = PlanBody,
    responses(
        (status = 200, description = "Where each device named, or in the folder's subtree, stands: already on, with settings of its own, and the model it would be fetched with. Writes nothing", body = ConfigBackupPlan),
        (status = 400, description = "Neither or both of `node_ids` and `group_id`, or no node named (`invalid_config_backup`); more than 5,000 nodes (`too_many_nodes`); the folder does not exist (`invalid_group`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig", body = super::error::ErrorBody),
        (status = 404, description = "The folder is not one this caller may see", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn plan_config_backups(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<PlanBody>,
) -> ApiResult<Json<ConfigBackupPlan>> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    let ids = match (body.node_ids, body.group_id) {
        (Some(ids), None) if ids.is_empty() => return Err(bad("name at least one node")),
        (Some(ids), None) => ids,
        (None, Some(group)) => {
            super::scope::require_visible_group(&scope, group)?;
            super::groups::require_group_exists(&admin, Some(group)).await?;
            admin
                .groups
                .nodes_under(Some(group), scope.group_filter())
                .await
                .map_err(|e| read_failed(&e))?
        }
        _ => return Err(bad("name either node_ids or group_id")),
    };
    if ids.len() > MAX_SWITCH {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!(
                "{} nodes; at most {MAX_SWITCH} can be switched at once, so choose a smaller folder",
                ids.len()
            ),
        ));
    }
    let entries = admin
        .config_backup
        .plan(&ids, scope.group_filter())
        .await
        .map_err(|e| read_failed(&e))?;
    let seen: Vec<Uuid> = entries.iter().map(|e| e.node_id).collect();
    let kinds = super::nodes::node_kinds(&admin, &seen).await;
    let total = entries.len();
    let nodes: Vec<PlanNode> = entries
        .into_iter()
        .filter(|e| kinds.get(&e.node_id).copied().unwrap_or(NodeKind::Device) == NodeKind::Device)
        .map(|e| PlanNode {
            node_id: e.node_id,
            name: e.name,
            enabled: e.enabled,
            configured: e.configured,
            model: oxidized::source::model_of(e.model_override.as_deref(), &e.platform),
        })
        .collect();
    Ok(Json(ConfigBackupPlan {
        not_devices: total - nodes.len(),
        nodes,
        save_models: yagra_common::config_save::SAVE_COMMANDS
            .iter()
            .map(|c| c.model.to_owned())
            .collect(),
        models: yagra_common::oxidized_model::MODELS
            .iter()
            .map(|m| (*m).to_owned())
            .collect(),
    }))
}

/// Many nodes switched on or off at once (ADR-224 decision 4).
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct SwitchBody {
    node_ids: Vec<Uuid>,
    enabled: bool,
    /// How a node that has no settings yet is reached. Needed only when one is named and
    /// `enabled` is true; a node with settings keeps its own.
    #[serde(default)]
    input: Option<BackupInput>,
    /// The CLI logins a node that has no settings yet tries, in order (ADR-240 Inc.2 decision
    /// 12). Omitted or `null`: every CLI login, in the try order of Credentials & secrets. A node
    /// with settings keeps its own order; switching off ignores it.
    #[serde(default)]
    login_order: Option<Vec<Uuid>>,
    /// The logins such a node tries over one protocol alone, as for one node's settings. Needs
    /// `input` `ssh_then_telnet`; switching off ignores it.
    #[serde(default)]
    login_protocols: Vec<LoginProtocol>,
    /// The model for nodes none is known for, by node id. Ignored for a node whose model is
    /// known, and when switching off.
    #[serde(default)]
    models: HashMap<Uuid, String>,
    /// Switch automatic save on too for the nodes this call switches on whose model has a save
    /// command (ADR-222 Inc.13): each is saved once as soon as it is fetched. Needs
    /// SaveDeviceConfig as well. Ignored when switching off.
    #[serde(default)]
    auto_save: bool,
}

/// What a switch did.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct SwitchResult {
    /// Switched by this call.
    switched: Vec<Uuid>,
    /// Not switched on: no model is picked, `models` names none, and neither does the profile.
    no_model: Vec<Uuid>,
    /// Named but not switched for another reason: already in that state, or not a node the caller
    /// can see.
    unchanged: usize,
    /// Automatic save switched on by this call. Empty unless `auto_save` was asked for.
    auto_save: Vec<Uuid>,
    /// The backups were switched on, but switching automatic save on failed for all of them.
    auto_save_failed: bool,
}

#[utoipa::path(
    post, path = "/api/v1/config-backups/switch", tag = "nodes",
    request_body = SwitchBody,
    responses(
        (status = 200, description = "Switched in one transaction. A node with settings keeps them; one with none gets `input`, `login_order` (every CLI login when it is left out), `login_protocols` and the normal pace. A node whose login is already confirmed is fetched in the next scheduled run, or at once when `auto_save` is asked for. For any other, Yagra starts trying the logins within about a minute, inside the lockout limits, and the first one that works fetches the configuration at once. The bundled oxidized is asked to re-read its node list", body = SwitchResult),
        (status = 400, description = "No node, more than 5,000, an unknown input, an empty `login_order` or one naming a login that is not a CLI login or naming one twice, `login_protocols` with a fixed input or naming a login that is not tried, a model Yagra does not offer or one for a node `node_ids` does not name, or a node with no settings switched on without `input` (`invalid_config_backup`, `input_required`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Role lacks ManageConfig; or the backup is switched on by an account restricted to folders (`scope_unsupported`), by a role without ManageCredentials (or without SaveDeviceConfig, when it asks for `auto_save`), or by an API token (`login_not_permitted`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn switch_config_backups(
    _perm: RequireManageConfig,
    // Optional: needed only to switch on, as for the PUT.
    hand_out: MayHandOutLogins,
    save_devices: MaySaveDevices,
    Scoped(scope): Scoped,
    Actor(actor): Actor,
    admin: Admin,
    Json(body): Json<SwitchBody>,
) -> ApiResult<Json<SwitchResult>> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    if body.node_ids.is_empty() {
        return Err(bad("name at least one node"));
    }
    if body.node_ids.len() > MAX_SWITCH {
        return Err(bad("too many nodes in one switch"));
    }
    if body.input == Some(BackupInput::Unknown) {
        return Err(bad("input must be ssh, telnet or ssh_then_telnet"));
    }
    if body.enabled {
        let named: HashSet<Uuid> = body.node_ids.iter().copied().collect();
        for (node, model) in &body.models {
            if !yagra_common::oxidized_model::is_model(model) {
                return Err(bad("model is not one Yagra offers"));
            }
            if !named.contains(node) {
                return Err(bad("models names a node node_ids does not"));
            }
        }
    }
    // Only switching on hands an order to anything; switching off ignores it.
    let login_order = body.login_order.filter(|_| body.enabled);
    if let Some(order) = login_order.as_deref() {
        if order.is_empty() {
            return Err(bad("name at least one login, or leave login_order out"));
        }
        check_login_order(&admin, order).await?;
    }
    let only = if body.enabled {
        body.login_protocols
    } else {
        Vec::new()
    };
    let only = check_login_protocols(&admin, body.input, login_order.as_deref(), only).await?;
    let auto_save = body.enabled && body.auto_save;
    if body.enabled {
        may_switch_on(&scope, &hand_out)?;
        save_devices.check(auto_save)?;
    }
    let mut ids = body.node_ids;
    ids.sort_unstable();
    ids.dedup();
    let out = switch_and_record(
        &admin,
        actor.as_deref(),
        &scope,
        &ids,
        Switch {
            enabled: body.enabled,
            fresh: body.input.map(|input| FreshSettings {
                reach: Reach { input, only: &only },
                login_order: login_order.as_deref(),
            }),
            models: &body.models,
        },
    )
    .await
    .map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "switch config backups",
            "failed to switch config backups",
        )
    })?;
    if !out.needs_input.is_empty() {
        return Err(ApiError::bad_request(
            "input_required",
            format!(
                "{} of these nodes have no settings yet; send input to say how they are reached",
                out.needs_input.len()
            ),
        ));
    }
    let auto = auto_save_too(&admin, actor.as_deref(), &out.switched, auto_save).await;
    Ok(Json(SwitchResult {
        auto_save_failed: auto.is_none(),
        auto_save: auto.unwrap_or_default(),
        unchanged: ids.len() - out.switched.len() - out.no_model.len(),
        switched: out.switched,
        no_model: out.no_model,
    }))
}

/// What a switch asks for, already checked.
struct Switch<'a> {
    enabled: bool,
    fresh: Option<FreshSettings<'a>>,
    models: &'a HashMap<Uuid, String>,
}

/// Switch the nodes, ask oxidized to re-read its list, and record each node switched: the half the
/// bulk switch and the Discovery import share.
async fn switch_and_record(
    admin: &super::AdminState,
    actor: Option<&str>,
    scope: &super::scope::NodeScope,
    ids: &[Uuid],
    s: Switch<'_>,
) -> anyhow::Result<yagra_base::config_backup::SwitchOutcome> {
    let out = admin
        .config_backup
        .switch(ids, scope.group_filter(), s.enabled, s.fresh, s.models)
        .await?;
    if !out.switched.is_empty() {
        reload_quietly(admin).await;
    }
    // One row per node switched, beside `audit_mw`'s row for the request (ADR-224 decision 9):
    // the path names no node, and switching one on hands it the CLI logins, so "who started
    // sending passwords to this device, and when" has to be answerable per device.
    let who = actor.unwrap_or("(unknown)");
    for id in &out.switched {
        super::util::audit_record(
            &admin.audit,
            who,
            &format!("config_backup.switch node={id} enabled={}", s.enabled),
            200,
        )
        .await;
    }
    Ok(out)
}

/// Automatic save for the nodes whose backup was just switched on, when `asked`: the ones it was
/// switched on for. The backups stand whatever happens here, so a failure is `None`, for the answer
/// to say, and not an error that would read as nothing done.
async fn auto_save_too(
    admin: &super::AdminState,
    actor: Option<&str>,
    nodes: &[Uuid],
    asked: bool,
) -> Option<Vec<Uuid>> {
    if !asked || nodes.is_empty() {
        return Some(Vec::new());
    }
    match super::config_save::switch_auto_save_of(admin, actor, nodes, true).await {
        Ok((switched, _)) => Some(switched),
        Err(e) => {
            tracing::error!(error = %e, "config save: automatic save could not be switched on with the backup");
            None
        }
    }
}

/// Whether this caller may switch backups on at all.
fn may_switch_on(
    scope: &super::scope::NodeScope,
    hand_out: &MayHandOutLogins,
) -> Result<(), ApiError> {
    refuse_scoped_login(scope)?;
    hand_out.check()
}

/// Config backup asked for together with a Discovery import (ADR-224 Inc.3).
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct ImportBackup {
    /// How the devices are reached.
    input: BackupInput,
    /// The CLI logins they try, in order. Omitted or `null`: every CLI login, in the try order of
    /// Credentials & secrets.
    #[serde(default)]
    login_order: Option<Vec<Uuid>>,
    /// The logins they try over one protocol alone; a login not listed is tried over both. Needs
    /// `input` `ssh_then_telnet`.
    #[serde(default)]
    login_protocols: Vec<LoginProtocol>,
    /// Switch automatic save on too for the devices whose model has a save command (ADR-222
    /// Inc.13): each is saved once in the first login that works. Needs SaveDeviceConfig as well.
    #[serde(default)]
    auto_save: bool,
}

/// What an import did about config backup.
#[derive(Debug, Default, Serialize, utoipa::ToSchema)]
pub(crate) struct ImportBackupResult {
    /// The nodes this import created and switched on.
    switched: Vec<Uuid>,
    /// Created but not switched on: their profile gives no model, so one has to be picked.
    no_model: Vec<Uuid>,
    /// The nodes were created, but switching their backup on failed. Nothing was switched on.
    failed: bool,
    /// Automatic save switched on. Empty unless `auto_save` was asked for.
    auto_save: Vec<Uuid>,
    /// Their backup was switched on, but switching automatic save on failed for all of them.
    auto_save_failed: bool,
}

/// Everything that can refuse an import's config backup, asked before the import writes a node.
pub(super) async fn check_import_backup(
    admin: &super::AdminState,
    scope: &super::scope::NodeScope,
    hand_out: &MayHandOutLogins,
    save_devices: MaySaveDevices,
    nodes: usize,
    ask: &ImportBackup,
) -> ApiResult<()> {
    let bad = |m: &str| ApiError::bad_request("invalid_config_backup", m.to_owned());
    may_switch_on(scope, hand_out)?;
    save_devices.check(ask.auto_save)?;
    if nodes > MAX_SWITCH {
        return Err(ApiError::bad_request(
            "too_many_nodes",
            format!("config backup can be switched on for at most {MAX_SWITCH} nodes at once"),
        ));
    }
    if ask.input == BackupInput::Unknown {
        return Err(bad("input must be ssh, telnet or ssh_then_telnet"));
    }
    match ask.login_order.as_deref() {
        Some([]) => {
            return Err(bad("name at least one login, or leave login_order out"));
        }
        Some(order) => check_login_order(admin, order).await?,
        None => {}
    }
    check_login_protocols(
        admin,
        Some(ask.input),
        ask.login_order.as_deref(),
        ask.login_protocols.clone(),
    )
    .await?;
    Ok(())
}

/// Switch on the nodes an import just created. They exist whatever happens here, so a failure is
/// part of the answer rather than an error: refused as a whole, the request would read as one to
/// send again (decision 20).
pub(super) async fn switch_on_imported(
    admin: &super::AdminState,
    actor: Option<&str>,
    scope: &super::scope::NodeScope,
    created: &[Uuid],
    ask: &ImportBackup,
) -> ImportBackupResult {
    if created.is_empty() {
        return ImportBackupResult::default();
    }
    let switch = Switch {
        enabled: true,
        fresh: Some(FreshSettings {
            reach: Reach {
                input: ask.input,
                only: &ask.login_protocols,
            },
            login_order: ask.login_order.as_deref(),
        }),
        models: &HashMap::new(),
    };
    match switch_and_record(admin, actor, scope, created, switch).await {
        Ok(out) => {
            let auto = auto_save_too(admin, actor, &out.switched, ask.auto_save).await;
            ImportBackupResult {
                switched: out.switched,
                no_model: out.no_model,
                failed: false,
                auto_save_failed: auto.is_none(),
                auto_save: auto.unwrap_or_default(),
            }
        }
        Err(e) => {
            tracing::error!(error = %e, "config backup: imported nodes could not be switched on");
            ImportBackupResult {
                failed: true,
                ..ImportBackupResult::default()
            }
        }
    }
}

/// Ask oxidized to re-read its node list, off the request and never while a fetch is out, which a
/// reload would start a second time (`rotation::may_reload`). Best effort: the status loop reloads
/// within five minutes anyway.
pub(super) async fn reload_quietly(admin: &super::AdminState) {
    if let Some(ox) = admin.oxidized.clone() {
        if rotation::may_reload(&admin.config_backup, Utc::now())
            .await
            .unwrap_or(false)
        {
            tokio::spawn(async move {
                if let Err(e) = ox.client.reload().await {
                    tracing::warn!(error = %e, "config backup: oxidized did not reload after a change");
                }
            });
        }
    }
}

/// The source token, checked in constant time. Read on every call rather than at start-up: the
/// one-shot that writes it may run after core.
pub(super) fn check_source_token(ox: &OxidizedHandle, headers: &HeaderMap) -> Result<(), ApiError> {
    let refused = || ApiError::unauthorized_with("oxidized_token", "no valid source token");
    let expected = oxidized::config::read_token(&ox.settings.home).map_err(|e| {
        tracing::warn!(error = %e, "config backup: the oxidized source token could not be read");
        refused()
    })?;
    let presented = headers
        .get(oxidized::config::TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(refused)?;
    if !crate::events::constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
        metrics::counter!("yagra_oxidized_source_refusals_total").increment(1);
        return Err(refused());
    }
    Ok(())
}

#[utoipa::path(
    get, path = "/internal/oxidized/nodes", tag = "nodes",
    responses(
        (status = 200, description = "The nodes the bundled oxidized fetches, with their logins in plaintext. For oxidized alone: it demands the source token in `x-yagra-oxidized-token`", body = Vec<oxidized::source::SourceNode>),
        (status = 401, description = "No token, or the wrong one (`oxidized_token`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn oxidized_source(
    admin: Admin,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<oxidized::source::SourceNode>>> {
    let ox = oxidized_of(&admin)?;
    check_source_token(ox, &headers)?;
    let targets = admin.config_backup.targets().await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "config backup targets",
            "failed to read config backup",
        )
    })?;
    metrics::counter!("yagra_oxidized_source_reads_total").increment(1);
    // The names configurations are pushed under outlive their nodes (ADR-210 stage 4 decision 39).
    // Best effort: a failure here must not stop oxidized from reading its list.
    if let Err(e) = admin.config_backup.remember_names().await {
        tracing::warn!(error = %e, "config backup: node names could not be remembered");
    }
    // Every node with a configuration gets its relay port here, so the ports oxidized is handed
    // and the ones core listens on come from one table (stage 5 decision 44).
    let ids: Vec<Uuid> = targets.iter().map(|t| t.node_id).collect();
    let ports = admin.config_backup.relay_ports(&ids).await.map_err(|e| {
        ApiError::from_internal(
            e.as_ref(),
            "config backup relay ports",
            "failed to read config backup",
        )
    })?;
    let relay_ip = match oxidized::relay::host_of(&ox.settings.url) {
        Some(host) => oxidized::relay::relay_address(&host).await,
        None => None,
    };
    if relay_ip.is_none() {
        tracing::warn!(
            "config backup: core's own address beside oxidized is unknown; every node is parked"
        );
    }
    // oxidized fetches a node it is newly handed at once, so the node's relay port must already
    // accept when this list reaches it.
    admin.config_relay.listening_now().await;
    let mut nodes =
        oxidized::source::source_nodes(targets, &admin.creds, Utc::now(), &ports, relay_ip).await;
    if nodes.is_empty() {
        // oxidized will not start on an empty list (`source::placeholder`).
        nodes.push(oxidized::source::placeholder());
    }
    Ok(Json(nodes))
}

/// How one fetch ended, as oxidized's hook posts it (`config::render`).
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(super) struct OxidizedEvent {
    /// `node_success` or `node_fail`.
    event: String,
    /// oxidized's name for the node: its id.
    node: String,
    #[serde(default)]
    group: Option<String>,
    /// The address oxidized dialled. A parked node's (`source::PARKED_IP`) result is not a login
    /// attempt and is ignored.
    #[serde(default)]
    ip: Option<String>,
    /// oxidized's error class, such as `Net::SSH::AuthenticationFailed`; empty on success.
    #[serde(default)]
    err_type: Option<String>,
}

#[utoipa::path(
    post, path = "/internal/oxidized/events", tag = "nodes",
    request_body(content = OxidizedEvent, content_type = "application/x-www-form-urlencoded"),
    responses(
        (status = 204, description = "Recorded, or ignored when it is not about one of Yagra's nodes. For oxidized alone: it demands the source token in `x-yagra-oxidized-token`"),
        (status = 401, description = "No token, or the wrong one (`oxidized_token`)", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no config backup (`config_backup_unavailable`)", body = super::error::ErrorBody),
    ),
)]
async fn oxidized_event(
    admin: Admin,
    headers: HeaderMap,
    Form(ev): Form<OxidizedEvent>,
) -> ApiResult<StatusCode> {
    let ox = oxidized_of(&admin)?;
    check_source_token(ox, &headers)?;
    let Some(node) = oxidized::source::node_of(&ev.node, ev.group.as_deref()) else {
        return Ok(StatusCode::NO_CONTENT);
    };
    // A parked node's fetch reached no device and sent no login (stage 3 decision 26).
    if ev.ip.as_deref() == Some(oxidized::source::PARKED_IP) {
        return Ok(StatusCode::NO_CONTENT);
    }
    // The fetch a person cancelled was recorded when they cancelled it (stage 5 decision 54).
    if admin.config_relay.take_cancelled(node) {
        return Ok(StatusCode::NO_CONTENT);
    }
    let Some(mut outcome) = rotation::classify(&ev.event, ev.err_type.as_deref().unwrap_or(""))
    else {
        return Ok(StatusCode::NO_CONTENT);
    };
    // A fetch the relay could not carry reached no device, whatever oxidized made of the closed
    // connection: counting it as a refused login would move on to the next one (stage 5 decision
    // 47). Taken on every report, a success included, so a failure this fetch left behind cannot
    // turn the next fetch's refused login into "did not answer".
    let relay_failed = admin.config_relay.take_recent_failure(node);
    if outcome != AttemptOutcome::Success && relay_failed {
        outcome = AttemptOutcome::Unreachable;
    }
    // The newest version tells a new one from an unchanged one. Best effort: without it the success
    // is recorded and the screen says only that it succeeded.
    let oid = if outcome == AttemptOutcome::Success {
        ox.client
            .versions(node)
            .await
            .ok()
            .and_then(|v| v.into_iter().next())
            .map(|v| v.oid)
    } else {
        None
    };
    admin
        .config_backup
        .record_result(node, outcome, oid.as_deref())
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "record config backup attempt",
                "failed to record the attempt",
            )
        })?;
    metrics::counter!("yagra_config_backup_attempts_total", "outcome" => outcome.as_str())
        .increment(1);
    Ok(StatusCode::NO_CONTENT)
}

/// When config backups are fetched, and where the latest run stands (ADR-210 stage 6).
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct ConfigBackupScheduleView {
    /// The start time, a wall time in `time_zone`.
    at_hour: u8,
    at_minute: u8,
    /// The IANA zone of the start time; `null` means UTC (ADR-221).
    time_zone: Option<String>,
    /// How many nodes are fetched at once.
    concurrency: u8,
    /// The most `concurrency` may be.
    max_concurrency: u8,
    /// A run is going.
    running: bool,
    /// The latest run; `null` before the first.
    run_started_at: Option<DateTime<Utc>>,
    /// When it finished; `null` while it is going.
    run_finished_at: Option<DateTime<Utc>>,
    /// When the next run starts; `null` while one is going.
    upcoming_start_at: Option<DateTime<Utc>>,
    /// Nodes the latest run has tried, and nodes it covers: the nodes switched on whose login is
    /// known to work. `null` for a caller who does not see the whole fleet.
    done: Option<usize>,
    total: Option<usize>,
    /// Whether Yagra saves any backed-up device on its own (ADR-222 decisions 8 and 13). Since
    /// Inc.11 the switch is per node (`POST /api/v1/config-backups/auto-save`), and this says only
    /// whether at least one node is on.
    auto_save: yagra_base::config_save::AutoSave,
    /// Whether an MCP client may read configuration text through `get_node_config` (ADR-210
    /// stage 10 decision 85). Changed with `PUT /api/v1/config-mcp-settings`.
    mcp_config_text: yagra_base::config_save::McpConfigText,
}

fn schedule_failed(e: &anyhow::Error) -> ApiError {
    ApiError::from_internal(
        e.as_ref(),
        "config backup schedule",
        "failed to read the config backup schedule",
    )
}

/// The schedule as `GET /api/v1/config-backup-schedule` and `get_system_health`'s
/// `config_schedule` section answer it.
pub(crate) async fn schedule_view(
    admin: &super::AdminState,
    scope: &super::scope::NodeScope,
) -> ApiResult<ConfigBackupScheduleView> {
    let now = Utc::now();
    let (s, cands, _) =
        oxidized::schedule::read(&admin.config_backup, &admin.creds, &admin.config_relay, now)
            .await
            .map_err(|e| schedule_failed(&e))?;
    let running = oxidized::schedule::running(&s);
    let auto_save = admin
        .config_saves
        .auto_save()
        .await
        .map_err(|e| schedule_failed(&e))?;
    let mcp_config_text = admin
        .config_saves
        .mcp_config_text()
        .await
        .map_err(|e| schedule_failed(&e))?;
    // The counts are the whole fleet's: a scoped caller would read them as its own.
    let progress = s
        .run_started_at
        .filter(|_| scope.is_all())
        .map(|started| oxidized::schedule::progress(started, &cands));
    Ok(ConfigBackupScheduleView {
        at_hour: s.at_hour,
        at_minute: s.at_minute,
        time_zone: (s.time_zone != yagra_base::wall_clock::Tz::UTC)
            .then(|| yagra_base::wall_clock::zone_name(&s.time_zone).to_owned()),
        concurrency: s.concurrency,
        max_concurrency: yagra_base::config_backup::MAX_CONCURRENCY,
        running,
        run_started_at: s.run_started_at,
        run_finished_at: s.run_finished_at,
        upcoming_start_at: (!running).then(|| oxidized::schedule::next_run_at(&s, now)),
        done: progress.map(|p| p.done),
        total: progress.map(|p| p.total),
        auto_save,
        mcp_config_text,
    })
}

#[utoipa::path(
    get, path = "/api/v1/config-backup-schedule", tag = "nodes",
    responses(
        (status = 200, description = "When config backups are fetched — every day from one wall time in one zone, so many nodes at a time — and where the latest run stands", body = ConfigBackupScheduleView),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn get_schedule(
    _perm: RequireView,
    Scoped(scope): Scoped,
    admin: Admin,
) -> ApiResult<Json<ConfigBackupScheduleView>> {
    Ok(Json(schedule_view(&admin, &scope).await?))
}

/// A new start time and how many nodes are fetched at once.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub(crate) struct ConfigBackupScheduleBody {
    /// 0–23, a wall time in `time_zone`.
    at_hour: u8,
    /// 0–59.
    at_minute: u8,
    /// The IANA zone of the start time. Absent or null means UTC.
    #[serde(default)]
    time_zone: Option<String>,
    /// 1 to `max_concurrency`.
    concurrency: u8,
}

#[utoipa::path(
    put, path = "/api/v1/config-backup-schedule", tag = "nodes",
    request_body = ConfigBackupScheduleBody,
    responses(
        (status = 200, description = "Saved. The new time takes effect the next time it comes round; a run already going is left to finish", body = ConfigBackupScheduleView),
        (status = 400, description = "An hour, minute or count out of range (`invalid_config_backup_schedule`), or an unknown zone (`invalid_time_zone`)", body = super::error::ErrorBody),
        (status = 401, description = "No valid bearer token", body = super::error::ErrorBody),
        (status = 403, description = "Lacks manage-config, or sees only some folders (`scope_unsupported`): the schedule is the whole deployment's", body = super::error::ErrorBody),
        (status = 503, description = "This deployment has no write side (skeleton mode)", body = super::error::ErrorBody),
    ),
)]
async fn put_schedule(
    _perm: RequireManageConfig,
    Scoped(scope): Scoped,
    admin: Admin,
    Json(body): Json<ConfigBackupScheduleBody>,
) -> ApiResult<Json<ConfigBackupScheduleView>> {
    super::scope::require_fleet_wide(
        &scope,
        "the config backup schedule is the whole deployment's",
    )?;
    let bad = |m: &'static str| ApiError::bad_request("invalid_config_backup_schedule", m);
    if body.at_hour > 23 {
        return Err(bad("at_hour must be 0-23"));
    }
    if body.at_minute > 59 {
        return Err(bad("at_minute must be 0-59"));
    }
    if !(1..=yagra_base::config_backup::MAX_CONCURRENCY).contains(&body.concurrency) {
        return Err(bad("concurrency must be 1-8"));
    }
    let time_zone = super::util::parse_time_zone(body.time_zone.as_deref())?;
    admin
        .config_backup
        .set_schedule(body.at_hour, body.at_minute, time_zone, body.concurrency)
        .await
        .map_err(|e| {
            ApiError::from_internal(
                e.as_ref(),
                "config backup schedule",
                "failed to store the config backup schedule",
            )
        })?;
    Ok(Json(schedule_view(&admin, &scope).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_switched_back_on_keeps_a_login_that_worked() {
        assert!(
            !restarts_logins(false, true, true),
            "back on with a working login"
        );
        assert!(
            restarts_logins(false, false, true),
            "back on with none: a fresh pass"
        );
        assert!(!restarts_logins(true, false, true), "already on");
        assert!(!restarts_logins(true, true, false), "switched off");
    }

    #[test]
    fn a_diff_marks_each_line_by_which_version_holds_it() {
        let lines = diff_lines("hostname a\nntp 1\n", "hostname a\nntp 2\n");
        let kinds: Vec<_> = lines.iter().map(|l| (l.kind, l.text.as_str())).collect();
        assert_eq!(
            kinds,
            [
                (DiffLineKind::Same, "hostname a"),
                (DiffLineKind::Removed, "ntp 1"),
                (DiffLineKind::Added, "ntp 2"),
            ]
        );
    }

    /// A folder-scoped caller may not hand the shared logins to a node of theirs. Tested here
    /// rather than through the router: the route's `VisibleNode` reads the folder of a node from
    /// the alert engine's snapshot, which the live test state never loads.
    #[test]
    fn a_scoped_caller_cannot_switch_the_backup_on() {
        use crate::api::scope::{NodeScope, ScopeSet};
        assert!(refuse_scoped_login(&NodeScope::All).is_ok());
        let scoped = NodeScope::Groups(Arc::new(ScopeSet {
            visible: vec![Uuid::from_u128(7)],
            breadcrumb: Vec::new(),
        }));
        let err = refuse_scoped_login(&scoped).expect_err("refused");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert_eq!(err.code(), format!("{}_unsupported", "scope"));
    }

    #[test]
    fn only_a_lowercase_git_object_id_reaches_oxidized() {
        assert!(check_oid(&"a".repeat(40)).is_ok());
        assert!(check_oid(&"A".repeat(40)).is_err());
        assert!(check_oid("abc").is_err());
        assert!(check_oid(&format!("{}&group=x", "a".repeat(31))).is_err());
    }

    /// The schedule (ADR-210 stage 6) starts at migration 0159's defaults, a new time and count are
    /// accepted and stored, and an out-of-range one and a Viewer are refused.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_schedule_is_changed_and_read_back(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let path = "/api/v1/config-backup-schedule";
        let operator = token(&st, yagra_common::Role::Operator);

        let (status, body) = send(&st, "GET", path, &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["at_hour"], 2);
        assert_eq!(body["concurrency"], 1);
        assert_eq!(body["max_concurrency"], 8);
        assert_eq!(body["running"], false);
        assert!(body["upcoming_start_at"].is_string(), "{body}");

        let new = serde_json::json!({"at_hour": 17, "at_minute": 30, "concurrency": 3});
        let (status, body) = send(&st, "PUT", path, &operator, Some(new)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["at_hour"], 17);
        assert_eq!(body["at_minute"], 30);
        assert_eq!(body["concurrency"], 3);
        let (stored, count): (i16, i16) =
            sqlx::query_as("SELECT at_hour, concurrency FROM config_backup_schedule")
                .fetch_one(&pool)
                .await
                .expect("row");
        assert_eq!((stored, count), (17, 3));

        for bad in [
            serde_json::json!({"at_hour": 24, "at_minute": 0, "concurrency": 1}),
            serde_json::json!({"at_hour": 2, "at_minute": 60, "concurrency": 1}),
            serde_json::json!({"at_hour": 2, "at_minute": 0, "concurrency": 0}),
            serde_json::json!({"at_hour": 2, "at_minute": 0, "concurrency": 9}),
        ] {
            let (status, body) = send(&st, "PUT", path, &operator, Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(
                body["error"]["code"], "invalid_config_backup_schedule",
                "{body}"
            );
        }

        let viewer = token(&st, yagra_common::Role::Viewer);
        let back = serde_json::json!({"at_hour": 2, "at_minute": 0, "concurrency": 1});
        let (status, _) = send(&st, "PUT", path, &viewer, Some(back)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// A configuration written by a person is accepted and read back; a Viewer cannot write one.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_is_switched_on_with_its_logins_and_a_viewer_cannot(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let first = yagra_base::pgtest::credential(&pool, "ops-a", "cli_login").await;
        let second = yagra_base::pgtest::credential(&pool, "ops-b", "cli_login").await;
        let community = yagra_base::pgtest::credential(&pool, "lab", "snmp_v2c").await;
        let path = format!("/api/v1/nodes/{node}/config-backup");
        let operator = token(&st, yagra_common::Role::Operator);

        let (status, body) = send(&st, "GET", &path, &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["readiness"], "off");
        assert_eq!(body["available"], false);
        // With no order of its own, a node tries every CLI login in the try order.
        assert_eq!(
            body["candidates"],
            serde_json::json!([first.to_string(), second.to_string()])
        );

        let on = serde_json::json!({
            "enabled": true, "login_order": [second, first], "input": "telnet",
            "model_override": "ios", "scan_mode": "slow",
        });
        let (status, body) = send(&st, "PUT", &path, &operator, Some(on.clone())).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, body) = send(&st, "GET", &path, &operator, None).await;
        assert_eq!(body["readiness"], "ready", "{body}");
        assert_eq!(body["input"], "telnet");
        assert_eq!(body["scan_mode"], "slow");
        assert_eq!(
            body["candidates"],
            serde_json::json!([second.to_string(), first.to_string()])
        );
        assert_eq!(body["login_confirmed"], false);
        assert_eq!(body["exhausted"], false);

        // The stage-2 body still works: one login becomes the whole order.
        let one = serde_json::json!({"enabled": true, "credential_id": first, "input": "ssh"});
        let (status, body) = send(&st, "PUT", &path, &operator, Some(one)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, body) = send(&st, "GET", &path, &operator, None).await;
        assert_eq!(body["login_order"], serde_json::json!([first.to_string()]));

        // A community is not a CLI login; a login twice, both spellings and an unknown model are
        // refused.
        for bad in [
            serde_json::json!({"enabled": true, "login_order": [community], "input": "ssh"}),
            serde_json::json!({"enabled": true, "login_order": [first, first], "input": "ssh"}),
            serde_json::json!({"enabled": true, "login_order": [first], "credential_id": first,
                               "input": "ssh"}),
            serde_json::json!({"enabled": true, "input": "ssh", "model_override": "ios; rm -rf"}),
            serde_json::json!({"enabled": true, "input": "ssh", "scan_mode": "unknown"}),
        ] {
            let (status, body) = send(&st, "PUT", &path, &operator, Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"]["code"], "invalid_config_backup");
        }

        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, _) = send(&st, "PUT", &path, &viewer, Some(on)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // The fleet list carries the node for a Viewer too.
        let (status, body) = send(&st, "GET", "/api/v1/config-backups", &viewer, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().map(Vec::len), Some(1), "{body}");
        assert_eq!(body[0]["node_id"], node.to_string());
        assert_eq!(body[0]["enabled"], true);
        // The last PUT dropped the picked model and the node has no profile, so none is known.
        assert!(body[0]["model"].is_null(), "{body}");
    }

    /// Each login's protocols are saved and read back, one that is not tried is refused, and a change
    /// starts the search again unless the login that works may still go the way it does (ADR-242
    /// decision 11).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn each_login_is_held_to_the_protocols_picked(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let a = yagra_base::pgtest::credential(&pool, "ops-a", "cli_login").await;
        let b = yagra_base::pgtest::credential(&pool, "ops-b", "cli_login").await;
        let path = format!("/api/v1/nodes/{node}/config-backup");
        let operator = token(&st, yagra_common::Role::Operator);
        let ask = |input: &str, only: &[(Uuid, &str)]| {
            let only: Vec<_> = only
                .iter()
                .map(|(c, p)| serde_json::json!({"credential_id": c, "protocol": p}))
                .collect();
            serde_json::json!({
                "enabled": true, "login_order": [a, b], "input": input,
                "model_override": "ios", "login_protocols": only,
            })
        };
        let auto = "ssh_then_telnet";
        let gone = Uuid::new_v4();
        for bad in [
            ask("ssh", &[(a, "ssh")]),
            ask(auto, &[(a, "ssh"), (a, "telnet")]),
            ask(auto, &[(gone, "ssh")]),
        ] {
            let (status, body) = send(&st, "PUT", &path, &operator, Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"]["code"], "invalid_config_backup");
        }
        let one_off = serde_json::json!({
            "enabled": true, "login_order": [a], "input": auto,
            "login_protocols": [{"credential_id": b, "protocol": "ssh"}],
        });
        let (status, body) = send(&st, "PUT", &path, &operator, Some(one_off)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        // Named telnet first: what is read back has one order, so saving it again changes nothing.
        let held = ask(auto, &[(b, "telnet"), (a, "ssh")]);
        let (status, body) = send(&st, "PUT", &path, &operator, Some(held.clone())).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, body) = send(&st, "GET", &path, &operator, None).await;
        assert_eq!(body["readiness"], "ready", "{body}");
        assert_eq!(body["input"], auto);
        assert_eq!(
            body["login_protocols"],
            serde_json::json!([
                {"credential_id": a, "protocol": "ssh"},
                {"credential_id": b, "protocol": "telnet"},
            ])
        );

        // B works over telnet.
        let works = || async {
            sqlx::query(
                "UPDATE node_config_backup SET credential_id = $2, login_confirmed = true, \
                   try_input = 'telnet' WHERE node_id = $1",
            )
            .bind(node)
            .bind(b)
            .execute(&pool)
            .await
            .expect("confirm");
        };
        for (body, kept) in [
            (ask(auto, &[(a, "ssh")]), true),
            (ask(auto, &[(b, "ssh")]), false),
            (ask("ssh", &[]), false),
            (ask("telnet", &[]), true),
        ] {
            let (status, _) = send(&st, "PUT", &path, &operator, Some(held.clone())).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            works().await;
            let said = body.to_string();
            let (status, answer) = send(&st, "PUT", &path, &operator, Some(body)).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
            let (_, view) = send(&st, "GET", &path, &operator, None).await;
            assert_eq!(view["login_confirmed"], kept, "{said}");
        }
    }

    /// Saving another setting leaves a search where it is, whatever order the held logins were
    /// stored in (an import stores them as sent) and whether or not one was deleted since.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn saving_only_the_speed_never_starts_the_logins_over(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let mut held = Vec::new();
        for name in ["ops-a", "ops-b", "ops-c"] {
            held.push(yagra_base::pgtest::credential(&pool, name, "cli_login").await);
        }
        held.sort_unstable();
        held.reverse();
        let settings = NodeConfigBackup {
            enabled: true,
            login_order: None,
            input: BackupInput::SshThenTelnet,
            login_protocols: held
                .iter()
                .map(|c| LoginProtocol {
                    credential_id: *c,
                    protocol: Protocol::Ssh,
                })
                .collect(),
            model_override: Some("ios".to_owned()),
            scan_mode: ScanMode::Normal,
        };
        let repo = yagra_base::config_backup::ConfigBackupRepo::new(pool.clone());
        assert!(repo.put(node, &settings, true).await.expect("put"));
        let round = || async {
            let (_, rot) = repo
                .get_with_rotation(node)
                .await
                .expect("read")
                .expect("row");
            rot.round_started_at.expect("a pass")
        };
        let started = round().await;
        let path = format!("/api/v1/nodes/{node}/config-backup");
        let operator = token(&st, yagra_common::Role::Operator);
        for (deleted, speed) in [(None, "slow"), (Some(held[1]), "rapid")] {
            if let Some(gone) = deleted {
                sqlx::query("DELETE FROM credentials WHERE id = $1")
                    .bind(gone)
                    .execute(&pool)
                    .await
                    .expect("delete the login");
            }
            let (_, view) = send(&st, "GET", &path, &operator, None).await;
            let body = serde_json::json!({
                "enabled": true, "login_order": view["login_order"], "input": view["input"],
                "login_protocols": view["login_protocols"],
                "model_override": view["model_override"], "scan_mode": speed,
            });
            let (status, answer) = send(&st, "PUT", &path, &operator, Some(body)).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
            assert_eq!(round().await, started, "{speed}");
        }

        // A change of what a login goes over does start them over.
        let changed = serde_json::json!({
            "enabled": true, "input": "ssh_then_telnet", "model_override": "ios",
        });
        let (status, answer) = send(&st, "PUT", &path, &operator, Some(changed)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        assert_ne!(round().await, started);
    }

    /// The list says whether a node whose login was refused has another to try: yes after the
    /// first of two, no after both, and no again for a login that works.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_list_says_whether_a_login_is_left_to_try(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let first = yagra_base::pgtest::credential(&pool, "ops", "cli_login").await;
        let second = yagra_base::pgtest::credential(&pool, "backup", "cli_login").await;
        let repo = yagra_base::config_backup::ConfigBackupRepo::new(pool.clone());
        let settings = NodeConfigBackup {
            enabled: true,
            login_order: Some(vec![first, second]),
            input: BackupInput::Ssh,
            login_protocols: Vec::new(),
            model_override: Some("ios".to_owned()),
            scan_mode: ScanMode::Normal,
        };
        repo.put(node, &settings, true).await.expect("put");
        let viewer = token(&st, yagra_common::Role::Viewer);
        for (login, outcome, left, failed, all_refused) in [
            (first, AttemptOutcome::Unreachable, true, 0, false),
            (first, AttemptOutcome::AuthFailed, true, 1, false),
            (second, AttemptOutcome::AuthFailed, false, 2, true),
            // Tried again and failed another way: it may be right, so not every one was refused.
            (second, AttemptOutcome::Other, false, 2, false),
            (second, AttemptOutcome::Success, false, 2, false),
        ] {
            let now = Utc::now();
            assert!(repo
                .dispatch(
                    node,
                    login,
                    Protocol::Ssh,
                    now,
                    now - rotation::REQUEST_TIMEOUT
                )
                .await
                .expect("dispatch"));
            repo.record_result(node, outcome, None)
                .await
                .expect("record")
                .expect("configured");
            let (status, body) = send(&st, "GET", "/api/v1/config-backups", &viewer, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body[0]["last"]["outcome"], outcome.as_str(), "{body}");
            assert_eq!(body[0]["logins_left"], left, "{body}");
            assert_eq!(body[0]["logins_total"], 2, "{body}");
            assert_eq!(body[0]["logins_failed"], failed, "{body}");
            assert_eq!(body[0]["logins_all_refused"], all_refused, "{body}");
        }
    }

    /// ADR-242 decision 12: a pass that ended on a port that did not connect is not over once the
    /// device was seen gone and back, and the row says so.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_list_says_a_returned_device_is_tried_again(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let login = yagra_base::pgtest::credential(&pool, "ops", "cli_login").await;
        let repo = yagra_base::config_backup::ConfigBackupRepo::new(pool.clone());
        let settings = NodeConfigBackup {
            enabled: true,
            login_order: Some(vec![login]),
            input: BackupInput::SshThenTelnet,
            login_protocols: Vec::new(),
            model_override: Some("ios".to_owned()),
            scan_mode: ScanMode::Normal,
        };
        repo.put(node, &settings, true).await.expect("put");
        for (protocol, outcome) in [
            (Protocol::Ssh, AttemptOutcome::AuthFailed),
            (Protocol::Telnet, AttemptOutcome::Unreachable),
        ] {
            let now = Utc::now();
            assert!(repo
                .dispatch(node, login, protocol, now, now - rotation::REQUEST_TIMEOUT)
                .await
                .expect("dispatch"));
            repo.record_result(node, outcome, None)
                .await
                .expect("record")
                .expect("configured");
        }
        let viewer = token(&st, yagra_common::Role::Viewer);
        for (back, left) in [(false, false), (true, true)] {
            if back {
                sqlx::query(
                    "UPDATE node_config_backup SET came_back_at = now() + interval '1 minute'",
                )
                .execute(&pool)
                .await
                .expect("back");
            }
            let (status, body) = send(&st, "GET", "/api/v1/config-backups", &viewer, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body[0]["logins_left"], left, "{body}");
        }
    }

    /// The node view says when a fetch last worked and whether the node is stale, by the reading
    /// the stale alert takes (ADR-240): a node never fetched counts from its saved settings, the
    /// newest success counts however old the newest attempts are, and a node switched off is never
    /// stale.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_node_view_says_when_it_was_last_fetched_and_whether_it_is_stale(
        pool: sqlx::PgPool,
    ) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        yagra_base::pgtest::credential(&pool, "ops", "cli_login").await;
        let path = format!("/api/v1/nodes/{node}/config-backup");
        let operator = token(&st, yagra_common::Role::Operator);
        let on = serde_json::json!({"enabled": true, "input": "ssh", "model_override": "ios"});
        let (status, body) = send(&st, "PUT", &path, &operator, Some(on)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        async fn get(st: &crate::api::ApiState, path: &str, bearer: &str) -> serde_json::Value {
            let (status, body) = send(st, "GET", path, bearer, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }

        let body = get(&st, &path, &operator).await;
        assert_eq!(
            (body["stale"].clone(), body["last_success_at"].clone()),
            (serde_json::json!(false), serde_json::Value::Null),
            "{body}"
        );

        sqlx::query(
            "UPDATE node_config_backup SET updated_at = now() - interval '49 hours' \
             WHERE node_id = $1",
        )
        .bind(node)
        .execute(&pool)
        .await
        .expect("age the settings");
        assert_eq!(
            get(&st, &path, &operator).await["stale"],
            true,
            "never fetched for 49 hours"
        );

        // Its alert is open; saving the settings again restarts the clock but does not make the
        // node fetched, so it stays stale until a fetch works (ADR-240 decision 6).
        assert!(st
            .alerts
            .raise_config_stale_alert(yagra_common::NodeId::from(node), 49.0, 0)
            .is_some());
        let again = serde_json::json!({"enabled": true, "input": "ssh", "model_override": "ios"});
        let (status, body) = send(&st, "PUT", &path, &operator, Some(again)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            get(&st, &path, &operator).await["stale"],
            true,
            "a re-save does not count as a fetch"
        );

        let attempt = |outcome: &'static str, hours: i32| {
            sqlx::query(
                "INSERT INTO config_backup_attempts (node_id, outcome, at) \
                 VALUES ($1, $2, now() - make_interval(hours => $3))",
            )
            .bind(node)
            .bind(outcome)
            .bind(hours)
        };
        attempt("success", 50).execute(&pool).await.expect("insert");
        for h in 1..=12 {
            attempt("unreachable", h)
                .execute(&pool)
                .await
                .expect("insert");
        }
        let body = get(&st, &path, &operator).await;
        assert_eq!(body["stale"], true, "{body}");
        assert!(
            body["last_success_at"].is_string(),
            "older than the attempts the view carries: {body}"
        );

        attempt("success", 1).execute(&pool).await.expect("insert");
        assert_eq!(get(&st, &path, &operator).await["stale"], false);

        let off = serde_json::json!({"enabled": false, "input": "ssh"});
        let (status, body) = send(&st, "PUT", &path, &operator, Some(off)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let body = get(&st, &path, &operator).await;
        assert_eq!(body["stale"], false, "{body}");
        assert!(body["last_success_at"].is_null(), "{body}");
    }

    /// Fetches of many nodes are asked for together (ADR-222 Inc.14): a node whose login works waits
    /// for its turn and says so in the list, one still looking for its login is answered as not
    /// ready, and "Poll now" asks for the fetch of a node last read as unsaved.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn fetches_are_asked_for_together_and_by_poll_now(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, live_state_with_oxidized, send, token};
        let path = "/api/v1/config-backups/fetch";
        let st = live_state_with_oxidized(
            pool.clone(),
            Arc::new(OxidizedHandle {
                settings: oxidized::Settings {
                    url: "http://[::1]:9".to_owned(),
                    home: std::env::temp_dir(),
                },
                client: Arc::new(OxidizedClient::new("http://127.0.0.1:9")),
            }),
        )
        .await;
        let admin = st.admin.clone().expect("admin");
        let login = admin
            .creds
            .create(
                "ops",
                yagra_base::secrets::KIND_CLI_LOGIN,
                br#"{"username":"ops","password":"a-test-secret"}"#,
            )
            .await
            .expect("login");
        let ready = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let searching = yagra_base::pgtest::node(&pool, "sw-02", 2, None).await;
        let plain = yagra_base::pgtest::node(&pool, "sw-03", 3, None).await;
        let repo = &admin.config_backup;
        let cfg = NodeConfigBackup {
            enabled: true,
            login_order: None,
            input: BackupInput::Ssh,
            login_protocols: Vec::new(),
            model_override: Some("vrp".to_owned()),
            scan_mode: ScanMode::Normal,
        };
        for node in [ready, searching] {
            repo.put(node, &cfg, true).await.expect("put");
        }
        let now = Utc::now();
        assert!(repo
            .dispatch(ready, login, Protocol::Ssh, now, now)
            .await
            .expect("dispatch"));
        repo.record_result(ready, AttemptOutcome::Success, None)
            .await
            .expect("result");

        let body = serde_json::json!({ "node_ids": [ready, searching, plain] });
        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, _) = send(&st, "POST", path, &viewer, Some(body.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!repo.any_fetch_waiting().await.expect("any"));

        let operator = token(&st, yagra_common::Role::Operator);
        let (status, out) = send(&st, "POST", path, &operator, Some(body.clone())).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        assert_eq!(out["asked"], serde_json::json!([ready]));
        assert_eq!(out["not_ready"].as_array().map(Vec::len), Some(2), "{out}");
        let (_, list) = send(&st, "GET", "/api/v1/config-backups", &operator, None).await;
        for row in list.as_array().expect("rows") {
            let want = row["node_id"] == ready.to_string();
            assert_eq!(row["fetch_waiting"], want, "{row}");
        }
        repo.end_fetch_wait(&[ready]).await.expect("end");

        let empty = serde_json::json!({ "node_ids": [] });
        let (status, _) = send(&st, "POST", path, &operator, Some(empty)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // "Poll now" asks only for the node last read as unsaved, from either form.
        let single = format!("/api/v1/nodes/{ready}/poll");
        let (status, out) = send(&st, "POST", &single, &operator, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        assert_eq!(out["config_check"], false, "{out}");
        admin
            .config_saves
            .record_unsaved(ready, true, None)
            .await
            .expect("unsaved");
        let (_, out) = send(&st, "POST", &single, &operator, None).await;
        assert_eq!(out["config_check"], true, "{out}");
        assert!(repo.any_fetch_waiting().await.expect("any"));
        repo.end_fetch_wait(&[ready]).await.expect("end");
        let both = serde_json::json!({ "node_ids": [ready, plain] });
        let (status, out) = send(&st, "POST", "/api/v1/nodes/poll", &operator, Some(both)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        assert!(repo.any_fetch_waiting().await.expect("any"));

        // Without the bundled oxidized there is nothing to ask, and the poll goes out all the same.
        let bare = live_state(pool.clone()).await;
        let operator = token(&bare, yagra_common::Role::Operator);
        let (status, _) = send(&bare, "POST", path, &operator, Some(body)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let (status, out) = send(&bare, "POST", &single, &operator, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        assert_eq!(out["config_check"], false, "{out}");
    }

    /// A node held by the limit on a login it shares says so, with how often the login failed, and
    /// "Try now" sends it on (ADR-240 decisions 17 and 18). A Viewer and an API token cannot, and a
    /// node whose login works is answered as not searching.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_held_by_a_shared_login_says_so_and_is_sent_on(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state_with_oxidized, send, token};
        let path = "/api/v1/config-backups/try-now";
        let st = live_state_with_oxidized(
            pool.clone(),
            Arc::new(OxidizedHandle {
                settings: oxidized::Settings {
                    url: "http://[::1]:9".to_owned(),
                    home: std::env::temp_dir(),
                },
                client: Arc::new(OxidizedClient::new("http://127.0.0.1:9")),
            }),
        )
        .await;
        let admin = st.admin.clone().expect("admin");
        let login = admin
            .creds
            .create_with(
                "ops",
                yagra_base::secrets::KIND_CLI_LOGIN,
                br#"{"username":"ops","password":"a-test-secret"}"#,
                true,
            )
            .await
            .expect("login");
        let repo = &admin.config_backup;
        let cfg = NodeConfigBackup {
            enabled: true,
            login_order: None,
            input: BackupInput::Ssh,
            login_protocols: Vec::new(),
            model_override: Some("vrp".to_owned()),
            scan_mode: ScanMode::Normal,
        };
        for i in 1..=5u8 {
            let node = yagra_base::pgtest::node(&pool, &format!("sw-1{i}"), 10 + i, None).await;
            repo.put(node, &cfg, true).await.expect("put");
            sqlx::query(
                "INSERT INTO config_backup_attempts (node_id, credential_id, outcome, at) \
                 VALUES ($1, $2, 'auth_failed', now() - interval '10 minutes')",
            )
            .bind(node)
            .bind(login)
            .execute(&pool)
            .await
            .expect("attempt");
        }
        let held = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let works = yagra_base::pgtest::node(&pool, "sw-02", 2, None).await;
        for node in [held, works] {
            repo.put(node, &cfg, true).await.expect("put");
        }
        sqlx::query(
            "UPDATE node_config_backup SET login_confirmed = true, credential_id = $2 \
             WHERE node_id = $1",
        )
        .bind(works)
        .bind(login)
        .execute(&pool)
        .await
        .expect("confirm");
        let operator = token(&st, yagra_common::Role::Operator);
        let one = format!("/api/v1/nodes/{held}/config-backup");
        let (_, view) = send(&st, "GET", &one, &operator, None).await;
        assert_eq!(view["wait_reason"], "login_limit", "{view}");
        assert_eq!(view["login_failures"], 5, "{view}");
        assert_eq!(view["due_credential_id"], login.to_string(), "{view}");
        // A node whose login works waits for nothing, though the same login is held for the rest.
        let (_, view) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/{works}/config-backup"),
            &operator,
            None,
        )
        .await;
        for field in ["try_after", "wait_reason", "login_failures"] {
            assert!(view[field].is_null(), "{field}: {view}");
        }
        let (_, view) = send(&st, "GET", &one, &operator, None).await;
        // The leader's loop notes the moment the list reads.
        let until: DateTime<Utc> =
            serde_json::from_value(view["try_after"].clone()).expect("a time");
        repo.set_next_try(held, Some(until)).await.expect("noted");
        let row_of = |list: serde_json::Value| {
            list.as_array()
                .expect("rows")
                .iter()
                .find(|r| r["node_id"] == held.to_string())
                .expect("row")
                .clone()
        };
        let (_, list) = send(&st, "GET", "/api/v1/config-backups", &operator, None).await;
        let row = row_of(list);
        assert_eq!(row["wait_reason"], "login_limit", "{row}");
        assert_eq!(row["login_failures"], 5, "{row}");
        assert_eq!(row["due_credential_id"], login.to_string(), "{row}");

        let body = serde_json::json!({ "node_ids": [held, works] });
        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, _) = send(&st, "POST", path, &viewer, Some(body.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, out) = send(&st, "POST", path, &operator, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{out}");
        assert_eq!(out["sent"], serde_json::json!([held]), "{out}");
        assert_eq!(out["not_searching"], serde_json::json!([works]), "{out}");

        let (_, view) = send(&st, "GET", &one, &operator, None).await;
        assert!(view["try_after"].is_null(), "{view}");
        assert!(view["wait_reason"].is_null(), "{view}");
        assert_eq!(view["due_credential_id"], login.to_string(), "{view}");
        // Due, and another device's fetch is out: said, with no time to wait for.
        repo.dispatch(
            works,
            login,
            yagra_base::config_backup::Protocol::Ssh,
            Utc::now(),
            Utc::now(),
        )
        .await
        .expect("dispatch");
        let (_, view) = send(&st, "GET", &one, &operator, None).await;
        assert_eq!(view["wait_reason"], "other_backup", "{view}");
        assert!(view["try_after"].is_null(), "{view}");
        repo.clear_request(works).await.expect("withdrawn");
        let (_, list) = send(&st, "GET", "/api/v1/config-backups", &operator, None).await;
        assert_eq!(row_of(list)["fetch_waiting"], true);

        // Every login tried has its result, however many came after it.
        let second = admin
            .creds
            .create(
                "ops-2",
                yagra_base::secrets::KIND_CLI_LOGIN,
                br#"{"username":"ops-2","password":"a-test-secret"}"#,
            )
            .await
            .expect("login");
        let ago = |cred: Uuid, outcome: &'static str, minutes: i32| {
            sqlx::query(
                "INSERT INTO config_backup_attempts (node_id, credential_id, outcome, at) \
                 VALUES ($1, $2, $3, now() - make_interval(mins => $4))",
            )
            .bind(works)
            .bind(cred)
            .bind(outcome)
            .bind(minutes)
        };
        sqlx::query(
            "UPDATE node_config_backup SET round_started_at = now() - interval '2 hours' \
             WHERE node_id = $1",
        )
        .bind(works)
        .execute(&pool)
        .await
        .expect("round");
        // One from the search before does not count.
        ago(second, "success", 180).execute(&pool).await.expect("a");
        ago(second, "other", 60).execute(&pool).await.expect("a");
        for m in 1..=12 {
            ago(login, "success", m).execute(&pool).await.expect("a");
        }
        let (_, view) = send(
            &st,
            "GET",
            &format!("/api/v1/nodes/{works}/config-backup"),
            &operator,
            None,
        )
        .await;
        let mut results: Vec<(String, String)> = view["login_results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|r| {
                let text = |k: &str| r[k].as_str().unwrap_or_default().to_owned();
                (text("credential_id"), text("outcome"))
            })
            .collect();
        // The log pages through what the view's newest ten leave out.
        let log = format!("/api/v1/nodes/{works}/config-backup/attempts");
        let (status, page) = send(&st, "GET", &format!("{log}?limit=12"), &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let (at, id) = (&page["next"]["before_at"], &page["next"]["before_id"]);
        let more = format!(
            "{log}?before_at={}&before_id={id}",
            at.as_str().expect("at")
        );
        let (_, rest) = send(&st, "GET", &more, &operator, None).await;
        let ended: Vec<_> = rest["attempts"]
            .as_array()
            .expect("attempts")
            .iter()
            .map(|a| a["outcome"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(ended, ["other", "success"], "{rest}");
        assert!(rest["next"].is_null(), "{rest}");
        let half = format!("{log}?before_id={id}");
        let (status, _) = send(&st, "GET", &half, &operator, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        results.sort();
        let mut want = vec![
            (login.to_string(), "success".to_owned()),
            (second.to_string(), "other".to_owned()),
        ];
        want.sort();
        assert_eq!(results, want, "{view}");

        // Starting the search again puts it back under the limit.
        let rescan = format!("{one}/rescan");
        let (status, _) = send(&st, "POST", &rescan, &operator, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, view) = send(&st, "GET", &one, &operator, None).await;
        assert_eq!(view["wait_reason"], "login_limit", "{view}");

        let empty = serde_json::json!({ "node_ids": [] });
        let (status, _) = send(&st, "POST", path, &operator, Some(empty)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// Many nodes are switched off and on at once and the list answers each state; a Viewer cannot
    /// switch, and a node with no settings needs an input (ADR-224).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn nodes_are_switched_together_from_the_list(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let a = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let b = yagra_base::pgtest::node(&pool, "sw-02", 2, None).await;
        let operator = token(&st, yagra_common::Role::Operator);
        for node in [a, b] {
            let on = serde_json::json!({"enabled": true, "input": "ssh", "model_override": "ios"});
            let path = format!("/api/v1/nodes/{node}/config-backup");
            let (status, body) = send(&st, "PUT", &path, &operator, Some(on)).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }
        let path = "/api/v1/config-backups/switch";
        let off = serde_json::json!({"node_ids": [a, b, a], "enabled": false});

        let viewer = token(&st, yagra_common::Role::Viewer);
        let (status, _) = send(&st, "POST", path, &viewer, Some(off.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, body) = send(&st, "POST", path, &operator, Some(off)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["switched"].as_array().map(Vec::len), Some(2), "{body}");
        assert_eq!(body["unchanged"], 0);
        // Each node switched has its own audit row, naming it and the direction.
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit_log WHERE action LIKE 'config_backup.switch %' ORDER BY action",
        )
        .fetch_all(&pool)
        .await
        .expect("audit");
        let mut want = vec![
            format!("config_backup.switch node={a} enabled=false"),
            format!("config_backup.switch node={b} enabled=false"),
        ];
        want.sort();
        assert_eq!(rows, want);
        let (_, body) = send(&st, "GET", "/api/v1/config-backups", &operator, None).await;
        assert_eq!(body.as_array().map(Vec::len), Some(0), "{body}");
        let list = "/api/v1/config-backups?state=off";
        let (status, body) = send(&st, "GET", list, &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body.as_array().map(Vec::len), Some(2), "{body}");
        assert_eq!(body[0]["enabled"], false);
        assert_eq!(body[0]["configured"], true);

        let on = serde_json::json!({"node_ids": [a, b], "enabled": true});
        let (status, body) = send(&st, "POST", path, &operator, Some(on)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["switched"].as_array().map(Vec::len), Some(2), "{body}");

        for bad in [
            serde_json::json!({"node_ids": [], "enabled": false}),
            serde_json::json!({"node_ids": [a], "enabled": true, "input": "unknown"}),
        ] {
            let (status, body) = send(&st, "POST", path, &operator, Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
        let (status, _) = send(
            &st,
            "GET",
            "/api/v1/config-backups?state=x",
            &operator,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// Switching on from the list hands a node with no settings the logins picked, in their order,
    /// and refuses an order the PUT would refuse (ADR-240 Inc.2 decision 12).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_list_switch_hands_a_new_node_the_logins_picked(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let profile = yagra_common::oxidized_model::PROFILE_MODELS[0].0;
        let found: Option<Uuid> = sqlx::query_scalar("SELECT id FROM profiles WHERE name = $1")
            .bind(profile)
            .fetch_optional(&pool)
            .await
            .expect("profile");
        let profile_id = match found {
            Some(id) => id,
            None => yagra_base::pgtest::profile(&pool, profile).await,
        };
        sqlx::query("UPDATE nodes SET profile_id = $2 WHERE id = $1")
            .bind(node)
            .bind(profile_id)
            .execute(&pool)
            .await
            .expect("modelled profile");
        let first = yagra_base::pgtest::credential(&pool, "ops", "cli_login").await;
        let second = yagra_base::pgtest::credential(&pool, "admin", "cli_login").await;
        let community = yagra_base::pgtest::credential(&pool, "public", "snmp_v2c").await;
        let operator = token(&st, yagra_common::Role::Operator);
        let path = "/api/v1/config-backups/switch";

        for order in [
            serde_json::json!([]),
            serde_json::json!([community]),
            serde_json::json!([first, first]),
        ] {
            let bad = serde_json::json!({
                "node_ids": [node], "enabled": true, "input": "ssh", "login_order": order,
            });
            let (status, body) = send(&st, "POST", path, &operator, Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"]["code"], "invalid_config_backup", "{body}");
        }

        let on = serde_json::json!({
            "node_ids": [node], "enabled": true, "input": "ssh_then_telnet",
            "login_order": [second],
            "login_protocols": [{"credential_id": second, "protocol": "ssh"}],
        });
        let (status, body) = send(&st, "POST", path, &operator, Some(on)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["switched"], serde_json::json!([node.to_string()]));
        let read = format!("/api/v1/nodes/{node}/config-backup");
        let (status, body) = send(&st, "GET", &read, &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["enabled"], true);
        assert_eq!(body["login_order"], serde_json::json!([second.to_string()]));
        assert_eq!(body["candidates"], serde_json::json!([second.to_string()]));
        assert_eq!(
            body["login_protocols"],
            serde_json::json!([{"credential_id": second, "protocol": "ssh"}])
        );
    }

    /// The plan over a folder finds the nodes under it, a model picked in the switch reaches the one
    /// without, and what the switch could not honour is refused (ADR-224 decisions 11, 12 and 14).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_folder_is_planned_and_switched_on_with_the_models_picked(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send, token};
        let st = live_state(pool.clone()).await;
        let site = yagra_base::pgtest::group(&pool, "site-a").await;
        let rack = yagra_base::pgtest::group(&pool, "rack-1").await;
        sqlx::query("UPDATE node_groups SET parent_id = $2 WHERE id = $1")
            .bind(rack)
            .bind(site)
            .execute(&pool)
            .await
            .expect("nest the folder");
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, Some(rack)).await;
        let monitor = yagra_base::pgtest::node(&pool, "url-01", 2, Some(site)).await;
        let outside = yagra_base::pgtest::node(&pool, "sw-09", 3, None).await;
        sqlx::query("INSERT INTO url_checks (node_id, url) VALUES ($1, 'https://example.com')")
            .bind(monitor)
            .execute(&pool)
            .await
            .expect("url monitor");
        let operator = token(&st, yagra_common::Role::Operator);
        let plan = "/api/v1/config-backups/plan";
        let switch = "/api/v1/config-backups/switch";

        for body in [
            serde_json::json!({}),
            serde_json::json!({"node_ids": []}),
            serde_json::json!({"node_ids": [node], "group_id": site}),
        ] {
            let (status, body) = send(&st, "POST", plan, &operator, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
        let many: Vec<Uuid> = (0..=MAX_SWITCH).map(|_| Uuid::new_v4()).collect();
        let body = serde_json::json!({ "node_ids": many });
        let (status, body) = send(&st, "POST", plan, &operator, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "too_many_nodes");
        let viewer = token(&st, yagra_common::Role::Viewer);
        let folder = serde_json::json!({ "group_id": site });
        let (status, _) = send(&st, "POST", plan, &viewer, Some(folder.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, body) = send(&st, "POST", plan, &operator, Some(folder)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["not_devices"], 1, "the URL monitor: {body}");
        assert_eq!(body["nodes"].as_array().map(Vec::len), Some(1), "{body}");
        assert_eq!(body["nodes"][0]["node_id"], node.to_string());
        assert!(body["nodes"][0]["model"].is_null());

        for models in [
            serde_json::json!({ node.to_string(): "ios; rm -rf" }),
            serde_json::json!({ outside.to_string(): "ios" }),
        ] {
            let bad = serde_json::json!({
                "node_ids": [node], "enabled": true, "input": "ssh", "models": models,
            });
            let (status, body) = send(&st, "POST", switch, &operator, Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"]["code"], "invalid_config_backup", "{body}");
        }
        let on = serde_json::json!({
            "node_ids": [node], "enabled": true, "input": "ssh",
            "models": { node.to_string(): "vrp" },
        });
        let (status, body) = send(&st, "POST", switch, &operator, Some(on)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["switched"], serde_json::json!([node.to_string()]));
        let (status, body) = send(&st, "GET", "/api/v1/config-backups", &operator, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body[0]["name"], "sw-01");
        assert_eq!(body[0]["group_id"], rack.to_string());
        assert_eq!(body[0]["model"], "vrp");
    }

    /// An Operator signed in switches the backup on, but an Admin-role API token cannot, on either
    /// route, and cannot rescan (ADR-210 stage 8, decision 73): handing logins out takes a person.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_api_token_cannot_hand_logins_out(pool: sqlx::PgPool) {
        use crate::api::tests_support::{account_token, live_state, send};
        let st = live_state(pool.clone()).await;
        let node = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let (admin, _) = account_token(&st, "fixture-admin", yagra_common::Role::Admin).await;
        let mint = serde_json::json!({ "name": "ci", "role": "admin", "surfaces": ["rest"] });
        let (status, body) = send(&st, "POST", "/api/v1/api-tokens", &admin, Some(mint)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let api_token = body["token"].as_str().expect("the raw token").to_owned();

        let path = format!("/api/v1/nodes/{node}/config-backup");
        let on = serde_json::json!({"enabled": true, "input": "ssh", "model_override": "ios"});
        let (status, body) = send(&st, "PUT", &path, &api_token, Some(on.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["code"], "login_not_permitted", "{body}");

        let switch = serde_json::json!({"node_ids": [node], "enabled": true, "input": "ssh"});
        let (status, body) = send(
            &st,
            "POST",
            "/api/v1/config-backups/switch",
            &api_token,
            Some(switch),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["code"], "login_not_permitted", "{body}");

        // The same switch from an Operator signed in is accepted, then the token cannot rescan.
        let (operator, _) =
            account_token(&st, "fixture-operator", yagra_common::Role::Operator).await;
        let (status, body) = send(&st, "PUT", &path, &operator, Some(on)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let rescan = format!("/api/v1/nodes/{node}/config-backup/rescan");
        let (status, body) = send(&st, "POST", &rescan, &api_token, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["code"], "login_not_permitted", "{body}");
    }

    /// A CLI login is never handed to an SNMP sweep as a community (ADR-210).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_discovery_sweep_refuses_a_cli_login(pool: sqlx::PgPool) {
        let st = crate::api::tests_support::live_state(pool.clone()).await;
        let admin = st.admin.clone().expect("live state");
        let login = yagra_base::pgtest::credential(&pool, "ops", "cli_login").await;
        let err =
            crate::api::discovery::resolve_scan_credentials(&admin.creds, &[login.to_string()])
                .await
                .expect_err("a CLI login is refused");
        assert_eq!(err.code(), "invalid_credential");
    }

    /// The two oxidized routes refuse a caller without the token, and with a deployment that has no
    /// oxidized they say so rather than serving logins or recording anything.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_oxidized_routes_are_closed_without_oxidized(pool: sqlx::PgPool) {
        use crate::api::tests_support::{live_state, send};
        let st = live_state(pool.clone()).await;
        let (status, body) = send(&st, "GET", "/internal/oxidized/nodes", "nonsense", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        let (status, body) = send(&st, "POST", "/internal/oxidized/events", "nonsense", None).await;
        assert_ne!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "config_backup_attempts").await,
            0
        );
    }

    /// With the token, a reported failure is recorded against the login the node was handed, and
    /// a wrong token records nothing.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_reported_fetch_is_recorded_only_with_the_token(pool: sqlx::PgPool) {
        use axum::body::Body;
        use tower::ServiceExt;
        let home = std::env::temp_dir().join(format!("yagra-ox-ev-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&home).expect("dir");
        let token = oxidized::config::ensure_token(&home).expect("token");
        // A closed port: a failure is recorded without asking oxidized for anything.
        let st = crate::api::tests_support::live_state_with_oxidized(
            pool.clone(),
            Arc::new(OxidizedHandle {
                settings: oxidized::Settings {
                    url: "http://127.0.0.1:9".to_owned(),
                    home: home.clone(),
                },
                client: Arc::new(OxidizedClient::new("http://127.0.0.1:9")),
            }),
        )
        .await;
        let node = yagra_base::pgtest::node(&pool, "sw-09", 9, None).await;
        let login = yagra_base::pgtest::credential(&pool, "ops", "cli_login").await;
        let repo = yagra_base::config_backup::ConfigBackupRepo::new(pool.clone());
        repo.put(
            node,
            &NodeConfigBackup {
                enabled: true,
                login_order: None,
                input: BackupInput::Ssh,
                login_protocols: Vec::new(),
                model_override: Some("ios".to_owned()),
                scan_mode: ScanMode::Normal,
            },
            true,
        )
        .await
        .expect("put");
        repo.dispatch(
            node,
            login,
            Protocol::Ssh,
            Utc::now(),
            Utc::now() - rotation::REQUEST_TIMEOUT,
        )
        .await
        .expect("dispatch");

        let post_from = |presented: &str, ip: &str| {
            axum::http::Request::builder()
                .method("POST")
                .uri("/internal/oxidized/events")
                .header("content-type", "application/x-www-form-urlencoded")
                .header(oxidized::config::TOKEN_HEADER, presented)
                .body(Body::from(format!(
                    "event=node_fail&node={node}&group=yagra&ip={ip}&err_type=Net%3A%3ASSH%3A%3AAuthenticationFailed"
                )))
                .expect("request")
        };
        let post = |presented: &str| post_from(presented, "192.0.2.9");
        let router = crate::api::router(st.clone());
        let res = router.clone().oneshot(post("wrong")).await.expect("send");
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "config_backup_attempts").await,
            0
        );
        // A parked node's fetch reached no device: nothing is recorded (stage 3 decision 26).
        let res = router
            .clone()
            .oneshot(post_from(&token, oxidized::source::PARKED_IP))
            .await
            .expect("send");
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "config_backup_attempts").await,
            0
        );
        let res = router.oneshot(post(&token)).await.expect("send");
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        let attempts = repo.attempts_of(node, 5).await.expect("attempts");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].outcome, AttemptOutcome::AuthFailed);
        assert_eq!(attempts[0].credential_id, Some(login));
        std::fs::remove_dir_all(&home).ok();
    }

    /// A fetch that is out can be cut, and is recorded as unreachable rather than as a refused
    /// login; a node whose login works can be sent looking again (ADR-210 stage 5 decisions 54
    /// and 55). Both writes accepted, and both refused where they must be.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_fetch_is_cancelled_and_a_working_login_is_searched_for_again(pool: sqlx::PgPool) {
        use crate::api::tests_support::{send, token};
        let home = std::env::temp_dir().join(format!("yagra-ox-cancel-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&home).expect("dir");
        oxidized::config::ensure_token(&home).expect("token");
        let st = crate::api::tests_support::live_state_with_oxidized(
            pool.clone(),
            Arc::new(OxidizedHandle {
                settings: oxidized::Settings {
                    url: "http://127.0.0.1:9".to_owned(),
                    home: home.clone(),
                },
                client: Arc::new(OxidizedClient::new("http://127.0.0.1:9")),
            }),
        )
        .await;
        let admin = st.admin.clone().expect("live state");
        let node = yagra_base::pgtest::node(&pool, "sw-11", 11, None).await;
        let login = yagra_base::pgtest::credential(&pool, "ops", "cli_login").await;
        let repo = yagra_base::config_backup::ConfigBackupRepo::new(pool.clone());
        repo.put(
            node,
            &NodeConfigBackup {
                enabled: true,
                login_order: None,
                input: BackupInput::Ssh,
                login_protocols: Vec::new(),
                model_override: Some("ios".to_owned()),
                scan_mode: ScanMode::Normal,
            },
            true,
        )
        .await
        .expect("put");
        let operator = token(&st, yagra_common::Role::Operator);
        let viewer = token(&st, yagra_common::Role::Viewer);
        let cancel = format!("/api/v1/nodes/{node}/config-backup/cancel");
        let rescan = format!("/api/v1/nodes/{node}/config-backup/rescan");

        // Nothing is out yet.
        let (status, body) = send(&st, "POST", &cancel, &operator, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "config_backup_not_pending");

        repo.dispatch(
            node,
            login,
            Protocol::Ssh,
            Utc::now(),
            Utc::now() - rotation::REQUEST_TIMEOUT,
        )
        .await
        .expect("dispatch");
        let (status, _) = send(&st, "POST", &cancel, &viewer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = send(&st, "POST", &cancel, &operator, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let attempts = repo.attempts_of(node, 5).await.expect("attempts");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].outcome, AttemptOutcome::Cancelled);
        let (_, rot) = repo
            .get_with_rotation(node)
            .await
            .expect("read")
            .expect("row");
        assert!(
            !rotation::in_flight(rot.requested_at, Utc::now()),
            "no longer out"
        );
        // The cancelled fetch's own late report is not recorded a second time.
        assert!(admin.config_relay.take_cancelled(node));

        // A login that works is forgotten on request, and the rotation starts from the top.
        sqlx::query("UPDATE node_config_backup SET credential_id = $2, login_confirmed = true WHERE node_id = $1")
            .bind(node)
            .bind(login)
            .execute(&pool)
            .await
            .expect("confirm");
        let (status, _) = send(&st, "POST", &rescan, &viewer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = send(&st, "POST", &rescan, &operator, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, rot) = repo
            .get_with_rotation(node)
            .await
            .expect("read")
            .expect("row");
        assert!(!rot.login_confirmed);
        assert_eq!(rot.credential_id, None);
        let other = yagra_base::pgtest::node(&pool, "sw-12", 12, None).await;
        let (status, _) = send(
            &st,
            "POST",
            &format!("/api/v1/nodes/{other}/config-backup/rescan"),
            &operator,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(&home).ok();
    }

    /// A node handed a login is handed core's relay instead of its own address, and a fetch the
    /// relay could not carry is recorded as unreachable rather than as a refused login (ADR-210
    /// stage 5 decisions 43 and 47).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_handed_node_goes_through_the_relay_and_its_failure_is_not_a_refused_login(
        pool: sqlx::PgPool,
    ) {
        use axum::body::Body;
        use tower::ServiceExt;
        let home = std::env::temp_dir().join(format!("yagra-ox-relay-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&home).expect("dir");
        let token = oxidized::config::ensure_token(&home).expect("token");
        let st = crate::api::tests_support::live_state_with_oxidized(
            pool.clone(),
            Arc::new(OxidizedHandle {
                settings: oxidized::Settings {
                    url: "http://127.0.0.1:9".to_owned(),
                    home: home.clone(),
                },
                client: Arc::new(OxidizedClient::new("http://127.0.0.1:9")),
            }),
        )
        .await;
        let admin = st.admin.clone().expect("live state");
        let node = yagra_base::pgtest::node(&pool, "sw-10", 10, None).await;
        let login = admin
            .creds
            .create("ops", "cli_login", br#"{"username":"ops","password":"pw"}"#)
            .await
            .expect("login");
        let repo = yagra_base::config_backup::ConfigBackupRepo::new(pool.clone());
        repo.put(
            node,
            &NodeConfigBackup {
                enabled: true,
                login_order: None,
                input: BackupInput::SshThenTelnet,
                login_protocols: Vec::new(),
                model_override: Some("ios".to_owned()),
                scan_mode: ScanMode::Normal,
            },
            true,
        )
        .await
        .expect("put");
        repo.dispatch(
            node,
            login,
            Protocol::Ssh,
            Utc::now(),
            Utc::now() - rotation::REQUEST_TIMEOUT,
        )
        .await
        .expect("dispatch");
        // A device whose lines check a password alone: its login has no user name.
        let bare = yagra_base::pgtest::node(&pool, "sw-11", 11, None).await;
        let bare_login = admin
            .creds
            .create("line", "cli_login", br#"{"username":"","password":"pw"}"#)
            .await
            .expect("password-only login");
        repo.put(
            bare,
            &NodeConfigBackup {
                enabled: true,
                login_order: None,
                input: BackupInput::Telnet,
                login_protocols: Vec::new(),
                model_override: Some("ios".to_owned()),
                scan_mode: ScanMode::Normal,
            },
            true,
        )
        .await
        .expect("put");
        repo.dispatch(
            bare,
            bare_login,
            Protocol::Ssh,
            Utc::now(),
            Utc::now() - rotation::REQUEST_TIMEOUT,
        )
        .await
        .expect("dispatch");

        let router = crate::api::router(st.clone());
        let res = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/internal/oxidized/nodes")
                    .header(oxidized::config::TOKEN_HEADER, &token)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("send");
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("body");
        let list: serde_json::Value = serde_json::from_slice(&body).expect("json");
        let entry = list
            .as_array()
            .expect("array")
            .iter()
            .find(|n| n["name"] == node.to_string())
            .expect("the node is listed");
        // Core's own address on the route to oxidized: loopback here, where oxidized's URL is.
        assert_eq!(entry["ip"], "127.0.0.1");
        assert_eq!(entry["username"], "ops");
        let ssh = entry["ssh_port"].as_u64().expect("an SSH relay port");
        assert_eq!(entry["telnet_port"].as_u64(), Some(ssh + 1));
        assert_eq!(ssh % 2, 0);
        // oxidized never learns the device's own address (the fixture's `10.0.0.10`).
        assert!(!body.windows(b"10.0.0.10".len()).any(|w| w == b"10.0.0.10"));
        // The password-only login is handed over with an EMPTY user name, never without one —
        // a missing key would fall back to the `username` in oxidized's own config.
        let bare_entry = list
            .as_array()
            .expect("array")
            .iter()
            .find(|n| n["name"] == bare.to_string())
            .expect("the password-only node is listed");
        assert!(
            bare_entry["ssh_port"].as_u64().is_some(),
            "handed a login, not parked"
        );
        assert_eq!(bare_entry["username"], "");
        assert_eq!(bare_entry["password"], "pw");

        admin.config_relay.record_failure(node);
        let res = router
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/internal/oxidized/events")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header(oxidized::config::TOKEN_HEADER, &token)
                    .body(Body::from(format!(
                        "event=node_fail&node={node}&group=yagra&ip=core&err_type=Net%3A%3ASSH%3A%3ADisconnect"
                    )))
                    .expect("request"),
            )
            .await
            .expect("send");
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        let attempts = repo.attempts_of(node, 5).await.expect("attempts");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].outcome, AttemptOutcome::Unreachable);
        std::fs::remove_dir_all(&home).ok();
    }
}
