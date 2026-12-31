// SPDX-License-Identifier: AGPL-3.0-only
//! Reading one device for a device support request (ADR-297 stage 4).
//!
//! Somebody wants a device to be monitored better than Yagra can today. What the maintainers need
//! is what the device answers, so core asks the poller that already polls it: the credential is
//! here, the device may only answer from here, and nothing but the node's id has to travel.
//!
//! The read is gentle on purpose - one device at a time, one page at a time with a pause between
//! them, and never past [`LIMITS`]. It runs beside the ordinary polls on a socket of its own.
//!
//! What may be read is [`ranges`]; what is taken out of the answers is [`mask`]. Both run here, so
//! that a secret or a name never crosses the bus.

mod mask;
mod ranges;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;
use yagra_bus::{
    DeviceReadBus, DeviceReadChunk, DeviceReadRefusal, DeviceReadRequest, DeviceReadStop, NatsBus,
};
use yagra_telemetry::{spawn_cancellable, CancellationToken};
use yagra_transport::{RawReadError, RawRow, RawSnmpSession, RawValue, Transport, TransportError};

use crate::working_set::{SnmpAccess, WorkingSet};
use mask::{Masker, Secrets};

/// How far one read may go.
struct Limits {
    rows: u32,
    /// Bytes of recording, counted as rows are read: a range is held whole before it is sent.
    bytes: usize,
    time: Duration,
    /// Between two pages.
    pause: Duration,
}

/// Fifty thousand rows is a large chassis; ten minutes is as long as a person will wait.
const LIMITS: Limits = Limits {
    rows: 50_000,
    bytes: 12 * 1024 * 1024,
    time: Duration::from_secs(10 * 60),
    pause: Duration::from_millis(100),
};

/// How long one page may take. Longer than an ordinary poll allows: a maker's slow table is exactly
/// what such a request may be about.
const PAGE_TIMEOUT: Duration = Duration::from_secs(4);
/// Rows asked for at once: a full page, then fewer when that did not arrive.
const PAGE_ROWS: [u32; 2] = [20, 4];
/// Requests that nothing came back for, before the device is left alone. Each costs two timeouts.
const MAX_SILENCES: u32 = 12;
/// Requests it answered without a row. These cost the device little, and one broken table takes a
/// step for every arc between it and the maker's range.
const MAX_COMPLAINTS: u32 = 200;
/// How many arcs a maker's column takes (`1.3.6.1.4.1.9.9.513.1.1.1.1.5`). What is behind them is an
/// index, and an index can be a name of thirty arcs.
const COLUMN_ARCS: usize = 14;
/// How often core hears how far the read is.
const PROGRESS_EVERY: Duration = Duration::from_secs(2);
/// Characters of recording in one message, under the bus's payload limit.
const CHUNK_CHARS: usize = 256 * 1024;

/// Serve core's requests for the lifetime of the process. A new request, or a request to stop,
/// ends the one being served.
async fn run_request_loop<S>(
    mut requests: S,
    poller_id: String,
    working_set: Arc<Mutex<WorkingSet>>,
    transport: Arc<dyn Transport>,
    bus: Arc<dyn DeviceReadBus>,
) where
    S: futures::Stream<Item = DeviceReadRequest> + Unpin,
{
    use futures::StreamExt;
    let mut next = requests.next().await;
    while let Some(req) = next {
        if req.poller_id != poller_id || req.cancel {
            // Addressed elsewhere, or a stop for a read that is already over.
            next = requests.next().await;
            continue;
        }
        let read = serve(&req, &poller_id, &working_set, &*transport, &*bus);
        tokio::pin!(read);
        next = loop {
            tokio::select! {
                biased;
                other = requests.next() => match other {
                    Some(o) if o.poller_id != poller_id
                        || (o.cancel && o.request_id != req.request_id) => {}
                    // Leaving the loop drops `read`, which is what stops it.
                    other => break other,
                },
                () = &mut read => break requests.next().await,
            }
        };
    }
}

