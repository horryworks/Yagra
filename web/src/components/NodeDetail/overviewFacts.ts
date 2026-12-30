// SPDX-License-Identifier: AGPL-3.0-only
// Which rows the node-detail Overview's facts grid shows, and whether it charts ICMP RTT — both
// decided by the node's kind.
//
// Lives in a `.ts` next to the tab rather than inside `OverviewTab.tsx` because Vitest runs with
// `include: ['src/**/*.test.ts']` — a test in a `.tsx` is a file nothing executes (`testing.md`).
//
// The rows dropped for a monitor are not "usually blank", they are structurally absent: a URL or
// DNS monitor is never given an SNMP credential to bind (`scheduler/assemble.rs::assemble_node_jobs` returns
// one HTTP/DNS job before the SNMP branch), so Maker, Model, SNMP credential and Uptime — which all
// come from an SNMP walk — can only ever render an em dash. Printing four dashes in a row tells an
// operator "this device is not answering" about something that was never asked.

import { NODE_KINDS, type NodeKind } from '../../types/api';

/** Every fact row, in the order the grid lays them out. The single enumeration; per-kind lists are
 *  membership only, never order (see [`visibleFactRows`]). */
export const FACT_ROWS = [
  'group',
  'pool',
  // ⚠️ For an imported AP this row is relabelled and names the controller serving it, rather than
  // saying "Its wireless controller" — which is true of every AP and so identifies none of them
  // (ADR-064 Inc.B2 rework). One row, because "who collects this node's data" is one question.
  'polledBy',
  'address',
  'maker',
  'model',
  // What the device is (ADR-284): decided by core from the controller, the Meraki product type,
  // the profile, or what the device advertises over LLDP/CDP. Beside maker and model because it
  // answers the same question in one word.
  'deviceClass',
  'serialNumber',
  'osVersion',
  'profile',
  'credential',
  'uptime',
  'resolver',
] as const;

export type FactRow = (typeof FACT_ROWS)[number];

/** Rows every kind shows. "Where is this filed, and who polls it" is true of a URL monitor exactly
 *  as it is of a switch — a monitor is assigned to a poller pool like anything else. */
const PLACEMENT: readonly FactRow[] = ['group', 'pool', 'polledBy', 'profile'];

/** Rows that come from an SNMP walk of the node itself, plus its management address. Only an
 *  ordinary device has them; a Meraki node keeps the descriptive ones because the org collector
 *  reports maker/model and the node has a real management address, but not `uptime` (no sysUpTime
 *  walk) — see [`FACT_ROWS_BY_KIND`]. The serial number belongs here too: an SNMP device's is read
 *  from its ENTITY-MIB chassis rows, and a Meraki node's is the serial it was imported with
 *  (ADR-147), so both kinds have a real value to show. */
const DEVICE_IDENTITY: readonly FactRow[] = [
  'address',
  'maker',
  'model',
  'deviceClass',
  'serialNumber',
  'credential',
];

export const FACT_ROWS_BY_KIND: Record<NodeKind, readonly FactRow[]> = {
  // `osVersion` is read by the SNMP identity probe on a device (ADR-138), and taken from the
  // Dashboard's `firmware` by the inventory sync on a Meraki node (ADR-285). Nothing reports one
  // for the other kinds, so the row would be a dash on every one of them.
  device: [...PLACEMENT, ...DEVICE_IDENTITY, 'osVersion', 'uptime'],
  meraki: [...PLACEMENT, ...DEVICE_IDENTITY, 'osVersion'],
  // Another cloud service's device (ADR-299): what its sync recorded.
  cloud: [...PLACEMENT, 'address', 'maker', 'model', 'deviceClass', 'serialNumber'],
  // An imported AP (ADR-064): its address, maker and model follow what its controller reports. No
  // credential — nothing polls it — and no serial row, because the node-level serial is read from
  // ENTITY-MIB, which nobody walks on an AP; the AP list carries the controller's serial instead.
  // Its `polledBy` row carries the serving controller's name (see [`FACT_ROWS`]): since the rework
  // the AP sits in the controller's own folder, so nothing else on the page says which one it is.
  wireless_ap: [...PLACEMENT, 'address', 'maker', 'model', 'deviceClass'],
  // The URL itself is the header's sub line, so it is not repeated here.
  url: PLACEMENT,
  // A DNS monitor's `address` is its resolver, or 0.0.0.0 when it uses the system one — so it gets
  // a named Resolver row instead of an "IP address" row that means something else.
  dns: [...PLACEMENT, 'resolver'],
};

/** The rows this node shows, in `FACT_ROWS` order. Derived from the registry so the grid's reading
 *  order cannot drift between kinds.
 *
 *  `snmpConfigured` is the server's answer (`NodeDetail.snmp_configured`). A device with no SNMP
 *  binding is pinged and never walked, so sysUpTime can only answer 404: its Uptime row is dropped,
 *  and with it the read that fills it. Required rather than defaulted, so a caller decides. */
export function visibleFactRows(kind: NodeKind, snmpConfigured: boolean): readonly FactRow[] {
  const allowed = FACT_ROWS_BY_KIND[kind];
  return FACT_ROWS.filter((row) => allowed.includes(row) && (row !== 'uptime' || snmpConfigured));
}

/** Whether the Overview leads with the ICMP RTT sparkline.
 *
 *  Only an ordinary device. `scheduler/assemble.rs::assemble_node_jobs` returns before the ICMP branch for a
 *  URL or DNS monitor (a URL target may be unpingable behind a CDN, and a name has no address of
 *  its own), and a Meraki node emits no per-node job at all. `icmp_rtt_ms` is therefore absent by
 *  construction, and "No RTT history yet…" reads as a fault rather than as "not applicable". */
export function overviewShowsIcmp(kind: NodeKind): boolean {
  return kind === 'device';
}

/** Compile-time proof that the per-kind lists name only real rows. */
const _rowsAreRows: readonly (readonly FactRow[])[] = NODE_KINDS.map((k) => FACT_ROWS_BY_KIND[k]);
void _rowsAreRows;
