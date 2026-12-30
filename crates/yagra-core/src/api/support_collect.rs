// SPDX-License-Identifier: AGPL-3.0-only
//! What goes into a support bundle, read from the running system (ADR-045, ADR-297).
//!
//! The routes are in [`super::support`]; the archive and the scan are
//! [`yagra_ops::support_bundle`]'s. Every section is collected independently and a failure records
//! an omission instead of aborting: a bundle is taken *because* something is broken.

use super::ApiState;
use yagra_common::NodeId;
use yagra_ops::poller_logs::RemoteLogs;
use yagra_ops::support_bundle::{
    self, BundleBuilder, BundleError, BundleFile, Finished, NoticeKind, MAX_LOG_BYTES,
};
use yagra_ops::support_files::SupportStep;

/// What one bundle is asked to carry.
#[derive(Default)]
pub(super) struct Ask {
    /// Hours of log history.
    pub hours: u32,
    /// The node it is about.
    pub node_id: Option<uuid::Uuid>,
    /// Files to put in ahead of everything collected.
    pub first: Vec<BundleFile>,
}

/// Collect every section and assemble the archive.
///
/// Split from the handler so the assembly is reachable from a test without a router, and so the
/// "collect, then scan, then write" order is one readable sequence.
///
/// `first` goes in ahead of everything collected here: what the person entered, on the Support
/// screen's path. `step` hears where the work is.
pub(super) async fn build(
    st: &ApiState,
    admin: &super::AdminState,
    ask: Ask,
    now: chrono::DateTime<chrono::Utc>,
    step: impl Fn(SupportStep) + Send + 'static,
) -> Result<Finished, BundleError> {
    let Ask {
        hours,
        node_id,
        first,
    } = ask;
    let mut b = BundleBuilder::new(hours);
    for f in first {
        b.add_bytes(&f.path, &f.description, f.bytes);
    }

    // ── Which binary is this, really ──────────────────────────────────────────────────────────
    // First, and first in the archive, because every other answer is conditional on it.
    b.add_json(
        "provenance.json",
        "Which binary is running: crate version, image source ref, build profile, uptime",
        &support_bundle::provenance(st.started),
    )?;
    b.add_json(
        "env.json",
        "The allow-listed environment of the core process, with URL credentials stripped",
        &support_bundle::env_snapshot(),
    )?;

    // ── System health, one file per section ───────────────────────────────────────────────────
    // The same seams `GET /api/v1/system-health` and MCP `get_system_health` read, so a bundle and
    // a live query answer the same question the same way.
    b.add_json(
        "health/version.json",
        "The running core's build version",
        &super::health::running_version(),
    )?;
    b.add_json(
        "health/deployment.json",
        "Which optional tiers are enabled (SSO, RCA, flow, public dashboard)",
        &super::health::client_config(st).await,
    )?;
    b.add_json(
        "health/dependencies.json",
        "Per-store reachability: PostgreSQL, VictoriaMetrics, VictoriaLogs, ClickHouse, bus, WebUI TLS",
        &super::health::system_health_snapshot(st).await,
    )?;
    b.add_json(
        "health/pollers.json",
        "The poller fleet: liveness, pools, assignment counts",
        &super::pollers::poller_inventory(admin).await,
    )?;
    b.add_json(
        "health/poller_health.json",
        "Poll-loop counters (sweeps, dispatches, results, drops)",
        &admin.scheduler_stats.snapshot(),
    )?;
    b.add_json(
        "health/pools.json",
        "The pools nodes are assigned to",
        &super::pools::pool_options(admin).await,
    )?;
    b.add_json(
        "health/monitoring_gaps.json",
        "Recent core-poller outages: data missing from these windows is missing, not flat",
        &super::pollers::monitoring_gaps(admin).await,
    )?;
    b.add_json(
        "health/hosts.json",
        "CPU, load, memory and disk for core and every reporting poller",
        &super::system::host_inventory(st),
    )?;
    b.add_json(
        "health/forwarding.json",
        "Relay delivery status per forwarding destination",
        &super::forwarding::forwarding_delivery_status(st, admin),
    )?;
    match super::credentials::credential_decrypt_health(admin).await {
        Ok(h) => b.add_json(
            "health/credentials.json",
            "Whether stored credentials still decrypt. Counts and ids only — never a secret",
            &h,
        )?,
        Err(e) => {
            tracing::warn!(error = %e.message(), "support bundle: credential health unavailable");
            b.unreadable(
                "health/credentials.json",
                "the credential store could not be read while this bundle was taken; the cause is \
                 in the bundled core log",
            );
        }
    }

    // ── Configuration ─────────────────────────────────────────────────────────────────────────
    // Reused wholesale rather than re-derived: ADR-040 already decided what a portable, secret-free
    // description of a deployment's configuration looks like, and a second answer here would be a
    // second thing to keep secret-free.
    match admin.config_bundle.export().await {
        Ok(bundle) => b.add_json(
            "config/bundle.json",
            "The deployment's monitoring configuration, in the ADR-040 portable form (no secrets)",
            &bundle,
        )?,
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: configuration export unavailable");
            b.unreadable(
                "config/bundle.json",
                "the configuration export failed or exceeded its per-table row cap; take it \
                 separately from Settings if it is needed",
            );
        }
    }

    // ── PostgreSQL ────────────────────────────────────────────────────────────────────────────
    match admin.support.migrations().await {
        Ok(rows) => b.add_json(
            "db/migrations.json",
            "Applied migrations with their checksums — the first thing to compare when core will \
             not start",
            &rows,
        )?,
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: migration state unavailable");
            b.unreadable("db/migrations.json", "PostgreSQL was not readable");
        }
    }
    match admin.support.table_stats().await {
        Ok(rows) => b.add_json(
            "db/tables.json",
            "Per-table estimated row counts and on-disk size (planner estimates, not COUNT(*))",
            &rows,
        )?,
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: table statistics unavailable");
            b.unreadable("db/tables.json", "PostgreSQL was not readable");
        }
    }
    match admin.support.connection_stats().await {
        Ok(rows) => b.add_json(
            "db/connections.json",
            "Connections to this database grouped by state (no SQL text)",
            &rows,
        )?,
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: connection statistics unavailable");
            b.unreadable("db/connections.json", "PostgreSQL was not readable");
        }
    }

    // ── What is happening right now ───────────────────────────────────────────────────────────
    b.add_json(
        "alerts/active.json",
        "Every currently-active alert",
        &st.alerts.active_alerts(),
    )?;
    super::support_history::add(
        &mut b,
        st,
        admin,
        now - chrono::Duration::hours(i64::from(hours)),
    )
    .await?;
    match admin
        .audit
        .list(&yagra_auth::audit::AuditFilter::newest(AUDIT_ROWS))
        .await
    {
        Ok(rows) => b.add_json(
            "audit/recent.json",
            "The newest audit entries: who changed or acknowledged what",
            &rows,
        )?,
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: audit tail unavailable");
            b.unreadable("audit/recent.json", "the audit log was not readable");
        }
    }

    // ── Counters ──────────────────────────────────────────────────────────────────────────────
    // Denser than the logs and cheaper to read: one render of everything `metrics::counter!` has
    // touched since startup.
    match st.metrics.as_ref() {
        Some(handle) => b.add_bytes(
            "metrics/core.prom",
            "The Prometheus scrape of this core process, as /metrics serves it",
            handle.render().into_bytes(),
        ),
        None => b.omit(
            "metrics/core.prom",
            "this core is running without a Prometheus recorder installed",
        ),
    }

    // ── The node this bundle is about (ADR-045 Inc.1) ─────────────────────────────────────────
    match node_id {
        Some(id) => add_node_section(&mut b, st, admin, id).await?,
        None => b.omit(
            "node/",
            "no node was named. Add `?node_id=<uuid>` to carry one node's interface rows, its \
             configured collection set, which of those metrics are actually arriving, and its \
             alerts — the section to ask for when the question is about one device rather than \
             about the deployment.",
        ),
    }

    // ── What the cloud services answer ────────────────────────────────────────────────────────
    super::support_cloud::add(&mut b, admin).await?;

    // ── Remote-site poller logs, over the bus (ADR-045 Inc.4) ─────────────────────────────────
    // Asked for here, before the blocking section, because it is the last thing in `build` that
    // awaits: a fan-out to every site plus a bounded wait for the answers. The result is moved into
    // the blocking closure below, which decides which of them to keep — that decision needs the
    // on-disk file list, and reading it is itself blocking.
    //
    // The stored credentials are read first (ADR-297 decision 3). A log checked for some of them is
    // not a checked log, so when they cannot all be read every log is left out instead.
    step(SupportStep::PollerLogs);
    let scan = support_bundle::env_scan();
    let (scan, logs) = match admin.creds.secret_literals().await {
        Ok(values) => (
            scan.with_literals(
                "the secret of a credential stored in this deployment",
                values,
            ),
            Some(collect_remote_poller_logs(st, admin, hours).await),
        ),
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: stored credentials unreadable, logs left out");
            (scan, None)
        }
    };

    // ── Logs, then assembly ───────────────────────────────────────────────────────────────────
    // Everything from here is synchronous and unbounded-ish: `collect_logs` reads up to
    // MAX_LOG_BYTES (24 MB) of rotated log files off disk, and `finish` then runs the redaction
    // scan and the gzip over those same bytes. There are no awaits left in `build`, so on a Tokio
    // worker that stretch is a straight stall of one runtime thread — on a support bundle, i.e.
    // exactly when the deployment is already unwell and someone is watching. Onto the blocking
    // pool, the same discipline the IP→ASN reloader (`ipasn::start_reload`) and the store-and-forward disk
    // read (`yagra-poller`) already follow.
    step(SupportStep::Checking);
    tokio::task::spawn_blocking(move || {
        let checked = logs.is_some();
        match logs {
            Some(remote) => collect_logs(&mut b, hours, remote),
            None => {
                b.notice(NoticeKind::LogsUnchecked, "");
                b.omit(
                    "logs/",
                    "at least one stored credential could not be decrypted, so the logs could not \
                     be checked for it and none is carried. health/credentials.json says which",
                );
            }
        }
        let mut made = b.finish(scan, now)?;
        made.scan = made.scan.filter(|_| checked);
        Ok(made)
    })
    .await
    // A `JoinError` here means the assembly panicked or was cancelled — the bundle genuinely was
    // not produced, which is what `Archive` already means to the caller. Reusing it keeps
    // `BundleError` (and so the 500 it maps to) unchanged.
    .map_err(|e| BundleError::Archive(std::io::Error::other(e)))?
}

