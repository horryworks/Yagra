// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::sync::Mutex;

use sqlx::PgPool;
use yagra_base::device_import::state::DeviceState;
use yagra_base::secrets::KIND_MIST_API;
use yagra_common::cloud::CloudDeviceKind;
use yagra_transport::{CloudListedDevice, CloudSiteInfo};

use crate::inventory::CloudDeviceCounts;
use crate::tests::PAUSED;
use crate::{NewCloudOrg, OrgSettings};

/// The transport cannot see `SyncFailure`, so the two spellings are held together here.
#[test]
fn a_fetch_failure_is_spelled_as_the_failure_the_sync_stores() {
    for e in CloudFetchError::ALL {
        assert_eq!(failure_of(e).as_str(), e.token(), "{e:?}");
    }
}

struct Fake(Mutex<Result<CloudInventory, CloudFetchError>>);

#[async_trait]
impl CloudDirectory for Fake {
    async fn organizations(
        &self,
        _: CloudProvider,
        _: &str,
        _: &str,
    ) -> Result<Vec<CloudOrgInfo>, CloudFetchError> {
        Ok(Vec::new())
    }
    async fn organization(
        &self,
        _: CloudProvider,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<CloudOrgInfo, CloudFetchError> {
        Err(CloudFetchError::Status(404))
    }
    async fn inventory(
        &self,
        _: &CloudOrg,
        token: &str,
    ) -> Result<CloudInventory, CloudFetchError> {
        assert_eq!(token, "a-token");
        self.0.lock().unwrap().clone()
    }
    async fn usage(&self, _: &CloudOrg, _: &str) -> Result<CloudUsage, CloudFetchError> {
        Ok(CloudUsage {
            requests: 7,
            limit: 5000,
        })
    }
    async fn shapes(&self, _: &CloudOrg, _: &str) -> Result<Vec<ReadShape>, CloudFetchError> {
        Ok(Vec::new())
    }
}

fn device(id: &str, connected: bool) -> CloudListedDevice {
    CloudListedDevice {
        id: id.to_owned(),
        name: format!("ap-{id}"),
        serial: Some(format!("SN-{id}")),
        mac: Some("02:00:00:00:00:01".to_owned()),
        model: Some("AP43".to_owned()),
        kind: Some(CloudDeviceKind::AccessPoint),
        raw_kind: "ap".to_owned(),
        site_id: Some("site-a".to_owned()),
        address: Some("192.0.2.1".to_owned()),
        connected,
    }
}

fn listing(devices: &[CloudListedDevice], sites: &[(&str, &str)]) -> CloudInventory {
    CloudInventory {
        requests: 0,
        sites: sites
            .iter()
            .map(|(id, name)| CloudSiteInfo {
                id: (*id).to_owned(),
                name: (*name).to_owned(),
            })
            .collect(),
        devices: devices.to_vec(),
    }
}

/// An organization, its token, and a service that answers with an empty listing.
async fn rig(pool: &PgPool) -> (CloudSync, Arc<Fake>, Uuid) {
    let creds = Arc::new(CredentialStore::new(
        pool.clone(),
        yagra_base::pgtest::kek(),
    ));
    let credential = creds
        .create("token", KIND_MIST_API, br#"{"token":"a-token"}"#)
        .await
        .expect("seal the token");
    let orgs = Arc::new(CloudOrgRepo::new(pool.clone()));
    let org = orgs
        .create(
            &NewCloudOrg {
                provider: CloudProvider::Mist,
                org_id: "org-1".to_owned(),
                name: "Example".to_owned(),
                api_host: "api.mist.com".to_owned(),
            },
            credential,
        )
        .await
        .expect("create")
        .expect("a new organization");
    let fake = Arc::new(Fake(Mutex::new(Ok(CloudInventory::default()))));
    let sync = CloudSync::new(
        orgs,
        Arc::new(CloudInventoryRepo::new(pool.clone())),
        creds,
        fake.clone(),
        Arc::new(CloudImporter::new(
            pool.clone(),
            Arc::new(yagra_base::groups::GroupRepo::new(pool.clone())),
            Arc::new(yagra_base::repo::NodeRepo::from_pool(pool.clone())),
        )),
        Arc::default(),
    );
    (sync, fake, org)
}

impl CloudSync {
    async fn run(&self, id: Uuid) -> Result<CloudSyncReport, SyncError> {
        let org = self.orgs.get(id).await.expect("get").expect("org");
        self.sync_org(&org).await
    }
}

#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn a_listing_is_kept_and_a_second_one_like_it_writes_nothing(pool: PgPool) {
    let (sync, fake, org) = rig(&pool).await;
    let listing_only = OrgSettings {
        enabled: Some(true),
        ..PAUSED
    };
    assert!(sync.orgs.update(org, listing_only).await.expect("update"));
    let answer = |l| *fake.0.lock().unwrap() = l;
    answer(Ok(listing(
        &[device("1", true), device("2", false)],
        &[("site-a", "Site A"), ("site-b", "Site B")],
    )));
    let first = sync.run(org).await.expect("first sync");
    assert_eq!((first.sites, first.devices, first.written), (2, 2, 4));
    assert_eq!(sync.run(org).await.expect("second sync").written, 0);

    let devices = sync.inventory.devices(org).await.expect("devices");
    let states: Vec<_> = devices.iter().map(|d| d.state).collect();
    assert_eq!(states, [DeviceState::New, DeviceState::NeverOnline]);
    assert_eq!(devices[0].site_name.as_deref(), Some("Site A"));
    assert_eq!(devices[0].kind(), Some(CloudDeviceKind::AccessPoint));
    assert_eq!(sync.inventory.site_counts().await.expect("sites")[&org], 2);
    assert_eq!(
        sync.inventory.counts().await.expect("counts")[&org],
        CloudDeviceCounts {
            seen: 2,
            monitored: 0,
            missing: 0
        }
    );

    // One device and one site gone, one site renamed.
    answer(Ok(listing(&[device("1", true)], &[("site-a", "Lobby")])));
    let third = sync.run(org).await.expect("third sync");
    assert_eq!((third.newly_missing, third.written), (1, 3));
    let devices = sync.inventory.devices(org).await.expect("devices");
    assert_eq!(
        devices.len(),
        1,
        "a device that was never a node is not shown once it is gone"
    );
    assert_eq!(devices[0].site_name.as_deref(), Some("Lobby"));
}

/// 🚨 A failure keeps every row, and says why without the service's own words.
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn a_failed_listing_changes_no_device(pool: PgPool) {
    let (sync, fake, org) = rig(&pool).await;
    *fake.0.lock().unwrap() = Ok(listing(&[device("1", true)], &[("site-a", "Site A")]));
    sync.run(org).await.expect("a good sync");
    let good = sync.orgs.get(org).await.expect("get").expect("org");
    assert_eq!(good.last_sync_ok, Some(true));
    assert_eq!(good.usage.map(|u| (u.requests, u.limit)), Some((7, 5000)));

    *fake.0.lock().unwrap() = Err(CloudFetchError::Truncated);
    assert_eq!(
        sync.run(org).await,
        Err(SyncError::Failed(SyncFailure::Truncated))
    );
    let after = sync.orgs.get(org).await.expect("get").expect("org");
    assert_eq!(after.last_sync_at, good.last_sync_at);
    assert_eq!(after.last_sync_error, Some(SyncFailure::Truncated));
    assert_eq!(sync.inventory.devices(org).await.expect("devices").len(), 1);
}

#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn a_request_is_answered_by_the_sync_started_for_it_and_by_no_other(pool: PgPool) {
    let (sync, _, org) = rig(&pool).await;
    let before = sync.orgs.get(org).await.expect("get").expect("org");
    assert!(sync.orgs.request_sync(org).await.expect("request"));
    // Started before the request was made: the request stands.
    sync.sync_org(&before).await.expect("sync");
    let row = sync.orgs.get(org).await.expect("get").expect("org");
    assert!(row.sync_requested_at.is_some());
    sync.sync_org(&row).await.expect("sync");
    let row = sync.orgs.get(org).await.expect("get").expect("org");
    assert!(row.sync_requested_at.is_none());
}

