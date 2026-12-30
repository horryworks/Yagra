// SPDX-License-Identifier: AGPL-3.0-only
//! Small helpers shared by every domain in the API layer.
//!
//! Both of these were declared *inside* a domain's banner-delimited block in `mod.rs` while being
//! called from several others — `parse_rfc3339` from the maintenance block, `now_unix_s` from the
//! config block. That is invisible while everything is one file and a compile error the moment a
//! domain moves out, so they are hoisted here ahead of the migration rather than during it.
//!
//! Keep this module for things with no better home. Anything that is really about errors belongs in
//! [`super::error`], anything about request identity or guards in [`super::extract`].

use super::ApiError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Deserialize into `Some`, so an explicit `null` survives as `Some(None)` while an absent field
/// stays `None`. The standard three-state idiom for a JSON field that can be unset, set, or
/// cleared.
///
/// 🚨 `#[serde(default)]` alone does **not** do this for an `Option<Option<T>>`: serde reads `null`
/// as the outer `None`, so a request to clear the field is answered with a success that kept it.
pub(super) fn deserialize_some<'de, T, D>(d: D) -> Result<Option<T>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(d).map(Some)
}

/// Edge cap on an **opaque operator-authored JSON document** — a dashboard layout, a report spec.
///
/// These are bodies the backend stores without interpreting, so nothing downstream will reject an
/// absurd one; the only defence is a size check before the DB. One constant because it is one
/// policy, not a coincidence: the reports block already wrote
/// `const MAX_REPORT_SPEC_BYTES = MAX_DASHBOARD_BYTES`, reaching into the dashboard block for it,
/// which would have become a compile error the moment either domain moved out.
pub(crate) const MAX_JSON_DOC_BYTES: usize = 262_144;

/// Validate an **opaque client-authored JSON document** — the shape the backend stores without
/// interpreting.
///
/// Two checks, and they are the only two the server can be responsible for: the body is a JSON
/// object (not an array or a scalar, which the client could not read back as a document), and it is
/// small enough not to be an attack. Each caller supplies its own typed error codes, because the
/// WebUI branches on them, and its own cap, because "how big is reasonable" is a per-domain
/// judgement — a dashboard layout and a preferences blob are not the same kind of thing.
pub(crate) fn validate_opaque_doc(
    body: &serde_json::Value,
    invalid_code: &'static str,
    too_large_code: &'static str,
    noun: &str,
    max_bytes: usize,
) -> Result<(), ApiError> {
    if !body.is_object() {
        return Err(ApiError::bad_request(
            invalid_code,
            format!("{noun} must be a JSON object"),
        ));
    }
    // `to_vec` failing means the value cannot be serialized at all; treat that as over-size rather
    // than letting it through unmeasured.
    if serde_json::to_vec(body).map_or(usize::MAX, |v| v.len()) > max_bytes {
        return Err(ApiError::payload_too_large(
            too_large_code,
            format!("{noun} exceeds {max_bytes} bytes"),
        ));
    }
    Ok(())
}

/// How many tokens one comma-separated set parameter may name.
///
/// Not a query-cost guard — that was measured and there isn't one: on 6.7M events an `in(…)` list
/// covering every stored value cost what a single value cost. It is a **request-size** guard, the
/// same reason a term is capped in chars, and it is deliberately far above the largest closed set
/// this API has (`syslog_severity`, 8 values). Do not read it as a sibling of `NAME_SEARCH_NODE_LIMIT`
/// or `STATS_SCOPE_NODE_LIMIT` in [`super::eventlog`]: those two bound how much *work* a query does,
/// and their values were chosen from that.
pub(crate) const FILTER_SET_MAX_TOKENS: usize = 32;

/// Split a comma-separated set parameter into trimmed, de-duplicated tokens, preserving order.
///
/// `Some("")` yields an empty set, which means *unfiltered* — the same as omitting the parameter.
/// That is deliberate: the WebUI clears a filter by writing an empty value before it removes the
/// key, and a client that sends `kind=` should get the unfiltered list rather than a 400 or,
/// worse, a set containing one empty string that matches nothing.
pub(crate) fn split_set(raw: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in raw.unwrap_or_default().split(',') {
        let tok = tok.trim();
        if !tok.is_empty() && !out.iter().any(|v| v == tok) {
            out.push(tok.to_owned());
        }
    }
    out
}

/// `a, b or c` — the human half of a rejection message, built from the enum that defines the set.
///
/// Beside [`parse_set`] for the reason that helper is here: the spelling is the contract. Both
/// edges hand the same sentence to a caller who names a value outside the set, and a hand-written
/// one rots the moment the enum grows — `list_thresholds` said "global, profile, group or node"
/// for as long as `ScopeLevel` had six variants, so an operator asking for a folder-group or
/// port rule was told, wrongly, that no such level existed.
pub(crate) fn token_list<'a>(tokens: impl Iterator<Item = &'a str>) -> String {
    let all: Vec<&'a str> = tokens.collect();
    match all.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, head)) => format!("{} or {last}", head.join(", ")),
    }
}

