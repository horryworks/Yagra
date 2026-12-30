// SPDX-License-Identifier: AGPL-3.0-only
//! Filling a notification template's context (ADR-039).
//!
//! An [`Alert`] carries ids: node, check, severity, state, the breach. That is exactly right for
//! the engine — names change, ids do not — and exactly wrong for a notification, where
//! `node 6f1c9d2a-0b3e-4a71-9c8d-2e5f7a1b4c60 is critical` is what an operator was actually being
//! sent. Resolving those ids is what makes `{{ node_name }}` possible, and a template feature
//! without it would not have addressed the complaint that motivated ADR-039.
//!
//! The lookup sits behind [`AlertFactsSource`] rather than being a direct `NodeRepo` call so the
//! notifier can be unit-tested without a database, and so a core running in skeleton mode (no write
//! side) simply has no source and falls back to ids.

use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;
use yagra_alert::Alert;
use yagra_common::{AlertFacts, NotifyEvent, PreviewSample};

use yagra_base::repo::{NodeFacts, NodeRepo};

/// How long a resolved node's facts stay usable.
///
/// Short enough that a rename shows up in the next notification, long enough that a fleet-wide
/// outage does not become one query per alert through the single, serialized notify worker.
const FACTS_TTL: Duration = Duration::from_secs(60);
/// Cache ceiling. Past this the cache is cleared rather than evicted one-by-one: it is a
/// short-lived hot set, not a working set worth an LRU, and a cleared cache costs one query.
const FACTS_CAPACITY: usize = 4096;

/// Resolves the display facts a notification template needs.
#[async_trait]
pub trait AlertFactsSource: Send + Sync {
    /// Facts for each requested node. Ids that cannot be resolved are simply absent.
    async fn facts(&self, ids: &[Uuid]) -> HashMap<Uuid, NodeFacts>;

    /// What an organization is called, for a notification about one (ADR-164 decision 18, ADR-299).
    /// `None` for any other subject.
    /// Defaulted to "unknown", which leaves the subject named by its flat form — the same
    /// degradation an unresolvable node has.
    async fn org_name(&self, _subject: &yagra_alert::Subject) -> Option<String> {
        None
    }

    /// What a node's port is called (`ifName`), for an alert about one port (ADR-196 decision 6).
    /// Defaulted to "unknown", which leaves the port named by its ifIndex — what every notification
    /// said before.
    async fn port_name(&self, _node: Uuid, _ifindex: u32) -> Option<String> {
        None
    }
}

/// [`NodeRepo`]-backed source with a short TTL cache.
pub struct CachedNodeFacts {
    repo: Arc<NodeRepo>,
    /// The folder tree, for resolving each node's inherited labels (ADR-135 inc. 2).
    groups: Arc<yagra_base::groups::GroupRepo>,
    /// The label map, rebuilt at most once per [`FACTS_TTL`] — a few hundred rows, and the same
    /// staleness window a rename already has.
    ///
    /// 🚨 **A read failure keeps the LAST KNOWN resolver, and falls back to an empty one only when
    /// there has never been one.** That is the opposite of what `alerts/config.rs` does with the
    /// identical failure, and both are right: there a missing label narrows a threshold rule's
    /// scope, a check loses its rule, and its open alerts resolve (ADR-080). Here the labels ride
    /// on a notification that has to go out regardless — the same call `node_facts` above already
    /// makes when it degrades to raw ids. Each site reads like a bug from the other's perspective,
    /// which is why both say so.
    tags: Mutex<Option<(Arc<crate::inventory::tagres::TagResolver>, Instant)>>,
    // A plain Mutex, not an async one: every critical section here is a map lookup with no await
    // inside it, so holding it across a scheduling point is impossible by construction.
    cache: Mutex<HashMap<Uuid, (NodeFacts, Instant)>>,
}

