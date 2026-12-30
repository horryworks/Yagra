// SPDX-License-Identifier: AGPL-3.0-only
//! Assembling the alert engine's config from the database, and keeping it fresh.
//!
//! [`yagra_alert::rules::AlertConfig`] is the thing the engine resolves every check against: the
//! thresholds, the per-node metadata scope resolution needs, the dependency topology suppression
//! walks, and the nodes currently inside a maintenance window. This module is where those four come
//! out of PostgreSQL and become one snapshot — the *write* side of the type the sibling modules
//! read.
//!
//! It lived in `main.rs` until ADR-090, for no reason beyond history: it is not part of booting.
//!
//! ## The shape worth knowing before editing
//!
//! **The expensive half is gated on the config generation** (S6). [`AlertConfigBase`] is a full
//! fleet scan — every node, a 50k-entry metadata map, a topology build — so it is rebuilt only when
//! [`yagra_base::config_gen`] says configuration actually changed. Maintenance windows are
//! time-dependent and cannot be cached that way, so they are re-resolved every cycle over the node
//! list the base already holds.
//!
//! 🚨 **A failed read must never become an empty value here** (ADR-080). A ruleset that comes back
//! empty is indistinguishable from "every rule was deleted", and
//! [`yagra_alert::engine::AlertManager::observe_with_no_reading`] closes every alert on one of those — so one failed
//! threshold query would resolve the whole fleet's alerts and page a recovery for each. Every load
//! in [`load_alert_config_base`] therefore propagates with `?` rather than carrying its own
//! `unwrap_or`, and `guards.rs`-style structural tests at the bottom of this file pin both that
//! and ADR-043 decision 5's single-topology rule.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;
use yagra_alert::Subject;
use yagra_common::NodeId;

use super::{AlertConfig, AlertManager, NodeMeta, Notifier};
use crate::alerts::maintenance::MaintenanceRepo;
use crate::alerts::notifications::NotificationRepo;
use crate::alerts::thresholds::ThresholdStore;
use crate::discover::classification;
use crate::fleet::poolres;
use crate::topology::topology_links::{self, TopoLinkRepo};
use crate::{alerts::maintenance, events};
use yagra_alert::no_reading::{NoReadingHandle, NoReadingMarkers};
use yagra_base::repo::NodeRepo;
use yagra_base::{config_gen, groups};
use yagra_topology::grouping::{Level, LinkGraph, Rank};

/// The config-derived half of the alert config: all thresholds + a full node scan folded into the
/// node-meta map and dependency topology. This is the expensive full-fleet work (a `list_nodes`
/// scan + a 50k-entry map/topology build), gated behind the config generation so it runs only after
/// an actual config change rather than every 30s refresh (S6). The raw node list is retained so the
/// time-dependent maintenance resolution can run each cycle without re-scanning the DB.
pub(crate) struct AlertConfigBase {
    rules: Vec<yagra_common::StoredThreshold>,
    nodes: Vec<yagra_common::Node>,
    meta: HashMap<NodeId, NodeMeta>,
    /// Folder groups holding at least one node in each **effective** poll pool — what makes a
    /// pool-coverage alert (ADR-009) visible to the group-scoped operator whose site went dark.
    /// Built here because this is the one place that already scans the whole fleet, and rebuilt on
    /// the same config-generation gate so it costs a steady-state refresh nothing.
    pool_groups: HashMap<String, std::collections::BTreeSet<Uuid>>,
    /// Every Meraki and cloud organization: its name, the folder groups its nodes sit in, and its nodes —
    /// see `AlertConfig::orgs` (ADR-164 decision 18). Built beside `pool_groups` for the same
    /// reason: this is the one place that already holds every node's folder.
    orgs: HashMap<Uuid, super::OrgScope>,
    /// The links and levels that decide whose notification is rolled up into whose (ADR-236).
    grouping: Arc<LinkGraph>,
    /// Whether a border waits for a failing neighbour to commit before it pages (ADR-236 Inc.2).
    grouping_wait: bool,
    /// Metric names that publish one series per interface, so each port gets its own check
    /// (ADR-076). Rebuilt on the same config-generation gate as everything else here.
    per_interface: std::collections::BTreeSet<String>,
    /// Metric names whose vendor column answers a fixed placeholder for a row with no reading
    /// (ADR-156). Derived from the same collection read as `per_interface`, so the two cannot come
    /// from different states of the tables. Not part of [`AlertConfig`]: the ingest paths strip the
    /// placeholders before the engine sees a sample, and the backfill path has no engine at all.
    no_reading: NoReadingMarkers,
}

/// The reads [`load_alert_config_base`] is assembled from.
///
/// **Six methods, not four repositories** (ADR-093). The loader used to take `&NodeRepo`,
/// `&ThresholdStore`, `&GroupRepo` and `&TopologySources` — four concrete types holding a
/// `PgPool` between them, so there was no way to run the loader in a test and therefore no way to
/// check the one property that matters most about it: that a failed read does not become an empty
/// value. That was left to a test which greps this file for `unwrap_or`, and whose own doc claimed
/// no behavioural test could stand in for it. A fake that returns `Err` is that test.
///
/// The trait names what the loader *asks*, not who answers. Six of the sixty-odd methods those four
/// types expose are reachable from here; a seam sized to the types instead of to the questions was
/// the reason ADR-092 deferred this as expensive when it is not.
///
/// ⚠️ **`grouping_facts` returns raw facts, not a graph.** Turning them into a [`LinkGraph`] —
/// which link is physical, which folder's level wins, which folder is a node's site — is the
/// loader's job ([`build_link_graph`]), so a test exercises the real rule rather than a fake's copy
/// of it. The same mistake ADR-092 caught in its own first draft.
#[async_trait::async_trait]
pub(crate) trait AlertConfigSources: Send + Sync {
    /// Every threshold rule in the deployment.
    async fn thresholds(&self) -> anyhow::Result<Vec<yagra_common::StoredThreshold>>;
    /// The whole inventory. The expensive one, and why this is generation-gated.
    async fn nodes(&self) -> anyhow::Result<Vec<yagra_common::Node>>;
    /// `(group, parent, pool)` for every folder group — folder-pool inheritance (migration 0054).
    async fn folder_pools(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>, Option<String>)>>;
    /// `(group, parent)` for every folder group, for the ancestor walk.
    async fn group_edges(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>)>>;
    /// Every collection item the deployment knows — what the per-interface names (ADR-076) and the
    /// no-reading placeholders (ADR-156) are both derived from.
    async fn collection_items(&self) -> anyhow::Result<Vec<yagra_common::CollectionItem>>;
    /// `(its alert's subject, name, nodes)` for every Cisco Meraki organization (ADR-164 decision 18)
    /// and every other cloud service's (ADR-299): who may
    /// see an organization's collect alert, what it is called, and which nodes it is about.
    async fn orgs(&self) -> anyhow::Result<Vec<(Subject, String, Vec<Uuid>)>>;
    /// What the grouping graph is built from (ADR-236), for these nodes.
    async fn grouping_facts(&self, nodes: &[yagra_common::Node]) -> anyhow::Result<GroupingFacts>;
}

