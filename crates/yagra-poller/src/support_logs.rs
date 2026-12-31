// SPDX-License-Identifier: AGPL-3.0-only
//! Answering core's request for this poller's own log (ADR-045 Increment 4).
//!
//! # What this is for, and what it is not
//!
//! A support bundle is assembled by core (ADR-045 decision 1). Increment 3 gave it a co-located
//! poller's log for free — same host, one shared volume — but a poller at a monitored site has its
//! own disk, and nothing core can read reaches it. This module is that crossing.
//!
//! **It is not a substitute for the disk path, and the disk path is not a substitute for it.** They
//! cover disjoint failures, which is the whole reason both exist:
//!
//! | | reaches | cannot reach |
//! |---|---|---|
//! | disk (Inc.3) | a co-located poller, **including a run that has already died** | another host |
//! | bus (this)   | **a live poller at another site** | one that is not running |
//!
//! A poller killed by the OOM killer cannot answer a request; its last hour is on the volume beside
//! core, if it shares one. A poller three networks away is running fine and has nothing on any disk
//! core can see. Same argument ADR-045 decision 2 made for core, one component over.
//!
//! # The secret scan runs **here**, and that is the security decision of the increment
//!
//! The shapes and the length floor are [`yagra_common::secret_scan`]'s, the same ones core runs
//! (ADR-297 decision 1). What this side adds is the values: a working set holds every credential
//! this poller polls with, in plaintext, and a log line can only have leaked one of those. Scanning
//! before the bytes leave also means a hit never crosses the site's own link.
//!
//! **A match leaves out that file and names the rule, never the value** (ADR-297 decision 2). The
//! file goes whole rather than having a line blanked: blanking would assume the match is the only
//! secret in it.
//!
//! One limit, stated rather than hidden: the values come from the **current** working set, so a
//! credential removed since a log line was written is not among them.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use yagra_bus::{encode_raw, LogBus, NatsBus, PollerLogChunk, PollerLogRequest};
use yagra_common::secret_scan::SecretScan;
use yagra_telemetry::{spawn_cancellable, CancellationToken};

use crate::working_set::WorkingSet;

/// The service name this binary passed to `yagra_telemetry::init_instance`, and therefore the first
/// half of its log filenames. Named here so the reader and the writer cannot drift apart.
pub(crate) const SERVICE_NAME: &str = "yagra-poller";

/// Raw bytes per chunk.
///
/// NATS's default maximum payload is 1 MB and base64 costs 4/3, so this leaves the encoded body
/// around 340 KB — room for the JSON envelope and for a deployment that has lowered `max_payload`
/// somewhat, without paying a message per kilobyte.
const CHUNK_BYTES: usize = 256 * 1024;

/// The scan for this poller's own log: the shared shapes, and every credential it polls with.
fn scan_for(ws: &WorkingSet) -> SecretScan {
    scan_of(ws.secret_literals())
}

/// Split from [`scan_for`] so a test can name the values without a working set.
fn scan_of(literals: Vec<String>) -> SecretScan {
    SecretScan::new().with_literals("a device credential this poller currently holds", literals)
}

