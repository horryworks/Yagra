// SPDX-License-Identifier: AGPL-3.0-only
//! Turning an organization's devices into nodes (ADR-299): which ones the sync takes on its own, and
//! the one writer that both the sync and an operator's pick go through.
//!
//! The rules are Meraki's (ADR-164), without the parts that are Meraki's alone.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use yagra_base::device_import::filing::{file_addresses, Filed, Filing};
use yagra_base::device_import::state::DeviceState;
use yagra_base::device_import::write::{ensure_folder, insert_node, DeviceNode};
use yagra_base::groups::{cloud_org_group_id, cloud_site_group_id, GroupRepo};
use yagra_base::repo::NodeRepo;
use yagra_common::cloud::{CloudDeviceKind, CloudProvider};

use crate::inventory::{node_name_for, DeviceRecord};
use crate::CloudOrg;

/// How long a device that has connected waits for the service to report its address. An import files
/// a node once, by its address, and never moves it; a service that reports none must not keep the
/// device out for good.
const ADDRESS_WAIT: TimeDelta = TimeDelta::hours(1);

/// The advisory lock imports of cloud devices are serialised on, held for one transaction. Its own
/// key, for the reason Meraki's is. (The bytes spell `YAGRCLUD`.)
const IMPORT_LOCK_KEY: i64 = 0x5941_4752_434c_5544;

/// Namespace of the node ids an import makes.
const NODE_NS: Uuid = Uuid::from_u128(0x636c_6f75_642d_6e6f_6465_0000_0000_0001);

/// The node a device becomes. From the service's own ids, so an organization removed and added again
/// has the same nodes, and their history.
fn node_id_for(provider: CloudProvider, org_id: &str, device_id: &str) -> Uuid {
    Uuid::new_v5(
        &NODE_NS,
        format!("{}:{org_id}:{device_id}", provider.as_str()).as_bytes(),
    )
}

/// What the sync takes, and what it leaves for now.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AutoPick<'a> {
    pub chosen: Vec<&'a DeviceRecord>,
    /// Devices left out by the organization's `max_devices`. Kept on its row and shown.
    pub over_cap: u32,
    /// Devices whose address the service has not reported yet.
    pub address_pending: u32,
}

/// Whether this build can monitor the device at all.
#[must_use]
pub fn importable(d: &DeviceRecord) -> bool {
    d.kind().is_some()
}

/// The devices the sync imports on its own. Pure.
///
/// One that has connected at least once and was never a node here: that keeps out a spare still in
/// its box, and one an operator deleted. The cap counts every node the organization holds, and
/// devices are taken in the order given, so which ones it leaves out does not change from sync to
/// sync. A device waiting for its address keeps its place under the cap.
#[must_use]
pub fn pick_automatic<'a>(
    devices: &'a [DeviceRecord],
    org: &CloudOrg,
    now: DateTime<Utc>,
) -> AutoPick<'a> {
    let waits = |d: &DeviceRecord| {
        org.file_by_prefix
            && d.described.address.is_none()
            && d.first_online_at.is_some_and(|at| now - at < ADDRESS_WAIT)
    };
    let held = devices.iter().filter(|d| d.node_id.is_some()).count();
    let room = usize::try_from(org.max_devices)
        .unwrap_or(usize::MAX)
        .saturating_sub(held);
    let qualifying: Vec<&DeviceRecord> = devices
        .iter()
        .filter(|d| d.state == DeviceState::New && importable(d))
        .collect();
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let over_cap = count(qualifying.len().saturating_sub(room));
    let (waiting, chosen): (Vec<_>, Vec<_>) =
        qualifying.into_iter().take(room).partition(|d| waits(d));
    AutoPick {
        chosen,
        over_cap,
        address_pending: count(waiting.len()),
    }
}

/// What one import did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportOutcome {
    pub imported: u32,
    pub filed: Filed,
}

/// The one writer.
pub struct CloudImporter {
    pool: PgPool,
    groups: Arc<GroupRepo>,
    nodes: Arc<NodeRepo>,
}

