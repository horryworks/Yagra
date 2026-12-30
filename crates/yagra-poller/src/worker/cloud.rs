// SPDX-License-Identifier: AGPL-3.0-only
//! A cloud organization's collect (ADR-299): **one job in, one result per device out**, in the shape
//! and for the reasons of [`super::meraki`].

use super::*;
use yagra_bus::CloudCollectReport;
use yagra_common::cloud::METRIC_CLOUD_DEVICE_UP;

/// Ask the service about the organization's devices.
///
/// The report goes **first**: core releases the collect's flight on it. A device the service says
/// nothing usable about is [`CheckOutcome::Error`], which core reads as unknown and never as down. One
/// whose read failed has no result at all, and keeps the state it had.
pub async fn execute_cloud(
    job: &PollJob,
    transport: &dyn Transport,
    at_unix_ms: i64,
) -> Vec<PollResult> {
    let CheckSpec::CloudCollect(check) = &job.check else {
        return Vec::new();
    };
    let nodes: HashMap<&str, NodeId> = check
        .devices
        .iter()
        .map(|d| (d.key.as_str(), d.node_id))
        .collect();
    let keys: Vec<&str> = check.devices.iter().map(|d| d.key.as_str()).collect();
    let spec = yagra_transport::CloudCollectSpec {
        provider: check.provider,
        host: &check.api_host,
        token: &check.token,
        org_id: &check.org_id,
        keys: &keys,
    };
    let timeout = Duration::from_millis(u64::from(check.timeout_ms));
    let (readings, failure) = match transport.collect_cloud(spec, timeout).await {
        Ok(got) => (got.readings, got.failed),
        Err(why) => (Vec::new(), Some(why)),
    };
    if let Some(why) = failure {
        tracing::warn!(
            job_id = %job.job_id, org = %check.org, error = %why, "cloud collect failed"
        );
    }
    let report = PollResult {
        observational: true,
        cloud_collect: Some(CloudCollectReport {
            org: check.org,
            failure: failure.map(|why| why.token().to_owned()),
        }),
        // `Reachable` is a placeholder the engine never reads for an observational result.
        ..PollResult::new(job.job_id, job.node_id, at_unix_ms, CheckOutcome::Reachable)
    };
    let devices = readings.into_iter().filter_map(|r| {
        let node = *nodes.get(r.key.as_str())?;
        let (outcome, samples) = match r.up {
            Some(up) => (
                if up {
                    CheckOutcome::Reachable
                } else {
                    CheckOutcome::Unreachable
                },
                vec![Sample::gauge(METRIC_CLOUD_DEVICE_UP, f64::from(up))],
            ),
            None => (CheckOutcome::Error, Vec::new()),
        };
        Some(PollResult {
            samples,
            ..PollResult::new(job.job_id, node, at_unix_ms, outcome)
        })
    });
    std::iter::once(report).chain(devices).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use yagra_bus::{CloudCollectCheck, CloudDeviceRef};
    use yagra_common::cloud::CloudProvider;
    use yagra_transport::{CloudCollected, CloudFetchError, CloudReading, FakeTransport};

    fn job() -> PollJob {
        let device = |key: &str, node| CloudDeviceRef {
            key: key.to_owned(),
            node_id: NodeId::from(Uuid::from_u128(node)),
        };
        PollJob::cloud_collect(
            Uuid::from_u128(9),
            CloudCollectCheck {
                org: Uuid::from_u128(0xACE),
                provider: CloudProvider::Mist,
                api_host: "api.mist.com".to_owned(),
                org_id: "an-org".to_owned(),
                token: "a-token".to_owned(),
                devices: vec![device("a", 1), device("b", 2), device("c", 3)],
                timeout_ms: 1_000,
            },
            300,
        )
    }

    async fn run(answer: Result<CloudCollected, CloudFetchError>) -> Vec<PollResult> {
        let transport = FakeTransport::reachable(1.0).with_cloud(answer);
        execute_cloud(&job(), &transport, 5).await
    }

    fn reading(key: &str, up: Option<bool>) -> CloudReading {
        CloudReading {
            key: key.to_owned(),
            up,
        }
    }

    #[tokio::test]
    async fn the_report_is_first_and_each_device_says_what_the_service_said() {
        let got = run(Ok(CloudCollected {
            readings: vec![
                reading("a", Some(true)),
                reading("b", Some(false)),
                reading("c", None),
                reading("not a node here", Some(false)),
            ],
            failed: None,
        }))
        .await;
        assert_eq!(got.len(), 4);
        let report = got[0].cloud_collect.as_ref().expect("the report");
        assert_eq!(
            (report.org, &report.failure),
            (Uuid::from_u128(0xACE), &None)
        );
        assert!(got[0].observational);
        let devices: Vec<_> = got[1..]
            .iter()
            .map(|r| {
                assert!(!r.observational && r.cloud_collect.is_none());
                (
                    r.node_id.as_uuid().as_u128(),
                    r.outcome,
                    r.samples.first().map(|s| s.value),
                )
            })
            .collect();
        assert_eq!(
            devices,
            [
                (1, CheckOutcome::Reachable, Some(1.0)),
                (2, CheckOutcome::Unreachable, Some(0.0)),
                (3, CheckOutcome::Error, None),
            ]
        );
    }

    /// 🚨 A service that does not answer has said nothing about any device.
    #[tokio::test]
    async fn a_refused_collect_is_a_report_and_nothing_else() {
        let got = run(Err(CloudFetchError::Auth(401))).await;
        assert_eq!(got.len(), 1);
        let report = got[0].cloud_collect.as_ref().expect("the report");
        assert_eq!(report.failure.as_deref(), Some("auth"));
    }

    #[tokio::test]
    async fn a_half_answered_collect_keeps_its_readings_and_says_so() {
        let got = run(Ok(CloudCollected {
            readings: vec![reading("a", Some(true))],
            failed: Some(CloudFetchError::RateLimited),
        }))
        .await;
        assert_eq!(got.len(), 2);
        let report = got[0].cloud_collect.as_ref().expect("the report");
        assert_eq!(report.failure.as_deref(), Some("rate_limited"));
    }
}
