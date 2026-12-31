// SPDX-License-Identifier: AGPL-3.0-only
//! Collects core sends to this poller in parts, because their list of devices does not fit one bus
//! message (ADR-299 Inc.1, ADR-164 Inc.21). Put together, they join the ordinary jobs.
//!
//! How a list is cut and joined is `yagra-bus`'s; this is the subscription and the clock.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt};
use tokio::sync::mpsc;
use yagra_bus::{CollectAssembler, CollectPart, NatsBus, PollJob};
use yagra_telemetry::{spawn_cancellable, CancellationToken};

/// How often lists that never became whole are looked for.
const EXPIRE_EVERY: Duration = Duration::from_secs(5);

/// Subscribe to this poller's parts. The collects they make up come out of the channel.
pub(crate) async fn start(
    bus: &Arc<NatsBus>,
    poller_id: &str,
    shutdown: &CancellationToken,
) -> anyhow::Result<mpsc::Receiver<PollJob>> {
    let parts = Box::pin(bus.subscribe_collect_parts(poller_id).await?);
    let (tx, rx) = mpsc::channel(4);
    spawn_cancellable(shutdown, join_parts(parts, poller_id.to_owned(), tx));
    Ok(rx)
}

/// Put parts together until the stream ends. Never logs a part: it carries the service's token.
async fn join_parts<S>(mut parts: S, poller_id: String, jobs: mpsc::Sender<PollJob>)
where
    S: Stream<Item = CollectPart> + Unpin,
{
    let mut assembler = CollectAssembler::default();
    let mut tick = tokio::time::interval(EXPIRE_EVERY);
    loop {
        tokio::select! {
            part = parts.next() => {
                let Some(part) = part else { return };
                if part.poller_id != poller_id {
                    continue;
                }
                let Some(job) = assembler.accept(part, Instant::now()) else {
                    continue;
                };
                if jobs.send(job).await.is_err() {
                    return;
                }
            }
            _ = tick.tick() => {
                for job_id in assembler.expire(Instant::now()) {
                    tracing::warn!(
                        %job_id,
                        "a collect sent in parts did not arrive whole; nothing was read"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use yagra_bus::{send_collect, CloudCollectCheck, CloudDeviceRef, CollectSent, InMemoryBus};
    use yagra_common::cloud::CloudProvider;
    use yagra_common::NodeId;

    #[tokio::test]
    async fn a_collect_sent_in_parts_reaches_the_worker_loop_as_the_job_it_was() {
        let bus = InMemoryBus::new(64);
        let mut sent = bus.subscribe_collect_parts();
        let check = CloudCollectCheck {
            org: Uuid::from_u128(1),
            provider: CloudProvider::Mist,
            api_host: "api.mist.com".to_owned(),
            org_id: "an-org".to_owned(),
            token: "a-token".to_owned(),
            devices: (0..30_000u128)
                .map(|n| CloudDeviceRef {
                    key: format!("{n:012x}"),
                    node_id: NodeId::from(Uuid::from_u128(n)),
                })
                .collect(),
            timeout_ms: 1_000,
            budget_secs: 600,
        };
        let job = PollJob::cloud_collect(Uuid::from_u128(7), check, 300);
        let went = send_collect(&bus, "default", job.clone(), || Some("edge-1".to_owned())).await;
        assert!(matches!(went, Ok(CollectSent::Parts(n)) if n > 1));

        let mut parts = Vec::new();
        while let Ok(part) = sent.try_recv() {
            let mut elsewhere = part.clone();
            elsewhere.poller_id = "edge-2".to_owned();
            parts.extend([elsewhere, part]);
        }
        let (tx, mut rx) = mpsc::channel(4);
        join_parts(futures::stream::iter(parts), "edge-1".to_owned(), tx).await;
        assert!(rx.recv().await == Some(job), "not the job that was sent");
        assert!(rx.recv().await.is_none(), "one collect came out twice");
    }
}
