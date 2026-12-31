// SPDX-License-Identifier: AGPL-3.0-only
//! What happens to a poll result after it arrives on the bus (ADR-025).
//!
//! One logical consumer drains `yagra.results`, matches each result **in memory and
//! synchronously** — `AlertManager::observe` does no I/O — and then *hands off* every kind of
//! persistence over a bounded channel: samples to the VictoriaMetrics writers, interface and
//! identity metadata to the PostgreSQL writer, alert transitions to the same writer with an inline
//! fallback. The matcher never blocks on a store, which is what keeps a slow database from
//! becoming a slow poller.
//!
//! Lived in `main.rs` until ADR-090; none of it is part of booting.
//!
//! ## The three tiers, and why they shed differently
//!
//! | queue | on overload | why |
//! |---|---|---|
//! | metrics → VM | sheds the newest | a lost sample is a gap; the next poll refills the series |
//! | metadata → PG | sheds the newest | re-emitted every poll, so it is self-healing |
//! | history → PG | **never sheds** — writes inline instead | the audit trail, and fire→resolve order |
//!
//! ⚠️ **The backfill consumer must never run alert evaluation.** Store-and-forward replays a remote
//! site's buffered results at their original timestamps; feeding those to the matcher would re-fire
//! every dwell-based alert as a flood. It therefore reaches the VM and metadata writers only, and
//! that is the property [`consume_results_backfill`]'s own test pins.
//!
//! ⚠️ **Both consumers admit a result before anything reads its samples** (ADR-156). A vendor's
//! "no reading" placeholder is taken out by [`NoReadingHandle::admit`], and the functions below take
//! the [`Admitted`] it returns, so neither path can store or judge a placeholder as a value. The
//! live path hands the placeholders to the engine as evidence; the backfill path drops them.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt};
use uuid::Uuid;
use yagra_alert::Alert;
use yagra_bus::PollResult;
use yagra_telemetry::CancellationToken;

use tokio::sync::mpsc::error::TrySendError;

use crate::alerts::history::AlertHistoryStore;
use crate::alerts::AlertManager;
use crate::discover::arp;
use crate::fleet::coordinator::Coordinator;
use crate::monitors::dns_check;
use crate::scheduler;
use crate::topology::wireless_fanout::{ApFanout, Replay};
use crate::topology::{l3, l3_routing};
use crate::tsdb::store::MetricStore;
use yagra_alert::no_reading::{Admitted, NoReadingHandle};
use yagra_base::neighbors;
use yagra_base::repo::{self, NodeRepo};

/// Bounded queue between the single result matcher and each async batch persist writer (ADR-025,
/// mirroring the event pipeline's ADR-024 split). Like events, sustained overload sheds the newest
/// record rather than blocking the matcher or growing memory unbounded.
///
/// The default for all three tiers, and **the metrics tier is the only one an operator can
/// override** ([`result_queue_cap`]). That is deliberate rather than tidy: the stall this bound was
/// measured against is a VictoriaMetrics one (ADR-110 Increment 5), and widening the metadata and
/// history queues on the same evidence would be changing something nobody has measured.
pub(crate) const RESULT_PERSIST_CHANNEL_CAP: usize = 8192;
/// What the **metrics** tier defaults to, which is twice the bound above (ADR-110 Increment 5).
///
/// **Measured, not chosen.** On the load rig at 2,500 results/s against 50,000 nodes x 24 ports,
/// two runs of the same load differed only in how much VictoriaMetrics had already been asked to
/// hold. The first ran with the queue 13% full and shed nothing. The second — same box, same
/// snapshot, same rate, one run's worth of extra data in the store — pinned the queue at its cap
/// and shed 15,800 results, while `yagra_vm_backlog_needed_high_water` said an unbounded queue
/// would have reached **16,396**. So the shortfall was a factor of two, and this is that factor.
///
/// ⚠️ **The cost is linear and it is not small**: at 24 ports a queued result is about 21 KB, so
/// the extra 8,192 slots are ~170 MB of worst-case resident memory. A deployment that never fills
/// the first half never allocates the second, so a small one is unaffected.
///
/// 🚨 **This buys seconds, not immunity.** The thing being ridden out is a VictoriaMetrics that
/// cannot keep up; a stall long enough will exhaust any bound. The measurement that matters on a
/// given deployment is its own `yagra_vm_backlog_needed_high_water`, which is why the operator can
/// override this.
const METRICS_QUEUE_CAP_DEFAULT: usize = 16_384;
/// Most the metrics tier's queue may be set to, however large a number an operator types.
///
/// At 24 ports a queued result is ~21 KB, so this ceiling is already ~2.7 GB of worst-case
/// resident memory — far past any measurement, and past the point where a bigger queue is a better
/// answer than a bigger VictoriaMetrics. A request above it is clamped **and logged**.
const RESULT_QUEUE_CAP_MAX: usize = 131_072;
/// Largest batch a result persist writer flushes at once (PG param ceiling: history is 11 cols/row,
/// well under 65535 at this cap; interface/identity use array `unnest`, unbounded by params).
const RESULT_PERSIST_BATCH_MAX: usize = 500;
/// Max poll results whose samples one VictoriaMetrics bulk import POST coalesces.
const VM_BATCH_MAX_RESULTS: usize = 200;
/// Bounded VM spill: batches that failed every retry are held here and retried on the next flush,
/// so a brief VM hiccup rides through. Capped so a *sustained* outage sheds the oldest batch rather
/// than growing memory (best-effort tier, ADR-025 — a shed metric never loses an alert).
const VM_SPILL_MAX_BATCHES: usize = 64;
/// Retry attempts for a VM bulk POST before it spills.
const VM_WRITE_RETRIES: usize = 2;
/// How long a writer waits for its batch to fill before posting a partial one.
///
/// **A bulk import costs about 2 ms before it carries any data at all** (measured at 50,000 nodes
/// x 24 ports: fitting post time against body size across two runs gives ~2.2 ms fixed plus
/// ~8.3 ms/MB). Draining only what is already queued makes that fixed cost dominate — one writer
/// averaged 4,410 samples per POST and four averaged **656**, against a cap of 52,800, and 82% of
/// the four writers' total post time went on per-request overhead rather than on data. Sharding
/// without this shrinks the batches by exactly the factor it multiplies the writers, which is why
/// the split alone did not move the ceiling.
///
/// 100 ms is chosen against the two things it trades between: long enough to collect tens of
/// results per writer at fleet rates, and irrelevant beside a poll interval of 30 s or more.
/// It delays *writing* a sample, never its timestamp — an exposition line carries the poll's own
/// at_unix_ms, so a lingered batch lands at the same place in the series.
const VM_BATCH_LINGER: std::time::Duration = std::time::Duration::from_millis(100);
/// Most VictoriaMetrics writer tasks the metrics tier will run, however many cores it is given
/// or an operator asks for. Past this the per-shard bounds below get small enough that batch
/// coalescing degrades — each shard sees 1/N of the stream, so it takes N times as long to fill
/// a batch — and four already covers a machine whose `run_vm_writer` was the constraint.
const VM_WRITERS_MAX: usize = 4;

/// How many writer tasks to run: `YAGRA_VM_WRITERS` if set, otherwise one per core up to
/// [`VM_WRITERS_MAX`]. A request above the cap is clamped **and logged** — silently ignoring a
/// number an operator typed is worse than refusing it.
fn vm_writer_count() -> usize {
    writer_count_from(
        yagra_common::env::nonempty("YAGRA_VM_WRITERS")
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0),
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
    )
}

/// The decision itself, separated from where its two inputs come from so it can be tested: reading
/// `YAGRA_VM_WRITERS` is a process-global mutation that parallel tests cannot do safely.
fn writer_count_from(requested: Option<usize>, cores: usize) -> usize {
    match requested {
        Some(n) if n > VM_WRITERS_MAX => {
            tracing::warn!(
                requested = n,
                max = VM_WRITERS_MAX,
                "YAGRA_VM_WRITERS above the cap; using the cap"
            );
            VM_WRITERS_MAX
        }
        Some(n) => n,
        None => cores.clamp(1, VM_WRITERS_MAX),
    }
}

/// How large the metrics tier's queue is in total: `YAGRA_RESULT_QUEUE_CAP` if an operator set it,
/// otherwise [`RESULT_PERSIST_CHANNEL_CAP`].
///
/// Read once, at startup, beside the writer count — the two are one decision (the total is divided
/// among the writers) and reading them apart is how they would come to disagree.
fn result_queue_cap() -> usize {
    queue_cap_from(
        yagra_common::env::nonempty("YAGRA_RESULT_QUEUE_CAP")
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0),
    )
}

/// The decision itself, separated from where its input comes from so it can be tested: reading an
/// environment variable is a process-global mutation that parallel tests cannot do safely.
fn queue_cap_from(requested: Option<usize>) -> usize {
    match requested {
        Some(n) if n > RESULT_QUEUE_CAP_MAX => {
            tracing::warn!(
                requested = n,
                max = RESULT_QUEUE_CAP_MAX,
                "YAGRA_RESULT_QUEUE_CAP above the cap; using the cap"
            );
            RESULT_QUEUE_CAP_MAX
        }
        Some(n) => n,
        None => METRICS_QUEUE_CAP_DEFAULT,
    }
}

/// One shard's share of the metrics queue. **The tier's total is what is bounded, not each
/// shard's**: at 24 ports a queued result is ~21 KB, so giving every shard the full cap would
/// multiply the tier's worst-case memory by the writer count. Dividing keeps `N = 1` identical
/// to the single-writer design, byte for byte.
///
/// **The total stopped being a constant in ADR-110 Increment 5.** Dividing is still right — the
/// reason above did not change — but 8,192 was chosen before anyone had measured what a
/// VictoriaMetrics stall costs, and it turns out to be the number that decides how much of one a
/// deployment rides out. So the total is [`result_queue_cap`]: [`METRICS_QUEUE_CAP_DEFAULT`]
/// unless an operator has read `yagra_vm_backlog_needed_high_water` on their own box and chosen.
/// What a larger total buys is seconds of stall; what it costs is resident memory, linearly.
const fn per_shard_channel_cap(total: usize, shards: usize) -> usize {
    let n = total / shards;
    if n == 0 {
        1
    } else {
        n
    }
}

/// One shard's share of the spill, for the same reason and with the same arithmetic. A spilled
/// batch is the expensive one — up to 200 results — so this is the division that matters most.
const fn per_shard_spill_cap(shards: usize) -> usize {
    let n = VM_SPILL_MAX_BATCHES / shards;
    if n == 0 {
        1
    } else {
        n
    }
}

/// Which writer owns a node's samples.
///
/// Sharding by **node** rather than letting N tasks race one queue is what keeps a series'
/// samples in order: every sample of a series carries that node's id, so one node's batches are
/// always built and posted by the same task, in arrival order. A shared queue would let two
/// batches for the same series be posted concurrently by different tasks.
///
/// The two halves are folded together because the entropy sits in a different half in each id
/// scheme this sees: a v4 UUID is random throughout, while the load rig's ids are a constant
/// namespace tag in the high half and a sequential index in the low one.
fn shard_of(node: yagra_common::NodeId, shards: usize) -> usize {
    if shards <= 1 {
        return 0;
    }
    let v = node.as_uuid().as_u128();
    ((((v >> 64) as u64) ^ (v as u64)) % shards as u64) as usize
}

/// The metrics tier's sender side: one bounded channel per writer task, picked by node.
///
/// Cloneable and cheap — the matcher and the store-and-forward backfill consumer each hold one,
/// exactly as they held one `Sender` before. The modulus is `txs.len()` rather than a stored
/// count so the routing and the set of live channels cannot disagree.
#[derive(Clone)]
pub(crate) struct VmWriters {
    txs: Arc<[tokio::sync::mpsc::Sender<Arc<PollResult>>]>,
    /// Per-shard backlog bookkeeping, indexed exactly as `txs` is.
    ///
    /// A second array rather than a field on a per-shard struct, for one reason: the writer task
    /// has to reach its own counters, and anything it held that also carried the `Sender` would
    /// keep the channel open forever — `rx.recv()` returns `None` only once every sender is
    /// dropped, which is how a writer learns to shut down. This array holds no sender.
    backlog: Arc<[ShardBacklog]>,
}

/// Where one shard's queue **would** stand if the queue had no bound.
///
/// The cap is what makes a shed invisible: `yagra_result_metrics_persist_dropped_total` says how
/// many results were thrown away, and nothing says **how many slots short the queue was** — which
/// is the only number that can size it. Counting the sheds and adding them to the depth answers
/// that: a result is shed only when the channel is full, so `depth + shed` is exactly where an
/// unbounded queue would have stood.
///
/// The measurement is folded up **per window**, and the window is a stretch of time, not a stretch
/// of backlog (ADR-110 Increment 5).
///
/// 🚨 **The first version folded when the queue was observed empty, and at fleet rates that never
/// happens.** Measured on the load rig at 2,500 results/s: the writer drains, flushes, and by the
/// time it looks, more has arrived — **one fold in 285 seconds**, so the two counters and the
/// warning below were dead in exactly the conditions they exist for, while looking perfectly
/// healthy. A wall-clock window closes whatever the load is doing. Emptying still folds too, so
/// an idle deployment reports promptly rather than waiting out the window.
#[derive(Default)]
struct ShardBacklog {
    /// Results shed by this shard since the current window opened.
    shed_in_window: AtomicUsize,
    /// The largest `depth + shed` this shard has reached since the current window opened.
    peak_in_window: AtomicUsize,
    /// The largest `peak_in_window` ever reached, over the life of the process.
    ///
    /// A gauge that only rises, deliberately: a window's peak is replaced every minute, so a
    /// scrape every 15 s can still miss the one that mattered. **This is the number that sizes the
    /// queue**; the windowed gauge beside it is the one an alert can watch, because it comes down.
    high_water: AtomicUsize,
}

/// How long a backlog window runs before it is folded up and reported.
///
/// One minute, against the two things it trades between: long enough that a periodic
/// VictoriaMetrics stall (~20 s, every 30–60 s when it happens) falls inside a window rather than
/// being split across two, and short enough that the windowed gauge follows an incident rather
/// than describing the whole run.
const BACKLOG_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a shard's backlog window should be folded now.
///
/// Separated from the writer loop so both halves can be tested: the second one is the half that
/// was missing, and its absence was invisible to a test in which the queue does empty.
fn window_is_due(queue_empty: bool, elapsed: std::time::Duration) -> bool {
    queue_empty || elapsed >= BACKLOG_WINDOW
}

impl ShardBacklog {
    /// Record where an unbounded queue would stand right now, and publish it.
    fn observe(&self, shard: usize, estimate: usize) {
        self.peak_in_window.fetch_max(estimate, Ordering::Relaxed);
        let high = self
            .high_water
            .fetch_max(estimate, Ordering::Relaxed)
            .max(estimate);
        metrics::gauge!("yagra_vm_backlog_needed_current", "shard" => shard.to_string())
            .set(estimate as f64);
        metrics::gauge!("yagra_vm_backlog_needed_high_water", "shard" => shard.to_string())
            .set(high as f64);
    }

    /// Fold the current window away: return its peak and what it shed, and start a fresh one.
    fn close_window(&self) -> (usize, usize) {
        let peak = self.peak_in_window.swap(0, Ordering::Relaxed);
        let shed = self.shed_in_window.swap(0, Ordering::Relaxed);
        (peak, shed)
    }
}

/// Hand every counter this module publishes **only when something goes wrong** to the recorder
/// once, at zero.
///
/// 🚨 The Prometheus recorder renders only the keys it has been handed at least once, so a
/// counter that is first touched by a failure publishes **no line at all** while nothing is
/// failing — not even a `# TYPE`. Measured on a healthy deployment before this existed: all five
/// of the counters below were absent, which are precisely the five an operator would alert on.
/// "Nothing is wrong" and "this was never wired up" were the same text, and the same bug had
/// already shipped once in the poller (ADR-108 Increment 3).
///
/// ⚠️ **The list is hand-maintained, and nothing derives it.** There is no mechanical way to tell a
/// failure counter from an ordinary one, so a new one added to this module has to be added here
/// too. The test beside it fails naming the key, which is the only reminder there is.
fn register_failure_counters_at_zero() {
    metrics::counter!("yagra_result_metrics_persist_dropped_total", "reason" => "channel_full")
        .increment(0);
    metrics::counter!("yagra_result_meta_persist_dropped_total", "reason" => "channel_full")
        .increment(0);
    metrics::counter!("yagra_result_metrics_persist_dropped_total", "reason" => "writer_gone")
        .increment(0);
    metrics::counter!("yagra_result_meta_persist_dropped_total", "reason" => "writer_gone")
        .increment(0);
    metrics::counter!("yagra_vm_samples_dropped_total", "reason" => "spill_full").increment(0);
    metrics::counter!("yagra_vm_write_retries_total").increment(0);
    metrics::counter!("yagra_result_history_persist_fallback_total").increment(0);
}

/// Fold one finished backlog episode into the counters, and say so in the log when it cost data.
///
/// `cap` is read from the receiver rather than passed in, so it cannot disagree with the channel
/// the episode actually happened on.
fn close_backlog_window(backlog: &ShardBacklog, shard: usize, cap: usize) {
    let (peak, shed) = backlog.close_window();
    let label = shard.to_string();
    metrics::counter!("yagra_vm_backlog_windows_total", "shard" => label.clone()).increment(1);
    // The window's own peak, which — unlike the high-water mark — comes back down, so an alert can
    // be written against it.
    metrics::gauge!("yagra_vm_backlog_needed_window_peak", "shard" => label.clone())
        .set(peak as f64);
    metrics::gauge!("yagra_vm_backlog_needed_current", "shard" => label.clone()).set(0.0);
    if shed > 0 {
        metrics::counter!("yagra_vm_backlog_short_windows_total", "shard" => label).increment(1);
        tracing::warn!(
            shard,
            peak,
            shed,
            cap,
            short_by = peak.saturating_sub(cap),
            "metrics queue ran short while VictoriaMetrics was slow; samples were dropped"
        );
    }
}

impl VmWriters {
    /// Hand one result to its shard, shedding it if that shard is full (best-effort tier,
    /// ADR-025). Publishes the tier's **total** queue depth under the name it has always had:
    /// the per-shard breakdown is a separate metric, because a gauge published under one name
    /// with two different label sets is double-counted by any `sum by()` over it.
    fn try_send(&self, result: &Arc<PollResult>) -> Result<(), TrySendError<Arc<PollResult>>> {
        let shard = shard_of(result.node_id, self.txs.len());
        let tx = &self.txs[shard];
        let sent = tx.try_send(Arc::clone(result));
        // Count the shed first, so the estimate published below already includes this result:
        // the whole point of the number is that a full queue keeps growing on paper.
        let backlog = &self.backlog[shard];
        let shed = if matches!(sent, Err(TrySendError::Full(_))) {
            backlog.shed_in_window.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            backlog.shed_in_window.load(Ordering::Relaxed)
        };
        let depth = tx.max_capacity().saturating_sub(tx.capacity());
        backlog.observe(shard, depth + shed);
        metrics::gauge!("yagra_persist_queue_depth", "stream" => "metrics")
            .set(self.depth() as f64);
        sent
    }

