// SPDX-License-Identifier: AGPL-3.0-only
//! PostgreSQL metadata: the node inventory, the deployment's own settings, and the bootstrap.
//!
//! Metadata — nodes, profiles, thresholds, alert history — lives in PostgreSQL (store separation,
//! CLAUDE.md Architecture). Queries are runtime `sqlx::query` (not the compile-time macro) so **the
//! build** needs no live database — that is still true and is a separate claim from the next one.
//!
//! ⚠️ **This module used to say it was "exercised in deployment, not unit tests".** Since ADR-114
//! it is not: `#[sqlx::test]` gives each test its own throwaway database, so the SQL here can be
//! run rather than only read. Those tests carry `#[ignore]` and run under `--include-ignored`, so
//! a machine with no PostgreSQL still gets a green `cargo test` — see [`crate::pgtest`]. The
//! source-reading checks in [`guards`] stay: they answer questions about the *text* (which table a
//! statement names, which constant it clamps to) that executing the statement cannot.
//!
//! ## Where a method goes: the table its SQL names
//!
//! One rule, and it is mechanical so that the next person does not have to guess. `nodes` reads and
//! writes are in [`nodes`], `interfaces` in [`interfaces`], `profiles` in [`profiles`],
//! `app_settings` in [`settings`], `node_state_snapshots` in [`snapshots`], `_sqlx_migrations` in
//! [`migrate`]. [`guards`] holds it as a test rather than as this paragraph: a statement naming a
//! table its file has not declared fails the build, and so does a file nobody declared.
//!
//! 🚨 **The rule decides against the name when the two disagree, and two methods needed it.**
//! `suppression_opt_outs` and `set_suppression_opt_out` read a **per-node column** and had spent
//! their whole life filed among the deployment settings, purely because the previous method
//! happened to be one. A name is a claim; the SQL is the fact.
//!
//! Two files are not about one table and say so:
//!
//! * [`seed`] writes eight, because bootstrapping is by definition writing the whole catalogue.
//!   It declares all eight in [`guards`] with that as its reason.
//! * [`listing`] reads `nodes`, and is separate from [`nodes`] anyway — it holds [`NodeListing`],
//!   the trait the API sees, and both of its implementations, so the *mirror* between the SQL
//!   predicate and its in-memory twin sits in one file with the tests that pin them together.
//!
//! [`defaults`] holds no SQL at all: it is the `const` table of seeded alert rules that [`seed`]
//! inserts, split from the writer on the line between a `const` and the `async fn` that writes it.
//!
//! ## What lives here rather than in one of those files
//!
//! [`NodeRepo`] itself, its connection, and the SQL vocabulary every file shares
//! ([`NodeRepo::NODE_COLUMNS`], [`NodeRepo::SCOPE_PREDICATE`], [`NodeRepo::scope_bind`],
//! [`node_from_row`], [`GroupFilter`]). They are here and not in a sibling because **a child module
//! can see its parent's private items**, so nothing shared from this file needs widening — which is
//! why the whole split cost two `pub(super)` rather than the twenty it was budgeted at.
//!
//! Every public name is re-exported below, so the thirty files that say `crate::repo::X` did not
//! change when this became a directory (ADR-094).

use std::net::IpAddr;
use std::time::Duration;

use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::Row;
use uuid::Uuid;
use yagra_common::retry::{until_ready, Budget, GaveUp};
use yagra_common::{CredentialId, GroupId, Node, NodeId, ProfileId};

mod address_owners;
pub mod adjacency_settings;
mod defaults;
mod interfaces;
mod listing;
mod map_placement;
mod migrate;
mod nodes;
mod pool_takeover;
mod pools;
mod prefix_gap_acks;
mod profiles;
pub mod retention_settings;
mod row_names;
mod seed;
mod settings;
mod snapshots;
mod subnet_overlaps;

#[cfg(test)]
mod guards;

