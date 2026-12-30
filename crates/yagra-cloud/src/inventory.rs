// SPDX-License-Identifier: AGPL-3.0-only
//! What a cloud service says an organization holds, kept between syncs (ADR-299): the sites and
//! devices, and the diff that turns one complete listing into rows.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use yagra_base::device_import::state::{classify, usable_address, DeviceFacts, DeviceState};
use yagra_common::cloud::CloudDeviceKind;
use yagra_transport::{CloudListedDevice, CloudSiteInfo};

/// Rows per statement: a first sync writes every device, and a row at a time would be as many
/// round trips inside one transaction.
const WRITE_CHUNK: usize = 5_000;

/// What the listing says a device is — the part that is compared with what is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub name: String,
    /// The service's word.
    pub kind: String,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub mac: Option<String>,
    pub site_id: Option<String>,
    pub address: Option<IpAddr>,
}

/// One listed device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenDevice {
    pub device_id: String,
    pub described: Described,
    pub online: bool,
}

/// One stored device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDevice {
    pub device_id: String,
    pub described: Described,
    pub first_online_at: Option<DateTime<Utc>>,
    pub missing_since: Option<DateTime<Utc>>,
}

impl SeenDevice {
    /// `known` is the address already stored for it. The service reports a device's address from
    /// its statistics, which may leave out one that has been silent for long: no address reported is
    /// not a new one.
    fn from_listing(d: &CloudListedDevice, known: Option<IpAddr>) -> Self {
        Self {
            device_id: d.id.clone(),
            described: Described {
                name: d.name.clone(),
                kind: d
                    .kind
                    .map_or_else(|| d.raw_kind.clone(), |k| k.as_str().to_owned()),
                model: d.model.clone(),
                serial: d.serial.clone(),
                mac: d.mac.clone(),
                site_id: d.site_id.clone(),
                address: d.address.as_deref().and_then(usable_address).or(known),
            },
            online: d.connected,
        }
    }
}

/// What a device's node is called: the service's name for it, or — for one nobody named — what
/// identifies it. One function for the import and for [`plan_follow`], which recognises a rename by
/// comparing the node's name with what this gave it.
#[must_use]
pub fn node_name_for(d: &Described) -> &str {
    [Some(d.name.as_str()), d.serial.as_deref(), d.mac.as_deref()]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("unnamed")
}

/// A device's node as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundNode {
    pub name: String,
    pub address: IpAddr,
}

/// What a node takes from the service. At least one field is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeFollow {
    pub device_id: String,
    /// `(from, to)`, applied only while the node is still called `from`.
    pub rename: Option<(String, String)>,
    pub address: Option<IpAddr>,
}

/// What `node` takes from this listing (Meraki's rule, ADR-164 decision 14). The address is compared
/// with the node's own. The name follows a change on the service's side, and only while the node
/// carries the name the last one gave it: any other name is an operator's. The folder never follows.
fn plan_follow(
    row: Option<&StoredDevice>,
    seen: &SeenDevice,
    node: &BoundNode,
) -> Option<NodeFollow> {
    let rename = row.and_then(|r| {
        let (from, to) = (node_name_for(&r.described), node_name_for(&seen.described));
        (from != to && node.name == from).then(|| (from.to_owned(), to.to_owned()))
    });
    let address = seen.described.address.filter(|a| *a != node.address);
    (rename.is_some() || address.is_some()).then(|| NodeFollow {
        device_id: seen.device_id.clone(),
        rename,
        address,
    })
}

/// What one complete listing changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncPlan {
    /// Devices whose row is new, or no longer says what the listing says.
    pub writes: Vec<SeenDevice>,
    /// Devices stored and listed last time, and not listed now.
    pub newly_missing: Vec<String>,
    /// What nodes take from it.
    pub follows: Vec<NodeFollow>,
}

/// What [`CloudInventoryRepo::apply`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Applied {
    pub rows: u64,
    pub followed: u32,
}

