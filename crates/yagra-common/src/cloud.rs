// SPDX-License-Identifier: AGPL-3.0-only
//! Cloud-managed devices (ADR-299): the vocabulary every service shares, and what differs between
//! services — kept in [`CloudProvider`], so a second one is a variant here and a reader in
//! `yagra-transport`.
//!
//! Cisco Meraki is not one of these. It has its own node kind and its own tables, from before this
//! existed (ADR-299 decision 2).

use serde::{Deserialize, Serialize};

/// A cloud service Yagra reads devices from. Stored in `cloud_orgs.provider` as the
/// snake_case token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloudProvider {
    /// Juniper Mist.
    Mist,
}

/// One of a service's API hosts. A token works on the one its organization lives in, and only there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudRegion {
    pub host: &'static str,
    pub name: &'static str,
}

const fn region(host: &'static str, name: &'static str) -> CloudRegion {
    CloudRegion { host, name }
}

/// Mist's API hosts, as its published specification lists them (2611.1.5).
const MIST_REGIONS: &[CloudRegion] = &[
    region("api.mist.com", "Global 01"),
    region("api.gc1.mist.com", "Global 02"),
    region("api.ac2.mist.com", "Global 03"),
    region("api.gc2.mist.com", "Global 04"),
    region("api.gc4.mist.com", "Global 05"),
    region("api.eu.mist.com", "EMEA 01"),
    region("api.gc3.mist.com", "EMEA 02"),
    region("api.ac6.mist.com", "EMEA 03"),
    region("api.gc6.mist.com", "EMEA 04"),
    region("api.ac5.mist.com", "APAC 01"),
    region("api.gc5.mist.com", "APAC 02"),
    region("api.gc7.mist.com", "APAC 03"),
];

impl CloudProvider {
    pub const ALL: &'static [Self] = &[Self::Mist];

    /// The stored and published token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mist => "mist",
        }
    }

    /// The provider a token names, or `None` for one this build does not know.
    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.as_str() == s)
    }

    /// The service's own name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mist => "Juniper Mist",
        }
    }

    /// The vendor a node imported from it carries.
    #[must_use]
    pub const fn vendor(self) -> &'static str {
        match self {
            Self::Mist => "Juniper",
        }
    }

    /// The hosts its API answers on — the whole allow-list: an organization stores one of these and
    /// nothing else, and the reader checks it again before a token is sent.
    #[must_use]
    pub const fn regions(self) -> &'static [CloudRegion] {
        match self {
            Self::Mist => MIST_REGIONS,
        }
    }

    /// Whether `host` is one of the service's API hosts, compared whole.
    #[must_use]
    pub fn is_api_host(self, host: &str) -> bool {
        self.regions().iter().any(|r| r.host == host)
    }
}

/// What a cloud-managed device is. The service's own word is kept beside it, because one this build
/// does not know is still a device in the listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloudDeviceKind {
    AccessPoint,
    Switch,
    Gateway,
}

impl CloudDeviceKind {
    pub const ALL: &'static [Self] = &[Self::AccessPoint, Self::Switch, Self::Gateway];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AccessPoint => "access_point",
            Self::Switch => "switch",
            Self::Gateway => "gateway",
        }
    }

    #[must_use]
    pub fn from_token(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.as_str() == s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_serde_agree() {
        for &p in CloudProvider::ALL {
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
            assert_eq!(CloudProvider::from_token(p.as_str()), Some(p));
        }
        for &k in CloudDeviceKind::ALL {
            assert_eq!(serde_json::to_value(k).unwrap(), k.as_str());
            assert_eq!(CloudDeviceKind::from_token(k.as_str()), Some(k));
        }
        assert_eq!(CloudProvider::from_token("meraki"), None);
        assert_eq!(CloudDeviceKind::from_token("mxedge"), None);
    }

    /// The host is compared whole, so neither a look-alike nor another host of the vendor passes.
    #[test]
    fn only_a_listed_host_is_an_api_host() {
        let mist = CloudProvider::Mist;
        assert!(mist.is_api_host("api.mist.com"));
        assert!(mist.is_api_host("api.gc7.mist.com"));
        for other in [
            "",
            "mist.com",
            "manage.mist.com",
            "api.mist.com.example.com",
            "xapi.mist.com",
            "api.mist.com:443",
            "API.MIST.COM",
        ] {
            assert!(!mist.is_api_host(other), "{other}");
        }
        for &p in CloudProvider::ALL {
            let hosts: std::collections::BTreeSet<_> = p.regions().iter().map(|r| r.host).collect();
            assert_eq!(hosts.len(), p.regions().len(), "{p:?} lists a host twice");
        }
    }
}