/// How many audit rows to carry. The store's own page maximum — enough to cover the change that
/// preceded an incident without turning the bundle into an audit export.
const AUDIT_ROWS: i64 = yagra_auth::audit::MAX_LIMIT;

/// How many alert-history transitions to carry for the named node. Bounded per node rather than
/// per bundle: this is "how has this one device behaved lately", not an incident export.
const NODE_HISTORY_ROWS: i64 = 200;

/// Add the `node/` section: everything this deployment knows about one node (ADR-045 Inc.1).
///
/// Five files, each collected independently. The module's "degrade, never fail" rule applies here
/// too, and it is what makes an unknown node id produce a bundle carrying five explained omissions
/// rather than an error in place of the whole archive — a bundle is requested *because* something
/// is wrong, and "that id does not resolve" is itself an answer worth shipping.
///
/// **The pair that earns the section is `collection.json` and `metrics.json`.** One says what the
/// node is *configured* to collect; the other says which of those are actually arriving. Either
/// alone is ambiguous in exactly the way ADR-046 named — "no data" reads as "not configured" when
/// you cannot see the configuration beside it.
async fn add_node_section(
    b: &mut BundleBuilder,
    st: &ApiState,
    admin: &super::AdminState,
    node_id: uuid::Uuid,
) -> Result<(), BundleError> {
    let node = NodeId::from(node_id);

    // Identity — assembled from the same seams the WebUI and MCP read (`node_kinds`,
    // `node_assignment_of`, `display_state`) rather than re-derived here. A bundle that described
    // the node differently from the screens it was taken to explain would be worse than no
    // section: the reader would have to work out which of the two to believe.
    match admin.repo.get_node(node_id).await {
        Ok(Some(row)) => {
            let kind = super::nodes::node_kinds(admin, &[node_id])
                .await
                .remove(&node_id);
            let assignment = super::pollers::node_assignment_of(st, admin, node_id)
                .await
                .ok();
            let state = super::nodes::display_state(st, node).await;
            b.add_json(
                "node/identity.json",
                "What this node is, where it sits, and which poller currently holds it",
                &serde_json::json!({
                    "node": row,
                    "kind": kind,
                    "display_state": state,
                    "assignment": assignment,
                }),
            )?;
        }
        Ok(None) => b.omit(
            "node/identity.json",
            "the requested node_id does not exist in this deployment's inventory. The rest of the \
             node/ section is absent for the same reason.",
        ),
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: node identity unavailable");
            b.unreadable("node/identity.json", "PostgreSQL was not readable");
        }
    }

    // The interface rows exactly as stored. This is the file the section was added for: every
    // column of `interfaces` is written by a *different* walk under COALESCE, so "what is stored"
    // and "what the device answers" are separate questions and only the first one is answerable
    // from core. ⚠️ An empty array means the walk has never stored a row for this node — it does
    // not mean the device has no ports.
    match admin.repo.list_interfaces(node_id).await {
        Ok(rows) => b.add_json(
            "node/interfaces.json",
            "The stored `interfaces` rows verbatim — names, speed, duplex, media, transceiver and \
             optical bounds. `ifAlias` is operator-authored text and is carried as written",
            &rows,
        )?,
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: interface rows unavailable");
            b.unreadable("node/interfaces.json", "PostgreSQL was not readable");
        }
    }

    // What the poller is *told* to collect (the resolved set, not the node's own overrides —
    // resolved is what actually goes on the wire).
    match super::collection::node_collection(admin, node_id, true).await {
        Ok(set) => b.add_json(
            "node/collection.json",
            "The effective collection set: the OIDs this node is configured to poll, after profile \
             and group defaults are applied. Read together with node/metrics.json",
            &set,
        )?,
        Err(e) => {
            tracing::warn!(error = %e.message(), "support bundle: node collection unavailable");
            b.unreadable(
                "node/collection.json",
                "the collection set could not be resolved for this node; the cause is in the \
                 bundled core log",
            );
        }
    }

    // …and which of those are actually arriving. The counterpart to the file above.
    match super::metrics::node_metric_inventory(admin, st.store.as_ref(), node_id, None).await {
        Ok(entries) => b.add_json(
            "node/metrics.json",
            "The metric inventory: per metric, whether data is arriving and how it must be read. A \
             metric present in node/collection.json but flagged no_data here is the difference \
             between 'not configured' and 'configured but not arriving'",
            &entries,
        )?,
        Err(e) => {
            tracing::warn!(error = %e.message(), "support bundle: metric inventory unavailable");
            b.unreadable(
                "node/metrics.json",
                "the metric inventory could not be built; the TSDB may be unreachable — see \
                 health/dependencies.json",
            );
        }
    }

    // Current alerts plus recent transitions for this node alone.
    let active = st.alerts.alerts_for(node);
    match st.history.as_ref() {
        Some(store) => {
            match store
                .search(&crate::alerts::history::HistoryFilter {
                    node_id: Some(node_id),
                    limit: NODE_HISTORY_ROWS,
                    ..crate::alerts::history::HistoryFilter::default()
                })
                .await
            {
                Ok(rows) => b.add_json(
                    "node/alerts.json",
                    "This node's currently-active alerts and its most recent alert transitions",
                    &serde_json::json!({ "active": active, "history": rows }),
                )?,
                Err(e) => {
                    tracing::warn!(error = %e, "support bundle: node alert history unavailable");
                    b.add_json(
                        "node/alerts.json",
                        "This node's currently-active alerts. The transition history was not \
                         readable — see the bundled core log",
                        &serde_json::json!({ "active": active, "history": null }),
                    )?;
                }
            }
        }
        None => b.add_json(
            "node/alerts.json",
            "This node's currently-active alerts. This core keeps no alert history store, so there \
             are no transitions to carry",
            &serde_json::json!({ "active": active, "history": null }),
        )?,
    }

    Ok(())
}

