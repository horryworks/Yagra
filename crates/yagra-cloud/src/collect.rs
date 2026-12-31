// SPDX-License-Identifier: AGPL-3.0-only
//! Asking each organization's service which of its devices are up, and the **one alert per
//! organization** that says when it does not answer (ADR-299).
//!
//! The rules are Meraki's (`yagra-meraki/src/health.rs` gives the reasons), for a service that needs
//! one read rather than five:
//!
//! * A device keeps its last state while its service is silent. It did not fail.
//! * Three failures in a row raise the alert, and an unanswered collect is one.
//! * It closes on an answer or on the configuration, 🚨 never on silence.
//!
//! What core knows stopped a collect before it was sent (no usable token, no poller that can run it)
//! is counted as a failure too, once per interval: no poller can report it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use yagra_alert::action::AlertSink;
use yagra_alert::engine::{AlertManager, CLOUD_COLLECT_METRIC, ORG_RAISE_AFTER_FAILURES};
use yagra_base::device_import::sync::SyncFailure;
use yagra_base::secrets::CredentialStore;
use yagra_bus::{
    send_collect, CloudCollectCheck, CloudCollectReport, CollectSent, PollJob, SyncBus,
    CLOUD_COLLECT_MAX, COLLECT_LEASE_MARGIN, COLLECT_LONGEST,
};
use yagra_common::clock::now_unix_ms;
use yagra_common::cloud::CloudProvider;

use crate::devices::CloudDeviceRepo;
use crate::{open_saved_token, CloudOrg, CloudOrgRepo};

/// How often the loop looks at what is due and what has been heard.
const TICK: Duration = Duration::from_secs(15);
/// Per request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long after the start "no poller can run it" is not yet a fact: the pollers have to be heard
/// first.
const POLLERS_HEARD_AFTER: Duration = Duration::from_secs(90);

/// How many devices a collect is given a second for, once an organization needs more than the time
/// every one gets. A service that grants 100 a page is then given four seconds a page.
const DEVICES_A_SECOND: usize = 25;
/// The part of a token's hourly allowance used here. The rest is for whatever else uses the token.
const ALLOWANCE_USED: f64 = 0.8;

/// How long the poller may read an organization of this many devices, in seconds.
fn budget_secs(devices: usize) -> u32 {
    let secs = u64::try_from(devices / DEVICES_A_SECOND).unwrap_or(u64::MAX);
    let secs = secs.clamp(CLOUD_COLLECT_MAX.as_secs(), COLLECT_LONGEST.as_secs());
    u32::try_from(secs).unwrap_or(u32::MAX)
}

/// How often each organization is read when its token's allowance does not last at the interval it
/// was set to, in seconds. One that is not named is read at its own. Pure.
///
/// Organizations under one token share one allowance, **each in equal part**: one that needs less
/// than its part is read as set and leaves the rest to the others, so a large organization never
/// slows a small one down. `spent` is the requests one read of an organization took, last time. A
/// poller reports it, so however large it is, no organization is read less often than the longest
/// interval one can be set to.
fn slowed(orgs: &[&CloudOrg], spent: impl Fn(Uuid) -> u32) -> HashMap<Uuid, u32> {
    let mut by_token: HashMap<Uuid, Vec<&CloudOrg>> = HashMap::new();
    for org in orgs {
        by_token.entry(org.credential_id).or_default().push(org);
    }
    let mut out = HashMap::new();
    for shared in by_token.into_values() {
        let limit = shared.iter().filter_map(|o| o.usage).map(|u| u.limit).min();
        let Some(limit) = limit.filter(|l| *l > 0) else {
            continue;
        };
        let mut needs: Vec<(&CloudOrg, f64)> = shared
            .into_iter()
            .map(|o| {
                let an_hour = f64::from(spent(o.id)) * 3600.0 / f64::from(o.interval_secs.max(1));
                (o, an_hour)
            })
            .collect();
        // The least first: what it leaves is there to divide among those that need more.
        needs.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut left = f64::from(limit) * ALLOWANCE_USED;
        let mut waiting = needs.len();
        for (org, need) in needs {
            #[allow(clippy::cast_precision_loss)]
            let part = left / waiting as f64;
            waiting -= 1;
            if need <= part {
                left -= need;
                continue;
            }
            left -= part;
            // A float cast saturates, which here is "never".
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let secs = (f64::from(org.interval_secs) * (need / part)).ceil() as u32;
            out.insert(
                org.id,
                secs.min((*crate::INTERVAL_SECS.end()).max(org.interval_secs)),
            );
        }
    }
    out
}