/// Validate one set parameter: cap its size, then map each token through `parse`, rejecting the
/// first one that is not a member. Rejecting rather than dropping is the whole point — a dropped
/// token silently widens the result to everything, and the operator reads the widened list as the
/// answer to the question they asked.
///
/// **This lives here rather than in one domain because the spelling is the contract.** It was
/// `eventlog`'s private helper while events were the only multi-value surface; when alert history,
/// audit, thresholds and findings each gained set parameters (ADR-053 Inc.4b), a second copy would
/// have been four chances to differ from Events on the empty-string case, the cap, or whether an
/// unknown token is rejected or dropped — and the *dropped* spelling is the one that fails silently.
pub(crate) fn parse_set<T>(
    field: &str,
    raw: Option<&str>,
    allowed: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Vec<T>, ApiError> {
    parse_set_with(
        "invalid_filter",
        field,
        raw,
        |_| format!("{field} must be {allowed}"),
        parse,
    )
}

/// [`parse_set`] with the rejection's error code and message chosen by the caller.
///
/// For the endpoints whose single-value predecessors answered a *specific* code the WebUI branches
/// on — `invalid_tool`, `invalid_severity` on the findings search. Widening those to the shared
/// `invalid_filter` while adding multi-value support would have been a silent contract change on a
/// surface that already had a client reading the code.
pub(crate) fn parse_set_with<T>(
    code: &'static str,
    field: &str,
    raw: Option<&str>,
    message: impl Fn(&str) -> String,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Vec<T>, ApiError> {
    let tokens = split_set(raw);
    if tokens.len() > FILTER_SET_MAX_TOKENS {
        return Err(ApiError::bad_request(
            "invalid_filter",
            format!("{field} may name at most {FILTER_SET_MAX_TOKENS} values"),
        ));
    }
    tokens
        .iter()
        .map(|t| parse(t).ok_or_else(|| ApiError::bad_request(code, message(t))))
        .collect()
}

/// The id of a freshly created resource — the whole body of a `201`.
///
/// Deliberately one shape for every creator. The `json!({"id": …})` literal it replaces was written
/// out per handler, which is how `{"id": …}` and `{"node_id": …}` both ended up in this API for the
/// same idea; a client then needs to know which creator it called to read the id back.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct CreatedId {
    pub id: Uuid,
}

// ⚠️ This type derives `ToSchema`, so its **doc comments are published verbatim to API clients** in
// the generated OpenAPI document. Keep them outward-facing; the design rationale goes in plain `//`
// comments like this one, which utoipa does not read. (See a7e0180 — internal notes shipped once.)
//
// Why an envelope rather than an added field: these endpoints returned a bare array, and there is
// nowhere on an array to put a flag. Bare arrays were the wrong shape anyway — an endpoint that may
// need to say something *about* its result has no room to grow.
//
// Why the flag exists at all: rankings come from stores that know nothing about folder groups (the
// TSDB ranks by value, PostgreSQL by fire count), so a group-scoped caller's list is built by
// over-fetching `N × RANKING_OVERFETCH` and dropping what they may not see (`api/scope.rs`). That
// usually still fills N; when it does not, the short list is indistinguishable from "that is all
// there is". `partial` is the difference between an answer and a wrong answer.
//
// `partial` is always `false` for an unrestricted caller — which is every caller until a scope can
// be issued — so today's deployments pay one boolean and nothing else.
/// A ranked Top-N result.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct Ranked<T> {
    /// The ranked rows, highest first, at most the requested `limit`.
    pub entries: Vec<T>,
    /// `true` when this ranking covers only the groups the calling account may see and entries it
    /// is entitled to may be missing. Always `false` for an account with unrestricted visibility.
    pub partial: bool,
}

impl<T> Ranked<T> {
    /// Build the envelope from an already-scope-filtered ranking.
    ///
    /// `partial` is derived here rather than at each call site so the rule cannot be spelled four
    /// slightly different ways: the list is partial exactly when the filter left fewer rows than
    /// asked for **and** the store had been asked for more than that. Deriving it from `truncate`'s
    /// inputs is what makes it impossible to report `false` after silently dropping rows.
    pub fn new(mut entries: Vec<T>, limit: usize, fetched: usize) -> Self {
        let partial = entries.len() < limit && fetched > limit;
        entries.truncate(limit);
        Self { entries, partial }
    }
}

// `ListQuery` — `?limit=` on its own — lived here and is gone. It had three users (thresholds,
// analysis runs, report runs) and all three grew filters, so each now declares its own query
// struct. The lesson it was written to record still holds and is why nothing should re-create it:
// several of these once borrowed the alert-history query struct, which also carries a `before`
// cursor they never read, and sharing a shape you only half-use makes it look at the call site
// like the endpoint supports paging when it does not. A one-field query is cheap to declare where
// it is used; a shared one becomes a place every domain has to widen together.