/// Add core's rotated log files, or record why there are none.
///
/// The "not configured" branch is not an error and says so in words an operator can act on: file
/// logging is opt-in, and a bundle from a deployment without it is still worth having — it just
/// cannot answer what happened before the current process started.
fn collect_logs(b: &mut BundleBuilder, hours: u32, remote: RemoteLogs) {
    let Some(dir) = yagra_telemetry::log_dir() else {
        b.omit(
            "logs/",
            "on-disk logging is not enabled: set YAGRA_LOG_DIR (and mount a volume there) so a \
             future bundle can carry core's own log, including a panic from a run that has already \
             ended. Without it the logs exist only in `docker logs` on the host.",
        );
        // A remote site's log arrives over the bus and never touches this directory, so it is still
        // worth carrying — the two paths share only the archive they land in.
        add_remote_poller_logs(b, remote, &std::collections::BTreeSet::new());
        return;
    };
    let since = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(u64::from(hours) * 3600))
        .unwrap_or(std::time::UNIX_EPOCH);
    let collected = support_bundle::collect_logs(&dir, "yagra-core", since, MAX_LOG_BYTES);
    for (name, bytes) in collected.files {
        b.add_bytes(
            &format!("logs/{name}"),
            "One rotated hour of core's structured log (JSON lines)",
            bytes,
        );
    }
    // Both caps are reported. A log truncated silently reads as "nothing was logged", which is a
    // wrong answer rather than a missing one.
    if collected.dropped_for_size > 0 {
        b.notice(NoticeKind::LogsCut, "");
        b.omit(
            format!("{} older log file(s)", collected.dropped_for_size),
            format!(
                "the bundle's {MAX_LOG_BYTES}-byte log cap was reached; the newest hours were kept. \
                 Request a shorter window, or take the older hours in a second bundle."
            ),
        );
    }
    if collected.outside_window > 0 {
        b.omit(
            format!(
                "{} log file(s) older than the window",
                collected.outside_window
            ),
            format!(
                "outside the requested {hours}-hour window; re-request with a larger since_hours"
            ),
        );
    }

    let colocated = collect_poller_logs(b, &dir, since);
    add_remote_poller_logs(b, remote, &colocated);
}

