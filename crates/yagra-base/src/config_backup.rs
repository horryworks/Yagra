// SPDX-License-Identifier: AGPL-3.0-only
//! Config backup (ADR-210 stages 2 and 3): which nodes the bundled oxidized fetches, which login
//! each is handed, and every login attempt. Three tables: `node_config_backup`,
//! `config_backup_status` (migration 0152) and `config_backup_attempts` (migration 0153), plus the
//! names configurations are filed under (0156) and each node's relay port (0157, stage 5).
//!
//! The fetching itself is oxidized's. This store answers what Yagra owns: what a person configured
//! (a node, the order of CLI logins to try, SSH or telnet, a model override), which login is being
//! tried or has worked, and every attempt — which is what the lockout limits count, so the limits
//! hold across a restart and an HA failover.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use std::collections::HashMap;
use std::net::IpAddr;
use uuid::Uuid;

/// How oxidized reaches a node's command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupInput {
    /// SSH only.
    Ssh,
    /// Telnet only, for a device that has no SSH.
    Telnet,
    /// SSH first, and telnet on the next attempt when SSH does not connect; Yagra picks one per
    /// attempt and remembers the one that works (ADR-242). The token is older than that behaviour.
    SshThenTelnet,
    /// A token a newer core wrote. Never sent to oxidized, and refused as input.
    Unknown,
}

crate::token_enum!(BackupInput, Unknown, "node_config_backup.input", [
    Ssh => "ssh",
    Telnet => "telnet",
    SshThenTelnet => "ssh_then_telnet",
    Unknown => "unknown",
]);

impl BackupInput {
    /// The protocol one attempt uses (ADR-242 decision 1): a fixed input's own, and for the
    /// automatic search the one the rotation chose (`chosen`, `None` meaning SSH). `None` for a
    /// token a newer core wrote, which is never sent to oxidized.
    #[must_use]
    pub const fn protocol(self, chosen: Option<Protocol>) -> Option<Protocol> {
        match self {
            Self::Ssh => Some(Protocol::Ssh),
            Self::Telnet => Some(Protocol::Telnet),
            Self::SshThenTelnet => match chosen {
                Some(p) => Some(p),
                None => Some(Protocol::Ssh),
            },
            Self::Unknown => None,
        }
    }
}

/// The one protocol a single login attempt goes over: `ssh` or `telnet` (ADR-242).
//
// Stored in `node_config_backup.try_input` and `config_backup_attempts.input`; a token this core
// does not know reads back as `None`, which the rotation treats as SSH.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Ssh,
    Telnet,
}

crate::token_enum!(Protocol, [
    Ssh => "ssh",
    Telnet => "telnet",
]);

/// A login tried over one protocol alone (ADR-242 decision 11). A login no entry names is tried over
/// both, SSH first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LoginProtocol {
    pub credential_id: Uuid,
    pub protocol: Protocol,
}

/// The token written to `node_config_backup.input` for a node that chooses per login. Not a
/// [`BackupInput`]: an older core reads it as [`BackupInput::Unknown`] and hands the node no login,
/// so it never sends one over a protocol it was kept off (migration 0210).
const PER_LOGIN: &str = "per_login";

/// Which protocols each of a node's logins may go over: its input, and the logins held to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach<'a> {
    pub input: BackupInput,
    /// Read only for [`BackupInput::SshThenTelnet`]; a fixed input holds every login already.
    pub only: &'a [LoginProtocol],
}

impl Reach<'_> {
    /// The one protocol `credential` is held to, if it is.
    fn held_to(self, credential: Uuid) -> Option<Protocol> {
        self.only
            .iter()
            .find(|o| o.credential_id == credential)
            .map(|o| o.protocol)
    }

    /// Whether `credential` may be tried over `protocol`.
    #[must_use]
    pub fn allows(self, credential: Uuid, protocol: Protocol) -> bool {
        self.protocol(credential, Some(protocol)) == Some(protocol)
    }

    /// The protocol an attempt with `credential` uses: `chosen` where the login may go over it
    /// (`None` meaning SSH), otherwise the one it is held to. `None` for an input a newer core
    /// wrote, which is never sent to oxidized.
    #[must_use]
    pub fn protocol(self, credential: Uuid, chosen: Option<Protocol>) -> Option<Protocol> {
        match self.input {
            BackupInput::SshThenTelnet => self
                .held_to(credential)
                .or_else(|| self.input.protocol(chosen)),
            BackupInput::Ssh | BackupInput::Telnet | BackupInput::Unknown => {
                self.input.protocol(chosen)
            }
        }
    }

    /// What the three columns hold: the input's token, the logins held to SSH, those held to telnet.
    fn stored(self) -> (&'static str, Vec<Uuid>, Vec<Uuid>) {
        let held = |p: Protocol| -> Vec<Uuid> {
            self.only
                .iter()
                .filter(|o| o.protocol == p)
                .map(|o| o.credential_id)
                .collect()
        };
        if self.only.is_empty() || self.input != BackupInput::SshThenTelnet {
            return (self.input.as_str(), Vec::new(), Vec::new());
        }
        (PER_LOGIN, held(Protocol::Ssh), held(Protocol::Telnet))
    }
}

/// The input and the per-login choice the three columns hold: SSH first, each half by id. One order
/// whatever order they were written in, so comparing two of them compares the choice alone.
fn reach_of(
    token: &str,
    ssh_only: Vec<Uuid>,
    telnet_only: Vec<Uuid>,
) -> (BackupInput, Vec<LoginProtocol>) {
    if token != PER_LOGIN {
        return (BackupInput::from_stored(token), Vec::new());
    }
    let held = |mut ids: Vec<Uuid>, protocol: Protocol| {
        ids.sort_unstable();
        ids.into_iter().map(move |credential_id| LoginProtocol {
            credential_id,
            protocol,
        })
    };
    (
        BackupInput::SshThenTelnet,
        held(ssh_only, Protocol::Ssh)
            .chain(held(telnet_only, Protocol::Telnet))
            .collect(),
    )
}

/// How fast a node tries its CLI logins: each mode is one set of lockout limits (ADR-210 stage 3
/// decision 27). The numbers are core's (`oxidized::rotation::limits_of`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScanMode {
    /// A minute apart, for a device nothing locks out.
    Rapid,
    /// Ten minutes apart. The default.
    #[default]
    Normal,
    /// An hour apart, three a day, for an account a lockout would hurt.
    Slow,
    /// A token a newer core wrote. Enforced as the most careful mode, and refused as input.
    Unknown,
}

crate::token_enum!(ScanMode, Unknown, "node_config_backup.scan_mode", [
    Rapid => "rapid",
    Normal => "normal",
    Slow => "slow",
    Unknown => "unknown",
]);

/// How one login attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    /// The configuration was fetched.
    Success,
    /// The device refused the login.
    AuthFailed,
    /// The device did not answer, or refused the connection: no login was tried.
    Unreachable,
    /// Any other failure. Over telnet a refused login ends here, because the device only asks for
    /// the login again and oxidized reports a prompt it could not find.
    Other,
    /// Yagra asked for a fetch and never heard how it ended.
    Lost,
    /// A person cancelled the fetch while it was out (ADR-210 stage 5 decision 56). Says nothing
    /// about the login or the device.
    Cancelled,
    /// A token a newer core wrote.
    Unknown,
}

crate::token_enum!(AttemptOutcome, Unknown, "config_backup_attempts.outcome", [
    Success => "success",
    AuthFailed => "auth_failed",
    Unreachable => "unreachable",
    Other => "other",
    Lost => "lost",
    Cancelled => "cancelled",
    Unknown => "unknown",
]);

impl AttemptOutcome {
    /// Whether the attempt may have been a refused login: it counts against the limits, and the
    /// next login is tried. Everything but a success, a device that did not answer and a fetch a
    /// person cancelled — an outcome
    /// that cannot be told apart from a refused login is counted as one, because the limits exist
    /// to stop short of a lockout.
    #[must_use]
    pub const fn is_login_failure(self) -> bool {
        match self {
            Self::AuthFailed | Self::Other | Self::Lost | Self::Unknown => true,
            Self::Success | Self::Unreachable | Self::Cancelled => false,
        }
    }
}

/// What a person configured for one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeConfigBackup {
    pub enabled: bool,
    /// The node's own order of CLI logins; `None` means every CLI login in the try order.
    pub login_order: Option<Vec<Uuid>>,
    pub input: BackupInput,
    /// The logins tried over one protocol alone, for [`BackupInput::SshThenTelnet`]; empty means
    /// every login is tried over both.
    pub login_protocols: Vec<LoginProtocol>,
    /// The oxidized model a person picked; `None` means "from the node's profile".
    pub model_override: Option<String>,
    /// How fast it tries its logins.
    pub scan_mode: ScanMode,
}

impl NodeConfigBackup {
    /// Which protocols each of its logins may go over.
    #[must_use]
    pub fn reach(&self) -> Reach<'_> {
        Reach {
            input: self.input,
            only: &self.login_protocols,
        }
    }

    /// The protocol the login `rotation` holds goes over, being tried or known to work. `None` for
    /// an input a newer core wrote.
    #[must_use]
    pub fn protocol_now(&self, rotation: &Rotation) -> Option<Protocol> {
        match rotation.credential_id {
            Some(c) => self.reach().protocol(c, rotation.try_input),
            None => self.input.protocol(rotation.try_input),
        }
    }
}

/// What a switch gives a node that has no settings yet.
#[derive(Debug, Clone, Copy)]
pub struct FreshSettings<'a> {
    pub reach: Reach<'a>,
    /// `None` is every CLI login (ADR-240 Inc.2 decision 12).
    pub login_order: Option<&'a [Uuid]>,
}

/// Where a node is in trying its logins. Written by Yagra, never by a person.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rotation {
    /// The login handed to oxidized (an older core reads this column as the node's login).
    pub credential_id: Option<Uuid>,
    /// That login has fetched successfully.
    pub login_confirmed: bool,
    /// When the current pass through the candidates began.
    pub round_started_at: Option<DateTime<Utc>>,
    /// When Yagra last asked oxidized to fetch and has not heard back.
    pub requested_at: Option<DateTime<Utc>>,
    /// When the limits next allow a try, for the screen.
    pub next_try_at: Option<DateTime<Utc>>,
    /// The newest version Yagra has seen.
    pub last_version_oid: Option<String>,
    /// The protocol of the next attempt while the node looks for a login, and the one its login
    /// works over once it has one (ADR-242). `None` means SSH.
    pub try_input: Option<Protocol>,
    /// When a person sent the node on past the limits (ADR-240 decision 18). While it is set the
    /// fleet-wide cap on one login does not hold this node.
    pub limit_lifted_at: Option<DateTime<Utc>>,
    /// Monitoring saw the node gone and has not seen it back since (ADR-242 decision 12).
    pub seen_down: bool,
    /// When monitoring last saw it back.
    pub came_back_at: Option<DateTime<Utc>>,
}

/// What a node's model is looked up from when no person picked one: its profile, and — for a
/// profile holding two platforms — what the device says it is (ADR-210 decision 90).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Platform {
    pub profile_name: Option<String>,
    pub sys_descr: Option<String>,
}

impl Platform {
    /// The model these give, or `None` when nothing is confident of one.
    #[must_use]
    pub fn model(&self) -> Option<&'static str> {
        yagra_common::oxidized_model::model_for(
            self.profile_name.as_deref()?,
            self.sys_descr.as_deref(),
        )
    }
}

/// The SQL test "this node's profile and `sysDescr` give a model" — the SQL half of
/// [`Platform::model`], built once from the two tables in `yagra_common::oxidized_model`
/// (ADR-210 decision 91). `p` is the `profiles` row and `n` the `nodes` row; it binds three
/// arrays at `$first`, `$first + 1` and `$first + 2` (see [`ModelTables`]). Never NULL.
fn has_model_sql(first: usize) -> String {
    let (whole, descr_profile, word) = (first, first + 1, first + 2);
    format!(
        "COALESCE(p.name = ANY(${whole}) OR EXISTS (\
           SELECT 1 FROM unnest(${descr_profile}::text[], ${word}::text[]) AS d(profile, word) \
           WHERE d.profile = p.name \
             AND position(d.word IN lower(COALESCE(n.sys_descr, ''))) > 0), false)"
    )
}

/// The three arrays [`has_model_sql`] binds, in its order.
struct ModelTables {
    whole: Vec<&'static str>,
    descr_profile: Vec<&'static str>,
    word: Vec<&'static str>,
}

impl ModelTables {
    fn new() -> Self {
        use yagra_common::oxidized_model::{DESCR_MODELS, PROFILE_MODELS};
        Self {
            whole: PROFILE_MODELS.iter().map(|(p, _)| *p).collect(),
            descr_profile: DESCR_MODELS.iter().map(|(p, _, _)| *p).collect(),
            word: DESCR_MODELS.iter().map(|(_, w, _)| *w).collect(),
        }
    }
}

/// One configured node with what is needed to hand it to oxidized and to choose its next login.
#[derive(Debug, Clone)]
pub struct BackupTarget {
    pub node_id: Uuid,
    pub address: IpAddr,
    /// What the model is looked up from.
    pub platform: Platform,
    pub config: NodeConfigBackup,
    pub rotation: Rotation,
    /// The node's address no longer matches the one it had when the configuration was saved; the
    /// login is withheld until someone saves it again (migration 0152's `bound_address`).
    pub address_changed: bool,
    /// Yagra saves this node on its own after a fetch finds it unsaved (ADR-222 Inc.11).
    pub auto_save: bool,
    /// The save that shows automatic save works is still to be made (Inc.13).
    pub save_test: Option<SaveTest>,
    /// When a fetch someone asked for began to wait for its turn (Inc.14); `None` when none waits.
    pub fetch_asked_at: Option<DateTime<Utc>>,
}

/// A node waiting for the one save that shows automatic save works on it (ADR-222 Inc.13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveTest {
    /// When Yagra asked for the fetch in front of it; `None` until it has.
    pub sent_at: Option<DateTime<Utc>>,
}

/// What oxidized last reported for a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupStatus {
    /// oxidized's own word: `success`, `no_connection`, `fail`, `timelimit` or `never`.
    pub status: String,
    /// When that fetch ended; `None` while oxidized has never fetched it.
    pub last_end: Option<DateTime<Utc>>,
    /// When Yagra last read it from oxidized.
    pub observed_at: DateTime<Utc>,
}

/// One login attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub node_id: Uuid,
    /// `None` when the login has since been deleted.
    pub credential_id: Option<Uuid>,
    pub outcome: AttemptOutcome,
    /// For a success: whether it stored a new version. `None` for a failure, or when oxidized
    /// could not be asked.
    pub new_version: Option<bool>,
    pub at: DateTime<Utc>,
    /// The protocol it went over; `None` for an attempt recorded before ADR-242.
    pub input: Option<Protocol>,
}

/// What one [`ConfigBackupRepo::switch`] did, each list sorted.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SwitchOutcome {
    /// Switched on or off by this call.
    pub switched: Vec<Uuid>,
    /// Not switched on: no model is picked and the profile names none.
    pub no_model: Vec<Uuid>,
    /// Not switched on, and nothing was written: they have no settings and no input was given.
    pub needs_input: Vec<Uuid>,
}

/// Which nodes the fleet-wide list answers (ADR-224 decision 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewState {
    /// Switched on: the list as it was before ADR-224.
    On,
    /// Switched off, with their settings kept.
    Off,
    /// No settings yet, on a profile that names the model they would be fetched with
    /// (ADR-224 decision 2) — a node whose model a person has to pick is not listed.
    Never,
    /// The three together.
    All,
}

/// One row of the fleet-wide list (`GET /api/v1/config-backups`).
#[derive(Debug, Clone)]
pub struct BackupOverview {
    pub node_id: Uuid,
    pub name: String,
    /// The folder it is filed in; `None` at the top level.
    pub group_id: Option<Uuid>,
    /// The node's settings; `None` when it has none yet.
    pub config: Option<NodeConfigBackup>,
    /// What names its model when no override does.
    pub platform: Platform,
    pub rotation: Rotation,
    pub last: Option<Attempt>,
    pub last_success_at: Option<DateTime<Utc>>,
    /// Yagra saves this node on its own after a fetch finds it unsaved (ADR-222 Inc.11); `false`
    /// for a node with no settings.
    pub auto_save: bool,
    /// The save that shows it works is still to be made (Inc.13).
    pub auto_save_testing: bool,
    /// A fetch someone asked for waits for its turn (Inc.14).
    pub fetch_waiting: bool,
    /// The node's address no longer matches the one its settings were saved for, so its login is
    /// withheld; `false` for a node with no settings.
    pub address_changed: bool,
    /// How logins have failed in the current pass, each distinct way once, in no particular order.
    pub failures: Vec<LoginFailure>,
}