/// Serve support-log requests for the lifetime of the process (ADR-045 Inc.4).
///
/// One request at a time, deliberately: a bundle is taken by a human pressing a button, so there is
/// no concurrency to win, and serialising means the file read and the base64 of a multi-megabyte log
/// cannot overlap with a second copy of themselves on a small remote host.
pub(crate) async fn run_log_request_loop<S>(
    mut stream: S,
    poller_id: String,
    dir: PathBuf,
    working_set: Arc<Mutex<WorkingSet>>,
    bus: Arc<dyn LogBus>,
) where
    S: futures::Stream<Item = PollerLogRequest> + Unpin,
{
    use futures::StreamExt;
    while let Some(req) = stream.next().await {
        // Addressed to someone else: the subject already routed it, so this can only be a mistake or
        // a probe. Answering would put this site's log body on the wire for a request it was not the
        // subject of — the same reasoning `run_upgrade_loop` applies, with a disclosure at stake
        // rather than a wrong install.
        if req.poller_id != poller_id {
            tracing::warn!(
                intended = %req.poller_id,
                "ignoring a support-log request addressed elsewhere"
            );
            continue;
        }
        // The scan is built per request, from the credentials held right now. The lock is taken and
        // released in this statement — a `MutexGuard` alive across the `.await` below would make
        // the whole loop `!Send` and so unspawnable, which is the compiler enforcing the rule that
        // the poll loop must never wait behind a support request.
        let scan = working_set.lock().ok().map(|ws| scan_for(&ws));
        let reply = match scan {
            Some(scan) => {
                // Up to 24 MB is read and looked through, which must not hold up a poll.
                let (asked, id, dir) = (req.clone(), poller_id.clone(), dir.clone());
                let made =
                    tokio::task::spawn_blocking(move || build_reply(&asked, &id, &dir, &scan));
                match made.await {
                    Ok(reply) => reply,
                    Err(e) => {
                        tracing::error!(error = %e, "support-log request failed");
                        refusal(&req, &poller_id, "the log could not be put together")
                    }
                }
            }
            // A poisoned lock means another task panicked holding it. Refuse rather than ship with
            // an empty literal set: "we could not build the check" must never read as "the check
            // passed" (ADR-045's lesson about a `0` that means its own opposite).
            None => {
                tracing::error!("support-log request refused: the working set is unreadable");
                refusal(
                    &req,
                    &poller_id,
                    "the working set could not be read, so the credential scan could not be built. \
                     Refusing rather than sending an unchecked log",
                )
            }
        };
        send_all(&*bus, reply).await;
    }
}

