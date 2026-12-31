// SPDX-License-Identifier: AGPL-3.0-only
//! What the cloud services answer, for a problem report (ADR-299 decision 14).
//!
//! These readers are written from published specifications, so a report has to show where a real
//! answer differs from one. `yagra-transport` reads one page of each thing and keeps its shape:
//! field names, types and counts, and the values of a few fields that are states or measurements.
//!
//! 🚨 **An organization goes in by its place in the list, not by its name or an id**, and nothing
//! else here may name one either.

use serde::Serialize;
use yagra_base::device_import::sync::SyncFailure;
use yagra_cloud::collect::CollectFailure;
use yagra_cloud::CloudOrg;
use yagra_common::cloud::CloudProvider;
use yagra_ops::support_bundle::{BundleBuilder, BundleError, NoticeKind};
use yagra_transport::ReadShape;

/// The file they are in.
const PATH: &str = "cloud/organizations.json";
/// Organizations that are asked. Each is up to five requests of its hourly allowance.
const ASKED: usize = 5;

#[derive(Debug, Serialize)]
pub(super) struct Organization {
    /// Its place in this file, from 1.
    number: usize,
    provider: CloudProvider,
    api_host: String,
    enabled: bool,
    interval_secs: u32,
    import_devices: bool,
    devices_listed: u32,
    devices_monitored: u32,
    devices_missing: u32,
    slowed_to_secs: Option<u32>,
    last_sync_ok: Option<bool>,
    last_sync_error: Option<SyncFailure>,
    collect_failure: Option<CollectFailure>,
    /// Why nothing was asked, or why asking could not start.
    #[serde(skip_serializing_if = "Option::is_none")]
    not_asked: Option<&'static str>,
    reads: Vec<ReadShape>,
}

pub(super) async fn add(
    b: &mut BundleBuilder,
    admin: &super::AdminState,
) -> Result<(), BundleError> {
    match organizations(admin).await {
        Ok(orgs) if orgs.is_empty() => {}
        Ok(orgs) => {
            if orgs.iter().any(|o| o.not_asked == Some(TOO_MANY)) {
                b.notice(NoticeKind::Truncated, PATH);
            }
            b.add_json(
                PATH,
                "What each cloud organization's service answered: field names, types, counts and \
                 the range of the measurements. No name, address, MAC, serial number or id",
                &orgs,
            )?;
        }
        Err(e) => {
            tracing::warn!(error = %e, "support bundle: cloud organizations unavailable");
            b.unreadable(PATH, "PostgreSQL was not readable");
        }
    }
    Ok(())
}

const TOO_MANY: &str = "only the first organizations are asked";

pub(super) async fn organizations(admin: &super::AdminState) -> anyhow::Result<Vec<Organization>> {
    let orgs = admin.cloud_orgs.list().await?;
    if orgs.is_empty() {
        return Ok(Vec::new());
    }
    let counts = admin.cloud_inventory.counts().await?;
    let mut asked = 0;
    let asking = orgs.into_iter().enumerate().map(|(i, org)| {
        let skip = if !org.enabled {
            Some("the organization is disabled")
        } else if asked >= ASKED {
            Some(TOO_MANY)
        } else {
            asked += 1;
            None
        };
        let count = counts.get(&org.id).copied().unwrap_or_default();
        async move {
            let (reads, not_asked) = match skip {
                Some(why) => (Vec::new(), Some(why)),
                None => match ask(admin, &org).await {
                    Ok(reads) => (reads, None),
                    Err(why) => (Vec::new(), Some(why)),
                },
            };
            Organization {
                number: i + 1,
                provider: org.provider,
                api_host: org.api_host,
                enabled: org.enabled,
                interval_secs: org.interval_secs,
                import_devices: org.import_devices,
                devices_listed: count.seen,
                devices_monitored: count.monitored,
                devices_missing: count.missing,
                slowed_to_secs: admin.cloud_sync.slowed_to(org.id),
                last_sync_ok: org.last_sync_ok,
                last_sync_error: org.last_sync_error,
                collect_failure: org.collect_failure,
                not_asked,
                reads,
            }
        }
    });
    Ok(futures::future::join_all(asking).await)
}

async fn ask(admin: &super::AdminState, org: &CloudOrg) -> Result<Vec<ReadShape>, &'static str> {
    let token = yagra_cloud::open_saved_token(&admin.creds, org.credential_id, org.provider)
        .await
        .map_err(|_| "the saved token could not be opened")?;
    admin
        .cloud_sync
        .directory()
        .shapes(org, &token)
        .await
        .map_err(|e| e.token())
}
