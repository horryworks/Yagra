// SPDX-License-Identifier: AGPL-3.0-only
//! The metric-store seam: where poll results are written and read back.
//!
//! [`MetricStore`] abstracts the TSDB so the API and the result consumer don't care
//! whether they talk to VictoriaMetrics ([`VmStore`], live) or the in-memory skeleton
//! ([`InMemorySink`]). Writes use VictoriaMetrics' Prometheus import endpoint with the
//! thin-label exposition line (ADR-011); reads use an instant `query`. Raw counters are
//! stored as-is; rates are derived at query time (ADR-012).

use async_trait::async_trait;
use serde::Serialize;
use std::sync::Arc;
use uuid::Uuid;
use yagra_bus::PollResult;
use yagra_common::{HostSample, SeriesKey};

use crate::tsdb::sink::InMemorySink;

/// Count (and debug-log) a poller-supplied sample dropped for a malformed metric name at the TSDB
/// write edge. The name is the thing that failed validation, so it's safe to log for diagnosis
/// (it never carries a credential — those never become metric names).
fn reject_sample(metric: &str) {
    metrics::counter!("yagra_result_samples_rejected_total", "reason" => "invalid_metric_name")
        .increment(1);
    tracing::debug!(
        metric,
        "dropped sample with invalid metric name at TSDB write edge"
    );
}

/// How a fleet Top-N collapses each node's series to a single rankable value over the lookback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopAgg {
    /// The most recent value within the instant lookback window (the value "now").
    Now,
    /// The peak value over the trailing hour (sustained hotspots, robust to a momentary dip).
    Max1h,
}

/// A fleet interface Top-N dimension. Each maps to a fixed, safe PromQL rate expression over the
/// thin-label interface counters (never user-interpolated) — so the API edge only validates the
/// enum, not a raw metric string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterfaceTopMetric {
    /// Total throughput in+out (bits/sec).
    Throughput,
    /// Inbound throughput (bits/sec).
    InBps,
    /// Outbound throughput (bits/sec).
    OutBps,
    /// Errors in+out (per second).
    Errors,
    /// Discards in+out (per second).
    Discards,
}

impl InterfaceTopMetric {
    /// Every dimension. Exists so a test can check a property across all of them — a new variant
    /// then has to satisfy it rather than being quietly excluded.
    ///
    /// `#[cfg(test)]` because that is its whole purpose; an `#[allow(dead_code)]` would say the
    /// same thing less honestly, and would keep saying it after a real caller appeared.
    #[cfg(test)]
    pub const ALL: [Self; 5] = [
        Self::Throughput,
        Self::InBps,
        Self::OutBps,
        Self::Errors,
        Self::Discards,
    ];
}

/// Direction for the interface rate-delta (traffic spikes vs drops).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaDirection {
    /// Largest positive change (spikes).
    Up,
    /// Largest negative change (drops).
    Down,
}

/// Live per-interface values for the node-detail interface list, fetched in one batch and demuxed
/// by ifindex (instead of a per-interface query fan-out). Rates are bytes/sec — the caller scales
/// ×8 for bits/sec; `oper_status` is the raw `if_oper_status`.
#[derive(Debug, Clone, Copy, Default)]
pub struct InterfaceLive {
    /// Inbound octet rate (bytes/sec) over the lookback, or `None` with no data.
    pub in_bps: Option<f64>,
    /// Outbound octet rate (bytes/sec) over the lookback, or `None` with no data.
    pub out_bps: Option<f64>,
    /// Latest `if_oper_status`, or `None` with no data.
    pub oper_status: Option<f64>,
}

/// One point of a time series: Unix-seconds timestamp and value.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct MetricPoint {
    /// Unix timestamp in seconds.
    pub t: i64,
    /// Sample value.
    pub v: f64,
}

/// What the TSDB actually holds for one metric name on one node.
///
/// The store used to answer this question with a bare name ([`MetricStore::node_metric_names`]),
/// which is all the Troubleshoot analyses need. It is not enough to *display* a metric: the caller
/// cannot tell a node-level scalar from a per-entity table without knowing whether the series carry
/// an `ifindex` label, and the read that suits one is wrong for the other (ADR-046 decision 3).
///
/// ⚠️ `has_ifindex` does **not** mean "per interface". `yagra-transport`'s SNMP walker folds a
/// multi-index table's instance OID into a synthetic ifindex (FNV-1a), so the label is a per-entity
/// row key that may or may not name a real interface. Resolving which is a question for whoever
/// holds the interface inventory — the TSDB cannot answer it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSeries {
    /// The metric name (`__name__`).
    pub metric: String,
    /// At least one of this metric's series on this node carries an `ifindex` label.
    pub has_ifindex: bool,
    /// How many distinct series share this metric name on this node.
    pub series_count: u32,
    /// The distinct `ifindex` values seen, ascending. Empty when `has_ifindex` is false.
    pub ifindexes: Vec<i32>,
}