/// Answer one request, whatever happens: core waits for the message that says it is the last.
async fn serve(
    req: &DeviceReadRequest,
    poller_id: &str,
    working_set: &Mutex<WorkingSet>,
    transport: &dyn Transport,
    bus: &dyn DeviceReadBus,
) {
    let mut answer = Answer::new(req, poller_id, bus);
    // At once, so core can tell a poller that is reading from one that never heard it.
    answer.progress().await;
    // The lock is released in this statement: polling must never wait behind a read.
    let found = working_set
        .lock()
        .ok()
        .map(|ws| (ws.snmp_access(req.node_id), ws.secret_literals()));
    let access = match found {
        Some((Ok(access), all)) => Ok((access, all)),
        Some((Err(why), _)) => Err(why),
        // A task panicked holding it. Without the credentials nothing can be checked, so nothing
        // is read.
        None => Err(DeviceReadRefusal::Other),
    };
    let (access, all) = match access {
        Ok(found) => found,
        Err(why) => return answer.refuse(why).await,
    };
    let secrets = Arc::new(Secrets::new(all, access.secret_literals()));
    let session = transport
        .open_raw_snmp(access.target, &access.credential, PAGE_TIMEOUT)
        .await;
    let mut session = match session {
        Ok(s) => s,
        Err(e) => {
            tracing::info!(error = %e, "a device could not be read for a support request");
            return answer.refuse(refusal_of(&e)).await;
        }
    };
    let masker = Masker::new(access.target);
    read(&mut *session, req.wide, &secrets, masker, &LIMITS, answer).await;
}

fn refusal_of(e: &TransportError) -> DeviceReadRefusal {
    match e {
        TransportError::Silent(_) | TransportError::HandshakeTimeout(_) => {
            DeviceReadRefusal::NoAnswer
        }
        TransportError::HandshakeRefused { .. } | TransportError::Refused(_) => {
            DeviceReadRefusal::Rejected
        }
        TransportError::Io(_) | TransportError::Unimplemented(_) => DeviceReadRefusal::Other,
    }
}

/// Read the device through, range by range.
async fn read(
    session: &mut dyn RawSnmpSession,
    wide: bool,
    secrets: &Arc<Secrets>,
    mut masker: Masker,
    limits: &Limits,
    mut answer: Answer<'_>,
) {
    let mut walk = Walk {
        session,
        limits,
        until: Instant::now() + limits.time,
        over: ranges::never(),
        silences: 0,
        complaints: 0,
        tables: 0,
        stopped: None,
        last_error: None,
    };
    let system = walk.range(ranges::SYSTEM, &mut answer).await;
    if system.is_empty() && walk.stopped == Some(DeviceReadStop::Silent) {
        return answer
            .refuse(match walk.last_error {
                Some(RawReadError::Complained(_)) => DeviceReadRefusal::Rejected,
                Some(RawReadError::Silent) | None => DeviceReadRefusal::NoAnswer,
            })
            .await;
    }
    let maker = system.iter().find_map(|r| match &r.value {
        RawValue::ObjectId(oid) if r.oid.starts_with(&[1, 3, 6, 1, 2, 1, 1, 2]) => {
            ranges::maker_of(oid)
        }
        _ => None,
    });
    let entity = walk.range(ranges::ENTITY, &mut answer).await;
    // Both before the first row is sent: the serial numbers and the name are in them.
    match clean(masker, vec![system, entity], secrets).await {
        Some(cleaned) => masker = answer.add(cleaned).await,
        None => return answer.refuse(DeviceReadRefusal::Other).await,
    }
    for range in ranges::after_the_first_two(maker, wide) {
        if walk.over_limit(&answer) {
            break;
        }
        let rows = walk.range(&range, &mut answer).await;
        match clean(masker, vec![rows], secrets).await {
            Some(cleaned) => masker = answer.add(cleaned).await,
            None => return answer.refuse(DeviceReadRefusal::Other).await,
        }
    }
    let stopped = walk.stopped;
    answer.end(stopped).await;
}