/// Where a co-located poller writes its own rolling log files: a subdirectory of core's log
/// directory, so one mounted volume serves both (ADR-045 Inc.3).
///
/// A subdirectory rather than the same directory, even though the filename prefixes already
/// differ. `collect_logs` selects by prefix, and a prefix match is a weaker guarantee than a path:
/// separating them physically means neither collector can ever pick up the other's files, whatever
/// a future service ends up being called.
const POLLER_LOG_SUBDIR: &str = "pollers";

/// The poller share of the bundle's log budget, across **all** pollers.
///
/// Deliberately a **separate** budget rather than a larger shared one: core's [`MAX_LOG_BYTES`] is
/// untouched, so adding this section cannot make a bundle carry less of core's log than the same
/// bundle carried before. A chatty poller must not be able to push out the file that answers "did
/// core even start".
const POLLER_LOG_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Add any co-located poller's rotated log files, and return the poller ids they covered.
///
/// **This reaches only pollers that share a filesystem with core** — the single-node composition,
/// where they are two containers on one host. A remote-site poller writes its logs at its own site
/// and nothing here can see them; since ADR-045 Inc.4 those arrive over the bus instead
/// ([`add_remote_poller_logs`]), and whichever path fails still says so in the manifest rather than
/// leaving an absence, because "no poller logs" and "no poller" look identical in an archive.
///
/// What it *does* reach, and the bus never will, is a poller that is **no longer running**. That
/// is the whole reason this exists alongside the bus path: a poller killed by the OOM killer
/// cannot answer a request, but its last hour is on disk. Same argument ADR-045 decision 2 made for
/// core, one component over.
///
/// The returned id set is what stops the two paths carrying the same file twice for a co-located
/// poller that also answered on the bus.
fn collect_poller_logs(
    b: &mut BundleBuilder,
    core_dir: &std::path::Path,
    since: std::time::SystemTime,
) -> std::collections::BTreeSet<String> {
    let mut covered = std::collections::BTreeSet::new();
    let dir = core_dir.join(POLLER_LOG_SUBDIR);
    if !dir.is_dir() {
        b.omit(
            "logs/ (poller)",
            "no co-located poller log directory. A poller writes here only when it shares core's \
             log volume and sets YAGRA_LOG_DIR to the pollers/ subdirectory; a remote-site poller \
             never can, because its disk is at its own site — it is asked over the bus instead, and \
             any site that did not answer is listed separately below.",
        );
        return covered;
    }
    let collected = support_bundle::collect_logs(&dir, "yagra-poller", since, POLLER_LOG_MAX_BYTES);
    if collected.files.is_empty() && collected.dropped_for_size == 0 {
        b.omit(
            "logs/ (poller)",
            "the poller log directory exists but held nothing inside the window. A poller that has \
             not run in this window writes nothing — check health/pollers.json for whether one was \
             expected to be alive.",
        );
    }
    for (name, bytes) in collected.files {
        if let Some(id) = poller_id_from_log_name(&name) {
            covered.insert(id);
        }
        b.add_bytes(
            &format!("logs/{name}"),
            "One rotated hour of a co-located poller's structured log (JSON lines). The filename \
             carries the poller id",
            bytes,
        );
    }
    if collected.dropped_for_size > 0 {
        b.omit(
            format!("{} older poller log file(s)", collected.dropped_for_size),
            format!(
                "the {POLLER_LOG_MAX_BYTES}-byte poller log cap was reached; the newest hours were \
                 kept. This budget is separate from core's, so nothing of core's log was displaced."
            ),
        );
    }
    covered
}

