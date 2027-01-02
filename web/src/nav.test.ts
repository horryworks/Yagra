// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import {
  MAX_REMEMBERED_ROUTE,
  NAV,
  NAV_ACCESS,
  labelKeysForPath,
  mayOpen,
  navItemForPath,
  rememberableRoute,
  sectionForPath,
  sectionItems,
  itemLandingPath,
  sectionLandingPath,
  sidebarGroups,
} from './nav';
import enNav from './locales/en/nav.json';
import jaNav from './locales/ja/nav.json';
import { COLLECTION_TABS, collectionTabPath } from './pages/collectionSetup';
import { ALERT_RULE_TABS, alertRuleTabPath } from './pages/alertRules';
import type { Permission } from './types/api';
import { codeOnly, readSources } from './testSupport/sources';

/** Resolve a dotted key (e.g. 'nodes.metricSets') against a nav bundle, English by default. */
function resolveKey(key: string, bundle: unknown = enNav): unknown {
  return key.split('.').reduce<unknown>((acc, part) => {
    if (acc && typeof acc === 'object') return (acc as Record<string, unknown>)[part];
    return undefined;
  }, bundle);
}

/** An account that lacks nothing. */
const nothing = () => false;
/** An account holding View and `held`. */
const holding = (held: Permission[]) => (p: Permission) => p !== 'view' && !held.includes(p);

describe('the menu offers only what the account can open (ADR-304)', () => {
  const offered = (lacking: (p: Permission) => boolean) =>
    NAV.flatMap((s) => sidebarGroups(s, lacking)).flatMap((g) => g.items.map((i) => i.path));
  const hidden = (lacking: (p: Permission) => boolean) => {
    const on = offered(lacking);
    return NAV.flatMap(sectionItems)
      .map((i) => i.path)
      .filter((p) => !on.includes(p))
      .sort();
  };
  const section = (key: string) => NAV.find((s) => s.key === key)!;

  it('says for every screen and every path tab what it takes', () => {
    const want = [
      ...NAV.flatMap(sectionItems).map((i) => i.path),
      ...COLLECTION_TABS.map(collectionTabPath),
      ...ALERT_RULE_TABS.map(alertRuleTabPath),
    ];
    expect(Object.keys(NAV_ACCESS).sort()).toEqual([...new Set(want)].sort());
  });

  it('leaves a Viewer no screen that only refuses', () => {
    expect(hidden(holding([]))).toEqual([
      '/alerts/routing',
      '/alerts/rules',
      '/events/forwarding',
      '/events/webhooks',
      '/nodes/config-rules',
      '/nodes/config-search',
      '/nodes/credentials',
      '/nodes/duplicates',
      '/nodes/tags',
      '/settings/ai',
      '/settings/api-tokens',
      '/settings/audit',
      '/settings/auth',
      '/settings/config-bundle',
      '/settings/relocation',
      '/settings/support-bundle',
      '/settings/tls',
      '/settings/upgrade',
      '/settings/users',
    ]);
  });

  it('needs every permission a screen names, not one of them', () => {
    const almost = holding(['manage_system', 'manage_credentials']);
    expect(mayOpen('/settings/support-bundle', almost)).toBe(false);
    expect(hidden(nothing)).toEqual([]);
  });

  it('opens a page of tabs on the first tab the account can read', () => {
    const item = sectionItems(section('nodes')).find((i) => i.path === '/nodes/collection')!;
    const viewer = holding([]);
    expect(itemLandingPath(item, {}, viewer)).toBe('/nodes/collection/mib');
    expect(itemLandingPath(item, {}, nothing)).toBe('/nodes/collection');
    // A tab remembered by an account that could read it is not reopened by one that cannot.
    const byItem = { '/nodes/collection': '/nodes/collection/rules?q=x' };
    expect(itemLandingPath(item, byItem, viewer)).toBe('/nodes/collection/mib');
  });

  it('sends a tab to the first screen left, and draws none when nothing is', () => {
    const needsAll = { ...section('events'), groups: [{ items: sectionItems(section('events')).slice(1) }] };
    expect(sectionLandingPath(needsAll, {}, holding(['manage_config']))).toBe('/events/webhooks');
    expect(sectionLandingPath(needsAll, {}, holding([]))).toBeNull();
    const remembered = { events: '/events/forwarding' };
    expect(sectionLandingPath(section('events'), remembered, holding([]))).toBe('/events');
  });
});