    /// Results queued across every shard.
    fn depth(&self) -> usize {
        self.txs
            .iter()
            .map(|tx| tx.max_capacity().saturating_sub(tx.capacity()))
            .sum()
    }

    /// How many writer tasks this handle feeds.
    #[cfg(test)]
    fn shards(&self) -> usize {
        self.txs.len()
    }

    /// Build a handle over channels the caller already owns, so a test can drain them without
    /// running a writer task.
    #[cfg(test)]
    fn from_senders(txs: Vec<tokio::sync::mpsc::Sender<Arc<PollResult>>>) -> Self {
        let backlog: Vec<ShardBacklog> = (0..txs.len()).map(|_| ShardBacklog::default()).collect();
        Self {
            txs: txs.into(),
            backlog: backlog.into(),
        }
    }

    /// This shard's estimate of where an unbounded queue would stand, for a test that drives
    /// `try_send` directly rather than reading the rendered exposition.
    #[cfg(test)]
    fn backlog_estimate(&self, shard: usize) -> usize {
        self.backlog[shard].peak_in_window.load(Ordering::Relaxed)
    }
}

/// Start the metrics tier's writer tasks and return the handle that feeds them.
///
/// Leader-only, like everything `spawn_result_ingest` starts. The channel count, the per-shard
/// bounds and the spawn live together here rather than at the call site because they are one
/// decision: a cap divided by a number of shards that no longer matches the number of tasks is
/// the whole failure this arrangement has to avoid.
pub(crate) fn start_vm_writers(
    store: Arc<dyn MetricStore>,
    shutdown: CancellationToken,
) -> VmWriters {
    let shards = vm_writer_count();
    let queue_cap = result_queue_cap();
    let channel_cap = per_shard_channel_cap(queue_cap, shards);
    let spill_cap = per_shard_spill_cap(shards);
    // Called from both writer startups rather than one: `increment(0)` twice costs nothing, and
    // which of the two tiers starts first is not something this should depend on.
    register_failure_counters_at_zero();
    let mut txs = Vec::with_capacity(shards);
    // One array, shared by the senders and by every writer task — the counters have to be the same
    // objects on both sides or the estimate is built from half the story.
    let backlog: Arc<[ShardBacklog]> = (0..shards)
        .map(|_| ShardBacklog::default())
        .collect::<Vec<_>>()
        .into();
    for shard in 0..shards {
        let (tx, rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(channel_cap);
        txs.push(tx);
        // Hand every backlog key to the recorder once, at zero. The Prometheus recorder
        // renders only keys it has been handed at least once, so a series that first appears when
        // something goes wrong is **absent** on a healthy deployment — the same text as "wired to a
        // branch that never runs". ADR-108 Increment 3 shipped exactly that bug for a whole year.
        backlog[shard].observe(shard, 0);
        metrics::gauge!("yagra_vm_backlog_needed_window_peak", "shard" => shard.to_string())
            .set(0.0);
        metrics::counter!("yagra_vm_backlog_windows_total", "shard" => shard.to_string())
            .increment(0);
        metrics::counter!("yagra_vm_backlog_short_windows_total", "shard" => shard.to_string())
            .increment(0);
        tokio::spawn(run_vm_writer(
            rx,
            store.clone(),
            shutdown.clone(),
            shard,
            spill_cap,
            Arc::clone(&backlog),
        ));
    }
    tracing::info!(
        shards,
        queue_cap,
        channel_cap,
        spill_cap,
        "VictoriaMetrics writers started"
    );
    VmWriters {
        txs: txs.into(),
        backlog,
    }
}

/// One interface row for the batched metadata upsert (matcher extracts it from the result so the
/// writer re-derives nothing): `(ifindex, if_name, if_alias, if_speed)`.
/// What one poll learned about one interface, before the node id is attached.
///
/// The same struct the repo writes (`repo::InterfaceUpsert`) rather than a local tuple: it holds
/// four `Option<f64>` optical bounds in a row, and a positional form would let a transposed pair
/// paint a receive window around the transmit line with nothing to catch it.
type OwnedIface = repo::InterfaceUpsert;

/// One result's metadata for the async PG writer: discovered interfaces to upsert plus an optional
/// `(vendor, model)` identity classified from `sysDescr`. Shed-able and self-healing — re-emitted on
/// every poll, so a dropped record is re-upserted next cycle.
pub(crate) struct MetaRecord {
    node_id: Uuid,
    /// When the poller read this. Hours ago, in a result it kept through an outage.
    read_at: DateTime<Utc>,
    interfaces: Vec<OwnedIface>,
    /// The model the device named at its OS row's OID (ADR-147 Increment 6), cleaned on this edge.
    /// It beats the model `sysDescr` would give — see [`record_identity`], which turns this record
    /// into the `(vendor, model)` the writer fills.
    hardware_model: Option<String>,
    /// The identity is the poller's light read (ADR-138 Increment 8): it fills the vendor and never
    /// the model — see [`record_identity`].
    identity_partial: bool,
    /// The OS version the device reported on this poll, sanitized again here (ADR-138) — the poller
    /// already caps it, but this is the edge a value from an older or misbehaving poller crosses.
    /// `None` means nothing was read and nothing is written, never "the device has no version".
    os_version: Option<String>,
    /// The version read without its running-patch suffix because the patch table did not answer
    /// (ADR-138 Increment 4), sanitized for the reason `os_version` is. Written only where it cannot
    /// strip a patch already stored — see `NodeRepo::update_os_version_without_patch_batch`.
    os_version_without_patch: Option<String>,
    /// What the device says it is — `sysObjectID` and `sysDescr` as the classification rules will see
    /// them (ADR-140), normalized again here for the reason `os_version` is. Either may be `None`,
    /// and a `None` writes nothing to that column.
    sys_object_id: Option<String>,
    sys_descr: Option<String>,
    /// The `sysName` the device reported, when it is one a node's name may follow (ADR-208) —
    /// `yagra_discovery::sanitize_sys_name` refuses rather than repairs. `None` writes nothing.
    sys_name: Option<String>,
    /// The serial number the device reported (ADR-147), sanitized again here for the reason
    /// `os_version` is. `None` means nothing was read and nothing is written.
    serial_number: Option<String>,
    /// The DNS resolution chain observed on this poll (DNS monitors only, ADR-033). Same tier as
    /// the fields above: poller-returned structured strings that belong in PostgreSQL, never in the
    /// TSDB.
    dns_chain: Option<yagra_common::DnsChain>,
    /// The CDP/LLDP neighbour set observed on this poll (neighbour walks only, ADR-038). Same tier
    /// again. `None` means no set was observed and nothing is written — never "no neighbours".
    neighbors: Option<yagra_common::NeighborSet>,
    /// The interface addresses observed on this poll (L3 walks only, ADR-043). Same tier again.
    /// `None` means no snapshot was observed and nothing is written — never "no addresses".
    l3: Option<yagra_common::L3Snapshot>,
    /// Each switch port's mode and VLANs observed on this poll (ADR-201). Same tier again. `None`
    /// means no complete snapshot arrived and nothing is written — never "no switch ports".
    vlans: Option<yagra_common::VlanSnapshot>,
    /// The ARP/ND cache observed on this poll (ARP walks only, ADR-043 Increment 3). Same tier
    /// again. `None` means no summary was observed and nothing is written — never "no endpoints".
    arp: Option<yagra_common::ArpSummary>,
    /// Every address the same walk resolved, and a switch's MAC address table (ADR-303). `None`
    /// means nothing was read and nothing is written.
    arp_hosts: Option<yagra_common::ArpHosts>,
    fdb: Option<yagra_common::FdbSnapshot>,
    /// The routing adjacency observed on this poll (routing walks only, ADR-043 Increment 4). Same
    /// tier again. `None` means nothing was observed and nothing is written — never "no peers".
    routing: Option<yagra_common::RoutingSnapshot>,
    /// The AP inventory a wireless controller reported on this poll (ADR-064). Same tier again.
    /// `None` means no complete inventory arrived and nothing is written — never "no APs".
    wlan: Option<yagra_common::WlanInventory>,
    /// The vendor-table row names read on this poll (ADR-143), as `(metric, row, name)` and cleaned
    /// again here — the poller already did, but this is the edge a value from an older or
    /// misbehaving poller crosses. Empty means nothing was read and nothing is written, never "these
    /// rows have no names".
    row_names: Vec<(String, i64, String)>,
}

/// One alert-lifecycle transition for the async PG writer's history batch. Never shed — the matcher
/// falls back to an inline write when this channel is full (the audit trail must not be lost).
pub(crate) struct HistoryRecord {
    alert: Alert,
    event: crate::alerts::HistoryEvent,
}

/// What the organizations' collects are recorded on as their results arrive: one record per
/// integration, because Meraki's is kept per lane and tier and a cloud organization's is one read.
#[derive(Clone, Default)]
pub struct OrgCollects {
    pub meraki: Arc<yagra_meraki::MerakiInflight>,
    pub cloud: Arc<yagra_cloud::collect::CloudCollects>,
}

/// Drain poll results off the bus, match them in-memory (single logical consumer), and hand all
/// persistence to the async batch writers over bounded channels (ADR-025). Returns when the stream
/// ends. The matcher does no blocking I/O — `alerts.observe` is synchronous and in-memory, and every
/// persist step is a non-blocking `try_send` (history has an inline fallback).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn consume_results<S>(
    mut results: S,
    no_reading: NoReadingHandle,
    alerts: Arc<AlertManager>,
    notify_tx: tokio::sync::mpsc::Sender<crate::alerts::NotifyAction>,
    vm: VmWriters,
    meta_tx: tokio::sync::mpsc::Sender<MetaRecord>,
    history_tx: tokio::sync::mpsc::Sender<HistoryRecord>,
    history: Arc<AlertHistoryStore>,
    stats: Arc<scheduler::SchedulerStats>,
    org_collects: OrgCollects,
    coordinator: Arc<Coordinator>,
    ap_fanout: Arc<ApFanout>,
    unsaved: Arc<crate::tsdb::config_unsaved::UnsavedCache>,
) where
    S: Stream<Item = PollResult> + Unpin,
{
    use tracing::Instrument as _;
    let mut restarts = crate::tsdb::device_restart::RestartWatch::default();
    while let Some(mut result) = results.next().await {
        // A wireless controller's AP inventory stands for one result per imported AP (ADR-064 B2).
        // Decided here, in arrival order, so the two members of an HA pair are judged one after
        // the other against the same record of who serves each AP. The controller's own result
        // gains what that decision counted — `wlan_controller_aps_missing` (Inc.F, F10) — before
        // it is stored and judged, so a rule on it sees the same view the AP nodes were given.
        let fanned = ap_fanout.fan_out(&result, Replay::Live);
        result.samples.extend(fanned.controller);
        // How long the running configuration has gone unsaved (ADR-222), computed from three
        // readings of this same poll so a threshold rule judges it like any collected metric.
        crate::tsdb::config_unsaved::add_to(&mut result);
        unsaved.add_to(&mut result, chrono::Utc::now());
        // Whether the device restarted since its last poll (ADR-048). A restart already reported
        // is stored and not judged again.
        let unjudged = restarts
            .add_to(&mut result, &alerts)
            .then_some(yagra_common::device_restart::METRIC);
        let aps = fanned.aps;
        // Each AP this inventory spoke about has just been reported, by this controller (ADR-064
        // Inc.G). Noted before the AP's result is judged, so the engine reads it as current when it
        // decides the colour to broadcast. The backfill consumer never notes: an old inventory says
        // nothing about whether anyone is reporting the AP now.
        for ap in &aps {
            alerts.note_report(ap.node_id, result.node_id, ap.at_unix_ms);
        }
        let admitted = no_reading.admit(result);
        // Result-ingest span: child of the poller's poll span (via the result's carried trace
        // context), completing the poll's end-to-end distributed trace. Secret-free fields only.
        let ingest_span = tracing::info_span!(
            "poll.ingest",
            node_id = %admitted.result().node_id,
            job_id = %admitted.result().job_id,
        );
        yagra_telemetry::set_span_parent(&ingest_span, &admitted.result().trace_context);
        async {
            ingest_result(
                admitted,
                unjudged,
                &alerts,
                &notify_tx,
                &vm,
                &meta_tx,
                &history_tx,
                &history,
                &stats,
                &org_collects,
                &coordinator,
            )
            .await;
            // Each AP's result goes through the same door as any other node's: the no-reading
            // filter, the stores, and the alert engine, which is what makes a down AP an alert.
            for ap in aps {
                ingest_result(
                    no_reading.admit(ap),
                    None,
                    &alerts,
                    &notify_tx,
                    &vm,
                    &meta_tx,
                    &history_tx,
                    &history,
                    &stats,
                    &org_collects,
                    &coordinator,
                )
                .await;
            }
        }
        .instrument(ingest_span)
        .await;
    }
    tracing::warn!("result stream ended");
}

/// Drain **backfilled** poll results (store-and-forward replay, Phase 3) and persist only their
/// metrics + interface metadata — **never** alert evaluation. A poller replays a partition's buffered
/// results here on reconnect; core imports them to the TSDB at their original `at_unix_ms` so history
/// fills at true time. Re-running the sample-count dwell machine over a stale burst would re-fire
/// resolved alerts, so the alert/notify/history path is deliberately skipped (the separate subject is
/// what routes them here — see [`yagra_bus::subjects::results_backfill`]). Leader-only, like the live
/// consumer (fan-out subscribe; only the leader ingests). Returns when the stream ends.
pub(crate) async fn consume_results_backfill<S>(
    mut results: S,
    no_reading: NoReadingHandle,
    vm: VmWriters,
    meta_tx: tokio::sync::mpsc::Sender<MetaRecord>,
    ap_fanout: Arc<ApFanout>,
) where
    S: Stream<Item = PollResult> + Unpin,
{
    while let Some(mut result) = results.next().await {
        metrics::counter!("yagra_core_backfill_results_total").increment(1);
        // Stored at its own time like the live path's, so the series has no hole where a site
        // was cut off (ADR-222). Only stored: this path judges nothing.
        crate::tsdb::config_unsaved::add_to(&mut result);
        // A replayed inventory's APs are stored at their own time too — judged against who serves
        // each AP now, and never moving it (ADR-064 B2).
        let aps = ap_fanout.results_for(&result, Replay::Backfill);
        // A replayed placeholder is not stored either — and, arriving hours late, it is not evidence
        // about anything now, so it is dropped rather than handed to an engine this path never has.
        persist_metrics_and_meta(&no_reading.admit(result), &vm, &meta_tx);
        for ap in aps {
            persist_metrics_and_meta(&no_reading.admit(ap), &vm, &meta_tx);
        }
    }
    tracing::warn!("backfill result stream ended");
}

/// Persist a result's observational tiers: metric samples → the VM writer, interface + `sysDescr`
/// identity metadata → the PG writer. Both are best-effort `try_send`s (shed-able, self-healing) and
/// touch **no** alert state, so this runs for backfilled results too (store-and-forward, Phase 3) —
/// the same metrics land at their original timestamp without re-driving the alert machine. Metadata
/// only — names/aliases live in PostgreSQL, joined at query time (ADR-011).
fn persist_metrics_and_meta(
    admitted: &Admitted,
    vm: &VmWriters,
    meta_tx: &tokio::sync::mpsc::Sender<MetaRecord>,
) {
    // Placeholders are already out of `samples` (ADR-156): what reaches the VM writer is readings.
    let result = admitted.result();
    // Metrics → VM writer. Shed-able: alerts are computed in-memory and never read VM back, so a
    // dropped sample never loses an alert (best-effort observational tier, ADR-025).
    if !result.samples.is_empty() {
        match vm.try_send(result) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                metrics::counter!("yagra_result_metrics_persist_dropped_total", "reason" => "channel_full")
                    .increment(1);
            }
            Err(TrySendError::Closed(_)) => writer_gone(
                "yagra_result_metrics_persist_dropped_total",
                &METRICS_WRITER_GONE_LOGGED,
                "metrics",
            ),
        }
    }

    // Interface metadata + `sysDescr` identity → PG meta writer. Shed-able and self-healing (both are
    // re-emitted every poll). `identify()` is cheap in-memory work; only the PG UPDATE is offloaded.
    let interfaces: Vec<OwnedIface> = result
        .interfaces
        .iter()
        .map(|iface| repo::InterfaceUpsert {
            ifindex: i32::try_from(iface.ifindex.0).unwrap_or(i32::MAX),
            if_name: iface.if_name.clone(),
            if_alias: iface.if_alias.clone(),
            if_speed: iface.if_speed,
            // The enum crosses the bus; the DB column holds its token. `as_str()` is the one
            // conversion, and a test pins it to the serde tag so the two cannot drift.
            if_duplex: iface.if_duplex.map(|d| d.as_str().to_owned()),
            if_type: iface.if_type,
            if_media: iface.if_media.clone(),
            transceiver_model: iface.transceiver_model.clone(),
            rx_power_low_dbm: iface.rx_power_low_dbm,
            rx_power_high_dbm: iface.rx_power_high_dbm,
            tx_power_low_dbm: iface.tx_power_low_dbm,
            tx_power_high_dbm: iface.tx_power_high_dbm,
        })
        .collect();
    // The model the device named at its OS row's OID beats one read out of `sysDescr` — an AireOS
    // controller's `sysDescr` is only `Cisco Controller` (ADR-147 Increment 6) - or the members'
    // models out of ENTITY-MIB (Inc.8), whose list needs the model cap rather than the version's.
    let hardware_model = result
        .hardware_model
        .as_deref()
        .and_then(yagra_discovery::serial::sanitize_model);
    let os_version = result
        .os_version
        .as_deref()
        .and_then(yagra_discovery::os_version::sanitize);
    let os_version_without_patch = result
        .os_version_without_patch
        .as_deref()
        .and_then(yagra_discovery::os_version::sanitize);
    // What the device says it is (ADR-140), kept so the classification rules can be re-run on a node
    // that already exists. It rides the identity probe, so it arrives hourly rather than per poll.
    let sys_object_id = result
        .sys_object_id
        .as_deref()
        .and_then(yagra_discovery::normalize_sys_object_id);
    let sys_descr = result
        .sys_descr
        .as_deref()
        .and_then(yagra_discovery::sanitize_sys_descr);
    // And the name the device gives itself (ADR-208), which a node's name may follow.
    let sys_name = result
        .sys_name
        .as_deref()
        .and_then(yagra_discovery::sanitize_sys_name);
    // The serial rides the same identity probe (ADR-147), so it too arrives hourly.
    let serial_number = result
        .serial_number
        .as_deref()
        .and_then(yagra_discovery::serial::sanitize);
    // A DNS chain rides the same shed-able meta tier. Dropping one only defers recording a change
    // by a poll — the next observation re-reports the current chain — so the only thing genuinely
    // lost is a transient change that reverts before the next poll.
    let dns_chain = result.dns_chain.clone();
    // Neighbours ride the same shed-able tier for the same reason: dropping one only defers
    // recording a change by a poll, since the next walk re-reports the current set.
    let neighbors = result.neighbors.clone();
    // Interface addresses ride the same shed-able tier, for the same reason again.
    let l3 = result.l3.clone();
    // And the port VLAN snapshot (ADR-201): re-observed on the next walk, like the addresses.
    let vlans = result.vlans.clone();
    // And the ARP summary, for the fourth time: an endpoint dropped here is re-observed on the next
    // walk, and the endpoint table's `last_seen` simply does not advance in the meantime.
    let arp = result.arp.clone();
    // And what places a host on a port (ADR-303): dropped here, the last tables stand until the next
    // walk, and their read time says how old they are.
    let arp_hosts = result.arp_hosts.clone();
    let fdb = result.fdb.clone();
    // And the routing adjacency, for the fifth time: a snapshot dropped here is re-observed on the
    // next collection, and the stored one simply does not advance in the meantime.
    let routing = result.routing.clone();
    // And a controller's AP inventory (ADR-064): dropped here, the next poll re-reports every AP and
    // the stored list's `last_seen` simply does not advance in the meantime.
    let wlan = result.wlan.clone();
    // Row names ride the same shed-able tier (ADR-143): they are re-read hourly, so a dropped record
    // costs an hour's delay on a name the engine already holds from the result itself.
    // Through the same function the alert engine uses, so the name stored and the name an alert
    // carries are one answer (ADR-143 Inc.2).
    let row_names: Vec<(String, i64, String)> = yagra_bus::RowName::cleaned(&result.row_names)
        .into_iter()
        .map(|n| (n.metric, i64::from(n.row), n.name))
        .collect();
    if !row_names.is_empty()
        || !interfaces.is_empty()
        || hardware_model.is_some()
        || os_version.is_some()
        || os_version_without_patch.is_some()
        || sys_object_id.is_some()
        || sys_descr.is_some()
        || sys_name.is_some()
        || serial_number.is_some()
        || dns_chain.is_some()
        || neighbors.is_some()
        || l3.is_some()
        || vlans.is_some()
        || arp.is_some()
        || arp_hosts.is_some()
        || fdb.is_some()
        || routing.is_some()
        || wlan.is_some()
    {
        let rec = MetaRecord {
            node_id: result.node_id.as_uuid(),
            read_at: DateTime::from_timestamp_millis(result.at_unix_ms).unwrap_or_else(Utc::now),
            interfaces,
            hardware_model,
            identity_partial: result.identity_partial,
            os_version,
            os_version_without_patch,
            sys_object_id,
            sys_descr,
            sys_name,
            serial_number,
            dns_chain,
            neighbors,
            l3,
            vlans,
            arp,
            arp_hosts,
            fdb,
            routing,
            wlan,
            row_names,
        };
        match meta_tx.try_send(rec) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                metrics::counter!("yagra_result_meta_persist_dropped_total", "reason" => "channel_full")
                    .increment(1);
            }
            Err(TrySendError::Closed(_)) => writer_gone(
                "yagra_result_meta_persist_dropped_total",
                &META_WRITER_GONE_LOGGED,
                "metadata",
            ),
        }
    }
}

