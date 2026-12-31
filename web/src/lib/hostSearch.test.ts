// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { HostLocation, HostPort, LocatedHost } from '../types/api';
import { hostAddressKind, hostLine } from './hostSearch';

const port: HostPort = {
  node_id: '00000000-0000-4000-8000-000000000001',
  node_name: 'sw-01',
  ifindex: 12,
  if_name: 'Gi1/0/12',
  if_alias: null,
  vlans: [20],
  current: true,
  seen_at: '2026-01-01T00:00:00Z',
  uplink: false,
};
const host = (over: Partial<LocatedHost> = {}): LocatedHost => ({
  mac: '00:00:5e:00:53:25',
  ips: ['192.0.2.25'],
  port,
  other_ports: [],
  other_ports_total: 0,
  ...over,
});
const answer = (hosts: LocatedHost[], c: Partial<HostLocation['coverage']> = {}): HostLocation => ({
  hosts,
  coverage: { fdb_nodes: 4, fdb_partial: 0, arp_nodes: 1, arp_partial: 0, ...c },
});

describe('hostAddressKind', () => {
  it('takes whole addresses in every usual spelling', () => {
    for (const s of ['00:00:5e:00:53:25', '00-00-5E-00-53-25', '0000.5e00.5325', ' 00005e005325 '])
      expect(hostAddressKind(s), s).toBe('mac');
    for (const s of ['192.0.2.25', '0.0.0.0', '2001:db8::25', '::1'])
      expect(hostAddressKind(s), s).toBe('ip');
  });

  it('asks nothing while an address is still being typed, or for a name', () => {
    const not = ['', '192.0.2', '192.0.2.', '192.0.2.256', '192.0.2.25.1', '192.0.2.25/24', '2001:db8:', '00:00:5e:00:53', '00005e00532', 'sw-01', 'cafe', '192.0.2.25 sw'];
    for (const s of not) expect(hostAddressKind(s), s).toBeNull();
  });
});

describe('hostLine', () => {
  it('prefers a host that has a port, whatever the tree found', () => {
    const second = host({ mac: '00:00:5e:00:53:26' });
    const got = hostLine(answer([host({ port: null }), host(), second]), 'ip', true);
    // Every one that has a port: two hosts can hold one address.
    expect(got?.kind === 'found' && got.hosts.map((h) => h.host.mac)).toEqual([
      '00:00:5e:00:53:25',
      '00:00:5e:00:53:26',
    ]);
  });

  it('stays quiet about a miss when the tree has an answer', () => {
    expect(hostLine(answer([]), 'ip', true)).toBeNull();
    expect(hostLine(answer([], { fdb_nodes: 0 }), 'mac', true)).toBeNull();
  });

  it('never calls an address absent when nothing, or only part, was read', () => {
    const kind = (a: HostLocation, asked: 'ip' | 'mac') => hostLine(a, asked, false)?.kind;
    expect(kind(answer([], { fdb_nodes: 0 }), 'mac')).toBe('notRead');
    expect(kind(answer([], { arp_nodes: 0 }), 'ip')).toBe('notRead');
    expect(kind(answer([], { arp_nodes: 0 }), 'mac')).toBe('notFound');
    expect(kind(answer([], { arp_partial: 1 }), 'ip')).toBe('partial');
    expect(kind(answer([], { fdb_partial: 1 }), 'mac')).toBe('partial');
    expect(kind(answer([]), 'ip')).toBe('notFound');
    expect(kind(answer([host({ port: null })]), 'ip')).toBe('noPort');
  });
});