/// A run of failed collects, as `cloud_orgs.collect_failure` keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = CloudCollectFailure)]
pub struct CollectFailure {
    /// Why the most recent one failed.
    #[serde(deserialize_with = "stored_reason")]
    pub reason: SyncFailure,
    /// When the first of the run failed.
    pub since_unix_ms: i64,
    /// How many in a row.
    pub failures: u32,
}

/// A reason only a newer core knows is still a failure, never none.
fn stored_reason<'de, D: serde::Deserializer<'de>>(d: D) -> Result<SyncFailure, D::Error> {
    Ok(SyncFailure::from_stored(&String::deserialize(d)?))
}

/// How an organization's collects have been ending. No entry is "not heard yet", which is neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heard {
    Answered,
    Failing(CollectFailure),
}

#[derive(Debug, Clone, Copy)]
struct Flight {
    job: Uuid,
    deadline: Instant,
}

/// Which collects are out, and how they have been ending. Written by the result ingest, so it does
/// no I/O.
#[derive(Default)]
pub struct CloudCollects {
    flights: Mutex<HashMap<Uuid, Flight>>,
    heard: Mutex<HashMap<Uuid, Heard>>,
    spent: Mutex<HashMap<Uuid, Spent>>,
    slowed: Mutex<HashMap<Uuid, u32>>,
}

/// The requests one organization's reads took, last time. Zero is "not known".
#[derive(Debug, Clone, Copy, Default)]
struct Spent {
    collect: u32,
    sync: u32,
}

impl CloudCollects {
    /// Read one collect's report off the bus. A reason this build does not know still counts as a
    /// failure.
    pub fn record_report(&self, job: Uuid, report: &CloudCollectReport, at_unix_ms: i64) {
        let asked = {
            let mut flights = self.flights.lock().expect("cloud flights poisoned");
            let asked = flights.get(&report.org).is_some_and(|f| f.job == job);
            if asked {
                flights.remove(&report.org);
            }
            asked
        };
        // Only an answer to the read that is out: this number decides when the next one is sent.
        if asked && report.requests > 0 {
            let mut spent = self.spent.lock().expect("cloud requests poisoned");
            let whole = &mut spent.entry(report.org).or_default().collect;
            // A read that failed stopped part way, so a whole one takes at least as many.
            *whole = match report.failure {
                Some(_) => report.requests.max(*whole),
                None => report.requests,
            };
        }
        match report.failure.as_deref() {
            None => {
                self.heard
                    .lock()
                    .expect("cloud collects poisoned")
                    .insert(report.org, Heard::Answered);
            }
            Some(token) => {
                self.record_failed(report.org, SyncFailure::from_stored(token), at_unix_ms);
            }
        }
    }

    fn record_failed(&self, org: Uuid, reason: SyncFailure, at_unix_ms: i64) {
        let mut heard = self.heard.lock().expect("cloud collects poisoned");
        let (since_unix_ms, failures) = match heard.get(&org) {
            Some(Heard::Failing(f)) => (f.since_unix_ms, f.failures),
            Some(Heard::Answered) | None => (at_unix_ms, 0),
        };
        heard.insert(
            org,
            Heard::Failing(CollectFailure {
                reason,
                since_unix_ms,
                failures: failures.saturating_add(1),
            }),
        );
    }

