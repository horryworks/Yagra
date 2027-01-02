// SPDX-License-Identifier: AGPL-3.0-only
// Navigation IA — the single source of truth for the site map (.claude/docs/design-system.md §2.2,
// decision log §6). The top bar renders SECTIONS (text-only tabs); the sidebar renders the
// selected section's ITEMS, grouped so read/monitor screens sit apart from configuration screens
// (a labeled group per cluster). `implemented: false` items route to the ComingSoon placeholder
// (their backend endpoints don't exist yet) but still appear so the information architecture stays
// whole and screens can be slotted in later without renumbering the nav — the SideBar collects them
// into a trailing "Coming soon" group so they don't clutter the working items.
//
// Labels are i18n keys into the `nav` namespace (see locales/<lng>/nav.json), resolved with `t()`
// at render time — never store the display string here, or a language switch wouldn't re-render.

import access from './navAccess.json' with { type: 'json' };
import type { Permission } from './types/api';

/**
 * What each menu screen takes to open (ADR-304). `needs` is every permission beyond View that the
 * read filling the screen demands, and `reads` names that read (null when the screen has none of
 * its own). A page whose tabs are paths has one entry per tab.
 *
 * This is a copy of something the server decides, so it is held to it: a test in core
 * (`route_table.rs::every_menu_screen_needs_what_its_read_demands`) reads this file and compares
 * `needs` with the guard on that route's handler. A screen that is partly readable names the part
 * everyone can read, and stays in the menu.
 */
export const NAV_ACCESS = access as Record<string, { needs: Permission[]; reads: string | null }>;

/** Whether the signed-in account is known to lack a permission (`useLacking`). */
export type Lacking = (perm: Permission) => boolean;

export interface NavItem {
  /** i18n key into the `nav` namespace (e.g. 'nodes.all'). Resolved via `t()` at render. */
  labelKey: string;
  /**
   * i18n key into `descriptions.*` — the one line under the label saying what the screen is for.
   *
   * **Required, and that is ADR-055's G2** (R3: every menu item explains itself). It was optional
   * and half the menu had gone without: 21 of 42 items, and the missing half included the pairs
   * most easily confused with each other. The ADR proposed a test asserting every item has one;
   * a required field is the same guarantee enforced a step earlier and with no exemption list to
   * maintain, which is what `extensibility.md` §1 says to prefer. `nav.test.ts` still checks the
   * key *resolves*, because the compiler cannot know whether the string exists.
   */
  descKey: string;
  /** Absolute route path. */
  path: string;
  /** Has a real backend today. false ⇒ ComingSoon placeholder. */
  implemented: boolean;
  /** Optional live count badge keyed by a discriminator the SideBar resolves to a store value
   *  (e.g. 'troubleshoot-runs' ⇒ number of running analysis jobs). */
  liveBadge?: 'troubleshoot-runs';
  /** The item is also every route below its path — a page whose tabs are paths
   *  (`/nodes/collection/rules`, ADR-231). Such a route is that item's screen: it lights the
   *  item, carries its page note, and is what the item remembers. */
  ownsSubpaths?: boolean;
}

export interface NavGroup {
  /** i18n key into `groups.*`. Omit ⇒ unlabeled group (a single-group section renders no header). */
  labelKey?: string;
  items: NavItem[];
}

export interface NavSection {
  key: string;
  /** i18n key into the `nav` namespace (e.g. 'sections.nodes'). Resolved via `t()` at render. */
  labelKey: string;
  /** Where the top-bar tab navigates (its first/landing child). */
  path: string;
  groups: NavGroup[];
}

