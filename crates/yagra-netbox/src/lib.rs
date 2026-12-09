// SPDX-License-Identifier: AGPL-3.0-only
//! NetBox integration: pull the site hierarchy out of the network's source of truth and mirror it
//! into `node_groups` as a folder tree (ADR-100 Inc.1), together with the IP prefixes in use at
//! each site so a discovery sweep can be aimed at one (Inc.4).
//!
//! # What this module is for
//!
//! The site master already exists in NetBox; Yagra was making operators rebuild it by hand. Because
//! Yagra's folders carry threshold inheritance (ADR-013), dependency suppression, group scope
//! (ADR-014), folder pool (mig 0054) and the Geo-map pins (mig 0025), a tree that drifts is
//! *monitoring* that drifts. So this module reads NetBox and writes folders — and, since Inc.4,
//! the prefixes attached to them. It writes nothing else: no node, no node placement.
//!
//! # The one idea worth carrying out of here: ownership is split per column
//!
//! | column | owner | what a sync does |
//! |---|---|---|
//! | `node_groups.name` / `parent_id` / `latitude` / `longitude` | NetBox | overwrite every time |
//! | `node_groups.netbox_time_zone` | NetBox | overwrite every time (ADR-226; `time_zone` beside it is the operator's) |
//! | `node_groups.pool` | the operator | **never touched** |
//! | `node_groups.sort_order` | NetBox **on create only** | seeded name-ordered, then never touched (ADR-162) |
//! | a row that vanished from NetBox | nobody | **marked, never deleted** |
//! | `node_group_prefixes` (mig 0104) | NetBox | overwritten, and **swept when it vanishes** |
//!
//! ⚠️ **The last row is the one exception, and it is not an inconsistency.** Deleting a *folder*
//! re-parents everything under it (mig 0014), so one mistake in an external system reshapes the
//! tree — hence "marked". A prefix row has nothing under it and nothing pointing at it, so leaving
//! a stale one in place would aim a sweep at a subnet the source of truth has stopped claiming.
//! Migration 0104's header carries the full argument.
//!
//! Splitting it that way is what makes the sync a plain idempotent upsert: there is no conflict, so
//! there is no conflict-resolution policy to design, tune or get wrong. The inverse — letting the
//! sync own `nodes.group_id` — would put the operator's manual moves and the sync period into a
//! last-writer-wins fight on every cycle. That is why node placement is Inc.2's *suggestion* list
//! and not a write from here.
//!
//! # Read-only, and outbound from core
//!
//! Yagra never writes to NetBox. Nothing here issues anything but `GET`, and
//! [`the_client_only_ever_issues_reads`] pins that. The egress is from **core**, on a leader-only
//! low-frequency task — not from a poller, because reaching NetBox through a poller would mean
//! putting the token on the bus and widening what ADR-030 has to scope down.
//!
//! ⚠️ **A NetBox reachable only from inside a remote site is out of scope**, and deliberately: the
//! alternative is the bus-borne credential above.
//!
//! # Landmines
//!
//! - 🚨 **Regions are a recursive tree, not one layer.** `dcim.Region` has a `parent` and a
//!   `_depth`; the lab has `Japan → Ehime → …`. ADR-100 said "Region → Site" as if it were two
//!   levels and that was wrong (corrected 2026-09-03, on real hardware). Upsert in `_depth` order
//!   or `node_groups.parent_id`'s foreign key rejects the child.
//! - 🚨 **Never request `?brief=1`.** The brief serializer drops `parent` — and keeps `_depth`, so
//!   the ordering still looks right while every folder lands at the root.
//! - 🚨 **`last_sync_at` advances only on a fully successful enumeration.** The "missing from
//!   NetBox" mark is derived by comparing it against `netbox_groups.last_seen_at`, so recording a
//!   half-finished sync as a success marks the whole tree as deleted. Same shape as ADR-080's rule
//!   that a failed read must never become an empty one.
//! - 🚨 **Which NetBox field holds a site code cannot be guessed, so it is a setting.** On the
//!   first real NetBox this met, the code was in the custom field `site_id` and `facility` — the
//!   field NetBox provides for exactly that — was empty. See [`SiteIdField`], and note that
//!   "cannot read the custom-field definitions" is a third answer beside "there are none".

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[cfg(test)]
mod module_source;

use yagra_base::groups::GroupType;
use yagra_base::secrets::{CredentialStore, NetboxTokenSecret, KIND_NETBOX_TOKEN};

/// Fixed namespace for deriving stable folder ids via UUIDv5, so re-syncing never duplicates the
/// tree and an `ON CONFLICT (id) DO UPDATE` is all the write needs. Same device as
/// `meraki::MERAKI_GROUP_NS`, and specifically **not** the seed scheme in `repo/seed.rs`, whose
/// keys are array positions (`extensibility.md` §6).
const NETBOX_GROUP_NS: Uuid = Uuid::from_u128(0x6e65_7462_6f78_0000_0000_0000_0000_0001);

/// Page size asked of NetBox's `limit`/`offset` paginator. NetBox caps this itself
/// (`MAX_PAGE_SIZE`), so a server configured lower simply returns fewer and the loop follows
/// `next` regardless — the constant is a request, never an assumption.
const PAGE_LIMIT: u32 = 250;

/// Hard cap on pages walked for one collection, so a server whose `next` never terminates cannot
/// spin the leader task forever. 250 × 400 = 100,000 objects, far past "sites are a few hundred".
const MAX_PAGES: u32 = 400;

/// Per-request timeout. A sync is a background job on an hour cadence, so this is generous
/// on purpose — the failure we care about is "unreachable", not "slow".
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Floor on a *deliberately* short sync period, so an operator cannot set a cadence that hammers
/// someone else's NetBox. Site masters do not change by the second.
const MIN_SYNC_INTERVAL: Duration = Duration::from_secs(60);

/// Cadence used when a stored interval is corrupt (non-positive).
///
/// ⚠️ Mirrors `netbox_servers.sync_interval_secs`'s `DEFAULT` in migration 0102. Two copies,
/// because an applied migration is immutable and cannot import a constant — if this changes, the
/// migration keeps its value and only new rows differ, which is the intended behaviour but is
/// worth knowing before "fixing" the drift.
const DEFAULT_SYNC_INTERVAL_SECS: u64 = 3600;

/// How often the loop looks at the schedule to see whether any server is due.
const TICK: Duration = Duration::from_secs(30);

/// How often the loop looks for a "Sync now" request (ADR-172 decision 1). It reads the server list,
/// a handful of rows, so waking this often costs nothing; it is what "Sync now" feels like.
const REQUEST_TICK: Duration = Duration::from_secs(5);

/// The deterministic folder id for a NetBox Region.
#[must_use]
pub fn region_group_id(server_id: Uuid, netbox_id: i64) -> Uuid {
    Uuid::new_v5(
        &NETBOX_GROUP_NS,
        format!("{server_id}:region:{netbox_id}").as_bytes(),
    )
}

/// The deterministic folder id for a NetBox Site.
#[must_use]
pub fn site_group_id(server_id: Uuid, netbox_id: i64) -> Uuid {
    Uuid::new_v5(
        &NETBOX_GROUP_NS,
        format!("{server_id}:site:{netbox_id}").as_bytes(),
    )
}

/// Which NetBox field supplies the code a Site's folder name is prefixed with (decision 9).
///
/// # Why this is a setting and not a constant
///
/// 🚨 **Measured on the first real NetBox this integration ever met** (4.6.9, 2026-09-03): the site
/// code `JPMYJ01` lived in the custom field `site_id`, while `facility` — NetBox's own field for
/// exactly this — was **empty**. An implementation that read `facility` would have been wrong on
/// deployment number one. So the source is chosen by whoever knows that NetBox, and "pick a
/// sensible default field" is not an option this integration has.
///
/// # Encoding
///
/// One column, `netbox_servers.site_id_field`, and this is its only reader:
///
/// | stored | meaning |
/// |---|---|
/// | `NULL` | no prefix — **the default**, so an existing deployment does not change |
/// | `slug` / `facility` / `description` | that built-in Site field |
/// | `cf:<key>` | `custom_fields[<key>]` |
///
/// ⚠️ **Not two columns.** A kind beside a key admits "kind = custom, key = NULL" — a state that
/// must not exist; one string cannot express it. A NetBox field name never contains `:`, so the
/// `cf:` prefix cannot collide with a built-in spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteIdField {
    Slug,
    Facility,
    Description,
    /// A custom field, by its NetBox `name` — the map key, not the human label.
    Custom(String),
}

/// The marker separating a custom field's key from the built-in spellings.
const CUSTOM_PREFIX: &str = "cf:";

/// Longest custom-field key accepted. NetBox's own limit is 50; the extra room costs nothing, and
/// the point of a bound is to refuse something pathological rather than to mirror a schema.
const MAX_FIELD_KEY: usize = 64;

impl SiteIdField {
    /// Every built-in spelling, so a picker and the parser cannot come to offer different sets.
    pub const BUILT_INS: [Self; 3] = [Self::Slug, Self::Facility, Self::Description];

    /// Read a stored — or operator-typed — value.
    ///
    /// This is the **validator** as much as the parser: the API edge refuses whatever this cannot
    /// read, so a bad value never reaches a sync. Checking at the edge rather than at sync time is
    /// decision 8's rule applied again — a value that only fails an hour later fails in a place
    /// the operator is not looking.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if let Some(key) = raw.strip_prefix(CUSTOM_PREFIX) {
            let ok = !key.is_empty()
                && key.len() <= MAX_FIELD_KEY
                && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            return ok.then(|| Self::Custom(key.to_owned()));
        }
        match raw {
            "slug" => Some(Self::Slug),
            "facility" => Some(Self::Facility),
            "description" => Some(Self::Description),
            _ => None,
        }
    }

    /// The stored spelling. Round-trips through [`Self::parse`].
    #[must_use]
    pub fn as_stored(&self) -> String {
        match self {
            Self::Slug => "slug".to_owned(),
            Self::Facility => "facility".to_owned(),
            Self::Description => "description".to_owned(),
            Self::Custom(k) => format!("{CUSTOM_PREFIX}{k}"),
        }
    }

    /// The code this field holds for one Site, or `None` when there is nothing usable there.
    ///
    /// 🚨 **A custom field's value is not necessarily a string.** A `select` is, but a
    /// `multiselect` is an array and an object-typed field is an object; rendering either into a
    /// folder name would put `[object Object]`-shaped text in the monitoring tree. So the shape is
    /// checked here *as well as* when the picker is built — the picker limits what an operator can
    /// **choose**, this limits what NetBox actually **sent**, and only the second is a guarantee.
    ///
    /// An empty or whitespace-only value is `None` rather than an empty prefix: the caller counts
    /// those (see [`SyncReport::sites_without_site_id`]), and a name beginning with a space is not
    /// a name anyone asked for.
    #[must_use]
    pub fn value_of(&self, site: &NetboxSite) -> Option<String> {
        let raw = match self {
            Self::Slug => site.slug.clone(),
            Self::Facility => site.facility.clone(),
            Self::Description => site.description.clone(),
            Self::Custom(key) => match site.custom_fields.get(key) {
                Some(serde_json::Value::String(s)) => Some(s.clone()),
                Some(serde_json::Value::Number(n)) => Some(n.to_string()),
                // null / bool / array / object: nothing a folder name should carry.
                _ => None,
            },
        };
        raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }
}

/// The folder name for one Site: the code, one space, then NetBox's own name.
///
/// The separator is deliberately **not** configurable. One format was asked for (`JPMYJ01
/// Matsuyama Home`), and a setting nobody uses is a thing to carry forever.
#[must_use]
pub fn site_folder_name(field: Option<&SiteIdField>, site: &NetboxSite) -> String {
    match field.and_then(|f| f.value_of(site)) {
        Some(code) => format!("{code} {}", site.name),
        None => site.name.clone(),
    }
}

/// Which NetBox object a `netbox_groups` row mirrors.
///
/// Stored as text with no DB `CHECK`, matching `LinkSource`'s reasoning: the Rust enum is the
/// guard, so an older core meeting a token it does not know skips that row instead of failing the
/// whole query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Region,
    Site,
}

// `ALL` is production since Inc.4: `NetboxPrefix::scope` turns NetBox's `scope_type` string into a
// kind by searching it. `from_token`'s `None` is the `LinkSource` rule — an older core meeting an
// unknown token must skip that row rather than fail the query it appeared in.
yagra_base::stored_enum::token_enum!(ObjectKind, [
    Region => "region",
    Site => "site",
]);

impl ObjectKind {
    /// The folder type a NetBox object of this kind becomes. `GroupType` already had both, which
    /// is why this integration needs no new vocabulary anywhere (ADR-100 decision 4's ⭐).
    #[must_use]
    pub const fn group_type(self) -> GroupType {
        match self {
            ObjectKind::Region => GroupType::Region,
            ObjectKind::Site => GroupType::Site,
        }
    }

    /// How NetBox spells this kind in a **generic foreign key** — `Prefix.scope_type`, and every
    /// other 4.x `scope_type`/`*_type` field.
    ///
    /// ⚠️ Not the same vocabulary as [`Self::as_str`], and they must not be merged: that one is the
    /// token stored in `netbox_groups.object_kind` (Yagra's own spelling, in a shipped table),
    /// this one is NetBox's app-label form. Making one derive from the other would tie a stored
    /// value to a third party's naming.
    #[must_use]
    pub const fn netbox_scope_type(self) -> &'static str {
        match self {
            ObjectKind::Region => "dcim.region",
            ObjectKind::Site => "dcim.site",
        }
    }

    /// The deterministic folder id for one object of this kind.
    #[must_use]
    pub fn group_id(self, server_id: Uuid, netbox_id: i64) -> Uuid {
        match self {
            ObjectKind::Region => region_group_id(server_id, netbox_id),
            ObjectKind::Site => site_group_id(server_id, netbox_id),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// base URL validation (SSRF)
// ---------------------------------------------------------------------------------------------

/// Why a base URL was refused. Carries no user input — the caller has the string already, and an
/// error that echoes it back into a log is how a URL ends up somewhere it was not meant to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseUrlError {
    /// Not parseable as an absolute URL.
    Malformed,
    /// Scheme other than `http` / `https`.
    Scheme,
    /// No host component at all (`file:///…`, `http:///x`).
    NoHost,
    /// An IP literal that is loopback / link-local / multicast / unspecified.
    Blocked,
}

impl BaseUrlError {
    /// A stable machine code for the API edge.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            BaseUrlError::Malformed => "invalid_base_url",
            BaseUrlError::Scheme => "invalid_base_url_scheme",
            BaseUrlError::NoHost => "invalid_base_url_host",
            BaseUrlError::Blocked => "base_url_blocked",
        }
    }

    /// Operator-facing text. Says which rule was broken, because "invalid URL" sends someone
    /// looking at their typing when the answer is "that address is refused on purpose".
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            BaseUrlError::Malformed => "base_url is not a valid absolute URL",
            BaseUrlError::Scheme => "base_url must be http or https",
            BaseUrlError::NoHost => "base_url has no host",
            BaseUrlError::Blocked => {
                "base_url resolves to a loopback, link-local, multicast or unspecified address"
            }
        }
    }
}

/// Validate and normalize an operator-entered NetBox base URL.
///
/// **This is the only implementation**, called by the API edge and again when a client is built,
/// so the check cannot be half-applied (`extensibility.md` §3 — the URL host-parsing bug this repo
/// already paid for was exactly a fourth copy that looked like the other three).
///
/// The policy is ADR-047's, unchanged: an NMS legitimately reaches **private** addresses, so
/// RFC1918 / ULA are allowed and only the SSRF-escalation surface is refused. That is why
/// `alerts/notifications.rs::validate_vendor_url`'s host allow-list cannot be reused — there is no list of
/// legitimate NetBox hosts to write down.
///
/// ⚠️ **A hostname is not resolved.** `netbox.internal` pointing at `127.0.0.1` passes here. That
/// is the same gap ADR-047's URL monitoring has, named in ADR-100 rather than quietly inherited;
/// closing it needs a layer that inspects the resolved peer, shared with URL monitoring.
pub fn validate_base_url(raw: &str) -> Result<String, BaseUrlError> {
    // `reqwest::Url` is `url::Url` re-exported, and it is how the rest of this crate spells it
    // (`api/checks.rs`, `alerts/notify.rs`) — so no second URL crate enters the tree.
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| BaseUrlError::Malformed)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(BaseUrlError::Scheme);
    }
    let host = url.host_str().ok_or(BaseUrlError::NoHost)?;
    if host.is_empty() {
        return Err(BaseUrlError::NoHost);
    }
    // ⚠️ `host_ip`, never `host.parse()`. `Url::host_str` hands back an IPv6 literal *bracketed*
    // (`"[::1]"`), which `IpAddr::from_str` rejects — so the naive spelling reads every IPv6
    // address as a hostname and skips this check entirely. That is a shipped defect this
    // workspace has already had once (`extensibility.md` §3).
    if let Some(ip) = yagra_common::url_check::host_ip(host) {
        if yagra_common::url_check::is_ssrf_blocked(ip) {
            return Err(BaseUrlError::Blocked);
        }
    }
    // Normalize to "scheme://host[:port][/base/path]" with no trailing slash, query or fragment, so
    // joining an API path later cannot double a slash or inherit a stray query the operator pasted.
    let mut base = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        base.push_str(&format!(":{port}"));
    }
    // 🚨 **Only NetBox's own part of the path is dropped** (ADR-178 decision 4). This used to drop the
    // whole path, which made a NetBox served under `BASE_PATH` (`https://h/netbox/`) answer 404 to
    // every request. What the drop was for — someone pasting the browser's address bar,
    // `/dcim/sites/?q=x` — still works: the path is cut at the first segment NetBox itself owns,
    // and whatever came before it is the deployment's prefix.
    let kept: Vec<&str> = url
        .path_segments()
        .into_iter()
        .flatten()
        .take_while(|seg| !NETBOX_URL_ROOTS.contains(seg))
        .filter(|seg| !seg.is_empty())
        .collect();
    for seg in kept {
        base.push('/');
        base.push_str(seg);
    }
    Ok(base)
}

/// The first path segment of every page and API route NetBox serves. A base URL is cut at the first
/// of these (see [`validate_base_url`]), so what precedes it is the deployment's `BASE_PATH`.
///
/// ⚠️ **NetBox grows this list between versions.** A pasted URL whose first NetBox-owned segment is
/// missing here keeps its path and fails with the 404 every path used to — no worse than before the
/// path was kept, and the fix is one word here.
const NETBOX_URL_ROOTS: &[&str] = &[
    "api",
    "dcim",
    "ipam",
    "circuits",
    "tenancy",
    "virtualization",
    "extras",
    "users",
    "user",
    "core",
    "wireless",
    "vpn",
    "plugins",
    "search",
    "login",
    "logout",
    "graphql",
    "admin",
    "media",
    "static",
];

/// The `/base/path` part of a URL [`validate_base_url`] produced, or `""` for a NetBox at the root.
fn base_path_of(base: &str) -> &str {
    let after_scheme = base.find("://").map_or(0, |i| i + 3);
    base[after_scheme..]
        .find('/')
        .map_or("", |i| &base[after_scheme + i..])
}

/// The origin — scheme, host and port — of a URL [`validate_base_url`] produced. Compared by the
/// API edge to decide whether an edit is sending the stored token somewhere new (ADR-178 decision 3).
#[must_use]
pub fn origin_of(base: &str) -> &str {
    let path = base_path_of(base);
    &base[..base.len() - path.len()]
}