/// Recover the poller id from a log filename written by `yagra_telemetry::file_prefix`:
/// `yagra-poller-<id>.<YYYY-MM-DD-HH>.log`.
///
/// Used only to avoid carrying a co-located poller's log twice when it answers on the bus as well.
/// A name that does not parse yields `None`, which costs a duplicate rather than a missing file —
/// the safe direction for a diagnostic artefact.
fn poller_id_from_log_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix("yagra-poller-")?;
    let (id, _) = rest.split_once('.')?;
    (!id.is_empty()).then(|| id.to_owned())
}

/// Ask every live poller that can answer for its own log, over the bus (ADR-045 Inc.4).
///
/// Which pollers: those the coordinator currently considers **online** and that advertise
/// [`yagra_bus::CAP_LOG_SHIP`]. The capability is the difference between "this site sent nothing"
/// and "there was nothing to send" — a poller with no file layer would answer every request with an
/// empty reply, indistinguishable from one that is not subscribed at all.
///
/// Returns an empty result — never an error — when there is no collector (skeleton mode) or no
/// write side. A bundle is requested because something is broken; a bus that is down is a section
/// this bundle lacks, not a reason to refuse it.
async fn collect_remote_poller_logs(
    st: &ApiState,
    admin: &super::AdminState,
    hours: u32,
) -> RemoteLogs {
    let Some(collector) = st.poller_logs.as_ref() else {
        return RemoteLogs::default();
    };
    let targets: Vec<String> = admin
        .coordinator
        .poller_views(std::time::Instant::now())
        .into_iter()
        .filter(|v| v.online && v.caps.iter().any(|c| c == yagra_bus::CAP_LOG_SHIP))
        .map(|v| v.id)
        .collect();
    let since = chrono::Utc::now() - chrono::Duration::hours(i64::from(hours));
    collector.collect(&targets, since.timestamp()).await
}

