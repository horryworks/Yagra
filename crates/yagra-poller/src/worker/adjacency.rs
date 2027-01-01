// SPDX-License-Identifier: AGPL-3.0-only
//! The adjacency walks: who this device is next to, at layer 2 and layer 3 (ADR-038, ADR-043), and
//! how its ports are configured to carry VLANs (ADR-201).
//!
//! Six checks — CDP/LLDP neighbours, interface addresses, ARP / IPv6 neighbours, routing
//! adjacency, port VLANs and the MAC address table (ADR-303) — that share one contract: **they are observational**. Each sets
//! `PollResult.observational`, so the result is persisted and never reaches the liveness state
//! machine. That is not tidiness. An hourly neighbour walk that failed would otherwise page someone
//! for a healthy device, and one that succeeded would cancel a real outage ICMP had already found.
//!
//! ⚠️ Like [`super::physical`], the interpretation lives in pure siblings — [`crate::neighbors`],
//! [`crate::l3`], [`crate::arp`], [`crate::routing`], [`crate::vlans`], [`crate::fdb`] — which take walked rows and
//! return a normalized set. This file holds the sessions and nothing else.
//!
//! Each also reports `Some(empty)` and `None` differently on purpose: a device with no neighbours
//! replaces the stored set (a real observation), while a failed walk sends nothing at all, so core
//! never records "every link disappeared" because a walk timed out.

use super::*;
use crate::{fdb, vlans};
use yagra_common::{FdbDialect, FdbSnapshot};

/// Whether a walk heard everything it asked for, so that its rows may replace what core has stored
/// (ADR-110 Increment 13, decisions 8 and 9). A part of the answer would drop what it is missing.
///
/// Two things still count as an answer: the row cap, which is the same on every read, and a column
/// the device refuses with an error (`broke_off`) — one that always does would otherwise keep the
/// node without a result for good.
fn finished(walk: &yagra_transport::InstanceWalk, max_rows: usize) -> bool {
    walk.every_column_answered || walk.rows.len() >= max_rows
}

/// Execute a CDP/LLDP neighbour walk (v2c or v3, selected by `walker`) — ADR-038.
///
/// Three properties distinguish this from every other arm:
///
/// * The result is **observational**: it says nothing about the node's reachability. `outcome` is
///   fixed at `Reachable` and core ignores it, because either alternative is a real bug — reporting
///   `Unreachable` on a failed hourly walk pages someone for a healthy device, and reporting
///   `Reachable` unconditionally would cancel a genuine outage ICMP had detected.
/// * `neighbors` is `Some` **only when the walk actually produced rows to interpret**. A transport
///   failure sends `None`, so core writes nothing rather than recording "every link disappeared".
/// * A device that simply has no neighbours sends `Some(empty)`, which *does* replace the stored
///   set — that is a real observation, and it is how an unplugged switch stops showing stale peers.
pub(super) async fn execute_neighbors(
    job: &PollJob,
    transport: &dyn Transport,
    at_unix_ms: i64,
    columns: &[yagra_bus::SnmpNeighborColumn],
    timeout: Duration,
    walker: &SnmpWalker,
) -> PollResult {
    // The declared columns plus the ones this poller walks on its own (ADR-180). Both the walk and
    // the assembly read the widened list, or the appended rows would be walked and then ignored.
    let columns = &crate::neighbors::with_poller_columns(columns);
    let bases: Vec<String> = columns.iter().map(|c| c.oid.clone()).collect();
    let mut r = result(job, at_unix_ms, CheckOutcome::Reachable, Vec::new());
    r.observational = true;
    match walker
        .walk_instance_columns(
            transport,
            job.target,
            &bases,
            timeout,
            yagra_common::MAX_NEIGHBOR_WALK_ROWS,
        )
        .await
    {
        Ok(walk) if !finished(&walk, yagra_common::MAX_NEIGHBOR_WALK_ROWS) => {
            walk_log::unfinished(
                job,
                "neighbors",
                walk.rows.len(),
                bases.len() > 1 || !walk.rows.is_empty(),
            );
        }
        Ok(walk) => {
            walk_log::completed(job, "neighbors", walk.broke_off);
            let rows = walk.rows;
            let set = crate::neighbors::assemble(columns, &rows);
            if set.truncated {
                metrics::counter!("yagra_neighbor_rows_truncated_total").increment(1);
                tracing::warn!(
                    job_id = %job.job_id,
                    kept = set.len(),
                    "neighbour set exceeded the per-node cap; the excess was dropped"
                );
            }
            r.samples.push(Sample::gauge(
                yagra_common::METRIC_SNMP_NEIGHBOR_COUNT,
                set.len() as f64,
            ));
            r.neighbors = Some(set);
        }
        Err(err) => {
            // No set, no count sample: the poll observed nothing, and saying "0 neighbours" here
            // would be a claim the walk never made.
            walk_log::failed(job, "neighbors", &err);
        }
    }
    r
}

/// Execute an interface-address walk (v2c or v3, selected by `walker`) — ADR-043.
///
/// Structurally identical to [`execute_neighbors`], and for the same three reasons:
///
/// * The result is **observational**. An hourly address walk that timed out must not push
///   `Unreachable` into the dwell window ICMP owns, and must not report `Reachable` either — that
///   would cancel a genuine outage. It has nothing to say about liveness, so it says nothing.
/// * `l3` is `Some` **only when the walk actually produced rows**. A transport failure sends `None`,
///   so core writes nothing rather than recording that the device lost its addressing — which, one
///   derivation later, would read as every link through that node disappearing.
/// * A device with no addresses to report sends `Some(empty)`, which *does* replace the stored
///   snapshot. That is a real observation.
pub(super) async fn execute_l3(
    job: &PollJob,
    transport: &dyn Transport,
    at_unix_ms: i64,
    columns: &[yagra_bus::SnmpL3Column],
    timeout: Duration,
    walker: &SnmpWalker,
) -> PollResult {
    let bases: Vec<String> = columns.iter().map(|c| c.oid.clone()).collect();
    let mut r = result(job, at_unix_ms, CheckOutcome::Reachable, Vec::new());
    r.observational = true;
    match walker
        .walk_instance_columns(
            transport,
            job.target,
            &bases,
            timeout,
            yagra_common::MAX_L3_WALK_ROWS,
        )
        .await
    {
        Ok(walk) if !finished(&walk, yagra_common::MAX_L3_WALK_ROWS) => {
            walk_log::unfinished(
                job,
                "addresses",
                walk.rows.len(),
                bases.len() > 1 || !walk.rows.is_empty(),
            );
        }
        Ok(walk) => {
            walk_log::completed(job, "addresses", walk.broke_off);
            let rows = walk.rows;
            let snapshot = crate::l3::assemble(columns, &rows);
            if snapshot.truncated {
                metrics::counter!("yagra_l3_rows_truncated_total").increment(1);
                tracing::warn!(
                    job_id = %job.job_id,
                    kept = snapshot.len(),
                    "interface-address set exceeded the per-node cap; the excess was dropped"
                );
            }
            r.samples.push(Sample::gauge(
                yagra_common::METRIC_SNMP_L3_ADDRESS_COUNT,
                snapshot.len() as f64,
            ));
            r.l3 = Some(snapshot);
        }
        Err(err) => {
            // No snapshot, no count sample: the poll observed nothing, and saying "0 addresses"
            // here would be a claim the walk never made.
            walk_log::failed(job, "addresses", &err);
        }
    }
    r
}

