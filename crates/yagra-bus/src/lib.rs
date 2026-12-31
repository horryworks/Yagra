// SPDX-License-Identifier: AGPL-3.0-only
//! Yagra-bus — task queue / message bus client.
//!
//! Abstracts job distribution from Yagra-core to Yagra-poller workers over NATS
//! (ADR-007) so the transport stays swappable behind the [`Bus`] trait. This is the
//! seam that makes distributed polling possible: pollers are stateless workers reached
//! only via the bus (ADR-003), and messages are version-tolerant for rolling upgrades
//! (ADR-017).

pub mod bus;
pub mod collect_parts;
pub mod messages;
#[cfg(feature = "nats")]
pub mod nats;
pub mod subjects;
pub mod wlan_radio;

pub use bus::{
    Bus, BusError, DeviceReadBus, DiscoveryBus, InMemoryBus, LogBus, PeerBus, RelayBus, SyncBus,
    UpgradeBus,
};
pub use collect_parts::{send_collect, CollectAssembler, CollectSent};
pub use messages::{
    cloud_collect_cap, encode_raw, AuthRevoke, CheckOutcome, CheckSpec, CloudCollectCheck,
    CloudCollectReport, CloudDeviceRef, CollectPart, DeviceReadChunk, DeviceReadRefusal,
    DeviceReadRequest, DeviceReadStop, DiscoveredDevice, DiscoveredInterface, DiscoveryCancel,
    DiscoveryCredential, DiscoveryJob, DiscoveryResult, DiscoveryV3, DnsCheck, EventKind, EventMsg,
    FlowBatch, FlowRecord, HeartbeatMsg, HttpCheck, IcmpCheck, JobSpec, MerakiCollectCheck,
    MerakiCollectReport, MerakiDeviceRef, NodeJobs, OpticalProbe, PollJob, PollResult,
    PollerLogChunk, PollerLogRequest, PollerUpgradeMsg, RawFlowDatagram, RawFlowProto, RelayFrame,
    RelayTarget, RowName, Sample, SnmpArpCheck, SnmpArpColumn, SnmpCheck, SnmpColumn, SnmpFdbCheck,
    SnmpL3Check, SnmpL3Column, SnmpMauCheck, SnmpMetaColumn, SnmpNeighborCheck, SnmpNeighborColumn,
    SnmpOpticalCheck, SnmpRouteProbe, SnmpRoutingCheck, SnmpRoutingColumn, SnmpTableCheck,
    SnmpV3ArpCheck, SnmpV3Check, SnmpV3FdbCheck, SnmpV3L3Check, SnmpV3MauCheck,
    SnmpV3NeighborCheck, SnmpV3OpticalCheck, SnmpV3RoutingCheck, SnmpV3TableCheck, SnmpV3VlanCheck,
    SnmpV3WlanApCheck, SnmpVlanCheck, SnmpWlanApCheck, SyncMsg, SyncRequest, TraceContext,
    UpgradeReport, UpgradeReportCommand, UpgradeReportState, UpgradeStep, WorkingSetDelta,
    WorkingSetSnapshot, CAP_CLOUD_COLLECT_MIST, CAP_COLLECT_PARTS, CAP_CONFIG_RELAY,
    CAP_CONFIG_RELAY_REFUSED, CAP_DEVICE_READ, CAP_DISCOVERY_CANCEL, CAP_FLOW_RELAY, CAP_HTTP_AUTH,
    CAP_HTTP_BODY, CAP_LOG_SHIP, CAP_MERAKI_SWITCH_PORTS, CAP_MERAKI_WIRELESS, CAP_POOL_FOLLOW,
    CAP_RAW_CAPTURE, CAP_SELF_UPGRADE, CAP_SITE_PREPARED, CAP_UPGRADE_REPORT, CLOUD_COLLECT_MAX,
    COLLECT_LEASE_MARGIN, COLLECT_LONGEST, HEARTBEAT_SECS, MERAKI_COLLECT_MAX, OFFLINE_AFTER_SECS,
    RELAY_CHUNK_BYTES, RELAY_CONNECT_SECS, RELAY_IDLE_SECS, RELAY_MAX_BYTES, RELAY_MAX_SECS,
    RELAY_PORTS, SITE_PREPARED_FIELD, SNAPSHOT_CHUNK_NODES,
};
#[cfg(feature = "nats")]
pub use nats::{
    install_tls_crypto_provider, redact_url, split_userinfo_password, BusBytes, NatsBus,
    RefusedSubscriptions, DEFAULT_POOL, POLLER_QUEUE,
};
pub use wlan_radio::{RadioReadings, IF_TYPE_IEEE80211};