/// Validate a pasted CA certificate before it is stored (ADR-100 decision 8).
///
/// Checked at the edge and not at sync time on purpose: a PEM that only fails an hour later, in a
/// background task, puts the cause a long way from the paste that caused it.
///
/// 🚨 **Neither `Certificate::from_pem` nor building a client is a validation**, and both were
/// tried here before this version. `from_pem` accepts *any* bytes (`b"not pem at all"` returns
/// `Ok`) because the rustls backend defers parsing; and `ClientBuilder::build()` then succeeds
/// too, because a PEM holding **zero** certificate blocks simply adds zero roots. So the obvious
/// spellings both accept an empty paste and fail an hour later, inside a background sync, as an
/// unexplained TLS error — a validation that validates nothing
/// (`graceful-degradation-ships-inert-features`). The check that works is to **parse the blocks
/// and count them**, which is what `server_cert::validate` already does for the inbound
/// certificate; this reuses its rule rather than adding a third.
pub fn validate_ca_pem(pem: &str) -> Result<(), &'static str> {
    use rustls::pki_types::{pem::PemObject, CertificateDer};

    if pem.trim().is_empty() {
        return Err("ca_cert_pem must not be empty when present");
    }
    // A private key pasted into a certificate field would land in a plaintext column the API
    // returns. Refusing is the only safe answer — silently stripping it leaves the operator
    // believing a key they exposed is still private. Same rule, same helper, as ADR-044's.
    if yagra_base::pem::contains_private_key_block(pem) {
        return Err("ca_cert_pem contains a private key block; paste only the certificate");
    }
    let mut n = 0usize;
    for der in CertificateDer::pem_slice_iter(pem.as_bytes()) {
        let der = der.map_err(|_| "ca_cert_pem is not a valid PEM certificate")?;
        // ⚠️ And `CertificateDer` is still only a byte wrapper — it de-armours the base64 and
        // stops. `-----BEGIN CERTIFICATE-----\nnope\n-----END CERTIFICATE-----` survives all of
        // the above. The X.509 parse is the first step that actually reads the contents, which is
        // why this reaches for `x509-parser` (already a direct dependency, for ADR-044).
        x509_parser::parse_x509_certificate(&der)
            .map_err(|_| "ca_cert_pem is not a valid X.509 certificate")?;
        n += 1;
    }
    if n == 0 {
        return Err("ca_cert_pem contains no certificate");
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// the HTTP client
// ---------------------------------------------------------------------------------------------

/// A NetBox deployment's REST surface, read-only.
///
/// Built per sync rather than held: a server's base URL, token or CA can change between runs, and
/// a cached client would keep using the old one until a restart.
pub struct NetboxClient {
    http: reqwest::Client,
    base: String,
    token: String,
}

/// One page of a NetBox list endpoint. NetBox's paginator is `limit`/`offset` and always reports
/// `count`, so the loop can follow `next` and still know when it is done.
#[derive(Debug, Deserialize)]
struct Page<T> {
    #[allow(dead_code)] // Part of the documented wire shape; kept so the struct reads as the API.
    count: i64,
    next: Option<String>,
    results: Vec<T>,
}

/// A `dcim.Region`. Only the fields the folder tree needs.
#[derive(Debug, Clone, Deserialize)]
pub struct NetboxRegion {
    pub id: i64,
    pub name: String,
    /// Present because the listing is fetched **without** `brief=1`. 🚨 With `brief=1` this field
    /// is absent and every region silently becomes a root.
    #[serde(default)]
    pub parent: Option<NestedRef>,
    /// Depth from the root, supplied by NetBox's MPTT tree. Used to order the upsert so a parent
    /// always exists before its child.
    #[serde(default, rename = "_depth")]
    pub depth: i32,
}

/// A `dcim.Site`.
///
/// The four fields after the geo pair exist only to feed [`SiteIdField`]. They are all
/// `#[serde(default)]` because an older NetBox — or a caller whose permissions hide a field —
/// simply omits them, and a folder tree must not fail to sync over a naming preference.
#[derive(Debug, Clone, Deserialize)]
pub struct NetboxSite {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub region: Option<NestedRef>,
    #[serde(default)]
    pub latitude: Option<f64>,
    #[serde(default)]
    pub longitude: Option<f64>,
    #[serde(default)]
    pub slug: Option<String>,
    /// NetBox's own field for a facility code. **Empty on the first deployment this integration
    /// met**, which is why it is one candidate rather than the answer.
    #[serde(default)]
    pub facility: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// 🚨 Present because the listing is fetched **without** `brief=1`. The brief serializer drops
    /// this map, so a prefix would silently stop appearing while every other check stayed green —
    /// the same trap `parent` sets on [`NetboxRegion`].
    #[serde(default)]
    pub custom_fields: BTreeMap<String, serde_json::Value>,
    /// NetBox's lifecycle choice (`active`, `planned`, `staging`, `decommissioning`, `retired`, or
    /// a value an operator added). Only an `active` site becomes a folder (ADR-100 decision 11).
    #[serde(default)]
    pub status: Option<NetboxChoice>,
    /// NetBox's own IANA zone for the site (`Asia/Tokyo`), or empty. Written to the folder's
    /// `netbox_time_zone`, which decides when the site's notifications are delivered (ADR-226
    /// decision 6). An empty name is stored as nothing, so the folder inherits.
    #[serde(default)]
    pub time_zone: Option<String>,
}

impl NetboxSite {
    /// Whether this site is one the sync turns into a folder (ADR-100 decision 11).
    ///
    /// ⚠️ **A site with no `status` at all counts as active.** Every NetBox this integration has
    /// met sends it, so an absent field means an older server or a token that cannot see it — and
    /// reading that as "inactive" would take the whole tree off the screen over one hidden field.
    /// A site that *is* marked something else is left out, and its folder, if one was already
    /// written, is kept and counted as missing (decision 5), never deleted.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.status.as_ref().is_none_or(|s| s.value == "active")
    }
}

/// NetBox's representation of a choice field — `{"value": "active", "label": "Active"}`. Only the
/// `value` is read: the label is translated and operator-editable, the value is not.
#[derive(Debug, Clone, Deserialize)]
pub struct NetboxChoice {
    pub value: String,
}

/// One custom-field **definition**, from `/api/extras/custom-fields/`.
///
/// ⚠️ **The listing is fetched with no filter argument, on purpose.** NetBox 4.x narrows these by
/// `?object_type=dcim.site` and 3.x by `?content_types=…`; passing the wrong one is not an error,
/// it is silently *no filter at all*. So everything is fetched and narrowed here, where both
/// spellings can be read. Definition counts are single digits in practice, so the whole list is
/// cheap — and being cheap is what lets the version question be answered by reading rather than by
/// guessing which parameter this server wants.
#[derive(Debug, Clone, Deserialize)]
pub struct CustomFieldDef {
    /// The key in a Site's `custom_fields` map.
    pub name: String,
    /// The label NetBox shows a human. Can be empty, in which case the name is the label.
    #[serde(default)]
    pub label: String,
    /// What the value deserialises as — `string`, `integer`, `decimal`, … Decides whether this
    /// field can supply a code at all.
    #[serde(default)]
    pub data_type: String,
    /// 4.x spelling of "which models this applies to" (`["dcim.site"]`).
    #[serde(default)]
    pub object_types: Vec<String>,
    /// 3.x spelling of the same thing.
    #[serde(default)]
    pub content_types: Vec<String>,
}

impl CustomFieldDef {
    /// The `data_type`s whose value can become a folder-name prefix.
    ///
    /// ⚠️ **Only `string` has been seen on real hardware** — the lab defines exactly one custom
    /// field. The other two come from NetBox's documented set. That is precisely why this is an
    /// allow-list and not a deny-list: an unseen spelling is simply not offered, so the failure
    /// mode is "my field is missing from the list" — visible, and a question someone can ask —
    /// rather than a folder named after a serialised object.
    const SCALAR_TYPES: [&'static str; 3] = ["string", "integer", "decimal"];

    /// Does this definition apply to `dcim.site`, in either NetBox's spelling?
    #[must_use]
    pub fn applies_to_site(&self) -> bool {
        self.object_types
            .iter()
            .chain(self.content_types.iter())
            .any(|t| t == "dcim.site")
    }

    /// Can its value be a code?
    #[must_use]
    pub fn is_scalar(&self) -> bool {
        Self::SCALAR_TYPES.contains(&self.data_type.as_str())
    }
}

/// An `ipam.Prefix` — one subnet, and what it is attached to (ADR-100 decision 10).
///
/// 🚨 **NetBox 4.x has no `site` field here.** A prefix is attached through a *generic* foreign
/// key, `scope_type` + `scope_id`, which can point at a Site, a Region, a SiteGroup or a Location.
/// NetBox 3.x had a plain `site`. Both spellings are read, because the same version split already
/// bit this ADR once — `CustomFieldDef`'s `object_types` / `content_types` — and reading only the
/// modern one would return **zero prefixes with no error** on a 3.x server, which is
/// indistinguishable from a NetBox that has none.
///
/// 🚨 Every field here is `#[serde(default)]` for the same reason [`NetboxSite`]'s naming fields
/// are: a prefix a token may only partly see must cost that prefix, never the sync.
#[derive(Debug, Clone, Deserialize)]
pub struct NetboxPrefix {
    #[allow(dead_code)] // Part of the documented wire shape; see the PK note in migration 0104.
    pub id: i64,
    /// The CIDR as NetBox renders it, e.g. `"192.168.1.0/24"`. Validated by PostgreSQL on write,
    /// not here — there is no CIDR parser in this workspace, and adding one to check a value the
    /// store is about to check again would be a second implementation of the same rule.
    pub prefix: String,
    /// NetBox's free-text description. `Option` rather than `#[serde(default)] String` because a
    /// `null` here is a deserialisation error for the latter, and NetBox's own serializer has
    /// emitted `null` for blank text fields in the past.
    #[serde(default)]
    pub description: Option<String>,
    /// 4.x: which *model* this prefix is attached to (`"dcim.site"`).
    #[serde(default)]
    pub scope_type: Option<String>,
    /// 4.x: which object of that model.
    #[serde(default)]
    pub scope_id: Option<i64>,
    /// 3.x: the only attachment a prefix had.
    #[serde(default)]
    pub site: Option<NestedRef>,
}

impl NetboxPrefix {
    /// Which Yagra folder this prefix belongs to, as (kind, NetBox id) — or `None` when it belongs
    /// to nothing Yagra models.
    ///
    /// `None` covers three real cases and they are deliberately not distinguished here: a global
    /// prefix with no scope at all, a scope Yagra has no folder for (`dcim.location`,
    /// `dcim.sitegroup`), and a 4.x row whose `scope_id` is missing. The caller counts them and
    /// logs the reason per row — see `SyncReport::prefixes_skipped`.
    #[must_use]
    pub fn scope(&self) -> Option<(ObjectKind, i64)> {
        if let (Some(t), Some(id)) = (self.scope_type.as_deref(), self.scope_id) {
            // Derived from `ObjectKind::ALL` rather than matched on literals, so a third kind
            // reaches this reader by way of the exhaustive match in `netbox_scope_type`.
            return ObjectKind::ALL
                .iter()
                .copied()
                .find(|k| k.netbox_scope_type() == t)
                .map(|k| (k, id));
        }
        // 3.x. Reached only when `scope_type` is absent, so a 4.x row scoped to something Yagra
        // does not model can never fall through to a stale `site` field.
        self.site.as_ref().map(|s| (ObjectKind::Site, s.id))
    }

    /// The description, with an absent one flattened to the empty string the column stores.
    #[must_use]
    pub fn description(&self) -> &str {
        self.description.as_deref().unwrap_or_default()
    }
}

/// NetBox's nested representation of a foreign key — always at least `{id, name}`.
#[derive(Debug, Clone, Deserialize)]
pub struct NestedRef {
    pub id: i64,
}

/// What `/api/status/` answers.
#[derive(Debug, Clone, Deserialize)]
struct StatusDoc {
    #[serde(rename = "netbox-version")]
    netbox_version: Option<String>,
}

/// The outcome of a connection test, which deliberately distinguishes its two failure modes.
#[derive(Debug, Clone)]
pub struct ProbeResult {
    /// The `netbox-version` from `/api/status/` once the token was accepted.
    pub netbox_version: Option<String>,
    /// The `API-Version` header, which NetBox sends on **every** API response — including the
    /// unauthenticated 403. So this is populated even when the token is wrong, and that is the
    /// whole point: it separates "this is not a NetBox / the URL is wrong" from "the token is
    /// wrong", which a single 403 cannot.
    pub api_version: Option<String>,
    /// `false` when the endpoint answered as NetBox but refused the token.
    pub authenticated: bool,
}

/// What a `403`/`404` on a listing's first page means — see [`NetboxClient::pages`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// The listing is required; being refused it is a failure.
    IsAnError,
    /// The listing is optional; being refused it is the answer "not allowed to look".
    IsAnAnswer,
}

/// The path-and-query of a paginator's `next`, ready to be re-joined to the base we validated.
///
/// 🚨 NetBox builds `next` from **its own configured host**, which need not be the address we
/// reached it on (a reverse proxy, a container hostname, a split-horizon name). Following it
/// verbatim would send the next request — carrying `Authorization: Token …` — to a host
/// [`validate_base_url`] never saw. So only the path and query survive the trip.
///
/// 🚨 **And the base's own path comes off the front** (ADR-178 decision 4), because the result is
/// joined back onto the base. A NetBox under `BASE_PATH=netbox/` writes `next` as
/// `/netbox/api/…`; joined verbatim to `https://h/netbox` that is `/netbox/netbox/api/…`, a 404 on
/// page two. A proxy that strips the prefix instead makes NetBox write `/api/…`, which has no prefix
/// to remove and joins correctly as it is — so the strip happens only on a segment boundary, and
/// only when the prefix is there.
fn relative_target(target: &str, base_path: &str) -> anyhow::Result<String> {
    let rel = if target.starts_with('/') {
        target.to_owned()
    } else {
        let parsed = reqwest::Url::parse(target)
            .map_err(|_| anyhow::anyhow!("netbox returned an unparseable next page"))?;
        match parsed.query() {
            Some(q) => format!("{}?{}", parsed.path(), q),
            None => parsed.path().to_owned(),
        }
    };
    if base_path.is_empty() {
        return Ok(rel);
    }
    match rel.strip_prefix(base_path) {
        Some(rest) if rest.starts_with('/') || rest.starts_with('?') => Ok(rest.to_owned()),
        _ => Ok(rel),
    }
}

impl NetboxClient {
    /// Build a client for one server. `ca_pem`, when present, is trusted **by this client only** —
    /// the process trust store is not modified, and certificate verification is never disabled
    /// (`security.md`; there is deliberately no `danger_accept_invalid_certs` anywhere here).
    pub fn new(base_url: &str, token: &str, ca_pem: Option<&str>) -> anyhow::Result<Self> {
        let base = validate_base_url(base_url)
            .map_err(|e| anyhow::anyhow!("netbox base_url refused: {}", e.message()))?;
        // No redirect following: a 302 is the classic way an allowed base URL becomes a request
        // somewhere else, and `validate_base_url` only ever saw the first hop.
        let mut builder =
            yagra_base::http::builder(REQUEST_TIMEOUT, yagra_base::http::Redirects::None);
        if let Some(pem) = ca_pem {
            let cert = reqwest::Certificate::from_pem(pem.as_bytes())
                .map_err(|_| anyhow::anyhow!("ca_cert_pem is not a valid PEM certificate"))?;
            builder = builder.add_root_certificate(cert);
        }
        Ok(Self {
            http: builder.build()?,
            base,
            token: token.to_owned(),
        })
    }

    /// `GET {base}{path}` with the token attached. The only request builder in this module, so
    /// "read-only" is one line rather than a convention.
    fn get(&self, path_and_query: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}{}", self.base, path_and_query))
            // ⚠️ NetBox's scheme is `Token <t>`, not `Bearer <t>`.
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Token {}", self.token),
            )
            .header(reqwest::header::ACCEPT, "application/json")
    }

    /// Connection test. Answers the operator's two separate questions in one round trip's worth of
    /// vocabulary — see [`ProbeResult`].
    pub async fn probe(&self) -> anyhow::Result<ProbeResult> {
        let resp = self.get("/api/status/").send().await?;
        let api_version = resp
            .headers()
            .get("api-version")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED
            || resp.status() == reqwest::StatusCode::FORBIDDEN
        {
            return Ok(ProbeResult {
                netbox_version: None,
                api_version,
                authenticated: false,
            });
        }
        let resp = resp.error_for_status()?;
        let doc: StatusDoc = resp.json().await?;
        Ok(ProbeResult {
            netbox_version: doc.netbox_version,
            api_version,
            authenticated: true,
        })
    }

    /// Walk every page of a list endpoint.
    ///
    /// 🚨 `path` must not carry `brief=1`; see the module header. The loop follows `next` rather
    /// than computing offsets, because NetBox already encodes its own paging state there and a
    /// second implementation of the arithmetic is a second thing to get wrong.
    async fn fetch_all<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> anyhow::Result<Vec<T>> {
        self.pages(path, Refusal::IsAnError)
            .await?
            .ok_or_else(|| anyhow::anyhow!("netbox listing {path} was refused"))
    }

    /// The one pagination loop (ADR-184): the first page, then every `next` NetBox hands back,
    /// re-joined to the base we validated through [`relative_target`] and bounded by [`MAX_PAGES`].
    ///
    /// `first_refusal` is the only thing the two listings disagreed on: whether a `403`/`404` on the
    /// **first** page is an error or the answer "this token may not read this". A refusal on a
    /// later page is always an error — the listing was readable a moment ago, so a half-read one
    /// must not pass for the whole.
    ///
    /// The first request is the caller's own path, which has no base prefix to strip, so it is sent
    /// as it is rather than through [`relative_target`].
    async fn pages<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        first_refusal: Refusal,
    ) -> anyhow::Result<Option<Vec<T>>> {
        let first = self
            .get(&format!("{path}?limit={PAGE_LIMIT}"))
            .send()
            .await?;
        if first_refusal == Refusal::IsAnAnswer
            && matches!(
                first.status(),
                reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND
            )
        {
            return Ok(None);
        }
        let page: Page<T> = first.error_for_status()?.json().await?;
        let mut out = page.results;
        let mut next = page.next;
        let mut pages = 1u32;
        while let Some(target) = next {
            pages += 1;
            if pages > MAX_PAGES {
                anyhow::bail!("netbox listing {path} exceeded {MAX_PAGES} pages");
            }
            let page: Page<T> = self
                .get(&relative_target(&target, base_path_of(&self.base))?)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            out.extend(page.results);
            next = page.next;
        }
        Ok(Some(out))
    }

    /// Every region, ordered shallowest-first so a parent is always written before its child.
    pub async fn regions(&self) -> anyhow::Result<Vec<NetboxRegion>> {
        let mut rows: Vec<NetboxRegion> = self.fetch_all("/api/dcim/regions/").await?;
        rows.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.id.cmp(&b.id)));
        Ok(rows)
    }

    /// Every site.
    pub async fn sites(&self) -> anyhow::Result<Vec<NetboxSite>> {
        self.fetch_all("/api/dcim/sites/").await
    }

    /// Every IP prefix, or `None` when this token may not read them.
    ///
    /// 🚨 **Optional on purpose, and this is the load-bearing half.** `ipam.view_prefix` is a
    /// separate object permission from `dcim.view_site`, so a token that has synced the folder
    /// tree for months may be refused here. Fetched with `fetch_all`, a `403` would abort the
    /// whole sync and **the folder tree would stop updating over a feature the operator never
    /// asked for**. `None` instead means "left alone": no prefix is written, and — critically —
    /// no stored prefix is swept away either, so losing the permission does not silently empty
    /// every site's target list.
    ///
    /// ⚠️ No `brief=1`: the brief serializer drops `scope`, which is the whole attachment.
    pub async fn prefixes(&self) -> anyhow::Result<Option<Vec<NetboxPrefix>>> {
        self.fetch_all_optional("/api/ipam/prefixes/").await
    }

    /// [`Self::fetch_all`], except that a **refusal is an answer** rather than an error.
    ///
    /// A `403` on a listing means "this token may not read this collection"; a `404` means the
    /// collection is not exposed at all. For an *optional* listing both are information the caller
    /// wants, not a failure that should abort what it was doing. Every other status still goes
    /// through `error_for_status`.
    async fn fetch_all_optional<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> anyhow::Result<Option<Vec<T>>> {
        self.pages(path, Refusal::IsAnAnswer).await
    }

    /// The custom-field definitions that apply to `dcim.site` and could supply a site code.
    ///
    /// 🚨 **`Ok(None)` and `Ok(Some(vec![]))` mean different things, and collapsing them is the
    /// defect this signature exists to prevent.** `/api/extras/custom-fields/` needs the
    /// `extras.view_customfield` object permission, so a perfectly good token can be refused it.
    /// If both cases came back as an empty list, an operator would read *"this NetBox has no
    /// custom fields"* and never look for the type-it-in box. `None` = we were not allowed to
    /// look; `Some(empty)` = we looked, and there are none. **This is the same split, for the same
    /// reason, as [`ProbeResult`]'s `reachable` / `authenticated`** — the second time in one ADR
    /// that one status code had to be taken apart before it could be shown to a person.
    pub async fn site_custom_fields(&self) -> anyhow::Result<Option<Vec<CustomFieldDef>>> {
        let Some(all) = self
            .fetch_all_optional::<CustomFieldDef>("/api/extras/custom-fields/")
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(
            all.into_iter()
                .filter(|d| d.applies_to_site() && d.is_scalar())
                .collect(),
        ))
    }
}

