// SPDX-License-Identifier: AGPL-3.0-only
// Single source of truth for the node-detail sub-tabs: the whitelist, the label key, which nodes
// see each tab, and the count-pill / warning-dot rules.
//
// Visibility has THREE axes, and none of them is subsumed by the node's kind: a tab is offered
// when the node's kind is in its `kinds` list AND — if the tab is fed only by an SNMP walk — the
// node is actually polled over SNMP (ADR-119) AND — if the tab is fed by a wireless controller's
// AP inventory — the node is one (ADR-064 Inc.B3). A ping-only device is a `device` like any
// other, so the kind axis alone cannot tell it apart, and Interfaces and Neighbors are structurally
// empty on it for exactly the reason they are on a URL monitor. A wireless controller is a
// `device` like any other too, and it is the same shape of mistake one axis further out: without
// the third question every switch in the fleet would grow an AP tab with nothing behind it.
//
// Consumed by all three surfaces that host the node detail so they can never drift:
//  - NodeDetail.tsx     — renders the tab bar from NODE_DETAIL_TAB_META and the body from a
//                         `Record<NodeDetailTab, ReactNode>` (both keyed by the union below, so a
//                         tab added here without a body is a *compile* error, not a runtime bounce)
//  - NodeDetailPage.tsx — the /nodes/:id full-page route (tab ↔ URL `?tab=`)
//  - NodesPage.tsx      — the /nodes split-view inline host (validates the pane's active tab)
//
// This used to be three separate literal arrays: when the Flow tab (ADR-031) was added, the
// split-view host's copy was missed, so the Flow button rendered but clicking it validated against
// a whitelist without 'flow' and bounced back to Overview. Sharing the array fixed the three hosts,
// but the tab bar and the body switch inside NodeDetail.tsx stayed hand-written literals — the same
// bug was still reachable one level down. Keying every per-tab concern off `NodeDetailTab` makes it
// structurally impossible: TypeScript requires each Record to be exhaustive.
//
// Adding a tab: extend NODE_DETAIL_TABS, add its NODE_DETAIL_TAB_META entry (including `kinds`,
// `needsSnmp` and `needsWlanController`, all required so the three visibility questions get
// answered) and
// its body element in NodeDetail.tsx (all enforced by the compiler), and add `tabs.<key>` to the
// `nodes` EN+JA locales.

import {
  NODE_KINDS,
  type CloudDeviceKind,
  type InterfaceRow,
  type NodeKind,
  type NodeState,
  type NodeVlan,
  type WirelessControllerSummary,
} from '../../types/api';
import { isMerakiAccessPoint } from '../../lib/nodeKind';

export const NODE_DETAIL_TABS = [
  'overview',
  // Second, not last: on a wireless controller the AP list is why the page was opened. Every other
  // node hides it, so the ordering change is invisible outside the one kind it is for.
  'ap',
  'interfaces',
  // Right of Interfaces (ADR-257): the same ports, read per VLAN, and its counts open Interfaces.
  'vlans',
  'neighbors',
  'collection',
  'config',
  // Left of Events (ADR-275): what Yagra concluded about the node, beside what the node itself sent.
  'alerts',
  'events',
  'flow',
] as const;

/** A valid node-detail sub-tab key. */
export type NodeDetailTab = (typeof NODE_DETAIL_TABS)[number];

/** The URL-key prefix for a tab's filter row (ADR-153 decision 3).
 *
 *  A node's tabs share the query string with the page that hosts them — on `/nodes` that is the
 *  inventory tree, whose `kind` is the Events tab's `kind` too, and Neighbors and Flow both have a
 *  `peer` and a `proto`. So every tab's keys are `<tab>.<column>`, derived from the tab key rather
 *  than written per tab, and `filterSpecRegistry.test.ts`'s route ledger checks the result is
 *  disjoint. ⚠️ Renaming a tab key renames its filters' URL keys, and old links to them stop
 *  narrowing — the same trade `tableIds.ts` names for column widths. */
export function nodeTabFilterPrefix(tab: NodeDetailTab): string {
  return `${tab}.`;
}

/** Normalize an arbitrary tab string (URL param, stored state) to a known tab; unknown ⇒ 'overview'. */
export function normalizeNodeDetailTab(tab: string): NodeDetailTab {
  return (NODE_DETAIL_TABS as readonly string[]).includes(tab)
    ? (tab as NodeDetailTab)
    : 'overview';
}

