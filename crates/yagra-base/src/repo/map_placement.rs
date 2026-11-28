// SPDX-License-Identifier: AGPL-3.0-only
//! `topology_map_placements` — where an operator placed the boxes of one network-map level by hand
//! (ADR-274).
//!
//! A level is one folder (`Some(group)`) or the whole network (`None`). The map computes every
//! position itself; a row here only overrides the box it names. What a box id means is the map's
//! business (the API validates it); this file stores and returns the rows as they were written.

use super::*;

/// One placed box: its id on the map and where it was put.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPlacement {
    pub box_id: String,
    pub x: i32,
    pub y: i32,
}

impl NodeRepo {
    /// Every placed box of one level, in box-id order.
    pub async fn map_placement(&self, group: Option<Uuid>) -> anyhow::Result<Vec<StoredPlacement>> {
        let rows = sqlx::query(
            "SELECT box_id, x, y FROM topology_map_placements \
             WHERE group_id IS NOT DISTINCT FROM $1 ORDER BY box_id",
        )
        .bind(group)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(StoredPlacement {
                    box_id: r.try_get("box_id")?,
                    x: r.try_get("x")?,
                    y: r.try_get("y")?,
                })
            })
            .collect()
    }

    /// Replace one level's placement with `boxes`, in one transaction. An empty list returns the
    /// level to the automatic layout. The caller has already refused duplicate ids.
    pub async fn replace_map_placement(
        &self,
        group: Option<Uuid>,
        boxes: &[StoredPlacement],
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM topology_map_placements WHERE group_id IS NOT DISTINCT FROM $1")
            .bind(group)
            .execute(&mut *tx)
            .await?;
        if !boxes.is_empty() {
            let ids: Vec<&str> = boxes.iter().map(|b| b.box_id.as_str()).collect();
            let xs: Vec<i32> = boxes.iter().map(|b| b.x).collect();
            let ys: Vec<i32> = boxes.iter().map(|b| b.y).collect();
            sqlx::query(
                "INSERT INTO topology_map_placements (group_id, box_id, x, y) \
                 SELECT $1, b, x, y FROM UNNEST($2::text[], $3::int4[], $4::int4[]) AS t(b, x, y)",
            )
            .bind(group)
            .bind(&ids)
            .bind(&xs)
            .bind(&ys)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::StoredPlacement;
    use crate::pgtest;
    use sqlx::PgPool;

    fn at(id: &str, x: i32, y: i32) -> StoredPlacement {
        StoredPlacement {
            box_id: id.to_owned(),
            x,
            y,
        }
    }

    /// The whole network's placement round-trips, a second save replaces it rather than adding to
    /// it, and an empty save clears it.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_root_level_round_trips_and_a_save_replaces_it(pool: PgPool) {
        let repo = pgtest::repo(pool);
        let first = vec![
            at("node:00000000-0000-0000-0000-000000000001", 24, 48),
            at("hang:node:00000000-0000-0000-0000-000000000001", 0, 96),
        ];
        repo.replace_map_placement(None, &first).await.unwrap();
        let mut want = first.clone();
        want.sort_by(|a, b| a.box_id.cmp(&b.box_id));
        assert_eq!(repo.map_placement(None).await.unwrap(), want);

        let second = vec![at("folder:00000000-0000-0000-0000-000000000002", 72, 0)];
        repo.replace_map_placement(None, &second).await.unwrap();
        assert_eq!(repo.map_placement(None).await.unwrap(), second);

        repo.replace_map_placement(None, &[]).await.unwrap();
        assert!(repo.map_placement(None).await.unwrap().is_empty());
    }
}
