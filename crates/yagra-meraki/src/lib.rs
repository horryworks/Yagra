// SPDX-License-Identifier: AGPL-3.0-only
//! Cisco Meraki orchestration: org/device/network persistence, the collect-job builder, and the
//! read-only API-key resolver.
//!
//! A Meraki organization ([`MerakiOrg`]) is the org-scoped polling + rate-limit unit; its devices
//! are ordinary nodes discriminated by a `meraki_devices` row (mirroring the url-check pattern).
//! Metadata, so it all lives in PostgreSQL (store separation). Runtime `sqlx::query` (not the
//! compile-time macro) so the build needs no live database — consistent with [`yagra_base::repo`].
//!
//! The integration is strictly **read-only**: this module only resolves/inlines the API key and
//! shapes jobs; every byte of Meraki I/O goes through `yagra_transport::meraki` (GET-only).
//!
//! **Its own crate since ADR-202 Inc.6** (it was `yagra-core/src/meraki/`). It stands on
//! `yagra-base` and the alert engine and names nothing in core: an alert it raises leaves through
//! the [`yagra_alert::action::AlertSink`] core hands it, and its HTTP surface (`api/meraki.rs`)
//! and the loops' start-up stay in core. ⚠️ Checks about the whole program are
//! `yagra-core/src/program_guards.rs`, which reads this crate's tree too.

pub mod bounds;
pub mod health;
pub mod import;
pub mod inventory;
#[cfg(test)]
mod module_source;
pub mod schedule;
pub mod sync;

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sqlx::{PgPool, Row};
use uuid::Uuid;

pub use yagra_base::groups::{network_group_id, org_group_id};
use yagra_base::groups::{OrgRemoval, OrgRemovalCounts};
use yagra_bus::{MerakiCollectCheck, MerakiDeviceRef};
use yagra_common::{MerakiDeviceConfig, MerakiTier};

use yagra_base::device_import::filing::{Filed as MerakiFiled, Filing};
use yagra_base::device_import::write::{ensure_folder, insert_node, DeviceNode, IMPORT_BATCH};
use yagra_base::secrets::{CredentialStore, MerakiApiSecret, KIND_MERAKI_API};

/// Default page-size cap sent to paginated Dashboard endpoints.
const DEFAULT_PER_PAGE: u32 = 1000;
/// Default per-request timeout for a collect job (ms).
const DEFAULT_COLLECT_TIMEOUT_MS: u32 = 30_000;

/// Namespace for the node ids below. Its own, so a node id can never equal a folder id whatever a
/// serial happens to spell.
const MERAKI_NODE_NS: Uuid = Uuid::from_u128(0x6d65_7261_6b69_0000_0000_0000_0000_0002);

/// The node id a Meraki device gets when it is imported (ADR-164) — derived from its serial alone.
///
/// A node's id is the key of everything Yagra remembers about it outside PostgreSQL: its series in
/// the TSDB, its alert history. A random id meant that deleting a device and importing it again
/// produced a stranger with an empty past. Keyed by the serial, the same device comes back as
/// itself — the choice ADR-064 made for an access point.
///
/// 🚨 **The organization is deliberately not part of it.** A serial is unique across all of Meraki,
/// and an organization's own id is random per registration, so including it would lose the history
/// on exactly the day someone removes an organization and adds it back.
///
/// ⚠️ Nodes imported before this existed keep their random ids; nothing re-keys them.
#[must_use]
pub fn device_node_id(serial: &str) -> Uuid {
    Uuid::new_v5(&MERAKI_NODE_NS, serial.as_bytes())
}

/// A Cisco Meraki organization row (the polling + rate-limit unit).
#[derive(Debug, Clone)]
pub struct MerakiOrg {
    pub id: Uuid,
    pub org_id: String,
    pub name: String,
    pub base_url: String,
    pub credential_id: Uuid,
    pub availability_secs: u32,
    pub uplink_secs: u32,
    pub traffic_secs: u32,
    pub inventory_secs: u32,
    /// The switch-port tier's cadence (ADR-167, migration 0130).
    pub switch_ports_secs: u32,
    /// The wireless tier's cadence (ADR-168, migration 0131).
    pub wireless_secs: u32,
    pub enabled_tiers: Vec<String>,
    pub target_rps: f64,
    pub group_id: Option<Uuid>,
    pub enabled: bool,
    /// When the last **successful** inventory sync ran. A failure never moves it (ADR-164 decision 3).
    pub last_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    /// `None` until a sync has run: "has not synced yet" is not "failed".
    pub last_sync_ok: Option<bool>,
    /// Why the last sync failed — a [`crate::sync::MerakiSyncFailure`] token, never upstream
    /// text. `None` after a success.
    pub last_sync_error: Option<String>,
    /// Whether the sync turns newly listed devices into nodes (ADR-164 Inc.4, migration 0125).
    /// New organizations start on; the ones that existed before the switch start off.
    pub import_devices: bool,
    /// Whether an imported device is filed by its address into the folder whose IP range holds it.
    pub file_by_prefix: bool,
    /// The collect tiers that are failing right now, as the health loop last wrote them
    /// (migration 0127, ADR-164 decision 18). Empty means none is *known* to be failing.
    pub collect_failures: Vec<crate::health::TierFailure>,
    /// When "Sync now" asked for a whole-organization read that has not ended yet (ADR-164 decision 32,
    /// migration 0133). The leader's sync loop runs it once the slow lane is free.
    pub full_sync_requested_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The whole-organization read in flight, if one is (decision 30 and 32): when it began, how many
    /// networks' LAN sides it reads, and how many it has tried so far.
    pub full_sync: Option<FullSyncProgress>,
}

/// How far a whole-organization read has got (ADR-164 decision 32) — what the page shows while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FullSyncProgress {
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// The networks whose LAN side the read reads.
    pub networks: u32,
    /// How many of them it has tried: a network whose read failed counts, since it was asked.
    pub read: u32,
}

impl MerakiOrg {
    fn from_row(row: &sqlx::postgres::PgRow) -> anyhow::Result<Self> {
        let availability_secs: i32 = row.try_get("availability_secs")?;
        let uplink_secs: i32 = row.try_get("uplink_secs")?;
        let traffic_secs: i32 = row.try_get("traffic_secs")?;
        let inventory_secs: i32 = row.try_get("inventory_secs")?;
        let switch_ports_secs: i32 = row.try_get("switch_ports_secs")?;
        let wireless_secs: i32 = row.try_get("wireless_secs")?;
        Ok(Self {
            id: row.try_get("id")?,
            org_id: row.try_get("org_id")?,
            name: row.try_get("name")?,
            base_url: row.try_get("base_url")?,
            credential_id: row.try_get("credential_id")?,
            availability_secs: availability_secs.max(0) as u32,
            uplink_secs: uplink_secs.max(0) as u32,
            traffic_secs: traffic_secs.max(0) as u32,
            inventory_secs: inventory_secs.max(0) as u32,
            switch_ports_secs: switch_ports_secs.max(0) as u32,
            wireless_secs: wireless_secs.max(0) as u32,
            enabled_tiers: row.try_get("enabled_tiers")?,
            target_rps: row.try_get("target_rps")?,
            group_id: row.try_get("group_id")?,
            enabled: row.try_get("enabled")?,
            last_sync_at: row.try_get("last_sync_at")?,
            last_sync_ok: row.try_get("last_sync_ok")?,
            last_sync_error: row.try_get("last_sync_error")?,
            import_devices: row.try_get("import_devices")?,
            file_by_prefix: row.try_get("file_by_prefix")?,
            // Read leniently: an entry a newer core wrote with a tier or a shape this build does
            // not know costs that entry, never the organization (the row is read by the
            // scheduler, and failing it here would stop the collects it describes).
            collect_failures: crate::health::TierFailure::from_stored(
                row.try_get::<sqlx::types::Json<serde_json::Value>, _>("collect_failures")?
                    .0,
            ),
            full_sync_requested_at: row.try_get("full_sync_requested_at")?,
            full_sync: row
                .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("full_sync_started_at")?
                .map(|started_at| -> anyhow::Result<FullSyncProgress> {
                    let networks: Option<i32> = row.try_get("full_sync_networks")?;
                    let read: Option<i32> = row.try_get("full_sync_read")?;
                    Ok(FullSyncProgress {
                        started_at,
                        networks: networks.unwrap_or_default().max(0) as u32,
                        read: read.unwrap_or_default().max(0) as u32,
                    })
                })
                .transpose()?,
        })
    }

    /// The enabled tiers parsed to [`MerakiTier`], in [`MerakiTier::ALL`]'s cadence order rather
    /// than the stored one (unknown tokens skipped, duplicates collapsed). Inventory is never a
    /// collect tier — it is read by the periodic sync (`meraki/sync.rs`), on `inventory_secs` — so
    /// it is filtered out here.
    ///
    /// 🚨 **The order is load-bearing, and the stored column must not decide it.** The fast collect
    /// lane sends the **first** due tier in this order (`meraki_schedule::MerakiSchedule::plan`,
    /// ADR-169). So availability goes whenever it is due, and while something stops every collect
    /// before a job is sent — a key that cannot be opened, a read of this core's own database that
    /// failed — the failure is counted against availability on every cadence, and availability is
    /// the only tier that raises (ADR-164 decision 18).
    /// `PUT …/cadence` stores `enabled_tiers` in the caller's order verbatim and validates only
    /// membership, so an external client sending `["uplink", "availability"]` used to silence the
    /// one alert that says the organization is not being collected at all. Sorting here is what
    /// makes migration 0126's "the order carries no meaning to the scheduler" true.
    #[must_use]
    pub fn active_tiers(&self) -> Vec<MerakiTier> {
        MerakiTier::ALL
            .into_iter()
            .filter(|t| *t != MerakiTier::Inventory)
            .filter(|t| self.enabled_tiers.iter().any(|s| s == t.as_str()))
            .collect()
    }

    /// The request rate one of this organization's two collect lanes paces at (ADR-169 decision 4):
    /// half of `target_rps`, which stays **the organization's total** — the Dashboard's limit is
    /// per organization, and the two lanes can be asking at the same moment.
    ///
    /// ⚠️ Below twice [`yagra_transport::MERAKI_MIN_RPS`] the halving stops at that floor, because
    /// no session paces slower; the two lanes together then send twice the floor, whatever the
    /// setting — up to twice the floor more than a setting near zero. The inventory sync paces at
    /// this too, in the slow lane — except the LAN reads of an organization that has no node yet,
    /// which take the whole of `target_rps`: nothing is collected for it, so the fast lane is idle
    /// (ADR-164 decision 30, `meraki/sync.rs`).
    #[must_use]
    pub fn lane_rps(&self) -> f64 {
        (self.target_rps / 2.0).max(yagra_transport::MERAKI_MIN_RPS)
    }

    /// The cadence (seconds) for a tier.
    #[must_use]
    pub fn tier_cadence(&self, tier: MerakiTier) -> u32 {
        match tier {
            MerakiTier::Availability => self.availability_secs,
            MerakiTier::Uplink => self.uplink_secs,
            MerakiTier::Wireless => self.wireless_secs,
            MerakiTier::SwitchPorts => self.switch_ports_secs,
            MerakiTier::Traffic => self.traffic_secs,
            MerakiTier::Inventory => self.inventory_secs,
        }
    }
}

/// What `PUT /meraki/orgs/{id}/cadence` stores: each tier's interval, which tiers run, and the
/// organization's request-rate budget. The API checks the bands before it gets here.
#[derive(Debug, Clone, PartialEq)]
pub struct MerakiCadence {
    pub availability_secs: i32,
    pub uplink_secs: i32,
    pub traffic_secs: i32,
    pub inventory_secs: i32,
    /// `None` keeps the stored value (ADR-167 decision 12).
    pub switch_ports_secs: Option<i32>,
    /// `None` keeps the stored value (ADR-168 decision 10).
    pub wireless_secs: Option<i32>,
    pub enabled_tiers: Vec<String>,
    pub target_rps: f64,
}

/// The slow reads a collect makes only now and then, beside its tier's every-time ones. Each is
/// ignored by every tier but its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SlowReads {
    /// A switch-port collect also reads the ports' configured names ([`port_names_due`], ADR-167
    /// decision 1).
    pub port_names: bool,
    /// A wireless collect that reads every access point's SSIDs and radio settings
    /// ([`ssid_statuses_due`], ADR-168 decision 1) — since ADR-169 decision 2 **instead of** a round's
    /// clients and utilization: the SSID read is a job of its own, in the slow lane.
    pub ssid_statuses: bool,
    /// A switch-port collect also reads each port's LLDP/CDP neighbours ([`neighbors_due`],
    /// ADR-181).
    pub neighbors: bool,
}

/// How long the poller may read, in seconds: what every collect gets, and longer for an
/// organization that needs it (ADR-164 decision 45).
fn collect_budget_secs(tier: MerakiTier, devices: usize) -> u32 {
    // Devices a second at half the default request rate: a port or an SSID row is most of a page,
    // an availability row a line of one.
    let rate = match tier {
        MerakiTier::SwitchPorts => 4,
        MerakiTier::Wireless => 16,
        MerakiTier::Availability
        | MerakiTier::Uplink
        | MerakiTier::Traffic
        | MerakiTier::Inventory => 50,
    };
    let secs = u64::try_from(devices / rate).unwrap_or(u64::MAX);
    let secs = secs.clamp(
        yagra_bus::MERAKI_COLLECT_MAX.as_secs(),
        yagra_bus::COLLECT_LONGEST.as_secs(),
    );
    u32::try_from(secs).unwrap_or(u32::MAX)
}

/// Build the collect-job check for `(org, tier)` given the resolved key, the serial→node_id map,
/// the in-scope networks, and which of the slow reads this one makes ([`SlowReads`]). Pure —
/// unit-tested without a database.
#[must_use]
pub fn build_collect_check(
    org: &MerakiOrg,
    tier: MerakiTier,
    api_key: String,
    devices: Vec<MerakiDeviceRef>,
    network_ids: Vec<String>,
    slow: SlowReads,
) -> MerakiCollectCheck {
    MerakiCollectCheck {
        org_id: org.org_id.clone(),
        meraki_org_uuid: org.id,
        tier,
        base_url: org.base_url.clone(),
        api_key,
        budget_secs: collect_budget_secs(tier, devices.len()),
        devices,
        network_ids,
        per_page: DEFAULT_PER_PAGE,
        target_rps: org.lane_rps(),
        timeout_ms: DEFAULT_COLLECT_TIMEOUT_MS,
        port_names: slow.port_names,
        ssid_statuses: slow.ssid_statuses,
        // Every SSID read is a job of its own since ADR-169 decision 2: no client counts and no
        // utilization between two wireless rounds.
        ssid_only: tier == MerakiTier::Wireless && slow.ssid_statuses,
        neighbors: tier == MerakiTier::SwitchPorts && slow.neighbors,
    }
}

/// Which of the tiers a poller has to claim the pool a Meraki collect goes to can run. Each field is
/// `Coordinator::pollers_support(pool, CAP_…)` — every live poller there claims it — asked once a
/// tick, since every organization's collect goes to the same pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PoolCaps {
    /// `CAP_MERAKI_SWITCH_PORTS` (ADR-167 decision 9).
    pub switch_ports: bool,
    /// `CAP_MERAKI_WIRELESS` (ADR-168 decision 7).
    pub wireless: bool,
}

/// Whether the pool a collect would go to can run `tier` at all (ADR-167 decision 9, ADR-168 decision 7).
///
/// A poller from before a tier cannot decode its job, drops it, and the lane that job took then
/// stays taken for the whole lease (ADR-169) — so a tier the pool cannot run is not offered, and not
/// counted as failing either. Exhaustive, so the next tier has to answer the question.
#[must_use]
pub fn pool_can_run(tier: MerakiTier, caps: PoolCaps) -> bool {
    match tier {
        MerakiTier::SwitchPorts => caps.switch_ports,
        MerakiTier::Wireless => caps.wireless,
        MerakiTier::Availability
        | MerakiTier::Uplink
        | MerakiTier::Traffic
        | MerakiTier::Inventory => true,
    }
}

/// Which of an organization's two collect lanes a piece of Meraki work runs in (ADR-169).
///
/// Until ADR-169 an organization had **one** lane: a switch-port collect (about 140 s, 220 s with
/// the ports' names) or an SSID read (about 80 s) held it while availability, which takes two
/// seconds, waited behind. Measured on a lab deployment with availability every 60 s: 185 of 360
/// collects in six hours, and a gap of up to 330 s. The slow reads now have a lane of their own,
/// and each lane still runs one collect at a time, so an organization is asked by two sessions at
/// most — paced at half its `target_rps` each ([`MerakiOrg::lane_rps`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MerakiLane {
    /// Availability, uplink, traffic and a wireless round without its SSID read: seconds each.
    Fast,
    /// The switch ports, the SSID read and the periodic inventory sync: minutes, or nothing
    /// liveness waits on. The sync is seconds, but it is here on purpose — measured on the lab
    /// deployment, a sync in the fast lane delayed availability by one tick **every** time,
    /// because its 315 s cycle and availability's shift after each delay stayed in step.
    Slow,
}

impl MerakiLane {
    /// The label value `yagra_meraki_collects_dispatched_total` carries.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MerakiLane::Fast => "fast",
            MerakiLane::Slow => "slow",
        }
    }

    /// The lane a collect of `tier` that makes the slow reads `slow` runs in. Exhaustive — the next
    /// tier has to say which one it belongs to. The lane is core's to decide and no poller knows it:
    /// a wireless round that also reads the SSIDs is still `MerakiTier::Wireless` on the bus.
    #[must_use]
    pub fn of(tier: MerakiTier, slow: SlowReads) -> Self {
        match tier {
            MerakiTier::SwitchPorts => MerakiLane::Slow,
            MerakiTier::Wireless if slow.ssid_statuses => MerakiLane::Slow,
            MerakiTier::Wireless
            | MerakiTier::Availability
            | MerakiTier::Uplink
            | MerakiTier::Traffic
            | MerakiTier::Inventory => MerakiLane::Fast,
        }
    }
}

/// How often a switch-port collect also reads the ports' configured names (ADR-167 decision 1). The
/// listing took 84 s for 854 switches on a real organization — longer than the rest of the collect —
/// and a port's name is not a reading.
pub const PORT_NAMES_EVERY: Duration = Duration::from_secs(3600);

/// Whether this switch-port collect should read the ports' names too: never read in this process
/// (so a restarted core fills them at once), or not for [`PORT_NAMES_EVERY`].
#[must_use]
pub fn port_names_due(last: Option<Instant>, now: Instant) -> bool {
    due_every(last, now, PORT_NAMES_EVERY)
}

