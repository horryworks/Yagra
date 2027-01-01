// SPDX-License-Identifier: AGPL-3.0-only
// Live alert state (Zustand). Ephemeral live data lives here, not in a persisted store
// (coding-conventions). Alerts are keyed by their dedup identity (node|check|severity) so
// an SSE re-delivery upserts rather than duplicates.

import { useCallback } from 'react';
import { create } from 'zustand';
import { createJSONStorage, persist, type StateStorage } from 'zustand/middleware';
import { severityRank } from './lib/format';
import { grants, permissionLabel, roleLabel } from './lib/permissions';
import { getToken, type ClientConfig } from './services/api';
import type { Viewer } from './dashboard/layoutAccess';
import type { Alert, Permission, RoleMatrix, Scope, UserKind } from './types/api';
import { DEFAULT_RANGE, type Range } from './components/NodeDetail/RangeControl';
import { normalizeNodeDetailTab, type NodeDetailTab } from './components/NodeDetail/tabs';
import { adoptFilterTouched, NO_FILTER_TOUCHED, type FilterTouched } from './lib/nodeTree';

// sessionStorage when available (browser), else a no-op — keeps the store working in the Vitest
// node env (no sessionStorage) without a persist warning.
const sessionStore = (): StateStorage =>
  typeof sessionStorage !== 'undefined'
    ? sessionStorage
    : { getItem: () => null, setItem: () => undefined, removeItem: () => undefined };

// Shared authentication state so the app-level login gate and the Admin pane stay in
// sync (a single source of truth for "am I logged in"). The token itself lives in the
// api client (localStorage); this just tracks the boolean for re-rendering, plus the current
// principal's role (snake_case, e.g. 'admin') so role-gated UI (e.g. the Shared Dashboard
// customize control) can render synchronously without each consumer re-fetching /auth/me.
interface AuthStore {
  authed: boolean;
  /** Current principal's role (e.g. 'admin' | 'operator' | 'viewer'), or null when unknown/signed out. */
  role: string | null;
  /** Current principal's visibility scope, or null when unknown/signed out. Held because a scoped
   *  account otherwise has no way to tell a filtered inventory from a small one — every list it
   *  sees is simply shorter, with nothing on screen saying why. */
  scope: Scope | null;
  /** How the signed-in account authenticates, or null while it is resolving, when signed out,
   *  or when this core has no user store to ask. **Read it through `hasLocalPassword` /
   *  `passwordHomeKey` (`lib/password.ts`), never by comparing it here** — a second copy of
   *  "which kinds have a password Yagra holds" is a second answer (ADR-122 decision 5). */
  accountKind: UserKind | null;
  /** The server's role/privilege matrix (`GET /api/v1/roles`), or null while it is still
   *  resolving. Held whole rather than pre-reduced to this principal's permission list so that
   *  "may I?" and "what is this privilege called?" read the same single source — and so nothing
   *  here is a second copy of `rbac.rs`. */
  roleMatrix: RoleMatrix | null;
  setAuthed: (authed: boolean) => void;
  setRole: (role: string | null) => void;
  setScope: (scope: Scope | null) => void;
  setAccountKind: (kind: UserKind | null) => void;
  setRoleMatrix: (matrix: RoleMatrix | null) => void;
}

export const useAuthStore = create<AuthStore>((set) => ({
  authed: getToken() != null,
  role: null,
  scope: null,
  accountKind: null,
  roleMatrix: null,
  setAuthed: (authed) => set({ authed }),
  setRole: (role) => set({ role }),
  setScope: (scope) => set({ scope }),
  setAccountKind: (accountKind) => set({ accountKind }),
  setRoleMatrix: (roleMatrix) => set({ roleMatrix }),
}));

// ── The deployment's own client config (`GET /api/v1/config`) ────────────────────────────────
//
// Held in a store rather than in `App.tsx`'s local state because three things now branch on it: the
// login gate, the anonymous shell, and every layout store's decision about whether there is a row
// to fetch. Passing it down would mean threading it through the dashboard stores, which are created
// at module scope.

/** How far the config fetch has got. `unreachable` is a state, not a value — see [`useConfigStore`]. */
export type ConfigStatus = 'loading' | 'ready' | 'unreachable';

interface ConfigStore {
  status: ConfigStatus;
  config: ClientConfig | null;
  setConfig: (config: ClientConfig) => void;
  setUnreachable: () => void;
}

