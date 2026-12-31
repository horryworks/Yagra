// SPDX-License-Identifier: AGPL-3.0-only
//! The Juniper Mist API reader (ADR-299) — strictly **read-only**, and written from Mist's published
//! specification: nothing here has been checked against a real organization yet, so every rule below
//! holds whichever way the unknowns turn out.
//!
//! * **GET only**, no redirects, one client. `tests::the_mist_reader_only_ever_sends_a_get`.
//! * **The host is one of [`CloudProvider::regions`]**, checked before the token is put in a header.
//! * **A listing is complete or it is an error.** Mist pages by number. Its count headers are not in
//!   the specification, so they are used when they are there and never relied on: without them a
//!   listing ends at an empty page. A short page is not an end — the service may grant fewer rows
//!   than asked for.
//! * **Only named fields are read.** The rows below name the few this needs. In particular an
//!   inventory row's `magic` is the device's claim code, and is not one of them. The one place that
//!   looks at whole answers is [`Session::shapes`], which keeps types and counts, and the
//!   values of the few fields [`kept`] names.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use yagra_common::cloud::CloudDeviceKind;
use yagra_common::mac::{parse_mac, render_mac};
use yagra_common::{WlanBand, WLAN_RADIO_SLOT_STRIDE};

use crate::cloud::{
    CloudApi, CloudCollected, CloudFetchError, CloudHealth, CloudInventory, CloudListedDevice,
    CloudOrgInfo, CloudRadio, CloudReading, CloudSiteInfo, CloudUsage,
};
use crate::shape::{is_word, Describer, Keep, ReadShape};
use crate::WireOrigin;

/// Rows asked for per page. What the service grants may be fewer.
const PAGE_LIMIT: &str = "1000";
/// The largest answer read. A thousand devices' statistics are around ten MB by the published
/// examples; past this the answer is not one.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// The longest name or model kept, in characters.
const MAX_TEXT_CHARS: usize = 200;

/// One token's session with one host.
pub(crate) struct Session {
    client: reqwest::Client,
    base: reqwest::Url,
    wire: Option<WireOrigin>,
    /// Requests sent so far. Mist counts them against the token's hourly allowance whatever they
    /// come back with.
    requests: AtomicU32,
}

type Query<'a> = &'a [(&'a str, &'a str)];

/// What one request came back with.
struct Answer {
    body: Vec<u8>,
    /// The listing's whole size, when the service says it.
    total: Option<usize>,
    /// The page size it granted, when it says that.
    limit: Option<usize>,
}

impl Session {
    pub(crate) fn new(api: &CloudApi<'_>) -> Result<Self, CloudFetchError> {
        if !api.provider.is_api_host(api.host) {
            return Err(CloudFetchError::Config);
        }
        let base = reqwest::Url::parse(&format!("https://{}", api.host))
            .map_err(|_| CloudFetchError::Config)?;
        let mut token = HeaderValue::from_str(&format!("Token {}", api.token))
            .map_err(|_| CloudFetchError::Config)?;
        token.set_sensitive(true); // keeps it out of any header debug dump
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, token);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let client = reqwest::Client::builder()
            .timeout(api.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .default_headers(headers)
            .user_agent("Yagra (read-only Mist monitor)")
            .build()
            .map_err(|_| CloudFetchError::Config)?;
        Ok(Self {
            client,
            base,
            wire: api.wire.cloned(),
            requests: AtomicU32::new(0),
        })
    }

