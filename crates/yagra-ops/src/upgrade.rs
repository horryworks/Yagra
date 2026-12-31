// SPDX-License-Identifier: AGPL-3.0-only
//! How far this deployment can move — the read half of ADR-050.
//!
//! Yagra could always go forward and could never answer "can I go back?". ADR-017 made upgrade
//! safety a top-tier policy and ADR-040 delivered the *don't lose data* half; this is the start of
//! the other half, and the question it answers first is the one an operator asks before pressing
//! anything: **if this goes wrong, can I return to the version I am on now?**
//!
//! The answer is a floor, not a flag. Migration 0078 gives every migration that narrows the schema
//! a place to declare the oldest core that can still run afterwards, and *saying nothing means
//! reversible* — which is the truth for all 77 migrations that predate it. The floor for a whole
//! database is then the highest declared `min_core` among the rows that have actually been applied
//! to it, which is why [`UpgradeRepo::schema_state`] joins `schema_compat` against
//! `_sqlx_migrations` rather than reading either alone: a floor declared by a migration this
//! database never received does not bind it.
//!
//! ⚠️ The comparison happens in Rust, never in SQL. `max(min_core)` over text puts `0.2.10` before
//! `0.2.9`, and this is the one value in the system that must not be subtly wrong — it decides
//! whether the WebUI offers a rollback button.

use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;
use sqlx::{PgPool, Row};

use yagra_base::atomic_file::write_atomically;

/// How long the fleet-wide maintenance window opened for an upgrade's restart may last.
///
/// **Bounded when it opens *and* closed when the run ends** (ADR-050 decision 12). core is
/// restarted by the operation it requested, so the process that opens the window is never the one
/// that could close it — the core that comes back does that, in
/// [`UpgradeRepo::settle_finished_run`]. This bound is the backstop for the run that never reports
/// at all, and while it holds the engine judges nothing fleet-wide (ADR-160) — so shorter is safer.
///
/// Five minutes since ADR-050 Inc.9 (decision 30, the user's choice; it was 900). The window no
/// longer opens at the click but when the run reaches its restart step
/// ([`UpgradeRepo::open_window_before_restart`]), so all it has to cover is the recreate and the
/// verify: measured at 24 seconds on the test server and under two minutes on a PoC deployment.
/// The fifteen minutes it used to be was spent on the backup instead — 40 minutes there, so the
/// window expired 26 minutes before anything restarted. A release whose migration outlasts this
/// alerts a little at the restart, which is the better side of the trade.
pub const MAINTENANCE_WINDOW_SECS: i64 = 300;

/// How long [`UpgradeRepo::settle_finished_run`] waits for the run that replaced this process to
/// report an outcome.
///
/// Kept apart from [`MAINTENANCE_WINDOW_SECS`] since ADR-050 Inc.9 (decision 30): the window's
/// bound became five minutes, but the audit row this watch writes is just as true after that, and
/// the updater's own verify waits up to five minutes for core before it reports.
const SETTLE_WATCH_SECS: u64 = 900;

/// How often [`UpgradeRepo::settle_finished_run`] re-reads `status.json` while a run is in flight.
const RUN_WATCH_TICK: Duration = Duration::from_secs(5);

/// The file core writes into the hand-off directory once it has opened the restart window, holding
/// the run's id (ADR-050 Inc.9, decision 29). The updater waits for it before recreating anything.
///
/// ⚠️ The updater spells this name in `docker-compose.deploy.yml`;
/// `tests::the_updater_waits_for_the_restart_window_before_it_recreates` pins the two together.
pub const RESTART_WINDOW_FILE: &str = "restart-window";

/// How often [`UpgradeRepo::open_window_before_restart`] reads `status.json`. One second, not
/// [`RUN_WATCH_TICK`]: the updater waits at most 20 seconds for the answer.
const RESTART_WATCH_TICK: Duration = Duration::from_secs(1);

/// How long the updater may take to pick the request up before the restart watch gives up on it.
const RESTART_WATCH_UNCLAIMED: Duration = Duration::from_secs(300);

/// The longest a run may take to reach its restart step before the watch gives up. A metrics copy
/// has been measured at 40 minutes; this only has to stop a watch that would otherwise never end.
const RESTART_WATCH_MAX: Duration = Duration::from_secs(12 * 60 * 60);

/// The request-file format version core writes and the updater checks (ADR-050 decision 14).
///
/// ⚠️ Not the bus version field `backlog.md` bans reintroducing. That one was written on every
/// message and read nowhere; this one is *branched on*, and it has to be, because the updater
/// container is the one component an upgrade does not replace — a new core paired with an old
/// updater is structural rather than a rollout window. An updater that does not recognise the
/// schema refuses and says why, instead of half-executing a request it misread.
///
/// Adding a *command* did not need a bump, and that is the property to preserve: the updater
/// matches the command against a closed list and refuses anything else by name, so an updater older
/// than [`Command::Bundle`] answers "unsupported command" rather than misreading it. A bump is for
/// a change to the *shape* of the file, where an old updater would read the wrong value out of a
/// line it thinks it understands.
pub const REQUEST_SCHEMA: u32 = 1;

/// Ceiling on an uploaded image archive unless `YAGRA_UPGRADE_BUNDLE_MAX_BYTES` overrides it.
///
/// Three release images saved together come to roughly a gigabyte, so this is not a working limit —
/// it is the one that catches the wrong file being dragged into the browser before it fills the
/// filesystem PostgreSQL is on.
pub const DEFAULT_BUNDLE_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// How stale the updater's heartbeat may be before it is reported as stopped rather than ready.
///
/// A multiple of its own check interval rather than a constant, so a deployment that checks for new
/// versions daily is not declared dead every hour. Three intervals tolerates one missed cycle plus
/// the run itself.
const HEARTBEAT_STALE_AFTER: u32 = 3;

/// The oldest core version that can still run this database, and which migration decided that.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct CompatFloor {
    /// Oldest core version that can start against this schema, as bare semver (`"0.3.0"`).
    pub min_core: String,
    /// Why that migration narrowed the schema.
    pub reason: String,
    /// The migration that imposed the floor.
    pub since_version: i64,
}

/// What this database's migration history says about itself.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct SchemaState {
    /// How many migrations have been applied.
    pub applied_count: i64,
    /// The newest applied migration version; `null` only on a database with none.
    pub latest_version: Option<i64>,
    /// The binding compatibility floor, or `null` when every applied migration is reversible.
    pub compat: Option<CompatFloor>,
}

/// The updater sidecar's heartbeat (`current.json`), written every check cycle.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub struct UpdaterHeartbeat {
    /// Unix seconds when the sidecar last wrote this file.
    pub written_at: i64,
    /// The image repository the sidecar is pinned to. Fixed by the host, not settable over the API.
    pub repo: String,
    /// How often the sidecar re-checks for new versions, in seconds.
    pub check_interval_secs: u64,
    /// Whether the sidecar will install an uploaded image archive (`YAGRA_UPGRADE_ALLOW_BUNDLE`).
    ///
    /// Declared by the sidecar, never decided here. That is the whole point of the gate: an archive
    /// is the one path that can put an image core never named onto the host, so it is opened by
    /// editing the host's compose file and by nothing reachable over the API. `#[serde(default)]`
    /// makes an updater too old to know the field read as `false`, which is the safe direction.
    #[serde(default)]
    pub allow_bundle: bool,
    /// Whether the sidecar saw the operator's switch turned off on its last pass.
    ///
    /// Reported rather than assumed, for the same reason as `allow_bundle`: core stores the setting
    /// but the sidecar is what acts on it, so this is the sidecar confirming it read the same
    /// answer. A disagreement between this and the stored value means the two have not converged
    /// yet — at most one beat.
    #[serde(default)]
    pub paused: bool,
    /// Poller ids in the updater's own compose project — the ones this deployment's upgrade
    /// recreates on its way past (ADR-051).
    ///
    /// `None` from an updater too old to report it, and that distinction is load-bearing: core
    /// cannot otherwise tell a co-located poller from a remote one, so guessing would either invent
    /// a "1 poller will be left behind" warning on the commonest deployment shape there is, or
    /// block its upgrades on a version skew that resolves itself inside the same run.
    #[serde(default)]
    pub local_pollers: Option<Vec<String>>,
    /// Whether this sidecar understands [`Command::Relocate`] (ADR-121 decision 5).
    ///
    /// Declared rather than assumed, and `#[serde(default)]` so an updater too old to know the
    /// field reads as `false` — the safe direction, and the *only* safe direction here. An older
    /// sidecar does not ignore a command it has never heard of: it writes a rejection into
    /// `status.json`, which is the upgrade screen's file. So a core that asked anyway would dirty
    /// the upgrade page with a failure about a different feature and then wait forever for a
    /// `relocation.json` nothing is going to write.
    #[serde(default)]
    pub relocate: bool,
    /// Whether this sidecar understands [`Command::Sflow`] (ADR-278 decision 3).
    ///
    /// Declared for the same reason as [`Self::relocate`]: an older sidecar writes a rejection
    /// into `status.json` for a command it does not know, so core asks only one that says it can.
    #[serde(default)]
    pub sflow: bool,
    /// Whether this sidecar understands [`Command::Netflow`] (ADR-278 Inc.2), declared for the same
    /// reason as [`Self::sflow`].
    #[serde(default)]
    pub netflow: bool,
    /// Whether this sidecar's [`Command::Bus`] knows the `restart` mode (ADR-065 Inc.11), declared
    /// for the same reason as [`Self::sflow`]: an older one refuses the mode by name.
    #[serde(default)]
    pub bus_restart: bool,
    /// Whether this sidecar understands [`Command::ApiPort`] (ADR-044 Inc.4), declared for the same
    /// reason as [`Self::sflow`].
    #[serde(default)]
    pub api_port: bool,
}

/// What core is asking the updater to do.
///
/// A closed set, because the value crosses into a container holding the Docker socket. The updater
/// compares it against these exact tokens and refuses anything else by name — including a command
/// newer than itself, which is why adding one needs no [`REQUEST_SCHEMA`] bump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Fetch the release from the registry and install it.
    Apply,
    /// Install from an image archive already uploaded to the shared volume (ADR-050 Increment 3).
    Bundle,
    /// Re-read the registry's tag list now, instead of waiting for the sidecar's own clock.
    ///
    /// The only command that changes nothing: it installs no image, restarts no container, and
    /// carries no argument at all. It exists because the automatic check runs every 24 hours by
    /// default, and the moment an operator most wants the list is the hour a release is published —
    /// which is exactly when it is guaranteed to be stale.
    Refresh,
    /// Turn acceptance of remote-site pollers on or off (ADR-065): rewrite the allow-listed bus
    /// variables in the host's `.env` and recreate `nats`, `core` and `poller` from them.
    /// Its third mode, `restart` (ADR-065 Inc.11), changes no variable and only recreates them, so
    /// that `nats` reads the certificate stored since it started.
    ///
    /// The only command that installs no image. It is here rather than in a mechanism of its own
    /// because the capability it needs — write a file in the deployment directory and run
    /// `docker compose up -d` — is *exactly* what this sidecar already holds and what core
    /// deliberately does not (ADR-040/ADR-044 both refused core the socket). A second path to the
    /// same privilege would be a second thing to audit.
    ///
    /// ⚠️ It carries extra fields the other commands do not (`bus_mode`, and two passwords when
    /// enabling), which is why [`UpgradeRepo::request_with`] exists. That is **not** a schema bump:
    /// an updater too old to know this command refuses it by name before reading anything else, so
    /// no old updater ever sees the extra lines. See [`REQUEST_SCHEMA`].
    Bus,
    /// Build a relocation archive of this whole deployment, and — unless the mode says otherwise —
    /// SSH it to a bare Linux host and restore it there (ADR-121).
    ///
    /// Here for the same reason as [`Command::Bus`]: the capability it needs is the socket, the
    /// deployment directory and the volumes, which is exactly what this sidecar already holds and
    /// what core deliberately does not. It is the only command whose report is **not**
    /// `status.json` — it writes `relocation/relocation.json`, so a relocation can never be
    /// mistaken for an upgrade by the screen watching either one.
    ///
    /// ⚠️ It carries the most extra fields of any command (mode, four option flags, and the SSH
    /// target), and it carries **no secret at all**: the SSH password, key and sudo password are
    /// written by core as 0600 files under `relocation/secret/` before the request appears, and
    /// the sidecar passes them on as files. See [`crate::relocation`].
    Relocate,
    /// Open or close sFlow reception (ADR-278): rewrite `YAGRA_SFLOW_BIND` and
    /// `YAGRA_SFLOW_PUBLISH` in the host's `.env` and recreate `poller` from them.
    ///
    /// Here for the same reason as [`Command::Bus`]: it needs the deployment directory and the
    /// socket, which this sidecar holds and core does not. It carries one extra field,
    /// `reception_mode` (`on` / `off`); the keys it writes are fixed in the sidecar.
    Sflow,
    /// Open or close NetFlow / IPFIX reception (ADR-278 Inc.2): rewrite `YAGRA_FLOW_BIND` and
    /// `YAGRA_FLOW_PUBLISH` and recreate `poller`. The same procedure as [`Command::Sflow`], with
    /// the opposite defaults: the composition leaves NetFlow open, so "off" is what gets written.
    Netflow,
    /// Open or close core's plain HTTP port (ADR-044 Inc.4): rewrite `YAGRA_API_BIND` and recreate
    /// `core`. The same procedure and the same extra field as [`Command::Sflow`].
    ApiPort,
}

impl Command {
    /// The token written into the request file.
    ///
    /// ⚠️ A new variant also belongs in `tests::COMMANDS` below, which is what pins this list to
    /// the shell sidecar's own accept list. Rust cannot enumerate variants, so that array is
    /// hand-written — the same arrangement as `repo.rs`'s grandfathered-migration table.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Bundle => "bundle",
            Self::Refresh => "refresh",
            Self::Bus => "bus",
            Self::Relocate => "relocate",
            Self::Sflow => "sflow",
            Self::Netflow => "netflow",
            Self::ApiPort => "api-port",
        }
    }

    /// Whether this command names a release to act on.
    ///
    /// Exhaustive on purpose: [`UpgradeRepo::request`] is the last thing between an HTTP request and
    /// a file a root-privileged container reads, and it refuses to write a tagless request for a
    /// command that needs one. A new variant therefore cannot be added without deciding this.
    #[must_use]
    pub fn needs_tag(self) -> bool {
        match self {
            Self::Apply | Self::Bundle => true,
            // None of the three names a release: `refresh` re-reads the registry's tag list, `bus`
            // rewrites this deployment's own bus variables and recreates it at the version it is
            // already running, and `relocate` copies this deployment to another host at the
            // version it is already running (ADR-121 decision 6 — the archive pins the tag it
            // found, it never chooses one).
            // `sflow` and `netflow` recreate the poller at the version it is already running
            // (ADR-278), and `api-port` does the same to core.
            Self::Refresh
            | Self::Bus
            | Self::Relocate
            | Self::Sflow
            | Self::Netflow
            | Self::ApiPort => false,
        }
    }
}

/// Why an image-archive upload could not be staged.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// No hand-off volume, so there is no updater to hand an archive to.
    #[error("the upgrade mechanism is not enabled")]
    Disabled,
    /// Not an id this core minted — which is also what makes the staged file name a name.
    #[error("invalid run id")]
    BadRunId,
    /// Past the byte cap.
    #[error("the archive is larger than the {cap}-byte limit")]
    TooLarge {
        /// The limit that was passed.
        cap: u64,
    },
    /// The filesystem refused. The cause is kept for the log and deliberately out of `Display`,
    /// which is what an API client would be shown (security.md).
    #[error("could not stage the archive")]
    Io(#[from] std::io::Error),
}

/// One release the sidecar found, with the digests it resolved.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub struct AvailableRelease {
    /// The release tag (`v0.2.2`).
    pub tag: String,
    /// Resolved image digest for `yagra-core` at that tag; `null` when it could not be resolved.
    #[serde(default)]
    pub core_digest: Option<String>,
}

/// Which way a release would move this deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OfferDirection {
    /// Newer than what is running.
    Upgrade,
    /// Older than what is running.
    Rollback,
}

/// Why a release cannot be installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OfferBlock {
    /// Older than the compatibility floor: that binary cannot start against this schema at all.
    BelowFloor,
    /// Neither the tag nor the floor could be read as a version, so nothing can be promised.
    Unknown,
    /// A poller this upgrade will **not** carry would be left more than one release behind the
    /// target, and the bus only promises N/N-1 (ADR-050 decision 8, ADR-017).
    ///
    /// Until v0.2.3 that constraint existed only in prose, so the jump it called dangerous was
    /// exactly as pressable as any other. Note what it does *not* block: a poller that upgrades in
    /// the same operation is never a reason to refuse, because its skew never outlives the run.
    PollersBehind,
}

/// A site updater's last word about an upgrade, as this API reports it.
///
/// A DTO rather than `yagra_bus::UpgradeReport` served straight through, for two reasons that point
/// the same way. `yagra-bus` has no `utoipa` dependency and should not grow one to describe a
/// screen; and the wire type carries the site's `run_id`, which is core's internal correlation
/// handle and nothing a page can do anything with.
///
/// `message` is **site-authored text**. It is rendered as a string and never used as a key.
// Why it lives in this module rather than in `api/pollers.rs`, where it started: **two screens read
// it** — the poller list, and the rows of the align card that names the sites a press is about to
// move (ADR-051 Inc.4). Both reach it through `PollerBuild`, which is this module's vocabulary, so
// leaving it at the API edge would have meant a domain type importing the edge's, the one direction
// the layering does not allow. This stays in `//`: a `///` on a `ToSchema` is published verbatim to
// API clients, and where a Rust type sits in this repository is not a fact about the API.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct PollerUpgradeProgress {
    /// Which half of the upgrade the site is in.
    command: UpgradeProgressCommand,
    /// How it is going.
    state: UpgradeProgressState,
    /// Where in the command it is: `pull`, `compose`, `verify`, `start`. Free text on purpose — it
    /// is shown as a detail, never keyed on, so a site updater may add a step without this core
    /// needing a name for it.
    step: String,
    /// A sentence for the operator, written at the site.
    message: String,
}

// An enum rather than a string because the WebUI builds a `t()` key from it
// (`pollers.upgradeStep.<command>`), which is the shape `extensibility.md` §4 is about: a raw
// string gives a union nothing iterates, so a new variant reaches the operator as a raw key with
// EN/JA parity still passing. `web/src/i18nEnumKeys.test.ts` carries its row.
//
// Moved out of the `///` in ADR-051 Inc.6, along with two written the same way that day. This type
// carries the note that says why (see `PollerUpgradeProgress`) and was violating it: a `///` on a
// `ToSchema` is published verbatim to API clients, and it named a test file and a gitignored rules
// document — neither of which a client can look at, and neither of which is a fact about the API.
/// Which half of an upgrade a site is in, as this API reports it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeProgressCommand {
    /// Fetching the image. The poller keeps polling throughout.
    Prefetch,
    /// Recreating the container. This is the outage.
    Apply,
    /// Something this core has no name for — an updater newer than it.
    Other,
}

/// How the half described by [`PollerUpgradeProgress`] is going.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpgradeProgressState {
    /// Still going. **The only one the page draws a badge for**: a finished report is what the
    /// version column already answers, and leaving it up reads as work still in flight.
    Running,
    /// Finished, and did what it said.
    Succeeded,
    /// Finished, and did not.
    Failed,
    /// Unrecognised — neither treated as done nor waited on.
    Unknown,
}

impl From<&yagra_bus::UpgradeReport> for PollerUpgradeProgress {
    fn from(r: &yagra_bus::UpgradeReport) -> Self {
        use yagra_bus::{UpgradeReportCommand as C, UpgradeReportState as S};
        Self {
            command: match r.command {
                C::Prefetch => UpgradeProgressCommand::Prefetch,
                C::Apply => UpgradeProgressCommand::Apply,
                C::Other => UpgradeProgressCommand::Other,
            },
            state: match r.state {
                S::Running => UpgradeProgressState::Running,
                S::Succeeded => UpgradeProgressState::Succeeded,
                S::Failed => UpgradeProgressState::Failed,
                S::Unknown => UpgradeProgressState::Unknown,
            },
            step: r.step.clone(),
            message: r.message.clone(),
        }
    }
}

/// One poller as the upgrade view needs to see it: what it runs, and whether it can replace itself.
#[derive(Debug, Clone)]
pub struct PollerBuild {
    /// Sanitized poller id.
    pub id: String,
    /// Pool it serves. Carried because a pool is the unit of coverage: the rolling upgrade takes one
    /// poller out at a time *per pool*, so whether that costs monitoring is a question about the
    /// pool and never about the poller (ADR-051 Inc.4 decision 19).
    pub pool: String,
    /// Version from its latest heartbeat, when it has reported one.
    pub version: Option<String>,
    /// It advertises `CAP_SELF_UPGRADE` — a site updater is deployed beside it and core can hand it
    /// the same release (ADR-051).
    pub self_upgrades: bool,
    /// It advertises `CAP_SITE_PREPARED` — the site updater beside it has declared that an apply
    /// will not damage this site (ADR-051 Inc.7).
    ///
    /// Carried separately from `self_upgrades` because the two are different containers answering
    /// different questions: that one says a sidecar is there to act, this one says acting is safe.
    /// A site can be the first without the second, and that combination is the whole reason this
    /// field exists — it is the one an upgrade destroys.
    pub site_prepared: bool,
    /// Whether core has heard from it recently enough to call it live.
    ///
    /// Carried rather than filtered at the call site: an upgrade may only act on a poller that is
    /// running, but the **screen** must still show one that is not — a site that died during its
    /// own upgrade used to vanish from the list, which read as "aligned" (ADR-051 Inc.6).
    pub online: bool,
    /// What its site updater last reported, when it carries one and has said anything.
    ///
    /// Carried on the *build* rather than looked up beside it, because every consumer that asks
    /// "which pollers are off this version" is the same one that then asks "and how is each one
    /// doing" — and a second lookup keyed by id is where the two answers get to disagree about
    /// which poller a row is.
    pub upgrade: Option<PollerUpgradeProgress>,
}

/// A poller a single press of Upgrade would leave on its current build.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct PollerLag {
    /// Sanitized poller id.
    pub id: String,
    /// What it is running now; `null` when it has never reported a version.
    pub version: Option<String>,
}

