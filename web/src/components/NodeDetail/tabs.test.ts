// SPDX-License-Identifier: AGPL-3.0-only
import { describe, it, expect } from 'vitest';
import {
  NODE_DETAIL_TAB_META,
  NODE_DETAIL_TABS,
  interfacesFed,
  normalizeNodeDetailTab,
  requestedNodeDetailTab,
  resolveNodeDetailTab,
  visibleNodeDetailTabs,
  type NodeDetailSubject,
  type NodeDetailTabStats,
} from './tabs';
import { NODE_KINDS, type InterfaceRow } from '../../types/api';

// Regression guard for the ADR-031 Flow-tab bug: the node-detail tab whitelist was duplicated
// across NodeDetail.tsx, NodeDetailPage.tsx, and NodesPage.tsx (the split-view host). The
// split-view copy was missed when Flow was added, so the Flow button rendered but clicking it
// bounced back to Overview. All three now import NODE_DETAIL_TABS, and the tab bar + body inside
// NodeDetail.tsx are `Record<NodeDetailTab, …>` maps, so the compiler rejects a half-added tab.
// These tests pin the shared source, the normalization, and the badge/warn rules the bar reads.
describe('node-detail tabs', () => {
  it('whitelists every rendered tab, including flow', () => {
    expect([...NODE_DETAIL_TABS]).toEqual([
      'overview',
      'ap',
      'interfaces',
      'vlans',
      'neighbors',
      'collection',
      'config',
      'alerts',
      'events',
      'flow',
    ]);
    expect(NODE_DETAIL_TABS).toContain('flow');
  });

  it('normalizes a known tab to itself (so the split view keeps it selected)', () => {
    for (const tab of NODE_DETAIL_TABS) {
      expect(normalizeNodeDetailTab(tab)).toBe(tab);
    }
  });

  it('falls back to overview for unknown, empty, or wrong-case tabs', () => {
    expect(normalizeNodeDetailTab('')).toBe('overview');
    expect(normalizeNodeDetailTab('bogus')).toBe('overview');
    expect(normalizeNodeDetailTab('FLOW')).toBe('overview');
  });

  it('gives every whitelisted tab a label key, and defines no orphan entries', () => {
    expect(Object.keys(NODE_DETAIL_TAB_META).sort()).toEqual([...NODE_DETAIL_TABS].sort());
    const keys = Object.values(NODE_DETAIL_TAB_META).map((m) => m.labelKey);
    expect(new Set(keys).size).toBe(keys.length);
    for (const k of keys) expect(k).toMatch(/^tabs\./);
  });
});

// Which nodes see which tabs. A URL or DNS monitor produces one HTTP/DNS job and nothing else
// (scheduler/assemble.rs::assemble_node_jobs returns before the ICMP and SNMP branches), and a Meraki node
// emits no per-node job at all — so Flow is structurally unreachable for them, and Interfaces /
// Neighbors are reachable only where the org collector reads a source (ADR-167, ADR-181). A ping-only device is the same argument on the other axis: it is a
// device, but with no SNMP auth resolved it gets an ICMP job and nothing else (ADR-119).

/** Every node the rules can be asked about: each kind, with SNMP configured and without.
 *
 *  🚨 Iterating `NODE_KINDS` alone is what these structural tests used to do, and it leaves the
 *  ping-only device — the whole case ADR-119 exists for — unexercised while every one of them
 *  still passes. Cross the two axes here, once, so no test below can forget the second. */