/// The facts the grouping graph is built from (ADR-236).
#[derive(Debug, Clone, Default)]
pub(crate) struct GroupingFacts {
    /// Every derived link with both ends in the inventory.
    pub links: Vec<yagra_common::DerivedLink>,
    /// The nodes the last derivation could not be sure about.
    pub unsure: Vec<NodeId>,
    /// What kind of node each is, for choosing who speaks for a region.
    pub ranks: HashMap<NodeId, Rank>,
    /// The folders that are Sites.
    pub sites: std::collections::HashSet<Uuid>,
    /// The deployment's level.
    pub default_level: Level,
    /// The exceptions to the deployment's level (ADR-262 decision 2).
    pub exceptions: Vec<super::grouping::GroupingException>,
    /// Each node's effective tags, read only when an exception names a tag (empty otherwise).
    pub node_tags: HashMap<NodeId, Vec<String>>,
    /// Whether to wait for a failing neighbour (ADR-236 Inc.2).
    pub wait: bool,
}

/// Whether a link is one a cable makes, rather than one inferred from addresses or routing: the
/// grouping judges a node by these first, because the logical ones jump over the switches between
/// two nodes (ADR-236 decision 2).
fn is_physical(source: yagra_common::LinkSource) -> bool {
    use yagra_common::LinkSource as S;
    match source {
        S::Manual | S::Lldp | S::Cdp => true,
        S::Ospf | S::Route | S::Bgp | S::L3Subnet => false,
    }
}

/// Turn the facts into the graph the engine groups by. Each node's level is the weakest of the
/// exceptions that reach it (by folder or tag, ADR-262 decision 2), else the deployment's; its site
/// is the nearest folder above it that is a Site.
pub(crate) fn build_link_graph(
    facts: &GroupingFacts,
    meta: &HashMap<NodeId, NodeMeta>,
) -> LinkGraph {
    let mut g = LinkGraph::new(facts.default_level);
    for l in &facts.links {
        g.add_link(
            l.a_node,
            l.b_node,
            l.sources.iter().any(|s| is_physical(*s)),
        );
    }
    for n in &facts.unsure {
        g.mark_unsure(*n);
    }
    for (n, r) in &facts.ranks {
        g.set_rank(*n, *r);
    }
    for (node, m) in meta {
        let tags = facts.node_tags.get(node).map_or(&[][..], Vec::as_slice);
        if let Some(level) =
            super::grouping::weakest_level(&facts.exceptions, &m.folder_chain, tags)
        {
            g.set_level(*node, level);
        }
        if let Some(site) = m.folder_chain.iter().find(|f| facts.sites.contains(f)) {
            g.set_site(*node, yagra_common::GroupId(*site));
        }
    }
    g
}

/// The live sources: the four handles the loader used to take, behind the six questions it asks.
pub(crate) struct LiveConfigSources {
    pub(crate) repo: Arc<NodeRepo>,
    pub(crate) thresholds: Arc<ThresholdStore>,
    pub(crate) groups: Arc<groups::GroupRepo>,
    pub(crate) links: Arc<TopoLinkRepo>,
}

#[async_trait::async_trait]
impl AlertConfigSources for LiveConfigSources {
    async fn thresholds(&self) -> anyhow::Result<Vec<yagra_common::StoredThreshold>> {
        self.thresholds.list_all().await
    }
    async fn nodes(&self) -> anyhow::Result<Vec<yagra_common::Node>> {
        self.repo.list_nodes().await
    }
    async fn folder_pools(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>, Option<String>)>> {
        self.groups.pool_rows().await
    }
    async fn group_edges(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>)>> {
        self.groups.edges().await
    }
    async fn collection_items(&self) -> anyhow::Result<Vec<yagra_common::CollectionItem>> {
        // Constructed here rather than held as a field: it is a handle on the pool `repo` already
        // owns, and this runs only when the config generation advances.
        crate::discover::collection::CollectionRepo::new(self.repo.pool())
            .collected_items()
            .await
    }
    async fn orgs(&self) -> anyhow::Result<Vec<(Subject, String, Vec<Uuid>)>> {
        // Handles on the pool `repo` already owns, like `collection_items` above.
        let meraki = yagra_meraki::MerakiOrgRepo::new(self.repo.pool())
            .alert_bindings()
            .await?;
        let cloud = yagra_cloud::CloudOrgRepo::new(self.repo.pool())
            .alert_bindings()
            .await?;
        Ok(meraki
            .into_iter()
            .map(|(org, name, nodes)| (Subject::MerakiOrg(org), name, nodes))
            .chain(
                cloud
                    .into_iter()
                    .map(|(org, name, nodes)| (Subject::CloudOrg(org), name, nodes)),
            )
            .collect())
    }
    async fn grouping_facts(&self, nodes: &[yagra_common::Node]) -> anyhow::Result<GroupingFacts> {
        let ids: Vec<Uuid> = nodes.iter().map(|n| n.id.as_uuid()).collect();
        let pool = self.repo.pool();
        let grouping = super::grouping::GroupingRepo::new(pool.clone());
        let links = self.links.all_links().await?;
        let unsure = self.links.unsure_nodes().await?;
        let categories = self.repo.profile_categories(&ids).await?;
        let products = yagra_meraki::MerakiDeviceRepo::new(pool.clone())
            .product_types(&ids)
            .await?;
        let aps = crate::topology::wireless::WirelessRepo::new(pool.clone())
            .filter_ap_nodes(&ids)
            .await?;
        let sites = self
            .groups
            .list()
            .await?
            .into_iter()
            .filter(|g| g.group_type == "site")
            .map(|g| g.id)
            .collect();
        let default_level = grouping.level().await?;
        let wait = grouping.wait().await?;
        let exceptions = grouping.exceptions().await?;
        // Effective tags (own + inherited − refused, ADR-135) only when an exception names a tag:
        // the folder read is the one this costs, and a deployment without one pays nothing.
        let node_tags = if exceptions.iter().any(|e| !e.tags.is_empty()) {
            let resolver =
                crate::inventory::tagres::TagResolver::build(self.groups.tag_rows().await?);
            nodes
                .iter()
                .map(|n| (n.id, resolver.effective(n)))
                .collect()
        } else {
            HashMap::new()
        };
        // An imported access point first, then a Meraki device by its product, then the profile.
        let ranks = ids
            .iter()
            .map(|id| {
                let rank = if aps.contains(id) {
                    Rank::AccessPoint
                } else if let Some(p) = products.get(id) {
                    Rank::for_category(yagra_common::category_for_product_type(&p.product_type))
                } else {
                    categories
                        .get(id)
                        .map_or(Rank::Other, |c| Rank::for_category(*c))
                };
                (NodeId::from(*id), rank)
            })
            .collect();
        Ok(GroupingFacts {
            links,
            unsure,
            ranks,
            sites,
            default_level,
            exceptions,
            node_tags,
            wait,
        })
    }
}