/** The tab a host should request: the one the **URL names**, and only failing that the one the
 *  operator last clicked (ADR-134).
 *
 *  The URL stays the source of truth, so a `?tab=` link opens what it says and a reload restores
 *  it. What the memory answers is every *other* arrival, which is most of them: the inventory split
 *  deletes `tab` when a new row is picked, and every `navigate('/nodes/<id>')` in the app carries no
 *  query at all — so comparing one tab across a stack of switches used to mean re-clicking it on
 *  every node.
 *
 *  ⚠️ **A tab string the build cannot read is not a reason to consult the memory.** `?tab=bogus`
 *  keeps its long-standing behaviour (render Overview, leave the param alone) because only an
 *  *empty* param falls through — reading the memory there would make a broken link open something
 *  else entirely, and the caller would have no way to tell which happened.
 *
 *  Nothing here checks whether the node *offers* the tab: that is `resolveNodeDetailTab`'s job and
 *  it needs the loaded node, which no host has yet at this point. */
export function requestedNodeDetailTab(param: string, remembered: string): NodeDetailTab {
  return normalizeNodeDetailTab(param || remembered);
}

/** Every kind — the tabs that mean something whatever the node is. */
const ALL_KINDS: readonly NodeKind[] = NODE_KINDS;

/** Only an ordinary device. `scheduler/assemble.rs::assemble_node_jobs` returns *before* the ICMP and SNMP
 *  branches for a URL or DNS monitor (one HTTP/DNS job and nothing else), and a Meraki node emits
 *  no per-node job at all — it is polled by the org collector. So there is never an ifTable walk,
 *  never a CDP/LLDP walk, and never a NetFlow export to attribute. These tabs are not "empty for
 *  now"; they are structurally unreachable, which is why hiding them loses nothing.
 *
 *  ⚠️ For the two SNMP-fed tabs this list is necessary and **not sufficient**: a ping-only node is
 *  a `device` and passes it. That half is `needsSnmp`. */
const DEVICE_ONLY: readonly NodeKind[] = ['device'];

/** Every kind whose `interfaces` rows something else writes: an ordinary device (its own ifTable
 *  walk), an access point whose controller answers for it (ADR-064 Inc.C), and a Meraki node —
 *  whose switch-port collect writes one row per port (ADR-167).
 *
 *  An AP node is never polled itself, so it has no ifTable walk of its own — but its controller's
 *  radio walk writes `interfaces` rows for it, one per radio, and those are as real as any port. A
 *  Meraki switch is not walked either, and its ports are read from the Dashboard. Neighbours have a
 *  Dashboard source for a Meraki switch only ([`NEIGHBOR_KINDS`], ADR-181); flow has none.
 *
 *  ⚠️ Necessary and **not sufficient** for a Meraki node: only a switch has ports and only an access
 *  point has radios. An MX passes this list, and [`interfacesFed`] is what keeps the tab off it. */
const INTERFACE_KINDS: readonly NodeKind[] = ['device', 'wireless_ap', 'meraki', 'cloud'];

/** Every kind whose `node_neighbors` row something writes: an ordinary device (its own CDP/LLDP
 *  walk) and a Meraki node — whose switch-port collect reads each port's LLDP/CDP from the
 *  Dashboard (ADR-181). Necessary, not sufficient: only a Meraki switch, MX or MR is read, and
 *  [`neighborsFed`] is what keeps the tab off the other Meraki products. */
const NEIGHBOR_KINDS: readonly NodeKind[] = ['device', 'meraki'];

/**
 * What the tab rules ask about a node. Both facts come off the `NodeDetail` the pane has already
 * loaded, so deciding which tabs to draw costs no extra fetch.
 *
 * 🚨 `snmpConfigured` is the **server's** answer (`NodeDetail.snmp_configured`), never
 * `!!node.credential_id`. The scheduler falls back to the deployment-wide `YAGRA_SNMP_COMMUNITY`
 * for nodes with no bound credential, so on such a deployment a null `credential_id` still means a
 * device that is walked and has interface rows — and hiding its tabs would hide real data with
 * nothing on screen to say why (ADR-119 decision 2).
 */