/// How often a wireless collect also reads every access point's SSIDs and radio settings (ADR-168
/// decision 1). The listing took 78 s for 1,710 access points on a real organization and barely changes,
/// so not on every collect. But what it answers is **drawn**: the SSID count and a radio's channel
/// and power are read back as a latest value, which looks back thirty minutes
/// (`store.rs::latest_query`). An hourly read would leave them blank for half of every hour; twenty
/// minutes keeps them on screen, and one missed read blanks them for ten minutes at most.
pub const SSID_STATUSES_EVERY: Duration = Duration::from_secs(1200);

/// Whether this wireless collect should read the SSIDs and radio settings too: never read in this
/// process (so a restarted core fills them at once), or not for [`SSID_STATUSES_EVERY`].
#[must_use]
pub fn ssid_statuses_due(last: Option<Instant>, now: Instant) -> bool {
    due_every(last, now, SSID_STATUSES_EVERY)
}

/// Whether this switch-port collect should read the ports' LLDP/CDP neighbours too (ADR-181 decision 2):
/// never while neighbour discovery is off (`every` is `None`), otherwise the deployment's
/// neighbour interval — the one an SNMP node's neighbour walk runs at — has passed, or they were
/// never read in this process.
#[must_use]
pub fn neighbors_due(last: Option<Instant>, now: Instant, every: Option<Duration>) -> bool {
    every.is_some_and(|every| due_every(last, now, every))
}

/// A slow read is due when it has never been made in this process, or not for `every`.
fn due_every(last: Option<Instant>, now: Instant, every: Duration) -> bool {
    last.is_none_or(|t| now.duration_since(t) >= every)
}

/// Why the scheduler sends an organization no collect this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCollect {
    /// The organization watches no network, so there is nothing a collect may ask about.
    NothingWatched,
    /// Which networks it watches could not be read.
    Unreadable,
}

/// The networks a collect for one organization reports on — or why none is sent (ADR-164 decision 16).
/// The poller asks the whole organization and keeps these networks' rows (decision 22).
///
/// 🚨 **An empty list must never reach the poller.** On the bus an empty `network_ids` means
/// "every network" (`yagra_bus::MerakiCollectCheck`), and a poller from before this change still
/// reads it that way. An organization watching nothing was therefore collected whole, while
/// `MerakiDeviceCounts.monitored_unwatched` and the automatic import both read the same state as
/// "nothing is collected" — the page said "N not collected" about nodes that were being collected.
/// A failed read widened the collect the same way, through `unwrap_or_default()`. Both are now a
/// tick with no collect. Pure — the scheduler loop itself has no test.
pub fn networks_to_collect<E>(watched: Result<Vec<String>, E>) -> Result<Vec<String>, NoCollect> {
    match watched {
        Ok(ids) if ids.is_empty() => Err(NoCollect::NothingWatched),
        Ok(ids) => Ok(ids),
        Err(_) => Err(NoCollect::Unreadable),
    }
}

/// Why a stored credential did not yield a Meraki API key. Carries no secret and no upstream text.
#[derive(Debug)]
pub enum SavedKeyError {
    /// No credential has that id.
    NotFound,
    /// The credential exists and is some other kind — an SNMP community, a NetBox token.
    WrongKind,
    /// It could not be read or unsealed, or what it unsealed to is not a key document.
    Unreadable(anyhow::Error),
}

/// Open a stored credential as a Meraki API key, saying *why* when it is not one.
///
/// 🚨 **The kind is checked before the secret is looked at, and that is the security property.**
/// Whoever calls this goes on to send the result to the Dashboard API as a bearer key. A caller
/// naming some other credential's id must get `WrongKind` back, never that credential's secret on
/// its way to a server (ADR-164 Inc.6, where onboarding began to accept a credential by id).
/// The key is never logged.
pub async fn open_saved_meraki_key(
    creds: &CredentialStore,
    credential_id: Uuid,
) -> Result<String, SavedKeyError> {
    match creds.open(credential_id).await {
        Ok(Some((kind, secret))) if kind == KIND_MERAKI_API => MerakiApiSecret::parse(&secret)
            .map(|s| s.api_key)
            .map_err(|e| SavedKeyError::Unreadable(anyhow::anyhow!("parse meraki key: {e}"))),
        Ok(Some(_)) => Err(SavedKeyError::WrongKind),
        Ok(None) => Err(SavedKeyError::NotFound),
        Err(e) => Err(SavedKeyError::Unreadable(e)),
    }
}

/// Resolve an org's read-only Meraki API key, or `None` on any failure (missing / wrong-kind /
/// unparsable) — the caller then skips dispatch. [`open_saved_meraki_key`] with the reason logged
/// instead of returned, for the two background callers that have nobody to return it to.
pub async fn resolve_meraki_key(creds: &CredentialStore, credential_id: Uuid) -> Option<String> {
    match open_saved_meraki_key(creds, credential_id).await {
        Ok(key) => Some(key),
        Err(SavedKeyError::WrongKind) => {
            tracing::warn!("meraki org credential is not a meraki_api kind");
            None
        }
        Err(SavedKeyError::NotFound) => None,
        Err(SavedKeyError::Unreadable(e)) => {
            tracing::warn!(error = %e, "failed to open meraki credential");
            None
        }
    }
}

/// Per-lane single-flight tracker: at most one Dashboard API session outstanding per organization
/// **and lane** ([`MerakiLane`], ADR-169), so an organization is asked by two sessions at most and
/// its shared API rate budget is never exceeded (the #1 safeguard — each lane paces at half of it).
/// Acquired at dispatch and cleared when the collect's first result returns (all fan-out results
/// share the job's id); a lease deadline is the backstop if a result never arrives (poller crash),
/// so a lane can't wedge forever. The inventory sync takes a lane too (`meraki/sync.rs`).
///
/// Since ADR-164 decision 18 it also knows **which job, and which tier, holds the flight**, for two
/// reasons:
///
/// - 🚨 **A result may only release the flight its own job took.** The earlier version kept a
///   `job → org` map beside an `org → deadline` one and cleared the org for *any* job it still
///   remembered — so a straggler from a collect whose lease had already run out released the flight
///   of whatever had been dispatched since, and a second session started against the same
///   organization. That was theoretical while the collector was the flight's only user and stopped
///   being so when the sync joined it. (The old `jobs` map also kept one entry forever for every
///   collect that was never answered.)
/// - A collect flight whose lease runs out **unanswered** is evidence: a poller from before the
///   collect report existed fails silently, a pool with no live poller never picks the job up, a
///   poller can crash mid-collect. [`Self::take_unanswered`] hands those to
///   [`crate::health`], which counts them as failures (`no_answer`).
///
/// It carries the [`crate::health::MerakiCollectHealth`] record for the same reason it
/// exists at all: it is the one Meraki handle the result-ingest path already holds.
#[derive(Default)]
pub struct MerakiInflight {
    flights: Mutex<HashMap<(Uuid, MerakiLane), Flight>>, // (org, lane) → who holds it
    unanswered: Mutex<Vec<(Uuid, MerakiTier)>>,
    /// How each organization's collects have been ending (decision 18).
    pub health: crate::health::MerakiCollectHealth,
}

#[derive(Debug, Clone, Copy)]
struct Flight {
    job: Uuid,
    /// `None` for the inventory sync: its failures are recorded on the row, not counted here.
    tier: Option<MerakiTier>,
    deadline: Instant,
}

impl MerakiInflight {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Try to mark `org`'s `lane` in flight for the inventory sync's `job_id`. Returns `false` if
    /// that lane is already held (and its lease hasn't expired) — the caller then tries another or
    /// skips this org. Which lanes a sync may take is `meraki_sync`'s to say (ADR-169 decision 1: the
    /// periodic one the slow lane only, "Sync now" either).
    pub fn acquire_sync(
        &self,
        org: Uuid,
        lane: MerakiLane,
        job_id: Uuid,
        lease: Duration,
        now: Instant,
    ) -> bool {
        self.take(org, lane, job_id, None, lease, now)
    }

    /// [`Self::acquire`] for a collect of `tier` in `lane`, which is what makes an unanswered lease
    /// evidence.
    pub fn acquire_collect(
        &self,
        org: Uuid,
        lane: MerakiLane,
        job_id: Uuid,
        tier: MerakiTier,
        lease: Duration,
        now: Instant,
    ) -> bool {
        self.take(org, lane, job_id, Some(tier), lease, now)
    }

    fn take(
        &self,
        org: Uuid,
        lane: MerakiLane,
        job: Uuid,
        tier: Option<MerakiTier>,
        lease: Duration,
        now: Instant,
    ) -> bool {
        let mut flights = self.flights.lock().expect("meraki inflight poisoned");
        if let Some(held) = flights.get(&(org, lane)) {
            if held.deadline > now {
                return false;
            }
            // The lease ran out with no result: whoever held it was never answered.
            if let Some(tier) = held.tier {
                self.unanswered
                    .lock()
                    .expect("meraki unanswered poisoned")
                    .push((org, tier));
            }
        }
        flights.insert(
            (org, lane),
            Flight {
                job,
                tier,
                deadline: now + lease,
            },
        );
        true
    }

    /// Move the deadline of the lane `job_id` holds to `now + lease`. A sync takes its lane before it
    /// knows how much it has to read, and a whole-organization read (ADR-164 decision 30) runs for
    /// minutes: without this its lease runs out mid-read and a collect starts beside it. Returns
    /// whether `job_id` still held a lane — `false` once its lease ran out and another took it.
    pub fn extend(&self, job_id: Uuid, lease: Duration, now: Instant) -> bool {
        let mut flights = self.flights.lock().expect("meraki inflight poisoned");
        match flights.values_mut().find(|held| held.job == job_id) {
            Some(held) => {
                held.deadline = now + lease;
                true
            }
            None => false,
        }
    }

    /// Release the lane **`job_id` holds, if it still holds one** (called for every poll result; a
    /// no-op for non-Meraki jobs). Returns the organization and the tier that was answered, so a
    /// result from a poller that sends no collect report still counts as an answer.
    pub fn complete(&self, job_id: Uuid) -> Option<(Uuid, Option<MerakiTier>)> {
        let mut flights = self.flights.lock().expect("meraki inflight poisoned");
        let key = flights
            .iter()
            .find_map(|(key, held)| (held.job == job_id).then_some(*key))?;
        let held = flights.remove(&key)?;
        Some((key.0, held.tier))
    }

    /// The collect flights whose lease has run out with no result, each handed over once.
    pub fn take_unanswered(&self, now: Instant) -> Vec<(Uuid, MerakiTier)> {
        let mut out =
            std::mem::take(&mut *self.unanswered.lock().expect("meraki unanswered poisoned"));
        let mut flights = self.flights.lock().expect("meraki inflight poisoned");
        flights.retain(|(org, _), held| {
            if held.deadline > now {
                return true;
            }
            if let Some(tier) = held.tier {
                out.push((*org, tier));
            }
            false
        });
        out
    }

    /// Whether `org`'s `lane` currently has an unexpired outstanding session.
    #[must_use]
    pub fn is_inflight(&self, org: Uuid, lane: MerakiLane, now: Instant) -> bool {
        self.flights
            .lock()
            .expect("meraki inflight poisoned")
            .get(&(org, lane))
            .is_some_and(|held| held.deadline > now)
    }
}

/// One device to import, with **where it goes already decided** (ADR-164).
///
/// The caller resolves the profile and the [`Filing`]; [`MerakiOrgRepo::import_devices`] only
/// writes. That split is what lets the manual import and the automatic one be one writer: they
/// differ in which devices they pick, never in what happens to a picked device.
pub struct MerakiImportDevice {
    pub serial: String,
    pub name: String,
    pub model: Option<String>,
    pub product_type: String,
    pub network_id: String,
    pub network_name: String,
    pub lan_ip: Option<IpAddr>,
    pub profile_id: Option<Uuid>,
    pub filing: Filing,
}

/// What one [`MerakiOrgRepo::import_devices`] call did. A device it skipped appears in neither
/// number.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MerakiImportOutcome {
    pub imported: u32,
    pub filed: MerakiFiled,
    /// Serials skipped because a node is already bound to them **under another organization** —
    /// a device Meraki moved between organizations (ADR-164 Inc.18). A serial is one node
    /// deployment-wide, so this organization cannot import it; counted and logged rather than
    /// skipped in silence, which left it "New" here for good.
    pub bound_elsewhere: u32,
}

/// PostgreSQL-backed store for Meraki orgs + their network scope + device import.
pub struct MerakiOrgRepo {
    pool: PgPool,
}

