// SPDX-License-Identifier: AGPL-3.0-only
//! Alert history persistence (Workstream #3).
//!
//! Appends one row per alert fire/resolve, and one when an open alert is grouped into an outage
//! (ADR-270), so the lifecycle is durable beyond the in-memory
//! active set. Live-only (PostgreSQL); the read endpoint returns an empty list in skeleton
//! mode.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;
use yagra_alert::action::HistoryEvent;
use yagra_alert::{Alert, Subject, SubjectKind};
use yagra_common::{Direction, NodeState, Severity};

use crate::runtime::keyset_sort::{check_cursor, PageOrder};

/// Count a history row dropped on read because its subject could not be reconstructed.
///
/// The only way that happens is a `subject_kind` this binary does not know — i.e. a newer core
/// wrote the row. Dropping the row beats failing the page (the same call the unreadable-severity
/// fallback makes), but silently dropping it would make History quietly incomplete, so it is
/// counted. Counted rather than logged per occurrence: a page is up to 1000 rows.
fn unreadable_subject_skipped() {
    metrics::counter!("yagra_alert_history_unreadable_subject_total").increment(1);
}

/// One alert-history row for the API.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct AlertHistoryRow {
    /// This row's identity, and the second half of the keyset cursor — pass it as `before_id`
    /// beside `before`. Also the stable key for a list: no other field, or combination of them, is
    /// unique.
    pub id: Uuid,
    /// The node this transition was about; `null` when the subject is not a node — read
    /// `subject_kind` first. It is non-null exactly when `subject_kind` is `node`.
    pub node: Option<Uuid>,
    /// What the transition was about.
    pub subject_kind: SubjectKind,
    /// The subject's name, for a subject identified by name rather than by id (a poller pool).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject_name: Option<String>,
    /// The id the subject is stored under (`Subject::storage_id`). Not serialized: for a node it
    /// repeats `node`, for a pool it is a hash nobody can use, and for a Meraki organization the
    /// client reads the name instead.
    ///
    /// 🚨 It exists for [`Self::subject`]. That used to rebuild the subject from `node` — which is
    /// `None` for every non-node row — and the name, which was enough while the only such
    /// subject was *named* (a pool). A Meraki organization is identified by id and has no name
    /// of its own, so it came back as the nil organization: invisible to every scoped caller,
    /// and un-acknowledgeable. Nothing in the compiler asks for this (ADR-164 decision 18).
    #[serde(skip)]
    pub subject_id: Uuid,
    pub check: Uuid,
    pub severity: Severity,
    pub state: NodeState,
    /// When the alert fired, in Unix milliseconds. A clear and a roll-up repeat the time of the fire
    /// they follow, so when either happened is `recorded_at`.
    pub at_unix_ms: i64,
    pub resolved: bool,
    /// Metric the check measured (e.g. `icmp_rtt_ms`, or the liveness sentinel). `None` for
    /// rows recorded before this was captured (legacy) so the WebUI can show "—".
    pub metric: Option<String>,
    /// Observed sample value that committed the transition (threshold checks only).
    pub observed_value: Option<f64>,
    /// The bound crossed for the committed severity (threshold checks only).
    pub threshold_value: Option<f64>,
    /// Which way the metric crossed its bound (threshold checks only).
    pub direction: Option<Direction>,
    /// The SNMP ifIndex of the port this was about, for a per-interface metric (ADR-076).
    ///
    /// `None` for a node-level alert and for every row written before ADR-076 shipped — both mean
    /// "no port was involved", which is why the column is nullable rather than defaulted (there is
    /// no ifIndex value free to mean "none"; `0` is a real one on some agents).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ifindex: Option<u32>,
    /// The row of a vendor table this was about — a memory pool, a CPU, a sensor — as the row key
    /// its samples carry (ADR-143). `None` for an alert about the node as a whole or about a port,
    /// and for every row recorded before a table row could alert on its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row: Option<u32>,
    /// What that row was called when the alert fired, e.g. `I/O`. `None` when it had no name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_name: Option<String>,
    /// Insertion time as an RFC 3339 timestamp, and the first half of the **keyset cursor**: the
    /// WebUI passes the last row's `recorded_at` as `before` **and its `id` as `before_id`** to
    /// fetch the next (older) page. Distinct from `at_unix_ms` (the event time).
    ///
    /// ⚠️ Both halves are required, and this is not defensive. `recorded_at` defaults to `now()`,
    /// which in PostgreSQL is the *transaction* timestamp, and [`AlertHistoryStore::record_batch`]
    /// writes a whole flush as one multi-row `INSERT` — so every row of a flush shares a
    /// `recorded_at` to the microsecond. A page boundary landing inside a flush and paging on the
    /// timestamp alone silently **skipped** that flush's remaining rows. A fleet-wide event is
    /// exactly when a flush is large and exactly when someone is reading this log.
    pub recorded_at: String,
    /// The node this alert was grouped under when the row was written (ADR-270): the border of the
    /// outage it sat in, or its own node for a down node's other alerts (ADR-087). `None` when it
    /// was not grouped, and on every row recorded before this was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_cause: Option<Uuid>,
    /// This row records an open alert being grouped into an outage (ADR-270): one that had paged on
    /// its own, or a member moving into a wider outage from the one it sat in (Inc.4). It is still
    /// open: the row is neither a fire nor a resolve, and `resolved` is `false`.
    pub rolled_up: bool,
}

impl AlertHistoryRow {
    /// When this row's transition happened, in Unix milliseconds: a fire's own time, and for a
    /// clear or a roll-up when it was recorded, because `at_unix_ms` repeats the fire's there. The
    /// WebUI's `momentOf` is the same rule.
    #[must_use]
    pub fn moment_ms(&self) -> i64 {
        if self.resolved || self.rolled_up {
            if let Ok(at) = DateTime::parse_from_rfc3339(&self.recorded_at) {
                return at.timestamp_millis();
            }
        }
        self.at_unix_ms
    }

    /// Project a subject onto the three columns that describe it. The only place the mapping is
    /// written, so [`Self::subject`] is always its exact inverse for a row this code produced.
    fn project(subject: &Subject) -> (Option<Uuid>, SubjectKind, Option<String>) {
        (
            subject.node().map(|n| n.as_uuid()),
            subject.kind(),
            subject.name().map(str::to_owned),
        )
    }

    /// The subject this row is about, read back from its stored columns.
    ///
    /// The single place the three columns are read as one value, so the scope filter and the
    /// alert restore cannot disagree about what a row is about. `None` only for a row whose columns
    /// contradict each other, which [`AlertHistoryStore::recent`] cannot produce — it builds every
    /// row from a subject it already parsed — so in practice this is `Some`.
    #[must_use]
    pub fn subject(&self) -> Option<Subject> {
        Subject::from_storage(
            self.subject_kind,
            self.subject_id,
            self.subject_name.as_deref(),
        )
    }
}

/// The four alert fields whose column value is a *decision* rather than a copy: a liveness check
/// has no metric worth storing and no breach, so each becomes NULL.
///
/// Shared by both writers so the two cannot drift on what an empty metric or an absent breach
/// means — the failure mode being one writer storing `""` where the other stores NULL, which the
/// reader then renders as a blank metric name instead of "—".
fn breach_columns(alert: &Alert) -> (Option<String>, Option<f64>, Option<f64>, Option<Direction>) {
    let (value, threshold, direction) = match &alert.breach {
        Some(b) => (Some(b.value), b.threshold, Some(b.direction)),
        None => (None, None, None),
    };
    // ⚠️ **The liveness sentinel IS stored**, as its own token — this comment used to claim the
    // opposite ("stored as NULL, not as its internal token"), and the deployment says otherwise:
    // 328 `__liveness__` rows and not one NULL. The check is only for an alert whose descriptive
    // context was never filled in (`Alert::from` starts it empty), which the engine's own paths do
    // not produce. Storing the token is what lets `alerts::restore` hand a liveness alert back as
    // one, and `metric == LIVENESS` is the predicate the whole engine branches on.
    let metric = (!alert.metric.is_empty()).then(|| alert.metric.clone());
    (metric, value, threshold, direction)
}

/// The port column, as the width PostgreSQL stores it in.
///
/// `IfIndex` is a `u32` and the column is `INTEGER` (signed 32-bit), so the top of the range does
/// not fit. A `try_into` that silently dropped such a row's port would be worse than useless, so
/// this saturates to `None` — "we could not record which port" — and says so in a log line rather
/// than storing a negative number that would read back as a different port. No real agent numbers
/// interfaces above 2^31; if one ever does, the log is what finds it.
fn ifindex_column(alert: &Alert) -> Option<i32> {
    let idx = alert.ifindex?;
    i32::try_from(idx.0).map_or_else(
        |_| {
            tracing::warn!(
                ifindex = idx.0,
                metric = %alert.metric,
                "ifIndex exceeds the history column's range; recording the alert without its port"
            );
            None
        },
        Some,
    )
}

/// The span of one outage, read off the row that opened it (ADR-270).
#[derive(Debug, Clone, Copy)]
pub struct OutageWindow {
    /// The node the row is about: the outage's border, when it was one.
    pub node: Uuid,
    /// When that row was recorded.
    pub from: DateTime<Utc>,
    /// When its check next recorded a resolve; `None` while it is open.
    pub until: Option<DateTime<Utc>>,
}

/// What one History row records (ADR-270 Inc.4): the `phase` filter's vocabulary, and what the
/// `resolved` / `rolled_up` columns say between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPhase {
    /// The alert fired.
    Fired,
    /// The alert recovered.
    Cleared,
    /// The alert was grouped into an outage while it stayed open.
    RolledUp,
}

impl HistoryPhase {
    /// Every phase, in the order a row passes through them.
    pub const ALL: [HistoryPhase; 3] = [Self::Fired, Self::Cleared, Self::RolledUp];

    /// The token the `phase` parameter takes and [`HISTORY_FILTER_WHERE`] derives from a row.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fired => "fired",
            Self::Cleared => "cleared",
            Self::RolledUp => "rolled_up",
        }
    }

    /// The inverse of [`Self::as_str`].
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// A column of the history log a page can be ordered by, time aside (ADR-228 Inc.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistorySort {
    Severity,
    Site,
    Node,
    Metric,
    State,
    Phase,
}

yagra_base::stored_enum::token_enum!(HistorySort, [
    Severity => "severity",
    Site => "site",
    Node => "node",
    Metric => "metric",
    State => "state",
    Phase => "phase",
]);

/// The states as the State filter lists them, worst first (`SEVERITY_ORDER` in the WebUI).
const STATES_WORST_FIRST: [&str; 6] = [
    NodeState::Unreachable.as_str(),
    NodeState::Critical.as_str(),
    NodeState::Warning.as_str(),
    NodeState::Unknown.as_str(),
    NodeState::Maintenance.as_str(),
    NodeState::Ok.as_str(),
];

/// A validated alert-history query. Built at the API edge by `api::alerts::history_page`.
#[derive(Debug, Default, Clone)]
pub struct HistoryFilter<'a> {
    /// Keyset cursor, paired with [`Self::before_id`]. Distinct from `since`/`until`, which bound
    /// the window being searched rather than where this page starts.
    pub before: Option<DateTime<Utc>>,
    pub before_id: Option<Uuid>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// Any of these severities. Empty means unfiltered — the same as omitting the parameter.
    pub severity: Vec<Severity>,
    /// Any of these states. Empty means unfiltered.
    pub state: Vec<NodeState>,
    /// `Some(false)` = fires only, `Some(true)` = clears only. A roll-up row is `resolved = false`,
    /// so `Some(false)` includes it; [`Self::phase`] is what tells the two apart.
    pub resolved: Option<bool>,
    /// Any of these phases (ADR-270 Inc.4). Empty means unfiltered.
    pub phase: Vec<HistoryPhase>,
    /// Restrict to one node subject.
    pub node_id: Option<Uuid>,
    /// Restrict to node subjects currently in these folder groups — the **caller's requested**
    /// group, already expanded to its subtree. Not the caller's RBAC scope; see the const below.
    pub in_group: Option<&'a [Uuid]>,
    /// Case-insensitive substring of the metric name **or of the alert's name** in English or
    /// Japanese (ADR-196 decision 7): `Node` finds `__liveness__`, "Node not responding". The
    /// names are turned into metric names in Rust ([`AlertHistoryStore::search`]), never in SQL.
    ///
    /// ⚠️ **A more selective term is the slower one.** `alert_history_cursor_idx` still serves the
    /// ordering and the `LIMIT`, so this does not change the access method — but the planner walks
    /// that index until it has filled the page, so a metric matching one row in a million walks the
    /// whole index while a metric matching a third of them stops almost immediately. The same
    /// inversion ADR-024 measured on VictoriaLogs. No index is added for it: at the scale where it
    /// would matter the right index is not obvious, and the wrong one is permanent.
    pub metric: Option<&'a str>,
    /// Case-insensitive substring of the **node's current name**.
    ///
    /// Deliberately distinct from [`Self::node_id`]: that names one node, this asks a question
    /// about a set ("everything called `core-sw…`") that no other parameter can express. Resolved
    /// as a subquery against `nodes` rather than by the caller, because the caller would otherwise
    /// have to page the whole inventory to build the id list.
    pub node_q: Option<&'a str>,
    /// Only the liveness rows of other nodes grouped under this one (ADR-270): what "the nodes in
    /// this border's outage" reads, with `since`/`until` set to the outage.
    pub root_cause: Option<Uuid>,
    /// The order of the page. The cursor is read in the same order.
    pub order: PageOrder<HistorySort>,
    /// `(folder, the name of the nearest Site at or above it)`, for [`HistorySort::Site`] only.
    pub site_of_folder: Vec<(Uuid, String)>,
    /// Rows per page; clamped to `1..=1000` by [`AlertHistoryStore::search`].
    pub limit: i64,
}

