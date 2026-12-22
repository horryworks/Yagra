// SPDX-License-Identifier: AGPL-3.0-only
//! Yagra Census integration: pull the place tree and the IP prefixes out of Census, the Suite's
//! CMDB, and mirror them into `node_groups` as a folder tree (ADR-286 Inc.1).
//!
//! # The same two things as NetBox, and nothing else
//!
//! Census holds sites, prefixes and much more (CIs, racks, services, owners). This module reads
//! exactly what `yagra-netbox` reads — the site folders and the prefixes at each site — through the
//! same public REST API a third party would use. It writes no node and no node placement.
//!
//! Ownership is split per column exactly as `yagra-netbox`'s header lays out: the sync owns a
//! folder's name, parent, coordinates and `netbox_time_zone`; the operator owns `pool`; the sort
//! order is seeded on create only; a folder whose place vanished is **marked, never deleted**; a
//! prefix row is overwritten and swept.
//!
//! # Where this differs from NetBox, and why
//!
//! - 🚨 **A folder id is looked up before it is derived.** `census_groups` is read first; only a
//!   place with no row gets the derived UUIDv5 ([`place_group_id`]). ADR-286 Inc.2 re-links a
//!   folder NetBox made to a Census place, and that folder keeps its NetBox-derived id, so
//!   re-deriving on every run (NetBox's way) would grow a second folder beside it.
//! - **The depth is a setting** ([`FolderDepth`]). Making it shallower removes the Building / Room
//!   folders this server made — the one place a sync-made folder is deleted, because the request
//!   is a person's, not an external system's ([`CensusRepo::remove_below_depth`]). The nodes in
//!   them move up; they are not deleted, unlike a folder delete (ADR-174).
//! - **The token is optional.** Census has no inbound token yet (Census ADR-006). When one is set
//!   it goes as `Authorization: Bearer`.
//! - **No paging.** Census returns each list whole.
//! - 🚨 **Inc.1 does not run while NetBox folders exist** ([`CensusRepo::netbox_folders_present`]):
//!   without Inc.2's re-linking, the same site would get a NetBox folder and a Census folder.
//!
//! # Read-only, and outbound from core
//!
//! Nothing here issues anything but `GET` ([`tests::the_client_only_ever_issues_reads`]). The
//! sync is a leader-only low-frequency task, like NetBox's.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use yagra_base::groups::GroupType;
use yagra_base::secrets::{CredentialStore, NetboxTokenSecret, KIND_CENSUS_TOKEN};

#[cfg(test)]
mod module_source;

/// Fixed namespace for the folder ids this module derives (`extensibility.md` §6: never a seed
/// array position). Distinct from NetBox's and Meraki's, so a place id can never collide with one.
const CENSUS_GROUP_NS: Uuid = Uuid::from_u128(0x6365_6e73_7573_0000_0000_0000_0000_0001);

/// Per-request timeout. A background job on an hour cadence: the failure that matters is
/// "unreachable", not "slow".
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Floor on a deliberately short sync period.
const MIN_SYNC_INTERVAL: Duration = Duration::from_secs(60);

/// Cadence for a corrupt (non-positive) stored interval. ⚠️ Mirrors migration 0202's `DEFAULT`.
const DEFAULT_SYNC_INTERVAL_SECS: u64 = 3600;

/// How often the loop looks at the schedule.
const TICK: Duration = Duration::from_secs(30);

/// How often the loop looks for a "Sync now" request.
const REQUEST_TICK: Duration = Duration::from_secs(5);

/// The first wait after a failure; each further failure doubles it, up to the interval.
const RETRY_BASE: Duration = Duration::from_secs(60);

/// What Census's `GET /api/v1/about` names itself. A 200 from anything else is not a Census.
const CENSUS_PRODUCT: &str = "Yagra Census";

/// Sites sort after the region-like levels within one parent, buildings after sites, and so on, so
/// a folder holding both reads "areas, then places". Wide enough that no sibling count collides.
const LEVEL_ORDER_STRIDE: f64 = 10_000.0;

/// The deterministic folder id for a Census place that has no folder yet.
#[must_use]
pub fn place_group_id(server_id: Uuid, place_id: Uuid) -> Uuid {
    Uuid::new_v5(
        &CENSUS_GROUP_NS,
        format!("{server_id}:place:{place_id}").as_bytes(),
    )
}

// ---------------------------------------------------------------------------------------------
// vocabulary
// ---------------------------------------------------------------------------------------------

/// A Census place level, as Census spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Region,
    Country,
    State,
    Site,
    Building,
    Room,
}

// Strict: an unknown level from a newer Census is skipped, never guessed at.
yagra_base::stored_enum::token_enum!(Level, [
    Region => "region",
    Country => "country",
    State => "state",
    Site => "site",
    Building => "building",
    Room => "room",
]);

impl Level {
    /// The folder type a place of this level becomes (ADR-286 decision 4). Yagra has no building or
    /// room type, and none is added: they are plain folders.
    #[must_use]
    pub const fn group_type(self) -> GroupType {
        match self {
            Level::Region | Level::Country | Level::State => GroupType::Region,
            Level::Site => GroupType::Site,
            Level::Building | Level::Room => GroupType::Generic,
        }
    }

    /// Position among siblings: the region-like levels first, then sites, then buildings, rooms.
    const fn rank(self) -> u8 {
        match self {
            Level::Region => 0,
            Level::Country => 1,
            Level::State => 2,
            Level::Site => 3,
            Level::Building => 4,
            Level::Room => 5,
        }
    }
}

/// How deep the Census place tree becomes folders. Everything down to Site always does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FolderDepth {
    Site,
    Building,
    Room,
}

yagra_base::stored_enum::token_enum!(FolderDepth, [
    Site => "site",
    Building => "building",
    Room => "room",
]);

impl FolderDepth {
    /// Whether a place of `level` becomes a folder at this depth.
    #[must_use]
    pub const fn includes(self, level: Level) -> bool {
        match level {
            Level::Region | Level::Country | Level::State | Level::Site => true,
            Level::Building => !matches!(self, FolderDepth::Site),
            Level::Room => matches!(self, FolderDepth::Room),
        }
    }

    /// The levels this depth leaves out, deepest first — the order their folders must be removed
    /// in, so a room's nodes have reached its building before the building goes.
    #[must_use]
    pub fn excluded_deepest_first(self) -> Vec<Level> {
        [Level::Room, Level::Building]
            .into_iter()
            .filter(|l| !self.includes(*l))
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// what Census sends
// ---------------------------------------------------------------------------------------------

/// One row of `GET /api/v1/places`. Only the fields a folder needs; serde ignores the rest.
#[derive(Debug, Clone, Deserialize)]
pub struct CensusPlace {
    pub id: Uuid,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    pub level: String,
    pub name: String,
    /// A site's code, unique among sites (Census ADR-014). Absent for other levels.
    #[serde(default)]
    pub site_code: Option<String>,
    /// `planned` / `active` / `retired` (Census ADR-019). Absent from a Census before IPAM, which
    /// is read as active — every place was in use then.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub time_zone: Option<String>,
    #[serde(default)]
    pub latitude: Option<f64>,
    #[serde(default)]
    pub longitude: Option<f64>,
}

impl CensusPlace {
    /// The level, or `None` for one this binary does not know.
    #[must_use]
    pub fn level(&self) -> Option<Level> {
        Level::from_token(&self.level)
    }

    /// Whether the place is in use. Only a site's status decides anything (decision 5).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.status.as_deref().is_none_or(|s| s == "active")
    }

    /// The folder name: the site code and a space before a site's name when asked for and present.
    #[must_use]
    pub fn folder_name(&self, site_code_prefix: bool) -> String {
        match self
            .site_code
            .as_deref()
            .map(str::trim)
            .filter(|c| site_code_prefix && !c.is_empty())
        {
            Some(code) => format!("{code} {}", self.name),
            None => self.name.clone(),
        }
    }
}

/// One row of `GET /api/v1/prefixes`.
#[derive(Debug, Clone, Deserialize)]
pub struct CensusPrefix {
    pub cidr: String,
    #[serde(default)]
    pub site_id: Option<Uuid>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

impl CensusPrefix {
    /// Only an `active` prefix is a sweep target (decision 7): a `container` is an aggregate that
    /// would swallow the sweep and the gap check, and `reserved` / `deprecated` are not in use.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.status.as_deref() == Some("active")
    }
}

#[derive(Debug, Deserialize)]
struct AboutDoc {
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// the HTTP client
// ---------------------------------------------------------------------------------------------

/// What a connection test found. Three answers, because "nothing there", "a Census that wants a
/// token" and "in" send the operator to three different fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    /// `GET /api/v1/about` answered as Yagra Census.
    pub reachable: bool,
    /// …and the place list let us in.
    pub authenticated: bool,
    /// Census's own version, when it said.
    pub version: Option<String>,
}

/// A read-only client for one Census.
pub struct CensusClient {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

impl CensusClient {
    /// Build a client. The base URL goes through NetBox's validator — one SSRF rule for every
    /// operator-entered integration URL (`extensibility.md` §3). It cuts a pasted `/api/...` off.
    /// `ca_pem` is trusted by this client only; verification is never disabled.
    pub fn new(base_url: &str, token: Option<&str>, ca_pem: Option<&str>) -> anyhow::Result<Self> {
        let base = yagra_netbox::validate_base_url(base_url)
            .map_err(|e| anyhow::anyhow!("census base_url refused: {}", e.message()))?;
        // No redirects: a 302 is how an allowed URL becomes a request somewhere else.
        let mut builder =
            yagra_base::http::builder(REQUEST_TIMEOUT, yagra_base::http::Redirects::None);
        if let Some(pem) = ca_pem {
            let cert = reqwest::Certificate::from_pem(pem.as_bytes())
                .map_err(|_| anyhow::anyhow!("ca_cert_pem is not a valid PEM certificate"))?;
            builder = builder.add_root_certificate(cert);
        }
        Ok(Self {
            http: builder.build()?,
            base,
            token: token
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
        })
    }

