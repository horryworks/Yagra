// SPDX-License-Identifier: AGPL-3.0-only
//! yagra-common — shared types and models across Yagra components.
//!
//! Node/device-class, metric, alert-state, and severity types that more than one
//! component needs to agree on live here. Keep protocol- or store-specific types
//! out of this crate; this is the cross-cutting vocabulary only.
//!
//! Design anchors: stable IDs as the only series labels (thin-label model,
//! ADR-011), counters stored raw with rates derived at query time (ADR-012), and an
//! explicit, exhaustive node state machine (monitoring-conventions).

pub mod arp;
pub mod classification;
pub mod clock;
pub mod cloud;
pub mod collection;
#[cfg(test)]
mod comment_language;
pub mod config_save;
pub mod config_unsaved;
pub mod derived_metric;
pub mod device_class;
pub mod device_clock;
pub mod device_restart;
pub mod dns_check;
pub mod env;
pub mod fdb;
pub mod host;
pub mod ids;
pub mod l3;
pub mod link_mode;
pub mod mac;
pub mod mail_mask;
pub mod meraki;
pub mod metric;
pub mod neighbor;
pub mod no_reading;
pub mod node;
mod node_kind;
pub mod node_search;
mod notify_template;
pub mod oid;
pub mod oxidized_model;
pub mod poll_interval;
pub mod profile;
pub mod ratelimit;
mod rbac;
mod redacted;
pub mod retry;
pub mod routing;
pub mod row_names;
pub mod secret_scan;
pub mod severity;
#[cfg(test)]
mod shared_guards;
pub mod snmp_auth;
pub mod snmp_failure;
/// Reading a module's own source text — see the module doc (ADR-091/099).
///
/// Gated behind this crate's own `cfg(test)` and the `test-util` feature, the same shape
/// `yagra_transport::FakeTransport` uses: it touches the filesystem and has no business in a
/// release binary.
#[cfg(any(test, feature = "test-util"))]
pub mod srcread;
pub mod state;
pub mod thresholds;
pub mod topology;
pub mod trap;
pub mod url_check;
pub mod vlan;
pub mod wlan;