export const NAV: NavSection[] = [
  {
    key: 'dashboard',
    labelKey: 'sections.dashboard',
    path: '/dashboard',
    groups: [
      {
        items: [
          {
            labelKey: 'dashboard.shared',
            descKey: 'descriptions.dashboardShared',
            path: '/dashboard',
            implemented: true,
          },
          {
            labelKey: 'dashboard.my',
            descKey: 'descriptions.dashboardMy',
            path: '/dashboard/my',
            implemented: true,
          },
          {
            labelKey: 'dashboard.public',
            descKey: 'descriptions.dashboardPublic',
            path: '/dashboard/public',
            implemented: true,
          },
          {
            labelKey: 'dashboard.reports',
            descKey: 'descriptions.dashboardReports',
            path: '/dashboard/reports',
            implemented: true,
          },
        ],
      },
    ],
  },
  {
    key: 'nodes',
    labelKey: 'sections.nodes',
    path: '/nodes',
    groups: [
      {
        labelKey: 'groups.inventory',
        items: [
          {
            labelKey: 'nodes.all',
            descKey: 'descriptions.nodesAll',
            path: '/nodes',
            implemented: true,
          },
          {
            labelKey: 'nodes.discovery',
            descKey: 'descriptions.nodesDiscovery',
            path: '/nodes/discovery',
            implemented: true,
          },
          // Which nodes the bundled oxidized backs up, and whether it is working (ADR-210 stage 3).
          // A node's own settings are its Config tab; this is the fleet's view of them.
          {
            labelKey: 'nodes.configBackups',
            descKey: 'descriptions.nodesConfigBackups',
            path: '/nodes/config-backups',
            implemented: true,
          },
          // Which devices' newest configuration holds some words (ADR-301). Beside the backups it
          // reads, and only for who may read a configuration's text.
          {
            labelKey: 'nodes.configSearch',
            descKey: 'descriptions.nodesConfigSearch',
            path: '/nodes/config-search',
            implemented: true,
          },
          // The same question asked all the time: saved checks over those configurations.
          {
            labelKey: 'nodes.configRules',
            descKey: 'descriptions.nodesConfigRules',
            path: '/nodes/config-rules',
            implemented: true,
          },
          // The keys for reaching monitored devices — the one thing besides the node itself that
          // monitoring needs (ADR-231 decision 4). Not under Settings ▸ Access, which is how a
          // person signs in to Yagra (ADR-055 R8).
          {
            labelKey: 'nodes.credentials',
            descKey: 'descriptions.nodesCredentials',
            path: '/nodes/credentials',
            implemented: true,
          },
          // Every tag the deployment names, and a rename or delete that reaches every place at once
          // (ADR-263). Last in the inventory group because a tag is a property of nodes and folders.
          {
            labelKey: 'nodes.tags',
            descKey: 'descriptions.nodesTags',
            path: '/nodes/tags',
            implemented: true,
          },
        ],
      },
      {
        // Screens that read the inventory and list what disagrees with itself, rather than manage it
        // (ADR-209 decision 10). Directly under Inventory because they are read against it. Not
        // "Checks" alone: a check is a monitoring item here (URL check, DNS check). Reclassify is
        // the same shape but stays after the classification rules, which is when it is opened.
        // The paths did not move with the group, so no `MovedTo` and no remembered route changed.
        labelKey: 'groups.consistencyChecks',
        items: [
          // Discovery adds nodes, this finds the ones added twice — at one address or at two — and
          // deletes the copies an operator picks (ADR-148).
          {
            labelKey: 'nodes.duplicates',
            descKey: 'descriptions.nodesDuplicates',
            path: '/nodes/duplicates',
            implemented: true,
          },
          // Where Duplicates finds one device registered twice, this finds one address range used at
          // two sites — read from the interface addresses devices already report (ADR-187).
          {
            labelKey: 'nodes.subnetOverlaps',
            descKey: 'descriptions.nodesSubnetOverlaps',
            path: '/nodes/subnet-overlaps',
            implemented: true,
          },
          // Where Subnet overlaps compares sites with each other, this compares each site with its
          // own IP prefixes — the folder pane's missing-subnet list for every site at once (ADR-170).
          {
            labelKey: 'nodes.missingPrefixes',
            descKey: 'descriptions.nodesMissingPrefixes',
            path: '/nodes/missing-prefixes',
            implemented: true,
          },
        ],
      },
      {
        // One item for the five screens that shape what is collected (ADR-231). They are tabs of
        // one page, `/nodes/collection/*`: an ordinary device needs none of them — a credential
        // and the node are enough — so they no longer sit in the menu as steps to be done in order.
        // Unlabeled: one item under a heading would say its own name twice.
        items: [
          {
            labelKey: 'nodes.collectionSetup',
            descKey: 'descriptions.nodesCollectionSetup',
            path: '/nodes/collection',
            implemented: true,
            ownsSubpaths: true,
          },
        ],
      },
    ],
  },
  {
    key: 'topology',
    labelKey: 'sections.topology',
    // The network map is not a menu item since ADR-191: it draws one folder at a time and is
    // opened from the Nodes tree, a node's detail page or a Geo map pin. Its route and title stay.
    path: '/topology/geo',
    groups: [
      {
        items: [
          {
            labelKey: 'topology.geo',
            descKey: 'descriptions.topologyGeo',
            path: '/topology/geo',
            implemented: true,
          },
        ],
      },
    ],
  },
  {
    key: 'alerts',
    labelKey: 'sections.alerts',
    path: '/alerts',
    groups: [
      {
        labelKey: 'groups.monitor',
        items: [
          {
            labelKey: 'alerts.active',
            descKey: 'descriptions.alertsActive',
            path: '/alerts',
            implemented: true,
          },
          {
            labelKey: 'alerts.history',
            descKey: 'descriptions.alertsHistory',
            path: '/alerts/history',
            implemented: true,
          },
          // The delivery log (ADR-195) is History's Notifications view since ADR-270.
        ],
      },
      {
        labelKey: 'groups.configure',
        items: [
          // The two ways an alert comes into existence, as the two tabs of one item (ADR-232).
          // They used to be two items side by side, and nothing on either screen said that their
          // rules combine differently. Event rules stay under Alerts, not Events: they PRODUCE
          // alerts (ADR-055, "options not taken").
          {
            labelKey: 'alerts.alertRules',
            descKey: 'descriptions.alertsAlertRules',
            path: '/alerts/rules',
            implemented: true,
            ownsSubpaths: true,
          },
          {
            labelKey: 'alerts.routing',
            descKey: 'descriptions.alertsRouting',
            path: '/alerts/routing',
            implemented: true,
          },
          {
            labelKey: 'alerts.maintenance',
            descKey: 'descriptions.alertsMaintenance',
            path: '/alerts/maintenance',
            implemented: true,
          },
        ],
      },
    ],
  },
  {
    // Passive monitoring gets its own tab (ADR-055 decision 2). Its pipeline used to be split across
    // two: receiving and reading were under Alerts, relaying was under Settings ▸ Forwarding, and
    // nothing named the whole. The URLs had to move with it — `sectionForPath` matches on
    // `'/' + section.key`, so a screen at `/alerts/events` cannot light an `Events` tab. Old
    // addresses redirect (`MovedTo`, which keeps the query string).
    //
    // Flow is not here: it has a tab of its own (ADR-282), because the data is a different store
    // and a different shape. Forwarding stays here although it relays flow too.
    key: 'events',
    labelKey: 'sections.events',
    path: '/events',
    groups: [
      {
        items: [
          {
            labelKey: 'events.all',
            descKey: 'descriptions.eventsAll',
            path: '/events',
            implemented: true,
          },
          {
            labelKey: 'events.webhooks',
            descKey: 'descriptions.eventsWebhooks',
            path: '/events/webhooks',
            implemented: true,
          },
          {
            labelKey: 'events.forwarding',
            descKey: 'descriptions.eventsForwarding',
            path: '/events/forwarding',
            implemented: true,
          },
        ],
      },
    ],
  },
  {
    // Every exporter's traffic in one list (ADR-282). Between Events and Troubleshoot: it is
    // received data like Events, and the flow analyses are one tab along.
    key: 'flows',
    labelKey: 'sections.flows',
    path: '/flows',
    groups: [
      {
        items: [
          {
            labelKey: 'flows.all',
            descKey: 'descriptions.flowsAll',
            path: '/flows',
            implemented: true,
          },
        ],
      },
    ],
  },
  {
    key: 'troubleshoot',
    labelKey: 'sections.troubleshoot',
    // The tab lands on Investigate (ADR-251): confirming a hunch is what most visits are for.
    path: '/troubleshoot/investigate',
    groups: [
      {
        items: [
          {
            labelKey: 'troubleshoot.investigate',
            descKey: 'descriptions.troubleshootInvestigate',
            path: '/troubleshoot/investigate',
            implemented: true,
          },
        ],
      },
      {
        labelKey: 'groups.analyses',
        items: [
          {
            labelKey: 'troubleshoot.all',
            descKey: 'descriptions.troubleshootAll',
            path: '/troubleshoot',
            implemented: true,
          },
          {
            labelKey: 'troubleshoot.runs',
            descKey: 'descriptions.troubleshootRuns',
            path: '/troubleshoot/runs',
            implemented: true,
            liveBadge: 'troubleshoot-runs',
          },
          {
            labelKey: 'troubleshoot.scheduled',
            descKey: 'descriptions.troubleshootScheduled',
            path: '/troubleshoot/scheduled',
            implemented: true,
          },
          {
            labelKey: 'troubleshoot.findings',
            descKey: 'descriptions.troubleshootFindings',
            path: '/troubleshoot/findings',
            implemented: true,
          },
        ],
      },
    ],
  },
  {
    key: 'settings',
    labelKey: 'sections.settings',
    path: '/settings/system-health',
    groups: [
      // What Yagra monitors with and how, apart from the server it runs on: eleven items under one
      // heading said neither (ADR-055 Inc.13).
      {
        labelKey: 'groups.monitoring',
        items: [
          {
            labelKey: 'settings.systemHealth',
            descKey: 'descriptions.settingsSystemHealth',
            path: '/settings/system-health',
            implemented: true,
          },
          {
            labelKey: 'settings.pollers',
            descKey: 'descriptions.settingsPollers',
            path: '/settings/pollers',
            implemented: true,
          },
          {
            labelKey: 'settings.system',
            descKey: 'descriptions.settingsSystem',
            path: '/settings/system',
            implemented: true,
          },
          {
            labelKey: 'settings.integrations',
            descKey: 'descriptions.settingsIntegrations',
            path: '/settings/integrations',
            implemented: true,
          },
          {
            labelKey: 'settings.ai',
            descKey: 'descriptions.settingsAi',
            path: '/settings/ai',
            implemented: true,
          },
        ],
      },
      {
        labelKey: 'groups.system',
        items: [
          {
            labelKey: 'settings.upgrade',
            descKey: 'descriptions.settingsUpgrade',
            path: '/settings/upgrade',
            implemented: true,
          },
          {
            labelKey: 'settings.tls',
            descKey: 'descriptions.settingsTls',
            path: '/settings/tls',
            implemented: true,
          },
          {
            labelKey: 'settings.configBundle',
            descKey: 'descriptions.settingsConfigBundle',
            path: '/settings/config-bundle',
            implemented: true,
          },
          // Beside Copy settings: one carries the monitoring settings to another deployment, the other
          // moves this whole one (ADR-121, ADR-297).
          {
            labelKey: 'settings.relocation',
            descKey: 'descriptions.settingsRelocation',
            path: '/settings/relocation',
            implemented: true,
          },
          // Split out of Yagra health by ADR-055 Inc.6: that page is read-only self-monitoring
          // anyone with View may open, this is an Admin-only write-out of the deployment's state.
          {
            labelKey: 'settings.supportBundle',
            descKey: 'descriptions.settingsSupportBundle',
            path: '/settings/support-bundle',
            implemented: true,
          },
          // About sits at the end of System, not in Personal. It describes the deployment (build,
          // licence, links), which is the same subject as everything above it; `Personal` means
          // "settings that affect only me", and a version number is not one (ADR-055 decision 6).
          {
            labelKey: 'settings.about',
            descKey: 'descriptions.settingsAbout',
            path: '/settings/about',
            implemented: true,
          },
        ],
      },
      {
        // Who may sign in to Yagra and what they may do. Device credentials are NOT this — they
        // moved to Nodes ▸ Monitoring setup (ADR-055 decision 4).
        labelKey: 'groups.access',
        items: [
          {
            labelKey: 'settings.users',
            descKey: 'descriptions.settingsUsers',
            path: '/settings/users',
            implemented: true,
          },
          {
            labelKey: 'settings.roles',
            descKey: 'descriptions.settingsRoles',
            path: '/settings/roles',
            implemented: true,
          },
          {
            labelKey: 'settings.auth',
            descKey: 'descriptions.settingsAuth',
            path: '/settings/auth',
            implemented: true,
          },
          {
            labelKey: 'settings.apiTokens',
            descKey: 'descriptions.settingsApiTokens',
            path: '/settings/api-tokens',
            implemented: true,
          },
          {
            labelKey: 'settings.audit',
            descKey: 'descriptions.settingsAudit',
            path: '/settings/audit',
            implemented: true,
          },
        ],
      },
      // There is no `Personal` group. It held Preferences alone, and ADR-055 Inc.7 moved that into
      // the account badge — a shelf that is only the signed-in person's by construction, which is
      // the line decision 6 wanted the group header to draw. The header was the weaker way to draw it.
    ],
  },
];

