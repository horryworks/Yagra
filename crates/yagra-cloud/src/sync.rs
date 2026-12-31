// SPDX-License-Identifier: AGPL-3.0-only
//! The inventory sync (ADR-299): ask a cloud service what an organization holds, and keep the
//! answer. In core rather than on a poller, for the reason Meraki's is: what it produces is a diff
//! against tables only core reads.
//!
//! It then turns new devices into nodes ([`crate::import`]), when the organization says so.
//!
//! A sync whose listing failed writes its reason and nothing else. "Sync now" is a request on the
//! organization's row, which [`run_sync_loop`] answers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;

use yagra_base::device_import::sync::{RunningSyncs, SyncError, SyncFailure, SyncSchedule};
use yagra_base::secrets::CredentialStore;
use yagra_common::cloud::CloudProvider;
use yagra_transport::{
    CloudApi, CloudFetchError, CloudInventory, CloudOrgInfo, CloudUsage, ReadShape, WireOrigin,
};

use crate::collect::CloudCollects;
use crate::import::{pick_automatic, CloudImporter};
use crate::inventory::{plan_sync, CloudInventoryRepo};
use crate::{open_saved_token, CloudOrg, CloudOrgRepo, SavedTokenError, INTERVAL_SECS};

/// How often the loop looks for an organization that is due.
const TICK: Duration = Duration::from_secs(15);
/// One request's timeout. A page of a thousand devices' statistics is large.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long one organization's listings may take together.
const INVENTORY_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The reason an operator is shown for a failed read.
#[must_use]
pub const fn failure_of(e: CloudFetchError) -> SyncFailure {
    use SyncFailure as F;
    match e {
        CloudFetchError::Config => F::Config,
        CloudFetchError::Auth(_) => F::Auth,
        CloudFetchError::RateLimited => F::RateLimited,
        CloudFetchError::Status(_) => F::Upstream,
        CloudFetchError::Network => F::Unreachable,
        CloudFetchError::Malformed => F::Malformed,
        CloudFetchError::Truncated => F::Truncated,
    }
}

/// Everything core asks a service. The seam a test replaces; production is [`ServiceApi`].
///
/// 🚨 [`inventory`](Self::inventory) is **a complete listing or an error**. A fake that returns a
/// short `Ok` models a bug the real one cannot have.
#[async_trait]
pub trait CloudDirectory: Send + Sync {
    async fn organizations(
        &self,
        provider: CloudProvider,
        host: &str,
        token: &str,
    ) -> Result<Vec<CloudOrgInfo>, CloudFetchError>;

    async fn organization(
        &self,
        provider: CloudProvider,
        host: &str,
        token: &str,
        org_id: &str,
    ) -> Result<CloudOrgInfo, CloudFetchError>;

    async fn inventory(
        &self,
        org: &CloudOrg,
        token: &str,
    ) -> Result<CloudInventory, CloudFetchError>;

    async fn usage(&self, org: &CloudOrg, token: &str) -> Result<CloudUsage, CloudFetchError>;

    /// The shape of what the service answers for `org`, for a problem report.
    async fn shapes(&self, org: &CloudOrg, token: &str) -> Result<Vec<ReadShape>, CloudFetchError>;
}

/// The real services, through `yagra-transport`.
pub struct ServiceApi {
    /// Where Mist requests physically go in a lab build; `None` in every other.
    mist_wire: Option<WireOrigin>,
}

impl ServiceApi {
    #[must_use]
    pub fn new(mist_wire: Option<WireOrigin>) -> Self {
        Self { mist_wire }
    }

    fn api<'a>(&'a self, provider: CloudProvider, host: &'a str, token: &'a str) -> CloudApi<'a> {
        CloudApi {
            provider,
            host,
            token,
            timeout: REQUEST_TIMEOUT,
            wire: match provider {
                CloudProvider::Mist => self.mist_wire.as_ref(),
            },
        }
    }
}

#[async_trait]
impl CloudDirectory for ServiceApi {
    async fn organizations(
        &self,
        provider: CloudProvider,
        host: &str,
        token: &str,
    ) -> Result<Vec<CloudOrgInfo>, CloudFetchError> {
        self.api(provider, host, token).organizations().await
    }

