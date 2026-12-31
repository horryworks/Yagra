// SPDX-License-Identifier: AGPL-3.0-only
//! A collect whose list of devices does not fit one bus message (ADR-299 Inc.1, ADR-164 Inc.21).
//!
//! A cloud or Meraki collect names every device of an organization, because the poller holds no
//! inventory. One message carries about thirteen thousand of them. An organization that fits is sent
//! as it always was, one job on its pool's queue; a larger one goes to **one** poller as numbered
//! parts, because a pool's queue would hand each part to a different member.
//!
//! 🚨 Nothing is read from a list with a part missing. A device left out would keep its last state
//! unnoticed, and a Meraki collect whose networks are missing watches **every** network.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use serde::Serialize;
use uuid::Uuid;

use crate::messages::{CheckSpec, CloudDeviceRef, CollectPart, MerakiDeviceRef, PollJob};
use crate::{BusError, SyncBus};

/// The most bytes of JSON one message holds. NATS refuses a payload over 1,048,576.
pub const MAX_MESSAGE_BYTES: usize = 1_000_000;

/// How long a poller waits for the rest of a list after its first part.
pub const PARTS_TIMEOUT: Duration = Duration::from_secs(30);

/// Which way a collect went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectSent {
    /// One job, on the pool's queue.
    Whole,
    /// Parts, to one poller.
    Parts(u32),
    /// It needs parts, and no live poller of the pool can put them together. Nothing was sent.
    NoPoller,
}

/// Send a collect: as one job when it fits, in parts to the poller `pick` names when it does not.
pub async fn send_collect(
    bus: &dyn SyncBus,
    pool: &str,
    job: PollJob,
    pick: impl FnOnce() -> Option<String> + Send,
) -> Result<CollectSent, BusError> {
    if encoded_len(&job) <= MAX_MESSAGE_BYTES {
        bus.publish_job_for_pool(pool, job).await?;
        return Ok(CollectSent::Whole);
    }
    let Some(poller) = pick() else {
        return Ok(CollectSent::NoPoller);
    };
    let parts = split(job, &poller, MAX_MESSAGE_BYTES);
    let total = parts.len();
    for part in parts {
        bus.publish_collect_part(part).await?;
    }
    Ok(CollectSent::Parts(u32::try_from(total).unwrap_or(u32::MAX)))
}

/// The lists a collect carries. At most one of the two device lists is in use.
#[derive(Default)]
struct Lists {
    meraki: Vec<MerakiDeviceRef>,
    networks: Vec<String>,
    cloud: Vec<CloudDeviceRef>,
}

impl Lists {
    fn take(job: &mut PollJob) -> Self {
        let mut lists = Self::default();
        if let CheckSpec::MerakiCollect(check) = &mut job.check {
            lists.meraki = std::mem::take(&mut check.devices);
            lists.networks = std::mem::take(&mut check.network_ids);
        } else if let CheckSpec::CloudCollect(check) = &mut job.check {
            lists.cloud = std::mem::take(&mut check.devices);
        }
        lists
    }

    fn append_to(self, job: &mut PollJob) {
        if let CheckSpec::MerakiCollect(check) = &mut job.check {
            check.devices.extend(self.meraki);
            check.network_ids.extend(self.networks);
        } else if let CheckSpec::CloudCollect(check) = &mut job.check {
            check.devices.extend(self.cloud);
        }
    }
}

/// Fills one part after another, each up to `room` bytes of list.
struct Packer {
    parts: Vec<Lists>,
    used: usize,
    room: usize,
}

impl Packer {
    fn place<T: Serialize>(&mut self, items: Vec<T>, list: fn(&mut Lists) -> &mut Vec<T>) {
        for item in items {
            // The comma after it.
            let size = encoded_len(&item) + 1;
            if self.parts.is_empty() || self.used + size > self.room {
                self.parts.push(Lists::default());
                self.used = 0;
            }
            self.used += size;
            if let Some(part) = self.parts.last_mut() {
                list(part).push(item);
            }
        }
    }
}

