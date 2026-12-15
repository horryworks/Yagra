// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { RediscoverComparison } from '../../types/api';
import {
  addressCandidates,
  identityVerdict,
  portLabel,
  portOfAddress,
  saveAllowed,
  saveNeedsConfirm,
  typedAddress,
} from './changeAddress';

const row = (verdict: 'same' | 'changed' = 'same') => ({
  current: 'x',
  found: 'x',
  verdict: verdict === 'same' ? ('same' as const) : ('changed' as const),
});

function comparison(over: Partial<RediscoverComparison> = {}): RediscoverComparison {
  return {
    device_changed: false,
    profile_locked: false,
    sys_name: 'core-sw-01',
    sys_object_id: '1.3.6.1.4.1.9.1.1',
    profile: {
      current_id: null,
      found_id: null,
      verdict: 'same',
    },
    vendor: row(),
    model: row(),
    name: row(),
    ...over,
  } as RediscoverComparison;
}

describe('addressCandidates', () => {
  const ports = [
    {
      ifindex: 1,
      if_name: 'Vlanif10',
      if_alias: ' Management ',
      addresses: [{ ip: '192.0.2.1', prefix_len: 24 }],
    },
    {
      ifindex: 2,
      if_name: 'Vlanif20',
      if_alias: '',
      addresses: [
        { ip: '198.51.100.1', prefix_len: 24 },
        { ip: '2001:DB8::1', prefix_len: 64 },
      ],
    },
    { ifindex: 3, if_name: null, addresses: [{ ip: '203.0.113.1', prefix_len: null }] },
    { ifindex: 4, if_name: 'Loopback0', addresses: [{ ip: '198.51.100.1', prefix_len: 32 }] },
    { ifindex: 5, if_name: 'Gi0/1', addresses: null },
  ];

  it('lists every address the device reports, with its port, in port order', () => {
    expect(addressCandidates(ports, '10.0.0.1')).toEqual([
      { ip: '192.0.2.1', port: 'Vlanif10', alias: 'Management' },
      { ip: '198.51.100.1', port: 'Vlanif20', alias: null },
      { ip: '2001:DB8::1', port: 'Vlanif20', alias: null },
      { ip: '203.0.113.1', port: 'if3', alias: null },
    ]);
  });

  it('names the port the node is monitored at now, or none when no port reports it', () => {
    expect(portOfAddress(ports, '198.51.100.1')).toEqual({ port: 'Vlanif20', alias: null });
    expect(portOfAddress(ports, '2001:db8::1')).toEqual({ port: 'Vlanif20', alias: null });
    expect(portOfAddress(ports, '192.0.2.1')).toEqual({ port: 'Vlanif10', alias: 'Management' });
    expect(portOfAddress(ports, '10.0.0.1')).toBeNull();
    expect(portOfAddress([], '192.0.2.1')).toBeNull();
  });

  it('writes a port as its name and description, or its name alone', () => {
    expect(portLabel({ port: 'Fa0', alias: 'Uplink to r1' })).toBe('Fa0 · Uplink to r1');
    expect(portLabel({ port: 'Gi0/2', alias: null })).toBe('Gi0/2');
  });

  it('leaves out the address the node is monitored at now, however it is spelled', () => {
    const got = addressCandidates(ports, '2001:db8::1').map((c) => c.ip);
    expect(got).not.toContain('2001:DB8::1');
    expect(addressCandidates(ports, '192.0.2.1').map((c) => c.ip)).not.toContain('192.0.2.1');
  });

  it('leaves out loopback, link-local and multicast addresses', () => {
    const odd = [
      {
        ifindex: 2,
        if_name: 'InLoopBack0',
        addresses: [
          { ip: '127.0.0.1', prefix_len: 8 },
          { ip: '::1', prefix_len: 128 },
        ],
      },
      {
        ifindex: 6,
        if_name: 'GE0/0/3',
        addresses: [
          { ip: 'fe80::1', prefix_len: 64 },
          { ip: '169.254.0.1', prefix_len: 16 },
          { ip: '192.0.2.1', prefix_len: 24 },
        ],
      },
    ];
    expect(addressCandidates(odd, '10.0.0.1')).toEqual([
      { ip: '192.0.2.1', port: 'GE0/0/3', alias: null },
    ]);
  });

  it('leaves out a port known to be down, and keeps one whose state is not read yet', () => {
    const states = [
      { ifindex: 1, if_name: 'GE0/0/0', oper_status: 2, addresses: [{ ip: '192.0.2.1', prefix_len: 24 }] },
      { ifindex: 2, if_name: 'GE0/0/2', oper_status: 1, addresses: [{ ip: '192.0.2.2', prefix_len: 24 }] },
      { ifindex: 3, if_name: 'GE0/0/3', oper_status: 7, addresses: [{ ip: '192.0.2.3', prefix_len: 24 }] },
      { ifindex: 4, if_name: 'GE0/0/4', oper_status: null, addresses: [{ ip: '192.0.2.4', prefix_len: 24 }] },
      { ifindex: 5, if_name: 'GE0/0/5', addresses: [{ ip: '192.0.2.5', prefix_len: 24 }] },
    ];
    expect(addressCandidates(states, '10.0.0.1').map((c) => c.ip)).toEqual([
      '192.0.2.2',
      '192.0.2.4',
      '192.0.2.5',
    ]);
    // The current address still names its port when that port is down.
    expect(portOfAddress(states, '192.0.2.1')).toEqual({ port: 'GE0/0/0', alias: null });
  });

  it('offers nothing for a device that reports no address', () => {
    expect(addressCandidates([], '192.0.2.1')).toEqual([]);
  });
});