/// One way a login failed at a node ([`AttemptOutcome::is_login_failure`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginFailure {
    pub credential_id: Uuid,
    pub outcome: AttemptOutcome,
    /// The protocol it went over; `None` for an attempt recorded without one.
    pub input: Option<Protocol>,
}

/// Where one node stands before it is switched on with others
/// (`POST /api/v1/config-backups/plan`, ADR-224 decision 11).
#[derive(Debug, Clone)]
pub struct PlanEntry {
    pub node_id: Uuid,
    pub name: String,
    pub enabled: bool,
    /// Whether it has settings, which it keeps when switched on.
    pub configured: bool,
    /// The model a person picked for it.
    pub model_override: Option<String>,
    /// What names its model when no override does.
    pub platform: Platform,
}

/// How long attempts are kept.
pub const ATTEMPT_RETENTION_DAYS: i32 = 30;

/// The first SSH relay port (migration 0157). Ports are even, each followed by its telnet relay.
pub const RELAY_PORT_FIRST: u16 = 20000;
/// The last SSH relay port; its telnet relay is the one after it.
pub const RELAY_PORT_LAST: u16 = 59998;
/// How many ports are drawn for one node before giving up: every draw that lands on a port another
/// node holds costs one, so this is only reached when the range is nearly full.
const RELAY_PORT_DRAWS: usize = 64;

/// A node whose automatic-save test is waiting. The mark means nothing once the node is off.
const SAVE_TEST_WAITING: &str = "(b.enabled AND b.auto_save AND b.auto_save_test_at IS NOT NULL)";

/// A node a fetch was asked for that has not been handed to oxidized yet. The mark means nothing
/// once the node is off.
const FETCH_WAITING: &str = "(b.enabled AND b.fetch_asked_at IS NOT NULL)";

const ROTATION_COLUMNS: &str = "b.credential_id, \
                                COALESCE(b.login_confirmed, false) AS login_confirmed, \
                                b.round_started_at, \
                                b.requested_at, b.next_try_at, b.last_version_oid, b.try_input, \
                                b.limit_lifted_at, \
                                COALESCE(b.seen_down, false) AS seen_down, b.came_back_at";

/// Reads `profile_name` and `sys_descr`.
fn platform_of(r: &sqlx::postgres::PgRow) -> Result<Platform, sqlx::Error> {
    Ok(Platform {
        profile_name: r.try_get("profile_name")?,
        sys_descr: r.try_get("sys_descr")?,
    })
}

fn rotation_of(r: &sqlx::postgres::PgRow) -> Result<Rotation, sqlx::Error> {
    Ok(Rotation {
        credential_id: r.try_get("credential_id")?,
        login_confirmed: r.try_get("login_confirmed")?,
        round_started_at: r.try_get("round_started_at")?,
        requested_at: r.try_get("requested_at")?,
        next_try_at: r.try_get("next_try_at")?,
        last_version_oid: r.try_get("last_version_oid")?,
        try_input: protocol_of(r.try_get("try_input")?),
        limit_lifted_at: r.try_get("limit_lifted_at")?,
        seen_down: r.try_get("seen_down")?,
        came_back_at: r.try_get("came_back_at")?,
    })
}

fn protocol_of(token: Option<String>) -> Option<Protocol> {
    token.as_deref().and_then(Protocol::from_token)
}

fn config_of(r: &sqlx::postgres::PgRow) -> Result<NodeConfigBackup, sqlx::Error> {
    let (input, login_protocols) = reach_of(
        &r.try_get::<String, _>("input")?,
        r.try_get("ssh_only")?,
        r.try_get("telnet_only")?,
    );
    Ok(NodeConfigBackup {
        enabled: r.try_get("enabled")?,
        login_order: r.try_get("login_order")?,
        input,
        login_protocols,
        model_override: r.try_get("model_override")?,
        scan_mode: ScanMode::from_stored(&r.try_get::<String, _>("scan_mode")?),
    })
}

/// Keep the deployment-wide switch an older core reads (`config_save_settings.auto_save`) true
/// while any backed-up node is on (ADR-222 Inc.11 decision 22), so rolling the binary back keeps
/// saving rather than silently stopping.
async fn sync_deployment_auto_save<'e, E>(exec: E) -> anyhow::Result<()>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    sqlx::query(
        "UPDATE config_save_settings SET auto_save = EXISTS \
           (SELECT 1 FROM node_config_backup WHERE enabled AND auto_save), updated_at = now()",
    )
    .execute(exec)
    .await?;
    Ok(())
}

/// A node's distinct login failures, from the three parallel arrays `overview` reads.
fn failures_of(r: &sqlx::postgres::PgRow) -> Result<Vec<LoginFailure>, sqlx::Error> {
    let logins: Vec<Uuid> = r.try_get("f_logins")?;
    let outcomes: Vec<String> = r.try_get("f_outcomes")?;
    let inputs: Vec<Option<String>> = r.try_get("f_inputs")?;
    Ok(logins
        .into_iter()
        .zip(outcomes)
        .zip(inputs)
        .map(|((credential_id, outcome), input)| LoginFailure {
            credential_id,
            outcome: AttemptOutcome::from_stored(&outcome),
            input: protocol_of(input),
        })
        .collect())
}

fn attempt_of(r: &sqlx::postgres::PgRow) -> Result<Attempt, sqlx::Error> {
    Ok(Attempt {
        node_id: r.try_get("node_id")?,
        credential_id: r.try_get("credential_id")?,
        outcome: AttemptOutcome::from_stored(&r.try_get::<String, _>("outcome")?),
        new_version: r.try_get("new_version")?,
        at: r.try_get("at")?,
        input: protocol_of(r.try_get("input")?),
    })
}

/// What moving a node to another address did to its config backup (ADR-281).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AddressMoveBackup {
    /// The backup is not switched on for this node; nothing to carry.
    NotSwitchedOn,
    /// The backup goes on at the new address.
    Carried,
    /// The backup is switched on but its logins are withheld until someone switches it on again:
    /// the caller could not have switched it on, or it was already withheld before the move.
    Withheld,
}

/// PostgreSQL-backed store for the config-backup tables.
pub struct ConfigBackupRepo {
    pool: PgPool,
}