impl CachedNodeFacts {
    /// Wrap the node repository and the folder tree.
    #[must_use]
    pub fn new(repo: Arc<NodeRepo>, groups: Arc<yagra_base::groups::GroupRepo>) -> Self {
        Self {
            repo,
            groups,
            tags: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// The label resolver, rebuilt at most once per [`FACTS_TTL`].
    ///
    /// ⚠️ The coherency window is worth naming: because this caches a *resolved* answer, re-labelling
    /// a folder takes up to one TTL to reach a page. That is the same window a rename already has —
    /// but it is now true of a value the operator did not edit on the node itself.
    async fn tag_resolver(&self) -> Arc<crate::inventory::tagres::TagResolver> {
        let now = Instant::now();
        if let Some((r, at)) = self
            .tags
            .lock()
            .expect("notify tag cache poisoned")
            .as_ref()
        {
            if now.duration_since(*at) < FACTS_TTL {
                return Arc::clone(r);
            }
        }
        match self.groups.tag_rows().await {
            Ok(rows) => {
                let built = Arc::new(crate::inventory::tagres::TagResolver::build(rows));
                *self.tags.lock().expect("notify tag cache poisoned") =
                    Some((Arc::clone(&built), now));
                built
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to load folder labels for a notification");
                // Keep the last known answer rather than silently dropping every inherited label
                // from every page — see the field's doc for why this differs from the config
                // rebuild's treatment of the same failure.
                self.tags
                    .lock()
                    .expect("notify tag cache poisoned")
                    .as_ref()
                    .map_or_else(
                        || Arc::new(crate::inventory::tagres::TagResolver::empty()),
                        |(r, _)| Arc::clone(r),
                    )
            }
        }
    }
}

#[async_trait]
impl AlertFactsSource for CachedNodeFacts {
    // Not cached: only a per-port alert asks, it reads one row by primary key, and a failed read
    // degrades to the ifIndex.
    async fn port_name(&self, node: Uuid, ifindex: u32) -> Option<String> {
        self.repo
            .port_names_for(&[(node, ifindex)])
            .await
            .map_err(
                |e| tracing::warn!(error = %e, "failed to read a port name for a notification"),
            )
            .ok()?
            .remove(&(node, ifindex))
    }

    // Not cached: an organization's collect alert fires a handful of times a year, and a failed
    // read degrades to the id like every other fact here — the notification goes out regardless.
    async fn org_name(&self, subject: &yagra_alert::Subject) -> Option<String> {
        use yagra_alert::Subject;
        let pool = self.repo.pool();
        match subject {
            Subject::MerakiOrg(org) => yagra_meraki::MerakiOrgRepo::new(pool)
                .get(*org)
                .await
                .ok()?
                .map(|o| o.name),
            Subject::CloudOrg(org) => yagra_cloud::CloudOrgRepo::new(pool)
                .get(*org)
                .await
                .ok()?
                .map(|o| o.name),
            Subject::Node(_) | Subject::Pool(_) | Subject::ConfigRemote => None,
        }
    }

    async fn facts(&self, ids: &[Uuid]) -> HashMap<Uuid, NodeFacts> {
        let now = Instant::now();
        let mut out = HashMap::with_capacity(ids.len());
        let mut missing = Vec::new();
        {
            let cache = self.cache.lock().expect("notify facts cache poisoned");
            for id in ids {
                match cache.get(id) {
                    Some((facts, at)) if now.duration_since(*at) < FACTS_TTL => {
                        out.insert(*id, facts.clone());
                    }
                    _ => missing.push(*id),
                }
            }
        }
        if missing.is_empty() {
            return out;
        }
        // A failure here degrades to ids in the rendered notification. It must never stop the
        // notification: the alert is the point, the name is a courtesy.
        let mut fetched = self.repo.node_facts(&missing).await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to resolve node facts for a notification");
            HashMap::new()
        });
        // 🚨 Resolve the labels BEFORE anything is cached or returned, so `NodeFacts::tags` means
        // "effective" everywhere downstream — the template context, PagerDuty, JSM. The repository
        // hands back the node's own column; this is the only place that difference exists.
        if !fetched.is_empty() {
            let tags = self.tag_resolver().await;
            for facts in fetched.values_mut() {
                facts.tags =
                    tags.effective_parts(facts.group_id, &facts.tags, &facts.tags_excluded);
            }
        }
        {
            let mut cache = self.cache.lock().expect("notify facts cache poisoned");
            if cache.len().saturating_add(fetched.len()) > FACTS_CAPACITY {
                cache.clear();
            }
            for (id, facts) in &fetched {
                cache.insert(*id, (facts.clone(), now));
            }
        }
        out.extend(fetched);
        out
    }
}

