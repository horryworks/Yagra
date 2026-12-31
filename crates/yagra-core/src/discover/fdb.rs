// SPDX-License-Identifier: AGPL-3.0-only
//! Where hosts are plugged in: the stored MAC address tables and address-to-MAC pairs (ADR-303,
//! migration 0217).
//!
//! A row is a fact. `last_seen_at IS NULL` means the node's latest read still has it; a row that a
//! later read lacks takes the time of the read that last had it. So an unchanged table costs one
//! small write per read however many addresses it holds.
//!
//! A read that failed reaches here as no snapshot at all, and nothing is touched. A read that was
//! cut short does arrive, marked `truncated`; the rows it lacks are aged like any other - "last seen
//! at the previous read" is true of them - and the mark is what stops a search from calling an
//! address absent.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::collections::HashMap;
use std::net::IpAddr;
use uuid::Uuid;
use yagra_base::repo::scope_predicate;
use yagra_common::{ArpHosts, FdbSnapshot};

/// How long an address survives without being seen again: the endpoint list's own window.
const RETENTION_SECS: i64 = super::arp::DISCOVERED_RETENTION_SECS;

/// The most switch ports one address is looked up on. Every switch of a flat network holds every
/// address, so this is about the switches of one broadcast domain; current sightings come first.
const MAX_SIGHTINGS: i64 = 1000;
/// Pairs a node no longer has that are kept, latest first. A network where every address changes
/// between two reads would otherwise add a whole table to them four times a day.
const MAX_GONE: i64 = 20_000;

/// One switch port a MAC address was seen on.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct PortSighting {
    pub node_id: Uuid,
    pub node_name: String,
    pub ifindex: i64,
    /// 0 = not said.
    pub vlan: i32,
    pub if_name: Option<String>,
    pub if_alias: Option<String>,
    /// Whether the node's latest read still has it.
    pub current: bool,
    pub seen_at: DateTime<Utc>,
}

/// One address-to-MAC pair a router held.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ArpSighting {
    pub ip: String,
    pub mac: String,
    pub current: bool,
    pub seen_at: DateTime<Utc>,
}

/// How much there is to search, over the nodes a caller may see.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Coverage {
    pub fdb_nodes: i64,
    pub fdb_partial: i64,
    pub arp_nodes: i64,
    pub arp_partial: i64,
}

/// Which of a node's two tables a read was of. The tokens are `node_endpoint_reads.kind`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadKind {
    Fdb,
    Arp,
}

impl ReadKind {
    fn token(self) -> &'static str {
        match self {
            Self::Fdb => "fdb",
            Self::Arp => "arp",
        }
    }
}

/// Repository over `node_fdb`, `node_arp_hosts` and `node_endpoint_reads`.
#[derive(Debug, Clone)]
pub struct EndpointLocationRepo {
    pool: PgPool,
}