/// Execute a port VLAN walk (v2c or v3, selected by `walker`) — ADR-201.
///
/// Observational like the walks above, with one difference that matters: the snapshot is sent
/// **only when every column answered**. The other walks read each column on its own, but this one
/// reads a port across several (Cisco's status beside its allowed list, Huawei's port number beside
/// its ifIndex), and a column that timed out between two that answered reads exactly like a device
/// that does not implement it — a whole switch of trunks would then read as access ports, or as
/// no switch ports at all. An agent answering that it does not implement a column still counts as
/// answered, which is what lets YunShan, with no operating-mode column, through.
pub(super) async fn execute_vlans(
    job: &PollJob,
    transport: &dyn Transport,
    at_unix_ms: i64,
    dialect: yagra_common::VlanDialect,
    timeout: Duration,
    walker: &SnmpWalker,
) -> PollResult {
    let mut r = result(job, at_unix_ms, CheckOutcome::Reachable, Vec::new());
    r.observational = true;
    let columns = crate::vlans::columns(dialect);
    if columns.is_empty() {
        tracing::debug!(job_id = %job.job_id, "VLAN walk for a dialect this poller does not know");
        return r;
    }
    let job_timeout = timeout;
    let timeout = vlan_column_timeout(job_timeout);
    let started = std::time::Instant::now();
    match walker
        .walk_instance_columns(transport, job.target, &columns, timeout, MAX_VLAN_WALK_ROWS)
        .await
    {
        // The row budget ends a column as answered (the walker stops asking, it does not fail), so
        // the column flag alone cannot tell a full table from one cut at the cap — the same
        // reasoning as the ENTITY index walk in `physical.rs`.
        Ok(walk) if walk.every_column_answered && walk.rows.len() < MAX_VLAN_WALK_ROWS => {
            walk_log::completed(job, "vlans", walk.broke_off);
            let ports = crate::vlans::assemble(dialect, &walk.rows);
            let names = match name_walk_timeout(job_timeout, started.elapsed()) {
                Some(t) => walk_vlan_names(job, transport, dialect, t, walker).await,
                None => {
                    metrics::counter!("yagra_vlan_name_walk_incomplete_total").increment(1);
                    tracing::debug!(job_id = %job.job_id, "VLAN name walk skipped; no time left");
                    None
                }
            };
            r.vlans = Some(ports.with_names(names));
        }
        Ok(walk) => {
            // A walk that filled its row budget lands here too, whichever column it was cut in.
            metrics::counter!("yagra_vlan_walk_incomplete_total").increment(1);
            // Info, not debug: this is the line that says how far short a slow device fell, and it
            // comes at most once an hour per node (ADR-201 Increment 2).
            tracing::info!(
                node_id = %job.node_id,
                rows = walk.rows.len(),
                elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "VLAN walk incomplete; nothing sent"
            );
        }
        Err(err) => {
            walk_log::failed(job, "vlans", &err);
        }
    }
    r
}

/// Walk the VLAN names a device defines — ADR-257 decision 2.
///
/// A walk of its own, after the port walk, so a device without the name table (or one that times
/// out on it) still sends its ports. `None` — "names not read" — whenever this walk cannot vouch
/// for a whole table: a column that did not answer, the row budget reached, an error, or an empty
/// table (see `vlans::assemble_names`). A surface marks a VLAN "not defined" only on `Some`.
async fn walk_vlan_names(
    job: &PollJob,
    transport: &dyn Transport,
    dialect: yagra_common::VlanDialect,
    timeout: Duration,
    walker: &SnmpWalker,
) -> Option<Vec<yagra_common::VlanName>> {
    let columns = crate::vlans::name_columns(dialect);
    if columns.is_empty() {
        return None;
    }
    match walker
        .walk_instance_columns(transport, job.target, &columns, timeout, MAX_VLAN_NAME_ROWS)
        .await
    {
        Ok(walk) if walk.every_column_answered && walk.rows.len() < MAX_VLAN_NAME_ROWS => {
            walk_log::completed(job, "vlan_names", walk.broke_off);
            crate::vlans::assemble_names(dialect, &walk.rows)
        }
        Ok(walk) => {
            metrics::counter!("yagra_vlan_name_walk_incomplete_total").increment(1);
            walk_log::unfinished(
                job,
                "vlan_names",
                walk.rows.len(),
                columns.len() > 1 || !walk.rows.is_empty(),
            );
            None
        }
        Err(err) => {
            walk_log::failed(job, "vlan_names", &err);
            None
        }
    }
}

/// The shortest per-round-trip wait the VLAN walks use (ADR-201 Increment 2). The walk's budget is
/// eight of these, so this also takes it from 16 s to 40 s.
///
/// **Why not the job's own 2 s.** Measured on the PoC: a two-member Huawei S6730 stack (VRP 5.170,
/// 230 interfaces) spent the whole 16 s budget on the first six of Huawei's twelve columns, every
/// hour, so its ports never once showed a VLAN — the walk sends nothing unless every column
/// answered. VRP is slow on Huawei's own tables (the patch table in ADR-138 Increment 4 is the
/// same habit), and the trunk and hybrid columns carry 256 bytes per port each.
///
/// ⚠️ 40 s is an estimate, not a measurement: the six columns not reached include four of those
/// heavy ones. The name walk runs after it, so its wait is what is left: [`name_walk_timeout`].
const VLAN_COLUMN_TIMEOUT: Duration = Duration::from_secs(5);

/// The wait for the VLAN walks: [`VLAN_COLUMN_TIMEOUT`], or the job's own when that is longer — a
/// job already more patient is never made less so.
fn vlan_column_timeout(job_timeout: Duration) -> Duration {
    job_timeout.max(VLAN_COLUMN_TIMEOUT)
}

/// The name walk's wait, sized to what the port walk left of `table_plan`'s single-flight floor, or
/// `None` when too little is left to walk at all.
///
/// The two walks run back to back on one device, and a one-minute job queued behind them waits only
/// 60 s before it is shed. At 5 s each the pair could hold the device for 80 s (the bug hunt for
/// v0.3.81 found that), so the name walk gets the floor, less the overrun one walk may run past
/// its deadline, less what the port walk took, spread over its budget's round trips. Never longer
/// than the port walk's own wait, and never under [`NAME_WALK_MIN_TIMEOUT`]: below that the walk is
/// skipped and the ports are sent without names, which a surface already reads as "names not read".
/// They run one after the other, not together, on purpose: the device is slow, and two walks at once
/// would make each slower (`limiter.rs`'s single-flight rule).
fn name_walk_timeout(job_timeout: Duration, port_walk_took: Duration) -> Option<Duration> {
    let left = super::table_plan::SINGLE_FLIGHT_FLOOR
        .saturating_sub(super::table_plan::SINGLE_FLIGHT_OVERRUN)
        .saturating_sub(port_walk_took);
    let per = left / yagra_transport::WALK_BUDGET_TIMEOUTS;
    (per >= NAME_WALK_MIN_TIMEOUT).then(|| per.min(vlan_column_timeout(job_timeout)))
}

/// The shortest wait the name walk is given. Under a second a busy agent misses its answer and the
/// table comes back incomplete anyway.
const NAME_WALK_MIN_TIMEOUT: Duration = Duration::from_secs(1);

/// The most rows the name walk may collect: three columns over every usable VLAN ID, under one VTP
/// domain, is 12,282. A device answering more is out of spec, and its names are not sent.
const MAX_VLAN_NAME_ROWS: usize = 16_384;

/// The most rows one VLAN walk may collect across all its columns. Estimated, not measured: the
/// largest device walked for ADR-201 (a four-member Huawei stack, 220 interfaces) has about 2,000
/// rows across these columns, about ten per port, so this leaves room for a chassis of 3,000 ports.
const MAX_VLAN_WALK_ROWS: usize = 32_768;