export interface NodeDetailSubject {
  kind: NodeKind;
  snmpConfigured: boolean;
  /** True when this node is a wireless controller — i.e. `NodeDetail.wireless.controller` is set.
   *
   *  🚨 That row exists once the node has **reported an AP inventory** or been given import
   *  settings, not when its profile was attached. So a freshly profiled AC shows no AP tab until
   *  its first successful WLAN walk lands, and during that window there is no on-screen way to
   *  turn importing on (ADR-064 Inc.B3 — known, and measured in the lab rather than guessed at). */
  isWlanController: boolean;
  /** A Meraki node's product type as the Dashboard names it (`switch`, `appliance`, `wireless`, …)
   *  — `NodeDetail.meraki_device.product_type` — and `null` on every other node. Only a switch has
   *  ports and only an access point has radios for the Interfaces tab to list (ADR-167 decision 13,
   *  ADR-168 decision 11). */
  merakiProductType: string | null;
  /** What a cloud-managed device is to its service, and `null` on every other node. Only an access
   *  point's radios are read, so only it has rows for the Interfaces tab (ADR-299). */
  cloudDeviceKind: CloudDeviceKind | null;
  /** Whether this node's VLANs are read — `NodeDetail.vlans_read` (ADR-257 decision 8). The
   *  server's answer, never re-derived from the vendor here: which makers have a VLAN walk is decided
   *  in one place, `api::vlans::vlans_read_for`. */
  vlansRead: boolean;
}

/** Live node facts the tab bar decorates itself from. Kept free of React types so the badge/warn
 *  rules stay pure and unit-testable next to the whitelist they belong to. */
export interface NodeDetailTabStats {
  interfaces: InterfaceRow[];
  /** Templates attached to the node's profile; null while still loading. */
  collCount: number | null;
  /** The same fact as [`NodeDetailSubject.snmpConfigured`], read from the same field — so the
   *  warning dot and the visible tab set cannot answer "is this node polled over SNMP" differently. */
  hasSnmp: boolean;
  state: NodeState;
  /** The controller summary off the same `NodeDetail` the pane already loaded — so the AP pill
   *  costs no extra fetch, the way the Interfaces pill reads rows the pane already has. Null on
   *  every node that is not a controller. */
  wlanController: WirelessControllerSummary | null;
  /** The config backup asks for a fix or the device is unsaved (ADR-240 decision 5,
   *  `configBackupForm.ts::needsAttention`). False until read, and on a node with no Config tab. */
  configAttention: boolean;
  /** The node's VLANs (ADR-257); empty until read, and on a node with no VLANs tab. */
  vlans: NodeVlan[];
}

/** Per-tab presentation rules. `labelKey` resolves in the `nodes` i18n namespace. */
export interface NodeDetailTabMeta {
  labelKey: string;
  /** Which node kinds see this tab. **Required on purpose** — a new tab cannot compile without
   *  someone deciding who it is for, which is the same "the compiler demands an entry" rule the
   *  rest of this file rests on. `visibleNodeDetailTabs` is *derived* from these lists rather than
   *  being a second hand-written map, because a hardcoded list that also feeds a visibility guard
   *  makes the guard the dangerous copy (ui-conventions.md, the `metricCards.ts` lesson). */
  kinds: readonly NodeKind[];
  /** True when every row this tab can show comes from a walk of the node's ports — its own SNMP
   *  walk, its controller's, or its Meraki switch-port collect — so a node none of those reach
   *  would be offered the tab only to find it structurally empty. Which of them reaches a node is
   *  [`interfacesFed`]'s answer, per kind.
   *
   *  **Required for the same reason `kinds` is** — a new tab cannot compile until someone decides,
   *  and the visible set stays *derived* from these two rather than becoming a third hand-written
   *  map.
   *
   *  ⚠️ Answer it about the tab's **data source**, not about which nodes usually have rows. Events
   *  and Flow are `false`: syslog, traps and NetFlow are attributed by the device's address, so a
   *  ping-only node can legitimately have both (ADR-119 decision 1). */
  needsSnmp: boolean;
  /** True when every row this tab can show comes from a wireless controller's AP inventory, so a
   *  node that is not a controller would be offered a structurally empty tab.
   *
   *  **Required for the same reason the other two are.** A controller is a `device` and is polled
   *  over SNMP, so it passes both of the older axes — meaning the AP tab would appear on every
   *  switch, router and firewall in the fleet if this question did not exist (ADR-064 Inc.B3). */
  needsWlanController: boolean;
  /** True when the tab charts over the node detail's one time window, so the range control at the
   *  right end of the tab row is drawn while it is open (ADR-272 decision 4). **Required**, like the
   *  three above: a new tab that charts something cannot ship with no way to change its window,
   *  which is exactly what the Wi-Fi AP Overview did before the control moved to the tab row. */
  usesRange: boolean;
  /** Count pill after the label. Return null for "no pill" (unknown or zero). */
  badge?: (s: NodeDetailTabStats) => number | null;
  /** Warning dot after the label — the tab needs attention. */
  warn?: (s: NodeDetailTabStats) => boolean;
}