/// Whether [`writer_gone`] has already logged for the metrics tier.
static METRICS_WRITER_GONE_LOGGED: AtomicBool = AtomicBool::new(false);
/// Whether [`writer_gone`] has already logged for the metadata tier.
static META_WRITER_GONE_LOGGED: AtomicBool = AtomicBool::new(false);

/// A persistence writer's channel is closed, so the task that drained it has ended — during
/// shutdown on purpose, at any other time because it panicked (ADR-158 decision 2).
///
/// 🚨 **This arm used to be `{}`.** A writer that panicked left every later result dropped here,
/// with no counter, no log and nothing on any screen: the store simply stopped getting data. Now it
/// is `reason="writer_gone"` on the tier's dropped counter every time and one error line the first
/// time. Core's tasks are deliberately not restarted — the user decided (2026-09-17) that a core
/// panic is made visible, not recovered from, because a restart loop over a panic that recurs on
/// every start would hide the same fault behind a different symptom.
fn writer_gone(counter: &'static str, logged: &AtomicBool, writer: &'static str) {
    metrics::counter!(counter, "reason" => "writer_gone").increment(1);
    if !logged.swap(true, Ordering::Relaxed) {
        tracing::error!(
            writer,
            "a persistence writer has stopped (expected only at shutdown); results for it are being dropped"
        );
    }
}

/// Clear the collect lane this job holds on the collect's first returning result (all fan-out
/// results share the job id; a no-op for non-Meraki jobs) — and record how the collect ended
/// (ADR-164 decision 18). Memory only — this is the hot path, and deciding belongs to
/// `meraki_health`'s loop.
///
/// A report says so outright, and since decision 36 it is the **first** result a poller publishes, so
/// it is also what releases the flight; the device results after it release nothing and record
/// nothing. A result with no report that released a flight is a poller from before the report
/// existed, whose device results are the only sign the Dashboard answered.
///
/// 🚨 Before decision 36 the report came last, so a current poller's first *device* result took this
/// second arm: it counted as "answered" and reset the tier's run of failures, and the report behind
/// it set it back to one. A read that failed on every collect read as failing once, since the latest.
fn record_collect_outcome(meraki_inflight: &yagra_meraki::MerakiInflight, result: &PollResult) {
    let released = meraki_inflight.complete(result.job_id);
    match (&result.meraki_collect, released) {
        (Some(report), _) => meraki_inflight
            .health
            .record_report(report, result.at_unix_ms),
        (None, Some((org, Some(tier)))) => meraki_inflight.health.record_answered(org, tier),
        (None, _) => {}
    }
}

/// Match one poll result on the single in-memory matcher: count it, attribute provenance, then
/// **hand off** persistence — metrics to the VM writer, interface/identity metadata to the PG writer,
/// alert history to the PG writer (inline fallback if full) — and evaluate alerts synchronously
/// (`alerts.observe`, no I/O). The only blocking await is `notify_tx.send` onto the already-bounded
/// notification queue. Split out of [`consume_results`] so the per-result work is one `.instrument`-able
/// unit. Every persist step is best-effort; only alert evaluation and history are loss-free.
///
/// `unjudged` names a metric whose sample is stored but kept from the alert engine. To the engine it
/// is an absent sample, so it neither opens nor closes anything.
#[allow(clippy::too_many_arguments)]
async fn ingest_result(
    admitted: Admitted,
    unjudged: Option<&str>,
    alerts: &Arc<AlertManager>,
    notify_tx: &tokio::sync::mpsc::Sender<crate::alerts::NotifyAction>,
    vm: &VmWriters,
    meta_tx: &tokio::sync::mpsc::Sender<MetaRecord>,
    history_tx: &tokio::sync::mpsc::Sender<HistoryRecord>,
    history: &Arc<AlertHistoryStore>,
    stats: &Arc<scheduler::SchedulerStats>,
    org_collects: &OrgCollects,
    coordinator: &Arc<Coordinator>,
) {
    let result = admitted.result();
    metrics::counter!("yagra_poll_results_total").increment(1);
    stats.record_result();
    // Attribute the result to its producing poller for the Pollers view (provenance only;
    // `None` from a legacy/central poller is simply not counted).
    if let Some(pid) = &result.poller_id {
        coordinator.record_result(pid);
    }
    record_collect_outcome(&org_collects.meraki, result);
    if let Some(report) = &result.cloud_collect {
        org_collects
            .cloud
            .record_report(result.job_id, report, result.at_unix_ms);
    }

    // End-to-end ingest lag (poll timestamp → matcher entry) — the primary scale health signal.
    if result.at_unix_ms > 0 {
        let now_ms = yagra_common::clock::now_unix_ms();
        metrics::gauge!("yagra_result_ingest_lag_ms")
            .set((now_ms - result.at_unix_ms).max(0) as f64);
    }

    // Metrics → VM writer + interface/identity metadata → PG writer. Shed-able/self-healing and
    // alert-independent, so it's shared with the backfill path (`consume_results_backfill`).
    persist_metrics_and_meta(&admitted, vm, meta_tx);

    // An observational result (the adjacency walks, the media walk, the optical probe — ADR-038)
    // states nothing about the node's reachability. Both ways of pretending otherwise are bugs: an
    // hourly walk that timed out would push `Unreachable` into the dwell window ICMP owns and page
    // someone for a healthy device, while a hard-coded `Reachable` would cancel a genuine outage.
    // The engine itself skips liveness for such a result (`observe_with_no_reading`).
    //
    // Its samples are a separate question, answered by `judge_samples` (ADR-158 A10). This used to
    // be one early return for both, and so every band on an optical light level was stored and
    // never evaluated. A slow walk's count samples still stop here, as `consume_results_backfill`
    // does — persist the observation, touch no alert state. The counters above still run: the
    // result did arrive, from a real poller.
    if result.observational && !result.judge_samples {
        return;
    }

    // Alerts: evaluate synchronously in-memory (never shed — the loss-free matcher core), record each
    // lifecycle transition (batched via `history_tx`, inline fallback), and hand delivery to the
    // notification task (bounded queue) so a slow vendor endpoint can't stall ingest.
    // The row names first (ADR-143): a rule scoped to a row name resolves against them, so the names
    // this result carries must be in the engine before its own samples are judged.
    alerts.record_row_names(result.node_id, &result.row_names);
    // A row whose device answered its placeholder is evidence that the row has no reading — the one
    // thing that may close that row's alert. A row that merely stopped arriving closes nothing
    // (ADR-156 decision 3).
    let judged = match unjudged {
        None => Arc::clone(result),
        Some(metric) => {
            let mut judged = PollResult::clone(result);
            judged.samples.retain(|s| s.metric != metric);
            Arc::new(judged)
        }
    };
    for action in alerts.observe_with_no_reading(&judged, admitted.no_reading()) {
        // Which row an action produces is one rule for the whole crate (ADR-092); what is this
        // path's own is the channel. A roll-up records a row of its own since ADR-270.
        if let Some((alert, event)) = crate::alerts::history_row(&action) {
            enqueue_history(history_tx, history, alert, event).await;
        }
        if notify_tx.send(action).await.is_err() {
            tracing::debug!("notification channel closed (shutdown); dropping delivery");
        }
    }
}

/// Enqueue an alert-history row for the batch writer; if the (never-shed) channel is full, fall back
/// to an inline write so the audit trail is never lost. A brief synchronous stall under a genuine
/// alert flood is acceptable — no-loss is the invariant, never-block is not (ADR-025).
async fn enqueue_history(
    history_tx: &tokio::sync::mpsc::Sender<HistoryRecord>,
    history: &Arc<AlertHistoryStore>,
    alert: &Alert,
    event: crate::alerts::HistoryEvent,
) {
    let rec = HistoryRecord {
        alert: alert.clone(),
        event,
    };
    match history_tx.try_send(rec) {
        Ok(()) => {}
        Err(TrySendError::Full(rec)) => {
            metrics::counter!("yagra_result_history_persist_fallback_total").increment(1);
            if let Err(e) = history.record(&rec.alert, rec.event).await {
                tracing::warn!(error = %e, "inline alert-history fallback write failed");
            }
        }
        Err(TrySendError::Closed(rec)) => {
            // Shutdown (writer gone): still write inline so the transition isn't lost.
            if let Err(e) = history.record(&rec.alert, rec.event).await {
                tracing::debug!(error = %e, "alert-history write on closed channel failed");
            }
        }
    }
}

/// Async VictoriaMetrics batch writer (ADR-025): drains the bounded metrics queue and coalesces many
/// poll results' samples into few bulk import POSTs, off the matcher's hot path. Takes the shutdown
/// token directly (not `spawn_cancellable`) so it can do a best-effort final flush on cancel.
///
/// **How busy this task is** is read from `yagra_vm_import_seconds` (`store.rs`), whose two phases
/// sum to the flush's own cost: while nothing is spilling, that sum over a window *is* this task's
/// occupancy. One task can use one core, so an occupancy near 1.0 means the queue behind it is
/// pinned because this is the constraint — and an occupancy well under 1.0 while the queue is
/// pinned means it is not (ADR-110 Increment 2).
async fn run_vm_writer(
    mut rx: tokio::sync::mpsc::Receiver<Arc<PollResult>>,
    store: Arc<dyn MetricStore>,
    shutdown: CancellationToken,
    shard: usize,
    spill_cap: usize,
    backlog: Arc<[ShardBacklog]>,
) {
    let mut spill: std::collections::VecDeque<Vec<Arc<PollResult>>> =
        std::collections::VecDeque::new();
    let mut buf: Vec<Arc<PollResult>> = Vec::with_capacity(VM_BATCH_MAX_RESULTS);
    // Local to the task rather than shared: one writer owns one shard's window, so there is
    // nothing to synchronise, and `tokio::time::Instant` is what a paused-clock test can move.
    let mut window_opened = tokio::time::Instant::now();
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                while let Ok(r) = rx.try_recv() {
                    buf.push(r);
                    if buf.len() >= VM_BATCH_MAX_RESULTS {
                        flush_vm(&store, &mut buf, &mut spill, spill_cap).await;
                    }
                }
                flush_vm(&store, &mut buf, &mut spill, spill_cap).await;
                break;
            }
            first = rx.recv() => {
                match first {
                    None => { flush_vm(&store, &mut buf, &mut spill, spill_cap).await; break; }
                    Some(r) => {
                        buf.push(r);
                        while buf.len() < VM_BATCH_MAX_RESULTS {
                            match rx.try_recv() {
                                Ok(r) => buf.push(r),
                                Err(_) => break,
                            }
                        }
                        // Then wait, briefly, for the rest of a batch. Without this the writer
                        // posts whatever happened to be queued — 2.5 results at fleet rates — and
                        // pays the fixed per-request cost on each (see VM_BATCH_LINGER).
                        // Cancellable: shutdown must not have to wait out the linger.
                        if buf.len() < VM_BATCH_MAX_RESULTS {
                            let linger = tokio::time::sleep(VM_BATCH_LINGER);
                            tokio::pin!(linger);
                            loop {
                                tokio::select! {
                                    biased;
                                    () = shutdown.cancelled() => break,
                                    () = &mut linger => break,
                                    more = rx.recv() => match more {
                                        Some(r) => {
                                            buf.push(r);
                                            if buf.len() >= VM_BATCH_MAX_RESULTS {
                                                break;
                                            }
                                        }
                                        None => break,
                                    },
                                }
                            }
                        }
                        flush_vm(&store, &mut buf, &mut spill, spill_cap).await;
                        // Fold the backlog window up: on an empty queue, or when its time is up.
                        // 🚨 The clock is the half that matters — at fleet rates the queue is never
                        // observed empty here, so folding only on empty folds once in five minutes.
                        if window_is_due(rx.is_empty(), window_opened.elapsed()) {
                            close_backlog_window(&backlog[shard], shard, rx.max_capacity());
                            window_opened = tokio::time::Instant::now();
                        }
                        // The per-shard depth, under its own name: the tier's total is published
                        // by `VmWriters::try_send`, and one name carrying both would be summed
                        // twice by anything aggregating over it.
                        metrics::gauge!("yagra_vm_writer_queue_depth", "shard" => shard.to_string())
                            .set(rx.len() as f64);
                    }
                }
            }
        }
    }
}

/// Flush one VM batch: retry any spilled batches first (oldest-first), then the fresh batch. A batch
/// that still fails after retries spills (bounded — the oldest is dropped, counted, when full).
async fn flush_vm(
    store: &Arc<dyn MetricStore>,
    buf: &mut Vec<Arc<PollResult>>,
    spill: &mut std::collections::VecDeque<Vec<Arc<PollResult>>>,
    spill_cap: usize,
) {
    let fresh = std::mem::take(buf);
    // Drain spilled batches oldest-first; stop at the first failure (VM still down).
    let mut vm_down = false;
    while let Some(batch) = spill.pop_front() {
        if write_vm_with_retry(store, &batch).await {
            metrics::counter!("yagra_vm_batch_flush_total").increment(1);
        } else {
            spill.push_front(batch);
            vm_down = true;
            break;
        }
    }
    if !fresh.is_empty() {
        if !vm_down && write_vm_with_retry(store, &fresh).await {
            metrics::counter!("yagra_vm_batch_flush_total").increment(1);
        } else {
            if spill.len() >= spill_cap {
                if let Some(dropped) = spill.pop_front() {
                    let n: u64 = dropped.iter().map(|r| r.samples.len() as u64).sum();
                    metrics::counter!("yagra_vm_samples_dropped_total", "reason" => "spill_full")
                        .increment(n);
                }
            }
            spill.push_back(fresh);
        }
    }
    metrics::gauge!("yagra_vm_spill_depth").set(spill.len() as f64);
}

/// Attempt a VM bulk write with bounded retries + short backoff. Returns whether it was accepted.
async fn write_vm_with_retry(store: &Arc<dyn MetricStore>, batch: &[Arc<PollResult>]) -> bool {
    for attempt in 0..=VM_WRITE_RETRIES {
        if store.write_batch(batch).await {
            return true;
        }
        if attempt < VM_WRITE_RETRIES {
            metrics::counter!("yagra_vm_write_retries_total").increment(1);
            tokio::time::sleep(std::time::Duration::from_millis(100 * (attempt as u64 + 1))).await;
        }
    }
    false
}

/// Async PostgreSQL batch writer for result metadata + alert history (ADR-025). Interface upserts and
/// identity fills are best-effort (shed at the matcher); alert history is preserved (inline fallback
/// at the matcher). Batches each stream independently and does a best-effort final flush on shutdown.
/// Where a batch of result metadata lands. One struct rather than four parameters: these are not
/// independent knobs, they are "the stores the metadata tier writes to", and every one of them is
/// needed by both `run_pg_writer` and `flush_meta`.
#[derive(Clone)]
pub(crate) struct MetaStores {
    pub(crate) repo: Arc<NodeRepo>,
    pub(crate) dns: Arc<dns_check::DnsCheckRepo>,
    pub(crate) neighbors: Arc<neighbors::NeighborRepo>,
    pub(crate) l3: Arc<l3::L3Repo>,
    pub(crate) vlans: Arc<crate::topology::vlans::VlanRepo>,
    pub(crate) arp: Arc<arp::ArpRepo>,
    pub(crate) locations: Arc<crate::discover::fdb::EndpointLocationRepo>,
    pub(crate) routing: Arc<l3_routing::RoutingRepo>,
    pub(crate) wireless: Arc<crate::topology::wireless::WirelessRepo>,
    /// The classification rules, for the maker and model a node's identity probe fills (ADR-184).
    pub(crate) classifier: Arc<crate::discover::classification::Classifier>,
    /// The engine and the sink for the "device replaced" alert (ADR-208): raised when a node's
    /// device reads as a different model, closed when it reads as the stored one again.
    pub(crate) alerts: Arc<AlertManager>,
    pub(crate) replaced: Arc<dyn yagra_alert::action::AlertSink>,
    /// Where a name changed to follow its device's `sysName` is recorded (ADR-208 decision 7).
    pub(crate) audit: Arc<yagra_auth::audit::AuditRepo>,
}