// An enum rather than a string because the WebUI builds a `t()` key from it: a union nothing
// iterates lets a new variant reach the operator as a raw key with EN/JA parity still passing.
// In `//` for the reason above — how the WebUI consumes a value is not a fact about the API.
/// Which kind of thing a row of the components list describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    /// core and the WebUI, which share a compose project and are replaced together.
    Core,
    /// A poller, co-located or at a remote site.
    Poller,
}

/// Why a component is not an ordinary, independently selectable row.
///
/// `null` is the common case. Every value here is rendered **in the row**, never in a tooltip: a
/// reason an operator can only reach by hovering is a reason a touch device never shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentReason {
    /// No site updater is deployed beside it, so it cannot replace itself.
    NoSiteUpdater,
    /// It shares core's compose project, so `docker compose up` replaces it with core. Not a
    /// refusal — it moves, it just cannot move *separately*.
    CoLocated,
    /// It is not on the bus. An upgrade acts on what is running, so nothing can be handed to it.
    Offline,
}

// Replaces the two types that answered the same question from opposite ends — one said which
// pollers an upgrade carried and which it stranded, the other said which were off core's build.
// Both were views of one table, and keeping them apart was two chances to disagree about which
// poller a row was. In `//`: what a type replaced is this repository's history, and the migration
// note an API client needs is the one in RELEASE_NOTES.
/// One row of the components list: something this deployment is made of, and what it runs.
///
/// **Deliberately does not say whether the row is already on the target.** That depends on which
/// release the operator picked, which this does not know; it is a string comparison the caller
/// makes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct ComponentRow {
    /// Sanitized poller id, or `core` for the core+WebUI row.
    pub id: String,
    /// Which kind of thing this is.
    pub kind: ComponentKind,
    /// The pool it serves; `null` for core, which serves none.
    pub pool: Option<String>,
    /// What it is running now, when it has reported a version.
    pub version: Option<String>,
    /// Whether an upgrade can move it at all. A `false` row is still listed — dropping it would
    /// read as "that poller is gone" rather than "that poller cannot come".
    pub upgradable: bool,
    /// Why it is not an ordinary row, or `null`.
    pub reason: Option<ComponentReason>,
    /// It shares core's compose project, so it follows core's own checkbox and cannot be
    /// unselected on its own.
    pub co_located: bool,
    /// It is **ahead** of this core, so moving it to core's build is a downgrade.
    ///
    /// Computed here and not in the WebUI on purpose: ordering versions is semver, where `0.2.10`
    /// comes after `0.2.9`, and this repository already keeps that comparison in one place because
    /// the other thing deciding from it is whether a rollback is allowed.
    pub moves_back: bool,
    /// How many live pollers this row's pool has, including this one; `0` for core.
    ///
    /// Carried so the caller can say **which pools go dark for the selection actually made**. It
    /// used to be a `dark_pools` field computed from "everything that could move", which stops
    /// being true the moment a row can be unchecked — and a warning that does not follow the
    /// checkboxes is worse than none, because it reads the same when it matters.
    pub live_in_pool: usize,
    /// Moving this component would carry it to a site that has not said an upgrade is safe there.
    ///
    /// A remote site replaces its own poller by running `docker compose` beside it. A site whose
    /// updater predates the fix for that operation resolves the poller's certificate mount against
    /// the wrong directory, and Docker creates the missing source **empty** rather than failing —
    /// so the replacement starts, has nothing to trust the bus with, and never comes back. Both
    /// ends report success, because the command exited 0.
    ///
    /// The site declares the opposite when it can, so `true` covers a site running an older
    /// updater, one whose updater is stopped, and one that has never said. All three call for the
    /// same thing before a press, and none of them may read as safe. `false` for anything an
    /// upgrade would not move on its own — this deployment's core, a poller sharing its compose
    /// project, one that is offline, and one with no site updater at all.
    ///
    /// Clearing it takes recreating the container that answers, which is not the same as
    /// replacing the file it was created from. An apply installs the site's new composition and
    /// then recreates `poller` **by name** — deliberately, because a bare `up -d` would destroy
    /// the updater running the apply — so a site can hold a current composition and a stale
    /// updater, and this stays `true` until that service is recreated. The cheap repair is
    /// therefore `up -d --force-recreate yagra-poller-updater` at the site; re-issuing the
    /// bundle is for a site whose composition is itself older than the fix. Setting
    /// `YAGRA_CERT_DIR` to an absolute path makes the next upgrade survivable and clears nothing
    /// here — deliberately, because the site is still on the old updater.
    pub needs_site_prep: bool,
    /// Its site updater's last word, or `null` when it has none or has never been asked.
    pub progress: Option<PollerUpgradeProgress>,
}

/// The id the core+WebUI row carries.
///
/// One spelling, because the WebUI matches on it **and** the request body's `pollers` list must
/// never be able to name it: core is moved by `include_core`, so a poller id colliding with this
/// would be a second, unaudited way to ask for a core upgrade.
pub const CORE_COMPONENT_ID: &str = "core";

/// The whole of what this deployment is made of, in a stable order (core first, then pollers by id).
///
/// `local` is the set the central updater reported from its own compose project — the only
/// trustworthy answer to "is this poller co-located", because nothing on the bus distinguishes a
/// poller sharing core's host from one at a remote site. `None` means it has not said; then no row
/// is marked co-located and a poller with no `CAP_SELF_UPGRADE` reads as `no_site_updater`, which
/// is exactly what the previous `manual` list did in that state.
///
/// ⚠️ **Offline pollers are included.** The previous types were built from live pollers only, so a
/// site that died during its own upgrade vanished from the screen and the deployment read as
/// aligned. A row that cannot be acted on is still a row an operator has to see.
#[must_use]
pub fn components(
    fleet: &[PollerBuild],
    local: Option<&[String]>,
    core_version: &str,
    core_upgradable: bool,
) -> Vec<ComponentRow> {
    let core = parse_version(core_version);
    let mut rows = vec![ComponentRow {
        id: CORE_COMPONENT_ID.to_owned(),
        kind: ComponentKind::Core,
        pool: None,
        version: Some(core_version.to_owned()),
        upgradable: core_upgradable,
        reason: None,
        co_located: false,
        moves_back: false,
        live_in_pool: 0,
        // core is this host, replaced by the updater that lives here. The hazard this names is a
        // remote site's, so the question does not arise.
        needs_site_prep: false,
        progress: None,
    }];
    let mut pollers: Vec<ComponentRow> = fleet
        .iter()
        .map(|p| {
            let co_located = local.is_some_and(|l| l.iter().any(|x| x == &p.id));
            // Ordered by what the operator can do about it: an offline site cannot be handed
            // anything whatever else is true of it, and being co-located outranks having no site
            // updater because it does not need one.
            let reason = if !p.online {
                Some(ComponentReason::Offline)
            } else if co_located {
                Some(ComponentReason::CoLocated)
            } else if p.self_upgrades {
                None
            } else {
                Some(ComponentReason::NoSiteUpdater)
            };
            ComponentRow {
                upgradable: p.online && (co_located || p.self_upgrades),
                reason,
                co_located,
                moves_back: match (&core, p.version.as_deref().and_then(parse_version)) {
                    (Some(c), Some(v)) => v > *c,
                    _ => false,
                },
                live_in_pool: fleet
                    .iter()
                    .filter(|q| q.online && q.pool == p.pool)
                    .count(),
                // Only for a row an upgrade would move to a site on its own: a co-located poller
                // is replaced by core's compose project on this host, an offline one is handed
                // nothing, and one with no site updater is not moved at all. Warning about any of
                // those would be a warning that fires when nothing happens, which reads the same
                // as the one that matters (the argument `dark_pools` above is built on).
                needs_site_prep: p.online && p.self_upgrades && !co_located && !p.site_prepared,
                pool: Some(p.pool.clone()),
                version: p.version.clone(),
                progress: p.upgrade.clone(),
                kind: ComponentKind::Poller,
                id: p.id.clone(),
            }
        })
        .collect();
    pollers.sort_by(|a, b| a.id.cmp(&b.id));
    rows.append(&mut pollers);
    rows
}

/// The pollers a convergence would actually move.
///
/// Split out from the handler so the rule is testable without a coordinator, a bus or a clock — it
/// is the one place that decides who a press touches, and the previous version of it lived inside
/// two different handlers.
///
/// * `selected` is `None` for "every poller that can move". An empty slice moves nothing, and the
///   two must stay distinguishable all the way up to the request body.
/// * A row already on `tag` is never included, whatever the caller asked. Recreating a container
///   for no version change is what a second press would do.
/// * Co-located pollers are excluded: they are replaced by core's own compose project, so sending
///   one a command would be asking a site updater that does not exist.
#[must_use]
pub fn movable_to<'a>(
    rows: &'a [ComponentRow],
    tag: &str,
    selected: Option<&[String]>,
) -> Vec<&'a ComponentRow> {
    let want = tag.trim_start_matches('v');
    rows.iter()
        .filter(|r| r.kind == ComponentKind::Poller)
        .filter(|r| r.upgradable && !r.co_located)
        .filter(|r| {
            r.version
                .as_deref()
                .is_some_and(|v| v.trim_start_matches('v') != want)
        })
        .filter(|r| selected.is_none_or(|s| s.iter().any(|id| id == &r.id)))
        .collect()
}

/// Pools that lose their last live poller while one of `moving` is recreated.
///
/// Two sets, and confusing them is how the previous answer was wrong in both directions.
///
/// * `moving` decides **which pools are at risk at all** — only a pool something is being taken out
///   of can go dark. Passing the whole fleet would warn about pools this operation never touches,
///   which is what the "align the pollers" button would have done for a site already on the target
///   version.
/// * `fleet` decides **whether that costs coverage** — the count is every live poller in the pool,
///   not the moving ones in it. A pool of three where one site can replace itself loses nothing,
///   because the other two poll throughout, and the version this replaces announced it as dark.
///
/// A warning that fires when nothing happens is worse than no warning, because the time it matters
/// it reads exactly the same.
pub fn dark_pools(fleet: &[PollerBuild], moving: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = fleet
        .iter()
        .filter(|p| moving.contains(&p.id.as_str()))
        .filter(|p| {
            fleet
                .iter()
                .filter(|q| q.online && q.pool == p.pool)
                .count()
                <= 1
        })
        .map(|p| p.pool.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The poller fleet, reduced to what the upgrade view and a convergence ask of it.
///
/// ⚠️ **Offline pollers are included, and used to be filtered out here.** An upgrade may only act on
/// a poller that is running — that filter still exists, but it belongs where the acting happens.
/// Applying it to the *view* meant a site that died during its own upgrade dropped out of the list
/// and the deployment reported itself aligned (ADR-051 Inc.6).
///
/// Takes the coordinator rather than the API's state because the tail of core's own upgrade asks the
/// same question from a task that has no API state (ADR-051 Inc.8) — and a second copy of this
/// mapping is how that path came to answer "who moves" differently from the buttons.
#[must_use]
pub fn poller_builds(coordinator: &dyn crate::PollerRegistry) -> Vec<PollerBuild> {
    coordinator
        .live_pollers()
        .into_iter()
        .map(|v| PollerBuild {
            // Whatever its site updater last said, carried on the build so the set that decides
            // *who moves* and the set that shows *how each is going* are one list and cannot
            // disagree about which row is which poller.
            upgrade: v.upgrade.as_ref().map(PollerUpgradeProgress::from),
            self_upgrades: v.caps.iter().any(|c| c == yagra_bus::CAP_SELF_UPGRADE),
            // The site updater beside it saying an apply will not damage that site (ADR-051
            // Inc.7). Read from the same list and never inferred from the poller's version: the
            // hazard is in the site's composition, which a poller upgraded on its own leaves
            // untouched — see `CAP_SITE_PREPARED`.
            site_prepared: v.caps.iter().any(|c| c == yagra_bus::CAP_SITE_PREPARED),
            version: (!v.version.is_empty()).then_some(v.version),
            online: v.online,
            pool: v.pool,
            id: v.id,
        })
        .collect()
}

/// How long the tail of core's own upgrade waits for the pollers it was asked to move to reconnect.
///
/// core has just restarted, so its registry of pollers starts empty and fills one heartbeat at a
/// time (every 10 s). On a lab deployment the two chosen pollers beat 3 s and about 12 s after core
/// started, while the targets were fixed at 10 s — so the second stayed on its old build with the
/// screen reading "aligned" (ADR-051 Inc.8). Sixty seconds is six beats, and leaves room for a bus
/// the same upgrade recreated. A selection that is complete sooner ends the wait sooner.
const SELECTION_WAIT: Duration = Duration::from_secs(60);

/// How often that wait re-reads the registry.
const SELECTION_WAIT_TICK: Duration = Duration::from_secs(5);

/// Whether every poller an upgrade was asked to move is connected again.
///
/// `None` — no selection was recorded, which means "every poller that can move" — is never
/// complete: with no list there is no way to know the last poller is back, so the wait runs its full
/// length and takes whoever has arrived.
#[must_use]
pub fn selection_arrived(fleet: &[PollerBuild], selected: Option<&[String]>) -> bool {
    selected.is_some_and(|sel| {
        sel.iter()
            .all(|id| fleet.iter().any(|p| &p.id == id && p.online))
    })
}

/// Who the tail of core's own upgrade moves, and who it was asked to move and cannot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostUpgradePlan {
    /// Ids to converge — the set [`movable_to`] gives the two buttons.
    pub moving: Vec<String>,
    /// Chosen, and not connected when the wait ended. Reported on the progress record and in the
    /// audit log; nothing is sent to them.
    pub not_connected: Vec<String>,
    /// Chosen and connected, but no longer movable — already on the target, or no longer
    /// advertising a site updater. The dialog cannot produce this, so it is logged, not shown.
    pub not_movable: Vec<String>,
}

/// Decide the tail of core's own upgrade from the fleet as it stands when the wait ends.
///
/// 🚨 **Through [`movable_to`], like both buttons.** This path used to filter the registry itself,
/// which made it a third answer to "who moves": it kept a poller already on the target, and it
/// dropped a chosen poller that had not reconnected yet without a word (ADR-051 Inc.8).
#[must_use]
pub fn post_upgrade_plan(
    fleet: &[PollerBuild],
    tag: &str,
    core_version: &str,
    selected: Option<&[String]>,
) -> PostUpgradePlan {
    let rows = components(fleet, None, core_version, true);
    let moving: Vec<String> = movable_to(&rows, tag, selected)
        .into_iter()
        .map(|r| r.id.clone())
        .collect();
    let mut not_connected: Vec<String> = Vec::new();
    let mut not_movable: Vec<String> = Vec::new();
    for id in selected.unwrap_or_default() {
        if moving.contains(id) || not_connected.contains(id) || not_movable.contains(id) {
            continue;
        }
        if fleet.iter().any(|p| &p.id == id && p.online) {
            not_movable.push(id.clone());
        } else {
            not_connected.push(id.clone());
        }
    }
    not_connected.sort();
    not_movable.sort();
    PostUpgradePlan {
        moving,
        not_connected,
        not_movable,
    }
}

/// Wait until every chosen poller has reconnected, or [`SELECTION_WAIT`] has passed, and return the
/// fleet as it then stands.
async fn wait_for_selection(
    coordinator: &dyn crate::PollerRegistry,
    selected: Option<&[String]>,
) -> Vec<PollerBuild> {
    let deadline = tokio::time::Instant::now() + SELECTION_WAIT;
    loop {
        let fleet = poller_builds(coordinator);
        if selection_arrived(&fleet, selected) || tokio::time::Instant::now() >= deadline {
            return fleet;
        }
        tokio::time::sleep(SELECTION_WAIT_TICK).await;
    }
}

// Why it is computed here rather than in the WebUI: the comparison is semver — `0.2.10` is newer
// than `0.2.9` — and it is the same rule that decides whether a rollback is safe, so it lives in
// the one place that already owns `binding_floor`. A second implementation in TypeScript would be
// the drift `.claude/rules/extensibility.md` §2 names, on the question where being subtly wrong
// costs the most. This reasoning stays in `//`: a `///` on a `ToSchema` is published verbatim to
// API clients, and it would name a file that is not in the repository.
/// A release the operator could move to, with the direction and the verdict already decided by the
/// server — the comparison is semver, and it is the same rule that decides whether a rollback is
/// safe.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct ReleaseOffer {
    /// The release tag.
    pub tag: String,
    /// Resolved image digest, when the sidecar could resolve one.
    pub core_digest: Option<String>,
    /// Whether this moves forward or back.
    pub direction: OfferDirection,
    /// Why it must not be offered, or `null` when it can be.
    pub blocked: Option<OfferBlock>,
}

/// Turn what the sidecar found into what the operator may actually press.
///
/// Excludes the running version — the list is a list of *moves*. A rollback below the compatibility
/// floor is returned but marked blocked rather than dropped: an operator looking for a version that
/// is not there needs to know it exists and why it is refused (ADR-050 decision 10), and silently
/// shortening the list would read as "that release never existed".
/// `stragglers` is what the pollers this upgrade would *not* carry are running (see
/// [`poller_upgrade_plan`]); an empty slice disables the N-2 gate, which is the correct reading when
/// nobody has said who those pollers are.
#[must_use]
pub fn release_offers(
    releases: &[AvailableRelease],
    current: &str,
    floor: Option<&CompatFloor>,
    stragglers: &[String],
) -> Vec<ReleaseOffer> {
    let running = parse_version(current);
    // An unreadable floor blocks every rollback. Same stance as `binding_floor`: a floor nobody can
    // read is not evidence that going back is safe.
    let min = floor.map(|f| (parse_version(&f.min_core), f));
    // The releases the operator can actually see, ascending. "One release behind" is measured
    // against this list rather than by arithmetic on the version numbers, because the distance that
    // matters is how many releases happened — 0.1.19 → 0.2.0 is one step, and no numeric rule reads
    // it that way.
    let mut ladder: Vec<Version> = releases
        .iter()
        .filter_map(|r| parse_version(&r.tag))
        .collect();
    ladder.sort_unstable();
    ladder.dedup();
    // The oldest version any left-behind poller is on. Only versions we can read count: a poller
    // that has never reported one cannot be judged, and refusing every upgrade over a poller we
    // know nothing about would make the gate fire hardest exactly where it knows least.
    let oldest_straggler = stragglers.iter().filter_map(|v| parse_version(v)).min();

    releases
        .iter()
        .filter_map(|r| {
            let target = parse_version(&r.tag);
            let direction = match (&target, &running) {
                (Some(t), Some(c)) if t == c => return None,
                (Some(t), Some(c)) if t > c => OfferDirection::Upgrade,
                (Some(_), Some(_)) => OfferDirection::Rollback,
                // Cannot tell which way it goes. Treat it as a rollback so it inherits the
                // cautious branch below rather than being offered as a safe step forward.
                _ => OfferDirection::Rollback,
            };
            let blocked = match (direction, &target, &min) {
                (OfferDirection::Upgrade, t, _) => t
                    .as_ref()
                    .filter(|t| leaves_a_poller_two_behind(t, oldest_straggler.as_ref(), &ladder))
                    .map(|_| OfferBlock::PollersBehind),
                (OfferDirection::Rollback, None, _) => Some(OfferBlock::Unknown),
                (OfferDirection::Rollback, Some(_), None) => None,
                (OfferDirection::Rollback, Some(t), Some((Some(m), _))) => {
                    (t < m).then_some(OfferBlock::BelowFloor)
                }
                (OfferDirection::Rollback, Some(_), Some((None, _))) => Some(OfferBlock::Unknown),
            };
            Some(ReleaseOffer {
                tag: r.tag.clone(),
                core_digest: r.core_digest.clone(),
                direction,
                blocked,
            })
        })
        .collect()
}

/// Would installing `target` leave a poller more than one release behind it?
///
/// `ladder` is every readable release, ascending. The predecessor of `target` there is the oldest
/// build the bus still promises to talk to (N-1); a straggler older than that is N-2 or worse. A
/// target with no predecessor in the list has nothing to be behind, and so does an unreadable or
/// absent straggler.
fn leaves_a_poller_two_behind(
    target: &Version,
    oldest_straggler: Option<&Version>,
    ladder: &[Version],
) -> bool {
    let Some(straggler) = oldest_straggler else {
        return false;
    };
    let Some(idx) = ladder.iter().position(|v| v == target) else {
        return false;
    };
    let Some(predecessor) = idx.checked_sub(1).and_then(|i| ladder.get(i)) else {
        return false;
    };
    straggler < predecessor
}

/// The versions the sidecar last saw in the registry (`available.json`).
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub struct AvailableVersions {
    /// Unix seconds when the list was refreshed.
    pub written_at: i64,
    /// Releases found, newest first.
    #[serde(default)]
    pub releases: Vec<AvailableRelease>,
    /// Why the list is empty or stale, when the sidecar could not reach the registry. A closed
    /// network has no registry, so this is an ordinary state rather than a fault.
    #[serde(default)]
    pub error: Option<String>,
}

/// The most recent run the sidecar performed (`status.json`).
///
/// Survives core restarting mid-operation, which is the whole reason it is a file: the process that
/// asked for the upgrade is not the process that sees it finish (ADR-050 decision 3).
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub struct RunStatus {
    /// The run id core generated when it wrote the request.
    pub id: String,
    /// `apply` or `bundle` — the commands that produce a run. (`refresh` writes no status: it
    /// changes nothing, and a status file of its own would blank the last upgrade's outcome.)
    pub command: String,
    /// The release the run targets, when it targets one.
    #[serde(default)]
    pub target: Option<String>,
    /// `running`, `succeeded`, `failed` or `rejected`.
    pub state: String,
    /// Which phase the run reached — `backup`, `pull`, `compose`, `verify`.
    #[serde(default)]
    pub step: Option<String>,
    /// Human-readable detail, especially the reason for a failure or refusal.
    #[serde(default)]
    pub message: Option<String>,
    /// Unix seconds when the run began.
    pub started_at: i64,
    /// Unix seconds when it ended; `null` while it is still running.
    #[serde(default)]
    pub finished_at: Option<i64>,
    /// Who asked for it.
    #[serde(default)]
    pub requested_by: Option<String>,
}

