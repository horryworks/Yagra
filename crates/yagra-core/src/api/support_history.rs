// SPDX-License-Identifier: AGPL-3.0-only
//! What happened to the alerts, the notifications, config backup and upgrades, for a support
//! bundle (ADR-297 decision 8).
//!
//! The rest of the bundle says how the system stands now; a report is mostly about something that
//! has already passed. A file of events covers the bundle's own window, stops at a row limit and says
//! so when it did; the others say how something stands now. Each is collected on its own: one that
//! cannot be read costs only itself.
//!
//! ⚠️ A channel goes in as its name and its kind. Where a notification was sent (a webhook's host,
//! the people an email went to) is left out of the delivery rows too.

use super::ApiState;
use crate::alerts::notification_log::DeliveryRow;
use chrono::{DateTime, Utc};
use yagra_base::config_backup::{Attempt, BackupOverview, OverviewState};
use yagra_common::mail_mask::mask_mail;
use yagra_ops::support_bundle::{BundleBuilder, BundleError, NoticeKind};

/// Alert transitions carried: the history's own page maximum.
const HISTORY_ROWS: i64 = 1000;
/// Notification deliveries carried: the log's own page maximum.
const DELIVERY_ROWS: i64 = crate::alerts::notification_log::MAX_LIMIT;
/// Nodes carried with their config-backup state, and login attempts carried.
const BACKUP_ROWS: usize = 2000;

/// Say that `path` stops at its limit, when it does.
fn say_if_cut(b: &mut BundleBuilder, path: &str, rows: usize, limit: usize) {
    if rows >= limit {
        b.notice(NoticeKind::Truncated, path);
    }
}

pub(super) async fn add(
    b: &mut BundleBuilder,
    st: &ApiState,
    admin: &super::AdminState,
    since: DateTime<Utc>,
) -> Result<(), BundleError> {
    add_alerts(b, st, admin, since).await?;
    add_config_backup(b, admin, since).await?;
    add_meraki(b, admin).await?;
    add_upgrade(b, st, admin).await
}

/// Why a Meraki node has no state: whether its organization is collected, when it last answered,
/// and which of its reads fail. Left out of a deployment without Meraki.
async fn add_meraki(b: &mut BundleBuilder, admin: &super::AdminState) -> Result<(), BundleError> {
    const ORGS: &str = "health/meraki.json";
    match super::meraki::org_views(admin).await {
        Ok(orgs) if orgs.is_empty() => Ok(()),
        Ok(orgs) => b.add_json(
            ORGS,
            "Each Meraki organization: whether it is collected, when its inventory was last read, \
             and which reads the Dashboard is not answering",
            &orgs,
        ),
        // Logged where it failed.
        Err(_) => {
            b.unreadable(ORGS, "PostgreSQL was not readable");
            Ok(())
        }
    }
}

async fn add_alerts(
    b: &mut BundleBuilder,
    st: &ApiState,
    admin: &super::AdminState,
    since: DateTime<Utc>,
) -> Result<(), BundleError> {
    const HISTORY: &str = "alerts/history.json";
    match st.history.as_ref() {
        None => b.omit(HISTORY, "this core keeps no alert history"),
        Some(store) => {
            let filter = crate::alerts::history::HistoryFilter {
                since: Some(since),
                limit: HISTORY_ROWS,
                ..Default::default()
            };
            match store.search(&filter).await {
                Ok(rows) => {
                    say_if_cut(b, HISTORY, rows.len(), HISTORY_ROWS as usize);
                    b.add_json(
                        HISTORY,
                        "Alerts that fired, cleared or were rolled up in the window, newest first",
                        &rows,
                    )?;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "support bundle: alert history unavailable");
                    b.unreadable(HISTORY, "PostgreSQL was not readable");
                }
            }
        }
    }

    const DELIVERIES: &str = "alerts/deliveries.json";
    let filter = crate::alerts::notification_log::DeliveryFilter {
        since: Some(since),
        limit: DELIVERY_ROWS,
        ..Default::default()
    };
    match admin.deliveries.list(&filter).await {
        Ok(mut rows) => {
            rows.iter_mut().for_each(without_addresses);
            say_if_cut(b, DELIVERIES, rows.len(), DELIVERY_ROWS as usize);
            b.add_json(
                DELIVERIES,
                "Notifications sent or refused in the window, newest first, without their \
                 destination, the service's reply, and any mail address in an error",
                &rows,
            )?;
        }
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: delivery log unavailable");
            b.unreadable(DELIVERIES, "PostgreSQL was not readable");
        }
    }

    const ROUTING: &str = "alerts/routing.json";
    let routing = async {
        anyhow::Ok((
            admin.notifications.list_channels().await?,
            admin.notifications.list_rules().await?,
        ))
    };
    match routing.await {
        Ok((channels, rules)) => {
            let channels: Vec<_> = channels
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "id": c.id,
                        "name": channel_name(&c.name),
                        "kind": c.kind,
                        "enabled": c.enabled,
                        "has_template": c.subject_template.is_some() || c.body_template.is_some(),
                    })
                })
                .collect();
            b.add_json(
                ROUTING,
                "Notification channels by name and kind, and the routing rules in their order",
                &serde_json::json!({ "channels": channels, "rules": rules }),
            )?;
        }
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: notification routing unavailable");
            b.unreadable(ROUTING, "PostgreSQL was not readable");
        }
    }

    const MAINTENANCE: &str = "alerts/maintenance.json";
    match admin.maintenance.list_windows().await {
        Ok(rows) => b.add_json(MAINTENANCE, "Every maintenance window", &rows),
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: maintenance windows unavailable");
            b.unreadable(MAINTENANCE, "PostgreSQL was not readable");
            Ok(())
        }
    }
}

