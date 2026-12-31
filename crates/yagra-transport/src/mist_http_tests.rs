// SPDX-License-Identifier: AGPL-3.0-only
//! The Mist reader against a local socket: what it sends, and what it makes of answers the
//! specification does not rule out (ADR-299).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use yagra_common::cloud::{CloudDeviceKind, CloudProvider};

use crate::{CloudApi, CloudFetchError, CloudInventory, WireOrigin};

const ORG: &str = "00000000-0000-0000-0000-0000000000a1";
const TOKEN: &str = "test-token";

type Seen = Arc<Mutex<Vec<String>>>;

/// One answer: status, extra header lines, body.
struct Reply(u16, String, String);

fn ok(v: &Value) -> Reply {
    Reply(200, String::new(), v.to_string())
}

/// A service that answers each request target with `answer`.
async fn serve(answer: impl Fn(&str) -> Reply + Send + Sync + 'static) -> (WireOrigin, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut chunk).await {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let target = head.split(' ').nth(1).unwrap_or_default().to_owned();
            log.lock().unwrap().push(head);
            let Reply(status, extra, body) = answer(&target);
            let _ = sock
                .write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
            let _ = sock.shutdown().await;
        }
    });
    (WireOrigin::parse(&origin).unwrap(), seen)
}

fn api(wire: &WireOrigin) -> CloudApi<'_> {
    CloudApi {
        provider: CloudProvider::Mist,
        host: "api.eu.mist.com",
        token: TOKEN,
        timeout: Duration::from_secs(5),
        wire: Some(wire),
    }
}

fn param(target: &str, name: &str) -> Option<usize> {
    let query = target.split_once('?')?.1;
    query
        .split('&')
        .find_map(|p| p.strip_prefix(&format!("{name}=")))?
        .parse()
        .ok()
}

fn device(n: usize) -> Value {
    json!({
        "id": format!("00000000-0000-0000-0000-02000000{n:04x}"),
        "mac": format!("02000000{n:04x}"),
        "serial": format!("SN{n:05}"),
        "model": "AP43",
        "type": "ap",
        "name": format!("ap-{n}"),
        "site_id": "00000000-0000-0000-0000-0000000000e1",
        "connected": n.is_multiple_of(2),
        "magic": "CLAIM-CODE",
    })
}

fn stat(n: usize) -> Value {
    json!({
        "id": format!("00000000-0000-0000-1000-02000000{n:04x}"),
        "mac": format!("02000000{n:04x}"),
        "ip": format!("192.0.2.{}", n % 250),
        "status": "disconnected",
    })
}

/// An organization of `devices` devices whose service grants at most `cap` rows a page, and says
/// the total only when `counts`.
fn organization(devices: usize, cap: usize, counts: bool) -> impl Fn(&str) -> Reply {
    move |target| {
        let all: Vec<Value> = if target.contains("/sites?") {
            vec![json!({"id": "00000000-0000-0000-0000-0000000000e1", "name": "Site A"})]
        } else if target.contains("/inventory?") {
            (0..devices).map(device).collect()
        } else {
            (0..devices).map(stat).collect()
        };
        let limit = param(target, "limit").unwrap_or(100).min(cap);
        let page = param(target, "page").unwrap_or(1);
        let rows: Vec<&Value> = all.iter().skip((page - 1) * limit).take(limit).collect();
        let extra = if counts {
            format!("X-Page-Total: {}\r\n", all.len())
        } else {
            String::new()
        };
        Reply(200, extra, serde_json::to_string(&rows).unwrap())
    }
}