impl RunStatus {
    /// Whether this run is still in flight.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.state == "running"
    }
}

/// What [`UpgradeRepo::settle_finished_run`]'s watch does with the status it just read.
///
/// Split out from the loop so the decision is testable without a filesystem, a clock, a PgPool or a
/// sidecar — the loop around it is then only sleeping.
#[derive(Debug, PartialEq, Eq)]
enum WatchStep {
    /// The run reported an outcome: settle it.
    Settle,
    /// Still in flight. Sleep and look again.
    Wait,
    /// Nothing to settle, now or later.
    Stop,
}

fn watch_step(run: Option<&RunStatus>, expired: bool) -> WatchStep {
    match run {
        // No run has ever been requested against this handoff directory. Waiting for one would
        // hold the task open for the whole bound on every ordinary restart.
        None => WatchStep::Stop,
        Some(run) if !run.is_running() => WatchStep::Settle,
        // ⚠️ `Wait`, not `Stop` — this arm is the bug. core boots mid-run, so `running` is the
        // *expected* first read, not a reason to give up.
        Some(_) if expired => WatchStep::Stop,
        Some(_) => WatchStep::Wait,
    }
}

/// What [`UpgradeRepo::open_window_before_restart`] does with the status it just read.
#[derive(Debug, PartialEq, Eq)]
enum RestartWatch {
    /// The run reached its restart step: open the window now.
    Open,
    /// Not yet. Sleep and look again.
    Wait,
    /// The run will not restart anything, or the watch has run out of time.
    Stop,
}

/// The step the updater announces just before it recreates the containers. The verify step comes
/// after it, so a run read there has already restarted and the window is still worth opening.
fn is_restart_step(step: Option<&str>) -> bool {
    matches!(step, Some("compose" | "verify"))
}

/// Split out from the loop for the reason [`watch_step`] is: the decision is testable without a
/// filesystem or a clock.
///
/// `unclaimed_expired` is "the updater has had long enough to pick the request up"; `expired` is
/// the watch's overall bound.
fn restart_watch(
    run: Option<&RunStatus>,
    id: &str,
    unclaimed_expired: bool,
    expired: bool,
) -> RestartWatch {
    match run {
        // status.json still names the previous run, or none: the updater has not picked this one
        // up yet. That is normal for a few seconds and a dead updater after that.
        Some(run) if run.id == id => {
            if !run.is_running() {
                // Finished before the restart step: it failed earlier (a backup, a pull), and a
                // failed run restarts nothing, so there is nothing to pause alerting for.
                RestartWatch::Stop
            } else if is_restart_step(run.step.as_deref()) {
                RestartWatch::Open
            } else if expired {
                RestartWatch::Stop
            } else {
                RestartWatch::Wait
            }
        }
        _ if unclaimed_expired || expired => RestartWatch::Stop,
        _ => RestartWatch::Wait,
    }
}

/// Reads the migration history, and the shared volume the updater sidecar talks over.
///
/// `dir` is `None` when `YAGRA_UPGRADE_DIR` is unset, which is the default and means the whole
/// mechanism is absent: no request can be written and every read reports "disabled". Same shape as
/// core's `webtls::WebTlsRepo`'s optional directory, for the same reason — an optional deployment
/// capability should be one `Option` at the edge rather than a flag threaded through the callers.
pub struct UpgradeRepo {
    pool: PgPool,
    dir: Option<PathBuf>,
    bundle_max_bytes: u64,
}

impl UpgradeRepo {
    #[must_use]
    pub fn new(pool: PgPool, dir: Option<PathBuf>, bundle_max_bytes: u64) -> Self {
        Self {
            pool,
            dir,
            bundle_max_bytes,
        }
    }

    /// The largest image archive this deployment will accept.
    #[must_use]
    pub fn bundle_max_bytes(&self) -> u64 {
        self.bundle_max_bytes
    }

    /// Whether the host wired the hand-off directory in at all.
    ///
    /// This is the *deployment shape* question, and it is deliberately not the same one as
    /// [`Self::heartbeat`] being `None`. A deployment that was never given the directory has no
    /// upgrade mechanism to run — a native install, or a composition that does not carry the
    /// sidecar — whereas one that has the directory and no heartbeat has a mechanism that is
    /// broken or removed, which is a fault someone should see rather than a capability to hide.
    /// Reporting both as "absent" would make a dead sidecar disappear from the page that exists to
    /// report on it.
    #[must_use]
    pub fn installed(&self) -> bool {
        self.dir.is_some()
    }

    /// The hand-off directory itself, for the one other feature that shares this volume.
    ///
    /// [`crate::relocation`] keeps its state in a `relocation/` subdirectory of the same volume,
    /// because the sidecar that writes it is this one and it mounts nothing else. The accessor is
    /// `pub(crate)` and returns a borrowed path rather than making the field public: a second
    /// module reading files here is a deliberate arrangement between two named modules, not an
    /// open door.
    #[must_use]
    pub fn hand_off_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Free space on the filesystem holding the hand-off volume, when it can be measured.
    ///
    /// The volume lives under `/var/lib/docker`, so this measures the filesystem `docker load` will
    /// unpack onto as well — the one that matters. `None` off unix, where the mechanism does not
    /// run at all.
    #[must_use]
    pub fn free_bytes(&self) -> Option<u64> {
        yagra_hoststats::available_bytes(self.dir.as_deref()?)
    }

    /// The updater's heartbeat, or `None` when the sidecar is absent or has never run.
    #[must_use]
    pub fn heartbeat(&self) -> Option<UpdaterHeartbeat> {
        self.read_json("current.json")
    }

    /// Is the operator's switch on? (ADR-050 — Settings ▸ Upgrade.)
    ///
    /// **Fail-closed**, unlike `repo.rs`'s `get_meraki_polling_enabled`, which falls back to `true`
    /// on a missing row. The difference is what the two switches control: that one stops collection
    /// from a vendor API, this one opens a path from an Admin session to root on the host. A
    /// database core cannot read is not a reason to leave that open. A *fresh* deployment still
    /// starts enabled, because the column's own DEFAULT is `true` — the fallback here only covers
    /// skeleton mode and the moments before the settings row is seeded.
    pub async fn enabled(&self) -> bool {
        sqlx::query("SELECT upgrade_enabled FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.try_get::<bool, _>("upgrade_enabled").ok())
            .unwrap_or(false)
    }

    /// Store the switch, then republish it where the sidecar can see it.
    ///
    /// PostgreSQL is the source of truth and the file is a cache of it — the same relationship
    /// ADR-044 gave the WebUI certificate. That ordering matters here: if the volume were
    /// authoritative, wiping it would silently re-enable a privileged path, and the setting would
    /// not survive the upgrade it governs.
    pub async fn set_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, upgrade_enabled, updated_at) \
             VALUES (TRUE, $1, now()) \
             ON CONFLICT (id) DO UPDATE SET upgrade_enabled = $1, updated_at = now()",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        self.publish_enabled(enabled);
        Ok(())
    }

    /// Write the switch into the hand-off volume for the sidecar.
    ///
    /// Called on every change and again at startup, so a volume that was deleted, or one written by
    /// a core that has since been replaced, converges on what the database says.
    ///
    /// Best effort: a deployment with no sidecar has no directory to write to, and a failure here
    /// must not stop core from booting. The sidecar treats an absent file as enabled, matching the
    /// column default — the safe direction is that a fresh volume does not read as paused, since
    /// core refuses the request anyway when the stored setting is off.
    pub fn publish_enabled(&self, enabled: bool) {
        let Some(dir) = self.dir.as_deref() else {
            return;
        };
        let body = format!("{SETTINGS_ENABLED_KEY}={}\n", u8::from(enabled));
        if let Err(e) = write_atomically(&dir.join(SETTINGS_FILE), body.as_bytes(), 0o644) {
            tracing::warn!(error = %e, "could not publish the upgrade switch to the updater");
        }
    }

    /// The releases the updater last saw.
    #[must_use]
    pub fn available(&self) -> Option<AvailableVersions> {
        self.read_json("available.json")
    }

    /// The most recent run, finished or in flight.
    #[must_use]
    pub fn last_run(&self) -> Option<RunStatus> {
        self.read_json("status.json")
    }

    /// Ask the updater to carry out `command`, under the run id `id`, against `tag` where the
    /// command names one.
    ///
    /// The caller must have validated `tag` with [`is_valid_tag`] and taken `id` from
    /// [`new_run_id`] — this asserts both again rather than trusting them, because this function is
    /// the last thing between an HTTP request and a file a root-privileged container reads.
    ///
    /// `tag` is `None` only for a command whose [`Command::needs_tag`] is false, and passing `None`
    /// to one that needs it is refused here rather than written out as an empty tag: the sidecar
    /// would reject it anyway, but a request file that reaches the socket-holding container half
    /// formed is not a thing to rely on being caught downstream.
    ///
    /// Written to a temporary name and renamed, so the updater never sees a half-written request.
    pub fn request(
        &self,
        command: Command,
        id: &str,
        tag: Option<&str>,
        requested_by: &str,
        now: i64,
    ) -> anyhow::Result<()> {
        self.request_with(command, id, tag, requested_by, now, &[])
    }

    /// [`Self::request`] plus command-specific fields, appended as further `key=value` lines.
    ///
    /// Only [`Command::Bus`] uses this today. Every key and value is checked against a deliberately
    /// narrow charset **here**, before the file exists, because the file is read as root: the
    /// sidecar re-checks each field it consumes, and this is the other half of that pair rather
    /// than a substitute for it. The charsets forbid a newline, which is what stops one field's
    /// value from forging another field.
    ///
    /// # Errors
    /// A key or value outside the charset, plus everything [`Self::request`] can fail on.
    pub fn request_with(
        &self,
        command: Command,
        id: &str,
        tag: Option<&str>,
        requested_by: &str,
        now: i64,
        extra: &[(&str, &str)],
    ) -> anyhow::Result<()> {
        self.check_request(command, id, tag, extra)?;
        let dir = self
            .dir
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("the upgrade mechanism is not enabled"))?;
        let tag = checked_tag(command, tag)?;
        let mut body = request_body(REQUEST_SCHEMA, id, command.as_str(), tag, requested_by, now);
        for (key, value) in extra {
            body.push_str(key);
            body.push('=');
            body.push_str(value);
            body.push('\n');
        }
        write_atomically(&dir.join("request"), body.as_bytes(), 0o644)?;
        Ok(())
    }

    /// Every check [`Self::request_with`] makes before writing, without writing.
    ///
    /// Asked before the fleet-wide maintenance window is opened (ADR-172 decision 4): a request the
    /// updater would refuse must refuse the click, not open a window no run will ever close.
    ///
    /// # Errors
    /// The mechanism is off, or the tag, the run id, a field name or a field value is invalid.
    pub fn check_request(
        &self,
        command: Command,
        id: &str,
        tag: Option<&str>,
        extra: &[(&str, &str)],
    ) -> anyhow::Result<()> {
        anyhow::ensure!(self.dir.is_some(), "the upgrade mechanism is not enabled");
        checked_tag(command, tag)?;
        anyhow::ensure!(is_run_id(id), "invalid run id");
        for (key, value) in extra {
            anyhow::ensure!(is_request_key(key), "invalid request field name");
            anyhow::ensure!(is_request_value(value), "invalid request field value");
        }
        Ok(())
    }

    /// Start receiving an image archive for run `id`.
    ///
    /// The archive is named after the run rather than after anything the client sent, so there is
    /// no filename to validate and none in the request file: the updater rebuilds the path from the
    /// id it already regex-checks.
    pub async fn begin_bundle(&self, id: &str) -> Result<BundleUpload, BundleError> {
        let dir = self.dir.as_deref().ok_or(BundleError::Disabled)?;
        stage_bundle(&dir.join(BUNDLE_SUBDIR), id, self.bundle_max_bytes).await
    }

    /// Delete staged archives no run is waiting on.
    ///
    /// An archive is a gigabyte sitting in a volume nothing else prunes, and every path that
    /// abandons one is a path where core is not around to tidy up: a request the updater rejects,
    /// an updater too old to know the command, core restarting between the upload and the run.
    /// "Keep only what the in-flight run needs" is the rule that stays true without bookkeeping.
    ///
    /// Best effort by design — a failure here must never stop an upgrade, so it is logged and
    /// dropped rather than returned.
    pub fn prune_stale_bundles(&self) {
        let Some(dir) = self.dir.as_deref() else {
            return;
        };
        let keep = self.last_run().filter(RunStatus::is_running).map(|r| r.id);
        let Ok(entries) = std::fs::read_dir(dir.join(BUNDLE_SUBDIR)) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(run) = name.split('.').next() else {
                continue;
            };
            if keep.as_deref() == Some(run) {
                continue;
            }
            match std::fs::remove_file(entry.path()) {
                Ok(()) => tracing::info!(file = name, "removed an abandoned upgrade archive"),
                Err(e) => {
                    tracing::warn!(file = name, error = %e, "could not remove an abandoned upgrade archive")
                }
            }
        }
    }

    /// Open the fleet-wide window when run `id` reaches its restart step, then tell the updater
    /// (ADR-050 Inc.9, decisions 28-29).
    ///
    /// Run by the core that wrote the request, right after writing it. The window used to open at
    /// the click and last fifteen minutes; a 40-minute metrics copy on a PoC deployment meant it
    /// had paused every judgement through the first part of the backup — while core was running
    /// normally — and expired 26 minutes before the restart it existed for.
    ///
    /// The answer file is written whether or not the window could be opened: the updater waits
    /// for it only so it does not restart before the window exists, and a window that failed to
    /// open will not exist any sooner for waiting. Returns whether the window was opened.
    ///
    /// Ends on its own (see [`restart_watch`]); when this process is stopped first, the updater
    /// waits 20 seconds and restarts without the window.
    pub async fn open_window_before_restart(
        &self,
        id: &str,
        name: &str,
        windows: &dyn crate::UpgradeWindows,
    ) -> bool {
        let Some(dir) = self.dir.as_deref() else {
            return false;
        };
        let start = tokio::time::Instant::now();
        loop {
            let waited = start.elapsed();
            match restart_watch(
                self.last_run().as_ref(),
                id,
                waited >= RESTART_WATCH_UNCLAIMED,
                waited >= RESTART_WATCH_MAX,
            ) {
                RestartWatch::Wait => tokio::time::sleep(RESTART_WATCH_TICK).await,
                RestartWatch::Stop => {
                    tracing::info!(run = %id, "the upgrade did not reach its restart; no window opened");
                    return false;
                }
                RestartWatch::Open => break,
            }
        }
        let opened = match windows.open_upgrade_window(name).await {
            Ok(()) => {
                tracing::info!(run = %id, "opened the maintenance window for the upgrade's restart");
                true
            }
            Err(e) => {
                tracing::warn!(
                    error = %e, run = %id,
                    "could not open the maintenance window; the restart may alert"
                );
                false
            }
        };
        if let Err(e) = write_atomically(&dir.join(RESTART_WINDOW_FILE), id.as_bytes(), 0o644) {
            tracing::warn!(
                error = %e, run = %id,
                "could not answer the updater; it restarts after waiting 20 seconds"
            );
        }
        opened
    }

    /// Wait for the run that replaced this process to report an outcome, then settle it: one audit
    /// row, and the fleet-wide maintenance window closed.
    ///
    /// The process that asked for the upgrade is never the process that sees it finish — core is
    /// restarted by the very operation it requested. Both halves therefore have to happen here, and
    /// only here.
    ///
    /// ⚠️ **This waits; reading once was a bug.** core is recreated during the updater's `compose`
    /// step and boots while the run is still `running` — the updater does not write the outcome
    /// until `verify` completes. Measured at **7 seconds** apart on the test server (2026-08-11,
    /// v0.2.1→v0.2.2: core up at 10:31:32, `succeeded` written at 10:31:39). A single read at
    /// startup saw `running`, returned, and was never called again, so *every* completed upgrade
    /// went unaudited and the window was left to expire on its own. Verified on the real
    /// deployment: `status.json` unclaimed, no outcome row, only the `POST` that requested it.
    ///
    /// Spawned, never awaited — it sleeps for as long as the run does, bounded by
    /// [`SETTLE_WATCH_SECS`].
    /// Returns the settled run, so the caller can start the poller convergence that must follow a
    /// successful one (ADR-051). `None` when there was nothing to settle or another core claimed it
    /// — in both cases this process must not also drive the pollers, or two cores would issue the
    /// same commands.
    pub async fn settle_finished_run(
        &self,
        audit: &yagra_auth::audit::AuditRepo,
        maintenance: &dyn crate::UpgradeWindows,
    ) -> Option<RunStatus> {
        let dir = self.dir.as_deref()?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(SETTLE_WATCH_SECS);
        let run = loop {
            let run = self.last_run();
            match watch_step(run.as_ref(), tokio::time::Instant::now() >= deadline) {
                WatchStep::Settle => break run.expect("Settle is only reached with a run"),
                WatchStep::Stop => return None,
                WatchStep::Wait => tokio::time::sleep(RUN_WATCH_TICK).await,
            }
        };

        if !claim_run(dir, &run.id) {
            return None;
        }

        // Give the fleet its monitoring back now rather than at the bound (ADR-050 decision 12).
        // First, because it is the half with a deadline: the audit row is equally true a second
        // later, whereas every second of window is a second the deployment cannot see a real
        // outage. A failure here is not worth retrying — `ends_at` is the backstop and it holds.
        match maintenance.end_upgrade_windows().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(windows = n, "closed the upgrade maintenance window"),
            Err(e) => tracing::warn!(
                error = %e,
                "could not close the upgrade maintenance window; it expires on its own"
            ),
        }

        let action = audit_action(&run);
        let status = if run.state == "succeeded" { 200 } else { 500 };
        let by = run.requested_by.clone().unwrap_or_else(|| "unknown".into());
        if let Err(e) = audit.record(&by, &action, status).await {
            tracing::warn!(error = %e, "could not record the completed upgrade in the audit log");
        } else {
            tracing::info!(run = %run.id, state = %run.state, "recorded the completed upgrade");
        }
        Some(run)
    }

    /// Remember which pollers this run is allowed to move, so the answer survives core itself.
    ///
    /// 🚨 **The process that reads this is not the process that wrote it.** core is replaced by its
    /// own upgrade, and the poller convergence is started afterwards by the core that came back
    /// (`start` → `settle_finished_run`). That core has no memory of the dialog, so without this it
    /// derives the targets itself — "every live poller that can replace itself" — and moves the
    /// very rows the operator unchecked.
    ///
    /// The hand-off directory is the right home for the same reason `status.json` lives there: it
    /// is a volume that outlives the container. The central updater neither reads nor deletes it
    /// (it removes only `request`), so nothing else can consume it by accident.
    ///
    /// **Written only when the selection is narrower than "everything".** Absence therefore means
    /// "all", which is exactly the behaviour before this existed — so a wiped volume, a `None` dir
    /// or an unreadable file all degrade to the old, working default rather than to "nothing moves".
    ///
    /// # Errors
    /// Only a filesystem failure; a deployment with no hand-off directory is a silent no-op,
    /// because there is then no core upgrade for the selection to survive.
    pub fn write_poller_selection(&self, run_id: &str, pollers: &[String]) -> anyhow::Result<()> {
        let Some(dir) = self.dir.as_deref() else {
            return Ok(());
        };
        let body = serde_json::to_string(&PollerSelection {
            run_id: run_id.to_owned(),
            pollers: pollers.to_vec(),
        })?;
        write_atomically(&dir.join(POLLER_SELECTION_FILE), body.as_bytes(), 0o644)?;
        Ok(())
    }

    /// Read back the selection for `run_id`, and delete the file either way.
    ///
    /// `None` means "no selection was recorded for this run", and every caller must read that as
    /// **all** rather than as none — see [`Self::write_poller_selection`].
    ///
    /// Deleting on a mismatch is deliberate: a file naming a different run is left over from an
    /// upgrade that never settled, and keeping it would let it be applied to some later run whose
    /// id happened to be read first. It is checked against the run id rather than trusted because
    /// the file outlives the decision that produced it.
    #[must_use]
    pub fn take_poller_selection(&self, run_id: &str) -> Option<Vec<String>> {
        let sel: Option<PollerSelection> = self.read_json(POLLER_SELECTION_FILE);
        if let Some(dir) = self.dir.as_deref() {
            let _ = std::fs::remove_file(dir.join(POLLER_SELECTION_FILE));
        }
        let sel = sel?;
        if sel.run_id != run_id {
            tracing::warn!(
                file_run = %sel.run_id,
                settling = %run_id,
                "a poller selection was left over from another run; ignoring it and upgrading every poller that can move"
            );
            return None;
        }
        // The ids only ever filter a list core already holds, so a bogus one matches nothing rather
        // than doing anything. Bound the input anyway: this file lives in a volume a
        // root-privileged container mounts, and "it cannot do harm today" is not a property to
        // depend on the next person preserving.
        Some(
            sel.pollers
                .into_iter()
                .filter(|p| is_request_value(p))
                .take(MAX_SELECTED_POLLERS)
                .collect(),
        )
    }

    fn read_json<T: serde::de::DeserializeOwned>(&self, name: &str) -> Option<T> {
        let path: &Path = self.dir.as_deref()?;
        let text = std::fs::read_to_string(path.join(name)).ok()?;
        match serde_json::from_str(&text) {
            Ok(v) => Some(v),
            Err(e) => {
                // A file written by a NEWER updater may carry fields this core cannot read. Report
                // "not available" rather than failing the page — the same lenient-read discipline
                // the bus uses, and the alternative is a 500 on the one screen an operator opens
                // when something is already wrong.
                tracing::warn!(file = name, error = %e, "unreadable upgrade state file");
                None
            }
        }
    }

    /// Applied-migration tally plus the binding floor, if any.
    pub async fn schema_state(&self) -> anyhow::Result<SchemaState> {
        let row = sqlx::query(
            "SELECT count(*)::bigint AS n, max(version) AS latest FROM _sqlx_migrations",
        )
        .fetch_one(&self.pool)
        .await?;
        let applied_count: i64 = row.try_get("n")?;
        let latest_version: Option<i64> = row.try_get("latest")?;

        // Only floors declared by migrations THIS database actually received. A floor from a
        // migration it never got does not constrain it.
        let rows = sqlx::query(
            "SELECT sc.migration_version, sc.min_core, sc.reason \
               FROM schema_compat sc \
               JOIN _sqlx_migrations m ON m.version = sc.migration_version",
        )
        .fetch_all(&self.pool)
        .await?;

        let declared: Vec<CompatFloor> = rows
            .into_iter()
            .map(|r| {
                Ok::<_, sqlx::Error>(CompatFloor {
                    since_version: r.try_get("migration_version")?,
                    min_core: r.try_get("min_core")?,
                    reason: r.try_get("reason")?,
                })
            })
            .collect::<Result<_, _>>()?;

        Ok(SchemaState {
            applied_count,
            latest_version,
            compat: binding_floor(declared),
        })
    }
}

