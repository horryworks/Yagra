// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::PgPool;
use yagra_alert::action::NotifyAction;
use yagra_base::secrets::KIND_MIST_API;
use yagra_bus::{CheckSpec, InMemoryBus};

use crate::tests::PAUSED;
use crate::{NewCloudOrg, OrgSettings};

/// Any organization small enough to get the ordinary time.
const LEASE: Duration = Duration::from_secs(600);
const ORG: Uuid = Uuid::from_u128(0xACE);

fn report(failure: Option<&str>) -> CloudCollectReport {
    CloudCollectReport {
        org: ORG,
        failure: failure.map(str::to_owned),
        requests: 0,
    }
}

fn failing(reason: SyncFailure, failures: u32) -> Heard {
    Heard::Failing(CollectFailure {
        reason,
        since_unix_ms: 1,
        failures,
    })
}

/// A reason only a newer core knows is still a failure on the row.
#[test]
fn a_failure_this_core_cannot_name_is_still_one() {
    let row = r#"{"reason":"quota_exhausted","since_unix_ms":7,"failures":2}"#;
    let f: CollectFailure = serde_json::from_str(row).unwrap();
    assert_eq!((f.reason, f.failures), (SyncFailure::Internal, 2));
}

/// A small organization keeps the time every one had, and none is read for longer than a screen
/// shows a value.
#[test]
fn the_time_to_read_follows_the_number_of_devices() {
    assert_eq!(budget_secs(0), 540);
    assert_eq!(budget_secs(10_000), 540);
    assert_eq!(budget_secs(20_000), 800);
    assert_eq!(budget_secs(100_000), 1_800);
}

/// 5,000 requests an hour, of which 4,000 are used here.
#[test]
fn organizations_under_one_token_share_it_and_are_slowed_only_when_it_would_run_out() {
    let org = |id: u128, token: u128, limit: Option<u32>| CloudOrg {
        id: Uuid::from_u128(id),
        credential_id: Uuid::from_u128(token),
        interval_secs: 300,
        usage: limit.map(|limit| yagra_transport::CloudUsage { requests: 0, limit }),
        ..crate::tests::org()
    };
    let (a, b) = (org(1, 1, Some(5_000)), org(2, 1, None));
    let (other, unknown) = (org(3, 2, Some(5_000)), org(4, 3, None));
    let all = [&a, &b, &other, &unknown];
    // Two under one token at 300 each is 7,200 an hour, 1.8 times what may be used.
    let slow = slowed(&all, |_| 300);
    assert_eq!(slow, HashMap::from([(a.id, 540), (b.id, 540)]));
    // Exactly what may be used, and nothing known yet.
    let quiet = slowed(&all, |id| if id == a.id { 333 } else { 0 });
    assert!(quiet.is_empty(), "{quiet:?}");

    // A large one beside a small one (measured on a lab deployment: both were slowed, the small one
    // past the time a screen keeps a value). The small one needs 360 an hour and keeps its interval;
    // the large one gets the 3,640 left and needs 7,200.
    let beside = slowed(&all, |id| match id {
        id if id == a.id => 600,
        id if id == b.id => 30,
        _ => 0,
    });
    assert_eq!(beside, HashMap::from([(a.id, 594)]));
    // Three, where the small one's leavings are divided between the two that need more: 1,820 each.
    let c3 = org(5, 1, None);
    let three = slowed(&[&a, &b, &c3], |id| if id == b.id { 30 } else { 600 });
    assert_eq!(three, HashMap::from([(a.id, 1_187), (c3.id, 1_187)]));

    // However many were reported, an organization is read at least once an hour.
    let most = slowed(&all, |_| u32::MAX);
    assert_eq!(most[&a.id], 3_600);

    let c = CloudCollects::default();
    let read = CloudCollectReport {
        org: a.id,
        requests: 500,
        ..report(None)
    };
    // A number nobody asked for decides nothing.
    c.record_report(Uuid::nil(), &read, 1);
    c.pace(&[&a]);
    assert_eq!(c.slowed_to(a.id), None);
    let job = Uuid::from_u128(1);
    c.sent(a.id, job, Instant::now() + LEASE);
    c.record_report(job, &read, 1);
    c.record_sync_requests(a.id, 1_000);
    c.pace(&[&a]);
    // 1,500 every five minutes is 18,000 an hour: four and a half times too many.
    assert_eq!(c.slowed_to(a.id), Some(1_350));
    // A read that failed stopped part way: it does not say a whole one takes fewer, and does say
    // when one takes more.
    let failed = |requests| CloudCollectReport {
        org: a.id,
        requests,
        ..report(Some("truncated"))
    };
    for (requests, every) in [(3, 1_350), (800, 1_620), (500, 1_620)] {
        c.sent(a.id, job, Instant::now() + LEASE);
        c.record_report(job, &failed(requests), 2);
        c.pace(&[&a]);
        assert_eq!(c.slowed_to(a.id), Some(every), "{requests}");
    }
    c.sent(a.id, job, Instant::now() + LEASE);
    c.record_report(job, &read, 2);
    // A report that names no number says nothing about it.
    c.record_report(
        Uuid::nil(),
        &CloudCollectReport {
            org: a.id,
            ..report(None)
        },
        2,
    );
    c.pace(&[&a]);
    assert_eq!(c.slowed_to(a.id), Some(1_350));
    c.pace(&[]);
    assert_eq!(c.slowed_to(a.id), None);
}

