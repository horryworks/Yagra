// SPDX-License-Identifier: AGPL-3.0-only
import { describe, it, expect } from 'vitest';
import {
  FACT_ROWS,
  FACT_ROWS_BY_KIND,
  overviewShowsIcmp,
  visibleFactRows,
} from './overviewFacts';
import { NODE_KINDS } from '../../types/api';

// The regression these pin: a DNS monitor's Overview led with "ICMP RTT · last 30 min /
// No RTT history yet…" and a facts grid whose Maker, Model, SNMP credential and Uptime were all an
// em dash — four rows describing an SNMP walk that is never performed on that kind, and an empty
// chart for a protocol it is never probed with.
describe('overview fact rows', () => {
  it('covers exactly the backend node kinds', () => {
    expect(Object.keys(FACT_ROWS_BY_KIND).sort()).toEqual([...NODE_KINDS].sort());
  });

  it('lists only known rows, without duplicates, and uses every row somewhere', () => {
    const used = new Set<string>();
    for (const kind of NODE_KINDS) {
      const rows = FACT_ROWS_BY_KIND[kind];
      expect(rows.length, kind).toBeGreaterThan(0);
      expect(new Set(rows).size, kind).toBe(rows.length);
      for (const r of rows) {
        expect(FACT_ROWS, kind).toContain(r);
        used.add(r);
      }
    }
    expect([...used].sort()).toEqual([...FACT_ROWS].sort());
  });

  it('pins the per-kind fact rows', () => {
    expect([...visibleFactRows('device', true)]).toEqual([
      'group',
      'pool',
      'polledBy',
      'address',
      'maker',
      'model',
      'deviceClass',
      'serialNumber',
      'osVersion',
      'profile',
      'credential',
      'uptime',
    ]);
    expect([...visibleFactRows('meraki', true)]).toEqual([
      'group',
      'pool',
      'polledBy',
      'address',
      'maker',
      'model',
      'deviceClass',
      'serialNumber',
      'osVersion',
      'profile',
      'credential',
    ]);
    // An AP carries no row of its own: `polledBy` is relabelled to name its controller.
    expect([...visibleFactRows('wireless_ap', true)]).toEqual([
      'group',
      'pool',
      'polledBy',
      'address',
      'maker',
      'model',
      'deviceClass',
      'profile',
    ]);
    expect([...visibleFactRows('url', true)]).toEqual(['group', 'pool', 'polledBy', 'profile']);
    expect([...visibleFactRows('dns', true)]).toEqual([
      'group',
      'pool',
      'polledBy',
      'profile',
      'resolver',
    ]);
  });

  // Where a node is filed and which poller owns it are true of a monitor exactly as of a switch.
  it('keeps the placement facts for every kind', () => {
    for (const kind of NODE_KINDS) {
      const rows = visibleFactRows(kind, true);
      for (const r of ['group', 'pool', 'polledBy', 'profile'] as const) {
        expect(rows, `${kind}/${r}`).toContain(r);
      }
    }
  });

  it('drops the SNMP-derived rows from the kinds that are never SNMP-walked', () => {
    for (const kind of ['url', 'dns'] as const) {
      const rows = visibleFactRows(kind, true);
      for (const r of ['maker', 'model', 'serialNumber', 'credential', 'uptime', 'address'] as const) {
        expect(rows, `${kind}/${r}`).not.toContain(r);
      }
    }
    // A Meraki device has a real management address and reported maker/model, but no sysUpTime.
    expect(visibleFactRows('meraki', true)).not.toContain('uptime');
    // The OS version comes from the SNMP identity probe on a device (ADR-138) and from the
    // Dashboard's firmware on a Meraki node (ADR-285); no other kind has one.
    for (const kind of NODE_KINDS) {
      expect(visibleFactRows(kind, true).includes('osVersion'), kind).toBe(
        kind === 'device' || kind === 'meraki',
      );
    }
    expect(visibleFactRows('meraki', true)).toContain('address');
    // A Meraki node shows the serial it was imported with, a device the one ENTITY-MIB reports
    // (ADR-147).
    expect(visibleFactRows('meraki', true)).toContain('serialNumber');
    expect(visibleFactRows('device', true)).toContain('serialNumber');
    // Only the DNS monitor names its resolver.
    for (const kind of NODE_KINDS) {
      expect(visibleFactRows(kind, true).includes('resolver'), kind).toBe(kind === 'dns');
    }
  });

  // A device with no SNMP binding is only pinged: sysUpTime can only 404, so neither the row nor
  // its read exists. Nothing else about the device changes.
  it('drops Uptime, and only Uptime, from a device with no SNMP binding', () => {
    const withSnmp = visibleFactRows('device', true);
    const pingOnly = visibleFactRows('device', false);
    expect(withSnmp).toContain('uptime');
    expect(pingOnly).not.toContain('uptime');
    expect(pingOnly).toEqual(withSnmp.filter((r) => r !== 'uptime'));
    // The flag never adds Uptime to a kind that does not have it.
    for (const kind of NODE_KINDS) {
      if (kind === 'device') continue;
      expect(visibleFactRows(kind, true), kind).toEqual(visibleFactRows(kind, false));
    }
  });

  // Order comes from FACT_ROWS, so no kind can reshuffle the grid relative to another.
  it('renders rows in the registry order, not the per-kind order', () => {
    for (const kind of NODE_KINDS) {
      const positions = visibleFactRows(kind, true).map((r) => FACT_ROWS.indexOf(r));
      expect(positions, kind).toEqual([...positions].sort((a, b) => a - b));
    }
  });
});

describe('overviewShowsIcmp', () => {
  // `scheduler/assemble.rs::assemble_node_jobs` returns before the ICMP branch for a URL or DNS monitor,
  // and a Meraki node emits no per-node job at all — `icmp_rtt_ms` is structurally absent for
  // three of the four kinds, not merely empty right now.
  it('shows the ICMP sparkline only for an ordinary device', () => {
    for (const kind of NODE_KINDS) {
      expect(overviewShowsIcmp(kind), kind).toBe(kind === 'device');
    }
  });
});
