// SPDX-License-Identifier: AGPL-3.0-only
// Persistent UI preferences (Zustand + persist) — layout/theme prefs survive reloads
// (coding-conventions: persistent UI prefs → persisted store; live data stays ephemeral).

import { create } from 'zustand';
import { createJSONStorage, persist, type StateStorage } from 'zustand/middleware';
import type { ColumnWidthDoc } from './lib/columnWidths';
import { withRememberedCredentials, type DiscoveryScanMemory } from './pages/discoveryScans';
import { withModalSize, type ModalResizeId, type ModalSize } from './lib/modalSize';
import type { GeoPlace } from './pages/geoProjection';
import type { LoginProtocol } from './types/api';
import { pushRecentZone } from './lib/maintenanceTime';

// localStorage when available (browser), else a no-op — keeps the store working in the Vitest
// node env (no localStorage) without a persist warning. localStorage (not sessionStorage) so UI
// prefs survive across sessions, not just the tab.
const localStore = (): StateStorage =>
  typeof localStorage !== 'undefined'
    ? localStorage
    : { getItem: () => null, setItem: () => undefined, removeItem: () => undefined };

export type Theme = 'light' | 'dark';

/** Interface language. English is the default; others are lazy-loaded (see `i18n.ts`). */
export type Language = 'en' | 'ja';

/** UI layout mode override (ADR-027). `auto` follows the viewport width (mobile < 768px); `desktop`
 *  forces the desktop shell even on a narrow screen. There is no `mobile` value — a wide screen is
 *  always desktop, so the only override worth persisting is "keep desktop". See `lib/viewport.ts`. */
export type UiMode = 'auto' | 'desktop';

/** How the interface Throughput chart's Y-axis treats the configured-bandwidth reference line.
 *  `fit` auto-fits the axis to traffic (line pinned to the top edge until traffic nears it);
 *  `capacity` pins the axis top to the bandwidth so headroom is shown as a proportion. A single
 *  global pref so toggling it on one chart applies everywhere and survives reload. */
export type ThroughputScale = 'fit' | 'capacity';

/** Which unit the interface Throughput chart plots (ADR-060). `bps` is bits per second, derived
 *  from the octet counters; `pps` is unicast packets per second, from `ifHCIn/OutUcastPkts`.
 *
 *  ⚠️ **This applies to the throughput chart alone.** The errors and discards charts beside it are
 *  packets per second and have no other form — IF-MIB counts errored and discarded frames but never
 *  their octets — so a dock-wide toggle would appear to govern three charts while changing one.
 *
 *  ⚠️ **`pps` also removes the bandwidth reference line and the capacity Y-axis**, because both come
 *  from `ifSpeed` in bits/sec. That rule lives in `throughputBandwidthOverlay`, not at the call
 *  site, so it is unit-testable. */
export type RateUnit = 'bps' | 'pps';