/// Load the config-derived alert base (thresholds + node-meta + the grouping graph).
///
/// 🚨 **Every read here propagates its error; none of them degrades to an empty value** (ADR-080).
/// Each one used to have its own `unwrap_or`, each justified as "the narrowing failure, so it is
/// safe" — and every one of those justifications was wrong in the same way. Narrowing does not mean
/// "no alert fires that would not have fired anyway" once alerts are *open*: a check whose rule
/// stops resolving is a check with no rule, and `AlertManager::observe`'s `!alerting` branch closes
/// every alert on it. So one failed `list_all()` resolved the whole fleet's threshold alerts, sent a
/// recovery for each, and re-fired them all thirty seconds later.
///
/// One rule, no list of which reads are "critical": **if anything failed, the caller keeps the
/// config it already has.** A list of exceptions is a thing that rots; a single `?` is not.
///
pub(crate) async fn load_alert_config_base(
    sources: &dyn AlertConfigSources,
) -> anyhow::Result<AlertConfigBase> {
    let rules = sources
        .thresholds()
        .await
        .map_err(|e| anyhow::anyhow!("load thresholds: {e}"))?;
    let nodes = sources
        .nodes()
        .await
        .map_err(|e| anyhow::anyhow!("load nodes: {e}"))?;
    // Folder-pool inheritance (0054).
    let pools = poolres::PoolResolver::build(
        sources
            .folder_pools()
            .await
            .map_err(|e| anyhow::anyhow!("load folder pools: {e}"))?,
    );
    // Folder-group threshold scope (ADR-075 Inc.3): a rule on a group covers every group inside
    // it, so each node needs its group plus every group above it. Read the edges once — the walk
    // is per-node and `group_ancestors` is a linear scan of this slice.
    let group_edges = sources
        .group_edges()
        .await
        .map_err(|e| anyhow::anyhow!("load group edges: {e}"))?;
    // Which metrics are per-interface (ADR-076). Built from the collection catalogue, never from
    // whether a sample carries an `ifindex` label — that label is a row key, so a chassis reading
    // would otherwise be split into one bogus check per "port" (ADR-011). The no-reading placeholders
    // (ADR-156) come from the same read, for the same reason: only the OID can decide either.
    let items = sources
        .collection_items()
        .await
        .map_err(|e| anyhow::anyhow!("load collection items: {e}"))?;
    // Plus the four metrics Yagra computes per port (ADR-076 decisions 2 and 9). No item collects
    // them, so the catalogue cannot name them, yet a port rule on one is exactly what overrides a
    // node rule on it. Without them the override count on Alerts > Metric alert rules answered
    // "overridden nowhere" for the very rules the evaluator was overriding port by port. The poll
    // path never sees a sample of one, so adding them changes nothing there.
    let mut per_interface = crate::discover::collection::per_interface_metric_names(&items);
    per_interface.extend(
        yagra_common::derived_metric::DERIVED_INTERFACE_METRICS
            .iter()
            .map(|m| (*m).to_owned()),
    );
    let no_reading = NoReadingMarkers::from_items(&items);
    let mut meta = HashMap::new();
    let mut pool_groups: HashMap<String, std::collections::BTreeSet<Uuid>> = HashMap::new();
    for node in &nodes {
        // Ungrouped nodes contribute nothing: a scoped caller cannot see them either way, and
        // adding a `None` bucket would be the fail-open reading.
        if let Some(group) = node.group {
            pool_groups
                .entry(pools.resolve_pool(node).to_owned())
                .or_default()
                .insert(group.as_uuid());
        }
        meta.insert(
            node.id,
            NodeMeta {
                profile: node.profile.as_ref().map(ToString::to_string),
                folder_group: node.group.map(|g| g.as_uuid()),
                folder_chain: node.group.map_or_else(Vec::new, |g| {
                    let own = g.as_uuid();
                    std::iter::once(own)
                        .chain(groups::group_ancestors(&group_edges, own))
                        .collect()
                }),
            },
        );
    }

    // ADR-236. A failed read keeps the previous config like every other one here: an empty graph
    // would quietly page every node of an outage on its own.
    let facts = sources
        .grouping_facts(&nodes)
        .await
        .map_err(|e| anyhow::anyhow!("load grouping facts: {e}"))?;
    let grouping = Arc::new(build_link_graph(&facts, &meta));
    let grouping_wait = facts.wait;

    // A failed read propagates like every other one here (ADR-080): an empty map would hide an
    // organization's alert from every scoped operator and un-label every stale node, silently.
    let folder_of: HashMap<NodeId, Uuid> = nodes
        .iter()
        .filter_map(|n| n.group.map(|g| (n.id, g.as_uuid())))
        .collect();
    let orgs = sources
        .orgs()
        .await
        .map_err(|e| anyhow::anyhow!("load organizations: {e}"))?
        .into_iter()
        .map(|(subject, name, node_ids)| {
            let nodes: std::collections::BTreeSet<NodeId> =
                node_ids.into_iter().map(NodeId::from).collect();
            let groups = nodes
                .iter()
                .filter_map(|n| folder_of.get(n).copied())
                .collect();
            (
                subject.storage_id(),
                super::OrgScope {
                    subject,
                    name,
                    groups,
                    nodes,
                },
            )
        })
        .collect();

    Ok(AlertConfigBase {
        rules,
        nodes,
        meta,
        pool_groups,
        orgs,
        grouping,
        grouping_wait,
        per_interface,
        no_reading,
    })
}