#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn an_organization_is_stored_once_and_goes_with_what_it_held(pool: PgPool) {
    let (sync, fake, org) = rig(&pool).await;
    *fake.0.lock().unwrap() = Ok(listing(&[device("1", true)], &[("site-a", "Site A")]));
    sync.run(org).await.expect("sync");
    let row = sync.orgs.get(org).await.expect("get").expect("org");
    let again = NewCloudOrg {
        provider: row.provider,
        org_id: row.org_id.clone(),
        name: "Again".to_owned(),
        api_host: row.api_host.clone(),
    };
    assert_eq!(
        sync.orgs
            .create(&again, row.credential_id)
            .await
            .expect("create"),
        None
    );
    let too_often = OrgSettings {
        interval_secs: Some(59),
        ..PAUSED
    };
    assert!(sync.orgs.update(org, too_often).await.is_err(), "the CHECK");
    let folders = yagra_base::pgtest::rows(&pool, "node_groups").await;
    assert_eq!(yagra_base::pgtest::rows(&pool, "nodes").await, 1);
    let told = sync.orgs.removal(org).await.expect("plan").expect("org");
    assert_eq!((told.nodes, told.nodes_kept, told.folders_kept), (1, 0, 0));
    assert!(sync.orgs.delete(org).await.expect("delete"));
    for table in [
        "cloud_orgs",
        "cloud_sites",
        "cloud_inventory",
        "cloud_devices",
        "nodes",
    ] {
        assert_eq!(yagra_base::pgtest::rows(&pool, table).await, 0, "{table}");
    }
    let left = yagra_base::pgtest::rows(&pool, "node_groups").await;
    assert_eq!(
        left,
        folders - 2,
        "the organization's folder and its site's"
    );
    assert!(!sync.orgs.delete(org).await.expect("delete again"));
}