const SUBJECTS: NodeDetailSubject[] = NODE_KINDS.flatMap((kind) => [
  { kind, snmpConfigured: true, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false },
  { kind, snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false },
  // The third axis is a device that is also a wireless controller — the only subject that sees
  // the AP tab, and the one every "is this tab reachable at all" assertion needs in the set.
  { kind, snmpConfigured: true, isWlanController: true, merakiProductType: null, cloudDeviceKind: null, vlansRead: false },
  // The fifth (ADR-257): a maker whose VLANs are read — the server's `vlans_read`.
  { kind, snmpConfigured: true, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: true },
  // A cloud-managed access point, whose radios are rows (ADR-299).
  { kind, snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: 'access_point', vlansRead: false },
  // The fourth: a Meraki node is a switch, an appliance or an access point, and only the first
  // has ports (ADR-167). Crossed with SNMP, because a default community makes it read true.
  ...(['switch', 'appliance', 'wireless'] as const).flatMap((merakiProductType) =>
    [true, false].map((snmpConfigured) => ({
      kind,
      snmpConfigured,
      isWlanController: false,
      merakiProductType,
      cloudDeviceKind: null,
      vlansRead: merakiProductType !== 'wireless',
    })),
  ),
]);
const label = (n: NodeDetailSubject) =>
  `${n.kind}/${n.snmpConfigured ? 'snmp' : 'ping-only'}${n.isWlanController ? '/wlc' : ''}` +
  (n.merakiProductType ? `/${n.merakiProductType}` : '') +
  (n.cloudDeviceKind ? `/${n.cloudDeviceKind}` : '');

