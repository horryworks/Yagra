// SPDX-License-Identifier: AGPL-3.0-only
//! What kind of device a node is — a switch, a router, an access point, a server — as opposed to
//! how it is monitored, which is [`NodeKind`] (ADR-284).
//!
//! Decided from signals Yagra already keeps for monitoring, in order of trust, and **never** from a
//! table keyed by model name: the point of the field is that nobody maintains a per-model list.
//! Computed on every read and never stored, so a re-profiled node or a recabled neighbour is
//! reflected at once.
//!
//! Pure over [`DeviceClassFacts`]; the three surfaces that answer the question (the inventory read,
//! the node detail and MCP `get_node_status`) gather the facts and call [`decide`].

use serde::{Deserialize, Serialize};

use crate::meraki::category_for_product_type;
use crate::neighbor::NeighborCapability;
use crate::node_kind::NodeKind;
use crate::profile::ProfileCategory;

/// What kind of device a node is. A closed set: a client may match on it exhaustively.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClass {
    /// An Ethernet switch, layer 2 or layer 3.
    Switch,
    /// A router, including a cellular gateway.
    Router,
    /// A firewall or security appliance.
    Firewall,
    /// A wireless access point.
    WirelessAp,
    /// A wireless LAN controller.
    WirelessController,
    /// A load balancer / application delivery controller.
    LoadBalancer,
    /// A general-purpose computer: a server, a hypervisor host, a workstation.
    Server,
    /// A storage system.
    Storage,
    /// Power equipment: a UPS or a PDU.
    Power,
    /// A printer.
    Printer,
    /// An IP phone.
    Phone,
    /// A camera.
    Camera,
    /// An environmental or IoT sensor.
    Sensor,
    /// A device Yagra has a signal for that is none of the above.
    Other,
}

impl DeviceClass {
    /// Every class, in declaration order.
    pub const ALL: [DeviceClass; 14] = [
        DeviceClass::Switch,
        DeviceClass::Router,
        DeviceClass::Firewall,
        DeviceClass::WirelessAp,
        DeviceClass::WirelessController,
        DeviceClass::LoadBalancer,
        DeviceClass::Server,
        DeviceClass::Storage,
        DeviceClass::Power,
        DeviceClass::Printer,
        DeviceClass::Phone,
        DeviceClass::Camera,
        DeviceClass::Sensor,
        DeviceClass::Other,
    ];

    /// The wire token, as serde writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            DeviceClass::Switch => "switch",
            DeviceClass::Router => "router",
            DeviceClass::Firewall => "firewall",
            DeviceClass::WirelessAp => "wireless_ap",
            DeviceClass::WirelessController => "wireless_controller",
            DeviceClass::LoadBalancer => "load_balancer",
            DeviceClass::Server => "server",
            DeviceClass::Storage => "storage",
            DeviceClass::Power => "power",
            DeviceClass::Printer => "printer",
            DeviceClass::Phone => "phone",
            DeviceClass::Camera => "camera",
            DeviceClass::Sensor => "sensor",
            DeviceClass::Other => "other",
        }
    }
}

/// Which signal decided a node's [`DeviceClass`], so a client can weigh it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClassSource {
    /// A wireless controller lists the node as one of its access points.
    WirelessController,
    /// The product type of the node's Cisco Meraki binding.
    Meraki,
    /// The category of the node's device profile.
    Profile,
    /// What the device advertises about itself over LLDP or CDP, as heard by a neighbour Yagra
    /// monitors. The weakest of the four.
    Neighbor,
}

/// What [`decide`] reads about one node.
#[derive(Debug, Clone, Copy)]
pub struct DeviceClassFacts<'a> {
    /// How the node is monitored.
    pub kind: NodeKind,
    /// The product type of its Meraki binding, when it has one.
    pub meraki_product_type: Option<&'a str>,
    /// The category of its device profile, when it has one.
    pub profile_category: Option<ProfileCategory>,
    /// Every capability neighbours heard the device advertise about itself, in any order.
    pub advertised: &'a [NeighborCapability],
}