    /// One GET. `path` is built from constants and ids that parsed as UUIDs.
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Answer, CloudFetchError> {
        let mut url = self.base.clone();
        url.set_path(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let sent = self
            .wire
            .as_ref()
            .map_or_else(|| url.clone(), |w| w.wire(&url));
        self.requests.fetch_add(1, Ordering::Relaxed);
        let mut resp = self.client.get(sent).send().await.map_err(|e| {
            tracing::debug!(error = %e.without_url(), path, "mist request did not complete");
            CloudFetchError::Network
        })?;
        let status = resp.status();
        match status.as_u16() {
            401 | 403 => return Err(CloudFetchError::Auth(status.as_u16())),
            429 => return Err(CloudFetchError::RateLimited),
            _ if !status.is_success() => return Err(CloudFetchError::Status(status.as_u16())),
            _ => {}
        }
        let said = |header: &str| {
            let v = resp.headers().get(header)?.to_str().ok()?;
            v.trim().parse().ok()
        };
        let (total, limit) = (said("x-page-total"), said("x-page-limit"));
        let mut body = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() > MAX_BODY_BYTES => {
                    tracing::warn!(path, "mist answer is larger than any real one; refused");
                    return Err(CloudFetchError::Malformed);
                }
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                Ok(None) => return Ok(Answer { body, total, limit }),
                Err(e) => {
                    tracing::debug!(error = %e.without_url(), path, "mist answer was cut off");
                    return Err(CloudFetchError::Network);
                }
            }
        }
    }

    async fn object<T: DeserializeOwned + Send + 'static>(
        &self,
        path: &str,
    ) -> Result<T, CloudFetchError> {
        parse_apart(self.get(path, &[]).await?.body, path).await
    }

    /// Every row of a paged listing, each `key` once.
    ///
    /// A row an earlier page already had means the listing moved under the read, so another row was
    /// missed: with `exact` that fails the listing. Without it — for a listing nothing is concluded
    /// missing from — only a page holding nothing new does, which is a service that ignores `page`.
    ///
    /// No number of pages ends it: every page either holds something new or is the last, and how
    /// long it may take is the caller's to say (ADR-299 Inc.1).
    async fn list<R: DeserializeOwned + Send + 'static>(
        &self,
        path: &str,
        filter: &[(&str, &str)],
        exact: bool,
        key: impl Fn(&R) -> Option<String>,
    ) -> Result<Vec<R>, CloudFetchError> {
        let mut rows: Vec<R> = Vec::new();
        self.list_into(&mut rows, path, filter, exact, key).await?;
        Ok(rows)
    }

    /// [`Self::list`], into the caller's `rows`: they hold what was read however this ends, a
    /// future dropped at a deadline included.
    async fn list_into<R: DeserializeOwned + Send + 'static>(
        &self,
        rows: &mut Vec<R>,
        path: &str,
        filter: &[(&str, &str)],
        exact: bool,
        key: impl Fn(&R) -> Option<String>,
    ) -> Result<(), CloudFetchError> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut read = 0usize;
        for page in 1u32.. {
            let number = page.to_string();
            let mut query = filter.to_vec();
            query.extend([("limit", PAGE_LIMIT), ("page", number.as_str())]);
            let answer = self.get(path, &query).await?;
            let got: Vec<R> = parse_apart(answer.body, path).await?;
            let ended = got.is_empty();
            read += got.len();
            let mut here: HashSet<String> = HashSet::new();
            let mut again = false;
            for row in got {
                let Some(k) = key(&row) else {
                    tracing::warn!(path, "mist listed something with no id");
                    return Err(CloudFetchError::Malformed);
                };
                if seen.contains(&k) {
                    again = true;
                } else if here.insert(k) {
                    rows.push(row);
                }
            }
            if again && (exact || here.is_empty()) {
                tracing::warn!(path, page, "mist listed an earlier page's item again");
                return Err(CloudFetchError::Truncated);
            }
            seen.extend(here);
            match answer.total {
                Some(total) if read == total => return Ok(()),
                Some(total) if ended || read > total => {
                    tracing::warn!(path, total, read, "mist listing does not add up");
                    return Err(CloudFetchError::Truncated);
                }
                None if ended => return Ok(()),
                _ => {}
            }
        }
        Err(CloudFetchError::Truncated)
    }

    pub(crate) async fn organizations(&self) -> Result<Vec<CloudOrgInfo>, CloudFetchError> {
        let me: SelfAnswer = self.object("/api/v1/self").await?;
        Ok(me.organizations())
    }

    pub(crate) async fn organization(&self, org_id: &str) -> Result<CloudOrgInfo, CloudFetchError> {
        let id = checked_id(org_id)?;
        let org: OrgAnswer = self.object(&format!("/api/v1/orgs/{id}")).await?;
        Ok(CloudOrgInfo {
            name: text(&org.name).unwrap_or_else(|| id.clone()),
            id,
        })
    }

    pub(crate) async fn usage(&self) -> Result<CloudUsage, CloudFetchError> {
        let usage: UsageAnswer = self.object("/api/v1/self/usage").await?;
        match (count(&usage.requests), count(&usage.request_limit)) {
            (Some(requests), Some(limit)) => Ok(CloudUsage { requests, limit }),
            _ => Err(CloudFetchError::Malformed),
        }
    }

    pub(crate) async fn inventory(&self, org_id: &str) -> Result<CloudInventory, CloudFetchError> {
        let org = checked_id(org_id)?;
        let sites: Vec<SiteRow> = self
            .list(
                &format!("/api/v1/orgs/{org}/sites"),
                &[],
                true,
                |s: &SiteRow| text(&s.id),
            )
            .await?;
        let devices: Vec<InventoryRow> = self
            .list(
                &format!("/api/v1/orgs/{org}/inventory"),
                &[],
                true,
                InventoryRow::key,
            )
            .await?;
        // The inventory names no address.
        let mut stats = Vec::new();
        self.stats_into(&mut stats, &org).await?;
        Ok(CloudInventory {
            requests: self.requests.load(Ordering::Relaxed),
            ..assemble(sites, devices, stats)
        })
    }

    /// Every device's statistics. Without `type` Mist answers access points alone.
    async fn stats_into(&self, rows: &mut Vec<StatsRow>, org: &str) -> Result<(), CloudFetchError> {
        self.list_into(
            rows,
            &format!("/api/v1/orgs/{org}/stats/devices"),
            &[("type", "all")],
            false,
            StatsRow::key,
        )
        .await
    }

    /// One page of each thing read here, as its shape. One read failing leaves the others, unless it
    /// says the next would fail too.
    pub(crate) async fn shapes(&self, org_id: &str) -> Result<Vec<ReadShape>, CloudFetchError> {
        let org = checked_id(org_id)?;
        let page = [("limit", PAGE_LIMIT), ("page", "1")];
        let stats = [page[0], page[1], ("type", "all")];
        let reads: [(&'static str, String, Query<'_>); 5] = [
            ("self", "/api/v1/self".to_owned(), &[]),
            ("self/usage", "/api/v1/self/usage".to_owned(), &[]),
            ("sites", format!("/api/v1/orgs/{org}/sites"), &page),
            ("inventory", format!("/api/v1/orgs/{org}/inventory"), &page),
            (
                "stats/devices",
                format!("/api/v1/orgs/{org}/stats/devices"),
                &stats,
            ),
        ];
        let began = Instant::now();
        let mut out = Vec::new();
        for (read, path, query) in reads {
            if began.elapsed() > SHAPES_BUDGET {
                break;
            }
            let asked = Instant::now();
            let answer = self.get(&path, query).await;
            let mut shape = ReadShape {
                read,
                outcome: "ok",
                millis: u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX),
                ..ReadShape::default()
            };
            let failed = match answer {
                Ok(answer) => {
                    shape.bytes = answer.body.len();
                    shape.header_total = answer.total;
                    shape.header_limit = answer.limit;
                    let now = yagra_common::clock::now_unix_s();
                    // A page of statistics is megabytes, and every field of it is looked at.
                    let (described, done) = tokio::task::spawn_blocking(move || {
                        let done = describe(&answer.body, &mut shape, now);
                        (shape, done)
                    })
                    .await
                    .map_err(|_| CloudFetchError::Malformed)?;
                    shape = described;
                    done.err()
                }
                Err(why) => Some(why),
            };
            if let Some(why) = failed {
                shape.outcome = why.token();
                shape.http_status = why.http_status();
            }
            out.push(shape);
            if matches!(
                failed,
                Some(CloudFetchError::Network | CloudFetchError::RateLimited)
            ) {
                break;
            }
        }
        Ok(out)
    }

    /// What the asked-for devices are doing.
    ///
    /// The specification does not say whether a device that has been gone for long stays in the
    /// statistics, so one they leave out is looked up in the inventory, which is read only then, and
    /// only when the statistics were read to their end: a device on a page nobody read is not left
    /// out of them.
    ///
    /// A read that fails or outlasts `budget` keeps what came before it and says how many requests
    /// it took: they are spent, and core works the interval out from them (ADR-299 Inc.1).
    pub(crate) async fn collect(
        &self,
        org_id: &str,
        keys: &[&str],
        budget: Duration,
    ) -> Result<CloudCollected, CloudFetchError> {
        let org = checked_id(org_id)?;
        let deadline = tokio::time::Instant::now() + budget;
        let mut rows: Vec<StatsRow> = Vec::new();
        let read = before(deadline, self.stats_into(&mut rows, &org)).await;
        let stats: HashMap<String, StatsRow> = rows
            .into_iter()
            .filter_map(|s| Some((s.key()?, s)))
            .collect();
        let mut out = CloudCollected {
            failed: read.err(),
            requests: self.requests.load(Ordering::Relaxed),
            ..CloudCollected::default()
        };
        let mut odd: HashMap<String, usize> = HashMap::new();
        let mut refused = Refused::default();
        let mut absent: Vec<&str> = Vec::new();
        for &key in keys {
            let Some(row) = stats.get(key) else {
                absent.push(key);
                continue;
            };
            let word = text(&row.status).unwrap_or_default();
            let up = match word.as_str() {
                "connected" => Some(true),
                "disconnected" => Some(false),
                _ => {
                    *odd.entry(word).or_default() += 1;
                    None
                }
            };
            out.readings.push(CloudReading {
                key: key.to_owned(),
                up,
                kind: text(&row.kind).and_then(|k| device_kind(&k)),
                health: if up == Some(true) {
                    row.health(&mut refused)
                } else {
                    CloudHealth::default()
                },
            });
        }
        if !refused.0.is_empty() {
            tracing::warn!(fields = ?refused.0, "mist gave numbers outside their range");
        }
        if !odd.is_empty() {
            tracing::warn!(words = ?odd, "mist gave devices a status this build does not know");
        }
        if absent.is_empty() || out.failed.is_some() {
            return Ok(out);
        }
        let path = format!("/api/v1/orgs/{org}/inventory");
        let listed: Result<Vec<InventoryRow>, _> =
            before(deadline, self.list(&path, &[], false, InventoryRow::key)).await;
        out.requests = self.requests.load(Ordering::Relaxed);
        match listed {
            Ok(rows) => {
                let connected: HashMap<String, Option<bool>> = rows
                    .iter()
                    .filter_map(|r| {
                        let key = mac(&r.mac).or_else(|| text(&r.id))?;
                        Some((key, r.connected.as_ref().and_then(Value::as_bool)))
                    })
                    .collect();
                out.readings
                    .extend(absent.into_iter().map(|key| CloudReading {
                        key: key.to_owned(),
                        up: connected.get(key).copied().flatten(),
                        ..CloudReading::default()
                    }));
            }
            Err(why) => out.failed = Some(why),
        }
        Ok(out)
    }
}