describe('nav IA', () => {
  it('maps each top-level path to its own section', () => {
    expect(sectionForPath('/dashboard').key).toBe('dashboard');
    expect(sectionForPath('/nodes').key).toBe('nodes');
    expect(sectionForPath('/alerts').key).toBe('alerts');
  });

  it('keeps sub-feature and drill-down paths within their section', () => {
    expect(sectionForPath('/nodes/collection').key).toBe('nodes');
    expect(sectionForPath('/nodes/abc-123').key).toBe('nodes'); // node detail
    expect(sectionForPath('/alerts/rules').key).toBe('alerts');
    expect(sectionForPath('/nodes/credentials').key).toBe('nodes');
    expect(sectionForPath('/events/webhooks').key).toBe('events');
    expect(sectionForPath('/topology/map').key).toBe('topology');
    // The map left the menu (ADR-191) but still lights its section.
    expect(navItemForPath('/topology/map')).toBeNull();
    expect(sectionForPath('/dashboard/reports').key).toBe('dashboard'); // Reports moved here from Metrics
  });

  it('keeps the Integrations detail path within Settings', () => {
    expect(sectionForPath('/settings/integrations').key).toBe('settings');
    expect(sectionForPath('/settings/integrations/meraki').key).toBe('settings');
  });

  it('keeps the (redirected) nodes/dependencies path within Nodes', () => {
    // The route redirects to /alerts/routing, but the path must still resolve to a section
    // so nothing off-nav lights the wrong tab in transit.
    expect(sectionForPath('/nodes/dependencies').key).toBe('nodes');
  });

  it('resolves every address ADR-055 vacated, so nothing lights a wrong tab in transit', () => {
    // These four redirect (`MovedTo` in routes.tsx). They still have to resolve to *a* section:
    // `sectionForPath` falls back to NAV[0] otherwise, so an old bookmark would flash Dashboard
    // before landing. The old owner is the right answer here — it is where the URL still says it is.
    expect(sectionForPath('/alerts/events').key).toBe('alerts');
    expect(sectionForPath('/alerts/event-sources').key).toBe('alerts');
    expect(sectionForPath('/settings/forwarding').key).toBe('settings');
    expect(sectionForPath('/settings/credentials').key).toBe('settings');
    // ADR-055 Inc.7 vacated this one too — it is a dialog now, and `routes.tsx` opens the dialog
    // on the way to the dashboard rather than letting the settings splat swallow the bookmark.
    expect(sectionForPath('/settings/preferences').key).toBe('settings');
  });

  it('gives passive monitoring one tab, and puts every one of its screens under it', () => {
    // ADR-055 decision 2. The reason the URLs moved at all: `sectionForPath` matches on
    // `'/' + section.key`, so a screen left at `/alerts/events` could not light this tab.
    const events = NAV.find((s) => s.key === 'events')!;
    expect(sectionItems(events).map((i) => i.path)).toEqual([
      '/events',
      '/events/webhooks',
      '/events/forwarding',
    ]);
    for (const item of sectionItems(events)) {
      expect(sectionForPath(item.path).key).toBe('events');
    }
  });

  it('falls back to the first section for unknown paths', () => {
    expect(sectionForPath('/nope').key).toBe(NAV[0].key);
  });

  it('every nav item has a unique absolute path', () => {
    const paths = NAV.flatMap((s) => sectionItems(s).map((i) => i.path));
    expect(new Set(paths).size).toBe(paths.length);
    expect(paths.every((p) => p.startsWith('/'))).toBe(true);
  });

  it('each section lands on a path that belongs to that section', () => {
    for (const s of NAV) {
      expect(sectionForPath(s.path).key).toBe(s.key);
    }
  });

  it('Settings lands on System health (the first sidebar item)', () => {
    expect(NAV.find((s) => s.key === 'settings')?.path).toBe('/settings/system-health');
  });

  it('Settings ▸ System health is backed by a real page', () => {
    const health = sectionItems(NAV.find((s) => s.key === 'settings')!).find(
      (i) => i.path === '/settings/system-health',
    );
    expect(health?.implemented).toBe(true);
  });

  it('Settings ▸ Pollers is backed by a real page (distributed poller fleet)', () => {
    const pollers = sectionItems(NAV.find((s) => s.key === 'settings')!).find(
      (i) => i.path === '/settings/pollers',
    );
    expect(pollers?.implemented).toBe(true);
  });

  it('keeps the inventory checks in their own group, directly under Inventory', () => {
    // ADR-209 decision 10: these read the inventory and list what disagrees, they do not manage it.
    const nodes = NAV.find((s) => s.key === 'nodes')!;
    expect(nodes.groups.map((g) => g.labelKey)).toEqual([
      'groups.inventory',
      'groups.consistencyChecks',
      undefined,
    ]);
    // Config backups (ADR-210 stage 3) is the fleet's view of what the inventory backs up, so it
    // sits with the inventory rather than among the checks. Credentials joined it with ADR-231:
    // with the node itself, it is all that monitoring an ordinary device needs. Tags (ADR-263)
    // come last: they tidy what the steps above created.
    expect(nodes.groups[0].items.map((i) => i.path)).toEqual([
      '/nodes',
      '/nodes/discovery',
      '/nodes/config-backups',
      '/nodes/config-search',
      '/nodes/config-rules',
      '/nodes/credentials',
      '/nodes/tags',
    ]);
    expect(nodes.groups[1].items.map((i) => i.path)).toEqual([
      '/nodes/duplicates',
      '/nodes/subnet-overlaps',
      '/nodes/missing-prefixes',
    ]);
  });

  it('folds the collection screens into one item that owns its tabs', () => {
    // ADR-231 decision 1. The five screens were six menu entries read as steps to be done in order;
    // they are tabs of one page now, and the order of the work is the tab order
    // (`pages/collectionSetup.ts`).
    const nodes = NAV.find((s) => s.key === 'nodes')!;
    const last = nodes.groups[nodes.groups.length - 1];
    expect(last.items.map((i) => [i.path, i.ownsSubpaths])).toEqual([['/nodes/collection', true]]);
  });

  it('puts the alert rules first, ahead of what happens after one fires', () => {
    // The two ways an alert comes into existence are one item with two tabs since ADR-232; before,
    // they were two items side by side. Order = order of the work (R7): decide what fires →
    // decide who hears → decide when to stay quiet.
    const alerts = NAV.find((s) => s.key === 'alerts')!;
    const configure = alerts.groups.find((g) => g.labelKey === 'groups.configure')!;
    expect(configure.items.map((i) => i.path)).toEqual([
      '/alerts/rules',
      '/alerts/routing',
      '/alerts/maintenance',
    ]);
  });

  it('files About under System, and leaves Settings with no Personal group at all', () => {
    // ADR-055 decision 9 (Inc.7) partly reverses decision 6. About still describes the deployment and stays
    // at the end of System. Personal is gone: it held Preferences alone, and Preferences is now a
    // dialog on the account badge — a shelf that is only the signed-in person's by construction,
    // which is the line the group header was drawn to make.
    const settings = NAV.find((s) => s.key === 'settings')!;
    const system = settings.groups.find((g) => g.labelKey === 'groups.system')!;
    expect(system.items[system.items.length - 1].path).toBe('/settings/about');
    // Inc.13 split System's eleven items in two; the menu opens on Yagra health, its first item.
    expect(settings.groups.map((g) => g.labelKey)).toEqual([
      'groups.monitoring',
      'groups.system',
      'groups.access',
    ]);
    expect(settings.groups[0].items[0].path).toBe(settings.path);
    // The screen has no nav entry anywhere — asserted fleet-wide, not just under Settings, so
    // re-filing it somewhere else is a deliberate act rather than a quiet one.
    expect(NAV.flatMap(sectionItems).some((i) => i.path === '/settings/preferences')).toBe(false);
  });

  it('the Nodes ▸ Dependencies placeholder was removed (now a Topology redirect)', () => {
    const nodes = NAV.find((s) => s.key === 'nodes')!;
    expect(sectionItems(nodes).some((i) => i.path === '/nodes/dependencies')).toBe(false);
  });
});