/// Add what the remote pollers sent, and name every one that sent nothing.
///
/// `already_on_disk` holds the ids the disk path already covered, so a co-located poller that also
/// answered on the bus does not appear twice. Its disk copy wins, deliberately: it is the one that
/// survives the poller dying, and it was collected under the same cap as core's own log.
fn add_remote_poller_logs(
    b: &mut BundleBuilder,
    remote: RemoteLogs,
    already_on_disk: &std::collections::BTreeSet<String>,
) {
    let (asked, answered) = (remote.asked, remote.answered);
    let mut said_something = false;
    for f in remote.files {
        if already_on_disk.contains(&f.poller_id) {
            continue;
        }
        said_something = true;
        // The name came over the bus from another host. The archive writer refuses one that could
        // leave the extraction directory, and that refusal fails the whole bundle — so a name that
        // is not one plain file name is left out and said, rather than costing every other file.
        if !is_plain_file_name(&f.name) {
            b.omit(
                format!("logs/remote/ ({})", f.poller_id),
                "the poller sent a log file whose name is not a plain file name, so it was left out"
                    .to_owned(),
            );
            continue;
        }
        b.add_bytes(
            &format!("logs/remote/{}", f.name),
            "One rotated hour of a remote-site poller's structured log (JSON lines), sent over the \
             bus. The poller scanned it for its own device credentials before sending — core's scan \
             cannot see those",
            f.bytes,
        );
    }
    for gap in remote.gaps {
        if already_on_disk.contains(&gap.poller_id) {
            continue;
        }
        said_something = true;
        let what = match &gap.file {
            Some(file) => format!("logs/remote/{file} ({})", gap.poller_id),
            None => format!("logs/remote/ ({})", gap.poller_id),
        };
        // A file its own scan matched is the poller's name plus the file; silence is the poller.
        match gap.file {
            Some(file) => b.notice(NoticeKind::SecretFound, format!("logs/remote/{file}")),
            None => b.notice(NoticeKind::PollerSilent, gap.poller_id.as_str()),
        }
        b.omit(what, gap.why);
    }
    if said_something {
        return;
    }
    // Nothing under logs/remote/ and nothing to explain — which, on its own, is the one shape in
    // this artefact that means its own opposite. A single-node deployment produces it because every
    // reply was deduplicated against a disk copy; a deployment whose bus path is entirely dead
    // produces exactly the same archive. Found on the first real bundle after Inc.4 shipped. So say
    // which of the two it was, the same way `secret_literals_skipped_short` disambiguates a zero.
    b.omit(
        "logs/remote/",
        match asked {
            0 => "no poller was asked for its log over the bus: none that core currently considers \
                  online advertises the `log-ship` capability. A poller advertises it only when \
                  YAGRA_LOG_DIR is set, and only a build from v0.2.12 onward knows how to answer at \
                  all. health/pollers.json lists what each one does advertise."
                .to_owned(),
            // ⚠️ Both numbers, always. `asked` alone cannot tell a deduplicated reply from silence
            // — a poller that never answered is just as invisible in the file list as one whose
            // reply was superseded by its disk copy. Saying "and answered" from `asked` was wrong
            // for exactly one poller-shape, which is the shape this sentence is read in.
            n => format!(
                "{n} poller(s) were asked for their logs over the bus; {answered} answered. Every \
                 one of them also shares this host's log volume, so what is carried above under \
                 logs/ is their disk copy rather than their reply — the disk copy is preferred \
                 because it survives the poller dying, which a reply cannot. Both numbers are here \
                 because an empty logs/remote/ otherwise reads the same whether the bus path worked \
                 or was dead."
            ),
        },
    );
}