/// `read`, cut at `deadline`: a listing that ran out of time did not run to its end.
async fn before<T>(
    deadline: tokio::time::Instant,
    read: impl std::future::Future<Output = Result<T, CloudFetchError>>,
) -> Result<T, CloudFetchError> {
    tokio::time::timeout_at(deadline, read)
        .await
        .unwrap_or(Err(CloudFetchError::Truncated))
}

/// How long [`Session::shapes`] goes on starting reads.
const SHAPES_BUDGET: Duration = Duration::from_secs(90);

/// Every field name in the published answers this reads, so that a name that is not one can be told
/// from a port or a name somebody chose.
static FIELDS: LazyLock<HashSet<&str>> =
    LazyLock::new(|| include_str!("mist_fields.txt").split_whitespace().collect());

/// The fields whose values a problem report carries: states, models, versions and measurements.
/// 🚨 Nothing that names a device, a place, a person or an address belongs here.
fn kept(path: &str) -> Option<Keep> {
    match path {
        "status" | "type" | "model" | "version" | "connected" | "privileges[].scope"
        | "privileges[].role" => return Some(Keep::Word),
        "last_seen" => return Some(Keep::Age),
        "cpu_util" | "mem_total_kb" | "mem_used_kb" | "num_clients" | "num_wlans" | "uptime"
        | "requests" | "request_limit" => return Some(Keep::Number),
        _ => {}
    }
    let (stat, field) = path.rsplit_once('.')?;
    let number = match stat {
        "cpu_stat" | "cpu2_stat" => matches!(field, "idle" | "system" | "usage" | "user"),
        "memory_stat" | "memory2_stat" => field == "usage",
        "radio_stat.band_24" | "radio_stat.band_5" | "radio_stat.band_6" => {
            if field == "usage" {
                return Some(Keep::Word);
            }
            matches!(
                field,
                "bandwidth"
                    | "channel"
                    | "noise_floor"
                    | "num_clients"
                    | "power"
                    | "util_all"
                    | "util_non_wifi"
            )
        }
        _ => false,
    };
    number.then_some(Keep::Number)
}