// Everything a caller outside this module could name before the split, still named the same way.
//
// ⚠️ `InterfaceIdent` is flagged unused and is re-exported anyway: it is the return type of a `pub`
// method here, and no caller happens to write the name. Dropping it would make that signature
// unnameable from outside `repo` — a narrowing of the surface disguised as a warning fix.
pub use address_owners::{CarriedAddressesMark, ManagedAddress};
#[allow(unused_imports)]
pub use interfaces::{
    InterfaceBatchRow, InterfaceIdent, InterfaceMeta, InterfaceUpsert, INTERFACE_STALE_SECS,
    INTERFACE_TOUCH_SECS,
};
pub use listing::{
    NodeListing, SearchWord, StaticNodeList, TagNarrowing, NODE_SCAN_MAX, NODE_SEARCH_MAX,
};
pub use migrate::embedded_migrations;
// The static itself is read by `embedded_migrations` above; only *this name* is test-only, and it
// exists because `#[sqlx::test(migrator = "crate::repo::MIGRATIONS")]` needs a path it can spell
// from outside `migrate`. Unconditional, it is dead code in the shipped binary.
#[cfg(any(test, feature = "test-util"))]
pub use migrate::MIGRATIONS;
pub use nodes::{
    DuplicateInput, IdentityFill, InventoryRow, NameFollowed, NameFromDevice, NodeBindingUpdate,
    NodeWithNotes, ProfilePromoted, ReclassifyInput, ReclassifyWrite, RediscoverWrite,
    SHARED_VALUE_MAX,
};
// Re-exported for `InterfaceIdent`'s reason above, not by oversight: both are the return type of a
// `pub` method here and no caller writes either name (the API destructures them inline). Dropping
// them would make `list_pools` and `pool_references` unnameable from outside `repo`.
pub use map_placement::StoredPlacement;
#[allow(unused_imports)]
pub use pool_takeover::{PoolTakeoverCounts, PoolTakeoverSummary};
pub use pools::{PoolCarry, PoolRow};
pub use prefix_gap_acks::StoredGapAck;
pub use profiles::ProfileSummary;
pub use row_names::RowNameRow;
pub use settings::DEFAULT_POLL_INTERVAL_SECS;
pub use settings::{
    discovery_max_targets_in_bounds, DEFAULT_DISCOVERY_MAX_TARGETS, MAX_DISCOVERY_MAX_TARGETS,
    MIN_DISCOVERY_MAX_TARGETS,
};
pub use subnet_overlaps::{OverlapRuleInput, OverlapRuleRefusal, StoredOverlapRule};

/// Map a `nodes` row (selected via [`NodeRepo::NODE_COLUMNS`]) to a [`Node`].
fn node_from_row(row: &sqlx::postgres::PgRow) -> anyhow::Result<Node> {
    let id: Uuid = row.try_get("id")?;
    let name: String = row.try_get("name")?;
    let parent: Option<Uuid> = row.try_get("parent_id")?;
    let address: String = row.try_get("address")?;
    let profile: Option<Uuid> = row.try_get("profile_id")?;
    let pool: Option<String> = row.try_get("pool")?;
    let credential: Option<Uuid> = row.try_get("credential_id")?;
    let vendor: Option<String> = row.try_get("vendor")?;
    let model: Option<String> = row.try_get("model")?;
    let group: Option<Uuid> = row.try_get("group_id")?;
    // `text[]` since 0109 — sqlx decodes it straight into `Vec<String>`, so there is no `Json<>`
    // wrapper here any more (ADR-135 inc. 2).
    let tags: Vec<String> = row.try_get("tags")?;
    let tags_excluded: Vec<String> = row.try_get("tags_excluded")?;
    let address: IpAddr = address
        .parse()
        .map_err(|e| anyhow::anyhow!("node {id} has unparseable address {address:?}: {e}"))?;
    Ok(Node {
        id: NodeId::from(id),
        name,
        parent: parent.map(NodeId::from),
        address,
        profile: profile.map(ProfileId::from),
        pool,
        credential: credential.map(CredentialId::from),
        vendor,
        model,
        group: group.map(GroupId::from),
        tags,
        tags_excluded,
    })
}