    /// `GET {base}{path}`, with the token when there is one. The only request builder here.
    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        let req = self
            .http
            .get(format!("{}{}", self.base, path))
            .header(reqwest::header::ACCEPT, "application/json");
        match &self.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        }
    }

    /// Connection test: is it a Census, and does the place list let us in?
    pub async fn probe(&self) -> anyhow::Result<ProbeResult> {
        let about = self.get("/api/v1/about").send().await?;
        let about: Option<AboutDoc> = if about.status().is_success() {
            about.json().await.ok()
        } else {
            None
        };
        let Some(about) = about.filter(|a| a.product.as_deref() == Some(CENSUS_PRODUCT)) else {
            return Ok(ProbeResult {
                reachable: false,
                authenticated: false,
                version: None,
            });
        };
        let places = self.get("/api/v1/places").send().await?;
        let authenticated = !matches!(
            places.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        );
        if authenticated {
            places.error_for_status()?;
        }
        Ok(ProbeResult {
            reachable: true,
            authenticated,
            version: about.version,
        })
    }

    /// Every place.
    pub async fn places(&self) -> anyhow::Result<Vec<CensusPlace>> {
        Ok(self
            .get("/api/v1/places")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// Every active prefix. The filter is asked of Census and checked again by [`apply`].
    pub async fn prefixes(&self) -> anyhow::Result<Vec<CensusPrefix>> {
        Ok(self
            .get("/api/v1/prefixes?status=active")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}

// ---------------------------------------------------------------------------------------------
// persistence
// ---------------------------------------------------------------------------------------------

/// A stored `folder_depth` as this binary reads it; [`CensusServer::depth`] says why Site.
fn depth_of(stored: &str) -> FolderDepth {
    FolderDepth::from_token(stored).unwrap_or(FolderDepth::Site)
}

/// A configured Census.
#[derive(Debug, Clone)]
pub struct CensusServer {
    pub id: Uuid,
    pub name: String,
    pub base_url: String,
    /// `None`: no token (Census has none to give yet).
    pub credential_id: Option<Uuid>,
    pub ca_cert_pem: Option<String>,
    pub enabled: bool,
    pub sync_interval_secs: i32,
    /// As stored; read through [`Self::depth`].
    pub folder_depth: String,
    pub site_code_prefix: bool,
    pub last_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_sync_ok: Option<bool>,
    pub last_sync_error: Option<String>,
    pub sync_requested_at: Option<chrono::DateTime<chrono::Utc>>,
    pub sync_started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_sync_sites: Option<i32>,
}

impl CensusServer {
    const COLUMNS: &'static str = "id, name, base_url, credential_id, ca_cert_pem, enabled, \
                                   sync_interval_secs, folder_depth, site_code_prefix, \
                                   last_sync_at, last_sync_ok, last_sync_error, \
                                   sync_requested_at, sync_started_at, last_sync_sites";

    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            base_url: row.try_get("base_url")?,
            credential_id: row.try_get("credential_id")?,
            ca_cert_pem: row.try_get("ca_cert_pem")?,
            enabled: row.try_get("enabled")?,
            sync_interval_secs: row.try_get("sync_interval_secs")?,
            folder_depth: row.try_get("folder_depth")?,
            site_code_prefix: row.try_get("site_code_prefix")?,
            last_sync_at: row.try_get("last_sync_at")?,
            last_sync_ok: row.try_get("last_sync_ok")?,
            last_sync_error: row.try_get("last_sync_error")?,
            sync_requested_at: row.try_get("sync_requested_at")?,
            sync_started_at: row.try_get("sync_started_at")?,
            last_sync_sites: row.try_get("last_sync_sites")?,
        })
    }

    /// How often this server should sync: a corrupt value is the default, a small one the floor.
    #[must_use]
    pub fn interval(&self) -> Duration {
        let secs = match u64::try_from(self.sync_interval_secs) {
            Ok(0) | Err(_) => DEFAULT_SYNC_INTERVAL_SECS,
            Ok(n) => n,
        };
        Duration::from_secs(secs).max(MIN_SYNC_INTERVAL)
    }

    /// The depth, or Site for a value this binary cannot read (the column's CHECK makes that a
    /// newer core's word): the shallowest reading never makes a folder nobody asked for.
    #[must_use]
    pub fn depth(&self) -> FolderDepth {
        depth_of(&self.folder_depth)
    }
}

/// What a create or an edit sets.
pub struct ServerSettings<'a> {
    pub name: &'a str,
    pub base_url: &'a str,
    pub credential_id: Option<Uuid>,
    /// Three-state on an update: outer `None` keeps the stored CA, `Some(None)` clears it.
    pub ca_cert_pem: Option<Option<&'a str>>,
    pub enabled: bool,
    pub sync_interval_secs: i32,
    pub folder_depth: FolderDepth,
    pub site_code_prefix: bool,
}

/// What one sync did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Places written as folders, per kind of folder.
    pub areas: usize,
    pub sites: usize,
    pub below_site: usize,
    /// Sites not `active`, and so no folder (decision 5).
    pub sites_inactive: usize,
    /// Places skipped: an unknown level, or under a site that is not a folder.
    pub places_skipped: usize,
    /// Folders not refreshed by this run — gone from Census. Counted, never deleted.
    pub missing: usize,
    pub folders_changed: usize,
    /// Prefix rows written against a folder.
    pub prefixes: usize,
    /// Prefixes that reached no folder: no site, a site this run did not see, a refused value.
    pub prefixes_skipped: usize,
    /// Prefixes of a site that is not active — a choice, not a problem.
    pub prefixes_inactive_site: usize,
    /// The run's start, stamped on every row it refreshes (see `yagra-netbox`'s `SyncReport`).
    pub started_at: chrono::DateTime<chrono::Utc>,
}

/// What making the tree shallower would remove, or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepthRemoval {
    /// Folders this server made at the levels the new depth leaves out.
    pub folders: u64,
    /// Nodes filed in them, which move up to the nearest folder that stays.
    pub nodes: u64,
}

/// Why a run did not happen, when it was not a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skipped {
    /// NetBox folders exist; Inc.1 has no re-linking, so running would duplicate sites.
    NetboxFoldersPresent,
}

/// `census_servers` + `census_groups`, and the folder and prefix writes a sync performs.
pub struct CensusRepo {
    pool: PgPool,
}