impl CloudImporter {
    #[must_use]
    pub fn new(pool: PgPool, groups: Arc<GroupRepo>, nodes: Arc<NodeRepo>) -> Self {
        Self {
            pool,
            groups,
            nodes,
        }
    }

    /// The built-in profile for a device of this kind, or its role's when an operator removed that.
    /// A failed read leaves the node without one, which an operator can set.
    async fn profile_for(&self, provider: CloudProvider, kind: CloudDeviceKind) -> Option<Uuid> {
        let name = provider.profile_name(kind);
        match self.nodes.profile_id_for_name(name).await {
            Ok(Some(id)) => Some(id),
            _ => self
                .nodes
                .profile_id_for_category(kind.category().as_str())
                .await
                .unwrap_or(None),
        }
    }

    /// Turn devices into nodes, atomically. A device that is a node already, or is of a kind this
    /// build does not know, is skipped.
    ///
    /// Each goes to the folder whose IP range holds its address, otherwise under
    /// `organization ▸ site`; a device with no site goes into the organization's folder. A folder is
    /// made only when something lands in it, and one an operator moved or renamed is left as it is.
    ///
    /// 🚨 `imported_at` is stamped in this transaction: it is what keeps a node an operator deletes
    /// from coming back.
    pub async fn import(
        &self,
        org: &CloudOrg,
        devices: &[&DeviceRecord],
    ) -> anyhow::Result<ImportOutcome> {
        let mut outcome = ImportOutcome::default();
        if devices.is_empty() {
            return Ok(outcome);
        }
        let addresses: Vec<Option<IpAddr>> = devices.iter().map(|d| d.described.address).collect();
        let (filings, _) = file_addresses(&self.groups, &addresses, org.file_by_prefix).await?;
        let mut profiles: HashMap<&str, Option<Uuid>> = HashMap::new();
        for d in devices {
            if let Some(kind) = d.kind() {
                if !profiles.contains_key(kind.as_str()) {
                    let found = self.profile_for(org.provider, kind).await;
                    profiles.insert(kind.as_str(), found);
                }
            }
        }

        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(IMPORT_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        let wanted: Vec<&str> = devices.iter().map(|d| d.device_id.as_str()).collect();
        let mut taken: HashSet<String> = sqlx::query_scalar(
            "SELECT device_id FROM cloud_devices WHERE org_id = $1 AND device_id = ANY($2)",
        )
        .bind(org.id)
        .bind(&wanted)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
        // A folder deleted since the match reads as no match, rather than failing the batch.
        let chosen: Vec<Uuid> = filings.iter().filter_map(Filing::folder).collect();
        let standing: HashSet<Uuid> =
            sqlx::query_scalar("SELECT id FROM node_groups WHERE id = ANY($1)")
                .bind(&chosen)
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();

        let root = cloud_org_group_id(org.id);
        let mut ready: HashSet<Uuid> = HashSet::new();
        let mut created: Vec<&str> = Vec::new();
        for (d, filing) in devices.iter().zip(filings) {
            let Some(kind) = d.kind() else { continue };
            if !taken.insert(d.device_id.clone()) {
                continue;
            }
            let filing = match filing {
                Filing::Matched { folder, .. } if !standing.contains(&folder) => Filing::Unmatched,
                other => other,
            };
            let folder = match filing.folder() {
                Some(folder) => folder,
                None => {
                    if ready.insert(root) {
                        ensure_folder(&mut tx, root, &org.name, "region", None).await?;
                    }
                    match d.described.site_id.as_deref() {
                        Some(site) => {
                            let id = cloud_site_group_id(org.id, site);
                            if ready.insert(id) {
                                let name = d.site_name.as_deref().unwrap_or(site);
                                ensure_folder(&mut tx, id, name, "site", Some(root)).await?;
                            }
                            id
                        }
                        None => root,
                    }
                }
            };
            let node_id = node_id_for(org.provider, &org.org_id, &d.device_id);
            insert_node(
                &mut tx,
                &DeviceNode {
                    id: node_id,
                    name: node_name_for(&d.described),
                    address: d.described.address,
                    profile_id: profiles.get(kind.as_str()).copied().flatten(),
                    vendor: org.provider.vendor(),
                    model: d.described.model.as_deref(),
                    folder,
                },
            )
            .await?;
            sqlx::query(
                "INSERT INTO cloud_devices (node_id, org_id, device_id) VALUES ($1, $2, $3)",
            )
            .bind(node_id)
            .bind(org.id)
            .bind(&d.device_id)
            .execute(&mut *tx)
            .await?;
            outcome.imported += 1;
            outcome.filed.count(&filing);
            created.push(&d.device_id);
        }
        if !created.is_empty() {
            sqlx::query(
                "UPDATE cloud_inventory SET imported_at = COALESCE(imported_at, now()) \
                 WHERE org_id = $1 AND device_id = ANY($2)",
            )
            .bind(org.id)
            .bind(&created)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        if outcome.imported > 0 {
            yagra_base::config_gen::bump();
            metrics::counter!(
                "yagra_cloud_devices_imported_total",
                "provider" => org.provider.as_str()
            )
            .increment(u64::from(outcome.imported));
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::Described;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).expect("in range")
    }

    fn org(max_devices: u32, file_by_prefix: bool) -> CloudOrg {
        CloudOrg {
            max_devices,
            file_by_prefix,
            ..crate::tests::org()
        }
    }

    fn record(id: &str, state: DeviceState) -> DeviceRecord {
        let has_node = matches!(state, DeviceState::Monitored | DeviceState::Missing);
        DeviceRecord {
            device_id: id.to_owned(),
            described: Described {
                name: id.to_owned(),
                kind: "access_point".to_owned(),
                model: None,
                serial: None,
                mac: None,
                site_id: None,
                address: Some("192.0.2.1".parse().expect("ip")),
            },
            site_name: None,
            state,
            node_id: has_node.then(|| Uuid::from_u128(1)),
            first_seen_at: at(0),
            first_online_at: Some(at(0)),
        }
    }

    fn ids(pick: &AutoPick<'_>) -> Vec<String> {
        pick.chosen.iter().map(|d| d.device_id.clone()).collect()
    }

    #[test]
    fn only_a_device_that_connected_and_was_never_a_node_is_picked() {
        use DeviceState as S;
        let mut unknown = record("a kind only a newer build knows", S::New);
        unknown.described.kind = "mxedge".to_owned();
        let devices = [
            record("qualifies", S::New),
            record("in its box", S::NeverOnline),
            record("deleted here", S::Deleted),
            record("a node", S::Monitored),
            record("gone", S::Missing),
            unknown,
        ];
        let pick = pick_automatic(&devices, &org(100, true), at(0));
        assert_eq!(ids(&pick), ["qualifies"]);
        assert_eq!((pick.over_cap, pick.address_pending), (0, 0));
    }

    #[test]
    fn the_cap_counts_the_nodes_there_are_and_says_what_it_left_out() {
        use DeviceState as S;
        let devices = [
            record("node", S::Monitored),
            record("gone", S::Missing),
            record("a", S::New),
            record("b", S::New),
        ];
        let pick = pick_automatic(&devices, &org(3, true), at(0));
        assert_eq!((ids(&pick), pick.over_cap), (vec!["a".to_owned()], 1));
        assert_eq!(pick_automatic(&devices, &org(1, true), at(0)).over_cap, 2);
    }

    /// It would be filed by no address and never moved.
    #[test]
    fn a_device_waits_for_its_address_in_its_place_and_not_for_ever() {
        let mut first = record("a", DeviceState::New);
        first.described.address = None;
        let devices = [first, record("b", DeviceState::New)];
        let pick = pick_automatic(&devices, &org(1, true), at(60));
        assert!(pick.chosen.is_empty());
        assert_eq!((pick.over_cap, pick.address_pending), (1, 1));
        assert_eq!(
            ids(&pick_automatic(&devices, &org(1, true), at(3600))),
            ["a"]
        );
        // Nothing to wait for when no range is asked.
        assert_eq!(
            ids(&pick_automatic(&devices, &org(1, false), at(60))),
            ["a"]
        );
    }
}