/// Take the recipients out of a delivery. A mail server repeats them in its refusal, and the text a
/// service answers with is its own to fill, so the one is masked and the other is not carried.
fn without_addresses(row: &mut DeliveryRow) {
    row.destination = None;
    row.response = None;
    if let Some(name) = &mut row.channel_name {
        *name = channel_name(name);
    }
    let errors = row.attempt_log.iter_mut().map(|a| &mut a.error);
    for error in errors.chain([&mut row.error]).flatten() {
        *error = mask_mail(error);
    }
}

/// A channel's name, unless somebody named it by where it sends: such a URL can carry the key.
fn channel_name(name: &str) -> String {
    if name.contains("://") {
        "(named by its URL)".to_owned()
    } else {
        mask_mail(name)
    }
}

/// A login is named by its id alone, here and in [`attempt_json`].
fn backup_json(o: &BackupOverview) -> serde_json::Value {
    serde_json::json!({
        "node_id": o.node_id,
        "name": o.name,
        "input": o.config.as_ref().map(|c| c.input),
        "scan_mode": o.config.as_ref().map(|c| c.scan_mode),
        "logins_configured": o.config.as_ref().and_then(|c| c.login_order.as_ref()).map(Vec::len),
        "model": o.config.as_ref().and_then(|c| c.model_override.as_deref()).or(o.platform.model()),
        "login": o.rotation.credential_id,
        "login_confirmed": o.rotation.login_confirmed,
        "pass_started_at": o.rotation.round_started_at,
        "requested_at": o.rotation.requested_at,
        "next_try_at": o.rotation.next_try_at,
        "seen_down": o.rotation.seen_down,
        "address_changed": o.address_changed,
        "fetch_waiting": o.fetch_waiting,
        "auto_save": o.auto_save,
        "last_attempt": o.last.as_ref().map(attempt_json),
        "last_success_at": o.last_success_at,
    })
}

fn attempt_json(a: &Attempt) -> serde_json::Value {
    serde_json::json!({
        "at": a.at,
        "node_id": a.node_id,
        "login": a.credential_id,
        "outcome": a.outcome,
        "protocol": a.input,
        "new_version": a.new_version,
    })
}

async fn add_config_backup(
    b: &mut BundleBuilder,
    admin: &super::AdminState,
    since: DateTime<Utc>,
) -> Result<(), BundleError> {
    const NODES: &str = "config-backup/nodes.json";
    match admin.config_backup.overview(None, OverviewState::On).await {
        Ok(rows) => {
            say_if_cut(b, NODES, rows.len(), BACKUP_ROWS);
            let rows: Vec<_> = rows.iter().take(BACKUP_ROWS).map(backup_json).collect();
            b.add_json(
                NODES,
                "Nodes whose configuration is backed up: the login in use by id, the last attempt \
                 and what they wait for",
                &rows,
            )?;
        }
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: config backup state unavailable");
            b.unreadable(NODES, "PostgreSQL was not readable");
        }
    }

    const ATTEMPTS: &str = "config-backup/attempts.json";
    match admin.config_backup.attempts_since(since).await {
        Ok(rows) => {
            say_if_cut(b, ATTEMPTS, rows.len(), BACKUP_ROWS);
            // Oldest first in the table; the newest are the ones a report is about.
            let rows: Vec<_> = rows
                .iter()
                .rev()
                .take(BACKUP_ROWS)
                .map(attempt_json)
                .collect();
            b.add_json(
                ATTEMPTS,
                "Config backup's login attempts in the window, newest first",
                &rows,
            )
        }
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: config backup attempts unavailable");
            b.unreadable(ATTEMPTS, "PostgreSQL was not readable");
            Ok(())
        }
    }
}

