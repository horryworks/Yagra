// SPDX-License-Identifier: AGPL-3.0-only
//! Which nodes are a cloud organization's devices (`cloud_devices`, ADR-299).

use std::collections::{HashMap, HashSet};

use sqlx::{PgPool, Row};
use uuid::Uuid;

use yagra_bus::CloudDeviceRef;
use yagra_common::cloud::{CloudDeviceKind, CloudProvider};
use yagra_common::NodeId;

/// What a node that is a cloud organization's device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[schema(as = NodeCloudDevice)]
pub struct CloudBinding {
    /// The organization's id here (`GET /api/v1/cloud/orgs`).
    pub org: Uuid,
    /// `None` for a service only a newer core knows.
    pub provider: Option<CloudProvider>,
    /// `None` for a kind of device only a newer core knows.
    pub kind: Option<CloudDeviceKind>,
}

/// Where a cloud-managed node sits, in its service's own terms.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct CloudSite {
    /// The organization's id here (`GET /api/v1/cloud/orgs`).
    pub org_id: Uuid,
    /// The organization's name as it was recorded when the organization was registered.
    pub org_name: String,
    /// `null` for a device assigned to no site, or one the last sync did not name a site for.
    pub site_name: Option<String>,
}

/// Which device a node is, for telling two nodes apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudIdentity {
    /// The organization and the service's own id for the device, in one string.
    pub key: String,
    pub serial: Option<String>,
}

/// PostgreSQL-backed reads of `cloud_devices`. Rows are written by
/// [`crate::import::CloudImporter`] and go with their node.
pub struct CloudDeviceRepo {
    pool: PgPool,
}