pub use arp::{
    builtin_arp_columns, ArpColumn, ArpEntry, ArpInterfaceCount, ArpSummary,
    MAX_ARP_ENTRIES_PER_NODE, MAX_ARP_WALK_ROWS, METRIC_SNMP_ARP_ENTRY_COUNT,
};
pub use classification::{
    builtin_classification_rules, BuiltinClassificationRule, ClassificationRule,
};
pub use collection::{
    builtin_catalog, builtin_interface_meta_columns, builtin_metric_kind, builtin_profiles,
    builtin_templates, is_plausible_dbm, item_publishes_per_interface, resolve_collection_set,
    resolve_scoped, table_rows_are_interfaces, BuiltinProfile, BuiltinTemplate, CollectionItem,
    CollectionKind, InterfaceField, OpticalFlavor, ScopedCollectionItem, GENERIC_SNMP_PROFILE,
    HPE_PROVISION_PROFILE, METRIC_CISCO_TEMP_C, METRIC_IF_HC_IN_OCTETS, METRIC_IF_HC_OUT_OCTETS,
    METRIC_IF_OPER_STATUS, METRIC_IF_RX_POWER_DBM, METRIC_IF_TX_POWER_DBM, OID_IF_HIGH_SPEED,
    OPTICAL_DBM_MAX, OPTICAL_DBM_MIN, TEMPLATE_STANDARD_SNMP,
};
pub use device_class::{DeviceClass, DeviceClassFacts, DeviceClassSource};
pub use dns_check::{
    is_resolver_blocked, normalize_dns_name, validate_dns_name, DnsAnswer, DnsChain,
    DnsCheckConfig, DnsFailure, DnsFailureKind, DnsHop, DnsRecord, DnsRecordType,
    METRIC_DNS_ANSWER_COUNT, METRIC_DNS_CHAIN_LENGTH, METRIC_DNS_RESOLVE_MS, METRIC_DNS_UP,
};
pub use fdb::{
    ArpHost, ArpHosts, FdbDialect, FdbEntry, FdbSnapshot, FDB_WALK_BUDGET_SECS, MAX_FDB_ROWS,
};
pub use host::{DiskUsage, HostSample};
pub use ids::{CheckId, CredentialId, GroupId, IfIndex, NodeId, ProfileId};
pub use l3::{
    builtin_l3_columns, decode_prefix_pointer, inet_address_from_index, prefix_len_from_mask,
    subnet_key, L3AddrType, L3Address, L3Column, L3Snapshot, L3SourceTable, SubnetKey,
    MAX_ADDRESSES_PER_NODE, MAX_L3_WALK_ROWS, METRIC_SNMP_L3_ADDRESS_COUNT,
};
pub use link_mode::{
    copper_designation, duplex_from_dot3, duplex_from_huawei, if_type_from_snmp, link_mode_shown,
    mau_subid, media_from_cisco_port_type, media_from_mau_oid, media_from_optic_description,
    media_from_transceiver_text, medium_from_huawei, vendor_type_is_copper_port, Duplex, MauMedia,
    Medium, DOT3_MAU_TYPE_ROOT, IF_TYPE_ETHERNET_CSMACD, OID_CISCO_PORT_IFINDEX,
    OID_CISCO_PORT_TYPE, OID_DOT3_DUPLEX_STATUS, OID_ENT_PHYSICAL_VENDOR_TYPE,
    OID_HW_ETHERNET_DUPLEX, OID_HW_ETHERNET_PORT_TYPE, OID_IF_MAU_IFINDEX, OID_IF_MAU_TYPE,
    OID_IF_TYPE,
};
pub use mac::parse_mac;
pub use meraki::{
    api_profile_name_for_product_type, category_for_product_type, is_meraki_api_host,
    meraki_interface_metrics, meraki_port_name, switch_port_ifindex, switch_port_oper_status,
    switch_port_speed_bps, uplink_ifindex, uplink_name, MerakiDeviceConfig, MerakiHaRole,
    MerakiListing, MerakiTier, MerakiUplinkStatus, MERAKI_PORT_METRICS, MERAKI_RADIO_METRICS,
    MERAKI_UPLINK_ROW_METRICS, METRIC_MERAKI_DEVICE_UP, METRIC_MERAKI_LAST_SEEN_SECS,
    METRIC_MERAKI_PORT_IN_BPS, METRIC_MERAKI_PORT_OUT_BPS, METRIC_MERAKI_UPLINK_FAILED,
    METRIC_MERAKI_UPLINK_LATENCY_MS, METRIC_MERAKI_UPLINK_LOSS_PCT, METRIC_MERAKI_UPLINK_RECV_BPS,
    METRIC_MERAKI_UPLINK_SENT_BPS, METRIC_MERAKI_UPLINK_STATUS, METRIC_MERAKI_VPN_HUBS_REACHABLE,
    METRIC_MERAKI_VPN_HUBS_UNREACHABLE, METRIC_MERAKI_VPN_HUBS_UNREACHABLE_PCT,
    METRIC_MERAKI_VPN_SPOKES_UNREACHABLE,
};
pub use metric::{
    is_valid_metric_name, MetricKind, SeriesKey, METRIC_ICMP_RTT_MS, METRIC_SNMP_UP,
    METRIC_SNMP_WALK_COMPLETE,
};
pub use neighbor::{
    builtin_neighbor_columns, cdp_capabilities, cdp_unnamed_port, lldp_capabilities,
    poller_neighbor_columns, render_bare_address, render_chassis_id, render_chassis_id_kind,
    render_hex, render_mac, render_network_address, render_port_id, render_port_id_kind,
    render_text, Neighbor, NeighborCapability, NeighborColumn, NeighborIdKind, NeighborProto,
    NeighborSet, SharedPort, MAX_NEIGHBORS_PER_NODE, MAX_NEIGHBOR_WALK_ROWS,
    METRIC_SNMP_NEIGHBOR_COUNT, SNMP_NEIGHBOR_FORMAT,
};
pub use node::Node;
pub use node_kind::{NodeKind, NodeRows};
#[cfg(any(test, feature = "test-util"))]
pub use notify_template::sample_row_facts;
pub use notify_template::{
    grouped_event, minimal_facts, node_label_of, preview_facts, sample_facts, AlertFacts,
    DerivedFacts, NotifyEvent, PreviewSample, TemplateVariable, GROUPED_NODES_MAX,
    SAMPLE_WEBUI_URL, TEMPLATE_VARIABLES,
};
pub use profile::ProfileCategory;
pub use rbac::{Permission, Principal, Role, Scope, TokenSurface, UserKind};
pub use routing::{
    bgp_mib_covers, bgp_peer_from_instance, builtin_routing_columns,
    default_next_hop_from_inet_instance, default_next_hop_from_ipcidr_value, host_prefix_len,
    ospf_neighbor_from_instance, route_prefix_len_from_instance, route_probe_columns,
    route_probe_oid, RoutingAdjacency, RoutingColumn, RoutingProto, RoutingSnapshot,
    INET_CIDR_ROUTE_TYPE_LOCAL, MAX_DEFAULT_NEXT_HOPS, MAX_DEFAULT_ROUTE_ROWS,
    MAX_ROUTE_PROBES_PER_NODE, MAX_ROUTE_PROBE_ROWS, MAX_ROUTING_ADJACENCIES_PER_NODE,
    MAX_ROUTING_WALK_ROWS, METRIC_SNMP_ROUTING_ADJACENCY_COUNT, OID_DEFAULT_ROUTE_INET,
    OID_DEFAULT_ROUTE_IPCIDR,
};
pub use severity::Severity;
pub use snmp_auth::{SnmpCredential, SnmpV3Auth};
pub use snmp_failure::SnmpFailure;
pub use state::NodeState;
pub use thresholds::{
    interface_scope_id, parse_interface_scope_id, resolve_effective, Direction, EffectiveThreshold,
    ScopeLevel, ScopedThreshold, StoredThreshold, ThresholdBounds, ThresholdRule,
};
pub use topology::{
    DerivedLink, LinkDirection, LinkOverride, LinkOverrideAction, LinkSource, TopologyLinkSummary,
    MAX_LINKS_PER_NODE,
};
pub use trap::trap_oid_name;
pub use url_check::{
    host_ip, is_ssrf_blocked, json_extract_name_fault, json_metric_value, resolve_json_path,
    url_monitor_reserved_metrics, BodyMatch, BodyMatchMode, ExpectedStatus, ExtractNameFault,
    HttpAuth, HttpMethod, JsonExtract, UrlCheckConfig, BODY_MATCH_MODES, BODY_MAX_BYTES_RANGE,
    BODY_PATTERN_MAX_LEN, DEFAULT_BODY_MAX_BYTES, HTTP_AUTH_SCHEMES, JSON_PATH_MAX_LEN,
    MAX_JSON_EXTRACTS, METRIC_HTTP_BODY_MATCH, METRIC_HTTP_BODY_TRUNCATED,
    METRIC_HTTP_RESPONSE_TIME_MS, METRIC_HTTP_STATUS_CODE, METRIC_HTTP_UP, METRIC_NAME_MAX_LEN,
    METRIC_SSL_CERT_DAYS_TO_EXPIRY,
};
pub use vlan::{
    ids_from_bitmap, parse_vlan_list, ranges_from_ids, svi_vlan, PortMode, PortVlan, VlanDialect,
    VlanName, VlanRange, VlanSnapshot, VlanState, VLAN_MAX, VLAN_MIN,
};
pub use wlan::{
    ap_address_changed, ap_id, assign_radio_slots, cisco_airespace_run_state, huawei_run_state,
    sanitize_wlan_text, ssid_row_key, ApMac, WlanApObservation, WlanApState, WlanBand, WlanFlavor,
    WlanInventory, WlanRadioObservation, CISCO_AIRESPACE_AP_STATES, HUAWEI_AP_RUN_STATES,
    MAX_APS_PER_CONTROLLER_DEFAULT, MAX_APS_PER_CONTROLLER_HARD, METRIC_WLAN_AP_ADDRESS_CHANGED,
    METRIC_WLAN_AP_CLIENT_COUNT, METRIC_WLAN_AP_CPU_PCT, METRIC_WLAN_AP_CPU_TEMP_C,
    METRIC_WLAN_AP_MEM_PCT, METRIC_WLAN_AP_POWER_STATE, METRIC_WLAN_AP_SSID_COUNT,
    METRIC_WLAN_AP_TEMP_C, METRIC_WLAN_AP_UP, METRIC_WLAN_AP_WALK_COMPLETE,
    METRIC_WLAN_CONTROLLER_APS_JOINED, METRIC_WLAN_CONTROLLER_APS_MISSING,
    METRIC_WLAN_CONTROLLER_AP_CAPACITY, METRIC_WLAN_CONTROLLER_CLIENTS,
    METRIC_WLAN_CONTROLLER_CLIENTS_2G4, METRIC_WLAN_CONTROLLER_CLIENTS_5G,
    METRIC_WLAN_CONTROLLER_CLIENTS_6G, METRIC_WLAN_CONTROLLER_SSID_COUNT,
    METRIC_WLAN_RADIO_CHANNEL, METRIC_WLAN_RADIO_CHANNEL_UTIL_PCT, METRIC_WLAN_RADIO_CLIENT_COUNT,
    METRIC_WLAN_RADIO_CLIENT_SIGNAL_DBM, METRIC_WLAN_RADIO_INTERFERENCE_PCT,
    METRIC_WLAN_RADIO_NOISE_DBM, METRIC_WLAN_RADIO_NON_WIFI_UTIL_PCT,
    METRIC_WLAN_RADIO_TX_POWER_DBM, METRIC_WLAN_SSID_AP_COUNT, METRIC_WLAN_SSID_CLIENTS,
    METRIC_WLAN_SSID_CLIENTS_2G4, METRIC_WLAN_SSID_CLIENTS_5G, METRIC_WLAN_SSID_CLIENTS_6G,
    METRIC_WLAN_SSID_IN_OCTETS, METRIC_WLAN_SSID_OUT_OCTETS, METRIC_WLAN_SSID_WALK_COMPLETE,
    WIRELESS_AP_PROFILE, WLAN_ABSENCE_GRACE_AFTER_BOOT_SECS, WLAN_AP_NS, WLAN_NODE_LEVEL_METRICS,
    WLAN_RADIO_METRICS, WLAN_RADIO_SLOT_STRIDE, WLAN_SSID_ROW_METRICS, WLAN_STATIC_IP_KEPT_SECS,
    WLAN_TEXT_MAX_CHARS,
};