/// Execute an ARP / IPv6-neighbour walk (v2c or v3, selected by `walker`) — ADR-043 Increment 3.
///
/// Shares the three properties of [`execute_neighbors`] and [`execute_l3`] — observational, `Some`
/// only when the walk produced rows, `Some(empty)` is a real answer — and adds a fourth that is
/// specific to this check:
///
/// * **The row budget comes from the job**, and the truncation flag is derived from it here rather
///   than inside the assembler. Only this layer knows how many rows it asked for, so only this
///   layer can tell a full answer from a walk that ran out — and `truncated` is what stops a
///   partial read of a large table from being published as the whole picture.
pub(super) async fn execute_arp(
    job: &PollJob,
    transport: &dyn Transport,
    at_unix_ms: i64,
    columns: &[yagra_bus::SnmpArpColumn],
    max_rows: u32,
    timeout: Duration,
    walker: &SnmpWalker,
) -> PollResult {
    let bases: Vec<String> = columns.iter().map(|c| c.oid.clone()).collect();
    // Core decides the fleet-wide budget, but a core that sent nonsense (or a field an N-1 core
    // never sent at all) must not turn into "walk the whole table": the transport's own ceiling is
    // the backstop and this is the floor under it.
    let budget = usize::try_from(max_rows)
        .unwrap_or(yagra_common::MAX_ARP_WALK_ROWS)
        .clamp(1, yagra_common::MAX_ARP_WALK_ROWS);
    let mut r = result(job, at_unix_ms, CheckOutcome::Reachable, Vec::new());
    r.observational = true;
    match walker
        .walk_instance_columns(transport, job.target, &bases, timeout, budget)
        .await
    {
        Ok(walk) => {
            if finished(&walk, budget) {
                walk_log::completed(job, "arp", walk.broke_off);
            } else if walk.rows.is_empty() {
                walk_log::unfinished(job, "arp", 0, bases.len() > 1);
            }
            let rows = walk.rows;
            // The walk stops *at* the budget, so hitting it exactly is the signal that there was
            // more table behind it. One row short is a complete answer.
            let walk_truncated = rows.len() >= budget;
            let (summary, mut hosts) = crate::arp::assemble(columns, &rows, walk_truncated);
            // Core takes a pair missing from a whole list for one that is gone.
            hosts.truncated |= !walk.every_column_answered || walk.broke_off;
            if summary.truncated {
                metrics::counter!("yagra_arp_rows_truncated_total").increment(1);
                tracing::warn!(
                    job_id = %job.job_id,
                    kept = summary.len(),
                    observed = summary.observed,
                    "ARP cache exceeded the walk or sample cap; the excess was dropped"
                );
            }
            r.samples.push(Sample::gauge(
                yagra_common::METRIC_SNMP_ARP_ENTRY_COUNT,
                f64::from(summary.observed),
            ));
            r.arp = Some(summary);
            r.arp_hosts = Some(hosts);
        }
        Err(err) => {
            // No summary, no count sample: the poll observed nothing, and saying "0 endpoints" here
            // would be a claim the walk never made — one that would then age every discovered
            // endpoint behind this router out of the table.
            walk_log::failed(job, "arp", &err);
        }
    }
    r
}

/// Execute a MAC address table walk (v2c or v3, selected by `walker`) — ADR-303.
///
/// Every table of one device is read under one deadline ([`yagra_common::FDB_WALK_BUDGET_SECS`]) and
/// one row cap. A read that hit either sends what it got marked `truncated`; one that could not
/// vouch for anything sends nothing, so core keeps the last table it had.
pub(super) async fn execute_fdb(
    job: &PollJob,
    transport: &dyn Transport,
    at_unix_ms: i64,
    dialect: FdbDialect,
    timeout: Duration,
    walker: &SnmpWalker,
) -> PollResult {
    let mut r = result(job, at_unix_ms, CheckOutcome::Reachable, Vec::new());
    r.observational = true;
    let started = std::time::Instant::now();
    let reader = FdbReader {
        transport,
        target: job.target,
        limits: yagra_transport::WalkLimits::until(
            timeout,
            started + Duration::from_secs(yagra_common::FDB_WALK_BUDGET_SECS),
        ),
    };
    let read = match dialect {
        FdbDialect::Cisco => reader.cisco(walker).await,
        FdbDialect::Huawei => match reader.huawei(walker).await {
            Ok(Some(read)) => Ok(Some(read)),
            // It answered, and does not implement its own table.
            Ok(None) => reader.standard(walker).await,
            Err(e) => Err(e),
        },
        FdbDialect::Standard => reader.standard(walker).await,
        FdbDialect::Unknown => Ok(None),
    };
    match read {
        Ok(Some(snapshot)) => {
            walk_log::completed(job, "mac_table", false);
            if snapshot.truncated {
                metrics::counter!("yagra_fdb_walk_truncated_total").increment(1);
                tracing::info!(
                    job_id = %job.job_id,
                    entries = snapshot.entries.len(),
                    elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "MAC address table read only in part"
                );
            }
            r.fdb = Some(snapshot);
        }
        // Nobody knows how to ask this device, so nothing was read.
        Ok(None) if dialect == FdbDialect::Unknown => {}
        // A table beside the MAC table (bridge ports, VLANs) did not answer to its end.
        Ok(None) => walk_log::unfinished(job, "mac_table", 0, true),
        Err(err) => {
            walk_log::failed(job, "mac_table", &err);
        }
    }
    r
}

/// The most VLANs a Catalyst is asked about one by one.
const MAX_FDB_VLANS: usize = 4096;
/// Row cap for the small tables beside the MAC table: bridge ports, VLAN ids.
const MAX_FDB_SIDE_ROWS: usize = 8192;

/// One device's MAC-table read: every walk shares its deadline.
struct FdbReader<'a> {
    transport: &'a dyn Transport,
    target: std::net::IpAddr,
    limits: yagra_transport::WalkLimits,
}