export const NODE_DETAIL_TAB_META: Record<NodeDetailTab, NodeDetailTabMeta> = {
  overview: {
    labelKey: 'tabs.overview',
    kinds: ALL_KINDS,
    needsSnmp: false,
    needsWlanController: false,
    usesRange: true,
  },
  // A wireless controller only. `kinds` and `needsSnmp` are both true of every switch in the
  // fleet, so `needsWlanController` is the one that actually decides this tab — see its doc.
  // The pill counts what the controller REPORTS, not what was imported: an AC reporting 30 APs of
  // which none is a node yet is exactly the state this tab exists to get an operator out of.
  ap: {
    labelKey: 'tabs.ap',
    kinds: DEVICE_ONLY,
    needsSnmp: true,
    needsWlanController: true,
    usesRange: false,
    badge: (s) => s.wlanController?.aps_reported || null,
    // The controller saw more APs than `max_aps` allows, so the inventory is truncated and the
    // ones past the cap are invisible to Yagra — a number in the list that quietly means "and
    // others". The card says how many; the dot says to go and look.
    warn: (s) => (s.wlanController?.aps_over_cap ?? 0) > 0,
  },
  // With no SNMP behind it there is nothing to list — and nothing to explain either, which is why
  // the tab goes rather than growing an empty state.
  //
  // ⚠️ **The ifTable walk is no longer the only writer of `interfaces`.** A wireless controller
  // writes a row per radio onto each of its access points (ADR-064 Inc.C), so an AP node's rows
  // come from a walk of a *different* node; and a Meraki switch's ports come from the Dashboard
  // (ADR-167). That is why this tab takes `INTERFACE_KINDS` and why `interfacesFed` asks per kind.
  interfaces: {
    labelKey: 'tabs.interfaces',
    kinds: INTERFACE_KINDS,
    needsSnmp: true,
    needsWlanController: false,
    usesRange: true,
    badge: (s) => s.interfaces.length || null,
    warn: (s) => s.interfaces.some((r) => r.oper_status != null && r.oper_status !== 1),
  },
  // A Cisco or Huawei device, a Meraki switch or MX (ADR-257). `needsSnmp` is answered by the
  // server's `vlansRead` for this tab — the maker decides it, which neither the kind nor SNMP does.
  // The dot: a port uses a VLAN the device's own table does not define.
  vlans: {
    labelKey: 'tabs.vlans',
    kinds: ['device', 'meraki'],
    needsSnmp: true,
    needsWlanController: false,
    usesRange: false,
    badge: (s) => s.vlans.length || null,
    warn: (s) => s.vlans.some((v) => v.defined === false),
  },
  // No badge: the count would need a second fetch on every tab-bar render, and adjacency is not
  // something a number in a pill answers ("2 neighbours" tells an operator nothing they wanted).
  // `needsSnmp` is answered by [`neighborsFed`] for this tab, not [`interfacesFed`]: the two
  // sets of Meraki products differ — an MX has neighbours and no ports (ADR-181 decision 9).
  neighbors: {
    labelKey: 'tabs.neighbors',
    kinds: NEIGHBOR_KINDS,
    needsSnmp: true,
    needsWlanController: false,
    usesRange: false,
  },
  // Every kind: since ADR-046 this tab is the node's *metric inventory*, not its SNMP collection
  // set, so it is the only place a URL monitor's http_* / extracted values or a DNS monitor's
  // dns_up / dns_resolve_ms can be charted at all.
  // Never hidden by the SNMP axis, and that is load-bearing rather than incidental: since ADR-046
  // this tab is the node's metric *inventory*, so a ping-only node's `icmp_rtt_ms` lives here — and
  // it is where the screen says `ICMP-only node`, which is the answer to "where did Interfaces go"
  // (ADR-055 R6, ADR-119 decision 4). Hide it and the removal becomes unexplained.
  collection: {
    labelKey: 'tabs.collection',
    kinds: ALL_KINDS,
    needsSnmp: false,
    needsWlanController: false,
    usesRange: true,
    // `|| null` per the doc above: a URL/DNS monitor's built-in profile attaches no SNMP templates,
    // and a bare `Collection 0` pill reads as a fault rather than as "not applicable".
    // ⚠️ Follow-up, deliberately not fixed here: this counts the profile's templates while the tab
    // body lists the ADR-046 inventory, so the pill and the screen answer different questions.
    // Reconciling them means pulling `fetchNodeMetrics` onto the tab-bar render path.
    badge: (s) => s.collCount || null,
    // An SNMP-bound node we cannot currently reach: its collection is configured but not landing.
    warn: (s) => s.hasSnmp && (s.state === 'unreachable' || s.state === 'unknown'),
  },
  // Meraki keeps this — Meraki appliances do export syslog, and an operator can bind a webhook
  // source straight to a node. URL and DNS monitors do not: a DNS monitor's address is 0.0.0.0
  // when it uses the system resolver, so nothing can correlate to it.
  // ⚠️ Known hazard worth a thread for whoever traces "my syslog disappeared": `repo.rs`'s
  // address_map is built with `or_insert` — first row wins — and a URL monitor's `address` is its
  // *target's* resolved IP. A monitor can therefore shadow a real inventory device and be
  // attributed its syslog/traps. Hiding Events here hides the symptom of that misattribution too;
  // the events themselves stay reachable at /events?node_id=<id>.
  // ⚠️ `needsSnmp: false` on both, deliberately. Neither is fed by a walk: syslog and traps are
  // attributed by the device's source address and NetFlow by the exporter's, so a ping-only node
  // can have rows in either. Hiding them with the SNMP axis was asked for and declined on that
  // evidence (ADR-119 decision 1).
  // An imported AP keeps it too: an AP that has a management address can send syslog of its own.
  // Config backup through the bundled oxidized (ADR-210 stage 2). A device only: a URL or DNS
  // monitor has no command line, and Meraki gear is configured in the Dashboard, which oxidized has
  // no model for. `needsSnmp: false` — the config is read over SSH or telnet, so a ping-only switch
  // can be backed up too.
  config: {
    labelKey: 'tabs.config',
    kinds: DEVICE_ONLY,
    needsSnmp: false,
    needsWlanController: false,
    usesRange: false,
    warn: (s) => s.configAttention,
  },
  // Every kind and every way of polling: each one can raise an alert, a liveness one at least
  // (ADR-275 decision 1). No badge and no dot — counting would mean one more read per tab-bar
  // render, and what is open NOW is the header's state badge (ADR-238).
  alerts: {
    labelKey: 'tabs.alerts',
    kinds: ALL_KINDS,
    needsSnmp: false,
    needsWlanController: false,
    // The window is the When column's filter, as on History: the log reaches further back than the
    // node page's range control offers (ADR-275 decision 3).
    usesRange: false,
  },
  events: {
    labelKey: 'tabs.events',
    kinds: ['device', 'meraki', 'cloud', 'wireless_ap'],
    needsSnmp: false,
    needsWlanController: false,
    usesRange: false,
  },
  flow: {
    labelKey: 'tabs.flow',
    kinds: DEVICE_ONLY,
    needsSnmp: false,
    needsWlanController: false,
    usesRange: true,
  },
};