impl ConfigBackupRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// For `config_copy.rs`, which adds the search over the newest configurations.
    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Move a node to another address (ADR-281), and say what that did to its config backup.
    ///
    /// The address is written here rather than in `NodeRepo` because the one decision that makes
    /// this more than an `UPDATE` belongs to this table: whether the lock moves with the address.
    /// `bound_address` is the address the node's logins may be handed to (ADR-210 stage 5); a node
    /// whose address no longer matches it is withheld from oxidized until someone switches the
    /// backup on again.
    ///
    /// With `carry_lock`, a lock that was in step with the old address follows the node to the new
    /// one, so the backup goes on. The caller passes it only for someone who could have switched
    /// the backup on themselves (ADR-281 decision 6). A lock already out of step is never moved:
    /// that node was withheld before this change, and an address change is not a way to release
    /// it. `None` when the node does not exist.
    pub async fn move_node_address(
        &self,
        node: Uuid,
        address: IpAddr,
        carry_lock: bool,
    ) -> anyhow::Result<Option<AddressMoveBackup>> {
        let mut tx = self.pool.begin().await?;
        let old: Option<String> =
            sqlx::query_scalar("SELECT host(address) FROM nodes WHERE id = $1 FOR UPDATE")
                .bind(node)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(old) = old else {
            return Ok(None);
        };
        sqlx::query("UPDATE nodes SET address = $2::inet, updated_at = now() WHERE id = $1")
            .bind(node)
            .bind(address.to_string())
            .execute(&mut *tx)
            .await?;
        let lock: Option<(bool, bool)> = sqlx::query_as(
            "SELECT enabled, bound_address IS NOT DISTINCT FROM $2::inet              FROM node_config_backup WHERE node_id = $1",
        )
        .bind(node)
        .bind(&old)
        .fetch_optional(&mut *tx)
        .await?;
        let outcome = match lock {
            None | Some((false, _)) => AddressMoveBackup::NotSwitchedOn,
            Some((true, false)) => AddressMoveBackup::Withheld,
            Some((true, true)) if !carry_lock => AddressMoveBackup::Withheld,
            Some((true, true)) => {
                sqlx::query(
                    "UPDATE node_config_backup SET bound_address = $2::inet, updated_at = now()                      WHERE node_id = $1",
                )
                .bind(node)
                .bind(address.to_string())
                .execute(&mut *tx)
                .await?;
                AddressMoveBackup::Carried
            }
        };
        tx.commit().await?;
        Ok(Some(outcome))
    }

    /// A node's configuration, or `None` when nobody configured one (the node is not fetched).
    pub async fn get(&self, node: Uuid) -> anyhow::Result<Option<NodeConfigBackup>> {
        Ok(self.get_with_rotation(node).await?.map(|(c, _)| c))
    }

    /// A node's configuration and where it is in trying its logins.
    pub async fn get_with_rotation(
        &self,
        node: Uuid,
    ) -> anyhow::Result<Option<(NodeConfigBackup, Rotation)>> {
        let row = sqlx::query(&format!(
            "SELECT b.enabled, b.login_order, b.input, b.ssh_only, b.telnet_only, b.model_override, b.scan_mode, {ROTATION_COLUMNS} \
             FROM node_config_backup b WHERE b.node_id = $1"
        ))
        .bind(node)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .map(|r| Ok::<_, sqlx::Error>((config_of(&r)?, rotation_of(&r)?)))
            .transpose()?)
    }

    /// Replace a node's configuration, recording the node's current address as the one its logins
    /// may be handed over to. With `restart`, the node starts trying its logins afresh: nothing is
    /// remembered as working and no candidate counts as tried. `false` when the node does not
    /// exist.
    pub async fn put(
        &self,
        node: Uuid,
        cfg: &NodeConfigBackup,
        restart: bool,
    ) -> anyhow::Result<bool> {
        let (input, ssh_only, telnet_only) = cfg.reach().stored();
        let done = sqlx::query(
            "INSERT INTO node_config_backup \
               (node_id, enabled, login_order, input, model_override, bound_address, \
                round_started_at, scan_mode, ssh_only, telnet_only) \
             SELECT id, $2, $3, $4, $5, address, now(), $7, $8, $9 FROM nodes WHERE id = $1 \
             ON CONFLICT (node_id) DO UPDATE SET enabled = EXCLUDED.enabled, \
               auto_save = node_config_backup.auto_save AND EXCLUDED.enabled, \
               fetch_asked_at = CASE WHEN EXCLUDED.enabled \
                                THEN node_config_backup.fetch_asked_at END, \
               login_order = EXCLUDED.login_order, input = EXCLUDED.input, \
               ssh_only = EXCLUDED.ssh_only, telnet_only = EXCLUDED.telnet_only, \
               model_override = EXCLUDED.model_override, scan_mode = EXCLUDED.scan_mode, \
               bound_address = EXCLUDED.bound_address, updated_at = now(), \
               credential_id = CASE WHEN $6 THEN NULL ELSE node_config_backup.credential_id END, \
               login_confirmed = node_config_backup.login_confirmed AND NOT $6, \
               round_started_at = CASE WHEN $6 THEN now() \
                                  ELSE node_config_backup.round_started_at END, \
               requested_at = CASE WHEN $6 THEN NULL ELSE node_config_backup.requested_at END, \
               next_try_at = CASE WHEN $6 THEN NULL ELSE node_config_backup.next_try_at END, \
               try_input = CASE WHEN $6 THEN NULL ELSE node_config_backup.try_input END, \
               limit_lifted_at = CASE WHEN EXCLUDED.enabled AND NOT $6 \
                                 THEN node_config_backup.limit_lifted_at END",
        )
        .bind(node)
        .bind(cfg.enabled)
        .bind(cfg.login_order.as_deref())
        .bind(input)
        .bind(cfg.model_override.as_deref())
        .bind(restart)
        .bind(cfg.scan_mode.as_str())
        .bind(ssh_only)
        .bind(telnet_only)
        .execute(&self.pool)
        .await?;
        if !cfg.enabled {
            sync_deployment_auto_save(&self.pool).await?;
        }
        Ok(done.rows_affected() > 0)
    }

    /// Whether Yagra saves `node` on its own (ADR-222 Inc.11). `false` for a node with no settings.
    pub async fn auto_save_of(&self, node: Uuid) -> anyhow::Result<bool> {
        let on: Option<bool> =
            sqlx::query_scalar("SELECT auto_save FROM node_config_backup WHERE node_id = $1")
                .bind(node)
                .fetch_optional(&self.pool)
                .await?;
        Ok(on.unwrap_or(false))
    }

    /// Switch automatic save on or off for `nodes` (ADR-222 Inc.11). Only a node backed up now is
    /// switched on (decision 15); whether its model can be saved is the caller's to check, and it
    /// hands only those. A node switched on is left waiting for its test (Inc.13 decision 30).
    /// Returns the nodes this call changed, sorted.
    pub async fn set_auto_save(&self, nodes: &[Uuid], on: bool) -> anyhow::Result<Vec<Uuid>> {
        let mut tx = self.pool.begin().await?;
        let mut changed: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE node_config_backup SET auto_save = $2, updated_at = now(), \
               auto_save_test_at = CASE WHEN $2 THEN now() END, auto_save_test_sent_at = NULL \
             WHERE node_id = ANY($1) AND auto_save <> $2 AND (enabled OR NOT $2) \
             RETURNING node_id",
        )
        .bind(nodes)
        .bind(on)
        .fetch_all(&mut *tx)
        .await?;
        sync_deployment_auto_save(&mut *tx).await?;
        tx.commit().await?;
        changed.sort_unstable();
        Ok(changed)
    }

    /// Ask for the test of `nodes` again (ADR-222 Inc.13). Only a node automatic save is on for
    /// takes one, and one already waiting is left as it is. Returns the nodes now waiting because of
    /// this call, sorted.
    pub async fn request_save_test(&self, nodes: &[Uuid]) -> anyhow::Result<Vec<Uuid>> {
        let mut asked: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE node_config_backup SET auto_save_test_at = now(), \
               auto_save_test_sent_at = NULL \
             WHERE node_id = ANY($1) AND enabled AND auto_save AND auto_save_test_at IS NULL \
             RETURNING node_id",
        )
        .bind(nodes)
        .fetch_all(&self.pool)
        .await?;
        asked.sort_unstable();
        Ok(asked)
    }

    /// Whether any node waits for its test: the cheap question the leader asks every tick.
    pub async fn any_save_test(&self) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM node_config_backup b WHERE {SAVE_TEST_WAITING})"
        ))
        .fetch_one(&self.pool)
        .await?)
    }

    /// Whether `node` waits for its test.
    pub async fn save_test_waiting(&self, node: Uuid) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM node_config_backup b \
             WHERE b.node_id = $1 AND {SAVE_TEST_WAITING})"
        ))
        .bind(node)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Note that the fetch in front of `node`'s test was asked for at `at`.
    pub async fn mark_save_test_sent(&self, node: Uuid, at: DateTime<Utc>) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE node_config_backup SET auto_save_test_sent_at = $2 \
             WHERE node_id = $1 AND auto_save_test_at IS NOT NULL",
        )
        .bind(node)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The fetch in front of `node`'s test ended where the save could not be made (a maintenance
    /// window, another save in the way): it waits for another, rather than being given up.
    pub async fn hold_save_test(&self, node: Uuid) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE node_config_backup SET auto_save_test_sent_at = NULL WHERE node_id = $1",
        )
        .bind(node)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The test is no longer waiting: its save was made, or it was given up. `false` when none was
    /// waiting, so of two callers one records the outcome.
    pub async fn end_save_test(&self, node: Uuid) -> anyhow::Result<bool> {
        let done = sqlx::query(
            "UPDATE node_config_backup SET auto_save_test_at = NULL, \
               auto_save_test_sent_at = NULL \
             WHERE node_id = $1 AND auto_save_test_at IS NOT NULL",
        )
        .bind(node)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Leave a fetch of each of `nodes` waiting for its turn (ADR-222 Inc.14). Only a node backed
    /// up now takes one, and one already waiting keeps its place. Returns how many are waiting.
    pub async fn request_fetch(&self, nodes: &[Uuid]) -> anyhow::Result<usize> {
        let done = sqlx::query(
            "UPDATE node_config_backup SET fetch_asked_at = COALESCE(fetch_asked_at, now()) \
             WHERE node_id = ANY($1) AND enabled",
        )
        .bind(nodes)
        .execute(&self.pool)
        .await?;
        Ok(usize::try_from(done.rows_affected()).unwrap_or(usize::MAX))
    }

    /// The same for those of `nodes` the save script last read as unsaved, so that it compares them
    /// again (Inc.14 decision 38). A node with no working login is left to the rotation, and one
    /// automatic save is on for is left out: its fetch may write to the device (decision 39).
    /// Returns the nodes now waiting.
    pub async fn request_unsaved_check(&self, nodes: &[Uuid]) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            "UPDATE node_config_backup b SET fetch_asked_at = COALESCE(b.fetch_asked_at, now()) \
             FROM config_unsaved u \
             WHERE b.node_id = ANY($1) AND u.node_id = b.node_id AND u.since IS NOT NULL \
               AND b.enabled AND b.login_confirmed AND NOT b.auto_save \
             RETURNING b.node_id",
        )
        .bind(nodes)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Send each of `nodes` on past the limits (ADR-240 decision 18): the rotation tries its next
    /// login on its next look, and the fleet-wide cap on one login leaves it alone until its search
    /// ends. Only a node switched on with no working login takes it; one whose working login was
    /// deleted has none.
    pub async fn lift_limit(&self, nodes: &[Uuid]) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE node_config_backup SET limit_lifted_at = now(), next_try_at = NULL \
             WHERE node_id = ANY($1) AND enabled \
               AND NOT (login_confirmed AND credential_id IS NOT NULL)",
        )
        .bind(nodes)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Monitoring sees each of `down` gone, and each of `back` there again as of `at` (ADR-242
    /// decision 12). A node of `back` that was not seen gone is left alone.
    pub async fn note_presence(
        &self,
        down: &[Uuid],
        back: &[Uuid],
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE node_config_backup SET \
               came_back_at = CASE WHEN node_id = ANY($2) THEN $3 ELSE came_back_at END, \
               seen_down = node_id = ANY($1) \
             WHERE (node_id = ANY($1) AND NOT seen_down) OR (node_id = ANY($2) AND seen_down)",
        )
        .bind(down)
        .bind(back)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The search of `node` ended with no login that works: nothing is due, and the limits hold
    /// again.
    pub async fn end_search(&self, node: Uuid) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE node_config_backup SET next_try_at = NULL, limit_lifted_at = NULL \
             WHERE node_id = $1",
        )
        .bind(node)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether any node waits for a fetch: the cheap question the leader asks every tick.
    pub async fn any_fetch_waiting(&self) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM node_config_backup b WHERE {FETCH_WAITING})"
        ))
        .fetch_one(&self.pool)
        .await?)
    }

    /// `nodes` no longer wait: their fetch was handed to oxidized, or cannot be.
    pub async fn end_fetch_wait(&self, nodes: &[Uuid]) -> anyhow::Result<()> {
        sqlx::query("UPDATE node_config_backup SET fetch_asked_at = NULL WHERE node_id = ANY($1)")
            .bind(nodes)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Every node switched on, with its address, profile name and rotation.
    pub async fn targets(&self) -> anyhow::Result<Vec<BackupTarget>> {
        self.targets_where(None).await
    }

    /// One node's target, read on its own: the save script asks about one node after each fetch,
    /// and reading the whole list for that would cost the fleet per fetch (ADR-222).
    pub async fn target(&self, node: Uuid) -> anyhow::Result<Option<BackupTarget>> {
        Ok(self.targets_where(Some(node)).await?.into_iter().next())
    }

    async fn targets_where(&self, node: Option<Uuid>) -> anyhow::Result<Vec<BackupTarget>> {
        let rows = sqlx::query(&format!(
            "SELECT b.node_id, host(n.address) AS address, p.name AS profile_name, \
                    n.sys_descr, b.enabled, b.login_order, b.input, b.ssh_only, b.telnet_only, b.model_override, b.scan_mode, {ROTATION_COLUMNS}, \
                    (b.bound_address IS DISTINCT FROM n.address) AS address_changed, \
                    b.auto_save, {SAVE_TEST_WAITING} AS save_test, b.auto_save_test_sent_at, \
                    b.fetch_asked_at \
             FROM node_config_backup b \
             JOIN nodes n ON n.id = b.node_id \
             LEFT JOIN profiles p ON p.id = n.profile_id \
             WHERE b.enabled AND ($1::uuid IS NULL OR b.node_id = $1) ORDER BY b.node_id"
        ))
        .bind(node)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                let address: String = r.try_get("address")?;
                Ok(BackupTarget {
                    node_id: r.try_get("node_id")?,
                    address: address.parse().map_err(|e| {
                        anyhow::anyhow!("unparseable node address {address:?}: {e}")
                    })?,
                    platform: platform_of(r)?,
                    config: config_of(r)?,
                    rotation: rotation_of(r)?,
                    address_changed: r.try_get("address_changed")?,
                    auto_save: r.try_get("auto_save")?,
                    save_test: if r.try_get("save_test")? {
                        Some(SaveTest {
                            sent_at: r.try_get("auto_save_test_sent_at")?,
                        })
                    } else {
                        None
                    },
                    fetch_asked_at: r.try_get("fetch_asked_at")?,
                })
            })
            .collect()
    }

    /// Whether a node's address has changed since its configuration was saved. `false` for a node
    /// with no configuration.
    pub async fn address_changed(&self, node: Uuid) -> anyhow::Result<bool> {
        let changed: Option<bool> = sqlx::query_scalar(
            "SELECT b.bound_address IS DISTINCT FROM n.address FROM node_config_backup b \
             JOIN nodes n ON n.id = b.node_id WHERE b.node_id = $1",
        )
        .bind(node)
        .fetch_optional(&self.pool)
        .await?;
        Ok(changed.unwrap_or(false))
    }

    /// What a node's model is looked up from. Empty for a node that does not exist.
    pub async fn platform(&self, node: Uuid) -> anyhow::Result<Platform> {
        let row = sqlx::query(
            "SELECT p.name AS profile_name, n.sys_descr FROM nodes n \
             LEFT JOIN profiles p ON p.id = n.profile_id WHERE n.id = $1",
        )
        .bind(node)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some(r) => platform_of(&r)?,
            None => Platform::default(),
        })
    }

    /// What oxidized last reported for a node, if it ever has.
    pub async fn status(&self, node: Uuid) -> anyhow::Result<Option<BackupStatus>> {
        let row = sqlx::query(
            "SELECT status, last_end, observed_at FROM config_backup_status WHERE node_id = $1",
        )
        .bind(node)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok(BackupStatus {
                status: r.try_get("status")?,
                last_end: r.try_get("last_end")?,
                observed_at: r.try_get("observed_at")?,
            })
        })
        .transpose()
    }

    /// Record what oxidized reported, one row per node. A node oxidized does not know (deleted
    /// since, or never configured) is skipped by the join rather than failing the batch.
    pub async fn record_statuses(
        &self,
        rows: &[(Uuid, String, Option<DateTime<Utc>>)],
    ) -> anyhow::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
        let statuses: Vec<String> = rows.iter().map(|r| r.1.clone()).collect();
        let ends: Vec<Option<DateTime<Utc>>> = rows.iter().map(|r| r.2).collect();
        sqlx::query(
            "INSERT INTO config_backup_status (node_id, status, last_end, observed_at) \
             SELECT u.id, u.status, u.last_end, now() \
             FROM unnest($1::uuid[], $2::text[], $3::timestamptz[]) AS u(id, status, last_end) \
             JOIN nodes n ON n.id = u.id \
             ON CONFLICT (node_id) DO UPDATE SET status = EXCLUDED.status, \
               last_end = EXCLUDED.last_end, observed_at = now()",
        )
        .bind(&ids)
        .bind(&statuses)
        .bind(&ends)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Hand `credential` to oxidized for `node` and remember that a fetch was asked for at `at` —
    /// unless a fetch asked for after `outstanding_after` is still out, in which case nothing
    /// changes and this answers `false`. The check and the write are one statement, so two callers
    /// (the leader's loop and a person's "fetch now") cannot both start a login at one device.
    pub async fn dispatch(
        &self,
        node: Uuid,
        credential: Uuid,
        protocol: Protocol,
        at: DateTime<Utc>,
        outstanding_after: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let done = sqlx::query(
            "UPDATE node_config_backup SET credential_id = $2, requested_at = $3, \
               next_try_at = NULL, try_input = $5, \
               login_confirmed = login_confirmed AND credential_id IS NOT DISTINCT FROM $2 \
             WHERE node_id = $1 AND (requested_at IS NULL OR requested_at <= $4)",
        )
        .bind(node)
        .bind(credential)
        .bind(at)
        .bind(outstanding_after)
        .bind(protocol.as_str())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Whether any fetch asked for after `after` is still unanswered, at any node.
    pub async fn any_outstanding(&self, after: DateTime<Utc>) -> anyhow::Result<bool> {
        let out: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM node_config_backup WHERE requested_at > $1)",
        )
        .bind(after)
        .fetch_one(&self.pool)
        .await?;
        Ok(out)
    }

    /// Every fetch asked for after `after` and not yet answered, as an attempt with the login it
    /// was handed. The limits count these as if they will fail: until oxidized reports, a login
    /// sent to a device may be the one that locks it.
    pub async fn outstanding(&self, after: DateTime<Utc>) -> anyhow::Result<Vec<Attempt>> {
        let rows = sqlx::query(
            "SELECT node_id, credential_id, requested_at, try_input FROM node_config_backup \
             WHERE requested_at > $1 AND credential_id IS NOT NULL",
        )
        .bind(after)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(Attempt {
                    node_id: r.try_get("node_id")?,
                    credential_id: r.try_get("credential_id")?,
                    outcome: AttemptOutcome::Lost,
                    new_version: None,
                    at: r.try_get("requested_at")?,
                    input: protocol_of(r.try_get("try_input")?),
                })
            })
            .collect()
    }

    /// Forget a fetch that oxidized was never actually asked for (it did not answer the request),
    /// so it is not later counted as a lost login.
    pub async fn clear_request(&self, node: Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE node_config_backup SET requested_at = NULL WHERE node_id = $1")
            .bind(node)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Note when the limits next allow a try, for the screen. `None` clears it.
    pub async fn set_next_try(&self, node: Uuid, at: Option<DateTime<Utc>>) -> anyhow::Result<()> {
        sqlx::query("UPDATE node_config_backup SET next_try_at = $2 WHERE node_id = $1")
            .bind(node)
            .bind(at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Forget the login that works and start trying the node's logins from the top of its order
    /// (ADR-210 stage 5 decision 55). Sends nothing to the device: the rotation tries again, within
    /// the limits. `false` when the node has no configuration.
    pub async fn forget_login(&self, node: Uuid) -> anyhow::Result<bool> {
        let done = sqlx::query(
            "UPDATE node_config_backup SET credential_id = NULL, login_confirmed = false, \
               round_started_at = now(), requested_at = NULL, next_try_at = NULL, \
               try_input = NULL, limit_lifted_at = NULL, updated_at = now() WHERE node_id = $1",
        )
        .bind(node)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Start a new pass through the candidates now: none counts as tried, and nothing is pending.
    /// What is remembered as working stays remembered. "Try now" was for the pass that ended, so the
    /// shared limit holds the new one (ADR-240 decision 18).
    pub async fn restart_round(&self, node: Uuid) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE node_config_backup SET round_started_at = now(), requested_at = NULL, \
               next_try_at = NULL, limit_lifted_at = NULL, \
               try_input = CASE WHEN login_confirmed THEN try_input END WHERE node_id = $1",
        )
        .bind(node)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Start a new pass for every node with no working login — a CLI login was changed, so one
    /// that failed may work now. The shared limit holds each new pass, "Try now" or not.
    pub async fn restart_unconfirmed_rounds(&self) -> anyhow::Result<u64> {
        let done = sqlx::query(
            "UPDATE node_config_backup SET round_started_at = now(), next_try_at = NULL, \
               try_input = NULL, limit_lifted_at = NULL WHERE NOT login_confirmed",
        )
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// Record how an attempt with the node's current login ended, and move the rotation on.
    ///
    /// A success remembers the login as working and, when `oid` is given, records it as the newest
    /// version — `new_version` says whether it differed from the last one seen. A refused login
    /// forgets a working one and starts a new pass from this failure, so the next candidate is
    /// tried rather than the same one again; a lost fetch does not. Returns the attempt as recorded, or `None` when the
    /// node has no configuration.
    pub async fn record_result(
        &self,
        node: Uuid,
        outcome: AttemptOutcome,
        oid: Option<&str>,
    ) -> anyhow::Result<Option<Attempt>> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT credential_id, login_confirmed, last_version_oid, requested_at, try_input \
             FROM node_config_backup WHERE node_id = $1 FOR UPDATE",
        )
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let confirmed: bool = row.try_get("login_confirmed")?;
        let requested: Option<DateTime<Utc>> = row.try_get("requested_at")?;
        // A result nobody is waiting for — a fetch reported after it was counted lost, while the
        // node is still looking for a login — cannot be tied to the login now on the row, which may
        // have moved on since. It is recorded, so the device's limit counts it, against no login,
        // and it moves nothing.
        let unrequested = !confirmed && requested.is_none() && outcome != AttemptOutcome::Lost;
        let credential: Option<Uuid> = if unrequested {
            None
        } else {
            row.try_get("credential_id")?
        };
        let previous: Option<String> = row.try_get("last_version_oid")?;
        // The protocol the row holds is the one the fetch out went over; a result nobody is waiting
        // for cannot be tied to it any more than to the login, so it is recorded with neither.
        let input = if unrequested {
            None
        } else {
            protocol_of(row.try_get("try_input")?)
        };
        let new_version = match (outcome, oid) {
            (AttemptOutcome::Success, Some(oid)) => Some(previous.as_deref() != Some(oid)),
            _ => None,
        };
        let at: DateTime<Utc> = sqlx::query_scalar(
            "INSERT INTO config_backup_attempts \
               (node_id, credential_id, outcome, new_version, input) \
             VALUES ($1, $2, $3, $4, $5) RETURNING at",
        )
        .bind(node)
        .bind(credential)
        .bind(outcome.as_str())
        .bind(new_version)
        .bind(input.map(Protocol::as_str))
        .fetch_one(&mut *tx)
        .await?;
        if unrequested {
            // Nothing to move.
        } else if outcome == AttemptOutcome::Success {
            sqlx::query(
                "UPDATE node_config_backup SET login_confirmed = credential_id IS NOT NULL, \
                   requested_at = NULL, next_try_at = NULL, limit_lifted_at = NULL, \
                   last_version_oid = COALESCE($2, last_version_oid) WHERE node_id = $1",
            )
            .bind(node)
            .bind(oid)
            .execute(&mut *tx)
            .await?;
        } else if outcome.is_login_failure() && outcome != AttemptOutcome::Lost && confirmed {
            // A working login is forgotten only when the device answered and refused it (ADR-210
            // decision 20). A fetch nobody heard back from — a restart, a failover, a hook that
            // could not post — still counts against the limits, but says nothing about the login.
            sqlx::query(
                "UPDATE node_config_backup SET login_confirmed = false, round_started_at = $2, \
                   requested_at = NULL, try_input = NULL WHERE node_id = $1",
            )
            .bind(node)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query("UPDATE node_config_backup SET requested_at = NULL WHERE node_id = $1")
                .bind(node)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(Some(Attempt {
            node_id: node,
            credential_id: credential,
            outcome,
            new_version,
            at,
            input,
        }))
    }

    /// Every attempt since `since`, across the fleet, oldest first — what the limits count.
    pub async fn attempts_since(&self, since: DateTime<Utc>) -> anyhow::Result<Vec<Attempt>> {
        let rows = sqlx::query(
            "SELECT node_id, credential_id, outcome, new_version, at, input \
             FROM config_backup_attempts \
             WHERE at >= $1 ORDER BY at, id",
        )
        .bind(since)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(attempt_of).collect::<Result<_, _>>()?)
    }

    /// A node's newest attempts, newest first.
    pub async fn attempts_of(&self, node: Uuid, limit: i64) -> anyhow::Result<Vec<Attempt>> {
        let rows = sqlx::query(
            "SELECT node_id, credential_id, outcome, new_version, at, input \
             FROM config_backup_attempts \
             WHERE node_id = $1 ORDER BY at DESC, id DESC LIMIT $2",
        )
        .bind(node)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(attempt_of).collect::<Result<_, _>>()?)
    }

    /// One page of a node's attempts, newest first, each with the id that continues from it
    /// (ADR-242 decision 10). `before` is the last row of the page before.
    pub async fn attempts_page(
        &self,
        node: Uuid,
        before: Option<(DateTime<Utc>, i64)>,
        limit: i64,
    ) -> anyhow::Result<Vec<(i64, Attempt)>> {
        let (at, id) = before.unzip();
        let rows = sqlx::query(
            "SELECT id, node_id, credential_id, outcome, new_version, at, input \
             FROM config_backup_attempts \
             WHERE node_id = $1 AND ($2::timestamptz IS NULL OR (at, id) < ($2, $3::bigint)) \
             ORDER BY at DESC, id DESC LIMIT $4",
        )
        .bind(node)
        .bind(at)
        .bind(id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| Ok((r.try_get("id")?, attempt_of(r)?)))
            .collect::<Result<_, sqlx::Error>>()?)
    }

    /// How each login's newest try on `node` ended in its current pass, one per login and protocol
    /// tried (ADR-242 decision 10). A try recorded without a protocol counts for the one a pass
    /// starts on, as the rotation counts it.
    ///
    /// A try the device did not answer is passed over when the login had already failed over that
    /// protocol: it says nothing about the login.
    pub async fn login_results(&self, node: Uuid) -> anyhow::Result<Vec<Attempt>> {
        let not_failures: Vec<&str> = AttemptOutcome::ALL
            .iter()
            .filter(|o| !o.is_login_failure())
            .map(|o| o.as_str())
            .collect();
        let rows = sqlx::query(
            "SELECT DISTINCT ON (a.credential_id, p.input) \
                    a.node_id, a.credential_id, a.outcome, a.new_version, a.at, p.input \
             FROM config_backup_attempts a \
             JOIN node_config_backup b ON b.node_id = a.node_id \
             CROSS JOIN LATERAL (SELECT \
                 CASE WHEN b.input = 'telnet' THEN 'telnet' ELSE 'ssh' END AS first) f \
             CROSS JOIN LATERAL (SELECT COALESCE(a.input, f.first) AS input) p \
             WHERE a.node_id = $1 AND a.credential_id IS NOT NULL \
               AND (b.round_started_at IS NULL OR a.at >= b.round_started_at) \
               AND (a.outcome <> $2 OR COALESCE(( \
                     SELECT e.outcome = ANY($3) FROM config_backup_attempts e \
                     WHERE e.node_id = a.node_id AND e.credential_id = a.credential_id \
                       AND COALESCE(e.input, f.first) = p.input \
                       AND (b.round_started_at IS NULL OR e.at >= b.round_started_at) \
                       AND (e.at, e.id) < (a.at, a.id) \
                       AND e.outcome <> ALL($4) \
                     ORDER BY e.at DESC, e.id DESC LIMIT 1), true)) \
             ORDER BY a.credential_id, p.input, a.at DESC, a.id DESC",
        )
        .bind(node)
        .bind(AttemptOutcome::Unreachable.as_str())
        .bind(not_failures)
        .bind(vec![
            AttemptOutcome::Unreachable.as_str(),
            AttemptOutcome::Cancelled.as_str(),
        ])
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(attempt_of).collect::<Result<_, _>>()?)
    }

    /// Every node in `state` that `groups` lets the caller see (`None`: every one), with its
    /// settings, its rotation, its newest attempt and its newest success.
    pub async fn overview(
        &self,
        groups: Option<&[Uuid]>,
        state: OverviewState,
    ) -> anyhow::Result<Vec<BackupOverview>> {
        use OverviewState::{All, Never, Off, On};
        // A node with no settings is listed only when it has a model.
        let tables = ModelTables::new();
        // Named by what is not a failure, so a token a newer core wrote counts as one, as
        // `AttemptOutcome::is_login_failure` has it.
        let not_failures: Vec<&str> = AttemptOutcome::ALL
            .iter()
            .filter(|o| !o.is_login_failure())
            .map(|o| o.as_str())
            .collect();
        // A node with no settings has no rotation, so its columns read as a fresh one's.
        let rows = sqlx::query(&format!(
            "SELECT n.id AS node_id, n.name, n.group_id, p.name AS profile_name, n.sys_descr, \
                    (b.node_id IS NOT NULL) AS configured, \
                    COALESCE(b.enabled, false) AS enabled, b.login_order, \
                    COALESCE(b.input, 'ssh_then_telnet') AS input, b.model_override, \
                    COALESCE(b.ssh_only, '{{}}') AS ssh_only, \
                    COALESCE(b.telnet_only, '{{}}') AS telnet_only, \
                    COALESCE(b.scan_mode, 'normal') AS scan_mode, \
                    {ROTATION_COLUMNS}, \
                    a.credential_id AS a_credential_id, a.outcome AS a_outcome, \
                    a.new_version AS a_new_version, a.at AS a_at, a.input AS a_input, \
                    s.at AS last_success_at, COALESCE(b.auto_save, false) AS auto_save, \
                    COALESCE({SAVE_TEST_WAITING}, false) AS auto_save_testing, \
                    COALESCE({FETCH_WAITING}, false) AS fetch_waiting, \
                    (b.node_id IS NOT NULL AND b.bound_address IS DISTINCT FROM n.address) \
                      AS address_changed, \
                    COALESCE(f.logins, '{{}}') AS f_logins, \
                    COALESCE(f.outcomes, '{{}}') AS f_outcomes, \
                    COALESCE(f.inputs, '{{}}') AS f_inputs \
             FROM nodes n \
             LEFT JOIN node_config_backup b ON b.node_id = n.id \
             LEFT JOIN profiles p ON p.id = n.profile_id \
             LEFT JOIN LATERAL (SELECT credential_id, outcome, new_version, at, input \
                                FROM config_backup_attempts WHERE node_id = n.id \
                                ORDER BY at DESC, id DESC LIMIT 1) a ON true \
             LEFT JOIN LATERAL (SELECT at FROM config_backup_attempts \
                                WHERE node_id = n.id AND outcome = 'success' \
                                ORDER BY at DESC, id DESC LIMIT 1) s ON true \
             LEFT JOIN LATERAL (SELECT array_agg(d.credential_id) AS logins, \
                                       array_agg(d.outcome) AS outcomes, \
                                       array_agg(d.input) AS inputs \
                                FROM (SELECT DISTINCT t.credential_id, t.outcome, t.input \
                                      FROM config_backup_attempts t \
                                      WHERE t.node_id = b.node_id \
                                        AND t.credential_id IS NOT NULL \
                                        AND t.outcome <> ALL($8) \
                                        AND (b.round_started_at IS NULL \
                                             OR t.at >= b.round_started_at)) d) f ON true \
             WHERE {} AND (($2 AND b.enabled) \
                           OR ($3 AND b.node_id IS NOT NULL AND NOT b.enabled) \
                           OR ($4 AND b.node_id IS NULL AND {})) \
             ORDER BY n.name, n.id",
            crate::repo::scope_predicate(1, "n.group_id"),
            has_model_sql(5),
        ))
        .bind(groups)
        .bind(matches!(state, On | All))
        .bind(matches!(state, Off | All))
        .bind(matches!(state, Never | All))
        .bind(&tables.whole)
        .bind(&tables.descr_profile)
        .bind(&tables.word)
        .bind(&not_failures)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                let node_id: Uuid = r.try_get("node_id")?;
                let configured: bool = r.try_get("configured")?;
                let at: Option<DateTime<Utc>> = r.try_get("a_at")?;
                let last = match at {
                    Some(at) => Some(Attempt {
                        node_id,
                        credential_id: r.try_get("a_credential_id")?,
                        outcome: AttemptOutcome::from_stored(&r.try_get::<String, _>("a_outcome")?),
                        new_version: r.try_get("a_new_version")?,
                        at,
                        input: protocol_of(r.try_get("a_input")?),
                    }),
                    None => None,
                };
                Ok(BackupOverview {
                    node_id,
                    name: r.try_get("name")?,
                    group_id: r.try_get("group_id")?,
                    config: if configured {
                        Some(config_of(r)?)
                    } else {
                        None
                    },
                    platform: platform_of(r)?,
                    rotation: rotation_of(r)?,
                    last,
                    last_success_at: r.try_get("last_success_at")?,
                    auto_save: r.try_get("auto_save")?,
                    auto_save_testing: r.try_get("auto_save_testing")?,
                    fetch_waiting: r.try_get("fetch_waiting")?,
                    address_changed: r.try_get("address_changed")?,
                    failures: failures_of(r)?,
                })
            })
            .collect()
    }

    /// Where each of `nodes` that `groups` lets the caller see stands, by name — nodes no model is
    /// known for included, which [`Self::overview`] leaves out (ADR-224 decision 11).
    pub async fn plan(
        &self,
        nodes: &[Uuid],
        groups: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<PlanEntry>> {
        let rows = sqlx::query(&format!(
            "SELECT n.id AS node_id, n.name, p.name AS profile_name, n.sys_descr, \
                    (b.node_id IS NOT NULL) AS configured, \
                    COALESCE(b.enabled, false) AS enabled, b.model_override \
             FROM nodes n \
             LEFT JOIN node_config_backup b ON b.node_id = n.id \
             LEFT JOIN profiles p ON p.id = n.profile_id \
             WHERE n.id = ANY($1) AND {} \
             ORDER BY n.name, n.id",
            crate::repo::scope_predicate(2, "n.group_id"),
        ))
        .bind(nodes)
        .bind(groups)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(PlanEntry {
                    node_id: r.try_get("node_id")?,
                    name: r.try_get("name")?,
                    enabled: r.try_get("enabled")?,
                    configured: r.try_get("configured")?,
                    model_override: r.try_get("model_override")?,
                    platform: platform_of(r)?,
                })
            })
            .collect()
    }

    /// Switch many nodes on or off at once, in one transaction (ADR-224 decision 4). Only nodes
    /// `groups` lets the caller see are touched. A node with settings keeps them and changes only
    /// whether it is fetched; switching one on keeps a login that worked and otherwise starts its
    /// logins afresh, as a PUT does (decision 8). A node with
    /// none is given `fresh` and the normal pace — and when `fresh` is `None` and such a node is
    /// named, nothing is written and the outcome lists them in `needs_input`. A node whose model is not known is
    /// never switched on, unless `models` names one for it (decision 12); for a node whose model is
    /// known, `models` changes nothing. `fresh` and `models` are the caller's to check: this
    /// writes what it is handed.
    pub async fn switch(
        &self,
        nodes: &[Uuid],
        groups: Option<&[Uuid]>,
        enabled: bool,
        settings: Option<FreshSettings<'_>>,
        models: &HashMap<Uuid, String>,
    ) -> anyhow::Result<SwitchOutcome> {
        let scope = crate::repo::scope_predicate(2, "n.group_id");
        let mut tx = self.pool.begin().await?;
        let mut out = SwitchOutcome::default();
        if !enabled {
            out.switched = sqlx::query_scalar(&format!(
                "UPDATE node_config_backup b SET enabled = false, auto_save = false, \
                   fetch_asked_at = NULL, limit_lifted_at = NULL, \
                   updated_at = now() \
                 FROM nodes n WHERE b.node_id = n.id AND n.id = ANY($1) AND {scope} AND b.enabled \
                 RETURNING b.node_id"
            ))
            .bind(nodes)
            .bind(groups)
            .fetch_all(&mut *tx)
            .await?;
            sync_deployment_auto_save(&mut *tx).await?;
            tx.commit().await?;
            return Ok(out);
        }
        let tables = ModelTables::new();
        let has_model = has_model_sql(3);
        out.no_model = sqlx::query_scalar(&format!(
            "SELECT n.id FROM nodes n \
             LEFT JOIN node_config_backup b ON b.node_id = n.id \
             LEFT JOIN profiles p ON p.id = n.profile_id \
             WHERE n.id = ANY($1) AND {scope} AND NOT COALESCE(b.enabled, false) \
               AND b.model_override IS NULL AND NOT {has_model} \
             ORDER BY n.id"
        ))
        .bind(nodes)
        .bind(groups)
        .bind(&tables.whole)
        .bind(&tables.descr_profile)
        .bind(&tables.word)
        .fetch_all(&mut *tx)
        .await?;
        // The ones a model was picked for. A node with settings takes it into them here, so the
        // update below finds it modelled; one with none joins the nodes to add.
        let picked: Vec<Uuid> = out
            .no_model
            .iter()
            .copied()
            .filter(|id| models.contains_key(id))
            .collect();
        out.no_model.retain(|id| !models.contains_key(id));
        let picked_models: Vec<&str> = picked.iter().map(|id| models[id].as_str()).collect();
        let had_settings: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE node_config_backup b SET model_override = m.model, updated_at = now() \
             FROM unnest($1::uuid[], $2::text[]) AS m(id, model) \
             WHERE b.node_id = m.id RETURNING b.node_id",
        )
        .bind(&picked)
        .bind(&picked_models)
        .fetch_all(&mut *tx)
        .await?;
        let mut fresh: Vec<Uuid> = sqlx::query_scalar(&format!(
            "SELECT n.id FROM nodes n JOIN profiles p ON p.id = n.profile_id \
             WHERE n.id = ANY($1) AND {scope} AND {has_model} \
               AND NOT EXISTS (SELECT 1 FROM node_config_backup b WHERE b.node_id = n.id) \
             ORDER BY n.id"
        ))
        .bind(nodes)
        .bind(groups)
        .bind(&tables.whole)
        .bind(&tables.descr_profile)
        .bind(&tables.word)
        .fetch_all(&mut *tx)
        .await?;
        fresh.extend(picked.iter().filter(|id| !had_settings.contains(id)));
        fresh.sort_unstable();
        if fresh.is_empty() {
            return self
                .switch_on_configured(tx, nodes, groups, &tables, out)
                .await;
        }
        let Some(settings) = settings else {
            // Dropping the transaction writes nothing.
            out.needs_input = fresh;
            return Ok(out);
        };
        let (input, ssh_only, telnet_only) = settings.reach.stored();
        let mut added: Vec<Uuid> = sqlx::query_scalar(
            "INSERT INTO node_config_backup \
               (node_id, enabled, login_order, input, model_override, bound_address, \
                round_started_at, scan_mode, ssh_only, telnet_only) \
             SELECT n.id, true, $4, $2, m.model, n.address, now(), $3, $7, $8 \
             FROM nodes n \
             LEFT JOIN unnest($5::uuid[], $6::text[]) AS m(id, model) ON m.id = n.id \
             WHERE n.id = ANY($1) \
             ON CONFLICT (node_id) DO NOTHING RETURNING node_id",
        )
        .bind(&fresh)
        .bind(input)
        .bind(ScanMode::Normal.as_str())
        .bind(settings.login_order)
        .bind(&picked)
        .bind(&picked_models)
        .bind(ssh_only)
        .bind(telnet_only)
        .fetch_all(&mut *tx)
        .await?;
        let mut out = self
            .switch_on_configured(tx, nodes, groups, &tables, out)
            .await?;
        out.switched.append(&mut added);
        out.switched.sort_unstable();
        Ok(out)
    }

    /// The half of [`Self::switch`] that turns on nodes which already have settings, then commits.
    async fn switch_on_configured(
        &self,
        mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
        nodes: &[Uuid],
        groups: Option<&[Uuid]>,
        tables: &ModelTables,
        mut out: SwitchOutcome,
    ) -> anyhow::Result<SwitchOutcome> {
        // A node with a login that worked keeps it (ADR-224 decision 8); one without starts its
        // pass again — the columns a PUT that switches a node on resets (`put` with `restart`).
        out.switched = sqlx::query_scalar(&format!(
            "UPDATE node_config_backup b SET enabled = true, updated_at = now(), \
               bound_address = n.address, \
               credential_id = CASE WHEN b.login_confirmed THEN b.credential_id END, \
               round_started_at = CASE WHEN b.login_confirmed THEN b.round_started_at \
                                  ELSE now() END, \
               requested_at = CASE WHEN b.login_confirmed THEN b.requested_at END, \
               next_try_at = CASE WHEN b.login_confirmed THEN b.next_try_at END \
             FROM nodes n LEFT JOIN profiles p ON p.id = n.profile_id \
             WHERE b.node_id = n.id AND n.id = ANY($1) AND {} AND NOT b.enabled \
               AND (b.model_override IS NOT NULL OR {}) \
             RETURNING b.node_id",
            crate::repo::scope_predicate(2, "n.group_id"),
            has_model_sql(3),
        ))
        .bind(nodes)
        .bind(groups)
        .bind(&tables.whole)
        .bind(&tables.descr_profile)
        .bind(&tables.word)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Remember the name of every node that has a backup configuration (ADR-210 stage 4 decision 39),
    /// so its configuration can still be filed under that name after the node is deleted. Called
    /// when oxidized reads its node list, every few minutes. A row is never deleted with its node.
    pub async fn remember_names(&self) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO config_backup_names (node_id, name, seen_at) \
             SELECT b.node_id, n.name, now() FROM node_config_backup b \
             JOIN nodes n ON n.id = b.node_id \
             ON CONFLICT (node_id) DO UPDATE SET name = EXCLUDED.name, seen_at = EXCLUDED.seen_at",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every node a configuration may be filed under: each remembered one, with its current name
    /// while it exists and its last known name once it does not.
    pub async fn export_names(&self) -> anyhow::Result<Vec<crate::config_remote::NameEntry>> {
        let rows = sqlx::query(
            "SELECT c.node_id, COALESCE(n.name, c.name) AS name, (n.id IS NOT NULL) AS registered \
             FROM config_backup_names c LEFT JOIN nodes n ON n.id = c.node_id \
             ORDER BY c.node_id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(crate::config_remote::NameEntry {
                    node_id: r.try_get("node_id")?,
                    name: r.try_get("name")?,
                    registered: r.try_get("registered")?,
                })
            })
            .collect()
    }

    /// The SSH relay port of each of `nodes`, assigning one to a node that has none yet (ADR-210
    /// stage 5 decision 44). The telnet relay is the port after it. A node that no longer exists is
    /// left out of the answer. A port stays with its node for as long as the node exists, so a node
    /// list oxidized still holds can never point one device's login at another device.
    pub async fn relay_ports(&self, nodes: &[Uuid]) -> anyhow::Result<HashMap<Uuid, u16>> {
        let mut ports = self.read_relay_ports(nodes).await?;
        for node in nodes {
            if ports.contains_key(node) {
                continue;
            }
            // The sequence cycles, so a draw can land on a port another node still holds; the
            // unique constraint refuses it and the next draw is taken.
            for _ in 0..RELAY_PORT_DRAWS {
                let done = sqlx::query(
                    "INSERT INTO config_backup_relay_ports (node_id, port) \
                     SELECT id, $2 + 2 * nextval('config_backup_relay_port_seq')::int \
                     FROM nodes WHERE id = $1 ON CONFLICT DO NOTHING",
                )
                .bind(node)
                .bind(i32::from(RELAY_PORT_FIRST))
                .execute(&self.pool)
                .await?;
                if done.rows_affected() > 0 {
                    break;
                }
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM config_backup_relay_ports WHERE node_id = $1) \
                     OR NOT EXISTS (SELECT 1 FROM nodes WHERE id = $1)",
                )
                .bind(node)
                .fetch_one(&self.pool)
                .await?;
                if exists {
                    break;
                }
            }
        }
        ports.extend(self.read_relay_ports(nodes).await?);
        Ok(ports)
    }

    async fn read_relay_ports(&self, nodes: &[Uuid]) -> anyhow::Result<HashMap<Uuid, u16>> {
        let rows: Vec<(Uuid, i32)> = sqlx::query_as(
            "SELECT node_id, port FROM config_backup_relay_ports WHERE node_id = ANY($1)",
        )
        .bind(nodes)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(node, port)| {
                u16::try_from(port)
                    .map(|p| (node, p))
                    .map_err(|_| anyhow::anyhow!("relay port {port} out of range"))
            })
            .collect()
    }

    /// Delete attempts older than [`ATTEMPT_RETENTION_DAYS`], except how each login last ended
    /// over each protocol in the search that found a node's working one: the Config tab still says it.
    pub async fn prune_attempts(&self) -> anyhow::Result<u64> {
        let done = sqlx::query(
            "DELETE FROM config_backup_attempts a \
             WHERE a.at < now() - make_interval(days => $1) \
               AND NOT (a.credential_id IS NOT NULL \
                 AND EXISTS (SELECT 1 FROM node_config_backup b \
                             WHERE b.node_id = a.node_id AND b.login_confirmed \
                               AND (b.round_started_at IS NULL OR a.at >= b.round_started_at)) \
                 AND NOT EXISTS (SELECT 1 FROM config_backup_attempts later \
                                 WHERE later.node_id = a.node_id \
                                   AND later.credential_id = a.credential_id \
                                   AND later.input IS NOT DISTINCT FROM a.input \
                                   AND (later.at, later.id) > (a.at, a.id)))",
        )
        .bind(ATTEMPT_RETENTION_DAYS)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected())
    }

    /// When config backups are fetched and where the latest run stands (stage 6). The row is
    /// inserted by migration 0159; a deployment that lost it reads the defaults.
    pub async fn schedule(&self) -> anyhow::Result<BackupSchedule> {
        let row = sqlx::query(
            "SELECT at_hour, at_minute, time_zone, concurrency, run_started_at, run_finished_at, \
                    updated_at \
             FROM config_backup_schedule",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else {
            return Ok(BackupSchedule::default());
        };
        Ok(BackupSchedule {
            at_hour: small(&r, "at_hour")?,
            at_minute: small(&r, "at_minute")?,
            time_zone: crate::wall_clock::zone_or_utc(
                r.try_get::<Option<String>, _>("time_zone")?.as_deref(),
            ),
            concurrency: small(&r, "concurrency")?,
            run_started_at: r.try_get("run_started_at")?,
            run_finished_at: r.try_get("run_finished_at")?,
            updated_at: r.try_get("updated_at")?,
        })
    }

    /// Change the start time, its zone and how many nodes are fetched at once. Moves `updated_at`,
    /// so the new time takes effect the next time it comes round; a run already going is left to
    /// finish. The bounds are the table's CHECKs; the caller validates first so a person gets a
    /// 400. `time_zone` `None` stores NULL, which reads back as UTC (ADR-221).
    pub async fn set_schedule(
        &self,
        at_hour: u8,
        at_minute: u8,
        time_zone: Option<crate::wall_clock::Tz>,
        concurrency: u8,
    ) -> anyhow::Result<BackupSchedule> {
        sqlx::query(
            "INSERT INTO config_backup_schedule \
               (id, at_hour, at_minute, concurrency, time_zone, updated_at) \
             VALUES (TRUE, $1, $2, $3, $4, now()) \
             ON CONFLICT (id) DO UPDATE SET at_hour = EXCLUDED.at_hour, \
               at_minute = EXCLUDED.at_minute, concurrency = EXCLUDED.concurrency, \
               time_zone = EXCLUDED.time_zone, updated_at = now()",
        )
        .bind(i16::from(at_hour))
        .bind(i16::from(at_minute))
        .bind(i16::from(concurrency))
        .bind(time_zone.as_ref().map(crate::wall_clock::zone_name))
        .execute(&self.pool)
        .await?;
        self.schedule().await
    }

    /// Start a run at `at`, unless the latest run is not the one `previous` names — another core
    /// got there first. One statement, so two cores cannot both start one.
    pub async fn start_run(
        &self,
        at: DateTime<Utc>,
        previous: Option<DateTime<Utc>>,
    ) -> anyhow::Result<bool> {
        let done = sqlx::query(
            "UPDATE config_backup_schedule SET run_started_at = $1, run_finished_at = NULL \
             WHERE run_started_at IS NOT DISTINCT FROM $2",
        )
        .bind(at)
        .bind(previous)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Mark the run that started at `started` finished at `at`.
    pub async fn finish_run(
        &self,
        started: DateTime<Utc>,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE config_backup_schedule SET run_finished_at = $2 \
             WHERE run_started_at = $1 AND run_finished_at IS NULL",
        )
        .bind(started)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The nodes whose only attempt since `started` found the device silent, no later than `before`:
    /// the ones a daily run asks a second time (ADR-210 decision 102). A node still looking for its
    /// login is not among them: the search retries it, and a run never fetches it.
    pub async fn silent_once(
        &self,
        started: DateTime<Utc>,
        before: DateTime<Utc>,
    ) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            "SELECT b.node_id FROM node_config_backup b \
             JOIN LATERAL (SELECT count(*) AS tries, bool_and(outcome = $3) AS silent, \
                                  max(at) AS last \
                           FROM config_backup_attempts \
                           WHERE node_id = b.node_id AND at >= $1) a ON true \
             WHERE b.enabled AND b.login_confirmed AND a.tries = 1 AND a.silent AND a.last <= $2 \
             ORDER BY a.last, b.node_id",
        )
        .bind(started)
        .bind(before)
        .bind(AttemptOutcome::Unreachable.as_str())
        .fetch_all(&self.pool)
        .await?)
    }

    /// Every node switched on, with when its newest attempt and its newest success were — what a
    /// run reads to know which nodes it has done and which to fetch first.
    pub async fn schedule_nodes(&self) -> anyhow::Result<Vec<ScheduleNode>> {
        let rows = sqlx::query(
            "SELECT b.node_id, a.at AS last_attempt_at, s.at AS last_success_at \
             FROM node_config_backup b \
             LEFT JOIN LATERAL (SELECT at FROM config_backup_attempts WHERE node_id = b.node_id \
                                ORDER BY at DESC, id DESC LIMIT 1) a ON true \
             LEFT JOIN LATERAL (SELECT at FROM config_backup_attempts \
                                WHERE node_id = b.node_id AND outcome = 'success' \
                                ORDER BY at DESC, id DESC LIMIT 1) s ON true \
             WHERE b.enabled",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(ScheduleNode {
                    node_id: r.try_get("node_id")?,
                    last_attempt_at: r.try_get("last_attempt_at")?,
                    last_success_at: r.try_get("last_success_at")?,
                })
            })
            .collect()
    }
}