async fn inventory(
    answer: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> Result<CloudInventory, CloudFetchError> {
    let (wire, _) = serve(answer).await;
    api(&wire).inventory(ORG).await
}

/// Whether or not the service counts for the reader, and whatever page size it grants, every device
/// is read once.
#[tokio::test]
async fn every_page_is_read_with_and_without_the_count() {
    for (cap, counts) in [(1000, true), (1000, false), (100, true), (100, false)] {
        let got = inventory(organization(250, cap, counts)).await.unwrap();
        assert_eq!(got.devices.len(), 250, "cap {cap}, counts {counts}");
        assert_eq!(got.sites.len(), 1);
    }
    let empty = inventory(|_| ok(&json!([]))).await.unwrap();
    let nothing = CloudInventory {
        requests: empty.requests,
        ..CloudInventory::default()
    };
    assert_eq!(empty, nothing);
    assert_eq!(empty.requests, 3, "one a listing");
}

#[tokio::test]
async fn a_device_is_read_from_both_listings_and_its_claim_code_from_neither() {
    let got = inventory(organization(2, 1000, true)).await.unwrap();
    let d = &got.devices[1];
    assert_eq!(d.id, "00000000-0000-0000-0000-020000000001");
    assert_eq!(d.mac.as_deref(), Some("02:00:00:00:00:01"));
    assert_eq!(d.kind, Some(CloudDeviceKind::AccessPoint));
    // Joined by MAC: the two listings spell the id differently.
    assert_eq!(d.address.as_deref(), Some("192.0.2.1"));
    assert!(!d.connected && got.devices[0].connected);
    assert!(!format!("{got:?}").contains("CLAIM-CODE"));
}

/// The token goes only in its header, the statistics are asked for every kind, and nothing but a
/// GET is sent.
#[tokio::test]
async fn what_is_sent() {
    let (wire, seen) = serve(organization(1, 1000, true)).await;
    api(&wire).inventory(ORG).await.unwrap();
    let seen = seen.lock().unwrap();
    let lines: Vec<&str> = seen.iter().map(|h| h.lines().next().unwrap()).collect();
    assert_eq!(
        lines,
        [
            format!("GET /api/v1/orgs/{ORG}/sites?limit=1000&page=1 HTTP/1.1"),
            format!("GET /api/v1/orgs/{ORG}/inventory?limit=1000&page=1 HTTP/1.1"),
            format!("GET /api/v1/orgs/{ORG}/stats/devices?type=all&limit=1000&page=1 HTTP/1.1"),
        ]
    );
    for head in seen.iter() {
        assert!(head
            .to_ascii_lowercase()
            .contains("authorization: token test-token"));
    }
}

/// 🚨 None of these may read as a shorter inventory: a device absent from one is marked missing.
#[tokio::test]
async fn an_answer_that_is_not_a_whole_listing_is_an_error() {
    use CloudFetchError as E;
    type Answer = Box<dyn Fn(&str) -> Reply + Send + Sync>;
    let whole = || organization(150, 100, false);
    let cases: Vec<(&str, Answer, E)> = vec![
        (
            "an object",
            Box::new(|_| ok(&json!({"detail": "x"}))),
            E::Malformed,
        ),
        (
            "not JSON",
            Box::new(|_| Reply(200, String::new(), "<html>".into())),
            E::Malformed,
        ),
        (
            "a row that is not an object",
            Box::new(|_| ok(&json!([1]))),
            E::Malformed,
        ),
        (
            "a row with no id",
            Box::new(|_| ok(&json!([{"name": "x"}]))),
            E::Malformed,
        ),
        (
            "no token",
            Box::new(|_| Reply(401, String::new(), "{}".into())),
            E::Auth(401),
        ),
        (
            "too many",
            Box::new(|_| Reply(429, String::new(), "{}".into())),
            E::RateLimited,
        ),
        (
            "a redirect",
            Box::new(|_| {
                Reply(
                    302,
                    "Location: http://127.0.0.1:1/\r\n".into(),
                    String::new(),
                )
            }),
            E::Status(302),
        ),
        (
            "a failure on the second page",
            Box::new(move |t| match param(t, "page") {
                Some(2) => Reply(500, String::new(), String::new()),
                _ => whole()(t),
            }),
            E::Status(500),
        ),
        (
            "fewer rows than the count",
            Box::new(move |t| {
                let Reply(s, _, body) = whole()(t);
                Reply(s, "X-Page-Total: 400\r\n".into(), body)
            }),
            E::Truncated,
        ),
        (
            "a service that ignores the page number",
            Box::new(|_| ok(&json!([device(1)]))),
            E::Truncated,
        ),
    ];
    for (what, answer, expected) in cases {
        assert_eq!(inventory(answer).await, Err(expected), "{what}");
    }
}

/// A field of the wrong type, `null` or missing costs that field alone.
#[tokio::test]
async fn one_odd_field_does_not_cost_the_device() {
    let got = inventory(|t| {
        let rows = if t.contains("page=2") {
            json!([])
        } else if t.contains("/inventory?") {
            json!([
                {"id": "a", "mac": null, "serial": 42, "model": ["x"], "type": "mxedge",
                 "name": "", "hostname": "gw-01", "connected": "yes"},
                {"id": "b"},
            ])
        } else {
            json!([])
        };
        ok(&rows)
    })
    .await
    .unwrap();
    let d = &got.devices[0];
    assert_eq!(d.name, "gw-01");
    assert_eq!(d.serial.as_deref(), Some("42"));
    assert_eq!((d.kind, d.raw_kind.as_str()), (None, "mxedge"));
    assert_eq!((&d.model, &d.mac, d.connected), (&None, &None, false));
    assert_eq!(got.devices[1].name, "");
}

#[tokio::test]
async fn the_token_goes_to_no_other_host_and_no_id_reaches_a_path_unchecked() {
    let (wire, seen) = serve(|_| ok(&json!([]))).await;
    let other = CloudApi {
        host: "api.mist.com.example.com",
        ..api(&wire)
    };
    assert_eq!(other.organizations().await, Err(CloudFetchError::Config));
    let unsendable = CloudApi {
        token: "a\nb",
        ..api(&wire)
    };
    assert_eq!(unsendable.usage().await, Err(CloudFetchError::Config));
    for id in ["../self", "", "1"] {
        assert_eq!(api(&wire).inventory(id).await, Err(CloudFetchError::Config));
        assert_eq!(
            api(&wire).organization(id).await,
            Err(CloudFetchError::Config)
        );
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_account_reads() {
    let (wire, _) = serve(|t| match t {
        "/api/v1/self" => ok(&json!({"name": "a token with no privileges listed"})),
        "/api/v1/self/usage" => ok(&json!({"requests": "7", "request_limit": 5000})),
        _ => ok(&json!({"name": "Example"})),
    })
    .await;
    let api = api(&wire);
    assert_eq!(api.organizations().await, Ok(vec![]));
    let usage = api.usage().await.unwrap();
    assert_eq!((usage.requests, usage.limit), (7, 5000));
    assert_eq!(api.organization(ORG).await.unwrap().name, "Example");
}

/// Longer than any test's service takes to answer.
const BUDGET: Duration = Duration::from_secs(60);

/// The canonical MAC of [`device`] `n`.
fn key(n: usize) -> String {
    format!("02:00:00:00:{:02x}:{:02x}", n >> 8, n & 0xff)
}

#[tokio::test]
async fn a_collect_takes_the_state_from_the_statistics_alone_when_they_name_every_device() {
    let (wire, seen) = serve(|t| {
        if param(t, "page") != Some(1) {
            return ok(&json!([]));
        }
        ok(&json!([
            {"mac": "020000000001", "status": "connected", "type": "ap", "cpu_util": 9},
            {"mac": "020000000002", "status": "disconnected", "type": "ap", "cpu_util": 9,
                "num_clients": 4, "radio_stat": {"band_5": {"channel": 36}}},
            {"mac": "020000000003", "status": "upgrading", "type": "ap", "cpu_util": 9},
            {"mac": "020000000004"},
            {"mac": "020000000009", "status": "connected"},
        ]))
    })
    .await;
    let keys: Vec<String> = (1..=4).map(key).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let got = api(&wire).collect(ORG, &keys, BUDGET).await.unwrap();
    let up: Vec<_> = got.readings.iter().map(|r| r.up).collect();
    // A word nobody has seen is not "down", and neither is none.
    assert_eq!(up, [Some(true), Some(false), None, None]);
    assert_eq!(got.failed, None);
    // What the service still answers about a device that is not connected is its last word.
    assert_eq!(got.readings[0].health.cpu_pct, Some(9.0));
    for r in &got.readings[1..] {
        assert_eq!(r.health, crate::CloudHealth::default());
    }
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|h| h.contains("/stats/devices?type=all")));
}

/// Asks about four devices: the statistics name the first, and the inventory lists six and answers
/// with the status `inventory`.
async fn collect_absent(inventory: u16) -> crate::CloudCollected {
    let (wire, _) = serve(move |t| {
        if t.contains("/inventory?") {
            let rows: Vec<Value> = if param(t, "page") == Some(1) {
                (0..6).map(device).collect()
            } else {
                vec![]
            };
            Reply(inventory, String::new(), json!(rows).to_string())
        } else if param(t, "page") == Some(1) {
            ok(&json!([{"mac": "020000000001", "status": "connected"}]))
        } else {
            ok(&json!([]))
        }
    })
    .await;
    let keys: Vec<String> = [1, 2, 3, 7].map(key).to_vec();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    api(&wire).collect(ORG, &keys, BUDGET).await.unwrap()
}

#[tokio::test]
async fn a_device_the_statistics_leave_out_is_looked_up_in_the_inventory() {
    let got = collect_absent(200).await;
    let up: Vec<_> = got.readings.iter().map(|r| (r.key.clone(), r.up)).collect();
    // The last is in neither: nothing says it is down.
    assert_eq!(
        up,
        [
            (key(1), Some(true)),
            (key(2), Some(true)),
            (key(3), Some(false)),
            (key(7), None)
        ]
    );
    // And when that read fails, what the first one said is kept and the rest say nothing.
    let got = collect_absent(500).await;
    assert_eq!(got.readings.len(), 1);
    assert_eq!(got.failed, Some(CloudFetchError::Status(500)));
    // Two pages of statistics and the refused one: a refusal is counted against the token too.
    assert_eq!(got.requests, 3);
}

/// The service may grant a row a page, and there is no number of pages at which a listing ends.
#[tokio::test]
async fn a_listing_is_read_to_its_end_however_many_pages_it_takes() {
    let pages = 700;
    let (wire, _) = serve(move |t| match param(t, "page") {
        Some(n) if n <= pages => ok(&json!([
            {"mac": format!("02000000{n:04x}"), "status": "connected"}
        ])),
        _ => ok(&json!([])),
    })
    .await;
    let last = "02:00:00:00:02:bc";
    let got = api(&wire).collect(ORG, &[last], BUDGET).await.unwrap();
    assert_eq!(got.readings[0].up, Some(true));
    assert_eq!(u64::from(got.requests), u64::try_from(pages).unwrap() + 1);
}

/// A page that fails takes nothing back from the ones before it, and the requests are spent either
/// way. The device nobody read about is not looked up as one the statistics leave out.
#[tokio::test]
async fn a_collect_that_stops_part_way_keeps_what_it_read_and_counts_its_requests() {
    let (wire, seen) = serve(|t| match param(t, "page") {
        Some(n) if n <= 2 => ok(&json!([
            {"mac": format!("02000000{n:04x}"), "status": "connected"}
        ])),
        _ => Reply(500, String::new(), "{}".into()),
    })
    .await;
    let keys: Vec<String> = [1, 2, 3].map(key).to_vec();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let got = api(&wire).collect(ORG, &keys, BUDGET).await.unwrap();
    let read: Vec<_> = got
        .readings
        .iter()
        .map(|r| (r.key.as_str(), r.up))
        .collect();
    assert_eq!(read, [(keys[0], Some(true)), (keys[1], Some(true))]);
    assert_eq!(got.failed, Some(CloudFetchError::Status(500)));
    assert_eq!(got.requests, 3);
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|h| !h.contains("/inventory")), "{seen:?}");
}

