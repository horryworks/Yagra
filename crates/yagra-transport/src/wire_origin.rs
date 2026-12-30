// SPDX-License-Identifier: AGPL-3.0-only
//! Where a cloud service's API requests physically go in a lab build (ADR-166, shared since
//! ADR-299).

use crate::TransportError;

fn io(msg: impl Into<String>) -> TransportError {
    TransportError::Io(msg.into())
}

/// Where this process's requests to one cloud service are **physically** sent, when that is not the
/// host each URL names. A lab points it at a fake or recorded service; nothing else sets one.
///
/// Every URL is still built from the organization's stored host and still checked against the
/// service's allow-list, exactly as when no origin is set. Only the scheme, host and port of the
/// request actually sent are replaced, at the one place a request leaves the reader. So the
/// allow-list, the https rule and the region picker keep meaning what they meant.
///
/// 🚨 **A release build has no way to set one.** The only readers of the environment are
/// `meraki_from_env` and `mist_from_env`, which exist only under the `lab-meraki-mock` and
/// `lab-mist-mock` features, and only the lab build script enables those; every other caller passes
/// `None`. The type itself is not gated so the paths it changes are the paths every test run covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireOrigin(reqwest::Url);

impl WireOrigin {
    /// Parse an origin: `http` or `https`, a host, an optional port — and nothing else.
    ///
    /// A path, query, fragment or user name is refused rather than dropped, so a value that meant
    /// something else cannot quietly send requests somewhere half-intended. The error does not
    /// repeat the value: a URL can carry credentials in its user-info.
    pub fn parse(value: &str) -> Result<Self, TransportError> {
        let refused = || io("a wire origin must be a bare http(s)://host[:port]");
        let url = reqwest::Url::parse(value.trim()).map_err(|_| refused())?;
        let bare = matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|h| !h.is_empty())
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none();
        if bare {
            Ok(Self(url))
        } else {
            Err(refused())
        }
    }

    /// Read a setting: unset or blank means "no origin", anything else must [`parse`](Self::parse).
    pub fn from_setting(value: Option<&str>) -> Result<Option<Self>, TransportError> {
        match value.map(str::trim) {
            None | Some("") => Ok(None),
            Some(v) => Self::parse(v).map(Some),
        }
    }

    /// `logical` as it goes on the wire: the same path and query, sent to this origin. The query is
    /// copied as already encoded, never rebuilt, so `networkIds%5B%5D` arrives exactly as the real
    /// service would receive it.
    pub(crate) fn wire(&self, logical: &reqwest::Url) -> reqwest::Url {
        let mut sent = self.0.clone();
        sent.set_path(logical.path());
        sent.set_query(logical.query());
        sent
    }
}

impl std::fmt::Display for WireOrigin {
    /// The origin only — scheme, host and port — which is all [`parse`](Self::parse) admits.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.origin().ascii_serialization())
    }
}

/// The variables a lab build reads. Each is named only inside its feature, so a binary built without
/// it does not even carry the name — which is how "a release build cannot set one" is checked.
#[cfg(any(feature = "lab-meraki-mock", feature = "lab-mist-mock"))]
impl WireOrigin {
    /// Where Meraki Dashboard API requests go, read once at startup (ADR-166).
    #[cfg(feature = "lab-meraki-mock")]
    pub fn meraki_from_env() -> Result<Option<Self>, TransportError> {
        let origin = Self::from_env("YAGRA_MERAKI_MOCK_URL")?;
        if let Some(o) = &origin {
            tracing::warn!(
                origin = %o,
                "lab build: Meraki Dashboard API requests are sent to this origin instead of the \
                 host each URL names (ADR-166)"
            );
        }
        Ok(origin)
    }

    /// Where Mist API requests go, read once at startup (ADR-299 decision 15).
    #[cfg(feature = "lab-mist-mock")]
    pub fn mist_from_env() -> Result<Option<Self>, TransportError> {
        let origin = Self::from_env("YAGRA_MIST_MOCK_URL")?;
        if let Some(o) = &origin {
            tracing::warn!(
                origin = %o,
                "lab build: Mist API requests are sent to this origin instead of the host each URL \
                 names (ADR-299)"
            );
        }
        Ok(origin)
    }

    /// Unset or blank is `None`. A value that is set and malformed is an **error**: the binary
    /// refuses to start rather than send an organization's key somewhere nobody chose.
    fn from_env(name: &str) -> Result<Option<Self>, TransportError> {
        let value = match std::env::var(name) {
            Ok(v) => Some(v),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(io(format!("{name} is not valid UTF-8")));
            }
        };
        Self::from_setting(value.as_deref()).map_err(|e| io(format!("{name}: {e}")))
    }
}