// ---------------------------------------------------------------------------------------------
// persistence
// ---------------------------------------------------------------------------------------------

/// A configured NetBox deployment.
#[derive(Debug, Clone)]
pub struct NetboxServer {
    pub id: Uuid,
    pub name: String,
    pub base_url: String,
    pub credential_id: Uuid,
    pub ca_cert_pem: Option<String>,
    pub enabled: bool,
    pub sync_interval_secs: i32,
    /// Which NetBox field prefixes a Site's folder name, encoded as [`SiteIdField`] stores it.
    /// `None` — the default — means no prefix.
    pub site_id_field: Option<String>,
    pub api_version: Option<String>,
    pub last_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_sync_ok: Option<bool>,
    pub last_sync_error: Option<String>,
    /// When "Sync now" asked for a run that has not finished yet (ADR-172 decision 1). `None` when
    /// nothing is asked for.
    pub sync_requested_at: Option<chrono::DateTime<chrono::Utc>>,
    /// When the run in flight began. `None` when no run is going.
    pub sync_started_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Sites the last successful run saw, and how many of them had no usable Site ID. Kept on the
    /// row because the response that used to carry them is gone now that a run is a request.
    pub last_sync_sites: Option<i32>,
    pub last_sync_sites_without_site_id: Option<i32>,
}

impl NetboxServer {
    /// The column list every read projects. One constant so a reader and a writer cannot name
    /// different sets — the `alert_history` shape, where a dropped column compiles and then fails
    /// at `try_get` in production.
    const COLUMNS: &'static str = "id, name, base_url, credential_id, ca_cert_pem, enabled, \
                                   sync_interval_secs, site_id_field, api_version, last_sync_at, \
                                   last_sync_ok, last_sync_error, sync_requested_at, \
                                   sync_started_at, last_sync_sites, \
                                   last_sync_sites_without_site_id";

    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            base_url: row.try_get("base_url")?,
            credential_id: row.try_get("credential_id")?,
            ca_cert_pem: row.try_get("ca_cert_pem")?,
            enabled: row.try_get("enabled")?,
            sync_interval_secs: row.try_get("sync_interval_secs")?,
            site_id_field: row.try_get("site_id_field")?,
            api_version: row.try_get("api_version")?,
            last_sync_at: row.try_get("last_sync_at")?,
            last_sync_ok: row.try_get("last_sync_ok")?,
            last_sync_error: row.try_get("last_sync_error")?,
            sync_requested_at: row.try_get("sync_requested_at")?,
            sync_started_at: row.try_get("sync_started_at")?,
            last_sync_sites: row.try_get("last_sync_sites")?,
            last_sync_sites_without_site_id: row.try_get("last_sync_sites_without_site_id")?,
        })
    }

    /// How often this server should sync.
    ///
    /// Two guards, and they answer different questions. A **non-positive** stored value is a
    /// corrupt row rather than a request to sync constantly, so it falls back to the column's own
    /// `DEFAULT` — the failure mode of bad data is then "the usual cadence", never "hammer someone
    /// else's NetBox". A **small positive** value is a deliberate choice, so it is honoured down to
    /// [`MIN_SYNC_INTERVAL`] and floored there.
    ///
    /// ⚠️ The first version wrote this as one `unwrap_or(3600).max(MIN)`, which reads as a floor
    /// and is not one: `u64::try_from(-5)` fails, so a negative became 3600 while the doc claimed
    /// it became the floor. Two rules, two lines.
    #[must_use]
    pub fn interval(&self) -> Duration {
        let secs = match u64::try_from(self.sync_interval_secs) {
            Ok(0) | Err(_) => DEFAULT_SYNC_INTERVAL_SECS,
            Ok(n) => n,
        };
        Duration::from_secs(secs).max(MIN_SYNC_INTERVAL)
    }

    /// The configured prefix source, when the stored value is one this binary understands.
    ///
    /// A value it cannot read degrades to **no prefix** rather than failing the sync. The value is
    /// validated at the API edge, so anything unreadable arrived from a newer version or a hand
    /// edit — and refusing to mirror the whole tree over a naming preference is the wrong trade.
    #[must_use]
    pub fn site_id(&self) -> Option<SiteIdField> {
        self.site_id_field.as_deref().and_then(SiteIdField::parse)
    }
}

/// `netbox_servers` + `netbox_groups`, and the `node_groups` upsert a sync performs.
pub struct NetboxRepo {
    pool: PgPool,
}

/// What an edit changes about a configured server.
///
/// A struct rather than a parameter list because the fields are near-identical types in a row, and
/// because [`Self::ca_cert_pem`] is three-state — the one field a caller can get subtly wrong.
pub struct ServerUpdate<'a> {
    pub name: &'a str,
    pub base_url: &'a str,
    pub credential_id: Uuid,
    /// Three-state, like `GroupRepo::update`'s pool: outer `None` leaves the column alone,
    /// `Some(None)` clears it, `Some(Some(p))` sets it.
    ///
    /// ⚠️ Without the middle state there is no way to remove a pasted CA short of deleting the
    /// server, and without the outer one every unrelated settings save would silently drop it.
    pub ca_cert_pem: Option<Option<&'a str>>,
    pub enabled: bool,
    pub sync_interval_secs: i32,
    /// Two-state, unlike [`Self::ca_cert_pem`]: the form holds this value, so it round-trips and
    /// `None` can simply mean "no prefix". `ca_cert_pem` needs a third state only because the
    /// browser never holds the certificate it is preserving.
    pub site_id_field: Option<&'a str>,
}

/// What one sync did, for the log line and the API response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub regions: usize,
    pub sites: usize,
    /// Folders whose `netbox_groups` row was not refreshed by this run — i.e. the object is gone
    /// from NetBox. **Counted, never deleted** (decision 5).
    pub missing: usize,
    /// Sites whose configured [`SiteIdField`] held nothing usable, so the folder kept NetBox's
    /// bare name. **Zero when no field is configured** — nothing was asked for, so nothing is
    /// missing.
    ///
    /// 🚨 This exists because choosing the wrong field is otherwise indistinguishable from the
    /// feature not working: every name simply stays as it was, and no error is raised anywhere.
    /// The count is what turns "nothing happened" into "2 of 2 sites have no Site ID" — a sentence
    /// an operator can act on. A feature that ships inert while every signal reads success is this
    /// repository's most repeated failure shape.
    pub sites_without_site_id: usize,
    /// Sites NetBox returned whose status is not `active`, and so became no folder (ADR-100
    /// decision 11). **Not** in `sites`, which counts only what was written.
    ///
    /// ⚠️ Only the completion log carries it. Without it, "NetBox has 40 sites and Yagra shows 12"
    /// reads the same as a sync that silently dropped 28.
    pub sites_inactive: usize,
    /// Whether this token was allowed to read `/api/ipam/prefixes/` at all.
    ///
    /// 🚨 `false` means **refused**, not "there are none" — and no prefix was written *or swept*
    /// on this run. Collapsing the two would tell an operator whose token lacks `ipam.view_prefix`
    /// that their NetBox has no prefixes, which is a sentence they cannot act on. This is the
    /// third time in this one ADR that a single status code had to be taken apart before it could
    /// be shown to a person (`ProbeResult`'s reachable/authenticated, `site_custom_fields`'
    /// `Option`, and now this).
    pub prefixes_readable: bool,
    /// NetBox prefix rows accepted and written against a folder.
    ///
    /// ⚠️ Counts *rows from NetBox*, not rows in the table: two prefixes with the same CIDR at one
    /// site (NetBox permits it when the VRFs differ) collapse into a single stored row, by the
    /// primary key migration 0104 chose.
    pub prefixes: usize,
    /// Prefix rows that reached no folder: scoped to something Yagra has no folder for
    /// (`dcim.location`, `dcim.sitegroup`), scoped to an object this run did not see, or refused
    /// by PostgreSQL as not an address. **Not** a prefix of an inactive site — that is
    /// `prefixes_inactive_site`, because it is a choice rather than a problem.
    ///
    /// 🚨 Same reason as `sites_without_site_id`: without a count, "this site has no prefixes"
    /// reads identically whether NetBox has none or whether every one of them was dropped. The
    /// per-row reason goes to `tracing::warn!`; the number is what makes someone go and read it.
    pub prefixes_skipped: usize,
    /// Prefix rows scoped to a site this run saw and did not sync because it is not active
    /// (decision 11). Kept apart from `prefixes_skipped` so a deliberate status filter neither
    /// warns on every sync nor reads like a site the token cannot see. Log only, like
    /// `sites_inactive`.
    pub prefixes_inactive_site: usize,
    /// Folders this run created or changed. Zero on a sync of an unchanged NetBox, which is what
    /// lets the config generation stay put when nothing moved (ADR-178 decision 7).
    pub folders_changed: usize,
    /// The database's clock **at the moment the run began**, before a single row was written.
    ///
    /// 🚨 This has to be the *start* and not the finish, and getting it wrong is not subtle — it
    /// marks the whole tree as deleted. Every `last_seen_at` a run writes is necessarily *earlier*
    /// than the moment that run ends, so storing the finish time makes `last_seen_at <
    /// last_sync_at` true for every row the sync just refreshed. Measured: 5 of 5 folders reported
    /// missing immediately after a fully successful sync.
    ///
    /// 🚨 **It is also what every row the run refreshes is stamped with**, not a fresh `now()`. A
    /// row stamped with the time it was written is later than the start only while the clock
    /// never steps back, and a database host's clock does: measured in the test container, 18
    /// backward steps in nine minutes, the worst 2.09 s. One such step between the start and a
    /// write made the run's own sweep delete the prefix it had just stored (three tests failed
    /// that way, about one run in fifty). Stamped with the start, a refreshed row is never
    /// older than the run that refreshed it.
    ///
    /// 🚨 **And it is later than every stamp an earlier run of this server left**, even when the
    /// clock reads earlier ([`NetboxRepo::run_start`]). Otherwise a step back between two runs
    /// makes the second one's sweep and "missing" mark miss the rows the first one stamped.
    pub started_at: chrono::DateTime<chrono::Utc>,
}