/// Resolve the set of nodes currently inside an active maintenance window. Time-dependent (window
/// boundaries move with wall-clock), so it runs every refresh cycle — but over the *cached* node
/// list, not a fresh DB scan. Folder-group scopes expand against the inventory tree (recursive incl.
/// subgroups, ADR-022) — the same chain the Troubleshoot scope uses; only touches the DB when one is
/// actually active.
///
/// **An exemption (migration 0081) subtracts from the *inherited* half only.** A window that names
/// a node — `WindowScope::Node` — always applies, so an operator who released a box from its
/// group's window and then deliberately opened one on that box gets the suppression they asked
/// for. Were exemptions applied to the union, that second window would do nothing and there would
/// be nothing on screen saying why.
async fn resolve_maintenance(
    maintenance: &MaintenanceRepo,
    groups: &groups::GroupRepo,
    repo: &NodeRepo,
    nodes: &[yagra_common::Node],
) -> Coverage {
    let windows = maintenance.active_windows().await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to load maintenance windows");
        Vec::new()
    });
    // ADR-160: the fleet-wide window an upgrade opens is not an operator's window and is taken out
    // here, so everything below resolves exactly the nodes it always did.
    let (scopes, paused_until) = split_windows(&windows);
    let named = maintenance::nodes_named_by_a_window(&scopes, nodes);
    let mut inherited = maintenance::nodes_covered_by_a_class_window(&scopes, nodes);
    let folder_groups: Vec<Uuid> = scopes
        .iter()
        .filter(|(level, _)| *level == maintenance::WindowScope::FolderGroup)
        .filter_map(|(_, id)| Uuid::parse_str(id).ok())
        .collect();
    if !folder_groups.is_empty() {
        match groups.edges().await {
            Ok(edges) => {
                let mut group_ids: Vec<Uuid> = Vec::new();
                for root in folder_groups {
                    group_ids.extend(groups::group_subtree(&edges, root));
                }
                match repo.nodes_in_groups(&group_ids).await {
                    // Folder-group coverage is inherited too: the window names the folder, not the
                    // node, so releasing one member must be able to cancel it.
                    Ok(node_ids) => {
                        inherited.extend(node_ids.into_iter().map(yagra_common::NodeId::from))
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to resolve folder-group maintenance");
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "failed to load group edges for maintenance"),
        }
    }
    let exempt = exempt_nodes(maintenance, maintenance::ExemptionKind::Maintenance).await;
    for node in &exempt {
        inherited.remove(node);
    }
    Coverage {
        maintenance: named.union(&inherited).copied().collect(),
        paused_until,
        // The same release, applied to the fleet-wide window: `window_is_inherited_by` says a
        // `System` window is inherited by every node, so an operator who took one box out of it
        // asked for that box to stay monitored through the upgrade.
        pause_exempt: exempt,
    }
}

/// Whether this cycle installs a new snapshot: the config base changed, or the windows resolved to
/// something other than what the engine is holding.
///
/// 🚨 Its own function because the comparison is the easiest half to get wrong. Before ADR-160 it
/// compared the maintenance set alone, and **an ordinary upgrade moves that set not at all** — it is
/// empty before the window and empty after it, so a pause added beside it would have been installed
/// once and never lifted, silencing the fleet until the next unrelated config edit.
pub(crate) fn swap_needed(base_changed: bool, last: Option<&Coverage>, now: &Coverage) -> bool {
    base_changed || last != Some(now)
}

/// What the currently active windows mean to the engine (ADR-160).
///
/// Two halves, because a window can be two different things. An operator's window says *this
/// equipment is being worked on*: the engine observes `Maintenance` for it and an open alert
/// resolves through its dwell. The fleet-wide `System` window an upgrade opens says *this
/// deployment is out of service*, which is not a statement about any device — so the engine judges
/// nothing at all while it lasts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Coverage {
    /// Nodes inside an operator's window.
    pub(crate) maintenance: std::collections::BTreeSet<NodeId>,
    /// When the fleet-wide pause stops, in unix milliseconds; `None` when no such window is open.
    pub(crate) paused_until: Option<i64>,
    /// Nodes released from the fleet-wide window, which keep being judged through it.
    pub(crate) pause_exempt: std::collections::BTreeSet<NodeId>,
}

/// Split the active windows into the operator scopes and the end of the fleet-wide pause.
///
/// The **latest** end wins when more than one `System` window is open — the same rule
/// [`maintenance::inherited_maintenance_end`] uses, and for the same reason: the pause has to last
/// as long as the reason for it does. Two can overlap in practice, since the bus-mode switch opens
/// one under the same scope id as an upgrade does.
pub(crate) fn split_windows(
    windows: &[(
        maintenance::WindowScope,
        String,
        chrono::DateTime<chrono::Utc>,
    )],
) -> (Vec<(maintenance::WindowScope, String)>, Option<i64>) {
    let mut scopes = Vec::new();
    let mut paused_until: Option<i64> = None;
    for (level, id, ends_at) in windows {
        if *level == maintenance::WindowScope::System {
            let end = ends_at.timestamp_millis();
            paused_until = Some(paused_until.map_or(end, |cur: i64| cur.max(end)));
        } else {
            scopes.push((*level, id.clone()));
        }
    }
    (scopes, paused_until)
}

/// The nodes released from `kind`, or an empty set if the read fails.
///
/// Degrading to "nobody is exempt" keeps a database hiccup on the side that **suppresses more**,
/// which is the same direction every other failure in this refresh takes: a lost exemption means
/// an operator's release stops applying and they see the node go quiet again, whereas inventing
/// one would silently un-suppress a node during planned work.
async fn exempt_nodes(
    maintenance: &MaintenanceRepo,
    kind: maintenance::ExemptionKind,
) -> std::collections::BTreeSet<NodeId> {
    match maintenance.exempt_nodes(kind).await {
        Ok(ids) => ids.into_iter().map(yagra_common::NodeId::from).collect(),
        Err(e) => {
            tracing::warn!(error = %e, kind = kind.as_str(), "failed to load suppression exemptions");
            std::collections::BTreeSet::new()
        }
    }
}