/** All items of a section, flattened across its groups (ComingSoon path lookup, tests). */
export const sectionItems = (s: NavSection): NavItem[] => s.groups.flatMap((g) => g.items);

/** Whether the account can open the screen at `path`. */
export const mayOpen = (path: string, lacking: Lacking): boolean =>
  !(NAV_ACCESS[path]?.needs ?? []).some(lacking);

/** Where an item opens for this account: its own path, else the first of its tabs the account can
 *  read, else `null` — and then the menu does not draw it. */
export function openPathOf(item: NavItem, lacking: Lacking): string | null {
  if (mayOpen(item.path, lacking)) return item.path;
  if (!item.ownsSubpaths) return null;
  const tabs = Object.keys(NAV_ACCESS).filter((p) => p.startsWith(item.path + '/'));
  return tabs.find((p) => mayOpen(p, lacking)) ?? null;
}

/** A group ready for sidebar rendering. `comingSoon` marks the trailing group that collects every
 *  unimplemented item so placeholders sit together at the bottom, out of the working flow. */
export interface SidebarGroup {
  labelKey?: string;
  items: NavItem[];
  comingSoon?: boolean;
}

/** Render-ready sidebar groups: each semantic group minus its unimplemented items, followed by one
 *  trailing "Coming soon" group gathering all of them (omitted when there are none). An item the
 *  account cannot open is left out, and a group left with none goes with it (ADR-304). Pure — the
 *  SideBar maps straight over the result and nav.test.ts asserts nothing is lost or duplicated. */