impl FdbReader<'_> {
    async fn walk(
        &self,
        walker: &SnmpWalker,
        column: &str,
        max_rows: usize,
    ) -> Result<yagra_transport::InstanceWalk, TransportError> {
        let mut walk = walker
            .walk_instance_columns_until(
                self.transport,
                self.target,
                &[column.to_owned()],
                self.limits,
                max_rows,
            )
            .await?;
        // The walker stops *at* the cap and calls the column answered, as it does one the device
        // refused. Either way the rows are not the whole table.
        walk.every_column_answered &= walk.rows.len() < max_rows && !walk.broke_off;
        Ok(walk)
    }

    /// The first table a read needs did not answer to its end: `None`, or the device being silent
    /// when it said nothing at all. Nothing is sent either way; the two differ in the log.
    fn unusable(
        &self,
        walk: &yagra_transport::InstanceWalk,
    ) -> Result<Option<FdbSnapshot>, TransportError> {
        if walk.rows.is_empty() && !walk.broke_off {
            Err(TransportError::Silent(self.target))
        } else {
            Ok(None)
        }
    }

    fn out_of_time(&self) -> bool {
        self.limits
            .deadline
            .is_some_and(|d| std::time::Instant::now() >= d)
    }

    /// `None` when the device answered that it has no such table, or an empty one.
    async fn huawei(&self, walker: &SnmpWalker) -> Result<Option<FdbSnapshot>, TransportError> {
        let walk = self
            .walk(walker, fdb::HW_FDB_IFINDEX, yagra_common::MAX_FDB_ROWS)
            .await?;
        if walk.rows.is_empty() {
            return if walk.every_column_answered {
                Ok(None)
            } else {
                Err(TransportError::Silent(self.target))
            };
        }
        Ok(Some(FdbSnapshot::new(
            fdb::huawei(&walk.rows),
            !walk.every_column_answered,
        )))
    }

    /// Q-BRIDGE, then BRIDGE-MIB when it is empty. The port map is read first: entries without it
    /// name no port, so a deadline must fall on the entries and never on the map.
    async fn standard(&self, walker: &SnmpWalker) -> Result<Option<FdbSnapshot>, TransportError> {
        let map = self
            .walk(walker, vlans::BRIDGE_PORT_IFINDEX, MAX_FDB_SIDE_ROWS)
            .await?;
        if !map.every_column_answered {
            return self.unusable(&map);
        }
        if map.rows.is_empty() {
            // Not a bridge: it has no port a MAC address could be behind.
            return Ok(Some(FdbSnapshot::default()));
        }
        let ports = fdb::port_map(&map.rows);
        let q = self
            .walk(walker, fdb::QBRIDGE_FDB_PORT, yagra_common::MAX_FDB_ROWS)
            .await?;
        if !q.rows.is_empty() {
            // Which VLAN each filtering database serves. Optional: without it the VLAN is unknown.
            let ids = match self
                .walk(walker, fdb::QBRIDGE_VLAN_FDB_ID, MAX_FDB_SIDE_ROWS)
                .await
            {
                Ok(w) if w.every_column_answered => w.rows,
                Ok(_) | Err(_) => Vec::new(),
            };
            return Ok(Some(FdbSnapshot::new(
                fdb::qbridge(&q.rows, &ports, &ids),
                !q.every_column_answered,
            )));
        }
        if !q.every_column_answered {
            return Ok(None);
        }
        let b = self
            .walk(walker, fdb::BRIDGE_FDB_PORT, yagra_common::MAX_FDB_ROWS)
            .await?;
        if b.rows.is_empty() && !b.every_column_answered {
            return Ok(None);
        }
        Ok(Some(FdbSnapshot::new(
            fdb::bridge(&b.rows, &ports, None),
            !b.every_column_answered,
        )))
    }

    /// One BRIDGE-MIB read per VLAN. A device that lists no VLAN (NX-OS), or whose first VLAN stays
    /// silent, is read through the standard tables instead: a silent answer is what an agent that
    /// does not take `community@vlan` gives, and asking it about every VLAN would only log
    /// authentication failures on it.
    ///
    /// 🚨 With VLANs listed, those tables are marked `truncated`: a Catalyst's are VLAN 1's alone,
    /// and one lost packet is enough to be read through them.
    async fn cisco(&self, walker: &SnmpWalker) -> Result<Option<FdbSnapshot>, TransportError> {
        if walker.for_vlan(1).is_none() {
            return Ok(None);
        }
        let list = self
            .walk(walker, vlans::CISCO_VTP_VLAN_STATE, MAX_FDB_VLANS)
            .await?;
        if !list.every_column_answered {
            return self.unusable(&list);
        }
        let ids = fdb::cisco_vlans(&list.rows);
        let listed = !ids.is_empty();
        let mut entries = Vec::new();
        let mut truncated = false;
        let mut answered = false;
        let mut silent_in_a_row = 0;
        for vlan in ids {
            if self.out_of_time()
                || entries.len() >= yagra_common::MAX_FDB_ROWS
                || silent_in_a_row >= 2
            {
                truncated = true;
                break;
            }
            let Some(in_vlan) = walker.for_vlan(vlan) else {
                return Ok(None);
            };
            match self.one_vlan(&in_vlan, vlan).await {
                Ok(Some((found, whole))) => {
                    answered = true;
                    silent_in_a_row = 0;
                    truncated |= !whole;
                    entries.extend(found);
                }
                Ok(None) | Err(_) if !answered => break,
                Ok(None) | Err(_) => {
                    truncated = true;
                    silent_in_a_row += 1;
                }
            }
        }
        if !answered {
            let whole_device = self.standard(walker).await?;
            return Ok(whole_device.map(|mut s| {
                s.truncated |= listed;
                s
            }));
        }
        Ok(Some(FdbSnapshot::new(entries, truncated)))
    }

    /// One VLAN's entries, and whether they are all of them. `None` when its port map did not answer.
    async fn one_vlan(
        &self,
        walker: &SnmpWalker,
        vlan: u16,
    ) -> Result<Option<(Vec<yagra_common::FdbEntry>, bool)>, TransportError> {
        let map = self
            .walk(walker, vlans::BRIDGE_PORT_IFINDEX, MAX_FDB_SIDE_ROWS)
            .await?;
        if !map.every_column_answered {
            return Ok(None);
        }
        if map.rows.is_empty() {
            return Ok(Some((Vec::new(), true)));
        }
        let walk = self
            .walk(walker, fdb::BRIDGE_FDB_PORT, yagra_common::MAX_FDB_ROWS)
            .await?;
        let found = fdb::bridge(&walk.rows, &fdb::port_map(&map.rows), Some(vlan));
        Ok(Some((found, walk.every_column_answered)))
    }
}

/// What one routing job asks for (ADR-043 Increment 4, ADR-191 Inc.10).
pub(super) struct RoutingAsk<'a> {
    pub columns: &'a [yagra_bus::SnmpRoutingColumn],
    pub probes: &'a [yagra_bus::SnmpRouteProbe],
    pub default_route: bool,
}

/// Where the IPv4 default route points: the RFC 4292 table first, the deprecated RFC 2096 one when
/// the first gives no IPv4 next hop (ADR-191 Inc.10). `Some(empty)` is an answer — the device has no
/// default route — and it is given only when the table that decides it answered: the RFC 2096 one,
/// since on some IOS releases it is the only table holding the route at all. When that read fails
/// the answer is `None` (not known), whatever the RFC 4292 table said. A read that stopped part-way
/// is a failed one, and an empty RFC 2096 table does not speak for an RFC 4292 one that was not read.
async fn read_default_route(
    job: &PollJob,
    transport: &dyn Transport,
    timeout: Duration,
    walker: &SnmpWalker,
) -> Option<Vec<std::net::IpAddr>> {
    let read = |root: &'static str| async move {
        match walker
            .walk_instance_columns(
                transport,
                job.target,
                &[root.to_owned()],
                timeout,
                yagra_common::MAX_DEFAULT_ROUTE_ROWS,
            )
            .await
        {
            Ok(walk) if finished(&walk, yagra_common::MAX_DEFAULT_ROUTE_ROWS) => {
                walk_log::completed(job, root, walk.broke_off);
                Some(crate::routing::default_next_hops(&walk.rows))
            }
            Ok(walk) => {
                walk_log::unfinished(job, root, walk.rows.len(), !walk.rows.is_empty());
                None
            }
            Err(err) => {
                walk_log::failed(job, root, &err);
                None
            }
        }
    };
    let inet = read(yagra_common::OID_DEFAULT_ROUTE_INET).await;
    if let Some(hops) = inet.as_ref().filter(|hops| !hops.is_empty()) {
        return Some(hops.clone());
    }
    read(yagra_common::OID_DEFAULT_ROUTE_IPCIDR)
        .await
        .filter(|hops| inet.is_some() || !hops.is_empty())
}