impl MerakiOrgRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    const COLUMNS: &'static str = "id, org_id, name, base_url, credential_id, availability_secs, \
        uplink_secs, traffic_secs, inventory_secs, switch_ports_secs, wireless_secs, enabled_tiers, \
        target_rps, group_id, enabled, last_sync_at, last_sync_ok, last_sync_error, import_devices, \
        file_by_prefix, collect_failures, full_sync_requested_at, \
        full_sync_started_at, full_sync_networks, full_sync_read";

    /// Every org (for the Integrations UI).
    pub async fn list(&self) -> anyhow::Result<Vec<MerakiOrg>> {
        let rows = sqlx::query(&format!(
            "SELECT {} FROM meraki_orgs ORDER BY name, id",
            Self::COLUMNS
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(MerakiOrg::from_row).collect()
    }

    /// Only enabled orgs (for the scheduler).
    pub async fn list_enabled(&self) -> anyhow::Result<Vec<MerakiOrg>> {
        let rows = sqlx::query(&format!(
            "SELECT {} FROM meraki_orgs WHERE enabled = true ORDER BY name, id",
            Self::COLUMNS
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(MerakiOrg::from_row).collect()
    }

    /// One org by internal id.
    pub async fn get(&self, id: Uuid) -> anyhow::Result<Option<MerakiOrg>> {
        let row = sqlx::query(&format!(
            "SELECT {} FROM meraki_orgs WHERE id = $1",
            Self::COLUMNS
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(MerakiOrg::from_row).transpose()
    }

    /// Create an org and its HostTree root group (idempotent group id). Returns the new org id.
    pub async fn create(
        &self,
        org_id: &str,
        name: &str,
        base_url: &str,
        credential_id: Uuid,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        let group = org_group_id(id);
        let mut tx = self.pool.begin().await?;
        // Root group at the HostTree top level (no parent — single-tenant decision).
        ensure_folder(&mut tx, group, name, "region", None).await?;
        sqlx::query(
            "INSERT INTO meraki_orgs (id, org_id, name, base_url, credential_id, group_id) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(org_id)
        .bind(name)
        .bind(base_url)
        .bind(credential_id)
        .bind(group)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Enable/disable an org (pause without losing config/history). Returns whether it exists.
    pub async fn set_enabled(&self, id: Uuid, enabled: bool) -> anyhow::Result<bool> {
        let res =
            sqlx::query("UPDATE meraki_orgs SET enabled = $2, updated_at = now() WHERE id = $1")
                .bind(id)
                .bind(enabled)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Update per-tier cadence, enabled tiers, and the rate budget. Returns whether it exists.
    ///
    /// A `switch_ports_secs` or `wireless_secs` of `None` leaves the stored one as it is: a client
    /// written before that tier existed does not send it, and must not reset it (ADR-167 decision 12,
    /// ADR-168 decision 10).
    pub async fn update_cadence(&self, id: Uuid, c: &MerakiCadence) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE meraki_orgs SET availability_secs = $2, uplink_secs = $3, traffic_secs = $4, \
             inventory_secs = $5, enabled_tiers = $6, target_rps = $7, \
             switch_ports_secs = COALESCE($8, switch_ports_secs), \
             wireless_secs = COALESCE($9, wireless_secs), updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(c.availability_secs)
        .bind(c.uplink_secs)
        .bind(c.traffic_secs)
        .bind(c.inventory_secs)
        .bind(&c.enabled_tiers)
        .bind(c.target_rps)
        .bind(c.switch_ports_secs)
        .bind(c.wireless_secs)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Record a **successful** inventory sync.
    ///
    /// 🚨 There is deliberately no `ok` flag that could be passed `false` beside a timestamp — the
    /// shape `NetboxRepo::record_success` has, for the same reason. `last_sync_at` is what decides
    /// when the next sync is due and what the row shows as "last sync", and it moves only here.
    ///
    /// This replaced `touch_sync`, which the import wizard's enumerate called after a read that
    /// could have been cut short. Stamping "synced" on that was harmless while nothing read the
    /// column; it would now postpone the real sync by a whole interval.
    pub async fn record_sync_success(&self, id: Uuid) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE meraki_orgs SET last_sync_at = now(), last_sync_ok = TRUE, \
                    last_sync_error = NULL, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record a **failed** inventory sync: the reason, and nothing else. `last_sync_at` stays where
    /// the last success left it. `reason` is a `MerakiSyncFailure` token.
    pub async fn record_sync_failure(&self, id: Uuid, reason: &str) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE meraki_orgs SET last_sync_ok = FALSE, last_sync_error = $2, \
                    updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(reason)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // ── A whole-organization read (ADR-164 decision 30–32, migration 0133) ─────────────────────────

    /// "Sync now": ask for a whole-organization read, which the leader's sync loop runs once the
    /// organization's slow lane is free. Returns whether the organization exists.
    ///
    /// A request already standing keeps its time: a second press while one waits or runs is the
    /// same request, not a second read queued behind it.
    pub async fn request_full_sync(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE meraki_orgs \
             SET full_sync_requested_at = COALESCE(full_sync_requested_at, now()) WHERE id = $1",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// A whole-organization read began: `networks` LAN sides to read, none tried yet.
    pub async fn start_full_sync(&self, id: Uuid, networks: u32) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE meraki_orgs SET full_sync_started_at = now(), full_sync_networks = $2, \
                    full_sync_read = 0 WHERE id = $1",
        )
        .bind(id)
        .bind(i32::try_from(networks).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// How many networks the read in flight has tried so far.
    pub async fn record_full_sync_read(&self, id: Uuid, read: u32) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE meraki_orgs SET full_sync_read = $2 \
             WHERE id = $1 AND full_sync_started_at IS NOT NULL",
        )
        .bind(id)
        .bind(i32::try_from(read).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A sync ended, however it ended: the progress of the read it made goes and, when it was the
    /// read "Sync now" asked for (`answered`), the request goes with it — a request is answered by
    /// a read that ran, whether or not the read succeeded, or one refused key would be asked again
    /// every tick. Writes nothing when there is nothing to clear.
    pub async fn finish_full_sync(&self, id: Uuid, answered: bool) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE meraki_orgs SET full_sync_started_at = NULL, full_sync_networks = NULL, \
                    full_sync_read = NULL, \
                    full_sync_requested_at = CASE WHEN $2 THEN NULL \
                                                  ELSE full_sync_requested_at END \
             WHERE id = $1 \
               AND (full_sync_started_at IS NOT NULL \
                    OR ($2 AND full_sync_requested_at IS NOT NULL))",
        )
        .bind(id)
        .bind(answered)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Clear the progress of every read, returning how many rows held one. The leader's sync loop
    /// calls this as it starts: a read never outlives the process running it (the lanes live in that
    /// process), so a row still saying "reading" was left by one that stopped mid-way. A request
    /// stays — the loop runs it.
    pub async fn clear_full_sync_progress(&self) -> anyhow::Result<u64> {
        let res = sqlx::query(
            "UPDATE meraki_orgs SET full_sync_started_at = NULL, full_sync_networks = NULL, \
                    full_sync_read = NULL \
             WHERE full_sync_started_at IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Set how the sync imports this organization's devices (ADR-164 Inc.4). Returns whether the
    /// organization exists.
    pub async fn set_import_settings(
        &self,
        id: Uuid,
        import_devices: bool,
        file_by_prefix: bool,
    ) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE meraki_orgs SET import_devices = $2, file_by_prefix = $3, \
                    updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(import_devices)
        .bind(file_by_prefix)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// What [`MerakiOrgRepo::purge`] would take and leave, for the confirmation dialog. `None` when
    /// there is no such org.
    pub async fn removal(&self, id: Uuid) -> anyhow::Result<Option<OrgRemovalCounts>> {
        let mut conn = self.pool.acquire().await?;
        let Some((nodes, folders)) = Self::own_rows(&mut conn, id).await? else {
            return Ok(None);
        };
        Ok(Some(
            OrgRemoval::plan(&mut conn, nodes, &folders).await?.counts,
        ))
    }

    /// An org's device nodes, and the id of every folder its import can have made: the
    /// organization's and one per network. `None` when there is no such org.
    ///
    /// A network comes from the inventory as well as the scope, so a folder whose network has left
    /// one of the two is still known for the import's.
    async fn own_rows(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
    ) -> anyhow::Result<Option<(Vec<Uuid>, Vec<Uuid>)>> {
        let row: Option<(Vec<Uuid>, Vec<String>)> = sqlx::query_as(
            "SELECT ARRAY(SELECT node_id FROM meraki_devices WHERE org_id = $1), \
                    ARRAY(SELECT network_id FROM meraki_org_networks WHERE org_id = $1 \
                          UNION \
                          SELECT network_id FROM meraki_inventory WHERE org_id = $1) \
             FROM meraki_orgs WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(conn)
        .await?;
        Ok(row.map(|(nodes, networks)| {
            let mut folders = vec![org_group_id(id)];
            folders.extend(networks.iter().map(|n| network_group_id(id, n)));
            (nodes, folders)
        }))
    }

    /// Fully remove an org in one transaction: its device **nodes** wherever they are filed (which
    /// cascades their `meraki_devices` rows), the org row (which cascades its network scope), and
    /// the folders its import made that are left empty. Another device, and a folder a person made,
    /// stay where they are (ADR-174 Inc.1). Returns whether the org existed. Metrics history in the
    /// TSDB is left (rebuildable / harmless); config is gone.
    pub async fn purge(&self, id: Uuid) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // The importer's turn before any row: an import takes folders in the order its devices come,
        // so a deletion beside it could hold one folder while waiting for another.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(Self::IMPORT_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        let Some((_, folders)) = Self::own_rows(&mut tx, id).await? else {
            return Ok(false);
        };
        OrgRemoval::lock_folders(&mut tx, &folders).await?;
        // The org row next: an import holds a reference to it for every device it adds, so from
        // here the list of nodes cannot grow.
        sqlx::query("SELECT id FROM meraki_orgs WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let Some((nodes, folders)) = Self::own_rows(&mut tx, id).await? else {
            return Ok(false);
        };
        let plan = OrgRemoval::plan(&mut tx, nodes, &folders).await?;
        plan.apply(&mut tx).await?;
        sqlx::query("DELETE FROM meraki_orgs WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!(org = %id, counts = ?plan.counts, "meraki organization removed");
        Ok(true)
    }

    // ── Network scope ────────────────────────────────────────────────────────────────────

    /// Record the networks a sync saw: insert the new ones, rename the renamed ones, and leave every
    /// other row untouched. Returns how many rows were written.
    ///
    /// The `WHERE` on the conflict arm is what makes an unchanged network a no-op rather than an
    /// update to the same values — this runs every five minutes, and rewriting every row each time
    /// (which the import wizard's own upsert did, to bump `last_seen_at`) is thousands of dead
    /// tuples a day for a table that changes a few times a year (ADR-164 decision 4).
    ///
    /// `watch_new` is the flag a network **seen for the first time** is stored with. It is the
    /// organization's `import_devices`: with automatic import on, a new site is watched from the
    /// sync that finds it (migration 0125, which overturns 0040 on exactly this point).
    /// 🚨 It is only ever the INSERT's value. The conflict arm does not name `monitored`, so a
    /// network an operator took out of scope stays out whatever this argument says.
    pub async fn record_networks(
        &self,
        org_uuid: Uuid,
        networks: &[(String, String)],
        watch_new: bool,
    ) -> anyhow::Result<u64> {
        if networks.is_empty() {
            return Ok(0);
        }
        // One entry per network id: PostgreSQL refuses an `ON CONFLICT DO UPDATE` that would touch
        // the same row twice in one statement, and a listing is not ours to trust.
        let unique: std::collections::BTreeMap<&str, &str> = networks
            .iter()
            .map(|(id, name)| (id.as_str(), name.as_str()))
            .collect();
        let (ids, names): (Vec<&str>, Vec<&str>) = unique.into_iter().unzip();
        let res = sqlx::query(
            "INSERT INTO meraki_org_networks (org_id, network_id, name, monitored, last_seen_at) \
             SELECT $1, t.id, t.name, $4, now() \
             FROM unnest($2::text[], $3::text[]) AS t(id, name) \
             ON CONFLICT (org_id, network_id) DO UPDATE \
               SET name = EXCLUDED.name, last_seen_at = now() \
               WHERE meraki_org_networks.name IS DISTINCT FROM EXCLUDED.name",
        )
        .bind(org_uuid)
        .bind(&ids)
        .bind(&names)
        .bind(watch_new)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// What each of the org's networks last said about its MX's LAN side (ADR-164 decision 28), keyed by
    /// network id. A network never read is absent — which is different from one read and holding no
    /// LAN, whose list is empty.
    pub async fn network_lans(
        &self,
        org_uuid: Uuid,
    ) -> anyhow::Result<HashMap<String, crate::inventory::NetworkLan>> {
        let rows = sqlx::query(
            "SELECT network_id, lan_ips, lan_read_at FROM meraki_org_networks \
             WHERE org_id = $1 AND lan_read_at IS NOT NULL",
        )
        .bind(org_uuid)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                let ips: Option<Vec<String>> = r.try_get("lan_ips")?;
                Ok((
                    r.try_get("network_id")?,
                    crate::inventory::NetworkLan {
                        ips: ips
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|ip| crate::inventory::usable_address(ip))
                            .collect(),
                        read_at: r.try_get("lan_read_at")?,
                    },
                ))
            })
            .collect()
    }

    /// Record the LAN sides this sync read (ADR-164 decision 28): each network's addresses, in the order
    /// given, stamped now. Only networks that already have a row are written, so this runs after
    /// [`Self::record_networks`]. Returns the rows written.
    ///
    /// The addresses travel as one comma-joined string per network — an address never holds a comma,
    /// and PostgreSQL cannot `unnest` an array of arrays of different lengths. `string_to_array('',
    /// ',')` is the empty array, which is how "no LAN" is stored.
    ///
    /// Each network's VLANs (ADR-257 decision 4) go into `lan_vlans` from the same answer, one JSON
    /// document per network, sent as text for the same reason.
    pub async fn record_network_lans(
        &self,
        org_uuid: Uuid,
        lans: &[crate::inventory::NetworkLanRead],
    ) -> anyhow::Result<u64> {
        if lans.is_empty() {
            return Ok(0);
        }
        let ids: Vec<&str> = lans.iter().map(|l| l.network_id.as_str()).collect();
        let joined: Vec<String> = lans
            .iter()
            .map(|l| {
                l.ips
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect();
        let vlans: Vec<String> = lans
            .iter()
            .map(|l| serde_json::to_string(&l.vlans))
            .collect::<Result<_, _>>()?;
        let res = sqlx::query(
            "UPDATE meraki_org_networks n \
             SET lan_ips = string_to_array(r.ips, ','), lan_vlans = r.vlans::jsonb, \
                 lan_read_at = now() \
             FROM unnest($2::text[], $3::text[], $4::text[]) AS r(id, ips, vlans) \
             WHERE n.org_id = $1 AND n.network_id = r.id",
        )
        .bind(org_uuid)
        .bind(&ids)
        .bind(&joined)
        .bind(&vlans)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Set the `monitored` flag for a set of the org's networks.
    pub async fn set_networks_monitored(
        &self,
        org_uuid: Uuid,
        network_ids: &[String],
        monitored: bool,
    ) -> anyhow::Result<()> {
        if network_ids.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE meraki_org_networks SET monitored = $3 \
             WHERE org_id = $1 AND network_id = ANY($2)",
        )
        .bind(org_uuid)
        .bind(network_ids)
        .bind(monitored)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The org's networks: `(network_id, name, monitored)`.
    pub async fn list_networks(
        &self,
        org_uuid: Uuid,
    ) -> anyhow::Result<Vec<(String, String, bool)>> {
        let rows = sqlx::query(
            "SELECT network_id, name, monitored FROM meraki_org_networks \
             WHERE org_id = $1 ORDER BY name, network_id",
        )
        .bind(org_uuid)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok((
                    r.try_get("network_id")?,
                    r.try_get("name")?,
                    r.try_get("monitored")?,
                ))
            })
            .collect()
    }

    /// Write which collect tiers are failing (the health loop, on change only). `false` when the
    /// organization is gone.
    pub async fn record_collect_failures(
        &self,
        org_uuid: Uuid,
        failures: &[crate::health::TierFailure],
    ) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE meraki_orgs SET collect_failures = $2, updated_at = now() \
             WHERE id = $1 AND collect_failures IS DISTINCT FROM $2",
        )
        .bind(org_uuid)
        .bind(sqlx::types::Json(failures))
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// `(organization, its name, its nodes)` for every organization — what the alert engine's
    /// snapshot of Meraki organizations is built from (ADR-164 decision 18). An organization with no
    /// imported device is listed with no nodes: its name is still what an alert about it is
    /// called.
    pub async fn alert_bindings(&self) -> anyhow::Result<Vec<(Uuid, String, Vec<Uuid>)>> {
        let rows = sqlx::query(
            "SELECT o.id, o.name, \
                    COALESCE(array_agg(d.node_id) FILTER (WHERE d.node_id IS NOT NULL), \
                             '{}'::uuid[]) AS nodes \
             FROM meraki_orgs o LEFT JOIN meraki_devices d ON d.org_id = o.id \
             GROUP BY o.id, o.name",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| Ok((r.try_get("id")?, r.try_get("name")?, r.try_get("nodes")?)))
            .collect()
    }

    /// The org's monitored network ids (in-scope), for narrowing collect API calls.
    pub async fn monitored_network_ids(&self, org_uuid: Uuid) -> anyhow::Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT network_id FROM meraki_org_networks WHERE org_id = $1 AND monitored = true",
        )
        .bind(org_uuid)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| Ok(r.try_get("network_id")?))
            .collect()
    }

    // ── Import ───────────────────────────────────────────────────────────────────────────

    /// The advisory lock [`Self::import_devices`] serialises on, and [`Self::purge`] with it.
    ///
    /// 🚨 Its own key. Not core's `leader`'s, which the leader holds as a *session* lock for its
    /// whole life, and not `NodeRepo`'s import key either — a Meraki device is identified by its
    /// serial and an address import by its address, so the two contend on nothing and sharing a
    /// key would only make one wait for the other. Transaction-scoped, so a failed import cannot
    /// leave it held. (The bytes spell `YAGRMRKI`.)
    const IMPORT_LOCK_KEY: i64 = 0x5941_4752_4d52_4b49;

    /// Turn Meraki devices into nodes, [`IMPORT_BATCH`] in a transaction (decision 46) — the one way
    /// every import goes. When a batch fails, the ones before it stand, and the next import goes on
    /// from there.
    pub async fn import_devices(
        &self,
        org: &MerakiOrg,
        devices: &[MerakiImportDevice],
    ) -> anyhow::Result<MerakiImportOutcome> {
        let mut outcome = MerakiImportOutcome::default();
        let mut ended = Ok(());
        for batch in devices.chunks(IMPORT_BATCH) {
            match self.import_batch(org, batch).await {
                Ok(done) => {
                    outcome.imported += done.imported;
                    outcome.filed.add(&done.filed);
                    outcome.bound_elsewhere += done.bound_elsewhere;
                }
                Err(e) => {
                    ended = Err(e);
                    break;
                }
            }
        }
        // Whether or not a later batch failed: the nodes written are there to be polled.
        if outcome.imported > 0 {
            yagra_base::config_gen::bump();
        }
        ended.map(|()| outcome)
    }

    /// Turn one batch of Meraki devices into nodes, **atomically** (ADR-164). Each device arrives with its [`Filing`] decided; this only writes.
    ///
    /// - **A serial that is already a node is skipped, and that is decided in here**, under
    ///   [`Self::IMPORT_LOCK_KEY`]. The caller used to read the bound serials first and filter, so
    ///   two imports of one device both saw it free; the second then hit `meraki_devices.serial`'s
    ///   `UNIQUE` and took the whole batch down with a 500. ⚠️ The read is across **every**
    ///   organization, because that is what the constraint spans.
    /// - **A device goes to the folder its filing names, otherwise under `Organization ▸ Network`.**
    ///   A network's folder is created only when a device actually lands in it, so an organization
    ///   whose devices all match an IP range grows no parallel tree.
    /// - **The organization's own folder is put back if an operator deleted it** — same
    ///   deterministic id, and the row re-pointed at it. Deleting it sets `meraki_orgs.group_id`
    ///   to NULL (`ON DELETE SET NULL`), and until this writer every later device was then filed
    ///   nowhere at all, at the top of the tree, with nothing saying why.
    /// - A matched folder that was deleted between the match and this transaction is read as
    ///   no match, rather than failing the batch on the foreign key.
    /// - The node id comes from [`device_node_id`], and `meraki_inventory.imported_at` is stamped
    ///   in this transaction — so "this device was a node once" cannot be lost to a crash between
    ///   the two, which is the fact that keeps a deleted device from being imported again.
    ///
    /// Nodes carry no per-node credential (the organization owns the key).
    async fn import_batch(
        &self,
        org: &MerakiOrg,
        devices: &[MerakiImportDevice],
    ) -> anyhow::Result<MerakiImportOutcome> {
        let mut outcome = MerakiImportOutcome::default();
        if devices.is_empty() {
            return Ok(outcome);
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(Self::IMPORT_LOCK_KEY)
            .execute(&mut *tx)
            .await?;

        let wanted: Vec<String> = devices.iter().map(|d| d.serial.clone()).collect();
        let bound: Vec<(String, Uuid)> =
            sqlx::query_as("SELECT serial, org_id FROM meraki_devices WHERE serial = ANY($1)")
                .bind(&wanted)
                .fetch_all(&mut *tx)
                .await?;
        let elsewhere: HashMap<String, Uuid> = bound
            .iter()
            .filter(|(_, owner)| *owner != org.id)
            .map(|(serial, owner)| (serial.clone(), *owner))
            .collect();
        let mut taken: HashSet<String> = bound.into_iter().map(|(serial, _)| serial).collect();
        let chosen: Vec<Uuid> = devices.iter().filter_map(|d| d.filing.folder()).collect();
        let standing: HashSet<Uuid> =
            sqlx::query_scalar("SELECT id FROM node_groups WHERE id = ANY($1)")
                .bind(&chosen)
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();

        let root = org_group_id(org.id);
        let mut root_ready = false;
        let mut networks_ready: HashSet<Uuid> = HashSet::new();
        let mut created: Vec<String> = Vec::new();

        for d in devices {
            // `insert`, not `contains`: a serial listed twice in one batch is one device too.
            if !taken.insert(d.serial.clone()) {
                if let Some(owner) = elsewhere.get(&d.serial) {
                    tracing::warn!(
                        org = %org.org_id,
                        serial = %d.serial,
                        bound_to = %owner,
                        "meraki import: this serial is already a node of another organization; skipped"
                    );
                    outcome.bound_elsewhere += 1;
                }
                continue;
            }
            let filing = match &d.filing {
                Filing::Matched { folder, .. } if !standing.contains(folder) => Filing::Unmatched,
                other => other.clone(),
            };
            let group = match filing.folder() {
                Some(folder) => folder,
                None => {
                    if !root_ready {
                        // A no-op when the folder is where `create` put it, or wherever an
                        // operator moved it.
                        ensure_folder(&mut tx, root, &org.name, "region", None).await?;
                        sqlx::query(
                            "UPDATE meraki_orgs SET group_id = $2, updated_at = now() \
                             WHERE id = $1 AND group_id IS DISTINCT FROM $2",
                        )
                        .bind(org.id)
                        .bind(root)
                        .execute(&mut *tx)
                        .await?;
                        root_ready = true;
                    }
                    // Network folder, parented to the org root folder.
                    let network = network_group_id(org.id, &d.network_id);
                    if networks_ready.insert(network) {
                        ensure_folder(&mut tx, network, &d.network_name, "site", Some(root))
                            .await?;
                    }
                    network
                }
            };

            let node_id = device_node_id(&d.serial);
            insert_node(
                &mut tx,
                &DeviceNode {
                    id: node_id,
                    name: &d.name,
                    address: d.lan_ip,
                    profile_id: d.profile_id,
                    vendor: "Cisco Meraki",
                    model: d.model.as_deref(),
                    folder: group,
                },
            )
            .await?;

            sqlx::query(
                "INSERT INTO meraki_devices \
                 (node_id, org_id, serial, network_id, product_type, model) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(node_id)
            .bind(org.id)
            .bind(&d.serial)
            .bind(&d.network_id)
            .bind(&d.product_type)
            .bind(&d.model)
            .execute(&mut *tx)
            .await?;
            outcome.imported += 1;
            outcome.filed.count(&filing);
            created.push(d.serial.clone());
        }

        // A device imported before the organization's first sync has no inventory row yet, and this
        // touches nothing; the next sync writes the row and takes the stamp from the binding.
        if !created.is_empty() {
            sqlx::query(
                "UPDATE meraki_inventory SET imported_at = COALESCE(imported_at, now()) \
                 WHERE org_id = $1 AND serial = ANY($2)",
            )
            .bind(org.id)
            .bind(&created)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(outcome)
    }
}

/// PostgreSQL-backed store for the per-node Meraki device bindings.
pub struct MerakiDeviceRepo {
    pool: PgPool,
}

/// What the node list says about one Meraki node beyond its kind: the Dashboard's product type
/// (the "AP" badge, ADR-168 decision 11) and whether it is a mesh repeater (the "Repeater" badge,
/// ADR-175).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MerakiProduct {
    pub product_type: String,
    pub mesh_repeater: bool,
}

/// Whether a Meraki product type is an access point (an MR). The Dashboard calls that product
/// `wireless`; the WebUI's `isMerakiAccessPoint` answers the same question for its badge.
#[must_use]
pub fn is_access_point_product(product_type: &str) -> bool {
    product_type.trim().eq_ignore_ascii_case("wireless")
}

/// Whether a Meraki device is a mesh repeater — an access point with no wired uplink, which the
/// Dashboard's device listing reports with no `lanIp` (ADR-175 decision 1).
///
/// Read from the inventory row the sync keeps current, so an AP later cabled in loses the mark at
/// the next sync. A device with **no** inventory row is not called a repeater: nothing has said it
/// lacks an address, and a wrong mark is worse than a missing one. Measured on a real organization
/// (1,710 MRs): offline APs keep their `lanIp`, so an empty one does not mean "switched off".
#[must_use]
pub fn is_mesh_repeater(product_type: &str, listed: bool, lan_ip: Option<&str>) -> bool {
    is_access_point_product(product_type)
        && listed
        && lan_ip.and_then(crate::inventory::usable_address).is_none()
}

impl MerakiDeviceRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The set of node ids that are Meraki devices — loaded once per scheduler round so the per-node
    /// loop can skip them without a per-node lookup (they are polled by the org collector).
    pub async fn node_ids(&self) -> anyhow::Result<HashSet<Uuid>> {
        let rows = sqlx::query("SELECT node_id FROM meraki_devices")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|r| Ok(r.try_get::<Uuid, _>("node_id")?))
            .collect()
    }

    /// Of the given node ids, which are Meraki devices — a page-scoped variant of [`Self::node_ids`]
    /// (bounded by the page size, not a full-table scan).
    pub async fn filter_meraki(&self, node_ids: &[Uuid]) -> anyhow::Result<HashSet<Uuid>> {
        Ok(self.product_types(node_ids).await?.into_keys().collect())
    }

    /// Of the given node ids, the Meraki devices and each one's product type as the Dashboard names
    /// it (`wireless`, `switch`, `appliance`, …) — what the node list needs for both its kind and
    /// the "AP" badge beside it (ADR-168 decision 11), in the one read it already made for the kind —
    /// and whether it is a mesh repeater (ADR-175), read from the inventory row in the same query.
    /// Empty input short-circuits so we never run an empty-array query.
    pub async fn product_types(
        &self,
        node_ids: &[Uuid],
    ) -> anyhow::Result<HashMap<Uuid, MerakiProduct>> {
        if node_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            "SELECT d.node_id, d.product_type, i.serial AS inventory_serial, i.lan_ip \
             FROM meraki_devices d \
             LEFT JOIN meraki_inventory i ON i.org_id = d.org_id AND i.serial = d.serial \
             WHERE d.node_id = ANY($1)",
        )
        .bind(node_ids)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                let product_type: String = r.try_get("product_type")?;
                let listed: Option<String> = r.try_get("inventory_serial")?;
                let lan_ip: Option<String> = r.try_get("lan_ip")?;
                let mesh_repeater =
                    is_mesh_repeater(&product_type, listed.is_some(), lan_ip.as_deref());
                Ok((
                    r.try_get("node_id")?,
                    MerakiProduct {
                        product_type,
                        mesh_repeater,
                    },
                ))
            })
            .collect()
    }

    /// The serial→node_id map for an org's `tier` collect, inlined into the job so the stateless
    /// poller can attribute each API row to a node.
    ///
    /// Every imported device, except for the switch-port tier, which gets the switches alone
    /// (ADR-167 decision 10), and the wireless tier, which gets the access points alone (ADR-168 decision 8):
    /// only a switch has ports and only an access point has radios to report, and an organization
    /// with none is sent no such collect at all. The product type is compared case-blind, as
    /// `yagra_common::category_for_product_type` reads it.
    pub async fn device_refs(
        &self,
        org_uuid: Uuid,
        tier: MerakiTier,
    ) -> anyhow::Result<Vec<MerakiDeviceRef>> {
        let only: Option<&str> = match tier {
            MerakiTier::SwitchPorts => Some("switch"),
            // The access points alone (ADR-168 decision 8) — the Dashboard's word for an MR.
            MerakiTier::Wireless => Some("wireless"),
            MerakiTier::Availability
            | MerakiTier::Uplink
            | MerakiTier::Traffic
            | MerakiTier::Inventory => None,
        };
        let rows = sqlx::query(
            "SELECT serial, node_id FROM meraki_devices WHERE org_id = $1 \
             AND ($2::TEXT IS NULL OR lower(product_type) = $2)",
        )
        .bind(org_uuid)
        .bind(only)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(MerakiDeviceRef {
                    serial: r.try_get("serial")?,
                    node_id: yagra_common::NodeId::from(r.try_get::<Uuid, _>("node_id")?),
                })
            })
            .collect()
    }

    /// Every Meraki node's serial, by node id — one of the duplicate check's serial sources (ADR-148).
    pub async fn serials_by_node(&self) -> anyhow::Result<std::collections::HashMap<Uuid, String>> {
        let rows = sqlx::query("SELECT node_id, serial FROM meraki_devices")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|r| {
                Ok((
                    r.try_get::<Uuid, _>("node_id")?,
                    r.try_get::<String, _>("serial")?,
                ))
            })
            .collect()
    }

    /// The Meraki binding for a node, if it is a Meraki device (joins the org for its `org_id`).
    pub async fn get(&self, node_id: Uuid) -> anyhow::Result<Option<MerakiDeviceConfig>> {
        let row = sqlx::query(
            "SELECT d.org_id, o.org_id AS meraki_org_id, d.serial, d.network_id, d.product_type, \
                    d.model \
             FROM meraki_devices d JOIN meraki_orgs o ON o.id = d.org_id WHERE d.node_id = $1",
        )
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(MerakiDeviceConfig {
            org_uuid: row.try_get("org_id")?,
            org_id: row.try_get("meraki_org_id")?,
            serial: row.try_get("serial")?,
            network_id: row.try_get("network_id")?,
            product_type: row.try_get("product_type")?,
            model: row.try_get("model")?,
        }))
    }

    /// The organization and network a Meraki node sits in, by name (ADR-185). `None` for a node
    /// with no Meraki binding.
    ///
    /// Kept apart from [`Self::get`] on purpose: `MerakiDeviceConfig` is what the scheduler builds
    /// jobs from, and a display name has no business there.
    pub async fn site(&self, node_id: Uuid) -> anyhow::Result<Option<MerakiSite>> {
        // LEFT JOIN: a network the sync has not recorded yet has no row, and the binding is still
        // worth naming by its organization.
        let row = sqlx::query(
            "SELECT d.org_id, o.name AS org_name, d.network_id, n.name AS network_name \
             FROM meraki_devices d \
             JOIN meraki_orgs o ON o.id = d.org_id \
             LEFT JOIN meraki_org_networks n \
               ON n.org_id = d.org_id AND n.network_id = d.network_id \
             WHERE d.node_id = $1",
        )
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(MerakiSite {
            org_id: row.try_get("org_id")?,
            org_name: row.try_get("org_name")?,
            network_id: row.try_get("network_id")?,
            network_name: blank_is_none(row.try_get("network_name")?),
        }))
    }

    /// What the VLANs tab knows about a Meraki node's network (ADR-257 decision 4). `None` for a
    /// node with no Meraki binding.
    ///
    /// The VLANs are the network's MX VLAN list, read by the sync (ADR-164 decision 28); `None`
    /// inside when no core that keeps them has read that network yet. The MXs are every MX node of
    /// the network monitored here, lowest node id first: a warm-spare pair is answered in the same
    /// order every time, and the caller skips one it may not see rather than losing the gateway.
    pub async fn vlan_context(&self, node_id: Uuid) -> anyhow::Result<Option<MerakiVlanContext>> {
        Ok(self.vlan_contexts(&[node_id]).await?.remove(&node_id))
    }

    /// [`Self::vlan_context`] for each of `nodes`, in one query (ADR-289). A node with no Meraki
    /// binding is absent.
    pub async fn vlan_contexts(
        &self,
        nodes: &[Uuid],
    ) -> anyhow::Result<HashMap<Uuid, MerakiVlanContext>> {
        if nodes.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            "SELECT d.node_id, d.product_type, n.lan_vlans, \
               ARRAY(SELECT m.node_id FROM meraki_devices m \
                 WHERE m.org_id = d.org_id AND m.network_id = d.network_id \
                   AND m.product_type = 'appliance' \
                 ORDER BY m.node_id) AS mx_nodes \
             FROM meraki_devices d \
             LEFT JOIN meraki_org_networks n \
               ON n.org_id = d.org_id AND n.network_id = d.network_id \
             WHERE d.node_id = ANY($1)",
        )
        .bind(nodes)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let vlans: Option<sqlx::types::Json<Vec<inventory::NetworkVlan>>> =
                    row.try_get("lan_vlans")?;
                Ok((
                    row.try_get("node_id")?,
                    MerakiVlanContext {
                        product_type: row.try_get("product_type")?,
                        vlans: vlans.map(|j| j.0),
                        mx_nodes: row.try_get("mx_nodes")?,
                    },
                ))
            })
            .collect()
    }
}

