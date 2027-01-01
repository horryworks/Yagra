// SPDX-License-Identifier: AGPL-3.0-only
//! Devices managed by a cloud service (ADR-299): the organizations Yagra reads, the sites and
//! devices each one holds, and the sync that keeps them. Juniper Mist is the first service.
//!
//! What differs between services is [`yagra_common::cloud::CloudProvider`] and its reader in
//! `yagra-transport`; nothing here names one. The rules an import follows — what a device's state
//! is, when a sync is due, how one failure is spelled — are `yagra_base::device_import`, shared
//! with Meraki. Everything here is read-only toward the service.

pub mod collect;
pub mod devices;
pub mod import;
pub mod inventory;
pub mod sync;

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use yagra_base::device_import::sync::SyncFailure;
use yagra_base::groups::{cloud_org_group_id, cloud_site_group_id, OrgRemoval, OrgRemovalCounts};
use yagra_base::secrets::{cloud_token_kind, CredentialStore, NetboxTokenSecret};
use yagra_common::cloud::CloudProvider;
use yagra_transport::CloudUsage;

/// The band `cloud_orgs.interval_secs` is checked against, here and by its CHECK.
pub const INTERVAL_SECS: std::ops::RangeInclusive<u32> = 60..=3600;

/// One organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudOrg {
    pub id: Uuid,
    pub provider: CloudProvider,
    /// The service's own id for it.
    pub org_id: String,
    pub name: String,
    pub api_host: String,
    pub credential_id: Uuid,
    /// How often it is read.
    pub interval_secs: u32,
    pub enabled: bool,
    /// Whether the sync turns new devices into nodes.
    pub import_devices: bool,
    /// Whether a device goes to the folder whose IP range holds its address.
    pub file_by_prefix: bool,
    /// Set while the reads that say which devices are up are failing.
    pub collect_failure: Option<collect::CollectFailure>,
    /// A "Sync now" that has not been answered.
    pub sync_requested_at: Option<DateTime<Utc>>,
    /// When the last **successful** sync ran. A failure never moves it.
    pub last_sync_at: Option<DateTime<Utc>>,
    /// `None` until a sync has run: "has not synced yet" is not "failed".
    pub last_sync_ok: Option<bool>,
    pub last_sync_error: Option<SyncFailure>,
    /// The token's request allowance as the service last gave it.
    pub usage: Option<CloudUsage>,
}

const COLUMNS: &str = "id, provider, org_id, name, api_host, credential_id, interval_secs, \
     enabled, import_devices, file_by_prefix, collect_failure, \
     sync_requested_at, last_sync_at, last_sync_ok, last_sync_error, api_requests, \
     api_limit";

impl CloudOrg {
    /// `None` for a service this build does not know, which a newer core may have stored: that row
    /// is left out rather than failing the list the others are in.
    fn from_row(row: &sqlx::postgres::PgRow) -> anyhow::Result<Option<Self>> {
        let provider: String = row.try_get("provider")?;
        let Some(provider) = CloudProvider::from_token(&provider) else {
            tracing::warn!(%provider, "a cloud organization of a service this build does not know");
            return Ok(None);
        };
        let at_least_zero = |v: i32| v.max(0).unsigned_abs();
        let requests: Option<i32> = row.try_get("api_requests")?;
        let limit: Option<i32> = row.try_get("api_limit")?;
        Ok(Some(Self {
            id: row.try_get("id")?,
            provider,
            org_id: row.try_get("org_id")?,
            name: row.try_get("name")?,
            api_host: row.try_get("api_host")?,
            credential_id: row.try_get("credential_id")?,
            interval_secs: at_least_zero(row.try_get("interval_secs")?),
            enabled: row.try_get("enabled")?,
            import_devices: row.try_get("import_devices")?,
            file_by_prefix: row.try_get("file_by_prefix")?,
            collect_failure: row
                .try_get::<Option<serde_json::Value>, _>("collect_failure")?
                .and_then(|v| serde_json::from_value(v).ok()),
            sync_requested_at: row.try_get("sync_requested_at")?,
            last_sync_at: row.try_get("last_sync_at")?,
            last_sync_ok: row.try_get("last_sync_ok")?,
            last_sync_error: row
                .try_get::<Option<String>, _>("last_sync_error")?
                .map(|t| SyncFailure::from_stored(&t)),
            usage: requests.zip(limit).map(|(r, l)| CloudUsage {
                requests: at_least_zero(r),
                limit: at_least_zero(l),
            }),
        }))
    }
}