/// The `WHERE` of a page of alert history. Binds `$1..=$14` in the order [`bind_history_filter`]
/// writes them; `$15` is the page size.
///
/// `$12` belongs to `$10`'s arm rather than having one of its own: it is the metrics whose alert
/// **name** contains the same term (ADR-196 decision 8), so it widens a metric search and never
/// filters on its own. It is always bound, empty when there is no term.
///
/// Every clause is **always present** with a `NULL` bind meaning "no filter", rather than being
/// appended when set — the same rule [`AlertHistoryStore::SCOPE_PREDICATE`] is written to, and for
/// the reason stated there: a conditionally-built predicate has a branch that can be forgotten, and
/// forgetting one fails **open**.
///
/// ⚠️ **`node` is a subject identity, not a node reference** (migration 0075). `$8`, `$9` and `$11`
/// are therefore each paired with `subject_kind = 'node'`. A bare `node = $8` would also match the
/// derived UUID of a pool subject, and a group filter that admitted pool rows would put Yagra's own
/// coverage alerts into an answer about one site's devices.
///
/// ⚠️ **The caller's RBAC scope is deliberately NOT here, and must not be added.**
/// [`AlertHistoryStore::SCOPE_PREDICATE`] fails *closed* for a non-node subject — pool→group
/// resolution lives in `poolres.rs` and not in SQL — while the Rust post-filter in
/// `api::alerts::history_page` goes through `scope::allows_subject`, which resolves pools properly.
/// Pushing the scope in here would hide pool-coverage alerts from exactly the scoped operator whose
/// site had gone dark. `$9` is the caller's *requested* group, which can only ever narrow what that
/// post-filter already allowed (`require_visible_group` refuses anything wider), so the two are
/// separate binds on purpose — the same split `analysis::FINDING_SEARCH_WHERE` makes.
const HISTORY_FILTER_WHERE: &str = "\
     ($1::timestamptz IS NULL OR (recorded_at, id) < \
        ($1, coalesce($2::uuid, '00000000-0000-0000-0000-000000000000'::uuid))) \
     AND ($3::timestamptz IS NULL OR recorded_at >= $3) \
     AND ($4::timestamptz IS NULL OR recorded_at <= $4) \
     AND ($5::text[] IS NULL OR severity = ANY($5)) \
     AND ($6::text[] IS NULL OR state = ANY($6)) \
     AND ($7::boolean IS NULL OR resolved = $7) \
     AND ($8::uuid IS NULL OR (subject_kind = 'node' AND node = $8)) \
     AND ($9::uuid[] IS NULL OR (subject_kind = 'node' \
          AND node IN (SELECT id FROM nodes WHERE group_id = ANY($9)))) \
     AND ($10::text IS NULL OR metric ILIKE '%' || $10 || '%' OR metric = ANY($12::text[])) \
     AND ($11::text IS NULL OR (subject_kind = 'node' \
          AND node IN (SELECT id FROM nodes WHERE name ILIKE '%' || $11 || '%'))) \
     AND ($13::uuid IS NULL OR (subject_kind = 'node' AND root_cause = $13 AND node <> $13 \
          AND metric = '__liveness__')) \
     AND ($14::text[] IS NULL OR (CASE WHEN resolved THEN 'cleared' WHEN rolled_up THEN 'rolled_up' \
          ELSE 'fired' END) = ANY($14))";

/// Every column [`AlertHistoryStore::read_rows`] reads, in the order it reads them.
///
/// Two statements project this now — the history page and [`AlertHistoryStore::open_alerts`] — and
/// they share one reader, so the list is written once. A second spelling that dropped a column
/// would not be a compile error; it would be a `try_get` failure at core startup.
const HISTORY_COLUMNS: &str = "id, node, subject_kind, subject_ref, check_id, severity, state, \
     at_unix_ms, resolved, metric, observed_value, threshold_value, direction, ifindex, row_key, \
     row_name, recorded_at, root_cause, rolled_up";

/// The one statement that reads a page of history. `ORDER BY` names the cursor's columns in the
/// cursor's direction — a keyset cursor is only valid for the ordering it was built for, and
/// `alert_history_cursor_idx` (migration 0082) serves exactly this pair.
fn history_page_sql() -> String {
    format!(
        "SELECT {HISTORY_COLUMNS} \
         FROM alert_history \
         WHERE {HISTORY_FILTER_WHERE} \
         ORDER BY recorded_at DESC, id DESC LIMIT $15"
    )
}

/// The statement behind a page in any other order. `$1..=$15` are [`history_page_sql`]'s, `$16` the
/// last row already held, and `$17`/`$18` the name table a Site or a What order looks its key up in.
///
/// The joined names are the ones the row is drawn with **now**: a renamed node sorts under its new
/// name, and a deleted one, which has no name to draw, sorts last. A Meraki organization and the
/// config backup's Git destination sort by their names too (`subject_display_name`). The joins expose only `sort_*`
/// columns, so nothing the filter names becomes ambiguous.
fn history_sorted_sql(order: PageOrder<HistorySort>) -> String {
    use crate::runtime::keyset_sort::{rank, text, PageParts};
    use yagra_alert::engine::CONFIG_REMOTE_NAME;
    let page = |from: &str, key: Option<(&str, crate::runtime::keyset_sort::SortDir)>| {
        let parts = PageParts {
            columns: HISTORY_COLUMNS,
            from,
            filters: HISTORY_FILTER_WHERE,
            at: "recorded_at",
            id: "id",
            id_type: "uuid",
            limit: 15,
        };
        match key {
            Some((key, dir)) => parts.by(key, dir),
            None => parts.oldest(),
        }
    };
    const LOG: &str = "alert_history";
    match order {
        PageOrder::Newest => history_page_sql(),
        PageOrder::Oldest => page(LOG, None),
        PageOrder::By(column, dir) => match column {
            HistorySort::Severity => {
                let tokens = Severity::ALL.map(|s| s.as_str());
                page(LOG, Some((&rank("severity", &tokens), dir)))
            }
            HistorySort::State => page(LOG, Some((&rank("state", &STATES_WORST_FIRST), dir))),
            HistorySort::Phase => page(
                LOG,
                Some((
                    "(CASE WHEN resolved THEN 2 WHEN rolled_up THEN 3 ELSE 1 END)",
                    dir,
                )),
            ),
            HistorySort::Node => page(
                "alert_history LEFT JOIN \
                 (SELECT id AS sort_id, name AS sort_name FROM nodes) named \
                 ON subject_kind = 'node' AND sort_id = node \
                 LEFT JOIN (SELECT id AS sort_org, name AS sort_org_name FROM meraki_orgs \
                 UNION ALL SELECT id, name FROM cloud_orgs) orgs \
                 ON subject_kind IN ('meraki_org', 'cloud_org') AND sort_org = node",
                Some((
                    &text(&format!(
                        "coalesce(sort_name, sort_org_name, subject_ref, \
                         CASE WHEN subject_kind = 'config_remote' THEN '{CONFIG_REMOTE_NAME}' END)"
                    )),
                    dir,
                )),
            ),
            HistorySort::Site => page(
                "alert_history LEFT JOIN \
                 (SELECT n.id AS sort_id, s.name AS sort_name FROM nodes n \
                  JOIN unnest($17::uuid[], $18::text[]) AS s(folder, name) \
                    ON s.folder = n.group_id) named \
                 ON subject_kind = 'node' AND sort_id = node",
                Some((&text("sort_name"), dir)),
            ),
            HistorySort::Metric => page(
                "alert_history LEFT JOIN \
                 unnest($17::text[], $18::text[]) AS named(sort_metric, sort_name) \
                 ON sort_metric = metric",
                Some((&text("coalesce(sort_name, metric)"), dir)),
            ),
        },
    }
}

/// The statement behind [`AlertHistoryStore::open_alerts`] and
/// [`AlertHistoryStore::open_alerts_of_deleted_nodes`]: the newest transition per check, kept only
/// when it is a fire, split by whether its subject still exists.
///
/// Three things about it are load-bearing:
///
/// - **`DISTINCT ON (check_id)`** is what makes "open" answerable at all. This table is an
///   append-only transition log, so an alert is open exactly when its check's *latest* row is a
///   fire — not when any unresolved row exists, of which a long outage has many.
/// - **`resolved DESC` in the tie-break** decides a fire and a clear that share a millisecond in
///   favour of the clear, so an ambiguous pair fails *closed*: the alert is not restored, and the
///   next poll re-fires it if it is genuinely still broken. The other order would resurrect a
///   closed incident.
/// - **`node_present` selects which side of the `nodes` sub-select the caller wants**, and the two
///   sides are exhaustive: every open row is in exactly one. That is the property the restore
///   depends on — a row in neither would be one nothing can ever close.
///
/// # Why one function with a flag rather than two statements
///
/// 🚨 The orphan predicate must name `subject_kind = 'node'` explicitly, and a second spelling is
/// exactly where that gets forgotten. A **pool** subject stores a *derived* UUID in `node`
/// (ADR-009 Increment 2), so `node NOT IN (SELECT id FROM nodes)` matches every one of them —
/// filter on the kind and a pool alert would be swept up as an orphan and closed, every restart.
///
/// # The `nodes` sub-select is no longer an exclusion (ADR-097 Increment 5)
///
/// Decision 4 dropped the deleted-node rows outright, and its stated reason was that nothing polls
/// a deleted node, so nothing could ever resolve its restored alert — it would be immortal.
/// **Increment 4 built exactly that path** ([`crate::alerts::AlertManager::forget_deleted_nodes`]),
/// which made the reason false and left the exclusion as the only thing keeping those rows open
/// forever: the restore dropped them, so the sweep — which reads memory — never saw them. Measured
/// 2026-08-31, 43,227 rows left open by deleting 15,000 nodes while core was stopped. So the rows
/// now come back too, through a separate call with its own budget.
fn open_alerts_sql(node_present: bool) -> String {
    // The two predicates are complements over the open rows. A non-node subject has no inventory
    // row that could be missing, so it belongs on the `present` side — which is also the side that
    // seeds the fleet, and a pool subject contributes nothing there either way.
    let subject = match node_present {
        true => "(subject_kind <> 'node' OR node IN (SELECT id FROM nodes))",
        false => "(subject_kind = 'node' AND node NOT IN (SELECT id FROM nodes))",
    };
    format!(
        "SELECT * FROM ( \
           SELECT DISTINCT ON (check_id) {HISTORY_COLUMNS} \
           FROM alert_history \
           ORDER BY check_id, {} \
         ) latest \
         WHERE NOT resolved AND {subject} \
         ORDER BY at_unix_ms DESC LIMIT $1",
        latest_order_by()
    )
}

/// The columns that decide which of a check's rows is its **latest** transition, most significant
/// first, every one descending (ADR-158 A7).
///
/// 🚨 **Two statements must agree on this and they are built from it.** The restore reads a check's
/// latest row to decide whether its alert is open ([`open_alerts_sql`]); the retention prune keeps
/// exactly that row when it is a fire ([`prune_sql`]). If the two orderings ever disagreed on a tie
/// — a fire and a clear in the same millisecond — the prune could delete the row the restore was
/// about to read, which is the defect this exists to stop.
const LATEST_TRANSITION_KEY: [&str; 3] = ["at_unix_ms", "resolved", "id"];