/**
 * The deployment's client config, and whether we could read it.
 *
 * 🚨 **`unreachable` must never be treated as "public".** `App.tsx` used to `.catch()` the fetch and
 * substitute `{ public_dashboard: true }`, so a core that was down — or upgrading, or misconfigured
 * — put every visitor straight into the app shell with no login screen and every panel erroring.
 * Nothing leaked (the API answers 401 regardless), but the screen was wrong in the one moment an
 * operator most needs it to be right. Unknown is closed: see `appGate.ts`.
 */
export const useConfigStore = create<ConfigStore>((set) => ({
  status: 'loading',
  config: null,
  setConfig: (config) => set({ config, status: 'ready' }),
  setUnreachable: () => set({ status: 'unreachable' }),
}));

/** What the dashboard stores need to know about the viewer (ADR-123). Not a hook: the layout stores
 *  are created at module scope and read this from outside React, in `load()`. */
export function currentViewer(): Viewer {
  return {
    hasSession: getToken() != null,
    publicDashboard: useConfigStore.getState().config?.public_dashboard === true,
  };
}

/**
 * Whether the current principal may do `perm` — the hook every write control asks before drawing
 * itself (ADR-056 Inc.2).
 *
 * Ask for the permission the *action* requires, never for a role: `useCan('manage_maintenance')`,
 * not `role === 'admin'`. The mapping from role to permission is the server's and this reads its
 * answer, so a privilege that moves between roles moves in one place. Answers false while the
 * matrix is still resolving, so a control appears a moment late rather than appearing and failing.
 */
export function useCan(perm: Permission): boolean {
  return useAuthStore((s) => grants(s.roleMatrix, s.role, perm));
}

/**
 * The current principal's folder scope — `'All'`, `{ Groups: [...] }`, or `null` while it is still
 * resolving. A write the server refuses to a group-scoped caller (`scope_unsupported`, a ledger
 * line reading `Refused`) is drawn only when this is `'All'`, beside the `useCan` it also needs.
 */
export function useScope(): Scope | null {
  return useAuthStore((s) => s.scope);
}

/**
 * The server's own name for a privilege, for the screens that have to say which one is missing.
 * Falls back to the permission key before the matrix arrives.
 */
export function usePermissionLabel(perm: Permission): string {
  return useAuthStore((s) => permissionLabel(s.roleMatrix, perm));
}

function lacks(s: Pick<AuthStore, 'authed' | 'roleMatrix' | 'role'>, perm: Permission): boolean {
  return s.authed && s.roleMatrix != null && s.role != null && !grants(s.roleMatrix, s.role, perm);
}

/**
 * Whether the caller is signed in, the role matrix has arrived, and it does NOT grant `perm` — the
 * one state in which a screen's write controls are hidden from someone who can read it (ADR-235).
 * False while resolving, so "View only" never flashes up before the matrix lands.
 */
export function useLacks(perm: Permission): boolean {
  return useAuthStore((s) => lacks(s, perm));
}

/**
 * [`useLacks`] as a function, for the menu, which asks it once per screen (ADR-304).
 *
 * The menu hides what the account is *known* to lack rather than waiting to be told it may: if the
 * role could not be read, a menu with a few refusals in it is still a way around the app, and an
 * empty one is not.
 */
export function useLacking(): (perm: Permission) => boolean {
  const authed = useAuthStore((s) => s.authed);
  const roleMatrix = useAuthStore((s) => s.roleMatrix);
  const role = useAuthStore((s) => s.role);
  return useCallback(
    (perm) => lacks({ authed, roleMatrix, role }, perm),
    [authed, roleMatrix, role],
  );
}

/** The current principal's role, named by the server's catalogue. */
export function useRoleLabel(): string {
  return useAuthStore((s) => (s.role ? roleLabel(s.roleMatrix, s.role) : ''));
}

// Shared chart time-range so a selection made in one place (Overview Device health, the Interfaces
// dock, the Metric explorer) carries to the others across navigation — one source of truth for the
// active window. Persisted to sessionStorage so a browser reload restores the same window instead
// of snapping back to the default (design-guidelines.md "persisting screen state" section); sessionStorage (not
// localStorage) scopes it to the tab/session, matching "reload shows the same view".
interface RangeStore {
  range: Range;
  setRange: (range: Range) => void;
}

export const useRangeStore = create<RangeStore>()(
  persist(
    (set) => ({
      range: DEFAULT_RANGE,
      setRange: (range) => set({ range }),
    }),
    { name: 'yagra.range', storage: createJSONStorage(sessionStore) },
  ),
);