describe('nav i18n keys resolve', () => {
  it('every section, group, item, and description key exists in the English bundle', () => {
    const missing: string[] = [];
    for (const s of NAV) {
      if (resolveKey(s.labelKey) === undefined) missing.push(s.labelKey);
      for (const g of s.groups) {
        if (g.labelKey && resolveKey(g.labelKey) === undefined) missing.push(g.labelKey);
        for (const item of g.items) {
          if (resolveKey(item.labelKey) === undefined) missing.push(item.labelKey);
          if (item.descKey && resolveKey(item.descKey) === undefined) missing.push(item.descKey);
        }
      }
    }
    // The SideBar synthesizes this group header, so it must resolve too.
    if (resolveKey('groups.comingSoon') === undefined) missing.push('groups.comingSoon');
    expect(missing).toEqual([]);
  });
});

describe('nav descriptions are page notes (ADR-200 G7)', () => {
  // `PageHeader` shows an item's description under the screen's title, so it obeys the page-note
  // limit: one line, 80 English / 45 Japanese characters, and not a sentence (no full stop).
  const items = NAV.flatMap(sectionItems);

  it('fit the page-note limit in both languages', () => {
    const over = items.flatMap((item) => {
      const en = String(resolveKey(item.descKey) ?? '');
      const ja = String(resolveKey(item.descKey, jaNav) ?? '');
      const bad = [
        en.length > 80 && `EN ${en.length}`,
        ja.length > 45 && `JA ${ja.length}`,
        /[.。]$/.test(en) && 'EN ends with a full stop',
        /[.。]$/.test(ja) && 'JA ends with a full stop',
        (!en || !ja) && 'missing',
      ].filter(Boolean);
      return bad.length ? [`${item.descKey}: ${bad.join(', ')}`] : [];
    });
    expect(over).toEqual([]);
    // Counts what was inspected: 44 items on 2026-10-06.
    expect(items.length).toBeGreaterThanOrEqual(34);
  });
});