/// One file name and nothing more: no separator of either kind, no NUL, not `.` or `..`.
fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private directory for one test, named after the test so two cannot collide.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("yagra-poller-logs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// No subdirectory ⇒ an omission, **not** silence. "No poller logs" and "no poller" look
    /// identical in an archive, and the whole point of the manifest is that they must not.
    #[test]
    fn a_deployment_with_no_colocated_poller_says_so() {
        let dir = scratch("absent");
        let mut b = BundleBuilder::new(6);
        collect_poller_logs(&mut b, &dir, std::time::UNIX_EPOCH);

        assert!(b.paths().is_empty());
        let why = b
            .omissions()
            .into_iter()
            .find(|(what, _)| *what == "logs/ (poller)")
            .expect("the absence is declared")
            .1
            .to_owned();
        assert!(why.contains("remote-site"), "{why}");
    }

    /// The file is carried under `logs/` with its name intact — the name is what identifies which
    /// poller wrote it, so a collector that renamed it would throw away the answer to "which one".
    #[test]
    fn a_colocated_pollers_log_is_carried_with_its_id_in_the_name() {
        let dir = scratch("present");
        let pollers = dir.join(super::POLLER_LOG_SUBDIR);
        std::fs::create_dir_all(&pollers).unwrap();
        std::fs::write(
            pollers.join("yagra-poller-edge-1.2026-08-16-10.log"),
            b"{\"msg\":\"hi\"}\n",
        )
        .unwrap();

        let mut b = BundleBuilder::new(6);
        collect_poller_logs(&mut b, &dir, std::time::UNIX_EPOCH);

        assert_eq!(
            b.paths(),
            vec!["logs/yagra-poller-edge-1.2026-08-16-10.log"]
        );
    }

    /// A directory that exists but is empty within the window is its own answer, and a different
    /// one from "no poller here" — it means a poller was set up and has not written lately.
    #[test]
    fn an_empty_poller_directory_is_reported_separately_from_an_absent_one() {
        let dir = scratch("empty");
        std::fs::create_dir_all(dir.join(super::POLLER_LOG_SUBDIR)).unwrap();

        let mut b = BundleBuilder::new(6);
        collect_poller_logs(&mut b, &dir, std::time::UNIX_EPOCH);

        let why = b
            .omissions()
            .into_iter()
            .find(|(what, _)| *what == "logs/ (poller)")
            .expect("the empty directory is declared")
            .1
            .to_owned();
        assert!(why.contains("health/pollers.json"), "{why}");
    }

    /// ⚠️ The property that makes this section safe to add at all: **core's budget is untouched.**
    /// If the two shared one, a chatty poller could displace the file that answers "did core even
    /// start" — which is the first question a bundle is taken to answer.
    #[test]
    fn the_poller_budget_is_separate_from_cores() {
        assert_ne!(
            super::POLLER_LOG_MAX_BYTES,
            MAX_LOG_BYTES,
            "a shared budget lets poller logs displace core's"
        );
        // A const block: both operands are constants, so this is checked when the crate compiles
        // rather than when the test runs. Stronger than the assertion above, and the reason the
        // weaker one stays is its message — a `const` failure names no reason.
        const { assert!(super::POLLER_LOG_MAX_BYTES < MAX_LOG_BYTES) };
    }

    /// 🚨 The shape that reads as its own opposite, and the reason this test exists at all.
    ///
    /// On a single-node deployment every poller is co-located, so every bus reply is deduplicated
    /// against a disk copy and `logs/remote/` comes out empty. A deployment whose bus path is
    /// **entirely dead** produces the identical archive. Found by taking a real bundle right after
    /// Inc.4 shipped — the same class of ambiguity ADR-045 paid for once already with
    /// `secret_literals_enforced: 0`.
    #[test]
    fn an_empty_remote_section_says_which_of_its_two_meanings_it_has() {
        use yagra_ops::poller_logs::{RemoteLogFile, RemoteLogs};

        let mut disk = std::collections::BTreeSet::new();
        disk.insert("edge-1".to_owned());

        // Asked, answered, deduplicated: the fan-out ran and the manifest has to say so.
        let mut b = BundleBuilder::new(6);
        add_remote_poller_logs(
            &mut b,
            RemoteLogs {
                files: vec![RemoteLogFile {
                    poller_id: "edge-1".to_owned(),
                    name: "yagra-poller-edge-1.2026-08-16-10.log".to_owned(),
                    bytes: b"{}\n".to_vec(),
                }],
                gaps: Vec::new(),
                asked: 1,
                answered: 1,
            },
            &disk,
        );
        assert!(
            b.paths().is_empty(),
            "the disk copy already carried it — it survives the poller dying, a reply does not"
        );
        let why = b
            .omissions()
            .into_iter()
            .find(|(what, _)| *what == "logs/remote/")
            .expect("an empty remote section must explain itself")
            .1
            .to_owned();
        assert!(why.contains("1 poller(s) were asked"), "{why}");
        assert!(why.contains("1 answered"), "{why}");

        // Nobody asked, because nobody can answer: a different fact, and a different sentence.
        let mut b = BundleBuilder::new(6);
        add_remote_poller_logs(&mut b, RemoteLogs::default(), &disk);
        let why = b
            .omissions()
            .into_iter()
            .find(|(what, _)| *what == "logs/remote/")
            .expect("an empty remote section must explain itself")
            .1
            .to_owned();
        assert!(why.contains("log-ship"), "{why}");
        assert!(
            !why.contains("were asked"),
            "\"nobody could answer\" must not read as \"everybody answered\": {why}"
        );
    }

    /// 🚨 The wording bug this pins, caught by reading a live bundle rather than by any test: a
    /// poller that was asked and **said nothing** is as invisible in the file list as one whose
    /// reply was deduplicated, so a sentence built from `asked` alone claimed "and answered" about
    /// a site that had not. Both numbers, or the sentence is a guess.
    #[test]
    fn a_site_that_was_asked_and_stayed_silent_is_not_reported_as_having_answered() {
        use yagra_ops::poller_logs::{RemoteLogGap, RemoteLogs};

        let mut disk = std::collections::BTreeSet::new();
        disk.insert("edge-1".to_owned());

        let mut b = BundleBuilder::new(6);
        add_remote_poller_logs(
            &mut b,
            RemoteLogs {
                files: Vec::new(),
                // The gap is suppressed because the disk copy covers this poller — which is exactly
                // why the counts have to carry the fact instead.
                gaps: vec![RemoteLogGap {
                    poller_id: "edge-1".to_owned(),
                    file: None,
                    why: "it did not finish answering".to_owned(),
                }],
                asked: 1,
                answered: 0,
            },
            &disk,
        );
        let why = b
            .omissions()
            .into_iter()
            .find(|(what, _)| *what == "logs/remote/")
            .expect("an empty remote section must explain itself")
            .1
            .to_owned();
        assert!(why.contains("0 answered"), "{why}");
    }

    /// The accepting half: a genuinely remote poller's log is carried, and then the summary line is
    /// **absent** because the section speaks for itself. A test suite that only ever exercised the
    /// empty case would pass just as well if the files were dropped on the floor.
    #[test]
    fn a_genuinely_remote_log_is_carried_and_needs_no_explanation() {
        use yagra_ops::poller_logs::{RemoteLogFile, RemoteLogs};

        let mut b = BundleBuilder::new(6);
        add_remote_poller_logs(
            &mut b,
            RemoteLogs {
                files: vec![RemoteLogFile {
                    poller_id: "edge-tokyo-1".to_owned(),
                    name: "yagra-poller-edge-tokyo-1.2026-08-16-10.log".to_owned(),
                    bytes: b"{\"message\":\"hi\"}\n".to_vec(),
                }],
                gaps: Vec::new(),
                asked: 1,
                answered: 1,
            },
            // Nothing on disk: this site's volume is at its own site.
            &std::collections::BTreeSet::new(),
        );
        assert_eq!(
            b.paths(),
            vec!["logs/remote/yagra-poller-edge-tokyo-1.2026-08-16-10.log"]
        );
        assert!(
            !b.omissions()
                .iter()
                .any(|(what, _)| *what == "logs/remote/"),
            "the section carries files, so it does not need a line saying why it is empty"
        );
    }

    /// A remote poller's file name is another host's data. One the archive writer would refuse used
    /// to fail the whole bundle; now that file is left out and named, and the rest still ships.
    #[test]
    fn a_remote_log_with_an_unsafe_name_is_left_out_not_fatal() {
        use yagra_ops::poller_logs::{RemoteLogFile, RemoteLogs};

        let file = |poller: &str, name: &str| RemoteLogFile {
            poller_id: poller.to_owned(),
            name: name.to_owned(),
            bytes: b"{}\n".to_vec(),
        };
        let mut b = BundleBuilder::new(6);
        add_remote_poller_logs(
            &mut b,
            RemoteLogs {
                files: vec![
                    file("edge-1", "..\\..\\escape.log"),
                    file("edge-2", "../escape.log"),
                    file("edge-3", "yagra-poller-edge-3.2026-08-16-10.log"),
                ],
                gaps: Vec::new(),
                asked: 3,
                answered: 3,
            },
            &std::collections::BTreeSet::new(),
        );
        assert_eq!(
            b.paths(),
            vec!["logs/remote/yagra-poller-edge-3.2026-08-16-10.log"]
        );
        let omitted: Vec<&str> = b.omissions().iter().map(|(what, _)| *what).collect();
        assert!(omitted.contains(&"logs/remote/ (edge-1)"), "{omitted:?}");
        assert!(omitted.contains(&"logs/remote/ (edge-2)"), "{omitted:?}");
        b.finish(
            yagra_common::secret_scan::SecretScan::new(),
            chrono::Utc::now(),
        )
        .expect("the bundle still builds");
    }
}