impl ConfigBackupRepo {
    /// Every node switched on, with its newest successful fetch and when its settings were last
    /// saved - what the stale watch reads (ADR-240 decision 6). A node never fetched counts from
    /// the second, which is also when it was switched on unless the settings were edited since.
    pub async fn stale_watch_nodes(&self) -> anyhow::Result<Vec<StaleWatchNode>> {
        self.stale_watch_rows(None).await
    }

    /// One node's side of [`Self::stale_watch_nodes`], read the same way, so the Config tab and the
    /// stale alert answer from one reading. `None` when it is not switched on.
    pub async fn stale_watch_node(&self, node: Uuid) -> anyhow::Result<Option<StaleWatchNode>> {
        Ok(self.stale_watch_rows(Some(node)).await?.pop())
    }

    async fn stale_watch_rows(&self, node: Option<Uuid>) -> anyhow::Result<Vec<StaleWatchNode>> {
        let rows = sqlx::query(
            "SELECT b.node_id, b.updated_at, s.at AS last_success_at \
             FROM node_config_backup b \
             LEFT JOIN LATERAL (SELECT at FROM config_backup_attempts \
                                WHERE node_id = b.node_id AND outcome = 'success' \
                                ORDER BY at DESC, id DESC LIMIT 1) s ON true \
             WHERE b.enabled AND ($1::uuid IS NULL OR b.node_id = $1)",
        )
        .bind(node)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(StaleWatchNode {
                    node_id: r.try_get("node_id")?,
                    settings_saved_at: r.try_get("updated_at")?,
                    last_success_at: r.try_get("last_success_at")?,
                })
            })
            .collect()
    }
}