/// The cadence fields of any create/update body that schedules something.
///
/// Two domains post these — report schedules and analysis schedules — so the fields, their
/// validation and their clamps are declared once. Flattened into each domain's own body rather than
/// nested, so the wire shape is unchanged from when reports owned it alone.
#[derive(Deserialize, utoipa::ToSchema)]
pub(crate) struct CadenceBody {
    /// `daily` | `weekly` | `monthly`.
    pub frequency: String,
    /// 0=Sun … 6=Sat. Read only for `weekly`, and only when `days_of_week` is absent.
    pub day_of_week: Option<i16>,
    /// The weekdays a `daily` schedule runs on, 0=Sun … 6=Sat (ADR-279); the others are skipped.
    /// Absent, or all seven, is every day; an empty list is 400. Values outside 0 … 6 are dropped.
    /// A `weekly` schedule fires on one day: given a list, it takes the first.
    #[serde(default)]
    pub days_of_week: Option<Vec<i16>>,
    /// 1 … 28. Read only for `monthly`.
    pub day_of_month: Option<i16>,
    /// Hour of day to fire, as a wall time in `time_zone`.
    pub at_hour: i16,
    /// Minute of the hour to fire.
    pub at_minute: i16,
    /// The IANA zone the day and time are a wall time in (`Asia/Tokyo`). Absent or null means
    /// UTC, which is what a schedule written before zones existed meant. An unknown name is 400.
    #[serde(default)]
    pub time_zone: Option<String>,
}

/// Validate a cadence body into a [`crate::runtime::cadence::Schedule`].
///
/// The frequency is **rejected**, the day/hour/minute fields are **clamped**. That split is
/// deliberate: a `day_of_month` of 31 is a reasonable thing for a form to send and there is a
/// defensible answer (28, so it fires every month including February), whereas an unknown frequency
/// has no defensible answer at all.
///
/// `Unknown` is a *storage* degradation — what a row written by a newer core reads back as — and
/// never something an operator may pick. Accepting it here would let a client write a cadence the
/// scheduler then silently treats as daily.
pub(crate) fn parse_cadence(
    body: CadenceBody,
) -> Result<crate::runtime::cadence::Schedule, ApiError> {
    let frequency = crate::runtime::cadence::Cadence::from_stored(&body.frequency);
    if frequency == crate::runtime::cadence::Cadence::Unknown {
        return Err(ApiError::bad_request(
            "invalid_frequency",
            "frequency must be daily|weekly|monthly",
        ));
    }
    let time_zone = parse_time_zone(body.time_zone.as_deref())?;
    // Each day field is kept only for the cadence that reads it, so a weekly schedule cannot
    // carry a stale day-of-month from an edit that changed the frequency.
    let named = match &body.days_of_week {
        Some(days) => {
            let set = crate::runtime::cadence::normalize_weekdays(days);
            if set.is_empty() {
                return Err(ApiError::bad_request(
                    "no_weekday",
                    "days_of_week must name at least one weekday (0=Sun .. 6=Sat)",
                ));
            }
            Some(set)
        }
        None => None,
    };
    let weekdays = match frequency {
        crate::runtime::cadence::Cadence::Weekly => vec![named
            .and_then(|set| set.first().copied())
            .unwrap_or_else(|| body.day_of_week.unwrap_or(0).clamp(0, 6))],
        crate::runtime::cadence::Cadence::Daily => named.unwrap_or_default(),
        crate::runtime::cadence::Cadence::Monthly | crate::runtime::cadence::Cadence::Unknown => {
            Vec::new()
        }
    };
    Ok(crate::runtime::cadence::Schedule {
        frequency,
        weekdays,
        day_of_month: (frequency == crate::runtime::cadence::Cadence::Monthly)
            .then(|| body.day_of_month.unwrap_or(1).clamp(1, 28)),
        at_hour: body.at_hour.clamp(0, 23),
        at_minute: body.at_minute.clamp(0, 59),
        time_zone: time_zone.unwrap_or(yagra_base::wall_clock::Tz::UTC),
    })
}

/// Validate an optional IANA zone name from a request body. `None` stays `None` (the caller
/// stores NULL, meaning UTC); a name this build's zone database does not know is refused rather
/// than stored and silently read back as UTC (ADR-221 decision 5).
pub(crate) fn parse_time_zone(
    name: Option<&str>,
) -> Result<Option<yagra_base::wall_clock::Tz>, ApiError> {
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        None => Ok(None),
        Some(n) => yagra_base::wall_clock::parse_zone(n)
            .map(Some)
            .ok_or_else(|| {
                ApiError::bad_request("invalid_time_zone", "time_zone must be an IANA zone name")
            }),
    }
}

/// What a schedule stores in its `time_zone` column for a validated body: the canonical name, or
/// NULL when the body named none.
pub(crate) fn stored_time_zone(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|n| !n.is_empty())
        .and_then(yagra_base::wall_clock::parse_zone)
        .map(|tz| yagra_base::wall_clock::zone_name(&tz).to_owned())
}

/// Append one audit row, logging rather than failing if the write does not land.
///
/// A best-effort record on purpose: refusing a login because the audit table is unreachable would
/// turn a logging fault into an outage. The failure is logged, so it is visible.
///
/// Here rather than beside the handlers because both authentication paths write these — password
/// login and the OIDC callback — plus the audit middleware itself. `audit_mw` covers mutating
/// `/api/v1` requests generically, but the auth endpoints are excluded from it and record their own
/// rows, with the attempted **username only and never the credential** (security.md).
pub(crate) async fn audit_record(
    audit: &yagra_auth::audit::AuditRepo,
    username: &str,
    action: &str,
    status: u16,
) {
    if let Err(e) = audit.record(username, action, status).await {
        tracing::warn!(error = %e, %action, "audit record failed");
    }
}