/// An organization about to be stored.
#[derive(Debug, Clone)]
pub struct NewCloudOrg {
    pub provider: CloudProvider,
    pub org_id: String,
    pub name: String,
    pub api_host: String,
}

/// The settings an operator can change. `None` leaves the stored value: a screen sends what its
/// operator changed, never a copy of the rest, which another operator may have changed since.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OrgSettings {
    pub enabled: Option<bool>,
    pub interval_secs: Option<u32>,
    pub import_devices: Option<bool>,
    pub file_by_prefix: Option<bool>,
}

/// PostgreSQL-backed store for `cloud_orgs`.
pub struct CloudOrgRepo {
    pool: PgPool,
}

impl CloudOrgRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn list(&self) -> anyhow::Result<Vec<CloudOrg>> {
        let rows = sqlx::query(&format!(
            "SELECT {COLUMNS} FROM cloud_orgs ORDER BY name, id"
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .filter_map(|r| CloudOrg::from_row(r).transpose())
            .collect()
    }

    pub async fn get(&self, id: Uuid) -> anyhow::Result<Option<CloudOrg>> {
        let row = sqlx::query(&format!("SELECT {COLUMNS} FROM cloud_orgs WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(CloudOrg::from_row).transpose()?.flatten())
    }

    /// Store an organization. `None` when it is already here: one is stored once, whichever token
    /// named it.
    pub async fn create(
        &self,
        org: &NewCloudOrg,
        credential_id: Uuid,
    ) -> anyhow::Result<Option<Uuid>> {
        let id = sqlx::query_scalar(
            "INSERT INTO cloud_orgs (id, provider, org_id, name, api_host, credential_id) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (provider, org_id) DO NOTHING RETURNING id",
        )
        .bind(Uuid::new_v4())
        .bind(org.provider.as_str())
        .bind(&org.org_id)
        .bind(&org.name)
        .bind(&org.api_host)
        .bind(credential_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(id)
    }

    /// Store the settings an operator can change. Returns whether the organization exists.
    pub async fn update(&self, id: Uuid, to: OrgSettings) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE cloud_orgs SET enabled = COALESCE($2, enabled), \
                    interval_secs = COALESCE($3, interval_secs), \
                    import_devices = COALESCE($4, import_devices), \
                    file_by_prefix = COALESCE($5, file_by_prefix) WHERE id = $1",
        )
        .bind(id)
        .bind(to.enabled)
        .bind(to.interval_secs.map(i32::try_from).transpose()?)
        .bind(to.import_devices)
        .bind(to.file_by_prefix)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Ask for a sync now. Asking again before it is answered is the same request.
    pub async fn request_sync(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE cloud_orgs SET sync_requested_at = COALESCE(sync_requested_at, now()) \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Record how a sync ended, and answer the request it was started for. A request made while it
    /// ran (`asked` is another time) stands.
    pub async fn record_sync(
        &self,
        id: Uuid,
        outcome: Result<Option<CloudUsage>, SyncFailure>,
        asked: Option<DateTime<Utc>>,
    ) -> anyhow::Result<()> {
        let usage = outcome.ok().flatten();
        let signed = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        sqlx::query(
            "UPDATE cloud_orgs SET \
               last_sync_ok = $2, last_sync_error = $3, \
               last_sync_at = CASE WHEN $2 THEN now() ELSE last_sync_at END, \
               api_requests = COALESCE($4, api_requests), api_limit = COALESCE($5, api_limit), \
               sync_requested_at = \
                 CASE WHEN sync_requested_at = $6 THEN NULL ELSE sync_requested_at END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(outcome.is_ok())
        .bind(outcome.err().map(SyncFailure::as_str))
        .bind(usage.map(|u| signed(u.requests)))
        .bind(usage.map(|u| signed(u.limit)))
        .bind(asked)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record whether the organization's devices are being answered for.
    pub async fn record_collect_failure(
        &self,
        id: Uuid,
        failure: Option<collect::CollectFailure>,
    ) -> anyhow::Result<()> {
        sqlx::query("UPDATE cloud_orgs SET collect_failure = $2 WHERE id = $1")
            .bind(id)
            .bind(failure.map(sqlx::types::Json))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// `(organization, its name, its nodes)`, for the alert engine. One with no node is listed too:
    /// its name is what an alert about it is called.
    pub async fn alert_bindings(&self) -> anyhow::Result<Vec<(Uuid, String, Vec<Uuid>)>> {
        Ok(sqlx::query_as(
            "SELECT o.id, o.name, \
                    COALESCE(array_agg(d.node_id) FILTER (WHERE d.node_id IS NOT NULL), \
                             '{}'::uuid[]) \
             FROM cloud_orgs o LEFT JOIN cloud_devices d ON d.org_id = o.id \
             GROUP BY o.id, o.name",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// What [`CloudOrgRepo::delete`] would take and leave, for the confirmation dialog. `None` when
    /// there is no such organization.
    pub async fn removal(&self, id: Uuid) -> anyhow::Result<Option<OrgRemovalCounts>> {
        let mut conn = self.pool.acquire().await?;
        let Some((nodes, folders)) = Self::own_rows(&mut conn, id).await? else {
            return Ok(None);
        };
        Ok(Some(
            OrgRemoval::plan(&mut conn, nodes, &folders).await?.counts,
        ))
    }

    /// An organization's nodes, and the id of every folder its import can have made: the
    /// organization's and one per site. `None` when there is no such organization.
    ///
    /// A site comes from the inventory too: a sync drops a site the service no longer lists, while
    /// the devices it held stay recorded under it.
    async fn own_rows(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
    ) -> anyhow::Result<Option<(Vec<Uuid>, Vec<Uuid>)>> {
        let row: Option<(Vec<Uuid>, Vec<String>)> = sqlx::query_as(
            "SELECT ARRAY(SELECT node_id FROM cloud_devices WHERE org_id = $1), \
                    ARRAY(SELECT site_id FROM cloud_sites WHERE org_id = $1 \
                          UNION \
                          SELECT site_id FROM cloud_inventory \
                          WHERE org_id = $1 AND site_id IS NOT NULL) \
             FROM cloud_orgs WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(conn)
        .await?;
        Ok(row.map(|(nodes, sites)| {
            let mut folders = vec![cloud_org_group_id(id)];
            folders.extend(sites.iter().map(|s| cloud_site_group_id(id, s)));
            (nodes, folders)
        }))
    }

    /// Remove an organization with its nodes, what was recorded for it, and the folders its import
    /// made that are left empty. Another device, and a folder a person made, stay where they are
    /// (ADR-174 Inc.1).
    pub async fn delete(&self, id: Uuid) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // The importer's turn before any row: an import takes folders in the order its devices come,
        // so a deletion beside it could hold one folder while waiting for another.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(import::IMPORT_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        let Some((_, folders)) = Self::own_rows(&mut tx, id).await? else {
            return Ok(false);
        };
        OrgRemoval::lock_folders(&mut tx, &folders).await?;
        // The org row next: an import holds a reference to it for every device it adds, so from
        // here the list of nodes cannot grow.
        sqlx::query("SELECT id FROM cloud_orgs WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let Some((nodes, folders)) = Self::own_rows(&mut tx, id).await? else {
            return Ok(false);
        };
        let plan = OrgRemoval::plan(&mut tx, nodes, &folders).await?;
        plan.apply(&mut tx).await?;
        sqlx::query("DELETE FROM cloud_orgs WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!(org = %id, counts = ?plan.counts, "cloud organization removed");
        Ok(true)
    }
}

/// Why a saved token could not be used.
#[derive(Debug)]
pub enum SavedTokenError {
    NotFound,
    /// The id names a credential of another kind, another service's included.
    WrongKind,
    Unreadable(anyhow::Error),
}

/// Open the saved token for `provider`.
///
/// 🚨 **The kind is checked before the secret is handed back**, and each service has its own. The caller sends it
/// to `provider`'s hosts, so a caller naming any other credential must get a refusal, never that
/// credential's secret on its way out.
pub async fn open_saved_token(
    creds: &CredentialStore,
    credential_id: Uuid,
    provider: CloudProvider,
) -> Result<String, SavedTokenError> {
    match creds.open(credential_id).await {
        Ok(Some((kind, secret))) if kind == cloud_token_kind(provider) => {
            NetboxTokenSecret::parse(&secret)
                .map(|s| s.token)
                .map_err(|e| SavedTokenError::Unreadable(anyhow::anyhow!("cloud token: {e}")))
        }
        Ok(Some(_)) => Err(SavedTokenError::WrongKind),
        Ok(None) => Err(SavedTokenError::NotFound),
        Err(e) => Err(SavedTokenError::Unreadable(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_base::secrets::KIND_MIST_API;

    /// An organization as it is stored first.
    pub(crate) fn org() -> CloudOrg {
        CloudOrg {
            id: Uuid::from_u128(0xACE),
            provider: CloudProvider::Mist,
            org_id: "org-1".to_owned(),
            name: "Example".to_owned(),
            api_host: "api.mist.com".to_owned(),
            credential_id: Uuid::from_u128(1),
            interval_secs: 300,
            enabled: true,
            import_devices: true,
            file_by_prefix: true,
            collect_failure: None,
            sync_requested_at: None,
            last_sync_at: None,
            last_sync_ok: None,
            last_sync_error: None,
            usage: None,
        }
    }

    pub(crate) const PAUSED: OrgSettings = OrgSettings {
        enabled: Some(false),
        interval_secs: Some(900),
        import_devices: Some(false),
        file_by_prefix: Some(false),
    };

    fn mist(org_id: &str) -> NewCloudOrg {
        NewCloudOrg {
            provider: CloudProvider::Mist,
            org_id: org_id.to_owned(),
            name: "Example".to_owned(),
            api_host: "api.mist.com".to_owned(),
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn an_organization_is_stored_once_changed_and_removed(pool: PgPool) {
        let creds = CredentialStore::new(pool.clone(), yagra_base::pgtest::kek());
        let token = creds
            .create("token", KIND_MIST_API, br#"{"token":"a-token"}"#)
            .await
            .expect("seal the token");
        let orgs = CloudOrgRepo::new(pool.clone());
        let id = orgs
            .create(&mist("org-1"), token)
            .await
            .expect("create")
            .expect("a new organization");
        assert_eq!(
            orgs.create(&mist("org-1"), token).await.expect("again"),
            None
        );

        let row = orgs.get(id).await.expect("get").expect("the row");
        assert_eq!((row.enabled, row.interval_secs), (true, 300));
        assert_eq!((row.last_sync_ok, row.usage), (None, None));
        assert!(row.import_devices && row.file_by_prefix);
        assert!(orgs.update(id, PAUSED).await.expect("update"));
        let failure = collect::CollectFailure {
            reason: SyncFailure::Auth,
            since_unix_ms: 7,
            failures: 2,
        };
        orgs.record_collect_failure(id, Some(failure))
            .await
            .expect("record");
        let row = orgs.get(id).await.expect("get").expect("the row");
        assert_eq!((row.enabled, row.interval_secs), (false, 900));
        assert!(!row.import_devices && !row.file_by_prefix);
        // One setting changes one: the pause and the interval stand.
        let one = OrgSettings {
            file_by_prefix: Some(true),
            ..OrgSettings::default()
        };
        assert!(orgs.update(id, one).await.expect("update"));
        let row = orgs.get(id).await.expect("get").expect("the row");
        assert_eq!((row.enabled, row.interval_secs), (false, 900));
        assert!(!row.import_devices && row.file_by_prefix);
        assert_eq!(row.collect_failure, Some(failure));
        orgs.record_collect_failure(id, None).await.expect("clear");
        let row = orgs.get(id).await.expect("get").expect("the row");
        assert_eq!(row.collect_failure, None);

        // A service only a newer core knows is left out, and the others are still listed.
        orgs.create(&mist("org-2"), token).await.expect("create");
        sqlx::query("UPDATE cloud_orgs SET provider = 'later' WHERE org_id = 'org-2'")
            .execute(&pool)
            .await
            .expect("a newer core's row");
        let listed = orgs.list().await.expect("list");
        assert_eq!(listed.iter().map(|o| o.id).collect::<Vec<_>>(), [id]);

        assert!(orgs.delete(id).await.expect("delete"));
        assert!(!orgs.delete(id).await.expect("delete again"));
        assert!(!orgs.update(id, PAUSED).await.expect("update"));
    }

    /// 🚨 The caller sends what this returns to the service's hosts.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn only_the_services_own_kind_of_credential_is_opened(pool: PgPool) {
        let creds = CredentialStore::new(pool, yagra_base::pgtest::kek());
        let own = creds
            .create("own", KIND_MIST_API, br#"{"token":"a-token"}"#)
            .await
            .expect("seal");
        let other = creds
            .create("other", "netbox_token", br#"{"token":"another"}"#)
            .await
            .expect("seal");
        let open = |id| open_saved_token(&creds, id, CloudProvider::Mist);
        assert_eq!(open(own).await.expect("opened"), "a-token");
        assert!(matches!(open(other).await, Err(SavedTokenError::WrongKind)));
        assert!(matches!(
            open(Uuid::new_v4()).await,
            Err(SavedTokenError::NotFound)
        ));
    }
}