/// Describe one answer: by its rows' `type` when it is a listing, as one row when it is not.
fn describe(body: &[u8], to: &mut ReadShape, now_unix: i64) -> Result<(), CloudFetchError> {
    let answer: Value = parse(body, to.read)?;
    let describer = Describer {
        known: &|name| FIELDS.contains(name),
        keep: &kept,
        now_unix,
    };
    let rows = match &answer {
        Value::Array(rows) => rows.as_slice(),
        one => std::slice::from_ref(one),
    };
    for row in rows {
        let kind = row
            .get("type")
            .and_then(Value::as_str)
            .filter(|k| is_word(k))
            .unwrap_or("(no type)");
        describer.add(to.rows.entry(kind.to_owned()).or_default(), row);
    }
    to.rows.values_mut().for_each(crate::RowsShape::finish);
    Ok(())
}

/// An id that goes into a path. Every Mist id is a UUID, so nothing else is let near one.
fn checked_id(id: &str) -> Result<String, CloudFetchError> {
    uuid::Uuid::parse_str(id.trim())
        .map(|u| u.to_string())
        .map_err(|_| CloudFetchError::Config)
}

/// [`parse`], on a thread that may block: a page of statistics is megabytes.
async fn parse_apart<T: DeserializeOwned + Send + 'static>(
    body: Vec<u8>,
    path: &str,
) -> Result<T, CloudFetchError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || parse(&body, &path))
        .await
        .map_err(|_| CloudFetchError::Malformed)?
}