/// One node switched on for config backup, as the stale watch reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaleWatchNode {
    pub node_id: Uuid,
    pub settings_saved_at: DateTime<Utc>,
    pub last_success_at: Option<DateTime<Utc>>,
}

/// A `SMALLINT` column the table's CHECK bounds to a `u8`.
fn small(r: &sqlx::postgres::PgRow, col: &str) -> anyhow::Result<u8> {
    let v: i16 = r.try_get(col)?;
    u8::try_from(v).map_err(|_| anyhow::anyhow!("{col} out of range: {v}"))
}

/// When config backups are fetched (ADR-210 stage 6): every day from one wall time in one zone
/// (ADR-221), so many nodes at a time, and where the latest run stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSchedule {
    pub at_hour: u8,
    pub at_minute: u8,
    /// The zone `at_hour`/`at_minute` are a wall time in. UTC when the row names none.
    pub time_zone: crate::wall_clock::Tz,
    /// How many nodes are fetched at once, 1 to [`MAX_CONCURRENCY`].
    pub concurrency: u8,
    /// When the latest run started; `None` before the first.
    pub run_started_at: Option<DateTime<Utc>>,
    /// When it finished; `None` while it is still going.
    pub run_finished_at: Option<DateTime<Utc>>,
    /// When a person last changed the time. A start instant at or before it never starts a run.
    pub updated_at: DateTime<Utc>,
}

/// The most nodes fetched at once: the `threads` the bundled oxidized runs with (decision 60).
pub const MAX_CONCURRENCY: u8 = 8;

impl Default for BackupSchedule {
    /// Migration 0159's defaults: 02:00 UTC, one at a time. `updated_at` is the epoch, which a
    /// reader without the row treats as "never changed".
    fn default() -> Self {
        Self {
            at_hour: 2,
            at_minute: 0,
            time_zone: crate::wall_clock::Tz::UTC,
            concurrency: 1,
            run_started_at: None,
            run_finished_at: None,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
        }
    }
}