impl CensusRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Every configured server, oldest first.
    pub async fn list(&self) -> anyhow::Result<Vec<CensusServer>> {
        let sql = format!(
            "SELECT {} FROM census_servers ORDER BY created_at",
            CensusServer::COLUMNS
        );
        let rows = sqlx::query(&sql).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(CensusServer::from_row)
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// One server by id.
    pub async fn get(&self, id: Uuid) -> anyhow::Result<Option<CensusServer>> {
        let sql = format!(
            "SELECT {} FROM census_servers WHERE id = $1",
            CensusServer::COLUMNS
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref()
            .map(CensusServer::from_row)
            .transpose()
            .map_err(Into::into)
    }

    /// Register a server. The caller has validated the URL and the CA.
    pub async fn create(&self, s: &ServerSettings<'_>) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO census_servers \
             (id, name, base_url, credential_id, ca_cert_pem, enabled, sync_interval_secs, \
              folder_depth, site_code_prefix) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(s.name)
        .bind(s.base_url)
        .bind(s.credential_id)
        .bind(s.ca_cert_pem.flatten())
        .bind(s.enabled)
        .bind(s.sync_interval_secs)
        .bind(s.folder_depth.as_str())
        .bind(s.site_code_prefix)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Update a server's settings, and — when the depth got shallower — remove the folders below
    /// it in the same transaction, so a saved depth and the tree never disagree.
    ///
    /// Pausing drops a pending "Sync now" (ADR-178 decision 5, NetBox's rule).
    pub async fn update(
        &self,
        id: Uuid,
        s: &ServerSettings<'_>,
    ) -> anyhow::Result<Option<DepthRemoval>> {
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query(
            "UPDATE census_servers SET name = $2, base_url = $3, credential_id = $4, \
                    ca_cert_pem = CASE WHEN $5 THEN $6 ELSE ca_cert_pem END, \
                    enabled = $7, sync_interval_secs = $8, folder_depth = $9, \
                    site_code_prefix = $10, \
                    sync_requested_at = CASE WHEN $7 THEN sync_requested_at ELSE NULL END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(s.name)
        .bind(s.base_url)
        .bind(s.credential_id)
        .bind(s.ca_cert_pem.is_some())
        .bind(s.ca_cert_pem.flatten())
        .bind(s.enabled)
        .bind(s.sync_interval_secs)
        .bind(s.folder_depth.as_str())
        .bind(s.site_code_prefix)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(None);
        }
        let removed = remove_below_depth(&mut tx, id, s.folder_depth).await?;
        tx.commit().await?;
        if removed.folders > 0 {
            yagra_base::config_gen::bump();
        }
        Ok(Some(removed))
    }

    /// What [`Self::update`] would remove if this server's depth became `depth` — the numbers the
    /// confirmation says before the save (ADR-286 decision 4).
    pub async fn preview_depth(
        &self,
        id: Uuid,
        depth: FolderDepth,
    ) -> anyhow::Result<DepthRemoval> {
        let levels: Vec<&str> = depth
            .excluded_deepest_first()
            .iter()
            .map(|l| l.as_str())
            .collect();
        let row = sqlx::query(
            "SELECT count(*) AS folders, \
                    (SELECT count(*) FROM nodes n WHERE n.group_id IN \
                       (SELECT group_id FROM census_groups \
                        WHERE server_id = $1 AND level = ANY($2))) AS nodes \
             FROM census_groups WHERE server_id = $1 AND level = ANY($2)",
        )
        .bind(id)
        .bind(&levels)
        .fetch_one(&self.pool)
        .await?;
        Ok(DepthRemoval {
            folders: u64::try_from(row.try_get::<i64, _>("folders")?).unwrap_or(0),
            nodes: u64::try_from(row.try_get::<i64, _>("nodes")?).unwrap_or(0),
        })
    }

    /// Forget a server. `census_groups` cascades and **the folders stay**, now hand-maintained
    /// (ADR-100 decision 5 applied to the server). Its prefix rows go with it (CASCADE).
    pub async fn delete(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM census_servers WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Whether any NetBox-made folder exists. While one does, Inc.1 does not sync (module header).
    pub async fn netbox_folders_present(&self) -> anyhow::Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM netbox_groups)")
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// When a run starts: the database's clock, never earlier than a microsecond past any stamp
    /// this server already holds (`yagra-netbox`'s `run_start`, for the same measured reason).
    async fn run_start(&self, server_id: Uuid) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
        Ok(sqlx::query_scalar(
            "SELECT greatest(now(), \
               (SELECT max(last_seen_at) FROM census_groups WHERE server_id = $1) \
                 + interval '1 microsecond', \
               (SELECT max(last_seen_at) FROM node_group_prefixes WHERE census_server_id = $1) \
                 + interval '1 microsecond', \
               (SELECT last_sync_at FROM census_servers WHERE id = $1) \
                 + interval '1 microsecond')",
        )
        .bind(server_id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Record a **successful** run. There is no way to record a failure through here, so
    /// `last_sync_at` advances only on success by the signature.
    pub async fn record_success(&self, id: Uuid, report: &SyncReport) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE census_servers SET last_sync_at = $2, last_sync_ok = TRUE, \
                    last_sync_error = NULL, last_sync_sites = $3 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(report.started_at)
        .bind(i32::try_from(report.sites).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record a **failed** run: the reason only; `last_sync_at` is untouched.
    pub async fn record_failure(&self, id: Uuid, error: &str) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE census_servers SET last_sync_ok = FALSE, last_sync_error = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ask for a run now. A second press keeps the first time; a press during a run is stamped
    /// after that run's start (ADR-178 decision 8).
    pub async fn request_sync(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE census_servers SET sync_requested_at = COALESCE(sync_requested_at, \
               greatest(now(), sync_started_at + interval '1 microsecond')) \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn start_sync(&self, id: Uuid) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
        Ok(sqlx::query_scalar(
            "UPDATE census_servers SET sync_started_at = now() WHERE id = $1 \
             RETURNING sync_started_at",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// End a run: clear the in-flight mark, and the request only if it predates the run.
    async fn finish_sync(
        &self,
        id: Uuid,
        started: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE census_servers SET sync_started_at = NULL, \
                    sync_requested_at = CASE WHEN sync_requested_at <= $2 THEN NULL \
                                             ELSE sync_requested_at END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(started)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drop a pending request without running it — for a run [`Skipped`] on purpose, so the page
    /// stops reading "requested" for something that will not happen.
    async fn drop_request(&self, id: Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE census_servers SET sync_requested_at = NULL WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Forget every in-flight mark when the leader's loop starts: they belong to a dead core.
    pub async fn clear_started(&self) -> anyhow::Result<u64> {
        let res = sqlx::query(
            "UPDATE census_servers SET sync_started_at = NULL WHERE sync_started_at IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// The folder each place this server already maps has.
    async fn known_folders(&self, server_id: Uuid) -> anyhow::Result<HashMap<Uuid, Uuid>> {
        let rows = sqlx::query("SELECT place_id, group_id FROM census_groups WHERE server_id = $1")
            .bind(server_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| Ok((r.try_get("place_id")?, r.try_get("group_id")?)))
            .collect()
    }

    /// Upsert one place's folder and its mapping row. The `DO UPDATE SET` names only the columns
    /// the sync owns — never `pool`, never `sort_order` (seeded on insert only, ADR-162). Returns
    /// whether the folder was created or changed, bumping the config generation at once when it
    /// was (ADR-178 decision 7), or `None` when the stored depth no longer includes this level.
    ///
    /// 🚨 **The depth is read here, under a lock, and not taken from the run's options.** Those were
    /// read when the run started; a shallower depth saved since has removed the folders below it,
    /// and writing them again would leave folders no later run removes. [`Self::update`] takes the
    /// same row first, so either the save waits for this folder and then removes it, or this waits
    /// for the save and then skips.
    #[allow(clippy::too_many_arguments)] // One shape, used once.
    async fn upsert_folder(
        &self,
        server_id: Uuid,
        place: &CensusPlace,
        level: Level,
        group_id: Uuid,
        name: &str,
        parent: Option<Uuid>,
        order: f64,
        seen_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Option<bool>> {
        let (latitude, longitude) = match (place.latitude, place.longitude) {
            (Some(a), Some(b)) => (Some(a), Some(b)),
            _ => (None, None),
        };
        let time_zone = place
            .time_zone
            .as_deref()
            .map(str::trim)
            .filter(|z| !z.is_empty());
        let mut tx = self.pool.begin().await?;
        let stored: String =
            sqlx::query_scalar("SELECT folder_depth FROM census_servers WHERE id = $1 FOR SHARE")
                .bind(server_id)
                .fetch_one(&mut *tx)
                .await?;
        if !depth_of(&stored).includes(level) {
            return Ok(None);
        }
        let written = sqlx::query(
            "INSERT INTO node_groups \
               (id, name, group_type, parent_id, sort_order, latitude, longitude, \
                netbox_time_zone) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (id) DO UPDATE SET \
               name = EXCLUDED.name, \
               group_type = EXCLUDED.group_type, \
               parent_id = EXCLUDED.parent_id, \
               latitude = EXCLUDED.latitude, \
               longitude = EXCLUDED.longitude, \
               netbox_time_zone = EXCLUDED.netbox_time_zone \
             WHERE (node_groups.name, node_groups.group_type, node_groups.parent_id, \
                    node_groups.latitude, node_groups.longitude, node_groups.netbox_time_zone) \
                   IS DISTINCT FROM \
                   (EXCLUDED.name, EXCLUDED.group_type, EXCLUDED.parent_id, \
                    EXCLUDED.latitude, EXCLUDED.longitude, EXCLUDED.netbox_time_zone)",
        )
        .bind(group_id)
        .bind(name)
        .bind(level.group_type().key())
        .bind(parent)
        .bind(order)
        .bind(latitude)
        .bind(longitude)
        .bind(time_zone)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        sqlx::query(
            "INSERT INTO census_groups (server_id, place_id, level, group_id, last_seen_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (server_id, place_id) DO UPDATE SET \
               level = EXCLUDED.level, last_seen_at = EXCLUDED.last_seen_at",
        )
        .bind(server_id)
        .bind(place.id)
        .bind(level.as_str())
        .bind(group_id)
        .bind(seen_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if written {
            yagra_base::config_gen::bump();
        }
        Ok(Some(written))
    }

    /// Upsert one prefix row this server owns. One statement, no transaction, not `?`-ed by the
    /// caller: one value PostgreSQL refuses costs that prefix only. A hand-made row and a NetBox
    /// row with the same CIDR are left exactly as they are (the `WHERE`, ADR-178 decision 1).
    async fn upsert_prefix(
        &self,
        server_id: Uuid,
        group_id: Uuid,
        prefix: &str,
        description: &str,
        seen_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO node_group_prefixes \
               (group_id, prefix, description, census_server_id, last_seen_at) \
             VALUES ($1, network($2::inet)::cidr, $3, $4, $5) \
             ON CONFLICT (group_id, prefix) DO UPDATE SET \
               description = EXCLUDED.description, \
               census_server_id = EXCLUDED.census_server_id, \
               last_seen_at = EXCLUDED.last_seen_at \
             WHERE node_group_prefixes.census_server_id IS NOT NULL",
        )
        .bind(group_id)
        .bind(prefix)
        .bind(description)
        .bind(server_id)
        .bind(seen_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drop this server's prefixes the run starting at `started` did not refresh.
    async fn delete_stale_prefixes(
        &self,
        server_id: Uuid,
        started: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<u64> {
        let r = sqlx::query(
            "DELETE FROM node_group_prefixes WHERE census_server_id = $1 AND last_seen_at < $2",
        )
        .bind(server_id)
        .bind(started)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    /// How many of this server's folders the last successful run did not see.
    pub async fn count_missing(&self, server_id: Uuid) -> anyhow::Result<usize> {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM census_groups g \
             JOIN census_servers s ON s.id = g.server_id \
             WHERE g.server_id = $1 AND s.last_sync_at IS NOT NULL \
               AND g.last_seen_at < s.last_sync_at",
        )
        .bind(server_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

/// Remove the folders this server made at the levels `depth` leaves out, deepest first, moving
/// what is in each — its nodes and any folder a person made inside it — up to its parent first.
///
/// 🚨 **Not `GroupRepo::delete`.** That deletes the nodes too (ADR-174), and decision 4 promised
/// the nodes move up. A folder a person made under a building is kept and moves up with them.
async fn remove_below_depth(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    server_id: Uuid,
    depth: FolderDepth,
) -> anyhow::Result<DepthRemoval> {
    let mut out = DepthRemoval::default();
    // By id: with two levels leaving, a room's node moves to the building and then to the site, and
    // it is still one node - the number the preview gave.
    let mut moved: HashSet<Uuid> = HashSet::new();
    for level in depth.excluded_deepest_first() {
        let folders: Vec<Uuid> = sqlx::query_scalar(
            "SELECT group_id FROM census_groups WHERE server_id = $1 AND level = $2",
        )
        .bind(server_id)
        .bind(level.as_str())
        .fetch_all(&mut **tx)
        .await?;
        for folder in folders {
            // Read now, not with the list: a person can have dragged one of these folders into
            // another of the same level, and removing that one has just moved this one up.
            let Some(parent) = sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT parent_id FROM node_groups WHERE id = $1",
            )
            .bind(folder)
            .fetch_optional(&mut **tx)
            .await?
            else {
                continue;
            };
            moved.extend(
                sqlx::query_scalar::<_, Uuid>(
                    "UPDATE nodes SET group_id = $2 WHERE group_id = $1 RETURNING id",
                )
                .bind(folder)
                .bind(parent)
                .fetch_all(&mut **tx)
                .await?,
            );
            sqlx::query("UPDATE node_groups SET parent_id = $2 WHERE parent_id = $1")
                .bind(folder)
                .bind(parent)
                .execute(&mut **tx)
                .await?;
            out.folders += sqlx::query("DELETE FROM node_groups WHERE id = $1")
                .bind(folder)
                .execute(&mut **tx)
                .await?
                .rows_affected();
        }
    }
    out.nodes = moved.len() as u64;
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// the sync
// ---------------------------------------------------------------------------------------------

/// Resolve a server's sealed token. `Ok(None)` when the server has none; `Err` when it names one
/// that cannot be opened — a run must not quietly go out without the token it was given.
pub async fn resolve_census_token(
    creds: &CredentialStore,
    credential_id: Option<Uuid>,
) -> anyhow::Result<Option<String>> {
    let Some(id) = credential_id else {
        return Ok(None);
    };
    match creds.open(id).await {
        Ok(Some((kind, secret))) if kind == KIND_CENSUS_TOKEN => NetboxTokenSecret::parse(&secret)
            .map(|s| Some(s.token))
            .map_err(|_| anyhow::anyhow!("the Yagra Census token credential is unreadable")),
        Ok(Some(_)) => anyhow::bail!("the Yagra Census credential is not a census_token"),
        Ok(None) => anyhow::bail!("the Yagra Census token credential is gone"),
        Err(e) => {
            tracing::warn!(error = %e, "failed to open census credential");
            anyhow::bail!("the Yagra Census token credential could not be opened")
        }
    }
}

/// What a sync is told about the server it runs for.
#[derive(Debug, Clone, Copy)]
pub struct ApplyOptions {
    pub depth: FolderDepth,
    pub site_code_prefix: bool,
}

/// Decide which places become folders, parents first. Pure, so the interesting rules are tested
/// without a database.
///
/// A place is kept when its level is within the depth, it is not a site that is out of use, and
/// its parent is kept. A region-like place or a site whose parent is not a folder lands at the
/// root rather than vanish (NetBox's rule); a building or room whose site is not a folder is
/// dropped, because it would otherwise surface at the top of the tree.
#[must_use]
pub fn plan(places: &[CensusPlace], depth: FolderDepth) -> Plan<'_> {
    let mut kept: HashMap<Uuid, Level> = HashMap::new();
    let mut out = Plan::default();
    // Shallowest level first, so a parent is decided before its children.
    let mut order: Vec<(&CensusPlace, Level)> = Vec::new();
    for p in places {
        match p.level() {
            Some(l) => order.push((p, l)),
            None => {
                tracing::debug!(place = %p.id, level = %p.level, "census place level unknown; skipped");
                out.skipped += 1;
            }
        }
    }
    order.sort_by_key(|(p, l)| (l.rank(), p.id));
    for (p, level) in order {
        if !depth.includes(level) {
            continue;
        }
        if level == Level::Site && !p.is_active() {
            out.sites_inactive += 1;
            out.inactive_sites.insert(p.id);
            continue;
        }
        let parent = match p.parent_id {
            None => None,
            Some(pid) if kept.contains_key(&pid) => Some(pid),
            // A building or room whose site is not a folder (retired, or not returned).
            Some(_) if level > Level::Site => {
                out.skipped += 1;
                continue;
            }
            // A region-like place or a site whose parent is not a folder lands at the root.
            Some(_) => None,
        };
        out.items.push(PlanItem {
            place: p,
            level,
            parent,
        });
        kept.insert(p.id, level);
    }
    out
}

/// One place that becomes a folder.
#[derive(Debug, Clone, Copy)]
pub struct PlanItem<'a> {
    pub place: &'a CensusPlace,
    pub level: Level,
    /// The parent place, when it is a folder too.
    pub parent: Option<Uuid>,
}

/// [`plan`]'s answer.
#[derive(Debug, Default)]
pub struct Plan<'a> {
    /// Parents before children.
    pub items: Vec<PlanItem<'a>>,
    pub sites_inactive: usize,
    pub inactive_sites: HashSet<Uuid>,
    pub skipped: usize,
}

/// Write a fetched place list and prefix list into the folder tree. Idempotent.
pub async fn apply(
    repo: &CensusRepo,
    server_id: Uuid,
    opts: ApplyOptions,
    places: &[CensusPlace],
    prefixes: &[CensusPrefix],
) -> anyhow::Result<SyncReport> {
    // 🚨 Before the first write (see `SyncReport::started_at`).
    let started_at = repo.run_start(server_id).await?;
    let plan = plan(places, opts.depth);
    let known = repo.known_folders(server_id).await?;
    // The folder of each kept place: the one it already has, else the derived id.
    let folder_of: HashMap<Uuid, Uuid> = plan
        .items
        .iter()
        .map(|i| {
            let id = known
                .get(&i.place.id)
                .copied()
                .unwrap_or_else(|| place_group_id(server_id, i.place.id));
            (i.place.id, id)
        })
        .collect();

    // Siblings ordered by (level, displayed name) within one parent.
    let mut siblings: BTreeMap<Option<Uuid>, Vec<(u8, String, Uuid)>> = BTreeMap::new();
    let names: HashMap<Uuid, String> = plan
        .items
        .iter()
        .map(|i| (i.place.id, i.place.folder_name(opts.site_code_prefix)))
        .collect();
    for i in &plan.items {
        siblings.entry(i.parent).or_default().push((
            i.level.rank(),
            names[&i.place.id].clone(),
            i.place.id,
        ));
    }
    for v in siblings.values_mut() {
        v.sort();
    }

    let mut report = SyncReport {
        areas: 0,
        sites: 0,
        below_site: 0,
        sites_inactive: plan.sites_inactive,
        places_skipped: plan.skipped,
        missing: 0,
        folders_changed: 0,
        prefixes: 0,
        prefixes_skipped: 0,
        prefixes_inactive_site: 0,
        started_at,
    };
    for i in &plan.items {
        let position = siblings
            .get(&i.parent)
            .and_then(|v| v.iter().position(|(_, _, id)| *id == i.place.id))
            .map_or(0.0, |p| p as f64);
        let order = f64::from(i.level.rank()) * LEVEL_ORDER_STRIDE + position;
        let Some(changed) = repo
            .upsert_folder(
                server_id,
                i.place,
                i.level,
                folder_of[&i.place.id],
                &names[&i.place.id],
                i.parent.map(|p| folder_of[&p]),
                order,
                started_at,
            )
            .await?
        else {
            continue;
        };
        if changed {
            report.folders_changed += 1;
        }
        match i.level {
            Level::Region | Level::Country | Level::State => report.areas += 1,
            Level::Site => report.sites += 1,
            Level::Building | Level::Room => report.below_site += 1,
        }
    }

    // Prefixes last, once every folder they attach to exists.
    let site_folders: HashMap<Uuid, Uuid> = plan
        .items
        .iter()
        .filter(|i| i.level == Level::Site)
        .map(|i| (i.place.id, folder_of[&i.place.id]))
        .collect();
    for p in prefixes.iter().filter(|p| p.is_active()) {
        let Some(site) = p.site_id else {
            tracing::debug!(prefix = %p.cidr, "census prefix has no site; not attached");
            report.prefixes_skipped += 1;
            continue;
        };
        if plan.inactive_sites.contains(&site) {
            report.prefixes_inactive_site += 1;
            continue;
        }
        let Some(&group) = site_folders.get(&site) else {
            tracing::warn!(prefix = %p.cidr, site = %site, "census prefix names a site this sync did not see; skipped");
            report.prefixes_skipped += 1;
            continue;
        };
        match repo
            .upsert_prefix(
                server_id,
                group,
                &p.cidr,
                p.description.as_deref().unwrap_or(""),
                started_at,
            )
            .await
        {
            Ok(()) => report.prefixes += 1,
            Err(e) => {
                tracing::warn!(error = %e, prefix = %p.cidr, "census prefix refused by the store");
                report.prefixes_skipped += 1;
            }
        }
    }
    let dropped = repo.delete_stale_prefixes(server_id, started_at).await?;
    if dropped > 0 {
        tracing::info!(server_id = %server_id, dropped, "census prefixes no longer in census");
    }
    Ok(report)
}

/// Sync one server end to end, recording how it ended. `Ok(Err(Skipped))` when it was not run on
/// purpose — not a failure, so nothing is recorded on the row.
pub async fn sync_server(
    repo: &CensusRepo,
    creds: &CredentialStore,
    server: &CensusServer,
) -> anyhow::Result<Result<SyncReport, Skipped>> {
    if repo.netbox_folders_present().await? {
        if server.sync_requested_at.is_some() {
            repo.drop_request(server.id).await?;
        }
        return Ok(Err(Skipped::NetboxFoldersPresent));
    }
    let started = repo.start_sync(server.id).await?;
    let result = sync_server_marked(repo, creds, server).await;
    if let Err(e) = repo.finish_sync(server.id, started).await {
        tracing::warn!(server = %server.id, error = %e, "census: could not clear the sync marks");
    }
    result.map(Ok)
}

async fn sync_server_marked(
    repo: &CensusRepo,
    creds: &CredentialStore,
    server: &CensusServer,
) -> anyhow::Result<SyncReport> {
    let outcome = async {
        let token = resolve_census_token(creds, server.credential_id).await?;
        let client = CensusClient::new(
            &server.base_url,
            token.as_deref(),
            server.ca_cert_pem.as_deref(),
        )?;
        let probe = client.probe().await?;
        if !probe.reachable {
            anyhow::bail!("the address did not answer as Yagra Census");
        }
        if !probe.authenticated {
            anyhow::bail!("Yagra Census refused the request; it needs an API token");
        }
        let places = client.places().await?;
        let prefixes = client.prefixes().await?;
        apply(
            repo,
            server.id,
            ApplyOptions {
                depth: server.depth(),
                site_code_prefix: server.site_code_prefix,
            },
            &places,
            &prefixes,
        )
        .await
    }
    .await;
    match outcome {
        Ok(mut report) => {
            repo.record_success(server.id, &report).await?;
            report.missing = repo.count_missing(server.id).await?;
            tracing::info!(
                server = %server.id,
                areas = report.areas,
                sites = report.sites,
                below_site = report.below_site,
                inactive = report.sites_inactive,
                places_skipped = report.places_skipped,
                missing = report.missing,
                prefixes = report.prefixes,
                prefixes_skipped = report.prefixes_skipped,
                prefixes_inactive_site = report.prefixes_inactive_site,
                folders_changed = report.folders_changed,
                "census sync completed"
            );
            Ok(report)
        }
        Err(e) => {
            // `{e}`, never `{e:?}`.
            let msg = e.to_string();
            repo.record_failure(server.id, &msg).await?;
            tracing::warn!(server = %server.id, error = %msg, "census sync failed");
            Err(e)
        }
    }
}

/// The leader-only periodic sync, which also runs "Sync now". ⚠️ Spawned from `LeaderTasks`,
/// never from `run_live` (ADR-090). A failed run waits a backoff before it is tried again.
pub async fn run_sync_loop(repo: Arc<CensusRepo>, creds: Arc<CredentialStore>) {
    match repo.clear_started().await {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            servers = n,
            "census: cleared marks of runs a previous core left"
        ),
        Err(e) => tracing::warn!(error = %e, "census: could not clear stale sync marks"),
    }
    let mut tick = tokio::time::interval(REQUEST_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_schedule: Option<tokio::time::Instant> = None;
    let mut failures: HashMap<Uuid, (u32, tokio::time::Instant)> = HashMap::new();
    loop {
        tick.tick().await;
        let schedule = last_schedule.is_none_or(|t| t.elapsed() >= TICK);
        if schedule {
            last_schedule = Some(tokio::time::Instant::now());
        }
        let servers = match repo.list().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "census: could not list servers");
                continue;
            }
        };
        failures.retain(|id, _| servers.iter().any(|s| s.id == *id));
        let now = chrono::Utc::now();
        for server in &servers {
            let failed = failures.get(&server.id).map(|(n, at)| (*n, at.elapsed()));
            if !should_sync(server, now, schedule, failed) {
                continue;
            }
            match sync_server(&repo, &creds, server).await {
                Ok(_) => {
                    failures.remove(&server.id);
                }
                Err(_) => {
                    let f = failures
                        .entry(server.id)
                        .or_insert((0, tokio::time::Instant::now()));
                    f.0 = f.0.saturating_add(1);
                    f.1 = tokio::time::Instant::now();
                }
            }
        }
    }
}

/// `min(interval, RETRY_BASE × 2^(failures − 1))`; zero failures is no wait.
fn retry_backoff(failures: u32, interval: Duration) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let factor = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
    RETRY_BASE.saturating_mul(factor).min(interval)
}

/// Whether the loop runs `server` now: never when paused; at once when asked; otherwise when the
/// schedule is looked at, the interval has passed, and any backoff has too.
fn should_sync(
    server: &CensusServer,
    now: chrono::DateTime<chrono::Utc>,
    schedule: bool,
    failed: Option<(u32, Duration)>,
) -> bool {
    if !server.enabled {
        return false;
    }
    if server.sync_requested_at.is_some() {
        return true;
    }
    if let Some((count, since)) = failed {
        if since < retry_backoff(count, server.interval()) {
            return false;
        }
    }
    schedule
        && server.last_sync_at.is_none_or(|last| {
            now.signed_duration_since(last).to_std().unwrap_or_default() >= server.interval()
        })
}

#[cfg(test)]
mod tests {

    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn place(n: u128, parent: Option<u128>, level: &str, name: &str) -> CensusPlace {
        CensusPlace {
            id: id(n),
            parent_id: parent.map(id),
            level: level.to_owned(),
            name: name.to_owned(),
            site_code: None,
            status: Some("active".to_owned()),
            time_zone: None,
            latitude: None,
            longitude: None,
        }
    }

    fn site(n: u128, parent: Option<u128>, name: &str, code: &str) -> CensusPlace {
        CensusPlace {
            site_code: Some(code.to_owned()),
            ..place(n, parent, "site", name)
        }
    }

    fn prefix(cidr: &str, site: Option<u128>, status: &str) -> CensusPrefix {
        CensusPrefix {
            cidr: cidr.to_owned(),
            site_id: site.map(id),
            status: Some(status.to_owned()),
            description: Some(format!("{cidr} desc")),
        }
    }

    /// Region → Country → Site (with a building and a room), a second site that is retired and has a
    /// building of its own, and a place of a level this binary does not know.
    fn tree() -> Vec<CensusPlace> {
        let mut retired = site(20, Some(2), "Old Site", "OLD1");
        retired.status = Some("retired".to_owned());
        vec![
            place(1, None, "region", "Asia"),
            place(2, Some(1), "country", "Japan"),
            site(10, Some(2), "Tokyo", "TKY1"),
            place(11, Some(10), "building", "Main"),
            place(12, Some(11), "room", "Server room"),
            retired,
            place(21, Some(20), "building", "Old Main"),
            place(99, Some(2), "galaxy", "Unknown"),
        ]
    }

    // ------------------------------------------------------------------------------------------------
    // pure
    // ------------------------------------------------------------------------------------------------

    #[test]
    fn a_folder_id_is_derived_and_therefore_stable() {
        let s = id(7);
        assert_eq!(place_group_id(s, id(1)), place_group_id(s, id(1)));
        assert_ne!(place_group_id(s, id(1)), place_group_id(s, id(2)));
        assert_ne!(place_group_id(id(8), id(1)), place_group_id(s, id(1)));
    }

    #[test]
    fn level_and_depth_tokens_round_trip() {
        for l in Level::ALL {
            assert_eq!(Level::from_token(l.as_str()), Some(*l));
        }
        for d in FolderDepth::ALL {
            assert_eq!(FolderDepth::from_token(d.as_str()), Some(*d));
        }
        assert_eq!(Level::from_token("galaxy"), None);
    }

    #[test]
    fn a_depth_includes_everything_down_to_site_and_removes_rooms_before_buildings() {
        for l in [Level::Region, Level::Country, Level::State, Level::Site] {
            assert!(FolderDepth::Site.includes(l));
        }
        assert!(!FolderDepth::Site.includes(Level::Building));
        assert!(FolderDepth::Building.includes(Level::Building));
        assert!(!FolderDepth::Building.includes(Level::Room));
        assert!(FolderDepth::Room.includes(Level::Room));
        assert_eq!(
            FolderDepth::Site.excluded_deepest_first(),
            vec![Level::Room, Level::Building]
        );
        assert_eq!(
            FolderDepth::Building.excluded_deepest_first(),
            vec![Level::Room]
        );
        assert!(FolderDepth::Room.excluded_deepest_first().is_empty());
    }

    #[test]
    fn buildings_and_rooms_are_plain_folders_and_areas_are_regions() {
        assert_eq!(Level::Country.group_type(), GroupType::Region);
        assert_eq!(Level::State.group_type(), GroupType::Region);
        assert_eq!(Level::Site.group_type(), GroupType::Site);
        assert_eq!(Level::Room.group_type(), GroupType::Generic);
    }

    fn planned(places: &[CensusPlace], depth: FolderDepth) -> Vec<(u128, Option<u128>)> {
        plan(places, depth)
            .items
            .iter()
            .map(|i| (i.place.id.as_u128(), i.parent.map(|p| p.as_u128())))
            .collect()
    }

    #[test]
    fn the_plan_follows_the_depth_parents_first() {
        let places = tree();
        assert_eq!(
            planned(&places, FolderDepth::Site),
            vec![(1, None), (2, Some(1)), (10, Some(2))]
        );
        assert_eq!(
            planned(&places, FolderDepth::Room),
            vec![
                (1, None),
                (2, Some(1)),
                (10, Some(2)),
                (11, Some(10)),
                (12, Some(11))
            ]
        );
    }

    #[test]
    fn a_retired_site_is_no_folder_and_takes_its_buildings_with_it() {
        let places = tree();
        let p = plan(&places, FolderDepth::Building);
        assert_eq!(p.sites_inactive, 1);
        assert!(p.inactive_sites.contains(&id(20)));
        assert!(!p.items.iter().any(|i| i.place.id == id(21)));
        // The unknown level and the building of the retired site.
        assert_eq!(p.skipped, 2);
    }

    #[test]
    fn a_site_whose_parent_was_not_returned_lands_at_the_root() {
        let places = vec![site(10, Some(555), "Tokyo", "TKY1")];
        assert_eq!(planned(&places, FolderDepth::Site), vec![(10, None)]);
    }

    #[test]
    fn a_site_with_no_status_is_in_use() {
        let mut s = site(10, None, "Tokyo", "TKY1");
        s.status = None;
        assert!(s.is_active());
    }

    #[test]
    fn the_site_code_goes_before_the_name_only_when_asked_and_present() {
        let s = site(10, None, "Tokyo", "TKY1");
        assert_eq!(s.folder_name(true), "TKY1 Tokyo");
        assert_eq!(s.folder_name(false), "Tokyo");
        let mut blank = s.clone();
        blank.site_code = Some("  ".to_owned());
        assert_eq!(blank.folder_name(true), "Tokyo");
    }

    #[test]
    fn only_an_active_prefix_is_a_target() {
        assert!(prefix("192.0.2.0/24", Some(10), "active").is_active());
        for s in ["container", "reserved", "deprecated"] {
            assert!(!prefix("192.0.2.0/24", Some(10), s).is_active(), "{s}");
        }
    }

    #[test]
    fn a_place_list_from_census_parses() {
        // The shape `GET /api/v1/places` returns, extra fields included.
        let body = r#"[{"id":"00000000-0000-0000-0000-00000000000a","parent_id":null,"level":"site",
            "name":"Tokyo","code":null,"site_code":"TKY1","status":"active","name_local":null,
            "time_zone":"Asia/Tokyo","latitude":35.0,"longitude":139.0,"postal_code":null,
            "address":null,"address_local":null,"ci_count":3,"source":null}]"#;
        let rows: Vec<CensusPlace> = serde_json::from_str(body).expect("parses");
        assert_eq!(rows[0].level(), Some(Level::Site));
        assert_eq!(rows[0].time_zone.as_deref(), Some("Asia/Tokyo"));
        let body = r#"[{"id":"00000000-0000-0000-0000-000000000001","cidr":"192.0.2.0/24","vrf":null,
            "site_id":"00000000-0000-0000-0000-00000000000a","status":"active","description":null,
            "site_name":"Tokyo","address_count":0,"source":null}]"#;
        let rows: Vec<CensusPrefix> = serde_json::from_str(body).expect("parses");
        assert_eq!(rows[0].site_id, Some(id(10)));
    }

    fn server(enabled: bool) -> CensusServer {
        CensusServer {
            id: id(1),
            name: "c".to_owned(),
            base_url: "http://192.0.2.10:8280".to_owned(),
            credential_id: None,
            ca_cert_pem: None,
            enabled,
            sync_interval_secs: 3600,
            folder_depth: "site".to_owned(),
            site_code_prefix: false,
            last_sync_at: None,
            last_sync_ok: None,
            last_sync_error: None,
            sync_requested_at: None,
            sync_started_at: None,
            last_sync_sites: None,
        }
    }

    #[test]
    fn a_request_runs_at_once_and_a_paused_server_never_runs() {
        let now = chrono::Utc::now();
        let mut s = server(true);
        s.last_sync_at = Some(now);
        assert!(!should_sync(&s, now, true, None));
        s.sync_requested_at = Some(now);
        assert!(should_sync(&s, now, false, Some((5, Duration::ZERO))));
        s.enabled = false;
        assert!(!should_sync(&s, now, true, None));
    }

    #[test]
    fn a_failing_server_waits_longer_after_each_failure_up_to_its_interval() {
        let interval = Duration::from_secs(3600);
        assert_eq!(retry_backoff(0, interval), Duration::ZERO);
        assert_eq!(retry_backoff(1, interval), Duration::from_secs(60));
        assert_eq!(retry_backoff(3, interval), Duration::from_secs(240));
        assert_eq!(retry_backoff(40, interval), interval);
    }

    #[test]
    fn a_corrupt_depth_or_interval_reads_as_the_safe_default() {
        let mut s = server(true);
        s.folder_depth = "galaxy".to_owned();
        s.sync_interval_secs = -5;
        assert_eq!(s.depth(), FolderDepth::Site);
        assert_eq!(s.interval(), Duration::from_secs(3600));
        s.sync_interval_secs = 1;
        assert_eq!(s.interval(), MIN_SYNC_INTERVAL);
    }

    #[test]
    fn the_client_only_ever_issues_reads() {
        let src = crate::module_source::code("src", "lib");
        for forbidden in [".post(", ".put(", ".patch(", ".delete(", ".send_form("] {
            assert!(
                !src.contains(forbidden),
                "the census client must issue no {forbidden} (ADR-286 decision 2)"
            );
        }
        assert!(
            src.contains("fn get(&self, path: &str)"),
            "…and it must still be the module that does the reading"
        );
    }

    // ------------------------------------------------------------------------------------------------
    // the client, against a stand-in
    // ------------------------------------------------------------------------------------------------

    const ABOUT: &str = r#"{"product":"Yagra Census","version":"0.1.0"}"#;

    #[tokio::test]
    async fn a_probe_tells_not_census_from_wants_a_token_from_in() {
        let (addr, _) =
            yagra_base::httpfake::serve(vec![(200, r#"{"product":"Something else"}"#.into())])
                .await;
        let c = CensusClient::new(&format!("http://localhost:{}", addr.port()), None, None)
            .expect("client");
        let p = c.probe().await.expect("probe");
        assert!(!p.reachable && !p.authenticated);

        let (addr, _) =
            yagra_base::httpfake::serve(vec![(200, ABOUT.into()), (401, "{}".into())]).await;
        let c = CensusClient::new(&format!("http://localhost:{}", addr.port()), None, None)
            .expect("client");
        let p = c.probe().await.expect("probe");
        assert!(p.reachable && !p.authenticated);

        let (addr, seen) =
            yagra_base::httpfake::serve(vec![(200, ABOUT.into()), (200, "[]".into())]).await;
        let c = CensusClient::new(
            &format!("http://localhost:{}/api/v1/places", addr.port()),
            Some(" tok \n"),
            None,
        )
        .expect("client");
        let p = c.probe().await.expect("probe");
        assert!(p.reachable && p.authenticated);
        assert_eq!(p.version.as_deref(), Some("0.1.0"));
        let seen = seen.lock().unwrap().clone();
        // A pasted API path is cut off, and the token goes trimmed, as a bearer.
        assert_eq!(seen[0].path, "/api/v1/about");
        assert!(
            seen[0]
                .head
                .to_ascii_lowercase()
                .contains("authorization: bearer tok\r\n"),
            "{}",
            seen[0].head
        );
    }

    #[tokio::test]
    async fn without_a_token_no_authorization_header_is_sent() {
        let (addr, seen) = yagra_base::httpfake::serve(vec![(200, "[]".into())]).await;
        let c = CensusClient::new(&format!("http://localhost:{}", addr.port()), None, None)
            .expect("client");
        c.prefixes().await.expect("prefixes");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0].path, "/api/v1/prefixes?status=active");
        assert!(!seen[0].head.to_ascii_lowercase().contains("authorization"));
    }

    // ------------------------------------------------------------------------------------------------
    // against a real database
    // ------------------------------------------------------------------------------------------------

    async fn lab(pool: &sqlx::PgPool, depth: FolderDepth) -> (CensusRepo, Uuid) {
        let repo = CensusRepo::new(pool.clone());
        let sid = repo
            .create(&ServerSettings {
                name: "lab",
                base_url: "http://192.0.2.10:8280",
                credential_id: None,
                ca_cert_pem: None,
                enabled: true,
                sync_interval_secs: 3600,
                folder_depth: depth,
                site_code_prefix: true,
            })
            .await
            .expect("create");
        (repo, sid)
    }

    fn opts(depth: FolderDepth) -> ApplyOptions {
        ApplyOptions {
            depth,
            site_code_prefix: true,
        }
    }

    async fn folder(pool: &sqlx::PgPool, gid: Uuid) -> Option<(String, String, Option<Uuid>)> {
        sqlx::query_as("SELECT name, group_type, parent_id FROM node_groups WHERE id = $1")
            .bind(gid)
            .fetch_optional(pool)
            .await
            .expect("read folder")
    }

    async fn prefixes_of(pool: &sqlx::PgPool, gid: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT prefix::TEXT FROM node_group_prefixes WHERE group_id = $1 ORDER BY prefix",
        )
        .bind(gid)
        .fetch_all(pool)
        .await
        .expect("read prefixes")
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_place_tree_lands_and_a_second_sync_changes_nothing(pool: sqlx::PgPool) {
        let (repo, sid) = lab(&pool, FolderDepth::Site).await;
        let places = tree();
        let pfx = vec![
            prefix("192.0.2.0/24", Some(10), "active"),
            prefix("198.51.100.0/24", Some(20), "active"),
            prefix("203.0.113.0/24", None, "active"),
            prefix("10.0.0.0/8", Some(10), "container"),
        ];
        let r = apply(&repo, sid, opts(FolderDepth::Site), &places, &pfx)
            .await
            .expect("apply");
        assert_eq!((r.areas, r.sites, r.below_site), (2, 1, 0));
        assert_eq!(r.sites_inactive, 1);
        assert_eq!(
            (r.prefixes, r.prefixes_inactive_site, r.prefixes_skipped),
            (1, 1, 1)
        );
        let tokyo = place_group_id(sid, id(10));
        let japan = place_group_id(sid, id(2));
        assert_eq!(
            folder(&pool, tokyo).await,
            Some(("TKY1 Tokyo".to_owned(), "site".to_owned(), Some(japan)))
        );
        assert_eq!(
            folder(&pool, japan).await.map(|f| f.1),
            Some("region".to_owned())
        );
        assert_eq!(prefixes_of(&pool, tokyo).await, vec!["192.0.2.0/24"]);
        // No building at depth Site, and no folder for the retired site.
        assert!(folder(&pool, place_group_id(sid, id(11))).await.is_none());
        assert!(folder(&pool, place_group_id(sid, id(20))).await.is_none());

        let again = apply(&repo, sid, opts(FolderDepth::Site), &places, &pfx)
            .await
            .expect("apply again");
        assert_eq!(again.folders_changed, 0);
        assert_eq!(prefixes_of(&pool, tokyo).await, vec!["192.0.2.0/24"]);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_sync_owns_the_name_and_the_operator_owns_the_pool_and_hand_made_ranges(
        pool: sqlx::PgPool,
    ) {
        let (repo, sid) = lab(&pool, FolderDepth::Site).await;
        let places = tree();
        apply(&repo, sid, opts(FolderDepth::Site), &places, &[])
            .await
            .expect("apply");
        let tokyo = place_group_id(sid, id(10));
        sqlx::query("UPDATE node_groups SET pool = 'edge', name = 'typed over' WHERE id = $1")
            .bind(tokyo)
            .execute(&pool)
            .await
            .expect("operator edit");
        yagra_base::pgtest::prefix(&pool, tokyo, "192.0.2.0/24").await;
        let pfx = vec![prefix("192.0.2.0/24", Some(10), "active")];
        apply(&repo, sid, opts(FolderDepth::Site), &places, &pfx)
            .await
            .expect("apply");
        let (name, pool_name): (String, Option<String>) =
            sqlx::query_as("SELECT name, pool FROM node_groups WHERE id = $1")
                .bind(tokyo)
                .fetch_one(&pool)
                .await
                .expect("read");
        assert_eq!(name, "TKY1 Tokyo");
        assert_eq!(pool_name.as_deref(), Some("edge"));
        // The hand-made row with the same CIDR is still the operator's, and survives a sweep.
        let (desc, census): (String, Option<Uuid>) = sqlx::query_as(
            "SELECT description, census_server_id FROM node_group_prefixes WHERE group_id = $1",
        )
        .bind(tokyo)
        .fetch_one(&pool)
        .await
        .expect("read prefix");
        assert_eq!((desc.as_str(), census), ("fixture", None));
        apply(&repo, sid, opts(FolderDepth::Site), &places, &[])
            .await
            .expect("apply");
        assert_eq!(prefixes_of(&pool, tokyo).await, vec!["192.0.2.0/24"]);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_place_that_leaves_census_is_marked_and_its_prefixes_are_swept(pool: sqlx::PgPool) {
        let (repo, sid) = lab(&pool, FolderDepth::Site).await;
        let places = tree();
        let pfx = vec![prefix("192.0.2.0/24", Some(10), "active")];
        let r = apply(&repo, sid, opts(FolderDepth::Site), &places, &pfx)
            .await
            .expect("apply");
        repo.record_success(sid, &r).await.expect("record");
        let without_tokyo: Vec<CensusPlace> =
            places.iter().filter(|p| p.id != id(10)).cloned().collect();
        let r = apply(&repo, sid, opts(FolderDepth::Site), &without_tokyo, &[])
            .await
            .expect("apply");
        repo.record_success(sid, &r).await.expect("record");
        let tokyo = place_group_id(sid, id(10));
        assert!(folder(&pool, tokyo).await.is_some(), "never deleted");
        assert_eq!(repo.count_missing(sid).await.expect("count"), 1);
        assert!(prefixes_of(&pool, tokyo).await.is_empty());
        let groups = yagra_base::groups::GroupRepo::new(pool.clone())
            .list()
            .await
            .expect("list");
        let g = groups.iter().find(|g| g.id == tokyo).expect("listed");
        assert_eq!(g.origin, Some(yagra_base::groups::GroupOrigin::Census));
        assert!(
            g.netbox_missing,
            "the missing mark covers Census folders too"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_mapped_folder_keeps_its_id_rather_than_the_derived_one(pool: sqlx::PgPool) {
        // ADR-286 decision 6: a folder re-linked from NetBox keeps its NetBox-derived id.
        let (repo, sid) = lab(&pool, FolderDepth::Site).await;
        let existing = yagra_base::pgtest::group(&pool, "Tokyo (from NetBox)").await;
        sqlx::query(
            "INSERT INTO census_groups (server_id, place_id, level, group_id) VALUES ($1, $2, 'site', $3)",
        )
        .bind(sid)
        .bind(id(10))
        .bind(existing)
        .execute(&pool)
        .await
        .expect("map");
        apply(&repo, sid, opts(FolderDepth::Site), &tree(), &[])
            .await
            .expect("apply");
        assert_eq!(
            folder(&pool, existing).await.map(|f| f.0),
            Some("TKY1 Tokyo".to_owned())
        );
        assert!(folder(&pool, place_group_id(sid, id(10))).await.is_none());
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_shallower_depth_removes_the_folders_below_and_moves_their_nodes_up(
        pool: sqlx::PgPool,
    ) {
        let (repo, sid) = lab(&pool, FolderDepth::Room).await;
        apply(&repo, sid, opts(FolderDepth::Room), &tree(), &[])
            .await
            .expect("apply");
        let tokyo = place_group_id(sid, id(10));
        let main = place_group_id(sid, id(11));
        let room = place_group_id(sid, id(12));
        let in_room = yagra_base::pgtest::node(&pool, "rack-sw", 1, Some(room)).await;
        let in_main = yagra_base::pgtest::node(&pool, "core", 2, Some(main)).await;
        // A folder a person made inside the building stays, and moves up with the nodes.
        let mine = yagra_base::groups::GroupRepo::new(pool.clone())
            .create("Mine", GroupType::Generic, Some(main), None)
            .await
            .expect("create");

        let preview = repo
            .preview_depth(sid, FolderDepth::Site)
            .await
            .expect("preview");
        assert_eq!(
            preview,
            DepthRemoval {
                folders: 2,
                nodes: 2
            }
        );
        let settings = ServerSettings {
            name: "lab",
            base_url: "http://192.0.2.10:8280",
            credential_id: None,
            ca_cert_pem: None,
            enabled: true,
            sync_interval_secs: 3600,
            folder_depth: FolderDepth::Site,
            site_code_prefix: true,
        };
        let removed = repo
            .update(sid, &settings)
            .await
            .expect("update")
            .expect("exists");
        assert_eq!(removed, preview, "the save does what the preview said");
        assert!(folder(&pool, main).await.is_none());
        assert!(folder(&pool, room).await.is_none());
        for n in [in_room, in_main] {
            let g: Option<Uuid> = sqlx::query_scalar("SELECT group_id FROM nodes WHERE id = $1")
                .bind(n)
                .fetch_one(&pool)
                .await
                .expect("node");
            assert_eq!(
                g,
                Some(tokyo),
                "the node moved up to the site, it was not deleted"
            );
        }
        assert_eq!(folder(&pool, mine).await.and_then(|f| f.2), Some(tokyo));
        // And the next sync does not bring them back.
        apply(&repo, sid, opts(FolderDepth::Site), &tree(), &[])
            .await
            .expect("apply");
        assert!(folder(&pool, main).await.is_none());
        // Nor does a run that had already started, and still carries the old depth.
        let r = apply(&repo, sid, opts(FolderDepth::Room), &tree(), &[])
            .await
            .expect("apply with the depth read before the save");
        assert!(folder(&pool, main).await.is_none());
        assert!(folder(&pool, room).await.is_none());
        assert_eq!((r.sites, r.below_site), (1, 0));
    }

    /// Folders of one level can be nested: any folder can be dragged into any other until the next
    /// sync puts it back. Both orders of removal have to end with the nodes on the site.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_shallower_depth_removes_rooms_dragged_into_one_another(pool: sqlx::PgPool) {
        for flip in [false, true] {
            let (repo, sid) = lab(&pool, FolderDepth::Room).await;
            let mut places = tree();
            let mut second = places
                .iter()
                .find(|p| p.id == id(12))
                .expect("room")
                .clone();
            second.id = id(13);
            places.push(second);
            apply(&repo, sid, opts(FolderDepth::Room), &places, &[])
                .await
                .expect("apply");
            let (a, b) = (place_group_id(sid, id(12)), place_group_id(sid, id(13)));
            let (outer, inner) = if flip { (a, b) } else { (b, a) };
            sqlx::query("UPDATE node_groups SET parent_id = $2 WHERE id = $1")
                .bind(inner)
                .bind(outer)
                .execute(&pool)
                .await
                .expect("drag");
            let node =
                yagra_base::pgtest::node(&pool, "rack-sw", if flip { 1 } else { 2 }, Some(inner))
                    .await;
            let removed = repo
                .update(
                    sid,
                    &ServerSettings {
                        name: "lab",
                        base_url: "http://192.0.2.10:8280",
                        credential_id: None,
                        ca_cert_pem: None,
                        enabled: true,
                        sync_interval_secs: 3600,
                        folder_depth: FolderDepth::Site,
                        site_code_prefix: true,
                    },
                )
                .await
                .expect("update")
                .expect("exists");
            assert_eq!(removed.folders, 3, "two rooms and their building");
            let g: Option<Uuid> = sqlx::query_scalar("SELECT group_id FROM nodes WHERE id = $1")
                .bind(node)
                .fetch_one(&pool)
                .await
                .expect("node");
            assert_eq!(g, Some(place_group_id(sid, id(10))));
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_census_sync_does_not_run_while_netbox_folders_exist(pool: sqlx::PgPool) {
        let (repo, sid) = lab(&pool, FolderDepth::Site).await;
        let nb = yagra_base::pgtest::netbox_server(&pool, "nb").await;
        let g = yagra_base::pgtest::group(&pool, "NetBox site").await;
        sqlx::query(
            "INSERT INTO netbox_groups (server_id, object_kind, object_id, group_id) \
             VALUES ($1, 'site', 1, $2)",
        )
        .bind(nb)
        .bind(g)
        .execute(&pool)
        .await
        .expect("netbox folder");
        assert!(repo.request_sync(sid).await.expect("request"));
        let server = repo.get(sid).await.expect("get").expect("exists");
        let creds = CredentialStore::new(pool.clone(), yagra_base::pgtest::kek());
        let out = sync_server(&repo, &creds, &server).await.expect("no error");
        assert_eq!(out.err(), Some(Skipped::NetboxFoldersPresent));
        let after = repo.get(sid).await.expect("get").expect("exists");
        assert!(after.sync_requested_at.is_none(), "the request is dropped");
        assert!(
            after.last_sync_ok.is_none(),
            "and nothing is recorded as a failure"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn one_row_has_one_writer(pool: sqlx::PgPool) {
        let (_repo, sid) = lab(&pool, FolderDepth::Site).await;
        let nb = yagra_base::pgtest::netbox_server(&pool, "nb").await;
        let g = yagra_base::pgtest::group(&pool, "Both").await;
        let res = sqlx::query(
            "INSERT INTO node_group_prefixes (group_id, prefix, netbox_server_id, census_server_id) \
             VALUES ($1, '192.0.2.0/24', $2, $3)",
        )
        .bind(g)
        .bind(nb)
        .bind(sid)
        .execute(&pool)
        .await;
        assert!(
            res.is_err(),
            "the CHECK refuses a row two integrations claim"
        );
    }
}