/// 🚨 A 200 of the wrong shape is an error, never an empty listing: an empty one says every device
/// is gone.
fn parse<T: DeserializeOwned>(body: &[u8], path: &str) -> Result<T, CloudFetchError> {
    serde_json::from_slice(body).map_err(|e| {
        // The position and the kind only — serde's message can quote the value.
        tracing::warn!(
            path,
            line = e.line(),
            column = e.column(),
            kind = ?e.classify(),
            "mist answered something that is not the documented shape"
        );
        CloudFetchError::Malformed
    })
}

// ── The rows, with only the fields that are read ────────────────────────────────────────────
//
// Every field is an `Option<Value>`: a field of an unexpected type costs that field, not the page.

#[derive(Deserialize)]
struct SelfAnswer {
    #[serde(default)]
    privileges: Vec<PrivilegeRow>,
}

#[derive(Deserialize)]
struct PrivilegeRow {
    scope: Option<Value>,
    org_id: Option<Value>,
    org_name: Option<Value>,
    name: Option<Value>,
}

impl SelfAnswer {
    /// Each organization once. `name` is the name of whatever the privilege is on, so it is the
    /// organization's only when the scope is one.
    fn organizations(&self) -> Vec<CloudOrgInfo> {
        let mut out: Vec<CloudOrgInfo> = Vec::new();
        for p in &self.privileges {
            let Some(id) = text(&p.org_id).and_then(|id| checked_id(&id).ok()) else {
                continue;
            };
            let own = (text(&p.scope).as_deref() == Some("org"))
                .then(|| text(&p.name))
                .flatten();
            let name = text(&p.org_name).or(own);
            match out.iter_mut().find(|o| o.id == id) {
                Some(known) => {
                    if let (true, Some(name)) = (known.name == known.id, name) {
                        known.name = name;
                    }
                }
                None => out.push(CloudOrgInfo {
                    name: name.unwrap_or_else(|| id.clone()),
                    id,
                }),
            }
        }
        out.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        out
    }
}

#[derive(Deserialize)]
struct OrgAnswer {
    name: Option<Value>,
}

#[derive(Deserialize)]
struct UsageAnswer {
    requests: Option<Value>,
    request_limit: Option<Value>,
}

#[derive(Deserialize)]
struct SiteRow {
    id: Option<Value>,
    name: Option<Value>,
}

#[derive(Deserialize)]
struct InventoryRow {
    id: Option<Value>,
    mac: Option<Value>,
    serial: Option<Value>,
    model: Option<Value>,
    #[serde(rename = "type")]
    kind: Option<Value>,
    name: Option<Value>,
    hostname: Option<Value>,
    site_id: Option<Value>,
    connected: Option<Value>,
}

impl InventoryRow {
    fn key(&self) -> Option<String> {
        text(&self.id).or_else(|| mac(&self.mac))
    }
}

#[derive(Deserialize)]
struct StatsRow {
    id: Option<Value>,
    mac: Option<Value>,
    ip: Option<Value>,
    status: Option<Value>,
    #[serde(rename = "type")]
    kind: Option<Value>,
    // An access point's.
    cpu_util: Option<Value>,
    mem_total_kb: Option<Value>,
    mem_used_kb: Option<Value>,
    num_clients: Option<Value>,
    num_wlans: Option<Value>,
    radio_stat: Option<Value>,
    // A switch's or a gateway's; the second of each is a pair's other member.
    cpu_stat: Option<Value>,
    cpu2_stat: Option<Value>,
    memory_stat: Option<Value>,
    memory2_stat: Option<Value>,
}

impl StatsRow {
    /// By MAC first: the published examples spell one device's id differently in the inventory and
    /// in the statistics, and both ids end in the MAC.
    fn key(&self) -> Option<String> {
        mac(&self.mac).or_else(|| text(&self.id))
    }

    /// The fields of the other types are absent from a row, so none has to be told apart here.
    ///
    /// `cpu_system` is not read: the published example is 21,921,854, which is no percentage.
    fn health(&self, refused: &mut Refused) -> CloudHealth {
        let mut cpu = refused.percent("cpu_util", number(self.cpu_util.as_ref()));
        for stat in [&self.cpu_stat, &self.cpu2_stat].into_iter().flatten() {
            // The published examples carry no `usage`.
            let used = number(stat.get("usage"))
                .or_else(|| number(stat.get("idle")).map(|idle| 100.0 - idle));
            cpu = larger(cpu, refused.percent("cpu_stat", used));
        }
        let of_total = match (
            number(self.mem_used_kb.as_ref()),
            number(self.mem_total_kb.as_ref()),
        ) {
            (Some(used), Some(total)) if total > 0.0 => Some(used / total * 100.0),
            _ => None,
        };
        let mut mem = refused.percent("mem_used_kb", of_total);
        for stat in [&self.memory_stat, &self.memory2_stat]
            .into_iter()
            .flatten()
        {
            mem = larger(
                mem,
                refused.percent("memory_stat", number(stat.get("usage"))),
            );
        }
        CloudHealth {
            cpu_pct: cpu,
            mem_pct: mem,
            clients: refused.count("num_clients", number(self.num_clients.as_ref())),
            ssids: refused.count("num_wlans", number(self.num_wlans.as_ref())),
            radios: self
                .radio_stat
                .as_ref()
                .map_or_else(Vec::new, |r| radios(r, refused)),
        }
    }
}