/// A Meraki node's network as the VLANs tab reads it — [`MerakiDeviceRepo::vlan_context`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MerakiVlanContext {
    /// The node's Dashboard product type (`switch`, `appliance`, `wireless`, …).
    pub product_type: String,
    /// The network's MX VLANs; `None` until a core that keeps them has read the network.
    pub vlans: Option<Vec<inventory::NetworkVlan>>,
    /// The network's MX nodes monitored here, lowest node id first (a warm-spare pair is two).
    pub mx_nodes: Vec<Uuid>,
}

/// Where a Meraki node sits, in the Dashboard's own terms (ADR-185) — `GET /api/v1/nodes/{node_id}`'s
/// and the MCP `get_node_status` tool's `meraki_site`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct MerakiSite {
    /// Yagra's id for the organization (the `id` of `GET /api/v1/meraki/orgs`), not Meraki's.
    pub org_id: Uuid,
    /// The organization's name as it was recorded when the organization was registered — a sync
    /// does not rewrite it.
    pub org_name: String,
    /// Meraki's network id.
    pub network_id: String,
    /// The network's name as the last sync recorded it; `null` when no sync has named it yet.
    pub network_name: Option<String>,
}

/// A network the sync has seen but not named is stored as `''` (the column's default), which is
/// no more a name than a missing row is.
fn blank_is_none(name: Option<String>) -> Option<String> {
    name.filter(|n| !n.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_organization_keeps_its_time_and_a_large_one_gets_more_up_to_a_limit() {
        for tier in MerakiTier::ALL {
            assert_eq!(collect_budget_secs(tier, 0), 240);
            assert_eq!(collect_budget_secs(tier, 900), 240);
            assert_eq!(collect_budget_secs(tier, 1_000_000), 1_800);
        }
        assert_eq!(collect_budget_secs(MerakiTier::SwitchPorts, 4_000), 1_000);
        assert_eq!(collect_budget_secs(MerakiTier::Wireless, 16_000), 1_000);
        assert_eq!(collect_budget_secs(MerakiTier::Availability, 50_000), 1_000);
    }

    /// ADR-185: the column's `''` default and a whitespace-only name are "not named yet", the same
    /// answer as a network with no row at all.
    #[test]
    fn an_unnamed_network_has_no_name() {
        assert_eq!(blank_is_none(None), None);
        assert_eq!(blank_is_none(Some(String::new())), None);
        assert_eq!(blank_is_none(Some("  ".to_owned())), None);
        assert_eq!(
            blank_is_none(Some("Branch One".to_owned())),
            Some("Branch One".to_owned())
        );
    }

    fn org() -> MerakiOrg {
        MerakiOrg {
            id: Uuid::nil(),
            org_id: "123456".into(),
            name: "Acme".into(),
            base_url: "https://api.meraki.com".into(),
            credential_id: Uuid::nil(),
            availability_secs: 300,
            uplink_secs: 300,
            traffic_secs: 1800,
            // Not the column default (300): it has to differ from the other three, or
            // `tier_cadence_maps_each_tier` could not tell Inventory from Availability.
            inventory_secs: 900,
            // Likewise distinct from every other interval.
            switch_ports_secs: 600,
            wireless_secs: 420,
            enabled_tiers: vec!["availability".into(), "uplink".into(), "inventory".into()],
            target_rps: 2.0,
            group_id: Some(Uuid::nil()),
            enabled: true,
            last_sync_at: None,
            last_sync_ok: None,
            last_sync_error: None,
            import_devices: true,
            file_by_prefix: true,
            collect_failures: Vec::new(),
            full_sync_requested_at: None,
            full_sync: None,
        }
    }

    #[test]
    fn active_tiers_parse_and_drop_inventory() {
        let tiers = org().active_tiers();
        assert!(tiers.contains(&MerakiTier::Availability));
        assert!(tiers.contains(&MerakiTier::Uplink));
        // Inventory is reconciliation-only, never a recurring collect.
        assert!(!tiers.contains(&MerakiTier::Inventory));
    }

    /// Whatever order the column holds, availability comes out first — because the scheduler keeps
    /// the **first** tier it is handed for as long as none has been dispatched (every tier is
    /// `Duration::MAX` overdue and the tie-break is strictly greater), and availability is the only
    /// tier whose failures raise an alert. `PUT …/cadence` writes `enabled_tiers` in the caller's
    /// order and checks membership only, so `["uplink", "availability"]` is a stored state an
    /// external client can produce — and it used to mean a key that cannot be opened raised
    /// nothing at all (ADR-164 decision 18).
    ///
    /// This pins the only place the scheduler's tier order comes from; what the fast lane does
    /// with it is `meraki_schedule`'s `a_restart_puts_availability_first_in_the_fast_lane`.
    #[test]
    fn active_tiers_are_in_cadence_order_whatever_order_they_were_stored_in() {
        let mut o = org();
        o.enabled_tiers = ["traffic", "uplink", "inventory", "availability"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            o.active_tiers(),
            vec![
                MerakiTier::Availability,
                MerakiTier::Uplink,
                MerakiTier::Traffic
            ],
            "the stored order reached the scheduler, so the tier it pins on is not availability"
        );

        // A token stored twice is one tier, not two.
        o.enabled_tiers = ["uplink", "availability", "uplink"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            o.active_tiers(),
            vec![MerakiTier::Availability, MerakiTier::Uplink]
        );
    }

    #[test]
    fn tier_cadence_maps_each_tier() {
        let o = org();
        assert_eq!(o.tier_cadence(MerakiTier::Availability), 300);
        assert_eq!(o.tier_cadence(MerakiTier::Traffic), 1800);
        assert_eq!(o.tier_cadence(MerakiTier::Inventory), 900);
        assert_eq!(o.tier_cadence(MerakiTier::SwitchPorts), 600);
        assert_eq!(o.tier_cadence(MerakiTier::Wireless), 420);
    }

    #[test]
    fn build_collect_check_carries_org_fields() {
        let o = org();
        let check = build_collect_check(
            &o,
            MerakiTier::Uplink,
            "key".into(),
            vec![MerakiDeviceRef {
                serial: "Q2-A".into(),
                node_id: yagra_common::NodeId::from(Uuid::nil()),
            }],
            vec!["N_1".into()],
            SlowReads::default(),
        );
        assert_eq!(check.org_id, "123456");
        assert_eq!(check.meraki_org_uuid, o.id);
        assert_eq!(check.tier, MerakiTier::Uplink);
        assert_eq!(
            check.target_rps, 1.0,
            "a collect paced at the whole organization's rate, beside the other lane (ADR-169)"
        );
        assert_eq!(check.devices.len(), 1);
        assert_eq!(check.network_ids, vec!["N_1".to_string()]);
        assert!(!check.port_names);
        assert!(!check.ssid_statuses);
        let names = build_collect_check(
            &o,
            MerakiTier::SwitchPorts,
            "key".into(),
            vec![],
            vec![],
            SlowReads {
                port_names: true,
                ssid_statuses: false,
                neighbors: false,
            },
        );
        assert!(names.port_names && !names.ssid_statuses);
        let ssids = build_collect_check(
            &o,
            MerakiTier::Wireless,
            "key".into(),
            vec![],
            vec![],
            SlowReads {
                port_names: false,
                ssid_statuses: true,
                neighbors: false,
            },
        );
        assert!(ssids.ssid_statuses && !ssids.port_names);
        assert!(
            ssids.ssid_only,
            "an SSID read went out as a whole wireless round (ADR-169 決定 2)"
        );
        assert!(!check.ssid_only && !names.ssid_only);
    }

    #[test]
    fn only_the_tiers_a_poller_must_claim_ask_the_pool_what_it_can_run() {
        let none = PoolCaps::default();
        for tier in MerakiTier::ALL {
            let all = PoolCaps {
                switch_ports: true,
                wireless: true,
            };
            assert!(pool_can_run(tier, all), "{tier:?}");
            assert_eq!(
                pool_can_run(tier, none),
                !matches!(tier, MerakiTier::SwitchPorts | MerakiTier::Wireless),
                "{tier:?}"
            );
        }
        assert!(!pool_can_run(
            MerakiTier::Wireless,
            PoolCaps {
                switch_ports: true,
                wireless: false
            }
        ));
        assert!(!pool_can_run(
            MerakiTier::SwitchPorts,
            PoolCaps {
                switch_ports: false,
                wireless: true
            }
        ));
    }

    /// decision 1: the names are read on the first switch-port collect after a restart, then hourly.
    #[test]
    fn the_port_names_are_read_at_once_and_then_hourly() {
        let now = Instant::now();
        assert!(port_names_due(None, now));
        assert!(!port_names_due(Some(now), now + Duration::from_secs(3599)));
        assert!(port_names_due(Some(now), now + PORT_NAMES_EVERY));
    }

    /// ADR-168 decision 1: the SSIDs and radio settings are read on the first wireless collect after a
    /// restart, then every twenty minutes — inside the thirty minutes a latest value is looked back
    /// for, so the SSID count and a radio's channel never go blank between two reads.
    #[test]
    fn the_ssid_statuses_are_read_at_once_and_then_every_twenty_minutes() {
        let now = Instant::now();
        assert!(ssid_statuses_due(None, now));
        assert!(!ssid_statuses_due(
            Some(now),
            now + Duration::from_secs(1199)
        ));
        assert!(ssid_statuses_due(Some(now), now + SSID_STATUSES_EVERY));
        assert!(
            SSID_STATUSES_EVERY < Duration::from_secs(1800),
            "a read every {SSID_STATUSES_EVERY:?} leaves the latest value blank between two"
        );
    }

    /// decision 16. The poller reads an empty list as "every network", so the two states that used to
    /// produce one — nothing watched, and a read that failed — must produce no collect instead.
    #[test]
    fn an_organization_that_watches_nothing_is_sent_no_collect() {
        let nothing: Result<Vec<String>, anyhow::Error> = Ok(Vec::new());
        assert_eq!(
            networks_to_collect(nothing),
            Err(NoCollect::NothingWatched),
            "an empty list reached the poller, which collects the whole organization for it"
        );
    }

    #[test]
    fn a_failed_read_of_the_watched_networks_is_not_widened_to_every_network() {
        let failed: Result<Vec<String>, anyhow::Error> = Err(anyhow::anyhow!("pool timed out"));
        assert_eq!(
            networks_to_collect(failed),
            Err(NoCollect::Unreadable),
            "a read that failed became a collect of every network"
        );
    }

    #[test]
    fn the_watched_networks_are_what_a_collect_asks_about() {
        let watched: Result<Vec<String>, anyhow::Error> = Ok(vec!["N_1".into(), "N_2".into()]);
        assert_eq!(
            networks_to_collect(watched),
            Ok(vec!["N_1".to_string(), "N_2".to_string()])
        );
    }

    #[test]
    fn inflight_single_flights_per_lane_and_clears_on_result() {
        let f = MerakiInflight::new();
        let org = Uuid::from_u128(1);
        let now = Instant::now();
        let lease = Duration::from_secs(300);
        // First dispatch acquires; a second in the same lane is refused while outstanding.
        assert!(f.acquire_sync(org, MerakiLane::Fast, Uuid::from_u128(10), lease, now));
        assert!(!f.acquire_sync(org, MerakiLane::Fast, Uuid::from_u128(11), lease, now));
        assert!(f.is_inflight(org, MerakiLane::Fast, now));
        // The result for the first job clears the lane; then a new collect can acquire.
        f.complete(Uuid::from_u128(10));
        assert!(!f.is_inflight(org, MerakiLane::Fast, now));
        assert!(f.acquire_sync(org, MerakiLane::Fast, Uuid::from_u128(12), lease, now));
    }

    /// ADR-169 decision 1: the two lanes are held independently — a slow collect in flight no longer
    /// keeps availability, or the sync, waiting — and each is still one collect at a time.
    #[test]
    fn an_organization_holds_at_most_one_flight_per_lane() {
        let f = MerakiInflight::new();
        let (org, other) = (Uuid::from_u128(7), Uuid::from_u128(8));
        let now = Instant::now();
        let lease = Duration::from_secs(300);
        let ports = Uuid::from_u128(70);
        assert!(f.acquire_collect(
            org,
            MerakiLane::Slow,
            ports,
            MerakiTier::SwitchPorts,
            lease,
            now
        ));
        assert!(
            f.acquire_collect(
                org,
                MerakiLane::Fast,
                Uuid::from_u128(71),
                MerakiTier::Availability,
                lease,
                now
            ),
            "availability waited behind a switch-port collect"
        );
        assert!(
            !f.acquire_collect(
                org,
                MerakiLane::Slow,
                Uuid::from_u128(72),
                MerakiTier::Wireless,
                lease,
                now
            ),
            "a second slow collect was let in beside the first"
        );
        assert!(
            !f.acquire_sync(org, MerakiLane::Fast, Uuid::from_u128(73), lease, now),
            "the sync ran beside a fast collect"
        );
        assert!(
            f.acquire_sync(other, MerakiLane::Fast, Uuid::from_u128(80), lease, now),
            "another organization's lanes are its own"
        );

        // A result releases the lane its own job took, and only that one.
        assert_eq!(
            f.complete(ports),
            Some((org, Some(MerakiTier::SwitchPorts)))
        );
        assert!(!f.is_inflight(org, MerakiLane::Slow, now));
        assert!(f.is_inflight(org, MerakiLane::Fast, now));
    }

    #[test]
    fn inflight_lease_expiry_allows_redispatch() {
        let f = MerakiInflight::new();
        let org = Uuid::from_u128(2);
        let now = Instant::now();
        assert!(f.acquire_sync(
            org,
            MerakiLane::Fast,
            Uuid::from_u128(20),
            Duration::from_secs(1),
            now
        ));
        // A poll far in the future sees the lease expired → re-acquire (backstop for a lost result).
        let later = now + Duration::from_secs(5);
        assert!(!f.is_inflight(org, MerakiLane::Fast, later));
        assert!(f.acquire_sync(
            org,
            MerakiLane::Fast,
            Uuid::from_u128(21),
            Duration::from_secs(1),
            later
        ));
    }

    /// ADR-164 decision 30: a sync that finds it has minutes of reading to do extends the lease it took,
    /// so a collect cannot take its lane mid-read — and only the job that holds the lane can.
    #[test]
    fn a_sync_extends_its_own_lease_and_no_other() {
        let f = MerakiInflight::new();
        let org = Uuid::from_u128(4);
        let now = Instant::now();
        let (sync, stranger) = (Uuid::from_u128(40), Uuid::from_u128(41));
        assert!(f.acquire_sync(org, MerakiLane::Slow, sync, Duration::from_secs(150), now));
        let later = now + Duration::from_secs(200);

        assert!(f.extend(
            sync,
            Duration::from_secs(600),
            now + Duration::from_secs(10)
        ));
        assert!(
            f.is_inflight(org, MerakiLane::Slow, later),
            "the extended lease ran out at the old deadline"
        );
        assert!(!f.acquire_collect(
            org,
            MerakiLane::Slow,
            Uuid::from_u128(42),
            MerakiTier::SwitchPorts,
            Duration::from_secs(300),
            later
        ));
        assert!(!f.extend(stranger, Duration::from_secs(600), later));

        // Released, there is nothing left to extend.
        f.complete(sync);
        assert!(!f.extend(sync, Duration::from_secs(600), later));
    }

    /// 🚨 The defect (/verify 17-5): any job the tracker still remembered cleared the org's
    /// *current* flight, so a straggler from an expired collect let a second session start.
    #[test]
    fn a_late_result_of_an_expired_job_does_not_release_the_flight_that_followed_it() {
        let f = MerakiInflight::new();
        let org = Uuid::from_u128(3);
        let now = Instant::now();
        let lease = Duration::from_secs(300);
        let (old, current) = (Uuid::from_u128(30), Uuid::from_u128(31));
        assert!(f.acquire_collect(
            org,
            MerakiLane::Fast,
            old,
            MerakiTier::Availability,
            lease,
            now
        ));
        let later = now + lease + Duration::from_secs(1);
        assert!(
            f.acquire_sync(org, MerakiLane::Fast, current, lease, later),
            "the sync takes the expired flight"
        );

        assert_eq!(
            f.complete(old),
            None,
            "a straggler released a flight it does not hold"
        );
        assert!(f.is_inflight(org, MerakiLane::Fast, later));
        assert_eq!(f.complete(current), Some((org, None)));
        assert!(!f.is_inflight(org, MerakiLane::Fast, later));
    }

    /// A collect nobody answered is evidence (decision 18) — reported once, whether the next dispatch or
    /// the health loop is what notices the lease has run out. The sync's flight never is: its
    /// failures are recorded on the row. Both lanes' collects are evidence the same way.
    #[test]
    fn a_collect_whose_lease_runs_out_unanswered_is_handed_over_exactly_once() {
        let f = MerakiInflight::new();
        let (a, b, c) = (Uuid::from_u128(4), Uuid::from_u128(5), Uuid::from_u128(6));
        let now = Instant::now();
        let lease = Duration::from_secs(300);
        let fast = MerakiLane::Fast;
        assert!(f.acquire_collect(
            a,
            fast,
            Uuid::from_u128(40),
            MerakiTier::Availability,
            lease,
            now
        ));
        assert!(f.acquire_collect(
            a,
            MerakiLane::Slow,
            Uuid::from_u128(45),
            MerakiTier::SwitchPorts,
            lease,
            now
        ));
        assert!(f.acquire_collect(b, fast, Uuid::from_u128(50), MerakiTier::Uplink, lease, now));
        assert!(f.acquire_sync(c, MerakiLane::Fast, Uuid::from_u128(60), lease, now));
        assert_eq!(f.take_unanswered(now), vec![], "nothing has run out yet");

        let later = now + lease + Duration::from_secs(1);
        // `a`'s fast lane is noticed by the next dispatch, the rest by the sweep.
        assert!(f.acquire_collect(
            a,
            fast,
            Uuid::from_u128(41),
            MerakiTier::Uplink,
            lease,
            later
        ));
        let mut got = f.take_unanswered(later);
        got.sort_by_key(|(org, tier)| (*org, tier.as_str()));
        assert_eq!(
            got,
            vec![
                (a, MerakiTier::Availability),
                (a, MerakiTier::SwitchPorts),
                (b, MerakiTier::Uplink)
            ]
        );
        assert_eq!(
            f.take_unanswered(later),
            vec![],
            "handed over a second time"
        );
        assert!(
            f.is_inflight(a, fast, later),
            "the flight that replaced it is untouched"
        );

        // An answered collect is never reported, however late the sweep comes.
        assert_eq!(
            f.complete(Uuid::from_u128(41)),
            Some((a, Some(MerakiTier::Uplink)))
        );
        assert_eq!(f.take_unanswered(later + lease + lease), vec![]);
    }

    /// ADR-169 decision 1: only the two slow reads leave the fast lane. A wireless round is fast unless
    /// it carries the SSID read, and nothing else a collect can make changes its lane.
    #[test]
    fn only_the_switch_ports_and_the_ssid_read_run_in_the_slow_lane() {
        for tier in MerakiTier::ALL {
            for (port_names, ssid_statuses) in [(false, false), (true, false), (false, true)] {
                let slow = SlowReads {
                    port_names,
                    ssid_statuses,
                    neighbors: false,
                };
                let expected = match tier {
                    MerakiTier::SwitchPorts => MerakiLane::Slow,
                    MerakiTier::Wireless if ssid_statuses => MerakiLane::Slow,
                    MerakiTier::Wireless
                    | MerakiTier::Availability
                    | MerakiTier::Uplink
                    | MerakiTier::Traffic
                    | MerakiTier::Inventory => MerakiLane::Fast,
                };
                assert_eq!(MerakiLane::of(tier, slow), expected, "{tier:?} {slow:?}");
            }
        }
    }

    /// ADR-169 decision 4: `target_rps` stays the organization's total — each lane paces at half — down
    /// to where no session paces slower.
    #[test]
    fn lane_rps_splits_the_org_budget_and_never_exceeds_it() {
        let mut o = org();
        for total in [10.0, 2.0, 1.0, 0.5, 0.2] {
            o.target_rps = total;
            assert!(
                (o.lane_rps() * 2.0 - total).abs() < 1e-9,
                "{total}: two lanes at {} each",
                o.lane_rps()
            );
        }
        // Below twice the floor the halving stops there; the overshoot is at most the floor.
        o.target_rps = 0.1;
        assert!((o.lane_rps() - yagra_transport::MERAKI_MIN_RPS).abs() < 1e-9);
        assert!(o.lane_rps() * 2.0 - o.target_rps <= yagra_transport::MERAKI_MIN_RPS + 1e-9);
    }

    #[test]
    fn group_ids_are_deterministic_and_distinct() {
        let org_uuid = Uuid::from_u128(1);
        assert_eq!(org_group_id(org_uuid), org_group_id(org_uuid)); // stable
        assert_ne!(org_group_id(org_uuid), network_group_id(org_uuid, "N_1"));
        assert_ne!(
            network_group_id(org_uuid, "N_1"),
            network_group_id(org_uuid, "N_2")
        );
    }

    /// The node id is a function of the serial and of nothing else — in particular not of the
    /// organization, whose own id is random per registration.
    #[test]
    fn a_devices_node_id_depends_on_its_serial_alone() {
        assert_eq!(
            device_node_id("Q2XX-AAAA-BBBB"),
            device_node_id("Q2XX-AAAA-BBBB")
        );
        assert_ne!(
            device_node_id("Q2XX-AAAA-BBBB"),
            device_node_id("Q2XX-AAAA-BBBC")
        );
        // Pinned by value: changing the namespace or the input would re-key every Meraki node
        // imported since ADR-164 and orphan its history, and nothing else would notice.
        assert_eq!(
            device_node_id("Q2XX-AAAA-BBBB"),
            Uuid::new_v5(
                &Uuid::from_u128(0x6d65_7261_6b69_0000_0000_0000_0000_0002),
                b"Q2XX-AAAA-BBBB"
            )
        );
        // Its own namespace, so it cannot equal a folder id derived from the same bytes.
        let as_org = Uuid::from_u128(7);
        assert_ne!(
            Uuid::new_v5(&MERAKI_NODE_NS, as_org.as_bytes()),
            org_group_id(as_org)
        );
    }

    /// ADR-175 decision 1: a repeater is an MR whose inventory row carries no usable LAN address. Every
    /// other combination is not one — including an MR with no inventory row, where nothing has
    /// said it lacks an address.
    #[test]
    fn a_mesh_repeater_is_an_access_point_listed_with_no_lan_address() {
        assert!(is_mesh_repeater("wireless", true, None));
        assert!(is_mesh_repeater("Wireless", true, Some("0.0.0.0")));
        assert!(is_mesh_repeater("wireless", true, Some("::")));
        assert!(!is_mesh_repeater("wireless", true, Some("10.0.0.5")));
        assert!(
            !is_mesh_repeater("wireless", false, None),
            "no inventory row"
        );
        assert!(!is_mesh_repeater("switch", true, None));
        assert!(
            !is_mesh_repeater("appliance", true, None),
            "an MX waiting for its VLANs"
        );
    }

    /// The node list's read joins the inventory row by (organization, serial) and marks only the
    /// access point that is listed with no LAN address (ADR-175).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn product_types_mark_only_an_access_point_listed_without_a_lan_address(
        pool: sqlx::PgPool,
    ) {
        let (repo, org) = acme(&pool).await;
        let mut switch = device("MS-1", "N_1", "One");
        switch.product_type = "switch".to_owned();
        repo.import_devices(
            &org,
            &[
                device("RPT-1", "N_1", "One"),
                device("WIRED-1", "N_1", "One"),
                device("UNLISTED-1", "N_1", "One"),
                switch,
            ],
        )
        .await
        .expect("import");
        for (serial, product, lan_ip) in [
            ("RPT-1", "wireless", None),
            ("WIRED-1", "wireless", Some("10.4.0.9")),
            ("MS-1", "switch", None),
        ] {
            sqlx::query(
                "INSERT INTO meraki_inventory (org_id, serial, product_type, lan_ip)                  VALUES ($1, $2, $3, $4)                  ON CONFLICT (org_id, serial) DO UPDATE                  SET product_type = EXCLUDED.product_type, lan_ip = EXCLUDED.lan_ip",
            )
            .bind(org.id)
            .bind(serial)
            .bind(product)
            .bind(lan_ip)
            .execute(&pool)
            .await
            .expect("an inventory row");
        }
        let node_of = |serial: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "SELECT node_id FROM meraki_devices WHERE serial = $1",
                )
                .bind(serial)
                .fetch_one(&pool)
                .await
                .expect("the imported node")
            }
        };
        let ids = [
            node_of("RPT-1").await,
            node_of("WIRED-1").await,
            node_of("UNLISTED-1").await,
            node_of("MS-1").await,
        ];
        let got = MerakiDeviceRepo::new(pool.clone())
            .product_types(&ids)
            .await
            .expect("read");
        let marked: Vec<bool> = ids.iter().map(|id| got[id].mesh_repeater).collect();
        assert_eq!(marked, vec![true, false, false, false]);
        assert_eq!(got[&ids[3]].product_type, "switch");
    }

    // --- Running the SQL, not reading it (ADR-114/116) -----------------------------------------
    //
    // Two of this file's twenty-four statements had ever reached a server, both through the API.
    // The org lifecycle below is the half the scheduler reads on every sweep.
    use yagra_base::pgtest;

    /// An organization removed while an import runs waits for it, rather than deadlocking with it.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn removing_an_organization_waits_for_a_running_import(pool: sqlx::PgPool) {
        let (_, org) = acme(&pool).await;
        let repo = MerakiOrgRepo::new(pool.clone());
        pgtest::removal_waits_for_imports(&pool, MerakiOrgRepo::IMPORT_LOCK_KEY, async move {
            repo.purge(org.id).await
        })
        .await;
    }

    /// Creating an org also creates its HostTree root group, in one transaction, and the row reads
    /// back with the cadence defaults the migration declares.
    ///
    /// 🚨 The defaults are the point of reading them here: they are `DEFAULT` clauses in the
    /// migration and `CHECK`-bounded, so nothing in Rust would notice one changing.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_org_is_created_with_its_root_group_and_reads_back(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        assert!(repo.list().await.expect("list").is_empty());

        let id = repo
            .create("123456", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");

        let org = repo
            .get(id)
            .await
            .expect("get")
            .expect("the org just created");
        assert_eq!(org.org_id, "123456");
        assert_eq!(org.name, "Acme");
        assert_eq!(org.base_url, "https://api.meraki.com");
        assert_eq!(org.credential_id, cred);
        assert!(org.enabled, "a new org was created paused");
        assert_eq!(
            org.group_id,
            Some(org_group_id(id)),
            "the org is not bound to its own deterministic root group"
        );
        // The last one is the device sync interval. It was 21600 until migration 0124 made the sync
        // what brings a new device in, and moved its default to five minutes (ADR-164). Traffic was
        // 1800 until migration 0135 (ADR-164 decision 34): the tier's read takes a five-minute window.
        assert_eq!(
            (
                org.availability_secs,
                org.uplink_secs,
                org.traffic_secs,
                org.inventory_secs
            ),
            (300, 300, 300, 300),
            "the per-tier cadence defaults are not what the migrations declare"
        );
        assert!((org.target_rps - 2.0).abs() < f64::EPSILON);
        assert_eq!(
            org.enabled_tiers,
            vec![
                "availability".to_owned(),
                "uplink".to_owned(),
                "traffic".to_owned(),
                // ADR-167, migration 0130: new organizations collect their switch ports too.
                "switch_ports".to_owned(),
                // ADR-168, migration 0131: and their access points' readings.
                "wireless".to_owned()
            ],
            "the default tier set changed"
        );

        // The root group is a real row, named after the org, at the top of the tree.
        assert_eq!(pgtest::rows(&pool, "node_groups").await, 1);
        let groups = yagra_base::groups::GroupRepo::new(pool.clone())
            .list()
            .await
            .expect("groups");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].id, org_group_id(id));
        assert_eq!(groups[0].name, "Acme");
        assert_eq!(
            groups[0].parent_id, None,
            "the org's root group was filed under something"
        );

        assert!(
            repo.get(Uuid::new_v4()).await.expect("get").is_none(),
            "an id that does not exist returned an org"
        );
    }

    /// The scheduler reads only the enabled orgs; the Integrations page reads all of them. Pausing
    /// an org must not lose its configuration.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn only_enabled_orgs_reach_the_scheduler_and_pausing_keeps_the_configuration(
        pool: sqlx::PgPool,
    ) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let zed = repo
            .create("2", "Zed", "https://api.meraki.com", cred)
            .await
            .expect("create zed");
        let acme = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create acme");

        // Both listings are ordered by name, so the UI and the scheduler agree on an order.
        let all = repo.list().await.expect("list");
        assert_eq!(
            all.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
            vec!["Acme", "Zed"],
            "the listing is not ordered by name"
        );
        assert_eq!(repo.list_enabled().await.expect("enabled").len(), 2);

        assert!(
            repo.set_enabled(zed, false).await.expect("disable"),
            "disabling an org that exists reported that it did not"
        );
        let enabled = repo.list_enabled().await.expect("enabled");
        assert_eq!(
            enabled.len(),
            1,
            "a paused org is still being polled: {:?}",
            enabled.iter().map(|o| &o.name).collect::<Vec<_>>()
        );
        assert_eq!(enabled[0].id, acme);
        assert_eq!(
            repo.list().await.expect("list").len(),
            2,
            "pausing an org removed it from the Integrations page"
        );
        let paused = repo.get(zed).await.expect("get").expect("zed");
        assert!(!paused.enabled);
        assert_eq!(paused.org_id, "2", "pausing an org lost its configuration");

        assert!(
            repo.set_enabled(zed, true).await.expect("enable"),
            "re-enabling was refused"
        );
        assert_eq!(repo.list_enabled().await.expect("enabled").len(), 2);

        assert!(
            !repo
                .set_enabled(Uuid::new_v4(), false)
                .await
                .expect("disable"),
            "disabling an org that does not exist reported success"
        );
    }

    /// The per-tier cadence and the rate budget round-trip, an unknown org is reported rather than
    /// silently succeeding, and the migration's `CHECK` bounds are a real backstop.
    ///
    /// 🚨 The bounds are asserted by writing through them. They exist because a cadence of a few
    /// seconds against a cloud API with a shared rate budget is how an org gets itself throttled,
    /// and the API edge's own validation is not the only thing standing between an operator and
    /// that — this is.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_cadence_round_trips_and_the_check_bounds_refuse_an_absurd_one(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let id = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");

        // A new organization collects its switches' ports at the column default (migration 0130).
        let fresh = repo.get(id).await.expect("get").expect("the org");
        assert_eq!(fresh.switch_ports_secs, 300);
        assert!(
            fresh.enabled_tiers.iter().any(|t| t == "switch_ports"),
            "{:?}",
            fresh.enabled_tiers
        );

        let tiers = vec!["availability".to_owned(), "inventory".to_owned()];
        let cadence = |availability, inventory, switch_ports, rps| MerakiCadence {
            wireless_secs: None,
            availability_secs: availability,
            uplink_secs: 900,
            traffic_secs: 3600,
            inventory_secs: inventory,
            switch_ports_secs: switch_ports,
            enabled_tiers: tiers.clone(),
            target_rps: rps,
        };
        assert!(
            repo.update_cadence(id, &cadence(600, 43200, Some(600), 4.5))
                .await
                .expect("update"),
            "updating an org that exists reported that it did not"
        );
        let org = repo.get(id).await.expect("get").expect("the org");
        assert_eq!(
            (
                org.availability_secs,
                org.uplink_secs,
                org.traffic_secs,
                org.inventory_secs,
                org.switch_ports_secs
            ),
            (600, 900, 3600, 43200, 600)
        );
        assert!((org.target_rps - 4.5).abs() < f64::EPSILON);
        assert_eq!(
            org.enabled_tiers, tiers,
            "the enabled tier set did not survive the round trip"
        );

        // ADR-167 decision 12: a client that does not know the switch-port tier does not reset it.
        assert!(repo
            .update_cadence(id, &cadence(600, 43200, None, 4.5))
            .await
            .expect("update"));
        let kept = repo.get(id).await.expect("get").expect("the org");
        assert_eq!(kept.switch_ports_secs, 600, "an omitted interval was reset");

        assert!(
            !repo
                .update_cadence(Uuid::new_v4(), &cadence(600, 43200, None, 2.0))
                .await
                .expect("update"),
            "updating an org that does not exist reported success"
        );

        // Below the floor, above the ceiling, and outside the rate budget: each refused by the
        // column's own constraint, with the stored row untouched.
        for (label, res) in [
            (
                "availability below the floor",
                repo.update_cadence(id, &cadence(30, 43200, None, 2.0))
                    .await,
            ),
            (
                "inventory above the ceiling",
                repo.update_cadence(id, &cadence(600, 999_999, None, 2.0))
                    .await,
            ),
            (
                "a rate budget over the cap",
                repo.update_cadence(id, &cadence(600, 43200, None, 99.0))
                    .await,
            ),
            (
                "switch ports faster than the Dashboard's buckets",
                repo.update_cadence(id, &cadence(600, 43200, Some(299), 2.0))
                    .await,
            ),
            (
                "switch ports slower than the band",
                repo.update_cadence(id, &cadence(600, 43200, Some(601), 2.0))
                    .await,
            ),
        ] {
            assert!(res.is_err(), "{label} was accepted");
        }
        let after = repo.get(id).await.expect("get").expect("the org");
        assert_eq!(
            after.availability_secs, 600,
            "a refused write landed anyway"
        );
        assert_eq!(after.switch_ports_secs, 600);
        assert!((after.target_rps - 4.5).abs() < f64::EPSILON);
    }

    /// **A later sync must not change which of an organization's networks are in scope.**
    ///
    /// 🚨 The conflict clause writes the name and the timestamp and deliberately not `monitored` —
    /// that flag is an operator's choice, and every sync would otherwise silently reset it. In one
    /// direction that reads as monitoring quietly stopping for the networks somebody asked for; in
    /// the other (`watch_new`, ADR-164 Inc.4) as a site somebody took out of scope coming back.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_later_sync_renames_a_network_but_never_moves_its_monitored_flag(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let org = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");

        repo.record_networks(
            org,
            &[
                ("N_1".to_owned(), "Branch".to_owned()),
                ("N_2".to_owned(), "Aylesbury".to_owned()),
            ],
            false,
        )
        .await
        .expect("first sync");
        assert_eq!(
            repo.list_networks(org).await.expect("list"),
            vec![
                ("N_2".to_owned(), "Aylesbury".to_owned(), false),
                ("N_1".to_owned(), "Branch".to_owned(), false),
            ],
            "networks are not listed by name, or arrive already in scope"
        );

        repo.set_networks_monitored(org, &["N_1".to_owned()], true)
            .await
            .expect("monitor");
        assert_eq!(
            repo.monitored_network_ids(org).await.expect("monitored"),
            vec!["N_1".to_owned()]
        );

        // The next sync renames one network and re-reports both.
        repo.record_networks(
            org,
            &[
                ("N_1".to_owned(), "Branch (renamed)".to_owned()),
                ("N_2".to_owned(), "Aylesbury".to_owned()),
            ],
            false,
        )
        .await
        .expect("second sync");
        assert_eq!(
            pgtest::rows(&pool, "meraki_org_networks").await,
            2,
            "a second sync duplicated a network"
        );
        assert_eq!(
            repo.monitored_network_ids(org).await.expect("monitored"),
            vec!["N_1".to_owned()],
            "a second sync took a network out of scope, so collection would stop silently"
        );
        let listed = repo.list_networks(org).await.expect("list");
        let branch = listed
            .iter()
            .find(|(id, _, _)| id == "N_1")
            .expect("the renamed network");
        assert_eq!(
            branch.1, "Branch (renamed)",
            "the sync did not follow the rename"
        );
        assert!(branch.2, "the monitored flag was lost");

        // With automatic import on, a network seen for the FIRST time is watched from that sync —
        // and that is all the argument may do. N_2 was left out of scope by an operator, and a
        // sync that re-reports it with `watch_new` must leave it out.
        repo.record_networks(
            org,
            &[
                ("N_2".to_owned(), "Aylesbury".to_owned()),
                ("N_3".to_owned(), "Camden".to_owned()),
            ],
            true,
        )
        .await
        .expect("sync with automatic import on");
        let mut monitored = repo.monitored_network_ids(org).await.expect("monitored");
        monitored.sort();
        assert_eq!(
            monitored,
            vec!["N_1".to_owned(), "N_3".to_owned()],
            "a new network must arrive watched, and a network taken out of scope must stay out"
        );
    }

    /// Only the monitored networks narrow the collect calls, and an empty selection changes
    /// nothing at all rather than clearing the lot.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn only_monitored_networks_narrow_the_collect_calls(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let acme = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("acme");
        let other = repo
            .create("2", "Other", "https://api.meraki.com", cred)
            .await
            .expect("other");
        repo.record_networks(
            acme,
            &[
                ("N_1".to_owned(), "One".to_owned()),
                ("N_2".to_owned(), "Two".to_owned()),
            ],
            false,
        )
        .await
        .expect("sync acme");
        repo.record_networks(other, &[("N_1".to_owned(), "Theirs".to_owned())], false)
            .await
            .expect("sync other");

        assert!(
            repo.monitored_network_ids(acme)
                .await
                .expect("monitored")
                .is_empty(),
            "a network found with automatic import off was already in scope"
        );

        repo.set_networks_monitored(acme, &["N_1".to_owned(), "N_2".to_owned()], true)
            .await
            .expect("monitor both");
        let mut monitored = repo.monitored_network_ids(acme).await.expect("monitored");
        monitored.sort();
        assert_eq!(monitored, vec!["N_1".to_owned(), "N_2".to_owned()]);
        assert!(
            repo.monitored_network_ids(other)
                .await
                .expect("monitored")
                .is_empty(),
            "the selection reached another org's network of the same id"
        );

        repo.set_networks_monitored(acme, &["N_2".to_owned()], false)
            .await
            .expect("unmonitor one");
        assert_eq!(
            repo.monitored_network_ids(acme).await.expect("monitored"),
            vec!["N_1".to_owned()]
        );

        // The early return: an empty selection is a no-op, not "clear everything".
        repo.set_networks_monitored(acme, &[], false)
            .await
            .expect("empty");
        assert_eq!(
            repo.monitored_network_ids(acme).await.expect("monitored"),
            vec!["N_1".to_owned()],
            "an empty selection changed the scope"
        );
    }

    fn device(serial: &str, network: &str, network_name: &str) -> MerakiImportDevice {
        MerakiImportDevice {
            serial: serial.to_owned(),
            name: format!("dev-{serial}"),
            model: Some("MR46".to_owned()),
            product_type: "wireless".to_owned(),
            network_id: network.to_owned(),
            network_name: network_name.to_owned(),
            lan_ip: Some("10.4.0.9".parse().expect("addr")),
            profile_id: None,
            // What the match says when no folder carries a range: the network folder.
            filing: Filing::Unmatched,
        }
    }

    fn filed_in(mut d: MerakiImportDevice, folder: Uuid) -> MerakiImportDevice {
        d.filing = Filing::Matched {
            folder,
            prefix: "10.4.0.0/24".to_owned(),
        };
        d
    }

    async fn group_of(pool: &sqlx::PgPool, serial: &str) -> Option<Uuid> {
        sqlx::query_scalar(
            "SELECT n.group_id FROM nodes n JOIN meraki_devices d ON d.node_id = n.id \
             WHERE d.serial = $1",
        )
        .bind(serial)
        .fetch_one(pool)
        .await
        .expect("the node's folder")
    }

    /// ADR-257 decision 4 end to end through the database: the LAN read stores a network's VLANs
    /// beside its addresses, and a switch in that network reads them back with its MX named.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_networks_vlans_are_stored_and_read_back_for_its_switch(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let id = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");
        let org = repo.get(id).await.expect("get").expect("the org");
        let kind = |d: MerakiImportDevice, p: &str| MerakiImportDevice {
            product_type: p.to_owned(),
            ..d
        };
        repo.import_devices(
            &org,
            &[
                kind(device("Q-SW", "N_1", "One"), "switch"),
                kind(device("Q-MX", "N_1", "One"), "appliance"),
                kind(device("Q-LONE", "N_2", "Two"), "switch"),
            ],
        )
        .await
        .expect("import");
        repo.record_networks(
            id,
            &[("N_1".into(), "One".into()), ("N_2".into(), "Two".into())],
            true,
        )
        .await
        .expect("networks");
        let vlan = inventory::NetworkVlan {
            id: 10,
            name: "Data".into(),
            subnet: Some("10.1.0.0/24".into()),
            appliance_ip: Some("10.1.0.1".parse().expect("ip")),
        };
        repo.record_network_lans(
            id,
            &[inventory::NetworkLanRead {
                network_id: "N_1".into(),
                ips: vec!["10.1.0.1".parse().expect("ip")],
                vlans: vec![vlan.clone()],
            }],
        )
        .await
        .expect("record");

        let devices = MerakiDeviceRepo::new(pool.clone());
        let node_of = |serial: &str| {
            let serial = serial.to_owned();
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "SELECT node_id FROM meraki_devices WHERE serial = $1",
                )
                .bind(serial)
                .fetch_one(&pool)
                .await
                .expect("node")
            }
        };
        let (sw, mx, lone) = (
            node_of("Q-SW").await,
            node_of("Q-MX").await,
            node_of("Q-LONE").await,
        );

        let ctx = devices
            .vlan_context(sw)
            .await
            .expect("read")
            .expect("bound");
        assert_eq!(ctx.product_type, "switch");
        assert_eq!(ctx.vlans, Some(vec![vlan.clone()]));
        assert_eq!(ctx.mx_nodes, vec![mx], "the network's MX is named");
        assert_eq!(
            devices
                .vlan_context(mx)
                .await
                .expect("read")
                .expect("bound")
                .vlans,
            Some(vec![vlan])
        );
        // A network the read has not stored VLANs for, with no MX: nothing known, nothing named.
        let lone = devices
            .vlan_context(lone)
            .await
            .expect("read")
            .expect("bound");
        assert_eq!((lone.vlans, lone.mx_nodes), (None, Vec::new()));
        // A node with no Meraki binding.
        assert_eq!(devices.vlan_context(Uuid::nil()).await.expect("read"), None);
    }

    /// Importing devices creates one HostTree group per network under the org's root, one node per
    /// device, and the binding that makes the node a Meraki device — all in one transaction.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn importing_devices_creates_a_node_and_one_group_per_network(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let id = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");
        let org = repo.get(id).await.expect("get").expect("the org");

        let mut headless = device("Q3-3", "N_2", "Two");
        headless.lan_ip = None;
        let imported = repo
            .import_devices(
                &org,
                &[
                    device("Q3-1", "N_1", "One"),
                    device("Q3-2", "N_1", "One"),
                    headless,
                ],
            )
            .await
            .expect("import");
        assert_eq!(imported.imported, 3);
        assert_eq!(
            imported.filed,
            MerakiFiled {
                unmatched: 3,
                ..MerakiFiled::default()
            },
            "every device was filed by what its filing said"
        );
        assert_eq!(pgtest::rows(&pool, "nodes").await, 3);
        assert_eq!(pgtest::rows(&pool, "meraki_devices").await, 3);
        assert_eq!(
            pgtest::rows(&pool, "node_groups").await,
            3,
            "expected the org root plus one group per network, created once each"
        );

        let groups = yagra_base::groups::GroupRepo::new(pool.clone())
            .list()
            .await
            .expect("groups");
        let one = groups
            .iter()
            .find(|g| g.id == network_group_id(id, "N_1"))
            .expect("the group for N_1");
        assert_eq!(one.name, "One");
        assert_eq!(
            one.parent_id,
            Some(org_group_id(id)),
            "a network group was not filed under the org's root"
        );

        let nodes = pgtest::repo(pool.clone())
            .list_nodes()
            .await
            .expect("nodes");
        let first = nodes
            .iter()
            .find(|n| n.name == "dev-Q3-1")
            .expect("the first device");
        assert_eq!(first.vendor.as_deref(), Some("Cisco Meraki"));
        assert_eq!(first.model.as_deref(), Some("MR46"));
        assert_eq!(
            first.group,
            Some(yagra_common::GroupId(network_group_id(id, "N_1"))),
            "the node was not filed in its network's group"
        );
        assert_eq!(
            first.address,
            "10.4.0.9".parse::<std::net::IpAddr>().unwrap()
        );
        let unaddressed = nodes
            .iter()
            .find(|n| n.name == "dev-Q3-3")
            .expect("the device with no LAN address");
        assert_eq!(
            unaddressed.address,
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
            "a device Meraki reported no address for did not fall back to the placeholder"
        );

        // The binding, read back through the join that supplies the org's *external* id.
        let devices = MerakiDeviceRepo::new(pool.clone());
        let bound = devices
            .get(first.id.as_uuid())
            .await
            .expect("get")
            .expect("the binding");
        assert_eq!(bound.org_uuid, id);
        assert_eq!(
            bound.org_id, "1",
            "the join did not supply the org's Meraki-side id"
        );
        assert_eq!(bound.serial, "Q3-1");
        assert_eq!(bound.network_id, "N_1");
        assert_eq!(bound.product_type, "wireless");
        assert_eq!(bound.model.as_deref(), Some("MR46"));
    }

    async fn acme(pool: &sqlx::PgPool) -> (MerakiOrgRepo, MerakiOrg) {
        let cred = pgtest::credential(pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let id = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");
        let org = repo.get(id).await.expect("get").expect("the org");
        (repo, org)
    }

    /// A device goes where its filing says, and a network's folder exists only if a device landed
    /// in it — an organization whose devices all match an IP range grows no parallel tree.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_device_is_filed_where_its_filing_says_and_only_used_network_folders_exist(
        pool: sqlx::PgPool,
    ) {
        let (repo, org) = acme(&pool).await;
        let site = pgtest::group(&pool, "Matsuyama").await;

        let mut ambiguous = device("Q3-4", "N_1", "One");
        ambiguous.filing = Filing::Ambiguous { folders: 2 };
        let outcome = repo
            .import_devices(
                &org,
                &[
                    filed_in(device("Q3-1", "N_2", "Two"), site),
                    filed_in(device("Q3-2", "N_3", "Three"), site),
                    device("Q3-3", "N_1", "One"),
                    ambiguous,
                ],
            )
            .await
            .expect("import");
        assert_eq!(outcome.imported, 4);
        assert_eq!(
            outcome.filed,
            MerakiFiled {
                matched: 2,
                ambiguous: 1,
                unmatched: 1,
                no_address: 0
            }
        );
        assert_eq!(group_of(&pool, "Q3-1").await, Some(site));
        assert_eq!(group_of(&pool, "Q3-2").await, Some(site));
        let n1 = network_group_id(org.id, "N_1");
        assert_eq!(group_of(&pool, "Q3-3").await, Some(n1));
        assert_eq!(
            group_of(&pool, "Q3-4").await,
            Some(n1),
            "an ambiguous address was resolved instead of falling to the network folder"
        );
        // The site, the org's root and N_1. N_2 and N_3 held only matched devices.
        assert_eq!(
            pgtest::rows(&pool, "node_groups").await,
            3,
            "a network folder was created for devices that were filed elsewhere"
        );
    }

    /// What the alert engine's snapshot of Meraki organizations is built from (ADR-164 decision 18): every
    /// organization with its name and its nodes — including one with no imported device, whose name
    /// is still what an alert about it is called.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn every_organization_is_listed_with_its_name_and_its_nodes(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let acme = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");
        let empty = repo
            .create("2", "Nothing imported", "https://api.meraki.com", cred)
            .await
            .expect("create");
        let org = repo.get(acme).await.expect("get").expect("the org");
        repo.import_devices(
            &org,
            &[device("Q3-1", "N_1", "One"), device("Q3-2", "N_2", "Two")],
        )
        .await
        .expect("import");

        let mut got = repo.alert_bindings().await.expect("bindings");
        got.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(got.len(), 2);
        let (id, name, mut nodes) = got[0].clone();
        nodes.sort_unstable();
        let mut want = vec![device_node_id("Q3-1"), device_node_id("Q3-2")];
        want.sort_unstable();
        assert_eq!((id, name.as_str()), (acme, "Acme"));
        assert_eq!(nodes, want);
        assert_eq!(got[1], (empty, "Nothing imported".to_owned(), Vec::new()));
    }

    /// Which collects are failing is kept on the row (migration 0127) so that a core that has just
    /// started — or a standby that never heard the reports — can still say so. Written only when it
    /// changes, and read back by the same `list()` the scheduler uses.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_failing_collects_are_kept_on_the_row_and_written_only_on_change(
        pool: sqlx::PgPool,
    ) {
        use crate::health::TierFailure;
        use crate::sync::MerakiSyncFailure;
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let id = repo
            .create("1", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("create");
        let fresh = repo.get(id).await.expect("get").expect("the org");
        assert_eq!(
            fresh.collect_failures,
            Vec::new(),
            "a new organization is failing nothing"
        );

        let failing = vec![TierFailure {
            tier: MerakiTier::Availability,
            reason: MerakiSyncFailure::Auth,
            since_unix_ms: 1_790_000_000_000,
            failures: 3,
            listing: None,
            cut_short: false,
        }];
        assert!(repo
            .record_collect_failures(id, &failing)
            .await
            .expect("write"));
        assert!(
            !repo
                .record_collect_failures(id, &failing)
                .await
                .expect("write"),
            "the same value was written a second time — this runs every 15 seconds"
        );
        let listed = repo.list().await.expect("list");
        assert_eq!(listed[0].collect_failures, failing);

        assert!(repo.record_collect_failures(id, &[]).await.expect("clear"));
        let cleared = repo.get(id).await.expect("get").expect("the org");
        assert_eq!(cleared.collect_failures, Vec::new());
        assert!(
            !repo
                .record_collect_failures(Uuid::new_v4(), &failing)
                .await
                .expect("write"),
            "an organization that is gone"
        );
    }

    /// Which serials are already nodes is decided inside the writer, under its lock: two imports of
    /// one device leave one node, and neither fails. Before ADR-164 the caller filtered first, so
    /// the loser hit `meraki_devices.serial`'s UNIQUE and the whole batch answered 500.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn two_imports_of_one_device_leave_one_node_and_neither_fails(pool: sqlx::PgPool) {
        let (repo, org) = acme(&pool).await;
        let first = [device("Q3-1", "N_1", "One"), device("Q3-2", "N_1", "One")];
        let second = [device("Q3-1", "N_1", "One"), device("Q3-3", "N_1", "One")];
        let (a, b) = tokio::join!(
            repo.import_devices(&org, &first),
            repo.import_devices(&org, &second)
        );
        let (a, b) = (a.expect("first import"), b.expect("second import"));
        assert_eq!(
            a.imported + b.imported,
            3,
            "the shared serial was counted by both imports, or by neither"
        );
        assert_eq!(pgtest::rows(&pool, "meraki_devices").await, 3);
        assert_eq!(pgtest::rows(&pool, "nodes").await, 3);

        // Again, alone: everything is already there, so nothing is created and nothing is counted.
        let again = repo.import_devices(&org, &first).await.expect("again");
        assert_eq!(again, MerakiImportOutcome::default());
        // …and a serial named twice in one batch is one device.
        let twice = [device("Q3-9", "N_1", "One"), device("Q3-9", "N_1", "One")];
        let once = repo.import_devices(&org, &twice).await.expect("twice");
        assert_eq!(once.imported, 1);
    }

    /// A device is identified by its serial, never by its name: two devices Meraki calls the same
    /// thing are two nodes. Nothing makes a node name unique, and a check that skipped a repeated
    /// name — or keyed anything on it — would leave the second device silently unmonitored.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn two_devices_with_the_same_name_are_two_nodes(pool: sqlx::PgPool) {
        let (repo, org) = acme(&pool).await;
        let named = |serial: &str| MerakiImportDevice {
            name: "branch-gw".to_owned(),
            ..device(serial, "N_1", "One")
        };
        let outcome = repo
            .import_devices(&org, &[named("Q3-1"), named("Q3-2")])
            .await
            .expect("import");
        assert_eq!(outcome.imported, 2, "the second device was skipped");
        let nodes: i64 = sqlx::query_scalar("SELECT count(*) FROM nodes WHERE name = 'branch-gw'")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(nodes, 2);
        assert_eq!(pgtest::rows(&pool, "meraki_devices").await, 2);
    }

    /// The UNIQUE on `meraki_devices.serial` spans every organization, so the skip has to as well:
    /// a serial bound under another organization is left alone, and the rest of the batch lands.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_serial_bound_under_another_organization_is_skipped_not_fatal(pool: sqlx::PgPool) {
        let (repo, org) = acme(&pool).await;
        let cred = pgtest::credential(&pool, "other-key", "meraki_api").await;
        let other = repo
            .create("2", "Other", "https://api.meraki.com", cred)
            .await
            .expect("create");
        let other = repo.get(other).await.expect("get").expect("the other org");
        repo.import_devices(&other, &[device("Q3-1", "N_9", "Nine")])
            .await
            .expect("the other org's import");

        let outcome = repo
            .import_devices(
                &org,
                &[device("Q3-1", "N_1", "One"), device("Q3-2", "N_1", "One")],
            )
            .await
            .expect("a serial held elsewhere must not fail the batch");
        assert_eq!(outcome.imported, 1);
        assert_eq!(
            group_of(&pool, "Q3-1").await,
            Some(network_group_id(other.id, "N_9")),
            "the other organization's device was moved"
        );
    }

    /// A device deleted and imported again comes back as itself: same node id, so its series and
    /// its alert history are its own again. The id is a function of the serial alone.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_deleted_device_comes_back_under_the_same_node_id(pool: sqlx::PgPool) {
        let (repo, org) = acme(&pool).await;
        let id_of = |pool: sqlx::PgPool| async move {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT node_id FROM meraki_devices WHERE serial = 'Q3-1'",
            )
            .fetch_one(&pool)
            .await
            .expect("the binding")
        };
        repo.import_devices(&org, &[device("Q3-1", "N_1", "One")])
            .await
            .expect("import");
        let first = id_of(pool.clone()).await;
        assert_eq!(first, device_node_id("Q3-1"));
        assert_ne!(first, device_node_id("Q3-2"));

        sqlx::query("DELETE FROM nodes WHERE id = $1")
            .bind(first)
            .execute(&pool)
            .await
            .expect("delete the node");
        assert_eq!(pgtest::rows(&pool, "meraki_devices").await, 0);

        let back = repo
            .import_devices(&org, &[device("Q3-1", "N_1", "One")])
            .await
            .expect("import again");
        assert_eq!(
            back.imported, 1,
            "a deleted device could not be imported by hand"
        );
        assert_eq!(id_of(pool.clone()).await, first);
    }

    /// An operator who deletes the organization's folder sets `meraki_orgs.group_id` to NULL
    /// (`ON DELETE SET NULL`). The next import puts the folder back under the same id and points
    /// the row at it — before ADR-164 every later device was filed nowhere, at the top of the tree.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_deleted_organization_folder_is_put_back_under_the_same_id(pool: sqlx::PgPool) {
        let (repo, org) = acme(&pool).await;
        let root = org_group_id(org.id);
        sqlx::query("DELETE FROM node_groups WHERE id = $1")
            .bind(root)
            .execute(&pool)
            .await
            .expect("delete the folder");
        let org = repo.get(org.id).await.expect("get").expect("the org");
        assert_eq!(org.group_id, None, "the fixture did not orphan the org");

        repo.import_devices(&org, &[device("Q3-1", "N_1", "One")])
            .await
            .expect("import");
        let org = repo.get(org.id).await.expect("get").expect("the org");
        assert_eq!(org.group_id, Some(root), "the row was not pointed back");
        let n1 = network_group_id(org.id, "N_1");
        assert_eq!(group_of(&pool, "Q3-1").await, Some(n1));
        let parent: Option<Uuid> =
            sqlx::query_scalar("SELECT parent_id FROM node_groups WHERE id = $1")
                .bind(n1)
                .fetch_one(&pool)
                .await
                .expect("the network folder");
        assert_eq!(parent, Some(root));
    }

    /// A matched folder deleted between the match and the write is no match: the device falls to
    /// its network folder and is counted that way, instead of the batch failing on the foreign key.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_matched_folder_that_is_gone_is_read_as_no_match(pool: sqlx::PgPool) {
        let (repo, org) = acme(&pool).await;
        let gone = Uuid::from_u128(0xdead);
        let outcome = repo
            .import_devices(&org, &[filed_in(device("Q3-1", "N_1", "One"), gone)])
            .await
            .expect("a vanished folder must not fail the import");
        assert_eq!(
            outcome.filed,
            MerakiFiled {
                unmatched: 1,
                ..MerakiFiled::default()
            }
        );
        assert_eq!(
            group_of(&pool, "Q3-1").await,
            Some(network_group_id(org.id, "N_1"))
        );
    }

    /// The import stamps the inventory row in its own transaction, once. A second import of the
    /// same device creates nothing and so moves nothing.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_import_stamps_the_inventory_row_once(pool: sqlx::PgPool) {
        let (repo, org) = acme(&pool).await;
        for serial in ["Q3-1", "Q3-2"] {
            sqlx::query("INSERT INTO meraki_inventory (org_id, serial) VALUES ($1, $2)")
                .bind(org.id)
                .bind(serial)
                .execute(&pool)
                .await
                .expect("an inventory row");
        }
        let stamp = |pool: sqlx::PgPool, serial: &'static str| async move {
            sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
                "SELECT imported_at FROM meraki_inventory WHERE serial = $1",
            )
            .bind(serial)
            .fetch_one(&pool)
            .await
            .expect("the inventory row")
        };

        repo.import_devices(&org, &[device("Q3-1", "N_1", "One")])
            .await
            .expect("import");
        let first = stamp(pool.clone(), "Q3-1").await;
        assert!(first.is_some(), "the imported device was not stamped");
        assert_eq!(
            stamp(pool.clone(), "Q3-2").await,
            None,
            "a device that was not imported was stamped"
        );

        repo.import_devices(&org, &[device("Q3-1", "N_1", "One")])
            .await
            .expect("import again");
        assert_eq!(stamp(pool.clone(), "Q3-1").await, first, "the stamp moved");
    }

    /// The device reads answer for the org they were asked about, and `filter_meraki` keeps only
    /// the nodes that are Meraki devices out of a mixed list.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_device_reads_are_scoped_to_their_org(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let plain = pgtest::node(&pool, "an-snmp-switch", 1, None).await;

        let mut ids = Vec::new();
        for (org_id, name, serial, net) in
            [("1", "Acme", "Q3-1", "N_1"), ("2", "Other", "Q3-9", "N_9")]
        {
            let uuid = repo
                .create(org_id, name, "https://api.meraki.com", cred)
                .await
                .expect("create");
            let org = repo.get(uuid).await.expect("get").expect("org");
            repo.import_devices(&org, &[device(serial, net, "Net")])
                .await
                .expect("import");
            ids.push(uuid);
        }
        let (acme, other) = (ids[0], ids[1]);

        let devices = MerakiDeviceRepo::new(pool.clone());
        assert_eq!(
            devices.node_ids().await.expect("node_ids").len(),
            2,
            "the fleet-wide set did not return both orgs' devices"
        );
        let refs = devices
            .device_refs(acme, MerakiTier::Availability)
            .await
            .expect("device_refs");
        assert_eq!(refs.len(), 1, "the device refs are not scoped to their org");
        assert_eq!(refs[0].serial, "Q3-1");
        let theirs = devices
            .device_refs(other, MerakiTier::Availability)
            .await
            .expect("device_refs");
        assert_eq!(theirs.len(), 1);
        assert_eq!(theirs[0].serial, "Q3-9");

        // ADR-167 decision 10: a switch-port collect is about the switches alone. Acme holds an access
        // point only, so it has none — until a switch (spelt as the Dashboard may spell it) joins.
        assert!(devices
            .device_refs(acme, MerakiTier::SwitchPorts)
            .await
            .expect("switch refs")
            .is_empty());
        let org = repo.get(acme).await.expect("get").expect("org");
        let switch = MerakiImportDevice {
            product_type: "Switch".to_owned(),
            model: Some("MS120-24P".to_owned()),
            ..device("Q3-SW", "N_1", "Net")
        };
        repo.import_devices(&org, &[switch]).await.expect("import");
        let switches = devices
            .device_refs(acme, MerakiTier::SwitchPorts)
            .await
            .expect("switch refs");
        assert_eq!(
            switches
                .iter()
                .map(|r| r.serial.as_str())
                .collect::<Vec<_>>(),
            ["Q3-SW"]
        );
        // ADR-168 decision 8: a wireless collect is about the access points alone — the switch that just
        // joined is not one.
        assert_eq!(
            devices
                .device_refs(acme, MerakiTier::Wireless)
                .await
                .expect("access point refs")
                .iter()
                .map(|r| r.serial.as_str())
                .collect::<Vec<_>>(),
            ["Q3-1"]
        );
        assert_eq!(
            devices
                .device_refs(acme, MerakiTier::Uplink)
                .await
                .expect("refs")
                .len(),
            2,
            "every other tier is about every device"
        );

        let mut mixed: Vec<Uuid> = devices
            .node_ids()
            .await
            .expect("node_ids")
            .into_iter()
            .collect();
        mixed.push(plain);
        let meraki_only = devices.filter_meraki(&mixed).await.expect("filter");
        assert_eq!(
            meraki_only.len(),
            3,
            "the filter dropped a Meraki device or kept the SNMP node"
        );
        assert!(
            !meraki_only.contains(&plain),
            "an ordinary node was reported as a Meraki device"
        );
        assert!(
            devices.filter_meraki(&[]).await.expect("filter").is_empty(),
            "filtering an empty list returned something"
        );
        assert!(
            devices.get(plain).await.expect("get").is_none(),
            "an ordinary node has a Meraki binding"
        );
    }

    /// Purging removes the org, its device nodes and its groups, and leaves every other org alone.
    /// On the way: the two sync-outcome writers, in both directions (ADR-164 decision 3) — a success
    /// moves `last_sync_at`, a failure records its reason and leaves the stamp exactly where it was.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn purging_an_org_takes_its_devices_and_groups_and_leaves_the_others(pool: sqlx::PgPool) {
        let cred = pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let repo = MerakiOrgRepo::new(pool.clone());
        let mut ids = Vec::new();
        for (org_id, name, serial) in [("1", "Acme", "Q3-1"), ("2", "Other", "Q3-9")] {
            let uuid = repo
                .create(org_id, name, "https://api.meraki.com", cred)
                .await
                .expect("create");
            let org = repo.get(uuid).await.expect("get").expect("org");
            repo.import_devices(&org, &[device(serial, "N_1", "One")])
                .await
                .expect("import");
            ids.push(uuid);
        }
        let (acme, other) = (ids[0], ids[1]);
        repo.record_networks(acme, &[("N_1".to_owned(), "One".to_owned())], false)
            .await
            .expect("record networks");

        let fresh = repo.get(acme).await.expect("get").expect("org");
        assert_eq!(
            (
                fresh.last_sync_at,
                fresh.last_sync_ok,
                fresh.last_sync_error
            ),
            (None, None, None),
            "an organization that has never synced must not read as failed"
        );

        repo.record_sync_success(acme).await.expect("success");
        let ok = repo.get(acme).await.expect("get").expect("org");
        let synced = ok.last_sync_at.expect("a success stamps last_sync_at");
        assert_eq!(
            (ok.last_sync_ok, ok.last_sync_error.clone()),
            (Some(true), None)
        );

        repo.record_sync_failure(acme, "auth")
            .await
            .expect("failure");
        let failed = repo.get(acme).await.expect("get").expect("org");
        assert_eq!(
            failed.last_sync_at,
            Some(synced),
            "a failed sync moved last_sync_at — the next sync would be postponed by a failure"
        );
        assert_eq!(
            (failed.last_sync_ok, failed.last_sync_error.as_deref()),
            (Some(false), Some("auth"))
        );

        repo.record_sync_success(acme).await.expect("success again");
        let again = repo.get(acme).await.expect("get").expect("org");
        assert!(
            again.last_sync_at.expect("stamp") > synced,
            "the stamp did not move"
        );
        assert_eq!(
            (again.last_sync_ok, again.last_sync_error),
            (Some(true), None),
            "a success must clear the previous failure's reason"
        );

        // `record_networks` writes what changed and nothing else (ADR-164 decision 4).
        let nets = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(i, n)| ((*i).to_owned(), (*n).to_owned()))
                .collect()
        };
        assert_eq!(
            repo.record_networks(acme, &nets(&[("N_1", "One"), ("N_2", "Two")]), false)
                .await
                .expect("record"),
            1,
            "N_1 is already stored under that name; only N_2 is new"
        );
        assert_eq!(
            repo.record_networks(acme, &nets(&[("N_1", "One"), ("N_2", "Two")]), false)
                .await
                .expect("record again"),
            0,
            "an unchanged listing must write nothing"
        );
        assert_eq!(
            repo.record_networks(
                acme,
                &nets(&[("N_2", "Two, renamed"), ("N_2", "Two, renamed")]),
                false,
            )
            .await
            .expect("rename, listed twice"),
            1
        );
        let stored = repo.list_networks(acme).await.expect("list");
        assert_eq!(
            stored,
            [
                ("N_1".to_owned(), "One".to_owned(), false),
                ("N_2".to_owned(), "Two, renamed".to_owned(), false),
            ],
            "a network the sync found must not become monitored by being found"
        );

        assert_eq!(pgtest::rows(&pool, "nodes").await, 2);
        assert_eq!(pgtest::rows(&pool, "node_groups").await, 4);
        // What is not the organization's stays, and so does every folder above it (ADR-174 Inc.1):
        // a person's empty folder and another device, both inside network N_1's folder.
        let n1 = network_group_id(acme, "N_1");
        let spares = yagra_base::groups::GroupRepo::new(pool.clone())
            .create(
                "spares",
                yagra_base::groups::GroupType::Generic,
                Some(n1),
                None,
            )
            .await
            .expect("operator's folder");
        let printer = pgtest::node(&pool, "printer", 200, Some(n1)).await;
        // And N_2's folder, which holds nothing.
        let n2 = network_group_id(acme, "N_2");
        sqlx::query(
            "INSERT INTO node_groups (id, name, group_type, parent_id, sort_order) \
             VALUES ($1, 'Two', 'site', $2, 1)",
        )
        .bind(n2)
        .bind(org_group_id(acme))
        .execute(&pool)
        .await
        .expect("N_2's folder");
        let told = repo.removal(acme).await.expect("plan").expect("org");
        assert_eq!(
            (told.nodes, told.nodes_kept, told.folders_kept),
            (1, 1, 3),
            "the org's device goes; the printer stays with spares, N_1 and the org's folder"
        );
        assert_eq!(pgtest::rows(&pool, "node_groups").await, 6);

        assert!(
            repo.purge(acme).await.expect("purge"),
            "purge reported the org missing"
        );
        assert_eq!(
            pgtest::rows(&pool, "meraki_orgs").await,
            1,
            "purging took more than the org it was asked about"
        );
        assert_eq!(
            pgtest::rows(&pool, "nodes").await,
            2,
            "the purged org's device nodes survived, or another org's did not"
        );
        assert_eq!(
            pgtest::rows(&pool, "meraki_devices").await,
            1,
            "the device bindings did not cascade with their nodes"
        );
        assert_eq!(
            pgtest::rows(&pool, "meraki_org_networks").await,
            0,
            "the network scope did not cascade with the org"
        );
        assert_eq!(
            pgtest::rows(&pool, "node_groups").await,
            5,
            "only N_2's folder was empty; the other org's two and three of this one's stay"
        );
        let filed: Option<Uuid> = sqlx::query_scalar("SELECT group_id FROM nodes WHERE id = $1")
            .bind(printer)
            .fetch_one(&pool)
            .await
            .expect("the printer survived");
        assert_eq!(filed, Some(n1), "a device that stays keeps its folder");
        let under: Option<Uuid> =
            sqlx::query_scalar("SELECT parent_id FROM node_groups WHERE id = $1")
                .bind(spares)
                .fetch_one(&pool)
                .await
                .expect("the operator's folder survived");
        assert_eq!(under, Some(n1), "a person's folder stays where it was");
        assert!(
            repo.get(other).await.expect("get").is_some(),
            "purging one org removed another"
        );

        assert!(
            !repo.purge(acme).await.expect("purge"),
            "purging an org that is already gone reported success"
        );
        assert_eq!(repo.removal(acme).await.expect("plan"), None);
    }

    // Moved out of `groups.rs` and `repo/migrate.rs` (ADR-202 Inc.5): they drive `MerakiOrgRepo`,
    // which the database layer cannot name now that it is its own crate.
    /// The marks, read back from a real tree: a Meraki organization with one network folder and
    /// an operator's folder inside it, and a NetBox site.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_folder_list_marks_what_each_integration_keeps(pool: sqlx::PgPool) {
        let groups = yagra_base::groups::GroupRepo::new(pool.clone());
        let orgs = crate::MerakiOrgRepo::new(pool.clone());
        let cred = yagra_base::pgtest::credential(&pool, "meraki", "meraki_api").await;
        let org = orgs
            .create("123", "Acme", "https://api.meraki.com", cred)
            .await
            .expect("org");
        let org_folder = org_group_id(org);
        orgs.record_networks(org, &[("N_1".to_owned(), "HQ".to_owned())], false)
            .await
            .expect("networks");

        // Before any device is filed there, the network has no folder: nothing to mark, and the
        // derived id must not invent one.
        let before = groups.list().await.expect("list");
        assert_eq!(before.len(), 1, "only the organization's folder exists yet");
        assert_eq!(
            before[0].origin,
            Some(yagra_base::groups::GroupOrigin::Meraki)
        );

        let network_folder = network_group_id(org, "N_1");
        sqlx::query(
            "INSERT INTO node_groups (id, name, group_type, parent_id) VALUES ($1, 'HQ', 'site', $2)",
        )
        .bind(network_folder)
        .bind(org_folder)
        .execute(&pool)
        .await
        .expect("network folder");
        let own = groups
            .create(
                "Spares",
                yagra_base::groups::GroupType::Generic,
                Some(org_folder),
                None,
            )
            .await
            .expect("an operator's folder inside the organization's");

        let server = yagra_base::pgtest::netbox_server(&pool, "lab").await;
        let site = yagra_base::pgtest::group(&pool, "Tokyo").await;
        sqlx::query(
            "INSERT INTO netbox_groups (server_id, object_kind, object_id, group_id) \
             VALUES ($1, 'site', 7, $2)",
        )
        .bind(server)
        .bind(site)
        .execute(&pool)
        .await
        .expect("netbox mapping");
        let plain = yagra_base::pgtest::group(&pool, "Osaka").await;

        let list = groups.list().await.expect("list");
        let origin_of = |id: Uuid| {
            list.iter()
                .find(|g| g.id == id)
                .unwrap_or_else(|| panic!("folder {id} is listed"))
                .origin
        };
        assert_eq!(
            origin_of(org_folder),
            Some(yagra_base::groups::GroupOrigin::Meraki)
        );
        assert_eq!(
            origin_of(network_folder),
            Some(yagra_base::groups::GroupOrigin::Meraki)
        );
        assert_eq!(
            origin_of(own),
            None,
            "an operator's folder, wherever it sits"
        );
        assert_eq!(
            origin_of(site),
            Some(yagra_base::groups::GroupOrigin::Netbox)
        );
        assert_eq!(origin_of(plain), None);

        // Forgetting the NetBox server leaves the folder and takes the mark.
        sqlx::query("DELETE FROM netbox_servers WHERE id = $1")
            .bind(server)
            .execute(&pool)
            .await
            .expect("forget the server");
        let after = groups.list().await.expect("list");
        let site_row = after
            .iter()
            .find(|g| g.id == site)
            .expect("the folder stays");
        assert_eq!(site_row.origin, None);
    }

    /// **Migration 0125 leaves an organization that already exists OFF and starts a new one ON**
    /// (ADR-164 Inc.4).
    ///
    /// The file does it with two statements — `ADD COLUMN … DEFAULT FALSE`, which is what fills the
    /// existing rows, then `SET DEFAULT TRUE` — and the order is the whole decision: every
    /// organization in a deployment today was imported by hand, and switching automatic import on
    /// for it would add every device somebody chose to leave out. A harness that migrates first can
    /// only ever see the second half, and no lab box holds an organization to see the first on, so
    /// this applies the history in two steps with a row created in between.
    #[sqlx::test(migrations = false)]
    #[ignore = "needs DATABASE_URL"]
    async fn migration_0125_leaves_existing_meraki_organizations_off_and_starts_new_ones_on(
        pool: sqlx::PgPool,
    ) {
        const IMPORT_SETTINGS: i64 = 125;
        // 0134 raises the cap's default for organizations added after it (ADR-164 decision 33), which
        // is its own test below; this one stops before it, so it pins what 0125 did and nothing after.
        const CAP_DEFAULT: i64 = 134;
        let embedded = yagra_base::repo::embedded_migrations();
        let (before, from): (Vec<_>, Vec<_>) = embedded
            .iter()
            .filter(|m| m.version < CAP_DEFAULT)
            .partition(|m| m.version < IMPORT_SETTINGS);
        assert!(
            from.iter().any(|m| m.version == IMPORT_SETTINGS),
            "migration 0125 is not embedded"
        );

        for m in before {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }
        let credential = yagra_base::pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let orgs = crate::MerakiOrgRepo::new(pool.clone());
        let old = orgs
            .create(
                "1",
                "Imported by hand",
                "https://api.meraki.com",
                credential,
            )
            .await
            .expect("an organization from before 0125");

        for m in from {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }
        let new = orgs
            .create(
                "2",
                "Added afterwards",
                "https://api.meraki.com",
                credential,
            )
            .await
            .expect("an organization from after 0125");

        let old = orgs.get(old).await.expect("get").expect("old");
        let new = orgs.get(new).await.expect("get").expect("new");
        assert!(
            !old.import_devices,
            "an organization imported by hand was switched to automatic import by the upgrade"
        );
        assert!(
            new.import_devices,
            "a new organization must import on its own"
        );
        // The other setting is the same for both.
        for o in [&old, &new] {
            assert!(o.file_by_prefix, "{}", o.name);
        }
    }

    /// **Migration 0135 shortens the traffic interval only for an organization added after it**
    /// (ADR-164 decision 34).
    ///
    /// It changes nothing but the column's default: an organization already added keeps
    /// the 1,800 seconds it was given — which may be one an operator chose — while one added
    /// afterwards collects its MX uplinks' traffic every 300. The history is applied in two steps
    /// with an organization created in between, for the reason the 0125 test above gives.
    #[sqlx::test(migrations = false)]
    #[ignore = "needs DATABASE_URL"]
    async fn migration_0135_shortens_the_traffic_interval_only_for_organizations_added_after_it(
        pool: sqlx::PgPool,
    ) {
        const TRAFFIC_DEFAULT: i64 = 135;
        let embedded = yagra_base::repo::embedded_migrations();
        let (before, from): (Vec<_>, Vec<_>) =
            embedded.iter().partition(|m| m.version < TRAFFIC_DEFAULT);
        assert!(
            from.iter().any(|m| m.version == TRAFFIC_DEFAULT),
            "migration 0135 is not embedded"
        );

        for m in before {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }
        let credential = yagra_base::pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let orgs = crate::MerakiOrgRepo::new(pool.clone());
        let old = orgs
            .create("1", "Added before", "https://api.meraki.com", credential)
            .await
            .expect("an organization from before 0135");

        for m in from {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }
        let new = orgs
            .create("2", "Added after", "https://api.meraki.com", credential)
            .await
            .expect("an organization from after 0135");

        let old = orgs.get(old).await.expect("get").expect("old");
        let new = orgs.get(new).await.expect("get").expect("new");
        assert_eq!(
            old.traffic_secs, 1800,
            "the upgrade changed the traffic interval of an organization already added"
        );
        assert_eq!(new.traffic_secs, 300);
    }

    /// **Migration 0126 gives availability back to an organization saved without it, and touches no
    /// other row** (ADR-164 decision 17).
    ///
    /// Since Inc.3 that tier is the only one that says whether a Meraki device is up, so such an
    /// organization's nodes could never be reported down. The API refuses the shape from here on,
    /// but a stored value never fixes itself — and no lab box holds an organization to see this on,
    /// so the history is applied in two steps with the rows written in between.
    #[sqlx::test(migrations = false)]
    #[ignore = "needs DATABASE_URL"]
    async fn migration_0126_gives_the_availability_tier_back_and_touches_no_other_row(
        pool: sqlx::PgPool,
    ) {
        const AVAILABILITY_ALWAYS_ON: i64 = 126;
        // 0130 appends the switch-port tier to every row (ADR-167), which is its own test below;
        // this one stops before it, so it pins what 0126 did and nothing after.
        const SWITCH_PORTS: i64 = 130;
        let embedded = yagra_base::repo::embedded_migrations();
        let (before, from): (Vec<_>, Vec<_>) = embedded
            .iter()
            .filter(|m| m.version < SWITCH_PORTS)
            .partition(|m| m.version < AVAILABILITY_ALWAYS_ON);
        assert!(
            from.iter().any(|m| m.version == AVAILABILITY_ALWAYS_ON),
            "migration 0126 is not embedded"
        );

        for m in before {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }
        let credential = yagra_base::pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let orgs = crate::MerakiOrgRepo::new(pool.clone());
        let mut made = Vec::new();
        for (org_id, tiers) in [
            ("1", vec!["uplink", "traffic"]),
            ("2", vec![]),
            ("3", vec!["traffic", "availability"]),
        ] {
            let id = orgs
                .create(org_id, org_id, "https://api.meraki.com", credential)
                .await
                .expect("an organization from before 0126");
            sqlx::query("UPDATE meraki_orgs SET enabled_tiers = $2 WHERE id = $1")
                .bind(id)
                .bind(&tiers)
                .execute(&pool)
                .await
                .expect("store the tiers an older release accepted");
            made.push(id);
        }

        for m in from {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }

        // Read raw: the repository's reader names columns later migrations add.
        let mut after: Vec<Vec<String>> = Vec::new();
        for id in made {
            after.push(
                sqlx::query_scalar("SELECT enabled_tiers FROM meraki_orgs WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("the row"),
            );
        }
        assert_eq!(
            after[0],
            vec!["availability", "uplink", "traffic"],
            "an organization saved without availability still has nothing that says a device is down"
        );
        assert_eq!(after[1], vec!["availability"], "the empty set");
        assert_eq!(
            after[2],
            vec!["traffic", "availability"],
            "a row that already carried the tier was rewritten"
        );
    }

    /// **Migration 0130 starts every existing organization collecting its switch ports** (ADR-167
    /// decision 12, the user's decision): the tier is appended once, whatever else the row holds, the
    /// interval takes its default, and a new organization gets both from the column defaults.
    /// Applied in two steps with the rows written in between, like 0126's test.
    #[sqlx::test(migrations = false)]
    #[ignore = "needs DATABASE_URL"]
    async fn migration_0130_adds_the_switch_port_tier_to_every_organization_once(
        pool: sqlx::PgPool,
    ) {
        const SWITCH_PORTS: i64 = 130;
        // 0131 appends the wireless tier to every row (ADR-168), which is its own test below; this
        // one stops before it, so it pins what 0130 did and nothing after.
        const WIRELESS: i64 = 131;
        let embedded = yagra_base::repo::embedded_migrations();
        let (before, from): (Vec<_>, Vec<_>) = embedded
            .iter()
            .filter(|m| m.version < WIRELESS)
            .partition(|m| m.version < SWITCH_PORTS);
        assert!(
            from.iter().any(|m| m.version == SWITCH_PORTS),
            "migration 0130 is not embedded"
        );
        for m in before {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }
        let credential = yagra_base::pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let orgs = crate::MerakiOrgRepo::new(pool.clone());
        let mut made = Vec::new();
        for (org_id, tiers) in [
            ("1", vec!["availability", "uplink", "traffic"]),
            ("2", vec!["availability"]),
            // Already carrying it (a core that had it, rolled back and forward again).
            ("3", vec!["availability", "switch_ports"]),
        ] {
            let id = orgs
                .create(org_id, org_id, "https://api.meraki.com", credential)
                .await
                .expect("an organization from before 0130");
            sqlx::query("UPDATE meraki_orgs SET enabled_tiers = $2 WHERE id = $1")
                .bind(id)
                .bind(&tiers)
                .execute(&pool)
                .await
                .expect("store the tiers");
            made.push(id);
        }
        for m in from {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }

        // Read raw: the repository's reader names columns later migrations add.
        let read = |id: uuid::Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (Vec<String>, i32)>(
                    "SELECT enabled_tiers, switch_ports_secs FROM meraki_orgs WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("the row")
            }
        };
        let mut after = Vec::new();
        for id in &made {
            after.push(read(*id).await);
        }
        assert_eq!(
            after[0].0,
            ["availability", "uplink", "traffic", "switch_ports"]
        );
        assert_eq!(after[1].0, ["availability", "switch_ports"]);
        assert_eq!(
            after[2].0,
            ["availability", "switch_ports"],
            "a row that already carried the tier got it twice"
        );
        assert!(after.iter().all(|o| o.1 == 300));

        // A new organization gets the tier and the interval from the column defaults.
        let fresh = orgs
            .create("4", "4", "https://api.meraki.com", credential)
            .await
            .expect("a new organization");
        let fresh = read(fresh).await;
        assert!(fresh.0.iter().any(|t| t == "switch_ports"));
        assert_eq!(fresh.1, 300);
    }

    /// **Migration 0131 starts every existing organization collecting its access points' readings**
    /// (ADR-168 decision 10): the tier is appended once, whatever else the row holds, the interval takes
    /// its default, and a new organization gets both from the column defaults. Applied in two steps
    /// with the rows written in between, like 0130's test.
    #[sqlx::test(migrations = false)]
    #[ignore = "needs DATABASE_URL"]
    async fn migration_0131_adds_the_wireless_tier_to_every_organization_once(pool: sqlx::PgPool) {
        const WIRELESS: i64 = 131;
        let embedded = yagra_base::repo::embedded_migrations();
        let (before, from): (Vec<_>, Vec<_>) = embedded.iter().partition(|m| m.version < WIRELESS);
        assert!(
            from.iter().any(|m| m.version == WIRELESS),
            "migration 0131 is not embedded"
        );
        for m in before {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }
        let credential = yagra_base::pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        let orgs = crate::MerakiOrgRepo::new(pool.clone());
        let mut made = Vec::new();
        for (org_id, tiers) in [
            (
                "1",
                vec!["availability", "uplink", "traffic", "switch_ports"],
            ),
            ("2", vec!["availability"]),
            // Already carrying it (a core that had it, rolled back and forward again).
            ("3", vec!["availability", "wireless"]),
        ] {
            let id = orgs
                .create(org_id, org_id, "https://api.meraki.com", credential)
                .await
                .expect("an organization from before 0131");
            sqlx::query("UPDATE meraki_orgs SET enabled_tiers = $2 WHERE id = $1")
                .bind(id)
                .bind(&tiers)
                .execute(&pool)
                .await
                .expect("store the tiers");
            made.push(id);
        }
        for m in from {
            sqlx::raw_sql(&m.sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("apply {}: {e}", m.version));
        }

        let mut after = Vec::new();
        for id in &made {
            after.push(orgs.get(*id).await.expect("get").expect("org"));
        }
        assert_eq!(
            after[0].enabled_tiers,
            [
                "availability",
                "uplink",
                "traffic",
                "switch_ports",
                "wireless"
            ]
        );
        assert_eq!(after[1].enabled_tiers, ["availability", "wireless"]);
        assert_eq!(
            after[2].enabled_tiers,
            ["availability", "wireless"],
            "a row that already carried the tier got it twice"
        );
        assert!(after.iter().all(|o| o.wireless_secs == 300));

        // A new organization gets the tier and the interval from the column defaults.
        let fresh = orgs
            .create("4", "4", "https://api.meraki.com", credential)
            .await
            .expect("a new organization");
        let fresh = orgs.get(fresh).await.expect("get").expect("org");
        assert!(fresh.enabled_tiers.iter().any(|t| t == "wireless"));
        assert_eq!(fresh.wireless_secs, 300);

        // The band is the database's too, not only the API's.
        for outside in [299, 601] {
            let refused = sqlx::query("UPDATE meraki_orgs SET wireless_secs = $2 WHERE id = $1")
                .bind(made[0])
                .bind(outside)
                .execute(&pool)
                .await;
            assert!(refused.is_err(), "{outside} s was stored");
        }
    }
}