/// Rows as they may leave this poller.
struct Cleaned {
    masker: Masker,
    lines: Vec<String>,
    /// Rows that hold a secret, and so are not among the lines.
    left_out: u32,
}

/// Take out of `ranges` what must stay here, after learning from all of them. On a thread that may
/// block: fifty thousand rows take a while, and the polls run on the others. `None` when it failed,
/// and then nothing of them may be sent.
async fn clean(
    mut masker: Masker,
    ranges: Vec<Vec<RawRow>>,
    secrets: &Arc<Secrets>,
) -> Option<Cleaned> {
    let secrets = secrets.clone();
    let done = tokio::task::spawn_blocking(move || {
        for rows in &ranges {
            masker.learn(rows);
        }
        let mut left_out = 0;
        let mut lines = Vec::new();
        for row in ranges.into_iter().flatten() {
            if secrets.in_row(&row) {
                left_out += 1;
            } else {
                lines.push(line_of(&masker.apply(row)));
            }
        }
        Cleaned {
            masker,
            lines,
            left_out,
        }
    });
    done.await
        .inspect_err(|e| tracing::error!(error = %e, "a device's answers could not be cleaned"))
        .ok()
}

/// The reading side: where it is allowed to go, and when it stops.
struct Walk<'a> {
    session: &'a mut dyn RawSnmpSession,
    limits: &'a Limits,
    until: Instant,
    /// Ranges stepped over: the ones never read, and the ones read already.
    over: Vec<Vec<u32>>,
    silences: u32,
    complaints: u32,
    /// Tables that were not read to their end.
    tables: u32,
    stopped: Option<DeviceReadStop>,
    last_error: Option<RawReadError>,
}

impl Walk<'_> {
    fn full(&self, answer: &Answer<'_>) -> bool {
        answer.rows_read >= self.limits.rows || answer.bytes >= self.limits.bytes
    }

    /// Whether a limit is reached, which is final.
    fn over_limit(&mut self, answer: &Answer<'_>) -> bool {
        if self.full(answer) {
            self.stopped = Some(DeviceReadStop::Rows);
            return true;
        }
        if Instant::now() >= self.until {
            self.stopped = Some(DeviceReadStop::Time);
            return true;
        }
        self.silences >= MAX_SILENCES || self.complaints >= MAX_COMPLAINTS
    }

    /// Every row under `range`, as far as the device gives them.
    async fn range(&mut self, range: &[u32], answer: &mut Answer<'_>) -> Vec<RawRow> {
        let mut rows = Vec::new();
        let mut after = range.to_vec();
        let mut missed = 0;
        while !self.over_limit(answer) {
            if let Some(over) = self.over.iter().find(|o| after.starts_with(o)) {
                after = ranges::past(over);
            }
            if !after.starts_with(range) {
                break;
            }
            let page = match self.page(&after).await {
                Ok(page) => page,
                Err(e) => {
                    self.last_error = Some(e);
                    self.stopped = Some(DeviceReadStop::Silent);
                    match e {
                        RawReadError::Silent => self.silences += 1,
                        RawReadError::Complained(_) => self.complaints += 1,
                    }
                    if missed == 0 {
                        // The table only: an index can hold a name.
                        let table = after.get(..COLUMN_ARCS).unwrap_or(&after);
                        // One line a read in an ordinary log: a device that is wrong in one
                        // table is wrong in every column of it.
                        if self.tables == 0 {
                            tracing::info!(?table, reason = ?e, "a part of a device could not be read");
                        } else {
                            tracing::debug!(?table, reason = ?e, "another part could not be read");
                        }
                        self.tables += 1;
                    }
                    missed += 1;
                    answer.progress_if_due().await;
                    // Step over what it would not give: its row, then ever larger parts of it.
                    // The first step leaves out two arcs, an index being rarely shorter, and the
                    // second the rest of the index, however long.
                    if after.len() <= range.len() + 1 {
                        break;
                    }
                    let keep = match missed {
                        1 => after.len() - 2,
                        2 if after.len() > COLUMN_ARCS => COLUMN_ARCS,
                        _ => after.len() - 1,
                    }
                    .max(range.len() + 1);
                    after = ranges::past(&after[..keep]);
                    continue;
                }
            };
            missed = 0;
            let end = page.end || page.rows.is_empty();
            let mut inside = true;
            // The page's end is not the range's end when the rest of the page was not looked at.
            let mut stepped_over = false;
            for row in page.rows {
                if !row.oid.starts_with(range) {
                    inside = false;
                    break;
                }
                after.clone_from(&row.oid);
                if self.over.iter().any(|o| row.oid.starts_with(o)) {
                    stepped_over = true;
                    break;
                }
                answer.rows_read += 1;
                answer.bytes += line_of(&row).len();
                rows.push(row);
                if self.full(answer) {
                    self.stopped = Some(DeviceReadStop::Rows);
                    break;
                }
            }
            answer.progress_if_due().await;
            if (end && !stepped_over) || !inside {
                break;
            }
            tokio::time::sleep(self.limits.pause).await;
        }
        self.over.push(range.to_vec());
        rows
    }

    async fn page(&mut self, after: &[u32]) -> Result<yagra_transport::RawPage, RawReadError> {
        let mut error = RawReadError::Silent;
        for rows in PAGE_ROWS {
            match self.session.page_after(after, rows).await {
                Ok(page) => return Ok(page),
                Err(e) => error = e,
            }
        }
        // One unreadable row takes its whole page with it, so the rows before it are asked for
        // one at a time. Not of a silent device: that would be a third timeout.
        if matches!(error, RawReadError::Complained(_)) {
            return self.session.page_after(after, 1).await;
        }
        Err(error)
    }
}

