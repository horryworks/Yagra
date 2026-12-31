// SPDX-License-Identifier: AGPL-3.0-only
//! A cloud organization's collect (ADR-299): **one job in, one result per device out**, in the shape
//! and for the reasons of [`super::meraki`].

use super::*;
use yagra_bus::{CloudCollectReport, RadioReadings};
use yagra_common::cloud::{
    CloudDeviceKind, METRIC_CLOUD_DEVICE_CPU_PCT, METRIC_CLOUD_DEVICE_MEM_PCT,
    METRIC_CLOUD_DEVICE_UP,
};
use yagra_common::{
    METRIC_WLAN_AP_CLIENT_COUNT, METRIC_WLAN_AP_CPU_PCT, METRIC_WLAN_AP_MEM_PCT,
    METRIC_WLAN_AP_SSID_COUNT,
};
use yagra_transport::{CloudRadio, CloudReading};

/// Ask the service about the organization's devices.
///
/// The report goes **first**: core releases the collect's flight on it. A device the service says
/// nothing usable about is [`CheckOutcome::Error`], which core reads as unknown and never as down. One
/// whose read failed has no result at all, and keeps the state it had.
///
/// `now` is asked once the service has answered: see [`super::meraki::execute_meraki`].
pub async fn execute_cloud(
    job: &PollJob,
    transport: &dyn Transport,
    now: impl Fn() -> i64,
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
        budget: check.budget(),
    };
    let timeout = Duration::from_millis(u64::from(check.timeout_ms));
    let (readings, failure, requests) = match transport.collect_cloud(spec, timeout).await {
        Ok(got) => (got.readings, got.failed, got.requests),
        Err(why) => (Vec::new(), Some(why), 0),
    };
    let at_unix_ms = now();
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
            requests,
        }),
        // `Reachable` is a placeholder the engine never reads for an observational result.
        ..PollResult::new(job.job_id, job.node_id, at_unix_ms, CheckOutcome::Reachable)
    };
    let devices = readings.into_iter().filter_map(|r| {
        let node = *nodes.get(r.key.as_str())?;
        let outcome = match r.up {
            Some(true) => CheckOutcome::Reachable,
            Some(false) => CheckOutcome::Unreachable,
            None => CheckOutcome::Error,
        };
        let radios: Vec<RadioReadings> = r.health.radios.iter().map(radio_readings).collect();
        Some(PollResult {
            samples: device_samples(&r)
                .chain(radios.iter().flat_map(RadioReadings::samples))
                .collect(),
            interfaces: radios.iter().map(RadioReadings::interface).collect(),
            ..PollResult::new(job.job_id, node, at_unix_ms, outcome)
        })
    });
    std::iter::once(report).chain(devices).collect()
}

/// A device's own numbers. An access point's go out under the names every access point's do.
fn device_samples(r: &CloudReading) -> impl Iterator<Item = Sample> {
    let (cpu, mem) = match r.kind {
        Some(CloudDeviceKind::AccessPoint) => (METRIC_WLAN_AP_CPU_PCT, METRIC_WLAN_AP_MEM_PCT),
        Some(CloudDeviceKind::Switch | CloudDeviceKind::Gateway) | None => {
            (METRIC_CLOUD_DEVICE_CPU_PCT, METRIC_CLOUD_DEVICE_MEM_PCT)
        }
    };
    [
        (METRIC_CLOUD_DEVICE_UP, r.up.map(f64::from)),
        (cpu, r.health.cpu_pct),
        (mem, r.health.mem_pct),
        (METRIC_WLAN_AP_CLIENT_COUNT, r.health.clients),
        (METRIC_WLAN_AP_SSID_COUNT, r.health.ssids),
    ]
    .into_iter()
    .filter_map(|(metric, value)| Some(Sample::gauge(metric, value?)))
}