/// Compare a complete listing with what is stored, and with the nodes there are (`bound`, by device
/// id). Pure.
///
/// A device found again unchanged is not written: this runs every few minutes for as long as the
/// organization is here.
#[must_use]
pub fn plan_sync(
    stored: &[StoredDevice],
    listed: &[CloudListedDevice],
    bound: &HashMap<String, BoundNode>,
) -> SyncPlan {
    let by_id: HashMap<&str, &StoredDevice> =
        stored.iter().map(|r| (r.device_id.as_str(), r)).collect();
    let mut plan = SyncPlan::default();
    let mut ids: HashSet<&str> = HashSet::new();
    for d in listed {
        if !ids.insert(&d.id) {
            continue;
        }
        let row = by_id.get(d.id.as_str()).copied();
        let seen = SeenDevice::from_listing(d, row.and_then(|r| r.described.address));
        let unchanged = row.is_some_and(|r| {
            r.described == seen.described
                && r.missing_since.is_none()
                && (r.first_online_at.is_some() || !seen.online)
        });
        if let Some(node) = bound.get(&d.id) {
            plan.follows.extend(plan_follow(row, &seen, node));
        }
        if !unchanged {
            plan.writes.push(seen);
        }
    }
    plan.newly_missing = stored
        .iter()
        .filter(|r| r.missing_since.is_none() && !ids.contains(r.device_id.as_str()))
        .map(|r| r.device_id.clone())
        .collect();
    plan
}

/// How many of an organization's devices are in each state an operator is told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CloudDeviceCounts {
    /// Devices the service lists.
    pub seen: u32,
    /// Of those, the ones that are nodes.
    pub monitored: u32,
    /// Nodes whose device the service no longer lists.
    pub missing: u32,
}

impl CloudDeviceCounts {
    fn add(&mut self, state: DeviceState) {
        match state {
            DeviceState::Monitored => {
                self.seen += 1;
                self.monitored += 1;
            }
            DeviceState::New | DeviceState::NeverOnline | DeviceState::Deleted => self.seen += 1,
            DeviceState::Missing => self.missing += 1,
        }
    }
}

/// One device as the API lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    pub device_id: String,
    pub described: Described,
    pub site_name: Option<String>,
    pub state: DeviceState,
    pub node_id: Option<Uuid>,
    pub first_seen_at: DateTime<Utc>,
    pub first_online_at: Option<DateTime<Utc>>,
}

impl DeviceRecord {
    /// What it is, or `None` for a word this build does not know.
    #[must_use]
    pub fn kind(&self) -> Option<CloudDeviceKind> {
        CloudDeviceKind::from_token(&self.described.kind)
    }
}

/// PostgreSQL-backed store for `cloud_sites` and `cloud_inventory`.
pub struct CloudInventoryRepo {
    pool: PgPool,
}

fn described(r: &sqlx::postgres::PgRow) -> anyhow::Result<Described> {
    Ok(Described {
        name: r.try_get("name")?,
        kind: r.try_get("kind")?,
        model: r.try_get("model")?,
        serial: r.try_get("serial")?,
        mac: r.try_get("mac")?,
        site_id: r.try_get("site_id")?,
        address: r
            .try_get::<Option<String>, _>("address")?
            .as_deref()
            .and_then(usable_address),
    })
}

fn state_of(r: &sqlx::postgres::PgRow) -> anyhow::Result<Option<DeviceState>> {
    let present = |column: &str| -> anyhow::Result<bool> {
        Ok(r.try_get::<Option<DateTime<Utc>>, _>(column)?.is_some())
    };
    Ok(classify(DeviceFacts {
        has_node: r.try_get::<Option<Uuid>, _>("node_id")?.is_some(),
        missing: present("missing_since")?,
        was_imported: present("imported_at")?,
        seen_online: present("first_online_at")?,
    }))
}