/// The `(vendor, model)` a record fills, or `None` when it says nothing about either.
///
/// Decided here, in the PG writer, rather than on the ingest path: the rules sit behind a lock and a
/// regex loop, and this tier is the shed-able one. A device's own model beats both the rules and the
/// `sysDescr` guess — an AireOS controller's `sysDescr` is only `Cisco Controller` (ADR-147 Inc.6).
/// Nothing is decided without a `sysDescr` or a `sysObjectID`, which is what the identity probe
/// sends; the PG fill writes only into a node that has no value, so an operator's own value stays.
///
/// 🚨 **A light read fills the vendor and never the model** (ADR-138 Increment 8). It carries no
/// `hardware_model`, and this tier sheds: were the full read's record dropped, a model guessed here
/// would fill the empty column first and the device's own would never replace it. So the model
/// comes from a full read only, and a dropped one costs an hour's wait rather than a wrong model.
///
/// **Since ADR-147 Inc.8 the order is: a rule's model, then the device's, then the guess** (decision
/// 31), and the record also carries the device's model and the guess apart, because the writer
/// replaces a stored guess with what the device reports (decision 32). A rule's model wins, so when
/// one exists no device model is passed on at all.
fn record_identity(
    classifier: &crate::discover::classification::Classifier,
    rec: &MetaRecord,
) -> Option<repo::IdentityFill> {
    if rec.sys_descr.is_none() && rec.sys_object_id.is_none() {
        return None;
    }
    let parts = crate::discover::classification::identity_parts(
        classifier,
        rec.sys_object_id.as_deref(),
        rec.sys_descr.as_deref(),
    );
    let fill = if rec.identity_partial {
        repo::IdentityFill {
            node: rec.node_id,
            vendor: parts.vendor,
            ..repo::IdentityFill::default()
        }
    } else {
        let device_model = parts
            .rule_model
            .is_none()
            .then(|| rec.hardware_model.clone())
            .flatten();
        repo::IdentityFill {
            node: rec.node_id,
            vendor: parts.vendor,
            model: parts
                .rule_model
                .or_else(|| device_model.clone())
                .or_else(|| parts.guess.clone()),
            device_model,
            guess: parts.guess,
        }
    };
    (fill.vendor.is_some() || fill.model.is_some()).then_some(fill)
}

pub(crate) async fn run_pg_writer(
    mut meta_rx: tokio::sync::mpsc::Receiver<MetaRecord>,
    mut history_rx: tokio::sync::mpsc::Receiver<HistoryRecord>,
    stores: MetaStores,
    history: Arc<AlertHistoryStore>,
    shutdown: CancellationToken,
) {
    register_failure_counters_at_zero();
    let mut meta_buf: Vec<MetaRecord> = Vec::with_capacity(RESULT_PERSIST_BATCH_MAX);
    let mut hist_buf: Vec<HistoryRecord> = Vec::with_capacity(RESULT_PERSIST_BATCH_MAX);
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                while let Ok(m) = meta_rx.try_recv() {
                    meta_buf.push(m);
                    if meta_buf.len() >= RESULT_PERSIST_BATCH_MAX {
                        flush_meta(&stores, &mut meta_buf).await;
                    }
                }
                while let Ok(h) = history_rx.try_recv() {
                    hist_buf.push(h);
                    if hist_buf.len() >= RESULT_PERSIST_BATCH_MAX {
                        flush_history(&history, &mut hist_buf).await;
                    }
                }
                flush_meta(&stores, &mut meta_buf).await;
                flush_history(&history, &mut hist_buf).await;
                break;
            }
            m = meta_rx.recv() => {
                let Some(m) = m else {
                    flush_meta(&stores, &mut meta_buf).await;
                    flush_history(&history, &mut hist_buf).await;
                    break;
                };
                meta_buf.push(m);
                while meta_buf.len() < RESULT_PERSIST_BATCH_MAX {
                    match meta_rx.try_recv() {
                        Ok(m) => meta_buf.push(m),
                        Err(_) => break,
                    }
                }
                flush_meta(&stores, &mut meta_buf).await;
                metrics::gauge!("yagra_persist_queue_depth", "stream" => "meta")
                    .set(meta_rx.len() as f64);
            }
            h = history_rx.recv() => {
                let Some(h) = h else {
                    flush_meta(&stores, &mut meta_buf).await;
                    flush_history(&history, &mut hist_buf).await;
                    break;
                };
                hist_buf.push(h);
                while hist_buf.len() < RESULT_PERSIST_BATCH_MAX {
                    match history_rx.try_recv() {
                        Ok(h) => hist_buf.push(h),
                        Err(_) => break,
                    }
                }
                flush_history(&history, &mut hist_buf).await;
                metrics::gauge!("yagra_persist_queue_depth", "stream" => "history")
                    .set(history_rx.len() as f64);
            }
        }
    }
}

/// Who an audit row written by Yagra itself names (ADR-208 decision 7). Nothing reserves the name,
/// so a local account called `system` would read the same; the `system.` action prefix is what
/// tells Yagra's own rows apart.
const AUDIT_ACTOR: &str = "system";

/// The audit action for a name that followed its device's `sysName`. `{:?}` quotes both names, so a
/// name holding a space or an `=` still reads as one value.
fn rename_audit_action(f: &repo::NameFollowed) -> String {
    format!(
        "system.node.rename_from_sysname node={} from={:?} to={:?}",
        f.node, f.from, f.to
    )
}

/// The audit action for a node moved off "Generic SNMP" (ADR-140 Inc.2 decision 15). `{:?}` quotes
/// the profile name, which holds spaces.
fn promote_audit_action(p: &repo::ProfilePromoted) -> String {
    format!(
        "system.node.reclassify_from_generic node={} to={:?}",
        p.node, p.to
    )
}

/// The profile each identity read's rule chose, for [`NodeRepo::promote_from_generic`] (ADR-140
/// Inc.2 decision 13). Only a read carrying a `sysObjectID` is judged — the rules are never run on
/// a `sysDescr` alone, for the reason `discover::reclassify::suggestion` gives — and only a rule's
/// match counts: the Generic fallback is not a reason to move anything. Whether the node is on
/// "Generic SNMP" at all is the writer's to check, in its statement.
fn generic_promotions(
    classifier: &crate::discover::classification::Classifier,
    rows: &[(Uuid, Option<String>, Option<String>)],
) -> Vec<(Uuid, Uuid)> {
    rows.iter()
        .filter_map(|(node, oid, descr)| {
            let m = classifier.classify(Some(oid.as_deref()?), descr.as_deref())?;
            m.rule_id.map(|_| (*node, m.profile_id))
        })
        .collect()
}

/// Which nodes in this batch read as a different model than the one stored (ADR-208 decision 5):
/// raise their "device replaced" alert, close it for the ones that read as stored again, and return
/// the replaced ones, whose identity writes the caller holds.
///
/// ⚠️ A node whose read carried no `sysObjectID` is not judged at all — absence is not evidence
/// either way (ADR-156 decision 3), so its alert stays as it is.
async fn hold_replaced_devices(
    repo: &NodeRepo,
    alerts: &AlertManager,
    sink: &Arc<dyn yagra_alert::action::AlertSink>,
    reads: &[(Uuid, String)],
) -> anyhow::Result<HashSet<Uuid>> {
    let changes = repo.sys_object_id_changes(reads).await?;
    let now = yagra_common::clock::now_unix_ms();
    let mut held = HashSet::new();
    for (node, replaced) in changes {
        let action = if replaced {
            held.insert(node);
            alerts.raise_device_replaced_alert(yagra_common::NodeId::from(node), now)
        } else {
            alerts.resolve_device_replaced_alert(yagra_common::NodeId::from(node))
        };
        if let Some(action) = action {
            if replaced {
                tracing::warn!(%node, "a different model answers at this node's address; its identity is held until Rediscover is applied");
            }
            sink.dispatch(action).await;
        }
    }
    Ok(held)
}