/// The body of an enable/disable toggle — `{"enabled": true}`.
///
/// Shared rather than per-domain because it already was: the maintenance module reached across for
/// `super::EnabledBody` while it was declared inside the notifications block, which is the same
/// cross-domain reach that keeps turning up as a migration tripwire.
#[derive(Deserialize, utoipa::ToSchema)]
pub(crate) struct EnabledBody {
    pub enabled: bool,
}

/// Build a [`PoolResolver`](crate::fleet::poolres::PoolResolver) from the folder tree, for a **display**.
///
/// A read error degrades to "no folder inheritance" with a warning, deliberately: a caller of this
/// one is a read-only view, where missing inheritance is a display inaccuracy rather than a polling
/// decision. A caller that *acts* on the resolution takes [`pool_resolver_or_error`] instead. The
/// scheduler uses neither — it builds its own resolver and holds the last known one, so a
/// folder-read blip can never misroute an actual poll.
///
/// Shared by the nodes and poller-pool domains, so it lives here rather than in either.
pub(crate) async fn pool_resolver(
    admin: &super::AdminState,
) -> crate::fleet::poolres::PoolResolver {
    match admin.groups.pool_rows().await {
        Ok(rows) => crate::fleet::poolres::PoolResolver::build(rows),
        Err(e) => {
            tracing::warn!(error = %e, "loading folder pools failed; resolving without inheritance");
            crate::fleet::poolres::PoolResolver::empty()
        }
    }
}

/// Build a [`PoolResolver`](crate::fleet::poolres::PoolResolver) for a handler that **acts** on it, or
/// answer 500.
///
/// ADR-158 B4: four handlers decided something from [`pool_resolver`]'s degraded answer, where "no
/// folder inheritance" resolves every inheriting node to `default`. A poll-now published to the
/// default pool's subject and reported success; a takeover pinned nodes from other pools; a poller
/// move let a pool's last poller go because its inheriting nodes looked like somebody else's.
pub(crate) async fn pool_resolver_or_error(
    admin: &super::AdminState,
) -> Result<crate::fleet::poolres::PoolResolver, super::ApiError> {
    admin
        .groups
        .pool_rows()
        .await
        .map(crate::fleet::poolres::PoolResolver::build)
        .map_err(|e| {
            super::ApiError::from_internal(
                e.as_ref(),
                "load folder pools",
                "failed to resolve which pool nodes belong to",
            )
        })
}

/// Build a [`TagResolver`](crate::inventory::tagres::TagResolver) from the folder tree (ADR-135 inc. 2).
///
/// The exact twin of [`pool_resolver`] above, including the degradation: a read error becomes "no
/// folder inheritance" with a warning, because every caller is a read-only view where missing
/// labels are a display inaccuracy rather than a decision.
///
/// ⚠️ **The alert-config rebuild deliberately does NOT degrade this way** — it propagates the same
/// failure, because there a missing label narrows a threshold rule's scope and a check that stops
/// resolving closes its open alerts (ADR-080). The two treatments look like each other's bug; each
/// has its reason written at the site.
pub(crate) async fn tag_resolver(
    admin: &super::AdminState,
) -> crate::inventory::tagres::TagResolver {
    match admin.groups.tag_rows().await {
        Ok(rows) => crate::inventory::tagres::TagResolver::build(rows),
        Err(e) => {
            tracing::warn!(error = %e, "loading folder labels failed; resolving without inheritance");
            crate::inventory::tagres::TagResolver::empty()
        }
    }
}

