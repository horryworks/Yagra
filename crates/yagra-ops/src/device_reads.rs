// SPDX-License-Identifier: AGPL-3.0-only
//! Having a poller read one device through, for a device support request (ADR-297 stage 4).
//!
//! The same shape as [`crate::poller_logs`]: one subscriber for the life of the process, and a
//! short-lived collection that registers an inbox for its request id. What differs is the length.
//! A read takes minutes, so the poller reports how far it is, and it is the silence between two
//! messages that is bounded here rather than the whole.
//!
//! **What arrives is already safe to carry.** The poller leaves out rows holding a credential it
//! polls with and replaces names, addresses and serial numbers. Core looks again, for the
//! credentials only it knows ([`crate::device_request::Recording::without`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use uuid::Uuid;
use yagra_bus::{
    DeviceReadBus, DeviceReadChunk, DeviceReadRefusal, DeviceReadRequest, DeviceReadStop,
};
use yagra_common::NodeId;

/// How long a poller may take to say it has started. It says so before it asks the device
/// anything, so this is a round trip on the bus.
const FIRST_ANSWER: Duration = Duration::from_secs(15);
/// How long it may then be silent. It reports every few seconds, and a table a device never
/// answers costs it two time-outs in between.
const NEXT_ANSWER: Duration = Duration::from_secs(60);
/// The most a poller may send. Its own limit is 12 MiB before replacements, which can lengthen a
/// line; this one is for a poller that does not keep to it.
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// What a device answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceRead {
    /// Lines of the recording, in the order they were read.
    pub lines: String,
    /// Why it ended early. `None` when the device was read through.
    pub stopped: Option<DeviceReadStop>,
    /// Rows left out for holding a secret.
    pub left_out: u32,
}

/// Why there is no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRead {
    /// The poller said why.
    Refused(DeviceReadRefusal),
    /// The poller said nothing, stopped saying anything, or part of its answer was lost.
    Silent,
}

/// Asks pollers to read a device and puts the answers together.
pub struct DeviceReadCollector {
    bus: Arc<dyn DeviceReadBus>,
    /// request id -> the inbox of the read waiting on it.
    inflight: Mutex<HashMap<Uuid, mpsc::UnboundedSender<DeviceReadChunk>>>,
}

/// One read being waited for. Dropping it is what stops the poller, so a request that is
/// discarded, replaced or timed out never leaves a device being read for nobody.
struct Asked<'a> {
    collector: &'a DeviceReadCollector,
    request: DeviceReadRequest,
    /// The poller said it has finished, so there is nothing to stop.
    over: bool,
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        if let Ok(mut m) = self.collector.inflight.lock() {
            m.remove(&self.request.request_id);
        }
        if self.over {
            return;
        }
        let (bus, mut stop) = (self.collector.bus.clone(), self.request.clone());
        stop.cancel = true;
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                if let Err(e) = bus.publish_device_read_request(stop).await {
                    tracing::warn!(error = %e, "could not tell a poller to stop reading a device");
                }
            });
        }
    }
}

impl DeviceReadCollector {
    #[must_use]
    pub fn new(bus: Arc<dyn DeviceReadBus>) -> Self {
        Self {
            bus,
            inflight: Mutex::new(HashMap::new()),
        }
    }

    /// Hand each message to the read waiting for it. Runs for the life of the process.
    pub async fn run_reply_loop<S>(self: Arc<Self>, mut stream: S)
    where
        S: futures::Stream<Item = DeviceReadChunk> + Unpin,
    {
        use futures::StreamExt;
        while let Some(chunk) = stream.next().await {
            let inbox = self
                .inflight
                .lock()
                .ok()
                .and_then(|m| m.get(&chunk.request_id).cloned());
            // None is the normal end of a read somebody stopped: its last messages still arrive.
            if let Some(inbox) = inbox {
                let _ = inbox.send(chunk);
            }
        }
    }

    /// Have `poller_id` read `node_id`, telling `progress` how many rows it has read so far.
    pub async fn read(
        &self,
        poller_id: &str,
        node_id: NodeId,
        wide: bool,
        progress: impl Fn(u32),
    ) -> Result<DeviceRead, NoRead> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut asked = Asked {
            collector: self,
            request: DeviceReadRequest {
                poller_id: poller_id.to_owned(),
                request_id: Uuid::new_v4(),
                node_id,
                cancel: false,
                wide,
            },
            over: false,
        };
        if let Ok(mut m) = self.inflight.lock() {
            m.insert(asked.request.request_id, tx);
        }
        if let Err(e) = self
            .bus
            .publish_device_read_request(asked.request.clone())
            .await
        {
            tracing::warn!(poller = %poller_id, error = %e, "could not ask a poller to read a device");
            return Err(NoRead::Silent);
        }