/** The tabs this node shows, in `NODE_DETAIL_TABS` order.
 *
 *  Derived, never declared: ordering comes from the array and membership from each entry's
 *  `kinds` and `needsSnmp`, so there is no second list to forget. A `Record<NodeKind,
 *  NodeDetailTab[]>` would be keyed by the wrong set — adding one tab would mean editing four
 *  rows, and missing one of them is precisely the ADR-031 bug this file exists to prevent. The
 *  SNMP axis makes that worse rather than better: keyed by kind × SNMP it would be eight rows.
 *
 *  The three axes are ANDed and none subsumes the others — a URL monitor fails `kinds` for
 *  Interfaces, a ping-only device passes `kinds` and fails `needsSnmp`. */
/** Whether something walks this node's ports — what the `needsSnmp` tabs are fed by. Asked per
 *  kind, exhaustively, so the next kind has to answer it (ADR-167 decision 13).
 *
 *  * A device: its own SNMP walk, when it has one.
 *  * An access point: its controller's walk. It has no SNMP credential and never will (ADR-064), so
 *    asking `snmpConfigured` alone hid the radios a controller had already collected.
 *  * A Meraki node: its organization's switch-port collect for a switch, and its wireless collect
 *    for an access point, whose radios are rows as a controller-walked AP's are (ADR-168). An MX has
 *    neither. `snmpConfigured` is not asked: it is true of every node on a deployment with a
 *    default community in its environment, and asking it offered every Meraki node an empty tab.
 *  * A cloud-managed device: its organization's collect for an access point's radios (ADR-299).
 *  * A URL or DNS monitor: nothing. */