export function sidebarGroups(s: NavSection, lacking: Lacking): SidebarGroup[] {
  const out: SidebarGroup[] = [];
  const soon: NavItem[] = [];
  for (const g of s.groups) {
    const open = g.items.filter((i) => openPathOf(i, lacking) !== null);
    const live = open.filter((i) => i.implemented);
    for (const i of open) if (!i.implemented) soon.push(i);
    if (live.length > 0) out.push({ labelKey: g.labelKey, items: live });
  }
  if (soon.length > 0) out.push({ labelKey: 'groups.comingSoon', items: soon, comingSoon: true });
  return out;
}

/** The section that owns a given pathname (longest section-prefix match; defaults to the
 *  first section). Used to light the active top tab and pick the sidebar's item set. */
export function sectionForPath(pathname: string): NavSection {
  // Node detail (/nodes/:id) belongs to the Nodes section.
  const ranked = [...NAV].sort((a, b) => b.path.length - a.path.length);
  for (const s of ranked) {
    const base = '/' + s.key;
    if (pathname === base || pathname.startsWith(base + '/') || pathname === s.path) return s;
  }
  return NAV[0];
}

/**
 * The nav item a route is on, with its section — or `null` when the route is not a nav screen.
 *
 * The query string plays no part: an item is identified by its path. Note how much narrower this is
 * than [`sectionForPath`], which answers "which tab lights up" by prefix and therefore claims
 * `/nodes/<uuid>` for Nodes. This asks "is this route one of the menu's own screens", and the two
 * answers differ for every detail page — which is exactly the distinction [`rememberableRoute`]
 * is built on.
 */