// The inventory-tree folders pressed while a search is on, and which search that was (ADR-154
// increment 2). The press itself is saved on the account (`prefs.ts::nodeTreeCollapsed`); this record
// is only what lets the searched tree show that folder closed (`lib/nodeTree.ts::filterCollapsedFrom`).
//
// sessionStorage, because the search it belongs to lives in the tab's URL (`?q=`): a reload of the
// same tab restores both, and a new tab, a bookmark or another browser starts every folder open, as a
// new search always has. Read back through `adoptFilterTouched`, so a malformed value is "nothing
// pressed" rather than a crash in the tree.
//
// ⚠️ **Forgetting it is the tree's call, and the condition has two halves** (`shouldForgetTouched`):
// on the first render after a reload the tree has not been handed the term yet, and forgetting then
// would erase the record this store exists to keep.
interface TreeTouchedStore {
  touched: FilterTouched;
  setTouched: (touched: FilterTouched) => void;
  /** Drop the record. A no-op when there is none, so an idle tree writes nothing to storage. */
  forget: () => void;
}

export const useTreeTouchedStore = create<TreeTouchedStore>()(
  persist(
    (set, get) => ({
      touched: NO_FILTER_TOUCHED,
      setTouched: (touched) => set({ touched }),
      forget: () => {
        if (get().touched !== NO_FILTER_TOUCHED) set({ touched: NO_FILTER_TOUCHED });
      },
    }),
    {
      name: 'yagra.treetouched',
      storage: createJSONStorage(sessionStore),
      partialize: (s) => ({ touched: s.touched }),
      merge: (persisted, current) => ({
        ...current,
        touched: adoptFilterTouched((persisted as { touched?: unknown } | undefined)?.touched),
      }),
    },
  ),
);

// The node-detail sub-tab the operator last *clicked* (ADR-134). The URL's `?tab=` stays the source
// of truth; this is only the default a host uses when the URL names no tab — which is every arrival
// that is not a reload or a shared link: the inventory split deletes `tab` when a new row is picked,
// and every `navigate('/nodes/<id>')` in the app carries no query at all. So without this, comparing
// the same tab across a stack of switches means re-clicking it on every one. Read it through
// `requestedNodeDetailTab` (components/NodeDetail/tabs.ts), never as a default of its own.
//
// 🚨 **Only a click writes here.** `NodeDetail`'s correction effect rewrites a tab the loaded node
// does not offer, and it must NOT record that: walking a row of switches on Interfaces with one URL
// monitor among them would otherwise leave the memory on Overview, so the memory would mean "the
// last screen I was dropped onto" rather than "the last one I chose".
//
// sessionStorage, like the chart range above: this is part of "what am I looking at", not a standing
// preference, and it is deliberately not on the account (ADR-134 decision 4 — one PUT and one audit row
// per tab click, which is not a rate a debounce can fold).
interface NodeTabStore {
  tab: NodeDetailTab;
  /** Record a tab the operator clicked. Normalized on the way in so a stale session value from a
   *  build that had a tab this one does not cannot pin the whole app to Overview-by-fallback. */
  rememberTab: (tab: string) => void;
}

export const useNodeTabStore = create<NodeTabStore>()(
  persist(
    (set) => ({
      tab: 'overview',
      rememberTab: (tab) => set({ tab: normalizeNodeDetailTab(tab) }),
    }),
    { name: 'yagra.nodetab', storage: createJSONStorage(sessionStore) },
  ),
);

// Which board each dashboard was last showing (ADR-134). The boards themselves are server-persisted
// (`user_dashboards` / `shared_dashboard`); only the *pointer* was ephemeral, and `load()` runs on
// every mount — so a multi-board operator was put back on board 1 every time they returned to
// /dashboard. Keyed by which dashboard it is, because the three are separate documents with
// separate board sets and one shared key would name a board the other two do not have.
//
// Not in the URL: the sidebar navigates to a bare `/dashboard`, so a query parameter would be
// dropped by the very navigation this exists to survive. Not in the saved document either — that
// would make "which board am I looking at" a thing other sessions and other machines vote on.
interface LastBoardStore {
  /** Board id per dashboard key; a key absent means "never switched", so the first board wins. */
  byBoard: Record<string, string>;
  rememberBoard: (key: string, id: string) => void;
}

