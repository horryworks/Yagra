// SPDX-License-Identifier: AGPL-3.0-only
//! The two rows an import writes whatever the service: a folder it keeps, and a device's node.
//!
//! Both are idempotent by id, because every id an importer uses is derived. Both append over the
//! destination's **whole** scope (ADR-162): left at its DEFAULT 0, an imported folder or node
//! would sit above everything an operator has arranged there.

use std::net::{IpAddr, Ipv4Addr};

use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::groups::append_base_sql;

/// How many devices one import transaction writes. An organization of a hundred thousand in one
/// would hold its locks for minutes, and lose everything to one failure.
pub const IMPORT_BATCH: usize = 1_000;

/// Create an integration's folder unless it is already there. One that is there is left alone,
/// wherever an operator moved it and whatever they called it. `parent` of `None` is the top level.
pub async fn ensure_folder(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    name: &str,
    group_type: &str,
    parent: Option<Uuid>,
) -> sqlx::Result<()> {
    let order = append_base_sql("$4", "");
    sqlx::query(&format!(
        "INSERT INTO node_groups (id, name, group_type, parent_id, sort_order) \
         VALUES ($1, $2, $3, $4, {order} + 1) ON CONFLICT (id) DO NOTHING"
    ))
    .bind(id)
    .bind(name)
    .bind(group_type)
    .bind(parent)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A device about to become a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceNode<'a> {
    pub id: Uuid,
    pub name: &'a str,
    /// `None` writes the unspecified address, which [`super::state::usable_address`] never reads
    /// back as one.
    pub address: Option<IpAddr>,
    pub profile_id: Option<Uuid>,
    pub vendor: &'static str,
    pub model: Option<&'a str>,
    pub folder: Uuid,
}

/// Create the node unless one already stands at its id: one carried here by a configuration bundle,
/// which knows nothing of an integration's bindings. That node *is* this device, so the caller
/// binds it where it stands rather than failing the batch on the primary key.
pub async fn insert_node(
    tx: &mut Transaction<'_, Postgres>,
    node: &DeviceNode<'_>,
) -> sqlx::Result<()> {
    let order = append_base_sql("$7", "");
    sqlx::query(&format!(
        "INSERT INTO nodes \
           (id, name, address, profile_id, vendor, model, group_id, sort_order) \
         VALUES ($1, $2, $3::inet, $4, $5, $6, $7, {order} + 1) \
         ON CONFLICT (id) DO NOTHING"
    ))
    .bind(node.id)
    .bind(node.name)
    .bind(
        node.address
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
            .to_string(),
    )
    .bind(node.profile_id)
    .bind(node.vendor)
    .bind(node.model)
    .bind(node.folder)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::{PgPool, Row};

    async fn order_of(pool: &PgPool, table: &str, id: Uuid) -> i64 {
        // `table` is one of two literals below.
        sqlx::query_scalar::<_, i64>(&format!(
            "SELECT sort_order::bigint FROM {table} WHERE id = $1"
        ))
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("a row")
    }

    /// Both writers append after everything already in the scope, folders and nodes counted
    /// together, at the top level and under a folder alike.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn a_folder_and_a_node_go_after_everything_in_their_scope(pool: PgPool) {
        let (kept, org, site, node) = (
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(3),
            Uuid::from_u128(4),
        );
        sqlx::query(
            "INSERT INTO node_groups (id, name, group_type, sort_order) \
             VALUES ($1, 'kept', 'site', 70000)",
        )
        .bind(kept)
        .execute(&pool)
        .await
        .expect("a folder somebody arranged");
        let mut tx = pool.begin().await.expect("begin");
        ensure_folder(&mut tx, org, "org", "region", None)
            .await
            .expect("the top-level folder");
        ensure_folder(&mut tx, site, "site-a", "site", Some(org))
            .await
            .expect("the folder under it");
        insert_node(
            &mut tx,
            &DeviceNode {
                id: node,
                name: "sw-01",
                address: Some("10.0.0.1".parse().expect("ip")),
                profile_id: None,
                vendor: "Vendor",
                model: Some("M1"),
                folder: org,
            },
        )
        .await
        .expect("the node");
        tx.commit().await.expect("commit");

        assert_eq!(order_of(&pool, "node_groups", org).await, 70_001);
        let site_order = order_of(&pool, "node_groups", site).await;
        assert_eq!(order_of(&pool, "nodes", node).await, site_order + 1);
    }

    /// 🚨 Importing again changes nothing an operator changed since: not the folder's name or
    /// place, not the node's.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn what_already_stands_at_the_id_is_left_as_it_is(pool: PgPool) {
        let (org, node) = (Uuid::from_u128(2), Uuid::from_u128(4));
        for (folder, name, address) in [
            ("org", "sw-01", Some("10.0.0.1".parse().expect("ip"))),
            ("renamed upstream", "other", None),
        ] {
            let mut tx = pool.begin().await.expect("begin");
            ensure_folder(&mut tx, org, folder, "region", None)
                .await
                .expect("folder");
            insert_node(
                &mut tx,
                &DeviceNode {
                    id: node,
                    name,
                    address,
                    profile_id: None,
                    vendor: "Vendor",
                    model: None,
                    folder: org,
                },
            )
            .await
            .expect("node");
            tx.commit().await.expect("commit");
        }
        let row = sqlx::query(
            "SELECT g.name AS folder, n.name AS node, host(n.address) AS address \
             FROM nodes n JOIN node_groups g ON g.id = n.group_id WHERE n.id = $1",
        )
        .bind(node)
        .fetch_one(&pool)
        .await
        .expect("the node in its folder");
        assert_eq!(row.get::<String, _>("folder"), "org");
        assert_eq!(row.get::<String, _>("node"), "sw-01");
        assert_eq!(row.get::<String, _>("address"), "10.0.0.1");
    }

    /// A device with no address is written the unspecified one, which is never read back as an
    /// address.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs a real PostgreSQL (ADR-114)"]
    async fn a_device_with_no_address_is_written_as_having_none(pool: PgPool) {
        let (org, node) = (Uuid::from_u128(2), Uuid::from_u128(4));
        let mut tx = pool.begin().await.expect("begin");
        ensure_folder(&mut tx, org, "org", "region", None)
            .await
            .expect("folder");
        let device = DeviceNode {
            id: node,
            name: "ap-01",
            address: None,
            profile_id: None,
            vendor: "Vendor",
            model: None,
            folder: org,
        };
        insert_node(&mut tx, &device).await.expect("node");
        tx.commit().await.expect("commit");
        let written: String = sqlx::query_scalar("SELECT host(address) FROM nodes WHERE id = $1")
            .bind(node)
            .fetch_one(&pool)
            .await
            .expect("an address column");
        assert_eq!(super::super::state::usable_address(&written), None);
    }
}
