// SPDX-License-Identifier: AGPL-3.0-only
//! Which parts of a device's SNMP tree are read for a device support request, and which never are.
//!
//! A device is described by what it says it is, by the parts it lists, by the standard CPU, memory
//! and sensor tables, and by its maker's own range. Everything else is either about the network
//! around it (routes, neighbours, stations) or about its users, and says nothing about the device.

/// What the device says about itself. Read first: it names the maker.
pub(super) const SYSTEM: &[u32] = &[1, 3, 6, 1, 2, 1, 1];
/// Its parts, in ENTITY-MIB. Read second: it holds the serial numbers.
pub(super) const ENTITY: &[u32] = &[1, 3, 6, 1, 2, 1, 47];
/// Where every maker's range starts.
pub(super) const ENTERPRISES: &[u32] = &[1, 3, 6, 1, 4, 1];

/// The standard tables a CPU, memory, temperature, fan or power reading can be in.
const STANDARD: &[&[u32]] = &[
    &[1, 3, 6, 1, 2, 1, 99],   // ENTITY-SENSOR-MIB
    &[1, 3, 6, 1, 2, 1, 131],  // ENTITY-STATE-MIB
    &[1, 3, 6, 1, 2, 1, 25],   // HOST-RESOURCES-MIB
    &[1, 3, 6, 1, 2, 1, 33],   // UPS-MIB
    &[1, 3, 6, 1, 4, 1, 2021], // UCD-SNMP-MIB
];