/// Build the template context for one alert.
///
/// `metric` deliberately drops the liveness sentinel: `__liveness__` is an internal check name, not
/// a metric, and printing it into an operator's inbox is the same mistake `rca/prompt.rs` avoids
/// when building an LLM prompt. An up/down alert simply leaves `metric` undefined.
//
// An alert with a non-node subject does not reach here — `Notifier::context` returns `None` for
// one, so it is served the built-in wording. This function still renders something truthful for
// that case (the subject's own string, e.g. `pool:tokyo`) rather than a nil UUID, because the
// alternative to a defined answer is a plausible wrong one if that gate is ever moved.
#[must_use]
pub fn context_for(
    alert: &Alert,
    event: NotifyEvent,
    resolved: &HashMap<Uuid, NodeFacts>,
) -> AlertFacts {
    let node_id = alert
        .node()
        .map_or_else(|| alert.subject.to_string(), |n| n.as_uuid().to_string());
    let node = alert.node().and_then(|n| resolved.get(&n.as_uuid()));
    let root = alert.root_cause.map(|r| r.as_uuid());
    let node_name = node.map_or_else(|| node_id.clone(), |f| f.name.clone());
    AlertFacts {
        event,
        subject_kind: alert.subject.kind().as_str().to_owned(),
        // A named subject supplies its own name; a node's comes from the inventory, so this is
        // `node_name` for a node alert and the pool's name for a coverage one. Always present, so
        // a template written against it reads correctly for both kinds.
        subject_name: alert
            .subject
            .name()
            .map_or_else(|| node_name.clone(), str::to_owned),
        node_name,
        node_id,
        node_address: node.map(|f| f.address.clone()),
        group: node.and_then(|f| f.group.clone()),
        profile: node.and_then(|f| f.profile.clone()),
        // Empty rather than absent when the node could not be resolved, or when the subject is a
        // poller pool rather than a node — the field is declared `always_present`, and an
        // `Option` here would make `{% for t in tags %}` an error on exactly those alerts.
        tags: node.map(|f| f.tags.clone()).unwrap_or_default(),
        check_id: alert.check.as_uuid().to_string(),
        dedup_key: crate::alerts::dedup_string(&alert.dedup_key()),
        severity: alert.severity.as_str().to_owned(),
        state: alert.state.as_str().to_owned(),
        metric: (alert.metric != crate::alerts::LIVENESS && !alert.metric.is_empty())
            .then(|| alert.metric.clone()),
        // Unlike `metric`, the liveness alert has a title: "Node not responding" (ADR-196).
        title: crate::tsdb::metric_meaning::alert_title_of(&alert.metric),
        value: alert.breach.as_ref().map(|b| b.value),
        threshold: alert.breach.as_ref().and_then(|b| b.threshold),
        direction: alert
            .breach
            .as_ref()
            .map(|b| b.direction.as_str().to_owned()),
        ifindex: alert.ifindex.map(|i| i.0),
        // Pure, so it cannot read the inventory: the caller fills it (`AlertFactsSource::port_name`).
        if_name: None,
        row_name: alert.row_name.clone(),
        at: unix_ms_to_rfc3339(alert.at_unix_ms),
        at_unix_ms: alert.at_unix_ms,
        flapping: alert.flapping,
        root_cause_id: root.map(|r| r.to_string()),
        root_cause_name: root.map(|r| {
            resolved
                .get(&r)
                .map_or_else(|| r.to_string(), |f| f.name.clone())
        }),
        // Pure, so it cannot read the WebUI address: the caller fills both (`with_links`).
        node_url: None,
        yagra_url: None,
        // ADR-270: each member named as the built-in text names a node, by id when unresolved.
        // Only on a fire and an update - a resolve or a roll-up closes, and names nobody.
        grouped_count: if yagra_common::grouped_event(event) {
            alert.grouped.len()
        } else {
            0
        },
        grouped_nodes: alert
            .grouped
            .iter()
            .filter(|_| yagra_common::grouped_event(event))
            .take(yagra_common::GROUPED_NODES_MAX)
            .map(|n| {
                let id = n.as_uuid();
                resolved.get(&id).map_or_else(
                    || id.to_string(),
                    |f| yagra_common::node_label_of(&f.name, Some(&f.address)),
                )
            })
            .collect(),
    }
}

