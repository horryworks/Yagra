// SPDX-License-Identifier: AGPL-3.0-only
//! Cloud-managed devices (ADR-299): the answers every service is read into, and the one place that
//! picks a service's reader. The readers are read-only; each lives in its own module.

use std::time::Duration;

use yagra_common::cloud::{CloudDeviceKind, CloudProvider};
use yagra_common::WlanBand;

use crate::{mist, ReadShape, WireOrigin};

/// Why a read of a service's API failed. Closed, so the reason can be stored and shown: a string
/// would carry whatever the service wrote in its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CloudFetchError {
    /// The session could not be built: the host is not the service's, or the token holds characters
    /// a header cannot carry. Nothing was sent.
    #[error("the organization's region or token cannot be used")]
    Config,
    /// 401/403.
    #[error("the service refused the token ({0})")]
    Auth(u16),
    /// 429. Never retried here: the allowance is by the hour, so the next round is soon enough.
    #[error("the service's request limit is used up")]
    RateLimited,
    /// Any other non-success status, a redirect included.
    #[error("the service answered {0}")]
    Status(u16),
    /// The request did not complete.
    #[error("the service could not be reached")]
    Network,
    /// The answer was not the documented shape, or was larger than any real one.
    #[error("the service answered something that could not be read")]
    Malformed,
    /// The listing did not run to its end, or did not add up to the count the service gave.
    #[error("the listing did not run to its end")]
    Truncated,
}

impl CloudFetchError {
    /// The closed token this failure travels as. Spelled as `yagra-base`'s `SyncFailure` spells the
    /// same failure; `yagra-cloud` holds the two together with a test, since this crate cannot see
    /// that enum.
    #[must_use]
    pub const fn token(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Auth(_) => "auth",
            Self::RateLimited => "rate_limited",
            Self::Status(_) => "upstream",
            Self::Network => "unreachable",
            Self::Malformed => "malformed",
            Self::Truncated => "truncated",
        }
    }

    /// The HTTP status, when the service answered with one that is no success.
    #[must_use]
    pub const fn http_status(self) -> Option<u16> {
        match self {
            Self::Auth(s) | Self::Status(s) => Some(s),
            Self::RateLimited => Some(429),
            Self::Config | Self::Network | Self::Malformed | Self::Truncated => None,
        }
    }

    /// Every variant, for that test.
    pub const ALL: [Self; 7] = [
        Self::Config,
        Self::Auth(401),
        Self::RateLimited,
        Self::Status(500),
        Self::Network,
        Self::Malformed,
        Self::Truncated,
    ];
}

/// An organization a token can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudOrgInfo {
    pub id: String,
    pub name: String,
}

/// How much of its request allowance a token has used in the current window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudUsage {
    pub requests: u32,
    pub limit: u32,
}

/// One site of an organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudSiteInfo {
    pub id: String,
    pub name: String,
}

/// One device an organization owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudListedDevice {
    /// The service's own id for it — the key, since a serial can move between the members of a
    /// stack.
    pub id: String,
    pub name: String,
    pub serial: Option<String>,
    /// Canonical (`yagra_common::mac`).
    pub mac: Option<String>,
    pub model: Option<String>,
    /// `None` for a type this build does not know; [`Self::raw_kind`] says which.
    pub kind: Option<CloudDeviceKind>,
    pub raw_kind: String,
    /// `None` for a device that is not assigned to a site.
    pub site_id: Option<String>,
    /// As reported, unparsed.
    pub address: Option<String>,
    pub connected: bool,
}

/// An organization's sites and devices — a **complete** listing. A read that stopped short is an
/// error, never a shorter one of these, because a device absent from it is recorded as missing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CloudInventory {
    pub sites: Vec<CloudSiteInfo>,
    pub devices: Vec<CloudListedDevice>,
    /// How many requests it took.
    pub requests: u32,
}

/// What a collect reads of one device.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CloudReading {
    /// The key it was asked for by.
    pub key: String,
    /// Whether the service says it is connected. `None` when the service names it nowhere, or says
    /// something about it this build does not know: that is no evidence that it is down.
    pub up: Option<bool>,
    /// `None` for a type this build does not know.
    pub kind: Option<CloudDeviceKind>,
    /// Empty for a device that is not connected, whatever the service still answers about it.
    pub health: CloudHealth,
}