async fn add_upgrade(
    b: &mut BundleBuilder,
    st: &ApiState,
    admin: &super::AdminState,
) -> Result<(), BundleError> {
    const UPGRADE: &str = "health/upgrade.json";
    let Some(upgrade) = st.upgrade.as_ref() else {
        b.omit(UPGRADE, "this core has no upgrade mechanism");
        return Ok(());
    };
    let fleet = yagra_ops::upgrade::poller_builds(&*admin.coordinator);
    match super::upgrade::upgrade_status(upgrade, st.started, &fleet).await {
        Ok(status) => b.add_json(
            UPGRADE,
            "The upgrade screen's own answer: every component's version, the last run and how it \
             ended",
            &status,
        ),
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: upgrade state unavailable");
            b.unreadable(UPGRADE, "the upgrade state could not be read");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::notification_log::{DeliveryAttempt, DeliveryEvent, DeliveryResult};
    use crate::api::tests_support::live_state;

    fn written(b: &BundleBuilder, path: &str) -> serde_json::Value {
        serde_json::from_slice(
            b.bytes_of(path)
                .unwrap_or_else(|| panic!("{path} is missing")),
        )
        .unwrap()
    }

    /// Every file is there on a deployment where nothing has happened yet, and none is a gap.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_quiet_deployment_still_carries_every_file(pool: sqlx::PgPool) {
        let st = live_state(pool).await;
        let admin = st.admin.clone().unwrap();
        let mut b = BundleBuilder::new(1);
        add(&mut b, &st, &admin, Utc::now() - chrono::Duration::hours(1))
            .await
            .unwrap();
        for path in [
            "alerts/deliveries.json",
            "alerts/routing.json",
            "alerts/maintenance.json",
            "config-backup/nodes.json",
            "config-backup/attempts.json",
        ] {
            assert!(b.paths().contains(&path), "{path}: {:?}", b.omissions());
        }
        assert!(b.notices().is_empty());
    }

    /// The channel's address and key are what must never be in the file.
    #[sqlx::test(migrator = "yagra_base::repo::MIGRATIONS")]
    #[ignore = "needs DATABASE_URL"]
    async fn a_channel_goes_in_by_name_and_kind_only(pool: sqlx::PgPool) {
        let st = live_state(pool).await;
        let admin = st.admin.clone().unwrap();
        let token = crate::api::tests_support::token(&st, yagra_common::Role::Admin);
        let (status, v) = crate::api::tests_support::send(
            &st,
            "POST",
            "/api/v1/notification-channels",
            &token,
            Some(serde_json::json!({
                "name": "ops",
                "enabled": true,
                "config": { "kind": "webhook", "url": "http://10.0.0.9/hook" },
            })),
        )
        .await;
        assert!(status.is_success(), "{v}");
        let mut b = BundleBuilder::new(1);
        add(&mut b, &st, &admin, Utc::now() - chrono::Duration::hours(1))
            .await
            .unwrap();
        let routing = written(&b, "alerts/routing.json");
        assert_eq!(routing["channels"][0]["name"], "ops");
        assert_eq!(routing["channels"][0]["kind"], "webhook");
        let text = routing.to_string();
        assert!(!text.contains("10.0.0.9"), "{text}");
    }

    /// A mail server repeats the recipient in its refusal, and the reply is text of its own.
    #[test]
    fn a_delivery_goes_in_without_its_recipients() {
        let refused = "550 <alex@mail.example.net>: no such user";
        let mut row = DeliveryRow {
            id: 1,
            at: "2026-01-01T00:00:00Z".to_owned(),
            channel_id: None,
            channel_name: Some("https://hooks.example.com/services/key".to_owned()),
            channel_kind: None,
            destination: Some("alex@mail.example.net".to_owned()),
            route: None,
            route_rules: Vec::new(),
            event: DeliveryEvent::Test,
            result: DeliveryResult::Failed,
            side: None,
            status: Some(550),
            attempts: 1,
            duration_ms: 5,
            subject: "test".to_owned(),
            check_id: None,
            node_id: None,
            subject_name: None,
            severity: None,
            error: Some(refused.to_owned()),
            response: Some("hi alex".to_owned()),
            attempt_log: vec![DeliveryAttempt {
                at: None,
                duration_ms: 5,
                side: None,
                status: Some(550),
                error: Some(refused.to_owned()),
            }],
        };
        without_addresses(&mut row);
        assert_eq!((&row.destination, &row.response), (&None, &None));
        assert_eq!(row.channel_name.as_deref(), Some("(named by its URL)"));
        let masked = Some("550 <user@example.com>: no such user".to_owned());
        assert_eq!(row.error, masked);
        assert_eq!(row.attempt_log[0].error, masked);
    }

    #[test]
    fn a_file_that_reached_its_limit_says_so() {
        let mut b = BundleBuilder::new(1);
        say_if_cut(&mut b, "a.json", 9, 10);
        assert!(b.notices().is_empty());
        say_if_cut(&mut b, "a.json", 10, 10);
        assert_eq!(b.notices()[0].kind, NoticeKind::Truncated);
    }
}