/// The path of a node's page in the WebUI, before its id (ADR-260).
///
/// A second copy of `web/src/lib/entityHref.ts::nodeHref`, which is unavoidable — a notification is
/// written by core, the page is drawn by the WebUI. `the_node_link_is_the_page_the_webui_draws`
/// reads that file and fails when the two disagree, because a link that drifts does not fail: it
/// opens the WebUI's "not found" page from somebody's inbox during an outage.
pub(crate) const NODE_PAGE_PATH: &str = "/nodes/";

/// Fill the two link variables from the WebUI address an administrator set (ADR-260).
///
/// `yagra_url` is the address itself, for every subject. `node_url` is the subject node's page,
/// only when the alert is about a node: a poller pool or a Meraki organization has no page of that
/// shape, and a link built from `node_id` there (`pool:<name>`) would be a broken one.
pub fn with_links(facts: &mut AlertFacts, alert: &Alert, webui_url: Option<&str>) {
    facts.yagra_url = webui_url.map(str::to_owned);
    facts.node_url = webui_url
        .zip(alert.node())
        .map(|(base, node)| format!("{base}{NODE_PAGE_PATH}{}", node.as_uuid()));
}

/// The alert the template preview renders against, with its node facts already resolved.
///
/// Returned as a real [`Alert`] rather than a ready-made context so the preview runs the *same*
/// [`context_for`] and built-in-text code the delivery path runs. A preview that agreed with a
/// separate copy of the rules would be worth nothing — it exists precisely to tell an operator what
/// will actually be sent.
///
/// The values are chosen to reproduce [`yagra_common::preview_facts`] exactly, for every sample,
/// which `the_preview_sample_is_the_declared_sample` pins.
#[must_use]
pub fn preview_sample(sample: PreviewSample) -> (Alert, HashMap<Uuid, NodeFacts>) {
    let declared = yagra_common::preview_facts(NotifyEvent::Fire, sample);
    let node: Uuid = declared.node_id.parse().expect("sample node id is a uuid");
    let root: Uuid = declared
        .root_cause_id
        .as_deref()
        .expect("the sample is rolled up")
        .parse()
        .expect("sample root-cause id is a uuid");
    let alert = Alert {
        subject: yagra_alert::Subject::Node(yagra_common::NodeId::from(node)),
        check: yagra_common::CheckId::from(
            declared
                .check_id
                .parse::<Uuid>()
                .expect("sample check id is a uuid"),
        ),
        severity: yagra_common::Severity::from_token(&declared.severity)
            .expect("sample severity is a token"),
        state: yagra_common::NodeState::from_token(&declared.state).expect("sample state is valid"),
        at_unix_ms: declared.at_unix_ms,
        root_cause: Some(yagra_common::NodeId::from(root)),
        flapping: declared.flapping,
        // An up/down alert carries the liveness sentinel, as the real one does; `context_for`
        // hides it again, and the built-in body (the alert as JSON) shows what is really sent.
        metric: declared
            .metric
            .clone()
            .unwrap_or_else(|| crate::alerts::LIVENESS.to_owned()),
        breach: declared.value.map(|value| yagra_alert::Breach {
            value,
            threshold: declared.threshold,
            direction: declared
                .direction
                .as_deref()
                .and_then(yagra_common::Direction::from_token)
                .unwrap_or(yagra_common::Direction::Above),
        }),
        ifindex: declared.ifindex.map(yagra_common::IfIndex::from),
        row: None,
        row_name: None,
        notify_held_until: None,
        snmp_failure: None,
        grouped: Vec::new(),
    };
    let mut alert = alert;
    let mut resolved = HashMap::new();
    // The grouped nodes (ADR-270), each read back out of the label the declared sample writes,
    // `name (address)`, under an id of its own.
    for (i, label) in declared.grouped_nodes.iter().enumerate() {
        let (name, address) = label
            .strip_suffix(')')
            .and_then(|l| l.split_once(" ("))
            .unwrap_or((label.as_str(), ""));
        let id = Uuid::from_u128(0x7a1e_0000_0000_4000_8000_0000_0000_0000 + i as u128);
        alert.grouped.push(yagra_common::NodeId::from(id));
        resolved.insert(
            id,
            NodeFacts {
                name: name.to_owned(),
                address: address.to_owned(),
                group: None,
                profile: None,
                tags: Vec::new(),
                tags_excluded: Vec::new(),
                group_id: None,
            },
        );
    }
    resolved.insert(
        node,
        NodeFacts {
            name: declared.node_name.clone(),
            address: declared.node_address.clone().unwrap_or_default(),
            group: declared.group.clone(),
            profile: declared.profile.clone(),
            // From the declared sample, so the preview shows the same labels the variable palette
            // documents — this whole function exists to render the *declared* facts back through
            // the real `context_for`. Already effective, like everything downstream of
            // `CachedNodeFacts`, so the two resolution fields below carry nothing.
            tags: declared.tags.clone(),
            tags_excluded: Vec::new(),
            group_id: None,
        },
    );
    resolved.insert(
        root,
        NodeFacts {
            name: declared.root_cause_name.clone().unwrap_or_default(),
            address: String::new(),
            group: None,
            profile: None,
            tags: Vec::new(),
            tags_excluded: Vec::new(),
            group_id: None,
        },
    );
    (alert, resolved)
}