/// Map a `nodes` row selected as `NODE_COLUMNS, sort_order` to an [`nodes::OrderedNode`].
///
/// Lives beside [`node_from_row`] rather than in `nodes.rs` because it *is* `node_from_row` plus
/// one column, and two readers of the same projection in two files is how a column comes to be
/// named in one and not the other — the failure `both_statements_project_the_columns_the_reader_names`
/// exists for in `alerts/history.rs`.
fn ordered_node_from_row(row: &sqlx::postgres::PgRow) -> anyhow::Result<nodes::OrderedNode> {
    Ok(nodes::OrderedNode {
        node: node_from_row(row)?,
        sort_order: row.try_get("sort_order")?,
    })
}

/// The nodes/profiles metadata store.
pub struct NodeRepo {
    pool: PgPool,
}

/// What a notification says about a node beyond its id (ADR-039).
///
/// An `Alert` carries ids only, which is correct for the engine and useless in an email — the
/// subject line read `node 6f1c9d2a-… is critical` until this existed. `group` and `profile` are
/// optional because a node need have neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeFacts {
    /// Display name.
    pub name: String,
    /// Monitored address, without any netmask.
    pub address: String,
    /// Inventory folder name.
    pub group: Option<String>,
    /// Monitoring profile name.
    pub profile: Option<String>,
    /// The node's labels (ADR-135), as stored on the node itself.
    ///
    /// ⚠️ **`group` above is the inventory FOLDER's name; this is something else.** A label is a
    /// word an operator hung on something, and a node carries any number of them.
    ///
    /// 🚨 **This field used to argue that a label is "the routing dimension a folder cannot be,
    /// since a node sits in exactly one folder". ADR-135 inc. 2 inverted that.** A folder carries
    /// labels now, and every folder and node beneath it inherits them — so the two are no longer
    /// opposed, and the reason to reach for a label over a folder is that a node can carry several
    /// from different places at once, not that folders are unreachable. What arrives in a
    /// notification is the **effective** set, resolved by `TagResolver` before it gets here; this
    /// field is the raw half and the resolution happens in `CachedNodeFacts`.
    ///
    /// 🚨 **This field means two things at two moments, and the boundary is one type.** As
    /// [`NodeRepo::node_facts`] returns it, it is the node's OWN labels. The only production
    /// `alerts::notify_facts::AlertFactsSource` replaces it with the effective set before any
    /// caller sees it, so everything downstream — the template context, PagerDuty, JSM — reads the
    /// resolved one. Do not add a second reader of the repository method that skips that step.
    pub tags: Vec<String>,
    /// Labels the node refuses to inherit. Carried only so the label resolution above can run;
    /// nothing downstream of `CachedNodeFacts` reads it.
    pub tags_excluded: Vec<String>,
    /// The node's folder id — the entry point into the chain whose labels it inherits. `group`
    /// above is that folder's *name*, which is what a template renders; this is what a resolver
    /// needs.
    pub group_id: Option<Uuid>,
}

/// The three columns a node's effective labels are folded from, for [`NodeRepo::label_rows`].
/// Raw, like [`NodeFacts::tags`] as the repository returns it: the folder chain's part is
/// resolved by the caller.
#[derive(Debug, Clone)]
pub struct NodeLabelRow {
    pub group_id: Option<Uuid>,
    pub tags: Vec<String>,
    pub tags_excluded: Vec<String>,
}

/// One pre-validated node to bulk-import (borrows from the request to avoid copies).
///
/// The caller does **not** need to check whether the address is already monitored:
/// [`NodeRepo::import_nodes`] skips it and says so (ADR-139).
pub struct NewNode<'a> {
    pub name: &'a str,
    pub address: IpAddr,
    pub profile: Option<Uuid>,
    pub credential: Option<Uuid>,
    pub vendor: Option<&'a str>,
    pub model: Option<&'a str>,
    /// The device's `sysDescr`, already sanitized, when the scan read one worth storing before the
    /// first poll does (ADR-224 Inc.3). `None` leaves the column to that poll.
    pub sys_descr: Option<String>,
    /// Inventory folder to file the node under, or `None` for the tree root (ADR-100 decision 10).
    ///
    /// ⚠️ **The caller must have checked the folder exists.** This is a foreign key, so a stale id
    /// aborts the whole import transaction — which is why `api/discovery.rs` answers 400 rather
    /// than letting the insert answer 500.
    pub group: Option<Uuid>,
}