/// The sending side: one request's answer, as it is put together.
struct Answer<'a> {
    bus: &'a dyn DeviceReadBus,
    blank: DeviceReadChunk,
    seq: u32,
    rows_read: u32,
    left_out: u32,
    bytes: usize,
    lines: String,
    told: Instant,
}

impl<'a> Answer<'a> {
    fn new(req: &DeviceReadRequest, poller_id: &str, bus: &'a dyn DeviceReadBus) -> Self {
        Self {
            bus,
            blank: DeviceReadChunk {
                request_id: req.request_id,
                poller_id: poller_id.to_owned(),
                ..DeviceReadChunk::default()
            },
            seq: 0,
            rows_read: 0,
            left_out: 0,
            bytes: 0,
            lines: String::new(),
            told: Instant::now(),
        }
    }

    async fn publish(&mut self, chunk: DeviceReadChunk) {
        self.told = Instant::now();
        if let Err(e) = self.bus.publish_device_read_chunk(chunk).await {
            // Core notices: a gap in the sequence, or a silence.
            tracing::warn!(error = %e, "failed to publish a part of a device read");
        }
    }

    fn chunk(&self) -> DeviceReadChunk {
        DeviceReadChunk {
            seq: self.seq,
            rows_read: self.rows_read,
            ..self.blank.clone()
        }
    }

    async fn progress(&mut self) {
        self.publish(self.chunk()).await;
    }

    async fn progress_if_due(&mut self) {
        if self.told.elapsed() >= PROGRESS_EVERY {
            self.progress().await;
        }
    }

    /// Add rows to the recording. Gives back what the next ones are cleaned with.
    async fn add(&mut self, cleaned: Cleaned) -> Masker {
        self.left_out += cleaned.left_out;
        for line in cleaned.lines {
            if self.lines.len() + line.len() > CHUNK_CHARS {
                self.flush(false, None).await;
            }
            self.lines.push_str(&line);
        }
        cleaned.masker
    }

    async fn flush(&mut self, last: bool, stopped: Option<DeviceReadStop>) {
        let chunk = DeviceReadChunk {
            lines: std::mem::take(&mut self.lines),
            last,
            stopped,
            left_out: if last { self.left_out } else { 0 },
            ..self.chunk()
        };
        self.seq += 1;
        self.publish(chunk).await;
    }