export const useLastBoardStore = create<LastBoardStore>()(
  persist(
    (set) => ({
      byBoard: {},
      rememberBoard: (key, id) =>
        set((s) => (s.byBoard[key] === id ? s : { byBoard: { ...s.byBoard, [key]: id } })),
    }),
    { name: 'yagra.lastboard', storage: createJSONStorage(sessionStore) },
  ),
);

/** A map's pan/zoom — the shape `TopologyMap`'s `View` and `GeoMapPage`'s `GeoView` share. */
export interface MapView {
  tx: number;
  ty: number;
  scale: number;
}

/** Which map a stored view belongs to. One memory per drawing: the full network map and the map in
 *  a folder's pane on the Nodes page (ADR-191 Inc.2). The two share a renderer but not a size, so a
 *  view restored from one would be wrong in the other. The Geo map is not here: it is remembered on
 *  the account, in degrees rather than pixels (ADR-218, `prefs.ts::geoMapPlace`). */
export type MapViewKey = 'topo' | 'topoGroup';

// Where each map was panned and zoomed to (ADR-134). Both maps already work hard *not* to lose this
// within one mount — the `view === null` guard is what stops their 15s refresh from stomping the
// operator's pan every tick — and that care stopped at the component boundary: stepping to a node
// and back re-fitted the whole diagram.
//
// ⚠️ **These are container pixels, not geography** (ADR-134 decision 7). Restored at a different window
// width the view is off; it is worth carrying anyway because "Fit to view" puts it right in one
// click, while re-zooming every visit has no such fix. `null` = never moved, so the first paint
// still auto-fits.
interface MapViewStore {
  topo: MapView | null;
  topoGroup: MapView | null;
  /** Which level (folder id, `''` for the root) each stored view was fitted to. Persisted beside the
   *  view it describes: held in module memory instead, a reload forgot it and the first mount threw
   *  the restored view away as if it belonged to another level. */
  fitted: Partial<Record<MapViewKey, string>>;
  /** Set one map's view. Accepts an updater so a gesture can read the live value, and resolves it
   *  **here** rather than in the hook — a judgement inside a `.tsx` hook is one no test can run. */
  setMapView: (
    key: MapViewKey,
    next: MapView | null | ((prev: MapView | null) => MapView | null),
  ) => void;
  /** Record that `key` now draws `level`. True when its stored view belongs to a different level,
   *  which the caller answers with a fresh fit — one pan/zoom slot per drawing, not per level. */
  enterLevel: (key: MapViewKey, level: string) => boolean;
}

export const useMapViewStore = create<MapViewStore>()(
  persist(
    (set, get) => ({
      topo: null,
      topoGroup: null,
      fitted: {},
      setMapView: (key, next) =>
        set((s) => ({ [key]: typeof next === 'function' ? next(s[key]) : next }) as Partial<MapViewStore>),
      enterLevel: (key, level) => {
        if (get().fitted[key] === level) return false;
        set((s) => ({ fitted: { ...s.fitted, [key]: level } }));
        return true;
      },
    }),
    { name: 'yagra.mapview', storage: createJSONStorage(sessionStore) },
  ),
);

// Where each nav section was last visited (ADR-134 Inc.2). The top-bar tab used to navigate to
// `NavSection.path`, a constant — so Dashboard always opened Shared dashboard even for an operator
// who had spent the morning on their own board, and Settings always opened System health out of
// sixteen screens. Read it through `sectionLandingPath` (nav.ts), which is where a stored value is
// validated; write it through `rememberableRoute`, which is where "only a screen the menu declares"
// lives, so a node detail never becomes the Nodes tab's destination.
//
// sessionStorage, like the three above: part of "what am I looking at", not a standing preference,
// and deliberately not on the account (decision 11 — one PUT and one audit row per navigation).
//
// Since Inc.3 it also keeps the last route per menu ITEM, which is what the sidebar and the mobile
// drawer read (`itemLandingPath`). One section holds several items, so the section's memory alone
// could not bring All nodes' search term back after a visit to Discovery.
interface SectionRouteStore {
  /** Section key → the last route visited in it (`/dashboard/my`, `/events?message=router`).
   *  A key absent means "never visited", so that section's landing child wins. */
  bySection: Record<string, string>;
  /** Menu item path → the last route visited on that item (`/nodes` → `/nodes?q=sw`). Absent
   *  means "never visited" — and is what a session begun on an older build holds — so the item's
   *  bare path wins. */
  byItem: Record<string, string>;
  /** Record one arrival in both memories at once. */
  rememberRoute: (sectionKey: string, itemPath: string, route: string) => void;
}