/// Removing an organization takes its own devices and the folders they leave empty. A device
/// somebody filed in a site's folder stays there, with the folders above it (ADR-174 Inc.1).
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn removing_an_organization_leaves_what_is_not_its_own(pool: PgPool) {
    use yagra_base::groups::{cloud_org_group_id, cloud_site_group_id};
    let (sync, fake, org) = rig(&pool).await;
    *fake.0.lock().unwrap() = Ok(listing(
        &[device("1", true)],
        &[("site-a", "Site A"), ("site-b", "Site B")],
    ));
    sync.run(org).await.expect("sync");
    let (root, site_a, site_b) = (
        cloud_org_group_id(org),
        cloud_site_group_id(org, "site-a"),
        cloud_site_group_id(org, "site-b"),
    );
    // A site's folder is made with its first device, so make sure both are here.
    for (id, name) in [(site_a, "Site A"), (site_b, "Site B")] {
        sqlx::query(
            "INSERT INTO node_groups (id, name, group_type, parent_id, sort_order) \
             VALUES ($1, $2, 'site', $3, 1) ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(name)
        .bind(root)
        .execute(&pool)
        .await
        .expect("site folder");
    }
    let printer = yagra_base::pgtest::node(&pool, "printer", 200, Some(site_a)).await;
    let told = sync.orgs.removal(org).await.expect("plan").expect("org");
    assert_eq!((told.nodes, told.nodes_kept, told.folders_kept), (1, 1, 2));
    assert!(sync.orgs.delete(org).await.expect("delete"));
    let nodes: Vec<(uuid::Uuid, Option<uuid::Uuid>)> =
        sqlx::query_as("SELECT id, group_id FROM nodes")
            .fetch_all(&pool)
            .await
            .expect("nodes");
    assert_eq!(nodes, [(printer, Some(site_a))]);
    let mut left: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM node_groups WHERE id = ANY($1)")
            .bind(vec![root, site_a, site_b])
            .fetch_all(&pool)
            .await
            .expect("folders");
    left.sort();
    let mut want = vec![root, site_a];
    want.sort();
    assert_eq!(left, want, "only the empty site's folder went");
}

/// The caller sends what comes back to the service, so only that service's token may come back.
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn only_a_cloud_token_is_ever_handed_back(pool: PgPool) {
    let creds = CredentialStore::new(pool.clone(), yagra_base::pgtest::kek());
    let other = creds
        .create("community", "snmp_v2c", b"community-1")
        .await
        .expect("seal");
    assert!(matches!(
        open_saved_token(&creds, other, CloudProvider::Mist).await,
        Err(SavedTokenError::WrongKind)
    ));
    assert!(matches!(
        open_saved_token(&creds, Uuid::from_u128(9), CloudProvider::Mist).await,
        Err(SavedTokenError::NotFound)
    ));
}

async fn text(pool: &PgPool, sql: &str) -> Vec<String> {
    sqlx::query_scalar(sql).fetch_all(pool).await.expect("read")
}

/// The whole path: a node per device under organization and site, one an IP range claims elsewhere,
/// the service's rename and address followed, and a deleted node not brought back.
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn devices_become_nodes_and_follow_the_service(pool: PgPool) {
    let (sync, fake, org) = rig(&pool).await;
    let ranged = Uuid::from_u128(0xF01D);
    sqlx::query(
        "INSERT INTO node_groups (id, name, group_type, sort_order) VALUES ($1, 'Lab', 'site', 0)",
    )
    .bind(ranged)
    .execute(&pool)
    .await
    .expect("a folder");
    sqlx::query(
        "INSERT INTO node_group_prefixes (group_id, prefix, description) \
         VALUES ($1, '198.51.100.0/24', '')",
    )
    .bind(ranged)
    .execute(&pool)
    .await
    .expect("its range");
    let mut in_range = device("2", true);
    in_range.address = Some("198.51.100.7".to_owned());
    let mut nowhere = device("3", true);
    nowhere.site_id = None;
    let all = [device("1", true), in_range, nowhere, device("4", false)];
    let sites = [("site-a", "Site A")];
    *fake.0.lock().unwrap() = Ok(listing(&all, &sites));

    assert_eq!(sync.run(org).await.expect("sync").imported, 3);
    let filed = "SELECT n.name || '|' || g.name || '|' || host(n.address) || '|' || n.vendor \
                 FROM nodes n JOIN node_groups g ON g.id = n.group_id ORDER BY n.name";
    assert_eq!(
        text(&pool, filed).await,
        [
            "ap-1|Site A|192.0.2.1|Juniper",
            "ap-2|Lab|198.51.100.7|Juniper",
            "ap-3|Example|192.0.2.1|Juniper",
        ]
    );
    let origins = yagra_base::groups::GroupRepo::new(pool.clone())
        .list()
        .await
        .expect("folders");
    let kept: Vec<_> = origins
        .iter()
        .filter(|g| g.origin == Some(yagra_base::groups::GroupOrigin::Cloud))
        .map(|g| g.name.as_str())
        .collect();
    assert_eq!(kept.len(), 2, "{kept:?}");

    let quiet = sync.run(org).await.expect("a second sync");
    assert_eq!((quiet.imported, quiet.followed, quiet.written), (0, 0, 0));

    // Renamed at the service, moved to another address, and one node deleted here.
    sqlx::query("DELETE FROM nodes WHERE name = 'ap-3'")
        .execute(&pool)
        .await
        .expect("an operator deletes one");
    let mut all = all;
    all[0].name = "lobby".to_owned();
    all[1].address = Some("192.0.2.77".to_owned());
    *fake.0.lock().unwrap() = Ok(listing(&all, &sites));
    let third = sync.run(org).await.expect("a third sync");
    assert_eq!((third.imported, third.followed), (0, 2));
    assert_eq!(
        text(&pool, filed).await,
        [
            "ap-2|Lab|192.0.2.77|Juniper",
            "lobby|Site A|192.0.2.1|Juniper"
        ]
    );

    // An operator can put the deleted one back.
    let devices = sync.inventory.devices(org).await.expect("devices");
    let back: Vec<_> = devices.iter().filter(|d| d.device_id == "3").collect();
    assert_eq!(back[0].state, DeviceState::Deleted);
    let row = sync.orgs.get(org).await.expect("get").expect("org");
    let again = sync.importer.import(&row, &back).await.expect("import");
    assert_eq!(again.imported, 1);
    let twice = sync.importer.import(&row, &back).await.expect("import");
    assert_eq!(twice.imported, 0);

    let nodes = crate::devices::CloudDeviceRepo::new(pool.clone());
    let refs = nodes.device_refs(org).await.expect("refs");
    assert_eq!(refs.len(), 3);
    assert_eq!(refs[0].key, "02:00:00:00:00:01", "by MAC when there is one");
    let ids: Vec<Uuid> = nodes.node_ids().await.expect("ids").into_iter().collect();
    let bound = nodes.bindings(&ids).await.expect("bindings");
    assert_eq!(bound.len(), 3);
    assert!(bound.values().all(|b| b.org == org
        && b.provider == Some(CloudProvider::Mist)
        && b.kind == Some(CloudDeviceKind::AccessPoint)));
}

/// What an operator switched off while the listing was being read holds.
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn nothing_is_imported_once_it_is_switched_off(pool: PgPool) {
    let (sync, fake, org) = rig(&pool).await;
    let all: Vec<_> = (1..=4).map(|n| device(&n.to_string(), true)).collect();
    *fake.0.lock().unwrap() = Ok(listing(&all, &[]));
    let before = sync.orgs.get(org).await.expect("get").expect("org");
    let off = OrgSettings {
        enabled: Some(true),
        import_devices: Some(false),
        ..PAUSED
    };
    assert!(sync.orgs.update(org, off).await.expect("update"));
    // Started with the settings from before the change.
    assert_eq!(sync.sync_org(&before).await.expect("sync").imported, 0);
}

/// More than one batch, past the limit an earlier version kept on the row.
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn every_device_of_a_large_organization_is_imported(pool: PgPool) {
    let (sync, fake, org) = rig(&pool).await;
    sqlx::query("UPDATE cloud_orgs SET max_devices = 1 WHERE id = $1")
        .bind(org)
        .execute(&pool)
        .await
        .expect("an earlier limit");
    let n = yagra_base::device_import::write::IMPORT_BATCH + 7;
    let all: Vec<_> = (1..=n).map(|n| device(&n.to_string(), true)).collect();
    *fake.0.lock().unwrap() = Ok(listing(&all, &[]));
    let row = sync.orgs.get(org).await.expect("get").expect("org");
    let done = sync.sync_org(&row).await.expect("sync");
    assert_eq!(usize::try_from(done.imported).unwrap(), n);
    assert_eq!(sync.sync_org(&row).await.expect("again").imported, 0);
}

/// An organization removed while an import runs waits for it, rather than deadlocking with it.
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn removing_an_organization_waits_for_a_running_import(pool: PgPool) {
    let (sync, _, org) = rig(&pool).await;
    let orgs = sync.orgs.clone();
    yagra_base::pgtest::removal_waits_for_imports(
        &pool,
        crate::import::IMPORT_LOCK_KEY,
        async move { orgs.delete(org).await },
    )
    .await;
}