/// Somewhere poll results are written and read back.
#[async_trait]
pub trait MetricStore: Send + Sync {
    /// Liveness probe for the backing store, for the system-health endpoint. Defaults to `true`
    /// (the in-memory sink is always up); [`VmStore`] overrides it to ping VictoriaMetrics.
    async fn healthy(&self) -> bool {
        true
    }
    /// The retention window this store is actually enforcing, as it reports it (ADR-040).
    ///
    /// Retention here is a process start flag with no runtime API, so Yagra cannot change it — it
    /// can only report it honestly. `None` means unknown: unreachable, or running the product's own
    /// default. Never substitute a guess; the UI shows "unknown" instead.
    async fn retention_flag(&self) -> Option<String> {
        None
    }
    /// Persist every sample in a completed poll.
    async fn write(&self, result: &PollResult);
    /// Persist the samples of a **batch** of completed polls in as few round-trips as possible —
    /// the async ingest writer (ADR-025) calls this so many results coalesce into one import. Returns
    /// `false` when the batch was **not** durably accepted, so the writer's retry/spill loop can
    /// re-queue it. The default loops [`write`] (correct for the skeleton sink and any store); only
    /// [`VmStore`] overrides it with a single coalesced POST that reports success/failure.
    async fn write_batch(&self, results: &[Arc<PollResult>]) -> bool {
        for result in results {
            self.write(result).await;
        }
        true
    }
    /// The latest value for a series, if any.
    async fn latest(&self, key: &SeriesKey) -> Option<f64>;
    /// Sampled values for a series over `[from_s, to_s]` at `step_s` resolution
    /// (oldest first). Empty if the store has no history (e.g. the in-memory sink).
    async fn range(&self, key: &SeriesKey, from_s: i64, to_s: i64, step_s: u64)
        -> Vec<MetricPoint>;
    /// Per-second rate of a counter series sampled across `[from_s, to_s]` at `step_s`
    /// resolution (oldest first), each point a `rate(...[lookback_s])`. For charting a
    /// counter as a rate over time. Empty if the store has no history.
    async fn rate_range(
        &self,
        key: &SeriesKey,
        from_s: i64,
        to_s: i64,
        step_s: u64,
        lookback_s: u64,
    ) -> Vec<MetricPoint>;
    /// Latest **node-level aggregate** (`max` across the metric's table/entity series) for the
    /// key's metric, robust to poll jitter. Collapses a per-entity table gauge (e.g. CPU% per
    /// `entPhysicalIndex`, one series per core) into a single node value — the idle entities
    /// reporting 0 drop out. `None` if the store has no such series.
    async fn aggregate_latest(&self, key: &SeriesKey) -> Option<f64>;
    /// Sampled node-level aggregate (`max`) over `[from_s, to_s]` at `step_s` resolution
    /// (oldest first). For charting a per-entity gauge as one node series. Empty if no history.
    async fn aggregate_range(
        &self,
        key: &SeriesKey,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint>;
    /// The `limit` nodes with the highest value for `metric`, fleet-wide, as `(node_id, value)`
    /// pairs sorted descending. Any per-entity/per-interface series is collapsed to a node max,
    /// so the ranking is by node and the result carries only the node id (names are joined from
    /// PostgreSQL at the API edge, ADR-011). `metric` is a validated identifier OR a
    /// caller-built `{__name__=~"…"}` selector (logical CPU/memory alias). Empty if the store has
    /// no such data (e.g. the in-memory sink).
    async fn top_nodes(&self, metric: &str, agg: TopAgg, limit: usize) -> Vec<(Uuid, f64)>;
    /// The `limit` interfaces with the highest value for `metric`, fleet-wide, as
    /// `(node_id, ifindex, value)` sorted descending. Ranks by query-time `rate()` of the thin
    /// interface counters; names (node + if_name/if_alias) are joined from PostgreSQL at the edge.
    /// Empty if the store has no such data.
    async fn top_interfaces(
        &self,
        metric: InterfaceTopMetric,
        agg: TopAgg,
        limit: usize,
    ) -> Vec<(Uuid, i32, f64)>;
    /// Every interface whose current throughput is at or above `floor_bps`, as
    /// `(node, ifindex, bits/sec)` — the candidate set a per-interface threshold evaluator
    /// classifies (ADR-076).
    ///
    /// 🚨 **`None` means the query did not answer; `Some(vec![])` means nothing is above the
    /// floor. Every other read on this trait collapses those two into an empty vector, and this
    /// one deliberately does not.** A threshold evaluator treats "absent from the candidate set"
    /// as "below its bound", so an empty answer *clears* alerts. If a five-minute VictoriaMetrics
    /// hiccup returned `Some(vec![])`, every interface alert in the fleet would resolve, send a
    /// recovery to PagerDuty, and re-fire on the way back — a notification storm produced by the
    /// monitoring system's own infrastructure, which `monitoring-conventions.md` classes as a bug.
    /// Do not "tidy" this signature to match its neighbours.
    ///
    /// `nodes` narrows the query to those nodes' ports. `None` means the whole fleet — what a rule
    /// scoped too broadly to enumerate (global / profile / tag / folder) asks for. `Some(&[])`
    /// means nothing is covered, and the answer is empty rather than absent. An implementation
    /// that cannot narrow may ignore it: the result is then a superset, and the caller resolves
    /// each port's rules anyway.
    async fn interface_candidates(
        &self,
        metric: InterfaceTopMetric,
        floor_bps: f64,
        nodes: Option<&[Uuid]>,
    ) -> Option<Vec<(Uuid, i32, f64)>>;

    /// The node ids that have reported **any of** `metrics` within the trailing `within_secs`
    /// window — the "fresh" set for fleet data-coverage. The API edge diffs this against the
    /// inventory to find stale (silent) nodes. Empty if the store has no such data.
    ///
    /// A list rather than one name because liveness is per node kind: a URL monitor is never
    /// pinged, so asking every node about `icmp_rtt_ms` reported three of the four kinds as silent
    /// however well they were working (ADR-059). Callers pass `NodeKind::LIVENESS_METRICS` rather
    /// than assembling their own, and an implementation must return each id **once** even when a
    /// node has several of the series.
    async fn fresh_node_ids(&self, metrics: &[&str], within_secs: u64) -> Vec<Uuid>;

    /// Like [`fresh_node_ids`], but restricted to `scope` — the fresh subset of a **page** of nodes
    /// rather than the whole fleet (S20). The paged fallback probe (`display_states`) asks about
    /// at most a page of unobserved nodes, so it must not pull every fleet series back from the TSDB.
    /// The default fetches the fleet set and intersects (correct but unscoped); [`VmStore`] overrides
    /// it to push the id set into the query selector so only those series are returned. Empty `scope`
    /// ⇒ empty (no query).
    ///
    /// ⚠️ **Any size of `scope` is the implementation's problem, never the caller's.** A store with a
    /// limit on how many ids one query can name splits the scope itself; a caller that split it too
    /// would be a second copy of a limit it cannot see.
    async fn fresh_node_ids_scoped(
        &self,
        metrics: &[&str],
        within_secs: u64,
        scope: &[Uuid],
    ) -> Vec<Uuid> {
        if scope.is_empty() {
            return Vec::new();
        }
        let want: std::collections::HashSet<Uuid> = scope.iter().copied().collect();
        self.fresh_node_ids(metrics, within_secs)
            .await
            .into_iter()
            .filter(|id| want.contains(id))
            .collect()
    }
    /// The `limit` interfaces whose total throughput changed the most vs `window_secs` ago, as
    /// `(node_id, ifindex, signed_delta_bps)` ordered by magnitude. `Up` ⇒ biggest increases
    /// (spikes), `Down` ⇒ biggest decreases (drops). Empty if the store has no such data.
    async fn interface_delta(
        &self,
        direction: DeltaDirection,
        window_secs: u64,
        limit: usize,
    ) -> Vec<(Uuid, i32, f64)>;
    /// Fleet aggregate throughput: the sum of all interface in/out rates (×8 = bits/sec) sampled
    /// across `[from_s, to_s]` at `step_s`, as `(in_bps_points, out_bps_points)` oldest-first.
    /// Empty if the store has no history.
    async fn throughput_range(
        &self,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> (Vec<MetricPoint>, Vec<MetricPoint>);
    /// Total throughput (in+out rate ×8 = bits/sec) for one interface over `[from_s, to_s]` at
    /// `step_s`, oldest first. For the per-link utilization heatmap. Empty if no history.
    async fn interface_throughput_range(
        &self,
        node: Uuid,
        ifindex: i32,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint>;
    /// One port's traffic in one direction, in **bits**/sec, over `[from_s, to_s]` at `step_s`
    /// (oldest first) — the port chart, on the REST edge and `get_interface_series` alike.
    /// `port` is `(node, ifindex)`.
    ///
    /// Its own read rather than `rate_range` of the octet counter, because a Meraki switch port has
    /// no counter: its rate is stored as a gauge, and [`VmStore`] folds the two into one expression
    /// (ADR-167 decision 7). The default is the counter half alone — what every store without that
    /// expression can answer, and exactly what the chart read before.
    async fn interface_bps_range(
        &self,
        port: (Uuid, i32),
        dir: PortDirection,
        from_s: i64,
        to_s: i64,
        step_s: u64,
        lookback_s: u64,
    ) -> Vec<MetricPoint> {
        let (node, ifindex) = port;
        let key = SeriesKey::interface(
            yagra_common::NodeId::from(node),
            yagra_common::IfIndex(u32::try_from(ifindex).unwrap_or(0)),
            dir.counter(),
        );
        self.rate_range(&key, from_s, to_s, step_s, lookback_s)
            .await
            .into_iter()
            .map(|p| MetricPoint {
                t: p.t,
                v: p.v * 8.0,
            })
            .collect()
    }
    /// The series `node` actually has data for within the trailing `within_secs` window, one entry
    /// per metric name (ADR-046 decision 3). Empty if the store can't enumerate (the in-memory sink,
    /// which keeps only the latest value and cannot enumerate per node).
    ///
    /// This is the primitive; [`Self::node_metric_names`] is the thin wrapper over it that the
    /// Troubleshoot analyses use.
    async fn node_series(&self, _node: Uuid, _within_secs: u64) -> Vec<NodeSeries> {
        Vec::new()
    }
    /// The distinct metric names that have at least one sample for `node` within the trailing
    /// `within_secs` window — i.e. which series actually have data for the node (used by the
    /// Troubleshoot analyses to discover what to scan). Sorted and deduplicated.
    ///
    /// Kept as a wrapper rather than folded into [`Self::node_series`] so the three analysis call
    /// sites, which only ever wanted names, do not have to learn about series shape.
    async fn node_metric_names(&self, node: Uuid, within_secs: u64) -> Vec<String> {
        names_of(self.node_series(node, within_secs).await)
    }

    /// Live per-interface throughput + oper-status for ONE node in a fixed number of round-trips
    /// (node-scoped queries demuxed by ifindex), NOT one query per interface. The node-detail
    /// interface list refreshes for every open client, so a 48-port switch must not fan out into
    /// ~150 sequential TSDB queries. Keyed by ifindex; the in/out values are octet **rates**
    /// (bytes/sec — the caller scales ×8) over `lookback_s`. Default: empty (the in-memory sink has
    /// no interface series); [`VmStore`] overrides it with the batched node-scoped form.
    async fn node_interface_live(
        &self,
        _node: Uuid,
        _lookback_s: u64,
    ) -> std::collections::HashMap<i32, InterfaceLive> {
        std::collections::HashMap::new()
    }

    /// The latest value of **every series** of `metric`, fleet-wide, keyed by `(node, row)`.
    ///
    /// The row key is the series' `ifindex` label, whatever it means for that metric — a port for
    /// IF-MIB, a memory pool for `cisco_mem_used`, a filesystem for `hr_storage_used`. A metric
    /// with no `ifindex` label answers with row `0`, so a scalar and a one-row table look the same
    /// to the caller and there is only one code path.
    ///
    /// 🚨 **Rows, not an aggregate, and that is the whole point** (ADR-105 decision 2). A derived
    /// ratio has to pair its numerator and denominator *within one row*: `max(hr_storage_used)` over
    /// `max(hr_storage_size)` divides a small `/boot`'s usage by a large `/`'s capacity and reports
    /// it as a disk-full alert. [`Self::aggregate_latest`] is the right answer for a single metric
    /// and the wrong one for a pair.
    ///
    /// One round-trip per metric for the whole fleet, so an evaluator's cost is the number of
    /// derived metrics with a live rule, not the number of nodes. `nodes` narrows the selector when
    /// the rules in force name their nodes; `None` means the fleet (a rule scoped to a group or a
    /// profile cannot be enumerated without the inventory).
    ///
    /// Default: empty (the in-memory sink keeps only the latest value and cannot enumerate), so
    /// only [`VmStore`] implements it and the three fakes are untouched.
    async fn series_rows(
        &self,
        _metric: &str,
        _nodes: Option<&[Uuid]>,
        _within_secs: u64,
    ) -> std::collections::HashMap<(Uuid, i64), f64> {
        std::collections::HashMap::new()
    }

    /// [`Self::series_rows`] for named `(node, row)` pairs only — the selector narrows on both
    /// `node` and `ifindex`, so a node with 500 ports answers for the two that were asked about
    /// (ADR-180 Inc.4 decision 7). The two filters are independent, so the store may return a pair
    /// nobody asked for (node A's row 7 because node B's row 7 was asked); those are dropped here,
    /// and the answer holds only requested pairs. An empty `rows` asks nothing and answers empty.
    ///
    /// Default: empty, for the same reason as `series_rows`.
    async fn series_rows_at(
        &self,
        _metric: &str,
        _rows: &[(Uuid, i64)],
        _within_secs: u64,
    ) -> std::collections::HashMap<(Uuid, i64), f64> {
        std::collections::HashMap::new()
    }

    /// The latest value of every series of `metric` on `nodes`, keyed by `(node, row)`, as it
    /// stood `offset_secs` ago — `0` for now. Rows exactly as [`Self::series_rows`] spells them.
    ///
    /// For a question asked about a whole folder (ADR-251 decision 12): two instants per metric
    /// cost one read per ~200 nodes each, where a range per node would cost one read per node.
    ///
    /// ⚠️ **Any size of `nodes` is the implementation's problem**, as for
    /// [`Self::fresh_node_ids_scoped`]: [`VmStore`] splits it into queries VictoriaMetrics accepts,
    /// and a batch that fails costs only its own nodes — they read as "no data", which the caller
    /// counts and never reads as "fine". An empty `nodes` asks nothing.
    ///
    /// Default: empty, for the same reason as `series_rows`.
    async fn rows_at_offset(
        &self,
        _metric: &str,
        _nodes: &[Uuid],
        _offset_secs: u64,
    ) -> std::collections::HashMap<(Uuid, i64), f64> {
        std::collections::HashMap::new()
    }

    /// Persist a host self-metrics sample as low-cardinality `yagra_host_*{instance,role[,pool]
    /// [,mount]}` series (self-observability). Core is the single writer for **every** instance —
    /// its own host (`role="core"`) and each poller (`role="poller"`, whose samples arrive over
    /// the heartbeat, so remote pollers behind NAT/FW are covered). Default: no-op (the in-memory
    /// sink keeps no history, so the skeleton renders empty host trends).
    async fn write_host_sample(
        &self,
        _instance: &str,
        _role: &str,
        _pool: Option<&str>,
        _sample: &HostSample,
        _at_unix_ms: i64,
    ) {
    }

    /// Range of a scalar host self-metric (bare suffix, e.g. `cpu_pct`, `load1`, `mem_used_bytes`)
    /// for one instance, `[from_s, to_s]` at `step_s` (oldest first). The metric suffix is an
    /// internal constant (never user input); the `instance` label is escaped. Default: empty.
    async fn host_metric_range(
        &self,
        _instance: &str,
        _metric: &str,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
    ) -> Vec<MetricPoint> {
        Vec::new()
    }

    /// Range of a per-mount host filesystem metric (`fs_used_bytes` / `fs_size_bytes`) for one
    /// instance + `mount`, `[from_s, to_s]` at `step_s` (oldest first). Default: empty.
    async fn host_disk_range(
        &self,
        _instance: &str,
        _metric: &str,
        _mount: &str,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
    ) -> Vec<MetricPoint> {
        Vec::new()
    }

    /// Range of a host **counter** (`net_rx_bytes_total` and the three beside it, ADR-137) for one
    /// instance, `[from_s, to_s]` at `step_s` (oldest first). Each point is how much the counter
    /// grew during its step — bytes moved in that step, never a per-second rate and never a running
    /// total. Read through [`host_counter_range_query`], never [`host_range_query`]: an average of
    /// a running total is a meaningless number that still draws a smooth line. Default: empty.
    async fn host_counter_range(
        &self,
        _instance: &str,
        _metric: &str,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
    ) -> Vec<MetricPoint> {
        Vec::new()
    }
}

#[async_trait]
impl MetricStore for InMemorySink {
    async fn write(&self, result: &PollResult) {
        self.ingest(result);
    }

    async fn latest(&self, key: &SeriesKey) -> Option<f64> {
        // Inherent (sync) method — disambiguated from this trait method.
        InMemorySink::latest(self, key)
    }

    async fn range(
        &self,
        _key: &SeriesKey,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
    ) -> Vec<MetricPoint> {
        // The skeleton sink keeps only the latest value, so it has no history to serve.
        Vec::new()
    }

    async fn rate_range(
        &self,
        _key: &SeriesKey,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
        _lookback_s: u64,
    ) -> Vec<MetricPoint> {
        // No history ⇒ no rate series.
        Vec::new()
    }

    async fn aggregate_latest(&self, _key: &SeriesKey) -> Option<f64> {
        // No table/entity series ⇒ no aggregate.
        None
    }

    async fn aggregate_range(
        &self,
        _key: &SeriesKey,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
    ) -> Vec<MetricPoint> {
        // No history ⇒ no aggregate series.
        Vec::new()
    }

    async fn top_nodes(&self, _metric: &str, _agg: TopAgg, _limit: usize) -> Vec<(Uuid, f64)> {
        // The skeleton sink holds a single demo series, not a fleet — nothing to rank.
        Vec::new()
    }

    async fn interface_candidates(
        &self,
        _metric: InterfaceTopMetric,
        _floor_bps: f64,
        _nodes: Option<&[Uuid]>,
    ) -> Option<Vec<(Uuid, i32, f64)>> {
        // `Some(empty)`, not `None`: this sink *did* answer, and its answer is that nothing is
        // above the floor. `None` would mean "the store is unreachable", which would make a
        // skeleton deployment freeze every interface check instead of simply never raising one.
        Some(Vec::new())
    }

    async fn top_interfaces(
        &self,
        _metric: InterfaceTopMetric,
        _agg: TopAgg,
        _limit: usize,
    ) -> Vec<(Uuid, i32, f64)> {
        Vec::new()
    }

    async fn fresh_node_ids(&self, metrics: &[&str], _within_secs: u64) -> Vec<Uuid> {
        // Skeleton sink has no timestamps; mirror `latest` (any stored sample counts as fresh) so
        // the API's derived-state fallback is consistent with the real TSDB path.
        InMemorySink::fresh_node_ids(self, metrics)
    }

    async fn interface_delta(
        &self,
        _direction: DeltaDirection,
        _window_secs: u64,
        _limit: usize,
    ) -> Vec<(Uuid, i32, f64)> {
        Vec::new()
    }

    async fn throughput_range(
        &self,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
    ) -> (Vec<MetricPoint>, Vec<MetricPoint>) {
        (Vec::new(), Vec::new())
    }

    async fn interface_throughput_range(
        &self,
        _node: Uuid,
        _ifindex: i32,
        _from_s: i64,
        _to_s: i64,
        _step_s: u64,
    ) -> Vec<MetricPoint> {
        Vec::new()
    }

    // `node_series` / `node_metric_names`: the trait defaults are correct here — the skeleton sink
    // holds a single demo series and cannot enumerate per node.
}

/// A [`MetricStore`] backed by VictoriaMetrics over HTTP.
pub struct VmStore {
    http: reqwest::Client,
    base: String,
    /// How far apart each node's polls are (ADR-144). Every counter read widens its `rate()` window
    /// to hold two polls; until the scheduler publishes, the windows are exactly what callers ask.
    intervals: yagra_common::poll_interval::PollIntervals,
    /// The last fleet-wide freshness answer, for [`FRESH_FLEET_KEPT`].
    fresh_fleet: std::sync::Mutex<Option<FreshFleet>>,
}

/// How long one fleet-wide freshness answer serves every screen that asks the same question. Its
/// callers ask about ten minutes, so a minute-old answer says the same thing; asking costs every
/// liveness series in the fleet (0.2 s for 21,000 nodes, measured on a lab deployment).
const FRESH_FLEET_KEPT: std::time::Duration = std::time::Duration::from_secs(60);

/// A fleet-wide freshness answer and the query it answered.
struct FreshFleet {
    query: String,
    at: std::time::Instant,
    ids: Vec<Uuid>,
}

impl VmStore {
    /// Point at a VictoriaMetrics base URL (e.g. `http://victoriametrics:8428`).
    #[must_use]
    pub fn new(base: impl Into<String>) -> Self {
        // A bounded timeout is load-bearing: `write`/`healthy`/`query_*` all run on the single
        // result-ingest task, so a hung VM socket (no timeout) would stall the entire fleet's
        // ingest indefinitely. Matches the 10s discipline on the notifier client (`WebhookChannel`).
        let http = yagra_base::http::client(
            std::time::Duration::from_secs(10),
            yagra_base::http::Redirects::Follow,
        );
        Self {
            http,
            base: base.into(),
            intervals: yagra_common::poll_interval::PollIntervals::unknown(),
            fresh_fleet: std::sync::Mutex::new(None),
        }
    }

    /// Read poll intervals from `intervals`, the handle the scheduler publishes into (ADR-144).
    #[must_use]
    pub fn with_poll_intervals(
        mut self,
        intervals: yagra_common::poll_interval::PollIntervals,
    ) -> Self {
        self.intervals = intervals;
        self
    }

    /// The `rate()` window for a read about one node: the caller's `floor`, widened to hold two of
    /// that node's polls.
    fn node_window(&self, floor: u64, node: Uuid) -> u64 {
        yagra_common::poll_interval::rate_window_secs(floor, self.intervals.for_node(node))
    }

    /// The `rate()` window for a fleet-wide read: the caller's `floor`, widened to hold two polls of
    /// the slowest node. A faster node's rate is smoothed by it; none is blanked.
    fn fleet_window(&self, floor: u64) -> u64 {
        yagra_common::poll_interval::rate_window_secs(floor, self.intervals.fleet_max())
    }

    /// Send one read and judge the reply — transport, HTTP status, JSON, envelope, in that order.
    /// **Every read this store makes goes through here** (ADR-184), and each way of not answering
    /// is warned about once, naming the read.
    ///
    /// Before this there were thirteen reads and two of them looked at the status. VictoriaMetrics
    /// reports a malformed or over-long query as a 4xx whose JSON body parses fine and carries no
    /// `result`, so the other eleven read a refusal as "nothing matched", with no log line at all.
    /// What "no answer" *means* stays with each caller: a partial candidate set is refused whole, a
    /// freshness batch costs only its own nodes, a chart draws nothing.
    async fn answer(
        what: &'static str,
        request: reqwest::RequestBuilder,
    ) -> Result<serde_json::Value, VmReadError> {
        let outcome = Self::judge(request).await;
        if let Err(e) = &outcome {
            e.warn(what);
        }
        outcome
    }

    /// [`Self::answer`] without the log line.
    async fn judge(request: reqwest::RequestBuilder) -> Result<serde_json::Value, VmReadError> {
        let resp = request.send().await.map_err(VmReadError::Transport)?;
        let status = resp.status();
        if !status.is_success() {
            // VictoriaMetrics says why in the body (`too long query; mustn't exceed …`). Only its
            // head is kept: the rest can repeat the query, which is node ids and nothing secret.
            let reason = resp
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect();
            return Err(VmReadError::Refused { status, reason });
        }
        let json = resp
            .json::<serde_json::Value>()
            .await
            .map_err(VmReadError::NotJson)?;
        // A query-time error can arrive as HTTP 200 with `status: "error"` in the body, so the
        // envelope is checked too.
        if json.get("status").and_then(|v| v.as_str()) != Some("success") {
            return Err(VmReadError::Envelope);
        }
        Ok(json)
    }

    /// An instant query. The only place this store spells the endpoint.
    async fn read_instant(
        &self,
        what: &'static str,
        query: String,
    ) -> Result<serde_json::Value, VmReadError> {
        let url = format!("{}/api/v1/query", self.base);
        Self::answer(what, self.http.get(&url).query(&[("query", query)])).await
    }

    /// A range query; `params` come from [`Self::range_params`]. The only place this store spells
    /// the endpoint.
    async fn read_range(
        &self,
        what: &'static str,
        params: Vec<(&'static str, String)>,
    ) -> Result<serde_json::Value, VmReadError> {
        let url = format!("{}/api/v1/query_range", self.base);
        Self::answer(what, self.http.get(&url).query(&params)).await
    }

    /// A series enumeration. The only place this store spells the endpoint.
    async fn read_series(
        &self,
        what: &'static str,
        params: &[(&str, String)],
    ) -> Result<serde_json::Value, VmReadError> {
        let url = format!("{}/api/v1/series", self.base);
        Self::answer(what, self.http.get(&url).query(params)).await
    }

    /// Post exposition lines, and say whether the server took them. The only place this store
    /// spells the endpoint. A write is judged on its status alone: the import endpoint answers 204
    /// with no body.
    async fn post_import(&self, what: &'static str, body: String) -> bool {
        let url = format!("{}/api/v1/import/prometheus", self.base);
        match self.http.post(&url).body(body).send().await {
            Ok(resp) if resp.status().is_success() => true,
            Ok(resp) => {
                tracing::warn!(write = what, status = %resp.status(), "VictoriaMetrics refused an import");
                false
            }
            Err(e) => {
                tracing::warn!(write = what, error = %e, "VictoriaMetrics import request failed");
                false
            }
        }
    }

    /// Run one interface-candidate query and parse its rows — or `None` for anything that is not a
    /// successful answer. [`MetricStore::interface_candidates`] says why a partial answer must never
    /// stand in for a whole one.
    async fn candidate_batch(&self, query: String) -> Option<Vec<(Uuid, i32, f64)>> {
        // `None`, not an empty vector — see the trait doc. Treating a failure as "nothing is busy"
        // would resolve every interface alert in the fleet.
        let json = self.read_instant("interface-candidate", query).await.ok()?;
        Some(parse_top_interfaces(&json))
    }

    /// One freshness query: the node ids of the series it found, or `None` for no answer.
    ///
    /// The refusal that mattered was a query over the server's length ceiling — a 422 whose body
    /// parses and carries no `result`, so it used to read, with no log line at all, as "no node is
    /// fresh". [`Self::answer`] is what warns about it now.
    async fn fresh_batch(&self, query: String) -> Option<Vec<Uuid>> {
        let json = self.read_instant("freshness", query).await.ok()?;
        // Reuse the node-label parser; only the ids are wanted, not the values.
        Some(
            parse_top_nodes(&json)
                .into_iter()
                .map(|(id, _)| id)
                .collect(),
        )
    }

    /// Run a PromQL `query_range` and parse the first series' points (oldest first). Shared
    /// by the raw `range` and the derived `rate_range`. Empty on any request/parse failure.
    ///
    /// 🚨 **`result[0]` is a promise the caller has to keep: leave one label free and this reads
    /// the wrong series, silently.** Every caller must hand it a query that can only ever produce
    /// one series — the `SeriesKey` selectors pin node and ifindex, and [`host_range_query`]
    /// aggregates the one label its selector cannot pin. Taking `result[0]` is deliberate rather
    /// than an oversight, and merging here instead would be worse: where a query really is
    /// single-series, a second series is a bug, and averaging it away would hide the bug rather
    /// than report it. The one time a label was left free the chart was blank for weeks with
    /// every test green (ADR-082 Inc.2).
    async fn query_range_points(
        &self,
        query: String,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        self.fetch_range_points(Self::range_params(query, from_s, to_s, step_s, None))
            .await
    }

    /// [`Self::query_range_points`], with the newest steps left as measured instead of filled in.
    ///
    /// 🚨 **VictoriaMetrics copies the last computed point into every step inside
    /// `-search.latencyOffset`** (30 s by default) so that a graph does not end in a gap. On a gauge
    /// that draws a flat tail. On a per-step counter increase it **repeats a real increase**, and
    /// anything that adds the points up counts it once more for every repeat. Measured 2026-09-13
    /// on a lab deployment (v1.148.0): the last three 15 s steps of core's received bytes all read
    /// 4,084,483, the points of a two-minute window summed to about 12.5 MB, and one
    /// `increase(...[2m])` over the same window said 4.57 MB. The `latency_offset` query argument
    /// overrides the flag for one query; the newest step then comes back as measured or not at
    /// all, and the next refresh fills it in (ADR-137).
    async fn query_range_points_measured(
        &self,
        query: String,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        self.fetch_range_points(Self::range_params(
            query,
            from_s,
            to_s,
            step_s,
            Some(Self::MEASURED_LATENCY_OFFSET),
        ))
        .await
    }

    /// What [`Self::query_range_points_measured`] passes as `latency_offset`. Not zero: a sample
    /// written in the same second it is read may not be searchable yet.
    const MEASURED_LATENCY_OFFSET: &'static str = "1s";

    /// The `query_range` arguments. Pure, so a test can see whether a read asked for measured steps.
    fn range_params(
        query: String,
        from_s: i64,
        to_s: i64,
        step_s: u64,
        latency_offset: Option<&'static str>,
    ) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("query", query),
            ("start", from_s.to_string()),
            ("end", to_s.to_string()),
            ("step", format!("{step_s}s")),
        ];
        if let Some(offset) = latency_offset {
            params.push(("latency_offset", offset.to_owned()));
        }
        params
    }

    async fn fetch_range_points(&self, params: Vec<(&'static str, String)>) -> Vec<MetricPoint> {
        let Ok(json) = self.read_range("range", params).await else {
            return Vec::new();
        };
        // data.result[0].values is [[<ts_seconds>, "<value>"], …].
        let Some(values) = json
            .get("data")
            .and_then(|d| d.get("result"))
            .and_then(|r| r.get(0))
            .and_then(|s| s.get("values"))
            .and_then(|v| v.as_array())
        else {
            return Vec::new();
        };
        values
            .iter()
            .filter_map(|pair| {
                let arr = pair.as_array()?;
                // VM returns the timestamp as a float second; round rather than truncate so a
                // sub-second fraction doesn't shift the point back by up to a second.
                let t = arr.first()?.as_f64()?.round() as i64;
                let v = arr.get(1)?.as_str()?.parse::<f64>().ok()?;
                Some(MetricPoint { t, v })
            })
            .collect()
    }

    /// Run a node-scoped instant query and demux the result into `ifindex → value`. Backs the
    /// batched node-detail interface list. Empty on any request/parse failure.
    async fn node_interface_values(&self, query: String) -> std::collections::HashMap<i32, f64> {
        self.read_instant("node-interface", query)
            .await
            .map_or_else(
                |_| std::collections::HashMap::new(),
                |json| parse_ifindex_values(&json),
            )
    }
}

/// Why a VictoriaMetrics read came back with no answer. [`VmStore::answer`] warns about each one
/// once; what a caller does with "no answer" is the caller's own decision.
#[derive(Debug)]
enum VmReadError {
    /// The request never completed — a refused connection, a timeout.
    Transport(reqwest::Error),
    /// A non-2xx. `reason` is the head of the body, which is where VictoriaMetrics says why.
    Refused {
        status: reqwest::StatusCode,
        reason: String,
    },
    /// A 2xx whose body was not JSON.
    NotJson(reqwest::Error),
    /// A 2xx JSON body whose `status` was not `"success"`.
    Envelope,
}

impl VmReadError {
    /// One warning per failed read, naming which read it was.
    fn warn(&self, what: &'static str) {
        match self {
            Self::Transport(error) => {
                tracing::warn!(read = what, %error, "VictoriaMetrics read failed");
            }
            Self::Refused { status, reason } => {
                tracing::warn!(read = what, %status, %reason, "VictoriaMetrics refused a read");
            }
            Self::NotJson(error) => {
                tracing::warn!(read = what, %error, "VictoriaMetrics answered a read with something that is not JSON");
            }
            Self::Envelope => {
                tracing::warn!(
                    read = what,
                    "VictoriaMetrics answered a read with a non-success body"
                );
            }
        }
    }
}

/// The value of the first series of an instant query: `data.result[0].value[1]`, which
/// VictoriaMetrics sends as a string. `None` for an empty result.
fn first_instant_value(json: &serde_json::Value) -> Option<f64> {
    json.get("data")?
        .get("result")?
        .get(0)?
        .get("value")?
        .get(1)?
        .as_str()?
        .parse()
        .ok()
}

/// The three fleet-wide reads whose `rate()` window follows the slowest poll interval in the fleet
/// (ADR-144 Inc.2). Timed so a deployment can say whether that widening costs anything before
/// anyone changes how they read — the "about 48× the work" that prompted this was derived from the
/// ratio of range to window, not measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FleetRead {
    InterfaceTop,
    InterfaceDelta,
    FleetThroughput,
}

impl FleetRead {
    /// The `read` label. A closed set of three, so the histogram adds three series and no more.
    const fn label(self) -> &'static str {
        match self {
            Self::InterfaceTop => "interface_top",
            Self::InterfaceDelta => "interface_delta",
            Self::FleetThroughput => "fleet_throughput",
        }
    }
}

const M_VM_READ_SECONDS: &str = "yagra_vm_read_seconds";
const M_VM_FLEET_WINDOW_SECS: &str = "yagra_vm_fleet_window_secs";

/// Record how long one fleet-wide read took and the window it read with.
///
/// Recorded when the read fails too: a read that times out is the slowest read there is, and
/// leaving it out would make the histogram look healthiest exactly when it is not.
fn record_fleet_read(read: FleetRead, window_secs: u64, started: std::time::Instant) {
    metrics::histogram!(M_VM_READ_SECONDS, "read" => read.label())
        .record(started.elapsed().as_secs_f64());
    metrics::gauge!(M_VM_FLEET_WINDOW_SECS).set(window_secs as f64);
}

/// PromQL instant-vector selector for a thin-label series, e.g.
/// `icmp_rtt_ms{node="…"}` (plus `ifindex` for per-interface series).
fn selector(key: &SeriesKey) -> String {
    match key.ifindex {
        Some(idx) => format!(
            "{}{{node=\"{}\",ifindex=\"{}\"}}",
            key.metric, key.node, idx
        ),
        None => format!("{}{{node=\"{}\"}}", key.metric, key.node),
    }
}

/// Escape a PromQL / exposition **label value**: the backslash first, then the quote and the line
/// feed. The host self-series labels (`instance`, `pool`, `mount`) arrive in a poller's heartbeat
/// and nothing upstream checks their characters, so this is what keeps one from ending the line
/// early: an unescaped line feed would let a poller write any series into the import.
fn promql_label_escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Coerce a non-finite reading to `0` — VictoriaMetrics rejects `NaN`/`Inf` in an exposition line.
/// These host gauges are always finite in practice; this is a belt-and-braces guard.
fn finite(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

/// The PromQL a host trend chart reads: `selector`, folded to exactly one point per `step_s`.
///
/// 🚨 **Never range-query the bare selector.** `yagra_host_*` is written every
/// [`crate::tsdb::host_collector::HOST_SAMPLE_SECS`] (15s), and `query_range` returns, for each step boundary, the *last
/// raw sample* in its lookback window — so at any step coarser than the sample interval it draws
/// one sample per step and silently discards the rest. Host CPU is not smooth: a polling cycle pegs
/// the box for a few seconds and it falls back, a sawtooth locked to the poll interval. Sampling
/// that on a grid aliases, and then the drawn *level* is decided by the phase between the two
/// rather than by the load. On 2026-08-21 a poller restart re-phased the sawtooth and the chart
/// stepped from ~41% to ~86% with no change in load whatsoever — measured across that boundary the
/// 30-minute average moved 66.3 → 68.8, and min/max were 11/100 on **both** sides.
///
/// `avg_over_time` over exactly one step is the fix, and the reason it is exactly one step is that
/// the folding window and the drawing interval are then the same number by construction: no sample
/// can be dropped, and no phase can move the line. Callers must floor the step at the sample
/// interval ([`crate::api::system`] does) — a window shorter than the sampling produces empty
/// buckets, i.e. gaps where the old code drew a carried-forward value. (ADR-082.)
///
/// 🚨 **The `avg without (pool)` around it is not cosmetic — without it the chart goes blank.**
/// A poller starts in `YAGRA_POLLER_POOL` and core can move it to another pool afterwards
/// (ADR-107), so its *first* heartbeat is written under the boot-time pool and every later one
/// under the real one: two series for one host, differing only in `pool`. The read selectors
/// pin `instance` (and `mount`) and nothing else — they cannot pin `pool`, because the caller
/// only ever knows the instance — so both come back, and
/// [`VmStore::query_range_points`] takes `result[0]`. Results arrive in label order,
/// so `"default"` sorts ahead of `"test1"` and **the one-point startup remnant wins over the
/// real series, permanently** — a single point draws no line. Measured 2026-09-03 on a two-poller
/// pool: `[0] pool="default"` 1 point, `[1] pool="test1"` 241 points, all four host charts blank
/// while collection was perfectly healthy. Folding the label away merges them, and since both
/// describe the same host at the same instant the merge cannot change a value. (ADR-082 Inc.2.)
fn host_range_query(selector: &str, step_s: u64) -> String {
    format!(
        "avg without (pool) (avg_over_time({selector}[{}s]))",
        step_s.max(1)
    )
}

/// The PromQL a host **counter** chart reads: how much `selector` grew during each step (ADR-137).
///
/// The traffic counters are the only `yagra_host_*` series that are not gauges, and
/// [`host_range_query`] would average a running total into a smooth, meaningless line. Three things
/// here are load-bearing, each for a reason the gauge reader beside it already paid for:
///
/// * **window = step.** Shorter drops the growth between windows; longer counts it in two points,
///   and the cumulative card adds the points up (ADR-082).
/// * **`increase` inside, the fold outside.** Folding `pool` first would stitch a moved poller's two
///   series into one and read the seam between them as a counter reset.
/// * **`sum`, not `avg`.** The one-point remnant a poller leaves under its boot-time `pool` grows by
///   nothing, so a sum returns the real series unchanged where an average would halve it for that
///   step. And the fold itself is not optional: [`VmStore::query_range_points`] reads `result[0]`,
///   so an unfolded `pool` empties the chart exactly as it did for the gauges (ADR-082 Inc.2).
fn host_counter_range_query(selector: &str, step_s: u64) -> String {
    format!(
        "sum without (pool) (increase({selector}[{}s]))",
        step_s.max(1)
    )
}

/// Build the Prometheus exposition body for one host self-sample: the scalar gauges (cpu/load/mem/
/// swap), the four traffic counters (ADR-137), and a `fs_used_bytes`/`fs_size_bytes` pair per
/// watched filesystem, all tagged `instance`/`role`(/`pool`)(/`mount`) with a trailing millisecond
/// timestamp.
///
/// ⚠️ **The read side does not match on all four, and that asymmetry is load-bearing.**
/// `host_metric_range`/`host_disk_range` pin `instance` (and `mount`) because those are all the
/// caller knows; `role` cannot vary for a given instance; and `pool` *does* vary for one host —
/// core can move a poller after it has booted — so [`host_range_query`] folds it away rather than
/// matching it. This doc used to claim the two sets were identical. They never were, and the one
/// unaccounted label emptied every host chart for a moved poller (ADR-082 Inc.2).
///
/// ⚠️ **The counters are written only when the sample carries one.** A poller too old to count sends
/// none of the four fields and serde fills in zeros; writing those would draw a flat "no traffic"
/// line for a host nobody measured. Leaving them out leaves its network cards empty, which is the
/// true statement. A process that counts does not report four zeros past its first beat — the
/// heartbeat it rides on is itself bus traffic.
fn host_prometheus_lines(
    instance: &str,
    role: &str,
    pool: Option<&str>,
    s: &HostSample,
    at_unix_ms: i64,
) -> String {
    let base = match pool {
        Some(p) => format!(
            "instance=\"{}\",role=\"{}\",pool=\"{}\"",
            promql_label_escape(instance),
            promql_label_escape(role),
            promql_label_escape(p),
        ),
        None => format!(
            "instance=\"{}\",role=\"{}\"",
            promql_label_escape(instance),
            promql_label_escape(role),
        ),
    };
    let mut body = String::new();
    for (metric, value) in [
        ("cpu_pct", finite(s.cpu_pct)),
        ("load1", finite(s.load1)),
        ("load5", finite(s.load5)),
        ("load15", finite(s.load15)),
    ] {
        body.push_str(&format!(
            "yagra_host_{metric}{{{base}}} {value} {at_unix_ms}\n"
        ));
    }
    for (metric, value) in [
        ("mem_used_bytes", s.mem_used_bytes),
        ("mem_total_bytes", s.mem_total_bytes),
        ("swap_used_bytes", s.swap_used_bytes),
        ("swap_total_bytes", s.swap_total_bytes),
    ] {
        body.push_str(&format!(
            "yagra_host_{metric}{{{base}}} {value} {at_unix_ms}\n"
        ));
    }
    // Counters, not gauges: read through `host_counter_range_query`, never `host_range_query`.
    // Skipped when all four are zero — see the ⚠️ above.
    if s.net_rx_bytes | s.net_tx_bytes | s.bus_rx_bytes | s.bus_tx_bytes != 0 {
        for (metric, value) in [
            ("net_rx_bytes_total", s.net_rx_bytes),
            ("net_tx_bytes_total", s.net_tx_bytes),
            ("bus_rx_bytes_total", s.bus_rx_bytes),
            ("bus_tx_bytes_total", s.bus_tx_bytes),
        ] {
            body.push_str(&format!(
                "yagra_host_{metric}{{{base}}} {value} {at_unix_ms}\n"
            ));
        }
    }
    for d in &s.disks {
        let mount = promql_label_escape(&d.mount);
        body.push_str(&format!(
            "yagra_host_fs_used_bytes{{{base},mount=\"{mount}\"}} {} {at_unix_ms}\n",
            d.used_bytes,
        ));
        body.push_str(&format!(
            "yagra_host_fs_size_bytes{{{base},mount=\"{mount}\"}} {} {at_unix_ms}\n",
            d.size_bytes,
        ));
    }
    body
}

/// PromQL `rate()` query over the selector for a trailing window, e.g.
/// `rate(if_hc_in_octets{node="…",ifindex="3"}[300s])`. Used for both the instant `rate`
/// and the `rate_range` series (the range form samples this expression across the window).
fn rate_query(key: &SeriesKey, lookback_s: u64) -> String {
    format!("rate({}[{}s])", selector(key), lookback_s.max(1))
}

/// How far back an *instant* read (`latest`/`rate`) looks for the most recent value. SNMP
/// polls are jittered and some devices answer slowly, so a bare instant query at `now` often
/// falls outside VictoriaMetrics' default staleness window and returns nothing — blanking the
/// UI even though recent data exists. Wrapping in `last_over_time` over this window returns
/// the most recent value within it (the `stale` flag still dims genuinely-old rows).
pub(crate) const INSTANT_LOOKBACK_SECS: u64 = 1800;

/// Instant query for the latest value within [`INSTANT_LOOKBACK_SECS`], robust to poll gaps:
/// `last_over_time(icmp_rtt_ms{node="…"}[1800s])`.
fn latest_query(key: &SeriesKey) -> String {
    format!(
        "last_over_time({}[{}s])",
        selector(key),
        INSTANT_LOOKBACK_SECS
    )
}

/// Node-scoped selector that ignores any `ifindex` dimension — `metric{node="…"}` regardless
/// of the key's ifindex. Used by the aggregate reads so a table gauge (one series per
/// entity/core) collapses to a single node-level value via `max()`.
fn node_scope_selector(key: &SeriesKey) -> String {
    format!("{}{{node=\"{}\"}}", key.metric, key.node)
}

/// Instant node-level MAX across entity series within the lookback:
/// `max(last_over_time(metric{node="…"}[1800s]))`. Inner `last_over_time` keeps the
/// poll-jitter robustness of [`latest_query`]; outer `max` collapses the entities.
fn aggregate_latest_query(key: &SeriesKey) -> String {
    format!(
        "max(last_over_time({}[{}s]))",
        node_scope_selector(key),
        INSTANT_LOOKBACK_SECS
    )
}

/// Range node-level MAX across entity series at each step: `max(metric{node="…"})`, sampled
/// by `query_range` (consistent with the bare-expression `range`/`rate_range` path).
fn aggregate_range_query(key: &SeriesKey) -> String {
    format!("max({})", node_scope_selector(key))
}

/// Trailing window for the `Max1h` Top-N aggregate.
const MAX_WINDOW_SECS: u64 = 3600;

/// Fleet Top-N PromQL: rank nodes by their value for `metric`. `max by (node)` collapses any
/// per-entity/per-interface series to one value per node (and drops every label but `node`, so
/// the result is keyed cleanly by node id); `topk` keeps the highest `limit`. `Now` reads the
/// most recent value within the instant lookback (jitter-robust); `Max1h` takes the hourly peak.
/// `metric` is a caller-validated identifier (`is_valid_metric_name` at the API edge), so it is
/// safe to interpolate into the selector.
fn topk_query(metric: &str, agg: TopAgg, limit: usize) -> String {
    debug_assert!(yagra_common::metric::is_valid_metric_name(metric));
    let n = limit.clamp(1, 100);
    match agg {
        TopAgg::Now => {
            format!("topk({n}, max by (node) (last_over_time({metric}[{INSTANT_LOOKBACK_SECS}s])))")
        }
        TopAgg::Max1h => {
            format!("topk({n}, max by (node) (max_over_time({metric}[{MAX_WINDOW_SECS}s])))")
        }
    }
}

/// Step of the subquery a counter Top-N and the candidate query take their instant value from.
///
/// The `rate()` window used to double as this step — both were 300. Since ADR-144 the window follows
/// the poll interval ([`yagra_common::poll_interval::rate_window_secs`]) and the step stays where it was,
/// so widening a window never thins how often the subquery samples.
const RATE_SUBQUERY_STEP_SECS: u64 = 300;

/// Which way a port's traffic flows, for the reads that answer "how many bits per second".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortDirection {
    /// Received by the port (`if_hc_in_octets`, `meraki_port_in_bps`).
    In,
    /// Sent by the port (`if_hc_out_octets`, `meraki_port_out_bps`).
    Out,
}

impl PortDirection {
    /// The SNMP octet counter this direction is read from.
    const fn counter(self) -> &'static str {
        match self {
            Self::In => "if_hc_in_octets",
            Self::Out => "if_hc_out_octets",
        }
    }