export function navItemForPath(pathname: string): { section: NavSection; item: NavItem } | null {
  for (const s of NAV) {
    for (const item of sectionItems(s)) {
      if (item.path === pathname) return { section: s, item };
      if (item.ownsSubpaths && pathname.startsWith(item.path + '/')) return { section: s, item };
    }
  }
  return null;
}

/**
 * The section and item label keys for a route, or `null`s when the route is not in the nav.
 *
 * Used by the placeholder screen to name where the visitor is. `null` rather than a thrown error or
 * a guessed label: a route can legitimately be outside `NAV` (a detail page, `/login`), and the
 * caller renders a generic heading for those.
 */
export function labelKeysForPath(pathname: string): {
  sectionKey: string | null;
  labelKey: string | null;
} {
  const hit = navItemForPath(pathname);
  if (!hit) return { sectionKey: null, labelKey: null };
  return { sectionKey: hit.section.labelKey, labelKey: hit.item.labelKey };
}

// ── Where a top-bar tab or a menu item goes back to (ADR-134 Inc.2, 3) ───────────────────────
//
// `NavSection.path` above is a constant, and its own doc says so: the tab lands on the section's
// first child, whatever the operator was last looking at. So Dashboard always opened Shared
// dashboard, never the My-dashboard board the operator had left — which is conspicuous now that
// the board itself is remembered (Inc.1), and has been true since the shell's first commit.
//
// The same was true one level down: a sidebar item linked to its bare path, so searching All nodes,
// opening Discovery and clicking All nodes again dropped the term (Inc.3). So there are two
// memories — per section for the tab, per item for the sidebar — written from one route.
//
// Both are read here and nowhere else. All pure: one function decides what may be written, one
// decides what a stored value is worth, and a reader for each memory calls it.