/// Never read, whatever else is asked for. Each row is a range that holds a secret, or the network
/// and the people around the device. The list is not complete and cannot be - a maker may put
/// anything anywhere - which is why the values are looked at too (`mask`), and why the file is one
/// to be sent privately.
const NEVER: &[&[u32]] = &[
    // ── The network around the device ──
    &[1, 3, 6, 1, 2, 1, 3],        // the old address table
    &[1, 3, 6, 1, 2, 1, 4],        // addresses, routes, ARP
    &[1, 3, 6, 1, 2, 1, 6],        // TCP connections
    &[1, 3, 6, 1, 2, 1, 7],        // UDP listeners
    &[1, 3, 6, 1, 2, 1, 14],       // OSPF, with its keys
    &[1, 3, 6, 1, 2, 1, 15],       // BGP
    &[1, 3, 6, 1, 2, 1, 16],       // RMON
    &[1, 3, 6, 1, 2, 1, 17],       // bridge: MAC tables
    &[1, 3, 6, 1, 2, 1, 23],       // RIP, with its keys
    &[1, 3, 6, 1, 2, 1, 55],       // IPv6 addresses and routes
    &[1, 3, 6, 1, 2, 1, 67],       // RADIUS
    &[1, 3, 6, 1, 2, 1, 68],       // VRRP, with its keys
    &[1, 3, 6, 1, 2, 1, 191],      // OSPFv3
    &[1, 3, 6, 1, 2, 1, 47, 1, 2], // logical entities, with their communities
    // ── Running programs, their arguments, and logs ──
    &[1, 3, 6, 1, 2, 1, 25, 4],
    &[1, 3, 6, 1, 2, 1, 25, 5],
    &[1, 3, 6, 1, 2, 1, 25, 6],
    &[1, 3, 6, 1, 2, 1, 88],
    &[1, 3, 6, 1, 2, 1, 92],
    &[1, 3, 6, 1, 4, 1, 2021, 2],
    &[1, 3, 6, 1, 4, 1, 2021, 8],
    &[1, 3, 6, 1, 4, 1, 2021, 16],
    &[1, 3, 6, 1, 4, 1, 2021, 50],
    &[1, 3, 6, 1, 4, 1, 2021, 51],
    &[1, 3, 6, 1, 4, 1, 8072, 1, 2],
    &[1, 3, 6, 1, 4, 1, 8072, 1, 3],
    // ── Cisco ──
    &[1, 3, 6, 1, 4, 1, 9, 2, 9],   // terminal sessions and their users
    &[1, 3, 6, 1, 4, 1, 9, 9, 23],  // CDP neighbours
    &[1, 3, 6, 1, 4, 1, 9, 9, 41],  // the log
    &[1, 3, 6, 1, 4, 1, 9, 9, 42],  // IP SLA targets
    &[1, 3, 6, 1, 4, 1, 9, 9, 46],  // VTP, with its password
    &[1, 3, 6, 1, 4, 1, 9, 9, 96],  // configuration copy, with its login
    &[1, 3, 6, 1, 4, 1, 9, 9, 106], // HSRP, with its keys
    &[1, 3, 6, 1, 4, 1, 9, 9, 156], // phones
    &[1, 3, 6, 1, 4, 1, 9, 9, 171], // IPsec peers
    &[1, 3, 6, 1, 4, 1, 9, 9, 187], // BGP
    &[1, 3, 6, 1, 4, 1, 9, 9, 215], // MAC tables
    &[1, 3, 6, 1, 4, 1, 9, 9, 315], // port security
    &[1, 3, 6, 1, 4, 1, 9, 9, 380], // DHCP snooping
    &[1, 3, 6, 1, 4, 1, 9, 9, 392], // remote access sessions
    &[1, 3, 6, 1, 4, 1, 9, 9, 512], // wireless networks, with their keys
    &[1, 3, 6, 1, 4, 1, 9, 9, 599], // wireless clients
    &[1, 3, 6, 1, 4, 1, 9, 9, 513, 1, 4], // the access points' login
    &[1, 3, 6, 1, 4, 1, 9, 9, 517, 1, 3], // the groups' local login, with its keys
    &[1, 3, 6, 1, 4, 1, 9, 9, 610], // neighbours' access points and network names
    &[1, 3, 6, 1, 4, 1, 9, 9, 622], // wireless clients as they sign in
    &[1, 3, 6, 1, 4, 1, 9, 9, 842], // who may use what
    &[1, 3, 6, 1, 4, 1, 14179, 1, 1, 2], // the trap log
    &[1, 3, 6, 1, 4, 1, 14179, 1, 2], // management: sessions, users, communities
    &[1, 3, 6, 1, 4, 1, 14179, 2, 1], // networks with their keys, clients, neighbours' networks
    &[1, 3, 6, 1, 4, 1, 14179, 2, 2, 11], // what each access point hears around it
    &[1, 3, 6, 1, 4, 1, 14179, 2, 5], // RADIUS and local users
    // ── Huawei ──
    &[1, 3, 6, 1, 4, 1, 2011, 5, 2],       // AAA and local users
    &[1, 3, 6, 1, 4, 1, 2011, 5, 25, 40],  // RADIUS, with its keys
    &[1, 3, 6, 1, 4, 1, 2011, 5, 25, 42],  // VLANs and MAC tables
    &[1, 3, 6, 1, 4, 1, 2011, 5, 25, 123], // ARP
    &[1, 3, 6, 1, 4, 1, 2011, 5, 25, 134], // LLDP neighbours
    &[1, 3, 6, 1, 4, 1, 2011, 5, 25, 177], // BGP
    &[1, 3, 6, 1, 4, 1, 2011, 6, 9],       // file copy, with its login
    &[1, 3, 6, 1, 4, 1, 2011, 6, 10],      // configuration copy, with its login
    &[1, 3, 6, 1, 4, 1, 2011, 6, 139, 17], // wireless profiles, with their keys
    &[1, 3, 6, 1, 4, 1, 2011, 6, 139, 18], // wireless clients
    // ── H3C / HPE Comware ──
    &[1, 3, 6, 1, 4, 1, 25506, 2, 4], // configuration copy, with its login
    &[1, 3, 6, 1, 4, 1, 25506, 2, 5], // file copy, with its login
    &[1, 3, 6, 1, 4, 1, 25506, 2, 13], // RADIUS
    // ── Fortinet ──
    &[1, 3, 6, 1, 4, 1, 12356, 101, 5, 2], // administrators and users
    &[1, 3, 6, 1, 4, 1, 12356, 101, 12],   // VPN peers
    // ── Aruba ──
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 1, 1, 8], // licence keys
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 1, 2],    // users and stations
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 1, 3],    // access points, as older releases list them
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 1, 5],    // branches, with their keys
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 19], // the other controllers
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 20], // licence keys
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 40], // the other controllers, by IPv6 address
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 4],       // users
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 2], // wireless clients
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 3], // which client is on which access point
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 3, 2], // the clients' counters
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 6],       // what each access point hears around it
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 8],       // authentication servers
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 12],      // phones and their calls
    &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 14],      // users, by IPv6 address
    &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 1, 1], // Instant: the key an access point joins with
    &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 1, 8], // Instant: neighbours' access points
    &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 2, 4], // Instant: wireless clients
    &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 2, 5], // Instant: phones
    // ── Juniper ──
    &[1, 3, 6, 1, 4, 1, 2636, 3, 48], // MAC tables
    &[1, 3, 6, 1, 4, 1, 2636, 5, 1],  // BGP
];

/// Makers that also answer under the range of a company they bought.
const ALSO_UNDER: &[(u32, u32)] = &[
    // Cisco's wireless controllers: CPU, memory and access points are still under Airespace.
    (9, 14179),
];

/// The other range `maker` answers under.
fn also_under(maker: &[u32]) -> Option<Vec<u32>> {
    let maker = maker.strip_prefix(ENTERPRISES)?.first()?;
    let (_, other) = ALSO_UNDER.iter().find(|(m, _)| m == maker)?;
    let mut range = ENTERPRISES.to_vec();
    range.push(*other);
    Some(range)
}

/// The device's own range, from the OID it names itself by.
pub(super) fn maker_of(sys_object_id: &[u32]) -> Option<Vec<u32>> {
    let maker = sys_object_id.strip_prefix(ENTERPRISES)?.first()?;
    let mut range = ENTERPRISES.to_vec();
    range.push(*maker);
    Some(range)
}