/// Assemble the full alert config (config base + current maintenance), with the no-reading
/// placeholders read alongside it (ADR-156). Used for the initial synchronous load at startup; the
/// refresh loop uses the two halves directly with generation caching so the base isn't rebuilt when
/// config is unchanged (S6).
///
/// The two are returned together so a caller cannot install one from a load whose other half failed.
pub(crate) async fn load_alert_config(
    sources: &dyn AlertConfigSources,
    maintenance: &MaintenanceRepo,
    groups: &groups::GroupRepo,
    repo: &NodeRepo,
) -> anyhow::Result<(AlertConfig, NoReadingMarkers)> {
    let base = load_alert_config_base(sources).await?;
    let coverage = resolve_maintenance(maintenance, groups, repo, &base.nodes).await;
    Ok((
        AlertConfig::new(base.rules, base.meta)
            .with_grouping(base.grouping)
            .with_grouping_wait(base.grouping_wait)
            .with_maintenance(coverage.maintenance)
            .with_pause(coverage.paused_until, coverage.pause_exempt)
            .with_pool_groups(base.pool_groups)
            .with_orgs(base.orgs)
            .with_per_interface(base.per_interface),
        base.no_reading,
    ))
}

/// What [`load_hours`] last built from, so an unchanged deployment does not re-read every node
/// every 30 seconds: the config generation (bumped by any folder, node or rule write) and the
/// default zone.
#[derive(Default)]
pub(crate) struct HoursCache {
    key: Option<(u64, Option<String>)>,
}

/// Load the zones a routing rule's window is read in (ADR-262 decision 3).
///
/// Only while some enabled rule has a window: otherwise the empty clock is installed and nothing
/// else is read. With one, every node's folder and every folder's zone are read - but only when
/// something they depend on changed. A failed read keeps the previous clock, the direction every
/// other read in this refresh takes. Call after [`load_routing`], whose rules it asks about.
pub(crate) async fn load_hours(
    notifier: &Notifier,
    store: &super::delivery_hours::DeliveryHoursRepo,
    repo: &NodeRepo,
    groups: &groups::GroupRepo,
    cache: &mut HoursCache,
) {
    if !notifier.any_timed_rule() {
        notifier.set_clock(super::rule_time::RuleClock::default());
        cache.key = None;
        return;
    }
    let default_zone = match store.default_zone().await {
        Ok(z) => z,
        Err(e) => {
            tracing::warn!(error = %e, "failed to load the default time zone");
            return;
        }
    };
    let key = (config_gen::current(), default_zone);
    if cache.key.as_ref() == Some(&key) {
        return;
    }
    let (nodes, folders) = match (repo.folder_rows().await, groups.time_zone_rows().await) {
        (Ok(n), Ok(f)) => (n, f),
        (n, f) => {
            let e = [n.err(), f.err()].into_iter().flatten().next();
            tracing::warn!(error = ?e, "failed to resolve the zones routing rules are read in");
            return;
        }
    };
    let nodes: Vec<(NodeId, Option<Uuid>)> = nodes
        .into_iter()
        .map(|(n, g)| (NodeId::from(n), g))
        .collect();
    let zone = yagra_base::wall_clock::zone_or_utc(key.1.as_deref());
    notifier.set_clock(super::rule_time::build_clock(&nodes, &folders, zone));
    cache.key = Some(key);
}

/// Load the WebUI address notifications link to (ADR-260). A read that fails reads as "not set",
/// which costs a notification its link rather than pointing it somewhere nobody chose.
pub(crate) async fn load_webui_url(notifier: &Notifier, repo: &NodeRepo) {
    notifier.set_webui_url(repo.get_webui_url().await);
}

/// Load the DB notification channels + routing rules into the notifier. Failures degrade to
/// the existing snapshot (warn) rather than dropping routing.
///
/// Also which nodes each rule's folders reach (ADR-262), read only when an enabled rule names a
/// folder. A failure to read it keeps the previous reach: clearing it would quietly drop every
/// folder rule's channels.
pub(crate) async fn load_routing(
    notifier: &Notifier,
    notifications: &NotificationRepo,
    repo: &NodeRepo,
    groups: &groups::GroupRepo,
) {
    // A failed read keeps the whole previous snapshot (ADR-080): an empty rule list would send
    // every alert to the catch-all and drop every folder rule's reach until the next refresh.
    let channels = match notifications.list_open_channels().await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "failed to load notification channels; keeping the last");
            return;
        }
    };
    let rules = match notifications.list_rules().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "failed to load routing rules; keeping the last");
            return;
        }
    };
    if rules.iter().any(|r| r.enabled && !r.group_ids.is_empty()) {
        match tokio::try_join!(repo.folder_rows(), groups.edges()) {
            Ok((nodes, edges)) => {
                let nodes: Vec<_> = nodes
                    .into_iter()
                    .map(|(n, g)| (NodeId::from(n), g))
                    .collect();
                notifier.set_rule_reach(crate::alerts::notify::rule_reach(&rules, &nodes, &edges));
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to resolve routing-rule folders; keeping the last")
            }
        }
    } else {
        notifier.set_rule_reach(crate::alerts::notify::RuleReach::new());
    }
    match notifications.catch_all().await {
        Ok(c) => notifier.set_catch_all(c),
        Err(e) => tracing::warn!(error = %e, "failed to load the catch-all; keeping the last"),
    }
    notifier.set_routing(channels, rules);
}