/// The same for a listing that outlasts its time.
#[tokio::test]
async fn a_collect_that_runs_out_of_time_keeps_what_it_read_and_counts_its_requests() {
    let (wire, _) = serve(|t| {
        let n = param(t, "page").unwrap_or(0);
        ok(&json!([{"mac": format!("020000{n:06x}"), "status": "connected"}]))
    })
    .await;
    let keys = [key(1), "02:00:00:ff:ff:ff".to_owned()];
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let budget = Duration::from_millis(500);
    let got = api(&wire).collect(ORG, &keys, budget).await.unwrap();
    let read: Vec<_> = got
        .readings
        .iter()
        .map(|r| (r.key.as_str(), r.up))
        .collect();
    assert_eq!(read, [(keys[0], Some(true))]);
    assert_eq!(got.failed, Some(CloudFetchError::Truncated));
    assert!(got.requests > 1, "{}", got.requests);
}

#[tokio::test]
async fn a_collect_that_is_refused_reads_nothing() {
    for status in [401, 403, 429, 500] {
        let (wire, _) = serve(move |_| Reply(status, String::new(), "{}".into())).await;
        let got = api(&wire).collect(ORG, &[key(1).as_str()], BUDGET).await;
        let got = got.unwrap();
        assert!(got.failed.is_some() && got.readings.is_empty(), "{got:?}");
        assert_eq!(got.requests, 1, "a refusal is counted against the token");
    }
}