describe('node-detail tab visibility', () => {
  // ADR-064 Inc.C. An access point is never polled itself, so `snmpConfigured` is false on every
  // one of them — and asking only that question hid the radios its controller had already
  // collected. The two halves are separate and both are needed: `kinds` lets the tab through for
  // this node kind, and `interfacesFed` lets it through despite the node having no credential.
  it('shows Interfaces on an access point, whose rows come from its controller', () => {
    const ap = { kind: 'wireless_ap' as const, snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false };
    expect(visibleNodeDetailTabs(ap)).toContain('interfaces');
    // And only Interfaces: neighbours and flow have no controller-side equivalent, so opening
    // them would promise a tab nothing can ever fill.
    expect(visibleNodeDetailTabs(ap)).not.toContain('neighbors');
    expect(visibleNodeDetailTabs(ap)).not.toContain('flow');
  });

  // The other side of the same rule: widening it for access points must not widen it for a
  // device nobody gave an SNMP credential, which is the case ADR-119 exists for.
  // ADR-167 decision 13. A Meraki switch's ports come from its organization's switch-port collect, so it
  // gets the tab — whatever the SNMP flag says, because it is never walked. ADR-168: an access
  // point's radios come from the wireless collect, as rows, so it gets the tab too.
  it('shows Interfaces on a Meraki switch or access point and on no other Meraki node', () => {
    for (const snmpConfigured of [true, false]) {
      const node = (merakiProductType: string | null) => ({
        kind: 'meraki' as const,
        snmpConfigured,
        isWlanController: false,
        merakiProductType,
        cloudDeviceKind: null,
        vlansRead: false,
      });
      expect(visibleNodeDetailTabs(node('switch'))).toContain('interfaces');
      // The Dashboard's spelling is not trusted to stay lower case.
      expect(visibleNodeDetailTabs(node('Switch'))).toContain('interfaces');
      expect(visibleNodeDetailTabs(node('wireless'))).toContain('interfaces');
      expect(visibleNodeDetailTabs(node(' Wireless '))).toContain('interfaces');
      // 🚨 The case the per-kind rule exists for: `snmpConfigured` is true of every node on a
      // deployment with a default community, and the old rule offered an MX an empty tab.
      for (const other of ['appliance', 'camera', 'cellularGateway', null]) {
        expect(visibleNodeDetailTabs(node(other)), `${other}`).not.toContain('interfaces');
      }
      // ADR-181: a switch's, (Inc.3) an MX's and (Inc.5) an MR's neighbours are read from the
      // Dashboard — no other product's are.
      expect(visibleNodeDetailTabs(node('switch'))).toContain('neighbors');
      expect(visibleNodeDetailTabs(node(' Switch '))).toContain('neighbors');
      expect(visibleNodeDetailTabs(node('appliance'))).toContain('neighbors');
      expect(visibleNodeDetailTabs(node('wireless'))).toContain('neighbors');
      for (const other of ['camera', 'sensor', 'cellularGateway', null]) {
        expect(visibleNodeDetailTabs(node(other)), `${other}`).not.toContain('neighbors');
      }
      // Flow has no Meraki source at all.
      expect(visibleNodeDetailTabs(node('switch'))).not.toContain('flow');
    }
  });

  it('asks every kind whether its ports are walked, and the answer is per kind', () => {
    const base = { snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false };
    expect(interfacesFed({ ...base, kind: 'device' })).toBe(false);
    expect(interfacesFed({ ...base, kind: 'device', snmpConfigured: true })).toBe(true);
    expect(interfacesFed({ ...base, kind: 'wireless_ap' })).toBe(true);
    expect(interfacesFed({ ...base, kind: 'meraki', snmpConfigured: true })).toBe(false);
    expect(interfacesFed({ ...base, kind: 'meraki', merakiProductType: 'switch' })).toBe(true);
    expect(interfacesFed({ ...base, kind: 'meraki', merakiProductType: 'wireless' })).toBe(true);
    expect(interfacesFed({ ...base, kind: 'meraki', merakiProductType: 'appliance' })).toBe(false);
    // ADR-299: only an access point's radios are read, whatever a default community says.
    expect(interfacesFed({ ...base, kind: 'cloud', cloudDeviceKind: 'access_point' })).toBe(true);
    expect(interfacesFed({ ...base, kind: 'cloud', cloudDeviceKind: 'switch', snmpConfigured: true })).toBe(false);
    expect(interfacesFed({ ...base, kind: 'cloud', cloudDeviceKind: 'gateway', snmpConfigured: true })).toBe(false);
    expect(interfacesFed({ ...base, kind: 'cloud', snmpConfigured: true })).toBe(false);
    expect(interfacesFed({ ...base, kind: 'url', snmpConfigured: true })).toBe(false);
    expect(interfacesFed({ ...base, kind: 'dns', snmpConfigured: true })).toBe(false);
  });

  it('still hides Interfaces on a ping-only device', () => {
    const pingOnly = { kind: 'device' as const, snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false };
    expect(visibleNodeDetailTabs(pingOnly)).not.toContain('interfaces');
  });

  it('gives every whitelisted tab a non-empty list of real node kinds', () => {
    for (const tab of NODE_DETAIL_TABS) {
      const kinds = NODE_DETAIL_TAB_META[tab].kinds;
      expect(kinds.length, tab).toBeGreaterThan(0);
      for (const k of kinds) expect(NODE_KINDS, tab).toContain(k);
      expect(new Set(kinds).size, tab).toBe(kinds.length);
    }
  });

  // The recognition test for the second axis. Without it every assertion here is satisfiable by a
  // `needsSnmp` nothing reads — which is exactly what an under-reporting check looks like.
  it('actually narrows a device when SNMP is not configured', () => {
    const withSnmp = visibleNodeDetailTabs({ kind: 'device', snmpConfigured: true, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false });
    const without = visibleNodeDetailTabs({ kind: 'device', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false });
    expect(without.length).toBeLessThan(withSnmp.length);
    for (const tab of without) expect(withSnmp, tab).toContain(tab);
    expect(NODE_DETAIL_TABS.filter((t) => NODE_DETAIL_TAB_META[t].needsSnmp).length).toBeGreaterThan(
      0,
    );
  });

  // Load-bearing: 'overview' being visible everywhere is what makes resolveNodeDetailTab's
  // fallback terminate, and what makes NodesPage's "a fresh selection starts on Overview" path
  // (it deletes the ?tab= param) valid for every node. Do not narrow it.
  it('shows every node at least the overview tab', () => {
    for (const n of SUBJECTS) {
      expect(visibleNodeDetailTabs(n), label(n)).toContain('overview');
    }
  });

  // An orphan tab would be a dead body element and a dead locale key that i18n parity still passes.
  it('shows every tab to at least one node', () => {
    const shown = new Set(SUBJECTS.flatMap((n) => visibleNodeDetailTabs(n)));
    expect([...shown].sort()).toEqual([...NODE_DETAIL_TABS].sort());
  });

  it('pins the node → tab matrix', () => {
    const tabs = (
      kind: NodeDetailSubject['kind'],
      snmpConfigured: boolean,
      isWlanController = false,
      merakiProductType: string | null = null,
      vlansRead = false,
    ) => [
      ...visibleNodeDetailTabs({ kind, snmpConfigured, isWlanController, merakiProductType, cloudDeviceKind: null, vlansRead }),
    ];
    // An ordinary SNMP device sees everything EXCEPT the AP tab, and that exclusion is the whole
    // point of the third axis: a switch passes `kinds` and `needsSnmp` exactly as a controller
    // does, so without it every device in the fleet would grow an AP tab with nothing behind it.
    // VLANs too, until the server says its maker's VLANs are read (ADR-257).
    expect(tabs('device', true)).toEqual(
      [...NODE_DETAIL_TABS].filter((tab) => tab !== 'ap' && tab !== 'vlans'),
    );
    expect(tabs('device', true, false, null, true)).toEqual(
      [...NODE_DETAIL_TABS].filter((tab) => tab !== 'ap'),
    );
    // The same device, once a controller inventory has arrived for it: now the whole registry.
    expect(tabs('device', true, true, null, true)).toEqual([...NODE_DETAIL_TABS]);
    // And the AP tab is the only thing that changes — the wireless answer must not disturb the
    // SNMP one, which is the mistake a single combined flag would have made.
    expect(tabs('device', false, true)).toEqual(['overview', 'collection', 'config', 'alerts', 'events', 'flow']);
    // The ADR-119 case: Interfaces and Neighbors go, Events and Flow stay — they are attributed by
    // the device's address, so a ping-only node can have rows in either.
    // Config too (ADR-210 stage 2): it is read over SSH or telnet, not SNMP.
    expect(tabs('device', false)).toEqual(['overview', 'collection', 'config', 'alerts', 'events', 'flow']);
    expect(tabs('url', true)).toEqual(['overview', 'collection', 'alerts']);
    expect(tabs('url', false)).toEqual(['overview', 'collection', 'alerts']);
    expect(tabs('dns', false)).toEqual(['overview', 'collection', 'alerts']);
    expect(tabs('meraki', false)).toEqual(['overview', 'collection', 'alerts', 'events']);
    // A default community in the environment makes `snmpConfigured` true of every node.
    expect(tabs('cloud', true)).toEqual(['overview', 'collection', 'alerts', 'events']);
    expect(tabs('meraki', true, false, 'appliance')).toEqual([
      'overview',
      'neighbors',
      'collection',
      'alerts',
      'events',
    ]);
    expect(tabs('meraki', false, false, 'switch')).toEqual([
      'overview',
      'interfaces',
      'neighbors',
      'collection',
      'alerts',
      'events',
    ]);
    // ADR-257: a Meraki switch and MX get VLANs when the server says so.
    expect(tabs('meraki', false, false, 'switch', true)).toEqual([
      'overview',
      'interfaces',
      'vlans',
      'neighbors',
      'collection',
      'alerts',
      'events',
    ]);
    expect(tabs('meraki', false, false, 'appliance', true)).toEqual([
      'overview',
      'vlans',
      'neighbors',
      'collection',
      'alerts',
      'events',
    ]);
    // A URL or DNS monitor never, whatever the flag says.
    expect(tabs('url', true, false, null, true)).toEqual(['overview', 'collection', 'alerts']);
  });

  // The bar's order comes from NODE_DETAIL_TABS, never from a per-node list, so nothing can
  // reshuffle the tabs relative to anything else.
  it('keeps the registry order for every node', () => {
    for (const n of SUBJECTS) {
      const visible = visibleNodeDetailTabs(n);
      const positions = visible.map((tab) => NODE_DETAIL_TABS.indexOf(tab));
      expect(positions, label(n)).toEqual([...positions].sort((a, b) => a - b));
    }
  });
});