/// A node's class and the signal that decided it; `None` when no signal says.
///
/// The signals are tried in order of trust and the first one that answers wins (ADR-284 decision
/// 3): a wireless controller's AP list, a Meraki product type, the profile's category, and last
/// what the device advertised over LLDP/CDP. A URL or DNS monitor is not a device and is never
/// classified.
#[must_use]
pub fn decide(facts: DeviceClassFacts<'_>) -> Option<(DeviceClass, DeviceClassSource)> {
    match facts.kind {
        NodeKind::Url | NodeKind::Dns => return None,
        NodeKind::WirelessAp => {
            return Some((
                DeviceClass::WirelessAp,
                DeviceClassSource::WirelessController,
            ));
        }
        NodeKind::Meraki | NodeKind::Cloud | NodeKind::Device => {}
    }
    if let Some(class) = facts
        .meraki_product_type
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(from_meraki_product_type)
    {
        return Some((class, DeviceClassSource::Meraki));
    }
    if let Some(class) = facts.profile_category.and_then(from_profile_category) {
        return Some((class, DeviceClassSource::Profile));
    }
    from_capabilities(facts.advertised).map(|c| (c, DeviceClassSource::Neighbor))
}

/// A Meraki `productType`. Cameras and sensors have no profile category of their own, so they are
/// read here; every other type goes through the category the import gives it, so the two cannot
/// disagree about what an MX is. A type neither knows is still a Meraki device: `other`.
fn from_meraki_product_type(product_type: &str) -> DeviceClass {
    match product_type.to_ascii_lowercase().as_str() {
        "camera" => DeviceClass::Camera,
        "sensor" => DeviceClass::Sensor,
        _ => from_profile_category(category_for_product_type(product_type))
            .unwrap_or(DeviceClass::Other),
    }
}

/// A profile category, or `None` for the categories that say nothing about the device.
const fn from_profile_category(category: ProfileCategory) -> Option<DeviceClass> {
    Some(match category {
        ProfileCategory::Router => DeviceClass::Router,
        ProfileCategory::L3Switch | ProfileCategory::L2Switch => DeviceClass::Switch,
        ProfileCategory::Firewall => DeviceClass::Firewall,
        ProfileCategory::WirelessController => DeviceClass::WirelessController,
        ProfileCategory::WirelessAp => DeviceClass::WirelessAp,
        ProfileCategory::LoadBalancer => DeviceClass::LoadBalancer,
        ProfileCategory::Server | ProfileCategory::Hypervisor => DeviceClass::Server,
        ProfileCategory::Storage => DeviceClass::Storage,
        ProfileCategory::Power => DeviceClass::Power,
        ProfileCategory::Printer => DeviceClass::Printer,
        ProfileCategory::GenericSnmp
        | ProfileCategory::PingOnly
        | ProfileCategory::UrlCheck
        | ProfileCategory::DnsCheck => return None,
    })
}