        let mut out = DeviceRead::default();
        let mut next_seq = 0;
        let mut patience = FIRST_ANSWER;
        loop {
            let chunk = match tokio::time::timeout(patience, rx.recv()).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) | Err(_) => {
                    tracing::warn!(poller = %poller_id, "a poller stopped answering a device read");
                    return Err(NoRead::Silent);
                }
            };
            if chunk.poller_id != poller_id {
                continue;
            }
            patience = NEXT_ANSWER;
            if let Some(why) = chunk.refused {
                asked.over = true;
                return Err(NoRead::Refused(why));
            }
            progress(chunk.rows_read);
            if !chunk.last && chunk.lines.is_empty() {
                continue;
            }
            // A hole would read as "the device has no such table".
            if chunk.seq != next_seq {
                tracing::warn!(poller = %poller_id, "part of a device read was lost");
                return Err(NoRead::Silent);
            }
            next_seq += 1;
            if out.lines.len() + chunk.lines.len() > MAX_BYTES {
                tracing::warn!(poller = %poller_id, "a device read is larger than a poller may send");
                return Err(NoRead::Silent);
            }
            out.lines.push_str(&chunk.lines);
            if chunk.last {
                asked.over = true;
                out.stopped = chunk.stopped;
                out.left_out = chunk.left_out;
                return Ok(out);
            }
        }
    }
}

/// Build the collector and start its reply loop for the life of the process.
///
/// **Runs on every core, deliberately not leader-gated**: each routes only its own request ids and
/// drops the rest, so two cores subscribed here are harmless, and a standby that becomes the leader
/// needs no start-up of its own. A failed subscription is not fatal: a request then ends as a
/// poller that did not answer.
pub async fn start(
    bus: Arc<yagra_bus::NatsBus>,
    shutdown: &yagra_telemetry::CancellationToken,
) -> Arc<DeviceReadCollector> {
    let collector = Arc::new(DeviceReadCollector::new(bus.clone()));
    match bus.subscribe_device_read_chunks().await {
        Ok(stream) => {
            yagra_telemetry::spawn_cancellable(
                shutdown,
                collector.clone().run_reply_loop(Box::pin(stream)),
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "device read replies unavailable; device support requests will not work");
        }
    }
    collector
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_bus::InMemoryBus;

    const NODE: NodeId = NodeId(Uuid::from_u128(7));

    fn chunk(req: &DeviceReadRequest, seq: u32, lines: &str, last: bool) -> DeviceReadChunk {
        DeviceReadChunk {
            request_id: req.request_id,
            poller_id: "edge-1".to_owned(),
            seq,
            last,
            rows_read: seq + 1,
            lines: lines.to_owned(),
            ..DeviceReadChunk::default()
        }
    }

    /// Run one read against a poller that answers with `answers`.
    async fn read_with(
        answers: impl Fn(&DeviceReadRequest) -> Vec<DeviceReadChunk>,
    ) -> (Result<DeviceRead, NoRead>, Vec<DeviceReadRequest>) {
        let bus = Arc::new(InMemoryBus::new(64));
        let collector = Arc::new(DeviceReadCollector::new(bus.clone()));
        let mut asked = bus.subscribe_device_read_requests();
        let replies = bus.subscribe_device_read_chunks();
        let replies = Box::pin(futures::stream::unfold(replies, |mut rx| async move {
            rx.recv().await.ok().map(|c| (c, rx))
        }));
        let looped = tokio::spawn(collector.clone().run_reply_loop(replies));
        let poller = async {
            let req = asked.recv().await.unwrap();
            for c in answers(&req) {
                bus.publish_device_read_chunk(c).await.unwrap();
            }
            req
        };
        let (got, first) = tokio::join!(collector.read("edge-1", NODE, false, |_| ()), poller);
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        let mut requests = vec![first];
        while let Ok(r) = asked.try_recv() {
            requests.push(r);
        }
        assert!(collector.inflight.lock().unwrap().is_empty());
        looped.abort();
        (got, requests)
    }

    #[tokio::test]
    async fn an_answer_is_put_together_in_order() {
        let (got, requests) = read_with(|r| {
            let mut last = chunk(r, 1, "b\n", true);
            (last.left_out, last.stopped) = (2, Some(DeviceReadStop::Rows));
            // A progress message repeats the next number and is not a part of the answer.
            vec![chunk(r, 0, "", false), chunk(r, 0, "a\n", false), last]
        })
        .await;
        let got = got.unwrap();
        assert_eq!(got.lines, "a\nb\n");
        assert_eq!((got.left_out, got.stopped), (2, Some(DeviceReadStop::Rows)));
        assert_eq!(requests.len(), 1, "a read that is over is not stopped");
    }

    #[tokio::test]
    async fn a_refusal_is_passed_on() {
        let (got, requests) = read_with(|r| {
            vec![DeviceReadChunk {
                refused: Some(DeviceReadRefusal::NoAnswer),
                ..chunk(r, 0, "", true)
            }]
        })
        .await;
        assert_eq!(got, Err(NoRead::Refused(DeviceReadRefusal::NoAnswer)));
        assert_eq!(requests.len(), 1);
    }

    /// A lost part would read as a table the device does not have, so nothing is kept, and the
    /// poller is told to stop.
    #[tokio::test]
    async fn a_lost_part_ends_the_read() {
        let (got, requests) = read_with(|r| vec![chunk(r, 1, "b\n", false)]).await;
        assert_eq!(got, Err(NoRead::Silent));
        assert!(requests.last().unwrap().cancel);
        assert_eq!(requests[0].request_id, requests[1].request_id);
    }

    #[tokio::test(start_paused = true)]
    async fn a_poller_that_goes_silent_is_not_waited_for_for_ever() {
        let (got, requests) = read_with(|r| vec![chunk(r, 0, "a\n", false)]).await;
        assert_eq!(got, Err(NoRead::Silent));
        assert!(requests.last().unwrap().cancel);
    }
}