describe('resolveNodeDetailTab', () => {
  it('is node-blind while the node is still unknown', () => {
    for (const tab of NODE_DETAIL_TABS) expect(resolveNodeDetailTab(tab, null)).toBe(tab);
    expect(resolveNodeDetailTab('bogus', null)).toBe('overview');
  });

  it('resolves every tab a node does show to itself', () => {
    for (const n of SUBJECTS) {
      for (const tab of visibleNodeDetailTabs(n)) {
        expect(resolveNodeDetailTab(tab, n), `${label(n)}/${tab}`).toBe(tab);
      }
    }
  });

  // The bookmarked-URL case: without this, `?tab=flow` on a DNS node — or `?tab=interfaces` on a
  // ping-only device — would paint a body whose button is not in the bar, the mirror image of the
  // ADR-031 Flow-tab bug.
  it('falls back to overview for a tab this node cannot show', () => {
    const snmpDevice: NodeDetailSubject = { kind: 'device', snmpConfigured: true, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false };
    const pingOnly: NodeDetailSubject = { kind: 'device', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false };
    expect(resolveNodeDetailTab('flow', { kind: 'dns', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false })).toBe('overview');
    expect(resolveNodeDetailTab('interfaces', { kind: 'url', snmpConfigured: true, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false })).toBe(
      'overview',
    );
    expect(resolveNodeDetailTab('events', { kind: 'url', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false })).toBe('overview');
    expect(resolveNodeDetailTab('neighbors', { kind: 'dns', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false })).toBe(
      'overview',
    );
    expect(resolveNodeDetailTab('flow', { kind: 'meraki', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false })).toBe('overview');
    // Meraki appliances do export syslog, so Events is not hidden for them.
    expect(resolveNodeDetailTab('events', { kind: 'meraki', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false })).toBe('events');
    expect(resolveNodeDetailTab('flow', snmpDevice)).toBe('flow');

    // ADR-119: the two SNMP-fed tabs bounce on a ping-only device, and the two address-attributed
    // ones do not. Both halves asserted — a rule that hid all four would satisfy only the first.
    expect(resolveNodeDetailTab('interfaces', pingOnly)).toBe('overview');
    expect(resolveNodeDetailTab('neighbors', pingOnly)).toBe('overview');
    expect(resolveNodeDetailTab('events', pingOnly)).toBe('events');
    expect(resolveNodeDetailTab('flow', pingOnly)).toBe('flow');
    expect(resolveNodeDetailTab('interfaces', snmpDevice)).toBe('interfaces');
  });

  it('rejects an unknown tab for every node', () => {
    for (const n of SUBJECTS) {
      expect(resolveNodeDetailTab('bogus', n), label(n)).toBe('overview');
      expect(resolveNodeDetailTab('', n), label(n)).toBe('overview');
      expect(resolveNodeDetailTab('FLOW', n), label(n)).toBe('overview');
    }
  });
});