/// Flush buffered metadata: coalesce every buffered result's interfaces into one cross-node upsert
/// and every identity into one cross-node fill. Best-effort — a DB error is logged, never propagated.
async fn flush_meta(stores: &MetaStores, buf: &mut Vec<MetaRecord>) {
    let MetaStores {
        repo,
        dns,
        neighbors,
        l3,
        vlans,
        arp,
        locations,
        routing,
        wireless,
        classifier,
        alerts,
        replaced,
        audit,
    } = stores;
    if buf.is_empty() {
        return;
    }
    let count = buf.len() as u64;
    let mut iface_rows: Vec<repo::InterfaceBatchRow> = Vec::new();
    let mut ident_rows: Vec<repo::IdentityFill> = Vec::new();
    let mut os_version_rows: Vec<(Uuid, String)> = Vec::new();
    let mut os_version_without_patch_rows: Vec<(Uuid, String)> = Vec::new();
    let mut snmp_identity_rows: Vec<(Uuid, Option<String>, Option<String>)> = Vec::new();
    let mut serial_number_rows: Vec<(Uuid, String)> = Vec::new();
    let mut sys_name_rows: Vec<(Uuid, String)> = Vec::new();
    let mut sys_object_id_reads: Vec<(Uuid, String)> = Vec::new();
    let mut dns_rows: Vec<(Uuid, yagra_common::DnsChain)> = Vec::new();
    let mut neighbor_rows: Vec<(Uuid, yagra_common::NeighborSet)> = Vec::new();
    let mut l3_rows: Vec<(Uuid, yagra_common::L3Snapshot)> = Vec::new();
    let mut vlan_rows: Vec<(Uuid, yagra_common::VlanSnapshot)> = Vec::new();
    let mut arp_rows: Vec<(Uuid, yagra_common::ArpSummary)> = Vec::new();
    let mut arp_host_rows: Vec<(Uuid, DateTime<Utc>, yagra_common::ArpHosts)> = Vec::new();
    let mut fdb_rows: Vec<(Uuid, DateTime<Utc>, yagra_common::FdbSnapshot)> = Vec::new();
    let mut routing_rows: Vec<(Uuid, yagra_common::RoutingSnapshot)> = Vec::new();
    let mut wlan_rows: Vec<(Uuid, yagra_common::WlanInventory)> = Vec::new();
    let mut row_name_rows: Vec<repo::RowNameRow> = Vec::new();
    for rec in buf.drain(..) {
        // Before anything is moved out of the record: it reads the identity fields.
        let identity = record_identity(classifier, &rec);
        for (metric, row, name) in rec.row_names {
            row_name_rows.push((rec.node_id, metric, row, name));
        }
        for iface in rec.interfaces {
            iface_rows.push((rec.node_id, iface));
        }
        if let Some(fill) = identity {
            ident_rows.push(fill);
        }
        if let Some(version) = rec.os_version {
            os_version_rows.push((rec.node_id, version));
        }
        if let Some(version) = rec.os_version_without_patch {
            os_version_without_patch_rows.push((rec.node_id, version));
        }
        if let Some(oid) = &rec.sys_object_id {
            sys_object_id_reads.push((rec.node_id, oid.clone()));
        }
        if rec.sys_object_id.is_some() || rec.sys_descr.is_some() {
            snmp_identity_rows.push((rec.node_id, rec.sys_object_id, rec.sys_descr));
        }
        if let Some(name) = rec.sys_name {
            sys_name_rows.push((rec.node_id, name));
        }
        if let Some(serial_number) = rec.serial_number {
            serial_number_rows.push((rec.node_id, serial_number));
        }
        if let Some(chain) = rec.dns_chain {
            dns_rows.push((rec.node_id, chain));
        }
        if let Some(set) = rec.neighbors {
            neighbor_rows.push((rec.node_id, set));
        }
        if let Some(snapshot) = rec.l3 {
            l3_rows.push((rec.node_id, snapshot));
        }
        if let Some(snapshot) = rec.vlans {
            vlan_rows.push((rec.node_id, snapshot));
        }
        if let Some(summary) = rec.arp {
            arp_rows.push((rec.node_id, summary));
        }
        if let Some(hosts) = rec.arp_hosts {
            arp_host_rows.push((rec.node_id, rec.read_at, hosts));
        }
        if let Some(snapshot) = rec.fdb {
            fdb_rows.push((rec.node_id, rec.read_at, snapshot));
        }
        if let Some(snapshot) = rec.routing {
            routing_rows.push((rec.node_id, snapshot));
        }
        if let Some(inventory) = rec.wlan {
            wlan_rows.push((rec.node_id, inventory));
        }
    }
    if !iface_rows.is_empty() {
        if let Err(e) = repo.upsert_interfaces_batch(&iface_rows).await {
            tracing::warn!(error = %e, "batch interface upsert failed");
        }
    }
    // A different model at a node's address holds every identity write for that node until a
    // person applies Rediscover (ADR-208 decision 5). Decided before the first of them, and when the
    // comparison itself fails every identity write of the batch waits for the next read — they are
    // all re-read hourly, and writing them blind is the one thing this must not do.
    let held = match hold_replaced_devices(repo, alerts, replaced, &sys_object_id_reads).await {
        Ok(held) => held,
        Err(e) => {
            tracing::warn!(error = %e, "could not compare sysObjectIDs; identity writes wait for the next read");
            ident_rows.clear();
            os_version_rows.clear();
            os_version_without_patch_rows.clear();
            snmp_identity_rows.clear();
            serial_number_rows.clear();
            sys_name_rows.clear();
            HashSet::new()
        }
    };
    if !held.is_empty() {
        ident_rows.retain(|r| !held.contains(&r.node));
        os_version_rows.retain(|r| !held.contains(&r.0));
        os_version_without_patch_rows.retain(|r| !held.contains(&r.0));
        snmp_identity_rows.retain(|r| !held.contains(&r.0));
        serial_number_rows.retain(|r| !held.contains(&r.0));
        sys_name_rows.retain(|r| !held.contains(&r.0));
    }
    if !ident_rows.is_empty() {
        if let Err(e) = repo.fill_node_identity_batch(&ident_rows).await {
            tracing::warn!(error = %e, "batch node-identity fill failed");
        }
    }
    if !os_version_rows.is_empty() {
        if let Err(e) = repo.update_os_version_batch(&os_version_rows).await {
            tracing::warn!(error = %e, "batch node os-version update failed");
        }
    }
    // After the full versions, so a patched answer and a bare one for the same node in one batch
    // meet the rule the bare writer applies to what is already stored.
    if !os_version_without_patch_rows.is_empty() {
        if let Err(e) = repo
            .update_os_version_without_patch_batch(&os_version_without_patch_rows)
            .await
        {
            tracing::warn!(error = %e, "batch node os-version (without patch) update failed");
        }
    }
    if !snmp_identity_rows.is_empty() {
        if let Err(e) = repo.update_snmp_identity_batch(&snmp_identity_rows).await {
            tracing::warn!(error = %e, "batch node snmp-identity update failed");
        }
        // After the identity is stored, and only for nodes not held as replaced (ADR-140 Inc.2).
        let promotions = generic_promotions(classifier, &snmp_identity_rows);
        match repo.promote_from_generic(&promotions).await {
            Ok(moved) => {
                if !moved.is_empty() {
                    // The scheduler and the alert rules read a node's profile; tell them.
                    yagra_base::config_gen::bump();
                }
                for p in moved {
                    tracing::info!(node = %p.node, to = %p.to, "node moved off Generic SNMP by its classification rule");
                    if let Err(e) = audit
                        .record(AUDIT_ACTOR, &promote_audit_action(&p), 200)
                        .await
                    {
                        tracing::warn!(node = %p.node, error = %e, "could not record a reclassification in the audit log");
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "moving nodes off Generic SNMP failed"),
        }
    }
    if !serial_number_rows.is_empty() {
        if let Err(e) = repo.update_serial_number_batch(&serial_number_rows).await {
            tracing::warn!(error = %e, "batch node serial-number update failed");
        }
    }
    if !sys_name_rows.is_empty() {
        match repo.follow_sys_names(&sys_name_rows).await {
            Ok(followed) => {
                for f in followed {
                    tracing::info!(node = %f.node, from = %f.from, to = %f.to, "node name followed its device's sysName");
                    // A failed audit write is logged and never stops the batch.
                    if let Err(e) = audit
                        .record(AUDIT_ACTOR, &rename_audit_action(&f), 200)
                        .await
                    {
                        tracing::warn!(node = %f.node, error = %e, "could not record a sysName rename in the audit log");
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "batch node sysName follow failed"),
        }
    }
    // One statement per observation, in arrival order. Deliberately NOT coalesced per node the way
    // interfaces are: interfaces are idempotent current state, but DNS observations are a
    // *sequence*, and collapsing two of them for one node would erase a real A→B→A transition. The
    // loop is bounded by the number of DNS monitors in the batch, which is tens, not thousands.
    for (node_id, chain) in &dns_rows {
        if let Err(e) = dns.record_observation(*node_id, chain).await {
            tracing::warn!(node = %node_id, error = %e, "dns chain observation failed");
        }
    }
    if !dns_rows.is_empty() {
        metrics::counter!("yagra_dns_chain_persisted_total").increment(dns_rows.len() as u64);
    }
    // Also one statement per observation and deliberately NOT coalesced per node, for the same
    // reason as the DNS loop above: adjacency observations are a *sequence*, and collapsing two of
    // them for one node would erase a real A→B→A transition. Bounded by the number of neighbour
    // walks in the batch, which at an hourly cadence is a trickle even at fleet scale.
    for (node_id, set) in &neighbor_rows {
        if let Err(e) = neighbors.record_observation(*node_id, set).await {
            tracing::warn!(node = %node_id, error = %e, "neighbour observation failed");
        }
    }
    if !neighbor_rows.is_empty() {
        metrics::counter!("yagra_neighbors_persisted_total").increment(neighbor_rows.len() as u64);
    }
    // One statement per observation and deliberately NOT coalesced per node, for the third time and
    // the same reason: address observations are a *sequence*, and collapsing two of them for one
    // node would erase a real A→B→A transition — an interface that was renumbered and put back.
    for (node_id, snapshot) in &l3_rows {
        if let Err(e) = l3.record_observation(*node_id, snapshot).await {
            tracing::warn!(node = %node_id, error = %e, "interface-address observation failed");
        }
    }
    if !l3_rows.is_empty() {
        metrics::counter!("yagra_l3_persisted_total").increment(l3_rows.len() as u64);
    }
    // Each snapshot replaces the node's stored one whole (ADR-201). Two in one batch for one node
    // are written in order, so the later observation is what stays.
    for (node_id, snapshot) in &vlan_rows {
        if let Err(e) = vlans.record_observation(*node_id, snapshot).await {
            tracing::warn!(node = %node_id, error = %e, "port VLAN observation failed");
        }
    }
    if !vlan_rows.is_empty() {
        metrics::counter!("yagra_vlans_persisted_total").increment(vlan_rows.len() as u64);
    }
    for (node_id, read_at, hosts) in &arp_host_rows {
        if let Err(e) = locations.record_arp(*node_id, hosts, *read_at).await {
            tracing::warn!(node = %node_id, error = %e, "ARP host list not stored");
        }
    }
    for (node_id, read_at, snapshot) in &fdb_rows {
        if let Err(e) = locations.record_fdb(*node_id, snapshot, *read_at).await {
            tracing::warn!(node = %node_id, error = %e, "MAC address table not stored");
        }
    }
    if !fdb_rows.is_empty() {
        metrics::counter!("yagra_fdb_persisted_total").increment(fdb_rows.len() as u64);
    }
    // ARP is the one member of this tier whose observations are *not* a sequence — an ARP cache is
    // current state and the previous read is worthless — but it is still written one statement per
    // observation, because two summaries in one batch belong to two different nodes and coalescing
    // buys nothing at the volume an hourly-or-slower walk produces.
    for (node_id, summary) in &arp_rows {
        if let Err(e) = arp.record_observation(*node_id, summary).await {
            tracing::warn!(node = %node_id, error = %e, "ARP observation failed");
        }
    }
    if !arp_rows.is_empty() {
        metrics::counter!("yagra_arp_persisted_total").increment(arp_rows.len() as u64);
    }
    // Routing adjacency is current state like ARP, not a sequence, and is written the same way and
    // for the same reason.
    for (node_id, snapshot) in &routing_rows {
        if let Err(e) = routing.record_observation(*node_id, snapshot).await {
            tracing::warn!(node = %node_id, error = %e, "routing adjacency observation failed");
        }
    }
    if !routing_rows.is_empty() {
        metrics::counter!("yagra_routing_persisted_total").increment(routing_rows.len() as u64);
    }
    // One transaction per inventory, in arrival order and deliberately NOT coalesced per node: the
    // two members of an HA pair are two nodes reporting the same APs, and the ownership rule
    // (`wireless::ownership`) must see one controller's report before it decides on the next.
    let now = chrono::Utc::now();
    for (node_id, inventory) in &wlan_rows {
        if let Err(e) = wireless.record_inventory(*node_id, inventory, now).await {
            tracing::warn!(node = %node_id, error = %e, "wireless AP inventory write failed");
        }
    }
    if !wlan_rows.is_empty() {
        metrics::counter!("yagra_wlan_inventories_persisted_total")
            .increment(wlan_rows.len() as u64);
    }
    // Row names are current state, coalesced across the batch like interfaces are: the upsert keeps
    // the last name per (node, metric, row) and rewrites a stored row only when the name changed.
    if !row_name_rows.is_empty() {
        if let Err(e) = repo.upsert_row_names_batch(&row_name_rows).await {
            tracing::warn!(error = %e, "batch row-name upsert failed");
        }
    }
    metrics::counter!("yagra_result_meta_persisted_total").increment(count);
}

/// Flush buffered alert-history transitions in one multi-row INSERT. Best-effort at this layer — the
/// matcher already guaranteed no-loss via its inline fallback when the channel was full.
async fn flush_history(history: &Arc<AlertHistoryStore>, buf: &mut Vec<HistoryRecord>) {
    if buf.is_empty() {
        return;
    }
    let rows: Vec<(Alert, crate::alerts::HistoryEvent)> =
        buf.drain(..).map(|r| (r.alert, r.event)).collect();
    match history.record_batch(&rows).await {
        Ok(n) => metrics::counter!("yagra_result_history_persisted_total").increment(n),
        Err(e) => tracing::warn!(error = %e, "batch alert-history insert failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tsdb::store::{self, MetricPoint};

    /// 🚨 ADR-164 decision 36: a current poller sends its report first, so the report releases the flight
    /// and the device results after it record nothing — and a read that fails on every collect
    /// counts one more failure each time. Before, the first device result counted as "answered"
    /// and reset the run, so the organization's page said "failing once, since the latest collect"
    /// for as long as it went on failing.
    #[test]
    fn a_tier_that_keeps_failing_in_part_counts_up_collect_after_collect() {
        use yagra_common::MerakiTier;
        let inflight = yagra_meraki::MerakiInflight::default();
        let org = uuid::Uuid::from_u128(0xACE);
        let result = |job: uuid::Uuid, report: Option<yagra_bus::MerakiCollectReport>| {
            let mut r: PollResult = serde_json::from_value(serde_json::json!({
                "job_id": job,
                "node_id": uuid::Uuid::from_u128(1),
                "at_unix_ms": 1_000,
                "outcome": serde_json::to_value(yagra_bus::CheckOutcome::Reachable).unwrap(),
            }))
            .expect("a minimal result");
            r.meraki_collect = report;
            r
        };
        for n in 1..=3 {
            let job = uuid::Uuid::new_v4();
            assert!(inflight.acquire_collect(
                org,
                yagra_meraki::MerakiLane::Fast,
                job,
                MerakiTier::Uplink,
                std::time::Duration::from_secs(300),
                std::time::Instant::now(),
            ));
            let report = yagra_bus::MerakiCollectReport {
                org,
                tier: MerakiTier::Uplink,
                failure: Some("status".into()),
                listing: Some("appliance_vpn_statuses".into()),
                cut_short: Vec::new(),
                complete: Vec::new(),
            };
            // The order a poller publishes in since decision 36: the report, then a device.
            record_collect_outcome(&inflight, &result(job, Some(report)));
            record_collect_outcome(&inflight, &result(job, None));
            let failing = inflight.health.failing(org);
            assert_eq!(failing.len(), 1, "{failing:?}");
            assert_eq!(failing[0].failures, n, "collect {n}");
        }
    }
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use yagra_bus::{CheckOutcome, Sample};
    use yagra_common::{NodeId, SeriesKey};

    #[tokio::test]
    async fn backfill_consumer_persists_metrics_and_meta_only() {
        // Store-and-forward (Phase 3): a backfilled result reaches the VM + meta writers (so history
        // fills at its original timestamp) but the backfill consumer has no access to alert state at
        // all — replaying a stale burst can never re-fire resolved alerts.
        use yagra_bus::DiscoveredInterface;
        use yagra_common::IfIndex;
        let (metrics_tx, mut metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
        let result = PollResult {
            samples: vec![Sample::gauge("icmp_rtt_ms", 3.0)],
            interfaces: vec![DiscoveredInterface {
                ifindex: IfIndex(1),
                if_name: Some("eth0".into()),
                if_alias: None,
                if_speed: None,
                if_duplex: None,
                if_type: None,
                if_media: None,
                transceiver_model: None,
                rx_power_low_dbm: None,
                rx_power_high_dbm: None,
                tx_power_low_dbm: None,
                tx_power_high_dbm: None,
            }],
            poller_id: Some("edge-1".into()),
            ..PollResult::new(
                uuid::Uuid::nil(),
                NodeId::from(uuid::Uuid::nil()),
                1_000,
                CheckOutcome::Reachable,
            )
        };
        consume_results_backfill(
            futures::stream::iter(vec![result]),
            NoReadingHandle::default(),
            vm,
            meta_tx,
            Arc::new(ApFanout::new()),
        )
        .await;
        assert!(
            metrics_rx.try_recv().is_ok(),
            "backfilled metrics reach the VM writer"
        );
        assert!(
            meta_rx.try_recv().is_ok(),
            "backfilled interface metadata reaches the PG writer"
        );
    }

    /// A writer whose task has ended leaves its channel closed. That used to be an empty match arm:
    /// every later result was dropped with no counter and no log (ADR-158).
    #[test]
    fn a_closed_writer_channel_is_counted_not_swallowed() {
        let (metrics_tx, metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let (meta_tx, meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
        drop((metrics_rx, meta_rx));
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let mut result = (*sample_result()).clone();
        result.serial_number = Some("FCW1929B68S".into()); // something for the metadata tier too

        let recorder = yagra_telemetry::prometheus::Recorder::new();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            for _ in 0..2 {
                persist_metrics_and_meta(
                    &NoReadingHandle::default().admit(result.clone()),
                    &vm,
                    &meta_tx,
                );
            }
        });
        let rendered = handle.render();
        for key in [
            "yagra_result_metrics_persist_dropped_total",
            "yagra_result_meta_persist_dropped_total",
        ] {
            let line = format!("{key}{{reason=\"writer_gone\"}} 2");
            assert!(
                rendered.lines().any(|l| l == line),
                "expected `{line}` in:\n{rendered}"
            );
        }
    }

    /// ADR-138 Increment 4: a version sent without its patch reaches the PG writer in its **own**
    /// field, sanitized like the full one. Arriving as `os_version` would let the plain writer
    /// replace a patched value with it — the defect Increment 3 removed.
    #[test]
    fn a_version_without_its_patch_reaches_the_pg_writer_in_its_own_field() {
        let (metrics_tx, _metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
        let mut result: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable"}"#,
        )
        .expect("a result");
        // A tab from the device, folded to one space on this edge as on the poller's.
        result.os_version_without_patch =
            Some(format!("5.170{}(V200R021C00SPC100)", char::from(9)));
        persist_metrics_and_meta(&NoReadingHandle::default().admit(result), &vm, &meta_tx);
        let rec = meta_rx
            .try_recv()
            .expect("the record reaches the PG writer");
        assert_eq!(
            rec.os_version_without_patch.as_deref(),
            Some("5.170 (V200R021C00SPC100)")
        );
        assert_eq!(rec.os_version, None);
    }

    /// ADR-147: a serial reaches the PG writer cleaned on this edge as well — core cannot assume the
    /// poller that sent it capped it — and a result carrying nothing else still makes a record.
    #[test]
    fn a_serial_number_reaches_the_pg_writer_sanitized() {
        let (metrics_tx, _metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
        let mut result: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable"}"#,
        )
        .expect("a result");
        result.serial_number = Some(format!(
            "FCW1929B68S,{}FCW1931A06Z{}",
            char::from(9),
            "x".repeat(yagra_discovery::serial::SERIAL_MAX_CHARS + 100)
        ));
        persist_metrics_and_meta(&NoReadingHandle::default().admit(result), &vm, &meta_tx);
        let rec = meta_rx
            .try_recv()
            .expect("the record reaches the PG writer");
        let serial_number = rec.serial_number.expect("a serial");
        assert!(
            serial_number.starts_with("FCW1929B68S, FCW1931A06Z"),
            "{serial_number}"
        );
        assert_eq!(
            serial_number.chars().count(),
            yagra_discovery::serial::SERIAL_MAX_CHARS
        );
    }

    /// ADR-138 Increment 8: a light read fills the vendor and no model, even where its `sysDescr`
    /// names one — the same `sysDescr` from a full read still does.
    #[test]
    fn a_light_read_fills_the_vendor_and_never_the_model() {
        let record = |identity_partial: bool| {
            let (metrics_tx, _metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
            let vm = VmWriters::from_senders(vec![metrics_tx]);
            let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
            let mut result: PollResult = serde_json::from_str(
                r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                    "node_id":"00000000-0000-0000-0000-000000000000",
                    "at_unix_ms":0,"outcome":"reachable"}"#,
            )
            .expect("a result");
            result.sys_descr = Some(
                "Cisco IOS Software, C2960X Software (C2960X-UNIVERSALK9-M), Version 15.0(2a)EX5"
                    .to_owned(),
            );
            result.identity_partial = identity_partial;
            persist_metrics_and_meta(&NoReadingHandle::default().admit(result), &vm, &meta_tx);
            let rec = meta_rx
                .try_recv()
                .expect("the record reaches the PG writer");
            record_identity(&crate::discover::classification::Classifier::empty(), &rec)
                .map(|f| (f.vendor, f.model))
        };
        let (full_vendor, full_model) = record(false).expect("a full read decides");
        assert!(full_model.is_some(), "the full read guesses a model");
        assert_eq!(
            record(true),
            Some((full_vendor, None)),
            "the light read: the same vendor, no model"
        );
    }

    /// ADR-147 Increment 6: the model a device named at its OS row's OID reaches the PG writer in
    /// the identity pair, cleaned on this edge too, and beats the model `sysDescr` would give. Without
    /// one, `sysDescr` still decides — which for an AireOS controller is no model at all.
    #[test]
    fn a_hardware_model_reaches_the_pg_writer_ahead_of_the_sysdescr_guess() {
        let record = |sys_descr: &str, hardware_model: Option<&str>| {
            let (metrics_tx, _metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
            let vm = VmWriters::from_senders(vec![metrics_tx]);
            let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
            let mut result: PollResult = serde_json::from_str(
                r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                    "node_id":"00000000-0000-0000-0000-000000000000",
                    "at_unix_ms":0,"outcome":"reachable"}"#,
            )
            .expect("a result");
            result.sys_descr = Some(sys_descr.to_owned());
            result.hardware_model = hardware_model.map(str::to_owned);
            persist_metrics_and_meta(&NoReadingHandle::default().admit(result), &vm, &meta_tx);
            let rec = meta_rx
                .try_recv()
                .expect("the record reaches the PG writer");
            record_identity(&crate::discover::classification::Classifier::empty(), &rec)
                .map(|f| (f.vendor, f.model))
        };
        assert_eq!(
            record("Cisco Controller", Some(" AIR-CT3504-K9\r\n")),
            Some((Some("Cisco".to_owned()), Some("AIR-CT3504-K9".to_owned())))
        );
        assert_eq!(
            record("Cisco Controller", None),
            Some((Some("Cisco".to_owned()), None)),
            "the probe named no model, and sysDescr has none to give"
        );
        let ios = "Cisco IOS Software, C2960X Software (C2960X-UNIVERSALK9-M), Version 15.0(2a)EX5";
        let guessed = record(ios, None).and_then(|(_, model)| model);
        assert!(guessed.is_some(), "sysDescr still decides without one");
        assert_eq!(
            record(ios, Some("WS-C2960X-48FPD-L")).and_then(|(_, model)| model),
            Some("WS-C2960X-48FPD-L".to_owned())
        );
    }

    /// ADR-147 Inc.8 decisions 31 and 32: the writer gets the device's model and the guess apart, so
    /// it can replace a stored guess — and a classification rule that names a model keeps the
    /// device's report from reaching the writer at all. A stack's list survives this edge whole.
    #[test]
    fn the_identity_fill_carries_the_device_model_and_the_guess_apart() {
        use crate::discover::classification::Classifier;
        let fill = |classifier: &Classifier, hardware_model: Option<&str>| {
            let (metrics_tx, _metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
            let vm = VmWriters::from_senders(vec![metrics_tx]);
            let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
            let mut result: PollResult = serde_json::from_str(
                r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                    "node_id":"00000000-0000-0000-0000-000000000000",
                    "at_unix_ms":0,"outcome":"reachable"}"#,
            )
            .expect("a result");
            result.sys_descr = Some(
                "Cisco IOS Software, C3750E Software (C3750E-UNIVERSALK9-M), Version 15.0(2)SE5"
                    .to_owned(),
            );
            result.hardware_model = hardware_model.map(str::to_owned);
            persist_metrics_and_meta(&NoReadingHandle::default().admit(result), &vm, &meta_tx);
            let rec = meta_rx
                .try_recv()
                .expect("the record reaches the PG writer");
            record_identity(classifier, &rec).expect("a full read decides")
        };
        let stack = "WS-C3750X-24T-E, WS-C3750X-24T-E";
        let read = fill(&Classifier::empty(), Some(stack));
        assert_eq!(read.model.as_deref(), Some(stack));
        assert_eq!(read.device_model.as_deref(), Some(stack));
        assert_eq!(read.guess.as_deref(), Some("C3750E"));

        let rule = yagra_common::ClassificationRule {
            id: Uuid::from_u128(1),
            priority: 1,
            sysobjectid_prefix: None,
            sysdescr_regex: Some("(?i)cisco".to_owned()),
            profile_id: Uuid::from_u128(2).into(),
            vendor: None,
            model: Some("Core stack".to_owned()),
            enabled: true,
        };
        let ruled = fill(&Classifier::from_rules(vec![rule], None), Some(stack));
        assert_eq!(ruled.model.as_deref(), Some("Core stack"), "the rule wins");
        assert_eq!(ruled.device_model, None, "so no report may replace it");
    }

    /// ADR-140 Inc.2 decision 13: a read is a reason to move a node only when it carries a
    /// `sysObjectID` and a rule — not the Generic fallback — placed it.
    #[test]
    fn only_a_rule_match_with_a_sysobjectid_proposes_a_move() {
        use crate::discover::classification::Classifier;
        let usg = Uuid::from_u128(0x05C);
        let generic = Uuid::from_u128(0x9E2E61C);
        let rule = yagra_common::ClassificationRule {
            id: Uuid::from_u128(1),
            priority: 140,
            sysobjectid_prefix: Some("1.3.6.1.4.1.2011.".to_owned()),
            sysdescr_regex: Some("(?i)usg|firewall".to_owned()),
            profile_id: usg.into(),
            vendor: None,
            model: None,
            enabled: true,
        };
        let c = Classifier::from_rules(vec![rule], Some(generic));
        let descr =
            "Huawei YunShan OS\r\nVersion 1.24.0.1 (USG V600R024C00SPC100)\r\nHUAWEI USG6525F";
        let (firewall, other, descr_only) = (
            Uuid::from_u128(10),
            Uuid::from_u128(11),
            Uuid::from_u128(12),
        );
        let rows = [
            (
                firewall,
                Some("1.3.6.1.4.1.2011.2.321.1.421".to_owned()),
                Some(descr.to_owned()),
            ),
            // Answers SNMP, matches no rule: the Generic fallback, which moves nothing.
            (
                other,
                Some("1.3.6.1.4.1.119.1.126.2.157".to_owned()),
                Some("Comware Platform Software".to_owned()),
            ),
            // No sysObjectID: the rules are not run at all.
            (descr_only, None, Some(descr.to_owned())),
        ];
        assert_eq!(generic_promotions(&c, &rows), [(firewall, usg)]);
    }

    /// One result through `ingest_result`, returning everything the alert engine produced.
    ///
    /// Built with a real `AlertManager` rather than a fake because the property under test is a
    /// property of the engine's own liveness machine — a stub would just assert the stub.
    async fn drive_ingest(results: Vec<PollResult>) -> Vec<crate::alerts::NotifyAction> {
        let alerts = Arc::new(crate::alerts::new_manager());
        // Up/down alerting is rule-driven (ADR-075), so a bare manager commits state and pages
        // nobody. Install what `repo.rs` seeds, or every liveness assertion below would pass for
        // the wrong reason — "no Fire" is what a missing rule and a working suppression look like.
        alerts.set_config(crate::alerts::AlertConfig::new(
            vec![yagra_alert::rules::seeded_liveness_rule()],
            std::collections::HashMap::new(),
        ));
        drive_ingest_into(&alerts, &NoReadingHandle::default(), results)
            .await
            .actions
    }

    /// [`drive_ingest_with`] with no AP imported.
    async fn drive_ingest_into(
        alerts: &Arc<AlertManager>,
        no_reading: &NoReadingHandle,
        results: Vec<PollResult>,
    ) -> Ingested {
        drive_ingest_with(alerts, no_reading, Arc::new(ApFanout::new()), results).await
    }

    /// Everything one run of [`drive_ingest_into`] handed onward, per channel.
    struct Ingested {
        actions: Vec<crate::alerts::NotifyAction>,
        history: Vec<HistoryRecord>,
        metrics: Vec<Arc<PollResult>>,
    }

    /// [`drive_ingest`] with the engine, the no-reading table and the AP fan-out supplied by the test
    /// (ADR-156, ADR-064), and with what reached the VM writer and the history writer kept rather
    /// than dropped. Runs the real [`consume_results`] loop over the results.
    async fn drive_ingest_with(
        alerts: &Arc<AlertManager>,
        no_reading: &NoReadingHandle,
        ap_fanout: Arc<ApFanout>,
        results: Vec<PollResult>,
    ) -> Ingested {
        let (notify_tx, mut notify_rx) = tokio::sync::mpsc::channel(64);
        let (metrics_tx, mut metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(64);
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let (meta_tx, _meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(64);
        let (history_tx, mut history_rx) = tokio::sync::mpsc::channel::<HistoryRecord>(64);
        // The history store is never touched: the channel is wide enough that `enqueue_history`
        // never takes its inline-write fallback. `connect_lazy` gives a handle that connects to
        // nothing (the same trick `events/engine.rs`'s planner tests use).
        let history = Arc::new(AlertHistoryStore::new(
            sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://localhost/unused")
                .expect("a lazy pool needs no server"),
        ));
        let stats = Arc::new(scheduler::SchedulerStats::default());
        let inflight = OrgCollects::default();
        let coordinator = Arc::new(Coordinator::new(
            Arc::new(yagra_bus::InMemoryBus::new(64)),
            Arc::new(crate::fleet::volatile::VolatileStore::disabled()),
            None,
            stats.clone(),
            None,
        ));
        let (history_tx_, notify_tx_) = (history_tx.clone(), notify_tx.clone());
        consume_results(
            futures::stream::iter(results),
            no_reading.clone(),
            alerts.clone(),
            notify_tx_,
            vm,
            meta_tx,
            history_tx_,
            history,
            stats,
            inflight,
            coordinator,
            ap_fanout,
            Arc::new(crate::tsdb::config_unsaved::UnsavedCache::default()),
        )
        .await;
        drop(history_tx);
        drop(notify_tx);
        let mut out = Ingested {
            actions: Vec::new(),
            history: Vec::new(),
            metrics: Vec::new(),
        };
        while let Ok(a) = notify_rx.try_recv() {
            out.actions.push(a);
        }
        while let Ok(h) = history_rx.try_recv() {
            out.history.push(h);
        }
        while let Ok(m) = metrics_rx.try_recv() {
            out.metrics.push(m);
        }
        out
    }

    /// ADR-156 through the real ingest: the fifteen `hwEntityTemperature` rows the PoC AC6508
    /// answered, under the shipped temperature rule's bounds and dwell (above 70/80, dwell 2).
    fn ac6508_polls(node: NodeId, ats: std::ops::Range<i64>) -> Vec<PollResult> {
        ats.map(|at| {
            let mut r = liveness_result(node, CheckOutcome::Reachable, at);
            r.samples = yagra_alert::no_reading::ac6508_temperature_rows();
            r
        })
        .collect()
    }

    fn temperature_engine(node: NodeId) -> Arc<AlertManager> {
        use yagra_common::{ScopeLevel, ThresholdBounds, ThresholdRule};
        let rule = yagra_common::StoredThreshold::new(
            Uuid::new_v4(),
            ScopeLevel::Global,
            Vec::new(),
            ThresholdRule::new(
                "huawei_temp",
                ThresholdBounds::above(Some(70.0), Some(80.0)),
                2,
            ),
        );
        let alerts = Arc::new(crate::alerts::new_manager());
        alerts.set_config(yagra_alert::testkit::cfg(
            vec![rule],
            yagra_alert::testkit::meta_for(node),
        ));
        alerts
    }

    fn ac6508_handle() -> NoReadingHandle {
        let handle = NoReadingHandle::default();
        handle.publish(yagra_alert::no_reading::NoReadingMarkers::from_items(
            &yagra_common::builtin_templates()
                .into_iter()
                .flat_map(|t| t.items)
                .collect::<Vec<_>>(),
        ));
        handle
    }

    fn fires(actions: &[crate::alerts::NotifyAction]) -> usize {
        actions
            .iter()
            .filter(|a| matches!(a, crate::alerts::NotifyAction::Fire(_)))
            .count()
    }

    fn temperatures(metrics: &[Arc<PollResult>]) -> Vec<f64> {
        metrics
            .iter()
            .flat_map(|r| r.samples.iter())
            .filter(|s| s.metric == "huawei_temp")
            .map(|s| s.value)
            .collect()
    }

    /// Before the table is published — today's behaviour, and the bug this ADR exists for: twelve
    /// criticals on the second poll, and every placeholder written to the TSDB.
    #[tokio::test]
    async fn without_a_table_the_ac6508_rows_raise_twelve_criticals() {
        let node = NodeId::new();
        let alerts = temperature_engine(node);
        let out = drive_ingest_into(
            &alerts,
            &NoReadingHandle::default(),
            ac6508_polls(node, 1..3),
        )
        .await;
        assert_eq!(fires(&out.actions), 12, "{:?}", out.actions);
        assert!(temperatures(&out.metrics).contains(&2_147_483_647.0));
    }

    /// With the table built from the **shipped** catalogue: no alert however long it runs, and only
    /// the three readings reach the TSDB writer.
    #[tokio::test]
    async fn the_shipped_table_keeps_the_ac6508_placeholders_out_of_the_tsdb_and_the_rules() {
        let node = NodeId::new();
        let alerts = temperature_engine(node);
        let out = drive_ingest_into(&alerts, &ac6508_handle(), ac6508_polls(node, 1..6)).await;
        assert_eq!(fires(&out.actions), 0, "{:?}", out.actions);
        assert_eq!(out.metrics.len(), 5, "every poll still reaches the writer");
        assert_eq!(
            temperatures(&out.metrics[..1]),
            vec![58.0, 0.0, 0.0],
            "the sensor and the two zero rows are readings"
        );
        assert!(!temperatures(&out.metrics).contains(&2_147_483_647.0));
    }

    /// The upgrade: the twelve alerts are restored, the device keeps answering its placeholder, and
    /// the rule's dwell later all twelve close with a resolve each — written to history as resolved.
    #[tokio::test]
    async fn restored_ac6508_alerts_resolve_through_ingest_and_are_recorded_resolved() {
        let node = NodeId::new();
        let alerts = temperature_engine(node);
        let rows = [3u32, 5, 14, 78, 142, 206, 270, 334, 398, 462, 526, 590];
        let restored: Vec<Alert> = rows
            .iter()
            .map(|row| Alert {
                subject: yagra_alert::Subject::Node(node),
                check: yagra_alert::rules::row_check_id(node, *row, "huawei_temp"),
                severity: yagra_common::Severity::Critical,
                state: yagra_common::NodeState::Critical,
                at_unix_ms: 0,
                root_cause: None,
                flapping: false,
                metric: "huawei_temp".to_owned(),
                breach: None,
                ifindex: None,
                row: Some(*row),
                row_name: None,
                notify_held_until: None,
                snmp_failure: None,
                grouped: Vec::new(),
            })
            .collect();
        assert_eq!(alerts.restore(restored), 12);

        let out = drive_ingest_into(&alerts, &ac6508_handle(), ac6508_polls(node, 1..3)).await;
        let resolved: Vec<u32> = out
            .actions
            .iter()
            .filter_map(|a| match a {
                crate::alerts::NotifyAction::Resolve(alert) => alert.row,
                _ => None,
            })
            .collect();
        assert_eq!(resolved.len(), 12, "{:?}", out.actions);
        assert!(alerts.active_alerts().is_empty());
        let recorded: Vec<&HistoryRecord> =
            out.history.iter().filter(|h| h.event.resolved()).collect();
        assert_eq!(
            recorded.len(),
            12,
            "each close is written to history as a resolve"
        );
        assert!(recorded.iter().all(|h| h.alert.metric == "huawei_temp"));
    }

    /// The backfill path strips the placeholders too, and has nothing to hand them to.
    #[tokio::test]
    async fn a_backfilled_placeholder_is_not_stored() {
        let (metrics_tx, mut metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let (meta_tx, _meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
        consume_results_backfill(
            futures::stream::iter(ac6508_polls(NodeId::new(), 1..2)),
            ac6508_handle(),
            vm,
            meta_tx,
            Arc::new(ApFanout::new()),
        )
        .await;
        let stored = metrics_rx
            .try_recv()
            .expect("the readings reach the VM writer");
        assert_eq!(temperatures(&[stored]), vec![58.0, 0.0, 0.0]);
    }

    fn observational_result(node: NodeId, outcome: CheckOutcome, at: i64) -> PollResult {
        PollResult {
            neighbors: Some(yagra_common::NeighborSet::default()),
            observational: true,
            ..PollResult::new(uuid::Uuid::new_v4(), node, at, outcome)
        }
    }

    fn liveness_result(node: NodeId, outcome: CheckOutcome, at: i64) -> PollResult {
        PollResult {
            observational: false,
            judge_samples: false,
            neighbors: None,
            l3: None,
            arp: None,
            routing: None,
            ..observational_result(node, outcome, at)
        }
    }

    /// One poll a minute carrying `sysUpTime`, given in minutes.
    fn uptime_polls(node: NodeId, minutes_up: &[f64]) -> Vec<PollResult> {
        minutes_up
            .iter()
            .zip(1..)
            .map(|(up, minute)| {
                let mut r = liveness_result(node, CheckOutcome::Reachable, minute * 60_000);
                r.samples = vec![yagra_bus::Sample::gauge(
                    yagra_common::config_unsaved::UPTIME,
                    up * 6_000.0,
                )];
                r
            })
            .collect()
    }

    fn restart_engine() -> Arc<AlertManager> {
        let alerts = Arc::new(crate::alerts::new_manager());
        alerts.set_config(crate::alerts::AlertConfig::new(
            vec![crate::tsdb::device_restart::tests::rule(Some(1.0), None)],
            std::collections::HashMap::new(),
        ));
        alerts
    }

    /// ADR-048: a restart raises one alert, which closes by itself once the device has been up for
    /// thirty minutes.
    #[tokio::test]
    async fn a_restart_raises_one_alert_and_closes_it_after_thirty_minutes_up() {
        let (alerts, node) = (restart_engine(), NodeId::new());
        let mut ups = vec![9_000.0, 9_001.0];
        ups.extend((0..32).map(|m| f64::from(m) + 0.5));
        let out = drive_ingest_into(
            &alerts,
            &NoReadingHandle::default(),
            uptime_polls(node, &ups),
        )
        .await;
        assert_eq!(fires(&out.actions), 1, "{:?}", out.actions);
        assert_eq!(out.actions.len(), 2, "one fire, one resolve");
        assert!(alerts.active_alerts().is_empty());
    }

    /// A restart inside an operator's maintenance window is stored and never alerts, including once
    /// the window has ended with the reading still `1`.
    #[tokio::test]
    async fn a_restart_under_maintenance_is_stored_and_never_alerts() {
        let (alerts, node) = (restart_engine(), NodeId::new());
        alerts.set_config(
            crate::alerts::AlertConfig::new(
                vec![crate::tsdb::device_restart::tests::rule(Some(1.0), None)],
                std::collections::HashMap::new(),
            )
            .with_maintenance(std::collections::BTreeSet::from([node])),
        );
        let mut watch = crate::tsdb::device_restart::RestartWatch::default();
        let mut polls = uptime_polls(node, &[9_000.0, 0.5, 1.5]);
        assert!(!watch.add_to(&mut polls[0], &alerts));
        assert!(watch.add_to(&mut polls[1], &alerts));
        alerts.set_config(crate::alerts::AlertConfig::new(
            vec![crate::tsdb::device_restart::tests::rule(Some(1.0), None)],
            std::collections::HashMap::new(),
        ));
        assert!(
            watch.add_to(&mut polls[2], &alerts),
            "still quiet after the window"
        );
        assert_eq!(polls[2].samples.len(), 2, "the reading itself is kept");
    }

    /// ADR-038's safety property, direction 1: a failed hourly neighbour walk must not page anyone.
    /// `observe` derives liveness from `outcome` on every result, so without the branch these three
    /// `Error` results would satisfy the dwell window and fire an alert for a device nothing else
    /// says is down.
    #[tokio::test]
    async fn an_observational_result_never_drives_the_node_down() {
        let node = NodeId::new();
        let failures: Vec<PollResult> = (0..6)
            .map(|i| observational_result(node, CheckOutcome::Error, 1_000 + i))
            .collect();
        assert!(
            drive_ingest(failures).await.is_empty(),
            "a neighbour walk that failed is not an outage"
        );
    }

    /// Direction 2, the one that would be missed by only testing direction 1: hard-coding
    /// `Reachable` on the neighbour result instead of skipping the engine would *cancel* a real
    /// outage, because a healthy-looking sample lands in the same dwell window ICMP is filling.
    #[tokio::test]
    async fn an_observational_result_cannot_cancel_a_real_outage() {
        let node = NodeId::new();
        // Real ICMP failures, interleaved with successful neighbour walks.
        let mut stream = Vec::new();
        for i in 0..6 {
            stream.push(liveness_result(
                node,
                CheckOutcome::Unreachable,
                1_000 + i * 2,
            ));
            stream.push(observational_result(
                node,
                CheckOutcome::Reachable,
                1_001 + i * 2,
            ));
        }
        let actions = drive_ingest(stream).await;
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, crate::alerts::NotifyAction::Fire(_))),
            "the genuine outage must still fire despite the interleaved observational results"
        );
    }

    /// A controller's inventory result, from `controller`, saying `state` about the AP `mac`.
    fn wlan_result(
        controller: NodeId,
        mac: [u8; 6],
        state: yagra_common::WlanApState,
        at: i64,
    ) -> PollResult {
        let mut r = observational_result(controller, CheckOutcome::Reachable, at);
        r.neighbors = None;
        r.judge_samples = true;
        r.samples = vec![Sample::gauge(
            yagra_common::METRIC_WLAN_AP_WALK_COMPLETE,
            1.0,
        )];
        r.wlan = Some(yagra_common::WlanInventory::bounded(
            yagra_common::WlanFlavor::Huawei,
            vec![yagra_common::WlanApObservation {
                mac: yagra_common::ApMac::new(mac),
                name: Some("ap-1".into()),
                serial: None,
                model: None,
                sw_version: None,
                ip: None,
                vendor_group: None,
                run_state: "fault".into(),
                state,
                clients: Some(2),
                cpu_pct: Some(5),
                mem_pct: None,
                temp_c: None,
                cpu_temp_c: None,
                power_state: None,
                static_ip_enabled: None,
                static_ip: None,
                radios: Vec::new(),
            }],
            1024,
        ));
        r
    }

    /// ADR-064 B2 through the real consumer loop: a controller that reports an imported AP down
    /// raises the AP node's own liveness alert — and the controller itself stays up, and the
    /// standby's view, arriving between the active's, neither clears nor doubles it.
    #[tokio::test]
    async fn an_ap_its_controller_reports_down_fires_on_the_ap_node_not_the_controller() {
        use yagra_common::WlanApState;
        let active = NodeId::new();
        let standby = NodeId::new();
        let mac = [0x60, 0x10, 0x9e, 0x0a, 0x03, 0xa0];
        let ap_node = uuid::Uuid::new_v4();
        let fanout = Arc::new(ApFanout::new());
        fanout.install(&[crate::topology::wireless::ApBinding {
            ap_id: yagra_common::ap_id(yagra_common::ApMac::new(mac)),
            node_id: ap_node,
            owner: None,
            static_ip: None,
        }]);
        let mut stream = Vec::new();
        // The active serves the AP first, then reports it failed; the standby reports it standby.
        stream.push(wlan_result(active, mac, WlanApState::Associated, 1_000));
        for i in 1..8 {
            stream.push(wlan_result(
                active,
                mac,
                WlanApState::NotAssociated,
                1_000 + i * 2,
            ));
            stream.push(wlan_result(
                standby,
                mac,
                WlanApState::Backup,
                1_001 + i * 2,
            ));
        }
        let alerts = Arc::new(crate::alerts::new_manager());
        alerts.set_config(crate::alerts::AlertConfig::new(
            vec![yagra_alert::rules::seeded_liveness_rule()],
            std::collections::HashMap::new(),
        ));
        let out = drive_ingest_with(&alerts, &NoReadingHandle::default(), fanout, stream).await;
        let fired: Vec<uuid::Uuid> = out
            .actions
            .iter()
            .filter_map(|a| match a {
                crate::alerts::NotifyAction::Fire(alert) => {
                    alert.subject.node().map(|n| n.as_uuid())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            fired,
            vec![ap_node],
            "exactly one down alert, on the AP's node"
        );
        assert_eq!(
            alerts.node_state(NodeId::from(ap_node)),
            Some(yagra_common::NodeState::Unreachable)
        );
        let ap_samples: Vec<f64> = out
            .metrics
            .iter()
            .filter(|m| m.node_id.as_uuid() == ap_node)
            .flat_map(|m| m.samples.iter())
            .filter(|s| s.metric == yagra_common::METRIC_WLAN_AP_UP)
            .map(|s| s.value)
            .collect();
        assert_eq!(ap_samples.first(), Some(&1.0), "the AP was up while served");
        assert!(
            ap_samples[1..].iter().all(|v| *v == 0.0),
            "the standby's view published a reading: {ap_samples:?}"
        );
    }

    /// ADR-064 Inc.G through the real consumer loop: every AP result the fan-out makes is noted as
    /// a report by the controller that made it. An AP its controller served twenty minutes ago and
    /// has not reported since reads `unknown`; one served now reads `ok`; the controller is not a
    /// reported node, so its own old `ok` is left alone.
    #[tokio::test]
    async fn the_consumer_notes_each_ap_report_so_a_silent_controllers_aps_read_unknown() {
        use yagra_common::{NodeState, WlanApState};
        let now = crate::fleet::pool_coverage::now_unix_ms();
        let (silent, answering) = (NodeId::new(), NodeId::new());
        let (mac_a, mac_b) = (
            [0x60, 0x10, 0x9e, 0x0a, 0x03, 0xa1],
            [0x60, 0x10, 0x9e, 0x0a, 0x03, 0xa2],
        );
        let (ap_a, ap_b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let fanout = Arc::new(ApFanout::new());
        fanout.install(&[
            crate::topology::wireless::ApBinding {
                ap_id: yagra_common::ap_id(yagra_common::ApMac::new(mac_a)),
                node_id: ap_a,
                owner: None,
                static_ip: None,
            },
            crate::topology::wireless::ApBinding {
                ap_id: yagra_common::ap_id(yagra_common::ApMac::new(mac_b)),
                node_id: ap_b,
                owner: None,
                static_ip: None,
            },
        ]);
        let long_ago = now - 20 * 60_000;
        let mut stream = Vec::new();
        for i in 0..3 {
            let mut ctl = wlan_result(silent, mac_a, WlanApState::Associated, long_ago + i);
            ctl.observational = false;
            stream.push(ctl);
            stream.push(wlan_result(
                answering,
                mac_b,
                WlanApState::Associated,
                now + i,
            ));
        }
        let alerts = Arc::new(crate::alerts::new_manager());
        alerts.set_config(crate::alerts::AlertConfig::new(
            vec![yagra_alert::rules::seeded_liveness_rule()],
            std::collections::HashMap::new(),
        ));
        let out = drive_ingest_with(&alerts, &NoReadingHandle::default(), fanout, stream).await;
        assert!(out.actions.is_empty(), "nothing fires: {:?}", out.actions);
        let (a, b) = (NodeId::from(ap_a), NodeId::from(ap_b));
        assert_eq!(alerts.node_liveness(a), Some(NodeState::Ok));
        assert_eq!(alerts.node_state(a), Some(NodeState::Unknown));
        assert_eq!(alerts.unreported_since(a), Some(long_ago + 2));
        assert_eq!(alerts.node_state(b), Some(NodeState::Ok));
        assert_eq!(alerts.unreported_since(b), None);
        // The silent controller's own result was a liveness result twenty minutes old; nobody
        // reports a controller, so its committed `ok` stands.
        assert_eq!(alerts.node_state(silent), Some(NodeState::Ok));
        assert_eq!(alerts.unreported_since(silent), None);
    }

    /// A band rule on the receive light level (warning at or below -20 dBm), for `node`, dwell 2 —
    /// the shape an operator writes for an optical port. The catalogue marks the metric
    /// per-interface, as the shipped one does.
    fn optical_engine(node: NodeId) -> Arc<AlertManager> {
        use yagra_common::{ScopeLevel, ThresholdBounds, ThresholdRule};
        let rule = yagra_common::StoredThreshold::new(
            Uuid::new_v4(),
            ScopeLevel::Global,
            Vec::new(),
            ThresholdRule::new(
                yagra_common::METRIC_IF_RX_POWER_DBM,
                ThresholdBounds {
                    warning_below: Some(-20.0),
                    ..ThresholdBounds::default()
                },
                2,
            ),
        );
        let alerts = Arc::new(crate::alerts::new_manager());
        alerts.set_config(
            yagra_alert::testkit::cfg(vec![rule], yagra_alert::testkit::meta_for(node))
                .with_per_interface(
                    [yagra_common::METRIC_IF_RX_POWER_DBM.to_owned()]
                        .into_iter()
                        .collect(),
                ),
        );
        alerts
    }

    /// What the optical job sends (`physical.rs::execute_optical`): observational, asking for its
    /// samples to be judged, one port's light level at -25 dBm.
    fn optical_result(node: NodeId, at: i64) -> PollResult {
        let mut r = observational_result(node, CheckOutcome::Reachable, at);
        r.neighbors = None;
        r.judge_samples = true;
        r.samples = vec![yagra_bus::Sample::interface(
            yagra_common::METRIC_IF_RX_POWER_DBM,
            yagra_common::IfIndex(7),
            -25.0,
            yagra_common::MetricKind::Gauge,
        )];
        r
    }

    /// 🚨 **A threshold on an optical light level used to be judged by nothing** (ADR-158 A10). The
    /// optical job's result is observational, and ingest returned before the engine for every such
    /// result — so the band was stored, listed in Settings, and never evaluated. The only test of it
    /// handed the engine a result without the mark.
    #[tokio::test]
    async fn an_observational_result_still_has_its_samples_judged() {
        let node = NodeId::new();
        let alerts = optical_engine(node);
        let out = drive_ingest_into(
            &alerts,
            &NoReadingHandle::default(),
            (1..4).map(|at| optical_result(node, at)).collect(),
        )
        .await;
        let fired: Vec<(String, Option<u32>)> = out
            .actions
            .iter()
            .filter_map(|a| match a {
                crate::alerts::NotifyAction::Fire(alert) => {
                    Some((alert.metric.clone(), alert.ifindex.map(|i| i.0)))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            fired,
            vec![(yagra_common::METRIC_IF_RX_POWER_DBM.to_owned(), Some(7))],
            "the port's light level crossed its band for the rule's dwell: {:?}",
            out.actions
        );
    }

    /// The other half, which must not move: a result that judges its samples still states nothing
    /// about liveness. Six `Error` outcomes are twice the seeded liveness dwell, and neither the
    /// node's state nor a liveness alert may follow from them.
    #[tokio::test]
    async fn an_observational_error_result_never_touches_liveness() {
        let node = NodeId::new();
        let alerts = optical_engine(node);
        let results = (1..7)
            .map(|at| {
                let mut r = optical_result(node, at);
                r.outcome = CheckOutcome::Error;
                r.samples.clear();
                r
            })
            .collect();
        let out = drive_ingest_into(&alerts, &NoReadingHandle::default(), results).await;
        assert!(
            out.actions.is_empty(),
            "a transceiver that would not answer is not an outage: {:?}",
            out.actions
        );
        assert_eq!(
            alerts.node_state(node),
            None,
            "the node has told the engine nothing about whether it is up"
        );
    }

    /// The Meraki shape (ADR-164), and the direction the two tests above leave open: a **judged**
    /// observational result reaches the engine, carrying a `Reachable` placeholder. A Meraki node is
    /// never pinged, so its availability tier is the only thing that speaks for liveness — and an
    /// uplink or traffic result arriving between two availability results must not answer for it.
    /// Before ADR-164 those tiers were ordinary results, so they did exactly that.
    #[tokio::test]
    async fn a_judged_observational_result_cannot_cancel_a_real_outage() {
        let node = NodeId::new();
        let mut stream = Vec::new();
        for i in 0..6 {
            stream.push(liveness_result(
                node,
                CheckOutcome::Unreachable,
                1_000 + i * 2,
            ));
            let mut uplink = observational_result(node, CheckOutcome::Reachable, 1_001 + i * 2);
            uplink.neighbors = None;
            uplink.judge_samples = true;
            uplink.samples = vec![Sample::gauge(
                yagra_common::METRIC_MERAKI_UPLINK_LOSS_PCT,
                0.0,
            )];
            stream.push(uplink);
        }
        let actions = drive_ingest(stream).await;
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, crate::alerts::NotifyAction::Fire(_))),
            "the device is down; a healthy uplink reading says nothing about that: {actions:?}"
        );
    }

    /// And a slow walk's count sample stays out of the rules, which is why the field exists at all
    /// rather than every observational sample being judged: the neighbour walk runs hourly, so its
    /// dwell would be counted in hours and the freshness sweep (`alerts/stale.rs`) would close what
    /// it opened.
    #[tokio::test]
    async fn a_slow_walks_count_sample_is_not_judged() {
        use yagra_common::{ScopeLevel, ThresholdBounds, ThresholdRule};
        let node = NodeId::new();
        let rule = yagra_common::StoredThreshold::new(
            Uuid::new_v4(),
            ScopeLevel::Global,
            Vec::new(),
            ThresholdRule::new(
                yagra_common::METRIC_SNMP_NEIGHBOR_COUNT,
                ThresholdBounds {
                    warning_below: Some(1.0),
                    ..ThresholdBounds::default()
                },
                1,
            ),
        );
        let alerts = Arc::new(crate::alerts::new_manager());
        alerts.set_config(yagra_alert::testkit::cfg(
            vec![rule],
            yagra_alert::testkit::meta_for(node),
        ));
        let results = (1..4)
            .map(|at| {
                let mut r = observational_result(node, CheckOutcome::Reachable, at);
                r.samples = vec![Sample::gauge(yagra_common::METRIC_SNMP_NEIGHBOR_COUNT, 0.0)];
                r
            })
            .collect();
        let out = drive_ingest_into(&alerts, &NoReadingHandle::default(), results).await;
        assert!(out.actions.is_empty(), "{:?}", out.actions);
        assert_eq!(out.metrics.len(), 3, "…while every count is still stored");
    }

    /// The backlog array a single-shard writer needs, for a test that spawns one directly.
    fn one_shard() -> Arc<[ShardBacklog]> {
        vec![ShardBacklog::default()].into()
    }

    /// A [`MetricStore`] whose `write_batch` succeeds or fails on demand, for exercising the VM
    /// writer's retry/spill bookkeeping without a network. The read methods are never hit here.
    struct FakeStore {
        fail: AtomicBool,
        /// Every node whose samples reached this store, in arrival order.
        seen: std::sync::Mutex<Vec<NodeId>>,
    }
    impl FakeStore {
        fn new(fail: bool) -> Self {
            Self {
                fail: AtomicBool::new(fail),
                seen: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn seen_nodes(&self) -> Vec<NodeId> {
            self.seen.lock().expect("seen mutex poisoned").clone()
        }
    }
    #[async_trait::async_trait]
    impl MetricStore for FakeStore {
        async fn write(&self, _result: &PollResult) {}
        async fn write_batch(&self, results: &[Arc<PollResult>]) -> bool {
            if !self.fail.load(Ordering::SeqCst) {
                let mut seen = self.seen.lock().expect("seen mutex poisoned");
                seen.extend(results.iter().map(|r| r.node_id));
            }
            !self.fail.load(Ordering::SeqCst)
        }
        async fn latest(&self, _k: &SeriesKey) -> Option<f64> {
            None
        }
        async fn range(&self, _k: &SeriesKey, _f: i64, _t: i64, _s: u64) -> Vec<MetricPoint> {
            Vec::new()
        }
        async fn rate_range(
            &self,
            _k: &SeriesKey,
            _f: i64,
            _t: i64,
            _s: u64,
            _l: u64,
        ) -> Vec<MetricPoint> {
            Vec::new()
        }
        async fn aggregate_latest(&self, _k: &SeriesKey) -> Option<f64> {
            None
        }
        async fn aggregate_range(
            &self,
            _k: &SeriesKey,
            _f: i64,
            _t: i64,
            _s: u64,
        ) -> Vec<MetricPoint> {
            Vec::new()
        }
        async fn top_nodes(&self, _m: &str, _a: store::TopAgg, _l: usize) -> Vec<(Uuid, f64)> {
            Vec::new()
        }
        async fn top_interfaces(
            &self,
            _m: store::InterfaceTopMetric,
            _a: store::TopAgg,
            _l: usize,
        ) -> Vec<(Uuid, i32, f64)> {
            Vec::new()
        }
        async fn interface_candidates(
            &self,
            _m: store::InterfaceTopMetric,
            _floor_bps: f64,
            _nodes: Option<&[Uuid]>,
        ) -> Option<Vec<(Uuid, i32, f64)>> {
            // Answers, with nothing — the read paths are not what this fake exercises.
            Some(Vec::new())
        }
        async fn fresh_node_ids(&self, _m: &[&str], _w: u64) -> Vec<Uuid> {
            Vec::new()
        }
        async fn interface_delta(
            &self,
            _d: store::DeltaDirection,
            _w: u64,
            _l: usize,
        ) -> Vec<(Uuid, i32, f64)> {
            Vec::new()
        }
        async fn throughput_range(
            &self,
            _f: i64,
            _t: i64,
            _s: u64,
        ) -> (Vec<MetricPoint>, Vec<MetricPoint>) {
            (Vec::new(), Vec::new())
        }
        async fn interface_throughput_range(
            &self,
            _n: Uuid,
            _i: i32,
            _f: i64,
            _t: i64,
            _s: u64,
        ) -> Vec<MetricPoint> {
            Vec::new()
        }
        // `node_series` / `node_metric_names`: the trait defaults (empty) are what this fake wants.
    }

    fn sample_result() -> Arc<PollResult> {
        Arc::new(PollResult {
            samples: vec![Sample::gauge("icmp_rtt_ms", 9.0)],
            ..PollResult::new(Uuid::nil(), NodeId::new(), 1, CheckOutcome::Reachable)
        })
    }

    // A failed VM batch is held in the bounded spill and retried; on recovery the spill drains.
    #[tokio::test(start_paused = true)]
    async fn vm_flush_spills_failed_batch_then_drains_on_recovery() {
        let fake = Arc::new(FakeStore::new(true)); // VM "down"
        let store: Arc<dyn MetricStore> = fake.clone();
        let mut spill: VecDeque<Vec<Arc<PollResult>>> = VecDeque::new();

        let mut buf = vec![sample_result()];
        flush_vm(&store, &mut buf, &mut spill, VM_SPILL_MAX_BATCHES).await;
        assert!(buf.is_empty(), "fresh buffer is taken by the flush");
        assert_eq!(spill.len(), 1, "a batch that fails every retry is spilled");

        // Still down: a later flush retries the spilled batch (fails) and keeps it.
        flush_vm(&store, &mut buf, &mut spill, VM_SPILL_MAX_BATCHES).await;
        assert_eq!(spill.len(), 1, "spill retained while VM is down");

        // Recover: the next flush drains the spill.
        fake.fail.store(false, Ordering::SeqCst);
        flush_vm(&store, &mut buf, &mut spill, VM_SPILL_MAX_BATCHES).await;
        assert!(
            spill.is_empty(),
            "spill drains once VM accepts writes again"
        );
    }

    // The spill is bounded: past the cap the oldest batch is dropped rather than growing unbounded.
    #[tokio::test(start_paused = true)]
    async fn vm_flush_bounds_the_spill() {
        let fake = Arc::new(FakeStore::new(true)); // permanently "down"
        let store: Arc<dyn MetricStore> = fake.clone();
        let mut spill: VecDeque<Vec<Arc<PollResult>>> = VecDeque::new();

        for _ in 0..(VM_SPILL_MAX_BATCHES + 5) {
            let mut buf = vec![sample_result()];
            flush_vm(&store, &mut buf, &mut spill, VM_SPILL_MAX_BATCHES).await;
        }
        assert_eq!(
            spill.len(),
            VM_SPILL_MAX_BATCHES,
            "spill never exceeds its bound; the oldest is dropped"
        );
    }

    /// A node's samples must always take the same route (order within a series), and the routes
    /// must be used evenly (a shard nobody reaches is a writer task doing nothing while another
    /// is the constraint again).
    #[test]
    fn shard_of_is_stable_and_spreads() {
        // Both id schemes this sees in production: v4 UUIDs, and the load rig's
        // `Uuid::from_u128(TAG << 64 | i)`, whose high half is a constant.
        const TAG: u128 = 0xF17E_0000_5EED_0000;
        let mut ids: Vec<NodeId> = (0..50_000u128)
            .map(|i| NodeId::from(uuid::Uuid::from_u128((TAG << 64) | i)))
            .collect();
        ids.extend((0..50_000).map(|_| NodeId::new()));
        assert_eq!(ids.len(), 100_000, "the floor: this examined 100,000 ids");

        for shards in [2usize, 3, 4, 8] {
            let mut buckets = vec![0usize; shards];
            for id in &ids {
                let first = shard_of(*id, shards);
                assert!(first < shards, "a shard index must address a real channel");
                assert_eq!(
                    first,
                    shard_of(*id, shards),
                    "the same node must always route to the same writer"
                );
                buckets[first] += 1;
            }
            let even = ids.len() / shards;
            let (lo, hi) = (even * 9 / 10, even * 11 / 10);
            for (shard, &n) in buckets.iter().enumerate() {
                assert!(
                    (lo..=hi).contains(&n),
                    "shards={shards}: shard {shard} took {n} of {} ids, outside +/-10% of {even}",
                    ids.len()
                );
            }
        }
    }

    /// 🚨 The failure this exists for: a writer task that was never started. Nothing about it is
    /// loud — the send succeeds until that shard's channel fills, then every result for the
    /// nodes that hash to it is shed forever, while the other shards look perfectly healthy.
    /// So drive one result **per shard** all the way to the store and demand all of them arrive.
    #[tokio::test]
    async fn every_shard_has_a_running_writer() {
        let fake = Arc::new(FakeStore::new(false));
        let store: Arc<dyn MetricStore> = fake.clone();
        let shutdown = CancellationToken::new();
        let vm = start_vm_writers(store, shutdown.clone());
        let shards = vm.shards();
        assert!(shards >= 1, "the floor: at least one writer was started");

        // One node per shard, found by search — the ids are opaque, so the routing decides.
        let mut per_shard: Vec<Option<NodeId>> = vec![None; shards];
        while per_shard.iter().any(Option::is_none) {
            let node = NodeId::new();
            per_shard[shard_of(node, shards)].get_or_insert(node);
        }

        for node in per_shard.iter().flatten() {
            let mut r = (*sample_result()).clone();
            r.node_id = *node;
            vm.try_send(&Arc::new(r)).expect("a fresh shard has room");
        }

        // Each writer wakes, drains and flushes; give them a moment rather than a fixed sleep.
        for _ in 0..200 {
            if fake.seen_nodes().len() >= shards {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let seen = fake.seen_nodes();
        for (shard, node) in per_shard.iter().enumerate() {
            let node = node.expect("every shard got a node");
            assert!(
                seen.contains(&node),
                "shard {shard} of {shards} never delivered its result: no writer is draining it"
            );
        }
        shutdown.cancel();
    }

    /// Splitting the tier must not multiply what it can hold. The bounds are divided, not
    /// repeated — at 24 ports a queued result is ~21 KB and a spilled batch up to 200 of them,
    /// so `N` copies of the single-writer bounds would be `N` times the tier's worst case.
    #[test]
    fn sharding_does_not_raise_the_metrics_tier_bound() {
        for shards in 1..=VM_WRITERS_MAX {
            assert!(
                per_shard_channel_cap(RESULT_PERSIST_CHANNEL_CAP, shards) * shards
                    <= RESULT_PERSIST_CHANNEL_CAP,
                "shards={shards}: queued results across the tier exceed the single-writer bound"
            );
            assert!(
                per_shard_spill_cap(shards) * shards <= VM_SPILL_MAX_BATCHES,
                "shards={shards}: spilled batches across the tier exceed the single-writer bound"
            );
        }
        // And one writer is the old design exactly, so `YAGRA_VM_WRITERS=1` cannot regress.
        assert_eq!(
            per_shard_channel_cap(RESULT_PERSIST_CHANNEL_CAP, 1),
            RESULT_PERSIST_CHANNEL_CAP
        );
        assert_eq!(per_shard_spill_cap(1), VM_SPILL_MAX_BATCHES);
    }

    /// The queue total an operator asks for is honoured, refused above the ceiling, and defaulted
    /// when they ask for nothing — the same three answers `writer_count_from` gives, and tested the
    /// same way, because reading the environment is a process-global mutation.
    ///
    /// 🚨 **The default has to stay byte-identical to the constant.** This knob exists so an A/B on
    /// a load rig can run the same image twice; if merely adding it moved the default, the two legs
    /// would not be comparable with anything measured before it.
    #[test]
    fn the_queue_total_is_the_constant_unless_an_operator_says_otherwise() {
        assert_eq!(queue_cap_from(None), METRICS_QUEUE_CAP_DEFAULT);
        assert_eq!(
            METRICS_QUEUE_CAP_DEFAULT,
            2 * RESULT_PERSIST_CHANNEL_CAP,
            "the measured shortfall was a factor of two; a default that drifts off that has lost \
             the measurement behind it"
        );
        assert_eq!(queue_cap_from(Some(16_384)), 16_384);
        assert_eq!(
            queue_cap_from(Some(RESULT_QUEUE_CAP_MAX + 1)),
            RESULT_QUEUE_CAP_MAX,
            "a number past the ceiling is clamped, not honoured"
        );
        // Whatever total is chosen, the division still holds the tier — not each shard — to it.
        for shards in 1..=VM_WRITERS_MAX {
            assert!(per_shard_channel_cap(16_384, shards) * shards <= 16_384);
        }
    }

    /// Every rendered value of one metric, whatever labels it carries.
    ///
    /// 🚨 The prefix is matched **up to its delimiter**. `yagra_vm_backlog_needed` is a prefix of
    /// `yagra_vm_backlog_needed_current`, so a plain `starts_with` would let one key answer for
    /// another and an absent series would look present.
    fn rendered_values(rendered: &str, metric: &str) -> Vec<f64> {
        rendered
            .lines()
            .filter(|line| {
                line.strip_prefix(metric)
                    .is_some_and(|rest| rest.starts_with('{') || rest.starts_with(' '))
            })
            .filter_map(|line| line.rsplit(' ').next())
            .filter_map(|value| value.parse::<f64>().ok())
            .collect()
    }

    /// **A healthy deployment must publish all four backlog keys, at zero.**
    ///
    /// 🚨 This is the bug ADR-108 Increment 3 shipped for a year, in a different file:
    /// The Prometheus recorder renders only the keys it has been handed at least once, so a
    /// series that first appears when something goes wrong is **absent** while nothing is wrong —
    /// and "absent" is the same text as "wired to a branch that never runs". An operator cannot
    /// tell those apart, and neither can an alert.
    #[tokio::test]
    async fn a_healthy_metrics_tier_publishes_every_backlog_key_at_zero() {
        let fake = Arc::new(FakeStore::new(false));
        let store: Arc<dyn MetricStore> = fake.clone();
        let shutdown = CancellationToken::new();
        let recorder = yagra_telemetry::prometheus::Recorder::new();
        let handle = recorder.handle();
        // Registration happens synchronously inside `start_vm_writers`, so the local recorder sees
        // it; anything the spawned writers publish later would not, and this test asserts nothing
        // about that.
        let vm =
            metrics::with_local_recorder(&recorder, || start_vm_writers(store, shutdown.clone()));
        let rendered = handle.render();

        let mut inspected = 0;
        for key in [
            "yagra_vm_backlog_needed_current",
            "yagra_vm_backlog_needed_high_water",
            "yagra_vm_backlog_needed_window_peak",
            "yagra_vm_backlog_windows_total",
            "yagra_vm_backlog_short_windows_total",
        ] {
            let values = rendered_values(&rendered, key);
            assert_eq!(
                values.len(),
                vm.shards(),
                "{key} is missing a shard (or absent entirely) in:\n{rendered}"
            );
            assert!(
                values.iter().all(|v| *v == 0.0),
                "{key} did not start at zero: {values:?}"
            );
            inspected += values.len();
        }
        // And the counters that only move when something fails — measured absent on a healthy
        // deployment before `register_failure_counters_at_zero` existed, which is the whole point:
        // these five are the ones an operator alerts on.
        // The two dropped counters carry two reasons each: a full queue, and a writer that has
        // stopped (ADR-158).
        for (key, series) in [
            ("yagra_result_metrics_persist_dropped_total", 2),
            ("yagra_result_meta_persist_dropped_total", 2),
            ("yagra_vm_samples_dropped_total", 1),
            ("yagra_vm_write_retries_total", 1),
            ("yagra_result_history_persist_fallback_total", 1),
        ] {
            let values = rendered_values(&rendered, key);
            assert_eq!(
                values.len(),
                series,
                "{key} is missing a series, so a healthy deployment and a broken wiring read the \
                 same — add it to register_failure_counters_at_zero. Rendered:\n{rendered}"
            );
            assert!(
                values.iter().all(|v| *v == 0.0),
                "{key} did not start at zero"
            );
            inspected += values.len();
        }
        // The floor counts what was inspected, not what was found wrong: a renderer that stopped
        // matching would otherwise report a clean tree.
        assert!(inspected >= 10, "only {inspected} series were inspected");
        shutdown.cancel();
    }

    /// **The estimate has to keep counting past the cap, which is the whole point of it.**
    ///
    /// Once the queue is full its depth stops moving, so depth alone says "8,192" at every load
    /// above the cap and a deployment shedding ten thousand results a second looks exactly like one
    /// shedding ten. Adding the sheds back answers the only question that can size the queue —
    /// where an unbounded one would have stood.
    #[tokio::test]
    async fn the_backlog_estimate_keeps_counting_past_the_cap() {
        let cap = 4;
        // `_rx` is bound, not dropped: a closed channel refuses with `Closed`, not `Full`, and this
        // test is about the full case.
        let (tx, _rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(cap);
        let vm = VmWriters::from_senders(vec![tx]);
        let result = sample_result();

        for _ in 0..cap {
            vm.try_send(&result)
                .expect("the queue has room until it is full");
        }
        let shed = 7;
        for _ in 0..shed {
            assert!(
                matches!(vm.try_send(&result), Err(TrySendError::Full(_))),
                "a full queue must shed rather than block"
            );
        }

        assert_eq!(
            vm.backlog_estimate(0),
            cap + shed,
            "the estimate stopped at the cap, so it cannot say how short the queue was"
        );
        assert_eq!(
            vm.backlog[0].close_window(),
            (cap + shed, shed),
            "closing the window must report both the peak and what it cost"
        );
        assert_eq!(
            vm.backlog[0].close_window(),
            (0, 0),
            "a folded window starts the next one from nothing"
        );
    }

    /// **The fold has two triggers and the clock is the one that matters.**
    ///
    /// 🚨 This test exists because the first version had only the empty-queue trigger, and that
    /// version passed every test in this file. On the load rig at 2,500 results/s the writer
    /// drains, flushes, and by the time it looks at the queue more has arrived — so the window
    /// folded **once in 285 seconds**, and `yagra_vm_backlog_windows_total`,
    /// `yagra_vm_backlog_short_windows_total` and the shortfall warning were all dead at exactly
    /// the load they exist for, while a healthy-looking `0` was published for each. An instrument
    /// that stops working under load is worse than none, because it reads the same as calm.
    #[test]
    fn the_window_folds_on_an_empty_queue_and_also_on_the_clock() {
        use std::time::Duration;
        assert!(
            window_is_due(true, Duration::ZERO),
            "an empty queue folds the window straight away"
        );
        assert!(
            !window_is_due(false, Duration::ZERO),
            "a busy queue with time left on the window must not fold"
        );
        assert!(
            window_is_due(false, BACKLOG_WINDOW),
            "THE ONE THAT WAS MISSING: a queue that never empties still folds when its time is up"
        );
        assert!(
            !window_is_due(false, BACKLOG_WINDOW - Duration::from_millis(1)),
            "the window must not fold early"
        );
        assert!(
            BACKLOG_WINDOW >= Duration::from_secs(30),
            "a window shorter than the stall it measures would split one incident across two"
        );
    }
    /// **The window is folded by the writer, and folding on time is the half that was missing.**
    ///
    /// 🚨 The first version folded only when the queue was observed empty. That is what this test
    /// exercises, and it passed — while on the load rig at 2,500 results/s the queue is never
    /// observed empty and the fold happened **once in 285 seconds**, leaving the counters and the
    /// warning dead in exactly the conditions they exist for. So the decision itself is tested
    /// next door (`the_window_folds_on_an_empty_queue_and_also_on_the_clock`); this one keeps the
    /// wiring honest — that the writer calls it at all.
    #[tokio::test]
    async fn the_writer_folds_the_backlog_window_when_its_queue_empties() {
        let fake = Arc::new(FakeStore::new(false));
        let store: Arc<dyn MetricStore> = fake.clone();
        let shutdown = CancellationToken::new();
        let vm = start_vm_writers(store, shutdown.clone());
        let shards = vm.shards();

        // One node per shard, found by search — the ids are opaque, so the routing decides.
        let mut per_shard: Vec<Option<NodeId>> = vec![None; shards];
        while per_shard.iter().any(Option::is_none) {
            let node = NodeId::new();
            per_shard[shard_of(node, shards)].get_or_insert(node);
        }
        for node in per_shard.iter().flatten() {
            let mut r = (*sample_result()).clone();
            r.node_id = *node;
            vm.try_send(&Arc::new(r)).expect("a fresh shard has room");
        }
        assert!(
            (0..shards).any(|s| vm.backlog_estimate(s) > 0),
            "the sender did not record a backlog, so this test would pass vacuously"
        );

        for _ in 0..200 {
            if fake.seen_nodes().len() >= shards {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // The flush is what closes the episode, and it happens just after the store is called.
        for _ in 0..200 {
            if (0..shards).all(|s| vm.backlog_estimate(s) == 0) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        for shard in 0..shards {
            assert_eq!(
                vm.backlog_estimate(shard),
                0,
                "shard {shard} of {shards} still carries its peak after the queue emptied: \
                 the writer is not closing episodes"
            );
        }
        shutdown.cancel();
    }

    /// The linger has to do both halves: hold a partial batch back long enough for the rest of it
    /// to arrive, and never hold it longer than that. Time is paused, so this is deterministic —
    /// the clock only moves when the test moves it.
    #[tokio::test(start_paused = true)]
    async fn a_partial_batch_waits_for_the_linger_and_no_longer() {
        let fake = Arc::new(FakeStore::new(false));
        let store: Arc<dyn MetricStore> = fake.clone();
        let shutdown = CancellationToken::new();
        let (tx, rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        tokio::spawn(run_vm_writer(
            rx,
            store,
            shutdown.clone(),
            0,
            8,
            one_shard(),
        ));

        tx.send(sample_result())
            .await
            .expect("the writer is listening");
        tokio::time::sleep(VM_BATCH_LINGER / 2).await;
        assert!(
            fake.seen_nodes().is_empty(),
            "a one-result batch must wait for company rather than pay a whole POST for itself"
        );

        tokio::time::sleep(VM_BATCH_LINGER).await;
        assert_eq!(
            fake.seen_nodes().len(),
            1,
            "and it must be posted when the linger expires, not held for a batch that never comes"
        );
        shutdown.cancel();
    }

    /// 🚨 The linger is inside the receive arm, so a naive implementation makes shutdown wait it
    /// out — once per writer, on every stop. The cancel branch is `biased` and first for that
    /// reason, and this is what says so.
    #[tokio::test(start_paused = true)]
    async fn shutdown_does_not_wait_out_the_linger() {
        let fake = Arc::new(FakeStore::new(false));
        let store: Arc<dyn MetricStore> = fake.clone();
        let shutdown = CancellationToken::new();
        let (tx, rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        tokio::spawn(run_vm_writer(
            rx,
            store,
            shutdown.clone(),
            0,
            8,
            one_shard(),
        ));

        tx.send(sample_result())
            .await
            .expect("the writer is listening");
        tokio::task::yield_now().await; // let the writer take it and start lingering
        let before = tokio::time::Instant::now();
        shutdown.cancel();
        for _ in 0..50 {
            if !fake.seen_nodes().is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.seen_nodes().len(),
            1,
            "the pending batch is flushed on cancel"
        );
        assert!(
            before.elapsed() < VM_BATCH_LINGER,
            "cancel must cut the linger short, not wait it out"
        );
    }

    /// How many writers to run, from the two inputs that decide it. The operator's number wins up
    /// to the cap; above it the cap wins and the log says so, because silently running 4 when the
    /// operator asked for 16 is the kind of thing found months later.
    #[test]
    fn writer_count_respects_the_operator_then_the_cores_then_the_cap() {
        assert_eq!(writer_count_from(Some(1), 32), 1, "1 is the old design");
        assert_eq!(
            writer_count_from(Some(3), 2),
            3,
            "the operator's number wins over the cores"
        );
        assert_eq!(
            writer_count_from(Some(64), 32),
            VM_WRITERS_MAX,
            "above the cap is clamped"
        );
        assert_eq!(
            writer_count_from(None, 1),
            1,
            "a one-core box gets one writer"
        );
        assert_eq!(writer_count_from(None, 2), 2, "and a two-core box two");
        assert_eq!(
            writer_count_from(None, 32),
            VM_WRITERS_MAX,
            "cores are capped too"
        );
    }

    /// `yagra_persist_queue_depth{stream="metrics"}` keeps meaning "results waiting for the
    /// metrics tier", which is now a sum rather than one channel's length.
    #[tokio::test]
    async fn queue_depth_is_the_sum_across_shards() {
        let (tx0, _rx0) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let (tx1, _rx1) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let vm = VmWriters::from_senders(vec![tx0, tx1]);
        assert_eq!(vm.depth(), 0, "nothing queued yet");

        // Two nodes that land on different shards, so both channels get something.
        let mut per_shard: Vec<Option<NodeId>> = vec![None; 2];
        while per_shard.iter().any(Option::is_none) {
            let node = NodeId::new();
            per_shard[shard_of(node, 2)].get_or_insert(node);
        }
        for node in per_shard.iter().flatten() {
            let mut r = (*sample_result()).clone();
            r.node_id = *node;
            vm.try_send(&Arc::new(r)).expect("room in both shards");
        }
        assert_eq!(vm.depth(), 2, "one queued in each shard, counted once each");
    }

    /// ADR-208: a `sysName` reaches the PG writer trimmed, a result carrying nothing else still
    /// makes a record, and one the device should not be saying (a control character) is dropped on
    /// this edge rather than cleaned up into a name nobody configured.
    #[test]
    fn a_sys_name_reaches_the_pg_writer_only_when_it_is_a_plain_name() {
        let (metrics_tx, _metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(8);
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(8);
        let result = |name: String| {
            let mut r: PollResult = serde_json::from_str(
                r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                    "node_id":"00000000-0000-0000-0000-000000000000",
                    "at_unix_ms":0,"outcome":"reachable"}"#,
            )
            .expect("a result");
            r.sys_name = Some(name);
            r
        };
        persist_metrics_and_meta(
            &NoReadingHandle::default().admit(result(" sw-01 ".to_owned())),
            &vm,
            &meta_tx,
        );
        let rec = meta_rx
            .try_recv()
            .expect("the record reaches the PG writer");
        assert_eq!(rec.sys_name.as_deref(), Some("sw-01"));

        persist_metrics_and_meta(
            &NoReadingHandle::default().admit(result(format!("sw{}01", char::from(27)))),
            &vm,
            &meta_tx,
        );
        assert!(
            meta_rx.try_recv().is_err(),
            "a name carrying a control character makes no record"
        );
    }

    /// The metadata writer over a real database, as the leader runs it.
    async fn meta_stores(
        pool: &sqlx::PgPool,
        alerts: Arc<AlertManager>,
    ) -> (
        MetaStores,
        Arc<crate::alerts::sink::testkit::FakeHistory>,
        Arc<crate::alerts::sink::testkit::FakeNotifier>,
    ) {
        let history = Arc::new(crate::alerts::sink::testkit::FakeHistory::default());
        let notifier = Arc::new(crate::alerts::sink::testkit::FakeNotifier::default());
        let stores = MetaStores {
            repo: Arc::new(yagra_base::pgtest::repo(pool.clone())),
            dns: Arc::new(dns_check::DnsCheckRepo::new(pool.clone())),
            neighbors: Arc::new(neighbors::NeighborRepo::new(pool.clone())),
            l3: Arc::new(l3::L3Repo::new(pool.clone())),
            vlans: Arc::new(crate::topology::vlans::VlanRepo::new(pool.clone())),
            arp: Arc::new(arp::ArpRepo::new(pool.clone())),
            locations: Arc::new(crate::discover::fdb::EndpointLocationRepo::new(
                pool.clone(),
            )),
            routing: Arc::new(l3_routing::RoutingRepo::new(pool.clone())),
            wireless: Arc::new(crate::topology::wireless::WirelessRepo::new(pool.clone())),
            classifier: Arc::new(crate::discover::classification::Classifier::empty()),
            alerts,
            replaced: Arc::new(crate::alerts::sink::RecordingSink::new(
                history.clone(),
                notifier.clone(),
                "a test transition",
            )),
            audit: Arc::new(yagra_auth::audit::AuditRepo::new(pool.clone())),
        };
        (stores, history, notifier)
    }

    /// One read's identity for the writer, as the ingest edge would hand it over.
    fn identity_record(node: Uuid, oid: &str, descr: &str, name: &str) -> MetaRecord {
        let (metrics_tx, _metrics_rx) = tokio::sync::mpsc::channel::<Arc<PollResult>>(1);
        let vm = VmWriters::from_senders(vec![metrics_tx]);
        let (meta_tx, mut meta_rx) = tokio::sync::mpsc::channel::<MetaRecord>(1);
        let mut r: PollResult = serde_json::from_str(
            r#"{"job_id":"00000000-0000-0000-0000-000000000000",
                "node_id":"00000000-0000-0000-0000-000000000000",
                "at_unix_ms":0,"outcome":"reachable"}"#,
        )
        .expect("a result");
        r.node_id = yagra_common::NodeId::from(node);
        r.sys_object_id = Some(oid.to_owned());
        r.sys_descr = Some(descr.to_owned());
        r.sys_name = Some(name.to_owned());
        r.serial_number = Some("FOC0000X0AA".to_owned());
        persist_metrics_and_meta(&NoReadingHandle::default().admit(r), &vm, &meta_tx);
        meta_rx.try_recv().expect("a record")
    }

    /// ADR-208 end to end through the writer: a node that nobody renamed follows its device's
    /// `sysName` on the second read and the audit log says so; a node whose device reads as a
    /// different model keeps every identity column, its name included, and raises one "device
    /// replaced" alert that is recorded and delivered — and closes once the device reads as the
    /// stored model again.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_writer_follows_a_sys_name_and_holds_a_replaced_device(pool: sqlx::PgPool) {
        let follows = yagra_base::pgtest::node(&pool, "10.0.0.1", 1, None).await;
        let replaced = yagra_base::pgtest::node(&pool, "10.0.0.2", 2, None).await;
        let alerts = Arc::new(crate::alerts::new_manager());
        let (stores, history, notifier) = meta_stores(&pool, alerts.clone()).await;
        let c3750 = "1.3.6.1.4.1.9.1.516";
        let c9300 = "1.3.6.1.4.1.9.1.2494";
        // The replaced node already holds a model; the other is read for the first time.
        stores
            .repo
            .update_snmp_identity_batch(&[(replaced, Some(c3750.to_owned()), None)])
            .await
            .expect("seed");

        for _ in 0..2 {
            let mut buf = vec![
                identity_record(follows, c3750, "Cisco IOS Software, C3750", "sw-01"),
                identity_record(replaced, c9300, "Cisco IOS XE Software, C9300", "sw-02"),
            ];
            flush_meta(&stores, &mut buf).await;
        }

        let row = |id: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, Option<String>, Option<String>, Option<String>)>(
                    "SELECT name, sys_object_id, sys_descr, serial_number FROM nodes WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("read")
            }
        };
        assert_eq!(
            row(follows).await,
            (
                "sw-01".to_owned(),
                Some(c3750.to_owned()),
                Some("Cisco IOS Software, C3750".to_owned()),
                Some("FOC0000X0AA".to_owned()),
            )
        );
        assert_eq!(
            row(replaced).await,
            ("10.0.0.2".to_owned(), Some(c3750.to_owned()), None, None),
            "a replaced device writes nothing — not its name, its sysDescr or its serial"
        );

        let audit: Vec<(String, String)> =
            sqlx::query_as("SELECT username, action FROM audit_log ORDER BY at")
                .fetch_all(&pool)
                .await
                .expect("audit");
        assert_eq!(
            audit,
            vec![(
                "system".to_owned(),
                format!(
                    "system.node.rename_from_sysname node={follows} from=\"10.0.0.1\" to=\"sw-01\""
                ),
            )]
        );

        let open = alerts.active_alerts();
        assert_eq!(open.len(), 1, "raised once, though read twice: {open:?}");
        assert_eq!(open[0].node(), Some(yagra_common::NodeId::from(replaced)));
        assert_eq!(open[0].metric, yagra_alert::engine::DEVICE_REPLACED_METRIC);
        assert_eq!(history.rows.lock().expect("rows").len(), 1, "recorded");
        assert_eq!(
            notifier.delivered.lock().expect("delivered").len(),
            1,
            "delivered"
        );

        // The device reads as the stored model again: closed, recorded and delivered.
        let mut buf = vec![identity_record(
            replaced,
            c3750,
            "Cisco IOS Software, C3750",
            "sw-02",
        )];
        flush_meta(&stores, &mut buf).await;
        assert!(alerts.active_alerts().is_empty());
        assert_eq!(history.rows.lock().expect("rows").len(), 2);
        assert_eq!(notifier.delivered.lock().expect("delivered").len(), 2);
    }
}