/// What [`NodeRepo::import_nodes`] did with a batch (ADR-139).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportOutcome {
    /// Rows inserted.
    pub created: u32,
    /// The ids of the nodes inserted, in the batch's order.
    pub created_ids: Vec<Uuid>,
    /// Positions in the batch of the rows not inserted, ascending: a device node already stands at
    /// that address, or an earlier row of the same batch has just put one there.
    ///
    /// Positions rather than addresses because a caller reporting on the batch needs to know
    /// *which row* went — with one address listed twice, the address alone cannot say whether the
    /// first row was created or both were refused.
    pub skipped: Vec<usize>,
}

/// One device node standing at an address a caller asked about ([`NodeRepo::device_nodes_at`]).
///
/// `visible` is the caller's scope applied to the node's folder. A node the caller cannot see is
/// still returned — importing its address is refused either way, so that the address is taken is
/// disclosed regardless — and it is the API layer that withholds the name and id (ADR-139 decision 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressMatch {
    pub address: IpAddr,
    pub id: Uuid,
    pub name: String,
    pub visible: bool,
}

/// One way a node claims an address ([`NodeRepo::address_claims`], ADR-180).
///
/// A node whose interface carries the address and whose inventory address is that address as well
/// comes back twice, once each way: the Neighbors tab reads a claimant's link state from the port,
/// so collapsing them here would throw away the one fact it asks for. (A node's stored address list
/// keeps one record per address — `L3Snapshot::canonicalize` — so one node never names two ports
/// for one address.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressClaim {
    pub address: IpAddr,
    pub id: Uuid,
    pub name: String,
    pub visible: bool,
    /// The interface carrying the address, or `None` when the claim is the node's inventory
    /// address, which names no port.
    pub ifindex: Option<u32>,
}

/// A device node the caller may see, with what a Discovery candidate is compared against to say it
/// may be the same device at another address (ADR-139 Inc.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub id: Uuid,
    pub name: String,
    /// The monitored address.
    pub address: IpAddr,
    /// What the device last said it is; `None` ⇒ never read (see `migrations/0113`).
    pub sys_object_id: Option<String>,
    /// The serial numbers the device is known by — its own (a stack's members joined with `, `)
    /// and a Meraki device's, joined the same way — or `None` when it has reported none
    /// ([`NodeRepo::DEVICE_SERIAL_SQL`], ADR-139 Inc.5).
    pub serial_number: Option<String>,
}

/// The folder groups a query is restricted to, or `None` for no restriction at all (ADR-014).
///
/// This is deliberately a **group** filter and not a node-id list: expanding a scope to node ids
/// would mean a full-fleet scan on every request, which is exactly what S2/S6/S7 removed. The
/// caller builds it with `api::scope::NodeScope::group_filter`.
///
/// `Some(&[])` is meaningful and must survive: it means "no groups", i.e. match nothing. A scope
/// naming only deleted groups produces it, and collapsing it into `None` would turn a broken scope
/// into unrestricted access. Every query below binds it directly rather than branching on it, so
/// there is no code path that can drop the predicate — see [`NodeRepo::SCOPE_PREDICATE`].
pub type GroupFilter<'a> = Option<&'a [Uuid]>;

/// The group-scope predicate on a column holding a folder id, bound at `$param`: true for every
/// row when the bound array is `NULL` (unrestricted), otherwise only for rows in one of the groups.
/// `Some(&[])` binds an empty array and matches nothing — see [`GroupFilter`].
///
/// One spelling for every file that restricts a direct column (ADR-184). The copies had not
/// drifted, but a copy that dropped the `IS NULL` half would return nothing to every unrestricted
/// caller, and one that dropped the `ANY` half would return everything to every scoped one — and
/// `repo/guards.rs`-style text checks are the only thing that would see either.
///
/// ⚠️ Parenthesize the condition it is `AND`ed with — see [`NodeRepo::SCOPE_PREDICATE`].
pub fn scope_predicate(param: u8, column: &str) -> String {
    format!("(${param}::uuid[] IS NULL OR {column} = ANY(${param}))")
}