    /// How many requests a sync took, which are the same token's.
    pub fn record_sync_requests(&self, org: Uuid, requests: u32) {
        let mut spent = self.spent.lock().expect("cloud requests poisoned");
        spent.entry(org).or_default().sync = requests;
    }

    /// How often `org` is read, when that is less often than it is set to: its token's allowance
    /// would not last.
    #[must_use]
    pub fn slowed_to(&self, org: Uuid) -> Option<u32> {
        let slowed = self.slowed.lock().expect("cloud intervals poisoned");
        slowed.get(&org).copied()
    }

    /// Work the intervals out again. Both reads of an organization run at one interval.
    fn pace(&self, orgs: &[&CloudOrg]) {
        let next = {
            let mut spent = self.spent.lock().expect("cloud requests poisoned");
            spent.retain(|id, _| orgs.iter().any(|o| o.id == *id));
            slowed(orgs, |id| {
                let s = spent.get(&id).copied().unwrap_or_default();
                s.collect.saturating_add(s.sync)
            })
        };
        let mut now = self.slowed.lock().expect("cloud intervals poisoned");
        if *now != next {
            tracing::info!(slowed = ?next, "cloud: reading intervals changed to fit the API allowance");
            *now = next;
        }
    }

    fn get(&self, org: Uuid) -> Option<Heard> {
        self.heard
            .lock()
            .expect("cloud collects poisoned")
            .get(&org)
            .copied()
    }

    fn is_out(&self, org: Uuid) -> bool {
        self.flights
            .lock()
            .expect("cloud flights poisoned")
            .contains_key(&org)
    }

    fn sent(&self, org: Uuid, job: Uuid, deadline: Instant) {
        self.flights
            .lock()
            .expect("cloud flights poisoned")
            .insert(org, Flight { job, deadline });
    }

    fn unsent(&self, org: Uuid) {
        self.flights
            .lock()
            .expect("cloud flights poisoned")
            .remove(&org);
    }

    /// The organizations whose collect was never answered. Each is returned once.
    fn take_unanswered(&self, now: Instant) -> Vec<Uuid> {
        let mut flights = self.flights.lock().expect("cloud flights poisoned");
        let late: Vec<Uuid> = flights
            .iter()
            .filter(|(_, f)| f.deadline <= now)
            .map(|(org, _)| *org)
            .collect();
        flights.retain(|org, _| !late.contains(org));
        late
    }

    /// Forget every organization that is not collected: what was counted before a pause is not
    /// evidence about the collects after it.
    fn retain(&self, collected: &HashSet<Uuid>) {
        self.heard
            .lock()
            .expect("cloud collects poisoned")
            .retain(|org, _| collected.contains(org));
        self.flights
            .lock()
            .expect("cloud flights poisoned")
            .retain(|org, _| collected.contains(org));
    }
}

/// When each organization is next due.
#[derive(Default)]
struct Schedule {
    sent: HashMap<Uuid, Instant>,
    /// When core last counted a failure of its own.
    counted: HashMap<Uuid, Instant>,
}

impl Schedule {
    fn due(&self, org: Uuid, every: Duration, now: Instant) -> bool {
        self.sent
            .get(&org)
            .is_none_or(|&at| now.duration_since(at) >= every)
    }

    /// Whether a failure that kept a collect from being sent counts now. The organization stays due,
    /// so a repaired token is picked up at the next tick, and the failures are counted at the rate
    /// of collects that were sent and failed.
    fn count(&mut self, org: Uuid, every: Duration, now: Instant) -> bool {
        let due = self
            .counted
            .get(&org)
            .is_none_or(|&at| now.duration_since(at) >= every);
        if due {
            self.counted.insert(org, now);
        }
        due
    }