/// One node switched on, as a run sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleNode {
    pub node_id: Uuid,
    pub last_attempt_at: Option<DateTime<Utc>>,
    pub last_success_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_input_has_a_token_and_a_protocol() {
        for input in BackupInput::ALL {
            assert_eq!(BackupInput::from_token(input.as_str()), Some(*input));
            assert_eq!(
                input.protocol(None).is_some(),
                *input != BackupInput::Unknown,
                "{input:?}"
            );
            let serde = serde_json::to_value(input).expect("serialize");
            assert_eq!(serde, input.as_str(), "token and serde tag disagree");
        }
        assert_eq!(
            BackupInput::from_stored("ssh_over_carrier_pigeon"),
            BackupInput::Unknown
        );
        assert_eq!(BackupInput::Unknown.protocol(None), None);
    }

    /// The automatic search goes over the protocol the rotation chose, SSH until it chose one; a
    /// fixed input ignores the choice (ADR-242).
    #[test]
    fn each_input_answers_one_protocol_per_attempt() {
        use Protocol::{Ssh, Telnet};
        let auto = BackupInput::SshThenTelnet;
        assert_eq!(auto.protocol(None), Some(Ssh));
        assert_eq!(auto.protocol(Some(Telnet)), Some(Telnet));
        assert_eq!(
            BackupInput::Ssh.protocol(Some(Telnet)),
            Some(Ssh),
            "SSH only"
        );
        assert_eq!(BackupInput::Telnet.protocol(None), Some(Telnet));
        for p in Protocol::ALL {
            assert_eq!(Protocol::from_token(p.as_str()), Some(*p));
            let serde = serde_json::to_value(p).expect("serialize");
            assert_eq!(serde, p.as_str(), "token and serde tag disagree");
        }
        assert_eq!(
            protocol_of(Some("carrier_pigeon".into())),
            None,
            "reads as SSH"
        );
    }

    #[test]
    fn every_outcome_round_trips_and_only_success_and_silence_are_not_login_failures() {
        for o in AttemptOutcome::ALL {
            assert_eq!(AttemptOutcome::from_token(o.as_str()), Some(*o));
            assert_eq!(serde_json::to_value(o).expect("serialize"), o.as_str());
        }
        let not_failures: Vec<_> = AttemptOutcome::ALL
            .iter()
            .filter(|o| !o.is_login_failure())
            .collect();
        assert_eq!(
            not_failures,
            [
                &AttemptOutcome::Success,
                &AttemptOutcome::Unreachable,
                &AttemptOutcome::Cancelled
            ]
        );
    }

    /// A login held to one protocol is never tried over the other, whatever was remembered; one
    /// nobody held goes over both; and a fixed input holds every login (ADR-242 decision 11).
    #[test]
    fn a_login_held_to_one_protocol_never_goes_over_the_other() {
        use Protocol::{Ssh, Telnet};
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let only = [(a, Ssh), (b, Telnet)].map(|(credential_id, protocol)| LoginProtocol {
            credential_id,
            protocol,
        });
        let reach = Reach {
            input: BackupInput::SshThenTelnet,
            only: &only,
        };
        let over = |r: Reach<'_>, l: Uuid| (r.allows(l, Ssh), r.allows(l, Telnet));
        assert_eq!(over(reach, a), (true, false));
        assert_eq!(over(reach, b), (false, true));
        assert_eq!(over(reach, c), (true, true));
        assert_eq!(reach.protocol(a, Some(Telnet)), Some(Ssh));
        assert_eq!(reach.protocol(b, None), Some(Telnet));
        for (input, both) in [
            (BackupInput::Ssh, (true, false)),
            (BackupInput::Telnet, (false, true)),
            (BackupInput::Unknown, (false, false)),
        ] {
            let fixed = Reach { input, only: &[] };
            assert_eq!(over(fixed, c), both, "{input:?}");
        }

        let (token, ssh, telnet) = reach.stored();
        assert_eq!(
            BackupInput::from_stored(token),
            BackupInput::Unknown,
            "an older core must hand the node no login"
        );
        assert_eq!(
            reach_of(token, ssh, telnet),
            (BackupInput::SshThenTelnet, only.to_vec())
        );
        assert_eq!(
            reach_of("ssh_then_telnet", vec![a], vec![b]),
            (BackupInput::SshThenTelnet, Vec::new()),
            "lists left behind by an older core's save count for nothing"
        );
    }

    /// The per-login choice survives a save, a bulk switch and every read, and a save without one
    /// clears it.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_protocols_of_each_login_are_stored_and_cleared(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let a = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        let b = crate::pgtest::credential(&pool, "admin", "cli_login").await;
        let node = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let fresh = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        let mut cfg = on(BackupInput::SshThenTelnet, Some("ios"));
        cfg.login_protocols = vec![
            LoginProtocol {
                credential_id: a,
                protocol: Protocol::Ssh,
            },
            LoginProtocol {
                credential_id: b,
                protocol: Protocol::Telnet,
            },
        ];
        assert!(repo.put(node, &cfg, true).await.expect("put"));
        let settings = FreshSettings {
            reach: cfg.reach(),
            login_order: None,
        };
        let models = HashMap::from([(fresh, "ios".to_owned())]);
        let done = repo
            .switch(&[fresh], None, true, Some(settings), &models)
            .await
            .expect("switch");
        assert_eq!(done.switched, [fresh]);
        for n in [node, fresh] {
            assert_eq!(repo.get(n).await.expect("get").as_ref(), Some(&cfg));
        }
        for t in repo.targets().await.expect("targets") {
            assert_eq!(t.config, cfg);
        }
        let listed = repo
            .overview(None, OverviewState::On)
            .await
            .expect("overview");
        assert_eq!(listed.len(), 2);
        for r in listed {
            assert_eq!(r.config.as_ref(), Some(&cfg));
        }
        cfg.login_protocols.clear();
        assert!(repo.put(node, &cfg, false).await.expect("put"));
        assert_eq!(repo.get(node).await.expect("get"), Some(cfg));
    }

    fn fresh_ssh(login_order: Option<&[Uuid]>) -> Option<FreshSettings<'_>> {
        Some(FreshSettings {
            reach: Reach {
                input: BackupInput::Ssh,
                only: &[],
            },
            login_order,
        })
    }

    fn on(input: BackupInput, model: Option<&str>) -> NodeConfigBackup {
        NodeConfigBackup {
            enabled: true,
            login_order: None,
            input,
            login_protocols: Vec::new(),
            model_override: model.map(str::to_owned),
            scan_mode: ScanMode::Normal,
        }
    }

    #[test]
    fn every_scan_mode_round_trips_and_an_unknown_one_is_unknown() {
        for m in ScanMode::ALL {
            assert_eq!(ScanMode::from_token(m.as_str()), Some(*m));
            assert_eq!(serde_json::to_value(m).expect("serialize"), m.as_str());
        }
        assert_eq!(ScanMode::from_stored("ludicrous"), ScanMode::Unknown);
        assert_eq!(ScanMode::default(), ScanMode::Normal);
    }

    /// A node's name is remembered, follows a rename, and outlives the node (ADR-210 stage 4
    /// decision 39).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_name_is_remembered_after_its_node_is_deleted(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let off = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        assert!(repo
            .put(node, &on(BackupInput::Ssh, Some("ios")), true)
            .await
            .expect("put"));
        let mut stopped = on(BackupInput::Ssh, Some("ios"));
        stopped.enabled = false;
        assert!(repo.put(off, &stopped, false).await.expect("put"));
        repo.remember_names().await.expect("remember");
        let names = repo.export_names().await.expect("names");
        assert_eq!(
            names.len(),
            2,
            "a node with backup switched off is still filed by name"
        );
        assert!(names.iter().all(|e| e.registered));

        sqlx::query("UPDATE nodes SET name = 'sw-01a' WHERE id = $1")
            .bind(node)
            .execute(&pool)
            .await
            .expect("rename");
        let renamed = repo.export_names().await.expect("names");
        assert!(renamed
            .iter()
            .any(|e| e.node_id == node && e.name == "sw-01a"));

        sqlx::query("DELETE FROM nodes WHERE id = $1")
            .bind(node)
            .execute(&pool)
            .await
            .expect("delete");
        let after = repo.export_names().await.expect("names");
        let gone = after
            .iter()
            .find(|e| e.node_id == node)
            .expect("still there");
        assert!(!gone.registered);
        // The last name it was remembered under, not the one it had for a moment after.
        assert_eq!(gone.name, "sw-01");
    }

    /// The node's profile set to one that names a model (seeded or not).
    async fn on_modelled_profile(pool: &PgPool, node: Uuid) {
        let name = yagra_common::oxidized_model::PROFILE_MODELS[0].0;
        let found: Option<Uuid> = sqlx::query_scalar("SELECT id FROM profiles WHERE name = $1")
            .bind(name)
            .fetch_optional(pool)
            .await
            .expect("profile");
        let id = match found {
            Some(id) => id,
            None => crate::pgtest::profile(pool, name).await,
        };
        sqlx::query("UPDATE nodes SET profile_id = $2 WHERE id = $1")
            .bind(node)
            .bind(id)
            .execute(pool)
            .await
            .expect("set profile");
    }

    /// A wireless controller's model comes from what it says it is (ADR-210 decision 90), and the
    /// SQL that lists and switches nodes reads the same table the same way as `Platform::model`
    /// (decision 91): an AireOS and a 9800 have a model, one saying neither has none.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_wireless_controllers_model_comes_from_its_sysdescr_in_sql_too(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        crate::pgtest::repo(pool.clone())
            .seed_builtin_profiles()
            .await
            .expect("seed");
        let wlc = "Cisco wireless controller";
        let profile: Uuid = sqlx::query_scalar("SELECT id FROM profiles WHERE name = $1")
            .bind(wlc)
            .fetch_one(&pool)
            .await
            .expect("seeded profile");
        let mut nodes = Vec::new();
        for (i, descr) in [
            Some("Cisco Controller"),
            Some(
                "Cisco IOS Software [Cupertino], C9800 Software (C9800_IOSXE-K9), Version 17.9.4a",
            ),
            Some("Cisco Business Wireless"),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let n = crate::pgtest::node(&pool, &format!("wlc-{i}"), 10 + i as u8, None).await;
            sqlx::query("UPDATE nodes SET profile_id = $2, sys_descr = $3 WHERE id = $1")
                .bind(n)
                .bind(profile)
                .bind(descr)
                .execute(&pool)
                .await
                .expect("set platform");
            nodes.push(n);
        }
        let models: Vec<Option<&str>> = {
            let mut out = Vec::new();
            for n in &nodes {
                out.push(repo.platform(*n).await.expect("platform").model());
            }
            out
        };
        assert_eq!(models, [Some("aireos"), Some("ios"), None, None]);

        let never: Vec<Uuid> = repo
            .overview(None, OverviewState::Never)
            .await
            .expect("never")
            .into_iter()
            .map(|r| r.node_id)
            .collect();
        assert_eq!(
            never,
            nodes[..2],
            "the SQL lists exactly the two with a model"
        );

        let done = repo
            .switch(&nodes, None, true, fresh_ssh(None), &HashMap::new())
            .await
            .expect("switch");
        assert_eq!(done.switched.len(), 2);
        assert!(done.switched.contains(&nodes[0]) && done.switched.contains(&nodes[1]));
        let mut no_model = done.no_model.clone();
        no_model.sort_unstable();
        let mut expected = vec![nodes[2], nodes[3]];
        expected.sort_unstable();
        assert_eq!(no_model, expected);
    }

    /// The list answers each state, and many nodes switch at once: a node with settings keeps them,
    /// one with none needs an input, and one with no model is never switched on (ADR-224).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn nodes_are_listed_by_state_and_switched_together(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let running = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let stopped = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        let fresh = crate::pgtest::node(&pool, "sw-03", 3, None).await;
        let unknown = crate::pgtest::node(&pool, "srv-01", 4, None).await;
        on_modelled_profile(&pool, fresh).await;
        assert!(repo
            .put(running, &on(BackupInput::Ssh, Some("ios")), true)
            .await
            .expect("put"));
        let mut off = on(BackupInput::Telnet, Some("vrp"));
        off.enabled = false;
        assert!(repo.put(stopped, &off, false).await.expect("put"));
        // It had found a login that works before it was switched off.
        let login = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        sqlx::query(
            "UPDATE node_config_backup SET credential_id = $2, login_confirmed = true \
             WHERE node_id = $1",
        )
        .bind(stopped)
        .bind(login)
        .execute(&pool)
        .await
        .expect("confirm");

        let ids =
            |rows: Vec<BackupOverview>| rows.into_iter().map(|r| r.node_id).collect::<Vec<_>>();
        let list = |state| repo.overview(None, state);
        assert_eq!(ids(list(OverviewState::On).await.expect("on")), [running]);
        assert_eq!(ids(list(OverviewState::Off).await.expect("off")), [stopped]);
        let never = list(OverviewState::Never).await.expect("never");
        assert_eq!(
            ids(never.clone()),
            [fresh],
            "a node with no model is not listed"
        );
        assert!(never[0].config.is_none());
        assert_eq!(list(OverviewState::All).await.expect("all").len(), 3);

        // Without an input, a node with no settings stops the whole call.
        let all = [running, stopped, fresh, unknown];
        let held = repo
            .switch(&all, None, true, None, &HashMap::new())
            .await
            .expect("switch");
        assert_eq!(held.needs_input, [fresh]);
        assert!(held.switched.is_empty());
        assert_eq!(ids(list(OverviewState::Off).await.expect("off")), [stopped]);

        let done = repo
            .switch(&all, None, true, fresh_ssh(Some(&[login])), &HashMap::new())
            .await
            .expect("switch");
        let mut both = vec![stopped, fresh];
        both.sort_unstable();
        assert_eq!(done.switched, both);
        assert_eq!(done.no_model, [unknown]);
        let (_, rot) = repo
            .get_with_rotation(stopped)
            .await
            .expect("get")
            .expect("row");
        assert_eq!(
            rot.credential_id,
            Some(login),
            "the login that worked is kept"
        );
        assert!(rot.login_confirmed);
        let (_, rot) = repo
            .get_with_rotation(fresh)
            .await
            .expect("get")
            .expect("row");
        assert!(!rot.login_confirmed);
        let kept = repo.get(stopped).await.expect("get").expect("row");
        assert_eq!(kept.input, BackupInput::Telnet, "its own settings are kept");
        assert_eq!(kept.model_override.as_deref(), Some("vrp"));
        let made = repo.get(fresh).await.expect("get").expect("row");
        assert_eq!(made.input, BackupInput::Ssh);
        assert_eq!(made.model_override, None);
        // The order the caller picked goes to a node with no settings, never to one with its own.
        assert_eq!(made.login_order, Some(vec![login]));
        assert_eq!(kept.login_order, None, "its own order is kept");

        // A folder the nodes are not in switches nothing.
        let other = repo
            .switch(&all, Some(&[Uuid::new_v4()]), false, None, &HashMap::new())
            .await
            .expect("switch");
        assert!(other.switched.is_empty());
        let stop = repo
            .switch(&all, None, false, None, &HashMap::new())
            .await
            .expect("switch");
        assert_eq!(stop.switched.len(), 3);
        assert!(list(OverviewState::On).await.expect("on").is_empty());
    }

    /// A model picked for a node none is known for switches it on, whether or not it has settings;
    /// one named for a node whose model is known changes nothing, and nothing is kept when the call
    /// is held for an input (ADR-224 decision 12). The plan tells the same nodes apart.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_model_picked_with_the_switch_reaches_only_a_node_without_one(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let site = crate::pgtest::group(&pool, "site-a").await;
        let known = crate::pgtest::node(&pool, "sw-01", 1, Some(site)).await;
        let bare = crate::pgtest::node(&pool, "sw-02", 2, Some(site)).await;
        let stopped = crate::pgtest::node(&pool, "sw-03", 3, None).await;
        let left = crate::pgtest::node(&pool, "sw-04", 4, None).await;
        on_modelled_profile(&pool, known).await;
        let mut off = on(BackupInput::Telnet, None);
        off.enabled = false;
        assert!(repo.put(stopped, &off, false).await.expect("put"));
        let all = [known, bare, stopped, left];

        let plan = repo.plan(&all, None).await.expect("plan");
        assert_eq!(
            plan.iter()
                .map(|p| (p.name.as_str(), p.configured, p.platform.model().is_some()))
                .collect::<Vec<_>>(),
            [
                ("sw-01", false, true),
                ("sw-02", false, false),
                ("sw-03", true, false),
                ("sw-04", false, false),
            ]
        );
        let scoped = repo.plan(&all, Some(&[site])).await.expect("plan");
        assert_eq!(scoped.len(), 2, "only the folder the caller may see");

        let models: HashMap<Uuid, String> = [known, bare, stopped]
            .into_iter()
            .map(|n| (n, "vrp".to_owned()))
            .collect();
        let held = repo
            .switch(&all, None, true, None, &models)
            .await
            .expect("switch");
        let mut needs = vec![known, bare];
        needs.sort_unstable();
        assert_eq!(held.needs_input, needs);
        let kept = repo.get(stopped).await.expect("get").expect("row");
        assert_eq!(kept.model_override, None, "a held call writes nothing");

        let done = repo
            .switch(&all, None, true, fresh_ssh(None), &models)
            .await
            .expect("switch");
        let mut three = vec![known, bare, stopped];
        three.sort_unstable();
        assert_eq!(done.switched, three);
        assert_eq!(done.no_model, [left]);
        let mut stored = HashMap::new();
        for n in [known, bare, stopped] {
            let row = repo.get(n).await.expect("get").expect("row");
            stored.insert(n, row.model_override);
        }
        assert_eq!(stored[&known], None, "its profile already names one");
        assert_eq!(stored[&bare].as_deref(), Some("vrp"));
        assert_eq!(stored[&stopped].as_deref(), Some("vrp"));
        let kept = repo.get(stopped).await.expect("get").expect("row");
        assert_eq!(kept.input, BackupInput::Telnet, "its own settings are kept");
    }

    /// A node keeps its relay port, two nodes never share one, and a deleted node's port is not
    /// the next one handed out (ADR-210 stage 5 decision 44).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_relay_port_stays_with_its_node_and_is_not_handed_straight_on(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let a = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let b = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        let missing = Uuid::from_u128(42);
        let first = repo.relay_ports(&[a, b, missing]).await.expect("ports");
        assert_eq!(first.len(), 2, "a node that does not exist gets no port");
        assert_ne!(first[&a], first[&b]);
        for port in first.values() {
            assert!((RELAY_PORT_FIRST..=RELAY_PORT_LAST).contains(port));
            assert_eq!(port % 2, 0, "the telnet relay is the odd port after it");
        }
        let again = repo.relay_ports(&[b, a]).await.expect("ports");
        assert_eq!(again, first, "asking again changes nothing");

        sqlx::query("DELETE FROM nodes WHERE id = $1")
            .bind(a)
            .execute(&pool)
            .await
            .expect("delete");
        let c = crate::pgtest::node(&pool, "sw-03", 3, None).await;
        let after = repo.relay_ports(&[c]).await.expect("ports");
        assert_ne!(
            after[&c], first[&a],
            "a freed port waits for the whole range to come round"
        );
    }

    /// The stale watch (ADR-240) sees each node switched on once, with its newest success - not its
    /// newest attempt - and never a node switched off.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_stale_watch_reads_the_newest_success_of_each_node_switched_on(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let fetched = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let never = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        let off = crate::pgtest::node(&pool, "sw-03", 3, None).await;
        let cfg = on(BackupInput::Ssh, Some("ios"));
        for n in [fetched, never, off] {
            assert!(repo.put(n, &cfg, true).await.expect("put"));
        }
        assert!(repo
            .put(
                off,
                &NodeConfigBackup {
                    enabled: false,
                    ..cfg.clone()
                },
                false
            )
            .await
            .expect("put"));
        for (outcome, hours) in [("success", 50), ("success", 30), ("auth_failed", 1)] {
            sqlx::query(
                "INSERT INTO config_backup_attempts (node_id, outcome, at) \
                 VALUES ($1, $2, now() - make_interval(hours => $3))",
            )
            .bind(fetched)
            .bind(outcome)
            .bind(hours)
            .execute(&pool)
            .await
            .expect("attempt");
        }

        let mut got = repo.stale_watch_nodes().await.expect("read");
        got.sort_by_key(|n| n.node_id == never);
        assert_eq!(got.len(), 2, "the node switched off is not watched");
        assert_eq!(got[0].node_id, fetched);
        let age = Utc::now() - got[0].last_success_at.expect("a success");
        assert!(
            (age.num_hours() - 30).abs() <= 1,
            "the newest success, not the newest attempt: {age}"
        );
        assert_eq!(got[1].node_id, never);
        assert_eq!(got[1].last_success_at, None);
        assert!(Utc::now() - got[1].settings_saved_at < chrono::Duration::minutes(5));

        // One node reads the same row the watch does, and a node switched off reads as none.
        assert_eq!(
            repo.stale_watch_node(fetched).await.expect("read"),
            Some(got[0])
        );
        assert_eq!(repo.stale_watch_node(off).await.expect("read"), None);
    }

    /// ADR-281 decision 6: the lock follows the node only for someone who could have switched the
    /// backup on, and never releases a node that was already withheld.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn moving_a_node_carries_its_backup_lock_only_when_asked(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let ip = |s: &str| s.parse::<IpAddr>().expect("ip");
        let node = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let address = || async {
            sqlx::query_scalar::<_, String>("SELECT host(address) FROM nodes WHERE id = $1")
                .bind(node)
                .fetch_one(&pool)
                .await
                .expect("address")
        };

        // No backup configured: the address moves and there is nothing to carry.
        assert_eq!(
            repo.move_node_address(node, ip("192.0.2.20"), true)
                .await
                .expect("move"),
            Some(AddressMoveBackup::NotSwitchedOn)
        );
        assert_eq!(address().await, "192.0.2.20");

        let cfg = on(BackupInput::Ssh, Some("ios"));
        assert!(repo.put(node, &cfg, true).await.expect("put"));
        // Carried: the backup goes on at the new address.
        assert_eq!(
            repo.move_node_address(node, ip("192.0.2.21"), true)
                .await
                .expect("move"),
            Some(AddressMoveBackup::Carried)
        );
        assert_eq!(address().await, "192.0.2.21");
        assert!(!repo.address_changed(node).await.expect("changed"));

        // Not carried: withheld, exactly as an address changed by any other writer.
        assert_eq!(
            repo.move_node_address(node, ip("2001:db8::21"), false)
                .await
                .expect("move"),
            Some(AddressMoveBackup::Withheld)
        );
        assert_eq!(address().await, "2001:db8::21");
        assert!(repo.address_changed(node).await.expect("changed"));

        // Already withheld: a second move by someone allowed does not release it.
        assert_eq!(
            repo.move_node_address(node, ip("192.0.2.22"), true)
                .await
                .expect("move"),
            Some(AddressMoveBackup::Withheld)
        );
        assert!(repo.address_changed(node).await.expect("changed"));

        // Switched off: nothing to carry.
        let mut off = cfg.clone();
        off.enabled = false;
        assert!(repo.put(node, &off, false).await.expect("put"));
        assert_eq!(
            repo.move_node_address(node, ip("192.0.2.23"), true)
                .await
                .expect("move"),
            Some(AddressMoveBackup::NotSwitchedOn)
        );
        assert_eq!(
            repo.move_node_address(Uuid::new_v4(), ip("192.0.2.24"), true)
                .await
                .expect("move"),
            None
        );
    }

    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_configured_node_is_a_target_until_it_is_switched_off(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        assert!(repo.get(node).await.expect("get").is_none());
        let mut cfg = on(BackupInput::Telnet, Some("ios"));
        cfg.login_order = Some(vec![Uuid::from_u128(1)]);
        cfg.scan_mode = ScanMode::Slow;
        assert!(repo.put(node, &cfg, true).await.expect("put"));
        assert_eq!(repo.get(node).await.expect("get"), Some(cfg.clone()));
        let targets = repo.targets().await.expect("targets");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].config.input, BackupInput::Telnet);
        assert!(targets[0].rotation.round_started_at.is_some());
        assert!(!targets[0].address_changed);

        // The node moves: its login is withheld until the configuration is saved again.
        sqlx::query("UPDATE nodes SET address = '10.0.0.99' WHERE id = $1")
            .bind(node)
            .execute(&pool)
            .await
            .expect("move");
        assert!(repo.targets().await.expect("targets")[0].address_changed);
        assert!(repo.address_changed(node).await.expect("changed"));
        assert!(repo.put(node, &cfg, false).await.expect("put"));
        assert!(!repo.address_changed(node).await.expect("changed"));

        cfg.enabled = false;
        assert!(repo.put(node, &cfg, false).await.expect("put"));
        assert!(repo.targets().await.expect("targets").is_empty());
        // A node that does not exist is not configured.
        assert!(!repo.put(Uuid::new_v4(), &cfg, true).await.expect("put"));
    }

    async fn deployment_auto_save(pool: &PgPool) -> bool {
        sqlx::query_scalar("SELECT auto_save FROM config_save_settings")
            .fetch_one(pool)
            .await
            .expect("settings")
    }

    /// Automatic save is per node (ADR-222 Inc.11): only a node backed up can be switched on,
    /// switching the backup off - by the PUT or the list - switches it off with it and switching
    /// the backup back on does not bring it back, and the deployment-wide row an older core reads
    /// says "on" exactly while some node is (decisions 15 and 22).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn automatic_save_is_switched_per_node_and_only_while_backed_up(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let a = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let b = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        let never = crate::pgtest::node(&pool, "sw-03", 3, None).await;
        let mut cfg = on(BackupInput::Ssh, Some("vrp"));
        repo.put(a, &cfg, true).await.expect("put a");
        repo.put(b, &cfg, true).await.expect("put b");

        let changed = repo.set_auto_save(&[a, never], true).await.expect("on");
        assert_eq!(changed, vec![a], "a node with no backup is not switched on");
        assert!(repo.auto_save_of(a).await.expect("a"));
        assert!(!repo.auto_save_of(never).await.expect("never"));
        assert!(deployment_auto_save(&pool).await);
        assert!(repo.target(a).await.expect("t").expect("a").auto_save);
        let listed = repo.overview(None, OverviewState::All).await.expect("list");
        assert!(listed.iter().any(|r| r.node_id == a && r.auto_save));
        assert!(listed.iter().any(|r| r.node_id == b && !r.auto_save));
        // Already on: nothing changes.
        assert!(repo
            .set_auto_save(&[a], true)
            .await
            .expect("again")
            .is_empty());

        // The backup switched off by the PUT takes automatic save with it, and back on does not
        // restore it.
        cfg.enabled = false;
        repo.put(a, &cfg, false).await.expect("off");
        assert!(!repo.auto_save_of(a).await.expect("a"));
        assert!(!deployment_auto_save(&pool).await);
        cfg.enabled = true;
        repo.put(a, &cfg, false).await.expect("back on");
        assert!(!repo.auto_save_of(a).await.expect("a"));

        // The same through the list's switch.
        repo.set_auto_save(&[b], true).await.expect("b on");
        assert!(deployment_auto_save(&pool).await);
        repo.switch(&[b], None, false, None, &HashMap::new())
            .await
            .expect("switch off");
        assert!(!repo.auto_save_of(b).await.expect("b"));
        assert!(!deployment_auto_save(&pool).await);
        // Off is accepted for a node backed up or not.
        repo.set_auto_save(&[a], true).await.expect("a on");
        assert_eq!(
            repo.set_auto_save(&[a, b], false).await.expect("off"),
            vec![a]
        );
        assert!(!deployment_auto_save(&pool).await);
    }

    /// A fetch asked for (ADR-222 Inc.14) waits on a node backed up now until it is handed over,
    /// keeps its place when asked for again, and is dropped with the backup. The check behind "Poll
    /// now" takes only a node last read as unsaved, whose login works, without automatic save.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_fetch_asked_for_waits_until_it_is_handed_over(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let saves = crate::config_save::ConfigSaveRepo::new(pool.clone());
        let mut nodes = Vec::new();
        let mut cfg = on(BackupInput::Ssh, Some("vrp"));
        for n in 1..=5_u8 {
            let id = crate::pgtest::node(&pool, &format!("sw-0{n}"), n, None).await;
            repo.put(id, &cfg, true).await.expect("put");
            nodes.push(id);
        }
        let [unsaved, saved, unchecked, auto, searching] = nodes[..] else {
            panic!("five nodes");
        };
        sqlx::query("UPDATE node_config_backup SET login_confirmed = true WHERE node_id = ANY($1)")
            .bind(vec![unsaved, saved, unchecked, auto])
            .execute(&pool)
            .await
            .expect("confirm");
        repo.set_auto_save(&[auto], true).await.expect("auto");
        for (id, differs) in [
            (unsaved, true),
            (saved, false),
            (auto, true),
            (searching, true),
        ] {
            saves
                .record_unsaved(id, differs, None)
                .await
                .expect("record");
        }
        assert!(!repo.any_fetch_waiting().await.expect("any"));
        assert_eq!(
            repo.request_unsaved_check(&nodes).await.expect("check"),
            vec![unsaved]
        );
        assert!(repo.any_fetch_waiting().await.expect("any"));
        let asked = |t: Option<BackupTarget>| t.expect("target").fetch_asked_at;
        let first = asked(repo.target(unsaved).await.expect("read"));
        assert!(first.is_some());

        assert_eq!(repo.request_fetch(&[unsaved, saved]).await.expect("ask"), 2);
        assert_eq!(asked(repo.target(unsaved).await.expect("read")), first);
        let listed = repo.overview(None, OverviewState::All).await.expect("list");
        assert!(listed
            .iter()
            .all(|r| r.fetch_waiting == [unsaved, saved].contains(&r.node_id)));

        repo.end_fetch_wait(&[unsaved]).await.expect("end");
        assert_eq!(asked(repo.target(unsaved).await.expect("read")), None);
        cfg.enabled = false;
        repo.put(saved, &cfg, false).await.expect("off");
        assert!(!repo.any_fetch_waiting().await.expect("any"));
        assert_eq!(repo.request_fetch(&[saved]).await.expect("ask"), 0);
        cfg.enabled = true;
        repo.put(saved, &cfg, false).await.expect("on");
        assert!(!repo.any_fetch_waiting().await.expect("still none"));
    }

    /// The test of automatic save (ADR-222 Inc.13): switching on leaves the node waiting, one end
    /// takes it, it can be asked for again only while automatic save is on, asking twice does not
    /// forget the fetch already sent, and switching off - automatic save or the backup - drops it.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_switched_on_waits_for_one_test_save(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let a = crate::pgtest::node(&pool, "sw-01", 1, None).await;
        let plain = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        let mut cfg = on(BackupInput::Ssh, Some("vrp"));
        repo.put(a, &cfg, true).await.expect("put a");
        repo.put(plain, &cfg, true).await.expect("put plain");
        assert!(!repo.any_save_test().await.expect("any"));

        repo.set_auto_save(&[a], true).await.expect("on");
        assert!(repo.any_save_test().await.expect("any"));
        assert!(repo.save_test_waiting(a).await.expect("a"));
        assert!(!repo.save_test_waiting(plain).await.expect("plain"));
        let test = |ts: Vec<BackupTarget>, id| {
            ts.into_iter()
                .find(|t| t.node_id == id)
                .expect("target")
                .save_test
        };
        let ts = repo.targets().await.expect("targets");
        assert_eq!(test(ts.clone(), a), Some(SaveTest { sent_at: None }));
        assert_eq!(test(ts, plain), None);
        let listed = repo.overview(None, OverviewState::All).await.expect("list");
        assert!(listed
            .iter()
            .all(|r| r.auto_save_testing == (r.node_id == a)));

        repo.mark_save_test_sent(a, Utc::now()).await.expect("sent");
        assert!(repo
            .request_save_test(&[a, plain])
            .await
            .expect("again")
            .is_empty());
        let ts = repo.targets().await.expect("targets");
        assert!(test(ts, a).expect("waiting").sent_at.is_some());
        repo.hold_save_test(a).await.expect("hold");
        let ts = repo.targets().await.expect("targets");
        assert_eq!(test(ts, a), Some(SaveTest { sent_at: None }));

        assert!(repo.end_save_test(a).await.expect("end"));
        assert!(!repo.end_save_test(a).await.expect("already ended"));
        assert_eq!(
            repo.request_save_test(&[a, plain]).await.expect("ask"),
            vec![a]
        );
        let ts = repo.targets().await.expect("targets");
        assert_eq!(test(ts, a), Some(SaveTest { sent_at: None }));

        repo.set_auto_save(&[a], false).await.expect("off");
        assert!(!repo.any_save_test().await.expect("any"));
        repo.set_auto_save(&[a], true).await.expect("on");
        cfg.enabled = false;
        repo.put(a, &cfg, false).await.expect("backup off");
        assert!(!repo.any_save_test().await.expect("any"));
    }

    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_status_is_recorded_and_an_unknown_node_is_skipped(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-02", 2, None).await;
        let end = Utc::now();
        repo.record_statuses(&[
            (node, "success".to_owned(), Some(end)),
            (Uuid::new_v4(), "fail".to_owned(), None),
        ])
        .await
        .expect("record");
        let got = repo.status(node).await.expect("status").expect("a row");
        assert_eq!(got.status, "success");
        assert_eq!(crate::pgtest::rows(&pool, "config_backup_status").await, 1);
    }

    /// A success remembers the login and tells a new version from an unchanged one; a refused
    /// working login is forgotten and a new pass starts at that failure.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_result_moves_the_rotation_on(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-03", 3, None).await;
        let login = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        assert!(repo
            .put(node, &on(BackupInput::Ssh, Some("ios")), true)
            .await
            .expect("put"));
        assert!(repo
            .dispatch(
                node,
                login,
                Protocol::Ssh,
                Utc::now(),
                Utc::now() - chrono::TimeDelta::minutes(10)
            )
            .await
            .expect("dispatch"));

        let first = repo
            .record_result(node, AttemptOutcome::Success, Some("aaa"))
            .await
            .expect("record")
            .expect("configured");
        assert_eq!(first.new_version, Some(true));
        assert_eq!(first.credential_id, Some(login));
        let (_, rot) = repo
            .get_with_rotation(node)
            .await
            .expect("get")
            .expect("row");
        assert!(rot.login_confirmed);
        assert_eq!(rot.requested_at, None);
        let same = repo
            .record_result(node, AttemptOutcome::Success, Some("aaa"))
            .await
            .expect("record")
            .expect("configured");
        assert_eq!(same.new_version, Some(false));

        let refused = repo
            .record_result(node, AttemptOutcome::AuthFailed, None)
            .await
            .expect("record")
            .expect("configured");
        let (_, rot) = repo
            .get_with_rotation(node)
            .await
            .expect("get")
            .expect("row");
        assert!(!rot.login_confirmed);
        assert_eq!(rot.round_started_at, Some(refused.at));

        let all = repo.attempts_of(node, 10).await.expect("attempts");
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].outcome, AttemptOutcome::AuthFailed);
        let overview = repo
            .overview(None, OverviewState::On)
            .await
            .expect("overview");
        assert_eq!(overview.len(), 1);
        assert_eq!(
            overview[0].last.as_ref().map(|a| a.outcome),
            Some(AttemptOutcome::AuthFailed)
        );
        assert_eq!(overview[0].last_success_at, Some(same.at));
        assert_eq!(
            overview[0].failures,
            vec![LoginFailure {
                credential_id: login,
                outcome: AttemptOutcome::AuthFailed,
                input: Some(Protocol::Ssh),
            }]
        );
        assert!(!overview[0].address_changed);
        // A folder the node is not in sees nothing.
        assert!(repo
            .overview(Some(&[Uuid::new_v4()]), OverviewState::All)
            .await
            .expect("overview")
            .is_empty());
        assert!(repo
            .record_result(Uuid::new_v4(), AttemptOutcome::Success, None)
            .await
            .expect("record")
            .is_none());

        // With nothing asked for, a late success is recorded against no login and confirms none.
        let late = repo
            .record_result(node, AttemptOutcome::Success, Some("bbb"))
            .await
            .expect("record")
            .expect("configured");
        assert_eq!(late.credential_id, None);
        let (_, rot) = repo
            .get_with_rotation(node)
            .await
            .expect("get")
            .expect("row");
        assert!(!rot.login_confirmed);
        assert_eq!(rot.last_version_oid.as_deref(), Some("aaa"));
    }

    /// A working login whose fetch was never heard back from is still the node's login: the lost
    /// fetch counts against the limits, and only a refusal forgets it (ADR-210 decision 20).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_lost_fetch_does_not_forget_a_working_login(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-05", 5, None).await;
        let login = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        assert!(repo
            .put(node, &on(BackupInput::Ssh, Some("ios")), true)
            .await
            .expect("put"));
        let cutoff = || Utc::now() - chrono::TimeDelta::minutes(10);
        assert!(repo
            .dispatch(node, login, Protocol::Ssh, Utc::now(), cutoff())
            .await
            .expect("dispatch"));
        repo.record_result(node, AttemptOutcome::Success, Some("aaa"))
            .await
            .expect("record");
        assert!(repo
            .dispatch(node, login, Protocol::Ssh, Utc::now(), cutoff())
            .await
            .expect("dispatch"));
        let lost = repo
            .record_result(node, AttemptOutcome::Lost, None)
            .await
            .expect("record")
            .expect("configured");
        assert_eq!(lost.credential_id, Some(login));
        assert!(lost.outcome.is_login_failure(), "it counts");
        let (_, rot) = repo
            .get_with_rotation(node)
            .await
            .expect("get")
            .expect("row");
        assert!(rot.login_confirmed, "nobody refused it");
        assert_eq!(rot.requested_at, None);
    }

    /// Each attempt records the protocol it went over, a working login keeps its protocol, and a
    /// node that forgets its login starts again from SSH (ADR-242).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_attempt_records_its_protocol_and_a_working_login_keeps_it(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-06", 6, None).await;
        let login = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        assert!(repo
            .put(node, &on(BackupInput::SshThenTelnet, Some("ios")), true)
            .await
            .expect("put"));
        let cutoff = || Utc::now() - chrono::TimeDelta::minutes(10);
        async fn rot_of(repo: &ConfigBackupRepo, node: Uuid) -> Rotation {
            repo.get_with_rotation(node)
                .await
                .expect("get")
                .expect("row")
                .1
        }
        assert_eq!(
            rot_of(&repo, node).await.try_input,
            None,
            "a new node starts from SSH"
        );

        assert!(repo
            .dispatch(node, login, Protocol::Ssh, Utc::now(), cutoff())
            .await
            .expect("dispatch"));
        let silent = repo
            .record_result(node, AttemptOutcome::Unreachable, None)
            .await
            .expect("record")
            .expect("configured");
        assert_eq!(silent.input, Some(Protocol::Ssh));
        // A result nobody asked for cannot be tied to the protocol on the row either.
        let late = repo
            .record_result(node, AttemptOutcome::AuthFailed, None)
            .await
            .expect("record")
            .expect("configured");
        assert_eq!((late.credential_id, late.input), (None, None));

        assert!(repo
            .dispatch(node, login, Protocol::Telnet, Utc::now(), cutoff())
            .await
            .expect("dispatch"));
        assert_eq!(
            repo.outstanding(cutoff()).await.expect("outstanding")[0].input,
            Some(Protocol::Telnet),
            "a fetch out counts with the protocol it was handed"
        );
        repo.record_result(node, AttemptOutcome::Success, Some("aaa"))
            .await
            .expect("record");
        let after = rot_of(&repo, node).await;
        assert!(after.login_confirmed);
        assert_eq!(
            after.try_input,
            Some(Protocol::Telnet),
            "it works over telnet"
        );
        let read = repo.attempts_of(node, 10).await.expect("attempts");
        assert_eq!(
            read.iter().map(|a| a.input).collect::<Vec<_>>(),
            vec![Some(Protocol::Telnet), None, Some(Protocol::Ssh)]
        );

        repo.restart_round(node).await.expect("restart");
        assert_eq!(
            rot_of(&repo, node).await.try_input,
            Some(Protocol::Telnet),
            "a new pass keeps what works"
        );
        assert!(repo.forget_login(node).await.expect("forget"));
        assert_eq!(
            rot_of(&repo, node).await.try_input,
            None,
            "searching again starts from SSH"
        );
    }

    /// ADR-210 decision 102: one silent answer since the run began is asked again, nothing else is.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_device_silent_once_in_the_run_is_due_a_second_try(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let login = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        let at = |m: i64| DateTime::from_timestamp(1_700_000_000 + m * 60, 0).expect("time");
        /// Minutes from the run's start, and how the attempt ended.
        type Tries = &'static [(i64, AttemptOutcome)];
        let cases: [(&str, Tries, bool); 7] = [
            (
                "still-searching",
                &[(5, AttemptOutcome::Unreachable)],
                false,
            ),
            ("silent", &[(5, AttemptOutcome::Unreachable)], true),
            ("silent-late", &[(50, AttemptOutcome::Unreachable)], false),
            (
                "silent-twice",
                &[
                    (1, AttemptOutcome::Unreachable),
                    (5, AttemptOutcome::Unreachable),
                ],
                false,
            ),
            ("refused", &[(5, AttemptOutcome::AuthFailed)], false),
            ("worked", &[(5, AttemptOutcome::Success)], false),
            (
                "silent-yesterday-too",
                &[
                    (-60, AttemptOutcome::Unreachable),
                    (5, AttemptOutcome::Unreachable),
                ],
                true,
            ),
        ];
        let mut want = Vec::new();
        for (i, (name, attempts, due)) in cases.iter().enumerate() {
            let last = u8::try_from(20 + i).expect("small");
            let node = crate::pgtest::node(&pool, name, last, None).await;
            repo.put(node, &on(BackupInput::Ssh, Some("ios")), true)
                .await
                .expect("put");
            sqlx::query(
                "UPDATE node_config_backup SET credential_id = $2, login_confirmed = $3 \
                 WHERE node_id = $1",
            )
            .bind(node)
            .bind(login)
            .bind(*name != "still-searching")
            .execute(&pool)
            .await
            .expect("login");
            for (m, outcome) in *attempts {
                sqlx::query(
                    "INSERT INTO config_backup_attempts (node_id, credential_id, outcome, at) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(node)
                .bind(login)
                .bind(outcome.as_str())
                .bind(at(*m))
                .execute(&pool)
                .await
                .expect("attempt");
            }
            if *due {
                want.push(node);
            }
        }
        let mut got = repo.silent_once(at(0), at(10)).await.expect("read");
        got.sort_unstable();
        want.sort_unstable();
        assert_eq!(got, want);
    }

    /// ADR-242 decision 12: only a node seen gone comes back, and once per absence.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_comes_back_only_after_it_was_seen_gone(pool: PgPool) {
        async fn rot_of(repo: &ConfigBackupRepo, node: Uuid) -> Rotation {
            repo.get_with_rotation(node)
                .await
                .expect("get")
                .expect("row")
                .1
        }
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-09", 9, None).await;
        let other = crate::pgtest::node(&pool, "sw-10", 10, None).await;
        let cfg = on(BackupInput::Ssh, Some("ios"));
        repo.put(node, &cfg, true).await.expect("put");
        repo.put(other, &cfg, true).await.expect("put");
        let at = |s: i64| DateTime::from_timestamp(1_700_000_000 + s, 0).expect("time");

        repo.note_presence(&[], &[node], at(0)).await.expect("note");
        assert_eq!(rot_of(&repo, node).await.came_back_at, None, "never gone");

        repo.note_presence(&[node], &[], at(1)).await.expect("note");
        let gone = rot_of(&repo, node).await;
        assert!(gone.seen_down);
        assert_eq!(gone.came_back_at, None);

        repo.note_presence(&[], &[node], at(2)).await.expect("note");
        repo.note_presence(&[], &[node], at(3)).await.expect("note");
        let back = rot_of(&repo, node).await;
        assert!(!back.seen_down);
        assert_eq!(back.came_back_at, Some(at(2)), "the moment it came back");

        repo.note_presence(&[node], &[], at(4)).await.expect("note");
        assert_eq!(
            rot_of(&repo, node).await.came_back_at,
            Some(at(2)),
            "going again keeps the last return"
        );
        let untouched = rot_of(&repo, other).await;
        assert!(!untouched.seen_down && untouched.came_back_at.is_none());
    }

    /// "Try now" lasts for the pass it was pressed in: a new pass, however it starts, is held by the
    /// shared limit again, and so is a node whose login worked or that was switched off (ADR-240
    /// decision 18).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_lifted_limit_ends_with_its_pass(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-08", 8, None).await;
        let login = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        let cfg = on(BackupInput::Ssh, Some("ios"));
        repo.put(node, &cfg, true).await.expect("put");
        let lifted = || async {
            repo.get_with_rotation(node)
                .await
                .expect("get")
                .expect("row")
                .1
                .limit_lifted_at
                .is_some()
        };
        let lift = || async {
            repo.lift_limit(&[node]).await.expect("lift");
            assert!(lifted().await);
        };

        lift().await;
        repo.put(node, &cfg, false).await.expect("put");
        assert!(lifted().await, "saving without a new pass keeps it");
        repo.put(node, &cfg, true).await.expect("put");
        assert!(!lifted().await, "saved with a new pass");
        lift().await;
        repo.restart_round(node).await.expect("restart");
        assert!(!lifted().await, "a new pass");
        lift().await;
        repo.restart_unconfirmed_rounds().await.expect("restart");
        assert!(!lifted().await, "a CLI login changed");
        lift().await;
        repo.forget_login(node).await.expect("forget");
        assert!(!lifted().await, "searched again");
        lift().await;
        repo.end_search(node).await.expect("end");
        assert!(!lifted().await, "every login failed");

        lift().await;
        let now = Utc::now();
        repo.dispatch(node, login, Protocol::Ssh, now, now)
            .await
            .expect("dispatch");
        repo.record_result(node, AttemptOutcome::Success, None)
            .await
            .expect("record");
        assert!(!lifted().await, "a login works");
        repo.lift_limit(&[node]).await.expect("lift");
        assert!(!lifted().await, "nothing to lift once one works");
        sqlx::query("DELETE FROM credentials WHERE id = $1")
            .bind(login)
            .execute(&pool)
            .await
            .expect("delete");
        repo.lift_limit(&[node]).await.expect("lift");
        assert!(
            lifted().await,
            "its login was deleted, so it looks for another"
        );

        repo.forget_login(node).await.expect("forget");
        assert!(!lifted().await);
        lift().await;
        let off = NodeConfigBackup {
            enabled: false,
            ..cfg.clone()
        };
        repo.put(node, &off, false).await.expect("put");
        assert!(!lifted().await, "switched off");
    }

    /// Old attempts go, but how each login ended in the search that found the working one stays: the
    /// Config tab would otherwise call a refused login untried after a month. A node still looking
    /// keeps nothing old.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn pruning_keeps_how_each_login_ended_for_a_node_that_works(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let refused = crate::pgtest::credential(&pool, "ops-1", "cli_login").await;
        let good = crate::pgtest::credential(&pool, "ops-2", "cli_login").await;
        let works = crate::pgtest::node(&pool, "sw-08", 8, None).await;
        let looking = crate::pgtest::node(&pool, "sw-09", 9, None).await;
        for node in [works, looking] {
            repo.put(node, &on(BackupInput::Ssh, Some("ios")), true)
                .await
                .expect("put");
        }
        sqlx::query(
            "UPDATE node_config_backup SET round_started_at = now() - interval '40 days', \
               login_confirmed = (node_id = $1), credential_id = $2",
        )
        .bind(works)
        .bind(good)
        .execute(&pool)
        .await
        .expect("round");
        for (node, login, outcome, days) in [
            (works, refused, "other", 45),
            (works, refused, "lost", 39),
            (works, refused, "auth_failed", 38),
            (works, good, "success", 37),
            (works, good, "success", 1),
            (looking, refused, "auth_failed", 38),
        ] {
            sqlx::query(
                "INSERT INTO config_backup_attempts (node_id, credential_id, outcome, at) \
                 VALUES ($1, $2, $3, now() - make_interval(days => $4))",
            )
            .bind(node)
            .bind(login)
            .bind(outcome)
            .bind(days)
            .execute(&pool)
            .await
            .expect("attempt");
        }
        assert_eq!(repo.prune_attempts().await.expect("prune"), 4);
        let mut left: Vec<_> = repo
            .login_results(works)
            .await
            .expect("results")
            .into_iter()
            .map(|a| (a.credential_id, a.outcome))
            .collect();
        left.sort_by_key(|(c, _)| *c != Some(refused));
        assert_eq!(
            left,
            [
                (Some(refused), AttemptOutcome::AuthFailed),
                (Some(good), AttemptOutcome::Success),
            ]
        );
        assert!(repo.login_results(looking).await.expect("none").is_empty());
    }

    /// A device that stops answering does not hide that it had refused a login, in this pass only;
    /// after a success, and for a login with nothing else on record, "no answer" is the news.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn no_answer_does_not_hide_how_a_login_had_failed(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-10", 10, None).await;
        repo.put(node, &on(BackupInput::SshThenTelnet, Some("ios")), true)
            .await
            .expect("put");
        sqlx::query("UPDATE node_config_backup SET round_started_at = now() - interval '1 hour'")
            .execute(&pool)
            .await
            .expect("round");
        // Minutes ago, oldest first. The pass started 60 minutes ago.
        let cases = [
            (
                "refused",
                vec![("auth_failed", 30), ("unreachable", 10)],
                AttemptOutcome::AuthFailed,
            ),
            (
                "silent-twice",
                vec![("other", 30), ("unreachable", 20), ("unreachable", 10)],
                AttemptOutcome::Other,
            ),
            (
                "last-pass",
                vec![("auth_failed", 90), ("unreachable", 10)],
                AttemptOutcome::Unreachable,
            ),
            (
                "worked",
                vec![("auth_failed", 30), ("success", 20), ("unreachable", 10)],
                AttemptOutcome::Unreachable,
            ),
            (
                "silent",
                vec![("unreachable", 10)],
                AttemptOutcome::Unreachable,
            ),
            (
                "refused-after",
                vec![("unreachable", 30), ("auth_failed", 10)],
                AttemptOutcome::AuthFailed,
            ),
        ];
        let mut want = Vec::new();
        for (name, attempts, shown) in cases {
            let login = crate::pgtest::credential(&pool, name, "cli_login").await;
            want.push((name, login, shown));
            for (outcome, minutes) in attempts {
                sqlx::query(
                    "INSERT INTO config_backup_attempts (node_id, credential_id, outcome, at) \
                     VALUES ($1, $2, $3, now() - make_interval(mins => $4))",
                )
                .bind(node)
                .bind(login)
                .bind(outcome)
                .bind(minutes)
                .execute(&pool)
                .await
                .expect("attempt");
            }
        }
        let results = repo.login_results(node).await.expect("results");
        assert_eq!(results.len(), want.len(), "one per login");
        for (name, login, shown) in want {
            let got = results.iter().find(|a| a.credential_id == Some(login));
            assert_eq!(got.map(|a| a.outcome), Some(shown), "{name}");
        }
    }

    /// Each login says how it ended over SSH and over telnet, a try recorded without a protocol
    /// counts for SSH, pruning keeps both, and the log pages through every try once (ADR-242
    /// decision 10).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn each_login_says_how_it_ended_over_each_protocol(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-11", 11, None).await;
        let login = crate::pgtest::credential(&pool, "ops", "cli_login").await;
        repo.put(node, &on(BackupInput::SshThenTelnet, Some("ios")), true)
            .await
            .expect("put");
        sqlx::query(
            "UPDATE node_config_backup SET round_started_at = now() - interval '90 days', \
               login_confirmed = true, credential_id = $1",
        )
        .bind(login)
        .execute(&pool)
        .await
        .expect("round");
        for (outcome, input, days) in [
            ("other", None, 50),
            ("auth_failed", Some("ssh"), 45),
            ("unreachable", Some("ssh"), 44),
            ("other", Some("telnet"), 43),
            ("success", Some("telnet"), 42),
            ("success", Some("telnet"), 1),
        ] {
            sqlx::query(
                "INSERT INTO config_backup_attempts (node_id, credential_id, outcome, input, at) \
                 VALUES ($1, $2, $3, $4, date_trunc('day', now()) - make_interval(days => $5))",
            )
            .bind(node)
            .bind(login)
            .bind(outcome)
            .bind(input)
            .bind(days)
            .execute(&pool)
            .await
            .expect("attempt");
        }
        let results = || async {
            repo.login_results(node)
                .await
                .expect("results")
                .into_iter()
                .map(|a| (a.input, a.outcome))
                .collect::<Vec<_>>()
        };
        let want = [
            (Some(Protocol::Ssh), AttemptOutcome::AuthFailed),
            (Some(Protocol::Telnet), AttemptOutcome::Success),
        ];
        assert_eq!(results().await, want);

        let mut seen = Vec::new();
        let mut before = None;
        loop {
            let page = repo.attempts_page(node, before, 4).await.expect("page");
            let Some((id, last)) = page.last() else { break };
            before = Some((last.at, *id));
            seen.extend(page.into_iter().map(|(_, a)| a.outcome.as_str()));
        }
        assert_eq!(
            seen,
            [
                "success",
                "success",
                "other",
                "unreachable",
                "auth_failed",
                "other"
            ]
        );

        repo.prune_attempts().await.expect("prune");
        assert_eq!(
            results().await.last(),
            Some(&(Some(Protocol::Telnet), AttemptOutcome::Success))
        );
        assert!(
            results()
                .await
                .iter()
                .any(|(p, _)| *p == Some(Protocol::Ssh)),
            "how SSH ended is kept beside a newer telnet try"
        );
    }

    /// A second dispatch while one is out changes nothing, and the one out counts as an attempt
    /// and keeps oxidized's node list from being read again.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn one_fetch_at_a_time_and_it_counts_until_answered(pool: PgPool) {
        let repo = ConfigBackupRepo::new(pool.clone());
        let node = crate::pgtest::node(&pool, "sw-04", 4, None).await;
        let a = crate::pgtest::credential(&pool, "ops-a", "cli_login").await;
        let b = crate::pgtest::credential(&pool, "ops-b", "cli_login").await;
        assert!(repo
            .put(node, &on(BackupInput::Ssh, Some("ios")), true)
            .await
            .expect("put"));
        let now = Utc::now();
        let cutoff = now - chrono::TimeDelta::minutes(10);
        assert!(!repo.any_outstanding(cutoff).await.expect("idle"));
        assert!(repo
            .dispatch(node, a, Protocol::Ssh, now, cutoff)
            .await
            .expect("first"));
        assert!(repo.any_outstanding(cutoff).await.expect("busy"));
        assert!(!repo
            .dispatch(node, b, Protocol::Ssh, now, cutoff)
            .await
            .expect("second"));
        let out = repo.outstanding(cutoff).await.expect("outstanding");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].credential_id, Some(a));
        assert!(out[0].outcome.is_login_failure());
    }
}