    async fn organization(
        &self,
        provider: CloudProvider,
        host: &str,
        token: &str,
        org_id: &str,
    ) -> Result<CloudOrgInfo, CloudFetchError> {
        self.api(provider, host, token).organization(org_id).await
    }

    async fn inventory(
        &self,
        org: &CloudOrg,
        token: &str,
    ) -> Result<CloudInventory, CloudFetchError> {
        self.api(org.provider, &org.api_host, token)
            .inventory(&org.org_id)
            .await
    }

    async fn usage(&self, org: &CloudOrg, token: &str) -> Result<CloudUsage, CloudFetchError> {
        self.api(org.provider, &org.api_host, token).usage().await
    }

    async fn shapes(&self, org: &CloudOrg, token: &str) -> Result<Vec<ReadShape>, CloudFetchError> {
        self.api(org.provider, &org.api_host, token)
            .shapes(&org.org_id)
            .await
    }
}

/// What one successful sync found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CloudSyncReport {
    pub sites: usize,
    pub devices: usize,
    /// Rows written. Zero is the ordinary answer.
    pub written: u64,
    pub newly_missing: usize,
    pub imported: u32,
    /// Nodes that took a name or an address from the service.
    pub followed: u32,
}

/// The sync, with everything it reaches.
pub struct CloudSync {
    orgs: Arc<CloudOrgRepo>,
    inventory: Arc<CloudInventoryRepo>,
    creds: Arc<CredentialStore>,
    directory: Arc<dyn CloudDirectory>,
    importer: Arc<CloudImporter>,
    collects: Arc<CloudCollects>,
}

impl CloudSync {
    #[must_use]
    pub fn new(
        orgs: Arc<CloudOrgRepo>,
        inventory: Arc<CloudInventoryRepo>,
        creds: Arc<CredentialStore>,
        directory: Arc<dyn CloudDirectory>,
        importer: Arc<CloudImporter>,
        collects: Arc<CloudCollects>,
    ) -> Self {
        Self {
            orgs,
            inventory,
            creds,
            directory,
            importer,
            collects,
        }
    }

    /// This process's one way to ask a service anything, so a fixture that replaces it replaces it
    /// for registration too.
    #[must_use]
    pub fn directory(&self) -> &dyn CloudDirectory {
        self.directory.as_ref()
    }

    /// How often `org` is read, when that is less often than it is set to be.
    #[must_use]
    pub fn slowed_to(&self, org: Uuid) -> Option<u32> {
        self.collects.slowed_to(org)
    }

    /// Read one organization and record how it went.
    pub async fn sync_org(&self, org: &CloudOrg) -> Result<CloudSyncReport, SyncError> {
        let outcome = self.attempt(org).await;
        let label = match &outcome {
            Ok(_) => "ok",
            Err(f) => f.as_str(),
        };
        metrics::counter!(
            "yagra_cloud_syncs_total",
            "provider" => org.provider.as_str(),
            "outcome" => label
        )
        .increment(1);
        match &outcome {
            Ok((r, _)) => tracing::info!(
                org = %org.id, provider = org.provider.as_str(), sites = r.sites,
                devices = r.devices, written = r.written, newly_missing = r.newly_missing,
                imported = r.imported, followed = r.followed,
                "cloud sync: done"
            ),
            Err(f) => tracing::warn!(
                org = %org.id, provider = org.provider.as_str(), reason = f.as_str(),
                "cloud sync: failed"
            ),
        }
        let recorded = outcome.as_ref().map(|(_, usage)| *usage).map_err(|f| *f);
        if let Err(e) = self
            .orgs
            .record_sync(org.id, recorded, org.sync_requested_at)
            .await
        {
            tracing::warn!(org = %org.id, error = %e, "cloud sync: recording the outcome failed");
            return Err(SyncError::Failed(SyncFailure::Internal));
        }
        outcome.map(|(r, _)| r).map_err(SyncError::Failed)
    }