/// What LLDP/CDP capabilities say. A bridge that also routes is a switch (ADR-284 decision 7: an L3
/// switch advertises both, and is the common case).
fn from_capabilities(caps: &[NeighborCapability]) -> Option<DeviceClass> {
    use NeighborCapability as C;
    let has = |c: C| caps.contains(&c);
    if caps.is_empty() {
        None
    } else if has(C::WlanAp) {
        Some(DeviceClass::WirelessAp)
    } else if has(C::Phone) {
        Some(DeviceClass::Phone)
    } else if has(C::Bridge) || has(C::Switch) {
        Some(DeviceClass::Switch)
    } else if has(C::Router) {
        Some(DeviceClass::Router)
    } else if caps.iter().all(|c| *c == C::Host) {
        Some(DeviceClass::Server)
    } else {
        Some(DeviceClass::Other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use NeighborCapability as C;

    fn device() -> DeviceClassFacts<'static> {
        DeviceClassFacts {
            kind: NodeKind::Device,
            meraki_product_type: None,
            profile_category: None,
            advertised: &[],
        }
    }

    #[test]
    fn tokens_match_what_serde_writes() {
        for c in DeviceClass::ALL {
            assert_eq!(
                serde_json::to_value(c).unwrap(),
                serde_json::Value::String(c.as_str().to_owned())
            );
        }
    }

    #[test]
    fn no_signal_is_no_class() {
        assert_eq!(decide(device()), None);
        let generic = DeviceClassFacts {
            profile_category: Some(ProfileCategory::GenericSnmp),
            ..device()
        };
        assert_eq!(decide(generic), None, "generic-snmp says nothing");
        let ping = DeviceClassFacts {
            profile_category: Some(ProfileCategory::PingOnly),
            ..device()
        };
        assert_eq!(decide(ping), None, "ping-only says nothing");
    }

    #[test]
    fn a_url_or_dns_monitor_is_never_a_device() {
        for kind in [NodeKind::Url, NodeKind::Dns] {
            let f = DeviceClassFacts {
                kind,
                profile_category: Some(ProfileCategory::Router),
                advertised: &[C::Router],
                ..device()
            };
            assert_eq!(decide(f), None, "{kind:?}");
        }
    }

    #[test]
    fn an_imported_access_point_is_an_access_point_whatever_else_says() {
        let f = DeviceClassFacts {
            kind: NodeKind::WirelessAp,
            profile_category: Some(ProfileCategory::Router),
            advertised: &[C::Bridge],
            ..device()
        };
        assert_eq!(
            decide(f),
            Some((
                DeviceClass::WirelessAp,
                DeviceClassSource::WirelessController
            ))
        );
    }

    #[test]
    fn meraki_product_types() {
        for (pt, want) in [
            ("appliance", DeviceClass::Firewall),
            ("switch", DeviceClass::Switch),
            ("wireless", DeviceClass::WirelessAp),
            ("cellularGateway", DeviceClass::Router),
            ("camera", DeviceClass::Camera),
            ("Sensor", DeviceClass::Sensor),
            ("somethingNew", DeviceClass::Other),
        ] {
            let f = DeviceClassFacts {
                kind: NodeKind::Meraki,
                meraki_product_type: Some(pt),
                // The import gives a camera a generic profile; the product type outranks it.
                profile_category: Some(ProfileCategory::GenericSnmp),
                ..device()
            };
            assert_eq!(decide(f), Some((want, DeviceClassSource::Meraki)), "{pt}");
        }
        let blank = DeviceClassFacts {
            kind: NodeKind::Meraki,
            meraki_product_type: Some("  "),
            ..device()
        };
        assert_eq!(decide(blank), None, "a blank type is no signal");
    }

    #[test]
    fn every_profile_category_has_an_answer() {
        for cat in ProfileCategory::ALL {
            let f = DeviceClassFacts {
                profile_category: Some(cat),
                ..device()
            };
            let want = match cat {
                ProfileCategory::Router => Some(DeviceClass::Router),
                ProfileCategory::L3Switch | ProfileCategory::L2Switch => Some(DeviceClass::Switch),
                ProfileCategory::Firewall => Some(DeviceClass::Firewall),
                ProfileCategory::WirelessController => Some(DeviceClass::WirelessController),
                ProfileCategory::WirelessAp => Some(DeviceClass::WirelessAp),
                ProfileCategory::LoadBalancer => Some(DeviceClass::LoadBalancer),
                ProfileCategory::Server | ProfileCategory::Hypervisor => Some(DeviceClass::Server),
                ProfileCategory::Storage => Some(DeviceClass::Storage),
                ProfileCategory::Power => Some(DeviceClass::Power),
                ProfileCategory::Printer => Some(DeviceClass::Printer),
                ProfileCategory::GenericSnmp
                | ProfileCategory::PingOnly
                | ProfileCategory::UrlCheck
                | ProfileCategory::DnsCheck => None,
            };
            assert_eq!(
                decide(f),
                want.map(|c| (c, DeviceClassSource::Profile)),
                "{cat:?}"
            );
        }
    }

    #[test]
    fn the_profile_outranks_what_the_device_advertises() {
        // A Linux server running lldpd with a docker bridge advertises Bridge + Router.
        let f = DeviceClassFacts {
            profile_category: Some(ProfileCategory::Server),
            advertised: &[C::Bridge, C::Router],
            ..device()
        };
        assert_eq!(
            decide(f),
            Some((DeviceClass::Server, DeviceClassSource::Profile))
        );
    }

    #[test]
    fn advertised_capabilities() {
        for (caps, want) in [
            (&[C::Bridge, C::WlanAp][..], DeviceClass::WirelessAp),
            (&[C::Bridge, C::Phone][..], DeviceClass::Phone),
            (&[C::Bridge][..], DeviceClass::Switch),
            (&[C::Switch, C::Igmp][..], DeviceClass::Switch),
            (&[C::Router, C::Bridge][..], DeviceClass::Switch),
            (&[C::Router][..], DeviceClass::Router),
            (&[C::Host][..], DeviceClass::Server),
            (&[C::Repeater][..], DeviceClass::Other),
            (&[C::Host, C::Other][..], DeviceClass::Other),
        ] {
            let f = DeviceClassFacts {
                profile_category: Some(ProfileCategory::GenericSnmp),
                advertised: caps,
                ..device()
            };
            assert_eq!(
                decide(f),
                Some((want, DeviceClassSource::Neighbor)),
                "{caps:?}"
            );
        }
    }
}