impl CloudInventoryRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn stored(&self, org: Uuid) -> anyhow::Result<Vec<StoredDevice>> {
        let rows = sqlx::query(
            "SELECT device_id, name, kind, model, serial, mac, site_id, address, \
                    first_online_at, missing_since \
             FROM cloud_inventory WHERE org_id = $1",
        )
        .bind(org)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(StoredDevice {
                    device_id: r.try_get("device_id")?,
                    described: described(r)?,
                    first_online_at: r.try_get("first_online_at")?,
                    missing_since: r.try_get("missing_since")?,
                })
            })
            .collect()
    }

    /// The organization's nodes, by the device each one is.
    pub async fn bound(&self, org: Uuid) -> anyhow::Result<HashMap<String, BoundNode>> {
        let rows = sqlx::query(
            "SELECT d.device_id, n.name, host(n.address) AS address \
             FROM cloud_devices d JOIN nodes n ON n.id = d.node_id WHERE d.org_id = $1",
        )
        .bind(org)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok((
                    r.try_get("device_id")?,
                    BoundNode {
                        name: r.try_get("name")?,
                        address: r.try_get::<String, _>("address")?.parse()?,
                    },
                ))
            })
            .collect()
    }

    /// Write one complete listing: the sites as they are, the devices the plan names, and what nodes
    /// take from them.
    ///
    /// 🚨 In one transaction: a rename is recognised against the name stored here, so rows written
    /// without their follows would be a rename no later sync sees.
    pub async fn apply(
        &self,
        org: Uuid,
        sites: &[CloudSiteInfo],
        plan: &SyncPlan,
    ) -> anyhow::Result<Applied> {
        let mut touched = 0u64;
        let mut tx = self.pool.begin().await?;
        let ids: Vec<&str> = sites.iter().map(|s| s.id.as_str()).collect();
        let names: Vec<&str> = sites.iter().map(|s| s.name.as_str()).collect();
        // The `WHERE` is what makes an unchanged site no write at all.
        touched += sqlx::query(
            "INSERT INTO cloud_sites (org_id, site_id, name) \
             SELECT DISTINCT ON (s.site_id) $1, s.site_id, s.name \
             FROM unnest($2::text[], $3::text[]) AS s(site_id, name) \
             ON CONFLICT (org_id, site_id) DO UPDATE SET name = EXCLUDED.name \
             WHERE cloud_sites.name IS DISTINCT FROM EXCLUDED.name",
        )
        .bind(org)
        .bind(&ids)
        .bind(&names)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        touched += sqlx::query("DELETE FROM cloud_sites WHERE org_id = $1 AND site_id <> ALL($2)")
            .bind(org)
            .bind(&ids)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        for rows in plan.writes.chunks(WRITE_CHUNK) {
            fn column<'a, T>(rows: &'a [SeenDevice], of: impl Fn(&'a SeenDevice) -> T) -> Vec<T> {
                rows.iter().map(of).collect()
            }
            touched += sqlx::query(
                "INSERT INTO cloud_inventory \
                   (org_id, device_id, name, kind, model, serial, mac, site_id, address, \
                    first_online_at) \
                 SELECT $1, w.device_id, w.name, w.kind, w.model, w.serial, w.mac, w.site_id, \
                        w.address, CASE WHEN w.online THEN now() END \
                 FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[], \
                             $7::text[], $8::text[], $9::text[], $10::bool[]) \
                   AS w(device_id, name, kind, model, serial, mac, site_id, address, online) \
                 ON CONFLICT (org_id, device_id) DO UPDATE SET \
                   name = EXCLUDED.name, kind = EXCLUDED.kind, model = EXCLUDED.model, \
                   serial = EXCLUDED.serial, mac = EXCLUDED.mac, site_id = EXCLUDED.site_id, \
                   address = EXCLUDED.address, missing_since = NULL, \
                   first_online_at = \
                     COALESCE(cloud_inventory.first_online_at, EXCLUDED.first_online_at)",
            )
            .bind(org)
            .bind(column(rows, |d| d.device_id.as_str()))
            .bind(column(rows, |d| d.described.name.as_str()))
            .bind(column(rows, |d| d.described.kind.as_str()))
            .bind(column(rows, |d| d.described.model.as_deref()))
            .bind(column(rows, |d| d.described.serial.as_deref()))
            .bind(column(rows, |d| d.described.mac.as_deref()))
            .bind(column(rows, |d| d.described.site_id.as_deref()))
            .bind(column(rows, |d| d.described.address.map(|a| a.to_string())))
            .bind(column(rows, |d| d.online))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        if !plan.newly_missing.is_empty() {
            touched += sqlx::query(
                "UPDATE cloud_inventory SET missing_since = now() \
                 WHERE org_id = $1 AND device_id = ANY($2) AND missing_since IS NULL",
            )
            .bind(org)
            .bind(&plan.newly_missing)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        let mut followed = 0u32;
        for f in &plan.follows {
            let mut changed = 0u64;
            if let Some((from, to)) = &f.rename {
                changed += sqlx::query(
                    "UPDATE nodes SET name = $3, updated_at = now() FROM cloud_devices d \
                     WHERE d.org_id = $1 AND d.device_id = $2 AND nodes.id = d.node_id \
                       AND nodes.name = $4",
                )
                .bind(org)
                .bind(&f.device_id)
                .bind(to)
                .bind(from)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            if let Some(address) = f.address {
                changed += sqlx::query(
                    "UPDATE nodes SET address = $3::inet, updated_at = now() FROM cloud_devices d \
                     WHERE d.org_id = $1 AND d.device_id = $2 AND nodes.id = d.node_id \
                       AND nodes.address IS DISTINCT FROM $3::inet",
                )
                .bind(org)
                .bind(&f.device_id)
                .bind(address.to_string())
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            followed += u32::from(changed > 0);
        }
        tx.commit().await?;
        Ok(Applied {
            rows: touched,
            followed,
        })
    }

    /// An organization's devices, as the API lists them. Rows [`classify`] declines are left out.
    pub async fn devices(&self, org: Uuid) -> anyhow::Result<Vec<DeviceRecord>> {
        let rows = sqlx::query(
            "SELECT i.device_id, i.name, i.kind, i.model, i.serial, i.mac, i.site_id, i.address, \
                    i.first_seen_at, i.first_online_at, i.missing_since, i.imported_at, \
                    d.node_id, s.name AS site_name \
             FROM cloud_inventory i \
             LEFT JOIN cloud_devices d ON d.org_id = i.org_id AND d.device_id = i.device_id \
             LEFT JOIN cloud_sites s ON s.org_id = i.org_id AND s.site_id = i.site_id \
             WHERE i.org_id = $1 \
             ORDER BY i.name, i.device_id",
        )
        .bind(org)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let Some(state) = state_of(r)? else { continue };
            out.push(DeviceRecord {
                device_id: r.try_get("device_id")?,
                described: described(r)?,
                site_name: r.try_get("site_name")?,
                state,
                node_id: r.try_get("node_id")?,
                first_seen_at: r.try_get("first_seen_at")?,
                first_online_at: r.try_get("first_online_at")?,
            });
        }
        Ok(out)
    }

    /// Every organization's counts. Folded through [`classify`], so they are the device list's own.
    pub async fn counts(&self) -> anyhow::Result<HashMap<Uuid, CloudDeviceCounts>> {
        let rows = sqlx::query(
            "SELECT i.org_id, i.first_online_at, i.missing_since, i.imported_at, d.node_id \
             FROM cloud_inventory i \
             LEFT JOIN cloud_devices d ON d.org_id = i.org_id AND d.device_id = i.device_id",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out: HashMap<Uuid, CloudDeviceCounts> = HashMap::new();
        for r in &rows {
            if let Some(state) = state_of(r)? {
                out.entry(r.try_get("org_id")?).or_default().add(state);
            }
        }
        Ok(out)
    }

    /// How many sites each organization has.
    pub async fn site_counts(&self) -> anyhow::Result<HashMap<Uuid, u32>> {
        let rows = sqlx::query("SELECT org_id, count(*) AS n FROM cloud_sites GROUP BY org_id")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| {
                let n: i64 = r.try_get("n")?;
                Ok((r.try_get("org_id")?, u32::try_from(n).unwrap_or(u32::MAX)))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(id: &str, connected: bool) -> CloudListedDevice {
        CloudListedDevice {
            id: id.to_owned(),
            name: format!("ap-{id}"),
            serial: Some(format!("SN-{id}")),
            mac: None,
            model: Some("AP43".to_owned()),
            kind: Some(CloudDeviceKind::AccessPoint),
            raw_kind: "ap".to_owned(),
            site_id: Some("site-a".to_owned()),
            address: Some("192.0.2.1".to_owned()),
            connected,
        }
    }

    fn stored(d: &CloudListedDevice) -> StoredDevice {
        let at = DateTime::from_timestamp(1_800_000_000, 0);
        StoredDevice {
            device_id: d.id.clone(),
            described: SeenDevice::from_listing(d, None).described,
            first_online_at: if d.connected { at } else { None },
            missing_since: None,
        }
    }

    fn plan(stored: &[StoredDevice], listed: &[CloudListedDevice]) -> SyncPlan {
        plan_sync(stored, listed, &HashMap::new())
    }

    fn follow(was: &CloudListedDevice, is: CloudListedDevice, node: &str) -> Option<NodeFollow> {
        let node = BoundNode {
            name: node.to_owned(),
            address: "192.0.2.1".parse().expect("ip"),
        };
        plan_sync(
            &[stored(was)],
            &[is],
            &HashMap::from([(was.id.clone(), node)]),
        )
        .follows
        .pop()
    }

    #[test]
    fn a_node_follows_the_services_name_until_an_operator_gives_it_one() {
        let was = listed("a", true);
        let is = CloudListedDevice {
            name: "lobby".to_owned(),
            ..was.clone()
        };
        let f = follow(&was, is.clone(), "ap-a").expect("a rename");
        assert_eq!(f.rename, Some(("ap-a".to_owned(), "lobby".to_owned())));
        assert_eq!(f.address, None);
        assert_eq!(follow(&was, is, "my name"), None);
        assert_eq!(follow(&was, was.clone(), "my name"), None);
        // Its name taken away: what identifies it is what it is called.
        let nameless = CloudListedDevice {
            name: String::new(),
            ..was.clone()
        };
        let f = follow(&was, nameless, "ap-a").expect("a rename");
        assert_eq!(f.rename, Some(("ap-a".to_owned(), "SN-a".to_owned())));
    }

    #[test]
    fn a_node_follows_an_address_and_never_the_absence_of_one() {
        let was = listed("a", true);
        let to = |address: Option<&str>| CloudListedDevice {
            address: address.map(str::to_owned),
            ..was.clone()
        };
        let moved = follow(&was, to(Some("192.0.2.9")), "ap-a").expect("a move");
        assert_eq!(moved.address, "192.0.2.9".parse().ok());
        assert_eq!(follow(&was, to(None), "ap-a"), None);
    }

    #[test]
    fn an_unchanged_device_is_not_written() {
        let on = listed("a", true);
        let off = CloudListedDevice {
            connected: false,
            ..on.clone()
        };
        assert_eq!(
            plan(&[stored(&on)], std::slice::from_ref(&on)),
            SyncPlan::default()
        );
        // Going offline is the collector's to say, not the inventory's.
        assert_eq!(plan(&[stored(&on)], &[off]), SyncPlan::default());
    }

    #[test]
    fn what_is_written_is_a_change_a_first_connection_or_a_return() {
        let off = listed("a", false);
        let on = listed("a", true);
        assert_eq!(plan(&[], &[off.clone(), off.clone()]).writes.len(), 1);
        assert_eq!(
            plan(&[stored(&off)], std::slice::from_ref(&on))
                .writes
                .len(),
            1
        );
        let renamed = CloudListedDevice {
            name: "lobby".to_owned(),
            ..on.clone()
        };
        assert_eq!(plan(&[stored(&on)], &[renamed]).writes.len(), 1);
        let gone = StoredDevice {
            missing_since: DateTime::from_timestamp(1_800_000_000, 0),
            ..stored(&on)
        };
        assert_eq!(plan(std::slice::from_ref(&gone), &[on]).writes.len(), 1);
        // Marked once, not on every sync after.
        assert_eq!(plan(&[gone], &[]), SyncPlan::default());
        assert_eq!(plan(&[stored(&off)], &[]).newly_missing, ["a"]);
    }

    /// The statistics may stop listing a device that has been off for long.
    #[test]
    fn an_address_no_longer_reported_is_kept() {
        let on = listed("a", true);
        let silent = CloudListedDevice {
            address: None,
            ..on.clone()
        };
        assert_eq!(plan(&[stored(&on)], &[silent]), SyncPlan::default());
    }

    #[test]
    fn a_word_this_build_does_not_know_is_kept_as_it_is() {
        let odd = CloudListedDevice {
            kind: None,
            raw_kind: "mxedge".to_owned(),
            ..listed("a", true)
        };
        assert_eq!(plan(&[], &[odd]).writes[0].described.kind, "mxedge");
    }
}