/// What to read after [`SYSTEM`] and [`ENTITY`], in order. `wide` adds the rest of the standard
/// tree and every other maker's range: some devices answer under a range that is not the one they
/// name themselves by.
pub(super) fn after_the_first_two(maker: Option<Vec<u32>>, wide: bool) -> Vec<Vec<u32>> {
    let mut out: Vec<Vec<u32>> = STANDARD.iter().map(|t| t.to_vec()).collect();
    let other = maker.as_deref().and_then(also_under);
    out.extend(maker);
    out.extend(other);
    if wide {
        out.push(vec![1, 3, 6, 1, 2, 1]);
        out.push(ENTERPRISES.to_vec());
    }
    out
}

/// The ranges that are stepped over, with room for the ones already read.
pub(super) fn never() -> Vec<Vec<u32>> {
    NEVER.iter().map(|t| t.to_vec()).collect()
}

/// The OID to ask after so that the next row is the first one past `range`.
pub(super) fn past(range: &[u32]) -> Vec<u32> {
    let mut out = range.to_vec();
    if let Some(last) = out.last_mut() {
        *last = last.saturating_add(1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_maker_is_read_from_the_name_the_device_gives_itself() {
        assert_eq!(
            maker_of(&[1, 3, 6, 1, 4, 1, 2011, 2, 23, 1]),
            Some(vec![1, 3, 6, 1, 4, 1, 2011])
        );
        assert_eq!(maker_of(&[1, 3, 6, 1, 4, 1]), None);
        assert_eq!(maker_of(&[0, 0]), None);
    }

    #[test]
    fn a_maker_that_bought_another_is_read_under_both() {
        let cisco = vec![1, 3, 6, 1, 4, 1, 9];
        let read = after_the_first_two(Some(cisco.clone()), false);
        assert_eq!(
            read[read.len() - 2..],
            [cisco, vec![1, 3, 6, 1, 4, 1, 14179]]
        );
        let huawei = vec![1, 3, 6, 1, 4, 1, 2011];
        let read = after_the_first_two(Some(huawei.clone()), false);
        assert_eq!(read.last(), Some(&huawei));
    }

    /// The ranges the plan promises are never read, by the row a reader would look for.
    #[test]
    fn neighbours_routes_and_known_keys_are_never_read() {
        let never = never();
        for oid in [
            &[1, 3, 6, 1, 2, 1, 4, 22, 1, 2, 1][..],          // ARP
            &[1, 3, 6, 1, 2, 1, 4, 24, 4, 1, 1][..],          // routes
            &[1, 3, 6, 1, 2, 1, 17, 4, 3, 1, 1][..],          // MAC table
            &[1, 3, 6, 1, 2, 1, 47, 1, 2, 1, 1, 4, 1][..],    // entLogicalCommunity
            &[1, 3, 6, 1, 4, 1, 9, 9, 96, 1, 1, 1, 1, 8][..], // ccCopyUserPassword
            &[1, 3, 6, 1, 4, 1, 2011, 6, 10, 1, 2, 4, 1, 6][..],
            &[1, 3, 6, 1, 4, 1, 14179, 2, 1, 7, 1, 11][..], // a neighbour's network name
            &[1, 3, 6, 1, 4, 1, 9, 9, 610, 1, 1, 8, 1, 1][..], // the same, in Cisco's own range
            &[1, 3, 6, 1, 4, 1, 9, 9, 513, 1, 4, 1, 0][..], // the access points' login name
            &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 4, 1, 2, 1, 3][..], // a wireless user's name
            &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 20, 1, 2][..], // sysExtLicenseKey
            &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 19, 1, 6][..], // sysExtSwitchName
            &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 1, 1, 0][..], // aiVirtualControllerKey
        ] {
            assert!(never.iter().any(|n| oid.starts_with(n)), "{oid:?}");
        }
        // ...and the readings a request is about are not caught by them.
        for oid in [
            &[1, 3, 6, 1, 2, 1, 25, 3, 3, 1, 2][..],    // hrProcessorLoad
            &[1, 3, 6, 1, 2, 1, 47, 1, 1, 1, 1, 7][..], // entPhysicalName
            &[1, 3, 6, 1, 4, 1, 2011, 5, 25, 31, 1, 1, 1, 1, 5][..],
            &[1, 3, 6, 1, 4, 1, 9, 9, 13, 1, 3, 1, 3][..],
            &[1, 3, 6, 1, 4, 1, 14179, 1, 1, 5, 1, 0][..], // agentCurrentCPUUtilization
            &[1, 3, 6, 1, 4, 1, 14179, 2, 2, 1, 1, 6][..], // bsnAPOperationStatus
            &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 1, 1, 9, 1, 3][..], // sysXProcessorLoad
            &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 2, 1, 13, 1, 3][..], // sysExtProcessorLoad
            &[1, 3, 6, 1, 4, 1, 14823, 2, 3, 3, 1, 2, 1, 1, 7][..], // aiAPCPUUtilization
            &[1, 3, 6, 1, 4, 1, 14823, 2, 2, 1, 5, 2, 1, 4, 1, 19][..], // an access point's state
        ] {
            assert!(!never.iter().any(|n| oid.starts_with(n)), "{oid:?}");
        }
    }
}