/// The port name the preview sample's port carries — what [`AlertFactsSource::port_name`] answers
/// for a real one. Kept beside [`preview_sample`] because `context_for` is pure and cannot look it
/// up, so every preview path sets it the way the delivery path does.
#[must_use]
pub fn preview_port_name(sample: PreviewSample) -> Option<String> {
    yagra_common::preview_facts(NotifyEvent::Fire, sample).if_name
}

/// Every node id one alert's context needs resolved — itself, its root cause when rolled up, and
/// the nodes rolled up into it that a notification names (ADR-270, at most
/// [`yagra_common::GROUPED_NODES_MAX`]).
///
/// An alert with a non-node subject contributes no id of its own, so a fleet-wide fact lookup is
/// not made for something no node row can answer.
#[must_use]
pub fn node_ids_for(alert: &Alert) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = alert.node().map(|n| n.as_uuid()).into_iter().collect();
    if let Some(root) = alert.root_cause {
        ids.push(root.as_uuid());
    }
    ids.extend(
        alert
            .grouped
            .iter()
            .take(yagra_common::GROUPED_NODES_MAX)
            .map(|n| n.as_uuid()),
    );
    ids
}

/// Unix milliseconds → RFC 3339 UTC, falling back to the epoch rather than panicking (same
/// discipline as `mcp/dto.rs`: a malformed timestamp must not take down a notification).
fn unix_ms_to_rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).expect("epoch is valid"))
        .to_rfc3339()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use yagra_alert::Breach;
    use yagra_common::{CheckId, Direction, NodeId, NodeState, Severity};

    /// A source that answers from a fixed table and counts calls.
    pub(crate) struct FakeFacts {
        pub rows: HashMap<Uuid, NodeFacts>,
        pub calls: AtomicUsize,
    }

    impl FakeFacts {
        pub(crate) fn with(id: Uuid, name: &str) -> Self {
            let mut rows = HashMap::new();
            rows.insert(
                id,
                NodeFacts {
                    name: name.to_owned(),
                    address: "192.0.2.7".to_owned(),
                    group: Some("Tokyo".to_owned()),
                    profile: Some("Cisco switch".to_owned()),
                    // A real one, so a template test that reads a label has something to read.
                    tags: vec!["JAPAN".to_owned()],
                    tags_excluded: Vec::new(),
                    group_id: None,
                },
            );
            Self {
                rows,
                calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl AlertFactsSource for FakeFacts {
        async fn facts(&self, ids: &[Uuid]) -> HashMap<Uuid, NodeFacts> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            ids.iter()
                .filter_map(|id| self.rows.get(id).map(|f| (*id, f.clone())))
                .collect()
        }
    }

    pub(crate) fn threshold_alert(node: NodeId) -> Alert {
        Alert {
            subject: yagra_alert::Subject::Node(node),
            check: CheckId::new(),
            severity: Severity::Critical,
            state: NodeState::Critical,
            at_unix_ms: 1_785_836_467_000,
            root_cause: None,
            flapping: false,
            metric: "icmp_rtt_ms".to_owned(),
            breach: Some(Breach {
                value: 412.5,
                threshold: Some(200.0),
                direction: Direction::Above,
            }),
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        }
    }

    fn liveness_alert(node: NodeId) -> Alert {
        Alert {
            metric: crate::alerts::LIVENESS.to_owned(),
            breach: None,
            state: NodeState::Unreachable,
            ..threshold_alert(node)
        }
    }

    #[tokio::test]
    async fn a_resolved_node_supplies_its_name_group_and_profile() {
        let node = NodeId::new();
        let src = FakeFacts::with(node.as_uuid(), "core-sw-01");
        let alert = threshold_alert(node);
        let resolved = src.facts(&node_ids_for(&alert)).await;
        let ctx = context_for(&alert, NotifyEvent::Fire, &resolved);
        assert_eq!(ctx.node_name, "core-sw-01");
        assert_eq!(ctx.node_address.as_deref(), Some("192.0.2.7"));
        assert_eq!(ctx.group.as_deref(), Some("Tokyo"));
        assert_eq!(ctx.profile.as_deref(), Some("Cisco switch"));
        assert_eq!(ctx.metric.as_deref(), Some("icmp_rtt_ms"));
        assert_eq!(ctx.value, Some(412.5));
        assert_eq!(ctx.direction.as_deref(), Some("above"));
        assert_eq!(ctx.at, "2026-08-04T09:41:07+00:00");
    }

    /// The preview sample hands the operator `at` and `at_unix_ms` side by side. They are two
    /// hand-written literals in `yagra-common` (which has no clock to derive one from the other),
    /// so this is what stops them drifting into describing different instants.
    /// `yagra-common` declares the sample; `yagra-core` builds an `Alert` that has to reproduce it
    /// so the preview can run the real rendering path. Two hand-written shapes describing one
    /// alert, so they get a test rather than a comment.
    #[test]
    fn the_preview_sample_is_the_declared_sample() {
        for sample in PreviewSample::ALL {
            let (alert, resolved) = preview_sample(sample);
            for event in NotifyEvent::ALL {
                let mut facts = context_for(&alert, event, &resolved);
                facts.if_name = preview_port_name(sample);
                with_links(&mut facts, &alert, Some(yagra_common::SAMPLE_WEBUI_URL));
                assert_eq!(
                    facts,
                    yagra_common::preview_facts(event, sample),
                    "the {} preview's alert no longer reproduces its declared facts",
                    sample.as_str()
                );
            }
        }
    }

    /// The link a notification carries opens the page the WebUI draws for that node. The WebUI's
    /// side is read as text: `nodeHref` must return the path below followed by the id.
    #[test]
    fn the_node_link_is_the_page_the_webui_draws() {
        let web = include_str!("../../../../web/src/lib/entityHref.ts");
        let needle = format!("return `{NODE_PAGE_PATH}${{id}}`;");
        assert!(
            web.contains(&needle),
            "web/src/lib/entityHref.ts no longer builds a node page as `{NODE_PAGE_PATH}<id>`; \
             change NODE_PAGE_PATH with it"
        );
    }

    #[test]
    fn a_link_is_built_only_when_an_address_is_set_and_only_for_a_node() {
        let (alert, resolved) = preview_sample(PreviewSample::Threshold);
        let mut facts = context_for(&alert, NotifyEvent::Fire, &resolved);
        with_links(&mut facts, &alert, None);
        assert_eq!(
            (facts.node_url.as_deref(), facts.yagra_url.as_deref()),
            (None, None)
        );

        with_links(&mut facts, &alert, Some("https://example.com/yagra"));
        assert_eq!(
            facts.yagra_url.as_deref(),
            Some("https://example.com/yagra")
        );
        assert_eq!(
            facts.node_url,
            Some(format!("https://example.com/yagra/nodes/{}", facts.node_id))
        );

        let mut pool = alert.clone();
        pool.subject = yagra_alert::Subject::Pool("tokyo".to_owned());
        let mut facts = context_for(&pool, NotifyEvent::Fire, &HashMap::new());
        with_links(&mut facts, &pool, Some("https://example.com"));
        assert_eq!(facts.node_url, None, "a pool has no node page");
        assert_eq!(facts.yagra_url.as_deref(), Some("https://example.com"));
    }

    #[test]
    fn the_preview_sample_states_one_instant_two_ways() {
        let sample = yagra_common::sample_facts(NotifyEvent::Fire);
        let from_ms = chrono::DateTime::from_timestamp_millis(sample.at_unix_ms).expect("in range");
        let from_text = chrono::DateTime::parse_from_rfc3339(&sample.at).expect("valid RFC 3339");
        assert_eq!(from_ms, from_text, "sample_facts disagrees with itself");
    }

    /// The degraded path has to stay usable: a notification with a raw id in it is far better than
    /// no notification, so an unresolvable node falls back to its id rather than blanking.
    #[tokio::test]
    async fn an_unresolvable_node_falls_back_to_its_id() {
        let node = NodeId::new();
        let alert = threshold_alert(node);
        let ctx = context_for(&alert, NotifyEvent::Fire, &HashMap::new());
        assert_eq!(ctx.node_name, node.as_uuid().to_string());
        assert_eq!(ctx.node_id, node.as_uuid().to_string());
        assert!(ctx.node_address.is_none());
        assert!(ctx.group.is_none());
    }

    /// `__liveness__` is an internal check name. It must not reach a template, or every up/down
    /// notification that interpolates `{{ metric }}` prints it.
    #[tokio::test]
    async fn a_liveness_alert_exposes_no_metric_and_no_breach() {
        let node = NodeId::new();
        let ctx = context_for(&liveness_alert(node), NotifyEvent::Fire, &HashMap::new());
        assert!(ctx.metric.is_none(), "the sentinel must not be exposed");
        assert!(ctx.value.is_none());
        assert!(ctx.threshold.is_none());
        assert!(ctx.direction.is_none());
        assert_eq!(ctx.state, "unreachable");
    }

    #[tokio::test]
    async fn a_rolled_up_alert_resolves_its_root_cause_too() {
        let node = NodeId::new();
        let root = NodeId::new();
        let mut src = FakeFacts::with(node.as_uuid(), "leaf-sw");
        src.rows.insert(
            root.as_uuid(),
            NodeFacts {
                name: "edge-rtr-01".to_owned(),
                address: "192.0.2.1".to_owned(),
                group: None,
                profile: None,
                tags: Vec::new(),
                tags_excluded: Vec::new(),
                group_id: None,
            },
        );
        let alert = Alert {
            root_cause: Some(root),
            ..threshold_alert(node)
        };
        let ids = node_ids_for(&alert);
        assert_eq!(ids.len(), 2, "the root cause has to be fetched as well");
        let ctx = context_for(&alert, NotifyEvent::Suppress, &src.facts(&ids).await);
        assert_eq!(ctx.root_cause_name.as_deref(), Some("edge-rtr-01"));
        assert_eq!(
            ctx.root_cause_id.as_deref(),
            Some(root.to_string()).as_deref()
        );
    }

    /// The dedup key in the template is the same string the vendors receive, so an operator can
    /// correlate what Yagra sent with what PagerDuty/JSM shows.
    #[tokio::test]
    async fn the_context_dedup_key_matches_the_vendor_one() {
        let node = NodeId::new();
        let alert = threshold_alert(node);
        let ctx = context_for(&alert, NotifyEvent::Fire, &HashMap::new());
        assert_eq!(
            ctx.dedup_key,
            crate::alerts::dedup_string(&alert.dedup_key())
        );
        assert!(ctx.dedup_key.starts_with("yagra:"));
    }

    #[tokio::test]
    async fn an_out_of_range_timestamp_degrades_instead_of_panicking() {
        let alert = Alert {
            at_unix_ms: i64::MAX,
            ..threshold_alert(NodeId::new())
        };
        let ctx = context_for(&alert, NotifyEvent::Fire, &HashMap::new());
        assert!(ctx.at.starts_with("1970-01-01"));
    }

    /// A node two folders below the one carrying a label gets that label in its facts, and one
    /// that refuses it does not (ADR-259: a routing rule naming the label is decided from these,
    /// so a folder label must reach every node beneath it the way it reaches the JSM tags).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_folder_label_reaches_the_facts_of_every_node_beneath_it(pool: sqlx::PgPool) {
        use yagra_base::groups::{GroupRepo, GroupType};
        let groups = GroupRepo::new(pool.clone());
        let region = groups
            .create("Japan", GroupType::Region, None, None)
            .await
            .expect("region");
        let site = groups
            .create("Tokyo", GroupType::Site, Some(region), None)
            .await
            .expect("site");
        assert!(groups
            .set_tags(region, &["TeamA".to_owned()], &[])
            .await
            .expect("tags"));
        let inherits = yagra_base::pgtest::node(&pool, "core-01", 1, Some(site)).await;
        let refuses = yagra_base::pgtest::node(&pool, "lab-01", 2, Some(site)).await;
        sqlx::query("UPDATE nodes SET tags_excluded = $2 WHERE id = $1")
            .bind(refuses)
            .bind(vec!["TeamA".to_owned()])
            .execute(&pool)
            .await
            .expect("exclude");

        let source = CachedNodeFacts::new(
            Arc::new(yagra_base::pgtest::repo(pool.clone())),
            Arc::new(groups),
        );
        let facts = source.facts(&[inherits, refuses]).await;
        assert_eq!(facts[&inherits].tags, vec!["TeamA".to_owned()]);
        assert!(
            facts[&refuses].tags.is_empty(),
            "{:?}",
            facts[&refuses].tags
        );
    }
}