/// The radios that reported something, in slot order.
fn radios(stat: &Value, refused: &mut Refused) -> Vec<CloudRadio> {
    let mut nth: BTreeMap<WlanBand, u32> = BTreeMap::new();
    let mut out = Vec::new();
    for (key, own) in [
        ("band_24", WlanBand::Band2G4),
        ("band_5", WlanBand::Band5G),
        ("band_6", WlanBand::Band6G),
    ] {
        let Some(r) = stat.get(key) else { continue };
        // A dual-band radio works in the band `usage` names, whichever key it is under.
        let band = match text(&r.get("usage").cloned()).as_deref() {
            Some("24") => WlanBand::Band2G4,
            Some("5") => WlanBand::Band5G,
            Some("6") => WlanBand::Band6G,
            _ => own,
        };
        let radio = CloudRadio {
            slot: 0,
            band,
            clients: refused.count("radio num_clients", number(r.get("num_clients"))),
            channel: count(&r.get("channel").cloned()).filter(|c| *c > 0),
            channel_util_pct: refused.percent("util_all", number(r.get("util_all"))),
            non_wifi_util_pct: refused.percent("util_non_wifi", number(r.get("util_non_wifi"))),
            // A noise floor of 0 dBm would read as a radio being drowned.
            noise_dbm: refused.within("noise_floor", number(r.get("noise_floor")), -150.0..=-1.0),
            tx_power_dbm: refused.within("power", number(r.get("power")), -50.0..=50.0),
        };
        let silent = CloudRadio {
            slot: 0,
            band,
            clients: None,
            channel: None,
            channel_util_pct: None,
            non_wifi_util_pct: None,
            noise_dbm: None,
            tx_power_dbm: None,
        };
        if radio == silent {
            continue;
        }
        let n = nth.entry(band).or_default();
        out.push(CloudRadio {
            slot: band.slot_base() + *n * WLAN_RADIO_SLOT_STRIDE,
            ..radio
        });
        *n += 1;
    }
    out.sort_by_key(|r| r.slot);
    out
}

/// How many numbers of each field were outside what the field can be, for one line in the log.
#[derive(Default)]
struct Refused(HashMap<&'static str, usize>);

impl Refused {
    fn within(
        &mut self,
        field: &'static str,
        value: Option<f64>,
        range: std::ops::RangeInclusive<f64>,
    ) -> Option<f64> {
        let v = value?;
        if range.contains(&v) {
            return Some(v);
        }
        *self.0.entry(field).or_default() += 1;
        None
    }

    fn percent(&mut self, field: &'static str, value: Option<f64>) -> Option<f64> {
        self.within(field, value, 0.0..=100.0)
    }

    fn count(&mut self, field: &'static str, value: Option<f64>) -> Option<f64> {
        self.within(field, value, 0.0..=1_000_000.0)
    }
}

fn larger(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (one, other) => one.or(other),
    }
}

fn assemble(
    sites: Vec<SiteRow>,
    devices: Vec<InventoryRow>,
    stats: Vec<StatsRow>,
) -> CloudInventory {
    let stats: HashMap<String, StatsRow> = stats
        .into_iter()
        .filter_map(|s| Some((s.key()?, s)))
        .collect();
    let sites = sites
        .iter()
        .filter_map(|s| {
            let id = text(&s.id)?;
            Some(CloudSiteInfo {
                name: text(&s.name).unwrap_or_else(|| id.clone()),
                id,
            })
        })
        .collect();
    let devices = devices
        .iter()
        .filter_map(|d| {
            let id = d.key()?;
            let mac = mac(&d.mac);
            let stat = mac
                .as_ref()
                .and_then(|m| stats.get(m))
                .or_else(|| stats.get(&id));
            let raw_kind = text(&d.kind).unwrap_or_default();
            Some(CloudListedDevice {
                name: text(&d.name)
                    .or_else(|| text(&d.hostname))
                    .unwrap_or_default(),
                serial: text(&d.serial),
                model: text(&d.model),
                kind: device_kind(&raw_kind),
                raw_kind,
                site_id: text(&d.site_id),
                address: stat.and_then(|s| text(&s.ip)),
                connected: d.connected == Some(Value::Bool(true))
                    || stat.is_some_and(|s| text(&s.status).as_deref() == Some("connected")),
                mac,
                id,
            })
        })
        .collect();
    CloudInventory {
        sites,
        devices,
        requests: 0,
    }
}