const iface = (oper: number | null): InterfaceRow => ({
  ifindex: 1,
  if_name: 'eth0',
  if_alias: null,
  if_speed_bps: null,
  oper_status: oper,
  in_bps: null,
  out_bps: null,
  in_util_pct: null,
  out_util_pct: null,
  last_seen_unix: null,
  stale: false,
  addresses: [],
});

const stats = (over: Partial<NodeDetailTabStats> = {}): NodeDetailTabStats => ({
  interfaces: [],
  collCount: null,
  hasSnmp: false,
  state: 'ok',
  wlanController: null,
  configAttention: false,
  vlans: [],
  ...over,
});

describe('the VLANs tab badge and warning (ADR-257)', () => {
  const vlan = (id: number, defined: boolean | null) =>
    ({ vlan_id: id, name: null, state: null, defined, subnet: null, gateway: null }) as const;
  it('counts the VLANs and warns only on one a port uses and the device does not define', () => {
    const meta = NODE_DETAIL_TAB_META.vlans;
    expect(meta.badge?.(stats({ vlans: [vlan(1, true), vlan(20, true)] }))).toBe(2);
    expect(meta.badge?.(stats())).toBeNull();
    expect(meta.warn?.(stats({ vlans: [vlan(1, true), vlan(999, false)] }))).toBe(true);
    // Not judged (names not read, or a Meraki switch) is not a warning.
    expect(meta.warn?.(stats({ vlans: [vlan(999, null)] }))).toBe(false);
  });
});