    async fn end(mut self, stopped: Option<DeviceReadStop>) {
        self.flush(true, stopped).await;
        tracing::info!(
            rows = self.rows_read,
            left_out = self.left_out,
            stopped = ?stopped,
            "read a device for a support request"
        );
    }

    async fn refuse(mut self, why: DeviceReadRefusal) {
        let chunk = DeviceReadChunk {
            last: true,
            refused: Some(why),
            ..self.chunk()
        };
        self.publish(chunk).await;
    }
}

/// One row as a simulated agent (snmpsim) reads it: `oid|type|value`, where a type ending in `x`
/// carries its value in hexadecimal.
fn line_of(row: &RawRow) -> String {
    let dotted = |oid: &[u32]| oid.iter().map(u32::to_string).collect::<Vec<_>>().join(".");
    let hex = |v: &[u8]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let (tag, value) = match &row.value {
        RawValue::Integer(v) => ("2", v.to_string()),
        RawValue::Counter32(v) => ("65", v.to_string()),
        RawValue::Unsigned32(v) => ("66", v.to_string()),
        RawValue::TimeTicks(v) => ("67", v.to_string()),
        RawValue::Counter64(v) => ("70", v.to_string()),
        RawValue::IpAddress(v) => ("64", v.to_string()),
        RawValue::ObjectId(v) => ("6", dotted(v)),
        RawValue::Opaque(v) => ("68x", hex(v)),
        RawValue::OctetString(v) => {
            let plain = v.iter().all(|b| (0x20..0x7f).contains(b))
                && v.first() != Some(&b' ')
                && v.last() != Some(&b' ');
            if plain {
                ("4", v.iter().map(|&b| char::from(b)).collect())
            } else {
                ("4x", hex(v))
            }
        }
    };
    format!("{}|{tag}|{value}\n", dotted(&row.oid))
}

/// Subscribe to core's requests and start answering them.
pub(crate) async fn start(
    bus: &Arc<NatsBus>,
    poller_id: &str,
    working_set: &Arc<Mutex<WorkingSet>>,
    transport: &Arc<dyn Transport>,
    shutdown: &CancellationToken,
) -> anyhow::Result<()> {
    let requests = Box::pin(bus.subscribe_device_read_requests(poller_id).await?);
    let answers: Arc<dyn DeviceReadBus> = bus.clone();
    spawn_cancellable(
        shutdown,
        run_request_loop(
            requests,
            poller_id.to_owned(),
            working_set.clone(),
            transport.clone(),
            answers,
        ),
    );
    Ok(())
}