/// Where staged image archives live inside the hand-off volume.
const BUNDLE_SUBDIR: &str = "bundle";

/// Where a run's poller selection is kept between the core that chose it and the core that acts on
/// it. A sibling of `status.json` in the hand-off directory, for the same reason.
const POLLER_SELECTION_FILE: &str = "poller-selection.json";

/// A ceiling on how many ids one selection may name. Far above any real fleet's *self-upgrading*
/// poller count; it exists so a corrupted file cannot become an unbounded allocation.
const MAX_SELECTED_POLLERS: usize = 4096;

/// The selection as it is written to disk. Keyed by run id, because the file outlives the decision
/// that produced it and a stale one must be recognisable rather than merely old.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct PollerSelection {
    run_id: String,
    pollers: Vec<String>,
}

/// The file core materialises the operator's switch into, for the sidecar to read.
const SETTINGS_FILE: &str = "settings";

/// The key inside that file. Pinned to the sidecar's own `sed` expression by
/// `the_sidecar_reads_the_settings_key_core_writes`.
const SETTINGS_ENABLED_KEY: &str = "enabled";

/// Open the store, reading the hand-off directory and the archive ceiling from the environment.
///
/// Moved here from `run_live` by ADR-090 so the two variables are read by the module that uses
/// them. ⚠️ The caller still has to build this **before `repo` is erased to `Arc<dyn NodeListing>`**,
/// which moves it. An unset `YAGRA_UPGRADE_DIR` means the updater sidecar is not deployed, which is
/// the default: the migration/compatibility half still answers, the apply half reports itself
/// disabled.
pub fn open(pool: PgPool) -> std::sync::Arc<UpgradeRepo> {
    std::sync::Arc::new(UpgradeRepo::new(
        pool,
        yagra_common::env::path("YAGRA_UPGRADE_DIR"),
        std::env::var("YAGRA_UPGRADE_BUNDLE_MAX_BYTES")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(DEFAULT_BUNDLE_MAX_BYTES),
    ))
}

/// Settle the run that replaced the previous process, sweep abandoned archives, and republish the
/// operator's switch. Moved here from `run_live` by ADR-090.
///
/// If an upgrade replaced the process we just took over from, see it through: close its audit
/// trail, and give the fleet back the monitoring the run's maintenance window is suppressing.
///
/// **Runs on every core, deliberately not leader-gated** — the claim marker makes a double-run
/// harmless, whereas deferring it behind leadership would lose both on a single-core deployment
/// that is not yet leader when this runs.
///
/// Deliberately **not** awaited: core boots during the updater's `compose` step, so the run is
/// still in flight when this starts and settling it means waiting for the outcome. Awaiting that
/// would hold the whole API port closed for the length of an upgrade.
pub async fn start(
    repo: &std::sync::Arc<UpgradeRepo>,
    handles: SettleHandles,
    shutdown: &yagra_telemetry::CancellationToken,
) {
    {
        let upgrade = repo.clone();
        let SettleHandles {
            audit,
            maintenance,
            bus,
            coordinator,
            pollers,
            is_leader,
        } = handles;
        yagra_telemetry::spawn_cancellable(shutdown, async move {
            let Some(run) = upgrade.settle_finished_run(&audit, &*maintenance).await else {
                return;
            };
            // Remote-site pollers are a separate compose project on a separate host, so core's own
            // upgrade never touched them (ADR-051). Hand them the same release now — and only now:
            // N/N-1 covers new-core-with-old-poller, while the reverse has a known routing hole
            // (ADR-009), so "core first" is a constraint rather than a preference.
            if run.state != "succeeded" {
                return;
            }
            let Some(tag) = run.target.clone() else {
                return;
            };
            // 🚨 Which pollers the operator actually ticked, recorded by the core this one
            // replaced. Deriving the set here instead — which is what this did before ADR-051
            // Inc.6 — moves the rows they unchecked, because that decision was made in a process
            // that no longer exists. `None` means no selection was recorded, and that must read as
            // **every poller that can move**: it is the behaviour this route has always had, so a
            // wiped volume degrades to the old, working default rather than to a silent no-op.
            let selection = upgrade.take_poller_selection(&run.id);
            if let Some(sel) = selection.as_deref() {
                tracing::info!(
                    run = %run.id,
                    chosen = sel.len(),
                    "this upgrade named the pollers it may move; the rest stay on their current build"
                );
            }
            // 🚨 core has just restarted, so the registry holds only the pollers that have beaten
            // since. Deciding at this moment is how a lab remote site was left on its old build while
            // the screen read "aligned" (ADR-051 Inc.8 decision 32) — wait for the chosen ones.
            tracing::info!(
                run = %run.id,
                wait_secs = SELECTION_WAIT.as_secs(),
                "waiting for the chosen remote pollers to reconnect before handing them the release"
            );
            let fleet = wait_for_selection(&*coordinator, selection.as_deref()).await;
            // Only the leader receives heartbeats, so a follower's registry is empty and would name
            // every chosen poller as not connected (decision 35). The leader runs this same task.
            if !is_leader.load(std::sync::atomic::Ordering::Relaxed) {
                tracing::info!(
                    run = %run.id,
                    "this core is not the leader; the leader hands the remote pollers the release"
                );
                return;
            }
            let plan = post_upgrade_plan(
                &fleet,
                &tag,
                env!("CARGO_PKG_VERSION"),
                selection.as_deref(),
            );
            for id in &plan.not_movable {
                tracing::warn!(
                    run = %run.id,
                    poller = %id,
                    "a poller chosen for this upgrade is connected but can no longer be moved \
                     (already on the target, or no site updater); leaving it where it is"
                );
            }
            let absent = absent_pollers(&*pollers, &plan.not_connected).await;
            let targets = crate::poller_upgrade::targets(&*coordinator, &plan.moving);
            // Shares one lock with the "align the pollers" button (ADR-051 Inc.4 decision 17).
            // Losing it here is not an error: somebody pressed that button while core was coming
            // back, and their run is already moving the same fleet to the same place.
            let Some(lock) = crate::poller_upgrade::try_begin() else {
                tracing::info!(
                    "a poller convergence is already running; not starting the post-upgrade one"
                );
                return;
            };
            crate::poller_upgrade::converge(
                crate::poller_upgrade::Run {
                    bus,
                    coordinator,
                    audit,
                    tag,
                    run_id: run.id,
                    requested_by: run.requested_by.unwrap_or_else(|| "unknown".to_owned()),
                },
                targets,
                absent,
                lock,
            )
            .await;
        });
    }
    // An uploaded image archive is a gigabyte, and the paths that abandon one all end with core
    // not running (ADR-050 Increment 3). Startup is therefore the only reliable place to sweep.
    repo.prune_stale_bundles();
    // Republish the operator's switch into the hand-off volume. PostgreSQL is the source of truth
    // and the file is its cache, so a deleted volume — or one last written by a core that has since
    // been replaced — converges here rather than silently disagreeing with what was chosen.
    repo.publish_enabled(repo.enabled().await);
}

/// What [`start`] needs beyond the repository: settling a finished run, and — when it succeeded —
/// handing the same release on to the remote-site pollers (ADR-051).
///
/// A struct because the two ADR-051 Inc.8 handles took the argument list past what clippy accepts,
/// and because all six travel together into one task.
pub struct SettleHandles {
    /// Where the run's outcome, and each poller's, is recorded.
    pub audit: std::sync::Arc<yagra_auth::audit::AuditRepo>,
    /// The fleet-wide window the run opened, which settling closes.
    pub maintenance: std::sync::Arc<dyn crate::UpgradeWindows>,
    /// Where upgrade commands to the pollers go.
    pub bus: std::sync::Arc<yagra_bus::NatsBus>,
    /// The live poller registry.
    pub coordinator: std::sync::Arc<dyn crate::PollerRegistry>,
    /// The durable poller inventory. A chosen poller that has not reconnected is named from here,
    /// because the registry has not heard of it since this process started.
    pub pollers: std::sync::Arc<dyn crate::PollerInventory>,
    /// Whether this core leads. Only the leader receives heartbeats, so only the leader can tell a
    /// poller that is absent from one it was never going to hear about (ADR-051 Inc.8 decision 35).
    pub is_leader: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Name the chosen pollers that did not reconnect, each with the pool the inventory last saw it
/// serve.
///
/// A failed read still names them, with no pool: a site left behind has to say so whether or not
/// the table answered.
async fn absent_pollers(
    pollers: &dyn crate::PollerInventory,
    ids: &[String],
) -> Vec<crate::poller_upgrade::Absent> {
    if ids.is_empty() {
        return Vec::new();
    }
    let known = match pollers.pools_by_id().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "could not read the poller inventory to name the pools of pollers that did not reconnect"
            );
            Vec::new()
        }
    };
    ids.iter()
        .map(|id| crate::poller_upgrade::Absent {
            id: id.clone(),
            pool: known
                .iter()
                .find(|(known, _)| known == id)
                .map(|(_, pool)| pool.clone())
                .unwrap_or_default(),
        })
        .collect()
}

/// A fresh run id.
///
/// Minted by the caller rather than inside [`UpgradeRepo::request`] because an archive upload names
/// its file after the run *before* the request exists — the transfer takes minutes and the request
/// is what starts the work.
#[must_use]
pub fn new_run_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Is this one of our own run ids?
///
/// Also the guarantee that `bundle/<id>.tar` is a name and not a path: a value with no `/`, no ``
/// and no `.` cannot climb out of the directory or shadow another run's file. Checked here rather
/// than trusted from the caller so the property holds at the point it is relied on.
#[must_use]
pub fn is_run_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Bytes that must be free to accept an archive of `len` bytes.
///
/// Twice the archive plus a margin: the tar lands on the Docker filesystem and then `docker load`
/// unpacks its layers onto the same filesystem, so the peak holds both. Deliberately an estimate —
/// layers unpack larger than they store — and the margin is what keeps the estimate from being the
/// thing that fills the disk. Refusing early matters because a full Docker filesystem takes
/// PostgreSQL down with it, and this is the only endpoint that can write a gigabyte.
#[must_use]
pub fn bundle_space_needed(len: u64) -> u64 {
    // Saturating throughout: an absurd declared length must come out as "more space than exists",
    // never wrap into a small number that passes the check.
    len.saturating_mul(2).saturating_add(512 * 1024 * 1024)
}

/// Open the staging file for a run. Free function so the upload can be tested without a database.
async fn stage_bundle(dir: &Path, id: &str, cap: u64) -> Result<BundleUpload, BundleError> {
    if !is_run_id(id) {
        return Err(BundleError::BadRunId);
    }
    tokio::fs::create_dir_all(dir).await?;
    let final_path = dir.join(format!("{id}.tar"));
    let tmp = dir.join(format!("{id}.tar.part"));
    let file = tokio::fs::File::create(&tmp).await?;
    Ok(BundleUpload {
        tmp,
        final_path,
        file,
        written: 0,
        cap,
        done: false,
    })
}

/// An image archive being written into the hand-off volume.
///
/// Streamed to disk rather than buffered: the file is around a gigabyte and core shares a host with
/// PostgreSQL. Written under a `.part` name and renamed at the end, so the updater — which polls
/// for work every few seconds — can never pick up a half-received archive.
pub struct BundleUpload {
    tmp: PathBuf,
    final_path: PathBuf,
    file: tokio::fs::File,
    written: u64,
    cap: u64,
    done: bool,
}

impl BundleUpload {
    /// Append a chunk, refusing once the cap would be passed.
    ///
    /// Checked *before* the write, so the cap bounds what reaches the disk rather than describing
    /// what already did.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), BundleError> {
        use tokio::io::AsyncWriteExt;
        let next = self.written.saturating_add(chunk.len() as u64);
        if next > self.cap {
            return Err(BundleError::TooLarge { cap: self.cap });
        }
        self.file.write_all(chunk).await?;
        self.written = next;
        Ok(())
    }

    /// Publish the archive under its final name and return how many bytes it holds.
    ///
    /// `sync_all` because the reader is another container and core is about to be replaced by the
    /// very work this file feeds — the bytes have to survive without this process.
    pub async fn finish(mut self) -> Result<u64, BundleError> {
        use tokio::io::AsyncWriteExt;
        self.file.flush().await?;
        self.file.sync_all().await?;
        tokio::fs::rename(&self.tmp, &self.final_path).await?;
        self.done = true;
        Ok(self.written)
    }
}

impl Drop for BundleUpload {
    /// Abandon a transfer that did not finish.
    ///
    /// Every failure path ends here — a client that disconnects mid-upload, the byte cap, a write
    /// error — so no caller has to remember to remove the partial file, and none of them can
    /// forget on some new error path added later.
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// The highest declared floor — the one that actually binds.
///
/// Ordered by parsed semver, not by string and not by migration number: a later migration may
/// declare a *lower* floor than an earlier one, and only the highest constrains the database.
/// A row whose `min_core` does not parse is kept as a candidate and treated as **higher than any
/// parseable version**, because an unreadable floor is not evidence that going back is safe.
#[must_use]
fn binding_floor(mut declared: Vec<CompatFloor>) -> Option<CompatFloor> {
    declared.sort_by(
        |a, b| match (parse_version(&a.min_core), parse_version(&b.min_core)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, None) => a.since_version.cmp(&b.since_version),
        },
    );
    declared.pop()
}

/// Parse a version that may be written as a bare semver or as a `v`-prefixed release tag.
#[must_use]
fn parse_version(s: &str) -> Option<Version> {
    Version::parse(s.trim().trim_start_matches('v')).ok()
}

/// Is this a release tag this deployment will act on?
///
/// **The narrowest thing that can work, on purpose.** The image repository is fixed by the sidecar's
/// own environment and cannot be set over the API (ADR-050 decision 2), so a tag is the only part of
/// an image reference a request can influence — and this is what keeps it from being a reference at
/// all. `v` plus a semver, with an optional `-beta`/`-rc` suffix; nothing else.
///
/// What that forbids matters more than what it allows: no `/`, so it cannot name another repository;
/// no `:` or `@`, so it cannot smuggle a second tag or a digest; no shell metacharacter, no space
/// and no newline, so it cannot break out of the `key=value` line the updater parses, and cannot
/// become a second argument to anything.
#[must_use]
pub fn is_valid_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    // Length bound first: everything below is linear, but an unbounded value has no business
    // reaching a file another container reads.
    if rest.is_empty() || rest.len() > 40 {
        return false;
    }
    let (core, suffix) = match rest.split_once('-') {
        Some((c, s)) => (c, Some(s)),
        None => (rest, None),
    };
    let numeric = |s: &str| !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit());
    let mut parts = core.split('.');
    let (Some(a), Some(b), Some(c), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if !numeric(a) || !numeric(b) || !numeric(c) {
        return false;
    }
    match suffix {
        None => true,
        // `beta1`, `rc2` — alphanumeric only, so no separator of any kind survives.
        Some(s) => !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()),
    }
}

/// Reduce a username to something that cannot alter the shape of the request file.
///
/// Usernames come from local accounts, LDAP and OIDC, so they are not under our control: an
/// external IdP may hand back a display name containing a newline or an `=`. This value is only
/// ever an attribution string, so flattening it costs nothing and removes the entire question.
#[must_use]
fn sanitize_actor(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

/// The tag string to write for `command`, or the reason this request must not be written.
///
/// Split out of [`UpgradeRepo::request`] so the decision is testable without a filesystem or a
/// `PgPool`, the same reason [`watch_step`] is a free function. What it protects is narrow and
/// worth stating: `refresh` carries no release, so the guard has to admit `None` — and the way
/// that goes wrong is a *tagless `apply`* reaching the socket-holding container, which is exactly
/// what [`UpgradeRepo::request`] exists to stand in front of.
fn checked_tag(command: Command, tag: Option<&str>) -> anyhow::Result<&str> {
    match tag {
        Some(t) => {
            anyhow::ensure!(is_valid_tag(t), "invalid release tag");
            Ok(t)
        }
        None => {
            anyhow::ensure!(
                !command.needs_tag(),
                "{} requires a release tag",
                command.as_str()
            );
            // The field stays, empty: the updater parses a fixed set of lines and a missing one
            // would be a different shape, which is what `REQUEST_SCHEMA` is for.
            Ok("")
        }
    }
}

/// Take exclusive responsibility for settling run `id`. Returns whether this caller won.
///
/// `create_new` fails when the marker already exists, and the test-and-create is atomic in the
/// filesystem, so exactly one caller wins even across processes — two cores racing at startup
/// settle the run once, and a core restarting for an unrelated reason does not re-settle an old one.
///
/// **The marker is a new file; `status.json` is left alone.** Claiming used to be a rename *of* the
/// status onto the marker, which destroys the run — the Upgrade page's `last_run` and the 409 that
/// stops a second apply both read that file, so settling would have blanked the outcome on the one
/// screen an operator opens straight afterwards. Nobody saw it because the caller's race meant the
/// rename never executed; fixing the race would have shipped the regression.
fn claim_run(dir: &Path, id: &str) -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(format!("status.{id}.logged")))
        .is_ok()
}

/// Serialize a request as the `key=value` lines the updater parses.
///
/// Every value is constrained before it gets here — the tag by [`is_valid_tag`], the actor by
/// [`sanitize_actor`], the rest generated — so this cannot emit a line the updater would misread.
/// Kept separate from the file write so that property is testable without a filesystem.
#[must_use]
/// The audit line for a run that has reported an outcome.
///
/// Split out and named because not every run installs a release: [`Command::Bus`] names no target,
/// and the upgrade wording would have written `upgrade succeeded -> ?` into the audit log for a
/// change that upgraded nothing. The log is what answers "who turned the bus on", so it has to say
/// which thing happened.
fn audit_action(run: &RunStatus) -> String {
    if [
        Command::Bus,
        Command::Sflow,
        Command::Netflow,
        Command::ApiPort,
    ]
    .iter()
    .any(|c| run.command == c.as_str())
    {
        format!(
            "{} {} ({})",
            run.command,
            run.state,
            run.message.as_deref().unwrap_or("no detail")
        )
    } else {
        format!(
            "upgrade {} -> {} ({})",
            run.state,
            run.target.as_deref().unwrap_or("?"),
            run.message.as_deref().unwrap_or("no detail")
        )
    }
}

/// A field name [`UpgradeRepo::request_with`] will write. Lowercase and underscores only.
pub fn is_request_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 32
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
}

/// A field value [`UpgradeRepo::request_with`] will write.
///
/// Alphanumerics and a handful of separators — enough for a mode word, a password and a host name,
/// and short of anything a shell would treat specially. Empty is allowed: "this field is not
/// applicable to this request" has to be expressible, and the sidecar tests for it.
pub fn is_request_value(value: &str) -> bool {
    value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@:/-".contains(&b))
}

fn request_body(
    schema: u32,
    id: &str,
    command: &str,
    tag: &str,
    requested_by: &str,
    now: i64,
) -> String {
    format!(
        "schema={schema}\nid={id}\ncommand={command}\ntag={tag}\nrequested_by={}\nrequested_at={now}\n",
        sanitize_actor(requested_by)
    )
}

