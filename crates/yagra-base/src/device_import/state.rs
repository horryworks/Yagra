// SPDX-License-Identifier: AGPL-3.0-only
//! What a device an integration lists is, read from what is known about it (ADR-164 decision 3,
//! shared since ADR-299).

use std::net::IpAddr;

/// Parse an address a cloud service reported, keeping it only if it can identify a device.
///
/// The unspecified address is dropped: the importer writes `0.0.0.0` on a node that has none, and
/// feeding that to the IP-range match would file every address-less device into whichever folder
/// happens to hold `0.0.0.0/0`.
#[must_use]
pub fn usable_address(text: &str) -> Option<IpAddr> {
    let addr: IpAddr = text.trim().parse().ok()?;
    (!addr.is_unspecified()).then_some(addr)
}

/// What a device's row is shown as: read from the facts the inventory keeps about it (ADR-164
/// decision 3), never stored. Serialized as the snake_case token.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
// The published name is the one API clients already have; the wire is what they read.
#[schema(as = MerakiDeviceState)]
pub enum DeviceState {
    /// It has a node, and the service still lists it.
    Monitored,
    /// The service lists it, it has been online, and it has never been a node here.
    New,
    /// The service lists it and has never reported it online — registered, not yet connected.
    NeverOnline,
    /// It was a node here and an operator deleted that node. Automatic import leaves it alone.
    Deleted,
    /// It has a node, and the service no longer lists it. The node and its alerts are left as they are:
    /// a device missing from a listing is not evidence that it recovered (ADR-156 decision 3).
    Missing,
}

#[cfg(any(test, feature = "test-util"))]
impl DeviceState {
    /// Every state. Test-only: the state is never stored, so production has no token to parse and
    /// nothing to iterate — serde is the only spelling, and a test pins what it produces.
    pub const ALL: [Self; 5] = [
        Self::Monitored,
        Self::New,
        Self::NeverOnline,
        Self::Deleted,
        Self::Missing,
    ];
}

/// The four facts a device's state is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceFacts {
    pub has_node: bool,
    pub missing: bool,
    pub was_imported: bool,
    pub seen_online: bool,
}

/// The one reading of a device's state, shared by an integration's device list and its counts.
///
/// `None` means the row is not shown at all: the service no longer lists the device and nothing here
/// depends on it. The row is kept — if the device comes back, what was known about it still is.
///
/// Order matters and is the point: having a node outranks everything, because a monitored device
/// that has gone missing is the one case an operator has to be told about.
#[must_use]
pub fn classify(f: DeviceFacts) -> Option<DeviceState> {
    match (f.has_node, f.missing) {
        (true, true) => Some(DeviceState::Missing),
        (true, false) => Some(DeviceState::Monitored),
        (false, true) => None,
        (false, false) if f.was_imported => Some(DeviceState::Deleted),
        (false, false) if !f.seen_online => Some(DeviceState::NeverOnline),
        (false, false) => Some(DeviceState::New),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_of_a_device_is_read_in_one_order() {
        let f = |has_node, missing, was_imported, seen_online| DeviceFacts {
            has_node,
            missing,
            was_imported,
            seen_online,
        };
        use DeviceState::*;
        // A node outranks everything, including having gone missing.
        assert_eq!(classify(f(true, false, true, true)), Some(Monitored));
        assert_eq!(classify(f(true, true, true, true)), Some(Missing));
        // A node imported before the table existed has no imported_at for one sync; still a node.
        assert_eq!(classify(f(true, false, false, false)), Some(Monitored));
        // No node: deleted outranks the online history, because it is the operator's decision.
        assert_eq!(classify(f(false, false, true, true)), Some(Deleted));
        assert_eq!(classify(f(false, false, true, false)), Some(Deleted));
        assert_eq!(classify(f(false, false, false, false)), Some(NeverOnline));
        assert_eq!(classify(f(false, false, false, true)), Some(New));
        // No longer listed, with nothing here depending on it: not shown.
        assert_eq!(classify(f(false, true, false, true)), None);
        assert_eq!(classify(f(false, true, true, true)), None);
    }

    /// The five tokens are what the WebUI builds its label keys from and what an API client
    /// filters on, so they are pinned by value: renaming a variant must fail here, not there.
    #[test]
    fn every_state_is_published_under_a_pinned_token() {
        let tokens: Vec<String> = DeviceState::ALL
            .iter()
            .map(|s| serde_json::to_value(s).expect("serialize"))
            .map(|v| v.as_str().expect("a string").to_owned())
            .collect();
        assert_eq!(
            tokens,
            ["monitored", "new", "never_online", "deleted", "missing"]
        );
        for (s, token) in DeviceState::ALL.iter().zip(&tokens) {
            let back: DeviceState =
                serde_json::from_value(serde_json::Value::String(token.clone())).expect("parse");
            assert_eq!(back, *s);
        }
    }

    #[test]
    fn an_unusable_address_is_no_address() {
        assert_eq!(usable_address("10.1.2.3"), "10.1.2.3".parse().ok());
        assert_eq!(usable_address(" 2001:db8::1 "), "2001:db8::1".parse().ok());
        // What the importer writes on a node with no address — never a match key.
        assert_eq!(usable_address("0.0.0.0"), None);
        assert_eq!(usable_address("::"), None);
        assert_eq!(usable_address(""), None);
        assert_eq!(usable_address("not an address"), None);
    }
}