/// Leader-only refresh loop: keep the alert engine's config fresh. Rebuild the config-derived base
/// only when the config generation changes (S6, [`config_gen`]); re-resolve time-dependent
/// maintenance windows each cycle; reload classifier + event rules so edits apply without a restart.
/// Runs until the shutdown token drops it. Spawned by `LeaderTasks::spawn_refresh_loops`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_alert_config_refresh(
    alerts: Arc<AlertManager>,
    repo: Arc<NodeRepo>,
    thresholds: Arc<ThresholdStore>,
    maintenance: Arc<MaintenanceRepo>,
    group_repo: Arc<groups::GroupRepo>,
    classifier: Arc<classification::Classifier>,
    classification: Arc<classification::ClassificationRepo>,
    event_engine: Arc<events::EventEngine>,
    links: Arc<TopoLinkRepo>,
    no_reading: NoReadingHandle,
    sink: Arc<dyn yagra_alert::action::AlertSink>,
) {
    // Cache the config-derived alert base keyed by the config generation, so the full node scan +
    // meta/topology rebuild runs only after an actual config change (S6). Maintenance windows are
    // time-dependent, so re-resolve them each cycle over the cached node list, and only swap the
    // live config when the base or the in-maintenance set actually changed.
    // Built once: it is four `Arc` clones and the same handles this loop already holds. The loop
    // keeps the individual handles too, because maintenance resolution asks questions
    // that are not part of the config base.
    let sources = LiveConfigSources {
        repo: repo.clone(),
        thresholds: thresholds.clone(),
        groups: group_repo.clone(),
        links,
    };
    // Keyed by the config generation and the links generation together: a derivation that finds a
    // new link moves only the second (ADR-236), and the grouping graph has to follow it.
    let mut cached_base: Option<((u64, u64), AlertConfigBase)> = None;
    let mut last_coverage: Option<Coverage> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let generation = (config_gen::current(), topology_links::links_generation());
        let base_changed = cached_base.as_ref().map(|(g, _)| *g) != Some(generation);
        if base_changed {
            // 🚨 A failed rebuild installs nothing (ADR-080 decision 2). `cached_base` keeps its old
            // generation, so the next cycle sees the same mismatch and reads again — the retry is
            // the loop itself. Installing a partial base instead is what made a single database
            // blip resolve every open threshold alert in the fleet and page a recovery for each.
            match load_alert_config_base(&sources).await {
                Ok(base) => {
                    // Published only from a base whose every read succeeded, so a failed rebuild
                    // keeps the previous table exactly as it keeps the previous rules (ADR-080).
                    no_reading.publish(base.no_reading.clone());
                    cached_base = Some((generation, base));
                }
                Err(e) => {
                    metrics::counter!("yagra_alert_config_load_failures_total").increment(1);
                    tracing::warn!(error = %e, "rebuilding the alert config failed; keeping the previous one");
                    continue;
                }
            }
        }
        // Only reachable before the first successful build, and only when that build failed.
        let Some((_, base)) = cached_base.as_ref() else {
            continue;
        };
        // A release from inherited suppression is sized to the coverage in force when it is
        // granted, and coverage can stop sooner than it said it would. Re-derive them before
        // resolving: an orphaned release is not just a marker on a quiet row, it is a node the
        // *next* window over that group would skip. The handlers that remove coverage call this
        // too — this is the backstop that does not depend on anyone remembering to.
        match maintenance::reconcile_exemptions(&maintenance, &group_repo, &repo).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(count = n, "re-derived suppression exemptions"),
            Err(e) => tracing::warn!(error = %e, "failed to reconcile suppression exemptions"),
        }
        let coverage = resolve_maintenance(&maintenance, &group_repo, &repo, &base.nodes).await;
        if swap_needed(base_changed, last_coverage.as_ref(), &coverage) {
            let config = AlertConfig::new(base.rules.clone(), base.meta.clone())
                .with_grouping(base.grouping.clone())
                .with_grouping_wait(base.grouping_wait)
                .with_maintenance(coverage.maintenance.clone())
                .with_pause(coverage.paused_until, coverage.pause_exempt.clone())
                .with_pool_groups(base.pool_groups.clone())
                .with_orgs(base.orgs.clone())
                .with_per_interface(base.per_interface.clone());
            alerts.set_config(config);
            last_coverage = Some(coverage);
            if base_changed {
                // A new level or a new link changes who is rolled up into whom for an outage that
                // is already open, so the open alerts are judged again now rather than at the next
                // node that happens to go down or come back (ADR-236).
                for action in alerts.regroup() {
                    sink.dispatch(action).await;
                }
            }
        }
        // Pick up classification-rule edits without a restart (also reloaded inline by the
        // rule-edit handlers; this catches any drift / multi-instance future).
        if let Err(e) = classifier.reload(&classification).await {
            tracing::warn!(error = %e, "failed to refresh classification rules");
        }
        // Event rules + node address map (also reloaded inline after rule edits).
        event_engine.reload(&repo).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_common::{LinkSource, Node, NodeId};

    /// This module's own source, read through [`crate::module_source`]: it removes each test-only
    /// item rather than truncating at the first one, so a test-only declaration added here later
    /// cannot shorten what the structural assertions see (ADR-089/090/091).
    fn production_source() -> String {
        let code = crate::module_source::code("src/alerts", "config");
        // A floor: an absence claim over an empty string is satisfied by nothing at all.
        assert!(
            code.contains("async fn load_alert_config_base"),
            "the loader is not in the text these tests read; they would pass for want of anything to check"
        );
        code
    }

    /// Which read a [`FakeSources`] should fail. One at a time, so a test names the read it broke.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Fails {
        Nothing,
        Thresholds,
        Nodes,
        FolderPools,
        GroupEdges,
        CollectionItems,
        Orgs,
        GroupingFacts,
    }

    /// Every fallible read. A seventh added to the trait makes this list wrong in a way the
    /// compiler cannot see, which is why the walk below also counts against the trait's own text.
    const FALLIBLE: [Fails; 7] = [
        Fails::Thresholds,
        Fails::Nodes,
        Fails::FolderPools,
        Fails::GroupEdges,
        Fails::CollectionItems,
        Fails::Orgs,
        Fails::GroupingFacts,
    ];

    struct FakeSources {
        fails: Fails,
        nodes: Vec<Node>,
        /// What `grouping_facts` answers.
        facts: GroupingFacts,
        /// What `collection_items` answers.
        items: Vec<yagra_common::CollectionItem>,
        /// What `thresholds` answers.
        rules: Vec<yagra_common::StoredThreshold>,
    }

    impl FakeSources {
        fn new(fails: Fails, nodes: Vec<Node>) -> Self {
            Self {
                fails,
                nodes,
                facts: GroupingFacts::default(),
                items: Vec::new(),
                rules: Vec::new(),
            }
        }
        fn refuse(&self, which: Fails) -> anyhow::Result<()> {
            if self.fails == which {
                anyhow::bail!("the database said no");
            }
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl AlertConfigSources for FakeSources {
        async fn thresholds(&self) -> anyhow::Result<Vec<yagra_common::StoredThreshold>> {
            self.refuse(Fails::Thresholds)?;
            Ok(self.rules.clone())
        }
        async fn nodes(&self) -> anyhow::Result<Vec<Node>> {
            self.refuse(Fails::Nodes)?;
            Ok(self.nodes.clone())
        }
        async fn folder_pools(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>, Option<String>)>> {
            self.refuse(Fails::FolderPools)?;
            Ok(Vec::new())
        }
        async fn group_edges(&self) -> anyhow::Result<Vec<(Uuid, Option<Uuid>)>> {
            self.refuse(Fails::GroupEdges)?;
            Ok(Vec::new())
        }
        async fn collection_items(&self) -> anyhow::Result<Vec<yagra_common::CollectionItem>> {
            self.refuse(Fails::CollectionItems)?;
            Ok(self.items.clone())
        }
        async fn orgs(&self) -> anyhow::Result<Vec<(Subject, String, Vec<Uuid>)>> {
            self.refuse(Fails::Orgs)?;
            Ok(Vec::new())
        }
        async fn grouping_facts(&self, _nodes: &[Node]) -> anyhow::Result<GroupingFacts> {
            self.refuse(Fails::GroupingFacts)?;
            Ok(self.facts.clone())
        }
    }

    fn nid(n: u128) -> NodeId {
        NodeId::from(Uuid::from_u128(n))
    }

    fn node(id: u128, parent: Option<u128>) -> Node {
        let mut n = Node::new(
            nid(id),
            format!("n{id}"),
            "10.0.0.1".parse().expect("an address"),
        );
        n.parent = parent.map(nid);
        n
    }

    /// **Acceptance side, and it runs first on purpose.** Everything below asserts a *refusal*, and
    /// a loader that refused everything would satisfy all of them
    /// (`rejection-only-tests-pass-when-everything-rejects`).
    #[tokio::test]
    async fn a_healthy_source_set_produces_the_base_it_was_given() {
        let sources = FakeSources::new(Fails::Nothing, vec![node(1, None), node(2, Some(1))]);
        let base = load_alert_config_base(&sources)
            .await
            .expect("nothing failed, so nothing should refuse");
        assert_eq!(base.nodes.len(), 2);
        assert_eq!(base.meta.len(), 2, "every node gets a metadata entry");
    }

    /// One collection read feeds both catalogue-derived sets (ADR-076, ADR-156): the per-interface
    /// names and the no-reading placeholders come out of the same items, so neither can be built
    /// from a state of the tables the other did not see.
    #[tokio::test]
    async fn one_collection_read_yields_the_per_interface_names_and_the_no_reading_table() {
        let mut sources = FakeSources::new(Fails::Nothing, vec![node(1, None)]);
        sources.items = yagra_common::builtin_templates()
            .into_iter()
            .flat_map(|t| t.items)
            .chain(yagra_common::builtin_catalog())
            .collect();
        let base = load_alert_config_base(&sources).await.expect("healthy");
        assert!(base.per_interface.contains("if_hc_in_octets"));
        assert!(!base.per_interface.contains("huawei_temp"));
        // The derived per-port metrics are named by no item, and a port rule on one still
        // overrides a node rule on it (ADR-076) — so the set carries them whatever the items say.
        for derived in yagra_common::derived_metric::DERIVED_INTERFACE_METRICS {
            assert!(base.per_interface.contains(derived), "{derived}");
        }
        assert_eq!(
            base.no_reading,
            NoReadingMarkers::from_items(&sources.items),
            "the table is the one the items make"
        );
        assert_ne!(
            base.no_reading,
            NoReadingMarkers::default(),
            "the shipped catalogue declares a placeholder, so the table cannot be empty"
        );
    }

    /// ADR-076: a node rule on a derived per-port metric is overridden on the node whose port has
    /// its own rule, counted from the config the loader actually builds. The override count on
    /// Alerts > Metric alert rules reads exactly this set, and with no collection item naming the
    /// derived metrics it used to answer "overridden nowhere" while the evaluator was letting the
    /// port rule win.
    #[tokio::test]
    async fn a_port_rule_on_a_derived_metric_counts_against_the_node_rule_it_overrides() {
        use yagra_common::{ScopeLevel, ThresholdBounds, ThresholdRule};
        let a = nid(1);
        let rule = |level, ids: Vec<String>| {
            yagra_common::StoredThreshold::new(
                Uuid::new_v4(),
                level,
                ids,
                ThresholdRule::new(
                    yagra_common::derived_metric::METRIC_IF_IN_BPS,
                    ThresholdBounds::below(Some(1.0), None),
                    1,
                ),
            )
        };
        let on_node = rule(ScopeLevel::Node, vec![a.to_string()]);
        let on_port = rule(
            ScopeLevel::Interface,
            vec![yagra_common::interface_scope_id(a.as_uuid(), 3)],
        );
        let mut sources = FakeSources::new(Fails::Nothing, vec![node(1, None)]);
        sources.rules = vec![on_node.clone(), on_port.clone()];
        let base = load_alert_config_base(&sources).await.expect("healthy");
        let got =
            yagra_alert::rules::overridden_counts(&base.rules, &base.meta, &base.per_interface);
        assert_eq!(got.get(&on_node.id), Some(&1), "{got:?}");
        assert_eq!(
            got.get(&on_port.id),
            None,
            "the port rule is the one in force"
        );
    }

    /// 🚨 **ADR-080: a failed read refuses; it never becomes an empty value.**
    ///
    /// Each read used to carry its own `unwrap_or`, justified as "the narrowing failure, so it is
    /// safe". They were wrong the same way: narrowing is not harmless once alerts are open, because
    /// a check whose rule stops resolving is a check with no rule, and `AlertManager::observe`
    /// closes every alert on one of those. A single failed threshold read therefore resolved the
    /// whole fleet's alerts and paged a recovery for each.
    ///
    /// ⚠️ **This test could not be written before ADR-093, and the version it replaced said so** —
    /// it grepped the loader for `unwrap_or`, and its doc claimed "the failure needs a sick database
    /// to reproduce, so no behavioural test can stand in for it". A fake that returns `Err` is a
    /// sick database. The claim was true of the code as it stood, and false of the code it described.
    #[tokio::test]
    async fn every_fallible_read_refuses_rather_than_narrowing() {
        for which in FALLIBLE {
            let sources = FakeSources::new(which, vec![node(1, None)]);
            assert!(
                load_alert_config_base(&sources).await.is_err(),
                "{which:?} failed and the loader returned a base anyway; an empty ruleset is \
                 indistinguishable from `every rule was deleted` and resolves the fleet"
            );
        }

        // …and the walk covers every fallible read the trait declares, rather than a list that can
        // fall behind it. A read nobody breaks is a read that may still narrow.
        let src = production_source();
        let decl = src
            .split("trait AlertConfigSources: Send + Sync {")
            .nth(1)
            .expect("the trait is declared in this file");
        let decl = &decl[..decl.find("\n}\n").unwrap_or(decl.len())];
        assert!(
            decl.contains("async fn thresholds"),
            "the slice is not the trait's body, so the count below is of nothing"
        );
        assert_eq!(
            decl.matches("-> anyhow::Result<").count(),
            FALLIBLE.len(),
            "the trait declares a number of fallible reads this test does not walk"
        );
    }

    /// **The grouping graph is built from the facts by the loader's own rule** (ADR-236): a node takes
    /// the level of its nearest folder that has one, else the deployment's; its site is the nearest
    /// Site folder above it; a CDP/LLDP link is physical and a subnet link is not.
    #[test]
    fn the_grouping_graph_takes_the_nearest_folder_level_and_site() {
        let (site, floor, other) = (
            Uuid::from_u128(900),
            Uuid::from_u128(901),
            Uuid::from_u128(902),
        );
        let meta: HashMap<NodeId, NodeMeta> = [
            // On a floor inside a site: the floor's level wins over the site's.
            (nid(1), vec![floor, site]),
            // Directly in the site.
            (nid(2), vec![site]),
            // Nowhere with a level of its own.
            (nid(3), vec![other]),
        ]
        .into_iter()
        .map(|(n, chain)| {
            (
                n,
                NodeMeta {
                    folder_group: chain.first().copied(),
                    folder_chain: chain,
                    ..NodeMeta::default()
                },
            )
        })
        .collect();
        let link = |a: u128, b: u128, s: LinkSource| {
            let mut l = yagra_common::DerivedLink::new(nid(a), nid(b), s);
            l.sources = vec![s];
            l
        };
        let facts = GroupingFacts {
            links: vec![
                link(1, 2, LinkSource::Lldp),
                link(2, 3, LinkSource::L3Subnet),
            ],
            sites: [site].into_iter().collect(),
            default_level: Level::Off,
            exceptions: vec![
                super::super::grouping::GroupingException {
                    id: Uuid::new_v4(),
                    group_ids: vec![site],
                    tags: Vec::new(),
                    join: crate::alerts::applies_to::Join::Or,
                    tag_match: crate::alerts::applies_to::TagMatch::Any,
                    level: Level::Site,
                },
                super::super::grouping::GroupingException {
                    id: Uuid::new_v4(),
                    group_ids: vec![floor],
                    tags: Vec::new(),
                    join: crate::alerts::applies_to::Join::Or,
                    tag_match: crate::alerts::applies_to::TagMatch::Any,
                    level: Level::Certain,
                },
            ],
            ..GroupingFacts::default()
        };
        let g = build_link_graph(&facts, &meta);
        assert_eq!(g.level_of(nid(1)), Level::Certain);
        assert_eq!(g.level_of(nid(2)), Level::Site);
        assert_eq!(g.level_of(nid(3)), Level::Off);
        // 1 and 2 share a physical link; 2 and 3 only a subnet, so 3 sees 2 but at Certain the
        // subnet does not count.
        assert_eq!(g.neighbours(nid(1)), [nid(2)].into_iter().collect());
        assert_eq!(g.neighbours(nid(3)), [nid(2)].into_iter().collect());
        let down: std::collections::BTreeSet<NodeId> = [nid(1), nid(2)].into_iter().collect();
        // Node 3 is alive beside node 2, but only by subnet; 2 has a physical link, so it is judged
        // by that one, whose far end is down. The region {1, 2} has no border, and the lower id
        // speaks for it.
        assert_eq!(g.root_cause(nid(2), &down), Some(nid(1)));
    }

    /// The facts reach the engine's config: a failed read keeps the previous config (the walk in
    /// `every_failed_read_keeps_the_previous_config`), and a healthy one is installed as built.
    #[tokio::test]
    async fn the_grouping_facts_reach_the_base() {
        let mut sources = FakeSources::new(Fails::Nothing, vec![node(1, None), node(2, None)]);
        let mut l = yagra_common::DerivedLink::new(nid(1), nid(2), LinkSource::Cdp);
        l.sources = vec![LinkSource::Cdp];
        sources.facts.links = vec![l];
        sources.facts.default_level = Level::Links;
        let base = load_alert_config_base(&sources).await.expect("healthy");
        assert_eq!(base.grouping.level_of(nid(1)), Level::Links);
        assert_eq!(base.grouping.link_count(), 1);
    }

    // ── ADR-160: the fleet-wide window is split out of the operator scopes ───────────────────────

    fn at(secs: i64) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp(secs, 0).expect("a valid instant")
    }

    #[test]
    fn a_system_window_pauses_rather_than_maintains() {
        let (scopes, paused_until) = split_windows(&[(
            maintenance::WindowScope::System,
            maintenance::UPGRADE_SCOPE_ID.to_owned(),
            at(600),
        )]);
        assert!(
            scopes.is_empty(),
            "the upgrade's window resolved to nodes, so every check observes `Maintenance`"
        );
        assert_eq!(paused_until, Some(600_000));
    }

    #[test]
    fn an_operator_window_inside_a_system_window_keeps_its_own_scope() {
        let (scopes, paused_until) = split_windows(&[
            (maintenance::WindowScope::Node, "n-1".to_owned(), at(300)),
            (
                maintenance::WindowScope::System,
                maintenance::UPGRADE_SCOPE_ID.to_owned(),
                at(600),
            ),
        ]);
        assert_eq!(
            scopes,
            vec![(maintenance::WindowScope::Node, "n-1".to_owned())],
            "an operator's window was swallowed by the upgrade's"
        );
        assert_eq!(paused_until, Some(600_000));
    }

    /// The latest end wins: the bus-mode switch opens a window under the same scope id, so two can
    /// overlap, and a pause that ended at the earlier one would judge through the second.
    #[test]
    fn the_pause_ends_at_the_latest_system_window_end() {
        let system = maintenance::WindowScope::System;
        let id = maintenance::UPGRADE_SCOPE_ID.to_owned();
        let (_, paused_until) =
            split_windows(&[(system, id.clone(), at(900)), (system, id, at(300))]);
        assert_eq!(paused_until, Some(900_000));
    }

    #[test]
    fn no_window_pauses_nothing() {
        let (scopes, paused_until) = split_windows(&[]);
        assert!(scopes.is_empty());
        assert_eq!(paused_until, None);
    }

    /// 🚨 The refresh installs a snapshot when the *coverage* changes, not when the maintenance set
    /// does. An ordinary upgrade leaves that set empty on both sides of the window, so comparing it
    /// alone would install the pause once and never lift it.
    #[test]
    fn the_refresh_swaps_the_config_when_only_the_pause_changes() {
        let idle = Coverage::default();
        let paused = Coverage {
            paused_until: Some(600_000),
            ..Coverage::default()
        };
        assert!(swap_needed(false, Some(&idle), &paused), "the pause opened");
        assert!(swap_needed(false, Some(&paused), &idle), "the pause lifted");
        assert!(
            !swap_needed(false, Some(&paused), &paused),
            "nothing moved, so the snapshot is rebuilt for nothing"
        );
        assert!(
            swap_needed(true, Some(&idle), &idle),
            "a changed config base always installs"
        );
    }
}