describe('node-detail tab badges and warnings', () => {
  it('shows the interface count, but no pill when there are none', () => {
    const meta = NODE_DETAIL_TAB_META.interfaces;
    expect(meta.badge?.(stats({ interfaces: [iface(1), iface(1)] }))).toBe(2);
    expect(meta.badge?.(stats())).toBeNull();
  });

  it('warns on interfaces only when one is known-down (unknown oper_status is not a warning)', () => {
    const meta = NODE_DETAIL_TAB_META.interfaces;
    expect(meta.warn?.(stats({ interfaces: [iface(1), iface(1)] }))).toBe(false);
    expect(meta.warn?.(stats({ interfaces: [iface(1), iface(2)] }))).toBe(true);
    expect(meta.warn?.(stats({ interfaces: [iface(null)] }))).toBe(false);
  });

  it('passes the collection count through, including the loading null', () => {
    const meta = NODE_DETAIL_TAB_META.collection;
    expect(meta.badge?.(stats({ collCount: 4 }))).toBe(4);
    expect(meta.badge?.(stats({ collCount: null }))).toBeNull();
  });

  // Zero is "no pill", the same rule the interfaces badge already follows. A URL or DNS monitor's
  // built-in profile attaches no SNMP templates, so a literal `Collection 0` was reading as a
  // fault on every monitor node.
  it('shows no pill when the profile attaches no collection sets', () => {
    expect(NODE_DETAIL_TAB_META.collection.badge?.(stats({ collCount: 0 }))).toBeNull();
  });

  it('warns on collection only for an SNMP-polled node we cannot currently reach', () => {
    const meta = NODE_DETAIL_TAB_META.collection;
    expect(meta.warn?.(stats({ hasSnmp: true, state: 'unreachable' }))).toBe(true);
    expect(meta.warn?.(stats({ hasSnmp: true, state: 'unknown' }))).toBe(true);
    expect(meta.warn?.(stats({ hasSnmp: true, state: 'ok' }))).toBe(false);
    // No SNMP ⇒ nothing is expected to collect, so it is not "needs attention".
    expect(meta.warn?.(stats({ hasSnmp: false, state: 'unreachable' }))).toBe(false);
  });

  it('warns on config when the backup asks for a fix or the device is unsaved (ADR-240)', () => {
    const meta = NODE_DETAIL_TAB_META.config;
    expect(meta.warn?.(stats({ configAttention: true }))).toBe(true);
    expect(meta.warn?.(stats())).toBe(false);
    expect(meta.badge).toBeUndefined();
  });

  it('leaves the plain tabs undecorated', () => {
    for (const key of ['overview', 'alerts', 'events', 'flow'] as const) {
      expect(NODE_DETAIL_TAB_META[key].badge).toBeUndefined();
      expect(NODE_DETAIL_TAB_META[key].warn).toBeUndefined();
    }
  });
});