describe('sidebarGroups', () => {
  it('routes every unimplemented item into a single trailing coming-soon group, losing none', () => {
    for (const s of NAV) {
      const groups = sidebarGroups(s, nothing);
      const soonGroups = groups.filter((g) => g.comingSoon);
      expect(soonGroups.length).toBeLessThanOrEqual(1);

      const allItems = sectionItems(s);
      const rendered = groups.flatMap((g) => g.items);
      // No item is lost or duplicated.
      expect(rendered.map((i) => i.path).sort()).toEqual(allItems.map((i) => i.path).sort());

      // Working groups hold only implemented items; the coming-soon group holds only placeholders.
      for (const g of groups) {
        if (g.comingSoon) expect(g.items.every((i) => !i.implemented)).toBe(true);
        else expect(g.items.every((i) => i.implemented)).toBe(true);
      }

      // The coming-soon group, when present, is last.
      if (soonGroups.length === 1) expect(groups[groups.length - 1].comingSoon).toBe(true);
    }
  });

  it('has no placeholders left, and none of the lifted ones came back', () => {
    // Every IA entry now has a real screen. The grouping mechanism above is still tested — this
    // asserts the *current* state, so re-adding a placeholder is a deliberate act that shows up
    // here rather than a quiet regression.
    //
    // Lifting one has two halves — `implemented: true` in `nav.ts` and the real element in
    // `routes.tsx` — and they have to happen together: doing only the second leaves a working page
    // rendered inside a greyed-out "Coming soon" group, with nothing failing.
    const soonPaths = NAV.flatMap((s) => sidebarGroups(s, nothing))
      .filter((g) => g.comingSoon)
      .flatMap((g) => g.items.map((i) => i.path));
    expect(soonPaths).toEqual([]);
    expect(NAV.flatMap(sectionItems).filter((i) => !i.implemented)).toEqual([]);
  });
});

describe('labelKeysForPath', () => {
  it('names the section and item for a route the nav declares', () => {
    const first = sectionItems(NAV[0])[0];
    expect(labelKeysForPath(first.path)).toEqual({
      sectionKey: NAV[0].labelKey,
      labelKey: first.labelKey,
    });
  });

  it('answers nulls for a route outside the nav rather than guessing a label', () => {
    // Detail pages and `/login` are legitimately absent; the caller renders a generic heading.
    expect(labelKeysForPath('/nodes/abc-123')).toEqual({ sectionKey: null, labelKey: null });
    expect(labelKeysForPath('')).toEqual({ sectionKey: null, labelKey: null });
  });
});