impl EndpointLocationRepo {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Replace what is current in one node's MAC address table.
    ///
    /// `read_at` is when the poller read it. A result kept through an outage arrives hours later, and
    /// possibly behind a newer one: that is stored as of its own time, and an older read than the one
    /// stored changes nothing.
    pub async fn record_fdb(
        &self,
        node: Uuid,
        snapshot: &FdbSnapshot,
        read_at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let macs: Vec<&str> = snapshot.entries.iter().map(|e| e.mac.as_str()).collect();
        let vlans: Vec<i32> = snapshot
            .entries
            .iter()
            .map(|e| i32::from(e.vlan.unwrap_or(0)))
            .collect();
        let ports: Vec<i64> = snapshot
            .entries
            .iter()
            .map(|e| i64::from(e.ifindex))
            .collect();
        let mut tx = self.pool.begin().await?;
        let Some(previous) = begin_read(&mut tx, node, ReadKind::Fdb, read_at).await? else {
            return Ok(());
        };
        sqlx::query(
            "UPDATE node_fdb f SET last_seen_at = $5 \
             WHERE f.node_id = $1 AND f.last_seen_at IS NULL AND NOT EXISTS ( \
                 SELECT 1 FROM UNNEST($2::text[]::macaddr[], $3::int[], $4::bigint[]) \
                     AS n(mac, vlan, ifindex) \
                 WHERE n.mac = f.mac AND n.vlan = f.vlan AND n.ifindex = f.ifindex)",
        )
        .bind(node)
        .bind(&macs)
        .bind(&vlans)
        .bind(&ports)
        .bind(previous)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO node_fdb (node_id, mac, vlan, ifindex) \
             SELECT DISTINCT $1::uuid, n.mac, n.vlan, n.ifindex \
             FROM UNNEST($2::text[]::macaddr[], $3::int[], $4::bigint[]) AS n(mac, vlan, ifindex) \
             ON CONFLICT (node_id, mac, vlan, ifindex) DO UPDATE SET last_seen_at = NULL \
             WHERE node_fdb.last_seen_at IS NOT NULL",
        )
        .bind(node)
        .bind(&macs)
        .bind(&vlans)
        .bind(&ports)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM node_fdb f USING ( \
                 SELECT mac, vlan, ifindex FROM node_fdb \
                 WHERE node_id = $1 AND last_seen_at IS NOT NULL \
                 ORDER BY last_seen_at DESC, mac, vlan, ifindex OFFSET $2) AS o \
             WHERE f.node_id = $1 AND f.mac = o.mac AND f.vlan = o.vlan AND f.ifindex = o.ifindex",
        )
        .bind(node)
        .bind(MAX_GONE)
        .execute(&mut *tx)
        .await?;
        finish_read(
            &mut tx,
            node,
            ReadKind::Fdb,
            snapshot.truncated,
            snapshot.entries.len(),
            read_at,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Replace what is current in one node's address-to-MAC pairs. `read_at` as in
    /// [`Self::record_fdb`].
    pub async fn record_arp(
        &self,
        node: Uuid,
        hosts: &ArpHosts,
        read_at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let ips: Vec<String> = hosts.hosts.iter().map(|h| h.ip.to_string()).collect();
        let macs: Vec<&str> = hosts.hosts.iter().map(|h| h.mac.as_str()).collect();
        let mut tx = self.pool.begin().await?;
        let Some(previous) = begin_read(&mut tx, node, ReadKind::Arp, read_at).await? else {
            return Ok(());
        };
        sqlx::query(
            "UPDATE node_arp_hosts a SET last_seen_at = $4 \
             WHERE a.node_id = $1 AND a.last_seen_at IS NULL AND NOT EXISTS ( \
                 SELECT 1 FROM UNNEST($2::text[]::inet[], $3::text[]::macaddr[]) AS n(ip, mac) \
                 WHERE n.ip = a.ip AND n.mac = a.mac)",
        )
        .bind(node)
        .bind(&ips)
        .bind(&macs)
        .bind(previous)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO node_arp_hosts (node_id, ip, mac) \
             SELECT DISTINCT $1::uuid, n.ip, n.mac \
             FROM UNNEST($2::text[]::inet[], $3::text[]::macaddr[]) AS n(ip, mac) \
             ON CONFLICT (node_id, ip, mac) DO UPDATE SET last_seen_at = NULL \
             WHERE node_arp_hosts.last_seen_at IS NOT NULL",
        )
        .bind(node)
        .bind(&ips)
        .bind(&macs)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM node_arp_hosts a USING ( \
                 SELECT ip, mac FROM node_arp_hosts \
                 WHERE node_id = $1 AND last_seen_at IS NOT NULL \
                 ORDER BY last_seen_at DESC, ip, mac OFFSET $2) AS o \
             WHERE a.node_id = $1 AND a.ip = o.ip AND a.mac = o.mac",
        )
        .bind(node)
        .bind(MAX_GONE)
        .execute(&mut *tx)
        .await?;
        finish_read(
            &mut tx,
            node,
            ReadKind::Arp,
            hosts.truncated,
            hosts.hosts.len(),
            read_at,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every port `mac` was seen on, over the nodes in `groups` (`None` = the whole fleet).
    pub async fn ports_of(
        &self,
        mac: &str,
        groups: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<PortSighting>> {
        Ok(sqlx::query_as(&format!(
            "SELECT f.node_id, n.name AS node_name, f.ifindex, f.vlan, i.if_name, i.if_alias, \
                    f.last_seen_at IS NULL AS current, \
                    COALESCE(f.last_seen_at, r.read_at, now()) AS seen_at \
             FROM node_fdb f \
             JOIN nodes n ON n.id = f.node_id \
             LEFT JOIN interfaces i ON i.node_id = f.node_id AND i.ifindex = f.ifindex \
             LEFT JOIN node_endpoint_reads r ON r.node_id = f.node_id AND r.kind = 'fdb' \
             WHERE f.mac = $1::text::macaddr AND {scope} \
             ORDER BY f.last_seen_at DESC NULLS FIRST, f.node_id, f.ifindex, f.vlan \
             LIMIT $3",
            scope = scope_predicate(2, "n.group_id")
        ))
        .bind(mac)
        .bind(groups)
        .bind(MAX_SIGHTINGS)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The MAC addresses routers in `groups` resolved `ip` to, current and latest first.
    pub async fn macs_of_ip(
        &self,
        ip: IpAddr,
        groups: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<ArpSighting>> {
        self.arp_rows("a.ip = $1::text::inet", &ip.to_string(), groups)
            .await
    }

    /// The IP addresses routers in `groups` resolved to `mac`, current and latest first.
    pub async fn ips_of_mac(
        &self,
        mac: &str,
        groups: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<ArpSighting>> {
        self.arp_rows("a.mac = $1::text::macaddr", mac, groups)
            .await
    }

    /// `condition` is one of the two literals above, never input.
    async fn arp_rows(
        &self,
        condition: &'static str,
        value: &str,
        groups: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<ArpSighting>> {
        Ok(sqlx::query_as(&format!(
            "SELECT host(a.ip) AS ip, a.mac::text AS mac, \
                    bool_or(a.last_seen_at IS NULL) AS current, \
                    max(COALESCE(a.last_seen_at, r.read_at, now())) AS seen_at \
             FROM node_arp_hosts a \
             JOIN nodes n ON n.id = a.node_id \
             LEFT JOIN node_endpoint_reads r ON r.node_id = a.node_id AND r.kind = 'arp' \
             WHERE {condition} AND {scope} \
             GROUP BY a.ip, a.mac \
             ORDER BY current DESC, seen_at DESC, a.ip, a.mac LIMIT 64",
            scope = scope_predicate(2, "n.group_id")
        ))
        .bind(value)
        .bind(groups)
        .fetch_all(&self.pool)
        .await?)
    }

    /// How many MAC addresses are currently behind each of these ports. A port with none is absent.
    pub async fn addresses_on(
        &self,
        ports: &[(Uuid, i64)],
    ) -> anyhow::Result<HashMap<(Uuid, i64), i64>> {
        let (nodes, ifindexes): (Vec<Uuid>, Vec<i64>) = ports.iter().copied().unzip();
        let rows: Vec<(Uuid, i64, i64)> = sqlx::query_as(
            "SELECT f.node_id, f.ifindex, count(DISTINCT f.mac) \
             FROM UNNEST($1::uuid[], $2::bigint[]) AS p(node_id, ifindex) \
             JOIN node_fdb f ON f.node_id = p.node_id AND f.ifindex = p.ifindex \
             WHERE f.last_seen_at IS NULL GROUP BY f.node_id, f.ifindex",
        )
        .bind(&nodes)
        .bind(&ifindexes)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(n, i, c)| ((n, i), c)).collect())
    }

    /// The interface names of these ports.
    pub async fn port_names(
        &self,
        ports: &[(Uuid, i64)],
    ) -> anyhow::Result<HashMap<(Uuid, i64), String>> {
        let (nodes, ifindexes): (Vec<Uuid>, Vec<i64>) = ports.iter().copied().unzip();
        let rows: Vec<(Uuid, i32, String)> = sqlx::query_as(
            "SELECT i.node_id, i.ifindex, i.if_name \
             FROM UNNEST($1::uuid[], $2::bigint[]) AS p(node_id, ifindex) \
             JOIN interfaces i ON i.node_id = p.node_id AND i.ifindex = p.ifindex \
             WHERE i.if_name IS NOT NULL",
        )
        .bind(&nodes)
        .bind(&ifindexes)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(n, i, name)| ((n, i64::from(i)), name))
            .collect())
    }

    /// How many nodes in `groups` have a table to search, and how many of those are partial.
    pub async fn coverage(&self, groups: Option<&[Uuid]>) -> anyhow::Result<Coverage> {
        Ok(sqlx::query_as(&format!(
            "SELECT count(*) FILTER (WHERE r.kind = 'fdb') AS fdb_nodes, \
                    count(*) FILTER (WHERE r.kind = 'fdb' AND r.truncated) AS fdb_partial, \
                    count(*) FILTER (WHERE r.kind = 'arp') AS arp_nodes, \
                    count(*) FILTER (WHERE r.kind = 'arp' AND r.truncated) AS arp_partial \
             FROM node_endpoint_reads r JOIN nodes n ON n.id = r.node_id \
             WHERE {scope}",
            scope = scope_predicate(1, "n.group_id")
        ))
        .bind(groups)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Delete what nobody has seen for [`RETENTION_SECS`]: rows a read dropped that long ago, and
    /// everything of a node whose table has not been read since. Returns how many rows went.
    pub async fn prune(&self) -> anyhow::Result<u64> {
        let secs = RETENTION_SECS as f64;
        let mut tx = self.pool.begin().await?;
        let mut gone = 0;
        gone += sqlx::query(
            "DELETE FROM node_fdb WHERE last_seen_at < now() - make_interval(secs => $1)",
        )
        .bind(secs)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        gone += sqlx::query(
            "DELETE FROM node_arp_hosts WHERE last_seen_at < now() - make_interval(secs => $1)",
        )
        .bind(secs)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        gone += sqlx::query(
            "DELETE FROM node_fdb f USING node_endpoint_reads r \
             WHERE r.node_id = f.node_id AND r.kind = 'fdb' \
               AND r.read_at < now() - make_interval(secs => $1)",
        )
        .bind(secs)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        gone += sqlx::query(
            "DELETE FROM node_arp_hosts a USING node_endpoint_reads r \
             WHERE r.node_id = a.node_id AND r.kind = 'arp' \
               AND r.read_at < now() - make_interval(secs => $1)",
        )
        .bind(secs)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        sqlx::query(
            "DELETE FROM node_endpoint_reads WHERE read_at < now() - make_interval(secs => $1)",
        )
        .bind(secs)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(gone)
    }
}

/// When this node's table was last read, which is when a row missing from the new read was last
/// seen. `read_at` itself, when it never was - there are then no rows to age. `None` when the stored
/// read is newer than this one.
async fn begin_read(
    tx: &mut sqlx::PgConnection,
    node: Uuid,
    kind: ReadKind,
    read_at: DateTime<Utc>,
) -> anyhow::Result<Option<DateTime<Utc>>> {
    let previous: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT read_at FROM node_endpoint_reads WHERE node_id = $1 AND kind = $2 FOR UPDATE",
    )
    .bind(node)
    .bind(kind.token())
    .fetch_optional(&mut *tx)
    .await?;
    let previous = previous.unwrap_or(read_at);
    Ok((previous <= read_at).then_some(previous))
}

async fn finish_read(
    tx: &mut sqlx::PgConnection,
    node: Uuid,
    kind: ReadKind,
    truncated: bool,
    entries: usize,
    read_at: DateTime<Utc>,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO node_endpoint_reads (node_id, kind, read_at, truncated, entries) \
         VALUES ($1, $2, LEAST($5, now()), $3, $4) \
         ON CONFLICT (node_id, kind) DO UPDATE \
             SET read_at = LEAST($5, now()), truncated = $3, entries = $4",
    )
    .bind(node)
    .bind(kind.token())
    .bind(truncated)
    .bind(i32::try_from(entries).unwrap_or(i32::MAX))
    .bind(read_at)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yagra_base::pgtest;
    use yagra_common::{ArpHost, FdbEntry};

    fn entry(last: u8, ifindex: u32) -> FdbEntry {
        FdbEntry {
            mac: format!("00:00:5e:00:53:{last:02x}"),
            vlan: Some(20),
            ifindex,
        }
    }

    async fn seen(pool: &PgPool) -> Vec<(String, i64, bool)> {
        sqlx::query_as(
            "SELECT mac::text, ifindex, last_seen_at IS NULL FROM node_fdb ORDER BY mac, ifindex",
        )
        .fetch_all(pool)
        .await
        .expect("rows")
    }

    async fn backdate(pool: &PgPool, sql: &str) {
        sqlx::query(sql).execute(pool).await.expect("backdate");
    }

    /// Kept, moved, gone and come back, in the terms a search reads them in.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_host_that_left_keeps_the_time_it_was_last_seen(pool: PgPool) {
        let node = pgtest::node(&pool, "sw-01", 1, None).await;
        let repo = EndpointLocationRepo::new(pool.clone());
        let first = FdbSnapshot::new(vec![entry(1, 5), entry(2, 5)], false);
        repo.record_fdb(node, &first, Utc::now())
            .await
            .expect("first read");
        backdate(
            &pool,
            "UPDATE node_endpoint_reads SET read_at = now() - interval '6 hours'",
        )
        .await;

        // 1 moved to port 6; 2 stayed.
        let second = FdbSnapshot::new(vec![entry(1, 6), entry(2, 5)], false);
        repo.record_fdb(node, &second, Utc::now())
            .await
            .expect("second read");
        let m = |last: u8| format!("00:00:5e:00:53:{last:02x}");
        assert_eq!(
            seen(&pool).await,
            [(m(1), 5, false), (m(1), 6, true), (m(2), 5, true)]
        );
        let hours: f64 = sqlx::query_scalar(
            "SELECT (extract(epoch FROM now() - last_seen_at) / 3600)::float8 FROM node_fdb \
             WHERE last_seen_at IS NOT NULL",
        )
        .fetch_one(&pool)
        .await
        .expect("age");
        assert!(
            (5.9..6.1).contains(&hours),
            "last seen at the read that last had it, not at the one that missed it: {hours}"
        );

        repo.record_fdb(node, &first, Utc::now())
            .await
            .expect("back again");
        assert_eq!(
            seen(&pool).await,
            [(m(1), 5, true), (m(1), 6, false), (m(2), 5, true)]
        );
    }

    /// Where every address changes between two reads, what is gone would otherwise only grow.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_node_keeps_only_the_latest_of_what_is_gone(pool: PgPool) {
        let node = pgtest::node(&pool, "sw-01", 1, None).await;
        let repo = EndpointLocationRepo::new(pool.clone());
        let old = MAX_GONE + 5;
        for sql in [
            "INSERT INTO node_fdb (node_id, mac, vlan, ifindex, last_seen_at) \
             SELECT $1, ('02000000' || lpad(to_hex(n), 4, '0'))::macaddr, 0, 1, \
                    now() - n * interval '1 minute' FROM generate_series(1, $2::int) n",
            "INSERT INTO node_arp_hosts (node_id, ip, mac, last_seen_at) \
             SELECT $1, '10.0.0.0'::inet + n, '02:00:00:00:00:01', \
                    now() - n * interval '1 minute' FROM generate_series(1, $2::int) n",
        ] {
            sqlx::query(sql)
                .bind(node)
                .bind(old as i32)
                .execute(&pool)
                .await
                .expect("old rows");
        }
        let fdb = FdbSnapshot::new(vec![entry(1, 5)], false);
        repo.record_fdb(node, &fdb, Utc::now()).await.expect("fdb");
        let arp = ArpHosts {
            hosts: vec![],
            truncated: false,
        };
        repo.record_arp(node, &arp, Utc::now()).await.expect("arp");
        for (table, current) in [("node_fdb", 1), ("node_arp_hosts", 0)] {
            let (rows, oldest): (i64, f64) = sqlx::query_as(&format!(
                "SELECT count(*), extract(epoch FROM now() - min(last_seen_at))::float8 FROM {table}"
            ))
            .fetch_one(&pool)
            .await
            .expect("count");
            assert_eq!(rows, MAX_GONE + current, "{table}");
            // One minute apart, so the five that went are the oldest five.
            assert!(oldest < 60.0 * (MAX_GONE as f64 + 1.0), "{table}: {oldest}");
        }
    }

    /// A read kept through an outage: stored as of when it was made, and never over a newer one.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_read_that_arrives_late_keeps_its_own_time_and_never_replaces_a_newer_one(
        pool: PgPool,
    ) {
        let node = pgtest::node(&pool, "sw-01", 1, None).await;
        let repo = EndpointLocationRepo::new(pool.clone());
        let ago = |hours| Utc::now() - chrono::Duration::hours(hours);
        let on = |port| FdbSnapshot::new(vec![entry(1, port)], false);
        let hosts = |last: u8| ArpHosts {
            hosts: vec![ArpHost {
                ip: "192.0.2.25".parse().unwrap(),
                mac: format!("00:00:5e:00:53:{last:02x}"),
            }],
            truncated: false,
        };
        let ages = || async {
            sqlx::query_scalar::<_, f64>(
                "SELECT round(extract(epoch FROM now() - read_at) / 3600)::float8 \
                 FROM node_endpoint_reads ORDER BY kind",
            )
            .fetch_all(&pool)
            .await
            .expect("ages")
        };
        repo.record_fdb(node, &on(5), ago(6)).await.expect("late");
        repo.record_arp(node, &hosts(1), ago(6))
            .await
            .expect("late");
        assert_eq!(ages().await, [6.0, 6.0]);

        repo.record_fdb(node, &on(6), ago(9)).await.expect("older");
        repo.record_arp(node, &hosts(2), ago(9))
            .await
            .expect("older");
        assert_eq!(ages().await, [6.0, 6.0]);
        let m = "00:00:5e:00:53:01".to_owned();
        assert_eq!(seen(&pool).await, [(m.clone(), 5, true)]);
        let arp: Vec<String> = sqlx::query_scalar("SELECT mac::text FROM node_arp_hosts")
            .fetch_all(&pool)
            .await
            .expect("arp");
        assert_eq!(arp, [m]);
    }

    /// An unchanged table rewrites no row, which is what makes a fleet of them affordable.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn an_unchanged_table_writes_no_row(pool: PgPool) {
        let node = pgtest::node(&pool, "sw-01", 1, None).await;
        let repo = EndpointLocationRepo::new(pool.clone());
        let table = FdbSnapshot::new(vec![entry(1, 5), entry(2, 6)], false);
        repo.record_fdb(node, &table, Utc::now())
            .await
            .expect("first");
        let versions = "SELECT array_agg(xmin::text ORDER BY mac) FROM node_fdb";
        let before: Vec<String> = sqlx::query_scalar(versions)
            .fetch_one(&pool)
            .await
            .expect("versions");
        repo.record_fdb(node, &table, Utc::now())
            .await
            .expect("second");
        let after: Vec<String> = sqlx::query_scalar(versions)
            .fetch_one(&pool)
            .await
            .expect("versions");
        assert_eq!(before, after);
    }

    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn seven_days_unseen_is_deleted_and_so_is_a_node_nobody_reads(pool: PgPool) {
        let (a, b) = (
            pgtest::node(&pool, "sw-01", 1, None).await,
            pgtest::node(&pool, "sw-02", 2, None).await,
        );
        let repo = EndpointLocationRepo::new(pool.clone());
        let hosts = ArpHosts {
            hosts: vec![ArpHost {
                ip: "2001:db8::25".parse().unwrap(),
                mac: "00:00:5e:00:53:01".into(),
            }],
            truncated: false,
        };
        for n in [a, b] {
            repo.record_fdb(
                n,
                &FdbSnapshot::new(vec![entry(1, 5), entry(2, 5)], false),
                Utc::now(),
            )
            .await
            .expect("fdb");
            repo.record_arp(n, &hosts, Utc::now()).await.expect("arp");
        }
        assert_eq!(repo.prune().await.expect("prune"), 0, "all current");

        // On `a` one row aged out; `b` has not been read for eight days.
        sqlx::query(
            "UPDATE node_fdb SET last_seen_at = now() - interval '8 days' \
             WHERE node_id = $1 AND mac = '00:00:5e:00:53:01'",
        )
        .bind(a)
        .execute(&pool)
        .await
        .expect("age");
        sqlx::query(
            "UPDATE node_endpoint_reads SET read_at = now() - interval '8 days' WHERE node_id = $1",
        )
        .bind(b)
        .execute(&pool)
        .await
        .expect("age");
        assert_eq!(repo.prune().await.expect("prune"), 4);
        assert_eq!(seen(&pool).await.len(), 1);
        assert_eq!(pgtest::rows(&pool, "node_arp_hosts").await, 1);
        assert_eq!(pgtest::rows(&pool, "node_endpoint_reads").await, 2);
    }
}