#[test]
fn a_run_of_failures_keeps_its_start_and_an_answer_ends_it() {
    let c = CloudCollects::default();
    assert_eq!(c.get(ORG), None);
    let job = Uuid::from_u128(1);
    c.sent(ORG, job, Instant::now() + LEASE);
    // Another collect's late report does not release this one.
    c.record_report(Uuid::from_u128(2), &report(Some("auth")), 1);
    assert!(c.is_out(ORG));
    c.record_report(job, &report(Some("unreachable")), 9);
    assert!(!c.is_out(ORG));
    assert_eq!(c.get(ORG), Some(failing(SyncFailure::Unreachable, 2)));
    c.record_report(job, &report(Some("a word of a newer poller")), 10);
    let Some(Heard::Failing(f)) = c.get(ORG) else {
        panic!("an unknown reason is still a failure");
    };
    assert_eq!((f.since_unix_ms, f.failures), (1, 3));
    c.record_report(job, &report(None), 11);
    assert_eq!(c.get(ORG), Some(Heard::Answered));
}

#[test]
fn an_unanswered_collect_is_taken_once_and_a_pause_forgets_everything() {
    let c = CloudCollects::default();
    let now = Instant::now();
    c.sent(ORG, Uuid::from_u128(1), now + LEASE);
    assert!(c.take_unanswered(now).is_empty());
    assert_eq!(c.take_unanswered(now + LEASE), [ORG]);
    assert!(c.take_unanswered(now + LEASE).is_empty());
    c.record_failed(ORG, SyncFailure::NoAnswer, 1);
    c.retain(&HashSet::new());
    assert_eq!(c.get(ORG), None);
}

#[test]
fn a_collect_that_cannot_be_sent_is_counted_once_per_interval() {
    let mut s = Schedule::default();
    let (now, every) = (Instant::now(), Duration::from_secs(300));
    assert!(s.due(ORG, every, now));
    assert!(s.count(ORG, every, now));
    assert!(!s.count(ORG, every, now + TICK));
    assert!(s.count(ORG, every, now + every));
    s.sent.insert(ORG, now);
    assert!(!s.due(ORG, every, now + TICK));
    assert!(s.due(ORG, every, now + every));
}

#[test]
fn an_alert_opens_on_the_third_failure_and_never_closes_on_silence() {
    let collected = HashSet::from([ORG]);
    let mut raised = HashSet::new();
    let mut step = |collected: &HashSet<Uuid>, heard| decide(&mut raised, collected, |_| heard);
    assert!(step(&collected, None).is_empty());
    assert!(step(&collected, Some(failing(SyncFailure::Auth, 2))).is_empty());
    let third = step(&collected, Some(failing(SyncFailure::Auth, 3)));
    assert!(matches!(third[..], [Transition::Raise(ORG, f)] if f.failures == 3));
    assert!(step(&collected, Some(failing(SyncFailure::Auth, 4))).is_empty());
    // A restart: nothing heard, and the alert stays.
    assert!(step(&collected, None).is_empty());
    assert_eq!(
        step(&collected, Some(Heard::Answered)),
        [Transition::Resolve(ORG)]
    );
    assert_eq!(
        step(&collected, Some(failing(SyncFailure::Auth, 3))).len(),
        1
    );
    // Paused, removed, or with no node left.
    assert_eq!(step(&HashSet::new(), None), [Transition::Resolve(ORG)]);
}