/// Whether `oid` is a dotted numeric OID (`1.3.6.1.2.1.1.1.0`).
///
/// Structural only — it does not claim the OID exists. The point is that an operator-supplied OID
/// reaches SNMP and the collection tables as a string, so anything that is not digits-and-dots is
/// rejected at the edge rather than carried inward (security.md).
///
/// Hoisted here because the MIB catalog validated with it while it was declared inside the
/// collection-sets block — the same cross-domain reach that made `not_found` a migration tripwire.
pub(crate) fn is_valid_oid(oid: &str) -> bool {
    !oid.is_empty()
        && oid
            .split('.')
            .all(|arc| !arc.is_empty() && arc.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `s` is a valid OID *prefix* — an OID, optionally written with a trailing dot
/// (`1.3.6.1.4.1.9.` reads as "everything under Cisco").
///
/// Defined in terms of [`is_valid_oid`] rather than beside it: the two were separate copies of the
/// same digits-and-dots loop, differing only in that one tolerated the trailing dot.
pub(crate) fn is_valid_oid_prefix(s: &str) -> bool {
    is_valid_oid(s.strip_suffix('.').unwrap_or(s))
}

/// Cap on a free-text search term. Long enough for any real query, short enough that a
/// pathological input cannot bloat the query sent to any store.
///
/// Here rather than in the event-log domain, which declared it while the audit log needed the same
/// bound — the cross-domain reach that keeps turning up as a migration tripwire. It is one policy,
/// not a coincidence: both terms are operator text that becomes an `ILIKE` pattern.
pub(crate) const SEARCH_TERM_MAX_CHARS: usize = 200;

/// Normalize a free-text filter: trim, drop if empty, and cap the length.
///
/// The blank-is-absent rule matters at the edge: a UI that clears its search box sends `q=`, and a
/// filter nobody set must not become a filter matching everything-or-nothing depending on the store.
pub(crate) fn normalize_search(q: Option<&str>) -> Option<String> {
    q.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(SEARCH_TERM_MAX_CHARS).collect())
}

/// Parse an RFC 3339 timestamp from the API edge into UTC.
///
/// `None` on anything unparseable: callers reject the request rather than substituting a default,
/// so a malformed bound can never widen a query silently (security.md — parse at the edge).
pub(crate) fn parse_rfc3339(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// An optional timestamp parameter: absent is `None`, present-but-unparseable is a 400 naming the
/// field (ADR-184). The error code is the caller's, because a bad **cursor** is a client paging bug
/// (`invalid_cursor`) and a bad **bound** is operator input (`invalid_filter`), and the WebUI
/// surfaces the two differently.
pub(crate) fn ts_param(
    value: Option<&str>,
    field: &str,
    code: &'static str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, ApiError> {
    value.map(|s| ts_required(s, field, code)).transpose()
}

/// A timestamp the request must carry: a 400 naming the field when it does not parse.
pub(crate) fn ts_required(
    value: &str,
    field: &str,
    code: &'static str,
) -> Result<chrono::DateTime<chrono::Utc>, ApiError> {
    parse_rfc3339(value).ok_or_else(|| {
        ApiError::bad_request(code, format!("{field} must be an RFC 3339 timestamp"))
    })
}

/// A keyset cursor — a timestamp named `at_field` and a `before_id` — given both halves or neither.
///
/// A half-specified cursor is **rejected rather than ignored**: silently dropping it restarts paging
/// from the top, so a client walking the list loops over the first page forever while looking like
/// it is making progress. The DNS history, the neighbour history and the discovered endpoints each
/// wrote this out by hand (ADR-184).
pub(crate) fn keyset_cursor<I>(
    at: Option<&str>,
    id: Option<I>,
    at_field: &str,
) -> Result<Option<(chrono::DateTime<chrono::Utc>, I)>, ApiError> {
    match (at, id) {
        (Some(at), Some(id)) => {
            let ts = parse_rfc3339(at).ok_or_else(|| {
                ApiError::bad_request("invalid_cursor", format!("{at_field} must be RFC 3339"))
            })?;
            Ok(Some((ts, id)))
        }
        (None, None) => Ok(None),
        _ => Err(ApiError::bad_request(
            "invalid_cursor",
            format!("{at_field} and before_id must be given together"),
        )),
    }
}

/// The order a keyset-paged list was asked for (ADR-228 Inc.5), shared by its REST route and its MCP
/// tool. `at` names the list's own time column; every other token is `parse`'s.
///
/// `cursor` is whether each half of the cursor was sent. In any order but the list's own the server
/// looks the row up by its id, so a timestamp alone cannot say where to continue.
pub(crate) fn page_order<K>(
    sort: Option<&str>,
    dir: Option<&str>,
    cursor: (bool, bool),
    tokens: &[&'static str],
    parse: impl Fn(&str) -> Option<K>,
) -> Result<crate::runtime::keyset_sort::PageOrder<K>, ApiError> {
    use crate::runtime::keyset_sort::{PageOrder, SortDir};
    let set = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let bad = |what: &str, got: &str, tokens: String| {
        ApiError::bad_request(
            "invalid_filter",
            format!("unknown {what} {got:?}; must be one of: {tokens}"),
        )
    };
    let dir = match set(dir) {
        None => None,
        Some(d) => Some(
            SortDir::from_token(&d)
                .ok_or_else(|| bad("dir", &d, token_list(SortDir::TOKENS.iter().copied())))?,
        ),
    };
    let order = match set(sort) {
        None if dir.is_some() => {
            return Err(ApiError::bad_request(
                "invalid_filter",
                "dir needs a sort column",
            ))
        }
        None => PageOrder::Newest,
        Some(s) if s == "at" => match dir {
            Some(SortDir::Desc) => PageOrder::Newest,
            Some(SortDir::Asc) | None => PageOrder::Oldest,
        },
        Some(s) => {
            let key = parse(&s).ok_or_else(|| {
                bad(
                    "sort column",
                    &s,
                    token_list(tokens.iter().copied().chain(["at"])),
                )
            })?;
            PageOrder::By(key, dir.unwrap_or(SortDir::Asc))
        }
    };
    if !order.is_newest() && cursor.0 != cursor.1 {
        return Err(ApiError::bad_request(
            "invalid_cursor",
            "before and before_id must be given together when a sort is",
        ));
    }
    Ok(order)
}

/// A failed read of such a page: the caller's cursor naming a row that has been pruned is a 400,
/// anything else a 500.
pub(crate) fn page_error(e: &anyhow::Error, what: &'static str, message: &'static str) -> ApiError {
    if e.is::<crate::runtime::keyset_sort::CursorGone>() {
        return ApiError::bad_request("invalid_cursor", e.to_string());
    }
    ApiError::from_internal(e.as_ref(), what, message)
}

/// The cursor for the next page, only when this page came back **full**. A short page is the last
/// one, and handing back a cursor there makes a client fetch an empty page to discover that.
///
/// ⚠️ Not the `limit + 1` rule the node list and the topology pages use — those fetch one extra row
/// and know for certain; this one may hand back a cursor to an empty last page when the total is an
/// exact multiple of the limit, which is the trade the history pages chose.
pub(crate) fn cursor_if_full<R, C>(
    rows: &[R],
    limit: i64,
    make: impl FnOnce(&R) -> C,
) -> Option<C> {
    rows.last()
        .filter(|_| i64::try_from(rows.len()).unwrap_or(0) == limit)
        .map(make)
}

/// The current Unix time in whole seconds.
///
/// Saturating rather than fallible: a clock before the epoch yields `0` and one past `i64::MAX`
/// yields `i64::MAX`, because every caller uses this for a stamp on a row it is about to write and
/// none of them has a sensible failure branch.
pub(crate) use yagra_common::clock::now_unix_s;

/// Longest pool name: one NATS subject token, kept short and human-manageable.
pub(crate) const POOL_NAME_MAX: usize = 63;

/// **The one rule for a poller pool's name** (ADR-184), wherever an operator types one.
///
/// A pool name becomes the `yagra.jobs.<pool>` / assignment subject verbatim, and a forwarding
/// destination matches it against the pool a poller stamped on each event. So it must already be a
/// legal single NATS token (`[A-Za-z0-9_-]`): a name that would sanitize to a *different* string
/// (a dot, a space, a slash) is refused rather than rewritten, because `tokyo.1` publishes where
/// nothing subscribes and filters on a pool no event carries.
///
/// Trims, then refuses an empty name, one that is not a token, and one over [`POOL_NAME_MAX`]
/// characters. The token check comes first: what survives it is ASCII, so the length counted is
/// the same in bytes and in characters — three copies of this rule used to disagree on exactly
/// that (63 characters, 63 bytes, and 64 characters with no token check at all).
///
/// Empty is refused here; a caller for which empty means "no pool" checks for it first.
pub(crate) fn pool_token(raw: &str) -> Result<&str, ApiError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_pool",
            "pool name must not be empty",
        ));
    }
    if yagra_bus::subjects::sanitize_token(name) != name {
        return Err(ApiError::bad_request(
            "invalid_pool",
            "pool name may contain only letters, digits, '_' or '-'",
        ));
    }
    if name.len() > POOL_NAME_MAX {
        return Err(ApiError::bad_request(
            "invalid_pool",
            format!("pool name must be at most {POOL_NAME_MAX} characters"),
        ));
    }
    Ok(name)
}