export function interfacesFed(node: NodeDetailSubject): boolean {
  switch (node.kind) {
    case 'device':
      return node.snmpConfigured;
    case 'wireless_ap':
      return true;
    case 'meraki':
      return (
        node.merakiProductType?.trim().toLowerCase() === 'switch' ||
        isMerakiAccessPoint(node.merakiProductType)
      );
    case 'cloud':
      return node.cloudDeviceKind === 'access_point';
    case 'url':
    case 'dns':
      return false;
    default: {
      const unreachable: never = node.kind;
      return unreachable;
    }
  }
}

/** Whether something reads this node's CDP/LLDP neighbours — what the Neighbors tab is fed by
 *  (ADR-181 decision 9). A device: its own SNMP walk, when it has one. A Meraki node: a switch, from its
 *  organization's switch-port collect, and an MX or an MR, read one device at a time by the
 *  inventory sync (ADR-181 Inc.3, Inc.5). Nothing else. Exhaustive, so the next kind has to answer
 *  it. */
export function neighborsFed(node: NodeDetailSubject): boolean {
  switch (node.kind) {
    case 'device':
      return node.snmpConfigured;
    case 'meraki':
      return ['switch', 'appliance', 'wireless'].includes(node.merakiProductType?.trim().toLowerCase() ?? '');
    case 'wireless_ap':
    case 'cloud':
    case 'url':
    case 'dns':
      return false;
    default: {
      const unreachable: never = node.kind;
      return unreachable;
    }
  }
}

/** Whether a `needsSnmp` tab has something feeding it on this node: Neighbors and VLANs each have
 *  their own answer, every other such tab reads the node's ports. */
function walkFeeds(tab: NodeDetailTab, node: NodeDetailSubject): boolean {
  if (tab === 'neighbors') return neighborsFed(node);
  if (tab === 'vlans') return node.vlansRead;
  return interfacesFed(node);
}

export function visibleNodeDetailTabs(node: NodeDetailSubject): readonly NodeDetailTab[] {
  return NODE_DETAIL_TABS.filter((tab) => {
    const meta = NODE_DETAIL_TAB_META[tab];
    return (
      meta.kinds.includes(node.kind) &&
      (!meta.needsSnmp || walkFeeds(tab, node)) &&
      (node.isWlanController || !meta.needsWlanController)
    );
  });
}

/** Normalize, then reject a tab this node does not show.
 *
 *  `node === null` means "not known yet" and behaves exactly like [`normalizeNodeDetailTab`] —
 *  the two URL hosts never load the node, and `NodeDetail` renders a loading pane until it has.
 *  Without the check a bookmarked `?tab=flow` on a DNS node, or `?tab=interfaces` on a ping-only
 *  one, would index into the (exhaustive) body map and paint a tab whose button is not in the bar:
 *  the mirror image of the bug in the header comment. Falling back to `overview` is safe for every
 *  node — `tabs.test.ts` pins that. */
export function resolveNodeDetailTab(
  tab: string,
  node: NodeDetailSubject | null,
): NodeDetailTab {
  const normalized = normalizeNodeDetailTab(tab);
  if (node === null) return normalized;
  return visibleNodeDetailTabs(node).includes(normalized) ? normalized : 'overview';
}