/** How long a remembered route may be before its query is dropped (decision 9). */
export const MAX_REMEMBERED_ROUTE = 512;

/**
 * What to remember for the route the operator has arrived on, or `null` when that route is not one
 * of the menu's own screens — a node detail, `/login`, a vacated address mid-redirect.
 *
 * One answer for both memories: the section's (the top-bar tab, ADR-134 Inc.2) and the item's (the
 * sidebar and the mobile drawer, Inc.3). `itemPath` is the menu item the route is on, which is the
 * key the item memory is kept under.
 *
 * 🚨 **decision 8 lives here.** Remembering "wherever I am" would land the Nodes tab on one device's
 * detail page, and on a 404 once that node is deleted. The query string *is* carried (decision 9), and
 * what makes that safe is not this function: a filter row cannot be closed while it narrows and
 * `Clear all filters (N)` is drawn beside it (ADR-053 Inc.9), so a resurrected filter says so on
 * screen. Remove either of those and this decision needs revisiting.
 */
export function rememberableRoute(
  pathname: string,
  search: string,
): { sectionKey: string; itemPath: string; route: string } | null {
  const hit = navItemForPath(pathname);
  if (!hit) return null;
  // `pathname`, not the item's path: on an item that owns sub-paths it is the tab to come back to.
  return { sectionKey: hit.section.key, itemPath: hit.item.path, route: pathname + search };
}

/**
 * A stored route, if it is still one worth navigating to — else `fallback`.
 *
 * The one place a remembered value is refused, shared by both readers below so the two memories
 * cannot disagree about what is valid. It refuses four kinds: a path `NAV` no longer declares (an
 * item renamed since this session began), a path `belongs` rejects (a value nothing in the app
 * would have written under that key), a screen this account cannot open (ADR-304), and one longer
 * than [`MAX_REMEMBERED_ROUTE`].
 *
 * ⚠️ The length case keeps the path and drops only the query. The screen is still the right screen,
 * so sending the operator somewhere else would be the larger harm.
 */
function rememberedOr(
  stored: string | undefined,
  belongs: (hit: { section: NavSection; item: NavItem }) => boolean,
  lacking: Lacking,
  fallback: string,
): string {
  if (!stored) return fallback;
  const q = stored.indexOf('?');
  const path = q === -1 ? stored : stored.slice(0, q);
  const hit = navItemForPath(path);
  if (!hit || !belongs(hit)) return fallback;
  if (!mayOpen(path in NAV_ACCESS ? path : hit.item.path, lacking)) return fallback;
  return stored.length > MAX_REMEMBERED_ROUTE ? path : stored;
}

/**
 * Where a section's top-bar tab navigates: the last route visited inside that section, else the
 * section's own landing child, else the first of its screens the account can open. `null` when it
 * can open none of them, and then the tab is not drawn (ADR-304).
 */
export function sectionLandingPath(
  section: NavSection,
  bySection: Record<string, string>,
  lacking: Lacking,
): string | null {
  const open = sectionItems(section).flatMap((i) => openPathOf(i, lacking) ?? []);
  if (open.length === 0) return null;
  return rememberedOr(
    bySection[section.key],
    (hit) => hit.section.key === section.key,
    lacking,
    open.includes(section.path) ? section.path : open[0],
  );
}

/**
 * Where a menu item navigates (the sidebar and the mobile drawer): the last route visited on that
 * item's screen — its search term, filters and selection — else the item's bare path (ADR-134
 * Inc.3, decision 13).
 *
 * Kept per item rather than read from the section's memory, because two items share one section:
 * searching All nodes and then opening Discovery overwrites the Nodes section's memory, and the
 * sidebar link back to All nodes used to drop the term with it.
 */
export function itemLandingPath(
  item: NavItem,
  byItem: Record<string, string>,
  lacking: Lacking,
): string {
  return rememberedOr(
    byItem[item.path],
    (hit) => hit.item.path === item.path,
    lacking,
    openPathOf(item, lacking) ?? item.path,
  );
}