    /// The Meraki switch port gauge this direction is read from (ADR-167).
    const fn gauge(self) -> &'static str {
        match self {
            Self::In => yagra_common::METRIC_MERAKI_PORT_IN_BPS,
            Self::Out => yagra_common::METRIC_MERAKI_PORT_OUT_BPS,
        }
    }
}

/// How far back a port's Meraki traffic gauge is looked for (ADR-167 decision 7). A switch-port collect
/// runs every 300–600 s, so this holds the last reading across one missed collect — a line broken
/// by one slow Dashboard answer would read as an outage. Widened to the counter window when that is
/// longer, so both halves of an expression look back at least as far.
const PORT_GAUGE_WINDOW_SECS: u64 = 1800;

/// **The one place a port's bits per second is spelled** (ADR-167 decision 7): the SNMP octet counter's
/// rate for a port that has one, and a Meraki switch port's stored rate for one that does not.
///
/// `((rate(if_hc_in_octets{sel}[{w}s]) * 8) or (last_over_time(meraki_port_in_bps{sel}[{g}s]) * 1))`
///
/// * `or` keeps every series of the left side and adds a right-side series only where no left one
///   has its labels, so on a deployment with no Meraki switch the answer is the counter rate,
///   exactly as before, and a port with both (none exists) is read from its counter.
/// * `* 1` is not decoration: it drops the gauge's metric name, as `rate()` drops the counter's, so
///   both halves carry the same `node` + `ifindex` labels — for `or` to line them up and for the
///   caller's `+` to add a port's two directions together.
/// * The gauge is already bits/s (Meraki reports a five-minute average, never a counter, ADR-012's
///   exception); only the counter is scaled.
/// * `offset` (seconds, `0` for none) moves both halves back together, for the delta read.
fn port_bps_expr(dir: PortDirection, sel: &str, w: u64, offset: u64) -> String {
    let w = w.max(1);
    let g = PORT_GAUGE_WINDOW_SECS.max(w);
    let off = if offset == 0 {
        String::new()
    } else {
        format!(" offset {offset}s")
    };
    format!(
        "((rate({}{sel}[{w}s]{off}) * 8) or (last_over_time({}{sel}[{g}s]{off}) * 1))",
        dir.counter(),
        dir.gauge()
    )
}

/// A port's total (in + out) bits per second through [`port_bps_expr`].
fn port_throughput_expr(sel: &str, w: u64, offset: u64) -> String {
    format!(
        "({} + {})",
        port_bps_expr(PortDirection::In, sel, w, offset),
        port_bps_expr(PortDirection::Out, sel, w, offset)
    )
}

/// The fixed rate expression for an interface Top-N dimension over the thin counters, through a
/// `w`-second window. `in`+`out` rates share `(node,ifindex)` labels, so vector addition aligns per
/// interface. The traffic dimensions read [`port_bps_expr`], so a Meraki switch port ranks beside an
/// SNMP one (ADR-167).
fn interface_expr(metric: InterfaceTopMetric, w: u64) -> String {
    interface_expr_scoped(metric, "", w)
}

/// [`interface_expr`] with a label selector spliced into every series name.
///
/// `sel` is either empty (the whole fleet) or a brace-wrapped matcher such as `{node=~"a|b|c"}`.
/// It goes on the **series**, not around the finished expression: a selector applied outside
/// `rate()` would filter the result *after* VictoriaMetrics had evaluated every series, which is
/// precisely the cost this exists to avoid.
fn interface_expr_scoped(metric: InterfaceTopMetric, sel: &str, w: u64) -> String {
    let w = w.max(1);
    match metric {
        InterfaceTopMetric::Throughput => port_throughput_expr(sel, w, 0),
        InterfaceTopMetric::InBps => port_bps_expr(PortDirection::In, sel, w, 0),
        InterfaceTopMetric::OutBps => port_bps_expr(PortDirection::Out, sel, w, 0),
        InterfaceTopMetric::Errors => {
            format!("(rate(if_in_errors{sel}[{w}s]) + rate(if_out_errors{sel}[{w}s]))")
        }
        InterfaceTopMetric::Discards => {
            format!("(rate(if_in_discards{sel}[{w}s]) + rate(if_out_discards{sel}[{w}s]))")
        }
    }
}

/// Fleet interface Top-N PromQL: rank `(node,ifindex)` by the rate expression. `Now` takes the
/// most recent value within the instant lookback (jitter-robust, like `instant_rate_query`);
/// `Max1h` the trailing-hour peak. The result carries only `node`+`ifindex` labels.
///
/// `w` is the `rate()` window. The subquery's range never drops below `w` (ADR-144): a range
/// shorter than the window it samples would read a rate its own window cannot hold.
fn topk_interface_query(metric: InterfaceTopMetric, agg: TopAgg, limit: usize, w: u64) -> String {
    let n = limit.clamp(1, 100);
    let expr = interface_expr(metric, w);
    let step = RATE_SUBQUERY_STEP_SECS;
    let instant = match agg {
        TopAgg::Now => {
            let range = INSTANT_LOOKBACK_SECS.max(w);
            format!("last_over_time(({expr})[{range}s:{step}s])")
        }
        TopAgg::Max1h => {
            let range = MAX_WINDOW_SECS.max(w);
            format!("max_over_time(({expr})[{range}s:{step}s])")
        }
    };
    format!("topk({n}, max by (node,ifindex) ({instant}))")
}

/// Fleet PromQL for **interface throughput candidates**: every `(node,ifindex)` whose current
/// rate is at or above `floor_bps` (ADR-076).
///
/// Unlike [`topk_interface_query`] there is no `topk`, because a threshold evaluator cannot use a
/// ranking: the tenth-busiest port may be the one over its own bound while the busiest is a 100G
/// link at 3%. The floor is what bounds the answer instead, and it is only sound because it is an
/// **absolute** rate below which no configured percentage of any covered port's speed can be
/// reached — the caller computes it from the slowest covered link, so a value under it cannot
/// breach any rule.
///
/// 🚨 **The floor does not bound the work, and this doc used to say it did.** Measured 2026-08-20
/// against a 400k-port store: `seriesFetched` is *identical* at every floor. Raising the floor
/// until the answer was empty still cost 8.3 s, against 11.6 s for floor zero — the floor removes
/// rows from the answer, never series from the scan. It is a **correctness** device (it admits no
/// false negatives) and nothing else.
///
/// ⚠️ This paragraph previously read "what actually bounds a normal deployment is that the caller
/// builds the selector from the rules in force". **That was never implemented** — the function
/// took no node set, so a rule on a single port queried the whole fleet. It is implemented now
/// (increment 6c) via `sel`. The lesson worth keeping: a doc describing an intended design reads
/// exactly like a doc describing a shipped one.
fn interface_candidates_query(
    metric: InterfaceTopMetric,
    floor_bps: f64,
    sel: &str,
    w: u64,
) -> String {
    let expr = interface_expr_scoped(metric, sel, w);
    let range = INSTANT_LOOKBACK_SECS.max(w);
    let step = RATE_SUBQUERY_STEP_SECS;
    // `last_over_time` over a subquery, exactly as `TopAgg::Now` does: an SNMP poll is jittered, so
    // an instant read of `rate()` lands between samples often enough to matter.
    let instant = format!("last_over_time(({expr})[{range}s:{step}s])");
    // `max by` collapses any duplicate series for one port before the comparison, so a port cannot
    // appear twice in the candidate set and be observed twice in one tick.
    format!("max by (node,ifindex) ({instant}) >= {floor_bps}")
}

/// Where one bulk import POST spends its time, split into the two halves that scale
/// differently: **build** is CPU in this process (one exposition line per sample), **post** is
/// waiting for VictoriaMetrics. A writer task can only use one core, so the `_sum` series over a
/// window is that task's **occupancy**, and the build:post ratio says whether a second task would
/// help or whether the work itself is too expensive (ADR-110 Increment 2). Queue depth answers
/// neither: a writer starved of CPU and a writer saturated by work pin the queue identically.
const M_VM_IMPORT_SECONDS: &str = "yagra_vm_import_seconds";

/// VictoriaMetrics' own query-length ceiling, which it names in its refusal.
///
/// **Measured, not remembered** (2026-08-20, v1.148.0, default flags): 200 UUIDs plus separators
/// is a 7,499-byte query and answers; 400 is 14,899 and answers; 500 is 18,599 and is refused with
/// `422 too long query; mustn't exceed -search.maxQueryLen=16384`.
const VM_MAX_QUERY_LEN: usize = 16_384;

/// Bytes one node id costs inside a `node=~"…"` alternation: a hyphenated UUID is 36, and the `|`
/// that joins it to the next is the 37th.
const NODE_ID_SELECTOR_BYTES: usize = 37;

/// `nodes` in runs short enough that each one, spelled by [`node_alternation`], fits `max_bytes`.
///
/// Every query that names nodes one by one goes through here, because each of them met the same
/// ceiling on its own: the interface candidates, the stale-data sweep, and — the one that shipped
/// without any split — the node list's freshness probe, which painted a whole page `unknown` once
/// a page held more than about 430 nodes the alert engine had not observed yet.
fn node_id_chunks(nodes: &[Uuid], max_bytes: usize) -> std::slice::Chunks<'_, Uuid> {
    nodes.chunks((max_bytes / NODE_ID_SELECTOR_BYTES).max(1))
}