// The tab a host asks for when the URL is silent (ADR-134). The defect: the inventory split drops
// `?tab=` on every new selection and every in-app `navigate('/nodes/<id>')` carries no query, so
// walking a stack of switches on Interfaces meant re-clicking Interfaces on each one.
describe('which tab a host requests (ADR-134)', () => {
  it('takes the URL when it names a tab, whatever is remembered', () => {
    for (const tab of NODE_DETAIL_TABS) {
      expect(requestedNodeDetailTab(tab, 'flow')).toBe(tab);
    }
  });

  it('falls back to the remembered tab when the URL names none', () => {
    // This single line is the feature: no `?tab=`, and Interfaces stays open on the next node.
    expect(requestedNodeDetailTab('', 'interfaces')).toBe('interfaces');
    for (const tab of NODE_DETAIL_TABS) {
      expect(requestedNodeDetailTab('', tab)).toBe(tab);
    }
  });

  it('is Overview when neither says anything', () => {
    expect(requestedNodeDetailTab('', '')).toBe('overview');
  });

  // ⚠️ An unreadable param must NOT reach for the memory. `?tab=bogus` has always rendered Overview
  // and left the param alone; consulting the memory there would make a broken link silently open
  // something else, and the caller could not tell the two apart.
  it('does not consult the memory for a tab string it cannot read', () => {
    expect(requestedNodeDetailTab('bogus', 'interfaces')).toBe('overview');
    expect(requestedNodeDetailTab('INTERFACES', 'flow')).toBe('overview');
  });

  // A session written by a build that had a tab this one does not (or hand-edited storage) must not
  // pin every node to a fallback.
  it('ignores a remembered value this build does not know', () => {
    expect(requestedNodeDetailTab('', 'sensors')).toBe('overview');
  });

  // Deciding *whether the node offers* the tab is `resolveNodeDetailTab`'s job and needs the loaded
  // node, which no host has when this runs. Pinned so the two are not folded together later.
  it('does not ask whether the node offers the tab', () => {
    const pingOnly: NodeDetailSubject = { kind: 'device', snmpConfigured: false, isWlanController: false, merakiProductType: null, cloudDeviceKind: null, vlansRead: false };
    expect(requestedNodeDetailTab('', 'interfaces')).toBe('interfaces');
    expect(resolveNodeDetailTab(requestedNodeDetailTab('', 'interfaces'), pingOnly)).toBe('overview');
  });
});

// ADR-272 decision 4: the tab row draws the one range control only on a tab that charts over it.
// The four that do are pinned by name, because a `true` on a tab that charts nothing is a control
// that moves nothing — the defect this decision came from — and a `false` on one that does leaves
// its charts with no window to change.
describe('usesRange', () => {
  it('is true on exactly the tabs that chart over the shared window', () => {
    const charting = NODE_DETAIL_TABS.filter((tab) => NODE_DETAIL_TAB_META[tab].usesRange);
    expect([...charting].sort()).toEqual(['collection', 'flow', 'interfaces', 'overview']);
  });
});

// ADR-275 decision 1: every node can raise an alert, so every node has its history.
describe('the Alerts tab', () => {
  it('is offered on every kind, however it is polled, just left of Events', () => {
    for (const kind of NODE_KINDS) {
      for (const snmpConfigured of [true, false]) {
        const tabs = visibleNodeDetailTabs({
          kind,
          snmpConfigured,
          isWlanController: false,
          merakiProductType: null,
          cloudDeviceKind: null,
          vlansRead: false,
        });
        expect(tabs, `${kind} snmp=${snmpConfigured}`).toContain('alerts');
      }
    }
    expect(NODE_DETAIL_TABS.indexOf('alerts')).toBe(NODE_DETAIL_TABS.indexOf('events') - 1);
  });

  it("carries no count and no dot, and does not use the node page's range", () => {
    expect(NODE_DETAIL_TAB_META.alerts.badge).toBeUndefined();
    expect(NODE_DETAIL_TAB_META.alerts.warn).toBeUndefined();
    expect(NODE_DETAIL_TAB_META.alerts.usesRange).toBe(false);
  });
});