export const useSectionRouteStore = create<SectionRouteStore>()(
  persist(
    (set) => ({
      bySection: {},
      byItem: {},
      // Same value ⇒ same state object, so nothing re-renders and nothing is written. A filter can
      // rewrite the URL on every keystroke, and this effect runs on every one of them.
      rememberRoute: (sectionKey, itemPath, route) =>
        set((s) => {
          const byItem = s.byItem ?? {};
          if (s.bySection[sectionKey] === route && byItem[itemPath] === route) return s;
          return {
            bySection: { ...s.bySection, [sectionKey]: route },
            byItem: { ...byItem, [itemPath]: route },
          };
        }),
    }),
    { name: 'yagra.navroute', storage: createJSONStorage(sessionStore) },
  ),
);

// How tall the operator dragged the Geo map's pane. A layout preference, so it persists — snapping
// back to the default on every navigation is exactly the annoyance `design-guidelines.md`'s
// "persisting screen state" section is about. localStorage rather than sessionStorage (unlike the chart range):
// this is a stable preference about how you like the page, not part of "reload shows the same
// view". `null` = never resized, so the page picks a height from the current window instead of
// pinning whatever the window happened to be on the day it was first opened.
interface MapPaneStore {
  geoHeight: number | null;
  setGeoHeight: (px: number) => void;
}

export const useMapPaneStore = create<MapPaneStore>()(
  persist(
    (set) => ({
      geoHeight: null,
      setGeoHeight: (geoHeight) => set({ geoHeight }),
    }),
    { name: 'yagra.mappane' },
  ),
);

// Whether a box dragged on the network map snaps to the grid (ADR-274). On unless switched off, and
// remembered per browser like the pane height above: it is how this person likes to place boxes,
// not something the deployment decides.
interface MapSnapStore {
  snap: boolean;
  setSnap: (snap: boolean) => void;
}

export const useMapSnapStore = create<MapSnapStore>()(
  persist(
    (set) => ({
      snap: true,
      setSnap: (snap) => set({ snap }),
    }),
    { name: 'yagra.mapsnap' },
  ),
);

export function alertKey(a: Pick<Alert, 'node' | 'check' | 'severity'>): string {
  return `${a.node}|${a.check}|${a.severity}`;
}

interface AlertStore {
  alerts: Record<string, Alert>;
  upsertAlert: (alert: Alert) => void;
  resolveAlert: (key: Pick<Alert, 'node' | 'check' | 'severity'>) => void;
  /** Replace the whole set with a fresh snapshot (ADR-019 Inc.1). An alert absent from `list` is
   *  dropped — that is the point: a resolution missed while the stream was down would otherwise
   *  stay on screen until a reload. */
  setAlerts: (list: Alert[]) => void;
  clear: () => void;
}

/** The store's shape for a snapshot: keyed by `alertKey`, a later duplicate winning. */
export function alertsByKey(list: Alert[]): Record<string, Alert> {
  const next: Record<string, Alert> = {};
  for (const a of list) next[alertKey(a)] = a;
  return next;
}

export const useAlertStore = create<AlertStore>((set) => ({
  alerts: {},
  upsertAlert: (alert) =>
    set((s) => ({ alerts: { ...s.alerts, [alertKey(alert)]: alert } })),
  setAlerts: (list) => set({ alerts: alertsByKey(list) }),
  resolveAlert: (key) =>
    set((s) => {
      const next = { ...s.alerts };
      delete next[alertKey(key)];
      return { alerts: next };
    }),
  clear: () => set({ alerts: {} }),
}));

/** Alerts sorted worst-first, then most-recent-first. */
export function sortedAlerts(alerts: Record<string, Alert>): Alert[] {
  return Object.values(alerts).sort(
    (a, b) =>
      severityRank(b.severity) - severityRank(a.severity) || b.at_unix_ms - a.at_unix_ms,
  );
}

// Whether the Preferences dialog is open (ADR-055 Inc.7). Shell-wide rather than local to
// `UserMenu` because two unrelated things open it: the account badge's menu item, and a visit to
// `/settings/preferences` — the address the screen had before it became a dialog, which a bookmark
// should not turn into a blank redirect. Ephemeral, so no `persist`.
interface PrefsDialogStore {
  open: boolean;
  setOpen: (open: boolean) => void;
}

export const usePrefsDialogStore = create<PrefsDialogStore>((set) => ({
  open: false,
  setOpen: (open) => set({ open }),
}));