impl CloudDeviceRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Every such node.
    pub async fn node_ids(&self) -> anyhow::Result<HashSet<Uuid>> {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT node_id FROM cloud_devices")
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.into_iter().collect())
    }

    /// Which of `node_ids` are such nodes, and what each one is.
    pub async fn bindings(&self, node_ids: &[Uuid]) -> anyhow::Result<HashMap<Uuid, CloudBinding>> {
        if node_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            "SELECT d.node_id, d.org_id, o.provider, i.kind \
             FROM cloud_devices d JOIN cloud_orgs o ON o.id = d.org_id \
             LEFT JOIN cloud_inventory i ON i.org_id = d.org_id AND i.device_id = d.device_id \
             WHERE d.node_id = ANY($1)",
        )
        .bind(node_ids)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                let provider: String = r.try_get("provider")?;
                let kind: Option<String> = r.try_get("kind")?;
                Ok((
                    r.try_get("node_id")?,
                    CloudBinding {
                        org: r.try_get("org_id")?,
                        provider: CloudProvider::from_token(&provider),
                        kind: kind.as_deref().and_then(CloudDeviceKind::from_token),
                    },
                ))
            })
            .collect()
    }

    /// Where `node` sits and its serial number; `None` for a node that is not such a device.
    pub async fn site(&self, node: Uuid) -> anyhow::Result<Option<(CloudSite, Option<String>)>> {
        let row = sqlx::query(
            "SELECT o.id, o.name, NULLIF(btrim(s.name), '') AS site_name, i.serial \
             FROM cloud_devices d JOIN cloud_orgs o ON o.id = d.org_id \
             LEFT JOIN cloud_inventory i ON i.org_id = d.org_id AND i.device_id = d.device_id \
             LEFT JOIN cloud_sites s ON s.org_id = d.org_id AND s.site_id = i.site_id \
             WHERE d.node_id = $1",
        )
        .bind(node)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok((
                CloudSite {
                    org_id: r.try_get("id")?,
                    org_name: r.try_get("name")?,
                    site_name: r.try_get("site_name")?,
                },
                r.try_get("serial")?,
            ))
        })
        .transpose()
    }

    /// Which device every such node is.
    pub async fn identities(&self) -> anyhow::Result<HashMap<Uuid, CloudIdentity>> {
        let rows = sqlx::query(
            "SELECT d.node_id, d.org_id, d.device_id, i.serial FROM cloud_devices d \
             LEFT JOIN cloud_inventory i ON i.org_id = d.org_id AND i.device_id = d.device_id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                let org: Uuid = r.try_get("org_id")?;
                let device: String = r.try_get("device_id")?;
                Ok((
                    r.try_get("node_id")?,
                    CloudIdentity {
                        key: format!("{org}:{device}"),
                        serial: r.try_get("serial")?,
                    },
                ))
            })
            .collect()
    }

    /// The organizations at least one node belongs to.
    pub async fn orgs_with_nodes(&self) -> anyhow::Result<HashSet<Uuid>> {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT org_id FROM cloud_devices")
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.into_iter().collect())
    }

    /// The organization's monitored devices, as a collect job names them.
    pub async fn device_refs(&self, org: Uuid) -> anyhow::Result<Vec<CloudDeviceRef>> {
        let rows = sqlx::query(
            "SELECT d.node_id, COALESCE(i.mac, d.device_id) AS key \
             FROM cloud_devices d \
             LEFT JOIN cloud_inventory i ON i.org_id = d.org_id AND i.device_id = d.device_id \
             WHERE d.org_id = $1 ORDER BY d.device_id",
        )
        .bind(org)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(CloudDeviceRef {
                    key: r.try_get("key")?,
                    node_id: NodeId::from(r.try_get::<Uuid, _>("node_id")?),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn a_binding_is_read_with_and_without_the_listing_that_describes_it(pool: PgPool) {
        let credential = yagra_base::pgtest::credential(&pool, "token", "mist_api").await;
        let org = Uuid::from_u128(0xACE);
        sqlx::query(
            "INSERT INTO cloud_orgs (id, provider, org_id, name, api_host, credential_id) \
             VALUES ($1, 'mist', 'org-1', 'Example', 'api.mist.com', $2)",
        )
        .bind(org)
        .bind(credential)
        .execute(&pool)
        .await
        .expect("organization");
        let listed = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let unlisted = yagra_base::pgtest::node(&pool, "sw-02", 2, None).await;
        let stranger = yagra_base::pgtest::node(&pool, "sw-03", 3, None).await;
        for (node, device) in [(listed, "dev-1"), (unlisted, "dev-2")] {
            sqlx::query(
                "INSERT INTO cloud_devices (node_id, org_id, device_id) VALUES ($1, $2, $3)",
            )
            .bind(node)
            .bind(org)
            .bind(device)
            .execute(&pool)
            .await
            .expect("bind");
        }
        sqlx::query(
            "INSERT INTO cloud_inventory (org_id, device_id, name, kind, mac, serial, site_id) \
             VALUES ($1, 'dev-1', 'sw-01', 'switch', '02:00:00:00:00:01', 'SN-1', 's-1')",
        )
        .bind(org)
        .execute(&pool)
        .await
        .expect("listing");
        sqlx::query("INSERT INTO cloud_sites (org_id, site_id, name) VALUES ($1, 's-1', 'site-a')")
            .bind(org)
            .execute(&pool)
            .await
            .expect("site");

        let repo = CloudDeviceRepo::new(pool);
        assert_eq!(
            repo.node_ids().await.expect("ids"),
            HashSet::from([listed, unlisted])
        );
        assert_eq!(
            repo.orgs_with_nodes().await.expect("orgs"),
            HashSet::from([org])
        );
        let bindings = repo
            .bindings(&[listed, unlisted, stranger])
            .await
            .expect("bindings");
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings[&listed].kind, Some(CloudDeviceKind::Switch));
        assert_eq!(bindings[&unlisted].kind, None);
        assert_eq!(bindings[&unlisted].provider, Some(CloudProvider::Mist));
        let identities = repo.identities().await.expect("identities");
        assert_eq!(identities[&listed].serial.as_deref(), Some("SN-1"));
        assert_ne!(identities[&listed].key, identities[&unlisted].key);
        let (site, serial) = repo.site(listed).await.expect("read").expect("a device");
        assert_eq!((site.org_id, site.org_name.as_str()), (org, "Example"));
        assert_eq!(site.site_name.as_deref(), Some("site-a"));
        assert_eq!(serial.as_deref(), Some("SN-1"));
        let (site, serial) = repo.site(unlisted).await.expect("read").expect("a device");
        assert_eq!((site.site_name, serial), (None, None));
        assert_eq!(repo.site(stranger).await.expect("read"), None);
        let refs = repo.device_refs(org).await.expect("refs");
        let keys: Vec<&str> = refs.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["02:00:00:00:00:01", "dev-2"]);
    }
}