/// The shared pool's options: its size, how long a caller waits for a connection, and what every
/// new connection is told first.
///
/// `jit = off` (ADR-292 decision 1): Yagra's statements are short reads, and PostgreSQL decides to
/// compile one from its *estimated* cost. The config-backup list spent about 0.8 s being compiled
/// and 0.1 s running, on every read. ⚠️ Said with a `SET` after connecting rather than a startup
/// `options` parameter, which a connection pooler in front of the server may refuse.
fn pool_options(max_conns: u32) -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(max_conns)
        .acquire_timeout(Duration::from_secs(5))
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET jit = off").execute(conn).await?;
                Ok(())
            })
        })
}

impl NodeRepo {
    /// Connect (with retry, so Postgres may start after core) and return the repo.
    ///
    /// ⚠️ **The retry covers "not up yet", not "not addressable".** A `sqlx::Error::Configuration`
    /// — a URL that does not parse — is fatal on the first attempt, because waiting cannot repair
    /// a string. See the arm below for what that cost when it was not distinguished.
    pub async fn connect(url: &str) -> anyhow::Result<Self> {
        const MAX_ATTEMPTS: u32 = 30;
        // One pool is shared by every core store (scheduler sweep, result ingest, API, coordinator
        // mirror), so 5 connections is the whole process's DB concurrency ceiling — far too low for
        // the tens-of-thousands-of-nodes target (the scheduler alone builds specs with concurrency
        // 16). Default higher and let deployments tune it via env. Postgres' own `max_connections`
        // (default 100) remains the outer bound; keep the default comfortably under it.
        let max_conns = yagra_common::env::positive("YAGRA_PG_MAX_CONNECTIONS", 20u32);
        let connected = until_ready(
            Budget {
                retries: MAX_ATTEMPTS,
                delay: Duration::from_secs(2),
            },
            // 🚨 A malformed URL is NOT a readiness problem, and retrying one is worse than
            // useless: it spends the whole 60-second budget and then reports "PostgreSQL not
            // ready" — which sends the operator to look at a server that was healthy the whole
            // time. Measured on a GCE deployment (2026-09-08): `POSTGRES_PASSWORD` held a `/`,
            // so the URL's authority ended at it, `yagra:<prefix>` was read as host:port, and
            // sqlx said "invalid port number" 30 times, 2 s apart, while `postgres` reported
            // healthy throughout. The composition interpolates the password into a URL without
            // percent-encoding it — a string template cannot — so a password alone reaches this.
            |e| matches!(e, sqlx::Error::Configuration(_)),
            |e, attempt| {
                tracing::warn!(error = %e, attempt, "PostgreSQL not ready; retrying in 2s");
            },
            || pool_options(max_conns).connect(url),
            tokio::time::sleep,
        )
        .await;
        match connected {
            Ok(pool) => {
                tracing::info!(max_connections = max_conns, "connected to PostgreSQL");
                Ok(Self { pool })
            }
            Err(GaveUp::Fatal(e)) => anyhow::bail!(
                "the database URL is not a usable connection string: {e}. Waiting cannot \
                     repair a string — check YAGRA_DATABASE_URL. A password holding `/`, `@`, \
                     `:`, `?` or `#` ends the URL early unless it is percent-encoded; \
                     `openssl rand -hex 16` produces none of them"
            ),
            Err(GaveUp::Exhausted(e)) => {
                anyhow::bail!("PostgreSQL connect failed after {MAX_ATTEMPTS}: {e}")
            }
        }
    }

    /// A clone of the underlying connection pool (for sibling stores that share the DB,
    /// e.g. the credential store).
    #[must_use]
    pub fn pool(&self) -> PgPool {
        self.pool.clone()
    }

    /// Wrap a pool somebody else opened — the inverse of [`pool`](Self::pool).
    ///
    /// Every sibling store already had this constructor (`AlertHistoryStore::new`,
    /// `EventRepo::new`, `ReportsRepo::new`, `AnalysisRepo::new` are all `fn new(PgPool)`);
    /// `NodeRepo` never did, because the binary only ever reaches one through
    /// [`connect`](Self::connect), which owns the retry loop and the `YAGRA_PG_MAX_CONNECTIONS`
    /// default — neither of which a caller holding a pool wants.
    ///
    /// `#[cfg(test)]` because `#[sqlx::test]` (ADR-114) is its only caller: it hands the test a
    /// `PgPool` against a freshly migrated throwaway database. Left unconditional it is dead code
    /// in the shipped binary, which `clippy --all-targets` says out loud.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Cheap liveness probe: `SELECT 1` against the pool. `false` on any failure (DB down,
    /// pool exhausted, or the 5s acquire timeout elapsing). Used by the system-health endpoint.
    pub async fn healthy(&self) -> bool {
        sqlx::query("SELECT 1").execute(&self.pool).await.is_ok()
    }