    async fn attempt(
        &self,
        org: &CloudOrg,
    ) -> Result<(CloudSyncReport, Option<CloudUsage>), SyncFailure> {
        let token = open_saved_token(&self.creds, org.credential_id, org.provider)
            .await
            .map_err(|e| {
                match e {
                    SavedTokenError::Unreadable(e) => {
                        tracing::warn!(org = %org.id, error = %e, "cloud sync: opening the token failed");
                    }
                    SavedTokenError::NotFound | SavedTokenError::WrongKind => {}
                }
                SyncFailure::Credential
            })?;
        let listing =
            tokio::time::timeout(INVENTORY_TIMEOUT, self.directory.inventory(org, &token))
                .await
                .map_err(|_| SyncFailure::Timeout)?
                .map_err(failure_of)?;
        self.collects.record_sync_requests(org.id, listing.requests);
        // Shown, and never a reason to fail: the listing is already here.
        let usage = self.directory.usage(org, &token).await.ok();
        let internal = |e: anyhow::Error| {
            tracing::warn!(org = %org.id, error = %e, "cloud sync: keeping the listing failed");
            SyncFailure::Internal
        };
        let stored = self.inventory.stored(org.id).await.map_err(internal)?;
        let bound = self.inventory.bound(org.id).await.map_err(internal)?;
        let plan = plan_sync(&stored, &listing.devices, &bound);
        let applied = self
            .inventory
            .apply(org.id, &listing.sites, &plan)
            .await
            .map_err(internal)?;
        if applied.followed > 0 {
            yagra_base::config_gen::bump();
        }
        let imported = self.import(org.id).await.map_err(internal)?;
        Ok((
            CloudSyncReport {
                sites: listing.sites.len(),
                devices: listing.devices.len(),
                written: applied.rows,
                newly_missing: plan.newly_missing.len(),
                imported,
                followed: applied.followed,
            },
            usage,
        ))
    }

    /// Turn new devices into nodes. Returns how many.
    ///
    /// The organization is read again: the listing may have taken minutes, and what an operator
    /// switched off meanwhile must hold.
    async fn import(&self, id: Uuid) -> anyhow::Result<u32> {
        let Some(org) = self.orgs.get(id).await?.filter(|o| o.enabled) else {
            return Ok(0);
        };
        if !org.import_devices {
            return Ok(0);
        }
        let devices = self.inventory.devices(id).await?;
        let pick = pick_automatic(&devices, &org, Utc::now());
        if pick.address_pending > 0 {
            tracing::info!(
                org = %id, devices = pick.address_pending,
                "cloud import: waiting for the service to report an address"
            );
        }
        let done = self.importer.import(&org, &pick.chosen).await?;
        if done.imported > 0 {
            tracing::info!(
                org = %id, imported = done.imported, filed = ?done.filed, "cloud import: devices became nodes"
            );
        }
        Ok(done.imported)
    }
}

/// Sync every organization that is due, and every one asked for. Leader-only.
///
/// A request does not wait for the back-off a failure starts: asking again is how an operator who
/// has just fixed a token finds out.
pub async fn run_sync_loop(sync: Arc<CloudSync>) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut schedule = SyncSchedule::default();
    let mut running = RunningSyncs::default();
    loop {
        tick.tick().await;
        // One that ended without an answer has written nothing, and is asked again once it backs off.
        for ended in running.reap(&mut schedule, Instant::now()) {
            if ended.requested && !ended.stopped {
                let failed = Err(SyncFailure::Internal);
                if let Ok(Some(org)) = sync.orgs.get(ended.org).await {
                    let _ = sync
                        .orgs
                        .record_sync(org.id, failed, org.sync_requested_at)
                        .await;
                }
            }
        }
        let orgs: Vec<CloudOrg> = match sync.orgs.list().await {
            Ok(orgs) => orgs.into_iter().filter(|o| o.enabled).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "cloud sync: listing organizations failed");
                continue;
            }
        };
        // Pausing or deleting one stops the sync it is in.
        running.stop_unless(&orgs.iter().map(|o| o.id).collect());
        for org in orgs {
            let requested = org.sync_requested_at.is_some();
            let set = org
                .interval_secs
                .clamp(*INTERVAL_SECS.start(), *INTERVAL_SECS.end());
            let every = sync.collects.slowed_to(org.id).unwrap_or(set).max(set);
            let every = Duration::from_secs(u64::from(every));
            if running.contains(org.id)
                || !(requested
                    || schedule.is_due(org.id, every, org.last_sync_at, Utc::now(), Instant::now()))
            {
                continue;
            }
            let sync = sync.clone();
            running.spawn(org.id, requested, async move { sync.sync_org(&org).await });
        }
    }
}

#[cfg(test)]
mod tests;