describe('navItemForPath', () => {
  it('names the item and its section for a menu screen', () => {
    const hit = navItemForPath('/dashboard/my');
    expect(hit?.section.key).toBe('dashboard');
    expect(hit?.item.labelKey).toBe('dashboard.my');
  });

  it('asks a narrower question than sectionForPath, and the two disagree on a detail page', () => {
    // This difference is the whole basis of what a tab is allowed to remember (ADR-134 Inc.2
    // decision 8): the tab that lights up is a prefix match, the screen that can be returned to is not.
    expect(sectionForPath('/nodes/abc-123').key).toBe('nodes');
    expect(navItemForPath('/nodes/abc-123')).toBeNull();
  });
});

describe('rememberableRoute (what a section may remember)', () => {
  it('remembers a menu screen, carrying its query string', () => {
    // decision 9 — the filter comes back with the screen. Safe because the screen says it is narrowed:
    // the filter row cannot be closed while it filters, and `Clear all filters (N)` sits beside it.
    expect(rememberableRoute('/events', '?message=router')).toEqual({
      sectionKey: 'events',
      itemPath: '/events',
      route: '/events?message=router',
    });
    expect(rememberableRoute('/dashboard/my', '')).toEqual({
      sectionKey: 'dashboard',
      itemPath: '/dashboard/my',
      route: '/dashboard/my',
    });
  });

  it('refuses every route the menu does not declare', () => {
    // decision 8. Every one of these resolves to *a* section — `sectionForPath` never answers null —
    // which is exactly why "which tab lights up" cannot decide what a tab returns to.
    const routes = [
      '/nodes/00000000-0000-4000-8000-0000000000b2', // a node detail: deletable, so a 404 later
      '/login',
      '/settings/preferences', // a dialog since ADR-055 Inc.7; the nav declares it nowhere
      '/settings/integrations/meraki', // deeper than the item that owns it
      '/alerts/events', // a vacated address, caught mid-redirect
      '/nope',
    ];
    expect(routes.filter((p) => rememberableRoute(p, '') === null)).toEqual(routes);
  });
});

describe('sectionLandingPath (where a top-bar tab goes back to)', () => {
  const section = (key: string) => NAV.find((s) => s.key === key)!;

  it('lands on the section’s own child when it has never been visited', () => {
    expect(sectionLandingPath(section('dashboard'), {}, nothing)).toBe('/dashboard');
    expect(sectionLandingPath(section('settings'), {}, nothing)).toBe('/settings/system-health');
  });

  it('returns the remembered screen — the reported symptom, in one line', () => {
    // "open the second board of My dashboard, go to Node, come back to Dashboard, and it shows Shared dashboard".
    expect(sectionLandingPath(section('dashboard'), { dashboard: '/dashboard/my' }, nothing)).toBe(
      '/dashboard/my',
    );
  });

  it('returns the query string with it', () => {
    expect(sectionLandingPath(section('events'), { events: '/events?message=router' }, nothing)).toBe(
      '/events?message=router',
    );
  });

  it('refuses a path the nav no longer declares', () => {
    // A session that began on a build where this item had a different address.
    expect(sectionLandingPath(section('nodes'), { nodes: '/nodes/collection-profiles' }, nothing)).toBe(
      '/nodes',
    );
  });

  it('refuses a path belonging to another section', () => {
    expect(sectionLandingPath(section('nodes'), { nodes: '/dashboard/my' }, nothing)).toBe('/nodes');
  });

  it('drops an over-long query but keeps the screen', () => {
    const long = '/events?message=' + 'x'.repeat(MAX_REMEMBERED_ROUTE);
    expect(long.length).toBeGreaterThan(MAX_REMEMBERED_ROUTE);
    expect(sectionLandingPath(section('events'), { events: long }, nothing)).toBe('/events');
  });

  it('round-trips every screen in the menu, and says how many it inspected', () => {
    const wrong: string[] = [];
    let inspected = 0;
    for (const s of NAV) {
      for (const item of sectionItems(s)) {
        inspected++;
        const hit = rememberableRoute(item.path, '');
        if (!hit || hit.sectionKey !== s.key) {
          wrong.push(item.path);
          continue;
        }
        if (sectionLandingPath(s, { [s.key]: hit.route }, nothing) !== item.path) wrong.push(item.path);
      }
    }
    expect(wrong).toEqual([]);
    // The floor counts what was INSPECTED, not what was found: a lookup that stopped matching
    // would otherwise report "nothing wrong" over zero screens, which is indistinguishable from a
    // healthy nav (floor-must-count-what-was-checked). 44 items today, across 7 sections.
    expect(inspected).toBeGreaterThanOrEqual(34);
  });
});