impl NetboxRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Every configured server, newest last.
    pub async fn list(&self) -> anyhow::Result<Vec<NetboxServer>> {
        let sql = format!(
            "SELECT {} FROM netbox_servers ORDER BY created_at",
            NetboxServer::COLUMNS
        );
        let rows = sqlx::query(&sql).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(NetboxServer::from_row)
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// One server by id.
    pub async fn get(&self, id: Uuid) -> anyhow::Result<Option<NetboxServer>> {
        let sql = format!(
            "SELECT {} FROM netbox_servers WHERE id = $1",
            NetboxServer::COLUMNS
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref()
            .map(NetboxServer::from_row)
            .transpose()
            .map_err(Into::into)
    }

    /// Register a server. The caller has already validated `base_url` and `ca_cert_pem`.
    pub async fn create(
        &self,
        name: &str,
        base_url: &str,
        credential_id: Uuid,
        ca_cert_pem: Option<&str>,
        sync_interval_secs: i32,
        site_id_field: Option<&str>,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO netbox_servers \
             (id, name, base_url, credential_id, ca_cert_pem, sync_interval_secs, site_id_field) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(name)
        .bind(base_url)
        .bind(credential_id)
        .bind(ca_cert_pem)
        .bind(sync_interval_secs)
        .bind(site_id_field)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Update a server's settings.
    ///
    /// Takes a [`ServerUpdate`] rather than eight positional arguments: two `&str`s, a `Uuid` and a
    /// `bool` next to each other are four chances to swap a pair with no compile error, and the
    /// `Option<Option<&str>>` in the middle is the one a caller is most likely to get backwards.
    ///
    /// 🚨 **Pausing drops a pending "Sync now"** (ADR-178 decision 5). The loop never runs a paused
    /// server, so a request left on one was never answered and never cleared: the row read
    /// "requested" and the page re-read itself every five seconds for as long as it stayed open.
    /// The in-flight mark is left alone — the run it belongs to clears it when it ends.
    pub async fn update(&self, id: Uuid, u: ServerUpdate<'_>) -> anyhow::Result<bool> {
        let ServerUpdate {
            name,
            base_url,
            credential_id,
            ca_cert_pem,
            enabled,
            sync_interval_secs,
            site_id_field,
        } = u;
        let res = sqlx::query(
            "UPDATE netbox_servers SET name = $2, base_url = $3, credential_id = $4, \
                    ca_cert_pem = CASE WHEN $5 THEN $6 ELSE ca_cert_pem END, \
                    enabled = $7, sync_interval_secs = $8, site_id_field = $9, \
                    sync_requested_at = CASE WHEN $7 THEN sync_requested_at ELSE NULL END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(name)
        .bind(base_url)
        .bind(credential_id)
        .bind(ca_cert_pem.is_some())
        .bind(ca_cert_pem.flatten())
        .bind(enabled)
        .bind(sync_interval_secs)
        .bind(site_id_field)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Forget a server. `netbox_groups` cascades; **the folders it created stay**, which is
    /// decision 5 applied to the server itself — disconnecting an integration must not restructure
    /// the monitoring tree. They simply become hand-maintained folders.
    pub async fn delete(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM netbox_servers WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// When a run of this server starts: read before the first write, stamped on every row the run
    /// refreshes as `last_seen_at`, and stored as `last_sync_at` when it succeeds.
    ///
    /// The *database's* clock and not the process's, so every run's stamp comes from one clock
    /// rather than from whichever core happened to run it. 🚨 **But never earlier than a
    /// microsecond past any stamp this server already holds.** One clock still steps back
    /// (measured: up to 2.09 s in the test container), and the sweep and the "missing" mark both
    /// ask whether a row is older than the run — so each run's start must come after every
    /// earlier run's, whatever the clock says ([`SyncReport::started_at`]).
    async fn run_start(&self, server_id: Uuid) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
        Ok(sqlx::query_scalar(
            "SELECT greatest(now(), \
               (SELECT max(last_seen_at) FROM netbox_groups WHERE server_id = $1) \
                 + interval '1 microsecond', \
               (SELECT max(last_seen_at) FROM node_group_prefixes WHERE netbox_server_id = $1) \
                 + interval '1 microsecond', \
               (SELECT last_sync_at FROM netbox_servers WHERE id = $1) \
                 + interval '1 microsecond')",
        )
        .bind(server_id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Record a **successful** sync. `at` is the run's start ([`SyncReport::started_at`]).
    ///
    /// 🚨 There is deliberately no way to record a failure through this method, and no `ok` flag
    /// anywhere that could be passed `false` with a timestamp. The invariant — `last_sync_at`
    /// advances only on a full success — is therefore held up by the type signature rather than by
    /// a `CASE WHEN` and a comment, which is what the first version had.
    ///
    /// The run's Site ID counts go on the row with it (ADR-172 decision 1): once "Sync now" answers 202
    /// the row is the only place the page can read them from.
    pub async fn record_success(
        &self,
        id: Uuid,
        report: &SyncReport,
        api_version: Option<&str>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE netbox_servers SET last_sync_at = $2, last_sync_ok = TRUE, \
                    last_sync_error = NULL, api_version = COALESCE($3, api_version), \
                    last_sync_sites = $4, last_sync_sites_without_site_id = $5 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(report.started_at)
        .bind(api_version)
        .bind(i32::try_from(report.sites).unwrap_or(i32::MAX))
        .bind(i32::try_from(report.sites_without_site_id).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ask for a run now (ADR-172 decision 1). Returns `false` when there is no such server.
    ///
    /// `COALESCE`: a second press while the first is still waiting or running keeps the first
    /// time, so it is the same request rather than a second run queued behind it.
    ///
    /// 🚨 A press while a run is in flight is stamped **after that run's start**, whatever the
    /// clock reads (ADR-178 decision 8). [`Self::finish_sync`] clears a request no later than the
    /// start, and a clock that stepped back since the start would make a press the run never
    /// saw look answered — and drop it.
    pub async fn request_sync(&self, id: Uuid) -> anyhow::Result<bool> {
        let res = sqlx::query(
            "UPDATE netbox_servers SET sync_requested_at = COALESCE(sync_requested_at, \
               greatest(now(), sync_started_at + interval '1 microsecond')) \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Mark a run as started, and return the database's time for it — the moment
    /// [`Self::finish_sync`] compares the request against.
    async fn start_sync(&self, id: Uuid) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
        Ok(sqlx::query_scalar(
            "UPDATE netbox_servers SET sync_started_at = now() WHERE id = $1 \
             RETURNING sync_started_at",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?)
    }

    /// End a run, however it ended: clear the in-flight mark, and the request **only if it was
    /// made before this run started**.
    ///
    /// 🚨 A press during a scheduled run arrives after that run read NetBox, so the run cannot have
    /// answered it; clearing it anyway would drop a request the operator is still waiting on. A
    /// press during a *requested* run leaves the timestamp where it was (`COALESCE` in
    /// [`Self::request_sync`]), so it is older than the start and is answered by this run.
    async fn finish_sync(
        &self,
        id: Uuid,
        started: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE netbox_servers SET sync_started_at = NULL, \
                    sync_requested_at = CASE WHEN sync_requested_at <= $2 THEN NULL \
                                             ELSE sync_requested_at END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(started)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forget every in-flight mark. Called once when the leader's loop starts: a run never outlives
    /// the process running it, so any mark found then belongs to a core that died mid-run. The
    /// requests stay — the loop runs them.
    pub async fn clear_started(&self) -> anyhow::Result<u64> {
        let res = sqlx::query(
            "UPDATE netbox_servers SET sync_started_at = NULL WHERE sync_started_at IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    /// Record a **failed** sync: the reason, and nothing else.
    ///
    /// `last_sync_at` is untouched, so the previous successful run stays the reference the
    /// "missing from NetBox" mark is measured against. `api_version` is likewise left alone — a
    /// failure must not erase what the last success learned.
    pub async fn record_failure(&self, id: Uuid, error: &str) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE netbox_servers SET last_sync_ok = FALSE, last_sync_error = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Upsert one NetBox object's folder, and the mapping row that records who owns it.
    ///
    /// 🚨 The `DO UPDATE SET` names exactly the columns NetBox owns. **`pool` must never be
    /// added** — that is decision 2's entire content, and a sync that overwrote it would silently
    /// undo an operator's poller placement on every cycle.
    ///
    /// `sort_order` is seeded from the caller's `order` **on the insert only** (ADR-162 decision 7)
    /// so a folder a sync creates lands name-ordered rather than at the `DEFAULT 0`. It is not in
    /// the `DO UPDATE SET`: the scope is one sequence shared with the folder's nodes, so rewriting
    /// it every cycle would move every synced folder above every node — and it would overwrite an
    /// order the operator arranged here, which is the more recent statement of intent.
    ///
    /// Returns whether the folder was **created or changed** — the `WHERE … IS DISTINCT FROM` makes
    /// an identical row a no-op, so an hourly sync of an unchanged NetBox writes nothing to
    /// `node_groups`. A change bumps the config generation at once (ADR-178 decision 7): the scope
    /// resolver's folder-tree cache (`GroupRepo::cached_edges`) and the alert-config rebuild both
    /// key on it, and before this a site NetBox added stayed invisible to a scoped caller until
    /// some unrelated API write happened to bump it. Bumped here rather than at the end of the
    /// sync, because a run that fails after this folder would never reach the end — and the next
    /// run finds the row already as NetBox has it, changes nothing, and would never bump either
    /// (the trap ADR-164 decision 38 records for the Meraki sync).
    #[allow(clippy::too_many_arguments)] // A parameter struct here would be one shape used once.
    async fn upsert_group(
        &self,
        server_id: Uuid,
        kind: ObjectKind,
        object_id: i64,
        name: &str,
        parent: Option<Uuid>,
        latitude: Option<f64>,
        longitude: Option<f64>,
        time_zone: Option<&str>,
        order: f64,
        seen_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<bool> {
        let group_id = kind.group_id(server_id, object_id);
        let mut tx = self.pool.begin().await?;
        // 🚨 **`sort_order` is set when the folder is CREATED and never again** (ADR-162 decision 7).
        // This used to be in the `DO UPDATE SET`, on the argument that a Yagra column should not
        // depend on insertion history — so every sync rewrote the folder's position from NetBox's
        // name order. That was already a hand-arranged order being overwritten; since ADR-162 it is
        // worse, because the position a sync writes is an index among *folders* and the scope is
        // one sequence shared with the nodes, so every sync would fling the synced folders above
        // every node. The cost of taking it out is that re-ordering sites in NetBox no longer
        // reaches Yagra — chosen deliberately: what the operator arranged here is the more recent
        // statement of intent.
        let written = sqlx::query(
            "INSERT INTO node_groups \
               (id, name, group_type, parent_id, sort_order, latitude, longitude, \
                netbox_time_zone) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (id) DO UPDATE SET \
               name = EXCLUDED.name, \
               group_type = EXCLUDED.group_type, \
               parent_id = EXCLUDED.parent_id, \
               latitude = EXCLUDED.latitude, \
               longitude = EXCLUDED.longitude, \
               netbox_time_zone = EXCLUDED.netbox_time_zone \
             WHERE (node_groups.name, node_groups.group_type, node_groups.parent_id, \
                    node_groups.latitude, node_groups.longitude, node_groups.netbox_time_zone) \
                   IS DISTINCT FROM \
                   (EXCLUDED.name, EXCLUDED.group_type, EXCLUDED.parent_id, \
                    EXCLUDED.latitude, EXCLUDED.longitude, EXCLUDED.netbox_time_zone)",
        )
        .bind(group_id)
        .bind(name)
        .bind(kind.group_type().key())
        .bind(parent)
        .bind(order)
        .bind(latitude)
        .bind(longitude)
        .bind(time_zone)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        sqlx::query(
            "INSERT INTO netbox_groups (server_id, object_kind, object_id, group_id, last_seen_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (server_id, object_kind, object_id) DO UPDATE SET \
               group_id = EXCLUDED.group_id, last_seen_at = EXCLUDED.last_seen_at",
        )
        .bind(server_id)
        .bind(kind.as_str())
        .bind(object_id)
        .bind(group_id)
        .bind(seen_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if written {
            yagra_base::config_gen::bump();
        }
        Ok(written)
    }

    /// Attach one prefix to one folder.
    ///
    /// ⚠️ **`network($2::inet)::cidr`, never `$2::cidr`.** A direct cast to `cidr` *rejects* a
    /// value with host bits set (`192.168.1.5/24` is an error), while `network()` canonicalises
    /// it to `192.168.1.0/24`. What is left refused is a string that is not an address at all —
    /// which is the check this column exists to perform, since the workspace has no Rust CIDR
    /// parser to perform it earlier.
    ///
    /// ⚠️ **One statement, no transaction, and the caller does not `?` on the error.** A single
    /// unparseable prefix must cost that prefix and nothing else; wrapped in the sync's own
    /// transaction it would abort every write after it.
    ///
    /// 🚨 **A hand-made row with the same CIDR is left exactly as it is** (ADR-178 decision 1) — the
    /// `WHERE` on the `DO UPDATE`. Without it the sync took the row over: `netbox_server_id` set,
    /// the operator's description replaced, and the row swept away the day NetBox stopped listing
    /// it. `GroupRepo::set_manual_prefixes` already refused the opposite direction (`DO NOTHING`);
    /// this is the same rule from the other side. The range is on the folder either way, so the
    /// caller still counts it as stored.
    async fn upsert_prefix(
        &self,
        server_id: Uuid,
        group_id: Uuid,
        prefix: &str,
        description: &str,
        seen_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO node_group_prefixes \
               (group_id, prefix, description, netbox_server_id, last_seen_at) \
             VALUES ($1, network($2::inet)::cidr, $3, $4, $5) \
             ON CONFLICT (group_id, prefix) DO UPDATE SET \
               description = EXCLUDED.description, \
               netbox_server_id = EXCLUDED.netbox_server_id, \
               last_seen_at = EXCLUDED.last_seen_at \
             WHERE node_group_prefixes.netbox_server_id IS NOT NULL",
        )
        .bind(group_id)
        .bind(prefix)
        .bind(description)
        .bind(server_id)
        .bind(seen_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drop this server's prefixes that the run beginning at `started` did not refresh.
    ///
    /// **Deletion is synchronized here, and decision 5 does not apply** — see migration 0104's
    /// header. Scoped by `netbox_server_id` so two configured NetBox deployments cannot sweep
    /// each other's rows, and never called at all when the prefix listing was refused.
    async fn delete_stale_prefixes(
        &self,
        server_id: Uuid,
        started: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<u64> {
        let r = sqlx::query(
            "DELETE FROM node_group_prefixes \
             WHERE netbox_server_id = $1 AND last_seen_at < $2",
        )
        .bind(server_id)
        .bind(started)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    /// How many of this server's folders were not refreshed by the run that just finished.
    ///
    /// Derived by comparing against `last_sync_at`, which is why that column may only advance on a
    /// full success: after a failed run every row would look stale.
    pub async fn count_missing(&self, server_id: Uuid) -> anyhow::Result<usize> {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM netbox_groups g \
             JOIN netbox_servers s ON s.id = g.server_id \
             WHERE g.server_id = $1 AND s.last_sync_at IS NOT NULL \
               AND g.last_seen_at < s.last_sync_at",
        )
        .bind(server_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

// ---------------------------------------------------------------------------------------------
// the sync
// ---------------------------------------------------------------------------------------------

/// Resolve a server's sealed API token. `None` on any failure (missing / wrong kind / unparsable);
/// the caller then skips the sync. Mirrors `meraki::resolve_meraki_key`, and like it the token is
/// never logged.
pub async fn resolve_netbox_token(creds: &CredentialStore, credential_id: Uuid) -> Option<String> {
    match creds.open(credential_id).await {
        Ok(Some((kind, secret))) if kind == KIND_NETBOX_TOKEN => {
            NetboxTokenSecret::parse(&secret).ok().map(|s| s.token)
        }
        Ok(Some(_)) => {
            tracing::warn!("netbox server credential is not a netbox_token kind");
            None
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(error = %e, "failed to open netbox credential");
            None
        }
    }
}

/// Pull one server's region tree and sites into `node_groups`, once.
///
/// Fetch here, decide in [`apply`]. The split is what lets the whole of the interesting half — the
/// ordering, the parenting, the idempotence, the columns that must not be written — be tested
/// against a real database with no HTTP server anywhere (ADR-111's lesson: the code that decides
/// something needs a seam, or its tests can only ever be about the transport).
pub async fn sync_once(
    repo: &NetboxRepo,
    client: &NetboxClient,
    server_id: Uuid,
    site_id: Option<&SiteIdField>,
) -> anyhow::Result<SyncReport> {
    let regions = client.regions().await?;
    let sites = client.sites().await?;
    // `Option`, not `Vec`: see `NetboxClient::prefixes`. A token refused `ipam.view_prefix` must
    // still sync the folder tree.
    let prefixes = client.prefixes().await?;
    apply(
        repo,
        server_id,
        &regions,
        &sites,
        prefixes.as_deref(),
        site_id,
    )
    .await
}

/// Write a fetched region tree and site list into `node_groups`.
///
/// Idempotent: every id is derived, so running it twice writes the same rows. The order is fixed —
/// regions shallowest-first (so `parent_id` always resolves), then sites (whose parent is a region
/// that now exists).
///
/// ⚠️ Takes `regions` **already ordered by depth** ([`NetboxClient::regions`] sorts). Handed an
/// arbitrary order it will fail on the foreign key rather than silently mis-parent, which is the
/// preferable failure — but it is not resorted here, because doing so in two places is how the two
/// would eventually disagree.
///
/// `prefixes` is `None` when the listing was refused, which is **not** the same as an empty slice:
/// `None` writes nothing and sweeps nothing, `Some(&[])` sweeps every stored prefix away because
/// NetBox now claims none.
pub async fn apply(
    repo: &NetboxRepo,
    server_id: Uuid,
    regions: &[NetboxRegion],
    sites: &[NetboxSite],
    prefixes: Option<&[NetboxPrefix]>,
    site_id: Option<&SiteIdField>,
) -> anyhow::Result<SyncReport> {
    // 🚨 Before the first write. See `SyncReport::started_at` for what goes wrong otherwise.
    let started_at = repo.run_start(server_id).await?;

    // Only an active site becomes a folder (decision 11). Split here, before anything else reads
    // the list, so the names, the sibling order, the Site-ID count and the prefix guard below all
    // agree on one set: a prefix scoped to a planned site is counted apart from a real skip
    // (`prefixes_inactive_site`), and a folder written before the site was retired is left to
    // `count_missing`, never deleted.
    let (sites, inactive): (Vec<&NetboxSite>, Vec<&NetboxSite>) =
        sites.iter().partition(|s| s.is_active());
    for s in &inactive {
        tracing::debug!(
            site = s.id,
            status = s.status.as_ref().map_or("", |c| c.value.as_str()),
            "netbox site is not active; not synced as a folder"
        );
    }
    let sites_inactive = inactive.len();
    let inactive_sites: std::collections::HashSet<i64> = inactive.iter().map(|s| s.id).collect();

    // Which region ids this server actually returned. A site whose region is filtered out of the
    // caller's view (NetBox permissions) must land at the root rather than pointing at a folder
    // that was never written — a dangling `parent_id` is a foreign-key error that would fail the
    // whole sync over one object.
    let known: std::collections::HashSet<i64> = regions.iter().map(|r| r.id).collect();
    let mut folders_changed = 0usize;

    // Siblings are ordered by name so the tree does not depend on NetBox's id order. Built per
    // parent, which is the scope `sort_order` is compared within.
    let mut region_order: BTreeMap<Option<i64>, Vec<(String, i64)>> = BTreeMap::new();
    for r in regions {
        region_order
            .entry(r.parent.as_ref().map(|p| p.id))
            .or_default()
            .push((r.name.clone(), r.id));
    }
    for v in region_order.values_mut() {
        v.sort();
    }
    let order_of =
        |map: &BTreeMap<Option<i64>, Vec<(String, i64)>>, parent: Option<i64>, id: i64| {
            map.get(&parent)
                .and_then(|v| v.iter().position(|(_, i)| *i == id))
                .map_or(0.0, |p| p as f64)
        };

    for r in regions {
        let parent_netbox = r.parent.as_ref().map(|p| p.id);
        // A parent NetBox refused to show us is treated as absent, for the reason above.
        let parent = parent_netbox
            .filter(|p| known.contains(p))
            .map(|p| region_group_id(server_id, p));
        if repo
            .upsert_group(
                server_id,
                ObjectKind::Region,
                r.id,
                &r.name,
                parent,
                None,
                None,
                // A region has no zone of its own in NetBox.
                None,
                order_of(&region_order, parent_netbox, r.id),
                started_at,
            )
            .await?
        {
            folders_changed += 1;
        }
    }

    // The name each Site's folder gets, computed once. It is needed twice — to order siblings and
    // to write the row — and computing it in both places is how the order and the name would
    // eventually come to disagree.
    let site_names: Vec<String> = sites.iter().map(|s| site_folder_name(site_id, s)).collect();
    // Counted from the same values the names were built from, rather than re-derived afterwards.
    let sites_without_site_id = match site_id {
        Some(f) => sites.iter().filter(|s| f.value_of(s).is_none()).count(),
        None => 0,
    };

    // Siblings are ordered by the name that will actually be **displayed**, prefix included: once
    // a code means something, code order is the order a person is looking for. `sort_order` is
    // Yagra's own column (decision 2), so deciding it from the rendered name is not an ownership
    // violation.
    let mut site_order: BTreeMap<Option<i64>, Vec<(String, i64)>> = BTreeMap::new();
    for (s, name) in sites.iter().zip(&site_names) {
        site_order
            .entry(s.region.as_ref().map(|r| r.id))
            .or_default()
            .push((name.clone(), s.id));
    }
    for v in site_order.values_mut() {
        v.sort();
    }

    for (s, name) in sites.iter().zip(&site_names) {
        let region_netbox = s.region.as_ref().map(|r| r.id);
        let parent = region_netbox
            .filter(|r| known.contains(r))
            .map(|r| region_group_id(server_id, r));
        if repo
            .upsert_group(
                server_id,
                ObjectKind::Site,
                s.id,
                name,
                parent,
                s.latitude,
                s.longitude,
                s.time_zone
                    .as_deref()
                    .map(str::trim)
                    .filter(|z| !z.is_empty()),
                // Sites sort after regions within the same parent, so a folder that contains both
                // reads "areas, then places". The offset is large enough that no realistic region
                // count collides with it.
                10_000.0 + order_of(&site_order, region_netbox, s.id),
                started_at,
            )
            .await?
        {
            folders_changed += 1;
        }
    }

    // Prefixes last: every folder they can attach to has now been written, so the foreign key
    // resolves. Which sites this run actually saw — the site half of the `known` guard above, and
    // needed for the same reason: a prefix pointing at a site NetBox hid from us would otherwise
    // fail the whole sync on a foreign key.
    let known_sites: std::collections::HashSet<i64> = sites.iter().map(|s| s.id).collect();
    let mut prefixes_stored = 0usize;
    let mut prefixes_skipped = 0usize;
    let mut prefixes_inactive_site = 0usize;
    for prefix in prefixes.unwrap_or_default() {
        let Some((kind, object_id)) = prefix.scope() else {
            tracing::warn!(
                prefix = %prefix.prefix,
                scope_type = prefix.scope_type.as_deref().unwrap_or("(none)"),
                "netbox prefix is not scoped to a region or a site; not attached to any folder"
            );
            prefixes_skipped += 1;
            continue;
        };
        let seen = match kind {
            ObjectKind::Region => known.contains(&object_id),
            ObjectKind::Site => known_sites.contains(&object_id),
        };
        // A site this run saw and deliberately did not sync is not a problem to warn about on
        // every sync, and must not read like one NetBox hid from the token.
        if !seen && kind == ObjectKind::Site && inactive_sites.contains(&object_id) {
            tracing::debug!(
                prefix = %prefix.prefix,
                object_id,
                "netbox prefix is scoped to a site that is not active; not attached to any folder"
            );
            prefixes_inactive_site += 1;
            continue;
        }
        if !seen {
            tracing::warn!(
                prefix = %prefix.prefix,
                kind = kind.as_str(),
                object_id,
                "netbox prefix is scoped to an object this sync did not see; skipped"
            );
            prefixes_skipped += 1;
            continue;
        }
        let group_id = kind.group_id(server_id, object_id);
        // Not `?`: one prefix PostgreSQL refuses costs that prefix, not the sync.
        match repo
            .upsert_prefix(
                server_id,
                group_id,
                &prefix.prefix,
                prefix.description(),
                started_at,
            )
            .await
        {
            Ok(()) => prefixes_stored += 1,
            Err(e) => {
                tracing::warn!(error = %e, prefix = %prefix.prefix, "netbox prefix refused by the store");
                prefixes_skipped += 1;
            }
        }
    }
    if prefixes.is_some() {
        // Only when the listing was readable — see `NetboxClient::prefixes`.
        let dropped = repo.delete_stale_prefixes(server_id, started_at).await?;
        if dropped > 0 {
            tracing::info!(server_id = %server_id, dropped, "netbox prefixes no longer in netbox");
        }
    }

    Ok(SyncReport {
        regions: regions.len(),
        sites: sites.len(),
        missing: 0,
        folders_changed,
        sites_without_site_id,
        sites_inactive,
        prefixes_readable: prefixes.is_some(),
        prefixes: prefixes_stored,
        prefixes_skipped,
        prefixes_inactive_site,
        started_at,
    })
}

/// Sync one server end to end: resolve the token, build the client, pull, and record the outcome.
///
/// Returns the report on success. The failure path still writes `record_sync(ok=false, …)`, which
/// is what puts the reason on the screen — and it deliberately leaves `last_sync_at` where it was.
pub async fn sync_server(
    repo: &NetboxRepo,
    creds: &CredentialStore,
    server: &NetboxServer,
) -> anyhow::Result<SyncReport> {
    // The in-flight mark goes up before anything is read, and comes down however the run ends —
    // the page reads it as "Syncing…", and `finish_sync` needs its time to know which request this
    // run answered (ADR-172 decision 1).
    let started = repo.start_sync(server.id).await?;
    let result = sync_server_marked(repo, creds, server).await;
    if let Err(e) = repo.finish_sync(server.id, started).await {
        tracing::warn!(server = %server.id, error = %e, "netbox: could not clear the sync marks");
    }
    result
}

async fn sync_server_marked(
    repo: &NetboxRepo,
    creds: &CredentialStore,
    server: &NetboxServer,
) -> anyhow::Result<SyncReport> {
    let outcome = async {
        let token = resolve_netbox_token(creds, server.credential_id)
            .await
            .ok_or_else(|| anyhow::anyhow!("no usable netbox_token credential"))?;
        let client = NetboxClient::new(&server.base_url, &token, server.ca_cert_pem.as_deref())?;
        let probe = client.probe().await?;
        if !probe.authenticated {
            anyhow::bail!("NetBox refused the API token");
        }
        let report = sync_once(repo, &client, server.id, server.site_id().as_ref()).await?;
        Ok::<_, anyhow::Error>((report, probe.netbox_version))
    }
    .await;

    match outcome {
        Ok((mut report, version)) => {
            repo.record_success(server.id, &report, version.as_deref())
                .await?;
            // Counted after `last_sync_at` moved, because that timestamp is what "missing" is
            // measured against.
            report.missing = repo.count_missing(server.id).await?;
            tracing::info!(
                server = %server.id,
                regions = report.regions,
                sites = report.sites,
                missing = report.missing,
                without_site_id = report.sites_without_site_id,
                inactive = report.sites_inactive,
                // Since "Sync now" became a request (ADR-172) no response carries the report, so
                // this line is the only place a token refused `ipam.view_prefix` is told apart
                // from a NetBox with no prefixes.
                prefixes_readable = report.prefixes_readable,
                prefixes = report.prefixes,
                prefixes_skipped = report.prefixes_skipped,
                prefixes_inactive_site = report.prefixes_inactive_site,
                folders_changed = report.folders_changed,
                "netbox sync completed"
            );
            Ok(report)
        }
        Err(e) => {
            // `{e}`, never `{e:?}`: the chain can carry a URL, and the token is not in it but the
            // habit is what keeps it that way.
            let msg = e.to_string();
            repo.record_failure(server.id, &msg).await?;
            tracing::warn!(server = %server.id, error = %msg, "netbox sync failed");
            Err(e)
        }
    }
}

/// The leader-only periodic sync.
///
/// ⚠️ **Spawned from `LeaderTasks`, never from `run_live`** — ADR-090, pinned by
/// `run_live_starts_no_task_of_its_own`. Leader-gated because two cores syncing the same server
/// would both write the same folders: harmless by construction (the upsert is idempotent) but
/// twice the load on someone else's NetBox for nothing.
///
/// Returned as a future rather than self-spawning, so `yagra_telemetry::spawn_cancellable` owns the
/// shutdown path the way it does for every other background loop in this binary.
///
/// ➕ It also runs "Sync now" (ADR-172 decision 1): the endpoint only writes the request, and this loop
/// looks for one every [`REQUEST_TICK`]. The schedule is still looked at every [`TICK`].
///
/// 🚨 **A failed run is retried after a backoff, not on the next schedule tick** (ADR-178 decision 2).
/// A failure does not move `last_sync_at`, so a failing server stays "overdue" — and before this it
/// was retried every [`TICK`], 2,880 times a day against a revoked token whatever the interval
/// said, while every other server (the loop runs them one at a time) waited behind each timeout.
/// The failures are counted here, in memory: a restart or a change of leader forgets them, which
/// costs one early retry.
pub async fn run_sync_loop(repo: Arc<NetboxRepo>, creds: Arc<CredentialStore>) {
    match repo.clear_started().await {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            servers = n,
            "netbox: cleared marks of runs a previous core left"
        ),
        Err(e) => tracing::warn!(error = %e, "netbox: could not clear stale sync marks"),
    }
    let mut tick = tokio::time::interval(REQUEST_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_schedule: Option<tokio::time::Instant> = None;
    let mut failures: std::collections::HashMap<Uuid, Failures> = std::collections::HashMap::new();
    loop {
        tick.tick().await;
        let schedule = last_schedule.is_none_or(|t| t.elapsed() >= TICK);
        if schedule {
            last_schedule = Some(tokio::time::Instant::now());
        }
        let servers = match repo.list().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "netbox: could not list servers");
                continue;
            }
        };
        // A server that was deleted takes its failure count with it.
        failures.retain(|id, _| servers.iter().any(|s| s.id == *id));
        let now = chrono::Utc::now();
        for server in &servers {
            let failed = failures
                .get(&server.id)
                .map(|f| (f.count, f.last.elapsed()));
            if !should_sync(server, now, schedule, failed) {
                continue;
            }
            // One server's failure must not stop the others, and `sync_server` has already
            // recorded the reason on its row.
            if sync_server(&repo, &creds, server).await.is_ok() {
                failures.remove(&server.id);
            } else {
                let f = failures.entry(server.id).or_insert(Failures {
                    count: 0,
                    last: tokio::time::Instant::now(),
                });
                f.count = f.count.saturating_add(1);
                f.last = tokio::time::Instant::now();
            }
        }
    }
}

/// How many runs in a row have failed for one server, and when the last one did.
struct Failures {
    count: u32,
    last: tokio::time::Instant,
}

/// The first wait after a failure; each further failure doubles it, up to the server's interval.
const RETRY_BASE: Duration = Duration::from_secs(60);

/// How long to wait after `failures` runs in a row have failed (ADR-178 decision 2):
/// `min(interval, RETRY_BASE × 2^(failures − 1))` — 60 s, 120 s, 240 s …, never longer than the
/// server would wait after a success. Zero failures is no wait.
fn retry_backoff(failures: u32, interval: Duration) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let factor = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
    RETRY_BASE.saturating_mul(factor).min(interval)
}

/// Whether the loop runs `server` on this tick.
///
/// A paused server never runs — the endpoint refuses a request for one, so a request found on it
/// was made before it was paused, and pausing means "leave that NetBox alone". A request runs at
/// once, ignoring the interval — and ignoring a backoff too, because a person asked. Otherwise the
/// server runs when the schedule is being looked at, its interval has passed since the last
/// success, and — after a failure — its [`retry_backoff`] has passed since that failure.
///
/// `failed` is `(runs failed in a row, time since the last of them)`, or `None` when the last run
/// this loop saw succeeded.
fn should_sync(
    server: &NetboxServer,
    now: chrono::DateTime<chrono::Utc>,
    schedule: bool,
    failed: Option<(u32, Duration)>,
) -> bool {
    if !server.enabled {
        return false;
    }
    if server.sync_requested_at.is_some() {
        return true;
    }
    if let Some((count, since)) = failed {
        if since < retry_backoff(count, server.interval()) {
            return false;
        }
    }
    schedule
        && server.last_sync_at.is_none_or(|last| {
            now.signed_duration_since(last).to_std().unwrap_or_default() >= server.interval()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_id_is_derived_and_therefore_stable_across_syncs() {
        // The property the whole "idempotent upsert" design rests on: the same object must produce
        // the same folder id forever, or a re-sync duplicates the tree.
        let s1 = Uuid::from_u128(1);
        let s2 = Uuid::from_u128(2);
        assert_eq!(region_group_id(s1, 7), region_group_id(s1, 7));
        assert_eq!(site_group_id(s1, 7), site_group_id(s1, 7));
        // A region and a site with the same NetBox id are different objects.
        assert_ne!(region_group_id(s1, 7), site_group_id(s1, 7));
        // Two servers must not collide: NetBox ids restart at 1 in every deployment, so without
        // the server in the derivation, two NetBoxes would fight over one folder.
        assert_ne!(region_group_id(s1, 7), region_group_id(s2, 7));
    }

    #[test]
    fn object_kind_round_trips_and_maps_onto_the_folder_types_that_already_existed() {
        for &k in ObjectKind::ALL {
            assert_eq!(ObjectKind::from_token(k.as_str()), Some(k));
            // `group_id` must agree with the free functions, or a caller reaching for either
            // spelling would write a different row.
            assert_eq!(k.group_id(Uuid::from_u128(3), 9), {
                match k {
                    ObjectKind::Region => region_group_id(Uuid::from_u128(3), 9),
                    ObjectKind::Site => site_group_id(Uuid::from_u128(3), 9),
                }
            });
        }
        assert_eq!(ObjectKind::from_token("location"), None);
        assert_eq!(ObjectKind::Region.group_type(), GroupType::Region);
        assert_eq!(ObjectKind::Site.group_type(), GroupType::Site);
    }

    #[test]
    fn the_base_url_check_allows_private_and_refuses_the_escalation_surface() {
        // An NMS monitors inside the perimeter, so RFC1918 is the *normal* case — this is the half
        // that a copied "block everything internal" SSRF rule would get backwards.
        for ok in [
            "http://10.0.0.14:8000/",
            "https://netbox.example.com",
            "http://10.0.0.5",
            "http://[fd00::1]:8000",
        ] {
            assert!(validate_base_url(ok).is_ok(), "{ok} must be allowed");
        }
        for (bad, want) in [
            ("http://127.0.0.1:8000/", BaseUrlError::Blocked),
            ("http://[::1]/", BaseUrlError::Blocked),
            ("http://169.254.169.254/", BaseUrlError::Blocked),
            ("http://[fe80::1]/", BaseUrlError::Blocked),
            ("http://0.0.0.0/", BaseUrlError::Blocked),
            ("ftp://netbox.example.com", BaseUrlError::Scheme),
            ("file:///etc/passwd", BaseUrlError::Scheme),
            ("not a url", BaseUrlError::Malformed),
        ] {
            assert_eq!(validate_base_url(bad), Err(want), "{bad}");
        }
    }

    #[test]
    fn a_bracketed_ipv6_literal_is_actually_inspected() {
        // The specific defect `extensibility.md` §3 records: `host.parse()` reads "[::1]" as a
        // hostname, so the SSRF check is skipped rather than failed. If this module ever grows its
        // own bracket handling, this is what notices.
        assert_eq!(
            validate_base_url("http://[::1]/"),
            Err(BaseUrlError::Blocked)
        );
        // …and the allowed side must survive the round trip too, or the check would be "refuse
        // every IPv6", which passes a refusal-only test just as well.
        assert_eq!(
            validate_base_url("http://[fd00::1]:8000/api/"),
            Ok("http://[fd00::1]:8000".to_owned())
        );
    }

    #[test]
    fn the_base_url_is_normalized_to_scheme_host_port_with_no_path() {
        // A pasted URL usually carries a path (people copy the browser's address bar). Keeping it
        // would produce `/api/dcim/…` appended to `/dcim/regions/`.
        assert_eq!(
            validate_base_url("http://10.0.0.14:8000/dcim/sites/?q=x"),
            Ok("http://10.0.0.14:8000".to_owned())
        );
        assert_eq!(
            validate_base_url("  https://netbox.example.com/  "),
            Ok("https://netbox.example.com".to_owned())
        );
    }

    /// ADR-178 decision 4: a NetBox under `BASE_PATH` keeps its prefix, and a pasted page or API URL
    /// below it is still cut back to that prefix.
    #[test]
    fn a_netbox_under_a_base_path_keeps_it_and_loses_only_netboxs_own_part() {
        for (raw, want) in [
            (
                "https://h.example.com/netbox",
                "https://h.example.com/netbox",
            ),
            (
                "https://h.example.com/netbox/",
                "https://h.example.com/netbox",
            ),
            (
                "https://h.example.com/netbox/dcim/sites/?q=x",
                "https://h.example.com/netbox",
            ),
            (
                "https://h.example.com/netbox/api/",
                "https://h.example.com/netbox",
            ),
            (
                "https://h.example.com:8443/a/b/ipam/prefixes/",
                "https://h.example.com:8443/a/b",
            ),
            ("https://h.example.com/api/status/", "https://h.example.com"),
            ("https://h.example.com/#/dcim", "https://h.example.com"),
        ] {
            assert_eq!(validate_base_url(raw).as_deref(), Ok(want), "{raw}");
        }
        assert_eq!(
            origin_of("https://h.example.com:8443/a/b"),
            "https://h.example.com:8443"
        );
        assert_eq!(origin_of("https://h.example.com"), "https://h.example.com");
        assert_eq!(
            origin_of("http://[fd00::1]:8000/nb"),
            "http://[fd00::1]:8000"
        );
        assert_eq!(base_path_of("http://[fd00::1]:8000/nb"), "/nb");
    }

    /// ADR-178 decision 4: page two of a listing under `BASE_PATH` must not double the prefix, and a
    /// `next` on another host still comes back to ours.
    #[test]
    fn a_next_page_is_joined_back_onto_the_base_without_doubling_its_path() {
        let next = "https://internal-name/netbox/api/dcim/sites/?limit=250&offset=250";
        assert_eq!(
            relative_target(next, "/netbox").unwrap(),
            "/api/dcim/sites/?limit=250&offset=250"
        );
        // A proxy that strips the prefix makes NetBox write root-relative links: nothing to cut.
        assert_eq!(
            relative_target("/api/dcim/sites/?offset=250", "/netbox").unwrap(),
            "/api/dcim/sites/?offset=250"
        );
        // Only on a segment boundary: `/netboxes/…` is not under `/netbox`.
        assert_eq!(
            relative_target("/netboxes/api/x/", "/netbox").unwrap(),
            "/netboxes/api/x/"
        );
        // At the root nothing changes, which is every server stored before this.
        assert_eq!(
            relative_target("https://other/api/dcim/regions/?offset=250", "").unwrap(),
            "/api/dcim/regions/?offset=250"
        );
    }

    // ── the lab's own inventory, as fixtures ──────────────────────────────────────────────────
    //
    // Taken verbatim from the lab's NetBox (4.6.9, 2026-09-03) rather than
    // invented, because the shape that mattered — a region tree two levels deep — is exactly the
    // one ADR-100 got wrong from the published spec. A fixture built from the corrected belief
    // would have proved nothing; this one is the belief's source.
    //
    //   Japan (2)
    //   ├─ Ehime (6)     → Matsuyama Home (6)  33.850422 / 132.775909
    //   └─ Kanagawa (7)  → Yokohama Home  (7)  35.53652  / 139.51545

    fn region(id: i64, name: &str, parent: Option<i64>, depth: i32) -> NetboxRegion {
        NetboxRegion {
            id,
            name: name.to_owned(),
            parent: parent.map(|id| NestedRef { id }),
            depth,
        }
    }

    fn site(id: i64, name: &str, region: Option<i64>, geo: Option<(f64, f64)>) -> NetboxSite {
        NetboxSite {
            id,
            name: name.to_owned(),
            region: region.map(|id| NestedRef { id }),
            latitude: geo.map(|g| g.0),
            longitude: geo.map(|g| g.1),
            slug: Some(name.to_lowercase().replace(' ', "-")),
            // Empty, exactly as the lab's two sites are: NetBox's own field for a facility code is
            // the one place the code was NOT. That is why the source is a setting (decision 9).
            facility: Some(String::new()),
            description: Some(String::new()),
            custom_fields: BTreeMap::new(),
            status: None,
            time_zone: None,
        }
    }

    /// The same site with one custom field set, which is where the lab keeps its site code.
    fn with_cf(mut s: NetboxSite, key: &str, value: serde_json::Value) -> NetboxSite {
        s.custom_fields.insert(key.to_owned(), value);
        s
    }

    /// The lab's real payload: `site_id` carries `JPMYJ01` / `JPYOK01`.
    ///
    /// ⚠️ Taken from the live NetBox rather than invented. A fixture built from what the
    /// implementation expects cannot demonstrate that the implementation matched reality — and
    /// this integration has already been wrong once about a field's shape.
    fn lab_sites_with_codes() -> Vec<NetboxSite> {
        lab_sites()
            .into_iter()
            .zip(["JPMYJ01", "JPYOK01"])
            .map(|(s, code)| with_cf(s, "site_id", serde_json::Value::String(code.into())))
            .collect()
    }

    fn lab_regions() -> Vec<NetboxRegion> {
        vec![
            region(2, "Japan", None, 0),
            region(6, "Ehime", Some(2), 1),
            region(7, "Kanagawa", Some(2), 1),
        ]
    }

    fn lab_sites() -> Vec<NetboxSite> {
        vec![
            site(6, "Matsuyama Home", Some(6), Some((33.850422, 132.775909))),
            site(7, "Yokohama Home", Some(7), Some((35.53652, 139.51545))),
        ]
    }

    /// A registered server row to hang a sync off.
    async fn lab_server(pool: &sqlx::PgPool) -> (NetboxRepo, Uuid) {
        let cred = yagra_base::pgtest::credential(pool, "netbox-token", KIND_NETBOX_TOKEN).await;
        let repo = NetboxRepo::new(pool.clone());
        let id = repo
            .create("lab", "http://10.0.0.14:8000", cred, None, 3600, None)
            .await
            .expect("create server");
        (repo, id)
    }

    /// One folder's stored row, by the id the derivation gives it.
    async fn folder(
        pool: &sqlx::PgPool,
        id: Uuid,
    ) -> Option<(
        String,
        Option<Uuid>,
        Option<f64>,
        Option<f64>,
        Option<String>,
    )> {
        sqlx::query_as(
            "SELECT name, parent_id, latitude, longitude, pool FROM node_groups WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("read folder")
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_lab_hierarchy_lands_as_a_tree_and_a_second_sync_changes_nothing(
        pool: sqlx::PgPool,
    ) {
        let (repo, server) = lab_server(&pool).await;

        let report = apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("first sync");
        assert_eq!((report.regions, report.sites), (3, 2));
        assert_eq!(yagra_base::pgtest::rows(&pool, "node_groups").await, 5);

        // The shape, not just the count: this is the assertion that would have failed against the
        // pre-correction belief that regions are one flat layer.
        let japan = region_group_id(server, 2);
        let ehime = region_group_id(server, 6);
        let matsuyama = site_group_id(server, 6);
        assert_eq!(folder(&pool, japan).await.expect("Japan").1, None, "root");
        assert_eq!(
            folder(&pool, ehime).await.expect("Ehime").1,
            Some(japan),
            "a region's parent is a region — the tree is recursive"
        );
        let (name, parent, lat, lon, _) = folder(&pool, matsuyama).await.expect("Matsuyama");
        assert_eq!(name, "Matsuyama Home");
        assert_eq!(parent, Some(ehime), "a site hangs off its region");
        // The Geo-map pins fill themselves in, which is ADR-100 decision 4's payoff.
        assert_eq!(lat, Some(33.850422));
        assert_eq!(lon, Some(132.775909));

        assert_eq!(report.folders_changed, 5, "all five were created");

        // Idempotence — the property every derived id exists for. A second run must not duplicate
        // the tree, and `create` is not called again.
        let second = apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("second sync");
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "node_groups").await,
            5,
            "a re-sync must not duplicate folders"
        );
        assert_eq!(yagra_base::pgtest::rows(&pool, "netbox_groups").await, 5);
        // ADR-178 decision 7: nothing moved, so nothing was written — and the config generation, which
        // the scope cache and the alert-config rebuild key on, is left where it was.
        assert_eq!(
            second.folders_changed, 0,
            "an unchanged NetBox writes no folder"
        );

        // One site renamed in NetBox: exactly that folder changes.
        let mut renamed = lab_sites();
        renamed[0].name = "Matsuyama Office".to_owned();
        let third = apply(&repo, server, &lab_regions(), &renamed, None, None)
            .await
            .expect("third sync");
        assert_eq!(third.folders_changed, 1);
        assert_eq!(
            folder(&pool, matsuyama).await.expect("Matsuyama").0,
            "Matsuyama Office"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_sync_owns_the_name_and_the_operator_owns_the_pool(pool: sqlx::PgPool) {
        // ADR-100 decision 2, both directions, which is the whole design in one test.
        let (repo, server) = lab_server(&pool).await;
        apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("sync");

        let ehime = region_group_id(server, 6);
        // The operator does two things: renames a folder, and assigns it a poller pool.
        sqlx::query("UPDATE node_groups SET name = 'Renamed', pool = 'site-a' WHERE id = $1")
            .bind(ehime)
            .execute(&pool)
            .await
            .expect("operator edit");

        apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("re-sync");

        let (name, _, _, _, folder_pool) = folder(&pool, ehime).await.expect("Ehime");
        assert_eq!(
            name, "Ehime",
            "NetBox owns the name, so the rename is undone"
        );
        assert_eq!(
            folder_pool.as_deref(),
            Some("site-a"),
            "the operator owns `pool` — a sync that overwrote it would silently undo their \
             poller placement on every cycle (ADR-100 decision 2)"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_object_that_disappears_from_netbox_is_marked_and_never_deleted(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let first = apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("sync");
        repo.record_success(server, &first, Some("4.6.9"))
            .await
            .expect("record");
        // 🚨 The regression that motivated `started_at`. Storing the run's *finish* time here made
        // this 5: every row a successful sync had just written read as older than the stamp, so a
        // healthy tree reported itself entirely deleted.
        assert_eq!(
            repo.count_missing(server).await.expect("count"),
            0,
            "a successful sync must not mark the folders it just wrote"
        );

        // Yokohama is decommissioned in NetBox. Every other object is still returned.
        let sites: Vec<NetboxSite> = lab_sites().into_iter().filter(|s| s.id != 7).collect();
        let second = apply(&repo, server, &lab_regions(), &sites, None, None)
            .await
            .expect("re-sync");
        repo.record_success(server, &second, Some("4.6.9"))
            .await
            .expect("record");

        assert_eq!(
            yagra_base::pgtest::rows(&pool, "node_groups").await,
            5,
            "deleting a folder re-parents its child nodes, so an external system's one mistaken \
             click must never do it (ADR-100 decision 5)"
        );
        assert_eq!(
            repo.count_missing(server).await.expect("count"),
            1,
            "…but it must be *marked*, or the integration is silently out of date"
        );
        // …and it is the *site* that is marked, not something else that happened to be stale.
        // Without this the count above is satisfied by any one row going missing.
        let stale: Vec<String> = sqlx::query_scalar(
            "SELECT g.object_kind || ':' || g.object_id FROM netbox_groups g \
             JOIN netbox_servers s ON s.id = g.server_id \
             WHERE g.last_seen_at < s.last_sync_at",
        )
        .fetch_all(&pool)
        .await
        .expect("stale rows");
        assert_eq!(stale, vec![format!("{}:7", ObjectKind::Site.as_str())]);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_failed_sync_does_not_advance_the_timestamp_the_mark_is_measured_against(
        pool: sqlx::PgPool,
    ) {
        // 🚨 The trap this guards is not "the error is lost" — it is that a *successful-looking*
        // failed sync marks the entire tree as deleted, because nothing was seen this run. Same
        // shape as ADR-080's "a failed read must never become an empty read".
        let (repo, server) = lab_server(&pool).await;
        let report = apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("sync");
        repo.record_success(server, &report, Some("4.6.9"))
            .await
            .expect("ok");
        let after_success = repo.get(server).await.expect("get").expect("row");
        let stamp = after_success
            .last_sync_at
            .expect("a successful sync stamps");

        repo.record_failure(server, "connection refused")
            .await
            .expect("fail");
        let after_failure = repo.get(server).await.expect("get").expect("row");

        assert_eq!(
            after_failure.last_sync_at,
            Some(stamp),
            "a failed sync must not move last_sync_at, or every folder reads as missing"
        );
        assert_eq!(after_failure.last_sync_ok, Some(false));
        assert_eq!(
            after_failure.last_sync_error.as_deref(),
            Some("connection refused"),
            "and the reason belongs on the screen, not only in the container log"
        );
        assert_eq!(
            after_failure.api_version.as_deref(),
            Some("4.6.9"),
            "a failure must not erase what the last success learned"
        );
        assert_eq!(
            repo.count_missing(server).await.expect("count"),
            0,
            "nothing is marked missing by a failure"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_site_whose_region_was_not_returned_lands_at_the_root(pool: sqlx::PgPool) {
        // NetBox permissions can hide a region from the token while still listing its sites. A
        // dangling `parent_id` is a foreign-key error that would fail the *whole* sync over one
        // object, so the site is re-homed instead.
        let (repo, server) = lab_server(&pool).await;
        let sites = vec![site(9, "Orphan", Some(999), None)];
        apply(&repo, server, &lab_regions(), &sites, None, None)
            .await
            .expect("sync must not fail on an invisible parent");
        assert_eq!(
            folder(&pool, site_group_id(server, 9))
                .await
                .expect("row")
                .1,
            None
        );

        // The accept side: a site whose region *is* visible must still be parented, or "put
        // everything at the root" would pass the assertion above.
        apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("sync");
        assert_eq!(
            folder(&pool, site_group_id(server, 6))
                .await
                .expect("row")
                .1,
            Some(region_group_id(server, 6))
        );
    }

    /// 🚨 A press during a run survives it even when the clock has stepped back since the run
    /// started (ADR-178 decision 8). The step is staged: the run's start is moved an hour ahead.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_press_after_a_clock_step_back_is_still_after_the_run(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        repo.start_sync(server).await.expect("start");
        let started: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "UPDATE netbox_servers SET sync_started_at = sync_started_at + interval '1 hour' \
             WHERE id = $1 RETURNING sync_started_at",
        )
        .bind(server)
        .fetch_one(&pool)
        .await
        .expect("stage the step");
        assert!(repo.request_sync(server).await.expect("press mid-run"));
        repo.finish_sync(server, started).await.expect("finish");
        let row = repo.get(server).await.expect("get").expect("row");
        assert!(
            row.sync_requested_at.is_some_and(|at| at > started),
            "the run never saw this press, so it must not count as answered"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_request_is_kept_until_a_run_that_started_after_it_ends(pool: sqlx::PgPool) {
        // ADR-172 decision 1: the request lives on the row, and only a run that could have answered
        // it takes it off.
        let (repo, server) = lab_server(&pool).await;
        async fn row_of(repo: &NetboxRepo, id: Uuid) -> NetboxServer {
            repo.get(id).await.expect("get").expect("row")
        }

        assert!(repo.request_sync(server).await.expect("request"));
        let first = row_of(&repo, server)
            .await
            .sync_requested_at
            .expect("requested");
        assert!(repo.request_sync(server).await.expect("second press"));
        assert_eq!(
            row_of(&repo, server).await.sync_requested_at,
            Some(first),
            "a second press is the same request"
        );

        let started = repo.start_sync(server).await.expect("start");
        assert!(
            row_of(&repo, server).await.sync_started_at.is_some(),
            "the page reads this as Syncing…"
        );
        repo.finish_sync(server, started).await.expect("finish");
        let done = row_of(&repo, server).await;
        assert_eq!(
            done.sync_requested_at, None,
            "answered by a run that started after it"
        );
        assert_eq!(done.sync_started_at, None);

        // A press while a scheduled run is already reading NetBox: that run cannot answer it.
        let started = repo.start_sync(server).await.expect("start");
        assert!(repo.request_sync(server).await.expect("press mid-run"));
        repo.finish_sync(server, started).await.expect("finish");
        let kept = row_of(&repo, server).await;
        assert!(
            kept.sync_requested_at.is_some(),
            "a request made during a run survives it, so the loop runs it next"
        );
        assert_eq!(kept.sync_started_at, None);

        // A core that died mid-run leaves its mark; the next leader's loop clears it and keeps
        // the request.
        repo.start_sync(server).await.expect("start");
        assert_eq!(repo.clear_started().await.expect("clear"), 1);
        let after = row_of(&repo, server).await;
        assert_eq!(after.sync_started_at, None);
        assert!(
            after.sync_requested_at.is_some(),
            "the request stays; the loop runs it"
        );

        assert!(
            !repo.request_sync(Uuid::new_v4()).await.expect("unknown"),
            "no such server"
        );
    }

    /// ADR-178 decision 5: pausing a server takes a waiting "Sync now" off it, since nothing will ever
    /// run it — and an edit that leaves the server on keeps the request.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn pausing_a_server_drops_a_waiting_sync_request(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let row = repo.get(server).await.expect("get").expect("row");
        let edit = |enabled: bool| ServerUpdate {
            name: "lab",
            base_url: "https://netbox.example.com",
            credential_id: row.credential_id,
            ca_cert_pem: None,
            enabled,
            sync_interval_secs: 3600,
            site_id_field: None,
        };

        assert!(repo.request_sync(server).await.expect("request"));
        assert!(repo.update(server, edit(true)).await.expect("edit"));
        let kept = repo.get(server).await.expect("get").expect("row");
        assert!(
            kept.sync_requested_at.is_some(),
            "an edit that leaves it on keeps the request"
        );

        let started = repo.start_sync(server).await.expect("start");
        assert!(repo.update(server, edit(false)).await.expect("pause"));
        let paused = repo.get(server).await.expect("get").expect("row");
        assert!(!paused.enabled);
        assert_eq!(paused.sync_requested_at, None, "nothing would ever run it");
        assert_eq!(
            paused.sync_started_at,
            Some(started),
            "the run in flight clears its own mark"
        );

        assert!(repo.update(server, edit(true)).await.expect("resume"));
        assert_eq!(
            repo.get(server)
                .await
                .expect("get")
                .expect("row")
                .sync_requested_at,
            None,
            "resuming does not bring the request back"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_success_keeps_its_site_id_counts_on_the_row(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let mut report = apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("sync");
        report.sites_without_site_id = 1;
        repo.record_success(server, &report, None)
            .await
            .expect("record");
        let row = repo.get(server).await.expect("get").expect("row");
        assert_eq!(row.last_sync_sites, Some(2));
        assert_eq!(
            row.last_sync_sites_without_site_id,
            Some(1),
            "the page reads the Site ID outcome from here once Sync now answers 202"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn forgetting_a_server_keeps_the_folders_it_created(pool: sqlx::PgPool) {
        // Same reasoning as decision 5: disconnecting an integration must not restructure the
        // monitoring tree. The folders simply become hand-maintained.
        let (repo, server) = lab_server(&pool).await;
        apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("sync");
        assert!(repo.delete(server).await.expect("delete"));
        assert_eq!(yagra_base::pgtest::rows(&pool, "netbox_groups").await, 0);
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "node_groups").await,
            5,
            "the tree survives the integration being removed"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_server_round_trips_and_its_ca_is_three_state(pool: sqlx::PgPool) {
        let cred = yagra_base::pgtest::credential(&pool, "netbox-token", KIND_NETBOX_TOKEN).await;
        let repo = NetboxRepo::new(pool.clone());
        let id = repo
            .create(
                "lab",
                "http://10.0.0.14:8000",
                cred,
                Some("PEM"),
                900,
                Some("cf:site_id"),
            )
            .await
            .expect("create");

        let got = repo.get(id).await.expect("get").expect("row");
        assert_eq!(got.base_url, "http://10.0.0.14:8000");
        assert_eq!(got.ca_cert_pem.as_deref(), Some("PEM"));
        assert_eq!(got.sync_interval_secs, 900);
        assert!(got.enabled, "a new server starts enabled");
        assert_eq!(got.site_id_field.as_deref(), Some("cf:site_id"));
        assert_eq!(
            got.site_id(),
            Some(SiteIdField::Custom("site_id".to_owned())),
            "the stored spelling parses back to the field it named"
        );
        assert_eq!(repo.list().await.expect("list").len(), 1);

        let edit = |ca| ServerUpdate {
            name: "lab2",
            base_url: "http://10.0.0.14:8000",
            credential_id: cred,
            ca_cert_pem: ca,
            enabled: false,
            sync_interval_secs: 1800,
            site_id_field: Some("facility"),
        };

        // Outer `None` leaves the CA alone — otherwise every settings save would silently drop a
        // certificate the form does not round-trip.
        repo.update(id, edit(None)).await.expect("update");
        let got = repo.get(id).await.expect("get").expect("row");
        assert_eq!(got.name, "lab2");
        assert!(!got.enabled);
        assert_eq!(got.ca_cert_pem.as_deref(), Some("PEM"), "untouched");
        // Two-state, unlike the CA: an edit replaces it outright, because the form holds it.
        assert_eq!(got.site_id_field.as_deref(), Some("facility"));

        // `Some(None)` is the only way to remove one without deleting the server.
        repo.update(
            id,
            ServerUpdate {
                enabled: true,
                ..edit(Some(None))
            },
        )
        .await
        .expect("clear ca");
        assert_eq!(
            repo.get(id).await.expect("get").expect("row").ca_cert_pem,
            None
        );
    }

    /// Mint a real self-signed certificate, so the accept side of the CA check is a certificate
    /// and not another string that happens to pass.
    fn a_real_certificate_pem() -> String {
        let kp = rcgen::KeyPair::generate().expect("keypair");
        rcgen::CertificateParams::new(vec!["netbox.test".to_owned()])
            .expect("params")
            .self_signed(&kp)
            .expect("sign")
            .pem()
    }

    #[test]
    fn a_ca_certificate_is_checked_when_it_is_pasted_not_when_it_is_used() {
        // 🚨 The reason this function is not the one-liner it looks like, measured on this
        // reqwest/rustls pair. Both obvious spellings accept junk, so both are inert as
        // validations. If either of these ever starts failing, `validate_ca_pem` can be
        // simplified — until then the block-counting is load-bearing.
        assert!(
            reqwest::Certificate::from_pem(b"not pem at all").is_ok(),
            "from_pem defers parsing, so it accepts anything"
        );
        assert!(
            reqwest::Certificate::from_pem(b"not pem at all")
                .map(|c| reqwest::Client::builder().add_root_certificate(c).build())
                .is_ok_and(|b| b.is_ok()),
            "…and building a client with zero certificate blocks adds zero roots and succeeds"
        );

        // Refuse side.
        assert!(validate_ca_pem("").is_err(), "empty");
        assert!(validate_ca_pem("   \n ").is_err(), "whitespace");
        assert!(validate_ca_pem("not pem at all").is_err(), "not PEM");
        assert!(
            validate_ca_pem("-----BEGIN CERTIFICATE-----\nnope\n-----END CERTIFICATE-----\n")
                .is_err(),
            "PEM armour around garbage"
        );
        // A private key in the certificate field goes into a plaintext, API-readable column.
        let kp = rcgen::KeyPair::generate().expect("keypair");
        assert!(
            validate_ca_pem(&kp.serialize_pem()).is_err(),
            "a private key pasted into the CA field must be refused, not stored"
        );

        // Accept side — without it, "refuse everything" passes every assertion above
        // (`rejection-only-tests-pass-when-everything-rejects`).
        let real = a_real_certificate_pem();
        assert_eq!(validate_ca_pem(&real), Ok(()), "a real certificate");
        // …and it must be usable for the thing it was validated for.
        assert!(
            NetboxClient::new("https://netbox.example.com", "t", Some(&real)).is_ok(),
            "a certificate that validates must also build a client"
        );
    }

    #[test]
    fn the_region_listing_is_ordered_so_a_parent_is_always_written_first() {
        // The correction ADR-100 needed: regions are a tree. Writing a child before its parent
        // fails `node_groups.parent_id`'s foreign key, and the lab's own data (Japan → Ehime) is
        // enough to hit it.
        let mut rows = [
            NetboxRegion {
                id: 6,
                name: "Ehime".into(),
                parent: Some(NestedRef { id: 2 }),
                depth: 1,
            },
            NetboxRegion {
                id: 2,
                name: "Japan".into(),
                parent: None,
                depth: 0,
            },
        ];
        rows.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.id.cmp(&b.id)));
        assert_eq!(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![2, 6],
            "shallowest first"
        );
    }

    #[test]
    fn a_region_page_from_the_real_api_parses() {
        // Captured from the lab (NetBox 4.6.9) rather than invented, so the field names are the
        // ones the server actually sends. The trimmed fields are the ones this module ignores.
        let body = r#"{"count":3,"next":null,"previous":null,"results":[
            {"id":2,"name":"Japan","slug":"japan","parent":null,"_depth":0,"site_count":2},
            {"id":6,"name":"Ehime","slug":"ehime",
             "parent":{"id":2,"name":"Japan","slug":"japan","_depth":0},"_depth":1}]}"#;
        let page: Page<NetboxRegion> = serde_json::from_str(body).expect("parses");
        assert_eq!(page.count, 3);
        assert!(page.next.is_none());
        assert_eq!(page.results[0].depth, 0);
        assert!(page.results[0].parent.is_none());
        assert_eq!(page.results[1].parent.as_ref().map(|p| p.id), Some(2));
    }

    #[test]
    fn a_site_page_from_the_real_api_parses_including_the_geo_columns() {
        let body = r#"{"count":2,"next":null,"previous":null,"results":[
            {"id":6,"name":"Matsuyama Home","slug":"matsuyama-home",
             "status":{"value":"active","label":"Active"},
             "region":{"id":6,"name":"Ehime","slug":"ehime","_depth":1},
             "latitude":33.850422,"longitude":132.775909},
            {"id":9,"name":"No Region","slug":"no-region","region":null,
             "latitude":null,"longitude":null}]}"#;
        let page: Page<NetboxSite> = serde_json::from_str(body).expect("parses");
        assert_eq!(page.results[0].region.as_ref().map(|r| r.id), Some(6));
        assert_eq!(page.results[0].latitude, Some(33.850422));
        assert_eq!(page.results[0].longitude, Some(132.775909));
        // A site with no region is legal in NetBox and must land at the root rather than fail.
        assert!(page.results[1].region.is_none());
        assert_eq!(page.results[1].latitude, None);
    }

    /// NetBox sends a site's zone as an IANA name or `null` (ADR-226 decision 6).
    #[test]
    fn a_sites_time_zone_is_read_as_netbox_sends_it() {
        let s: NetboxSite =
            serde_json::from_str(r#"{"id":1,"name":"a","time_zone":"Asia/Tokyo"}"#).unwrap();
        assert_eq!(s.time_zone.as_deref(), Some("Asia/Tokyo"));
        // An old alias NetBox accepts arrives, and is kept, as written (ADR-253 decision 1).
        let s: NetboxSite =
            serde_json::from_str(r#"{"id":1,"name":"a","time_zone":"Japan"}"#).unwrap();
        assert_eq!(s.time_zone.as_deref(), Some("Japan"));
        let s: NetboxSite =
            serde_json::from_str(r#"{"id":1,"name":"a","time_zone":null}"#).unwrap();
        assert_eq!(s.time_zone, None);
        let s: NetboxSite = serde_json::from_str(r#"{"id":1,"name":"a"}"#).unwrap();
        assert_eq!(s.time_zone, None);
    }

    /// A site with its NetBox `status` set, as the listing sends it.
    fn with_status(mut s: NetboxSite, value: &str) -> NetboxSite {
        s.status = Some(NetboxChoice {
            value: value.to_owned(),
        });
        s
    }

    #[test]
    fn a_site_is_active_only_when_netbox_says_so_or_says_nothing() {
        let body = r#"{"count":3,"next":null,"previous":null,"results":[
            {"id":1,"name":"Site A","status":{"value":"active","label":"Active"}},
            {"id":2,"name":"Site B","status":{"value":"planned","label":"Planned"}},
            {"id":3,"name":"Site C"}]}"#;
        let page: Page<NetboxSite> = serde_json::from_str(body).expect("parses");
        let active: Vec<bool> = page.results.iter().map(NetboxSite::is_active).collect();
        assert_eq!(
            active,
            vec![true, false, true],
            "planned is left out; an absent status must not empty the tree (decision 11)"
        );
        // Every lifecycle value NetBox ships besides `active`, plus the label read by mistake.
        for v in [
            "planned",
            "staging",
            "decommissioning",
            "retired",
            "Active",
            "",
        ] {
            assert!(
                !with_status(site(1, "x", None, None), v).is_active(),
                "{v:?} is not active"
            );
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn only_an_active_site_becomes_a_folder(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let mut sites = lab_sites();
        sites[0] = with_status(sites[0].clone(), "active");
        sites.push(with_status(site(8, "Site C", Some(7), None), "planned"));
        sites.push(with_status(site(9, "Site D", None, None), "retired"));
        // Scoped to the planned site: it must not reach a folder, and must not fail the sync.
        let prefixes = vec![scoped_prefix(9, "10.0.8.0/24", "", "dcim.site", 8)];

        let report = apply(&repo, server, &lab_regions(), &sites, Some(&prefixes), None)
            .await
            .expect("apply");

        assert_eq!(
            (report.sites, report.sites_inactive),
            (2, 2),
            "the active site and the one with no status are written; planned and retired are not"
        );
        assert_eq!(yagra_base::pgtest::rows(&pool, "node_groups").await, 5);
        assert!(folder(&pool, site_group_id(server, 6)).await.is_some());
        assert!(folder(&pool, site_group_id(server, 7)).await.is_some());
        assert!(folder(&pool, site_group_id(server, 8)).await.is_none());
        assert!(folder(&pool, site_group_id(server, 9)).await.is_none());
        // Counted as the deliberate filter it is, not as a skip that warns on every sync.
        assert_eq!(
            (
                report.prefixes,
                report.prefixes_skipped,
                report.prefixes_inactive_site
            ),
            (0, 0, 1)
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_site_that_stops_being_active_keeps_its_folder_and_loses_its_prefixes(
        pool: sqlx::PgPool,
    ) {
        let (repo, server) = lab_server(&pool).await;
        let first = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("sync");
        repo.record_success(server, &first, Some("4.6.9"))
            .await
            .expect("record");
        let site7 = site_group_id(server, 7);
        assert_eq!(folder_prefixes(&pool, site7).await.len(), 1);

        // Site 7 is marked decommissioning in NetBox; it is still returned by the listing.
        let sites: Vec<NetboxSite> = lab_sites()
            .into_iter()
            .map(|s| {
                if s.id == 7 {
                    with_status(s, "decommissioning")
                } else {
                    s
                }
            })
            .collect();
        let second = apply(
            &repo,
            server,
            &lab_regions(),
            &sites,
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("re-sync");
        repo.record_success(server, &second, Some("4.6.9"))
            .await
            .expect("record");

        assert_eq!((second.sites, second.sites_inactive), (1, 1));
        assert!(
            folder(&pool, site7).await.is_some(),
            "the folder stays — deleting it would re-parent its nodes (decision 5)"
        );
        assert_eq!(
            repo.count_missing(server).await.expect("count"),
            1,
            "…and is counted as no longer in NetBox"
        );
        // …and the folder list marks exactly that folder, so the tree can say which one the count
        // means (decision 12).
        let marked: Vec<Uuid> = yagra_base::groups::GroupRepo::new(pool.clone())
            .list()
            .await
            .expect("list")
            .into_iter()
            .filter(|g| g.netbox_missing)
            .map(|g| g.id)
            .collect();
        assert_eq!(marked, vec![site7], "the mark and the count are one rule");
        assert!(
            folder_prefixes(&pool, site7).await.is_empty(),
            "a subnet of a site that is not active must not stay a Discovery target"
        );
        assert_eq!(
            folder_prefixes(&pool, site_group_id(server, 6)).await.len(),
            3,
            "the active site's prefixes are untouched"
        );
    }

    /// A server row with nothing about it set, for the pure tests.
    fn bare_server() -> NetboxServer {
        NetboxServer {
            id: Uuid::nil(),
            name: "x".into(),
            base_url: "http://x".into(),
            credential_id: Uuid::nil(),
            ca_cert_pem: None,
            enabled: true,
            sync_interval_secs: 3600,
            site_id_field: None,
            api_version: None,
            last_sync_at: None,
            last_sync_ok: None,
            last_sync_error: None,
            sync_requested_at: None,
            sync_started_at: None,
            last_sync_sites: None,
            last_sync_sites_without_site_id: None,
        }
    }

    #[test]
    fn a_request_runs_at_once_and_the_schedule_waits_for_its_interval() {
        let now = chrono::Utc::now();
        let mut s = bare_server();
        s.last_sync_at = Some(now - chrono::Duration::minutes(5));
        assert!(
            !should_sync(&s, now, true, None),
            "synced 5 minutes ago, interval is an hour"
        );

        s.sync_requested_at = Some(now);
        assert!(
            should_sync(&s, now, false, None),
            "a request does not wait for the schedule tick"
        );
        assert!(should_sync(&s, now, true, None));

        // Paused beats a request: pausing means "leave that NetBox alone", and the endpoint refuses
        // a request on a paused server, so one found here predates the pause.
        s.enabled = false;
        assert!(!should_sync(&s, now, false, None));

        let mut due = bare_server();
        due.last_sync_at = Some(now - chrono::Duration::hours(2));
        assert!(
            should_sync(&due, now, true, None),
            "overdue on a schedule tick"
        );
        assert!(
            !should_sync(&due, now, false, None),
            "…but not on a request-only tick: a failing NetBox would otherwise be retried every \
             five seconds, since a failure never moves last_sync_at"
        );
        assert!(should_sync(&bare_server(), now, true, None), "never synced");
    }

    /// ADR-178 decision 2. The wait doubles from a minute and stops at the interval, so a server on a
    /// one-hour cadence that keeps failing is retried hourly — never every 30-second tick.
    #[test]
    fn a_failing_server_waits_longer_after_each_failure_up_to_its_interval() {
        let hour = Duration::from_secs(3600);
        assert_eq!(retry_backoff(0, hour), Duration::ZERO);
        assert_eq!(retry_backoff(1, hour), Duration::from_secs(60));
        assert_eq!(retry_backoff(2, hour), Duration::from_secs(120));
        assert_eq!(retry_backoff(3, hour), Duration::from_secs(240));
        assert_eq!(retry_backoff(7, hour), hour, "capped at the interval");
        assert_eq!(retry_backoff(u32::MAX, hour), hour, "no overflow");
        // A cadence shorter than the base wait is still the ceiling.
        assert_eq!(
            retry_backoff(1, Duration::from_secs(60)),
            Duration::from_secs(60)
        );

        let now = chrono::Utc::now();
        let failing = bare_server(); // never succeeded, so always "overdue"
        let secs = Duration::from_secs;
        assert!(
            !should_sync(&failing, now, true, Some((1, secs(30)))),
            "30 s after the first failure is too soon — this is the tick it used to retry on"
        );
        assert!(should_sync(&failing, now, true, Some((1, secs(61)))));
        assert!(!should_sync(&failing, now, true, Some((3, secs(200)))));
        assert!(should_sync(&failing, now, true, Some((3, secs(241)))));
        assert!(
            !should_sync(&failing, now, false, Some((1, secs(61)))),
            "…and still only on a schedule tick"
        );

        let mut asked = bare_server();
        asked.sync_requested_at = Some(now);
        assert!(
            should_sync(&asked, now, false, Some((5, secs(1)))),
            "a person pressing Sync now does not wait out the backoff"
        );
    }

    #[test]
    fn the_sync_interval_has_a_floor_so_a_bad_row_cannot_spin() {
        let mut s = bare_server();
        assert_eq!(s.interval(), Duration::from_secs(3600));
        // A deliberate short cadence is honoured, then floored — this is the accept side, and
        // without it "always return the default" would satisfy the two corrupt cases below.
        s.sync_interval_secs = 600;
        assert_eq!(s.interval(), Duration::from_secs(600));
        s.sync_interval_secs = 5;
        assert_eq!(s.interval(), MIN_SYNC_INTERVAL, "floored, not honoured");
        // A corrupt row falls back to the usual cadence, NOT to the floor: bad data must not turn
        // into the highest request rate the system allows.
        s.sync_interval_secs = 0;
        assert_eq!(
            s.interval(),
            Duration::from_secs(DEFAULT_SYNC_INTERVAL_SECS)
        );
        s.sync_interval_secs = -5;
        assert_eq!(
            s.interval(),
            Duration::from_secs(DEFAULT_SYNC_INTERVAL_SECS)
        );
    }

    /// The read-only promise (ADR-100 decision 1) as a check rather than as prose.
    ///
    /// ⚠️ Reads through `module_source`, never `include_str!` — that accessor drops this test
    /// module, so the forbidden needles below cannot match the lines they are written on.
    /// A literal matched against a file's own raw text passes forever, which is the quiet half of
    /// the failure `assert_no_file_matches_a_literal_against_its_own_text` exists for.
    #[test]
    fn the_client_only_ever_issues_reads() {
        let src = crate::module_source::code("src", "lib");
        for forbidden in [".post(", ".put(", ".patch(", ".send_form("] {
            assert!(
                !src.contains(forbidden),
                "netbox.rs must issue no {forbidden} — the integration is strictly read-only \
                 (ADR-100 decision 1), and Yagra is not the source of truth for NetBox's data"
            );
        }
        // The accept side. Without it a file that stopped issuing HTTP at all — or that this
        // reader returned empty for — would satisfy every assertion above.
        assert!(
            src.contains("fn get(&self, path_and_query: &str)"),
            "…and it must still be the module that does the reading"
        );
    }

    /// Decision 2's centre, as a build failure rather than as a comment.
    #[test]
    fn the_folder_upsert_never_writes_the_operators_column() {
        let src = crate::module_source::code("src", "lib");
        // Slice exactly the one statement, from its INSERT to the start of the next one. A
        // fixed-length window would drift with formatting and could silently include or exclude
        // the clause under test.
        let start = src
            .find("INSERT INTO node_groups")
            .expect("the node_groups upsert is here");
        let end = src[start..]
            .find("INSERT INTO netbox_groups")
            .map_or(src.len(), |o| start + o);
        let stmt = &src[start..end];
        assert!(
            stmt.contains("ON CONFLICT (id) DO UPDATE SET"),
            "the slice must actually contain the upsert's SET clause, or every assertion below \
             is vacuous"
        );
        assert!(
            !stmt.contains("pool"),
            "the node_groups upsert must never write `pool` — that column is the operator's \
             (ADR-100 decision 2), and overwriting it would undo their poller placement on \
             every sync"
        );
        // ADR-162 decision 7, as a build failure rather than as a comment: seeded on the INSERT,
        // never rewritten. The scope a folder's `sort_order` lives in is shared with its nodes, so
        // a sync that rewrote it would move every synced folder above every node, every cycle.
        assert!(
            !stmt.contains("sort_order = EXCLUDED.sort_order"),
            "the node_groups upsert must not rewrite `sort_order` on conflict (ADR-162 decision 7)"
        );
        // Accept side: it must still be SEEDED, or a folder a sync creates lands at the DEFAULT 0
        // and sits above everything in its scope — and the ban above would pass just as well.
        assert!(
            stmt.contains("sort_order, latitude"),
            "the node_groups INSERT must still name `sort_order` in its column list"
        );
        // Accept side: the four columns NetBox *does* own must be in there, or a statement that
        // updates nothing would satisfy the ban above.
        for owned in [
            "name = EXCLUDED.name",
            "parent_id = EXCLUDED.parent_id",
            "latitude = EXCLUDED.latitude",
            "longitude = EXCLUDED.longitude",
            // ADR-226 decision 6: NetBox owns its own column, never the one a person writes.
            "netbox_time_zone = EXCLUDED.netbox_time_zone",
        ] {
            assert!(stmt.contains(owned), "{owned} must be synced");
        }
    }

    // ---------------------------------------------------------------------------------------
    // decision 9 — the site-code prefix
    // ---------------------------------------------------------------------------------------

    #[test]
    fn the_stored_spelling_round_trips_and_refuses_what_it_cannot_read() {
        for f in SiteIdField::BUILT_INS {
            let stored = f.as_stored();
            assert_eq!(
                SiteIdField::parse(&stored),
                Some(f.clone()),
                "{stored} must survive the trip through the column"
            );
        }
        let custom = SiteIdField::Custom("site_id".to_owned());
        assert_eq!(custom.as_stored(), "cf:site_id");
        assert_eq!(SiteIdField::parse("cf:site_id"), Some(custom));
        // Surrounding whitespace is an operator's paste, not a different field.
        assert_eq!(SiteIdField::parse("  slug\n"), Some(SiteIdField::Slug));

        // Refused, and this is the API edge's 400: a value that cannot be read must never reach a
        // sync, where it would fail an hour later in a log.
        for bad in [
            "",
            "cf:",
            "name",
            "Slug",
            "cf:site id",
            "cf:site-id",
            "cf:../etc/passwd",
            "custom_fields.site_id",
        ] {
            assert_eq!(SiteIdField::parse(bad), None, "{bad:?} must be refused");
        }
        // Bounded, so a pathological key cannot be stored.
        assert!(SiteIdField::parse(&format!("cf:{}", "a".repeat(MAX_FIELD_KEY))).is_some());
        assert!(SiteIdField::parse(&format!("cf:{}", "a".repeat(MAX_FIELD_KEY + 1))).is_none());
    }

    #[test]
    fn a_custom_fields_value_is_only_used_when_it_is_a_scalar() {
        let base = site(6, "Matsuyama Home", Some(6), None);
        let cf = SiteIdField::Custom("site_id".to_owned());

        // The lab's actual shape.
        let s = with_cf(base.clone(), "site_id", serde_json::json!("JPMYJ01"));
        assert_eq!(cf.value_of(&s).as_deref(), Some("JPMYJ01"));
        // A number is a usable code; NetBox returns integer custom fields unquoted.
        let s = with_cf(base.clone(), "site_id", serde_json::json!(17));
        assert_eq!(cf.value_of(&s).as_deref(), Some("17"));

        // 🚨 The shapes that must NOT become part of a folder name. Each of these is a real NetBox
        // custom-field type (boolean, multiselect, object), and rendering any of them would put
        // serialised JSON in the monitoring tree.
        for junk in [
            serde_json::json!(true),
            serde_json::json!(null),
            serde_json::json!(["a", "b"]),
            serde_json::json!({"id": 1}),
            serde_json::json!(""),
            serde_json::json!("   "),
        ] {
            let s = with_cf(base.clone(), "site_id", junk.clone());
            assert_eq!(cf.value_of(&s), None, "{junk} must not become a prefix");
        }
        // A key NetBox did not send at all.
        assert_eq!(cf.value_of(&base), None);

        // Whitespace around a real value is trimmed rather than carried into the name.
        let s = with_cf(base, "site_id", serde_json::json!("  JPMYJ01 "));
        assert_eq!(cf.value_of(&s).as_deref(), Some("JPMYJ01"));
    }

    #[test]
    fn the_folder_name_is_the_code_a_space_and_the_netbox_name() {
        let plain = site(6, "Matsuyama Home", Some(6), None);
        let coded = with_cf(plain.clone(), "site_id", serde_json::json!("JPMYJ01"));
        let cf = SiteIdField::Custom("site_id".to_owned());

        assert_eq!(
            site_folder_name(Some(&cf), &coded),
            "JPMYJ01 Matsuyama Home",
            "the exact format that was asked for"
        );
        // No field configured, and a configured field with nothing in it, are the same output —
        // the difference between them is the count, not the name.
        assert_eq!(site_folder_name(None, &coded), "Matsuyama Home");
        assert_eq!(site_folder_name(Some(&cf), &plain), "Matsuyama Home");
        // `facility` is the field NetBox provides for this and the lab leaves empty, which is the
        // whole reason the source is a setting.
        assert_eq!(
            site_folder_name(Some(&SiteIdField::Facility), &coded),
            "Matsuyama Home"
        );
        assert_eq!(
            site_folder_name(Some(&SiteIdField::Slug), &coded),
            "matsuyama-home Matsuyama Home"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_site_code_prefixes_the_site_folders_and_leaves_the_regions_alone(
        pool: sqlx::PgPool,
    ) {
        let (repo, server) = lab_server(&pool).await;
        let cf = SiteIdField::Custom("site_id".to_owned());

        let report = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites_with_codes(),
            None,
            Some(&cf),
        )
        .await
        .expect("sync");
        assert_eq!(report.sites_without_site_id, 0);

        // The two Sites carry their code; the three Regions do not, because decision 9 is
        // Site-only (the lab's regions have no custom fields at all).
        assert_eq!(
            folder(&pool, site_group_id(server, 6)).await.expect("6").0,
            "JPMYJ01 Matsuyama Home"
        );
        assert_eq!(
            folder(&pool, site_group_id(server, 7)).await.expect("7").0,
            "JPYOK01 Yokohama Home"
        );
        for (id, name) in [(2, "Japan"), (6, "Ehime"), (7, "Kanagawa")] {
            assert_eq!(
                folder(&pool, region_group_id(server, id))
                    .await
                    .expect(name)
                    .0,
                name,
                "a region's name is untouched"
            );
        }
        assert_eq!(
            yagra_base::pgtest::rows(&pool, "node_groups").await,
            5,
            "no new folders"
        );
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn choosing_an_empty_field_keeps_the_bare_name_and_says_how_many(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;

        // 🚨 The failure this test is about: `facility` is empty on every lab site, so choosing it
        // changes nothing at all. Without the count, "I picked the wrong field" and "this feature
        // does not work" produce identical output — no error, no diff, nothing.
        let report = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites_with_codes(),
            None,
            Some(&SiteIdField::Facility),
        )
        .await
        .expect("sync");
        assert_eq!(report.sites, 2);
        assert_eq!(
            report.sites_without_site_id, 2,
            "both sites have an empty facility, and the operator has to be able to see that"
        );
        assert_eq!(
            folder(&pool, site_group_id(server, 6)).await.expect("6").0,
            "Matsuyama Home"
        );

        // Nothing configured is not the same question: nothing was asked for, so nothing is
        // missing. A non-zero count here would cry wolf on every deployment that never wanted a
        // prefix — which is all of them by default.
        let report = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites_with_codes(),
            None,
            None,
        )
        .await
        .expect("sync");
        assert_eq!(report.sites_without_site_id, 0);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn changing_the_field_renames_the_folders_and_keeps_the_operators_pool(
        pool: sqlx::PgPool,
    ) {
        let (repo, server) = lab_server(&pool).await;
        let sites = lab_sites_with_codes();
        let matsuyama = site_group_id(server, 6);
        let cf = SiteIdField::Custom("site_id".to_owned());

        apply(&repo, server, &lab_regions(), &sites, None, None)
            .await
            .expect("sync 1");
        assert_eq!(
            folder(&pool, matsuyama).await.expect("6").0,
            "Matsuyama Home"
        );

        // The operator sets a pool on the folder, which is theirs (decision 2).
        sqlx::query("UPDATE node_groups SET pool = 'site-a' WHERE id = $1")
            .bind(matsuyama)
            .execute(&pool)
            .await
            .expect("set pool");

        // Turning the setting on renames in place: `name = EXCLUDED.name` every cycle, so there is
        // no migration of existing rows to perform — and none is wanted.
        apply(&repo, server, &lab_regions(), &sites, None, Some(&cf))
            .await
            .expect("sync 2");
        let (name, _, _, _, pool_col) = folder(&pool, matsuyama).await.expect("6");
        assert_eq!(name, "JPMYJ01 Matsuyama Home");
        assert_eq!(
            pool_col.as_deref(),
            Some("site-a"),
            "renaming a folder must not touch the column the operator owns"
        );

        // And off again, which is what makes the setting reversible without a data fix.
        apply(&repo, server, &lab_regions(), &sites, None, None)
            .await
            .expect("sync 3");
        assert_eq!(
            folder(&pool, matsuyama).await.expect("6").0,
            "Matsuyama Home"
        );
        assert_eq!(yagra_base::pgtest::rows(&pool, "node_groups").await, 5);
    }

    #[test]
    fn a_custom_field_definition_is_narrowed_on_both_netbox_spellings() {
        let def = |data_type: &str, four: bool, three: bool| CustomFieldDef {
            name: "site_id".to_owned(),
            label: "Site ID".to_owned(),
            data_type: data_type.to_owned(),
            object_types: if four {
                vec!["dcim.site".to_owned()]
            } else {
                vec![]
            },
            content_types: if three {
                vec!["dcim.site".to_owned()]
            } else {
                vec![]
            },
        };

        // 4.x says `object_types`, 3.x says `content_types`. Both must be accepted, because the
        // listing is fetched unfiltered precisely so this decision is made here.
        assert!(def("string", true, false).applies_to_site());
        assert!(def("string", false, true).applies_to_site());
        assert!(!def("string", false, false).applies_to_site());

        // ⚠️ Allow-list, not deny-list: only shapes that can become a code are offered. An unknown
        // spelling is left out, so the visible failure is "my field is missing from the list"
        // rather than a folder named after a serialised object.
        assert!(def("string", true, false).is_scalar());
        assert!(def("integer", true, false).is_scalar());
        assert!(def("decimal", true, false).is_scalar());
        for junk in ["boolean", "object", "array", "json", "datetime", ""] {
            assert!(!def(junk, true, false).is_scalar(), "{junk} is not a code");
        }
    }

    #[test]
    fn the_site_payload_deserialises_every_field_a_prefix_can_come_from() {
        // The lab's real response, trimmed to the fields this module reads. Verbatim rather than
        // hand-shaped: this integration has already been wrong once about a NetBox field's form.
        let body = r#"{"count":1,"next":null,"results":[
            {"id":6,"name":"Matsuyama Home","slug":"matsuyama-home",
             "region":{"id":6,"name":"Ehime","slug":"ehime","_depth":1},
             "facility":"","description":"",
             "latitude":33.850422,"longitude":132.775909,
             "custom_fields":{"site_id":"JPMYJ01"}}]}"#;
        let page: Page<NetboxSite> = serde_json::from_str(body).expect("parse sites");
        let s = &page.results[0];
        assert_eq!(s.slug.as_deref(), Some("matsuyama-home"));
        assert_eq!(s.facility.as_deref(), Some(""), "empty, not absent");
        assert_eq!(
            SiteIdField::Custom("site_id".to_owned())
                .value_of(s)
                .as_deref(),
            Some("JPMYJ01")
        );

        // An older NetBox, or a caller whose permissions hide these, simply omits them — and a
        // folder tree must not fail to sync over a naming preference.
        let bare = r#"{"count":1,"next":null,"results":[{"id":9,"name":"No Region"}]}"#;
        let page: Page<NetboxSite> = serde_json::from_str(bare).expect("parse bare site");
        assert!(page.results[0].custom_fields.is_empty());
        assert_eq!(
            site_folder_name(Some(&SiteIdField::Slug), &page.results[0]),
            "No Region"
        );
    }

    // ---------------------------------------------------------------------------------------
    // prefixes (ADR-100 decision 10 / Inc.4)
    // ---------------------------------------------------------------------------------------

    /// The lab's four prefixes, verbatim from `GET /api/ipam/prefixes/` on 2026-09-04.
    ///
    /// ⚠️ Every one is `scope_type: "dcim.site"` — there is no `site` field on this NetBox at all.
    /// Copying the live payload rather than inventing one is what made that visible; a fixture
    /// built from what the reader expects would have agreed with a reader that only knew 3.x.
    fn lab_prefixes() -> Vec<NetboxPrefix> {
        vec![
            scoped_prefix(1, "192.168.1.0/24", "Matsuyama LAN", "dcim.site", 6),
            scoped_prefix(2, "192.168.2.0/24", "Matsuyama NAS", "dcim.site", 6),
            scoped_prefix(3, "192.168.255.0/24", "Matsuyama VPN pool", "dcim.site", 6),
            scoped_prefix(4, "192.168.0.0/24", "Yokohama LAN", "dcim.site", 7),
        ]
    }

    fn scoped_prefix(
        id: i64,
        prefix: &str,
        description: &str,
        scope_type: &str,
        scope_id: i64,
    ) -> NetboxPrefix {
        NetboxPrefix {
            id,
            prefix: prefix.to_owned(),
            description: Some(description.to_owned()),
            scope_type: Some(scope_type.to_owned()),
            scope_id: Some(scope_id),
            site: None,
        }
    }

    /// Every prefix stored against one folder, ordered as the API returns them.
    async fn folder_prefixes(pool: &sqlx::PgPool, group: Uuid) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT prefix::TEXT, description FROM node_group_prefixes \
             WHERE group_id = $1 ORDER BY prefix",
        )
        .bind(group)
        .fetch_all(pool)
        .await
        .expect("read prefixes")
    }

    #[test]
    fn a_prefix_scope_is_read_in_both_netbox_dialects() {
        // 4.x, the shape the lab actually sends.
        assert_eq!(
            scoped_prefix(1, "10.0.0.0/24", "", "dcim.site", 6).scope(),
            Some((ObjectKind::Site, 6))
        );
        assert_eq!(
            scoped_prefix(2, "10.0.1.0/24", "", "dcim.region", 2).scope(),
            Some((ObjectKind::Region, 2))
        );
        // A scope Yagra has no folder for. Not an error and not a guess — simply unattached.
        assert_eq!(
            scoped_prefix(3, "10.0.2.0/24", "", "dcim.location", 9).scope(),
            None
        );
        assert_eq!(
            scoped_prefix(4, "10.0.3.0/24", "", "tenancy.tenant", 1).scope(),
            None
        );

        // 3.x: no scope pair at all, a plain `site`.
        let legacy = NetboxPrefix {
            id: 5,
            prefix: "10.0.4.0/24".to_owned(),
            description: None,
            scope_type: None,
            scope_id: None,
            site: Some(NestedRef { id: 6 }),
        };
        assert_eq!(legacy.scope(), Some((ObjectKind::Site, 6)));

        // A global prefix: attached to nothing in either dialect.
        let global = NetboxPrefix {
            id: 6,
            prefix: "10.0.5.0/24".to_owned(),
            description: None,
            scope_type: None,
            scope_id: None,
            site: None,
        };
        assert_eq!(global.scope(), None);
    }

    /// 🚨 A 4.x row scoped to something Yagra does not model must not fall through to `site`.
    ///
    /// The fallback exists for 3.x, where `scope_type` is absent. If it were reached whenever the
    /// scope lookup failed, a prefix moved from a Site to a Location in NetBox would keep the old
    /// attachment — the stale field is still populated on some 4.x deployments mid-upgrade.
    #[test]
    fn a_modern_row_with_an_unmodelled_scope_does_not_fall_back_to_site() {
        let mut p = scoped_prefix(1, "10.0.0.0/24", "", "dcim.location", 9);
        p.site = Some(NestedRef { id: 6 });
        assert_eq!(p.scope(), None);
    }

    /// Every `ObjectKind` has a NetBox scope spelling, and no two share one.
    #[test]
    fn every_object_kind_has_a_distinct_netbox_scope_type() {
        let tokens: Vec<&str> = ObjectKind::ALL
            .iter()
            .copied()
            .map(ObjectKind::netbox_scope_type)
            .collect();
        assert_eq!(tokens.len(), ObjectKind::ALL.len());
        for t in &tokens {
            assert!(
                t.starts_with("dcim."),
                "{t} is not an app-labelled model name"
            );
            assert_eq!(
                tokens.iter().filter(|o| *o == t).count(),
                1,
                "{t} is claimed by two kinds"
            );
        }
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_labs_prefixes_land_on_the_sites_they_name(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let report = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("apply");

        assert_eq!(report.prefixes, 4);
        assert_eq!(report.prefixes_skipped, 0);
        assert!(report.prefixes_readable);

        assert_eq!(
            folder_prefixes(&pool, site_group_id(server, 6)).await,
            vec![
                ("192.168.1.0/24".to_owned(), "Matsuyama LAN".to_owned()),
                ("192.168.2.0/24".to_owned(), "Matsuyama NAS".to_owned()),
                (
                    "192.168.255.0/24".to_owned(),
                    "Matsuyama VPN pool".to_owned()
                ),
            ]
        );
        assert_eq!(
            folder_prefixes(&pool, site_group_id(server, 7)).await,
            vec![("192.168.0.0/24".to_owned(), "Yokohama LAN".to_owned())]
        );
        // Regions carry none — the lab has no region-scoped prefix, which is the measurement the
        // "a Region folder offers only its own" decision rests on.
        assert!(folder_prefixes(&pool, region_group_id(server, 6))
            .await
            .is_empty());

        // Every row the run refreshed carries the run's start, never the moment it was written:
        // a clock that steps back between the two would otherwise let the run's own sweep delete
        // what it had just stored (`SyncReport::started_at`).
        for table in ["node_group_prefixes", "netbox_groups"] {
            let (rows, off): (i64, i64) = sqlx::query_as(&format!(
                "SELECT count(*), count(*) FILTER (WHERE last_seen_at <> $1) FROM {table}"
            ))
            .bind(report.started_at)
            .fetch_one(&pool)
            .await
            .expect("read stamps");
            assert!(rows > 0, "{table} holds no row, so nothing was checked");
            assert_eq!(
                off, 0,
                "{table}: a row stamped with something but the run's start"
            );
        }
    }

    /// A prefix NetBox has stopped listing is **deleted**, and its neighbours are not disturbed.
    ///
    /// This is where decision 10 departs from decision 5, so it is worth a test of its own: for a
    /// folder the answer is "mark it", for a prefix it is "drop it", and the reason is that
    /// dropping one destroys nothing (migration 0104's header).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_prefix_netbox_stopped_listing_is_removed(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("first");

        // The VPN pool is decommissioned in NetBox.
        let remaining: Vec<NetboxPrefix> =
            lab_prefixes().into_iter().filter(|p| p.id != 3).collect();
        let second = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&remaining),
            None,
        )
        .await
        .expect("second");

        assert_eq!(second.prefixes, 3);
        assert_eq!(
            folder_prefixes(&pool, site_group_id(server, 6))
                .await
                .into_iter()
                .map(|(p, _)| p)
                .collect::<Vec<_>>(),
            vec!["192.168.1.0/24".to_owned(), "192.168.2.0/24".to_owned()],
            "the removed one is gone and the other two are untouched"
        );
    }

    /// 🚨 ADR-178 decision 1: a range the operator typed onto a NetBox folder is **theirs**, even when
    /// NetBox later lists the same CIDR — the sync neither takes it over nor sweeps it away.
    ///
    /// Before the fix the second `apply` set `netbox_server_id` and replaced the description, and
    /// the third deleted the row the operator had typed.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_hand_typed_range_is_never_taken_over_or_swept_by_a_sync(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        // The folders first, with nothing NetBox claims yet.
        apply(&repo, server, &lab_regions(), &lab_sites(), Some(&[]), None)
            .await
            .expect("folders");
        let site = site_group_id(server, 6);
        sqlx::query(
            "INSERT INTO node_group_prefixes (group_id, prefix, description) \
             VALUES ($1, '192.168.1.0/24', 'typed by hand')",
        )
        .bind(site)
        .execute(&pool)
        .await
        .expect("manual range");

        let owner = |pool: sqlx::PgPool| async move {
            sqlx::query_as::<_, (Option<Uuid>, String)>(
                "SELECT netbox_server_id, description FROM node_group_prefixes \
                 WHERE group_id = $1 AND prefix = '192.168.1.0/24'",
            )
            .bind(site)
            .fetch_optional(&pool)
            .await
            .expect("read")
        };

        // NetBox now lists the same CIDR on that site.
        let report = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("second");
        assert_eq!(
            report.prefixes, 4,
            "the range is on the folder, so it counts"
        );
        assert_eq!(
            owner(pool.clone()).await,
            Some((None, "typed by hand".to_owned())),
            "still the operator's row, with the operator's description"
        );
        // The accept side: NetBox's own rows on the same folder were written as usual.
        assert_eq!(folder_prefixes(&pool, site).await.len(), 3);

        // NetBox drops it. The sweep is NetBox's, so the operator's row stays.
        let without: Vec<NetboxPrefix> = lab_prefixes().into_iter().filter(|p| p.id != 1).collect();
        apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&without),
            None,
        )
        .await
        .expect("third");
        assert_eq!(
            owner(pool.clone()).await,
            Some((None, "typed by hand".to_owned()))
        );
    }

    /// 🚨 A listing the token may not read leaves the stored prefixes **alone**.
    ///
    /// The failure this exists for: losing `ipam.view_prefix` would otherwise sweep every site's
    /// target list away on the next sync and report success, because "NetBox listed none" and "we
    /// were not allowed to ask" would have been the same value.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_refused_prefix_listing_neither_writes_nor_sweeps(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("first");

        let refused = apply(&repo, server, &lab_regions(), &lab_sites(), None, None)
            .await
            .expect("second");
        assert!(!refused.prefixes_readable);
        assert_eq!(refused.prefixes, 0);
        assert_eq!(
            folder_prefixes(&pool, site_group_id(server, 6)).await.len(),
            3,
            "a refusal must not be read as 'netbox has none'"
        );

        // …whereas an empty *readable* listing does sweep, because NetBox now claims none.
        let empty = apply(&repo, server, &lab_regions(), &lab_sites(), Some(&[]), None)
            .await
            .expect("third");
        assert!(empty.prefixes_readable);
        assert!(folder_prefixes(&pool, site_group_id(server, 6))
            .await
            .is_empty());
    }

    /// 🚨 A clock that has stepped back since the last run still sweeps and marks what that run
    /// left (ADR-178 decision 8).
    ///
    /// The step is staged rather than waited for: the first run's stamps are moved an hour ahead
    /// of the clock, which is what a run stamped just before a step back looks like to the next.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_clock_that_stepped_back_still_sweeps_the_last_runs_rows(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let first = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("first");
        repo.record_success(server, &first, None)
            .await
            .expect("record");
        for sql in [
            "UPDATE netbox_groups SET last_seen_at = last_seen_at + interval '1 hour'",
            "UPDATE node_group_prefixes SET last_seen_at = last_seen_at + interval '1 hour'",
            "UPDATE netbox_servers SET last_sync_at = last_sync_at + interval '1 hour'",
        ] {
            sqlx::query(sql)
                .execute(&pool)
                .await
                .expect("stage the step");
        }

        // NetBox now lists no prefix and no site: every prefix goes, every site folder is missing.
        let second = apply(&repo, server, &lab_regions(), &[], Some(&[]), None)
            .await
            .expect("second");
        assert!(
            second.started_at > first.started_at + chrono::Duration::minutes(59),
            "the run must start after the stamps the last one left, whatever the clock reads"
        );
        assert!(folder_prefixes(&pool, site_group_id(server, 6))
            .await
            .is_empty());
        repo.record_success(server, &second, None)
            .await
            .expect("record");
        assert!(
            repo.count_missing(server).await.expect("missing") > 0,
            "the sites the first run stamped must read as missing"
        );
    }

    /// A prefix that reaches no folder is counted, and does not take the sync down with it.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn prefixes_that_reach_no_folder_are_counted_not_fatal(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let mut prefixes = lab_prefixes();
        // A Location — Yagra models no such folder (decision 4 declined Location deliberately).
        prefixes.push(scoped_prefix(
            10,
            "10.1.0.0/24",
            "Rack row A",
            "dcim.location",
            3,
        ));
        // A site this run never saw: the foreign key would abort the whole sync.
        prefixes.push(scoped_prefix(
            11,
            "10.2.0.0/24",
            "Elsewhere",
            "dcim.site",
            999,
        ));
        // Not an address at all: PostgreSQL refuses the row, and only that row.
        prefixes.push(scoped_prefix(12, "not-a-prefix", "Broken", "dcim.site", 6));

        let report = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&prefixes),
            None,
        )
        .await
        .expect("apply must survive all three");

        assert_eq!(report.prefixes, 4, "the four real ones still landed");
        assert_eq!(report.prefixes_skipped, 3);
    }

    /// Host bits are canonicalised rather than refused — `192.168.1.5/24` becomes the network.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_prefix_with_host_bits_is_stored_as_its_network(pool: sqlx::PgPool) {
        let (repo, server) = lab_server(&pool).await;
        let prefixes = vec![scoped_prefix(1, "192.168.1.5/24", "Sloppy", "dcim.site", 6)];
        let report = apply(
            &repo,
            server,
            &lab_regions(),
            &lab_sites(),
            Some(&prefixes),
            None,
        )
        .await
        .expect("apply");
        assert_eq!(report.prefixes_skipped, 0);
        assert_eq!(
            folder_prefixes(&pool, site_group_id(server, 6)).await,
            vec![("192.168.1.0/24".to_owned(), "Sloppy".to_owned())],
            "a plain ::cidr cast would have refused this row"
        );
    }

    /// Two NetBox servers do not sweep each other's prefixes away.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn one_servers_sync_leaves_another_servers_prefixes_alone(pool: sqlx::PgPool) {
        let (repo, first) = lab_server(&pool).await;
        let cred = yagra_base::pgtest::credential(&pool, "netbox-token-2", KIND_NETBOX_TOKEN).await;
        let second = repo
            .create("lab2", "http://10.0.0.14:8001", cred, None, 3600, None)
            .await
            .expect("second server");

        apply(
            &repo,
            first,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("first server");
        apply(
            &repo,
            second,
            &lab_regions(),
            &lab_sites(),
            Some(&lab_prefixes()),
            None,
        )
        .await
        .expect("second server");

        // The second server now lists nothing. Only its own rows go.
        apply(&repo, second, &lab_regions(), &lab_sites(), Some(&[]), None)
            .await
            .expect("second server, empty");

        assert_eq!(
            folder_prefixes(&pool, site_group_id(first, 6)).await.len(),
            3
        );
        assert!(folder_prefixes(&pool, site_group_id(second, 6))
            .await
            .is_empty());
    }

    /// ADR-184 Inc.13: both listings walk the one loop, against a NetBox served under a path. Its
    /// `next` names NetBox's own host and repeats the prefix; the second request must go to the
    /// address we validated, once-prefixed, with the token.
    #[tokio::test]
    async fn a_listing_under_a_base_path_reads_both_pages_from_the_validated_host() {
        let page = |next: &str, id: u32| {
            format!(
                r#"{{"count":2,"next":{next},"previous":null,"results":[
                   {{"id":{id},"name":"site-{id}","slug":"site-{id}","region":null,
                     "latitude":null,"longitude":null}}]}}"#
            )
        };
        let (addr, seen) = yagra_base::httpfake::serve(vec![
            (
                200,
                page(
                    r#""https://netbox.example.com/netbox/api/dcim/sites/?limit=250&offset=250""#,
                    1,
                ),
            ),
            (200, page("null", 2)),
        ])
        .await;
        let client = NetboxClient::new(
            &format!("http://localhost:{}/netbox", addr.port()),
            "t0k",
            None,
        )
        .expect("a hostname is not refused");
        let sites = client.sites().await.expect("both pages read");
        assert_eq!(sites.iter().map(|s| s.id).collect::<Vec<_>>(), vec![1, 2]);
        let seen = seen.lock().unwrap();
        let paths: Vec<&str> = seen.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "/netbox/api/dcim/sites/?limit=250",
                "/netbox/api/dcim/sites/?limit=250&offset=250",
            ]
        );
        assert!(seen.iter().all(|r| r.head.contains("Token t0k")));
    }

    /// The one difference the two listings keep: a refused first page is an answer for an optional
    /// listing and an error for a required one.
    #[tokio::test]
    async fn a_refused_first_page_is_an_answer_only_where_the_listing_is_optional() {
        let (addr, _) = yagra_base::httpfake::serve(vec![(403, "{}".to_owned())]).await;
        let client =
            NetboxClient::new(&format!("http://localhost:{}", addr.port()), "t", None).unwrap();
        assert!(client
            .prefixes()
            .await
            .expect("a refusal is an answer")
            .is_none());
        let (addr, _) = yagra_base::httpfake::serve(vec![(403, "{}".to_owned())]).await;
        let client =
            NetboxClient::new(&format!("http://localhost:{}", addr.port()), "t", None).unwrap();
        assert!(
            client.sites().await.is_err(),
            "a required listing must not read as empty"
        );
    }
}