interface PrefsStore {
  theme: Theme;
  /** Active interface language (default English). Applied app-wide via i18next; see App.tsx. */
  language: Language;
  sidebarCollapsed: boolean;
  /** Inventory-tree groups the user has explicitly collapsed, keyed by group id. The tree
   *  defaults to fully expanded, so we persist the *collapsed* set (empty ⇒ all open) — this
   *  also means a newly-created group, absent from the map, shows expanded automatically.
   *
   *  ⚠️ **This one has a second, authoritative home: the server** (ADR-154, riding ADR-058's
   *  document), the same arrangement as `interfaceDockHeight` below. A folder is the same folder on
   *  every machine, so where it was closed follows the person. Nothing should call the setter
   *  directly — `serverPrefs.ts::setNodeTreeCollapsed` saves it, and decides what is worth saving.
   *
   *  A press made while a filter is on writes here too (`lib/nodeTree.ts::pressTwisty`); before
   *  ADR-154 it went to a set that was thrown away when the filter was cleared. */
  nodeTreeCollapsed: Readonly<Record<string, true>>;
  /** Global Y-axis mode for interface throughput charts (see [`ThroughputScale`]). */
  throughputScale: ThroughputScale;
  /** Global unit for interface throughput charts (see [`RateUnit`]). Local-only, like
   *  `throughputScale` beside it — not synced to the account (ADR-058 carries `interfaceDockHeight`
   *  alone, and splitting the two chart toggles across two homes would be the surprise). */
  rateUnit: RateUnit;
  /** Layout-mode override; `auto` follows the viewport (see [`UiMode`] / `lib/viewport.ts`). */
  uiMode: UiMode;
  /** Collapse the Nodes page inventory-tree pane to a slim rail so the node detail uses the full
   *  width (desktop only; on mobile the pane switcher governs). */
  nodesPaneCollapsed: boolean;
  /** Whether the network map in a folder's pane on the Nodes page is folded away (ADR-191 Inc.2).
   *  One boolean for every folder: folding it is a statement about the operator's screen, not
   *  about one folder. Local-only, like `nodesPaneCollapsed`. While folded the map is not fetched. */
  groupMapCollapsed: boolean;
  /** How tall the operator dragged that map, in px (ADR-191 Inc.12). `null` = never resized, so it
   *  keeps the 300px it has always had (`components/NodeDetail/groupMapHeight.ts`). Local-only and
   *  one value for every folder, like `groupMapCollapsed`. */
  groupMapHeight: number | null;
  /** How wide the operator dragged the All-nodes inventory pane, in px. `null` = never resized, so
   *  the split keeps the 312px it has always had (`pages/nodesPaneWidth.ts`).
   *
   *  ⚠️ **Local-only, and that is a decision rather than an omission** (ADR-074). The Interfaces
   *  dock height beside it follows the account (ADR-058), so the obvious move was to do the same
   *  here — but the pref this one actually sits next to is `nodesPaneCollapsed` above, which is
   *  local. "How wide is the tree" and "is the tree collapsed" are one continuum (collapsed *is* a
   *  width), and splitting a continuum across two homes is the surprise `rateUnit` documents. If
   *  this is ever promoted, promote both, and add them to `serverPrefs.ts` together. */
  nodesPaneWidth: number | null;
  /** How tall the operator dragged the node-detail Interfaces chart dock, in px (issue #65).
   *  `null` = never resized, so the dock picks a height from the container it is actually in
   *  instead of pinning whatever one window happened to be on the day it was first opened.
   *
   *  ⚠️ **This one has a second, authoritative home: the server** (ADR-058, `serverPrefs.ts`). The
   *  copy here is the local cache — it paints the first frame with no flash, and it is the whole
   *  answer when signed out, offline, or talking to a core that predates the endpoint. The sync
   *  module adopts the server's value into this field on load and mirrors writes back out; nothing
   *  else should call the setter directly. */
  interfaceDockHeight: number | null;
  /** How wide the operator dragged each table's columns, keyed by table then by column key
   *  (ADR-129). `{}` = nothing has ever been dragged, so every table keeps the tracks its columns
   *  declare.
   *
   *  ⚠️ **This one has a second, authoritative home: the server** (ADR-058, `serverPrefs.ts`) —
   *  the same arrangement as `interfaceDockHeight` above, and for the same reason: the copy here
   *  paints the first frame with no flash and is the whole answer when signed out, offline, or
   *  talking to a core that predates the endpoint. Nothing should call the setter directly.
   *
   *  ⚠️ The shape is bounded on the way in (`lib/columnWidths.ts`'s two caps) because the account
   *  document has a 32 KiB ceiling that every preference shares. */
  tableColumnWidths: ColumnWidthDoc;
  /** The last sweep an operator actually started on Discovery (ADR-134). `null` = never swept, so
   *  the form opens on its long-standing defaults.
   *
   *  Here rather than in the session stores of `store.ts` because of the question
   *  `design-guidelines.md` asks: "next time you open this, do you want it still set?" For a chart
   *  window the answer is no; for "which subnet do I sweep" it is yes — the same site is swept again
   *  next week, and re-typing the range and re-ticking the credentials is the whole complaint.
   *
   *  ⚠️ **Local-only, and not on the account** (ADR-134 decision 4). A sweep is published to a pool
   *  reachable from wherever you are, so this is closer to "where I work" than to "who I am".
   *
   *  ⚠️ Read it through `discoveryScans.ts`'s three `initial*` helpers, never field-by-field: each
   *  one has to reconcile the memory against what the deployment still has (a deleted credential, a
   *  removed pool), and that reconciliation is where the judgement is. */
  discoveryScan: DiscoveryScanMemory | null;
  /** The CLI logins last picked for config backup beside a Discovery import, in order (ADR-224
   *  Inc.3). Local-only, like [`discoveryScan`]; the switch itself is never remembered. */
  discoveryBackupLogins: string[];
  /** Those of them picked for one protocol alone (ADR-242 decision 11); the others go over both. */
  discoveryBackupProtocols: LoginProtocol[];
  /** Whether the inventory tree shows only what this account pinned (ADR-146). `null` = never set,
   *  which reads as off.
   *
   *  ⚠️ **This one has a second, authoritative home: the server** (ADR-058, `serverPrefs.ts`), because
   *  the pins it narrows to follow the account — a switch that stayed behind on one machine would
   *  narrow a tree to pins the operator set somewhere else, with no memory of pressing it here.
   *  `null` rather than `false` so a machine that never touched it does not overwrite the account's
   *  answer with a default. Nothing should call the setter directly. */
  nodeTreePinnedOnly: boolean | null;
  /** Whether the inventory tree hides folders with no nodes below them (ADR-159). `null` = never
   *  set, which reads as off.
   *
   *  ⚠️ **On the account as well** (ADR-058, `serverPrefs.ts`), for the reason
   *  [`nodeTreePinnedOnly`] is: it is a mode an operator leaves on, so a machine that kept its own
   *  answer would show a different tree from the one they set up next door. Nothing should call
   *  the setter directly. */
  nodeTreeWithNodesOnly: boolean | null;
  /** Whether Topology ▸ Geo map shades the night side of the world (ADR-189). `null` = never set,
   *  which reads as **on** — the shading is the default.
   *
   *  ⚠️ **On the account as well** (ADR-058, `serverPrefs.ts`), by the operator's choice. `null`
   *  rather than `true` so a machine that never pressed the button does not overwrite the account's
   *  "off" with the default. Nothing should call the setter directly. */
  geoMapDayNight: boolean | null;
  /** Whether Topology ▸ Geo map colours the land by elevation and the sea by depth (ADR-220).
   *  `null` = never set, which reads as **off** — the grey map is the default.
   *
   *  ⚠️ **On the account as well** (ADR-058, `serverPrefs.ts`), like `geoMapDayNight`. Nothing
   *  should call the setter directly. */
  geoMapRelief: boolean | null;
  /** The zone every time on screen is shown in (ADR-221): an IANA name. `null` = never set and
   *  `''` = the operator chose "follow the browser" — both read as the browser's own zone, and the
   *  second is kept apart so that choice reaches the account and overrides another machine's pick.
   *
   *  ⚠️ **On the account as well** (ADR-058, `serverPrefs.ts`). Nothing should call the setter
   *  directly. */
  timeZone: string | null;
  /** Where Topology ▸ Geo map was last looking (ADR-218): the centre in degrees and the zoom as a
   *  multiple of the pane's floor, so it means the same place on any screen. `null` = the operator
   *  never moved the map, which reads as "fit the pins".
   *
   *  ⚠️ **On the account as well** (ADR-058, `serverPrefs.ts`), by the operator's request, so the
   *  map opens where they left it on every machine. Nothing should call the setter directly. */
  geoMapPlace: GeoPlace | null;
  /** How big the operator dragged each resizable dialog (ADR-198), keyed by its `resizeId`. A
   *  dialog with no entry keeps its CSS size. Local-only, like every other size here but the
   *  Interfaces dock (ADR-074 decision: sync only with a reason, and a dialog's size has none). */
  modalSizes: Readonly<Partial<Record<ModalResizeId, ModalSize>>>;
  /** Whether the notification-template dialog wraps long lines (ADR-198 decision 4). `true` by
   *  default — wrapping is how the dialog always drew them. */
  templateWrap: boolean;
  /** The zones last picked for a maintenance window's times, newest first (ADR-261). Local-only:
   *  a convenience of this browser, with no reason to follow the account (ADR-074). */
  recentZones: readonly string[];
  setTheme: (theme: Theme) => void;
  toggleTheme: () => void;
  setLanguage: (language: Language) => void;
  toggleSidebar: () => void;
  /** Record the inventory tree's collapsed folders locally. ⚠️ Prefer `serverPrefs.ts`'s setter,
   *  which also syncs the account (see [`nodeTreeCollapsed`]). */
  setNodeTreeCollapsed: (collapsed: Readonly<Record<string, true>>) => void;
  setThroughputScale: (scale: ThroughputScale) => void;
  /** Flip the throughput Y-axis between fit-to-traffic and scale-to-capacity (global + persisted). */
  toggleThroughputScale: () => void;
  setRateUnit: (unit: RateUnit) => void;
  /** Flip the throughput chart between bits/sec and unicast packets/sec (global + persisted). */
  toggleRateUnit: () => void;
  /** Set the layout-mode override (`auto` follows the viewport; `desktop` pins the desktop shell). */
  setUiMode: (mode: UiMode) => void;
  /** Toggle the Nodes inventory pane between full and a slim rail (persisted). */
  toggleNodesPane: () => void;
  /** Fold or unfold the network map in a folder's pane (persisted). */
  toggleGroupMap: () => void;
  /** Store the folder pane map's height. Call it on gesture *end*, not per pointer event. */
  setGroupMapHeight: (px: number | null) => void;
  /** Record the All-nodes inventory pane width. `null` restores the default (see
   *  [`nodesPaneWidth`]). Call it on gesture *end*, not per pointer event. */
  setNodesPaneWidth: (px: number | null) => void;
  /** Record the Interfaces dock height locally. ⚠️ Prefer `serverPrefs.ts`'s setter, which also
   *  syncs it to the account (see [`interfaceDockHeight`]). */
  setInterfaceDockHeight: (px: number | null) => void;
  /** Record every table's column widths locally. ⚠️ Prefer `serverPrefs.ts`'s three setters, which
   *  also sync the account (see [`tableColumnWidths`]). */
  setTableColumnWidths: (doc: ColumnWidthDoc) => void;
  /** Record the sweep just started. Call it **once per scan**, not per keystroke — and only after
   *  the target spec has parsed (see [`discoveryScan`]). */
  setDiscoveryScan: (scan: DiscoveryScanMemory) => void;
  /** Replace only the remembered ticked credentials — Detect's write (ADR-205 Inc.4). */
  setDiscoveryCredentials: (credentialIds: readonly string[]) => void;
  /** Record the CLI logins an import was sent with (see [`discoveryBackupLogins`]). */
  setDiscoveryBackupLogins: (credentialIds: string[], only: LoginProtocol[]) => void;
  /** Record the Pinned only switch locally. ⚠️ Prefer `serverPrefs.ts`'s setter, which also syncs
   *  it to the account (see [`nodeTreePinnedOnly`]). */
  setNodeTreePinnedOnly: (on: boolean | null) => void;
  /** Record the Folders-with-nodes-only switch locally. ⚠️ Prefer `serverPrefs.ts`'s setter, which
   *  also syncs it to the account (see [`nodeTreeWithNodesOnly`]). */
  setNodeTreeWithNodesOnly: (on: boolean | null) => void;
  /** Record the Geo map day/night switch locally. ⚠️ Prefer `serverPrefs.ts`'s setter, which also
   *  syncs it to the account (see [`geoMapDayNight`]). */
  setGeoMapDayNight: (on: boolean | null) => void;
  /** Record the Geo map relief switch locally. ⚠️ Prefer `serverPrefs.ts`'s setter, which also
   *  syncs it to the account (see [`geoMapRelief`]). */
  setGeoMapRelief: (on: boolean | null) => void;
  /** Record the display zone locally. ⚠️ Prefer `serverPrefs.ts`'s setter, which also syncs it to
   *  the account (see [`timeZone`]). */
  setTimeZone: (zone: string | null) => void;
  /** Record where the Geo map is looking locally. ⚠️ Prefer `serverPrefs.ts`'s setter, which also
   *  syncs it to the account (see [`geoMapPlace`]). */
  setGeoMapPlace: (place: GeoPlace | null) => void;
  /** Record one dialog's size. `{ w: null, h: null }` forgets it. Call it on gesture *end*. */
  setModalSize: (id: ModalResizeId, size: ModalSize) => void;
  /** Wrap or stop wrapping long lines in the notification-template dialog. */
  setTemplateWrap: (on: boolean) => void;
  /** Put a zone at the front of [`recentZones`]. */
  rememberZone: (zone: string) => void;
}