/// Is the updater's heartbeat recent enough to call the mechanism ready?
///
/// Separating "stopped" from "off" is the point. Both render as no upgrade being possible, but one
/// is a deployment choice and the other is a fault, and a page that shows them identically teaches
/// an operator to ignore the wrong one (ADR-040's `/flags` discipline).
#[must_use]
pub fn heartbeat_is_fresh(written_at: i64, check_interval_secs: u64, now: i64) -> bool {
    if now < written_at {
        // Clock skew between containers. Treat a heartbeat from the future as present rather than
        // as infinitely stale — the sidecar clearly wrote it.
        return true;
    }
    let allowance = check_interval_secs.saturating_mul(u64::from(HEARTBEAT_STALE_AFTER));
    let age = now.saturating_sub(written_at).unsigned_abs();
    age <= allowance.max(60)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Every command core can write. Hand-written because Rust cannot enumerate variants; it is
    /// what `every_command_is_accepted_by_the_sidecar` iterates.
    const COMMANDS: &[Command] = &[
        Command::Apply,
        Command::Bundle,
        Command::Refresh,
        Command::Bus,
        Command::Relocate,
        Command::Sflow,
        Command::Netflow,
        Command::ApiPort,
    ];

    fn run_in_state(state: &str) -> RunStatus {
        RunStatus {
            id: "78269f5f-a498-4faa-9aea-41f6210b501d".to_owned(),
            command: "apply".to_owned(),
            target: Some("v0.2.2".to_owned()),
            state: state.to_owned(),
            step: None,
            message: None,
            started_at: 1_786_444_236,
            finished_at: None,
            requested_by: Some("horry".to_owned()),
        }
    }

    /// The regression. core is recreated by the very `compose` step it is watching, so it boots
    /// while the run still reads `running` — 7 seconds before the outcome was written, measured on
    /// the test server. Treating that first read as "nothing to do" is what left every completed
    /// upgrade unaudited and every window open to its bound.
    #[test]
    fn a_run_still_in_flight_makes_the_watch_wait_not_stop() {
        assert_eq!(
            watch_step(Some(&run_in_state("running")), false),
            WatchStep::Wait
        );
    }

    #[test]
    fn a_run_that_reported_an_outcome_settles_whatever_the_outcome_was() {
        for state in ["succeeded", "failed", "rejected"] {
            assert_eq!(
                watch_step(Some(&run_in_state(state)), false),
                WatchStep::Settle,
                "{state} is an outcome; a failed upgrade needs its audit row and its window closed \
                 just as much as a successful one"
            );
        }
    }

    /// The bound has to win eventually, or a run that never reports holds the task open for good.
    #[test]
    fn the_watch_gives_up_once_the_window_it_would_close_has_expired() {
        assert_eq!(
            watch_step(Some(&run_in_state("running")), true),
            WatchStep::Stop
        );
    }

    /// The common case by far: an ordinary restart, no upgrade in sight. Waiting the whole bound
    /// for a run that does not exist would be a task per boot doing nothing.
    #[test]
    fn no_run_at_all_stops_immediately() {
        assert_eq!(watch_step(None, false), WatchStep::Stop);
    }

    fn run_at(state: &str, step: &str) -> RunStatus {
        RunStatus {
            step: Some(step.to_owned()),
            ..run_in_state(state)
        }
    }

    /// ADR-050 Inc.9: the restart watch opens the window at the restart and at no other step.
    ///
    /// The backup is the step that matters: 40 minutes on a PoC deployment, with core up the whole
    /// time. Opening there is what paused the fleet for nothing and let the window expire first.
    #[test]
    fn the_restart_watch_opens_only_at_the_restart() {
        let id = run_in_state("running").id;
        for step in ["start", "pull", "backup"] {
            assert_eq!(
                restart_watch(Some(&run_at("running", step)), &id, false, false),
                RestartWatch::Wait,
                "{step} restarts nothing yet"
            );
        }
        for step in ["compose", "verify"] {
            assert_eq!(
                restart_watch(Some(&run_at("running", step)), &id, false, false),
                RestartWatch::Open,
                "{step} is the restart, or just past it"
            );
        }
    }

    /// A run that ended before its restart failed earlier, and restarts nothing to pause for.
    #[test]
    fn a_run_that_ends_before_its_restart_opens_no_window() {
        let id = run_in_state("running").id;
        for state in ["failed", "rejected", "succeeded"] {
            assert_eq!(
                restart_watch(Some(&run_at(state, "backup")), &id, false, false),
                RestartWatch::Stop,
                "{state}"
            );
        }
        // An outcome written at the restart step is still an outcome, not a restart to come.
        assert_eq!(
            restart_watch(Some(&run_at("failed", "compose")), &id, false, false),
            RestartWatch::Stop
        );
    }

    /// status.json names the previous run until the updater picks this one up: wait for that, but
    /// not for ever, and never act on another run's restart.
    #[test]
    fn the_restart_watch_waits_for_its_own_run_and_gives_up_on_an_updater_that_never_comes() {
        let other = run_at("running", "compose");
        assert_eq!(
            restart_watch(Some(&other), "another-run", false, false),
            RestartWatch::Wait,
            "another run's restart is not this one's"
        );
        assert_eq!(
            restart_watch(None, "another-run", false, false),
            RestartWatch::Wait
        );
        assert_eq!(
            restart_watch(Some(&other), "another-run", true, false),
            RestartWatch::Stop
        );
        assert_eq!(
            restart_watch(None, "another-run", true, false),
            RestartWatch::Stop
        );
        // A run that has been picked up is no longer subject to the pick-up bound…
        let id = other.id.clone();
        assert_eq!(
            restart_watch(Some(&run_at("running", "backup")), &id, true, false),
            RestartWatch::Wait
        );
        // …only to the overall one.
        assert_eq!(
            restart_watch(Some(&run_at("running", "backup")), &id, true, true),
            RestartWatch::Stop
        );
    }

    /// ADR-050 Inc.9 decision 29: the updater asks for the window and waits for core's answer
    /// after the backup's verdict and before anything is installed or recreated, at the step the
    /// restart watch opens on, under the file name core writes.
    #[test]
    fn the_updater_waits_for_the_restart_window_before_it_recreates() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let at = |what: &str, needle: &str| {
            apply
                .find(needle)
                .unwrap_or_else(|| panic!("{what} is gone from the apply procedure"))
        };
        let verdict = at(
            "the backup's verdict",
            r#"[ "$$BK_RC" -eq 0 ] || fail backup "the pre-upgrade backup failed""#,
        );
        let ask = at(
            "asking core for the window, at the step the watch opens on",
            r#"say running compose "asking core to pause alerting for the restart""#,
        );
        let wait = at(
            "waiting for core's answer, by the name core writes",
            &format!(r#"[ "$$(cat "$$D/{RESTART_WINDOW_FILE}" 2>/dev/null)" != "$$RUN" ]"#),
        );
        let install = at(
            "installing the target composition",
            r#"say running compose "installing the $$TAG composition""#,
        );
        let recreate = at(
            "recreating the containers",
            r#"docker compose -p "$$PROJ" -f docker-compose.deploy.yml $$LOCAL up -d"#,
        );
        assert!(
            verdict < ask && ask < wait && wait < install && install < recreate,
            "the window must be asked for after the backup and before anything restarts"
        );
        assert!(is_restart_step(Some("compose")));
    }

    /// Claiming must not consume the status: `last_run` still has to answer afterwards, because the
    /// Upgrade page reads it to show the operator how the thing they just pressed turned out.
    #[test]
    fn claiming_a_run_leaves_its_status_readable() {
        let dir = std::env::temp_dir().join(format!("yagra-claim-{}", new_run_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let status = dir.join("status.json");
        std::fs::write(&status, r#"{"state":"succeeded"}"#).unwrap();

        assert!(claim_run(&dir, "abc"), "the first caller claims the run");
        assert!(status.exists(), "claiming must not consume status.json");
        assert!(
            !claim_run(&dir, "abc"),
            "a second caller must lose, or two cores write two audit rows for one upgrade"
        );
        assert!(
            claim_run(&dir, "def"),
            "a different run is a different claim"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    fn floor(since: i64, min_core: &str) -> CompatFloor {
        CompatFloor {
            min_core: min_core.to_owned(),
            reason: "test".to_owned(),
            since_version: since,
        }
    }

    /// The reason this is not `MAX(min_core)` in SQL, stated as a test.
    #[test]
    fn the_binding_floor_is_the_highest_version_not_the_highest_string() {
        let picked = binding_floor(vec![floor(80, "0.2.9"), floor(90, "0.2.10")]).unwrap();
        assert_eq!(picked.min_core, "0.2.10", "0.2.10 > 0.2.9 numerically");
        assert_eq!(picked.since_version, 90);
    }

    /// A later migration may relax the floor; the earlier, higher one still binds.
    #[test]
    fn the_binding_floor_is_not_simply_the_newest_migration() {
        let picked = binding_floor(vec![floor(80, "0.4.0"), floor(90, "0.3.0")]).unwrap();
        assert_eq!(picked.min_core, "0.4.0");
        assert_eq!(picked.since_version, 80);
    }

    #[test]
    fn no_declarations_means_no_floor() {
        assert!(binding_floor(vec![]).is_none());
    }

    /// An unreadable floor must not be sorted below a readable one and quietly dropped.
    #[test]
    fn an_unparseable_floor_outranks_every_parseable_one() {
        let picked = binding_floor(vec![floor(80, "0.9.0"), floor(90, "not-a-version")]).unwrap();
        assert_eq!(picked.min_core, "not-a-version");
    }

    #[test]
    fn a_release_tag_is_accepted_in_the_forms_this_project_actually_publishes() {
        for ok in ["v0.2.1", "v1.0.0", "v0.2.10", "v0.3.0-beta1", "v1.2.3-rc2"] {
            assert!(is_valid_tag(ok), "{ok} is a tag this repository publishes");
        }
    }

    /// The list that matters: everything here would turn a tag into something other than a tag.
    #[test]
    fn a_tag_can_never_become_an_image_reference_or_a_second_argument() {
        for bad in [
            "",
            "latest",                 // not a release
            "0.2.1",                  // no `v`
            "v0.2",                   // not three components
            "v0.2.1.4",               // four
            "v0.2.x",                 // non-numeric
            "evil/yagra-core:v0.2.1", // another repository
            "v0.2.1 --privileged",    // a second argument
            "v0.2.1\nid=other",       // a second line in the request file
            "v0.2.1;rm -rf /",        // a second command
            "v0.2.1$(id)",            // substitution
            "v0.2.1`id`",             // substitution, the other spelling
            "v0.2.1@sha256:deadbeef", // a digest
            "v0.2.1:latest",          // a second tag
            "../../etc/passwd",       // traversal
            "v0.2.1-beta_1",          // separator inside the suffix
        ] {
            assert!(!is_valid_tag(bad), "{bad:?} must be refused");
        }
        // Unbounded input never reaches a file another container reads.
        assert!(!is_valid_tag(&format!("v0.2.{}", "1".repeat(64))));
    }

    /// The request file's shape cannot be altered by anything a caller supplies.
    #[test]
    fn a_request_is_one_line_per_field_whatever_the_actor_is_called() {
        let body = request_body(1, "run-1", "apply", "v0.2.2", "admin", 1_700_000_000);
        assert_eq!(
            body,
            "schema=1\nid=run-1\ncommand=apply\ntag=v0.2.2\nrequested_by=admin\n\
             requested_at=1700000000\n"
        );
        // An IdP-supplied display name cannot add a line or a second `=`.
        let hostile = request_body(1, "run-1", "apply", "v0.2.2", "a\nid=evil=x", 0);
        assert_eq!(hostile.lines().count(), 6, "still six fields");
        assert!(hostile.contains("requested_by=aidevilx"));
        // An actor with nothing usable in it is named, not blank.
        assert!(request_body(1, "i", "apply", "v0.2.2", "///", 0).contains("requested_by=unknown"));
    }

    /// `refresh` is the one command with nothing to act on, and the guard that lets it through must
    /// not become a way to write a tagless `apply`. Both directions are asserted because only one
    /// of them is the dangerous one: a tagless `apply` reaching a socket-holding container is the
    /// failure this whole function exists to prevent.
    #[test]
    fn only_a_command_that_names_no_release_may_be_requested_without_one() {
        assert!(Command::Apply.needs_tag());
        assert!(Command::Bundle.needs_tag());
        assert!(!Command::Refresh.needs_tag());

        assert_eq!(
            checked_tag(Command::Refresh, None).expect("refresh names no release"),
            ""
        );
        for cmd in [Command::Apply, Command::Bundle] {
            assert!(
                checked_tag(cmd, None).is_err(),
                "{} must not be written without a release to act on",
                cmd.as_str()
            );
        }
        // A tag that *is* supplied is still checked, for every command — admitting `None` must not
        // become a second, laxer way in.
        for cmd in COMMANDS {
            assert_eq!(
                checked_tag(*cmd, Some("v0.2.2")).expect("a real tag"),
                "v0.2.2"
            );
            assert!(checked_tag(*cmd, Some("latest ; rm -rf /")).is_err());
        }

        // And the empty tag lands as a field rather than as a missing line: the sidecar parses a
        // fixed shape, and changing the shape is what `REQUEST_SCHEMA` would have to be bumped for.
        let body = request_body(REQUEST_SCHEMA, "run-1", "refresh", "", "admin", 0);
        assert!(body.contains("command=refresh\n"), "{body:?}");
        assert!(body.contains("tag=\n"), "{body:?}");
        assert_eq!(body.lines().count(), 6, "still six fields");
    }

    /// "The sidecar is off" and "the sidecar has died" must not render as the same thing.
    #[test]
    fn a_heartbeat_goes_stale_relative_to_its_own_cadence() {
        let hourly = 3600;
        assert!(
            heartbeat_is_fresh(1_000_000, hourly, 1_000_000),
            "just written"
        );
        assert!(heartbeat_is_fresh(1_000_000, hourly, 1_000_000 + 3 * 3600));
        assert!(!heartbeat_is_fresh(
            1_000_000,
            hourly,
            1_000_000 + 3 * 3600 + 1
        ));

        // A daily cadence is not declared dead after an hour.
        let daily = 86_400;
        assert!(heartbeat_is_fresh(1_000_000, daily, 1_000_000 + 86_400));

        // A very short interval still gets a floor, so a one-second cadence is not permanently stale.
        assert!(heartbeat_is_fresh(1_000_000, 1, 1_000_000 + 30));

        // Container clock skew must not read as "stopped".
        assert!(heartbeat_is_fresh(1_000_000, hourly, 999_000));
    }

    /// The one mirror this feature creates: the commands Rust can write ⟷ the commands the shell
    /// sidecar accepts. Nothing else compares them, and the failure is silent — core writes a
    /// request the updater answers "unsupported command" to, which reads as a bug in the updater.
    #[test]
    fn every_command_is_accepted_by_the_sidecar() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        assert!(
            compose.contains("yagra-updater"),
            "read the wrong file — the updater service is not in it"
        );
        // Only the dispatch on the command: the procedures below it name some commands in a `case` of
        // their own, and one of those arms would answer for a missing one here.
        let (_, dispatch) = compose
            .split_once("case \"$$CMD\" in")
            .expect("the updater dispatches on the command");
        // Every word of every `a|b|c)` arm: several commands may share one line.
        let arms: std::collections::HashSet<&str> = dispatch
            .lines()
            .filter_map(|line| line.split_once(')'))
            .map(|(patterns, _)| patterns.trim())
            .filter(|p| {
                p.chars()
                    .all(|c| c.is_ascii_lowercase() || matches!(c, '-' | '|'))
            })
            .flat_map(|p| p.split('|'))
            .collect();
        for cmd in COMMANDS {
            assert!(
                arms.contains(cmd.as_str()),
                "the updater's command list has no `{})` arm, so core can ask for a command it \
                 will refuse",
                cmd.as_str()
            );
        }
    }

    /// The extra fields [`Command::Bus`] carries have to survive the same round trip the standard
    /// ones do — and, more importantly, a value that could forge another field has to be refused
    /// *before* the file a root container reads exists.
    #[test]
    fn an_extra_request_field_cannot_forge_another_line() {
        assert!(is_request_key("bus_mode"));
        assert!(!is_request_key("bus mode"), "a space is not a field name");
        assert!(!is_request_key("Bus_Mode"), "uppercase is not a field name");
        assert!(!is_request_key(""), "an empty field name names nothing");

        assert!(is_request_value("on"));
        assert!(is_request_value(""), "not-applicable must be expressible");
        assert!(is_request_value("aB9-_.@:/x"));
        // The one that matters. Without the newline ban, `command=apply` in a password would make
        // the updater read a different command than the one core asked for.
        assert!(!is_request_value("on\ncommand=apply"));
        assert!(!is_request_value("a b"), "a space would end a shell word");
        assert!(!is_request_value(&"x".repeat(129)), "past the length cap");
    }

    /// The audit log is what answers "who turned the bus on", so a run that installed no release
    /// must not be recorded as an upgrade to an unnamed version.
    #[test]
    fn a_bus_change_is_audited_as_a_bus_change_not_as_an_upgrade_to_nothing() {
        let mut run = run_in_state("succeeded");
        run.command = "bus".to_owned();
        run.target = None;
        run.message = Some("remote pollers are now accepted".to_owned());
        let line = audit_action(&run);
        assert!(line.starts_with("bus succeeded"), "{line}");
        assert!(!line.contains("-> ?"), "{line}");
        // …and an actual upgrade still reads the way it always did.
        let up = run_in_state("succeeded");
        assert!(audit_action(&up).starts_with("upgrade succeeded -> v0.2.2"));
    }

    /// A flow reception change is audited under its own command, with its outcome and its detail,
    /// never as an upgrade to an unnamed version (ADR-278).
    #[test]
    fn a_flow_reception_change_is_audited_as_itself() {
        for (command, message) in [
            ("sflow", "sFlow reception is now open"),
            ("netflow", "NetFlow reception is now closed"),
            ("api-port", "the HTTP API port is now closed"),
        ] {
            let mut run = run_in_state("failed");
            run.command = command.to_owned();
            run.target = None;
            run.message = Some(message.to_owned());
            let line = audit_action(&run);
            assert_eq!(line, format!("{command} failed ({message})"));
        }
    }

    /// The bus command names no release, so the tag guard must let it through — and `apply` must
    /// still be refused without one, or the guard has stopped guarding.
    #[test]
    fn the_bus_command_needs_no_release_tag_but_apply_still_does() {
        assert!(!Command::Bus.needs_tag());
        assert!(Command::Apply.needs_tag());
        assert!(checked_tag(Command::Bus, None).is_ok());
        assert!(checked_tag(Command::Apply, None).is_err());
    }

    /// The script with its comment lines removed.
    ///
    /// 🚨 **Prose about the mechanism is not the mechanism, and every source-text check here has
    /// to say so.** Two of these were caught by their own comments on 2026-09-04: the launch scan
    /// below read the sentence "the procedure runs in a `docker run --rm` container" as a launch
    /// with no mount, and the tidy-up check read its own "Never `docker image prune -a`" as a
    /// prune. In both cases the reported defect was, word for word, the note explaining why the
    /// defect had been avoided — a failure mode `api/guards.rs` hit first and for the same reason.
    ///
    /// Line-based, so offsets shrink but their **order** is unchanged: a check that compares two
    /// positions gets the same answer here as in the original.
    pub fn without_comments(script: &str) -> String {
        script
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every `docker run …` in the updater's script, each folded back into one string across its
    /// backslash-continued lines. A launch is only as safe as its whole argument list, so a scan
    /// that stopped at the first line would read every one of them as mountless.
    pub fn docker_run_invocations(compose: &str) -> Vec<String> {
        let compose = without_comments(compose);
        let mut out = Vec::new();
        let mut lines = compose.lines();
        while let Some(line) = lines.next() {
            if !line.contains("docker run") {
                continue;
            }
            let mut inv = line.to_owned();
            while inv.trim_end().ends_with('\\') {
                let Some(next) = lines.next() else { break };
                inv.push('\n');
                inv.push_str(next);
            }
            out.push(inv);
        }
        out
    }

    /// The updater's `command:` block, minus the two procedures it hands to containers.
    ///
    /// Those procedures run somewhere the updater does not, so a rule about what the updater may
    /// touch has to be asked of what is left after they are removed.
    fn updater_body_without_its_procedures(compose: &str) -> (String, String) {
        let from = compose
            .find("  yagra-updater:")
            .expect("the updater service is in this file");
        let to = compose
            .find("\nconfigs:\n")
            .expect("the file ends with its configs");
        let mut body = compose[from..to].to_owned();
        let mut removed = String::new();
        for name in ["APPLY", "BUS", "RECEPTION", "RELOCATE"] {
            let open = format!("<<'{name}'");
            let close = format!("\n        {name}\n");
            let start = body.find(&open).unwrap_or_else(|| {
                panic!("the {name} procedure is gone, so this check has nothing to exclude")
            });
            let end = body[start..]
                .find(&close)
                .map(|i| start + i + close.len())
                .unwrap_or_else(|| panic!("the {name} heredoc does not end where this expects"));
            removed.push_str(&body[start..end]);
            body.replace_range(start..end, "");
        }
        (body, removed)
    }

    /// The deployment directory must be mounted into **every container the updater launches** at the
    /// path the **host**
    /// knows it by, because `docker compose up -d` stamps its own working directory onto every
    /// container it creates and the updater reads that label back to find the directory next time.
    ///
    /// Mount it at a tidy `/project` and the label records a path that exists only inside a
    /// container that has since exited. Nothing notices until the *next* upgrade, which mounts that
    /// path, gets the empty directory Docker helpfully creates, and dies in the backup step against
    /// a stack it cannot find. Measured on the test server 2026-08-12: v0.2.2 → v0.2.3 and back
    /// both succeeded, and every attempt after them failed in under a second reporting "the
    /// pre-upgrade backup failed" — which named the wrong step, in the wrong component.
    ///
    /// The poison lands only when an apply recreates the *updater itself*, i.e. when the two
    /// releases spell that service differently. That is why it survived the feature's first two
    /// real upgrades: nothing here is exercised until the composition changes.
    ///
    /// ⚠️ **This asked about one container until 2026-08-25, and the second one did not have the
    /// mount.** `bus` ran its work in the updater's own body rather than a throwaway container, so
    /// it addressed `$WORKDIR` from the one process that cannot see it and was refused every single
    /// time — "Accept remote pollers" had never once succeeded since it shipped (ADR-065 Inc.5).
    /// A rule stated about *the* container is one the third path is free to break, so this walks
    /// every `docker run` in the script and asserts a floor on how many it found.
    #[test]
    fn every_container_the_updater_launches_sees_the_deployment_directory() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let launches = docker_run_invocations(&compose);
        assert!(
            launches.len() >= 3,
            "expected at least the apply, the bus and the relocation launch, found {} — a scan \
             that has stopped matching reports the same 'nothing wrong' as a healthy script",
            launches.len()
        );
        for launch in &launches {
            assert!(
                launch.contains(r#"-v "$$WORKDIR:$$WORKDIR""#),
                "a container the updater launches cannot see the deployment directory, so any \
                 compose it runs there is refused — or labels the stack with a path that does not \
                 exist on the host:\n{launch}"
            );
        }
        // Named, so a launch deleted rather than fixed cannot satisfy the floor on its own.
        let all = launches.concat();
        for path in [
            "yagra-upgrade-",
            "yagra-bus-",
            "yagra-$$CMD-",
            "yagra-relocate-",
        ] {
            assert!(
                all.contains(path),
                "no container the updater launches is `{path}…`"
            );
        }
        for stale in [r#"WORKDIR:/project"#, "cd /project"] {
            assert!(
                !compose.contains(stale),
                "`{stale}` is the mount point that poisoned the labels; the apply steps address \
                 the deployment directory by $WORKDIR now"
            );
        }
    }

    /// The other half of that rule: the updater's **own body** must never reach into the deployment
    /// directory, because it has no mount for it — only the containers it launches do.
    ///
    /// This is the check that would have caught ADR-065 Inc.5 bug 2 the day it was written. The
    /// `bus` command wrote `$WORKDIR/.env` and ran `cd "$WORKDIR" && docker compose …` from the
    /// updater itself, so the *identical* `[ -f "$WORKDIR/docker-compose.deploy.yml" ]` guard passed
    /// inside the apply container and could never pass inside the updater. What kept it unfound for
    /// its whole life is the shape of the refusal: it reported a misconfigured deployment ("the
    /// compose label this reads names …"), and the path it named was correct and the file was
    /// there. Measured on a lab deployment, 2026-08-25.
    ///
    /// ⚠️ Its healthy answer is "found nothing", so it has to tell that apart from "looked at
    /// nothing". Both needles are asserted **present** in the half that was cut out, and the half
    /// that was searched is asserted to be substantial.
    #[test]
    fn the_updater_itself_never_reaches_into_the_deployment_directory() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let (body, removed) = updater_body_without_its_procedures(&compose);
        // The accept side. Without it a slice that took the whole script with it would pass by
        // having nothing left to search.
        for needle in [r#"cd "$$WORKDIR""#, "$$WORKDIR/.env"] {
            assert!(
                removed.contains(needle),
                "`{needle}` is not in the procedures the containers run — either it moved somewhere \
                 it cannot work, or this check is cutting the wrong half out"
            );
        }
        let left = body.lines().count();
        assert!(
            left > 100,
            "only {left} lines left to search; the heredoc slice took the updater with it"
        );
        for needle in [r#"cd "$$WORKDIR""#, "$$WORKDIR/"] {
            assert!(
                !body.contains(needle),
                "the updater's own body reaches the deployment directory with `{needle}`, and it \
                 holds no mount for one. Every command written that way is refused at runtime, with \
                 a message that blames the deployment rather than this line"
            );
        }
    }

    /// The repair the guard above prints must actually repair something, and the obvious spelling
    /// does not.
    ///
    /// `docker compose up -d` recreates only containers whose definition changed. After a poisoned
    /// apply that is core, web and poller — their image reference moved — while the updater reports
    /// `Running`, because the composition it just installed describes it exactly as it is. But
    /// `label()` inspects `$SELF`: the updater reads its **own** label, so the one container a plain
    /// `up -d` leaves alone is the only one whose label is ever read. The command completes, prints
    /// four green lines, and changes nothing that matters — a repair that reports success while
    /// leaving the deployment broken is worse than one that fails.
    ///
    /// Verified with `docker compose --dry-run` on the test server, 2026-08-12, in exactly the state
    /// a v0.2.3 → v0.2.4 upgrade leaves behind. `--force-recreate yagra-updater` re-stamps the label
    /// and the next apply resolves its `WORKDIR` correctly.
    ///
    /// This is not a rare path: **every deployment on v0.2.3 or earlier reaches it once.** The apply
    /// is run by the updater of the release being *replaced*, so a fix to the updater cannot apply
    /// itself to the upgrade that delivers it, and since the fix edits this service definition the
    /// recreate — and therefore the bad label — is guaranteed rather than possible.
    ///
    /// ⚠️ **Every line carrying that message, not the first one.** Since ADR-065 Inc.5 there are
    /// two — the apply's and the bus change's — and `find()` would have kept checking the apply's
    /// forever while the newer one said whatever it liked.
    #[test]
    fn the_repair_the_apply_prints_recreates_the_container_whose_label_is_read() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let refusals: Vec<&str> = compose
            .lines()
            .filter(|l| l.contains("does not hold this deployment's docker-compose.deploy.yml"))
            .collect();
        assert!(
            refusals.len() >= 2,
            "expected the apply and the bus change to refuse a WORKDIR holding no composition; \
             found {}",
            refusals.len()
        );
        for step0 in refusals {
            assert!(
                step0.contains("--force-recreate yagra-updater"),
                "this refusal must name the only command that re-stamps the label it reads; a bare \
                 `up -d` reports success and repairs nothing. Offending message: {step0}"
            );
            assert!(
                !step0.contains("once from it"),
                "the repair must not be described as running from $WORKDIR — that is the poisoned \
                 path, and it is the reason this message is being printed. Offending message: \
                 {step0}"
            );
        }
    }

    /// `.env` holds `POSTGRES_PASSWORD` and, once the switch is on, both bus passwords — and the
    /// bus change rewrites it from a container running as root. `mv` carries the **temp file's**
    /// mode and owner onto the real file, so the rewrite has to seed them from the file it replaces.
    ///
    /// Measured on a lab deployment the first time this code ever ran (2026-08-25, ADR-065 Inc.5):
    /// `0600 ubuntu:ubuntu` became `0644 root:root`. Nothing failed and nothing was logged. The
    /// switch reported exactly the state it was asked for, with three plaintext passwords newly
    /// readable by every account on the host — which is why this is a test and not a comment.
    #[test]
    fn rewriting_the_host_env_keeps_the_permissions_it_found() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let (_, procedures) = updater_body_without_its_procedures(&compose);
        // Every definition, not the first: the bus change and the flow reception change (ADR-278)
        // each carry their own, because each runs in a container that sees only its own procedure.
        let starts: Vec<usize> = procedures
            .match_indices("set_env()")
            .map(|(i, _)| i)
            .collect();
        assert!(
            starts.len() >= 2,
            "expected the bus and the flow reception change to rewrite the host's .env; found {}",
            starts.len()
        );
        for start in starts {
            let body = &procedures[start..];
            let body = &body[..body
                .find("\n        }")
                .expect("the set_env function is terminated")];
            assert!(
                body.contains(r#"cp -p "$$E" "$$E.tmp""#),
                "the .env rewrite does not seed its temp file from the file it replaces, so `mv` \
                 stamps this container's umask onto a file holding plaintext passwords:\n{body}"
            );
            // The atomic move is the other half of the same line, and dropping it to fix the mode
            // would trade a leak for a truncated .env, which loses POSTGRES_PASSWORD for good.
            assert!(
                body.contains(r#"mv "$$E.tmp" "$$E""#),
                "the .env rewrite is no longer atomic:\n{body}"
            );
        }
    }

    /// `handle()` removes the request file partway down, and `field` reads that same file. So a
    /// value read below the removal is silently the empty string — not an error, not a warning, an
    /// arm that refuses its own valid input.
    ///
    /// 🚨 This is not hypothetical and it is not cheap. Relocation shipped this way (2026-09-09):
    /// the `relocate)` arm read all ten of its fields inside the arm, every one came back empty,
    /// and the WebUI reported "unsupported relocation mode" for a request whose mode was `push`.
    /// The `bus)` arm is the reason it looked right — its fields ARE hoisted, and copying the arm's
    /// shape without copying that is the whole mistake.
    ///
    /// Reading a field early costs one `sed` per command. Reading it late costs a feature.
    #[test]
    fn no_field_is_read_after_the_request_file_is_removed() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let (body, _) = updater_body_without_its_procedures(&compose);
        let body = without_comments(&body);

        let start = body
            .find("handle() {")
            .expect("the updater defines handle()");
        // The closing brace sits at handle()'s own indentation, so that is where the body ends.
        let indent: String = body[..start]
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .chars()
            .take_while(|c| c.is_whitespace())
            .collect();
        let rest = &body[start..];
        let end = rest
            .find(&format!("\n{indent}}}"))
            .expect("handle() is closed at its own indentation");
        let handle = &rest[..end];

        let cut = handle
            .find(r#"rm -f "$$D/request""#)
            .expect("handle() removes the request file it read");
        let (before, after) = handle.split_at(cut);

        let late: Vec<&str> = after
            .lines()
            .filter(|l| l.contains("$$(field "))
            .map(str::trim)
            .collect();
        assert!(
            late.is_empty(),
            "these lines call `field` after handle() removed the request file, so each reads an \
             empty string and the arm refuses valid input without saying why:\n  {}",
            late.join("\n  ")
        );

        // Count what was inspected. A detector that found nothing to check would otherwise pass
        // exactly like one that checked everything and approved it.
        let hoisted = before.matches("$$(field ").count();
        assert!(
            hoisted >= 15,
            "only {hoisted} `field` reads were found above the removal; the scan is looking in the \
             wrong place, because handle() hoists at least the request's own six plus bus's three \
             plus relocation's ten"
        );
    }

    /// `refresh` must not write a status file, and only the shell can be asked whether it does.
    ///
    /// `status.json` means "a run", and three things read it: the Upgrade page's last-run card, the
    /// 409 that stops a second apply, and [`UpgradeRepo::settle_finished_run`] — which would *claim*
    /// it, write an `upgrade succeeded` audit row for an upgrade that never happened, and close a
    /// maintenance window it never opened. Nothing on the Rust side can catch that, because the
    /// writer is the sidecar; so this reads the arm and asserts it calls neither writer.
    #[test]
    fn the_refresh_arm_writes_no_status_file() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let arm = format!("{})", Command::Refresh.as_str());
        let start = compose.find(&arm).expect("the refresh arm exists");
        // Up to the arm terminator: `;;` ends a case arm in POSIX sh.
        let body = &compose[start..];
        let body = &body[..body.find(";;").expect("the arm is terminated")];
        for writer in ["reject ", "say ", "status.json"] {
            assert!(
                !body.contains(writer),
                "the refresh arm reaches `{writer}`, so a refresh would overwrite the last run:\n\
                 {body}"
            );
        }
        assert!(
            body.contains("list_releases"),
            "the refresh arm does not refresh anything:\n{body}"
        );
    }

    /// The second Rust ⟷ shell mirror: the key core writes into the hand-off volume ⟷ the
    /// expression the sidecar greps it out with. A drift here fails silently in the worst
    /// direction — the sidecar would read no value, treat the mechanism as enabled, and the
    /// operator's switch would appear to work while changing nothing on the side that acts.
    #[test]
    fn the_sidecar_reads_the_settings_key_core_writes() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        // Built at runtime from the constants, so the test cannot pass by matching itself.
        let expr = format!("s/^{SETTINGS_ENABLED_KEY}=//p");
        assert!(
            compose.contains(&expr),
            "the updater does not parse `{expr}`, so core's switch would never reach it"
        );
        assert!(
            compose.contains(&format!("$$D/{SETTINGS_FILE}")),
            "the updater reads a different file from the one core writes"
        );
    }

    /// The staged file's name is a name because the id cannot be anything else.
    #[test]
    fn a_run_id_cannot_name_a_path() {
        assert!(is_run_id(&new_run_id()));
        assert!(is_run_id("0f8fad5b-d9cb-469f-a165-70867728950e"));
        for bad in [
            "",
            "../../etc/passwd",
            "0f8fad5b-d9cb-469f-a165-70867728950e/x",
            "0f8fad5b-d9cb-469f-a165-7086772895",    // too short
            "0f8fad5b-d9cb-469f-a165-70867728950ee", // too long
            "0f8fad5b-d9cb-469f-a165-708677289.0e",  // a dot would split the extension
            "0f8fad5b d9cb 469f a165 70867728950e",
        ] {
            assert!(!is_run_id(bad), "{bad:?} must not become a file name");
        }
    }

    /// Refusing early is the point: the peak holds the archive and what `docker load` unpacks.
    #[test]
    fn the_space_needed_covers_the_archive_and_what_it_unpacks_into() {
        let gig = 1024 * 1024 * 1024;
        assert!(
            bundle_space_needed(gig) > 2 * gig,
            "the tar plus its layers"
        );
        // An absurd length must not wrap into a small number and pass the check.
        assert_eq!(bundle_space_needed(u64::MAX), u64::MAX);
    }

    /// A transfer that stops partway leaves nothing behind, and the cap stops bytes rather than
    /// reporting on them afterwards.
    #[tokio::test]
    async fn an_unfinished_archive_is_removed_and_the_cap_bounds_what_reaches_the_disk() {
        let dir = std::env::temp_dir().join(format!("yagra-bundle-{}", new_run_id()));
        let id = new_run_id();
        let part = dir.join(format!("{id}.tar.part"));
        let done = dir.join(format!("{id}.tar"));

        // Over the cap: the write is refused and the partial file goes with the dropped upload.
        {
            let mut up = stage_bundle(&dir, &id, 8).await.expect("staged");
            up.write(b"1234").await.expect("under the cap");
            let err = up.write(b"56789").await.expect_err("over the cap");
            assert!(matches!(err, BundleError::TooLarge { cap: 8 }));
        }
        assert!(!part.exists(), "the partial archive must not survive");
        assert!(!done.exists(), "and it must certainly not be published");

        // A completed transfer is renamed, which is what makes it visible to the updater.
        {
            let mut up = stage_bundle(&dir, &id, 8).await.expect("staged");
            up.write(b"abc").await.expect("under the cap");
            assert_eq!(up.finish().await.expect("finished"), 3);
        }
        assert!(!part.exists(), "the staging name is gone");
        assert_eq!(std::fs::read(&done).expect("published"), b"abc");

        assert!(matches!(
            stage_bundle(&dir, "../evil", 8).await,
            Err(BundleError::BadRunId)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn avail(tags: &[&str]) -> Vec<AvailableRelease> {
        tags.iter()
            .map(|t| AvailableRelease {
                tag: (*t).to_owned(),
                core_digest: None,
            })
            .collect()
    }

    /// The bug this function exists to stop, as a test.
    ///
    /// With an empty `schema_compat` the page offered twenty rollbacks and every one of them was a
    /// binary that cannot start against this schema — measured on the real v0.2.1 image, which
    /// embeds migrations up to 0077 and has no `relax_ignore_missing`.
    #[test]
    fn a_rollback_below_the_floor_is_offered_but_refused() {
        let floor = floor(78, "0.2.2");
        let offers = release_offers(
            &avail(&["v0.3.0", "v0.2.2", "v0.2.1", "v0.1.6"]),
            "0.2.2",
            Some(&floor),
            &[],
        );
        let by = |t: &str| offers.iter().find(|o| o.tag == t).cloned();

        assert!(by("v0.2.2").is_none(), "the running version is not a move");
        let up = by("v0.3.0").unwrap();
        assert_eq!(up.direction, OfferDirection::Upgrade);
        assert!(
            up.blocked.is_none(),
            "forward is never blocked by the floor"
        );
        for old in ["v0.2.1", "v0.1.6"] {
            let o = by(old).unwrap();
            assert_eq!(o.direction, OfferDirection::Rollback);
            assert_eq!(
                o.blocked,
                Some(OfferBlock::BelowFloor),
                "{old} cannot start"
            );
        }
    }

    /// No declared floor means every applied migration is reversible, so a rollback is allowed.
    #[test]
    fn without_a_floor_a_rollback_is_offered() {
        let offers = release_offers(&avail(&["v0.2.0"]), "0.2.1", None, &[]);
        assert_eq!(offers[0].direction, OfferDirection::Rollback);
        assert!(offers[0].blocked.is_none());
    }

    /// The reason this is not a string comparison in TypeScript.
    #[test]
    fn direction_is_decided_by_semver_not_by_text() {
        let offers = release_offers(&avail(&["v0.2.10"]), "0.2.9", None, &[]);
        assert_eq!(
            offers[0].direction,
            OfferDirection::Upgrade,
            "0.2.10 is newer than 0.2.9; as text it sorts before it"
        );
    }

    /// Anything unreadable — the tag or the floor — is refused rather than assumed safe.
    #[test]
    fn an_unreadable_version_is_never_offered_as_a_safe_move() {
        let odd = release_offers(&avail(&["nightly"]), "0.2.1", None, &[]);
        assert_eq!(odd[0].direction, OfferDirection::Rollback);
        assert_eq!(odd[0].blocked, Some(OfferBlock::Unknown));

        let bad_floor = floor(78, "not-a-version");
        let offers = release_offers(&avail(&["v0.2.0"]), "0.2.1", Some(&bad_floor), &[]);
        assert_eq!(offers[0].blocked, Some(OfferBlock::Unknown));
    }

    // ── The N-2 gate (ADR-050 decision 8, made real by ADR-051 decision 10) ─────────────────────

    fn build(id: &str, version: Option<&str>, self_upgrades: bool) -> PollerBuild {
        in_pool("default", id, version, self_upgrades)
    }

    /// The same, when the test is about coverage rather than about versions.
    fn in_pool(pool: &str, id: &str, version: Option<&str>, self_upgrades: bool) -> PollerBuild {
        PollerBuild {
            id: id.to_owned(),
            pool: pool.to_owned(),
            version: version.map(str::to_owned),
            upgrade: None,
            self_upgrades,
            // Prepared unless a test says otherwise, for the same reason `online` is: these
            // fixtures are about versions and coverage, and a site that has vouched for itself is
            // the one that leaves those assertions saying what they said before Inc.7. The
            // unprepared case is spelled out where it is the subject.
            site_prepared: true,
            // Live unless a test says otherwise: the offline case is the exception and is worth
            // spelling out at the one call site that wants it.
            online: true,
        }
    }

    // ── The tail of core's own upgrade (ADR-051 Inc.8) ──────────────────────────────────────────

    /// The wait ends when every chosen poller is connected, and not before — the decision on
    /// a lab deployment was made with one of the two chosen pollers still to beat.
    #[test]
    fn a_selection_has_arrived_only_once_every_chosen_poller_is_connected() {
        let chosen = ["edge-a".to_owned(), "edge-b".to_owned()];
        let a = || in_pool("site", "edge-a", Some("0.3.21"), true);
        let b = || in_pool("site", "edge-b", Some("0.3.21"), true);

        assert!(
            selection_arrived(&[a(), b()], Some(&chosen)),
            "both back — the accepting case first, or a wait that never ends would pass"
        );
        assert!(
            !selection_arrived(&[a()], Some(&chosen)),
            "edge-b has not beaten since core restarted, so the registry does not know it"
        );
        assert!(
            !selection_arrived(
                &[
                    a(),
                    PollerBuild {
                        online: false,
                        ..b()
                    }
                ],
                Some(&chosen)
            ),
            "known but not live is not back"
        );
        assert!(
            !selection_arrived(&[a()], None),
            "with no selection there is no list to complete, so the wait runs its length"
        );
    }

    /// Who moves goes through `movable_to`, exactly as the buttons' choice does, and a chosen poller
    /// that did not come back is named instead of dropped.
    #[test]
    fn a_post_upgrade_plan_moves_the_connected_and_names_the_rest() {
        let fleet = vec![
            in_pool("site", "edge-a", Some("0.3.21"), true),
            // Already on the target: recreating it would change nothing.
            in_pool("site", "edge-c", Some("0.3.22"), true),
            // Connected, behind, and not chosen.
            in_pool("other", "edge-d", Some("0.3.21"), true),
        ];
        let chosen = [
            "edge-a".to_owned(),
            "edge-b".to_owned(),
            "edge-c".to_owned(),
        ];
        let plan = post_upgrade_plan(&fleet, "v0.3.22", "0.3.22", Some(&chosen));
        assert_eq!(plan.moving, vec!["edge-a".to_owned()]);
        assert_eq!(
            plan.not_connected,
            vec!["edge-b".to_owned()],
            "chosen and never seen since the restart: named, not silently left out"
        );
        assert_eq!(plan.not_movable, vec!["edge-c".to_owned()]);

        // No selection recorded means everyone who can move, and nobody can be named as missing.
        let all = post_upgrade_plan(&fleet, "v0.3.22", "0.3.22", None);
        assert_eq!(all.moving, vec!["edge-a".to_owned(), "edge-d".to_owned()]);
        assert!(all.not_connected.is_empty());
        assert!(all.not_movable.is_empty());
    }

    /// The constraint ADR-050 wrote down and nothing enforced: with a poller two releases behind the
    /// target, the bus is outside its N/N-1 promise the moment the run finishes — and the button was
    /// exactly as pressable as any other.
    #[test]
    fn a_jump_that_would_strand_a_poller_two_releases_back_is_refused() {
        let ladder = avail(&["v0.2.3", "v0.2.2", "v0.2.1"]);
        let offers = release_offers(&ladder, "0.2.1", None, &["0.2.1".to_owned()]);
        let by = |t: &str| offers.iter().find(|o| o.tag == t).cloned().unwrap();

        assert!(
            by("v0.2.2").blocked.is_none(),
            "one release apart is exactly what N/N-1 promises"
        );
        assert_eq!(
            by("v0.2.3").blocked,
            Some(OfferBlock::PollersBehind),
            "two apart leaves the poller unsupported"
        );
    }

    /// A blocked offer stays on the list. Same discipline as the floor: a version that looks absent
    /// reads as "never released", which sends the operator looking for a problem that is not there.
    #[test]
    fn a_blocked_jump_is_still_listed() {
        let offers = release_offers(
            &avail(&["v0.2.3", "v0.2.2", "v0.2.1"]),
            "0.2.1",
            None,
            &["0.2.1".to_owned()],
        );
        assert!(offers.iter().any(|o| o.tag == "v0.2.3"));
    }

    /// A poller that upgrades inside the same run is never a reason to refuse: its skew does not
    /// outlive the operation. Getting this wrong would block the single-host deployment — the
    /// commonest shape there is, and the one with nothing to strand.
    #[test]
    fn a_poller_that_rides_along_never_blocks_a_jump() {
        let ladder = avail(&["v0.2.3", "v0.2.2", "v0.2.1"]);
        // Same fleet, same lag — the only difference is who carries it.
        let stranded = release_offers(&ladder, "0.2.1", None, &["0.2.1".to_owned()]);
        let carried = release_offers(&ladder, "0.2.1", None, &[]);
        assert_eq!(
            stranded.iter().find(|o| o.tag == "v0.2.3").unwrap().blocked,
            Some(OfferBlock::PollersBehind)
        );
        assert!(carried
            .iter()
            .find(|o| o.tag == "v0.2.3")
            .unwrap()
            .blocked
            .is_none());
    }

    /// Distance is counted in releases, not in version arithmetic: `0.1.19 → 0.2.0` is one step, and
    /// no rule over the numbers themselves reads it that way.
    #[test]
    fn distance_is_measured_in_releases_not_in_version_numbers() {
        let ladder = avail(&["v0.2.0", "v0.1.19", "v0.1.18"]);
        let offers = release_offers(&ladder, "0.1.19", None, &["0.1.19".to_owned()]);
        assert!(
            offers
                .iter()
                .find(|o| o.tag == "v0.2.0")
                .unwrap()
                .blocked
                .is_none(),
            "a major/minor bump is still just the next release"
        );
    }

    /// A poller that has never reported a version cannot be judged, so it does not block. The gate
    /// must not fire hardest where it knows least — that is how a safety check becomes the thing
    /// operators route around.
    #[test]
    fn an_unreadable_poller_version_does_not_block_anything() {
        let ladder = avail(&["v0.2.3", "v0.2.2", "v0.2.1"]);
        let offers = release_offers(&ladder, "0.2.1", None, &["not-a-version".to_owned()]);
        assert!(offers
            .iter()
            .find(|o| o.tag == "v0.2.3")
            .unwrap()
            .blocked
            .is_none());
    }

    /// The split core cannot make on its own: a co-located poller is upgraded by the same `up -d`,
    /// a remote one is not, and nothing on the bus tells them apart. Only the updater's own project
    /// listing does.
    ///
    /// 🚨 **The accepting case is asserted first.** A `components` that returned an empty list, or
    /// one that marked nothing upgradable, would satisfy every exclusion below while making the
    /// whole dialog empty — which looks exactly like a deployment with nothing to upgrade.
    #[test]
    fn the_components_list_splits_the_fleet_by_project_and_by_capability() {
        let fleet = vec![
            build("core-host-poller", Some("0.2.2"), false),
            build("edge-tokyo-1", Some("0.2.1"), true),
            build("edge-osaka-1", Some("0.2.0"), false),
            build("edge-nagoya-1", None, false),
        ];
        let rows = components(
            &fleet,
            Some(&["core-host-poller".to_owned()]),
            "0.2.2",
            true,
        );

        // core is always the first row, and it is the only one of its kind.
        assert_eq!(rows[0].id, CORE_COMPONENT_ID);
        assert_eq!(rows[0].kind, ComponentKind::Core);
        assert_eq!(
            rows.iter()
                .filter(|r| r.kind == ComponentKind::Core)
                .count(),
            1
        );

        let row = |id: &str| {
            rows.iter()
                .find(|r| r.id == id)
                .unwrap_or_else(|| panic!("{id} should be listed"))
        };
        assert!(
            row("edge-tokyo-1").upgradable && !row("edge-tokyo-1").co_located,
            "a remote site with a updater is an ordinary, selectable row"
        );
        assert!(
            row("core-host-poller").upgradable && row("core-host-poller").co_located,
            "in core's project: it moves, but not separately"
        );
        assert_eq!(
            row("core-host-poller").reason,
            Some(ComponentReason::CoLocated)
        );
        assert!(!row("edge-osaka-1").upgradable);
        assert_eq!(
            row("edge-osaka-1").reason,
            Some(ComponentReason::NoSiteUpdater)
        );
        assert!(
            !row("edge-nagoya-1").upgradable,
            "never reported a version and has no updater either"
        );
    }

    /// A site is warned about unless it has said an upgrade is safe there (ADR-051 Inc.7).
    ///
    /// 🚨 **Both directions, in one test, on purpose.** "Nothing is flagged" is satisfied by a
    /// field wired to a constant `false`, and that is the regression that costs a site: the button
    /// then reads exactly as it did before this existed. So the unprepared row and the prepared one
    /// are asserted together, against the same `components` call.
    ///
    /// The default is the loud one. A poller that has never heard of the field, one whose sidecar
    /// has stopped, and one running an older release all arrive here identically — as an absent
    /// capability — and all three deserve the warning. The only answer this may not give is the
    /// reassuring one.
    #[test]
    fn a_site_that_does_not_declare_itself_prepared_is_flagged() {
        let fleet = vec![
            PollerBuild {
                site_prepared: false,
                ..build("edge-tokyo-1", Some("0.3.3"), true)
            },
            build("edge-osaka-1", Some("0.3.3"), true),
        ];
        let rows = components(&fleet, Some(&[]), "0.3.4", true);
        let row = |id: &str| {
            rows.iter()
                .find(|r| r.id == id)
                .unwrap_or_else(|| panic!("{id} should be listed"))
        };
        assert!(
            row("edge-tokyo-1").needs_site_prep,
            "a site that has not vouched for itself must be named before the press, not after"
        );
        assert!(
            !row("edge-osaka-1").needs_site_prep,
            "a site whose updater declared itself prepared is an ordinary row; a warning that \
             fires on every site reads the same as one that fires on the right site"
        );
    }

    /// Only a row an upgrade would carry to a site on its own can need that site prepared.
    ///
    /// Four ways a row is not that, and each is a live poller in this fixture so none of them
    /// passes for want of a row to test. core is replaced by the updater on this host; a
    /// co-located poller goes with core's compose project; an offline one is handed nothing; one
    /// with no site updater is not moved at all. Every one of them lacks the capability, so a
    /// condition that only asked about the capability would flag all five.
    ///
    /// **The floor counts rows inspected**, because "no row was flagged" is the healthy answer
    /// here and has to be distinguishable from "the fixture stopped producing rows".
    #[test]
    fn only_a_row_an_upgrade_would_move_can_need_preparation() {
        let unprepared = |id: &str, self_upgrades: bool, online: bool| PollerBuild {
            site_prepared: false,
            online,
            ..build(id, Some("0.3.3"), self_upgrades)
        };
        let fleet = vec![
            unprepared("core-host-poller", false, true),
            unprepared("edge-offline", true, false),
            unprepared("edge-no-updater", false, true),
            unprepared("edge-tokyo-1", true, true),
        ];
        let rows = components(
            &fleet,
            Some(&["core-host-poller".to_owned()]),
            "0.3.4",
            true,
        );
        assert_eq!(rows.len(), 5, "core plus the four pollers");

        let flagged: Vec<&str> = rows
            .iter()
            .filter(|r| r.needs_site_prep)
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(
            flagged,
            vec!["edge-tokyo-1"],
            "only the row an upgrade moves to a site of its own may be flagged"
        );
    }

    /// With no project listing, nothing is co-located — and that has to be the *cautious* answer.
    ///
    /// The previous types answered `None` for the whole plan in this state, which the page then had
    /// to render as "nobody asked". Making it a property of a row means the list is always
    /// complete; what it must not do is *invent* a co-location, because that would exclude a real
    /// remote site from every upgrade with nothing on screen saying so.
    #[test]
    fn without_the_updaters_project_listing_no_row_claims_to_be_co_located() {
        let fleet = vec![build("local", Some("0.2.2"), false)];
        let rows = components(&fleet, None, "0.2.2", true);
        assert!(!rows[1].co_located);
        assert_eq!(rows[1].reason, Some(ComponentReason::NoSiteUpdater));
    }

    /// A poller core has not heard from is listed, and cannot be acted on.
    ///
    /// 🚨 This is the row that used to be missing entirely. The fleet was filtered to live pollers
    /// before it reached the screen, so a site killed by its own upgrade dropped out of the list and
    /// the deployment reported itself **aligned** — the most misleading answer available.
    #[test]
    fn an_offline_poller_is_listed_and_is_not_upgradable() {
        let fleet = vec![PollerBuild {
            online: false,
            ..build("edge-gone", Some("0.2.1"), true)
        }];
        let rows = components(&fleet, None, "0.2.2", true);
        assert_eq!(rows.len(), 2, "core plus the offline site");
        assert_eq!(rows[1].id, "edge-gone");
        assert!(!rows[1].upgradable);
        assert_eq!(rows[1].reason, Some(ComponentReason::Offline));
        assert!(
            movable_to(&rows, "0.2.2", None).is_empty(),
            "nothing can be handed to a site that is not on the bus"
        );
    }

    /// A pool is dark only when the rolling upgrade leaves it with nobody, and "nobody" counts
    /// *live pollers*, not upgrade targets (ADR-051 Inc.4 decision 19).
    ///
    /// Both directions are asserted: the false positive that made an older answer wrong, and the
    /// true positive that is the reason to report anything at all.
    #[test]
    fn a_pool_is_dark_only_when_its_last_live_poller_is_the_one_being_replaced() {
        let fleet = vec![
            // One site, nobody to hand to — the case the warning exists for.
            in_pool("tokyo", "edge-tokyo-1", Some("0.2.1"), true),
            // Three in Osaka, one of which self-upgrades. Two keep polling: not dark.
            in_pool("osaka", "edge-osaka-1", Some("0.2.1"), true),
            in_pool("osaka", "edge-osaka-2", Some("0.2.1"), false),
            in_pool("osaka", "edge-osaka-3", Some("0.2.1"), false),
            // Two in Nagoya, both self-upgrading. Serial, so one always survives.
            in_pool("nagoya", "edge-nagoya-1", Some("0.2.1"), true),
            in_pool("nagoya", "edge-nagoya-2", Some("0.2.1"), true),
        ];
        let rows = components(&fleet, None, "0.2.2", true);
        let moving: Vec<&str> = movable_to(&rows, "0.2.2", None)
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(dark_pools(&fleet, &moving), vec!["tokyo".to_owned()]);
    }

    /// The warning follows the checkboxes, which is the whole reason it stopped being a field.
    ///
    /// 🚨 A pool of two where **both** are ticked survives, because the queue is serial; the same
    /// pool where the operator unticked one is not dark either. But a pool of two whose second
    /// poller is offline *is* dark the moment its live one is ticked — and none of those three
    /// answers is reachable from a list computed once, before anything was selected.
    #[test]
    fn dark_pools_are_recomputed_from_the_selection_not_from_everything_that_could_move() {
        let fleet = vec![
            in_pool("nagoya", "edge-nagoya-1", Some("0.2.1"), true),
            in_pool("nagoya", "edge-nagoya-2", Some("0.2.1"), true),
            in_pool("kobe", "edge-kobe-1", Some("0.2.1"), true),
            PollerBuild {
                online: false,
                ..in_pool("kobe", "edge-kobe-2", Some("0.2.1"), true)
            },
        ];
        let rows = components(&fleet, None, "0.2.2", true);
        let ids = |sel: Option<&[String]>| -> Vec<String> {
            let m: Vec<&str> = movable_to(&rows, "0.2.2", sel)
                .iter()
                .map(|r| r.id.as_str())
                .collect();
            dark_pools(&fleet, &m)
        };
        assert_eq!(
            ids(None),
            vec!["kobe".to_owned()],
            "kobe's other poller is offline, so moving the live one leaves nobody"
        );
        assert!(
            ids(Some(&["edge-nagoya-1".to_owned()])).is_empty(),
            "one of two live pollers: the other keeps polling"
        );
        assert!(
            ids(Some(&[])).is_empty(),
            "nothing selected, nothing goes dark"
        );
    }

    /// Who a press acts on (ADR-051 Inc.4 decision 17, ADR-051 Inc.6 decision 22).
    ///
    /// 🚨 The accepting case is first and is the load-bearing one: a filter that returned nothing
    /// would satisfy every exclusion below while making the button permanently absent — which looks
    /// exactly like a fleet that is already aligned.
    #[test]
    fn a_press_moves_every_self_upgrading_poller_not_on_the_target() {
        let fleet = vec![
            build("behind", Some("0.3.1"), true),
            // Ahead of core: still a target, because that skew is the direction the bus does not
            // promise. Moving it back is a downgrade, and the confirmation says so — not this.
            build("ahead", Some("0.3.3"), true),
            build("aligned", Some("0.3.2"), true),
            // The tag spelling must not decide it; `v0.3.2` and `0.3.2` are one version.
            build("aligned-tagged", Some("v0.3.2"), true),
            // No sidecar: core would send a command nothing reads.
            build("no-updater", Some("0.3.1"), false),
            // Never reported a version: cannot be judged, so it is not acted on.
            build("silent", None, true),
        ];
        let rows = components(&fleet, None, "0.3.2", true);
        let ids = |tag: &str, sel: Option<&[String]>| -> Vec<String> {
            movable_to(&rows, tag, sel)
                .iter()
                .map(|r| r.id.clone())
                .collect()
        };
        assert_eq!(ids("0.3.2", None), vec!["ahead", "behind"]);
        assert_eq!(
            ids("v0.3.2", None).len(),
            2,
            "the `v` is a tag convention and must not change who is targeted"
        );

        // The selection narrows it, and an id naming nothing is simply not there.
        assert_eq!(
            ids("0.3.2", Some(&["behind".to_owned(), "ghost".to_owned()])),
            vec!["behind"]
        );
        // 🚨 An empty selection is not the same as no selection. Confusing the two would upgrade the
        // whole fleet the moment an operator unticked every row.
        assert!(ids("0.3.2", Some(&[])).is_empty());
    }

    /// Which rows go *backwards*, so the confirmation can name them.
    ///
    /// 🚨 **`0.3.10` is newer than `0.3.9`**, and comparing the two as text says the opposite. That
    /// is the one comparison in this module that must not be subtly wrong — it is the same
    /// `semver` ordering `binding_floor` uses to decide whether a rollback is offered at all, which
    /// is exactly why the WebUI is not allowed a second implementation of it.
    #[test]
    fn a_poller_ahead_of_core_is_marked_as_a_downgrade_and_text_order_is_not_used() {
        let fleet = vec![
            build("behind", Some("0.3.1"), true),
            build("ahead", Some("0.4.0"), true),
            // Text order puts "0.3.10" before "0.3.9"; semver does not. Core is 0.3.9 here, so this
            // one is ahead — a string comparison would call it behind and quietly downgrade a site
            // while the dialog promised an upgrade.
            build("double-digit", Some("0.3.10"), true),
            // Unreadable: still moved (a site on an unknown build is the thing being fixed), but
            // not *claimed* to be a downgrade, because nothing here proves the direction.
            build("gibberish", Some("nightly"), true),
        ];
        let rows = components(&fleet, None, "0.3.9", true);
        assert_eq!(
            movable_to(&rows, "0.3.9", None)
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            vec!["ahead", "behind", "double-digit", "gibberish"],
            "everything off this version is moved, readable or not"
        );
        let back: Vec<&str> = rows
            .iter()
            .filter(|r| r.moves_back)
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(back, vec!["ahead", "double-digit"]);

        // And with core ahead of everyone, nothing is a downgrade.
        assert!(components(&fleet, None, "9.9.9", true)
            .iter()
            .all(|r| !r.moves_back));
    }

    /// The visible half of Inc.4 decision 18: the row an operator watches carries that site's own
    /// report, and only that site's.
    ///
    /// The failure this refuses is not "no progress shows" — it is progress showing against the
    /// **wrong poller**, which is what a second lookup keyed by id would eventually produce and
    /// which reads as a working site while the stuck one looks idle. So the assertion is per row,
    /// and it includes a row that must be `None`: a set where every row is populated cannot tell a
    /// correct join from one that hands the same report to everybody.
    #[test]
    fn each_component_row_carries_its_own_sites_report_and_no_others() {
        let report = |state: yagra_bus::UpgradeReportState, step: &str| {
            Some(PollerUpgradeProgress::from(&yagra_bus::UpgradeReport {
                run_id: "run-1".to_owned(),
                command: yagra_bus::UpgradeReportCommand::Prefetch,
                state,
                step: step.to_owned(),
                message: "pulling".to_owned(),
            }))
        };
        let with = |id: &str, version: &str, upgrade: Option<PollerUpgradeProgress>| PollerBuild {
            id: id.to_owned(),
            pool: "default".to_owned(),
            version: Some(version.to_owned()),
            site_prepared: true,
            self_upgrades: true,
            online: true,
            upgrade,
        };
        let fleet = vec![
            with(
                "pulling",
                "0.3.1",
                report(yagra_bus::UpgradeReportState::Running, "pull"),
            ),
            with("quiet", "0.3.1", None),
            with(
                "aligned",
                "0.3.2",
                report(yagra_bus::UpgradeReportState::Succeeded, "start"),
            ),
        ];

        let rows = components(&fleet, None, "0.3.2", true);
        let row = |id: &str| {
            rows.iter()
                .find(|r| r.id == id)
                .unwrap_or_else(|| panic!("{id} should be listed"))
        };
        assert_eq!(
            row("pulling").progress,
            report(yagra_bus::UpgradeReportState::Running, "pull")
        );
        assert_eq!(
            row("quiet").progress,
            None,
            "a site with no updater must stay blank, not inherit its neighbour's report"
        );
        assert_eq!(
            movable_to(&rows, "0.3.2", None).len(),
            2,
            "the site already on the target is listed, and is not a target"
        );
    }

    /// The selection has to survive core's own restart, and only for the run it was made for.
    ///
    /// 🚨 **This is the one claim in this increment that a unit test can only half-reach.** The real
    /// failure needs two processes: the core that writes the file is replaced by the upgrade, and
    /// the core that reads it is the one that came back. What is testable here is the contract
    /// between them — write, read once, and never let a leftover file speak for a different run.
    /// The other half is an on-hardware check: untick a site, upgrade core, and see that the site
    /// did **not** move.
    #[tokio::test]
    async fn a_poller_selection_is_returned_once_and_only_to_its_own_run() {
        let dir = std::env::temp_dir().join(format!("yagra-sel-{}", new_run_id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let repo = UpgradeRepo::new(
            PgPool::connect_lazy("postgres://unused").expect("lazy pool"),
            Some(dir.clone()),
            DEFAULT_BUNDLE_MAX_BYTES,
        );

        // Nothing recorded reads as "every poller that can move" — the behaviour this route had
        // before the field existed, and the state a wiped volume degrades to.
        assert_eq!(repo.take_poller_selection("run-a"), None);

        repo.write_poller_selection("run-a", &["edge-1".to_owned(), "edge-2".to_owned()])
            .expect("write");
        assert_eq!(
            repo.take_poller_selection("run-a"),
            Some(vec!["edge-1".to_owned(), "edge-2".to_owned()]),
        );
        // Consumed: a second settle of the same run must not re-apply it.
        assert_eq!(repo.take_poller_selection("run-a"), None);

        // 🚨 A file left over from a run that never settled must not steer the next one. Without the
        // id check it would, and the rows the operator unticked *this* time would be decided by a
        // dialog from last week.
        repo.write_poller_selection("run-a", &["edge-1".to_owned()])
            .expect("write");
        assert_eq!(repo.take_poller_selection("run-b"), None);
        assert_eq!(
            repo.take_poller_selection("run-a"),
            None,
            "a mismatch consumes the file too, or it would wait for a run whose id happens to match"
        );

        // An empty selection is not the same as no selection: it means nothing moves. Reading it as
        // `None` would upgrade the whole fleet the moment an operator unticked every row.
        repo.write_poller_selection("run-c", &[]).expect("write");
        assert_eq!(repo.take_poller_selection("run-c"), Some(vec![]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A deployment with no hand-off directory has no core upgrade for a selection to survive, so
    /// writing one is a no-op rather than an error — the poller-only path must not fail there.
    #[tokio::test]
    async fn a_deployment_with_no_hand_off_directory_records_nothing_and_does_not_fail() {
        let repo = UpgradeRepo::new(
            PgPool::connect_lazy("postgres://unused").expect("lazy pool"),
            None,
            DEFAULT_BUNDLE_MAX_BYTES,
        );
        assert!(repo
            .write_poller_selection("run-a", &["edge-1".to_owned()])
            .is_ok());
        assert_eq!(repo.take_poller_selection("run-a"), None);
    }

    /// The apply procedure on its own — the half that runs in the throwaway privileged container.
    ///
    /// [`updater_body_without_its_procedures`] returns both procedures concatenated, which is the
    /// wrong shape for a rule about *order inside* one of them: `BUS` would contribute positions
    /// too, and an assertion about "before" would then be comparing offsets in two different
    /// programs.
    fn apply_procedure(compose: &str) -> String {
        let start = compose
            .find("APPLY=$$(cat <<'APPLY'")
            .expect("the apply procedure is still a heredoc in this file");
        let rest = &compose[start..];
        let end = rest
            .find("\n        APPLY\n")
            .expect("the apply heredoc is terminated");
        without_comments(&rest[..end])
    }

    /// One shell statement starting at `at`, folded across its backslash-continued lines.
    ///
    /// A fixed-size window is the wrong unit here and was wrong the first time: 600 characters from
    /// `docker create` ran past its own failure branch into the next statement's
    /// `docker rm … >/dev/null`, which legitimately discards output, and reported the step it had
    /// already read as correct.
    fn statement_at(script: &str, at: usize) -> String {
        let mut out = String::new();
        for line in script[at..].lines() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
            if !line.trim_end().ends_with('\\') {
                break;
            }
        }
        out
    }

    /// The free-space check has to come **before** the backup, and the order is the whole point.
    ///
    /// Step 1 writes a full PostgreSQL dump and a VictoriaMetrics snapshot onto the host, and step
    /// 2 unpacks three images beside them. Measured 2026-09-04 on a GCP test deployment: v0.2.17 →
    /// v0.3.0 failed at `pull` with the disk at 100%, having first written several hundred MB of
    /// backup onto the disk it was about to find full. A check placed after either of those is not
    /// a weaker version of this one — it is the bug (ADR-050 decision 15).
    #[test]
    fn the_disk_check_runs_before_anything_is_written() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        // 🚨 Anchored on the code that measures and the code that compares, never on the setting's
        // NAME. The name also appears in the refusal's own text ("Set YAGRA_UPGRADE_MIN_FREE_BYTES
        // in .env…"), and a first version of this test looked for the name: deleting the entire
        // check left the message behind and the test went green. A needle that the failure message
        // contains is a needle that survives the failure.
        let measures = apply
            .find("df -P -k")
            .expect("the apply procedure no longer measures free space");
        let compares = apply
            .find(r#""$$FREE_KB" -ge"#)
            .expect("the apply procedure measures free space but never compares it to the floor");
        let check = measures.max(compares);
        for (what, needle) in [
            ("the pre-upgrade backup", "sh /tmp/backup.sh"),
            ("the image pull", "docker pull "),
            ("the archive load", "docker load -i"),
        ] {
            let writes = apply
                .find(needle)
                .unwrap_or_else(|| panic!("{what} is gone from the apply procedure"));
            assert!(
                check < writes,
                "the free-space check is placed after {what}, so a full host is written to before \
                 it is refused — which is the failure this check exists to prevent"
            );
        }
    }

    /// The pre-upgrade backup leaves the metrics out unless the VictoriaMetrics image changes, and
    /// that decision fixes the order of four steps (ADR-050 decisions 21–22).
    ///
    /// The target composition is the only place the next VictoriaMetrics image is written, and it
    /// can be read only once the target core image is on the host — so the pull comes first, then
    /// the composition is staged in /tmp, then the backup runs, and only then is the staged file
    /// installed. Install it before the backup and the backup's `docker compose ps` reads the
    /// version it is not backing up; take the backup before the staging and there is nothing to
    /// compare against, which would silently mean "always skip" or "always take".
    #[test]
    fn the_backup_decides_on_the_metrics_from_the_target_composition() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let at = |what: &str, needle: &str| {
            apply
                .find(needle)
                .unwrap_or_else(|| panic!("{what} is gone from the apply procedure"))
        };
        let pull = at("the image pull", "docker pull ");
        let stage = at(
            "staging the target composition",
            r#"docker cp "$$CID:/usr/share/yagra/docker-compose.deploy.yml" /tmp/target-compose.yml"#,
        );
        let running = at(
            "reading the running VictoriaMetrics image",
            "com.docker.compose.service=victoriametrics",
        );
        let next = at(
            "reading the target VictoriaMetrics image",
            "image:[[:space:]]*\\(victoriametrics\\/victoria-metrics:",
        );
        let backup = at(
            "the pre-upgrade backup",
            "YAGRA_BACKUP_SKIP_METRICS=$$SKIPM sh /tmp/backup.sh",
        );
        let install = at(
            "installing the staged composition",
            r#"cp /tmp/target-compose.yml "$$WORKDIR/docker-compose.deploy.yml""#,
        );
        assert!(
            pull < stage,
            "the composition is staged before the image it comes from is pulled"
        );
        assert!(
            stage < next,
            "the target image is read before the composition is staged"
        );
        assert!(
            running < backup && next < backup,
            "the backup runs before both VictoriaMetrics images are known, so it cannot decide \
             whether to take the metrics"
        );
        assert!(
            backup < install,
            "the target composition is installed before the backup, so the backup runs against \
             the version it is not backing up"
        );
        // Skipping is the case that needs evidence; anything unreadable must take the metrics.
        assert!(
            apply.contains(r#"if [ -n "$$VM_NOW" ] && [ "$$VM_NOW" = "$$VM_NEXT" ]; then"#),
            "the metrics are skipped on something weaker than two equal, non-empty images"
        );
        assert_eq!(
            apply.matches("sh /tmp/backup.sh").count(),
            1,
            "the backup is run on more than one path, and only one of them decides on the metrics"
        );
    }

    /// The metrics copy shows progress, and the progress cannot change the outcome (ADR-050 Inc.8).
    ///
    /// On a PoC deployment the copy ran 40 minutes behind one unchanging sentence, so a watcher
    /// now re-states the step while the backup runs. What this pins is the part that would hurt
    /// if it drifted: the backup's own exit status is the verdict, the watcher is stopped and
    /// reaped on BOTH outcomes before `fail` can write the final status, its ticks go to
    /// `status.json` alone (not 160 lines of `log.ndjson`), and it is started only when the
    /// metrics are actually being copied. The loop itself was exercised against a growing file in
    /// the `docker:*-cli` image the procedure runs in.
    #[test]
    fn the_backup_progress_watcher_never_decides_the_backup() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let at = |what: &str, needle: &str| {
            apply
                .find(needle)
                .unwrap_or_else(|| panic!("{what} is gone from the apply procedure"))
        };
        let run = at(
            "the backup run in the background",
            "YAGRA_BACKUP_SKIP_METRICS=$$SKIPM sh /tmp/backup.sh ) &",
        );
        let watch = at(
            "the watcher, started only when the metrics are copied",
            r#"if [ "$$SKIPM" = 0 ]; then backup_progress "$$BK_PID" & WATCH_PID=$$!; fi"#,
        );
        let verdict = at(
            "the backup's own exit status",
            r#"wait "$$BK_PID"; BK_RC=$$?"#,
        );
        let reap = at(
            "stopping and reaping the watcher",
            r#"kill "$$WATCH_PID" 2>/dev/null; wait "$$WATCH_PID" 2>/dev/null"#,
        );
        let fail = at(
            "the failure decided by the backup alone",
            r#"[ "$$BK_RC" -eq 0 ] || fail backup "the pre-upgrade backup failed""#,
        );
        assert!(
            run < watch && watch < verdict && verdict < reap && reap < fail,
            "the watcher is no longer started after the backup and stopped before its verdict \
             is written"
        );
        let body = &apply[at("the watcher", "backup_progress() {")..run];
        assert!(
            body.contains("put_status running backup") && !body.contains("say running"),
            "the progress ticks must write status.json only, never the run's log"
        );
    }

    /// When the target release changes VictoriaMetrics, the metrics copy has to fit (ADR-050 Inc.7).
    ///
    /// The fixed floor in step 0b says nothing about it: the copy is the whole metrics store, on
    /// the same disk, and on a PoC deployment it was racing a full disk under the running stores
    /// (4.7 GB against 3.7 GB free). So, only on the branch that would take the metrics, both
    /// sizes are measured after the pull, and the metrics are left out when the copy would not
    /// leave the floor standing. Skipping needs both measurements; an unmeasured size keeps them.
    #[test]
    fn the_metrics_are_left_out_only_when_measured_not_to_fit() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let at = |what: &str, needle: &str| {
            apply
                .find(needle)
                .unwrap_or_else(|| panic!("{what} is gone from the apply procedure"))
        };
        let takes = at("the branch that takes the metrics", "SKIPM=0");
        let measure = at(
            "measuring the metrics store",
            "du -sk /victoria-metrics-data",
        );
        let decide = at(
            "the fit decision",
            r#"if [ -n "$$VM_KB" ] && [ -n "$$ROOM_KB" ] && [ $$((ROOM_KB - VM_KB)) -lt "$$KEEP_KB" ]; then"#,
        );
        let backup = at(
            "the pre-upgrade backup",
            "YAGRA_BACKUP_SKIP_METRICS=$$SKIPM sh /tmp/backup.sh",
        );
        assert!(
            takes < measure && measure < decide && decide < backup,
            "the metrics store is measured somewhere other than between deciding to take it and \
             the backup"
        );
        assert_eq!(
            apply[takes..backup].matches("SKIPM=1").count(),
            1,
            "the copy is left out on more than one condition"
        );
    }

    /// A floor that is not a number must not reach the arithmetic that divides it.
    ///
    /// 🚨 The failure this pins is worse than "the check is weakened". `$$(( ))` resolves a bare
    /// word as a variable name, so under the apply procedure's `set -u` a `.env` carrying `3g`, or
    /// a typo, **aborts the script at that line — before any `fail` call**. `status.json` is left
    /// saying `running`, and Settings ▸ Upgrade waits forever on a run that has already exited.
    /// `cleanup`'s `YAGRA_UPGRADE_KEEP_RELEASES` carries exactly this guard; the floor shipped
    /// without one.
    ///
    /// Anchored on the guard and on the arithmetic, never on the setting's name — for the reason
    /// the test above gives: the name is in the refusal's own text, so a needle that names it
    /// survives the check being deleted.
    #[test]
    fn a_non_numeric_disk_floor_cannot_reach_the_arithmetic() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let arithmetic = apply
            .find("$$((MINFREE / 1024))")
            .expect("the apply procedure no longer derives the floor in kibibytes");
        let guard = apply.find(r#"case "$$MINFREE" in"#).expect(
            "the floor reaches the arithmetic with no numeric guard in front of it: a \
                 non-numeric YAGRA_UPGRADE_MIN_FREE_BYTES aborts the apply before it can report \
                 anything, leaving the Upgrade page waiting on a run that has exited",
        );
        assert!(
            guard < arithmetic,
            "the numeric guard is placed after the arithmetic it exists to protect"
        );
    }

    /// Every step that can fail because of the host must put **Docker's own words** in the status.
    ///
    /// These used to end in `>/dev/null 2>&1`, so the single line an operator ever saw was "cannot
    /// pull yagra-core:vX" — identical for a full disk, no route to the registry, refused
    /// credentials and an unpublished architecture. The reason was unrecoverable afterwards too:
    /// the procedure runs in a `docker run --rm` container whose log is deleted when it exits, and
    /// `log.ndjson` held the same terse line (ADR-050 decision 16).
    #[test]
    fn image_failures_carry_the_reason_docker_gave() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        assert!(
            apply.contains("sanitize()"),
            "the apply procedure has no way to put captured output into its one-line JSON status"
        );
        // A quote or a newline from Docker would not make `status.json` ugly — `say` builds it with
        // a bare `printf` and no encoder, so it would make the file unparseable, and the Upgrade
        // page reads that file to show what went wrong.
        let sanitizer = apply
            .split("sanitize()")
            .nth(1)
            .and_then(|s| s.split('\n').next())
            .unwrap_or_default()
            .to_owned();
        for stripped in [r#"tr -d '"\\'"#, r"tr '\n\r\t'"] {
            assert!(
                sanitizer.contains(stripped),
                "`sanitize` does not strip {stripped}, so captured output could break the JSON \
                 status file the Upgrade page reads:\n{sanitizer}"
            );
        }
        for (step, line) in [
            ("the registry pull", "docker pull "),
            ("staging the target image", "CID=$$(docker create"),
            (
                "the compose recreate",
                // Stops at the composition's own name: what follows it is `$$LOCAL up -d`, and
                // the overlay argument between the two is decision 19's, not this test's.
                "docker compose -p \"$$PROJ\" -f docker-compose.deploy.yml",
            ),
        ] {
            let at = apply
                .find(line)
                .unwrap_or_else(|| panic!("{step} is gone from the apply procedure"));
            // The command plus its failure branch — one statement, not a fixed window.
            let stmt = statement_at(&apply, at);
            assert!(
                !stmt.contains(">/dev/null 2>&1"),
                "{step} discards Docker's output, so its failure cannot be told apart from any \
                 other failure of the same step:\n{stmt}"
            );
            assert!(
                stmt.contains("sanitize"),
                "{step} does not put the captured reason into the message an operator sees:\n\
                 {stmt}"
            );
        }
    }

    /// Every `up -d` the updater runs, folded onto one line each.
    ///
    /// Selected by `cd "$WORKDIR" &&`, which is what separates a command this script *runs* from
    /// the identical-looking one it *prints* in a repair message — and the repair messages
    /// deliberately do not name `$WORKDIR` (it is the poisoned path, see step 0).
    fn recreate_invocations(compose: &str) -> Vec<String> {
        without_comments(compose)
            .lines()
            .filter(|l| {
                l.contains("cd \"$$WORKDIR\"")
                    && l.contains("docker compose")
                    && l.contains(" up -d")
            })
            .map(str::to_owned)
            .collect()
    }

    /// Every recreate passes the operator's own overlay (ADR-050 decision 19).
    ///
    /// An upgrade installs `docker-compose.deploy.yml` out of the target image (decision 5), so an
    /// edit made in that file does not survive one — and this composition *asks* for such an edit,
    /// at the poller's `ports:`, where it tells the operator to switch to `network_mode: host`.
    /// `docker-compose.local.yml` beside it is never replaced, so that is where a deployment's own
    /// shape lives, and passing it as a second `-f` is what carries that shape across an upgrade.
    ///
    /// Both call sites are here and they fail differently. The apply recreates everything; the bus
    /// switch recreates `poller` **by name**, so without the overlay, turning remote pollers on
    /// takes the poller off its extra network and reads to the operator as a bus fault.
    #[test]
    fn every_recreate_passes_the_operators_overlay() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let recreates = recreate_invocations(&compose);
        // A floor on what was *inspected*. This assertion's healthy answer is "found nothing
        // wrong", so it has to be able to tell that apart from "matched nothing".
        assert!(
            recreates.len() >= 2,
            "expected at least the apply's recreate and the bus switch's; found {}:\n{}",
            recreates.len(),
            recreates.join("\n")
        );
        for line in &recreates {
            assert!(
                line.contains("$$LOCAL"),
                "this `up -d` does not pass the operator's overlay, so an upgrade through it \
                 silently drops whatever docker-compose.local.yml adds:\n{line}"
            );
        }
    }

    /// …and names no overlay of its own when the deployment has none.
    ///
    /// This is the half that carries the weight. A procedure passing
    /// `-f docker-compose.local.yml` unconditionally satisfies the test above perfectly, and then
    /// fails **every** upgrade on **every** deployment that has no overlay — compose refuses a
    /// `-f` naming a file that is not there. So the argument has to arrive through a variable that
    /// starts empty and is set only by a file test.
    #[test]
    fn the_overlay_is_passed_only_when_the_deployment_has_one() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let script = without_comments(&compose);
        for line in recreate_invocations(&compose) {
            assert!(
                !line.contains("-f docker-compose.local.yml"),
                "this `up -d` names the overlay as a literal, so it is passed even on a deployment \
                 that has none — and compose refuses a -f naming a file that is not there:\n{line}"
            );
        }
        let guards = script
            .matches("if [ -f \"$$WORKDIR/docker-compose.local.yml\" ]")
            .count();
        assert!(
            guards >= 2,
            "the overlay argument is built without a file test in front of it ({guards} found), \
             so it is either always passed or never"
        );
        // `set -u` is on in both procedures: an unset LOCAL would abort the run rather than
        // contribute nothing.
        let empty_starts = script.matches("\n        LOCAL=\n").count();
        assert!(
            empty_starts >= 2,
            "LOCAL does not start empty in both procedures ({empty_starts} found); under `set -u` \
             an unset one aborts the upgrade instead of passing no argument"
        );
    }

    /// The apply says which branch it took — both ways (ADR-050 decision 19).
    ///
    /// An updater from before this increment prints the bare "recreating containers" as well, so a
    /// message that only spoke up when an overlay was **found** would spell "looked, found none"
    /// and "never looked" identically. The second is the one an operator needs, because it means
    /// this deployment's own compose changes were dropped on the way past. Same shape as ADR-045's
    /// empty `logs/remote/`, which meant both "worked" and "dead" until the count grew a reason
    /// beside it.
    #[test]
    fn the_apply_says_whether_it_found_an_overlay() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let says: Vec<&str> = apply
            .lines()
            .filter(|l| l.contains("say running compose") && l.contains("recreating containers"))
            .collect();
        assert_eq!(
            says.len(),
            2,
            "the recreate should announce both outcomes, found {}:\n{}",
            says.len(),
            says.join("\n")
        );
        // Named by their wording rather than by "mentions the file or not": both branches mention
        // it, and that is the point — the one with no overlay has to say *that it looked*, or it
        // is indistinguishable from an updater too old to look at all.
        assert!(
            says.iter().any(|l| l.contains("with this deployment's")),
            "no branch says the overlay was used, so an operator cannot tell whether their own \
             compose changes were carried across:\n{}",
            says.join("\n")
        );
        assert!(
            says.iter()
                .any(|l| l.contains("no docker-compose.local.yml")),
            "no branch says the overlay was absent, so a deployment that has none is silent — \
             which reads exactly like an updater from before this increment:\n{}",
            says.join("\n")
        );
        assert_ne!(
            says[0], says[1],
            "both branches say the same thing, so the message distinguishes nothing"
        );
    }

    /// Nothing is deleted until the new core has been *seen running*.
    ///
    /// A failed upgrade is precisely when the release it came from is needed, so tidying up on any
    /// path but the verified-success one would remove the rollback at the moment it is wanted. And
    /// tidying up must never turn a succeeded run into a failed one — an upgrade that worked did
    /// work, whatever the housekeeping does afterwards (ADR-050 decision 17).
    #[test]
    fn the_tidy_up_runs_only_after_a_verified_success() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let definition = apply
            .find("cleanup() {")
            .expect("the apply procedure defines the tidy-up");
        let call = apply
            .rfind("\n            cleanup\n")
            .expect("the tidy-up is called on the success path, indented inside the verify loop");
        let success = apply
            .find("say succeeded verify")
            .expect("the verify step still reports success");
        assert!(
            definition < call,
            "the tidy-up is called before it is defined"
        );
        assert!(
            success < call,
            "the tidy-up runs before the new core has been confirmed healthy, so a failed upgrade \
             would delete the release it needs to go back to"
        );
        let body = &apply[definition..];
        let body = &body[..body
            .find("\n        }")
            .expect("the cleanup function is terminated")];
        assert!(
            !body.contains("fail "),
            "the tidy-up can fail the run, so an upgrade that already succeeded would be reported \
             as failed because housekeeping did not work:\n{body}"
        );
        assert!(
            !body.contains("prune"),
            "the tidy-up reaches for a prune, which decides things about images this deployment \
             does not own:\n{body}"
        );
    }

    /// The body of the tidy-up in `script`, and the position of `needle` in a body.
    fn tidy_up(script: &str) -> &str {
        let body = &script[script.find("        cleanup() {").expect("the tidy-up")..];
        &body[..body.find("\n        }").expect("the tidy-up is terminated")]
    }

    fn position(body: &str, needle: &str) -> usize {
        body.find(needle)
            .unwrap_or_else(|| panic!("the tidy-up no longer contains {needle:?}:\n{body}"))
    }

    /// The old parts go before the release image that names them, and only when every kept
    /// composition could be read (ADR-050 decisions 32-34).
    #[test]
    fn the_tidy_up_reads_old_parts_out_of_the_release_it_removes() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let body = tidy_up(&apply);
        let named = position(
            body,
            "compose_of \"$$REPO/yagra-core:$$t\" /tmp/gone-compose || continue",
        );
        let part = position(
            body,
            "grep -qF \"$$ref\" /tmp/kept-compose || docker rmi \"$$ref\"",
        );
        assert!(named < part, "a part is removed before its name is read");
        assert!(
            part < position(body, "docker rmi \"$$REPO/yagra-$$i:$$t\""),
            "the release image goes first, and with it the only record of its parts"
        );
        assert!(
            position(body, "[ \"$$SURE\" = 1 ] &&") < named,
            "parts are removed although a kept release could not be read"
        );
        assert!(
            !body.contains("rmi -f") && !body.contains("rmi --force"),
            "a forced removal takes an image out from under a container"
        );
    }

    /// A remote site keeps the release it came from, and tidies only after the new poller has
    /// stayed up (ADR-051 decisions 36-38).
    #[test]
    fn a_remote_site_tidies_up_after_the_new_poller_stayed_up() {
        let compose = without_comments(
            &std::fs::read_to_string("../../docker-compose.poller.yml")
                .expect("the poller composition holds the site updater's script"),
        );
        let body = tidy_up(&compose);
        let first_removal = position(body, "docker rmi");
        for guard in [
            "grep -Eq \"$$REL\" || return 0",
            "[ \"$$OLDTAG\" != \"$$NEWTAG\" ] || return 0",
            "= \"true 0 $$REPO/yagra-poller:$$NEWTAG\" ] || return 0",
            "/tmp/new-compose || return 0",
            "/tmp/old-compose || return 0",
            "[ \"$$t\" = \"$$OLDTAG\" ]; } && continue",
            "grep -qF \"$$ref\" /tmp/kept-compose && continue",
        ] {
            assert!(
                position(body, guard) < first_removal,
                "{guard} comes after a removal"
            );
        }
        assert!(
            position(body, "docker rmi \"$$ref\"")
                < position(body, "docker rmi \"$$REPO/yagra-poller:$$t\""),
            "the release image goes first, and with it the only record of its parts"
        );
        // The poller drops the site's upgrade capability after 60 s without a beat.
        let waited = position(body, "sleep 30");
        let each = position(body, "while read -r t; do");
        assert!(
            body[waited..each].contains("\n          heartbeat\n")
                && body[each..first_removal].contains("\n            heartbeat\n"),
            "a long tidy-up reads as an updater that is gone"
        );
        for banned in ["rmi -f", "rmi --force", "prune"] {
            assert!(
                !body.contains(banned),
                "{banned} can remove an image this site still uses or never installed"
            );
        }

        let handle = &compose[compose.find("        handle() {").expect("the handler")..];
        let prev = position(handle, "PREV=$$(docker inspect");
        let up = position(handle, "up -d poller");
        let said = position(handle, "succeeded verify");
        // `|| true` because the updater runs under `set -e`: a failed tidy-up would end it.
        let call = position(handle, "cleanup \"$$TAG\" \"$$PREV\" || true");
        assert!(
            prev < up && up < said && said < call,
            "the previous release is read before the recreate, and the tidy-up runs last"
        );
    }

    /// Every fixed image in both compositions is spelled the way the tidy-ups read it.
    ///
    /// A quoted or digest-pinned line would match nothing, and its old versions would pile up
    /// with no error anywhere.
    #[test]
    fn every_fixed_image_is_one_the_tidy_up_can_read() {
        let mut read = 0;
        for path in [
            "../../docker-compose.deploy.yml",
            "../../docker-compose.poller.yml",
        ] {
            let text = std::fs::read_to_string(path).expect("a shipped composition");
            assert!(
                text.contains("[a-z0-9][a-zA-Z0-9._/-]*:[a-zA-Z0-9._-]*"),
                "{path} reads part names with another pattern than the one checked here"
            );
            for line in text.lines() {
                let Some(image) = line.trim_start().strip_prefix("image:") else {
                    continue;
                };
                let image = image.trim();
                if image.starts_with("${") {
                    continue;
                }
                assert!(
                    image
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._/-:".contains(c))
                        && image.matches(':').count() == 1,
                    "{path}: the tidy-up cannot read {image:?}, so its old versions would stay"
                );
                read += 1;
            }
        }
        assert!(read >= 10, "only {read} image lines were read");
    }

    /// A value the sidecar is configured with reaches the container that acts on it.
    ///
    /// The throwaway apply container inherits **nothing** — this is the same trap `REPO` was
    /// written to avoid, and it fails in the quietest possible way: the variable keeps its default
    /// inside the container, so an operator who raised the floor or the keep count in `.env` gets
    /// the stock behaviour and no message anywhere says so.
    #[test]
    fn the_apply_container_is_handed_every_setting_it_reads() {
        let compose = std::fs::read_to_string("../../docker-compose.deploy.yml")
            .expect("the deploy composition holds the updater's script");
        let apply = apply_procedure(&compose);
        let (body, _) = updater_body_without_its_procedures(&compose);
        for key in [
            "YAGRA_UPGRADE_MIN_FREE_BYTES",
            "YAGRA_UPGRADE_KEEP_RELEASES",
        ] {
            assert!(
                apply.contains(key),
                "{key} is declared but the apply procedure never reads it"
            );
            assert!(
                body.contains(&format!("{key}: ${{{key}:-")),
                "{key} is read by the apply procedure but the service declares no default for it"
            );
            assert!(
                body.contains(&format!("-e \"{key}=")),
                "{key} is never handed to the throwaway container, so it silently keeps its \
                 in-container default however the host is configured"
            );
        }
    }

    /// Release tags carry a `v`; the column holds bare semver. Both must read.
    #[test]
    fn a_version_parses_in_bare_and_release_tag_form() {
        assert_eq!(parse_version("0.3.1"), parse_version("v0.3.1"));
        assert!(
            parse_version(" v0.3.1 ").is_some(),
            "surrounding whitespace"
        );
        assert!(parse_version("latest").is_none());
        assert!(parse_version("").is_none());
    }
}