/// The value of a `node=~"…"` matcher naming exactly `nodes`, as `a|b|c`.
///
/// Node label values are UUIDs (`[0-9a-f-]`, regex-safe) and VictoriaMetrics anchors `=~` fully, so
/// the alternation matches exactly this set and nothing that merely contains one of them.
fn node_alternation(nodes: &[Uuid]) -> String {
    nodes
        .iter()
        .map(Uuid::to_string)
        .collect::<Vec<_>>()
        .join("|")
}

/// How many times one [`interface_expr_scoped`] expression writes the selector.
///
/// 🚨 Not cosmetic: every series an expression names carries the selector, so a budget computed
/// per selector buys a fraction of what it looks like. The first version of this was one constant
/// that got it wrong and produced a 16,495-byte query — one the server refuses, which the caller
/// reads as "no answer" and turns into a skipped tick. Since ADR-167 each traffic direction names a
/// counter **and** a Meraki gauge, so the total writes it four times and the rest twice.
/// Exhaustive, and `no_expression_repeats_the_selector_more_than_the_budget_assumes` holds each
/// answer to the expression it describes.
const fn selector_repeats(metric: InterfaceTopMetric) -> usize {
    match metric {
        InterfaceTopMetric::Throughput => 4,
        InterfaceTopMetric::InBps
        | InterfaceTopMetric::OutBps
        | InterfaceTopMetric::Errors
        | InterfaceTopMetric::Discards => 2,
    }
}

/// Bytes of node selector one candidate query for `metric` may carry.
///
/// The server's ceiling, halved (the rest of the expression costs a few hundred bytes, and a
/// deployment may have tuned the flag *down*), then divided by how many times the expression
/// repeats it.
///
/// ⚠️ The budget is in **bytes, not nodes**, because `-search.maxQueryLen` is a byte limit an
/// operator can change; counting nodes would silently mean something different if the id spelling
/// ever changed.
const fn candidate_max_selector_bytes(metric: InterfaceTopMetric) -> usize {
    VM_MAX_QUERY_LEN / 2 / selector_repeats(metric)
}

/// The most queries one `interface_candidates` call may issue before giving up on narrowing.
///
/// ⚠️ **This one is not measured.** It is a judgement about how much of a 60-second tick may be
/// spent on one dimension. With the in/out budget it buys roughly 2,700 nodes, past which the
/// covered set is a large fraction of most fleets anyway and one fleet-wide query is the simpler
/// bargain. Revisit it with a number rather than a feeling.
const CANDIDATE_MAX_BATCHES: usize = 25;

/// Split `nodes` into label selectors small enough for VictoriaMetrics to accept in a candidate
/// query for `metric`.
///
/// `None` = the set needs more than [`CANDIDATE_MAX_BATCHES`] queries, so the caller should fall
/// back to one fleet-wide query rather than issuing an unbounded number of them.
fn candidate_selectors(nodes: &[Uuid], metric: InterfaceTopMetric) -> Option<Vec<String>> {
    let chunks = node_id_chunks(nodes, candidate_max_selector_bytes(metric));
    if chunks.len() > CANDIDATE_MAX_BATCHES {
        return None;
    }
    Some(
        chunks
            .map(|chunk| format!("{{node=~\"{}\"}}", node_alternation(chunk)))
            .collect(),
    )
}

/// Bytes of node selector one freshness query may carry: the server's ceiling halved, for the two
/// reasons [`candidate_max_selector_bytes`] gives. The expression writes the selector once.
const FRESH_MAX_SELECTOR_BYTES: usize = VM_MAX_QUERY_LEN / 2;

/// The freshness queries that together ask about every node in `scope`, each short enough for
/// VictoriaMetrics to accept.
///
/// 🚨 **One query per call is the defect this replaced.** `display_states` hands over every node of
/// a page the alert engine has no opinion about, and a page is up to 500. Past about 430 the single
/// query crossed `-search.maxQueryLen`; VictoriaMetrics answered 422, the probe read that as "no
/// node is fresh", and the whole page read `unknown` while each node's own page said `ok`. That is
/// every page after a core restart on a large fleet, and every page of a paused Meraki organization.
///
/// No cap on the number of queries, unlike [`candidate_selectors`]: a page costs at most three, and
/// the stale-data sweep — the one caller that can ask about thousands — already sent one query per
/// 200 nodes before the split moved in here, so the count is what it always was.
fn fresh_scoped_queries(metrics: &[&str], within_secs: u64, scope: &[Uuid]) -> Vec<String> {
    let names = name_selector(metrics);
    let w = within_secs.max(1);
    node_id_chunks(scope, FRESH_MAX_SELECTOR_BYTES)
        .map(|chunk| {
            format!(
                "last_over_time({{{names},node=~\"{}\"}}[{w}s])",
                node_alternation(chunk)
            )
        })
        .collect()
}

/// How far back [`MetricStore::rows_at_offset`] looks for a row's last sample before the instant
/// it asks about: an hour, so a node polled every 30 minutes still answers and one silent for a day
/// does not.
const ROWS_AT_OFFSET_LOOKBACK_SECS: u64 = 3_600;

/// The queries that together read `metric` on every node of `nodes` at `offset_secs` ago, each
/// short enough for VictoriaMetrics to accept.
fn rows_at_offset_queries(metric: &str, nodes: &[Uuid], offset_secs: u64) -> Vec<String> {
    let offset = if offset_secs == 0 {
        String::new()
    } else {
        format!(" offset {offset_secs}s")
    };
    node_id_chunks(nodes, FRESH_MAX_SELECTOR_BYTES)
        .map(|chunk| {
            format!(
                "last_over_time({metric}{{node=~\"{}\"}}[{ROWS_AT_OFFSET_LOOKBACK_SECS}s]{offset})",
                node_alternation(chunk)
            )
        })
        .collect()
}

/// Fleet interface rate-delta PromQL: per `(node,ifindex)`, total throughput now minus the rate
/// `window_secs` ago, in bits/sec ([`port_throughput_expr`], so a Meraki switch port moves too).
/// `Up` keeps the biggest increases (`topk`), `Down` the biggest decreases (`bottomk`). Both sides
/// share `(node,ifindex)` labels so the subtraction aligns per interface.
fn interface_delta_query(direction: DeltaDirection, window_secs: u64, limit: usize) -> String {
    let n = limit.clamp(1, 100);
    let w = window_secs.max(1);
    let delta = format!(
        "({} - {})",
        port_throughput_expr("", w, 0),
        port_throughput_expr("", w, w)
    );
    match direction {
        DeltaDirection::Up => format!("topk({n}, {delta})"),
        DeltaDirection::Down => format!("bottomk({n}, {delta})"),
    }
}

/// One node's traffic in one direction for every interface at once, through a `w`-second window,
/// in **bytes**/sec — the unit its callers were written for, which scale it ×8 themselves:
/// `(rate(if_hc_in_octets{node="…"}[300s]) or (last_over_time(meraki_port_in_bps{node="…"}[1800s]) / 8))`.
/// A Meraki switch port's gauge is bits/s, hence its `/ 8` (ADR-167). `node` is a UUID, so it is
/// safe in the selector.
fn node_interface_rate_query(dir: PortDirection, node: Uuid, w: u64) -> String {
    let w = w.max(1);
    let g = PORT_GAUGE_WINDOW_SECS.max(w);
    format!(
        "(rate({}{{node=\"{node}\"}}[{w}s]) or (last_over_time({}{{node=\"{node}\"}}[{g}s]) / 8))",
        dir.counter(),
        dir.gauge()
    )
}

/// The fleet's summed traffic in one direction in bits/sec, through a `w`-second window.
///
/// `(sum(A) + sum(B)) or sum(A) or sum(B)`, where `A` is the SNMP counters' rate in bits and `B`
/// the Meraki switch ports' gauge — the same two halves as [`port_bps_expr`], summed apart.
///
/// * **Each `sum` is taken straight over a rollup**, the one shape VictoriaMetrics aggregates
///   incrementally: it adds each series in as it reads it instead of first building every
///   interface's series. ADR-167 shipped `sum(A or B)`, which gives the same numbers but puts a
///   binary operator under the `sum`, so every port's series was materialised on every call
///   (ADR-167 decision 7 follow-up — reasoned from how VictoriaMetrics evaluates, not measured).
/// * **The `or`s are what make it safe when a half is empty.** The sum of an empty vector is empty,
///   not zero, so on a deployment with no Meraki switch `sum(A) + sum(B)` alone would be empty
///   everywhere. With neither half the answer stays empty rather than 0, so a stretch with no data
///   is drawn as a gap. VictoriaMetrics' `or` fills the left side's gaps from the right one point
///   by point, and a `sum` carries no labels, so all three terms line up.
fn fleet_throughput_query(dir: PortDirection, w: u64) -> String {
    let w = w.max(1);
    let g = PORT_GAUGE_WINDOW_SECS.max(w);
    let counters = format!("(sum(rate({}[{w}s])) * 8)", dir.counter());
    let gauges = format!("sum(last_over_time({}[{g}s]))", dir.gauge());
    format!("(({counters} + {gauges}) or {counters} or {gauges})")
}

/// One interface's traffic in one direction in bits/sec, through a `w`-second window — a port's
/// chart (ADR-167). `node` is a UUID and `ifindex` an integer, so both are safe in the selector.
fn interface_bps_query(dir: PortDirection, node: Uuid, ifindex: i32, w: u64) -> String {
    port_bps_expr(
        dir,
        &format!("{{node=\"{node}\",ifindex=\"{ifindex}\"}}"),
        w,
        0,
    )
}

/// One interface's total throughput (in + out) in bits/sec, through a `w`-second window — the
/// per-link utilization heatmap. A Meraki switch port reads its gauges ([`port_throughput_expr`]).
fn interface_throughput_query(node: Uuid, ifindex: i32, w: u64) -> String {
    port_throughput_expr(
        &format!("{{node=\"{node}\",ifindex=\"{ifindex}\"}}"),
        w.max(1),
        0,
    )
}

/// Parse a VM instant-query response into `(node_id, ifindex, value)` triples (node + ifindex
/// labels). Skips series with an unparseable node/ifindex/value. Sorted highest-first.
fn parse_top_interfaces(json: &serde_json::Value) -> Vec<(Uuid, i32, f64)> {
    let Some(results) = json
        .get("data")
        .and_then(|d| d.get("result"))
        .and_then(|r| r.as_array())
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(results.len());
    for series in results {
        let m = series.get("metric");
        let node = m
            .and_then(|m| m.get("node"))
            .and_then(|n| n.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let ifindex = m
            .and_then(|m| m.get("ifindex"))
            .and_then(|i| i.as_str())
            .and_then(|s| s.parse::<i32>().ok());
        let value = series
            .get("value")
            .and_then(|v| v.get(1))
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok());
        if let (Some(node), Some(ifindex), Some(value)) = (node, ifindex, value) {
            out.push((node, ifindex, value));
        }
    }
    out.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// Parse a node-scoped instant-query response into `ifindex → value`. Each `data.result[]` series
/// contributes its `metric.ifindex` label and `value[1]`; series without a parseable ifindex/value
/// are skipped. For the batched node-detail interface list (one query per metric, all ifindexes).
fn parse_ifindex_values(json: &serde_json::Value) -> std::collections::HashMap<i32, f64> {
    let mut out = std::collections::HashMap::new();
    let Some(results) = json
        .get("data")
        .and_then(|d| d.get("result"))
        .and_then(|r| r.as_array())
    else {
        return out;
    };
    for series in results {
        let ifindex = series
            .get("metric")
            .and_then(|m| m.get("ifindex"))
            .and_then(|i| i.as_str())
            .and_then(|s| s.parse::<i32>().ok());
        let value = series
            .get("value")
            .and_then(|v| v.get(1))
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok());
        if let (Some(ifindex), Some(value)) = (ifindex, value) {
            out.insert(ifindex, value);
        }
    }
    out
}

/// Instant query for every series of `metric`, optionally narrowed to `nodes`.
///
/// `last_over_time` rather than a bare selector for the same reason [`latest_query`] uses it: a
/// gauge polled every few minutes is stale by VictoriaMetrics' default instant-query lookback long
/// before it is stale to an operator.
///
/// An empty `nodes` slice is treated as "no filter" rather than "no nodes" — the caller decides
/// not to query at all, and a `node=~""` matcher would silently return everything anyway.
fn series_rows_query(metric: &str, nodes: Option<&[Uuid]>, within_secs: u64) -> String {
    let w = within_secs.max(1);
    match nodes.filter(|n| !n.is_empty()) {
        Some(ids) => {
            let alt = ids
                .iter()
                .map(Uuid::to_string)
                .collect::<Vec<_>>()
                .join("|");
            format!("last_over_time({metric}{{node=~\"{alt}\"}}[{w}s])")
        }
        None => format!("last_over_time({metric}[{w}s])"),
    }
}

/// The selector for [`MetricStore::series_rows_at`]: `node` and `ifindex` each narrowed to the
/// values the pairs name, deduplicated and sorted so one request reads the same every time.
/// `None` for no pairs — the caller must not ask, because both matchers empty would match
/// everything.
fn series_rows_at_query(metric: &str, rows: &[(Uuid, i64)], within_secs: u64) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let w = within_secs.max(1);
    let nodes: std::collections::BTreeSet<Uuid> = rows.iter().map(|(n, _)| *n).collect();
    let idx: std::collections::BTreeSet<i64> = rows.iter().map(|(_, i)| *i).collect();
    let join = |it: Vec<String>| it.join("|");
    let nodes = join(nodes.iter().map(Uuid::to_string).collect());
    let idx = join(idx.iter().map(i64::to_string).collect());
    Some(format!(
        "last_over_time({metric}{{node=~\"{nodes}\",ifindex=~\"{idx}\"}}[{w}s])"
    ))
}

/// [`parse_node_row_values`] keeping only the pairs in `rows`: the two matchers of
/// [`series_rows_at_query`] are independent, so the store also answers for crossings nobody asked
/// about (node A's row 7 because node B's row 7 was asked).
fn parse_requested_rows(
    json: &serde_json::Value,
    rows: &[(Uuid, i64)],
) -> std::collections::HashMap<(Uuid, i64), f64> {
    let asked: std::collections::HashSet<(Uuid, i64)> = rows.iter().copied().collect();
    let mut got = parse_node_row_values(json);
    got.retain(|k, _| asked.contains(k));
    got
}