/// Cut `job`'s lists into parts of at most `max_bytes` each.
fn split(mut job: PollJob, poller_id: &str, max_bytes: usize) -> Vec<CollectPart> {
    let lists = Lists::take(&mut job);
    let part = |index, total, job| CollectPart {
        poller_id: poller_id.to_owned(),
        index,
        total,
        job,
    };
    // The numbers at their longest, so no part outgrows what was measured.
    let empty = encoded_len(&part(u32::MAX, u32::MAX, job.clone()));
    let mut packer = Packer {
        parts: Vec::new(),
        used: 0,
        room: max_bytes.saturating_sub(empty),
    };
    packer.place(lists.meraki, |l| &mut l.meraki);
    packer.place(lists.networks, |l| &mut l.networks);
    packer.place(lists.cloud, |l| &mut l.cloud);
    let total = u32::try_from(packer.parts.len()).unwrap_or(u32::MAX);
    (0..total)
        .zip(packer.parts)
        .map(|(index, lists)| {
            let mut one = job.clone();
            lists.append_to(&mut one);
            part(index, total, one)
        })
        .collect()
}

fn encoded_len<T: Serialize>(value: &T) -> usize {
    // What cannot be encoded cannot be published either, and the publish says so.
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

struct Pending {
    since: Instant,
    total: u32,
    jobs: BTreeMap<u32, PollJob>,
}

/// Puts the parts of a collect back together, in whatever order they arrive.
#[derive(Default)]
pub struct CollectAssembler {
    pending: HashMap<Uuid, Pending>,
}

impl CollectAssembler {
    /// Take one part. `Some` is the whole job, once every part of it is here.
    pub fn accept(&mut self, part: CollectPart, now: Instant) -> Option<PollJob> {
        let id = part.job.job_id;
        if part.index >= part.total {
            self.pending.remove(&id);
            return None;
        }
        let pending = self.pending.entry(id).or_insert_with(|| Pending {
            since: now,
            total: part.total,
            jobs: BTreeMap::new(),
        });
        if pending.total != part.total {
            self.pending.remove(&id);
            return None;
        }
        pending.jobs.insert(part.index, part.job);
        if pending.jobs.len() < usize::try_from(pending.total).unwrap_or(usize::MAX) {
            return None;
        }
        // Every index is below `total` and there are `total` of them, so none is missing.
        let mut jobs = self.pending.remove(&id)?.jobs.into_values();
        let mut whole = jobs.next()?;
        for mut job in jobs {
            Lists::take(&mut job).append_to(&mut whole);
        }
        Some(whole)
    }

    /// Give up on the lists whose first part came [`PARTS_TIMEOUT`] ago. The jobs dropped.
    pub fn expire(&mut self, now: Instant) -> Vec<Uuid> {
        let late: Vec<Uuid> = self
            .pending
            .iter()
            .filter(|(_, p)| now.saturating_duration_since(p.since) >= PARTS_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in &late {
            self.pending.remove(id);
        }
        late
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CloudCollectCheck, InMemoryBus, MerakiCollectCheck};
    use yagra_common::cloud::CloudProvider;
    use yagra_common::{MerakiTier, NodeId};

    fn node(n: usize) -> NodeId {
        NodeId::from(Uuid::from_u128(u128::MAX - n as u128))
    }

    fn cloud_job(devices: usize) -> PollJob {
        let check = CloudCollectCheck {
            org: Uuid::from_u128(1),
            provider: CloudProvider::Mist,
            api_host: "api.mist.com".to_owned(),
            org_id: "an-org".to_owned(),
            token: "a-token".to_owned(),
            devices: (0..devices)
                .map(|n| CloudDeviceRef {
                    key: format!(
                        "02:00:00:{:02x}:{:02x}:{:02x}",
                        n >> 16,
                        (n >> 8) & 255,
                        n & 255
                    ),
                    node_id: node(n),
                })
                .collect(),
            timeout_ms: 30_000,
            budget_secs: 0,
        };
        PollJob::cloud_collect(Uuid::from_u128(7), check, 300)
    }

    fn meraki_job(devices: usize, networks: usize) -> PollJob {
        let check: MerakiCollectCheck = serde_json::from_value(serde_json::json!({
            "org_id": "1",
            "meraki_org_uuid": Uuid::from_u128(1),
            "tier": MerakiTier::Availability,
            "base_url": "https://api.meraki.com",
            "api_key": "k",
            "devices": (0..devices).map(|n| serde_json::json!({
                "serial": format!("Q2XX-{n:04}-{n:04}"), "node_id": node(n)
            })).collect::<Vec<_>>(),
            "network_ids": (0..networks).map(|n| format!("N_{n:018}")).collect::<Vec<_>>(),
        }))
        .expect("a check");
        PollJob::meraki_collect(Uuid::from_u128(8), check, 300)
    }

    /// Every part fits the bus, and the parts are the job again.
    #[test]
    fn a_hundred_thousand_devices_travel_in_parts_and_come_back_whole() {
        for job in [cloud_job(100_000), meraki_job(100_000, 20_000)] {
            assert!(encoded_len(&job) > MAX_MESSAGE_BYTES);
            let parts = split(job.clone(), "edge-1", MAX_MESSAGE_BYTES);
            assert!(parts.len() > 5, "{}", parts.len());
            for part in &parts {
                assert!(encoded_len(part) <= MAX_MESSAGE_BYTES);
            }
            let mut assembler = CollectAssembler::default();
            let now = Instant::now();
            let last = parts.len() - 1;
            for (n, part) in parts.into_iter().rev().enumerate() {
                let got = assembler.accept(part, now);
                if n < last {
                    assert!(got.is_none(), "whole after {n} parts");
                } else {
                    assert!(got == Some(job.clone()), "not the job that was cut");
                }
            }
            assert!(assembler.pending.is_empty());
        }
    }

    #[test]
    fn a_list_with_a_part_missing_is_dropped_and_never_read() {
        let mut parts = split(cloud_job(1_000), "edge-1", 20_000);
        let late = parts.remove(1);
        let mut assembler = CollectAssembler::default();
        let start = Instant::now();
        for part in parts {
            assert!(assembler.accept(part, start).is_none());
        }
        let almost = start + PARTS_TIMEOUT - Duration::from_millis(1);
        assert!(assembler.expire(almost).is_empty());
        assert_eq!(assembler.expire(start + PARTS_TIMEOUT), [late.job.job_id]);
        assert!(assembler.accept(late, start + PARTS_TIMEOUT).is_none());
    }

    #[test]
    fn parts_that_contradict_each_other_are_not_put_together() {
        let parts = split(cloud_job(1_000), "edge-1", 60_000);
        let mut assembler = CollectAssembler::default();
        let now = Instant::now();
        let mut beyond = parts[0].clone();
        beyond.index = beyond.total;
        assert!(assembler.accept(beyond, now).is_none());
        assert!(assembler.accept(parts[0].clone(), now).is_none());
        let mut other = parts[1].clone();
        other.total += 1;
        assert!(assembler.accept(other, now).is_none());
        assert!(assembler.pending.is_empty());
    }

    #[tokio::test]
    async fn a_list_that_fits_is_one_job_on_the_pool_as_before() {
        let bus = InMemoryBus::new(16);
        let (mut jobs, mut parts) = (bus.subscribe_pool_jobs(), bus.subscribe_collect_parts());
        let job = cloud_job(10_000);
        let sent = send_collect(&bus, "tokyo", job.clone(), || panic!("no poller is picked")).await;
        assert_eq!(sent.unwrap(), CollectSent::Whole);
        assert!(jobs.try_recv().unwrap() == ("tokyo".to_owned(), job));
        assert!(parts.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_list_that_does_not_fit_goes_to_the_one_poller_picked_or_nowhere() {
        let bus = InMemoryBus::new(16);
        let (mut jobs, mut parts) = (bus.subscribe_pool_jobs(), bus.subscribe_collect_parts());
        let sent = send_collect(&bus, "tokyo", cloud_job(20_000), || None).await;
        assert_eq!(sent.unwrap(), CollectSent::NoPoller);
        assert!(jobs.try_recv().is_err() && parts.try_recv().is_err());

        let picked = || Some("edge-1".to_owned());
        let sent = send_collect(&bus, "tokyo", cloud_job(20_000), picked).await;
        assert_eq!(sent.unwrap(), CollectSent::Parts(2));
        for index in 0..2 {
            let part = parts.try_recv().unwrap();
            assert_eq!((part.poller_id.as_str(), part.index), ("edge-1", index));
        }
        assert!(jobs.try_recv().is_err());
    }
}