impl SnmpAccess {
    /// This device's own credentials, in plaintext. **Never log the result.**
    fn secret_literals(&self) -> Vec<String> {
        match &self.credential {
            yagra_common::SnmpCredential::V2c(c) => vec![c.clone()],
            yagra_common::SnmpCredential::V3(p) => {
                p.secret_literals().into_iter().map(str::to_owned).collect()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use yagra_bus::InMemoryBus;
    use yagra_common::NodeId;
    use yagra_transport::FakeAgent;

    const QUICK: Limits = Limits {
        pause: Duration::ZERO,
        ..LIMITS
    };

    fn text(s: &str) -> RawValue {
        RawValue::OctetString(s.as_bytes().to_vec())
    }

    fn agent() -> FakeAgent {
        FakeAgent::new([
            ("1.3.6.1.2.1.1.1.0", text("Example OS on edge-7")),
            (
                "1.3.6.1.2.1.1.2.0",
                RawValue::ObjectId(vec![1, 3, 6, 1, 4, 1, 99999, 1]),
            ),
            ("1.3.6.1.2.1.1.5.0", text("edge-7")),
            ("1.3.6.1.2.1.4.22.1.2.1", RawValue::Integer(1)),
            ("1.3.6.1.2.1.25.3.3.1.2.1", RawValue::Integer(37)),
            ("1.3.6.1.2.1.25.4.2.1.2.1", text("a program")),
            ("1.3.6.1.2.1.47.1.1.1.1.11.1", text("SERIAL-0001")),
            ("1.3.6.1.2.1.47.1.2.1.1.4.1", text("a community")),
            ("1.3.6.1.4.1.8888.1.0", RawValue::Integer(5)),
            ("1.3.6.1.4.1.99999.1.1.0", RawValue::Unsigned32(412)),
            ("1.3.6.1.4.1.99999.1.2.0", text("edge-7 / SERIAL-0001")),
            ("1.3.6.1.4.1.99999.1.3.0", text("ro7")),
        ])
    }

    fn request() -> DeviceReadRequest {
        DeviceReadRequest {
            poller_id: "edge-1".to_owned(),
            request_id: Uuid::from_u128(9),
            node_id: NodeId(Uuid::from_u128(1)),
            cancel: false,
            wide: false,
        }
    }

    async fn answered(agent: &mut FakeAgent, wide: bool, limits: &Limits) -> Vec<DeviceReadChunk> {
        let bus = InMemoryBus::new(1024);
        let mut rx = bus.subscribe_device_read_chunks();
        let req = request();
        let secrets = Arc::new(Secrets::new(vec!["ro7".to_owned()], vec!["ro7".to_owned()]));
        let answer = Answer::new(&req, "edge-1", &bus);
        read(agent, wide, &secrets, Masker::default(), limits, answer).await;
        let mut out = Vec::new();
        while let Ok(c) = rx.try_recv() {
            out.push(c);
        }
        out
    }

    fn lines(chunks: &[DeviceReadChunk]) -> Vec<String> {
        chunks
            .iter()
            .flat_map(|c| c.lines.lines().map(str::to_owned))
            .collect()
    }

    /// The whole promise in one read: the device, its parts, the standard tables and its maker's
    /// range; nothing of the network around it, no secret, and no name.
    #[tokio::test]
    async fn a_device_is_read_without_its_neighbours_its_secrets_or_its_name() {
        let got = answered(&mut agent(), false, &QUICK).await;
        assert_eq!(
            lines(&got),
            [
                "1.3.6.1.2.1.1.1.0|4|Example OS on name-1",
                "1.3.6.1.2.1.1.2.0|6|1.3.6.1.4.1.99999.1",
                "1.3.6.1.2.1.1.5.0|4|name-1",
                "1.3.6.1.2.1.47.1.1.1.1.11.1|4|serial-1",
                "1.3.6.1.2.1.25.3.3.1.2.1|2|37",
                "1.3.6.1.4.1.99999.1.1.0|66|412",
                "1.3.6.1.4.1.99999.1.2.0|4|name-1 / serial-1",
            ]
        );
        let last = got.last().unwrap();
        assert!(last.last);
        assert_eq!((last.left_out, last.stopped, last.refused), (1, None, None));
    }

    /// A wide read adds the other makers and the rest of the standard tree, reads nothing twice,
    /// and still steps over what is never read.
    #[tokio::test]
    async fn a_wide_read_goes_further_and_not_everywhere() {
        let got = lines(&answered(&mut agent(), true, &QUICK).await);
        assert!(
            got.contains(&"1.3.6.1.4.1.8888.1.0|2|5".to_owned()),
            "{got:?}"
        );
        assert!(!got.iter().any(|l| l.starts_with("1.3.6.1.2.1.4.")
            || l.starts_with("1.3.6.1.2.1.25.4.")
            || l.starts_with("1.3.6.1.2.1.47.1.2.")));
        let mut once = got.clone();
        once.sort();
        once.dedup();
        assert_eq!(once.len(), got.len(), "{got:?}");
    }

    /// A small device gives the skipped part, what is behind it and its end in one page.
    #[tokio::test]
    async fn rows_behind_a_skipped_part_on_the_last_page_are_read() {
        let mut a = FakeAgent::new([
            ("1.3.6.1.2.1.1.5.0", text("edge-7")),
            ("1.3.6.1.2.1.25.3.3.1.2.1", RawValue::Integer(37)),
            ("1.3.6.1.2.1.25.4.2.1.2.1", text("a program")),
            ("1.3.6.1.2.1.25.7.1.0", RawValue::Integer(8)),
        ]);
        let got = answered(&mut a, false, &QUICK).await;
        assert!(
            lines(&got).contains(&"1.3.6.1.2.1.25.7.1.0|2|8".to_owned()),
            "{got:?}"
        );
        assert_eq!(got.last().unwrap().stopped, None);
    }

    /// Never even asked for: a request for a page inside such a range is what loads the device.
    #[tokio::test]
    async fn a_range_that_is_never_read_is_not_asked_for() {
        let mut agent = agent();
        answered(&mut agent, true, &QUICK).await;
        let asked = agent.asked.lock().unwrap().clone();
        assert!(asked.len() > 5);
        for after in asked {
            assert!(!after.starts_with(&[1, 3, 6, 1, 2, 1, 4]), "{after:?}");
        }
    }

    #[tokio::test]
    async fn the_row_limit_stops_the_read_and_says_so() {
        let mut big = agent();
        for i in 0..200 {
            big.tree
                .insert(vec![1, 3, 6, 1, 4, 1, 99999, 2, i], RawValue::Integer(1));
        }
        let limits = Limits { rows: 60, ..QUICK };
        let got = answered(&mut big, false, &limits).await;
        let last = got.last().unwrap();
        assert_eq!(last.stopped, Some(DeviceReadStop::Rows));
        assert!((60..=80).contains(&last.rows_read), "{}", last.rows_read);
        let limits = Limits {
            bytes: 600,
            ..QUICK
        };
        let got = answered(&mut big, false, &limits).await;
        assert_eq!(got.last().unwrap().stopped, Some(DeviceReadStop::Rows));
        let sent: usize = lines(&got).iter().map(|l| l.len() + 1).sum();
        assert!(sent < 800, "a range is cut while it is read: {sent}");
        let limits = Limits {
            time: Duration::ZERO,
            ..QUICK
        };
        let got = answered(&mut big, false, &limits).await;
        assert_eq!(got.last().unwrap().stopped, Some(DeviceReadStop::Time));
    }

    /// A table that never answers costs itself, not the rest of the maker's range.
    #[tokio::test]
    async fn a_part_that_does_not_answer_is_stepped_over() {
        let mut a = agent();
        a.tree.insert(
            vec![1, 3, 6, 1, 4, 1, 99999, 5, 1, 1, 1, 1],
            RawValue::Integer(1),
        );
        a.tree
            .insert(vec![1, 3, 6, 1, 4, 1, 99999, 7, 0], RawValue::Integer(70));
        a.silent_under = vec![vec![1, 3, 6, 1, 4, 1, 99999, 5]];
        // One row a page, so the walk stands inside the silent table.
        for i in 0..40 {
            a.tree.insert(
                vec![1, 3, 6, 1, 4, 1, 99999, 5, 1, 1, 1, 2 + i],
                RawValue::Integer(1),
            );
        }
        let got = answered(&mut a, false, &QUICK).await;
        assert!(lines(&got).contains(&"1.3.6.1.4.1.99999.7.0|2|70".to_owned()));
        assert_eq!(got.last().unwrap().stopped, Some(DeviceReadStop::Silent));
    }

    /// Measured on a wireless controller, which gives the rows of a table indexed by a name out of
    /// order: the steps over it ran out inside the index, and nothing behind it was read.
    #[tokio::test]
    async fn a_broken_table_behind_a_long_index_does_not_end_the_read() {
        let mut a = agent();
        let table = [1, 3, 6, 1, 4, 1, 99999, 9, 524, 1, 14, 1, 1];
        for column in 1..=3 {
            let mut oid = table.to_vec();
            oid.extend([column, 20]);
            oid.extend([120; 20]);
            a.tree.insert(oid, RawValue::Integer(1));
        }
        for i in 0..30 {
            a.tree.insert(
                vec![1, 3, 6, 1, 4, 1, 99999, 9, 525, 1, i],
                RawValue::Integer(1),
            );
        }
        a.broken_under = vec![vec![1, 3, 6, 1, 4, 1, 99999, 9, 525]];
        a.tree
            .insert(vec![1, 3, 6, 1, 4, 1, 99999, 10, 0], RawValue::Integer(7));
        for wide in [false, true] {
            let got = answered(&mut a, wide, &QUICK).await;
            let read = lines(&got);
            assert_eq!(read.iter().filter(|l| l.contains(".524.")).count(), 3);
            assert!(
                read.contains(&"1.3.6.1.4.1.99999.10.0|2|7".to_owned()),
                "{read:?}"
            );
            assert_eq!(got.last().unwrap().stopped, Some(DeviceReadStop::Silent));
            assert_eq!(wide, read.contains(&"1.3.6.1.4.1.8888.1.0|2|5".to_owned()));
        }
    }

    #[tokio::test]
    async fn a_silent_device_is_a_reason_and_not_an_empty_file() {
        let mut a = agent();
        a.silent_under = vec![vec![1]];
        let got = answered(&mut a, false, &QUICK).await;
        let last = got.last().unwrap();
        assert_eq!(last.refused, Some(DeviceReadRefusal::NoAnswer));
        assert!(last.last && lines(&got).is_empty());
    }

    #[test]
    fn a_row_is_written_the_way_a_simulated_agent_reads_it() {
        let line = |value| {
            line_of(&RawRow {
                oid: vec![1, 3, 6],
                value,
            })
        };
        for (value, want) in [
            (RawValue::Integer(-2), "1.3.6|2|-2\n"),
            (text("a|b"), "1.3.6|4|a|b\n"),
            (text("two\nlines"), "1.3.6|4x|74776f0a6c696e6573\n"),
            (text("padded "), "1.3.6|4x|70616464656420\n"),
            (text(""), "1.3.6|4|\n"),
            (
                RawValue::Counter64(u64::MAX),
                "1.3.6|70|18446744073709551615\n",
            ),
            (
                RawValue::IpAddress([198, 18, 0, 1].into()),
                "1.3.6|64|198.18.0.1\n",
            ),
            (RawValue::ObjectId(vec![1, 3]), "1.3.6|6|1.3\n"),
        ] {
            assert_eq!(line(value), want);
        }
    }

    /// The loop's own rules: another poller's request is ignored, a node it does not hold is
    /// refused at once, and a stop ends a read without an answer.
    #[tokio::test]
    async fn requests_are_answered_refused_or_stopped() {
        let bus = Arc::new(InMemoryBus::new(64));
        let mut rx = bus.subscribe_device_read_chunks();
        let elsewhere = DeviceReadRequest {
            poller_id: "edge-2".to_owned(),
            request_id: Uuid::from_u128(1),
            ..request()
        };
        let stop = DeviceReadRequest {
            cancel: true,
            request_id: Uuid::from_u128(2),
            ..request()
        };
        let requests = futures::StreamExt::chain(
            futures::stream::iter([elsewhere, stop, request()]),
            futures::stream::pending(),
        );
        let served = run_request_loop(
            Box::pin(requests),
            "edge-1".to_owned(),
            Arc::new(Mutex::new(WorkingSet::new())),
            Arc::new(yagra_transport::FakeTransport::reachable(1.0)),
            bus.clone(),
        );
        tokio::select! {
            () = served => panic!("the loop ended"),
            () = async {
                let first = rx.recv().await.unwrap();
                assert_eq!(first.request_id, request().request_id);
                assert!(!first.last, "it says it heard before it does anything");
                let second = rx.recv().await.unwrap();
                assert_eq!(second.refused, Some(DeviceReadRefusal::NotAssigned));
            } => {}
        }
    }
}