describe('itemLandingPath (where a sidebar item goes back to, ADR-134 増分 3)', () => {
  const item = (path: string) => {
    const hit = NAV.flatMap((s) => sectionItems(s)).find((i) => i.path === path);
    if (!hit) throw new Error(`no nav item ${path}`);
    return hit;
  };

  it('lands on the item’s bare path when it has never been visited', () => {
    expect(itemLandingPath(item('/nodes'), {}, nothing)).toBe('/nodes');
  });

  it('brings All nodes’ search term back after a visit to Discovery — the reported symptom', () => {
    // "go from All nodes to Discovery, come back, and it was not kept". Both items are in the Nodes
    // section, so the section memory now names Discovery; the item memory is what still holds `q`.
    const byItem = { '/nodes': '/nodes?q=sw&sel=node%3Aabc', '/nodes/discovery': '/nodes/discovery' };
    expect(itemLandingPath(item('/nodes'), byItem, nothing)).toBe('/nodes?q=sw&sel=node%3Aabc');
    expect(itemLandingPath(item('/nodes/discovery'), byItem, nothing)).toBe('/nodes/discovery');
  });

  it('refuses a route that belongs to a different item, even in the same section', () => {
    // Nothing writes that, but a value that got there must not turn one menu item into another.
    expect(itemLandingPath(item('/nodes'), { '/nodes': '/nodes/discovery' }, nothing)).toBe('/nodes');
  });

  it('refuses a path the nav no longer declares', () => {
    expect(itemLandingPath(item('/nodes'), { '/nodes': '/nodes/collection-profiles' }, nothing)).toBe(
      '/nodes',
    );
  });

  it('drops an over-long query but keeps the screen', () => {
    const long = '/events?message=' + 'x'.repeat(MAX_REMEMBERED_ROUTE);
    expect(itemLandingPath(item('/events'), { '/events': long }, nothing)).toBe('/events');
  });

  it('round-trips every screen in the menu, and says how many it inspected', () => {
    const wrong: string[] = [];
    let inspected = 0;
    for (const s of NAV) {
      for (const it of sectionItems(s)) {
        inspected++;
        const hit = rememberableRoute(it.path, '?q=x');
        if (!hit || hit.itemPath !== it.path) {
          wrong.push(it.path);
          continue;
        }
        if (itemLandingPath(it, { [hit.itemPath]: hit.route }, nothing) !== it.path + '?q=x') wrong.push(it.path);
      }
    }
    expect(wrong).toEqual([]);
    // Counts what was inspected, as the section round-trip above does (floor-must-count-what-was-checked).
    expect(inspected).toBeGreaterThanOrEqual(34);
  });
});

describe('a ScreenLink names a screen the menu lists (ADR-200)', () => {
  // `ScreenLink` reads both of its words from the menu, and renders nothing for a path it cannot
  // find there — so a link to a path that is not in `NAV` would be a sentence with a hole in it.
  const targetsIn = (src: string) =>
    [...codeOnly(src).matchAll(/<ScreenLink\s+to=(?:\{\s*)?(['"`])([^'"`]+)\1/g)].map((m) => m[2]);

  it('reads the route out of the tag', () => {
    const src = [
      '// <ScreenLink to="/nowhere" />',
      'components={{ lnk: <ScreenLink to="/settings/pollers" /> }}',
      "<ScreenLink to={'/nodes/credentials'} />",
    ].join('\n');
    expect(targetsIn(src)).toEqual(['/settings/pollers', '/nodes/credentials']);
  });

  it('every ScreenLink in the source points at a menu item', () => {
    const files = readSources(undefined, { exts: ['.tsx'] });
    expect(files.length).toBeGreaterThan(200);
    const stray = files.flatMap(([file, src]) =>
      targetsIn(src)
        .filter((to) => navItemForPath(to) === null)
        .map((to) => `${file}: ${to}`),
    );
    expect(stray).toEqual([]);
  });
});