/// `up` stays `None`: no service says whether a radio is on.
fn radio_readings(r: &CloudRadio) -> RadioReadings {
    RadioReadings {
        slot: r.slot,
        band: Some(r.band),
        clients: r.clients,
        channel: r.channel,
        channel_util_pct: r.channel_util_pct,
        non_wifi_util_pct: r.non_wifi_util_pct,
        noise_dbm: r.noise_dbm,
        tx_power_dbm: r.tx_power_dbm,
        ..RadioReadings::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use yagra_bus::{CloudCollectCheck, CloudDeviceRef};
    use yagra_common::cloud::CloudProvider;
    use yagra_common::WlanBand;
    use yagra_transport::{CloudCollected, CloudFetchError, CloudHealth, FakeTransport};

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
                budget_secs: 0,
            },
            300,
        )
    }

    async fn run(answer: Result<CloudCollected, CloudFetchError>) -> Vec<PollResult> {
        let transport = FakeTransport::reachable(1.0).with_cloud(answer);
        execute_cloud(&job(), &transport, || 5).await
    }

    fn reading(key: &str, up: Option<bool>) -> CloudReading {
        CloudReading {
            key: key.to_owned(),
            up,
            ..CloudReading::default()
        }
    }

    #[tokio::test]
    async fn an_access_points_numbers_take_an_access_points_names_and_a_switchs_its_own() {
        let health = CloudHealth {
            cpu_pct: Some(7.0),
            mem_pct: Some(40.0),
            ..CloudHealth::default()
        };
        let got = run(Ok(CloudCollected {
            readings: vec![
                CloudReading {
                    kind: Some(CloudDeviceKind::AccessPoint),
                    health: CloudHealth {
                        clients: Some(3.0),
                        ssids: Some(2.0),
                        radios: vec![CloudRadio {
                            slot: 2,
                            band: WlanBand::Band5G,
                            clients: Some(3.0),
                            channel: Some(44),
                            channel_util_pct: Some(12.0),
                            non_wifi_util_pct: Some(1.0),
                            noise_dbm: Some(-90.0),
                            tx_power_dbm: Some(15.0),
                        }],
                        ..health.clone()
                    },
                    ..reading("a", Some(true))
                },
                CloudReading {
                    kind: Some(CloudDeviceKind::Switch),
                    health,
                    ..reading("b", Some(true))
                },
            ],
            failed: None,
            requests: 12,
        }))
        .await;
        let named = |r: &PollResult| -> Vec<(String, Option<u32>, f64)> {
            r.samples
                .iter()
                .map(|s| (s.metric.clone(), s.ifindex.map(|i| i.0), s.value))
                .collect()
        };
        let own = |m: &str, v| (m.to_owned(), None, v);
        let radio = |m: &str, v| (m.to_owned(), Some(2), v);
        assert_eq!(
            named(&got[1]),
            [
                own("cloud_device_up", 1.0),
                own("wlan_ap_cpu_pct", 7.0),
                own("wlan_ap_mem_pct", 40.0),
                own("wlan_ap_client_count", 3.0),
                own("wlan_ap_ssid_count", 2.0),
                radio("wlan_radio_client_count", 3.0),
                radio("wlan_radio_channel_util_pct", 12.0),
                radio("wlan_radio_non_wifi_util_pct", 1.0),
                radio("wlan_radio_noise_dbm", -90.0),
                radio("wlan_radio_tx_power_dbm", 15.0),
                radio("wlan_radio_channel", 44.0),
            ]
        );
        let rows: Vec<_> = got[1]
            .interfaces
            .iter()
            .map(|i| (i.ifindex.0, i.if_name.as_deref(), i.if_alias.as_deref()))
            .collect();
        assert_eq!(rows, [(2, Some("5 GHz"), Some("channel 44"))]);
        assert_eq!(
            named(&got[2]),
            [
                own("cloud_device_up", 1.0),
                own("cloud_device_cpu_pct", 7.0),
                own("cloud_device_mem_pct", 40.0),
            ]
        );
        assert!(got[2].interfaces.is_empty());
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
            requests: 12,
        }))
        .await;
        assert_eq!(got.len(), 4);
        let report = got[0].cloud_collect.as_ref().expect("the report");
        assert_eq!(
            (report.org, &report.failure),
            (Uuid::from_u128(0xACE), &None)
        );
        assert_eq!(report.requests, 12);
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

    /// Large organizations take up to half an hour to read, and core shows no reading older than
    /// that: a result is stamped when the service has answered, not when it was asked.
    #[tokio::test]
    async fn results_are_stamped_once_the_read_is_over() {
        let transport = FakeTransport::reachable(1.0)
            .with_cloud(Ok(CloudCollected {
                readings: vec![reading("a", Some(true))],
                failed: None,
                requests: 1,
            }))
            .answering_an_organization_after(Duration::from_millis(200));
        let began = std::time::Instant::now();
        let now = || i64::try_from(began.elapsed().as_millis()).unwrap();
        let got = execute_cloud(&job(), &transport, now).await;
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|r| r.at_unix_ms >= 200), "{got:?}");
    }

    #[tokio::test]
    async fn a_half_answered_collect_keeps_its_readings_and_says_so() {
        let got = run(Ok(CloudCollected {
            readings: vec![reading("a", Some(true))],
            failed: Some(CloudFetchError::RateLimited),
            requests: 3,
        }))
        .await;
        assert_eq!(got.len(), 2);
        let report = got[0].cloud_collect.as_ref().expect("the report");
        assert_eq!(report.failure.as_deref(), Some("rate_limited"));
    }
}