    fn retain(&mut self, collected: &HashSet<Uuid>) {
        self.sent.retain(|org, _| collected.contains(org));
        self.counted.retain(|org, _| collected.contains(org));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transition {
    Raise(Uuid, CollectFailure),
    Resolve(Uuid),
}

/// Move the alerts. `raised` is which are open. Pure.
fn decide(
    raised: &mut HashSet<Uuid>,
    collected: &HashSet<Uuid>,
    heard: impl Fn(Uuid) -> Option<Heard>,
) -> Vec<Transition> {
    let mut out: Vec<Transition> = raised
        .iter()
        .filter(|org| !collected.contains(org) || heard(**org) == Some(Heard::Answered))
        .map(|org| Transition::Resolve(*org))
        .collect();
    out.extend(collected.iter().filter_map(|org| match heard(*org) {
        Some(Heard::Failing(f))
            if f.failures >= ORG_RAISE_AFTER_FAILURES && !raised.contains(org) =>
        {
            Some(Transition::Raise(*org, f))
        }
        _ => None,
    }));
    for t in &out {
        match t {
            Transition::Raise(org, _) => raised.insert(*org),
            Transition::Resolve(org) => raised.remove(org),
        };
    }
    out
}

/// What the row should say. One nothing has been heard about keeps what it says: after a restart that
/// is every one.
fn row_failure(
    stored: Option<CollectFailure>,
    collected: bool,
    heard: Option<Heard>,
) -> Option<CollectFailure> {
    match heard {
        _ if !collected => None,
        Some(Heard::Answered) => None,
        Some(Heard::Failing(f)) => Some(f),
        None => stored,
    }
}

/// What the loop reads and publishes through.
pub struct CloudCollector {
    pub orgs: Arc<CloudOrgRepo>,
    pub devices: Arc<CloudDeviceRepo>,
    pub creds: Arc<CredentialStore>,
    pub bus: Arc<dyn SyncBus>,
    pub collects: Arc<CloudCollects>,
    /// The poller pool collects are sent to.
    pub pool: String,
    /// Whether every live poller of that pool can ask this service.
    pub pollers_can: Arc<dyn Fn(CloudProvider) -> bool + Send + Sync>,
    /// One live poller of that pool that can also put a list sent in parts together.
    pub pick_poller: Arc<dyn Fn(CloudProvider) -> Option<String> + Send + Sync>,
    pub alerts: Arc<AlertManager>,
    pub sink: Arc<dyn AlertSink>,
}

impl CloudCollector {
    /// Send one organization's collect. The error is a reason no poller can report.
    async fn send(&self, org: &CloudOrg, now: Instant) -> Result<(), SyncFailure> {
        if !(self.pollers_can)(org.provider) {
            return Err(SyncFailure::NoPoller);
        }
        let devices = self.devices.device_refs(org.id).await.map_err(|e| {
            tracing::warn!(org = %org.id, error = %e, "cloud collect: reading the devices failed");
            SyncFailure::Internal
        })?;
        let token = open_saved_token(&self.creds, org.credential_id, org.provider)
            .await
            .map_err(|_| SyncFailure::Credential)?;
        let count = devices.len();
        let check = CloudCollectCheck {
            org: org.id,
            provider: org.provider,
            api_host: org.api_host.clone(),
            org_id: org.org_id.clone(),
            token,
            devices,
            timeout_ms: u32::try_from(REQUEST_TIMEOUT.as_millis()).unwrap_or(u32::MAX),
            budget_secs: budget_secs(count),
        };
        // Longer than the poller may read, so a slow one has answered before the next is sent.
        let lease = check.budget() + COLLECT_LEASE_MARGIN;
        let job = PollJob::cloud_collect(Uuid::new_v4(), check, org.interval_secs);
        // Before the publish: the answer may be read before it returns.
        self.collects.sent(org.id, job.job_id, now + lease);
        let pick = || (self.pick_poller)(org.provider);
        match send_collect(self.bus.as_ref(), &self.pool, job, pick).await {
            Ok(CollectSent::Whole | CollectSent::Parts(_)) => {}
            Ok(CollectSent::NoPoller) => {
                self.collects.unsent(org.id);
                return Err(SyncFailure::NoPoller);
            }
            Err(e) => {
                self.collects.unsent(org.id);
                tracing::error!(org = %org.id, devices = count, error = %e, "cloud collect: publish failed");
                return Err(SyncFailure::Internal);
            }
        }
        metrics::counter!(
            "yagra_cloud_collects_dispatched_total",
            "provider" => org.provider.as_str()
        )
        .increment(1);
        Ok(())
    }

    async fn round(
        &self,
        schedule: &mut Schedule,
        raised: &mut HashSet<Uuid>,
        pollers_heard: bool,
    ) -> anyhow::Result<()> {
        // 🚨 A failed read decides nothing: an empty list would close every alert as "gone".
        let orgs = self.orgs.list().await?;
        let monitored = self.devices.orgs_with_nodes().await?;
        let collected: HashSet<Uuid> = orgs
            .iter()
            .filter(|o| o.enabled && monitored.contains(&o.id))
            .map(|o| o.id)
            .collect();
        self.collects.retain(&collected);
        let read: Vec<&CloudOrg> = orgs.iter().filter(|o| o.enabled).collect();
        self.collects.pace(&read);
        schedule.retain(&collected);
        let now = Instant::now();
        for org in self.collects.take_unanswered(now) {
            tracing::warn!(%org, "cloud collect was never answered");
            self.collects
                .record_failed(org, SyncFailure::NoAnswer, now_unix_ms());
        }

        for org in orgs.iter().filter(|o| collected.contains(&o.id)) {
            let every = self.collects.slowed_to(org.id).unwrap_or(org.interval_secs);
            let every = Duration::from_secs(u64::from(every));
            if self.collects.is_out(org.id) || !schedule.due(org.id, every, now) {
                continue;
            }
            match self.send(org, now).await {
                Ok(()) => {
                    schedule.sent.insert(org.id, now);
                    schedule.counted.remove(&org.id);
                }
                Err(SyncFailure::NoPoller) if !pollers_heard => {}
                Err(why) => {
                    if schedule.count(org.id, every, now) {
                        tracing::warn!(org = %org.id, reason = why.as_str(), "cloud collect not sent");
                        self.collects.record_failed(org.id, why, now_unix_ms());
                    }
                }
            }
        }

        for transition in decide(raised, &collected, |org| self.collects.get(org)) {
            let action = match transition {
                Transition::Raise(org, f) => {
                    tracing::warn!(
                        %org, reason = f.reason.as_str(), failures = f.failures,
                        "a cloud service is not answering for this organization"
                    );
                    self.alerts
                        .raise_cloud_collect_alert(org, f.failures, now_unix_ms())
                }
                Transition::Resolve(org) => {
                    tracing::info!(%org, "cloud collect alert resolved");
                    self.alerts.resolve_cloud_collect_alert(org)
                }
            };
            if let Some(action) = action {
                self.sink.dispatch(action).await;
            }
        }

        for org in &orgs {
            let heard = self.collects.get(org.id);
            let want = row_failure(org.collect_failure, collected.contains(&org.id), heard);
            if want != org.collect_failure {
                self.orgs.record_collect_failure(org.id, want).await?;
            }
        }
        Ok(())
    }

    /// The loop. 🚨 Leader-only: two cores would ask twice and page twice, and only the leader hears
    /// the results.
    pub async fn run(self) {
        // An alert open from before the restart is this loop's to close.
        let mut raised: HashSet<Uuid> = self
            .alerts
            .active_alerts()
            .iter()
            .filter(|a| a.metric == CLOUD_COLLECT_METRIC)
            .filter_map(|a| a.subject.cloud_org())
            .collect();
        let started = Instant::now();
        let mut schedule = Schedule::default();
        loop {
            tokio::time::sleep(TICK).await;
            let heard = started.elapsed() >= POLLERS_HEARD_AFTER;
            if let Err(e) = self.round(&mut schedule, &mut raised, heard).await {
                tracing::warn!(error = %e, "cloud collect round failed");
            }
        }
    }
}

#[cfg(test)]
mod tests;