#[test]
fn the_row_keeps_what_it_says_until_something_is_heard() {
    let Heard::Failing(f) = failing(SyncFailure::Auth, 2) else {
        unreachable!()
    };
    assert_eq!(row_failure(Some(f), true, None), Some(f));
    assert_eq!(row_failure(Some(f), true, Some(Heard::Answered)), None);
    assert_eq!(row_failure(None, true, Some(Heard::Failing(f))), Some(f));
    assert_eq!(row_failure(Some(f), false, None), None);
}

#[derive(Default)]
struct Captured(Mutex<Vec<bool>>);

#[async_trait::async_trait]
impl AlertSink for Captured {
    async fn dispatch(&self, action: NotifyAction) {
        let fired = matches!(action, NotifyAction::Fire(_));
        self.0.lock().unwrap().push(fired);
    }
}

#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn a_round_asks_about_the_organizations_nodes_and_says_when_it_cannot(pool: PgPool) {
    let creds = Arc::new(CredentialStore::new(
        pool.clone(),
        yagra_base::pgtest::kek(),
    ));
    let token = creds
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
            token,
        )
        .await
        .expect("create")
        .expect("a new organization");
    let bus = Arc::new(InMemoryBus::new(16));
    let mut jobs = bus.subscribe_pool_jobs();
    let sink = Arc::new(Captured::default());
    let can = Arc::new(AtomicBool::new(true));
    let asked = can.clone();
    let collector = CloudCollector {
        orgs: orgs.clone(),
        devices: Arc::new(CloudDeviceRepo::new(pool.clone())),
        creds,
        bus,
        collects: Arc::new(CloudCollects::default()),
        pool: "site-a".to_owned(),
        pollers_can: Arc::new(move |_| asked.load(Ordering::Relaxed)),
        pick_poller: Arc::new(|_| None),
        alerts: Arc::new(AlertManager::new(|_| None)),
        sink: sink.clone(),
    };
    let mut raised = HashSet::new();

    // Nothing to ask about.
    let mut schedule = Schedule::default();
    collector
        .round(&mut schedule, &mut raised, true)
        .await
        .expect("round");
    assert!(jobs.try_recv().is_err());

    let node = yagra_base::pgtest::node(&pool, "ap-01", 1, None).await;
    sqlx::query("INSERT INTO cloud_devices (node_id, org_id, device_id) VALUES ($1, $2, 'dev-1')")
        .bind(node)
        .bind(org)
        .execute(&pool)
        .await
        .expect("bind");
    for _ in 0..2 {
        collector
            .round(&mut schedule, &mut raised, true)
            .await
            .expect("round");
    }
    let (to, job) = jobs.try_recv().expect("one collect");
    assert!(jobs.try_recv().is_err(), "a collect in flight was repeated");
    assert_eq!(to, "site-a");
    let CheckSpec::CloudCollect(check) = &job.check else {
        panic!("not a cloud collect");
    };
    assert_eq!((check.org, check.token.as_str()), (org, "a-token"));
    let nodes: Vec<_> = check.devices.iter().map(|d| d.node_id).collect();
    assert_eq!(nodes, [yagra_common::NodeId::from(node)]);
    let answered = CloudCollectReport {
        org,
        ..report(None)
    };
    collector.collects.record_report(job.job_id, &answered, 1);

    // No poller can ask: said once per interval, but not before the pollers were heard.
    can.store(false, Ordering::Relaxed);
    let mut fresh = Schedule::default();
    collector
        .round(&mut fresh, &mut raised, false)
        .await
        .expect("round");
    let row = orgs.get(org).await.expect("get").expect("row");
    assert_eq!(row.collect_failure, None);
    for _ in 0..ORG_RAISE_AFTER_FAILURES {
        let mut later = Schedule::default();
        collector
            .round(&mut later, &mut raised, true)
            .await
            .expect("round");
    }
    let row = orgs.get(org).await.expect("get").expect("row");
    let failure = row.collect_failure.expect("said on the row");
    assert_eq!(
        (failure.reason, failure.failures),
        (SyncFailure::NoPoller, 3)
    );
    assert_eq!(*sink.0.lock().unwrap(), [true]);

    // Paused: the alert closes and the row is cleared.
    assert!(orgs
        .update(
            org,
            OrgSettings {
                enabled: Some(false),
                ..PAUSED
            }
        )
        .await
        .expect("pause"));
    collector
        .round(&mut schedule, &mut raised, true)
        .await
        .expect("round");
    assert_eq!(*sink.0.lock().unwrap(), [true, false]);
    let row = orgs.get(org).await.expect("get").expect("row");
    assert_eq!(row.collect_failure, None);
    assert!(jobs.try_recv().is_err());
}