/// 🚨 A problem report leaves the building: nothing in it may say whose organization this is.
#[tokio::test]
async fn the_shape_of_the_answers_holds_no_name_address_or_id() {
    let secret = |target: &str| {
        if target.contains("/self/usage") {
            json!({"requests": 12, "request_limit": 5000})
        } else if target.contains("/self") {
            json!({"email": "user@example.com", "first_name": "PRIVATE", "privileges": [
                {"scope": "org", "role": "read", "org_id": ORG, "name": "PRIVATE org"}]})
        } else if target.contains("/sites?") {
            json!([{"id": ORG, "name": "PRIVATE site", "address": "PRIVATE road",
                    "latlng": {"lat": 1.5, "lng": 2.5}}])
        } else if target.contains("/inventory?") {
            json!([device(1), device(2)])
        } else {
            json!([
                {"type": "ap", "mac": "020000000001", "name": "PRIVATE ap", "ip": "192.0.2.77",
                 "serial": "SN00001", "model": "AP43", "version": "0.14.29313",
                 "status": "connected", "cpu_util": 5, "last_seen": 1.0e9,
                 "radio_stat": {"band_5": {"channel": 36, "mac": "020000000002"}},
                 "port_stat": {"eth0": {"up": true}},
                 "PRIVATE": 1},
                {"type": "switch", "status": "upgrading", "cpu_stat": {"idle": "80"},
                 "if_stat": {"ge-0/0/1.0": {"ips": ["192.0.2.78/24"]}, "PRIVATE-if": {}}},
            ])
        }
    };
    let (wire, seen) = serve(move |t| {
        Reply(
            200,
            "X-Page-Total: 2\r\nX-Page-Limit: 1000\r\n".to_owned(),
            secret(t).to_string(),
        )
    })
    .await;
    let shapes = api(&wire).shapes(ORG).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 5);
    let reads: Vec<_> = shapes.iter().map(|s| (s.read, s.outcome)).collect();
    assert_eq!(
        reads,
        [
            ("self", "ok"),
            ("self/usage", "ok"),
            ("sites", "ok"),
            ("inventory", "ok"),
            ("stats/devices", "ok")
        ]
    );
    let stats = &shapes[4];
    assert_eq!(
        (stats.header_total, stats.header_limit),
        (Some(2), Some(1000))
    );
    let ap = &stats.rows["ap"].fields;
    assert_eq!(ap["cpu_util"].max, Some(5.0));
    assert_eq!(ap["model"].words["AP43"], 1);
    assert_eq!(ap["radio_stat.band_5.channel"].min, Some(36.0));
    assert!(ap["last_seen"].age_secs.unwrap()[0] > 500_000_000);
    let switch = &stats.rows["switch"].fields;
    assert_eq!(switch["status"].words["upgrading"], 1);
    assert_eq!(switch["cpu_stat.idle"].types["text"], 1);
    assert_eq!(switch["if_stat.*.ips[]"].types["text"], 1);

    let text = serde_json::to_string(&shapes).unwrap();
    for no in [
        "PRIVATE",
        "example.com",
        "192.0.2",
        "02000000",
        "SN0000",
        "CLAIM",
        "00000000-",
        "ge-0",
        "eth0",
        "ap-1",
        TOKEN,
    ] {
        assert!(!text.contains(no), "{no} is in the shape: {text}");
    }
}

#[tokio::test]
async fn a_read_that_fails_is_in_the_shape_and_a_spent_allowance_ends_it() {
    let (wire, seen) = serve(|t| {
        if t.contains("/sites?") {
            Reply(403, String::new(), "{}".to_owned())
        } else if t.contains("/inventory?") {
            Reply(429, String::new(), "{}".to_owned())
        } else if t.contains("/usage") {
            Reply(200, String::new(), "not json".to_owned())
        } else {
            ok(&json!({}))
        }
    })
    .await;
    let shapes = api(&wire).shapes(ORG).await.unwrap();
    let got: Vec<_> = shapes
        .iter()
        .map(|s| (s.read, s.outcome, s.http_status))
        .collect();
    assert_eq!(
        got,
        [
            ("self", "ok", None),
            ("self/usage", "malformed", None),
            ("sites", "auth", Some(403)),
            ("inventory", "rate_limited", Some(429)),
        ]
    );
    assert_eq!(seen.lock().unwrap().len(), 4);
}