/// Mist's word for what a device is.
fn device_kind(word: &str) -> Option<CloudDeviceKind> {
    match word {
        "ap" => Some(CloudDeviceKind::AccessPoint),
        "switch" => Some(CloudDeviceKind::Switch),
        "gateway" => Some(CloudDeviceKind::Gateway),
        _ => None,
    }
}

/// A field as text: a number is spelled out, and anything else — or a blank — is absent. Control
/// characters go, because a database text column refuses one of them.
fn text(v: &Option<Value>) -> Option<String> {
    let s = match v.as_ref()? {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let kept: String = s
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_CHARS)
        .collect();
    let kept = kept.trim();
    (!kept.is_empty()).then(|| kept.to_owned())
}

/// Mist writes a MAC as twelve bare digits; a separated one is read too.
fn mac(v: &Option<Value>) -> Option<String> {
    let s = text(v)?;
    let octets = if s.len() == 12 && s.is_ascii() {
        let pairs: Vec<u8> = (0..12)
            .step_by(2)
            .map_while(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
            .collect();
        <[u8; 6]>::try_from(pairs).ok()?
    } else {
        parse_mac(&s)?
    };
    render_mac(&octets)
}

/// A number, spelled as one or as text.
fn number(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

/// A non-negative whole number, spelled as a number or as text.
fn count(v: &Option<Value>) -> Option<u32> {
    match v.as_ref()? {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The integration promises to change nothing at Mist: one client, and every use of it a GET.
    #[test]
    fn the_mist_reader_only_ever_sends_a_get() {
        let files =
            crate::module_source::files_no_comments(&crate::module_source::roots("src", "mist"));
        let code: String = files.iter().map(|(_, c)| c.as_str()).collect();
        assert!(
            code.lines().count() > 200,
            "the reader's source read as almost nothing"
        );
        for needle in [
            ".post(",
            ".put(",
            ".patch(",
            ".delete(",
            ".head(",
            ".request(",
            ".execute(",
            "Method::",
            "Request::new(",
            "RequestBuilder::",
        ] {
            assert!(!code.contains(needle), "mist.rs uses `{needle}`");
        }
        assert_eq!(code.matches("Client::builder()").count(), 1);
        assert_eq!(code.matches("Client::new(").count(), 0);
        assert_eq!(code.matches("self.client").count(), 1);
        assert_eq!(code.matches("self.client.get(").count(), 1);
        assert_eq!(code.matches(".send()").count(), 1);
        assert!(!code.contains("pub client") && !code.contains("pub(crate) client"));
        // The claim code is not a field anything here names.
        assert!(!code.contains("magic"));
    }

    #[test]
    fn a_token_names_each_organization_once_and_by_its_own_name() {
        let me: SelfAnswer = serde_json::from_value(serde_json::json!({
            "email": "user@example.com",
            "privileges": [
                {"scope": "site", "org_id": "00000000-0000-0000-0000-0000000000A1", "name": "A site"},
                {"scope": "org", "org_id": "00000000-0000-0000-0000-0000000000a1", "name": "Example"},
                {"scope": "org", "org_id": "00000000-0000-0000-0000-0000000000b2", "org_name": "Another", "name": "x"},
                {"scope": "msp", "msp_id": "00000000-0000-0000-0000-0000000000c3", "name": "A provider"},
                {"scope": "org", "org_id": "not-an-id", "name": "Broken"},
            ]
        }))
        .unwrap();
        let orgs: Vec<_> = me
            .organizations()
            .into_iter()
            .map(|o| (o.id, o.name))
            .collect();
        assert_eq!(
            orgs,
            [
                (
                    "00000000-0000-0000-0000-0000000000b2".into(),
                    "Another".into()
                ),
                (
                    "00000000-0000-0000-0000-0000000000a1".into(),
                    "Example".to_owned()
                ),
            ]
        );
    }

    fn health(row: Value) -> (CloudHealth, Refused) {
        let row: StatsRow = serde_json::from_value(row).unwrap();
        let mut refused = Refused::default();
        (row.health(&mut refused), refused)
    }

    /// The numbers of the specification's access-point example, value by value.
    #[test]
    fn an_access_points_numbers_are_read_as_the_published_example_gives_them() {
        let (h, refused) = health(serde_json::json!({
            "type": "ap", "cpu_util": 14, "cpu_system": 21_921_854, "cpu_user": 7_496_631,
            "mem_total_kb": 1_000_000, "mem_used_kb": 250_000, "num_clients": 10, "num_wlans": 1,
            "radio_stat": {
                "band_24": {"bandwidth": 20, "channel": 11, "noise_floor": -80, "num_clients": 0,
                    "power": 17, "usage": "24", "util_all": 24, "util_non_wifi": 2},
                "band_5": {"bandwidth": 40, "channel": 36, "noise_floor": -90, "num_clients": 1,
                    "power": 17, "usage": "5", "util_all": 13, "util_non_wifi": 0},
            },
        }));
        assert!(refused.0.is_empty());
        assert_eq!((h.cpu_pct, h.mem_pct), (Some(14.0), Some(25.0)));
        assert_eq!((h.clients, h.ssids), (Some(10.0), Some(1.0)));
        let radio = |slot, band, clients, channel, util, other, noise| CloudRadio {
            slot,
            band,
            clients: Some(clients),
            channel: Some(channel),
            channel_util_pct: Some(util),
            non_wifi_util_pct: Some(other),
            noise_dbm: Some(noise),
            tx_power_dbm: Some(17.0),
        };
        assert_eq!(
            h.radios,
            [
                radio(1, WlanBand::Band2G4, 0.0, 11, 24.0, 2.0, -80.0),
                radio(2, WlanBand::Band5G, 1.0, 36, 13.0, 0.0, -90.0),
            ]
        );
    }

    #[test]
    fn a_switch_and_a_pair_of_gateways_are_read_with_and_without_a_usage() {
        let (h, _) = health(serde_json::json!({
            "cpu_stat": {"idle": 88, "system": 5, "user": 7}, "memory_stat": {"usage": 41.5},
        }));
        assert_eq!((h.cpu_pct, h.mem_pct), (Some(12.0), Some(41.5)));
        assert!(h.clients.is_none() && h.radios.is_empty());
        // The busier member speaks for the pair, whichever it is.
        let (h, _) = health(serde_json::json!({
            "cpu_stat": {"usage": 9, "idle": 1}, "cpu2_stat": {"idle": 30},
            "memory_stat": {"usage": 60}, "memory2_stat": {"usage": 33},
        }));
        assert_eq!((h.cpu_pct, h.mem_pct), (Some(70.0), Some(60.0)));
    }

    /// One unreadable field costs that field, and a number out of its range is none and is counted.
    #[test]
    fn a_number_is_read_from_text_and_refused_outside_its_range() {
        let (h, refused) = health(serde_json::json!({
            "cpu_util": "31", "mem_total_kb": 0, "mem_used_kb": 5, "num_clients": null,
            "num_wlans": -2, "cpu_stat": "n/a", "memory_stat": {"usage": 5000},
            "radio_stat": {"band_24": {"channel": 0, "noise_floor": 0, "util_all": "101"},
                "band_5": {"channel": "44"}, "band_6": null},
        }));
        assert_eq!(h.cpu_pct, Some(31.0));
        assert_eq!((h.mem_pct, h.clients, h.ssids), (None, None, None));
        // A radio that says nothing is not one.
        assert_eq!(h.radios.len(), 1);
        assert_eq!((h.radios[0].slot, h.radios[0].channel), (2, Some(44)));
        let mut fields: Vec<_> = refused.0.into_iter().collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                ("memory_stat", 1),
                ("noise_floor", 1),
                ("num_wlans", 1),
                ("util_all", 1)
            ]
        );
        let (h, _) = health(serde_json::json!({"radio_stat": [], "cpu_stat": null}));
        assert_eq!(h, CloudHealth::default());
    }

    /// Two radios in one band take two slots, so neither writes over the other.
    #[test]
    fn a_dual_band_radio_is_filed_under_the_band_it_works_in() {
        let (h, _) = health(serde_json::json!({"radio_stat": {
            "band_24": {"usage": "5", "channel": 149}, "band_5": {"usage": "5", "channel": 36},
        }}));
        let got: Vec<_> = h
            .radios
            .iter()
            .map(|r| (r.slot, r.band, r.channel))
            .collect();
        assert_eq!(
            got,
            [
                (2, WlanBand::Band5G, Some(149)),
                (2 + WLAN_RADIO_SLOT_STRIDE, WlanBand::Band5G, Some(36)),
            ]
        );
    }

    #[test]
    fn text_is_bounded_and_carries_no_control_character() {
        let s = |v: Value| text(&Some(v));
        assert_eq!(s("  a\u{0}b\n".into()).as_deref(), Some("ab"));
        assert_eq!(s(12.into()).as_deref(), Some("12"));
        assert_eq!(s(" ".into()), None);
        assert_eq!(s(serde_json::json!({"a": 1})), None);
        assert_eq!(s("x".repeat(500).into()).unwrap().len(), MAX_TEXT_CHARS);
    }
}