/// An organization too large for one message: nothing goes to the pool's queue, and without a poller
/// that can put parts together the row says so.
#[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
#[ignore = "needs a real PostgreSQL (ADR-114)"]
async fn a_large_organization_goes_to_one_poller_in_parts_or_says_there_is_none(pool: PgPool) {
    let kek = yagra_base::pgtest::kek();
    let creds = Arc::new(CredentialStore::new(pool.clone(), kek));
    let token = creds
        .create("token", KIND_MIST_API, br#"{"token":"a-token"}"#)
        .await
        .expect("seal the token");
    let orgs = Arc::new(CloudOrgRepo::new(pool.clone()));
    let new = NewCloudOrg {
        provider: CloudProvider::Mist,
        org_id: "org-1".to_owned(),
        name: "Example".to_owned(),
        api_host: "api.mist.com".to_owned(),
    };
    let org = orgs
        .create(&new, token)
        .await
        .expect("create")
        .expect("new");
    sqlx::query(
        "WITH made AS (INSERT INTO nodes (id, name, address, sort_order) \
             SELECT gen_random_uuid(), 'ap-' || n, '192.0.2.1', n FROM generate_series(1, 20000) n RETURNING id) \
         INSERT INTO cloud_devices (node_id, org_id, device_id) SELECT id, $1, id::text FROM made",
    )
    .bind(org)
    .execute(&pool)
    .await
    .expect("twenty thousand devices");
    let bus = Arc::new(InMemoryBus::new(16));
    let (mut jobs, mut parts) = (bus.subscribe_pool_jobs(), bus.subscribe_collect_parts());
    let able = Arc::new(AtomicBool::new(false));
    let asked = able.clone();
    let collector = CloudCollector {
        orgs: orgs.clone(),
        devices: Arc::new(CloudDeviceRepo::new(pool.clone())),
        creds,
        bus,
        collects: Arc::new(CloudCollects::default()),
        pool: "site-a".to_owned(),
        pollers_can: Arc::new(|_| true),
        pick_poller: Arc::new(move |_| asked.load(Ordering::Relaxed).then(|| "edge-1".to_owned())),
        alerts: Arc::new(AlertManager::new(|_| None)),
        sink: Arc::new(Captured::default()),
    };
    let mut raised = HashSet::new();
    let mut schedule = Schedule::default();
    collector
        .round(&mut schedule, &mut raised, true)
        .await
        .expect("round");
    assert!(parts.try_recv().is_err());
    let row = orgs.get(org).await.expect("get").expect("row");
    let why = row.collect_failure.map(|f| f.reason);
    assert_eq!(why, Some(SyncFailure::NoPoller));

    able.store(true, Ordering::Relaxed);
    collector
        .round(&mut schedule, &mut raised, true)
        .await
        .expect("round");
    let mut named = 0;
    while let Ok(part) = parts.try_recv() {
        assert_eq!(part.poller_id, "edge-1");
        let CheckSpec::CloudCollect(check) = &part.job.check else {
            panic!("not a cloud collect");
        };
        named += check.devices.len();
    }
    assert_eq!(named, 20_000);
    assert!(jobs.try_recv().is_err());
}