/// Execute a routing-adjacency collection (v2c or v3, selected by `walker`) — ADR-043 Increment 4.
///
/// Shares the three properties of [`execute_neighbors`], [`execute_l3`] and [`execute_arp`] —
/// observational, `Some` only when something was actually collected, `Some(empty)` is a real answer
/// — and adds a fourth specific to this check:
///
/// * **Two calls, two budgets.** The adjacency walk reads tables sized by the device's peering
///   mesh; the probes read one destination each. Sharing a budget would let a route reflector's
///   hundreds of iBGP peers consume it before the probes ran, and which half lost would depend on
///   the order the bases happened to be listed in — a silent, configuration-dependent gap.
///
/// A device that answers `bgpPeerState` but has no `inetCidrRouteTable` is ordinary, and it *answers*
/// that it has none: that half is finished and empty, and the other half goes through. A half that
/// failed or stopped part-way is different — core replaces the whole stored snapshot, so sending the
/// other half alone would erase this one's rows. Then nothing is sent (ADR-110 Increment 13,
/// decision 9).
///
/// Since ADR-191 Inc.10 a job may also ask where the IPv4 default route points. That read rides on
/// an observation the two halves above already made — it never makes one on its own, because a
/// snapshot sent when a half did not answer would erase the node's stored adjacency.
pub(super) async fn execute_routing(
    job: &PollJob,
    transport: &dyn Transport,
    at_unix_ms: i64,
    ask: RoutingAsk<'_>,
    timeout: Duration,
    walker: &SnmpWalker,
) -> PollResult {
    let RoutingAsk {
        columns,
        probes,
        default_route,
    } = ask;
    let mut r = result(job, at_unix_ms, CheckOutcome::Reachable, Vec::new());
    r.observational = true;

    let mut rows = Vec::new();
    let mut truncated = false;
    if columns.is_empty() && probes.is_empty() {
        return r; // nothing was asked, so nothing was observed
    }

    if !columns.is_empty() {
        let bases: Vec<String> = columns.iter().map(|c| c.oid.clone()).collect();
        match walker
            .walk_instance_columns(
                transport,
                job.target,
                &bases,
                timeout,
                yagra_common::MAX_ROUTING_WALK_ROWS,
            )
            .await
        {
            Ok(walk) if !finished(&walk, yagra_common::MAX_ROUTING_WALK_ROWS) => {
                walk_log::unfinished(
                    job,
                    "routing",
                    walk.rows.len(),
                    bases.len() > 1 || !walk.rows.is_empty(),
                );
                return r;
            }
            Ok(walk) => {
                walk_log::completed(job, "routing", walk.broke_off);
                truncated |= walk.rows.len() >= yagra_common::MAX_ROUTING_WALK_ROWS;
                rows.extend(walk.rows);
            }
            Err(err) => {
                walk_log::failed(job, "routing", &err);
                return r;
            }
        }
    }

    if !probes.is_empty() {
        // Every probe is its own subtree root, so they go in one call: the transport walks each in
        // turn and the shared budget is the *probe* budget, sized for exactly this many roots.
        let bases: Vec<String> = probes.iter().map(|p| p.oid.clone()).collect();
        match walker
            .walk_instance_columns(
                transport,
                job.target,
                &bases,
                timeout,
                yagra_common::MAX_ROUTE_PROBE_ROWS,
            )
            .await
        {
            Ok(walk) if !finished(&walk, yagra_common::MAX_ROUTE_PROBE_ROWS) => {
                walk_log::unfinished(
                    job,
                    "route_probes",
                    walk.rows.len(),
                    bases.len() > 1 || !walk.rows.is_empty(),
                );
                return r;
            }
            Ok(walk) => {
                walk_log::completed(job, "route_probes", walk.broke_off);
                truncated |= walk.rows.len() >= yagra_common::MAX_ROUTE_PROBE_ROWS;
                rows.extend(walk.rows);
            }
            Err(err) => {
                walk_log::failed(job, "route_probes", &err);
                return r;
            }
        }
    }

    let mut snapshot = crate::routing::assemble(columns, probes, &rows, truncated);
    if default_route {
        if let Some(hops) = read_default_route(job, transport, timeout, walker).await {
            snapshot = snapshot.with_default_next_hops(hops);
        }
    }
    if snapshot.truncated {
        metrics::counter!("yagra_routing_rows_truncated_total").increment(1);
        tracing::warn!(
            job_id = %job.job_id,
            kept = snapshot.len(),
            "routing adjacency exceeded a walk or sample cap; the excess was dropped"
        );
    }
    r.samples.push(Sample::gauge(
        yagra_common::METRIC_SNMP_ROUTING_ADJACENCY_COUNT,
        snapshot.len() as f64,
    ));
    r.routing = Some(snapshot);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use uuid::Uuid;
    use yagra_common::{NodeId, SnmpV3Auth};
    use yagra_transport::{FakeTransport, SnmpSample};

    /// A neighbour job's own columns, as core sends them.
    fn neighbor_columns() -> Vec<yagra_bus::SnmpNeighborColumn> {
        yagra_common::builtin_neighbor_columns()
            .into_iter()
            .map(|(field, oid)| yagra_bus::SnmpNeighborColumn {
                field,
                oid: oid.to_owned(),
            })
            .collect()
    }

    fn neighbor_job() -> PollJob {
        PollJob::snmp_neighbors(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            yagra_bus::SnmpNeighborCheck {
                community: "public".into(),
                columns: neighbor_columns(),
                timeout_ms: 2000,
            },
            3600,
        )
    }

    fn l3_job() -> PollJob {
        PollJob::snmp_l3(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            yagra_bus::SnmpL3Check {
                community: "public".into(),
                columns: yagra_common::builtin_l3_columns()
                    .into_iter()
                    .map(|(field, oid)| yagra_bus::SnmpL3Column {
                        field,
                        oid: oid.to_owned(),
                    })
                    .collect(),
                timeout_ms: 2000,
            },
            3600,
        )
    }

    /// The safety property from ADR-038: a neighbour result must never reach the liveness state
    /// machine. `outcome` feeds it on every result, so a device that speaks no LLDP/CDP — an
    /// entirely normal state — would otherwise register as either an outage or a recovery.
    #[tokio::test]
    async fn a_neighbor_result_is_observational_and_states_nothing_about_liveness() {
        let transport = FakeTransport::reachable(1.0);
        let r = execute(&neighbor_job(), &transport, 0).await;
        assert!(
            r.observational,
            "core keys its skip-the-alert-engine branch off this flag"
        );
        // Its count sample is not judged either: the walk runs hourly, slower than the freshness
        // sweep and every dwell assume (ADR-158 A10).
        assert!(!r.judge_samples);
        // A device with nothing to report still made a real observation: an empty set, which
        // replaces whatever was stored (so an unplugged switch stops showing stale peers).
        assert_eq!(
            r.neighbors.as_ref().map(yagra_common::NeighborSet::len),
            Some(0)
        );
        assert_eq!(
            r.samples.len(),
            1,
            "one bounded node-level count sample, and no per-adjacency series"
        );
        assert_eq!(
            r.samples[0].metric,
            yagra_common::METRIC_SNMP_NEIGHBOR_COUNT
        );
    }

    /// The same safety property ADR-038 established, now for ADR-043's walk. `outcome` feeds the
    /// liveness state machine on *every* result, so an hourly address walk must be able to say
    /// nothing about reachability — reporting a failure would page someone for a healthy device,
    /// and reporting success would cancel a genuine outage ICMP had detected.
    #[tokio::test]
    async fn an_l3_result_is_observational_and_states_nothing_about_liveness() {
        let transport = FakeTransport::reachable(1.0);
        let r = execute(&l3_job(), &transport, 0).await;
        assert!(
            r.observational,
            "core keys its skip-the-alert-engine branch off this flag"
        );
        // A device with no addresses to report still made a real observation: an empty snapshot,
        // which replaces whatever was stored.
        assert_eq!(r.l3.as_ref().map(yagra_common::L3Snapshot::len), Some(0));
        assert_eq!(
            r.samples.len(),
            1,
            "one bounded node-level count sample, and no per-address series — an IP in a label is \
             the cardinality explosion CLAUDE.md §7.1 names"
        );
        assert_eq!(
            r.samples[0].metric,
            yagra_common::METRIC_SNMP_L3_ADDRESS_COUNT
        );
    }

    /// A failed walk must send **no** set. Sending `Some(empty)` would tell core the device has no
    /// neighbours, wiping a correct stored adjacency because one SNMP request timed out.
    #[tokio::test]
    async fn a_failed_neighbor_walk_reports_no_set_rather_than_an_empty_one() {
        /// A transport whose instance walk always fails; everything else delegates to the fake.
        struct WalkFails(FakeTransport);
        #[async_trait::async_trait]
        impl Transport for WalkFails {
            async fn snmp_walk_instances(
                &self,
                _t: IpAddr,
                _c: &str,
                _o: &[String],
                _to: Duration,
                _max: usize,
            ) -> Result<yagra_transport::InstanceWalk, TransportError> {
                Err(TransportError::Io("snmp connect refused".into()))
            }
            async fn snmp_v3_walk_instances(
                &self,
                _t: IpAddr,
                _p: &SnmpV3Params,
                _o: &[String],
                _to: Duration,
                _max: usize,
            ) -> Result<yagra_transport::InstanceWalk, TransportError> {
                Err(TransportError::Io("snmp connect refused".into()))
            }
            async fn probe_icmp(
                &self,
                t: IpAddr,
                c: u8,
                to: Duration,
            ) -> Result<yagra_transport::IcmpProbe, TransportError> {
                self.0.probe_icmp(t, c, to).await
            }
            async fn snmp_get(
                &self,
                t: IpAddr,
                c: &str,
                o: &[String],
                to: Duration,
            ) -> Result<Vec<SnmpSample>, TransportError> {
                self.0.snmp_get(t, c, o, to).await
            }
            async fn snmp_v3_get(
                &self,
                t: IpAddr,
                p: &SnmpV3Params,
                o: &[String],
                to: Duration,
            ) -> Result<Vec<SnmpSample>, TransportError> {
                self.0.snmp_v3_get(t, p, o, to).await
            }
            async fn snmp_v3_get_strings(
                &self,
                t: IpAddr,
                p: &SnmpV3Params,
                o: &[String],
                to: Duration,
            ) -> Result<Vec<yagra_transport::SnmpStringSample>, TransportError> {
                self.0.snmp_v3_get_strings(t, p, o, to).await
            }
            async fn snmp_walk(
                &self,
                t: IpAddr,
                c: &str,
                o: &[String],
                l: WalkLimits,
            ) -> Result<TableWalk<SnmpTableSample>, TransportError> {
                self.0.snmp_walk(t, c, o, l).await
            }
            async fn snmp_walk_strings(
                &self,
                t: IpAddr,
                c: &str,
                o: &[String],
                l: WalkLimits,
            ) -> Result<TableWalk<SnmpTableString>, TransportError> {
                self.0.snmp_walk_strings(t, c, o, l).await
            }
            async fn snmp_v3_walk(
                &self,
                t: IpAddr,
                p: &SnmpV3Params,
                o: &[String],
                l: WalkLimits,
            ) -> Result<TableWalk<SnmpTableSample>, TransportError> {
                self.0.snmp_v3_walk(t, p, o, l).await
            }
            async fn snmp_v3_walk_strings(
                &self,
                t: IpAddr,
                p: &SnmpV3Params,
                o: &[String],
                l: WalkLimits,
            ) -> Result<TableWalk<SnmpTableString>, TransportError> {
                self.0.snmp_v3_walk_strings(t, p, o, l).await
            }
            async fn probe_http(
                &self,
                s: &HttpProbeSpec,
                to: Duration,
            ) -> Result<yagra_transport::HttpProbe, TransportError> {
                self.0.probe_http(s, to).await
            }
            async fn resolve_dns(
                &self,
                s: &yagra_transport::DnsProbeSpec,
                to: Duration,
            ) -> Result<yagra_transport::DnsChain, TransportError> {
                self.0.resolve_dns(s, to).await
            }
            async fn collect_meraki(
                &self,
                s: &yagra_transport::MerakiCollectSpec,
                to: Duration,
            ) -> Result<yagra_transport::MerakiCollected, yagra_transport::MerakiFetchError>
            {
                self.0.collect_meraki(s, to).await
            }
        }

        let r = execute(
            &neighbor_job(),
            &WalkFails(FakeTransport::reachable(1.0)),
            0,
        )
        .await;
        assert!(r.observational);
        assert!(
            r.neighbors.is_none(),
            "a failed walk must not read as 'this device has no neighbours'"
        );
        assert!(
            r.samples.is_empty(),
            "no count sample either — the poll observed nothing to count"
        );
    }

    /// ADR-110 Inc.13 decision 8: a walk that stopped part-way sends no set, so the stored one
    /// stays. A column the device refuses with an error still sends what the others said.
    #[tokio::test]
    async fn a_neighbor_walk_that_did_not_finish_sends_no_set() {
        let cut = FakeTransport::reachable(1.0).with_unanswered_instance_columns();
        let r = execute(&neighbor_job(), &cut, 0).await;
        assert!(r.neighbors.is_none() && r.samples.is_empty());

        let mut refused = FakeTransport::reachable(1.0);
        refused.broken_instance_columns = vec![neighbor_columns()[0].oid.clone()];
        let r = execute(&neighbor_job(), &refused, 0).await;
        assert!(r.neighbors.is_some());
    }

    /// What the log is told of each way a walk can end. A silent device is not a failure.
    #[tokio::test]
    async fn the_log_tells_an_unfinished_walk_from_a_refused_one_and_from_silence() {
        use walk_log::Ended;
        let columns = || neighbor_columns().iter().map(|c| c.oid.clone()).collect();
        let fake = || FakeTransport::reachable(1.0);
        let mut refused = fake();
        refused.broken_instance_columns = columns();
        let mut cut = fake();
        cut.unanswered_instance_columns = columns();
        for (transport, want) in [
            (fake(), None),
            (refused, Some(Ended::Failed)),
            (cut, Some(Ended::Partial)),
            (fake().with_silent_instance_walks(), None),
        ] {
            let mut job = neighbor_job();
            job.node_id = NodeId::from(Uuid::new_v4());
            execute(&job, &transport, 0).await;
            assert_eq!(walk_log::recorded(job.node_id, "neighbors"), want);
        }
    }

    /// The MAC table read starts with a walk of one column, where silence comes back as an answer
    /// that did not finish.
    #[tokio::test]
    async fn a_silent_mac_table_read_is_not_logged_as_cut_short() {
        use walk_log::Ended;
        for (rows, want) in [(false, None), (true, Some(Ended::Partial))] {
            let mut transport = FakeTransport::reachable(1.0).with_unanswered_instance_columns();
            if rows {
                transport.snmp_instances = vec![yagra_transport::SnmpInstanceRow {
                    oid_base: vlans::BRIDGE_PORT_IFINDEX.to_owned(),
                    instance: vec![1],
                    value: yagra_transport::SnmpValue::Int(1),
                }];
            }
            let mut job = fdb_job(FdbDialect::Standard);
            job.node_id = NodeId::from(Uuid::new_v4());
            let r = execute(&job, &transport, 0).await;
            assert!(r.fdb.is_none());
            assert_eq!(walk_log::recorded(job.node_id, "mac_table"), want);
        }
    }

    /// Decision 9, for the addresses.
    #[tokio::test]
    async fn an_l3_walk_that_did_not_finish_sends_no_snapshot() {
        let cut = FakeTransport::reachable(1.0).with_unanswered_instance_columns();
        let r = execute(&l3_job(), &cut, 0).await;
        assert!(r.l3.is_none() && r.samples.is_empty());
        let r = execute(&l3_job(), &FakeTransport::reachable(1.0), 0).await;
        assert!(r.l3.is_some());
    }

    const PEERS: &str = "1.3.6.1.2.1.15.3.1.2";
    const PROBE: &str = "1.3.6.1.2.1.4.24.7.1.7.1.4.192.0.2.1";

    async fn routing(transport: &FakeTransport) -> PollResult {
        let columns = [yagra_bus::SnmpRoutingColumn {
            field: yagra_common::RoutingColumn::BgpPeerState,
            oid: PEERS.into(),
        }];
        let probes = [yagra_bus::SnmpRouteProbe {
            field: yagra_common::RoutingColumn::InetCidrRouteIfIndex,
            oid: PROBE.into(),
            target: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
        }];
        let ask = RoutingAsk {
            columns: &columns,
            probes: &probes,
            default_route: true,
        };
        let walker = SnmpWalker::V2c("public".into());
        let timeout = Duration::from_secs(2);
        execute_routing(&neighbor_job(), transport, 0, ask, timeout, &walker).await
    }

    /// Decision 9, for the routing snapshot: it is read in two halves and stored as one, so one
    /// unfinished half holds both back. Empty tables are an answer.
    #[tokio::test]
    async fn a_routing_snapshot_needs_both_halves_to_finish() {
        let whole = routing(&FakeTransport::reachable(1.0)).await;
        let snapshot = whole.routing.expect("both halves answered");
        assert_eq!(snapshot.default_next_hops, Some(Vec::new()));
        for cut in [PEERS, PROBE] {
            let mut transport = FakeTransport::reachable(1.0);
            transport.unanswered_instance_columns = vec![cut.to_owned()];
            let r = routing(&transport).await;
            assert!(r.routing.is_none() && r.samples.is_empty(), "{cut}");
        }
    }

    /// A default-route table that was not read through is not a device without a default route: the
    /// snapshot goes out without the field, and core keeps the one it has.
    #[tokio::test]
    async fn an_unread_default_route_is_not_known_rather_than_absent() {
        for cut in [
            yagra_common::OID_DEFAULT_ROUTE_INET,
            yagra_common::OID_DEFAULT_ROUTE_IPCIDR,
        ] {
            let mut transport = FakeTransport::reachable(1.0);
            transport.unanswered_instance_columns = vec![cut.to_owned()];
            let snapshot = routing(&transport).await.routing.expect("halves answered");
            assert_eq!(snapshot.default_next_hops, None, "{cut}");
        }
    }

    #[tokio::test]
    async fn a_v3_neighbor_job_takes_the_same_path() {
        let job = PollJob::snmp_v3_neighbors(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            yagra_bus::SnmpV3NeighborCheck {
                auth: SnmpV3Auth {
                    user: "monitor".into(),
                    security_level: "authpriv".into(),
                    auth_protocol: Some("sha256".into()),
                    auth_key: Some("auth-pass-12345".into()),
                    priv_protocol: Some("aes256".into()),
                    priv_key: Some("priv-pass-12345".into()),
                },
                columns: neighbor_columns(),
                timeout_ms: 2000,
            },
            3600,
        );
        let r = execute(&job, &FakeTransport::reachable(1.0), 0).await;
        assert!(r.observational);
        assert!(r.neighbors.is_some());
    }

    /// A Cisco access-port VLAN job, as core builds it for a v2c node.
    fn vlan_job() -> PollJob {
        PollJob::snmp_vlans(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            yagra_bus::SnmpVlanCheck {
                community: "public".into(),
                dialect: yagra_common::VlanDialect::Cisco,
                timeout_ms: 2000,
            },
            3600,
        )
    }

    /// `vmVlan` rows (CISCO-VLAN-MEMBERSHIP-MIB): `count` access ports, each in VLAN 10.
    fn access_ports(count: u32) -> Vec<yagra_transport::SnmpInstanceRow> {
        (1..=count)
            .map(|ifindex| yagra_transport::SnmpInstanceRow {
                oid_base: "1.3.6.1.4.1.9.9.68.1.2.2.1.2".into(),
                instance: vec![ifindex],
                value: yagra_transport::SnmpValue::Int(10),
            })
            .collect()
    }

    /// ADR-201 Increment 2: both VLAN walks — the ports and the names — wait 5 s per round trip,
    /// not the job's 2 s. At 2 s a VRP stack spent its whole budget on half the columns and never
    /// sent a VLAN.
    #[tokio::test]
    async fn the_vlan_walks_wait_longer_than_the_job() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = access_ports(3);
        let r = execute(&vlan_job(), &fake, 0).await;
        assert!(r.vlans.is_some());
        assert_eq!(
            fake.instance_walk_timeouts(),
            vec![VLAN_COLUMN_TIMEOUT; 2],
            "the port walk and the name walk"
        );
    }

    /// The name walk gets what the port walk left: the full wait after a quick port walk, a shorter
    /// one after a slow one, and none when the two together would pass the single-flight floor.
    #[test]
    fn the_name_walk_waits_only_for_what_is_left() {
        let job = Duration::from_secs(2);
        assert_eq!(
            name_walk_timeout(job, Duration::ZERO),
            Some(VLAN_COLUMN_TIMEOUT)
        );
        let after_20 = name_walk_timeout(job, Duration::from_secs(20)).expect("time left");
        assert!(after_20 < VLAN_COLUMN_TIMEOUT && after_20 >= NAME_WALK_MIN_TIMEOUT);
        assert_eq!(name_walk_timeout(job, Duration::from_secs(40)), None);
        // Whatever the port walk took, the two budgets together stay inside the floor.
        for took in 0..=60 {
            let took = Duration::from_secs(took);
            if let Some(t) = name_walk_timeout(job, took) {
                let names = t * yagra_transport::WALK_BUDGET_TIMEOUTS;
                assert!(
                    took + names <= super::super::table_plan::SINGLE_FLIGHT_FLOOR,
                    "{took:?} + {names:?}"
                );
            }
        }
    }

    /// A job already more patient than [`VLAN_COLUMN_TIMEOUT`] keeps its own wait.
    #[test]
    fn a_longer_job_timeout_is_kept() {
        assert_eq!(
            vlan_column_timeout(Duration::from_secs(2)),
            VLAN_COLUMN_TIMEOUT
        );
        assert_eq!(
            vlan_column_timeout(Duration::from_secs(9)),
            Duration::from_secs(9)
        );
    }

    /// The ADR-201 property in the direction that sends: every column answered, under the cap.
    #[tokio::test]
    async fn a_complete_vlan_walk_sends_its_snapshot() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = access_ports(3);
        let r = execute(&vlan_job(), &fake, 0).await;
        assert!(r.observational);
        assert_eq!(r.vlans.map(|s| s.ports.len()), Some(3));
    }

    /// `vtpVlanName` rows under VTP domain 1.
    fn vtp_names(vlans: &[u32]) -> Vec<yagra_transport::SnmpInstanceRow> {
        vlans
            .iter()
            .map(|v| yagra_transport::SnmpInstanceRow {
                oid_base: "1.3.6.1.4.1.9.9.46.1.3.1.1.4".into(),
                instance: vec![1, *v],
                value: yagra_transport::SnmpValue::Bytes(format!("V{v}").into_bytes()),
            })
            .collect()
    }

    /// ADR-257 decision 2 in the direction that sends: the port walk and the name walk both
    /// complete, and the names ride the same snapshot.
    #[tokio::test]
    async fn a_complete_name_walk_rides_the_port_snapshot() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = access_ports(2);
        fake.snmp_instances.extend(vtp_names(&[1, 10]));
        let s = execute(&vlan_job(), &fake, 0)
            .await
            .vlans
            .expect("snapshot");
        assert_eq!(s.ports.len(), 2);
        let ids: Vec<u16> = s.names.expect("names read").iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![1, 10]);
    }

    /// The point of a separate walk: a name table that does not answer costs the names, never the
    /// ports. Only the name column is made to fail, so the port walk beside it stays complete
    /// (`failure-injection-must-break-only-the-read-under-test`).
    #[tokio::test]
    async fn a_name_walk_that_did_not_finish_still_sends_the_ports_and_no_names() {
        let mut fake = FakeTransport::reachable(1.0)
            .with_unanswered_instance_column("1.3.6.1.4.1.9.9.46.1.3.1.1.4");
        fake.snmp_instances = access_ports(2);
        fake.snmp_instances.extend(vtp_names(&[1, 10]));
        let s = execute(&vlan_job(), &fake, 0)
            .await
            .vlans
            .expect("ports still sent");
        assert_eq!(s.ports.len(), 2);
        assert_eq!(
            s.names, None,
            "an unfinished name walk is 'not read', never 'defines none'"
        );
    }

    /// A device that answers no name row at all does not implement the table: not read.
    #[tokio::test]
    async fn an_empty_name_table_is_sent_as_not_read() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = access_ports(2);
        let s = execute(&vlan_job(), &fake, 0)
            .await
            .vlans
            .expect("snapshot");
        assert_eq!(s.names, None);
    }

    /// The row budget ends a column as answered (the walker stops asking, it does not fail), so a
    /// walk cut at the cap would otherwise pass as complete — and the stored snapshot would be
    /// replaced by one missing whatever the last column had left to say.
    #[tokio::test]
    async fn a_vlan_walk_that_filled_its_row_budget_sends_nothing() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = access_ports(u32::try_from(MAX_VLAN_WALK_ROWS).expect("fits"));
        let r = execute(&vlan_job(), &fake, 0).await;
        assert!(
            r.vlans.is_none(),
            "a table that filled the budget may have lost rows; no snapshot replaces the stored one"
        );
    }

    fn fdb_job(dialect: FdbDialect) -> PollJob {
        PollJob::snmp_fdb(
            Uuid::nil(),
            NodeId::from(Uuid::nil()),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            yagra_bus::SnmpFdbCheck {
                community: "public".into(),
                dialect,
                timeout_ms: 2000,
            },
            21_600,
        )
    }

    fn row(base: &str, instance: &[u32], value: i64) -> yagra_transport::SnmpInstanceRow {
        yagra_transport::SnmpInstanceRow {
            oid_base: base.to_owned(),
            instance: instance.to_vec(),
            value: yagra_transport::SnmpValue::Int(value),
        }
    }

    /// A documentation-range MAC ending in `last`, as OID arcs.
    fn arcs(last: u32) -> [u32; 6] {
        [0, 0, 0x5e, 0, 0x53, last]
    }

    fn ports_of(s: &FdbSnapshot) -> Vec<(Option<u16>, u32)> {
        s.entries.iter().map(|e| (e.vlan, e.ifindex)).collect()
    }

    /// Each VLAN is asked under its own community, and its bridge ports are read in that VLAN too:
    /// the same bridge port number means two different interfaces here.
    #[tokio::test]
    async fn a_catalyst_is_read_one_vlan_at_a_time() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = vec![
            row(vlans::CISCO_VTP_VLAN_STATE, &[1, 10], 1),
            row(vlans::CISCO_VTP_VLAN_STATE, &[1, 20], 1),
        ];
        for (vlan, ifindex, mac) in [(10, 10_101, 1), (20, 10_120, 2)] {
            fake.instances_by_community.insert(
                format!("public@{vlan}"),
                vec![
                    row(vlans::BRIDGE_PORT_IFINDEX, &[1], ifindex),
                    row(fdb::BRIDGE_FDB_PORT, &arcs(mac), 1),
                ],
            );
        }
        let r = execute(&fdb_job(FdbDialect::Cisco), &fake, 0).await;
        assert!(r.observational);
        let s = r.fdb.expect("read");
        assert_eq!(ports_of(&s), [(Some(10), 10_101), (Some(20), 10_120)]);
        assert!(!s.truncated);
    }

    /// NX-OS lists no VLAN in VTP and answers the plain community.
    #[tokio::test]
    async fn a_cisco_that_lists_no_vlan_is_read_through_the_standard_tables() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = vec![
            row(vlans::BRIDGE_PORT_IFINDEX, &[1], 77),
            row(fdb::BRIDGE_FDB_PORT, &arcs(1), 1),
        ];
        let r = execute(&fdb_job(FdbDialect::Cisco), &fake, 0).await;
        let s = r.fdb.expect("read");
        assert_eq!(ports_of(&s), [(None, 77)]);
        assert!(!s.truncated);
    }

    /// The plain community reaches VLAN 1's table alone. Stored as the whole of it, every other
    /// VLAN's hosts would read as gone, and a search as complete.
    #[tokio::test]
    async fn a_catalyst_whose_first_vlan_is_silent_does_not_pass_vlan_1_off_as_everything() {
        let mut fake = FakeTransport::reachable(1.0);
        fake.snmp_instances = vec![
            row(vlans::CISCO_VTP_VLAN_STATE, &[1, 10], 1),
            row(vlans::CISCO_VTP_VLAN_STATE, &[1, 20], 1),
            row(vlans::BRIDGE_PORT_IFINDEX, &[1], 77),
            row(fdb::BRIDGE_FDB_PORT, &arcs(1), 1),
        ];
        fake.silent_communities.insert("public@10".to_owned());
        let r = execute(&fdb_job(FdbDialect::Cisco), &fake, 0).await;
        let s = r.fdb.expect("read");
        assert_eq!(ports_of(&s), [(None, 77)]);
        assert!(s.truncated);
    }

    #[tokio::test]
    async fn a_huawei_reads_its_own_table_and_falls_back_only_when_it_has_none() {
        let mut fake = FakeTransport::reachable(1.0);
        let standard = vec![
            row(vlans::BRIDGE_PORT_IFINDEX, &[1], 77),
            row(fdb::BRIDGE_FDB_PORT, &arcs(1), 1),
        ];
        fake.snmp_instances = standard.clone();
        let r = execute(&fdb_job(FdbDialect::Huawei), &fake, 0).await;
        assert_eq!(ports_of(&r.fdb.expect("fallback")), [(None, 77)]);

        let mut own = arcs(1).to_vec();
        own.extend([30, 1, 48]);
        fake.snmp_instances.push(row(fdb::HW_FDB_IFINDEX, &own, 5));
        let r = execute(&fdb_job(FdbDialect::Huawei), &fake, 0).await;
        assert_eq!(ports_of(&r.fdb.expect("own table")), [(Some(30), 5)]);

        // Its own table did not answer: that is not "it has none", so nothing is claimed.
        let mut silent =
            FakeTransport::reachable(1.0).with_unanswered_instance_column(fdb::HW_FDB_IFINDEX);
        silent.snmp_instances = standard;
        let r = execute(&fdb_job(FdbDialect::Huawei), &silent, 0).await;
        assert!(r.fdb.is_none());
    }

    /// A partial table is sent and says so; a port map that did not answer sends nothing, because
    /// every entry it fails to place would silently disappear.
    #[tokio::test]
    async fn a_partial_table_is_marked_and_a_missing_port_map_sends_nothing() {
        let rows = vec![
            row(vlans::BRIDGE_PORT_IFINDEX, &[1], 77),
            row(fdb::BRIDGE_FDB_PORT, &arcs(1), 1),
        ];
        let mut fake =
            FakeTransport::reachable(1.0).with_unanswered_instance_column(fdb::BRIDGE_FDB_PORT);
        fake.snmp_instances = rows.clone();
        let s = execute(&fdb_job(FdbDialect::Standard), &fake, 0)
            .await
            .fdb
            .expect("what was read");
        assert!(s.truncated && s.entries.len() == 1);

        let mut fake = FakeTransport::reachable(1.0)
            .with_unanswered_instance_column(vlans::BRIDGE_PORT_IFINDEX);
        fake.snmp_instances = rows;
        assert!(execute(&fdb_job(FdbDialect::Standard), &fake, 0)
            .await
            .fdb
            .is_none());
    }

    #[tokio::test]
    async fn a_device_that_is_no_bridge_is_an_empty_answer_and_a_silent_one_is_none() {
        let fake = FakeTransport::reachable(1.0);
        let r = execute(&fdb_job(FdbDialect::Standard), &fake, 0).await;
        assert_eq!(r.fdb, Some(FdbSnapshot::default()));
        let mut silent = FakeTransport::reachable(1.0);
        silent.snmp_instances_silent = true;
        for d in [
            FdbDialect::Standard,
            FdbDialect::Huawei,
            FdbDialect::Cisco,
            FdbDialect::Unknown,
        ] {
            assert!(
                execute(&fdb_job(d), &silent, 0).await.fdb.is_none(),
                "{d:?}"
            );
        }
    }

    /// A refused key is answered with an error, and no rows. Read as "no table", it empties the
    /// stored one.
    #[tokio::test]
    async fn a_refused_read_is_not_an_empty_table() {
        let fake =
            FakeTransport::reachable(1.0).with_broken_instance_column(vlans::BRIDGE_PORT_IFINDEX);
        let r = execute(&fdb_job(FdbDialect::Standard), &fake, 0).await;
        assert!(r.fdb.is_none());

        let mut fake =
            FakeTransport::reachable(1.0).with_broken_instance_column(fdb::BRIDGE_FDB_PORT);
        fake.snmp_instances = vec![
            row(vlans::BRIDGE_PORT_IFINDEX, &[1], 77),
            row(fdb::BRIDGE_FDB_PORT, &arcs(1), 1),
        ];
        let r = execute(&fdb_job(FdbDialect::Standard), &fake, 0).await;
        assert!(r.fdb.expect("what was read").truncated);
    }

    #[tokio::test]
    async fn an_arp_read_that_was_cut_short_does_not_call_its_hosts_all_of_them() {
        const OID: &str = "1.3.6.1.2.1.4.22.1.2";
        let mut job = fdb_job(FdbDialect::Standard);
        job.check = yagra_bus::CheckSpec::SnmpArp(yagra_bus::SnmpArpCheck {
            community: "public".to_owned(),
            columns: vec![yagra_bus::SnmpArpColumn {
                oid: OID.to_owned(),
                field: yagra_common::ArpColumn::IpNetToMediaPhysAddress,
            }],
            max_rows: 100,
            timeout_ms: 2000,
        });
        let whole = FakeTransport::reachable(1.0);
        let r = execute(&job, &whole, 0).await;
        assert!(!r.arp_hosts.expect("read").truncated);
        for fake in [
            FakeTransport::reachable(1.0).with_unanswered_instance_column(OID),
            FakeTransport::reachable(1.0).with_broken_instance_column(OID),
        ] {
            let r = execute(&job, &fake, 0).await;
            assert!(r.arp_hosts.expect("read").truncated);
        }
    }
}