export const usePrefsStore = create<PrefsStore>()(
  persist(
    (set) => ({
      theme: 'dark',
      language: 'en',
      sidebarCollapsed: false,
      nodeTreeCollapsed: {},
      throughputScale: 'fit',
      // Bits/sec is the default because it is what a link is sold and configured in, and it is the
      // only unit with history on a deployment upgraded to ADR-060.
      rateUnit: 'bps',
      uiMode: 'auto',
      nodesPaneCollapsed: false,
      // Absent from every `yagra_prefs` written before this shipped; `persist` merges the stored
      // object over the initial state, so a missing key reads as `false` and no migration is owed.
      groupMapCollapsed: false,
      // Absent from every `yagra_prefs` written before this shipped; `persist` merges the stored
      // object over the initial state, so a missing key reads as `null` and no migration is owed.
      groupMapHeight: null,
      // Absent from every `yagra_prefs` written before this shipped; `persist` merges the stored
      // object over the initial state, so a missing key reads as `null` and no migration is owed.
      nodesPaneWidth: null,
      // Absent from every `yagra_prefs` written before this shipped. `persist` merges the stored
      // object over the initial state, so a missing key reads as `false` and no migration is owed.
      // Absent from every `yagra_prefs` written before this shipped; `persist` merges the stored
      // object over the initial state, so a missing key reads as `null` and no migration is owed.
      interfaceDockHeight: null,
      // Absent from every `yagra_prefs` written before this shipped; `persist` merges the stored
      // object over the initial state, so a missing key reads as `{}` and no migration is owed.
      tableColumnWidths: {},
      // Same again: absent before ADR-134, read as `null`, no migration owed.
      discoveryScan: null,
      // Same again: absent before ADR-224 Inc.3, read as `[]`, no migration owed.
      discoveryBackupLogins: [],
      // Same again: absent before ADR-242 decision 11, read as `[]`, no migration owed.
      discoveryBackupProtocols: [],
      // Same again: absent before ADR-146, read as `null` (off), no migration owed.
      nodeTreePinnedOnly: null,
      // Same again: absent before ADR-159, read as `null` (off), no migration owed.
      nodeTreeWithNodesOnly: null,
      // Same again: absent before ADR-189, read as `null` (on), no migration owed.
      geoMapDayNight: null,
      // Same again: absent before ADR-220, read as `null` (off), no migration owed.
      geoMapRelief: null,
      // Same again: absent before ADR-221, read as `null` (the browser's zone), no migration owed.
      timeZone: null,
      // Same again: absent before ADR-218, read as `null` (fit the pins), no migration owed.
      geoMapPlace: null,
      // Same again: absent before ADR-198, read as `{}` / `true`, no migration owed.
      modalSizes: {},
      templateWrap: true,
      // Absent before ADR-261, read as `[]`, no migration owed.
      recentZones: [],
      // 🚨 `applyTheme` here, and not only in `App.tsx`'s effect, because **a child's effect runs
      // before its parent's**. `MetricChart` rebuilds its uPlot instance when the theme changes and
      // resolves every colour with `getComputedStyle` — it is deep in the tree, so its effect fired
      // while `<html>` still carried the previous `data-theme`, and the chart came back painted in
      // the theme the operator had just left. Setting the attribute inside the action makes it true
      // before React re-renders at all, which is the only ordering nothing can get behind.
      // App.tsx's effect stays: it is what applies the *persisted* theme on load, when no action ran.
      setTheme: (theme) => {
        applyTheme(theme);
        set({ theme });
      },
      toggleTheme: () =>
        set((s) => {
          const theme = s.theme === 'dark' ? 'light' : 'dark';
          applyTheme(theme);
          return { theme };
        }),
      setLanguage: (language) => set({ language }),
      toggleSidebar: () => set((s) => ({ sidebarCollapsed: !s.sidebarCollapsed })),
      setNodeTreeCollapsed: (nodeTreeCollapsed) => set({ nodeTreeCollapsed }),
      setThroughputScale: (throughputScale) => set({ throughputScale }),
      toggleThroughputScale: () =>
        set((s) => ({ throughputScale: s.throughputScale === 'fit' ? 'capacity' : 'fit' })),
      setRateUnit: (rateUnit) => set({ rateUnit }),
      toggleRateUnit: () => set((s) => ({ rateUnit: s.rateUnit === 'bps' ? 'pps' : 'bps' })),
      setUiMode: (uiMode) => set({ uiMode }),
      toggleNodesPane: () => set((s) => ({ nodesPaneCollapsed: !s.nodesPaneCollapsed })),
      toggleGroupMap: () => set((s) => ({ groupMapCollapsed: !s.groupMapCollapsed })),
      setGroupMapHeight: (groupMapHeight) => set({ groupMapHeight }),
      setNodesPaneWidth: (nodesPaneWidth) => set({ nodesPaneWidth }),
      setInterfaceDockHeight: (interfaceDockHeight) => set({ interfaceDockHeight }),
      setTableColumnWidths: (tableColumnWidths) => set({ tableColumnWidths }),
      setDiscoveryScan: (discoveryScan) => set({ discoveryScan }),
      setDiscoveryBackupLogins: (discoveryBackupLogins, discoveryBackupProtocols) =>
        set({ discoveryBackupLogins, discoveryBackupProtocols }),
      setDiscoveryCredentials: (ids) =>
        set((s) => ({ discoveryScan: withRememberedCredentials(s.discoveryScan, ids) })),
      setNodeTreePinnedOnly: (nodeTreePinnedOnly) => set({ nodeTreePinnedOnly }),
      setNodeTreeWithNodesOnly: (nodeTreeWithNodesOnly) => set({ nodeTreeWithNodesOnly }),
      setGeoMapDayNight: (geoMapDayNight) => set({ geoMapDayNight }),
      setGeoMapRelief: (geoMapRelief) => set({ geoMapRelief }),
      setTimeZone: (timeZone) => set({ timeZone }),
      setGeoMapPlace: (geoMapPlace) => set({ geoMapPlace }),
      setModalSize: (id, size) => set((s) => ({ modalSizes: withModalSize(s.modalSizes, id, size) })),
      setTemplateWrap: (templateWrap) => set({ templateWrap }),
      rememberZone: (zone) => set((s) => ({ recentZones: pushRecentZone(s.recentZones, zone) })),
    }),
    { name: 'yagra_prefs', storage: createJSONStorage(localStore) },
  ),
);

/** Reflect the active theme onto <html data-theme> so tokens.css switches palettes. */
export function applyTheme(theme: Theme): void {
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('data-theme', theme);
  }
}

/** Reflect the active language onto <html lang> (accessibility / hyphenation / font selection).
 *  The actual string swap is driven by i18next's `changeLanguage`; this just keeps the DOM honest. */
export function applyLanguage(language: Language): void {
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('lang', language);
  }
}