/// Collect, scan and chunk this poller's log into the messages that answer one request.
///
/// Pure apart from the filesystem read, so the whole decision — which files, the cap, what is left
/// out, the terminal marker — is reachable from a test without a bus.
pub(crate) fn build_reply(
    req: &PollerLogRequest,
    poller_id: &str,
    dir: &Path,
    scan: &SecretScan,
) -> Vec<PollerLogChunk> {
    let since = std::time::UNIX_EPOCH
        + std::time::Duration::from_secs(u64::try_from(req.since_unix_s).unwrap_or(0));
    let max = usize::try_from(req.max_bytes).unwrap_or(usize::MAX);
    // The same collector core uses, from the crate that writes these files, with the same
    // newest-first ordering: when the cap bites, the hour being debugged is the one that travels.
    //
    // ⚠️ The trailing dot is load-bearing. `file_prefix` produces `yagra-poller-edge-1`, which is a
    // **prefix of** `yagra-poller-edge-10`, so selecting on it alone would make one site ship
    // another site's log. `tracing-appender` always puts a `.` between the prefix and the hour.
    let prefix = format!(
        "{}.",
        yagra_telemetry::file_prefix(SERVICE_NAME, Some(poller_id))
    );
    let collected = yagra_telemetry::collect_logs(dir, &prefix, since, max);

    // Every file is scanned before a single chunk is built, so "nothing is fit to send" is known in
    // time to answer with a refusal — the one thing an N-1 core can report.
    let files: Vec<(String, Vec<u8>, Option<&'static str>)> = collected
        .files
        .into_iter()
        .map(|(name, bytes)| {
            let hit = scan.check(&bytes);
            if let Some(rule) = hit {
                tracing::error!(
                    file = %name,
                    rule = %rule,
                    "left a log file out of a support-log reply: this poller's own scan matched"
                );
            }
            (name, bytes, hit)
        })
        .collect();
    if !files.is_empty() && files.iter().all(|(_, _, hit)| hit.is_some()) {
        return refusal(
            req,
            poller_id,
            "this poller's own scan matched in every log file it had, so none was sent; the rules \
             and the files are in this poller's log, the values are nowhere",
        );
    }

    let chunk = |seq: u32, name: &str, bytes: String, withheld: Option<&str>| PollerLogChunk {
        request_id: req.request_id,
        poller_id: poller_id.to_owned(),
        seq,
        last: false,
        name: name.to_owned(),
        bytes,
        refused: None,
        withheld: withheld.map(str::to_owned),
    };
    let mut out = Vec::new();
    let mut seq = 0u32;
    for (name, bytes, hit) in files {
        if let Some(rule) = hit {
            out.push(chunk(seq, &name, String::new(), Some(rule)));
            seq += 1;
            continue;
        }
        for slice in bytes.chunks(CHUNK_BYTES) {
            out.push(chunk(seq, &name, encode_raw(slice), None));
            seq += 1;
        }
    }
    // Always a terminal message, even when there is nothing to send. Core stops waiting on `last`,
    // so an empty answer that ended silently would cost this poller the full deadline and then be
    // recorded as "did not answer" — which is a different, and wrong, statement about the site.
    out.push(PollerLogChunk {
        request_id: req.request_id,
        poller_id: poller_id.to_owned(),
        seq,
        last: true,
        name: String::new(),
        bytes: String::new(),
        refused: None,
        withheld: None,
    });
    out
}

/// The one-message answer that says "nothing, and here is the rule".
fn refusal(req: &PollerLogRequest, poller_id: &str, why: &str) -> Vec<PollerLogChunk> {
    vec![PollerLogChunk {
        request_id: req.request_id,
        poller_id: poller_id.to_owned(),
        seq: 0,
        last: true,
        name: String::new(),
        bytes: String::new(),
        refused: Some(why.to_owned()),
        withheld: None,
    }]
}

/// Publish every chunk in order. A failed publish abandons the rest: core's deadline covers a
/// half-delivered answer, and retrying into a bus that just refused would only delay that.
async fn send_all(bus: &dyn LogBus, chunks: Vec<PollerLogChunk>) {
    for chunk in chunks {
        if let Err(e) = bus.publish_poller_log_chunk(chunk).await {
            tracing::warn!(error = %e, "failed to publish a support-log chunk");
            return;
        }
    }
}

/// Subscribe to core's support-log requests and start the reply loop.
///
/// **Subscribed only when there is a log directory to read.** A poller with no file layer would
/// answer every request with an empty reply, which core cannot tell apart from "answered nothing on
/// purpose"; the absence of `CAP_LOG_SHIP` in the heartbeat is what makes core name the site instead
/// (ADR-045 Inc.4). The two conditions are deliberately the same one, read from the same place.
pub(crate) async fn start(
    bus: &Arc<NatsBus>,
    poller_id: &str,
    working_set: &Arc<Mutex<WorkingSet>>,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    if let Some(dir) = yagra_telemetry::log_dir() {
        let sub = Box::pin(bus.subscribe_poller_log_requests(poller_id).await?);
        let log_bus: Arc<dyn yagra_bus::LogBus> = bus.clone();
        spawn_cancellable(
            shutdown,
            run_log_request_loop(sub, poller_id.to_owned(), dir, working_set.clone(), log_bus),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yagra-poller-support-logs-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request() -> PollerLogRequest {
        PollerLogRequest {
            poller_id: "edge-1".to_owned(),
            request_id: Uuid::from_u128(9),
            since_unix_s: 0,
            max_bytes: 1024 * 1024,
        }
    }

    /// The reply carries the file under its own name, chunked, and always ends with a terminal
    /// marker. The name is what tells core which poller and which hour it is looking at, so a
    /// collector that renamed it would throw the answer away.
    #[test]
    fn a_log_file_is_chunked_and_the_reply_ends_with_a_terminal_marker() {
        let dir = scratch("present");
        std::fs::write(
            dir.join("yagra-poller-edge-1.2026-08-16-10.log"),
            vec![b'x'; CHUNK_BYTES + 10],
        )
        .unwrap();

        let out = build_reply(&request(), "edge-1", &dir, &scan_of(vec![]));
        assert_eq!(out.len(), 3, "two data chunks plus the terminal marker");
        assert_eq!(out[0].name, "yagra-poller-edge-1.2026-08-16-10.log");
        assert_eq!(out[0].seq, 0);
        assert!(!out[0].last);
        assert_eq!(out[0].slice().unwrap().len(), CHUNK_BYTES);
        assert_eq!(out[1].seq, 1);
        assert_eq!(out[1].slice().unwrap().len(), 10);
        assert!(out[2].last);
        assert!(out[2].bytes.is_empty());
        assert!(out[2].refused.is_none());
    }

    /// An empty answer is still an answer. Ending silently would cost core the whole deadline and
    /// then be recorded as "this site did not respond" — a different and wrong statement.
    #[test]
    fn a_poller_with_no_log_still_answers() {
        let dir = scratch("empty");
        let out = build_reply(&request(), "edge-1", &dir, &scan_of(vec![]));
        assert_eq!(out.len(), 1);
        assert!(out[0].last);
        assert!(out[0].refused.is_none(), "nothing to send is not a refusal");
    }

    /// Another poller's files are not swept up, even from the same directory — and the case that
    /// makes this more than bookkeeping: **`edge-1` is a prefix of `edge-10`**, so selecting on the
    /// bare instance prefix would make one site ship another site's log body. The separator is what
    /// keeps them apart, which is why the prefix is built from `file_prefix` plus a dot rather than
    /// by hand.
    #[test]
    fn only_this_pollers_own_files_are_collected() {
        let dir = scratch("prefix");
        for name in [
            "yagra-poller-edge-1.2026-08-16-10.log",
            "yagra-poller-edge-10.2026-08-16-10.log",
            "yagra-poller-edge-2.2026-08-16-10.log",
            "yagra-core.2026-08-16-10.log",
        ] {
            std::fs::write(dir.join(name), b"{}\n").unwrap();
        }
        let out = build_reply(&request(), "edge-1", &dir, &scan_of(vec![]));
        let names: Vec<&str> = out
            .iter()
            .filter(|c| !c.last)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, vec!["yagra-poller-edge-1.2026-08-16-10.log"]);
    }

    /// A device credential in one file leaves out that file, names it and the rule, never the
    /// value, and the poller's other files still travel (ADR-297 decision 2).
    #[test]
    fn a_credential_in_one_file_leaves_out_that_file_alone() {
        let dir = scratch("secret");
        std::fs::write(
            dir.join("yagra-poller-edge-1.2026-08-16-10.log"),
            b"{\"message\":\"walk failed\",\"community\":\"s3cret-community\"}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("yagra-poller-edge-1.2026-08-16-09.log"),
            b"{\"message\":\"fine\"}\n",
        )
        .unwrap();

        let scan = scan_of(vec!["s3cret-community".to_owned()]);
        let out = build_reply(&request(), "edge-1", &dir, &scan);
        assert_eq!(out.len(), 3, "the file left out, the clean hour, the end");
        assert_eq!(out[0].name, "yagra-poller-edge-1.2026-08-16-10.log");
        assert!(out[0].bytes.is_empty());
        let rule = out[0].withheld.as_deref().expect("it says why");
        assert!(!rule.contains("s3cret-community"), "{rule}");
        assert_eq!(out[1].name, "yagra-poller-edge-1.2026-08-16-09.log");
        assert!(out[1].withheld.is_none() && !out[1].bytes.is_empty());
        assert!(out[2].last && out.iter().all(|c| c.refused.is_none()));
        assert_eq!(out.iter().map(|c| c.seq).collect::<Vec<_>>(), [0, 1, 2]);
    }

    /// With nothing left to send the answer is a refusal: an N-1 core reports that one, and would
    /// otherwise say this site had no log at all.
    #[test]
    fn a_credential_in_every_file_refuses_the_reply() {
        let dir = scratch("all-secret");
        std::fs::write(
            dir.join("yagra-poller-edge-1.2026-08-16-10.log"),
            b"{\"community\":\"s3cret-community\"}\n",
        )
        .unwrap();
        let scan = scan_of(vec!["s3cret-community".to_owned()]);
        let out = build_reply(&request(), "edge-1", &dir, &scan);
        assert_eq!(out.len(), 1);
        assert!(out[0].last);
        let why = out[0].refused.as_deref().expect("a refusal is an answer");
        assert!(!why.contains("s3cret-community"), "{why}");
    }

    /// And the receiving half of the same guard: a scan whose every input is refused is
    /// indistinguishable from one that refuses nothing, so the accepting case is pinned too.
    #[test]
    fn a_log_holding_no_credential_is_accepted() {
        let dir = scratch("clean");
        std::fs::write(
            dir.join("yagra-poller-edge-1.2026-08-16-10.log"),
            b"{\"message\":\"snmp table walk failed\",\"node\":\"core-sw-1\"}\n",
        )
        .unwrap();
        let scan = scan_of(vec!["s3cret-community".to_owned()]);
        let out = build_reply(&request(), "edge-1", &dir, &scan);
        assert_eq!(out.len(), 2, "one data chunk plus the terminal marker");
        assert!(out.iter().all(|c| c.refused.is_none()));
    }

    /// The values this poller looks for are the ones its working set holds.
    #[test]
    fn the_scan_names_a_credential_as_this_pollers() {
        let scan = scan_of(vec!["private-community-1".to_owned()]);
        assert_eq!(
            scan.check(b"{\"detail\":\"tried private-community-1\"}"),
            Some("a device credential this poller currently holds")
        );
    }

    /// Newest first, so the hour being debugged is the one that survives the cap. The same ordering
    /// core's collector applies — a remote poller's contribution must not be selected by different
    /// rules than a co-located one's.
    #[test]
    fn files_are_newest_first_and_the_cap_keeps_the_newest() {
        let dir = scratch("order");
        for hour in ["10", "11", "12"] {
            std::fs::write(
                dir.join(format!("yagra-poller-edge-1.2026-08-16-{hour}.log")),
                vec![b'y'; 100],
            )
            .unwrap();
        }
        let mut req = request();
        req.max_bytes = 250;
        let out = build_reply(&req, "edge-1", &dir, &scan_of(vec![]));
        let names: Vec<&str> = out
            .iter()
            .filter(|c| !c.last)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "yagra-poller-edge-1.2026-08-16-12.log",
                "yagra-poller-edge-1.2026-08-16-11.log"
            ]
        );
    }

    /// A request addressed elsewhere is dropped rather than answered. The subject already routed it,
    /// so this can only be a mistake — and answering would put this site's log body on the wire for
    /// a request that was not its own.
    #[tokio::test]
    async fn a_request_addressed_to_another_poller_is_never_answered() {
        use yagra_bus::InMemoryBus;

        let dir = scratch("misaddressed");
        std::fs::write(
            dir.join("yagra-poller-edge-1.2026-08-16-10.log"),
            b"{\"message\":\"hi\"}\n",
        )
        .unwrap();

        let bus = Arc::new(InMemoryBus::new(8));
        let mut replies = bus.subscribe_poller_log_chunks();
        let mut wrong = request();
        wrong.poller_id = "edge-2".to_owned();

        run_log_request_loop(
            futures::stream::iter(vec![wrong]),
            "edge-1".to_owned(),
            dir,
            Arc::new(Mutex::new(WorkingSet::new())),
            bus.clone(),
        )
        .await;

        assert!(
            replies.try_recv().is_err(),
            "a misaddressed request must produce no reply at all"
        );
    }
}