/// A connected device's numbers. One the service did not give, or gave outside its range, is `None`
/// and never zero.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CloudHealth {
    /// Of the busier member, on a pair.
    pub cpu_pct: Option<f64>,
    /// Of the fuller member, on a pair.
    pub mem_pct: Option<f64>,
    /// Wireless clients on an access point.
    pub clients: Option<f64>,
    /// Wireless networks an access point carries.
    pub ssids: Option<f64>,
    pub radios: Vec<CloudRadio>,
}

/// One radio of an access point.
#[derive(Debug, Clone, PartialEq)]
pub struct CloudRadio {
    /// Its row key on the node, as [`WlanBand::slot_base`] numbers them.
    pub slot: u32,
    pub band: WlanBand,
    pub clients: Option<f64>,
    pub channel: Option<u32>,
    pub channel_util_pct: Option<f64>,
    pub non_wifi_util_pct: Option<f64>,
    pub noise_dbm: Option<f64>,
    pub tx_power_dbm: Option<f64>,
}

/// What one collect of an organization brought back.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CloudCollected {
    /// One per device asked for that the service was asked about. One left out by [`Self::failed`]
    /// is absent.
    pub readings: Vec<CloudReading>,
    /// Why the read stopped before its end. What it had read by then is in [`Self::readings`].
    pub failed: Option<CloudFetchError>,
    /// How many requests it took, a failed one included.
    pub requests: u32,
}

/// Which devices of which organization a collect asks about.
#[derive(Clone, Copy)]
pub struct CloudCollectSpec<'a> {
    pub provider: CloudProvider,
    pub host: &'a str,
    pub token: &'a str,
    pub org_id: &'a str,
    /// By canonical MAC, or by the service's id for a device with none.
    pub keys: &'a [&'a str],
    /// How long the whole collect may take.
    pub budget: Duration,
}

/// One service's API, as one token sees it.
#[derive(Clone, Copy)]
pub struct CloudApi<'a> {
    pub provider: CloudProvider,
    /// Checked against the provider's hosts before anything is sent.
    pub host: &'a str,
    pub token: &'a str,
    /// Per request.
    pub timeout: Duration,
    /// Where the requests physically go in a lab build.
    pub wire: Option<&'a WireOrigin>,
}

impl CloudApi<'_> {
    /// The organizations the token names. Empty is an answer: some tokens do not say.
    pub async fn organizations(&self) -> Result<Vec<CloudOrgInfo>, CloudFetchError> {
        match self.provider {
            CloudProvider::Mist => mist::Session::new(self)?.organizations().await,
        }
    }

    /// One organization by its id. `Status(404)` when the token cannot see it.
    pub async fn organization(&self, org_id: &str) -> Result<CloudOrgInfo, CloudFetchError> {
        match self.provider {
            CloudProvider::Mist => mist::Session::new(self)?.organization(org_id).await,
        }
    }

    /// The token's request allowance.
    pub async fn usage(&self) -> Result<CloudUsage, CloudFetchError> {
        match self.provider {
            CloudProvider::Mist => mist::Session::new(self)?.usage().await,
        }
    }

    /// The shape of one page of everything this reads, for a problem report. A read that fails is in
    /// the answer; `Err` is a session that could not be built.
    pub async fn shapes(&self, org_id: &str) -> Result<Vec<ReadShape>, CloudFetchError> {
        match self.provider {
            CloudProvider::Mist => mist::Session::new(self)?.shapes(org_id).await,
        }
    }

    /// Every site and device of an organization, read to the end.
    pub async fn inventory(&self, org_id: &str) -> Result<CloudInventory, CloudFetchError> {
        match self.provider {
            CloudProvider::Mist => mist::Session::new(self)?.inventory(org_id).await,
        }
    }

    /// What an organization's devices are doing. `keys` names the ones asked for, and `budget` is how
    /// long the whole read may take. `Err` is a read that never started.
    pub async fn collect(
        &self,
        org_id: &str,
        keys: &[&str],
        budget: Duration,
    ) -> Result<CloudCollected, CloudFetchError> {
        match self.provider {
            CloudProvider::Mist => {
                let session = mist::Session::new(self)?;
                session.collect(org_id, keys, budget).await
            }
        }
    }
}