/// `at_unix_ms DESC, resolved DESC, id DESC` — the tail of the restore's `DISTINCT ON` ordering.
pub(crate) fn latest_order_by() -> String {
    LATEST_TRANSITION_KEY
        .iter()
        .map(|c| format!("{c} DESC"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `(n.at_unix_ms, n.resolved, n.id) > (h.at_unix_ms, h.resolved, h.id)`: row `n` comes after row
/// `h` in [`latest_order_by`]. A row-value comparison is lexicographic, and every column there is
/// descending, so "greater" is "sorts first" — the same order, not a second spelling of it.
fn newer_than(n: &str, h: &str) -> String {
    let side = |alias: &str| {
        LATEST_TRANSITION_KEY
            .iter()
            .map(|c| format!("{alias}.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!("({}) > ({})", side(n), side(h))
}

/// The retention prune (ADR-158 A7): rows older than `$1` seconds, **except** a check's latest row
/// when that row is a fire.
///
/// Those rows are exactly what [`AlertHistoryStore::open_alerts`] and
/// [`AlertHistoryStore::open_alerts_of_deleted_nodes`] return between them — every other old row is
/// either a resolve or has a newer row after it. Deleting by age alone took an alert that stayed
/// open longer than the retention setting out of the restore, so the next restart fired it a second
/// time, and one that recovered while core was down left its external incident open.
fn prune_sql() -> String {
    format!(
        "DELETE FROM alert_history h \
         WHERE h.recorded_at < now() - ($1::double precision * interval '1 second') \
           AND (h.resolved OR EXISTS ( \
                SELECT 1 FROM alert_history newer \
                WHERE newer.check_id = h.check_id AND {}))",
        newer_than("newer", "h")
    )
}

/// An empty set means *unfiltered*, which in this predicate is a `NULL` bind — never an empty
/// array, which `= ANY(…)` would match nothing at all against.
fn set_or_null(tokens: impl IntoIterator<Item = &'static str>) -> Option<Vec<String>> {
    let v: Vec<String> = tokens.into_iter().map(str::to_owned).collect();
    (!v.is_empty()).then_some(v)
}

/// Bind `$1..=$14` of [`HISTORY_FILTER_WHERE`], in the one order that matches it.
///
/// One helper because the sequence is positional and silent when wrong: swapping `$3` and `$4`
/// still compiles, still runs, and just answers a different question.
///
/// `named` is `$12`, the metrics whose alert name contains `f.metric`; [`AlertHistoryStore::search`]
/// derives it, so no caller can send a term without its names.
fn bind_history_filter<'q>(
    q: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    f: &'q HistoryFilter<'_>,
    named: &'q [String],
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    // `$1`/`$2` are the newest-first cursor. Any other order continues from `$16` instead, and
    // leaving these set would also cut off every row newer than the last one held.
    q.bind(f.before.filter(|_| f.order.is_newest()))
        .bind(f.before_id.filter(|_| f.order.is_newest()))
        .bind(f.since)
        .bind(f.until)
        .bind(set_or_null(f.severity.iter().map(|s| s.as_str())))
        .bind(set_or_null(f.state.iter().map(|s| s.as_str())))
        .bind(f.resolved)
        .bind(f.node_id)
        .bind(f.in_group)
        .bind(f.metric.map(yagra_common::node_search::like_escape))
        .bind(f.node_q.map(yagra_common::node_search::like_escape))
        .bind(named)
        .bind(f.root_cause)
        .bind(set_or_null(f.phase.iter().map(|p| p.as_str())))
}

/// PostgreSQL-backed alert history.
pub struct AlertHistoryStore {
    pool: PgPool,
}

impl AlertHistoryStore {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Append a fire (`resolved=false`) or recovery (`resolved=true`) record. Captures the
    /// metric (and numeric breach detail, if a threshold check) so the history is human-readable.
    ///
    /// Every subject is recorded. `node` holds the subject's storage identity — the node's own id
    /// for a node alert — and `subject_kind` is what says which it is (migration 0075).
    pub async fn record(
        &self,
        alert: &Alert,
        event: impl Into<HistoryEvent>,
    ) -> anyhow::Result<()> {
        let event = event.into();
        let (metric, value, threshold, direction) = breach_columns(alert);
        sqlx::query(
            "INSERT INTO alert_history \
             (id, node, subject_kind, subject_ref, check_id, severity, state, at_unix_ms, resolved, \
              metric, observed_value, threshold_value, direction, ifindex, row_key, row_name, \
              root_cause, rolled_up) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
                     $18)",
        )
        .bind(Uuid::new_v4())
        .bind(alert.subject.storage_id())
        .bind(alert.subject.kind().as_str())
        .bind(alert.subject.name())
        .bind(alert.check.as_uuid())
        .bind(alert.severity.as_str())
        .bind(alert.state.as_str())
        .bind(alert.at_unix_ms)
        .bind(event.resolved())
        .bind(metric)
        .bind(value)
        .bind(threshold)
        .bind(direction.map(Direction::as_str))
        .bind(ifindex_column(alert))
        .bind(alert.row.map(i64::from))
        .bind(alert.row_name.as_deref())
        .bind(alert.root_cause.map(|n| n.as_uuid()))
        .bind(event.rolled_up())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Append a **batch** of fire/resolve/roll-up records in one multi-row INSERT (the async ingest
    /// writer, ADR-025 — mirrors the event pipeline's batch writer). Runs off the matcher's hot
    /// path; a DB hiccup must not stop alerting. 18 columns × the writer's batch cap stays well under Postgres'
    /// 65535-parameter ceiling. Returns rows inserted.
    pub async fn record_batch<E: Copy + Into<HistoryEvent>>(
        &self,
        records: &[(Alert, E)],
    ) -> anyhow::Result<u64> {
        if records.is_empty() {
            return Ok(0);
        }
        let mut qb = sqlx::QueryBuilder::new(
            "INSERT INTO alert_history \
             (id, node, subject_kind, subject_ref, check_id, severity, state, at_unix_ms, resolved, \
              metric, observed_value, threshold_value, direction, ifindex, row_key, row_name, \
              root_cause, rolled_up) ",
        );
        qb.push_values(records, |mut b, (alert, event)| {
            let event: HistoryEvent = (*event).into();
            let (metric, value, threshold, direction) = breach_columns(alert);
            b.push_bind(Uuid::new_v4())
                .push_bind(alert.subject.storage_id())
                .push_bind(alert.subject.kind().as_str())
                .push_bind(alert.subject.name().map(str::to_owned))
                .push_bind(alert.check.as_uuid())
                .push_bind(alert.severity.as_str())
                .push_bind(alert.state.as_str())
                .push_bind(alert.at_unix_ms)
                .push_bind(event.resolved())
                .push_bind(metric)
                .push_bind(value)
                .push_bind(threshold)
                .push_bind(direction.map(Direction::as_str))
                .push_bind(ifindex_column(alert))
                .push_bind(alert.row.map(i64::from))
                .push_bind(alert.row_name.clone())
                .push_bind(alert.root_cause.map(|n| n.as_uuid()))
                .push_bind(event.rolled_up());
        });
        Ok(qb.build().execute(&self.pool).await?.rows_affected())
    }

    /// The RBAC group-visibility predicate over `alert_history` (ADR-014), bound as `$2`.
    ///
    /// History rows are keyed by node id, not by group, so unlike `NodeRepo`'s version this one goes
    /// through a subquery on `nodes`. The subquery is what makes it correct across a node that has
    /// since moved groups: it resolves membership *now*, which is the same answer every other read
    /// path gives, rather than freezing whatever was true when the alert fired.
    ///
    /// ⚠️ Same parenthesisation trap as `NodeRepo::SCOPE_PREDICATE` — `WHERE {SCOPE} AND a OR b`
    /// parses as `({SCOPE} AND a) OR b` and lets every `b` row escape the scope. The whole
    /// expression is therefore wrapped, and so is each side of its `OR`.
    ///
    /// **A non-node subject is visible to unrestricted callers only.** A pool alert *is* narrowable
    /// in principle — a scoped operator whose nodes are polled by that pool has every reason to see
    /// it, and `api/scope.rs::allows_subject` answers exactly that for the in-memory paths — but
    /// the answer needs effective-pool resolution (own > nearest ancestor folder > default), which
    /// lives in `poolres.rs` and not in SQL by design (0054). Rather than write a second, weaker
    /// copy of that resolution as a subquery, the aggregate side fails **closed**: a scoped caller
    /// sees node rows only. The row still reaches them through `GET /api/v1/alerts` and the live
    /// stream, which resolve pools properly.
    const SCOPE_PREDICATE: &'static str = "((subject_kind = 'node' \
         AND ($2::uuid[] IS NULL OR node IN (SELECT id FROM nodes WHERE group_id = ANY($2)))) \
         OR (subject_kind <> 'node' AND $2::uuid[] IS NULL))";

    /// What a **fire** is, and how far back to count — the one copy (ADR-112 Inc.2).
    ///
    /// Three aggregates below open with this predicate and each used to spell it out. That was
    /// survivable while they only had to agree with each other; it stopped being so when
    /// [`Self::fires_by_severity`] arrived, because its answer and [`Self::top_nodes_by_fires`]'s
    /// appear **two sections apart in one report** and a reader compares them.
    const FIRES_SINCE: &'static str = "resolved = false AND NOT rolled_up AND at_unix_ms >= $1";

    /// Alert **fires** in the window, counted per severity. Powers the report's "Alert summary".
    ///
    /// 🎯 **A SQL aggregate rather than a fold over recent rows** (ADR-112 Inc.2). The report used
    /// to read the newest 1000 history rows and count them in memory, so on a fleet with more than
    /// that many transitions inside the window the number was silently low — and the 1000 was
    /// shared with the resolutions, so the effective ceiling was roughly half. "Top alerting
    /// nodes", two sections away in the same report, has always been an aggregate, so the one
    /// document disagreed with itself.
    ///
    /// ⚠️ **No `subject_kind` filter, unlike [`Self::top_nodes_by_fires`].** That one ranks
    /// *nodes*, so a pool subject would rank as a node with no name. This counts severities, and
    /// the fold it replaces counted every row it was handed — restricting here would be a second,
    /// unasked-for change of meaning.
    ///
    /// ⚠️ **No scope predicate**, for the reason `reports/seams.rs` gives about `node_names`: a
    /// report is a fleet-wide artefact generated with no requesting principal (ADR-014 non-goal).
    pub async fn fires_by_severity(&self, since_ms: i64) -> anyhow::Result<Vec<(String, i64)>> {
        let rows = sqlx::query(&format!(
            "SELECT severity, count(*) AS n FROM alert_history WHERE {} GROUP BY severity",
            Self::FIRES_SINCE
        ))
        .bind(since_ms)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("severity")?, row.try_get::<i64, _>("n")?)))
            .collect()
    }

    /// Nodes with the most alert **fires** (resolved=false) at or after `since_ms` (Unix ms),
    /// highest first. Powers the "Top alerting nodes" widget (chronic offenders).
    ///
    /// Node subjects only — the ranking is of *nodes*, and `node` on a pool row is a derived
    /// identity that resolves to no inventory entry (migration 0075), so an unfiltered `GROUP BY`
    /// would rank a pool as a node with an unresolvable name.
    pub async fn top_nodes_by_fires(
        &self,
        since_ms: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<(Uuid, i64)>> {
        let rows = sqlx::query(&format!(
            "SELECT node, count(*) AS n FROM alert_history \
             WHERE {} AND subject_kind = 'node' \
             GROUP BY node ORDER BY n DESC LIMIT $2",
            Self::FIRES_SINCE
        ))
        .bind(since_ms)
        .bind(limit.clamp(1, 100))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("node")?, row.try_get::<i64, _>("n")?)))
            .collect()
    }

    /// Alert-fire counts bucketed by weekday (0=Sun … 6=Sat, UTC) × hour (0–23) at or after
    /// `since_ms`. Powers the "Alert calendar" heatmap. UTC so buckets are stable regardless of
    /// the DB session timezone.
    /// `groups` restricts the count to nodes in those folder groups (ADR-014); `None` counts the
    /// whole fleet. Unlike the rankings, this cannot be filtered after the fact — the counts are
    /// produced by the `GROUP BY` and there are no per-node rows left to drop — so the restriction
    /// has to be part of the query. It is written as [`Self::SCOPE_PREDICATE`]: always present,
    /// bound rather than interpolated, `NULL` meaning unrestricted. A conditionally-appended clause
    /// would have a branch that can be forgotten, and forgetting it fails **open**.
    pub async fn fires_by_weekday_hour(
        &self,
        since_ms: i64,
        groups: yagra_base::repo::GroupFilter<'_>,
    ) -> anyhow::Result<Vec<(i32, i32, i64)>> {
        let rows = sqlx::query(&format!(
            "SELECT \
                extract(dow from to_timestamp(at_unix_ms / 1000.0) at time zone 'UTC')::int AS dow, \
                extract(hour from to_timestamp(at_unix_ms / 1000.0) at time zone 'UTC')::int AS hour, \
                count(*) AS n \
             FROM alert_history WHERE {} AND {} \
             GROUP BY dow, hour",
            Self::FIRES_SINCE,
            Self::SCOPE_PREDICATE
        ))
        .bind(since_ms)
        .bind(groups.map(<[Uuid]>::to_vec))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    row.try_get("dow")?,
                    row.try_get("hour")?,
                    row.try_get::<i64, _>("n")?,
                ))
            })
            .collect()
    }

    /// One node's liveness rows for the availability graph (ADR-223): the last one recorded before
    /// `from_ms` — which says whether the node entered the period already down — then every one
    /// recorded since, oldest first, a fire before a resolve recorded in the same flush.
    ///
    /// `check` is `rules::check_id(node, LIVENESS)`, which is unique to the node, so the
    /// `(check_id, …)` index narrows to a handful of rows before `recorded_at` is looked at.
    /// `limit` bounds the rows inside the period; a node that flapped past it loses the newest, and
    /// [`crate::alerts::availability`] then reads the last fire as still open — which is why the
    /// caller sets it far above what [`crate::alerts::availability::SPANS_MAX`] can show.
    pub async fn liveness_rows(
        &self,
        check: Uuid,
        from_ms: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<crate::alerts::availability::LivenessRow>> {
        let rows = sqlx::query(
            "(SELECT at_unix_ms, (extract(epoch FROM recorded_at) * 1000)::bigint AS rec_ms, \
                     resolved, 0 AS part \
              FROM alert_history \
              WHERE check_id = $1 AND subject_kind = 'node' AND NOT rolled_up \
                AND recorded_at < to_timestamp($2::double precision / 1000.0) \
              ORDER BY recorded_at DESC, resolved DESC LIMIT 1) \
             UNION ALL \
             (SELECT at_unix_ms, (extract(epoch FROM recorded_at) * 1000)::bigint AS rec_ms, \
                     resolved, 1 AS part \
              FROM alert_history \
              WHERE check_id = $1 AND subject_kind = 'node' AND NOT rolled_up \
                AND recorded_at >= to_timestamp($2::double precision / 1000.0) \
              ORDER BY recorded_at, resolved LIMIT $3) \
             ORDER BY part, rec_ms, resolved",
        )
        .bind(check)
        .bind(from_ms)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(crate::alerts::availability::LivenessRow {
                    at_unix_ms: row.try_get("at_unix_ms")?,
                    recorded_at_ms: row.try_get("rec_ms")?,
                    resolved: row.try_get("resolved")?,
                })
            })
            .collect()
    }

    /// Every node's liveness transitions recorded at or after `since_ms`, in the order they were
    /// recorded and a fire before a resolve of the same flush, at most `limit` of them — what the
    /// grouping replay rebuilds each node's outages from (ADR-236 decision 13). Each comes with its
    /// own moment: a fire's is `at_unix_ms`, a resolve's is when it was recorded, because its
    /// `at_unix_ms` repeats the fire's (ADR-223 decision 2). `alert_history_liveness_idx`
    /// (migration 0172) holds just the rows this statement's `subject_kind` and `metric` name.
    pub async fn liveness_since(
        &self,
        since_ms: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<(Uuid, i64, bool)>> {
        let rows = sqlx::query(
            "SELECT node, resolved, \
                    CASE WHEN resolved THEN (extract(epoch FROM recorded_at) * 1000)::bigint \
                         ELSE at_unix_ms END AS moment_ms \
             FROM alert_history \
             WHERE subject_kind = 'node' AND metric = $1 AND NOT rolled_up \
               AND recorded_at >= to_timestamp($2::double precision / 1000.0) \
             ORDER BY recorded_at, resolved LIMIT $3",
        )
        .bind(yagra_alert::rules::LIVENESS)
        .bind(since_ms)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok((
                    r.try_get("node")?,
                    r.try_get("moment_ms")?,
                    r.try_get("resolved")?,
                ))
            })
            .collect()
    }

    /// Delete history rows older than `older_than_secs` (retention), keeping every alert that is
    /// still open (see [`prune_sql`]). Returns rows removed.
    pub async fn prune_old(&self, older_than_secs: i64) -> anyhow::Result<u64> {
        let res = sqlx::query(&prune_sql())
            .bind(older_than_secs as f64)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    /// A page of history rows (newest first unless `filter.order` says otherwise), narrowed by
    /// `filter`.
    ///
    /// See [`HISTORY_FILTER_WHERE`] for what each field means in SQL, and for the two things that
    /// are easy to get wrong here: `node` is a *subject* identity rather than a node reference, and
    /// the caller's RBAC scope is deliberately **not** part of this query.
    pub async fn search(&self, filter: &HistoryFilter<'_>) -> anyhow::Result<Vec<AlertHistoryRow>> {
        let sql = history_sorted_sql(filter.order);
        let named = filter
            .metric
            .map(crate::tsdb::metric_meaning::metrics_named_like)
            .unwrap_or_default();
        let mut query = bind_history_filter(sqlx::query(&sql), filter, &named)
            .bind(filter.limit.clamp(1, 1000));
        if !filter.order.is_newest() {
            query = query.bind(filter.before_id);
        }
        if let PageOrder::By(HistorySort::Site, _) = filter.order {
            let (folders, sites): (Vec<Uuid>, Vec<String>) =
                filter.site_of_folder.iter().cloned().unzip();
            query = query.bind(folders).bind(sites);
        }
        if let PageOrder::By(HistorySort::Metric, _) = filter.order {
            let (metrics, names): (Vec<&str>, Vec<&str>) =
                crate::tsdb::metric_meaning::alert_names().unzip();
            query = query.bind(metrics).bind(names);
        }
        let rows = query.fetch_all(&self.pool).await?;
        if rows.is_empty() && !filter.order.is_newest() {
            check_cursor(&self.pool, "alert_history", filter.before_id).await?;
        }
        Self::read_rows(rows)
    }

    /// The outage a History row opened (ADR-270): the node it is about, when it was recorded, and
    /// when the same check next recorded a resolve, or `None` while it is still open. `None`
    /// overall when no such row exists, or when the row opened no outage: only a node's up/down
    /// fire that was grouped under nobody does. A resolve, a roll-up or a threshold row would
    /// otherwise give a window that is about nothing, and members of whatever fell in it.
    pub async fn outage_window(&self, row: Uuid) -> anyhow::Result<Option<OutageWindow>> {
        let found = sqlx::query(
            "SELECT h.node, h.recorded_at, \
                    (SELECT min(r.recorded_at) FROM alert_history r \
                     WHERE r.check_id = h.check_id AND r.resolved \
                       AND r.recorded_at >= h.recorded_at) AS ended \
             FROM alert_history h \
             WHERE h.id = $1 AND h.subject_kind = 'node' AND h.metric = '__liveness__' \
               AND NOT h.resolved AND NOT h.rolled_up AND h.root_cause IS NULL",
        )
        .bind(row)
        .fetch_optional(&self.pool)
        .await?;
        found
            .map(|r| {
                Ok(OutageWindow {
                    node: r.try_get("node")?,
                    from: r.try_get("recorded_at")?,
                    until: r.try_get("ended")?,
                })
            })
            .transpose()
    }

    /// A page of history rows (newest first).
    ///
    /// `before` + `before_id` are the keyset cursor: when set, only rows strictly older than that
    /// **(recorded_at, id)** pair are returned, so the WebUI can page back through the whole log
    /// instead of being capped at one fetch.
    ///
    /// ⚠️ **The pair is not belt-and-braces — a timestamp alone loses rows.** `recorded_at` defaults
    /// to `now()`, which is the *transaction* timestamp, and [`AlertHistoryStore::record_batch`]
    /// writes an entire flush as one multi-row `INSERT`; every row of a flush therefore carries an
    /// identical `recorded_at`. With `recorded_at < $1` alone, a page boundary landing inside a
    /// flush skipped every sibling not yet returned, and did so silently. Migration 0082 replaced
    /// the single-column index with `(recorded_at DESC, id DESC)` so the composite cursor is an
    /// index seek rather than a filter.
    ///
    /// Passing `before` without `before_id` still means "strictly before this instant": the
    /// `coalesce` to the nil UUID makes the row comparison degrade to the timestamp, because no
    /// UUID sorts below nil. That keeps an N-1 client — which sends only `before` — correct rather
    /// than empty-handed.
    ///
    /// Fires and clears only. A roll-up row (ADR-270) is neither: it records an alert that stays
    /// open being grouped into an outage, and it carries the time of the fire it follows, so read
    /// as a transition it would show that fire a second time.
    pub async fn recent(
        &self,
        limit: i64,
        before: Option<DateTime<Utc>>,
        before_id: Option<Uuid>,
    ) -> anyhow::Result<Vec<AlertHistoryRow>> {
        self.search(&HistoryFilter {
            before,
            before_id,
            limit,
            phase: vec![HistoryPhase::Fired, HistoryPhase::Cleared],
            ..HistoryFilter::default()
        })
        .await
    }

    /// Every alert that was **open when the previous process stopped and is still about something
    /// the inventory holds** — the newest transition per check, kept only where that transition is
    /// a fire (see [`open_alerts_sql`]).
    ///
    /// This is what `alerts::restore` reads at startup (ADR-097 decision 2). Before it existed, the
    /// engine began every process believing nothing was wrong, so a still-broken device re-fired
    /// (one duplicate incident per restart — measured: 1,356 rows carrying only 18 clears, and one
    /// continuously-down device with eight `__liveness__` fires and no clear in 24 hours) while a
    /// device that recovered *during* the restart never resolved at all, leaving its incident open
    /// in the external tool forever.
    ///
    /// The rows this one leaves behind are [`Self::open_alerts_of_deleted_nodes`]'s, and they go to
    /// a different entry point on the engine — see that method for why the split is not cosmetic.
    ///
    /// ⚠️ `limit` is a backstop, not a policy: the answer is bounded by the number of checks, not by
    /// the size of the log. A deployment that hits it has more open alerts than a human could act on
    /// and wants to know, so the caller warns rather than silently restoring a prefix.
    pub async fn open_alerts(&self, limit: i64) -> anyhow::Result<Vec<AlertHistoryRow>> {
        self.open_alerts_where(limit, true).await
    }

    /// The other half: open alerts about a node the inventory **no longer holds** (ADR-097
    /// Increment 5).
    ///
    /// Deleting a node produces no poll result, so nothing on the poll path can ever resolve its
    /// alert; Increment 4's sweep is what closes it, and the sweep reads the engine's in-memory
    /// `active` set. That works while core is running and fails completely when the delete happens
    /// while core is **stopped**: decision 4 had the restore drop these rows, so by the time the
    /// sweep ran there was nothing in `active` to find. Measured 2026-08-31 — 15,000 nodes deleted
    /// by hand against a stopped core left **43,227** rows open, permanently, with the incidents
    /// they had opened in PagerDuty/JSM still open too.
    ///
    /// 🚨 **Its own budget, not a share of `open_alerts`'s.** One query for both would let a mass
    /// deletion push genuinely open alerts out of the restore — the rows are taken newest-first, and
    /// a load test's residue is the newest thing in the table. A deployment with more orphans than
    /// `limit` closes them across successive restarts instead of starving the live fleet once.
    pub async fn open_alerts_of_deleted_nodes(
        &self,
        limit: i64,
    ) -> anyhow::Result<Vec<AlertHistoryRow>> {
        self.open_alerts_where(limit, false).await
    }

    /// The outage each of `checks` was last recorded as grouped under (ADR-236; the column is
    /// migration 0193's): per check, `root_cause` of its most recently **written** row that is not a
    /// clear, or `None` when that row named no outage. A check with no such row is left out.
    ///
    /// 🚨 **Written order, not the restore's "latest transition".** [`Self::open_alerts`] picks a
    /// check's row by `at_unix_ms`, and a roll-up row carries the alert's own fire time, so a fire
    /// and the roll-ups that followed it tie there and fall to `id` - a random UUID. Which of them
    /// the restore read was a coin toss, so the attribution is read here by `recorded_at` instead.
    /// Rows written in one batch share it, and then `id` decides; the worst outcome of that tie is
    /// one more close of an incident already closed, which is what every restart did before.
    pub async fn last_roll_ups(
        &self,
        checks: &[Uuid],
    ) -> anyhow::Result<Vec<(Uuid, Option<Uuid>)>> {
        if checks.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT DISTINCT ON (check_id) check_id, root_cause \
             FROM alert_history \
             WHERE check_id = ANY($1) AND NOT resolved \
             ORDER BY check_id, recorded_at DESC, id DESC",
        )
        .bind(checks)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| Ok((r.try_get("check_id")?, r.try_get("root_cause")?)))
            .collect()
    }

    /// One reader for both sides, so the projection and the row interpretation cannot diverge.
    async fn open_alerts_where(
        &self,
        limit: i64,
        node_present: bool,
    ) -> anyhow::Result<Vec<AlertHistoryRow>> {
        let rows = sqlx::query(&open_alerts_sql(node_present))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Self::read_rows(rows)
    }

    /// Turn raw rows into [`AlertHistoryRow`]s. One reader for both statements — the projection is
    /// where the subject columns are interpreted, and a second copy could interpret them differently.
    fn read_rows(rows: Vec<sqlx::postgres::PgRow>) -> anyhow::Result<Vec<AlertHistoryRow>> {
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            // The subject is read first and as a whole. A row whose `subject_kind` this binary does
            // not know (a newer core wrote it) is **dropped**, not rendered as whatever its `node`
            // column happens to hold — for a non-node subject that is a derived identity which
            // resolves to no inventory entry, so showing it would invent a node.
            let kind: String = row.try_get("subject_kind")?;
            let name: Option<String> = row.try_get("subject_ref")?;
            let id: Uuid = row.try_get("node")?;
            let Some(subject) = SubjectKind::from_token(&kind)
                .and_then(|k| Subject::from_storage(k, id, name.as_deref()))
            else {
                unreadable_subject_skipped();
                continue;
            };
            let (node, subject_kind, subject_name) = AlertHistoryRow::project(&subject);
            let recorded_at: DateTime<Utc> = row.try_get("recorded_at")?;
            out.push(AlertHistoryRow {
                id: row.try_get("id")?,
                node,
                subject_kind,
                subject_name,
                subject_id: subject.storage_id(),
                check: row.try_get("check_id")?,
                // The column has no CHECK, so an unrecognised token means a newer core wrote
                // the row. Degrading beats failing the whole page of history, and `Info` /
                // `Unknown` are each the least-assertive member of their set — better to
                // under-state one row than to lose the log an operator is reading it from.
                severity: Severity::from_token(row.try_get("severity")?).unwrap_or(Severity::Info),
                state: NodeState::from_token(row.try_get("state")?).unwrap_or(NodeState::Unknown),
                at_unix_ms: row.try_get("at_unix_ms")?,
                resolved: row.try_get("resolved")?,
                metric: row.try_get("metric")?,
                observed_value: row.try_get("observed_value")?,
                threshold_value: row.try_get("threshold_value")?,
                direction: row
                    .try_get::<Option<String>, _>("direction")?
                    .as_deref()
                    .and_then(Direction::from_token),
                // Stored as INTEGER; a negative value could only come from a hand-written row, and
                // there is no port it could name, so it degrades to "no port" like a NULL rather
                // than wrapping into a plausible-looking one.
                ifindex: row
                    .try_get::<Option<i32>, _>("ifindex")?
                    .and_then(|v| u32::try_from(v).ok()),
                // BIGINT because a row key is a whole `u32`; anything outside it could only be a
                // hand-written row, and it degrades to "no row" like a NULL.
                row: row
                    .try_get::<Option<i64>, _>("row_key")?
                    .and_then(|v| u32::try_from(v).ok()),
                row_name: row.try_get("row_name")?,
                recorded_at: recorded_at.to_rfc3339(),
                root_cause: row.try_get("root_cause")?,
                rolled_up: row.try_get("rolled_up")?,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_alert::Breach;
    use yagra_common::{CheckId, NodeId};

    /// This module's code, comments stripped — see
    /// [`crate::module_source::code_no_comments`] for why both.
    fn production_source() -> String {
        crate::module_source::code_no_comments("src/alerts", "history")
    }

    fn alert(metric: &str, breach: Option<Breach>) -> Alert {
        Alert {
            subject: yagra_alert::Subject::Node(NodeId::new()),
            check: CheckId::from(Uuid::new_v4()),
            severity: Severity::Critical,
            state: NodeState::Critical,
            at_unix_ms: 1_000,
            metric: metric.to_owned(),
            breach,
            flapping: false,
            root_cause: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        }
    }

    #[test]
    fn a_liveness_alert_stores_null_rather_than_an_empty_metric() {
        // `""` would render as a blank cell where the UI expects "—"; NULL is the shape the reader
        // already handles for legacy rows.
        let (metric, value, threshold, direction) = breach_columns(&alert("", None));
        assert_eq!(metric, None);
        assert_eq!((value, threshold, direction), (None, None, None));
    }

    #[test]
    fn a_threshold_alert_stores_its_breach_detail() {
        let (metric, value, threshold, direction) = breach_columns(&alert(
            "icmp_rtt_ms",
            Some(Breach {
                value: 150.0,
                threshold: Some(100.0),
                direction: Direction::Above,
            }),
        ));
        assert_eq!(metric.as_deref(), Some("icmp_rtt_ms"));
        assert_eq!(value, Some(150.0));
        assert_eq!(threshold, Some(100.0));
        assert_eq!(direction, Some(Direction::Above));
    }

    #[test]
    fn a_breach_with_no_crossed_bound_keeps_its_observed_value() {
        // `threshold` is optional inside a breach (the committed severity may have no bound of its
        // own), but the observed value and direction are always known — dropping them would leave
        // the history saying "something fired" with nothing to read.
        let (_, value, threshold, direction) = breach_columns(&alert(
            "cpu_util",
            Some(Breach {
                value: 91.0,
                threshold: None,
                direction: Direction::Above,
            }),
        ));
        assert_eq!(value, Some(91.0));
        assert_eq!(threshold, None);
        assert_eq!(direction, Some(Direction::Above));
    }

    /// Collapse every run of whitespace to one space and drop the `` line-continuations, so a
    /// statement's meaning is compared rather than how its string literal happens to be wrapped.
    /// (`include_str!` hands back the raw source, backslashes and all.)
    fn squash(s: &str) -> String {
        s.split_whitespace()
            .filter(|t| *t != "\\")
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn both_writers_insert_the_same_columns_in_the_same_order() {
        // There are two writers — the per-alert `record` and the batch `record_batch` — and a
        // multi-row INSERT binds positionally. If their column lists ever drifted apart, every
        // value in the batch would land one column over: severities into `state`, timestamps into
        // `resolved`. Nothing would error; the history would just be wrong. So the two lists are
        // compared to *each other* rather than to a third copy that could itself go stale.
        let src = squash(&production_source());
        let lists: Vec<&str> = src
            .match_indices("INSERT INTO alert_history")
            .filter_map(|(i, m)| {
                let rest = &src[i + m.len()..];
                let open = rest.find('(')?;
                let close = rest.find(')')?;
                (open < close).then(|| rest[open..=close].trim())
            })
            .collect();
        assert_eq!(
            lists.len(),
            2,
            "expected the single-row and the batch writer"
        );
        assert_eq!(
            lists[0], lists[1],
            "the two alert_history INSERTs name different columns — the batch writer will file \
             every value under its neighbour's column"
        );
        // And the placeholder list is as long as the column list, so a column added to one
        // without a matching value fails here rather than at runtime (Postgres would reject it,
        // but only on the first alert of a deployment that already stopped recording history).
        //
        // Derived from the column list rather than pinned to a literal count: a magic number here
        // is a second copy of the same fact, and the one that gets "fixed" to match rather than
        // read. What is actually invariant is column count == placeholder count.
        let cols = lists[0].matches(',').count() + 1;
        let placeholders: Vec<String> = (1..=cols).map(|i| format!("${i}")).collect();
        let values = format!("VALUES ({})", placeholders.join(", "));
        assert!(
            src.contains(&values),
            "the single-row INSERT names {cols} columns but its VALUES list is not {values}"
        );
        // The batch writer builds its values with `push_bind` instead of a VALUES literal, so
        // count those the same way — this is the half that has no Postgres-side backstop at all
        // when it is short, because `QueryBuilder` simply emits a narrower row.
        let batch = src
            .split_once("push_values(records")
            .expect("the batch writer exists")
            .1;
        let body = batch.split_once("});").map_or(batch, |(b, _)| b);
        assert_eq!(
            body.matches("push_bind(").count(),
            cols,
            "the batch writer binds a different number of values than the column list names"
        );
    }

    #[test]
    fn a_clear_and_a_roll_up_happened_when_they_were_recorded() {
        let row = |resolved, rolled_up, recorded_at: &str| AlertHistoryRow {
            id: Uuid::nil(),
            node: None,
            subject_kind: SubjectKind::Node,
            subject_name: None,
            subject_id: Uuid::nil(),
            check: Uuid::nil(),
            severity: Severity::Critical,
            state: NodeState::Critical,
            at_unix_ms: 1_000,
            resolved,
            metric: None,
            observed_value: None,
            threshold_value: None,
            direction: None,
            recorded_at: recorded_at.to_owned(),
            root_cause: None,
            rolled_up,
            ifindex: None,
            row: None,
            row_name: None,
        };
        let later = "1970-01-01T00:10:00+00:00";
        assert_eq!(row(false, false, later).moment_ms(), 1_000);
        assert_eq!(row(true, false, later).moment_ms(), 600_000);
        assert_eq!(row(false, true, later).moment_ms(), 600_000);
        assert_eq!(row(true, false, "").moment_ms(), 1_000);
    }

    #[test]
    fn a_node_row_projects_and_reads_back_as_the_same_subject() {
        // `project` and `subject` are inverses by construction — the scope filter and the restore
        // both go through the second, and the writer through the first.
        for subject in [
            yagra_alert::Subject::Node(NodeId::new()),
            yagra_alert::Subject::Pool("tokyo".to_owned()),
            // Identified by id and not a node: `node` is `None` and there is no name, so the
            // stored id is the only thing that can bring it back (ADR-164 decision 18).
            yagra_alert::Subject::MerakiOrg(Uuid::from_u128(0xACE)),
            yagra_alert::Subject::CloudOrg(Uuid::from_u128(0xACE)),
        ] {
            let (node, subject_kind, subject_name) = AlertHistoryRow::project(&subject);
            let row = AlertHistoryRow {
                id: Uuid::new_v4(),
                node,
                subject_kind,
                subject_name,
                subject_id: subject.storage_id(),
                check: Uuid::new_v4(),
                severity: Severity::Critical,
                state: NodeState::Critical,
                at_unix_ms: 1,
                resolved: false,
                metric: None,
                observed_value: None,
                threshold_value: None,
                direction: None,
                recorded_at: String::new(),
                root_cause: None,
                rolled_up: false,
                ifindex: None,
                row: None,
                row_name: None,
            };
            assert_eq!(row.subject().as_ref(), Some(&subject), "{subject}");
            // `node` is populated exactly when the subject is a node — that biconditional is what
            // the WebUI and the scope filter both branch on.
            assert_eq!(row.node.is_some(), subject.node().is_some(), "{subject}");
        }
    }

    #[test]
    fn the_node_rankings_and_the_scope_predicate_both_name_the_subject_kind() {
        // Two different failures, one root cause. `top_nodes_by_fires` ranks *nodes*, so a pool
        // row's derived id must not enter its GROUP BY (it resolves to no inventory entry and
        // would render as a raw UUID). `SCOPE_PREDICATE` must not let a non-node row past a group
        // filter it cannot evaluate — the fail-closed side of the trade documented on the const.
        let src = squash(&production_source());
        // "A fire since T" is one const, interpolated by all three aggregates (ADR-112 Inc.2).
        // Counted rather than re-spelled per statement: three literals that had to agree is
        // exactly what the const removed, and writing them out here would put the third copy in
        // the test. What made it worth removing: two of the three answer the *same report*, two
        // sections apart, and a reader compares them.
        // A roll-up row (ADR-270) is not a fire: every aggregate skips it through this one const.
        assert_eq!(
            AlertHistoryStore::FIRES_SINCE,
            "resolved = false AND NOT rolled_up AND at_unix_ms >= $1"
        );
        assert_eq!(
            src.matches("Self::FIRES_SINCE").count(),
            3,
            "every fire aggregate must count from the one predicate"
        );
        assert!(
            src.contains("WHERE {} AND subject_kind = 'node' GROUP BY node"),
            "the node ranking no longer filters to node subjects"
        );
        // The whole predicate is parenthesised and so is each side of its `OR` — it is
        // interpolated into `… AND {}`, where an unwrapped `OR` would let every non-node row
        // escape every scope.
        assert!(src.contains(
            "((subject_kind = 'node' AND ($2::uuid[] IS NULL OR node IN \
             (SELECT id FROM nodes WHERE group_id = ANY($2)))) \
             OR (subject_kind <> 'node' AND $2::uuid[] IS NULL))"
        ));
    }

    #[test]
    fn an_unreadable_severity_or_state_degrades_instead_of_failing_the_page() {
        // Neither column has a DB CHECK, so a newer core's token reaches this reader. Losing one
        // row's precision beats 500-ing the history screen an operator is mid-incident on.
        assert_eq!(
            Severity::from_token("nonsense").unwrap_or(Severity::Info),
            Severity::Info
        );
        assert_eq!(
            NodeState::from_token("nonsense").unwrap_or(NodeState::Unknown),
            NodeState::Unknown
        );
        // The fallbacks are the least-assertive member of each set, not an arbitrary pick.
        assert_eq!(Severity::ALL[0], Severity::Info);
        // A known token still round-trips, so the fallback is not swallowing everything.
        assert_eq!(Severity::from_token("critical"), Some(Severity::Critical));
        assert_eq!(
            NodeState::from_token("unreachable"),
            Some(NodeState::Unreachable)
        );
    }

    #[test]
    fn history_paging_is_keyset_and_every_limit_is_clamped() {
        let src = production_source();
        // The cursor is a bound (timestamptz, uuid) pair compared with `<`, never an offset.
        assert!(src.contains("($1::timestamptz IS NULL OR (recorded_at, id) <"));
        assert!(
            !src.contains("OFFSET"),
            "OFFSET paging reintroduced — rows shift under the reader as alerts fire"
        );
        // Both caller-supplied limits are clamped: an unbounded top-N is a DoS vector.
        assert!(src.contains("limit.clamp(1, 1000)"));
        assert!(src.contains("limit.clamp(1, 100)"));
    }

    #[test]
    fn the_page_orders_by_exactly_the_columns_its_cursor_compares() {
        // A keyset cursor is only valid for the ordering it was built for. If the ORDER BY and the
        // cursor ever name different columns — or the same columns in a different direction — paging
        // skips and repeats rows, and does so without any error.
        let src = production_source();
        assert!(src.contains("ORDER BY recorded_at DESC, id DESC"));
        assert!(
            !src.contains("ORDER BY recorded_at DESC LIMIT"),
            "the single-column ordering is back, but the cursor is a pair"
        );
    }

    #[test]
    fn a_timestamp_only_cursor_still_means_strictly_before_that_instant() {
        // An N-1 WebUI sends `before` and no `before_id`. `(recorded_at, id) < ($1, NULL)` would be
        // NULL for every row — an empty page, i.e. "you have reached the end" — so the nil-UUID
        // coalesce is load-bearing, not tidiness. Nothing sorts below the nil UUID, which is what
        // degrades the row comparison back to `recorded_at < $1`.
        let src = production_source();
        assert!(src.contains("coalesce($2::uuid, '00000000-0000-0000-0000-000000000000'::uuid)"));
    }

    #[test]
    fn a_node_or_group_filter_names_the_subject_kind_beside_the_id() {
        // The migration-0075 trap: `alert_history.node` is a *subject* identity, not a node
        // reference. A bare `node = $8` would also match the derived UUID of a pool subject, and a
        // group filter admitting pool rows would put Yagra's own coverage alerts into an answer
        // about one site's devices. Nothing but a source check can catch this without a database.
        //
        // `$11` (the node-name substring) is here for the same reason and is the newer trap: it
        // reads like a filter on a *name*, so the subject-kind pairing looks redundant until you
        // notice a pool subject's derived UUID can collide with a real node's id.
        for bind in ["$8", "$9", "$11", "$13"] {
            let clause = HISTORY_FILTER_WHERE
                .split(&format!("({bind}::"))
                .nth(1)
                .unwrap_or_else(|| panic!("{bind} clause"));
            let clause = clause.split(" AND (").next().unwrap_or(clause);
            assert!(
                clause.contains("subject_kind = 'node'"),
                "{bind} filters on `node` without restricting to node subjects: {clause}"
            );
        }
    }

    /// ADR-270 Inc.4: the `phase` filter's tokens are the ones the SQL derives from a row's two
    /// columns, so a token the parser accepts is one a row can carry.
    #[test]
    fn every_phase_token_is_one_the_sql_derives_from_a_row() {
        for p in HistoryPhase::ALL {
            assert_eq!(HistoryPhase::from_token(p.as_str()), Some(p));
            let literal = format!("'{}'", p.as_str());
            assert!(HISTORY_FILTER_WHERE.contains(&literal), "{p:?}");
        }
        assert_eq!(HistoryPhase::from_token("resolved"), None);
    }

    /// The History screen's Event column offers `HISTORY_PHASES` (`web/src/pages/historyQuery.ts`),
    /// which the API document cannot carry: `phase` is a plain string list. A token the screen
    /// offers and the API does not know answers 400 for the whole page; one the API gains and the
    /// screen does not list is never offered. ⚠️ It reads the TS array from one line.
    #[test]
    fn the_history_screen_offers_exactly_the_phases_the_api_takes() {
        let ts = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../web/src/pages/historyQuery.ts"),
        )
        .expect("web/src/pages/historyQuery.ts");
        let line = ts
            .lines()
            .find(|l| l.contains("export const HISTORY_PHASES"))
            .expect("HISTORY_PHASES is declared in historyQuery.ts");
        let listed: Vec<&str> = line.split('\'').skip(1).step_by(2).collect();
        let ours: Vec<&str> = HistoryPhase::ALL.iter().map(|p| p.as_str()).collect();
        assert_eq!(ours.len(), 3, "the published tokens");
        assert_eq!(
            listed, ours,
            "historyQuery.ts lists exactly these, in this order"
        );
    }

    #[test]
    fn the_history_filter_binds_every_placeholder_it_names() {
        // Positional and silent when wrong: swapping two binds still compiles, still runs, and just
        // answers a different question.
        let named = (1..=14)
            .filter(|n| HISTORY_FILTER_WHERE.contains(&format!("${n}")))
            .count();
        assert_eq!(named, 14, "the predicate should name exactly $1..=$14");
        assert!(
            !HISTORY_FILTER_WHERE.contains("$15"),
            "$15 is the page size"
        );
        let binds = production_source()
            .split("fn bind_history_filter")
            .nth(1)
            .expect("the bind helper")
            .split("pub struct AlertHistoryStore")
            .next()
            .expect("split always yields a first element")
            .matches(".bind(")
            .count();
        assert_eq!(binds, named, "one bind per placeholder");
        assert!(history_page_sql().contains("LIMIT $15"));
    }

    #[test]
    fn the_history_filter_carries_the_requested_group_and_not_the_callers_scope() {
        // The decision this pins: `SCOPE_PREDICATE` fails *closed* for a non-node subject, because
        // pool→group resolution lives in `poolres.rs` and not in SQL. Pushing the caller's scope in
        // here would therefore hide pool-coverage alerts from exactly the scoped operator whose site
        // had gone dark. The handler post-filters instead, through `allows_subject`, which resolves
        // pools properly. Exactly one `nodes` subquery — the *requested* group — belongs here.
        // Counting `nodes` subqueries stopped working when `$11` (then `$12`) added a second one that asks a
        // different question (a name substring). What must stay unique is the *group* shape —
        // that is the one the caller's scope would take.
        assert_eq!(
            HISTORY_FILTER_WHERE.matches("group_id = ANY(").count(),
            1,
            "a second group subquery means the caller's scope was pushed into this predicate"
        );
        assert!(
            !HISTORY_FILTER_WHERE.contains("subject_kind <> 'node'"),
            "the fail-closed scope arm belongs to SCOPE_PREDICATE, not to the filter"
        );
    }

    #[test]
    fn the_filter_is_always_present_rather_than_appended_when_set() {
        // The fail-open shape: a conditionally-built WHERE has a branch someone can forget, and the
        // branch that gets forgotten returns *more* rows, not fewer.
        //
        // Twelve arms for fourteen binds, and two deliberate exceptions. `before_id` (`$2`) has no
        // meaning without `before`, so instead of its own "no filter" arm it is absorbed by the
        // `coalesce` inside `$1`'s. That is what makes a cursor of `before` alone degrade to
        // "strictly before this instant" rather than matching nothing. The named metrics (`$12`)
        // only widen `$10`'s search, so they sit inside `$10`'s arm: an arm of their own would
        // filter on names when no term was given.
        assert_eq!(
            HISTORY_FILTER_WHERE.matches(" IS NULL").count(),
            12,
            "every bind but the cursor's second half must carry its own 'no filter' arm"
        );
        assert!(
            !HISTORY_FILTER_WHERE.contains("$2::uuid IS NULL"),
            "before_id gained its own arm — then a cursor without it matches nothing"
        );
        assert!(
            !HISTORY_FILTER_WHERE.contains("$12::text[] IS NULL"),
            "the named metrics gained their own arm — then they filter without a term"
        );
    }

    #[test]
    fn the_row_carries_the_identity_its_cursor_needs() {
        // The cursor's second half has to be readable off a row the client already holds, or the
        // client cannot build the next request. `id` is also the only unique key on the row — the
        // WebUI's previous composite React key could collide within one flush.
        assert!(HISTORY_COLUMNS.starts_with("id, node, subject_kind"));
        assert!(production_source().contains("id: row.try_get(\"id\")?"));
    }

    /// Two statements, one reader. `read_rows` names its columns by string, so a projection that
    /// dropped one would compile, run, and fail at `try_get` — for `open_alerts` that means core
    /// refusing to start. Pin both statements to the shared list instead.
    #[test]
    fn both_statements_project_the_columns_the_reader_names() {
        for sql in [
            history_page_sql(),
            open_alerts_sql(true),
            open_alerts_sql(false),
        ] {
            assert!(
                sql.contains(HISTORY_COLUMNS),
                "a statement spells its own column list: {sql}"
            );
        }
        let src = production_source();
        let reader = src.split("fn read_rows").nth(1).expect("the reader");
        for col in HISTORY_COLUMNS.split(',').map(str::trim) {
            // Matched on the call's argument rather than on `try_get("…")`, because two columns are
            // fetched through a turbofish (`try_get::<Option<i32>, _>("ifindex")`). `node` and
            // `subject_ref` are read into the subject before the struct is built and `check_id`
            // lands in a field called `check`; every one is still fetched by its column name.
            assert!(
                reader.contains(&format!("(\"{col}\")")),
                "the reader never fetches {col}"
            );
        }
    }

    /// The tie-break is the difference between "do not restore an ambiguous pair" and "resurrect a
    /// closed incident", and neither a compiler nor a running deployment would tell you which one
    /// you shipped.
    #[test]
    fn the_open_query_breaks_ties_towards_the_clear() {
        for sql in [open_alerts_sql(true), open_alerts_sql(false)] {
            assert!(
                sql.contains("ORDER BY check_id, at_unix_ms DESC, resolved DESC"),
                "a fire and a clear sharing a millisecond must resolve in favour of the clear: {sql}"
            );
            assert!(sql.contains("WHERE NOT resolved"));
        }
    }

    /// 🚨 The orphan side must name the subject kind, and nothing but this test says so.
    ///
    /// A **pool** subject stores a derived UUID in `node` (ADR-009 Increment 2), so it is in no
    /// deployment's `nodes` table and `node NOT IN (SELECT id FROM nodes)` matches every one of
    /// them. Drop the `subject_kind` clause and every pool alert is read back as an orphan and
    /// closed by the deleted-node sweep, on every restart, with no error anywhere.
    #[test]
    fn only_node_subjects_can_be_orphans() {
        let orphans = open_alerts_sql(false);
        assert!(
            orphans.contains("subject_kind = 'node' AND node NOT IN (SELECT id FROM nodes)"),
            "the orphan side must be narrowed to node subjects: {orphans}"
        );
    }

    /// The two sides are complements: every open row is in exactly one, so no row is left with
    /// nothing that could ever close it — which is the whole of ADR-097 Increment 5.
    ///
    /// Asserted on the text because there is no database here. The `NOT` is what makes them
    /// disjoint and the `subject_kind` split is what makes them exhaustive, so both spellings are
    /// pinned rather than merely "they differ".
    #[test]
    fn the_two_open_queries_partition_the_open_rows() {
        let present = open_alerts_sql(true);
        let orphans = open_alerts_sql(false);
        assert_ne!(present, orphans, "the flag must change the statement");
        assert!(
            present.contains("subject_kind <> 'node' OR node IN (SELECT id FROM nodes)"),
            "the present side keeps non-node subjects and live nodes: {present}"
        );
        // Belt and braces on the needle above: `node IN` is a substring of nothing on the orphan
        // side only because of the ` NOT `, so assert the negation explicitly rather than trusting
        // substring luck.
        assert!(!present.contains("NOT IN (SELECT id FROM nodes)"));
        assert!(!orphans.contains("subject_kind <> 'node'"));
    }

    /// The prune and the restore are built from one ordering, so a tie cannot be broken one way by
    /// the statement that reads the latest row and the other way by the one that keeps it. The
    /// database test proves the two agree on a fixture; this pins that neither spells its own.
    #[test]
    fn the_prune_and_the_restore_are_built_from_one_ordering() {
        assert_eq!(latest_order_by(), "at_unix_ms DESC, resolved DESC, id DESC");
        assert_eq!(
            newer_than("n", "h"),
            "(n.at_unix_ms, n.resolved, n.id) > (h.at_unix_ms, h.resolved, h.id)"
        );
        for present in [true, false] {
            assert!(
                open_alerts_sql(present)
                    .contains(&format!("ORDER BY check_id, {}", latest_order_by())),
                "{}",
                open_alerts_sql(present)
            );
        }
        let prune = prune_sql();
        assert!(prune.contains(&newer_than("newer", "h")), "{prune}");
        assert!(prune.contains("h.resolved OR EXISTS"), "{prune}");
    }

    #[test]
    fn the_calendar_buckets_in_utc_so_they_do_not_move_with_the_session_timezone() {
        // Without the explicit zone the buckets would depend on whatever the DB session is set to,
        // so the same fleet would render a different heatmap from two cores.
        let src = production_source();
        assert_eq!(src.matches("at time zone 'UTC'").count(), 2);
    }

    // ── Against a real database (ADR-114) ────────────────────────────────────────────────
    //
    // ADR-112 Increment 2 moved the "Fires in window" count out of a fold over
    // `recent_history(1000)` and into `fires_by_severity`. It said, in as many words, what that
    // cost: "resolutions are not fires" and "the window excludes what is outside it" had been
    // assertions over the fold, reachable from a fake, and became SQL that no fake can see. These
    // are those assertions, back — and the third is the one the hardware could not answer.

    /// A fire (or resolution) for `subject`, at `at_unix_ms`, with `severity`.
    fn fire(node: Uuid, severity: Severity, at_unix_ms: i64) -> Alert {
        Alert {
            subject: yagra_alert::Subject::Node(NodeId::from(node)),
            check: CheckId::from(Uuid::new_v4()),
            severity,
            state: NodeState::Critical,
            at_unix_ms,
            metric: "icmp_rtt_ms".to_owned(),
            breach: None,
            flapping: false,
            root_cause: None,
            ifindex: None,
            row: None,
            row_name: None,
            notify_held_until: None,
            snmp_failure: None,
            grouped: Vec::new(),
        }
    }

    /// The availability graph's read (ADR-223): one node's liveness rows only, the last one before
    /// the window and every one inside it, oldest first — a fire ahead of the clear recorded in the
    /// same flush.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn liveness_rows_are_the_last_before_the_window_then_the_window(pool: sqlx::PgPool) {
        let node = yagra_base::pgtest::node(&pool, "n1", 1, None).await;
        let other = yagra_base::pgtest::node(&pool, "n2", 2, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let check = yagra_alert::rules::check_id(NodeId::from(node), yagra_alert::rules::LIVENESS);
        let liveness = |at: i64| Alert {
            check,
            metric: yagra_alert::rules::LIVENESS.to_owned(),
            ..fire(node, Severity::Critical, at)
        };
        const H: i64 = 3_600_000;
        let base = 1_700_000_000_000i64;
        store
            .record_batch(&[
                (liveness(base), false),          // an outage long before the window
                (liveness(base), true),           // ... cleared an hour later (still before)
                (liveness(base + 10 * H), false), // open when the window starts
                (liveness(base + 10 * H), true),  // ... cleared inside it
                (liveness(base + 20 * H), false), // open still
                (fire(other, Severity::Critical, base + 21 * H), false), // another check
            ])
            .await
            .expect("record");
        // The writer stamps `now()`; give each row the instant the engine would have.
        sqlx::query(
            "UPDATE alert_history SET recorded_at = to_timestamp(\
             (at_unix_ms + CASE WHEN resolved THEN 3600000 ELSE 0 END) / 1000.0)",
        )
        .execute(&pool)
        .await
        .expect("stamp");

        let from = base + 10 * H + 30 * 60_000;
        let rows = store
            .liveness_rows(check.as_uuid(), from, 100)
            .await
            .expect("read");
        let shape: Vec<(i64, bool)> = rows.iter().map(|r| (r.at_unix_ms, r.resolved)).collect();
        assert_eq!(
            shape,
            vec![
                (base + 10 * H, false),
                (base + 10 * H, true),
                (base + 20 * H, false)
            ],
            "the open fire before the window, then the window's rows, and no other check's"
        );
        assert_eq!(
            rows[1].recorded_at_ms,
            base + 11 * H,
            "the clear's own recorded time"
        );
    }

    /// What the restart reads to put each open liveness alert back inside its outage (ADR-236):
    /// the attribution of the check's most recently **written** row that is not a clear. A roll-up
    /// row carries its alert's own fire time, so the restore's `at_unix_ms` order ties it with the
    /// fire and falls to a random id - the ids below are chosen so that order would pick the fire,
    /// and the written order has to win anyway.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_last_roll_up_is_read_in_written_order(pool: sqlx::PgPool) {
        let border = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let member = yagra_base::pgtest::node(&pool, "ap-01", 2, None).await;
        let freed = yagra_base::pgtest::node(&pool, "ap-02", 3, None).await;
        let closed = yagra_base::pgtest::node(&pool, "ap-03", 4, None).await;
        let unasked = yagra_base::pgtest::node(&pool, "ap-04", 5, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let liveness = |node: Uuid, root: Option<Uuid>| Alert {
            check: yagra_alert::rules::check_id(NodeId::from(node), yagra_alert::rules::LIVENESS),
            metric: yagra_alert::rules::LIVENESS.to_owned(),
            root_cause: root.map(NodeId::from),
            ..fire(node, Severity::Critical, 1_700_000_000_000)
        };
        // Each check's rows in the order they were written; every row of one alert shares its fire
        // time, as the engine writes them.
        let written: [(Uuid, Option<Uuid>, HistoryEvent); 7] = [
            // Paged on its own, then was rolled up: inside the outage.
            (member, None, HistoryEvent::Fire),
            (member, Some(border), HistoryEvent::RolledUp),
            // Rolled up from the start, then its border came back: on its own again.
            (freed, Some(border), HistoryEvent::Fire),
            (freed, None, HistoryEvent::Fire),
            // A clear is not an attribution: the fire before it is what was last recorded.
            (closed, Some(border), HistoryEvent::Fire),
            (closed, None, HistoryEvent::Resolve),
            (unasked, Some(border), HistoryEvent::Fire),
        ];
        for (i, (node, root, event)) in written.iter().enumerate() {
            store
                .record(&liveness(*node, *root), *event)
                .await
                .expect("record");
            // Written order is `recorded_at`; the id runs the other way, so that `id DESC` - the
            // restore's tie-break - would pick each check's first row. The row just recorded is
            // the only one still stamped with today's `now()`.
            sqlx::query(
                "UPDATE alert_history SET recorded_at = to_timestamp(1700000000 + $1), id = $2 \
                  WHERE recorded_at > to_timestamp(1700001000)",
            )
            .bind(i as f64)
            .bind(Uuid::from_u128(u128::MAX - i as u128))
            .execute(&pool)
            .await
            .expect("stamp");
        }

        let check = |node: Uuid| {
            yagra_alert::rules::check_id(NodeId::from(node), yagra_alert::rules::LIVENESS).as_uuid()
        };
        let mut got = store
            .last_roll_ups(&[check(member), check(freed), check(closed)])
            .await
            .expect("read");
        got.sort();
        let mut want = vec![
            (check(member), Some(border)),
            (check(freed), None),
            (check(closed), Some(border)),
        ];
        want.sort();
        assert_eq!(got, want, "and nothing about a check that was not asked");
        assert!(store.last_roll_ups(&[]).await.expect("read").is_empty());
    }

    /// ADR-270: an outage's members are the other nodes' liveness rows grouped under its border
    /// while it lasted; a roll-up is a row of its own that no fire count sees; and the window ends
    /// at the border's resolve.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_outages_members_are_read_from_their_own_rows(pool: sqlx::PgPool) {
        let border = yagra_base::pgtest::node(&pool, "sw-01", 1, None).await;
        let inner = yagra_base::pgtest::node(&pool, "ap-01", 2, None).await;
        let paged = yagra_base::pgtest::node(&pool, "ap-02", 3, None).await;
        let later = yagra_base::pgtest::node(&pool, "ap-03", 4, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let liveness = |node: Uuid, at: i64, root: Option<Uuid>| Alert {
            check: yagra_alert::rules::check_id(NodeId::from(node), yagra_alert::rules::LIVENESS),
            metric: yagra_alert::rules::LIVENESS.to_owned(),
            root_cause: root.map(NodeId::from),
            ..fire(node, Severity::Critical, at)
        };
        const M: i64 = 60_000;
        let base = 1_700_000_000_000i64;
        store
            .record_batch(&[
                (liveness(paged, base, None), HistoryEvent::Fire), // paged on its own first
                (liveness(border, base + M, None), HistoryEvent::Fire),
                (
                    liveness(paged, base + M, Some(border)),
                    HistoryEvent::RolledUp,
                ),
                (
                    liveness(inner, base + 2 * M, Some(border)),
                    HistoryEvent::Fire,
                ),
                (liveness(border, base + 9 * M, None), HistoryEvent::Resolve),
                // The next outage of the same border, which is not this one's.
                (
                    liveness(later, base + 20 * M, Some(border)),
                    HistoryEvent::Fire,
                ),
            ])
            .await
            .expect("record");
        sqlx::query("UPDATE alert_history SET recorded_at = to_timestamp(at_unix_ms / 1000.0)")
            .execute(&pool)
            .await
            .expect("stamp");

        let all = store
            .search(&HistoryFilter {
                limit: 100,
                ..HistoryFilter::default()
            })
            .await
            .expect("read");
        let rolled: Vec<_> = all.iter().filter(|r| r.rolled_up).collect();
        assert_eq!(rolled.len(), 1);
        assert_eq!(rolled[0].node, Some(paged));
        assert_eq!(rolled[0].root_cause, Some(border));
        assert!(!rolled[0].resolved, "a roll-up leaves the alert open");

        // The border's fire opens the window, and its resolve closes it.
        let opened = all
            .iter()
            .find(|r| r.node == Some(border) && !r.resolved)
            .expect("the border's fire");
        let w = store
            .outage_window(opened.id)
            .await
            .expect("read")
            .expect("a node's row");
        assert_eq!(w.node, border);
        // Only a row that opened an outage names one: a resolve, a roll-up and a member's fire
        // do not.
        for not_an_opening in [
            all.iter().find(|r| r.node == Some(border) && r.resolved),
            all.iter().find(|r| r.rolled_up),
            all.iter().find(|r| r.node == Some(inner)),
        ] {
            let id = not_an_opening.expect("the row is there").id;
            assert!(store.outage_window(id).await.expect("read").is_none());
        }
        let members = store
            .search(&HistoryFilter {
                root_cause: Some(w.node),
                since: Some(w.from),
                until: w.until,
                limit: 100,
                ..HistoryFilter::default()
            })
            .await
            .expect("read");
        let mut nodes: Vec<Uuid> = members.iter().filter_map(|r| r.node).collect();
        nodes.sort();
        let mut want = vec![inner, paged];
        want.sort();
        assert_eq!(nodes, want, "the members, and not the next outage's");

        // The phase filter tells a roll-up from a fire (ADR-270 Inc.4), which `resolved` cannot.
        let phase = |phase: Vec<HistoryPhase>| HistoryFilter {
            phase,
            limit: 100,
            ..HistoryFilter::default()
        };
        let fired = store
            .search(&phase(vec![HistoryPhase::Fired]))
            .await
            .expect("read");
        assert_eq!(fired.len(), 4);
        assert!(fired.iter().all(|r| !r.resolved && !r.rolled_up));
        let rolled = store
            .search(&phase(vec![HistoryPhase::RolledUp]))
            .await
            .expect("read");
        assert_eq!(rolled.len(), 1);
        let either = store
            .search(&phase(vec![HistoryPhase::Cleared, HistoryPhase::RolledUp]))
            .await
            .expect("read");
        assert_eq!(either.len(), 2);

        // The latest transitions are fires and clears: the roll-up is left out, not shown as a
        // second fire of ap-02 at its first fire's time.
        let recent = store.recent(100, None, None).await.expect("read");
        assert_eq!(recent.len(), 5);
        assert!(recent.iter().all(|r| !r.rolled_up));

        // A roll-up is not a fire: three fires about ap-02, sw-01, ap-01, plus ap-03 later.
        let counted: i64 = store
            .fires_by_severity(0)
            .await
            .expect("count")
            .into_iter()
            .map(|(_, n)| n)
            .sum();
        assert_eq!(counted, 4);
    }

    /// **The What search finds an alert by the name the screen shows** (ADR-196 decision 7).
    ///
    /// `__liveness__` reads "Node not responding" and contains none of those words, so before this
    /// a search for `Node` answered nothing on a page full of them. The metric name still matches,
    /// and a term no name or metric contains still matches nothing.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_metric_search_matches_the_alert_name_in_either_language(pool: sqlx::PgPool) {
        let node = yagra_base::pgtest::node(&pool, "n1", 1, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let liveness = Alert {
            metric: yagra_alert::rules::LIVENESS.to_owned(),
            ..fire(node, Severity::Critical, 1)
        };
        store
            .record_batch(&[
                (liveness, false),
                (fire(node, Severity::Critical, 2), false),
            ])
            .await
            .expect("record");
        let metrics = |term: &'static str| {
            let store = &store;
            async move {
                let mut found: Vec<Option<String>> = store
                    .search(&HistoryFilter {
                        metric: Some(term),
                        limit: 100,
                        ..HistoryFilter::default()
                    })
                    .await
                    .expect("search")
                    .into_iter()
                    .map(|r| r.metric)
                    .collect();
                found.sort();
                found
            }
        };
        let liveness = vec![Some(yagra_alert::rules::LIVENESS.to_owned())];
        assert_eq!(metrics("node").await, liveness, "the English name");
        assert_eq!(metrics("ノード").await, liveness, "the Japanese name");
        assert_eq!(metrics("liveness").await, liveness, "the metric name still");
        assert_eq!(metrics("icmp").await, vec![Some("icmp_rtt_ms".to_owned())]);
        assert!(metrics("no such words").await.is_empty());
    }

    /// Every order, both ways: following the cursor two rows at a time gives the same rows in the
    /// same order as one long page. The fixture has ties and rows with no value on purpose, since
    /// a page boundary inside either is where a keyset cursor loses rows.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn every_order_pages_through_every_row_once(pool: sqlx::PgPool) {
        use crate::runtime::keyset_sort::{CursorGone, SortDir};
        let site = yagra_base::pgtest::group(&pool, "site-a").await;
        let b = yagra_base::pgtest::node(&pool, "B-sw", 1, Some(site)).await;
        let a = yagra_base::pgtest::node(&pool, "a-sw", 2, None).await;
        let gone = Uuid::from_u128(77);
        let store = AlertHistoryStore::new(pool.clone());
        let mut batch = Vec::new();
        for (i, node) in [b, a, gone, b, a, gone, b].into_iter().enumerate() {
            let severity = [Severity::Critical, Severity::Info, Severity::Warning][i % 3];
            let metric = if i % 2 == 0 { "cpu_util" } else { "zz_custom" };
            batch.push((
                Alert {
                    metric: metric.to_owned(),
                    ..fire(node, severity, i as i64)
                },
                i % 4 == 0,
            ));
        }
        // One batch is one transaction, so all seven share one `recorded_at`.
        store.record_batch(&batch).await.expect("record");

        let ask = |order, before: Option<(DateTime<Utc>, Uuid)>, limit| HistoryFilter {
            order,
            site_of_folder: vec![(site, "site-a".to_owned())],
            before: before.map(|(at, _)| at),
            before_id: before.map(|(_, id)| id),
            limit,
            ..HistoryFilter::default()
        };
        let mut orders = vec![PageOrder::Newest, PageOrder::Oldest];
        for &key in HistorySort::ALL {
            orders.extend([
                PageOrder::By(key, SortDir::Asc),
                PageOrder::By(key, SortDir::Desc),
            ]);
        }
        for order in orders {
            let whole = store.search(&ask(order, None, 100)).await.expect("whole");
            assert_eq!(whole.len(), 7, "{order:?}");
            let mut walked = Vec::new();
            let mut cursor = None;
            loop {
                let page = store.search(&ask(order, cursor, 2)).await.expect("page");
                let Some(last) = page.last() else { break };
                let at = DateTime::parse_from_rfc3339(&last.recorded_at).expect("rfc3339");
                cursor = Some((at.with_timezone(&Utc), last.id));
                walked.extend(page.into_iter().map(|r| r.id));
                assert!(walked.len() <= 7, "{order:?} repeats rows");
            }
            let ids: Vec<Uuid> = whole.iter().map(|r| r.id).collect();
            assert_eq!(walked, ids, "{order:?}");
        }

        let nodes = |rows: Vec<AlertHistoryRow>| -> Vec<Uuid> {
            rows.iter().map(|r| r.subject_id).collect()
        };
        let by = |key, dir| PageOrder::By(key, dir);
        let asc = store
            .search(&ask(by(HistorySort::Node, SortDir::Asc), None, 100))
            .await
            .expect("by node");
        assert_eq!(
            nodes(asc),
            [a, a, b, b, b, gone, gone],
            "no case, no name last"
        );
        let desc = store
            .search(&ask(by(HistorySort::Node, SortDir::Desc), None, 100))
            .await
            .expect("by node");
        assert_eq!(
            nodes(desc),
            [b, b, b, a, a, gone, gone],
            "no name still last"
        );
        let sites = store
            .search(&ask(by(HistorySort::Site, SortDir::Desc), None, 100))
            .await
            .expect("by site");
        assert_eq!(nodes(sites)[..3], [b, b, b]);
        let severe = store
            .search(&ask(by(HistorySort::Severity, SortDir::Desc), None, 100))
            .await
            .expect("by severity");
        assert_eq!(severe[0].severity, Severity::Critical);
        assert_eq!(severe[6].severity, Severity::Info);

        // A row the retention sweep took is said to be gone, not read as the end of the list.
        let err = store
            .search(&ask(
                by(HistorySort::Node, SortDir::Asc),
                Some((Utc::now(), Uuid::from_u128(1))),
                2,
            ))
            .await
            .expect_err("a cursor that names no row");
        assert!(err.is::<CursorGone>(), "{err:#}");
    }

    /// A subject that is not a node sorts under the name it is drawn with, not after every other row.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_node_order_names_every_kind_of_subject(pool: sqlx::PgPool) {
        use crate::runtime::keyset_sort::SortDir;
        use yagra_alert::Subject;
        let node = yagra_base::pgtest::node(&pool, "zz-sw", 1, None).await;
        let org = Uuid::from_u128(0xACE);
        let credential = yagra_base::pgtest::credential(&pool, "meraki-key", "meraki_api").await;
        sqlx::query(
            "INSERT INTO meraki_orgs (id, org_id, name, credential_id) \
             VALUES ($1, '1', 'An organization', $2)",
        )
        .bind(org)
        .bind(credential)
        .execute(&pool)
        .await
        .expect("organization");
        let store = AlertHistoryStore::new(pool.clone());
        let subjects = [
            Subject::MerakiOrg(org),
            Subject::ConfigRemote,
            Subject::Pool("Mid-pool".to_owned()),
        ];
        let mut batch = vec![(fire(node, Severity::Warning, 0), false)];
        for subject in &subjects {
            batch.push((
                Alert {
                    subject: subject.clone(),
                    ..fire(node, Severity::Warning, 0)
                },
                false,
            ));
        }
        store.record_batch(&batch).await.expect("record");
        let rows = store
            .search(&HistoryFilter {
                order: PageOrder::By(HistorySort::Node, SortDir::Asc),
                limit: 10,
                ..HistoryFilter::default()
            })
            .await
            .expect("by node");
        let ids: Vec<Uuid> = rows.iter().map(|r| r.subject_id).collect();
        assert_eq!(
            ids,
            [
                org,                      // "An organization"
                subjects[1].storage_id(), // "Config backup Git destination"
                subjects[2].storage_id(), // "Mid-pool"
                node,
            ]
        );
    }

    /// `_` and `%` in a search stand for themselves: most metric names carry a `_`.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_search_term_is_not_a_pattern(pool: sqlx::PgPool) {
        let under = yagra_base::pgtest::node(&pool, "sw_01", 1, None).await;
        let dash = yagra_base::pgtest::node(&pool, "sw-01", 2, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let batch = [(under, "cpu_util"), (dash, "cpu-util")].map(|(node, metric)| {
            let alert = Alert {
                metric: metric.to_owned(),
                ..fire(node, Severity::Warning, 0)
            };
            (alert, false)
        });
        store.record_batch(&batch).await.expect("record");
        for filter in [
            HistoryFilter {
                node_q: Some("sw_01"),
                ..HistoryFilter::default()
            },
            HistoryFilter {
                metric: Some("cpu_util"),
                ..HistoryFilter::default()
            },
        ] {
            let rows = store
                .search(&HistoryFilter {
                    limit: 10,
                    ..filter
                })
                .await
                .expect("search");
            let ids: Vec<Uuid> = rows.iter().map(|r| r.subject_id).collect();
            assert_eq!(ids, [under]);
        }
    }

    /// **A fire is `resolved = false`, at or after the window's start.**
    ///
    /// Three ways to be counted wrongly, one fixture: a resolution inside the window, a fire
    /// before it, and a fire on the boundary itself (`>=`, so it counts).
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn only_fires_inside_the_window_are_counted(pool: sqlx::PgPool) {
        let node = yagra_base::pgtest::node(&pool, "n1", 1, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let since = 10_000i64;
        store
            .record_batch(&[
                (fire(node, Severity::Critical, since), false), // on the boundary
                (fire(node, Severity::Critical, since + 5), false),
                (fire(node, Severity::Warning, since + 5), false),
                (fire(node, Severity::Critical, since + 5), true), // a resolution, not a fire
                (fire(node, Severity::Critical, since - 1), false), // one millisecond too early
            ])
            .await
            .expect("record");

        let mut counts = store.fires_by_severity(since).await.expect("count");
        counts.sort();
        assert_eq!(
            counts,
            vec![("critical".to_owned(), 2), ("warning".to_owned(), 1)],
            "a resolution or an out-of-window row was counted as a fire"
        );

        // The acceptance side, so a query that had stopped matching anything cannot pass: widen
        // the window and the row that was excluded appears.
        let all = store.fires_by_severity(0).await.expect("count");
        assert_eq!(all.iter().map(|(_, n)| n).sum::<i64>(), 4);
    }

    /// **The two numbers on one page cannot disagree.**
    ///
    /// "Fires in window" and "Top alerting nodes" are two sections of the same report, two
    /// paragraphs apart, and they used to be produced by different mechanisms over different
    /// row sets. Since ADR-112 Increment 2 they share [`AlertHistoryStore::FIRES_SINCE`] and are
    /// given the same lower bound; this runs both against one fixture and adds them up.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn both_halves_of_the_alert_story_agree_on_one_fixture(pool: sqlx::PgPool) {
        let a = yagra_base::pgtest::node(&pool, "a", 1, None).await;
        let b = yagra_base::pgtest::node(&pool, "b", 2, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let since = 10_000i64;
        let mut records: Vec<(Alert, bool)> = Vec::new();
        for _ in 0..7 {
            records.push((fire(a, Severity::Critical, since + 1), false));
        }
        for _ in 0..3 {
            records.push((fire(b, Severity::Warning, since + 1), false));
        }
        // Noise neither is allowed to count.
        records.push((fire(a, Severity::Critical, since + 1), true));
        records.push((fire(b, Severity::Critical, since - 1), false));
        store.record_batch(&records).await.expect("record");

        let by_severity: i64 = store
            .fires_by_severity(since)
            .await
            .expect("severity")
            .iter()
            .map(|(_, n)| n)
            .sum();
        let by_node: i64 = store
            .top_nodes_by_fires(since, 100)
            .await
            .expect("nodes")
            .iter()
            .map(|(_, n)| n)
            .sum();

        assert_eq!(by_severity, 10);
        assert_eq!(by_node, by_severity, "the report's two totals disagree");
    }

    /// One transition of `check`, about `node`, at `at_unix_ms`.
    fn transition(check: CheckId, node: Uuid, at_unix_ms: i64) -> Alert {
        Alert {
            check,
            ..fire(node, Severity::Critical, at_unix_ms)
        }
    }

    /// Every row the restore would return, both halves, by id.
    async fn restorable(store: &AlertHistoryStore) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = store
            .open_alerts(10_000)
            .await
            .expect("open")
            .into_iter()
            .chain(
                store
                    .open_alerts_of_deleted_nodes(10_000)
                    .await
                    .expect("orphans"),
            )
            .map(|r| r.id)
            .collect();
        ids.sort();
        ids
    }

    /// 🚨 **The retention prune never deletes a row the restore would return** (ADR-158 A7).
    ///
    /// The prune used to delete by age alone. An alert open longer than the retention setting (1 day
    /// at the least) lost its fire row, so the next restart restored nothing: the alert fired a
    /// second time, and an alert that had recovered while core was down left its PagerDuty/JSM
    /// incident open for good — the two failures ADR-097 had fixed.
    ///
    /// One fixture per way a row can stand, and three measurements: the restore returns exactly the
    /// same rows before and after, the prune reports exactly the rows it should have removed, and
    /// the table holds exactly what is left — so neither "delete nothing" nor "delete everything
    /// old" can pass.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_prune_never_deletes_a_row_the_restore_would_return(pool: sqlx::PgPool) {
        let node = yagra_base::pgtest::node(&pool, "n1", 1, None).await;
        // Not in `nodes`: an alert about a node deleted while core was stopped (ADR-097 Inc.5).
        let gone = Uuid::new_v4();
        let store = AlertHistoryStore::new(pool.clone());
        let check = || CheckId::from(Uuid::new_v4());
        let (a, b, c, d, e, f, g) = (
            check(),
            check(),
            check(),
            check(),
            check(),
            check(),
            check(),
        );

        // Everything here is aged past the retention window below.
        store
            .record_batch(&[
                // A — a fire still open: the row the restore needs.
                (transition(a, node, 100), false),
                // B — three unresolved rows: only the latest is what the restore reads.
                (transition(b, node, 100), false),
                (transition(b, node, 200), false),
                (transition(b, node, 300), false),
                // C — fired and resolved: nothing open, all of it old.
                (transition(c, node, 100), false),
                (transition(c, node, 200), true),
                // D — an old fire whose resolve is recent (recorded below).
                (transition(d, node, 100), false),
                // E — a fire and a clear in the same millisecond: the clear wins the tie.
                (transition(e, node, 100), false),
                (transition(e, node, 100), true),
                // F — still open, about a node that no longer exists.
                (transition(f, gone, 100), false),
            ])
            .await
            .expect("record the old rows");
        sqlx::query("UPDATE alert_history SET recorded_at = now() - interval '30 days'")
            .execute(&pool)
            .await
            .expect("age them");
        store
            .record_batch(&[
                (transition(d, node, 200), true),
                // G — recent, untouched whatever it is.
                (transition(g, node, 50), false),
            ])
            .await
            .expect("record the recent rows");

        let before = restorable(&store).await;
        assert_eq!(
            before.len(),
            4,
            "A, B's latest, F and G are open — the fixture must give the restore something to lose"
        );
        assert_eq!(yagra_base::pgtest::rows(&pool, "alert_history").await, 12);

        let removed = store.prune_old(7 * 86_400).await.expect("prune");

        assert_eq!(
            restorable(&store).await,
            before,
            "the prune removed a row the restore reads"
        );
        // B's two older rows, C's two, D's fire, E's two.
        assert_eq!(removed, 7, "the prune removed the wrong number of rows");
        assert_eq!(yagra_base::pgtest::rows(&pool, "alert_history").await, 5);
    }

    /// 🎯 **More than a thousand fires in the window are all counted.**
    ///
    /// The defect ADR-112 Increment 2 fixed: the count used to come from a fold over the most
    /// recent 1,000 history rows, so a busy window silently reported fewer fires than it held —
    /// and fires and resolutions shared that budget, so the effective ceiling depended on the mix.
    ///
    /// 🚨 **The deployment could not answer this.** A lab deployment's seven-day window held 816 rows
    /// (503 fires, 313 resolutions), so the old code and the new one both said 503 and the fix was
    /// only ever confirmed as "not broken". 1,200 fires plus 400 resolutions is 1,600 rows — over
    /// the old cap in total, and over it in fires alone.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_window_holding_more_than_a_thousand_fires_reports_all_of_them(pool: sqlx::PgPool) {
        let node = yagra_base::pgtest::node(&pool, "busy", 1, None).await;
        let store = AlertHistoryStore::new(pool.clone());
        let since = 10_000i64;
        let mut records: Vec<(Alert, bool)> = Vec::with_capacity(1_600);
        for i in 0..1_200i64 {
            records.push((fire(node, Severity::Critical, since + i), false));
        }
        for i in 0..400i64 {
            records.push((fire(node, Severity::Critical, since + i), true));
        }
        store.record_batch(&records).await.expect("record");

        let total: i64 = store
            .fires_by_severity(since)
            .await
            .expect("count")
            .iter()
            .map(|(_, n)| n)
            .sum();
        assert_eq!(total, 1_200, "the count is capped again");
        assert_eq!(
            store
                .top_nodes_by_fires(since, 100)
                .await
                .expect("nodes")
                .first()
                .map(|(_, n)| *n),
            Some(1_200),
            "the ranking and the count no longer agree past the old cap"
        );
    }
}