    /// Column list shared by the full and paged node queries (`host(address)` strips any
    /// netmask so the INET parses straight to IpAddr).
    const NODE_COLUMNS: &'static str = "id, name, parent_id, host(address) AS address, \
         profile_id, pool, credential_id, vendor, model, group_id, tags, tags_excluded";

    /// The RBAC group-visibility predicate (ADR-014), **always bound as `$1`** in the queries that
    /// use it. A `NULL` array means unrestricted; an empty array matches nothing.
    ///
    /// It is written as one always-present predicate rather than a conditionally-appended clause on
    /// purpose. A conditional clause has a branch that can be forgotten — and forgetting it fails
    /// *open*, returning the whole fleet to a scoped caller with no error anywhere. Here the only
    /// way to get it wrong is to bind the wrong value, which [`Self::scope_bind`] is the single
    /// source of.
    ///
    /// The trade-off is that the planner cannot use `nodes_group_idx` through the `OR`, so a scoped
    /// list walks the primary-key index filtering as it goes. At the 50k-node target that is one
    /// index scan for a paged query — cheap, and paid only by scoped callers, since an unrestricted
    /// one binds `NULL` and the predicate collapses to true.
    ///
    /// ⚠️ When adding it to a query that already has a `WHERE`, **parenthesize the existing
    /// condition**: `WHERE {SCOPE} AND (a OR b)`. Written as `WHERE {SCOPE} AND a OR b` it parses
    /// as `({SCOPE} AND a) OR b`, and every row matching `b` escapes the scope entirely.
    const SCOPE_PREDICATE: &'static str = "($1::uuid[] IS NULL OR group_id = ANY($1))";

    /// The value to bind for [`Self::SCOPE_PREDICATE`]. `None` ⇒ SQL `NULL` ⇒ no restriction.
    fn scope_bind(groups: GroupFilter<'_>) -> Option<Vec<Uuid>> {
        groups.map(<[Uuid]>::to_vec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A URL that cannot parse must fail at once, not after the full retry budget.
    ///
    /// 🚨 This is the defect that made a GCE install unreadable (2026-09-08). A `/` in
    /// `POSTGRES_PASSWORD` ended the URL's authority early, so sqlx reported `invalid port
    /// number` — and this loop retried that 30 times over 60 seconds before blaming
    /// "PostgreSQL not ready" for a server that was healthy throughout.
    ///
    /// ⚠️ **The assertion that matters is the ELAPSED TIME.** A version that only improves the
    /// wording still burns the minute, and still points at the wrong component while it does.
    #[tokio::test]
    async fn a_malformed_database_url_fails_at_once_instead_of_retrying_for_a_minute() {
        let started = std::time::Instant::now();
        let err = match NodeRepo::connect("postgres://yagra:pa/ss@postgres:5432/yagra").await {
            Ok(_) => panic!("a URL whose authority ends early must not connect"),
            Err(e) => e,
        };
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "it retried instead of failing fast: {:?}",
            started.elapsed()
        );
        let text = err.to_string();
        assert!(
            text.contains("not a usable connection string"),
            "the message must name the URL, not the server: {text}"
        );
    }

    /// ADR-292 decision 1: every connection the shared pool opens has JIT off.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_shared_pools_connections_have_jit_off(pool: sqlx::PgPool) {
        let ours = super::pool_options(1)
            .connect_with((*pool.connect_options()).clone())
            .await
            .expect("connect");
        let jit: String = sqlx::query_scalar("SHOW jit")
            .fetch_one(&ours)
            .await
            .expect("show");
        assert_eq!(jit, "off");
        ours.close().await;
    }
}