/// Demux an instant-query result into `(node, row) → value`.
///
/// A series with **no** `ifindex` label lands on row `0`, which is what makes a scalar and a one-row
/// table indistinguishable to [`MetricStore::series_rows`]'s callers. A series with no parseable
/// `node` label is skipped: it cannot be attributed, and guessing would file one device's memory
/// under another's.
///
/// 🚨 The key is `i64` because a table walk's row key is whatever the last OID sub-identifier was,
/// and the live Huawei USG answers `huawei_mem_total` with `ifindex="3237192130"` — an
/// entPhysicalIndex, larger than `i32::MAX`. An `i32` parse of that fails, and an unparseable
/// label **must skip the series rather than fall back to row 0**: two boards would then collide on
/// one key and the join would silently pair one board's total with another's free.
fn parse_node_row_values(json: &serde_json::Value) -> std::collections::HashMap<(Uuid, i64), f64> {
    let mut out = std::collections::HashMap::new();
    let Some(results) = json
        .get("data")
        .and_then(|d| d.get("result"))
        .and_then(|r| r.as_array())
    else {
        return out;
    };
    for series in results {
        let labels = series.get("metric");
        let Some(node) = labels
            .and_then(|m| m.get("node"))
            .and_then(|n| n.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let row = match labels
            .and_then(|m| m.get("ifindex"))
            .and_then(|i| i.as_str())
        {
            // Present and readable: the row it belongs to.
            Some(raw) => match raw.parse::<i64>() {
                Ok(v) => v,
                // Present and unreadable. Skipping loses one series; folding it onto 0 would let
                // two rows share a key, which loses the *pairing* and says nothing about it.
                Err(_) => continue,
            },
            // Absent: a node-scalar, which is the one-row case.
            None => 0,
        };
        let Some(value) = series
            .get("value")
            .and_then(|v| v.get(1))
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
        else {
            continue;
        };
        out.insert((node, row), value);
    }
    out
}

/// The `__name__=~"a|b|c"` matcher selecting every one of `metrics` in a single query.
///
/// The freshness probes ask about all four node kinds' liveness series at once (ADR-059), and one
/// selector keeps that one round-trip rather than four. Caller guarantees a non-empty list — an
/// empty alternation would match every series in the store, which is the opposite of "nothing".
///
/// Each name is escaped, for the pattern and then for the quoted string around it. The liveness
/// names are `const`s, but the stale-alert sweep asks about whatever metric an open alert is on,
/// and a configuration bundle can carry a name no REST edge has checked. A valid metric name has
/// nothing to escape, so it comes out as it went in.
fn name_selector(metrics: &[&str]) -> String {
    let names: Vec<String> = metrics
        .iter()
        .map(|m| promql_label_escape(&regex::escape(m)))
        .collect();
    format!("__name__=~\"{}\"", names.join("|"))
}

/// Collapse repeated ids, preserving nothing about order (callers hold sets).
///
/// A node with several liveness series returns one result row per series, and a caller dividing by
/// the inventory size would otherwise report more than 100% coverage.
fn dedup_ids(ids: impl Iterator<Item = Uuid>) -> Vec<Uuid> {
    let mut seen = std::collections::HashSet::new();
    ids.filter(|id| seen.insert(*id)).collect()
}

/// Parse a VictoriaMetrics instant-query response into `(node_id, value)` pairs: each
/// `data.result[]` series contributes its `metric.node` label (parsed as a UUID) and
/// `value[1]` (the string-encoded sample). Series without a parseable node label or value are
/// skipped. Split out for unit-testing the parse without a live TSDB.
fn parse_top_nodes(json: &serde_json::Value) -> Vec<(Uuid, f64)> {
    let Some(results) = json
        .get("data")
        .and_then(|d| d.get("result"))
        .and_then(|r| r.as_array())
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(results.len());
    for series in results {
        let node = series
            .get("metric")
            .and_then(|m| m.get("node"))
            .and_then(|n| n.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let value = series
            .get("value")
            .and_then(|v| v.get(1))
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok());
        if let (Some(node), Some(value)) = (node, value) {
            out.push((node, value));
        }
    }
    // VM returns topk highest-first, but sort defensively so callers can rely on the order.
    out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    out
}

#[async_trait]
impl MetricStore for VmStore {
    async fn healthy(&self) -> bool {
        // VictoriaMetrics exposes a liveness endpoint that returns 200 when serving.
        let url = format!("{}/-/healthy", self.base);
        match self.http.get(&url).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(e) => {
                tracing::warn!(error = %e, "VictoriaMetrics health check failed");
                false
            }
        }
    }

    async fn retention_flag(&self) -> Option<String> {
        let url = format!("{}/flags", self.base);
        let body = self.http.get(&url).send().await.ok()?.text().await.ok()?;
        crate::runtime::retention::parse_retention_flag(&body)
    }

    async fn write(&self, result: &PollResult) {
        if result.samples.is_empty() {
            return;
        }
        // VictoriaMetrics ingests Prometheus exposition lines with a trailing ms timestamp.
        let mut body = String::new();
        for sample in &result.samples {
            let key = sample.series_key(result.node_id);
            if !yagra_common::is_valid_metric_name(&key.metric) {
                reject_sample(&key.metric);
                continue;
            }
            body.push_str(&key.prometheus_line(sample.value, result.at_unix_ms));
            body.push('\n');
        }
        if body.is_empty() {
            return; // every sample was rejected — nothing to import
        }
        self.post_import("result", body).await;
    }

    async fn write_batch(&self, results: &[Arc<PollResult>]) -> bool {
        // Coalesce every buffered result's samples into ONE exposition body → one import POST. Each
        // line carries its own ms timestamp (`prometheus_line`), so mixing many results/timestamps
        // in one body is valid. Returns success so the writer can retry/spill on failure.
        let build_started = std::time::Instant::now();
        let mut lines: u64 = 0;
        let mut body = String::new();
        for result in results {
            for sample in &result.samples {
                let key = sample.series_key(result.node_id);
                // Re-validate the (poller-supplied) metric name at the TSDB write edge. Every
                // legitimate producer emits a valid name; a malformed one — exposition-line
                // injection or a forged label — is dropped, not written into series identity.
                if !yagra_common::is_valid_metric_name(&key.metric) {
                    reject_sample(&key.metric);
                    continue;
                }
                body.push_str(&key.prometheus_line(sample.value, result.at_unix_ms));
                lines += 1;
                body.push('\n');
            }
        }
        // Recorded before the empty-body return: the loop ran either way, and a batch whose
        // samples were all rejected still cost the CPU this measurement is about.
        metrics::histogram!(M_VM_IMPORT_SECONDS, "phase" => "build")
            .record(build_started.elapsed().as_secs_f64());
        metrics::counter!("yagra_vm_import_samples_total").increment(lines);
        if body.is_empty() {
            return true; // nothing to persist (all buffered results were sample-free or rejected)
        }
        metrics::counter!("yagra_vm_import_bytes_total").increment(body.len() as u64);
        // Timed around the call, so the histogram still measures the round trip and nothing else.
        let post_started = std::time::Instant::now();
        let taken = self.post_import("batch", body).await;
        metrics::histogram!(M_VM_IMPORT_SECONDS, "phase" => "post")
            .record(post_started.elapsed().as_secs_f64());
        taken
    }

    async fn write_host_sample(
        &self,
        instance: &str,
        role: &str,
        pool: Option<&str>,
        sample: &HostSample,
        at_unix_ms: i64,
    ) {
        let body = host_prometheus_lines(instance, role, pool, sample, at_unix_ms);
        self.post_import("host", body).await;
    }

    async fn host_metric_range(
        &self,
        instance: &str,
        metric: &str,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        let selector = format!(
            "yagra_host_{}{{instance=\"{}\"}}",
            metric,
            promql_label_escape(instance)
        );
        self.query_range_points(host_range_query(&selector, step_s), from_s, to_s, step_s)
            .await
    }

    async fn host_disk_range(
        &self,
        instance: &str,
        metric: &str,
        mount: &str,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        let selector = format!(
            "yagra_host_{}{{instance=\"{}\",mount=\"{}\"}}",
            metric,
            promql_label_escape(instance),
            promql_label_escape(mount)
        );
        self.query_range_points(host_range_query(&selector, step_s), from_s, to_s, step_s)
            .await
    }

    async fn host_counter_range(
        &self,
        instance: &str,
        metric: &str,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        let selector = format!(
            "yagra_host_{}{{instance=\"{}\"}}",
            metric,
            promql_label_escape(instance)
        );
        // Measured, not filled: every point here is added up by the cumulative card, so a repeated
        // tail is a repeated count rather than a flat line.
        self.query_range_points_measured(
            host_counter_range_query(&selector, step_s),
            from_s,
            to_s,
            step_s,
        )
        .await
    }

    async fn latest(&self, key: &SeriesKey) -> Option<f64> {
        let json = self.read_instant("latest", latest_query(key)).await.ok()?;
        first_instant_value(&json)
    }

    async fn range(
        &self,
        key: &SeriesKey,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        self.query_range_points(selector(key), from_s, to_s, step_s)
            .await
    }

    async fn rate_range(
        &self,
        key: &SeriesKey,
        from_s: i64,
        to_s: i64,
        step_s: u64,
        lookback_s: u64,
    ) -> Vec<MetricPoint> {
        // The caller's lookback is a floor: a window holding fewer than two of this node's polls
        // draws the counter as alternating value and gap (ADR-144).
        let window = self.node_window(lookback_s, key.node.as_uuid());
        self.query_range_points(rate_query(key, window), from_s, to_s, step_s)
            .await
    }

    async fn node_interface_live(
        &self,
        node: Uuid,
        lookback_s: u64,
    ) -> std::collections::HashMap<i32, InterfaceLive> {
        // Three node-scoped instant queries (in-rate / out-rate / oper-status), each returning
        // every interface at once, run concurrently — a constant 3 round-trips regardless of the
        // node's interface count. `node` is a UUID (no injection risk in the selector).
        let w = self.node_window(lookback_s, node);
        let in_q = node_interface_rate_query(PortDirection::In, node, w);
        let out_q = node_interface_rate_query(PortDirection::Out, node, w);
        let status_q =
            format!("last_over_time(if_oper_status{{node=\"{node}\"}}[{INSTANT_LOOKBACK_SECS}s])");
        let (ins, outs, status) = tokio::join!(
            self.node_interface_values(in_q),
            self.node_interface_values(out_q),
            self.node_interface_values(status_q),
        );
        let mut out: std::collections::HashMap<i32, InterfaceLive> =
            std::collections::HashMap::with_capacity(ins.len().max(status.len()));
        for (idx, v) in ins {
            out.entry(idx).or_default().in_bps = Some(v);
        }
        for (idx, v) in outs {
            out.entry(idx).or_default().out_bps = Some(v);
        }
        for (idx, v) in status {
            out.entry(idx).or_default().oper_status = Some(v);
        }
        out
    }

    async fn series_rows(
        &self,
        metric: &str,
        nodes: Option<&[Uuid]>,
        within_secs: u64,
    ) -> std::collections::HashMap<(Uuid, i64), f64> {
        let query = series_rows_query(metric, nodes, within_secs);
        self.read_instant("series-rows", query).await.map_or_else(
            |_| std::collections::HashMap::new(),
            |json| parse_node_row_values(&json),
        )
    }

    async fn series_rows_at(
        &self,
        metric: &str,
        rows: &[(Uuid, i64)],
        within_secs: u64,
    ) -> std::collections::HashMap<(Uuid, i64), f64> {
        let Some(query) = series_rows_at_query(metric, rows, within_secs) else {
            return std::collections::HashMap::new();
        };
        self.read_instant("series-rows-at", query)
            .await
            .map_or_else(
                |_| std::collections::HashMap::new(),
                |json| parse_requested_rows(&json, rows),
            )
    }

    async fn rows_at_offset(
        &self,
        metric: &str,
        nodes: &[Uuid],
        offset_secs: u64,
    ) -> std::collections::HashMap<(Uuid, i64), f64> {
        let mut out = std::collections::HashMap::new();
        for query in rows_at_offset_queries(metric, nodes, offset_secs) {
            if let Ok(json) = self.read_instant("rows-at-offset", query).await {
                out.extend(parse_node_row_values(&json));
            }
        }
        out
    }

    async fn aggregate_latest(&self, key: &SeriesKey) -> Option<f64> {
        let json = self
            .read_instant("aggregate-latest", aggregate_latest_query(key))
            .await
            .ok()?;
        // An empty result ⇒ `None`.
        first_instant_value(&json)
    }

    async fn aggregate_range(
        &self,
        key: &SeriesKey,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        self.query_range_points(aggregate_range_query(key), from_s, to_s, step_s)
            .await
    }

    async fn top_nodes(&self, metric: &str, agg: TopAgg, limit: usize) -> Vec<(Uuid, f64)> {
        self.read_instant("topk", topk_query(metric, agg, limit))
            .await
            .map_or_else(|_| Vec::new(), |json| parse_top_nodes(&json))
    }

    async fn top_interfaces(
        &self,
        metric: InterfaceTopMetric,
        agg: TopAgg,
        limit: usize,
    ) -> Vec<(Uuid, i32, f64)> {
        let w = self.fleet_window(yagra_common::poll_interval::RATE_WINDOW_FLOOR_SECS);
        let query = topk_interface_query(metric, agg, limit, w);
        // Timed around the call: a refused read still cost the round trip it measures.
        let started = std::time::Instant::now();
        let json = self.read_instant("interface-topk", query).await;
        record_fleet_read(FleetRead::InterfaceTop, w, started);
        json.map_or_else(|_| Vec::new(), |json| parse_top_interfaces(&json))
    }

    async fn interface_candidates(
        &self,
        metric: InterfaceTopMetric,
        floor_bps: f64,
        nodes: Option<&[Uuid]>,
    ) -> Option<Vec<(Uuid, i32, f64)>> {
        if matches!(nodes, Some([])) {
            // Nothing is covered. The store *did* answer, with nothing. Falling through would
            // build `{node=~""}`, which is not "no nodes" to VictoriaMetrics.
            return Some(Vec::new());
        }
        // One query per window class (ADR-144). Every node reads through a window holding two of its
        // own polls; a fleet that shares one window — every fleet polling at 150s or faster — is one
        // class, and the query is exactly what it was before.
        let classes = self
            .intervals
            .window_classes(yagra_common::poll_interval::RATE_WINDOW_FLOOR_SECS, nodes);
        // Only a split query can answer about a node twice, so only a split query is filtered.
        let owners =
            (classes.len() > 1).then(|| yagra_common::poll_interval::ClassOwners::of(&classes));
        let mut all = Vec::new();
        // 🚨 Every `return None` below abandons the **whole** call, not just this batch, and that
        // is deliberate. The caller reads "absent from the candidate set" as "below its bound", so
        // returning the batches that did come back would resolve every interface alert on the
        // nodes whose batch failed, then re-fire them on the next tick. A partial answer here is
        // worse than no answer.
        for (index, class) in classes.iter().enumerate() {
            let selectors = match class.nodes.as_deref() {
                // Not enumerable: some rule is scoped broadly enough to mean the whole fleet — or
                // this is the remainder of a fleet split into classes.
                None => vec![String::new()],
                Some([]) => continue,
                Some(ids) => candidate_selectors(ids, metric).unwrap_or_else(|| {
                    // Not silent. Falling back to the whole fleet is exactly the slow path this
                    // increment exists to avoid, and an operator whose rules quietly stopped being
                    // narrowed would have no way to find out. The counter is the durable signal.
                    metrics::counter!("yagra_interface_candidate_unscoped_total").increment(1);
                    tracing::debug!(
                        nodes = ids.len(),
                        max_batches = CANDIDATE_MAX_BATCHES,
                        "too many scoped nodes to name; querying interface candidates fleet-wide"
                    );
                    vec![String::new()]
                }),
            };
            for sel in &selectors {
                let query = interface_candidates_query(metric, floor_bps, sel, class.window_secs);
                let rows = self.candidate_batch(query).await?;
                // Batches within a class are disjoint by construction (one node is in exactly one
                // chunk). Across classes they are not — the remainder, or a fleet-wide fallback,
                // answers for named nodes too — so each row is kept by the class that owns it.
                match &owners {
                    None => all.extend(rows),
                    Some(owners) => all.extend(
                        rows.into_iter()
                            .filter(|(node, _, _)| owners.owns(index, *node)),
                    ),
                }
            }
        }
        Some(all)
    }

    async fn fresh_node_ids(&self, metrics: &[&str], within_secs: u64) -> Vec<Uuid> {
        if metrics.is_empty() {
            return Vec::new();
        }
        // Every node series that has any sample in the window contributes its node label.
        let query = format!(
            "last_over_time({{{}}}[{}s])",
            name_selector(metrics),
            within_secs.max(1)
        );
        {
            let kept = self.fresh_fleet.lock().expect("fresh fleet poisoned");
            if let Some(k) = kept.as_ref() {
                if k.query == query && k.at.elapsed() < FRESH_FLEET_KEPT {
                    return k.ids.clone();
                }
            }
        }
        // No answer is not kept: the next caller asks again.
        let Some(found) = self.fresh_batch(query.clone()).await else {
            return Vec::new();
        };
        let ids = dedup_ids(found.into_iter());
        *self.fresh_fleet.lock().expect("fresh fleet poisoned") = Some(FreshFleet {
            query,
            at: std::time::Instant::now(),
            ids: ids.clone(),
        });
        ids
    }

    async fn fresh_node_ids_scoped(
        &self,
        metrics: &[&str],
        within_secs: u64,
        scope: &[Uuid],
    ) -> Vec<Uuid> {
        if scope.is_empty() || metrics.is_empty() {
            return Vec::new();
        }
        // Push the page's node set into the selector so VM returns only those series, not the whole
        // fleet (S20) — in as many queries as the server's length ceiling needs.
        //
        // ⚠️ A batch that fails costs only its own nodes, the opposite of `interface_candidates`.
        // There an absent node reads as "below its bound" and closes alerts, so a partial answer is
        // refused whole. Here an absent node reads as not fresh, which is `unknown` on a screen and
        // closes nothing — so the batches that did answer are kept, and one refused batch cannot
        // blank the others.
        let mut ids = Vec::new();
        for query in fresh_scoped_queries(metrics, within_secs, scope) {
            ids.extend(self.fresh_batch(query).await.into_iter().flatten());
        }
        dedup_ids(ids.into_iter())
    }

    async fn interface_delta(
        &self,
        direction: DeltaDirection,
        window_secs: u64,
        limit: usize,
    ) -> Vec<(Uuid, i32, f64)> {
        // The comparison window is also each rate's window, so it must hold two polls of the
        // slowest node or "now" and "then" are both empty for it (ADR-144).
        let w = self.fleet_window(window_secs);
        let query = interface_delta_query(direction, w, limit);
        // Timed around the call: a refused read still cost the round trip it measures.
        let started = std::time::Instant::now();
        let json = self.read_instant("interface-delta", query).await;
        record_fleet_read(FleetRead::InterfaceDelta, w, started);
        let Ok(json) = json else {
            return Vec::new();
        };
        let mut out = parse_top_interfaces(&json);
        // Order by magnitude so the biggest movers lead, in both directions.
        out.sort_by(|a, b| {
            b.2.abs()
                .partial_cmp(&a.2.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }

    async fn throughput_range(
        &self,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> (Vec<MetricPoint>, Vec<MetricPoint>) {
        // Fleet sum of per-interface bits/sec — octet rates ×8, and a Meraki switch port's stored
        // rate (ADR-167) — sampled at the requested step across the range. The window is at least
        // five minutes (robust to poll jitter) and at least two polls of the slowest node, or that
        // node drops out of the sum every other window (ADR-144).
        let w = self.fleet_window(yagra_common::poll_interval::RATE_WINDOW_FLOOR_SECS);
        let in_q = fleet_throughput_query(PortDirection::In, w);
        let out_q = fleet_throughput_query(PortDirection::Out, w);
        // The in/out range queries are independent — run them concurrently.
        let started = std::time::Instant::now();
        let (in_pts, out_pts) = tokio::join!(
            self.query_range_points(in_q, from_s, to_s, step_s),
            self.query_range_points(out_q, from_s, to_s, step_s),
        );
        record_fleet_read(FleetRead::FleetThroughput, w, started);
        (in_pts, out_pts)
    }

    async fn interface_throughput_range(
        &self,
        node: Uuid,
        ifindex: i32,
        from_s: i64,
        to_s: i64,
        step_s: u64,
    ) -> Vec<MetricPoint> {
        // node is a UUID and ifindex an i32 (both bounded types from the topk result), so they're
        // safe to interpolate into the thin-label selector.
        let w = self.node_window(yagra_common::poll_interval::RATE_WINDOW_FLOOR_SECS, node);
        let q = interface_throughput_query(node, ifindex, w);
        self.query_range_points(q, from_s, to_s, step_s).await
    }

    async fn interface_bps_range(
        &self,
        port: (Uuid, i32),
        dir: PortDirection,
        from_s: i64,
        to_s: i64,
        step_s: u64,
        lookback_s: u64,
    ) -> Vec<MetricPoint> {
        let (node, ifindex) = port;
        // The caller's lookback is a floor, as for `rate_range` (ADR-144).
        let w = self.node_window(lookback_s, node);
        self.query_range_points(
            interface_bps_query(dir, node, ifindex, w),
            from_s,
            to_s,
            step_s,
        )
        .await
    }

    async fn node_series(&self, node: Uuid, within_secs: u64) -> Vec<NodeSeries> {
        // The series endpoint lists the label sets of every series matching a selector.
        // `node` is a UUID (bounded type), so it's safe to interpolate into the matcher.
        let now = yagra_common::clock::now_unix_s();
        let start = now - i64::try_from(within_secs.max(1)).unwrap_or(i64::MAX);
        let params = [
            ("match[]", format!("{{node=\"{node}\"}}")),
            ("start", start.to_string()),
            ("end", now.to_string()),
        ];
        self.read_series("series", &params)
            .await
            .map_or_else(|_| Vec::new(), |json| series_from_json(&json))
    }
}

/// The names behind a series list: sorted and deduplicated, which is what
/// [`MetricStore::node_metric_names`] promises its callers.
///
/// A free function rather than an inline body so it can be tested without standing up a store —
/// every `MetricStore` implementor needs a live TSDB or a full trait fake, and a fake this trait's
/// width would drift from the trait faster than it would catch a bug.
fn names_of(series: Vec<NodeSeries>) -> Vec<String> {
    let mut names: Vec<String> = series.into_iter().map(|s| s.metric).collect();
    names.sort();
    names.dedup();
    names
}

/// Fold VictoriaMetrics' `/api/v1/series` label-set list into one [`NodeSeries`] per metric name.
///
/// Split out of [`VmStore::node_series`] because that method needs a live HTTP endpoint and this is
/// the part with the actual reasoning in it: which labels count, how the ifindex set accumulates,
/// and what a label set with no `__name__` does (it is skipped, not counted).
fn series_from_json(json: &serde_json::Value) -> Vec<NodeSeries> {
    let Some(series) = json.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    // BTreeMap keyed by name: the result is sorted, and `node_metric_names`' contract of sorted
    // deduplicated names then falls out of the wrapper without a second sort.
    let mut by_name: std::collections::BTreeMap<String, NodeSeries> =
        std::collections::BTreeMap::new();
    for s in series {
        let Some(name) = s.get("__name__").and_then(|n| n.as_str()) else {
            continue;
        };
        let entry = by_name
            .entry(name.to_owned())
            .or_insert_with(|| NodeSeries {
                metric: name.to_owned(),
                has_ifindex: false,
                series_count: 0,
                ifindexes: Vec::new(),
            });
        entry.series_count = entry.series_count.saturating_add(1);
        // The label is written as a string (ADR-011's thin-label exposition line), so it is parsed
        // back rather than read as a number. An unparseable one still marks the metric as
        // ifindex-dimensioned — the caller must not treat it as a node-level scalar just because
        // one row was malformed.
        if let Some(raw) = s.get("ifindex").and_then(|i| i.as_str()) {
            entry.has_ifindex = true;
            if let Ok(ifindex) = raw.parse::<i32>() {
                entry.ifindexes.push(ifindex);
            }
        }
    }
    by_name
        .into_values()
        .map(|mut s| {
            s.ifindexes.sort_unstable();
            s.ifindexes.dedup();
            s
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use yagra_common::{IfIndex, NodeId};

    /// A `/api/v1/series` body: one label set per series, exactly as VictoriaMetrics returns it.
    fn series_body(sets: &[serde_json::Value]) -> serde_json::Value {
        serde_json::json!({ "status": "success", "data": sets })
    }

    #[test]
    fn a_metric_with_no_ifindex_label_is_a_node_level_scalar() {
        let out = series_from_json(&series_body(&[serde_json::json!({
            "__name__": "icmp_rtt_ms",
            "node": "00000000-0000-0000-0000-000000000000"
        })]));
        assert_eq!(out.len(), 1);
        assert!(!out[0].has_ifindex);
        assert_eq!(out[0].series_count, 1);
        assert!(out[0].ifindexes.is_empty());
    }

    #[test]
    fn a_metrics_series_are_folded_into_one_entry_with_its_ifindex_set() {
        // Eight interface rows of one counter arrive as eight label sets. The inventory shows the
        // metric once — the fan-out is `series_count`, not eight rows the operator has to read.
        let sets: Vec<serde_json::Value> = (1..=8)
            .map(|i| serde_json::json!({ "__name__": "if_hc_in_octets", "ifindex": i.to_string() }))
            .collect();
        let out = series_from_json(&series_body(&sets));
        assert_eq!(out.len(), 1);
        assert!(out[0].has_ifindex);
        assert_eq!(out[0].series_count, 8);
        assert_eq!(out[0].ifindexes, (1..=8).collect::<Vec<i32>>());
    }

    #[test]
    fn an_unparseable_ifindex_still_marks_the_metric_as_dimensioned() {
        // The failure that matters: dropping the row entirely would leave `has_ifindex` false, and
        // the caller would then read a per-entity table as if it were one node-level value.
        let out = series_from_json(&series_body(&[serde_json::json!({
            "__name__": "huawei_cpu_usage",
            "ifindex": "not-a-number"
        })]));
        assert!(out[0].has_ifindex);
        assert!(out[0].ifindexes.is_empty());
    }

    #[test]
    fn a_label_set_with_no_name_is_skipped_rather_than_counted() {
        let out = series_from_json(&series_body(&[
            serde_json::json!({ "node": "x" }),
            serde_json::json!({ "__name__": "icmp_rtt_ms" }),
        ]));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].series_count, 1);
    }

    #[test]
    fn a_missing_or_malformed_body_enumerates_nothing() {
        assert!(series_from_json(&serde_json::json!({})).is_empty());
        assert!(series_from_json(&serde_json::json!({ "data": "nope" })).is_empty());
    }

    #[test]
    fn node_metric_names_is_the_sorted_deduplicated_names_of_node_series() {
        // The wrapper's contract, and the reason it stays a wrapper: the Troubleshoot analyses and
        // the metric inventory read the same enumeration, so the two can never disagree about
        // which metrics a node has.
        let series = ["b", "a", "b"]
            .iter()
            .map(|m| NodeSeries {
                metric: (*m).to_owned(),
                has_ifindex: false,
                series_count: 1,
                ifindexes: Vec::new(),
            })
            .collect();
        assert_eq!(names_of(series), vec!["a".to_owned(), "b".to_owned()]);
        assert!(names_of(Vec::new()).is_empty());
    }

    #[test]
    fn node_selector_has_only_node_label() {
        let key = SeriesKey::node(NodeId::from(Uuid::nil()), "icmp_rtt_ms");
        assert_eq!(
            selector(&key),
            "icmp_rtt_ms{node=\"00000000-0000-0000-0000-000000000000\"}"
        );
    }

    #[test]
    fn interface_selector_adds_ifindex_label() {
        let key = SeriesKey::interface(NodeId::from(Uuid::nil()), IfIndex(3), "if_in_octets");
        assert_eq!(
            selector(&key),
            "if_in_octets{node=\"00000000-0000-0000-0000-000000000000\",ifindex=\"3\"}"
        );
    }

    #[test]
    fn rate_query_wraps_selector_in_rate_window() {
        let key = SeriesKey::interface(NodeId::from(Uuid::nil()), IfIndex(3), "if_hc_in_octets");
        assert_eq!(
            rate_query(&key, 300),
            "rate(if_hc_in_octets{node=\"00000000-0000-0000-0000-000000000000\",ifindex=\"3\"}[300s])"
        );
    }

    #[test]
    fn latest_query_uses_last_over_time_window() {
        let key = SeriesKey::node(NodeId::from(Uuid::nil()), "icmp_rtt_ms");
        assert_eq!(
            latest_query(&key),
            "last_over_time(icmp_rtt_ms{node=\"00000000-0000-0000-0000-000000000000\"}[1800s])"
        );
    }

    #[test]
    fn aggregate_latest_query_wraps_node_selector_in_max_last_over_time() {
        let key = SeriesKey::node(NodeId::from(Uuid::nil()), "huawei_cpu_usage");
        assert_eq!(
            aggregate_latest_query(&key),
            "max(last_over_time(huawei_cpu_usage{node=\"00000000-0000-0000-0000-000000000000\"}[1800s]))"
        );
    }

    /// 🚨 A host trend query must fold **the whole step**, not sample one point out of it.
    ///
    /// A bare selector handed to `query_range` returns the last raw sample at each step boundary
    /// and drops everything between, so a periodic signal aliases and the drawn *level* follows the
    /// phase rather than the load. That is not theoretical: on 2026-08-21 a poller restart
    /// re-phased the 60-second sawtooth of host CPU and the chart stepped from ~41% to ~86% while
    /// the 30-minute average across that boundary moved 66.3 → 68.8 (ADR-082).
    ///
    /// Two things are pinned, and they are pinned together because drift between them re-opens the
    /// bug from either side: that a rollup is applied at all, and that its window is the same
    /// number as the step the points are drawn at. A window narrower than the step drops samples
    /// again; wider than the step counts them twice.
    #[test]
    fn a_host_trend_query_folds_the_whole_step_it_will_be_drawn_at() {
        let sel = "yagra_host_cpu_pct{instance=\"core\"}";
        assert_eq!(
            host_range_query(sel, 60),
            "avg without (pool) (avg_over_time(yagra_host_cpu_pct{instance=\"core\"}[60s]))"
        );
        for step in [15u64, 60, 300, 3600] {
            let q = host_range_query(sel, step);
            assert_ne!(q, sel, "step {step}: the bare selector is what aliases");
            assert!(
                q.contains(&format!("avg_over_time({sel}[{step}s])")),
                "step {step}: window must equal the step, got {q}"
            );
        }
        // A caller that forgets to floor the step still gets a legal window, never `[0s]`.
        assert!(host_range_query(sel, 0).contains("[1s]"));
        assert!(!host_range_query(sel, 0).contains("[0s]"));
    }

    /// The counter reader's shape (ADR-137), pinned for the gauge reader's reasons and one of its
    /// own: the four traffic series are counters, and a chart of one shows how much it grew per step.
    /// Window = step, or the cumulative card drops growth or counts it twice; `increase` inside the
    /// fold, or a moved poller's seam reads as a reset; `sum`, not `avg`, or the boot-time remnant
    /// halves the step it shares with the real series.
    #[test]
    fn a_host_counter_query_reads_growth_per_step_and_sums_across_pool() {
        let sel = "yagra_host_net_rx_bytes_total{instance=\"core\"}";
        assert_eq!(
            host_counter_range_query(sel, 60),
            "sum without (pool) (increase(yagra_host_net_rx_bytes_total{instance=\"core\"}[60s]))"
        );
        for step in [15u64, 60, 300, 3600] {
            let q = host_counter_range_query(sel, step);
            assert!(
                q.contains(&format!("increase({sel}[{step}s])")),
                "step {step}: window must equal the step, got {q}"
            );
        }
        assert!(host_counter_range_query(sel, 0).contains("[1s]"));
        // The two readers are not interchangeable, in either direction.
        assert!(!host_counter_range_query(sel, 60).contains("avg"));
        assert!(!host_range_query(sel, 60).contains("increase"));
    }

    /// 🚨 A counter read asks VictoriaMetrics not to fill its newest steps, and a plain read does not.
    ///
    /// Filling is harmless on a gauge and a double count on a per-step increase, because the
    /// cumulative card adds the points up (measured on a lab deployment: three repeated 4 MB steps
    /// summed to 12.5 MB where one `increase` said 4.57 MB). The argument builder is pure, so its
    /// half is checked directly; that the counter read *uses* it can only be held on the text.
    #[test]
    fn a_counter_range_asks_for_its_newest_steps_as_measured() {
        let plain = VmStore::range_params("q".into(), 0, 60, 15, None);
        assert!(
            !plain.iter().any(|(k, _)| *k == "latency_offset"),
            "{plain:?}"
        );
        let measured = VmStore::range_params(
            "q".into(),
            0,
            60,
            15,
            Some(VmStore::MEASURED_LATENCY_OFFSET),
        );
        assert!(
            measured.contains(&("latency_offset", "1s".to_owned())),
            "{measured:?}"
        );
        assert_eq!(
            &measured[..4],
            &plain[..],
            "nothing else about the query changes"
        );

        // The VmStore impl is the last `host_counter_range` in the file — the trait's default comes
        // first — and test items are already gone from this text.
        let src = crate::module_source::code("src/tsdb", "store");
        let body = src
            .rsplit_once("async fn host_counter_range(")
            .expect("VmStore implements host_counter_range")
            .1;
        let body = &body[..body.find("\n    }\n").unwrap_or(body.len())];
        assert!(
            body.contains("query_range_points_measured("),
            "host_counter_range must read measured steps, got:\n{body}"
        );
    }

    #[test]
    fn a_sample_that_counts_no_traffic_writes_no_counters() {
        // An N-1 poller's sample: serde fills all four fields with zero. Writing those would draw
        // "no traffic" for a host nobody measured.
        let body = host_prometheus_lines(
            "edge-1",
            "poller",
            Some("tokyo"),
            &HostSample::default(),
            1_000,
        );
        assert!(!body.contains("_bytes_total"), "{body}");
        assert!(
            body.contains("yagra_host_cpu_pct"),
            "the gauges are still written"
        );
    }

    #[test]
    fn host_lines_carry_pool_and_a_pair_per_disk() {
        let sample = HostSample {
            cpu_pct: 12.5,
            load1: 0.4,
            mem_used_bytes: 2048,
            mem_total_bytes: 8192,
            bus_tx_bytes: 7,
            disks: vec![
                yagra_common::DiskUsage {
                    mount: "root".into(),
                    used_bytes: 10,
                    size_bytes: 100,
                },
                yagra_common::DiskUsage {
                    mount: "database".into(),
                    used_bytes: 5,
                    size_bytes: 0,
                },
            ],
            ..Default::default()
        };
        let body = host_prometheus_lines("edge-1", "poller", Some("tokyo"), &sample, 1_000);
        assert!(body.contains(
            "yagra_host_cpu_pct{instance=\"edge-1\",role=\"poller\",pool=\"tokyo\"} 12.5 1000"
        ));
        assert!(body.contains("yagra_host_mem_used_bytes{instance=\"edge-1\",role=\"poller\",pool=\"tokyo\"} 2048 1000"));
        // One used/size pair per watched filesystem (2 disks → 4 fs lines).
        assert_eq!(body.matches("yagra_host_fs_used_bytes").count(), 2);
        assert_eq!(body.matches("yagra_host_fs_size_bytes").count(), 2);
        assert!(body.contains("yagra_host_fs_size_bytes{instance=\"edge-1\",role=\"poller\",pool=\"tokyo\",mount=\"database\"} 0 1000"));
        // One sent byte is enough to write all four traffic counters, on the same labels as the
        // gauges — the zeros beside it are real readings from a process that counts.
        assert!(body.contains(
            "yagra_host_bus_tx_bytes_total{instance=\"edge-1\",role=\"poller\",pool=\"tokyo\"} 7 1000"
        ));
        assert!(body.contains(
            "yagra_host_net_rx_bytes_total{instance=\"edge-1\",role=\"poller\",pool=\"tokyo\"} 0 1000"
        ));
        assert_eq!(body.matches("_bytes_total{").count(), 4, "all four or none");
    }

    /// 🚨 A host trend query must also fold across **`pool`**, the one label its selector cannot
    /// pin — otherwise a poller core has moved between pools reads a one-point remnant forever.
    ///
    /// A poller starts in `YAGRA_POLLER_POOL` and core moves it afterwards (ADR-107), so its
    /// first heartbeat lands under the boot-time pool and every later one under the real pool:
    /// two series for one host. `host_metric_range` knows only the instance, so both come back,
    /// and `query_range_points` keeps `result[0]` — which is label order, so the startup remnant
    /// wins. Measured 2026-09-03: 1 point vs 241, and all four host charts blank while collection
    /// was healthy (ADR-082 Inc.2).
    ///
    /// Both folds are pinned here because either alone re-opens a different bug: drop the step
    /// fold and the line aliases (Inc.1), drop the pool fold and the line disappears.
    #[test]
    fn a_host_trend_query_folds_across_the_pool_its_selector_cannot_pin() {
        for sel in [
            "yagra_host_cpu_pct{instance=\"edge-1\"}",
            "yagra_host_fs_used_bytes{instance=\"edge-1\",mount=\"root\"}",
        ] {
            let q = host_range_query(sel, 15);
            assert!(
                q.starts_with("avg without (pool) ("),
                "the fold must cross `pool`, got {q}"
            );
            // …and it wraps the step fold rather than replacing it.
            assert!(q.contains(&format!("avg_over_time({sel}[15s])")), "got {q}");
        }
        // 🚨 Both readers, because this bug belongs to each reader separately: the counter reader
        // (ADR-137) reaches `query_range_points` by its own path, and an unfolded `pool` there would
        // empty the two network cards of a moved poller while every gauge chart beside them stayed
        // correct.
        let sel = "yagra_host_bus_rx_bytes_total{instance=\"edge-1\"}";
        let q = host_counter_range_query(sel, 15);
        assert!(
            q.starts_with("sum without (pool) ("),
            "the fold must cross `pool`, got {q}"
        );
        assert!(q.contains(&format!("increase({sel}[15s])")), "got {q}");
    }

    /// 🚨 The writer may not add a label the reader has not accounted for.
    ///
    /// `host_range_query` folds `pool` by name, so it closes exactly the gap that exists today.
    /// A *new* label on these series would open the same hole again — two series for one host,
    /// `result[0]` picking whichever sorts first — and nothing about that failure looks like a
    /// failure: the chart is simply empty and every test stays green. So the writer is held to
    /// the set the reader can account for: `instance` and `mount` are pinned by the selectors,
    /// `pool` is folded away, and `role` cannot vary for a given instance. Adding a fifth means
    /// deciding which of those three it is, here, before it ships.
    #[test]
    fn host_lines_carry_no_label_the_trend_read_cannot_account_for() {
        let sample = HostSample {
            // Non-zero so the four traffic counters are written and their labels are inspected too —
            // an all-zero sample writes none of them (ADR-137), which would leave them unchecked.
            net_rx_bytes: 1,
            disks: vec![yagra_common::DiskUsage {
                mount: "root".into(),
                used_bytes: 10,
                size_bytes: 100,
            }],
            ..Default::default()
        };
        let body = host_prometheus_lines("edge-1", "poller", Some("tokyo"), &sample, 1_000);
        let mut seen = std::collections::BTreeSet::new();
        for line in body.lines().filter(|l| l.contains('{')) {
            let labels = &line[line.find('{').unwrap() + 1..line.rfind('}').unwrap()];
            for pair in labels.split(',') {
                seen.insert(pair.split('=').next().unwrap().to_owned());
            }
        }
        // The floor: a body that produced no labels at all would pass an emptiness check.
        assert_eq!(
            seen.len(),
            4,
            "expected exactly the four known labels, got {seen:?}"
        );
        for name in ["instance", "role", "pool", "mount"] {
            assert!(seen.remove(name), "{name} is no longer written");
        }
        assert!(
            seen.is_empty(),
            "new host label(s) {seen:?} — decide in host_range_query: pinned by the selector, folded away, or invariant per instance (ADR-082 増分 2)"
        );
    }

    #[test]
    fn core_host_lines_omit_pool() {
        let body = host_prometheus_lines("core", "core", None, &HostSample::default(), 42);
        assert!(body.contains("yagra_host_cpu_pct{instance=\"core\",role=\"core\"} 0 42"));
        assert!(!body.contains("pool="));
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(promql_label_escape("a\"b\\c"), "a\\\"b\\\\c");
        assert_eq!(promql_label_escape("a\nb"), "a\\nb");
        // A backslash already before an `n` stays a backslash, not a line feed.
        assert_eq!(promql_label_escape("a\\nb"), "a\\\\nb");
    }

    /// A poller names itself, its pool and its mounts, so none of them may add a line of its own.
    #[test]
    fn a_line_feed_in_a_heartbeat_string_adds_no_series() {
        let evil = "x\"} 1 1\nicmp_rtt_ms{node=\"forged";
        let sample = HostSample {
            disks: vec![yagra_common::DiskUsage {
                mount: evil.to_owned(),
                used_bytes: 1,
                size_bytes: 2,
            }],
            ..HostSample::default()
        };
        let body = host_prometheus_lines(evil, "poller", Some(evil), &sample, 42);
        assert!(body.lines().count() >= 10, "{body}");
        for line in body.lines() {
            assert!(line.starts_with("yagra_host_"), "a forged line: {line}");
        }
    }

    #[test]
    fn aggregate_range_query_wraps_node_selector_in_max() {
        let key = SeriesKey::node(NodeId::from(Uuid::nil()), "huawei_mem_usage");
        assert_eq!(
            aggregate_range_query(&key),
            "max(huawei_mem_usage{node=\"00000000-0000-0000-0000-000000000000\"})"
        );
    }

    #[test]
    fn aggregate_selector_drops_ifindex_dimension() {
        // Built from an interface key, but the aggregate collapses to a node-only selector.
        let key = SeriesKey::interface(NodeId::from(Uuid::nil()), IfIndex(7), "huawei_cpu_usage");
        assert_eq!(
            node_scope_selector(&key),
            "huawei_cpu_usage{node=\"00000000-0000-0000-0000-000000000000\"}"
        );
    }

    #[tokio::test]
    async fn in_memory_store_has_no_aggregate() {
        let store = InMemorySink::default();
        let key = SeriesKey::node(NodeId::new(), "huawei_cpu_usage");
        assert_eq!(MetricStore::aggregate_latest(&store, &key).await, None);
        assert!(MetricStore::aggregate_range(&store, &key, 0, 3600, 60)
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn in_memory_store_has_no_rate_range() {
        let store = InMemorySink::default();
        let key = SeriesKey::interface(NodeId::new(), IfIndex(1), "if_hc_in_octets");
        assert!(MetricStore::rate_range(&store, &key, 0, 3600, 60, 300)
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn in_memory_store_has_no_top_nodes() {
        let store = InMemorySink::default();
        assert!(
            MetricStore::top_nodes(&store, "icmp_rtt_ms", TopAgg::Now, 5)
                .await
                .is_empty()
        );
        assert!(MetricStore::top_interfaces(
            &store,
            InterfaceTopMetric::Throughput,
            TopAgg::Now,
            5
        )
        .await
        .is_empty());
    }

    /// A table walk's row key is whatever the last OID sub-identifier was, and it does not fit i32.
    ///
    /// Written from the live fleet: the Huawei USG answers `huawei_mem_total` with
    /// `ifindex="3237192130"` — an entPhysicalIndex, 1.5x `i32::MAX`. The first version of this
    /// parser read the key as `i32` and fell back to `0` on failure, which is worse than dropping
    /// it: two boards would share one key and the derived join would pair one board's total with
    /// another board's free, silently, and report the answer as a measurement.
    #[test]
    fn a_row_key_larger_than_i32_survives_and_an_unreadable_one_is_dropped() {
        let json = serde_json::json!({
            "data": { "result": [
                // The real shape, from the deployment.
                { "metric": { "node": "1ac62665-8bb6-45fa-b073-1c9c32661376", "ifindex": "3237192130" },
                  "value": [0, "3702417408"] },
                // A node-scalar: no ifindex label at all, which is the one-row case.
                { "metric": { "node": "1ac62665-8bb6-45fa-b073-1c9c32661376" }, "value": [0, "7"] },
                // Present but unreadable — dropped, never folded onto row 0.
                { "metric": { "node": "1ac62665-8bb6-45fa-b073-1c9c32661376", "ifindex": "e1/0/1" },
                  "value": [0, "9"] },
                // Unattributable: no node label.
                { "metric": { "ifindex": "1" }, "value": [0, "5"] },
            ]}
        });
        let node = Uuid::parse_str("1ac62665-8bb6-45fa-b073-1c9c32661376").unwrap();
        let out = parse_node_row_values(&json);
        assert_eq!(out.len(), 2, "two readable rows: {out:?}");
        assert_eq!(out.get(&(node, 3_237_192_130_i64)), Some(&3_702_417_408.0));
        assert_eq!(out.get(&(node, 0)), Some(&7.0));
    }

    /// The pair selector narrows on both labels, once per value and in a stable order, and asks
    /// nothing for no pairs (ADR-180 Inc.4 decision 7).
    #[test]
    fn the_series_rows_at_query_narrows_on_node_and_row() {
        let (a, b) = (Uuid::from_u128(2), Uuid::from_u128(1));
        let q = series_rows_at_query("if_oper_status", &[(a, 7), (b, 3), (a, 3)], 1800).unwrap();
        assert_eq!(
            q,
            format!("last_over_time(if_oper_status{{node=~\"{b}|{a}\",ifindex=~\"3|7\"}}[1800s])")
        );
        assert_eq!(series_rows_at_query("if_oper_status", &[], 1800), None);
    }

    /// The selector's crossings are read and dropped: asking for (A, 7) and (B, 3) also brings
    /// back A's row 3 and B's row 7, and neither may reach the answer (ADR-180 Inc.4 decision 7).
    #[test]
    fn a_pair_nobody_asked_for_is_dropped_from_the_answer() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let series = |node: Uuid, ifindex: &str, v: &str| serde_json::json!({"metric": {"node": node.to_string(), "ifindex": ifindex}, "value": [0, v]});
        let json = serde_json::json!({"data": {"result": [
            series(a, "7", "1"),
            series(a, "3", "2"),
            series(b, "3", "1"),
            series(b, "7", "2"),
        ]}});
        let got = parse_requested_rows(&json, &[(a, 7), (b, 3)]);
        assert_eq!(
            got,
            std::collections::HashMap::from([((a, 7), 1.0), ((b, 3), 1.0)])
        );
    }

    /// The derived evaluator asks the same question `latest` asks, so it must use the same window.
    ///
    /// It shipped with its own 600s constant, and the live fleet found it in one tick: the Huawei's
    /// SNMP collection interval is longer than ten minutes, so every derived rule on that device
    /// evaluated **zero rows** and looked exactly like "no such device here".
    #[test]
    fn the_series_rows_query_uses_the_window_the_caller_asked_for() {
        assert_eq!(
            series_rows_query("huawei_mem_total", None, INSTANT_LOOKBACK_SECS),
            "last_over_time(huawei_mem_total[1800s])"
        );
        let node = Uuid::nil();
        assert_eq!(
            series_rows_query("huawei_mem_total", Some(&[node]), 1800),
            "last_over_time(huawei_mem_total{node=~\"00000000-0000-0000-0000-000000000000\"}[1800s])"
        );
        // An empty scope means "no filter", not "no nodes" — the caller decides not to query.
        assert_eq!(
            series_rows_query("m", Some(&[]), 60),
            series_rows_query("m", None, 60)
        );
    }

    #[test]
    fn parse_ifindex_values_demuxes_node_scoped_result_by_ifindex() {
        let json = serde_json::json!({
            "data": { "result": [
                { "metric": { "node": "n", "ifindex": "1" }, "value": [0, "125.5"] },
                { "metric": { "node": "n", "ifindex": "7" }, "value": [0, "0"] },
                // Malformed rows are skipped, not fatal.
                { "metric": { "node": "n" }, "value": [0, "9"] },
                { "metric": { "node": "n", "ifindex": "3" }, "value": [0, "nan?"] },
            ]}
        });
        let map = parse_ifindex_values(&json);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&1), Some(&125.5));
        assert_eq!(map.get(&7), Some(&0.0));
        assert!(!map.contains_key(&3));
    }

    #[tokio::test]
    async fn in_memory_store_has_no_interface_live() {
        let store = InMemorySink::default();
        assert!(MetricStore::node_interface_live(&store, Uuid::nil(), 300)
            .await
            .is_empty());
    }

    // ── ADR-167: every traffic read is one expression, counter `or` Meraki gauge ────────────────
    //
    // String regressions, because these queries are assembled by `format!` and nothing else checks
    // what VictoriaMetrics is asked. The pieces are literals, joined with `concat!`, so a change to
    // `port_bps_expr` shows up here as a diff rather than being re-derived by the test.

    /// A port's inbound bits/s at the 300 s floor: the counter rate ×8, `or` the gauge as stored.
    const IN_300: &str =
        "((rate(if_hc_in_octets[300s]) * 8) or (last_over_time(meraki_port_in_bps[1800s]) * 1))";
    const OUT_300: &str =
        "((rate(if_hc_out_octets[300s]) * 8) or (last_over_time(meraki_port_out_bps[1800s]) * 1))";

    #[test]
    fn one_expression_reads_a_ports_bits_per_second_whichever_way_it_is_collected() {
        assert_eq!(port_bps_expr(PortDirection::In, "", 300, 0), IN_300);
        assert_eq!(port_bps_expr(PortDirection::Out, "", 300, 0), OUT_300);
        // The gauge window never drops below the counter's, and the offset moves both halves.
        assert_eq!(
            port_bps_expr(PortDirection::In, "{node=\"n\"}", 3600, 600),
            "((rate(if_hc_in_octets{node=\"n\"}[3600s] offset 600s) * 8) or \
             (last_over_time(meraki_port_in_bps{node=\"n\"}[3600s] offset 600s) * 1))"
        );
        assert_eq!(
            port_throughput_expr("", 300, 0),
            format!("({IN_300} + {OUT_300})")
        );
    }

    #[test]
    fn topk_interface_throughput_sums_in_out_rate_scaled_to_bits() {
        assert_eq!(
            topk_interface_query(InterfaceTopMetric::Throughput, TopAgg::Now, 5, 300),
            format!("topk(5, max by (node,ifindex) (last_over_time((({IN_300} + {OUT_300}))[1800s:300s])))")
        );
    }

    #[test]
    fn interface_delta_up_uses_topk_and_offset() {
        assert_eq!(
            interface_delta_query(DeltaDirection::Up, 300, 5),
            format!(
                "topk(5, (({IN_300} + {OUT_300}) - \
                 (((rate(if_hc_in_octets[300s] offset 300s) * 8) or (last_over_time(meraki_port_in_bps[1800s] offset 300s) * 1)) + \
                 ((rate(if_hc_out_octets[300s] offset 300s) * 8) or (last_over_time(meraki_port_out_bps[1800s] offset 300s) * 1)))))"
            )
        );
    }

    #[test]
    fn interface_delta_down_uses_bottomk() {
        assert!(interface_delta_query(DeltaDirection::Down, 300, 5).starts_with("bottomk(5,"));
    }

    /// ADR-144, and what a slower fleet asks: the window widens and a subquery's range grows to hold
    /// it, while the subquery step stays 300s — and the gauge window widens with the counter's.
    #[test]
    fn a_slow_fleet_widens_every_rate_window_and_keeps_the_subquery_step() {
        assert_eq!(
            topk_interface_query(InterfaceTopMetric::Throughput, TopAgg::Now, 5, 600),
            "topk(5, max by (node,ifindex) (last_over_time(((\
             ((rate(if_hc_in_octets[600s]) * 8) or (last_over_time(meraki_port_in_bps[1800s]) * 1)) + \
             ((rate(if_hc_out_octets[600s]) * 8) or (last_over_time(meraki_port_out_bps[1800s]) * 1))\
             ))[1800s:300s])))"
        );
        assert_eq!(
            topk_interface_query(InterfaceTopMetric::InBps, TopAgg::Max1h, 5, 7200),
            "topk(5, max by (node,ifindex) (max_over_time((\
             ((rate(if_hc_in_octets[7200s]) * 8) or (last_over_time(meraki_port_in_bps[7200s]) * 1))\
             )[7200s:300s])))"
        );
        assert_eq!(
            interface_candidates_query(InterfaceTopMetric::InBps, 1.0, "", 2400),
            "max by (node,ifindex) (last_over_time((\
             ((rate(if_hc_in_octets[2400s]) * 8) or (last_over_time(meraki_port_in_bps[2400s]) * 1))\
             )[2400s:300s])) >= 1"
        );
        assert!(
            interface_delta_query(DeltaDirection::Up, 600, 5)
                .contains("rate(if_hc_in_octets[600s] offset 600s)"),
            "the comparison offset moves with the window"
        );
    }

    /// The three reads with no `topk`: one node's ports (bytes/s — its callers scale ×8, so the
    /// gauge is divided), the fleet total (each half summed apart, then `(A + B) or A or B`, so a
    /// deployment with no Meraki switch still has a total), and one port's heatmap row.
    #[test]
    fn the_node_and_fleet_throughput_reads_fold_in_the_meraki_gauges() {
        let node = Uuid::nil();
        assert_eq!(
            node_interface_rate_query(PortDirection::In, node, 300),
            "(rate(if_hc_in_octets{node=\"00000000-0000-0000-0000-000000000000\"}[300s]) or \
             (last_over_time(meraki_port_in_bps{node=\"00000000-0000-0000-0000-000000000000\"}[1800s]) / 8))"
        );
        assert_eq!(
            fleet_throughput_query(PortDirection::Out, 300),
            "(((sum(rate(if_hc_out_octets[300s])) * 8) + sum(last_over_time(meraki_port_out_bps[1800s]))) \
             or (sum(rate(if_hc_out_octets[300s])) * 8) or sum(last_over_time(meraki_port_out_bps[1800s])))"
        );
        let sel = "{node=\"00000000-0000-0000-0000-000000000000\",ifindex=\"7\"}";
        assert_eq!(
            interface_throughput_query(node, 7, 300),
            format!(
                "(((rate(if_hc_in_octets{sel}[300s]) * 8) or (last_over_time(meraki_port_in_bps{sel}[1800s]) * 1)) + \
                 ((rate(if_hc_out_octets{sel}[300s]) * 8) or (last_over_time(meraki_port_out_bps{sel}[1800s]) * 1)))"
            )
        );
        assert_eq!(
            interface_bps_query(PortDirection::Out, node, 7, 300),
            format!(
                "((rate(if_hc_out_octets{sel}[300s]) * 8) or (last_over_time(meraki_port_out_bps{sel}[1800s]) * 1))"
            )
        );
        assert!(fleet_throughput_query(PortDirection::In, 1200).contains("[1200s]"));
    }

    /// ADR-167 decision 7 follow-up: the fleet total keeps VictoriaMetrics' incremental aggregation, which
    /// applies only when a `sum`'s argument is a rollup over a selector. `sum(A or B)` — what shipped
    /// first — returned the same numbers and lost it, so the shape itself is what is pinned: every
    /// `sum(` opens straight onto `rate(` or `last_over_time(` — four of them, each half written
    /// once for the `+` and once as its own fallback.
    #[test]
    fn every_sum_in_the_fleet_total_is_taken_straight_over_a_rollup() {
        for dir in [PortDirection::In, PortDirection::Out] {
            let q = fleet_throughput_query(dir, 300);
            let sums: Vec<&str> = q.match_indices("sum(").map(|(i, _)| &q[i + 4..]).collect();
            assert_eq!(sums.len(), 4, "{q}");
            for rest in sums {
                assert!(
                    rest.starts_with("rate(") || rest.starts_with("last_over_time("),
                    "a sum over something other than a rollup: {q}"
                );
            }
        }
    }

    /// The trait's default for a port chart is the counter half alone, in bits: what every store
    /// without the folded expression can answer, and exactly what the chart read before ADR-167.
    #[tokio::test]
    async fn a_stores_default_port_chart_is_its_counter_rate_in_bits() {
        struct Rates;
        #[async_trait]
        impl MetricStore for Rates {
            async fn write(&self, _: &PollResult) {}
            async fn latest(&self, _: &SeriesKey) -> Option<f64> {
                None
            }
            async fn range(&self, _: &SeriesKey, _: i64, _: i64, _: u64) -> Vec<MetricPoint> {
                Vec::new()
            }
            async fn rate_range(
                &self,
                key: &SeriesKey,
                _: i64,
                _: i64,
                _: u64,
                _: u64,
            ) -> Vec<MetricPoint> {
                let v = match key.metric.as_str() {
                    "if_hc_in_octets" => 100.0,
                    "if_hc_out_octets" => 10.0,
                    _ => return Vec::new(),
                };
                vec![MetricPoint { t: 1, v }]
            }
            async fn aggregate_latest(&self, _: &SeriesKey) -> Option<f64> {
                None
            }
            async fn aggregate_range(
                &self,
                _: &SeriesKey,
                _: i64,
                _: i64,
                _: u64,
            ) -> Vec<MetricPoint> {
                Vec::new()
            }
            async fn top_nodes(&self, _: &str, _: TopAgg, _: usize) -> Vec<(Uuid, f64)> {
                Vec::new()
            }
            async fn top_interfaces(
                &self,
                _: InterfaceTopMetric,
                _: TopAgg,
                _: usize,
            ) -> Vec<(Uuid, i32, f64)> {
                Vec::new()
            }
            async fn interface_candidates(
                &self,
                _: InterfaceTopMetric,
                _: f64,
                _: Option<&[Uuid]>,
            ) -> Option<Vec<(Uuid, i32, f64)>> {
                None
            }
            async fn fresh_node_ids(&self, _: &[&str], _: u64) -> Vec<Uuid> {
                Vec::new()
            }
            async fn interface_delta(
                &self,
                _: DeltaDirection,
                _: u64,
                _: usize,
            ) -> Vec<(Uuid, i32, f64)> {
                Vec::new()
            }
            async fn throughput_range(
                &self,
                _: i64,
                _: i64,
                _: u64,
            ) -> (Vec<MetricPoint>, Vec<MetricPoint>) {
                (Vec::new(), Vec::new())
            }
            async fn interface_throughput_range(
                &self,
                _: Uuid,
                _: i32,
                _: i64,
                _: i64,
                _: u64,
            ) -> Vec<MetricPoint> {
                Vec::new()
            }
        }
        let port = (Uuid::nil(), 3);
        let at = |dir| Rates.interface_bps_range(port, dir, 0, 1, 1, 300);
        assert_eq!(
            at(PortDirection::In).await,
            [MetricPoint { t: 1, v: 800.0 }]
        );
        assert_eq!(
            at(PortDirection::Out).await,
            [MetricPoint { t: 1, v: 80.0 }]
        );
    }

    #[test]
    fn the_store_widens_a_callers_window_only_once_intervals_are_published() {
        let intervals = yagra_common::poll_interval::PollIntervals::unknown();
        let store = VmStore::new("http://vm.invalid").with_poll_intervals(intervals.clone());
        let slow = Uuid::from_u128(1);
        let fast = Uuid::from_u128(2);
        assert_eq!(
            store.node_window(300, slow),
            300,
            "unknown asks what the caller asked"
        );
        assert_eq!(store.fleet_window(60), 60);

        intervals.publish(yagra_common::poll_interval::IntervalSnapshot::build(
            30,
            [(slow, 600)],
        ));
        assert_eq!(store.node_window(300, slow), 1200);
        assert_eq!(
            store.node_window(300, fast),
            300,
            "a 30s node keeps the floor"
        );
        assert_eq!(
            store.node_window(60, fast),
            60,
            "and a caller's own narrower floor"
        );
        assert_eq!(
            store.fleet_window(300),
            1200,
            "a fleet read holds the slowest node"
        );
    }

    #[test]
    fn topk_interface_errors_uses_error_counters_and_hourly_peak() {
        assert_eq!(
            topk_interface_query(InterfaceTopMetric::Errors, TopAgg::Max1h, 3, 300),
            "topk(3, max by (node,ifindex) (max_over_time(((rate(if_in_errors[300s]) + rate(if_out_errors[300s])))[3600s:300s])))"
        );
    }

    #[test]
    fn parse_top_interfaces_extracts_node_ifindex_value_sorted_desc() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let json = serde_json::json!({
            "data": { "result": [
                { "metric": { "node": a.to_string(), "ifindex": "3" }, "value": [1, "1000"] },
                { "metric": { "node": b.to_string(), "ifindex": "7" }, "value": [1, "5000"] },
                { "metric": { "node": a.to_string() }, "value": [1, "9"] },
            ]}
        });
        assert_eq!(
            parse_top_interfaces(&json),
            vec![(b, 7, 5000.0), (a, 3, 1000.0)]
        );
    }

    #[test]
    fn topk_now_collapses_to_node_max_within_lookback() {
        assert_eq!(
            topk_query("icmp_rtt_ms", TopAgg::Now, 5),
            "topk(5, max by (node) (last_over_time(icmp_rtt_ms[1800s])))"
        );
    }

    #[test]
    fn topk_max_1h_uses_hourly_peak() {
        assert_eq!(
            topk_query("cisco_cpu_5min", TopAgg::Max1h, 3),
            "topk(3, max by (node) (max_over_time(cisco_cpu_5min[3600s])))"
        );
    }

    #[test]
    fn topk_clamps_limit_into_range() {
        assert!(topk_query("m", TopAgg::Now, 0).starts_with("topk(1,"));
        assert!(topk_query("m", TopAgg::Now, 9999).starts_with("topk(100,"));
    }

    #[test]
    fn parse_top_nodes_extracts_node_and_value_sorted_desc() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let json = serde_json::json!({
            "data": { "result": [
                { "metric": { "node": a.to_string() }, "value": [1_000, "12.5"] },
                { "metric": { "node": b.to_string() }, "value": [1_000, "44.0"] },
            ]}
        });
        let out = parse_top_nodes(&json);
        // Highest-first regardless of input order.
        assert_eq!(out, vec![(b, 44.0), (a, 12.5)]);
    }

    #[test]
    fn parse_top_nodes_skips_unparseable_series_and_empty() {
        let good = Uuid::new_v4();
        let json = serde_json::json!({
            "data": { "result": [
                { "metric": {}, "value": [1, "1.0"] },                       // no node label
                { "metric": { "node": "not-a-uuid" }, "value": [1, "1.0"] }, // bad node
                { "metric": { "node": good.to_string() }, "value": [1, "x"] }, // bad value
                { "metric": { "node": good.to_string() }, "value": [1, "9.0"] },
            ]}
        });
        assert_eq!(parse_top_nodes(&json), vec![(good, 9.0)]);
        assert!(parse_top_nodes(&serde_json::json!({})).is_empty());
    }

    #[tokio::test]
    async fn in_memory_store_round_trips_through_trait() {
        use yagra_bus::{CheckOutcome, Sample};
        let node = NodeId::new();
        let store = InMemorySink::default();
        let result = PollResult {
            samples: vec![Sample::gauge("icmp_rtt_ms", 7.0)],
            ..PollResult::new(Uuid::nil(), node, 0, CheckOutcome::Reachable)
        };
        MetricStore::write(&store, &result).await;
        assert_eq!(
            MetricStore::latest(&store, &SeriesKey::node(node, "icmp_rtt_ms")).await,
            Some(7.0)
        );
    }

    #[tokio::test]
    async fn fresh_node_ids_scoped_intersects_scope_with_the_fresh_set() {
        // S20: the default scoped impl (used by the in-memory sink and any non-VM store) must return
        // exactly the fresh nodes that are also in `scope` — never the whole fleet.
        use yagra_bus::{CheckOutcome, Sample};
        let store = InMemorySink::default();
        let ids: Vec<NodeId> = (0..3).map(|_| NodeId::new()).collect();
        for n in &ids {
            let result = PollResult {
                samples: vec![Sample::gauge("icmp_rtt_ms", 1.0)],
                ..PollResult::new(Uuid::nil(), *n, 0, CheckOutcome::Reachable)
            };
            MetricStore::write(&store, &result).await;
        }

        // Scope to nodes 0 and 2 (both fresh) → just those, not node 1.
        let scope = vec![ids[0].as_uuid(), ids[2].as_uuid()];
        let mut got = store
            .fresh_node_ids_scoped(&["icmp_rtt_ms"], 600, &scope)
            .await;
        got.sort();
        let mut want = scope.clone();
        want.sort();
        assert_eq!(got, want);

        // A scoped id with no samples drops out (intersection, not union).
        let stranger = NodeId::new().as_uuid();
        let got = store
            .fresh_node_ids_scoped(&["icmp_rtt_ms"], 600, &[stranger])
            .await;
        assert!(got.is_empty());

        // Empty scope short-circuits to empty (no fleet scan).
        assert!(store
            .fresh_node_ids_scoped(&["icmp_rtt_ms"], 600, &[])
            .await
            .is_empty());
    }

    #[tokio::test]
    async fn a_monitor_that_is_never_pinged_still_counts_as_reporting() {
        // ADR-059, the shipped defect: fleet coverage asked the whole inventory about `icmp_rtt_ms`,
        // so a URL monitor, a DNS monitor and a Meraki device — none of which is ever pinged — read
        // as silent however well they were working. Three of four kinds, permanently.
        use yagra_bus::{CheckOutcome, Sample};
        use yagra_common::NodeKind;
        let store = InMemorySink::default();
        let mut ids = Vec::new();
        for kind in NodeKind::ALL {
            let node = NodeId::new();
            let result = PollResult {
                samples: vec![Sample::gauge(kind.liveness_metric(), 1.0)],
                ..PollResult::new(Uuid::nil(), node, 0, CheckOutcome::Reachable)
            };
            MetricStore::write(&store, &result).await;
            ids.push(node.as_uuid());
        }

        let mut got = MetricStore::fresh_node_ids(&store, &NodeKind::LIVENESS_METRICS, 600).await;
        got.sort();
        ids.sort();
        assert_eq!(got, ids, "every kind's monitor must count as fresh");

        // And the old question still gives the old answer: ICMP alone sees only the device.
        let icmp_only = MetricStore::fresh_node_ids(&store, &["icmp_rtt_ms"], 600).await;
        assert_eq!(icmp_only.len(), 1, "the regression this test pins");
    }

    #[test]
    fn the_freshness_selector_names_every_liveness_metric_in_one_query() {
        // The union is served by one `__name__` matcher rather than four round-trips. Pin the
        // string: only a real VictoriaMetrics can confirm it *matches*, but nothing else in the
        // suite would notice the selector losing a metric or arriving unquoted.
        use yagra_common::NodeKind;
        let sel = name_selector(&NodeKind::LIVENESS_METRICS);
        assert_eq!(
            sel,
            "__name__=~\"wlan_ap_up|meraki_device_up|cloud_device_up|http_up|dns_up|icmp_rtt_ms\""
        );
        assert_eq!(
            format!("last_over_time({{{sel}}}[600s])"),
            "last_over_time({__name__=~\"wlan_ap_up|meraki_device_up|cloud_device_up|http_up|dns_up|icmp_rtt_ms\"}[600s])"
        );
    }

    #[test]
    fn a_metric_name_cannot_leave_the_freshness_selector() {
        // A quote would end the matcher and a bare `|` or `.*` would widen it.
        assert_eq!(
            name_selector(&[r#"x"} or up{a=""#]),
            r#"__name__=~"x\"\\} or up\\{a=\"""#
        );
        assert_eq!(name_selector(&["a|.*"]), r#"__name__=~"a\\|\\.\\*""#);
        assert_eq!(name_selector(&["ns:cpu_5m"]), r#"__name__=~"ns:cpu_5m""#);
    }

    #[test]
    fn repeated_ids_collapse_so_coverage_cannot_exceed_the_inventory() {
        // One node with several liveness series returns one result row per series.
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert_eq!(dedup_ids([a, b, a, a].into_iter()), vec![a, b]);
    }
    // ── ADR-076 increment 6c: naming the nodes the rules cover ──────────────────────────────

    #[test]
    fn the_candidate_query_names_the_scoped_nodes_and_nothing_else_changes() {
        // A string regression, because this query is assembled by `format!` and nothing else
        // checks what VictoriaMetrics is actually asked. Since ADR-167 the fleet-wide form reads a
        // Meraki switch port's gauge beside the counter; on a deployment with none it answers what
        // the counter alone did.
        let fleet = interface_candidates_query(InterfaceTopMetric::InBps, 900_000_000.0, "", 300);
        assert_eq!(
            fleet,
            format!("max by (node,ifindex) (last_over_time(({IN_300})[1800s:300s])) >= 900000000")
        );

        let a = Uuid::nil();
        let sel = candidate_selectors(&[a], InterfaceTopMetric::InBps)
            .expect("one node fits in one batch");
        assert_eq!(sel.len(), 1);
        let scoped = interface_candidates_query(InterfaceTopMetric::InBps, 0.0, &sel[0], 300);
        // The selector sits on the SERIES, inside `rate()` and `last_over_time()`. Outside them,
        // VictoriaMetrics would evaluate every series first and filter after — the exact cost this
        // exists to remove.
        assert!(
            scoped.contains(&format!("rate(if_hc_in_octets{{node=~\"{a}\"}}[300s])")),
            "selector must be inside rate(): {scoped}"
        );
        assert!(
            scoped.contains(&format!(
                "last_over_time(meraki_port_in_bps{{node=~\"{a}\"}}[1800s])"
            )),
            "selector must be inside last_over_time(): {scoped}"
        );
        assert!(!scoped.contains("rate(if_hc_in_octets[300s])"));

        // Throughput names four series, and every one must carry the selector — missing one would
        // query the whole fleet for part of the expression and silently undo the narrowing.
        let all = interface_candidates_query(InterfaceTopMetric::Throughput, 0.0, &sel[0], 300);
        assert_eq!(
            all.matches("node=~").count(),
            4,
            "every series needs the selector: {all}"
        );
    }

    #[test]
    fn selectors_are_split_at_the_byte_budget_not_at_a_node_count() {
        for metric in InterfaceTopMetric::ALL {
            let per_batch = candidate_max_selector_bytes(metric) / NODE_ID_SELECTOR_BYTES;
            let ids: Vec<Uuid> = (0..per_batch as u128).map(Uuid::from_u128).collect();

            // Exactly one batch's worth is one batch.
            let one = candidate_selectors(&ids, metric).expect("within the cap");
            assert_eq!(one.len(), 1, "{metric:?}");
            // 🚨 And it really fits: the whole query must stay under the server's limit, which
            // VictoriaMetrics reports as `-search.maxQueryLen=16384` (measured 2026-08-20 — 500
            // nodes is refused with a 422). This is the assertion that would catch someone raising
            // the budget past what the server accepts, for every dimension.
            let q = interface_candidates_query(metric, 0.0, &one[0], 300);
            assert!(
                q.len() < VM_MAX_QUERY_LEN,
                "{metric:?}: query is {} bytes, over the server's {VM_MAX_QUERY_LEN}",
                q.len()
            );

            // One more node is one more batch.
            let mut plus = ids.clone();
            plus.push(Uuid::from_u128(u128::MAX));
            assert_eq!(
                candidate_selectors(&plus, metric)
                    .expect("still within the cap")
                    .len(),
                2
            );

            // Every id lands in exactly one batch — batches must partition, not overlap, or a port
            // would be observed twice in one tick.
            let joined: String = candidate_selectors(&plus, metric).unwrap().join("");
            for id in &plus {
                assert_eq!(
                    joined.matches(&id.to_string()).count(),
                    1,
                    "{id} must appear in exactly one batch"
                );
            }
        }
    }

    #[test]
    fn no_expression_repeats_the_selector_more_than_the_budget_assumes() {
        // The budget is divided by `selector_repeats`; if a dimension's expression names more series
        // than that says, every batch silently grows past what the server accepts and the whole
        // tick starts being refused. Equality, not a bound, so an answer that is stale-high —
        // throwing budget away — fails too. Checked over `ALL`, so a new variant has to face it.
        for m in InterfaceTopMetric::ALL {
            let n = interface_expr_scoped(m, "{SELECTOR}", 300)
                .matches("{SELECTOR}")
                .count();
            assert_eq!(
                n,
                selector_repeats(m),
                "{m:?} writes the selector {n} times"
            );
        }
    }

    #[test]
    fn too_many_nodes_to_batch_asks_for_the_whole_fleet_instead() {
        // The give-up case: past the batch cap the caller falls back to one fleet-wide query
        // rather than issuing an unbounded number of them.
        let metric = InterfaceTopMetric::InBps;
        let per_batch = candidate_max_selector_bytes(metric) / NODE_ID_SELECTOR_BYTES;
        let too_many: Vec<Uuid> = (0..(per_batch * CANDIDATE_MAX_BATCHES + 1) as u128)
            .map(Uuid::from_u128)
            .collect();
        assert!(candidate_selectors(&too_many, metric).is_none());

        // ...and one node under the cap still narrows. A test that only proves the refusal would
        // pass just as well if `candidate_selectors` returned `None` for everything.
        let just_under: Vec<Uuid> = (0..(per_batch * CANDIDATE_MAX_BATCHES) as u128)
            .map(Uuid::from_u128)
            .collect();
        assert_eq!(
            candidate_selectors(&just_under, metric)
                .expect("exactly at the cap must still narrow")
                .len(),
            CANDIDATE_MAX_BATCHES
        );
    }

    /// The ids a query's `node=~"…"` matcher names, in order.
    fn ids_named_in(query: &str) -> Vec<Uuid> {
        let Some((_, rest)) = query.split_once("node=~\"") else {
            return Vec::new();
        };
        rest.split('"')
            .next()
            .unwrap_or_default()
            .split('|')
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect()
    }

    #[test]
    fn every_freshness_query_fits_the_server_and_names_each_node_once() {
        // The real caller's metric list, because the name selector is part of the length.
        let metrics = yagra_common::NodeKind::LIVENESS_METRICS;
        let per_query = FRESH_MAX_SELECTOR_BYTES / NODE_ID_SELECTOR_BYTES;
        let mut inspected = 0;
        // 500 is the node list's largest page — the size that was refused as one query.
        for n in [0, 1, per_query, per_query + 1, 500, 5_000] {
            let scope: Vec<Uuid> = (0..n as u128)
                .map(|i| Uuid::from_u128(u128::MAX - i))
                .collect();
            let queries = fresh_scoped_queries(&metrics, 600, &scope);
            assert_eq!(queries.len(), n.div_ceil(per_query), "{n} nodes");
            for q in &queries {
                assert!(
                    q.len() < VM_MAX_QUERY_LEN,
                    "{n} nodes: a query is {} bytes, over the server's {VM_MAX_QUERY_LEN}",
                    q.len()
                );
                inspected += 1;
            }
            // Every node exactly once, in order: a node left out reads `unknown`, and one named
            // twice would be a batch overlapping another.
            let named: Vec<Uuid> = queries.iter().flat_map(|q| ids_named_in(q)).collect();
            assert_eq!(named, scope, "{n} nodes");
        }
        assert!(
            inspected > 25,
            "the length check looked at {inspected} queries"
        );

        // A scope that fits is one query, spelled exactly as it was before the split.
        let one = Uuid::from_u128(7);
        assert_eq!(
            fresh_scoped_queries(&["icmp_rtt_ms"], 600, &[one]),
            [format!(
                "last_over_time({{__name__=~\"icmp_rtt_ms\",node=~\"{one}\"}}[600s])"
            )]
        );
    }

    #[test]
    fn every_offset_rows_query_fits_the_server_and_names_each_node_once() {
        // The longest metric the folder question reads, because the name is part of the length.
        let metric = "cisco_cpu_mem_used";
        let per_query = FRESH_MAX_SELECTOR_BYTES / NODE_ID_SELECTOR_BYTES;
        // 2,000 is the folder question's own ceiling (ADR-251 decision 13).
        for n in [0, 1, per_query + 1, 2_000] {
            let nodes: Vec<Uuid> = (0..n as u128).map(Uuid::from_u128).collect();
            let queries = rows_at_offset_queries(metric, &nodes, 604_800);
            assert_eq!(queries.len(), n.div_ceil(per_query), "{n} nodes");
            for q in &queries {
                assert!(q.len() < VM_MAX_QUERY_LEN, "{n} nodes: {} bytes", q.len());
                assert!(q.ends_with("[3600s] offset 604800s)"), "{q}");
            }
            let named: Vec<Uuid> = queries.iter().flat_map(|q| ids_named_in(q)).collect();
            assert_eq!(named, nodes, "{n} nodes");
        }
        let one = Uuid::from_u128(7);
        assert_eq!(
            rows_at_offset_queries("huawei_mem_usage", &[one], 0),
            [format!(
                "last_over_time(huawei_mem_usage{{node=~\"{one}\"}}[3600s])"
            )],
            "now has no offset"
        );
    }

    /// A VictoriaMetrics stand-in that refuses what the real one refuses — a query longer than
    /// `-search.maxQueryLen` — and answers every node a query names as fresh. It also refuses any
    /// query that names `poisoned`, to fail one batch and no other. Returns its base URL and how
    /// many queries it was asked.
    async fn length_limited_vm(
        poisoned: Option<Uuid>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use axum::extract::Query;
        use axum::http::StatusCode;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = asked.clone();
        let app = axum::Router::new().route(
            "/api/v1/query",
            axum::routing::get(
                move |Query(params): Query<std::collections::HashMap<String, String>>| {
                    let counter = counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        let query = params.get("query").cloned().unwrap_or_default();
                        let refuse = |error: &str| {
                            (
                                StatusCode::UNPROCESSABLE_ENTITY,
                                axum::Json(serde_json::json!({
                                    "status": "error", "errorType": "422", "error": error
                                })),
                            )
                        };
                        if query.len() > VM_MAX_QUERY_LEN {
                            // The body the real server sends (measured 2026-08-20).
                            return refuse(
                                "too long query; mustn't exceed -search.maxQueryLen=16384",
                            );
                        }
                        if poisoned.is_some_and(|p| query.contains(&p.to_string())) {
                            return refuse("injected");
                        }
                        let result: Vec<serde_json::Value> = ids_named_in(&query)
                            .into_iter()
                            .map(|id| {
                                serde_json::json!({
                                    "metric": { "__name__": "icmp_rtt_ms", "node": id.to_string() },
                                    "value": [0, "1"]
                                })
                            })
                            .collect();
                        (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({
                                "status": "success",
                                "data": { "resultType": "vector", "result": result }
                            })),
                        )
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        (format!("http://{addr}"), asked)
    }

    #[tokio::test]
    async fn a_page_too_long_for_one_query_still_reads_fresh() {
        // The shipped defect (2026-09-23): 500 ids was one 18.6 kB query, the server refused it,
        // and a whole page of the node list read `unknown` beside detail pages saying `ok`.
        let (base, asked) = length_limited_vm(None).await;
        let store = VmStore::new(base);
        let page: Vec<Uuid> = (1..=500u128).map(Uuid::from_u128).collect();
        let mut got = store
            .fresh_node_ids_scoped(&yagra_common::NodeKind::LIVENESS_METRICS, 600, &page)
            .await;
        got.sort();
        assert_eq!(got, page);
        assert!(
            asked.load(std::sync::atomic::Ordering::SeqCst) > 1,
            "a page this size cannot have been asked as one query"
        );
    }

    #[tokio::test]
    async fn one_refused_batch_costs_only_its_own_nodes() {
        let per_query = FRESH_MAX_SELECTOR_BYTES / NODE_ID_SELECTOR_BYTES;
        let page: Vec<Uuid> = (1..=500u128).map(Uuid::from_u128).collect();
        let (base, _) = length_limited_vm(Some(page[0])).await;
        let store = VmStore::new(base);
        let mut got = store
            .fresh_node_ids_scoped(&["icmp_rtt_ms"], 600, &page)
            .await;
        got.sort();
        // Not empty: the batches that answered are kept. Not the whole page either: the refused
        // batch's nodes are not fresh, which is `unknown` on a screen and closes nothing.
        assert_eq!(got, page[per_query..]);
    }

    #[tokio::test]
    async fn one_fleet_wide_freshness_answer_serves_the_next_caller_and_a_refusal_does_not() {
        use std::sync::atomic::Ordering::SeqCst;
        let (base, asked) = length_limited_vm(None).await;
        let store = VmStore::new(base);
        store.fresh_node_ids(&["icmp_rtt_ms"], 600).await;
        store.fresh_node_ids(&["icmp_rtt_ms"], 600).await;
        assert_eq!(asked.load(SeqCst), 1);
        // Another question is not answered with this one's answer.
        store.fresh_node_ids(&["http_up"], 600).await;
        assert_eq!(asked.load(SeqCst), 2);

        // Too long for the server, so it is refused, and asked again.
        let long = "m".repeat(VM_MAX_QUERY_LEN);
        store.fresh_node_ids(&[&long], 600).await;
        store.fresh_node_ids(&[&long], 600).await;
        assert_eq!(asked.load(SeqCst), 4);
    }

    /// A VictoriaMetrics stand-in that gives every request the same reply, whatever the path.
    async fn canned_vm(status: u16, body: &'static str) -> String {
        let reply = move || async move {
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                body,
            )
        };
        let app = axum::Router::new().fallback(reply);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        format!("http://{addr}")
    }

    /// What every read folds "no answer" into. None of them may turn it into a value.
    async fn assert_every_read_answers_nothing(store: &VmStore) {
        let key = SeriesKey::node(NodeId::from(Uuid::nil()), "icmp_rtt_ms");
        assert_eq!(store.latest(&key).await, None);
        assert_eq!(store.aggregate_latest(&key).await, None);
        assert!(MetricStore::range(store, &key, 0, 60, 15).await.is_empty());
        assert!(store
            .top_nodes("icmp_rtt_ms", TopAgg::Now, 5)
            .await
            .is_empty());
        assert!(store
            .top_interfaces(InterfaceTopMetric::Throughput, TopAgg::Now, 5)
            .await
            .is_empty());
        assert!(store
            .interface_delta(DeltaDirection::Up, 300, 5)
            .await
            .is_empty());
        assert!(store.series_rows("cpu_pct", None, 600).await.is_empty());
        assert!(store.node_series(Uuid::nil(), 600).await.is_empty());
        assert!(store.fresh_node_ids(&["icmp_rtt_ms"], 600).await.is_empty());
        // The one read whose "no answer" is not "empty": an absent port reads as below its bound.
        assert_eq!(
            store
                .interface_candidates(InterfaceTopMetric::Throughput, 1.0, None)
                .await,
            None
        );
    }

    #[tokio::test]
    async fn a_refused_read_is_no_answer_and_says_why() {
        // The body VictoriaMetrics sends for a query it will not run: it parses, and it has no
        // `result`. Eleven reads used to take that for "nothing matched".
        let store = VmStore::new(
            canned_vm(
                422,
                r#"{"status":"error","errorType":"422","error":"too long query"}"#,
            )
            .await,
        );
        match store.read_instant("test", "up".into()).await {
            Err(VmReadError::Refused { status, reason }) => {
                assert_eq!(status.as_u16(), 422);
                assert!(reason.contains("too long query"), "{reason}");
            }
            other => panic!("a 422 must be a refusal, got {other:?}"),
        }
        assert_every_read_answers_nothing(&store).await;
    }

    #[tokio::test]
    async fn a_200_that_reports_an_error_in_its_body_is_no_answer() {
        let store = VmStore::new(canned_vm(200, r#"{"status":"error","error":"boom"}"#).await);
        assert!(matches!(
            store.read_instant("test", "up".into()).await,
            Err(VmReadError::Envelope)
        ));
        assert_every_read_answers_nothing(&store).await;
    }

    #[tokio::test]
    async fn a_200_that_is_not_json_is_no_answer() {
        let store = VmStore::new(canned_vm(200, "<html>a proxy's error page</html>").await);
        assert!(matches!(
            store.read_instant("test", "up".into()).await,
            Err(VmReadError::NotJson(_))
        ));
        assert_every_read_answers_nothing(&store).await;
    }

    #[tokio::test]
    async fn a_server_that_is_not_there_is_no_answer() {
        // Bind, note the port, and let go of it: nothing is listening there now.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let store = VmStore::new(format!("http://{addr}"));
        assert!(matches!(
            store.read_instant("test", "up".into()).await,
            Err(VmReadError::Transport(_))
        ));
        assert_every_read_answers_nothing(&store).await;
    }

    #[tokio::test]
    async fn an_answer_with_no_series_is_an_answer() {
        // The accept side: a healthy, empty reply must not be mistaken for a refusal — for the
        // candidate read that is the difference between "nothing is busy" and "nobody knows".
        let store = VmStore::new(
            canned_vm(
                200,
                r#"{"status":"success","data":{"resultType":"vector","result":[]}}"#,
            )
            .await,
        );
        assert!(store.read_instant("test", "up".into()).await.is_ok());
        assert_eq!(
            store
                .interface_candidates(InterfaceTopMetric::Throughput, 1.0, None)
                .await,
            Some(Vec::new())
        );
    }

    #[tokio::test]
    async fn an_import_is_judged_on_its_status() {
        let taken = VmStore::new(canned_vm(204, "").await);
        assert!(taken.post_import("test", "m 1\n".into()).await);
        let refused = VmStore::new(canned_vm(400, "cannot parse").await);
        assert!(!refused.post_import("test", "m 1\n".into()).await);
    }

    /// ADR-184: each VictoriaMetrics endpoint is spelled once, and one function judges a reply.
    ///
    /// Fifteen call sites used to build their own URL and thirteen judged their own reply, two of
    /// them correctly. A sixteenth would compile, run, and read a refusal as an empty fleet.
    #[test]
    fn every_victoriametrics_url_is_built_once() {
        let src = crate::module_source::code_no_comments("src/tsdb", "store");
        for endpoint in ["query", "query_range", "series", "import/prometheus"] {
            // Closed by the quote that ends the literal, so `query` does not match `query_range`.
            let needle = format!("/api/v1/{endpoint}\"");
            assert_eq!(
                src.matches(&needle).count(),
                1,
                "`{needle}` must be spelled in exactly one place — the helper that owns it"
            );
        }
        let judged = format!(".json::<{}>()", "serde_json::Value");
        assert_eq!(
            src.matches(&judged).count(),
            1,
            "a reply is decoded in exactly one place, after its status has been read"
        );
        // The floor: the reads this file is known to make were found going through the helper, so
        // the counts above were taken over the real module and not over an empty string.
        let reads = src.matches(&format!(".{}(", "read_instant")).count();
        assert!(reads >= 9, "only {reads} instant reads found in store.rs");
    }
}