describe('typedAddress', () => {
  it('takes IPv4 and IPv6 literals', () => {
    expect(typedAddress(' 192.0.2.7 ')).toBe('192.0.2.7');
    expect(typedAddress('2001:db8::7')).toBe('2001:db8::7');
    expect(typedAddress('::ffff:192.0.2.7')).toBe('::ffff:192.0.2.7');
  });

  it('refuses names, typos and the unspecified addresses', () => {
    for (const bad of [
      '',
      'sw-01.example.com',
      '192.0.2',
      '192.0.2.256',
      '192.0.2.1/24',
      '2001:db8:::1',
      '0.0.0.0',
      '::',
      '127.0.0.1',
      '127.1.2.3',
      '::1',
      '::ffff:127.0.0.1',
      '169.254.10.1',
      'fe80::1',
      'FE80::1',
      '224.0.0.5',
      'ff02::1',
    ]) {
      expect(typedAddress(bad), bad).toBeNull();
    }
  });
});

describe('identityVerdict', () => {
  it('waits while the read is in flight', () => {
    for (const p of ['starting', 'waiting', 'waitingLong', 'reading'] as const) {
      expect(identityVerdict(p, null, 'core-sw-01')).toBe('checking');
    }
  });

  it('calls the same model with the same name the same device, case aside', () => {
    expect(identityVerdict('answered', comparison(), 'CORE-SW-01')).toBe('same');
    // A node that never learned a sysName is judged on the model alone.
    expect(identityVerdict('answered', comparison(), null)).toBe('same');
    expect(identityVerdict('answered', comparison({ sys_name: null }), 'core-sw-01')).toBe('same');
  });

  it('calls another model or another name a different device', () => {
    expect(identityVerdict('answered', comparison({ device_changed: true }), 'core-sw-01')).toBe(
      'different',
    );
    expect(identityVerdict('answered', comparison({ sys_name: 'edge-01' }), 'core-sw-01')).toBe(
      'different',
    );
  });

  it('says silent when nothing answered, and gives no verdict when the read was lost', () => {
    expect(identityVerdict('noSnmpAnswer', null, 'x')).toBe('silent');
    expect(identityVerdict('noAnswer', null, 'x')).toBe('silent');
    expect(identityVerdict('stopped', null, 'x')).toBe('unknown');
    expect(identityVerdict('lost', null, 'x')).toBe('unknown');
  });

  it('lets Save be pressed only once something answered SNMP at the address', () => {
    expect(saveAllowed('same')).toBe(true);
    expect(saveAllowed('different')).toBe(true);
    for (const v of ['checking', 'silent', 'unknown'] as const) {
      expect(saveAllowed(v), v).toBe(false);
    }
  });

  it('turns Save into "Change anyway" only for a different device', () => {
    expect(saveNeedsConfirm('different')).toBe(true);
    for (const v of ['same', 'checking', 'silent', 'unknown'] as const) {
      expect(saveNeedsConfirm(v), v).toBe(false);
    }
  });
});
