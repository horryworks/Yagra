// SPDX-License-Identifier: AGPL-3.0-only
//! The `app_settings` table: the deployment's own settings, which are not about any node.
//!
//! One singleton row (`id = TRUE`) holding the default poll interval, the retention policy, the
//! adjacency-derivation settings, the topology mode and the Meraki toggle. This file is the
//! clearest reason `repo.rs` was split: it answers questions about the *deployment*, and it spent
//! its whole life inside a module whose doc called itself the nodes inventory.
//!
//! 🚨 **A read here that fails must not become a default that differs from the stored value.**
//! Several of these getters swallow the error and return the compiled default, which is correct
//! only because the row is seeded at startup and the compiled default is what the seeder writes.
//! A getter whose fallback disagreed with [`NodeRepo::seed_app_settings`] would silently change
//! behaviour whenever the database hiccuped.

use sqlx::Row;

// Only the settings struct: `retention::Row` would collide with `sqlx::Row` above.
use super::adjacency_settings::AdjacencySettings;
use super::retention_settings::RetentionSettings;

use super::*;

/// Default polling interval when `YAGRA_POLL_INTERVAL_SECS` is unset/invalid, and the fallback
/// when the DB-backed `app_settings` row is somehow absent (skeleton mode / pre-seed).
///
/// Five minutes since ADR-144 (thirty seconds before). It reaches only a **new** installation:
/// `seed_app_settings` writes it once and never over an existing row, so a deployment that was
/// polling every thirty seconds keeps doing so. Migration 0117 sets the column default to match.
///
/// Here, beside the getter that falls back to it, so the database layer names nothing above it
/// (ADR-202 Inc.5); `config.rs` reads it from here.
pub const DEFAULT_POLL_INTERVAL_SECS: u32 = 300;

/// The most addresses one discovery sweep may carry when no operator has said otherwise — a /20,
/// the compiled limit ADR-173 set and migration 0158's column default (ADR-219).
pub const DEFAULT_DISCOVERY_MAX_TARGETS: u32 = 4096;
/// The smallest limit an operator may set: one address still makes a sweep.
pub const MIN_DISCOVERY_MAX_TARGETS: u32 = 1;
/// The largest limit an operator may set — a /16, matching the `CHECK` on
/// `app_settings.discovery_max_targets`. Past it one request is no longer a site.
pub const MAX_DISCOVERY_MAX_TARGETS: u32 = 65_536;

/// Whether a sweep limit is inside the configurable band. The API edge rejects anything else; the
/// table `CHECK` is the backstop.
#[must_use]
pub fn discovery_max_targets_in_bounds(n: u32) -> bool {
    (MIN_DISCOVERY_MAX_TARGETS..=MAX_DISCOVERY_MAX_TARGETS).contains(&n)
}

impl NodeRepo {
    /// The global default polling interval (seconds) from the singleton `app_settings` row. Falls
    /// back to the compiled default if the row is somehow absent (it is seeded at startup).
    pub async fn get_default_poll_interval(&self) -> anyhow::Result<u32> {
        let row =
            sqlx::query("SELECT default_poll_interval_secs FROM app_settings WHERE id = TRUE")
                .fetch_optional(&self.pool)
                .await?;
        match row {
            Some(r) => {
                let secs: i32 = r.try_get("default_poll_interval_secs")?;
                Ok(u32::try_from(secs).unwrap_or(DEFAULT_POLL_INTERVAL_SECS))
            }
            None => Ok(DEFAULT_POLL_INTERVAL_SECS),
        }
    }

