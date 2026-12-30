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
//! * **Unknown fields are never read into memory.** The rows below name the few this needs. In
//!   particular an inventory row's `magic` is the device's claim code, and is not one of them.

use std::collections::{HashMap, HashSet};

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use yagra_common::cloud::CloudDeviceKind;
use yagra_common::mac::{parse_mac, render_mac};

use crate::cloud::{
    CloudApi, CloudCollected, CloudFetchError, CloudInventory, CloudListedDevice, CloudOrgInfo,
    CloudReading, CloudSiteInfo, CloudUsage,
};
use crate::WireOrigin;

/// Rows asked for per page. What the service grants may be fewer.
const PAGE_LIMIT: &str = "1000";
/// Pages one listing may run to: 50,000 rows even at the documented default of 100 a page.
const MAX_PAGES: u32 = 500;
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
}

/// What one request came back with.
struct Answer {
    body: Vec<u8>,
    /// The listing's whole size, when the service says it.
    total: Option<usize>,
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
        let total = resp
            .headers()
            .get("x-page-total")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        let mut body = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() > MAX_BODY_BYTES => {
                    tracing::warn!(path, "mist answer is larger than any real one; refused");
                    return Err(CloudFetchError::Malformed);
                }
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                Ok(None) => return Ok(Answer { body, total }),
                Err(e) => {
                    tracing::debug!(error = %e.without_url(), path, "mist answer was cut off");
                    return Err(CloudFetchError::Network);
                }
            }
        }
    }

    async fn object<T: DeserializeOwned>(&self, path: &str) -> Result<T, CloudFetchError> {
        parse(&self.get(path, &[]).await?.body, path)
    }

    /// Every row of a paged listing, each `key` once.
    ///
    /// A row an earlier page already had means the listing moved under the read, so another row was
    /// missed: with `exact` that fails the listing. Without it — for a listing nothing is concluded
    /// missing from — only a page holding nothing new does, which is a service that ignores `page`.
    async fn list<R: DeserializeOwned>(
        &self,
        path: &str,
        filter: &[(&str, &str)],
        exact: bool,
        key: impl Fn(&R) -> Option<String>,
    ) -> Result<Vec<R>, CloudFetchError> {
        let mut rows: Vec<R> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut read = 0usize;
        for page in 1..=MAX_PAGES {
            let number = page.to_string();
            let mut query = filter.to_vec();
            query.extend([("limit", PAGE_LIMIT), ("page", number.as_str())]);
            let answer = self.get(path, &query).await?;
            let got: Vec<R> = parse(&answer.body, path)?;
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
                Some(total) if read == total => return Ok(rows),
                Some(total) if ended || read > total => {
                    tracing::warn!(path, total, read, "mist listing does not add up");
                    return Err(CloudFetchError::Truncated);
                }
                None if ended => return Ok(rows),
                _ => {}
            }
        }
        tracing::warn!(path, pages = MAX_PAGES, "mist listing did not end");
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
        let stats = self.stats(&org).await?;
        Ok(assemble(sites, devices, stats))
    }

    /// Every device's statistics. Without `type` Mist answers access points alone.
    async fn stats(&self, org: &str) -> Result<Vec<StatsRow>, CloudFetchError> {
        self.list(
            &format!("/api/v1/orgs/{org}/stats/devices"),
            &[("type", "all")],
            false,
            StatsRow::key,
        )
        .await
    }

    /// What the asked-for devices are doing.
    ///
    /// The specification does not say whether a device that has been gone for long stays in the
    /// statistics, so one they leave out is looked up in the inventory, which is read only then.
    pub(crate) async fn collect(
        &self,
        org_id: &str,
        keys: &[&str],
    ) -> Result<CloudCollected, CloudFetchError> {
        let org = checked_id(org_id)?;
        let stats: HashMap<String, StatsRow> = self
            .stats(&org)
            .await?
            .into_iter()
            .filter_map(|s| Some((s.key()?, s)))
            .collect();
        let mut out = CloudCollected::default();
        let mut odd: HashMap<String, usize> = HashMap::new();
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
            });
        }
        if !odd.is_empty() {
            tracing::warn!(words = ?odd, "mist gave devices a status this build does not know");
        }
        if absent.is_empty() {
            return Ok(out);
        }
        let listed: Result<Vec<InventoryRow>, _> = self
            .list(
                &format!("/api/v1/orgs/{org}/inventory"),
                &[],
                false,
                InventoryRow::key,
            )
            .await;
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
                    }));
            }
            Err(why) => out.failed = Some(why),
        }
        Ok(out)
    }
}

/// An id that goes into a path. Every Mist id is a UUID, so nothing else is let near one.
fn checked_id(id: &str) -> Result<String, CloudFetchError> {
    uuid::Uuid::parse_str(id.trim())
        .map(|u| u.to_string())
        .map_err(|_| CloudFetchError::Config)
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
}

impl StatsRow {
    /// By MAC first: the published examples spell one device's id differently in the inventory and
    /// in the statistics, and both ids end in the MAC.
    fn key(&self) -> Option<String> {
        mac(&self.mac).or_else(|| text(&self.id))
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
    CloudInventory { sites, devices }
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