/// A display name an operator types: trimmed, not empty, at most `max_chars` **characters**.
///
/// Characters rather than bytes, because the limit exists to keep the name renderable and a
/// Japanese name is three bytes a character — two of the four copies this replaced counted bytes,
/// so a 41-character Japanese source name was refused as "over 120". `code` is the caller's, since
/// the WebUI branches on it.
pub(crate) fn bounded_name<'a>(
    raw: &'a str,
    max_chars: usize,
    code: &'static str,
) -> Result<&'a str, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > max_chars {
        return Err(ApiError::bad_request(
            code,
            format!("name must be 1–{max_chars} characters"),
        ));
    }
    Ok(name)
}

/// A list endpoint's row count: the caller's `limit`, or `default` when absent, held to `1..=max`.
///
/// Every list endpoint keeps its own `default` and `max` — they differ on purpose (a top-N widget
/// asks for 6, a map page for 2,000) and changing one changes what a client receives. What is shared
/// is the shape, so a lower bound of 0 or a missing upper bound cannot creep into one of them
/// (ADR-202). An unbounded top-N is a DoS vector (`api-conventions.md`).
pub(crate) fn page_limit<T: Ord + From<u8>>(asked: Option<T>, default: T, max: T) -> T {
    asked.unwrap_or(default).clamp(T::from(1), max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_limit_defaults_and_stays_within_one_and_the_maximum() {
        assert_eq!(page_limit(None, 6_u32, 50), 6);
        assert_eq!(page_limit(Some(0_i64), 6, 50), 1);
        assert_eq!(page_limit(Some(-5_i64), 6, 50), 1);
        assert_eq!(page_limit(Some(51_usize), 6, 50), 50);
        assert_eq!(page_limit(Some(20_u32), 6, 50), 20);
    }

    fn refusal(r: Result<&str, ApiError>) -> String {
        let e = r.expect_err("must be refused");
        assert_eq!(e.status(), axum::http::StatusCode::BAD_REQUEST);
        e.code().to_owned()
    }

    #[test]
    fn a_pool_name_is_one_subject_token_of_at_most_63_characters() {
        assert_eq!(pool_token("  site-a_1 ").unwrap(), "site-a_1");
        assert_eq!(pool_token(&"p".repeat(POOL_NAME_MAX)).unwrap().len(), 63);
        for bad in ["", "   ", "tokyo.1", "site a", "a/b", "東京"] {
            assert_eq!(refusal(pool_token(bad)), "invalid_pool", "{bad:?}");
        }
        assert_eq!(
            refusal(pool_token(&"p".repeat(POOL_NAME_MAX + 1))),
            "invalid_pool"
        );
    }

    #[test]
    fn a_name_is_bounded_in_characters_not_bytes() {
        // 41 characters, 123 bytes: refused by the byte-counting copies this replaced.
        let japanese = "名".repeat(41);
        assert_eq!(
            bounded_name(&japanese, 120, "invalid_name").unwrap(),
            japanese
        );
        assert_eq!(
            bounded_name("  sw-01 ", 120, "invalid_name").unwrap(),
            "sw-01"
        );
        assert_eq!(
            refusal(bounded_name("  ", 120, "invalid_rule")),
            "invalid_rule"
        );
        assert_eq!(
            refusal(bounded_name(&"x".repeat(121), 120, "invalid_source")),
            "invalid_source"
        );
    }

    /// ADR-184: a pool name and a display name are measured in one place each.
    ///
    /// Three pool checks and four name checks had been written by hand and disagreed about bytes,
    /// characters and whether a pool had to be a subject token at all. The needles are the two
    /// spellings those copies used, built at run time so this file's text is not a match.
    #[test]
    fn no_domain_measures_a_pool_or_name_by_hand() {
        let files =
            crate::module_source::files_no_comments(&crate::module_source::roots("src", "api"));
        assert!(
            files.len() >= 40,
            "only {} api files were read",
            files.len()
        );
        let sanitize = format!("{}::sanitize_token(", "subjects");
        let offenders: Vec<String> = files
            .iter()
            .filter(|(name, _)| name != "util.rs")
            .flat_map(|(name, code)| {
                let mut found = Vec::new();
                // A pool compared against its sanitized self. `pollers.rs` does it for a poller
                // *id*, which is not a pool; that one line is the only allowed use.
                let uses = code.matches(&sanitize).count();
                let allowed = usize::from(name == "pollers.rs");
                if uses > allowed {
                    found.push(format!("{name}: {sanitize}"));
                }
                // A name bounded by a length written as a literal.
                for line in code.lines().filter(|l| l.contains("name")) {
                    for spelling in [".len() > 1", ".chars().count() > 1"] {
                        if line.contains(spelling) {
                            found.push(format!("{name}: {}", line.trim()));
                        }
                    }
                }
                found
            })
            .collect();
        assert!(
            offenders.is_empty(),
            "{offenders:?} measure a pool or a name by hand; use `util::pool_token` / \
             `util::bounded_name`"
        );
        // The floor: the callers were found using the helpers, so the search ran over real text.
        let callers = files
            .iter()
            .filter(|(_, code)| {
                code.contains(&format!("{}(", "pool_token"))
                    || code.contains(&format!("{}(", "bounded_name"))
            })
            .count();
        assert!(callers >= 6, "only {callers} api files use the helpers");
    }

    #[test]
    fn an_unrestricted_ranking_is_never_reported_as_partial() {
        // The case every deployment is in today. `ranking_fetch_limit` returns the plain limit for
        // an unrestricted caller, so `fetched == limit` and nothing was dropped — a `true` here
        // would put a "may be incomplete" warning on every dashboard widget in the product.
        let r = Ranked::new(vec![1, 2, 3], 5, 5);
        assert_eq!(r.entries, vec![1, 2, 3]);
        assert!(
            !r.partial,
            "a short list from a store that simply had less data is complete, not truncated"
        );
        // A full list is likewise complete.
        assert!(!Ranked::new(vec![1, 2, 3, 4, 5], 5, 5).partial);
    }

    #[test]
    fn a_scope_filter_that_eats_the_over_fetch_reports_partial() {
        // The case the flag exists for: 50 rows were asked for to fill a list of 5, the scope
        // filter left 2, and 2 is indistinguishable from "this caller has only 2 nodes" unless the
        // response says otherwise.
        let r = Ranked::new(vec![1, 2], 5, 50);
        assert!(r.partial);
        // …but if the over-fetch still filled the list, nothing was lost.
        let r = Ranked::new(vec![1, 2, 3, 4, 5, 6, 7], 5, 50);
        assert!(!r.partial);
        assert_eq!(r.entries, vec![1, 2, 3, 4, 5], "and it is still truncated");
    }

    #[test]
    fn truncation_and_the_flag_are_decided_together() {
        // They are one function precisely so they cannot disagree. Deciding `partial` before
        // truncating (or at a different call site) is how a list gets shortened while still
        // claiming to be complete.
        let r = Ranked::new((0..100).collect::<Vec<_>>(), 3, 30);
        assert_eq!(r.entries.len(), 3);
        assert!(!r.partial);
        let empty = Ranked::new(Vec::<u8>::new(), 3, 30);
        assert!(empty.partial, "nothing survived the filter — say so");
    }

    #[test]
    fn parses_offsets_into_utc_and_rejects_anything_else() {
        // The offset must be applied, not dropped: 09:00+09:00 is midnight UTC, and a filter that
        // read it as 09:00 UTC would silently shift a whole query window by the caller's timezone.
        let t = parse_rfc3339("2026-07-28T09:00:00+09:00").expect("a valid offset timestamp");
        assert_eq!(t.to_rfc3339(), "2026-07-28T00:00:00+00:00");

        for bad in [
            "2026-07-28",           // date only — no time, no offset
            "2026-07-28 09:00:00",  // space separator, not RFC 3339
            "2026-07-28T09:00:00",  // naive: no offset means no instant
            "yesterday",            // free text
            "",                     // empty
            "2026-13-01T00:00:00Z", // month 13
        ] {
            assert!(parse_rfc3339(bad).is_none(), "{bad} must not parse");
        }
    }

    #[test]
    fn now_is_a_plausible_present_day_epoch_second() {
        // Pins the unit (seconds, not millis) — the stamps this writes are compared against
        // `at_unix_ms` columns elsewhere, and a unit slip there is a 1000× wrong timestamp.
        let now = now_unix_s();
        assert!(now > 1_700_000_000, "{now} is before 2023");
        assert!(now < 4_000_000_000, "{now} is after 2096");
    }

    /// Files under `api/` that join a list for a message, and why that list is not a vocabulary.
    const JOINS_THAT_ARE_NOT_VOCABULARIES: &[(&str, &str)] = &[
        (
            "api/pools.rs",
            "the pollers and nodes still holding a pool — ids, not allowed values",
        ),
        (
            "api/topology.rs",
            "the nodes blocking a change — ids, not allowed values",
        ),
        (
            "api/public_dashboard.rs",
            "the widgets the caller sent that the public board refuses — not the allowed set",
        ),
        (
            "api/notifications.rs",
            "the routing rules blocking a tag delete (ADR-263) — names, not allowed values",
        ),
        (
            "api/support_device.rs",
            "the values a person asked to have monitored, as a ticket's text (ADR-300)",
        ),
    ];

    /// ADR-184: the sentences an API edge says about a timestamp, a cursor and a set of allowed
    /// values are built here and nowhere else in `api/`. A hand-written one rots the moment the enum
    /// grows — `list_thresholds` once listed four scope levels while there were six.
    #[test]
    fn the_vocabulary_sentence_is_built_once() {
        let files = crate::module_source::crate_code();
        let api: Vec<&(String, String)> = files
            .iter()
            .filter(|(n, _)| n.starts_with("api/") && n != "api/util.rs")
            .collect();
        assert!(api.len() >= 50, "only {} api files were read", api.len());
        let sentences = [
            format!("must be an RFC 3339 {}", "timestamp"),
            format!("and before_id must be {}\"", "given together"),
            format!("{}(\", \")", "join"),
        ];
        let mut offenders = Vec::new();
        for (name, code) in &api {
            if JOINS_THAT_ARE_NOT_VOCABULARIES
                .iter()
                .any(|(f, _)| f == name)
            {
                continue;
            }
            for s in &sentences {
                if code.contains(s.as_str()) {
                    offenders.push(format!("{name}: {s}"));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "{offenders:?} write a parameter's rejection sentence by hand — use `util::ts_param`,              `util::keyset_cursor` or `util::token_list`"
        );
        let callers = api
            .iter()
            .filter(|(_, c)| {
                c.contains(&format!("{}(", "ts_param"))
                    || c.contains(&format!("{}(", "keyset_cursor"))
                    || c.contains(&format!("{}(", "token_list"))
            })
            .count();
        assert!(
            callers >= 10,
            "only {callers} api files use the shared sentences"
        );
    }

    /// The top-bar clock's world map (ADR-221 Inc.2) offers the zones in
    /// `web/src/lib/zoneMapPoints.json`. One that core cannot parse would be picked on the map,
    /// saved as the display zone, and then refused with `invalid_time_zone` by every schedule
    /// form that saves in it.
    #[test]
    fn every_map_zone_is_one_core_accepts() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../web/src/lib/zoneMapPoints.json");
        let text = std::fs::read_to_string(&path).expect("the clock's zone table");
        let points: Vec<serde_json::Value> = serde_json::from_str(&text).expect("a JSON array");
        assert!(points.len() >= 50, "read {} map points", points.len());
        for p in &points {
            let zone = p["zone"].as_str().expect("every point names its zone");
            assert!(
                matches!(parse_time_zone(Some(zone)), Ok(Some(_))),
                "core refuses the map's zone {zone}"
            );
        }
    }

    /// A zone is stored in the spelling it was sent in, as NetBox stores it (ADR-253 decision 1):
    /// an alias stays an alias, and only the surrounding blanks go. Letter case is the one thing
    /// put right (ADR-221 Inc.3 decision 10), so what is stored is a name the picker lists.
    #[test]
    fn a_stored_zone_keeps_the_spelling_it_was_sent_in() {
        for name in ["Japan", "US/Eastern", "Asia/Calcutta", "Asia/Tokyo"] {
            assert!(matches!(parse_time_zone(Some(name)), Ok(Some(_))), "{name}");
            assert_eq!(stored_time_zone(Some(name)).as_deref(), Some(name));
        }
        assert_eq!(stored_time_zone(Some("  Japan ")).as_deref(), Some("Japan"));
        assert_eq!(stored_time_zone(Some("japan")).as_deref(), Some("Japan"));
        assert_eq!(
            stored_time_zone(Some("asia/tokyo")).as_deref(),
            Some("Asia/Tokyo")
        );
        assert!(parse_time_zone(Some("Mars/Olympus_Mons")).is_err());
    }
}