    /// Set the global default polling interval (seconds), upserting the singleton row. Callers
    /// validate the bounds at the API edge; the table CHECK is the backstop.
    pub async fn set_default_poll_interval(&self, secs: u32) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, default_poll_interval_secs, updated_at) \
             VALUES (TRUE, $1, now()) \
             ON CONFLICT (id) DO UPDATE SET default_poll_interval_secs = $1, updated_at = now()",
        )
        .bind(i32::try_from(secs).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Seed the singleton settings row on first boot from the env-var initial defaults.
    /// Idempotent: `ON CONFLICT DO NOTHING` preserves any operator-edited value across restarts,
    /// which is also why an *existing* deployment keeps the column defaults from migration 0061
    /// rather than importing `YAGRA_FLOW_RETENTION_DAYS` — see that migration's header for why
    /// importing it would delete flow rows nobody asked to lose.
    pub async fn seed_app_settings(
        &self,
        poll_interval_secs: u32,
        flow_retention_days: u32,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, default_poll_interval_secs, flow_retention_days) \
             VALUES (TRUE, $1, $2) ON CONFLICT (id) DO NOTHING",
        )
        .bind(i32::try_from(poll_interval_secs).unwrap_or(i32::MAX))
        .bind(i32::try_from(flow_retention_days).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The operator-configured retention windows (ADR-040). Like `get_meraki_polling_enabled`, this
    /// returns a value rather than a `Result` and degrades to the compiled defaults on any read
    /// failure: a transient database blip must never silently widen or narrow how long data is
    /// kept, and the prune loops call this every tick.
    pub async fn get_retention_settings(&self) -> RetentionSettings {
        let fallback = RetentionSettings::default();
        let Ok(Some(row)) = sqlx::query(
            "SELECT alert_linked_retention_days, unmatched_event_retention_hours, \
                    report_run_retention_days, flow_retention_days, diagnostic_retention_days \
             FROM app_settings WHERE id = TRUE",
        )
        .fetch_optional(&self.pool)
        .await
        else {
            return fallback;
        };
        let read = |col: &str, default: u32| -> u32 {
            row.try_get::<i32, _>(col)
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(default)
        };
        RetentionSettings {
            alert_linked_days: read("alert_linked_retention_days", fallback.alert_linked_days),
            unmatched_event_hours: read(
                "unmatched_event_retention_hours",
                fallback.unmatched_event_hours,
            ),
            report_run_days: read("report_run_retention_days", fallback.report_run_days),
            flow_days: read("flow_retention_days", fallback.flow_days),
            diagnostic_days: read("diagnostic_retention_days", fallback.diagnostic_days),
        }
    }

    /// Set every retention window at once, upserting the singleton row. The API edge validates the
    /// bounds (`retention_settings::days_in_bounds` / `hours_in_bounds`); the table CHECKs are the backstop.
    pub async fn set_retention_settings(&self, s: &RetentionSettings) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, alert_linked_retention_days, \
                 unmatched_event_retention_hours, report_run_retention_days, \
                 flow_retention_days, diagnostic_retention_days, updated_at) \
             VALUES (TRUE, $1, $2, $3, $4, $5, now()) \
             ON CONFLICT (id) DO UPDATE SET alert_linked_retention_days = $1, \
                 unmatched_event_retention_hours = $2, report_run_retention_days = $3, \
                 flow_retention_days = $4, diagnostic_retention_days = $5, updated_at = now()",
        )
        .bind(i32::try_from(s.alert_linked_days).unwrap_or(i32::MAX))
        .bind(i32::try_from(s.unmatched_event_hours).unwrap_or(i32::MAX))
        .bind(i32::try_from(s.report_run_days).unwrap_or(i32::MAX))
        .bind(i32::try_from(s.flow_days).unwrap_or(i32::MAX))
        .bind(i32::try_from(s.diagnostic_days).unwrap_or(i32::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// How this deployment discovers connectivity: CDP/LLDP adjacency (ADR-038) and interface
    /// addresses (ADR-043).
    ///
    /// Like `get_retention_settings`, returns a value rather than a `Result` and degrades to the
    /// compiled defaults on any read failure: the scheduler calls this every sweep, and a database
    /// blip must not silently stop collecting or change the cadence.
    ///
    /// Each column is read independently and falls back on its own, so a deployment mid-upgrade —
    /// where migration `0065` has not run and the L3 columns do not exist yet — still gets working
    /// neighbour settings rather than the whole struct collapsing to defaults.
    /// 🚨 **Every column the writer writes must be in this projection.**
    /// `try_get` on a column the query did not select returns `Err`, and each field below turns
    /// an `Err` into the *default* — which is what an absent column looks like mid-upgrade, and
    /// is the whole reason for the fallbacks. The two are indistinguishable here, so a column
    /// left out of the `SELECT` does not fail: it silently pins that setting to its default
    /// forever. `media_discovery_enabled` and `media_interval_secs` were in exactly that state
    /// from ADR-063 Inc.2 until ADR-115 — written by the API, stored in the row, and read back
    /// as `true` / 3600 by the UI and the scheduler alike, so switching the media walk off did
    /// nothing at all. `every_adjacency_switch_round_trips_in_its_own_column` is what says so.
    pub async fn get_adjacency_settings(&self) -> AdjacencySettings {
        let fallback = AdjacencySettings::default();
        let Ok(Some(row)) = sqlx::query(
            "SELECT neighbor_discovery_enabled, neighbor_interval_secs, \
                    l3_discovery_enabled, l3_interval_secs, \
                    arp_discovery_enabled, arp_interval_secs, \
                    routing_discovery_enabled, routing_interval_secs, \
                    media_discovery_enabled, media_interval_secs, \
                    fdb_discovery_enabled, fdb_interval_secs \
             FROM app_settings WHERE id = TRUE",
        )
        .fetch_optional(&self.pool)
        .await
        else {
            return fallback;
        };
        AdjacencySettings {
            neighbors_enabled: row
                .try_get::<bool, _>("neighbor_discovery_enabled")
                .unwrap_or(fallback.neighbors_enabled),
            neighbors_interval_secs: row
                .try_get::<i32, _>("neighbor_interval_secs")
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(fallback.neighbors_interval_secs),
            l3_enabled: row
                .try_get::<bool, _>("l3_discovery_enabled")
                .unwrap_or(fallback.l3_enabled),
            l3_interval_secs: row
                .try_get::<i32, _>("l3_interval_secs")
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(fallback.l3_interval_secs),
            // Falls back to `false` mid-upgrade, before migration 0070 has run. That is the safe
            // direction for this one specifically: the fallback for the two above is "keep
            // collecting", and for this it is "do not start".
            arp_enabled: row
                .try_get::<bool, _>("arp_discovery_enabled")
                .unwrap_or(fallback.arp_enabled),
            arp_interval_secs: row
                .try_get::<i32, _>("arp_interval_secs")
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(fallback.arp_interval_secs),
            // Falls back to `true` mid-upgrade, before migration 0071 has run — the "keep
            // collecting" direction the two cheap walks use, not the ARP one's "do not start".
            routing_enabled: row
                .try_get::<bool, _>("routing_discovery_enabled")
                .unwrap_or(fallback.routing_enabled),
            routing_interval_secs: row
                .try_get::<i32, _>("routing_interval_secs")
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(fallback.routing_interval_secs),
            // Falls back to `true` mid-upgrade, before migration 0087 has run — the "keep
            // collecting" direction, like the three cheap walks above and not the ARP one.
            media_enabled: row
                .try_get::<bool, _>("media_discovery_enabled")
                .unwrap_or(fallback.media_enabled),
            media_interval_secs: row
                .try_get::<i32, _>("media_interval_secs")
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(fallback.media_interval_secs),
            // "Do not start" mid-upgrade, like the ARP walk (migration 0217).
            fdb_enabled: row
                .try_get::<bool, _>("fdb_discovery_enabled")
                .unwrap_or(fallback.fdb_enabled),
            fdb_interval_secs: row
                .try_get::<i32, _>("fdb_interval_secs")
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(fallback.fdb_interval_secs),
        }
    }

    /// Set the connectivity-discovery settings, upserting the singleton row. The API edge validates
    /// both cadences (`adjacency_settings::interval_in_bounds`); the table CHECKs are the backstop.
    pub async fn set_adjacency_settings(&self, s: &AdjacencySettings) -> anyhow::Result<()> {
        Self::write_adjacency_settings(&self.pool, s).await
    }

    /// The discovery card's whole save (ADR-219): the walks' settings and, when given, the sweep
    /// limit, in **one transaction**, so a failure of the second cannot leave the first applied
    /// behind an error that says nothing was saved.
    pub async fn set_discovery_settings(
        &self,
        s: &AdjacencySettings,
        sweep_limit: Option<u32>,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::write_adjacency_settings(&mut *tx, s).await?;
        if let Some(n) = sweep_limit {
            Self::write_discovery_max_targets(&mut *tx, n).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn write_adjacency_settings(
        db: impl sqlx::PgExecutor<'_>,
        s: &AdjacencySettings,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings \
                 (id, neighbor_discovery_enabled, neighbor_interval_secs, \
                  l3_discovery_enabled, l3_interval_secs, \
                  arp_discovery_enabled, arp_interval_secs, \
                  routing_discovery_enabled, routing_interval_secs, \
                  media_discovery_enabled, media_interval_secs, \
                  fdb_discovery_enabled, fdb_interval_secs, updated_at) \
             VALUES (TRUE, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, now()) \
             ON CONFLICT (id) DO UPDATE SET neighbor_discovery_enabled = $1, \
                 neighbor_interval_secs = $2, l3_discovery_enabled = $3, \
                 l3_interval_secs = $4, arp_discovery_enabled = $5, \
                 arp_interval_secs = $6, routing_discovery_enabled = $7, \
                 routing_interval_secs = $8, media_discovery_enabled = $9, \
                 media_interval_secs = $10, fdb_discovery_enabled = $11, \
                 fdb_interval_secs = $12, updated_at = now()",
        )
        .bind(s.neighbors_enabled)
        .bind(i32::try_from(s.neighbors_interval_secs).unwrap_or(i32::MAX))
        .bind(s.l3_enabled)
        .bind(i32::try_from(s.l3_interval_secs).unwrap_or(i32::MAX))
        .bind(s.arp_enabled)
        .bind(i32::try_from(s.arp_interval_secs).unwrap_or(i32::MAX))
        .bind(s.routing_enabled)
        .bind(i32::try_from(s.routing_interval_secs).unwrap_or(i32::MAX))
        .bind(s.media_enabled)
        .bind(i32::try_from(s.media_interval_secs).unwrap_or(i32::MAX))
        .bind(s.fdb_enabled)
        .bind(i32::try_from(s.fdb_interval_secs).unwrap_or(i32::MAX))
        .execute(db)
        .await?;
        Ok(())
    }

    /// The most addresses one discovery sweep may carry (ADR-219), read when a sweep, an import or
    /// an import preview arrives.
    ///
    /// Falls back to [`DEFAULT_DISCOVERY_MAX_TARGETS`] on a read failure, and mid-upgrade before
    /// migration 0158 has run — the limit that was compiled in until then, so a database blip
    /// neither widens nor narrows what an operator may sweep.
    pub async fn get_discovery_max_targets(&self) -> u32 {
        let Ok(Some(row)) =
            sqlx::query("SELECT discovery_max_targets FROM app_settings WHERE id = TRUE")
                .fetch_optional(&self.pool)
                .await
        else {
            return DEFAULT_DISCOVERY_MAX_TARGETS;
        };
        row.try_get::<i32, _>("discovery_max_targets")
            .ok()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(DEFAULT_DISCOVERY_MAX_TARGETS)
    }

    /// Write the sweep limit, upserting the singleton row; only through [`Self::set_discovery_settings`].
    /// The API edge validates the bounds ([`discovery_max_targets_in_bounds`]); the table `CHECK`
    /// is the backstop.
    async fn write_discovery_max_targets(
        db: impl sqlx::PgExecutor<'_>,
        n: u32,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, discovery_max_targets, updated_at) \
             VALUES (TRUE, $1, now()) \
             ON CONFLICT (id) DO UPDATE SET discovery_max_targets = $1, updated_at = now()",
        )
        .bind(i32::try_from(n).unwrap_or(i32::MAX))
        .execute(db)
        .await?;
        Ok(())
    }

    /// The global Cisco Meraki polling kill switch (safeguard). Defaults to `true` (enabled) if the
    /// row is somehow absent or on any read error, so a transient DB blip never silently pauses
    /// monitoring — the operator's explicit `false` is the only thing that halts polling.
    pub async fn get_meraki_polling_enabled(&self) -> bool {
        sqlx::query("SELECT meraki_polling_enabled FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.try_get::<bool, _>("meraki_polling_enabled").ok())
            .unwrap_or(true)
    }

    /// Set the global Meraki polling kill switch, upserting the singleton row.
    pub async fn set_meraki_polling_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, meraki_polling_enabled, updated_at) \
             VALUES (TRUE, $1, now()) \
             ON CONFLICT (id) DO UPDATE SET meraki_polling_enabled = $1, updated_at = now()",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The address operators open the WebUI at, for links in notifications (ADR-260). `None` when
    /// no one has set it — and on a read error, which costs one notification its link rather than
    /// pointing it somewhere the operator never said.
    pub async fn get_webui_url(&self) -> Option<String> {
        sqlx::query("SELECT webui_url FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.try_get::<Option<String>, _>("webui_url").ok())
            .flatten()
    }

    /// Set (or, with `None`, clear) the WebUI address, upserting the singleton row. The caller has
    /// already normalized it.
    pub async fn set_webui_url(&self, url: Option<&str>) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, webui_url, updated_at) \
             VALUES (TRUE, $1, now()) \
             ON CONFLICT (id) DO UPDATE SET webui_url = $1, updated_at = now()",
        )
        .bind(url)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether this deployment serves the public board to anonymous visitors (ADR-123 decision 1).
    ///
    /// Reads **fail-closed**: a missing row, an unreadable value or any error reports `false`.
    /// That is the opposite direction from [`Self::get_meraki_polling_enabled`] and the same one
    /// `upgrade`'s switch chose, for the same reason — a database core cannot read is not
    /// a reason to keep authentication switched off. The cost of being wrong here is strangers
    /// reading the fleet; the cost of being wrong the other way is a dashboard that needs a retry.
    pub async fn get_public_dashboard_enabled(&self) -> bool {
        sqlx::query("SELECT public_dashboard_enabled FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.try_get::<bool, _>("public_dashboard_enabled").ok())
            .unwrap_or(false)
    }

    /// Set the public-dashboard switch, upserting the singleton row.
    pub async fn set_public_dashboard_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, public_dashboard_enabled, updated_at) \
             VALUES (TRUE, $1, now()) \
             ON CONFLICT (id) DO UPDATE SET public_dashboard_enabled = $1, updated_at = now()",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The sFlow switch as the operator last set it (ADR-278). `false` when the row is absent or
    /// cannot be read — the composition's own default is the closed state, so that is the answer
    /// that matches what an untouched deployment runs.
    pub async fn get_sflow_enabled(&self) -> bool {
        sqlx::query("SELECT sflow_enabled FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.try_get::<bool, _>("sflow_enabled").ok())
            .unwrap_or(false)
    }

    /// Record the sFlow switch, upserting the singleton row.
    pub async fn set_sflow_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, sflow_enabled, updated_at) \
             VALUES (TRUE, $1, now()) \
             ON CONFLICT (id) DO UPDATE SET sflow_enabled = $1, updated_at = now()",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The NetFlow switch as the operator last set it (ADR-278 Inc.2). `false` when the row is
    /// absent or cannot be read, which is the column default the seeder's row starts with
    /// (migration `0199`): a row seeded now belongs to a fresh install, which starts closed. An
    /// existing deployment's row was set on by migration `0198`.
    pub async fn get_netflow_enabled(&self) -> bool {
        sqlx::query("SELECT netflow_enabled FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.try_get::<bool, _>("netflow_enabled").ok())
            .unwrap_or(false)
    }

    /// Record the NetFlow switch, upserting the singleton row. An operator's choice settles the
    /// question a fresh install left open, so the pending close goes with it.
    pub async fn set_netflow_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO app_settings (id, netflow_enabled, netflow_close_pending, updated_at) \
             VALUES (TRUE, $1, FALSE, now()) \
             ON CONFLICT (id) DO UPDATE SET netflow_enabled = $1, netflow_close_pending = FALSE, \
             updated_at = now()",
        )
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether a fresh install still owes the one close of NetFlow it starts with (ADR-278 Inc.2
    /// decision 9). A read that fails answers `false`: the loop asks again on its next tick.
    pub async fn netflow_close_pending(&self) -> bool {
        sqlx::query("SELECT netflow_close_pending FROM app_settings WHERE id = TRUE")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .and_then(|r| r.try_get::<bool, _>("netflow_close_pending").ok())
            .unwrap_or(false)
    }

    /// Take the pending close, in one statement: `true` for exactly one caller however many cores
    /// ask at once, which is what lets every core run the loop that asks.
    pub async fn claim_netflow_close(&self) -> anyhow::Result<bool> {
        let row = sqlx::query(
            "UPDATE app_settings SET netflow_close_pending = FALSE \
             WHERE id = TRUE AND netflow_close_pending RETURNING id",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// Put a claimed close back, when the hand-off it was claimed for did not happen.
    pub async fn restore_netflow_close(&self) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE app_settings SET netflow_close_pending = TRUE \
             WHERE id = TRUE AND NOT netflow_enabled",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgtest;

    /// Seeding twice writes the defaults once and never overwrites what an operator changed.
    ///
    /// Boot runs the seeder on every start, so "it does not undo yesterday's edit" is a property of
    /// every restart rather than of the first one.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn seeding_never_overwrites_a_value_an_operator_changed(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        repo.seed_app_settings(30, 7).await.expect("first seed");
        assert_eq!(repo.get_default_poll_interval().await.expect("read"), 30);
        assert_eq!(pgtest::rows(&pool, "app_settings").await, 1);

        repo.set_default_poll_interval(90).await.expect("operator");
        repo.seed_app_settings(30, 7).await.expect("second seed");
        assert_eq!(
            repo.get_default_poll_interval().await.expect("read"),
            90,
            "a restart reset the operator's poll interval to the default"
        );
        assert_eq!(pgtest::rows(&pool, "app_settings").await, 1);
    }

    /// A fresh install (ADR-278 Inc.2): the seeder still writes the row with the values it was
    /// handed, and that row starts with NetFlow off and one close pending. Migration 0198 used to
    /// insert the row itself, which left the seeder nothing to write, so a fresh install kept the
    /// column defaults instead of its environment's poll interval and flow retention.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_fresh_install_is_seeded_and_starts_with_netflow_closed(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool.clone());
        assert_eq!(
            pgtest::rows(&pool, "app_settings").await,
            0,
            "a migration wrote the settings row before the seeder could"
        );
        repo.seed_app_settings(45, 9).await.expect("seed");
        assert_eq!(repo.get_default_poll_interval().await.expect("read"), 45);
        assert_eq!(repo.get_retention_settings().await.flow_days, 9);
        assert!(
            !repo.get_netflow_enabled().await,
            "a fresh install started with NetFlow on"
        );
        assert!(
            repo.netflow_close_pending().await,
            "a fresh install owed no NetFlow close"
        );
    }

    /// Every retention window round-trips, including the one added after the first release.
    /// ADR-144: the five-minute default reaches a new installation and nothing else.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_new_installation_polls_every_five_minutes_and_an_existing_one_keeps_its_interval(
        pool: sqlx::PgPool,
    ) {
        let repo = pgtest::repo(pool.clone());
        repo.seed_app_settings(DEFAULT_POLL_INTERVAL_SECS, 7)
            .await
            .expect("first boot");
        assert_eq!(repo.get_default_poll_interval().await.expect("read"), 300);

        // A deployment that was polling every thirty seconds before the upgrade.
        repo.set_default_poll_interval(30).await.expect("stored");
        repo.seed_app_settings(DEFAULT_POLL_INTERVAL_SECS, 7)
            .await
            .expect("boot after the upgrade");
        assert_eq!(
            repo.get_default_poll_interval().await.expect("read"),
            30,
            "an upgrade must not change the interval a deployment already runs at"
        );

        // Migration 0117: the column's own default agrees with the compiled one.
        let column_default: Option<String> = sqlx::query_scalar(
            "SELECT column_default FROM information_schema.columns \
             WHERE table_name = 'app_settings' AND column_name = 'default_poll_interval_secs'",
        )
        .fetch_one(&pool)
        .await
        .expect("column default");
        assert_eq!(column_default.as_deref(), Some("300"));
    }

    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_retention_windows_round_trip(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool);
        repo.seed_app_settings(30, 7).await.expect("seed");
        let want = crate::repo::retention_settings::RetentionSettings {
            alert_linked_days: 45,
            unmatched_event_hours: 12,
            report_run_days: 60,
            flow_days: 3,
            diagnostic_days: 21,
        };
        repo.set_retention_settings(&want).await.expect("write");
        assert_eq!(repo.get_retention_settings().await, want);
    }

    /// Every adjacency switch and interval round-trips — all twelve of them.
    ///
    /// Twelve fields written by one statement: a bind in the wrong position is not a compile error and
    /// would silently swap two switches, which is how an opt-in walk turns itself on.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn every_adjacency_switch_round_trips_in_its_own_column(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool);
        repo.seed_app_settings(30, 7).await.expect("seed");
        let want = crate::repo::adjacency_settings::AdjacencySettings {
            neighbors_enabled: true,
            // Distinct values inside the 300..=86400 each column is CHECKed into, so a bind in
            // the wrong position swaps two numbers this test can tell apart.
            neighbors_interval_secs: 600,
            l3_enabled: false,
            l3_interval_secs: 900,
            arp_enabled: true,
            arp_interval_secs: 1200,
            routing_enabled: false,
            routing_interval_secs: 1500,
            media_enabled: true,
            media_interval_secs: 1800,
            fdb_enabled: false,
            fdb_interval_secs: 2100,
        };
        repo.set_adjacency_settings(&want).await.expect("write");
        assert_eq!(repo.get_adjacency_settings().await, want);
    }

    /// The sweep limit starts at the compiled default and round-trips (ADR-219).
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_discovery_sweep_limit_round_trips(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool);
        repo.seed_app_settings(30, 7).await.expect("seed");
        assert_eq!(
            repo.get_discovery_max_targets().await,
            super::DEFAULT_DISCOVERY_MAX_TARGETS,
            "migration 0158's column default and the compiled one must agree"
        );
        let walks = repo.get_adjacency_settings().await;
        repo.set_discovery_settings(&walks, Some(65_536))
            .await
            .expect("write");
        assert_eq!(repo.get_discovery_max_targets().await, 65_536);
        assert!(
            repo.set_discovery_settings(&walks, Some(65_537))
                .await
                .is_err(),
            "the CHECK is the backstop past a /16"
        );
    }

    /// The discovery card's save is one transaction (ADR-219): a sweep limit the table refuses
    /// leaves the walks' settings exactly as they were, and an accepted one lands with them.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_discovery_save_lands_whole_or_not_at_all(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool);
        repo.seed_app_settings(30, 7).await.expect("seed");
        let before = repo.get_adjacency_settings().await;
        let mut next = before;
        next.neighbors_enabled = !before.neighbors_enabled;
        assert!(
            repo.set_discovery_settings(&next, Some(65_537))
                .await
                .is_err(),
            "the CHECK refuses the limit"
        );
        assert_eq!(
            repo.get_adjacency_settings().await,
            before,
            "and nothing else landed"
        );
        assert_eq!(
            repo.get_discovery_max_targets().await,
            super::DEFAULT_DISCOVERY_MAX_TARGETS
        );

        repo.set_discovery_settings(&next, Some(8192))
            .await
            .expect("write");
        assert_eq!(repo.get_adjacency_settings().await, next);
        assert_eq!(repo.get_discovery_max_targets().await, 8192);
        repo.set_discovery_settings(&before, None)
            .await
            .expect("write");
        assert_eq!(
            repo.get_discovery_max_targets().await,
            8192,
            "absent leaves it alone"
        );
    }

    /// The Meraki polling switch defaults on and can be turned off and back on.
    #[sqlx::test(migrator = "crate::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn the_meraki_switch_moves_in_both_directions(pool: sqlx::PgPool) {
        let repo = pgtest::repo(pool);
        repo.seed_app_settings(30, 7).await.expect("seed");
        assert!(repo.get_meraki_polling_enabled().await);
        repo.set_meraki_polling_enabled(false).await.expect("off");
        assert!(!repo.get_meraki_polling_enabled().await);
        repo.set_meraki_polling_enabled(true).await.expect("on");
        assert!(repo.get_meraki_polling_enabled().await);
    }
}
