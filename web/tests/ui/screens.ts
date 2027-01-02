// SPDX-License-Identifier: AGPL-3.0-only
// What the route walk covers, and what "it rendered" means for each screen (ADR-052 decision 3).
//
// The LIST is derived from `src/nav.ts` — the IA's source of truth — so a screen added to the nav
// is walked from that moment, with no list here to forget. What cannot be derived is the
// *expectation*: a screen made of numbers and charts has no generated string to look for. So the
// per-screen decision is an explicit map, and `screens.spec.ts` pins its key set to the nav in
// both directions. Adding a screen is then one line, and forgetting it is a failed test naming the
// path — the shape `components/NodeDetail/tabs.ts` uses for the same reason.

import { NAV, sectionItems } from '../../src/nav';
import { REPORT_TOOL } from '../support/bootstrap';
import { defaultBodyFor } from '../support/openapi';
import { TEST_IDS } from '../../src/testIds';

export interface Screen {
  path: string;
  /** Short name for the test title. */
  label: string;
  /** Query string the screen needs to show anything (a report needs the run it is reporting on).
   *  Kept apart from `path` because the walk asserts the *pathname* did not move. */
  query?: string;
}

/** Every nav item, flattened. Deduplicated because a section's landing path repeats its first
 *  child. Measured today: 42. The number is not written down anywhere on purpose. */
export const NAV_SCREENS: Screen[] = [
  ...new Map(
    NAV.flatMap((s) => sectionItems(s)).map((i) => [i.path, { path: i.path, label: i.labelKey }]),
  ).values(),
];

/**
 * One Meraki organization's page, opened on **the organization the mock serves**.
 *
 * Unlike `/nodes/{id}`, any UUID will not do here: the page has no endpoint of its own for the
 * organization — it picks the row whose `id` matches the route out of `GET /meraki/orgs` — so an
 * invented id renders its "does not exist" notice, which would pass every check below while
 * walking none of the screen. The id is read from the generated body rather than transcribed, so
 * it moves with the generator instead of drifting from it.
 */
export const MERAKI_ORG_SCREEN = `/settings/integrations/meraki/${
  (defaultBodyFor('/api/v1/meraki/orgs') as { id: string }[])[0].id
}`;

/** The same for a cloud-managed organization's page (ADR-299). */
export const CLOUD_ORG_SCREEN = `/settings/integrations/cloud/mist/${
  (defaultBodyFor('/api/v1/cloud/orgs') as { id: string }[])[0].id
}`;

/** Routes with no nav entry, because they are parameterized or outside the shell. These ARE a
 *  hand-written list, and that is the honest cost of a route the IA does not name — `routes.tsx`
 *  and the three `routeGroups/` files are where to check it against. */
export const EXTRA_SCREENS: Screen[] = [
  // Any UUID matches the `/nodes/{id}` template, so the mock answers whatever we ask for.
  { path: '/nodes/00000000-0000-4000-8000-000000000001', label: 'nodes.detail' },
  { path: '/settings/integrations/meraki', label: 'settings.integrations.meraki' },
  { path: MERAKI_ORG_SCREEN, label: 'settings.integrations.meraki.org' },
  { path: '/settings/integrations/netbox', label: 'settings.integrations.netbox' },
  { path: '/settings/integrations/census', label: 'settings.integrations.census' },
  { path: '/settings/integrations/cloud/mist', label: 'settings.integrations.mist' },
  { path: CLOUD_ORG_SCREEN, label: 'settings.integrations.mist.org' },
  // A report screen with no `?job=` is a scope form, not a report. The id is arbitrary — the mock
  // answers `/analysis/jobs/{id}` for any of them.
  {
    path: `/troubleshoot/report/${REPORT_TOOL}`,
    label: 'troubleshoot.report',
    query: '?job=00000000-0000-4000-8000-000000000002',
  },
  // Off the menu since ADR-191 (opened from the tree, a node's detail and a Geo map pin), so the
  // nav-derived walk no longer reaches it.
  { path: '/topology/map', label: 'topology.map' },
  // The collection setup tabs other than the one at the menu item's own path (ADR-231): a tab is a
  // path, and only the bare `/nodes/collection` comes from the nav.
  { path: '/nodes/collection/rules', label: 'nodes.collection.rules' },
  { path: '/nodes/collection/metric-sets', label: 'nodes.collection.metricSets' },
  { path: '/nodes/collection/mib', label: 'nodes.collection.mib' },
  { path: '/nodes/collection/reclassify', label: 'nodes.collection.reclassify' },
  // The event tab of Alerts ▸ Alert rules (ADR-232); the threshold tab is the hub's own path.
  { path: '/alerts/rules/events', label: 'alerts.alertRules.events' },
  { path: '/login', label: 'login' },
];

export const ALL_SCREENS: Screen[] = [...NAV_SCREENS, ...EXTRA_SCREENS];

/**
 * Screens that legitimately have no `.pageheader-note` — ADR-055 G1's exemption table.
 *
 * Two rows, and that number is the argument for the check existing at all: the ADR reserved the
 * right to abandon G1 if the exemptions outgrew ten, on the grounds that maintaining an exception
 * list is not the same as being protected. Measured before writing it, four screens rendered a
 * `PageHeader` with no note (fixed in Inc.1) and two rendered no `PageHeader` at all — these.
 *
 * A reason here is not a formality. When one of these screens gains a normal header, its row is
 * what tells the next person the exemption has expired.
 */
export const NOTE_EXEMPT: Record<string, string> = {
  '/login': 'The sign-in form, outside the app shell. It has no page header and wants none.',
  '/nodes/00000000-0000-4000-8000-000000000001':
    'Node detail carries its own identity header (name, address, kind badges) instead of the shared one — the subject IS the explanation.',
};

/** The page-note limit (ADR-200): the nav description's 80 English characters. */
export const NOTE_MAX = 80;

/**
 * Screens whose page note is still longer than `NOTE_MAX`, with the increment that shortens it.
 * Each is a `PAGE_NOTES` entry with `until` in `src/proseBudget.test.ts` — a fact the screen does
 * not show yet. Only shrinks: the walk fails an entry whose note has come down to the limit, so a
 * row cannot outlive its reason.
 */
export const LONG_NOTE: Record<string, string> = {};

/**
 * The walk's tenth check (ADR-200): the characters of a screen's own prose — every element whose own
 * text is 40 characters or more, outside the shell, the page note, alerts and table rows, and not
 * served by the mock (`screenGeometry.ts`). Measured on the first run; lower a number in the change
 * that removed the prose, and raise one only with the reason in the commit message.
 *
 * A screen with no entry has a ceiling of 0, so a new screen starts with no prose at all.
 * Blind spots: dialogs, tabs other than the default, Japanese, and phone width.
 */
export const PROSE_CEILING: Record<string, number> = {
  // + the state line that appears while an earlier version's delivery-hours schedules remain (ADR-262 decision 6); it leaves with the last one.
  '/alerts/routing': 173,
  '/events': 93,
  '/events/forwarding': 97,
  '/nodes': 42,
  // ADR-244: +54 for the folded Scan settings line, which names what the sweep will use in place
  // of the four controls it folds away (the mock's pool has no poller, so it opens itself).
  '/nodes/discovery': 307,
  '/nodes/duplicates': 50,
  '/nodes/missing-prefixes': 145,
  '/nodes/subnet-overlaps': 163,
  '/settings/about': 49,
  '/settings/config-bundle': 94,
  // + the Yagra Census tile's one line, the same shape as the Meraki and NetBox ones (ADR-286).
  '/settings/integrations': 264,
  '/settings/integrations/meraki': 130,
  // Why the last sync failed, when one last worked, and why the devices are not being collected; on
  // the organization's own page also that it reached its device limit. State lines, the ones a
  // Meraki organization has (ADR-299).
  '/settings/integrations/cloud/mist': 194,
  [CLOUD_ORG_SCREEN]: 290,
  [MERAKI_ORG_SCREEN]: 378,
  '/settings/integrations/netbox': 58,
  '/settings/pollers': 113,
  '/settings/relocation': 1394,
  '/settings/upgrade': 300,
  // The unresolved count names ports shared through a hub, which it now counts (ADR-043 Inc.5).
  '/topology/map': 131,
  '/troubleshoot': 1319,
  // One line per question card, the kind ADR-200 allows on a pick list (ADR-251 decision 10).
  '/troubleshoot/investigate': 60,
};

export type Expect =
  /** A generated `ymock-` string is visible: the data reached the screen. The default. */
  | { kind: 'marker' }
  /** The screen renders its data as numbers, so assert the sentence those numbers produce. Weaker
   *  than a marker and coupled to English copy (the walk pins the locale), but it is still an
   *  assertion *about the served data* — "1 node in the inventory" is false if the fetch failed. */
  | { kind: 'text'; text: string }
  /** No generated string can reach this screen (SVG-only, charts). Assert a specific element. */
  | { kind: 'locator'; sel: string }
  /** Nothing beyond "no crash, no redirect, no unmocked call" is assertable. Needs a reason —
   *  and every reason here should be re-read when the screen gains content. */
  | { kind: 'none'; why: string };

const MARKER: Expect = { kind: 'marker' };

/** One entry per screen in ALL_SCREENS — no more, no less. See `screens.spec.ts`. */
export const SCREEN_EXPECT: Record<string, Expect> = {
  '/dashboard': MARKER,
  '/dashboard/my': MARKER,
  // The public board starts empty and the Tier1 mock has no saved layout, so there is no widget
  // marker to find — what renders is the empty state and the publication line. That line rather
  // than `NONE`: whether strangers can see this board is the one thing on this screen that must
  // never silently disappear (ADR-055 R6), and an empty board is when a missing one goes unnoticed.
  // ⚠️ **The publication line, not one of its texts.** `.public-dash-state` is whichever of three
  // is up once the switch has answered: the "published" warning, the preview warning, or the quiet
  // "Not published" line the mock's answer produces (ADR-200 drew the warning only while it is
  // true). Asserting one text passed only when the check happened to look at the right moment.
  '/dashboard/public': { kind: 'locator', sel: '.public-dash-state' },
  '/dashboard/reports': MARKER,
  '/nodes': MARKER,
  '/nodes/discovery': MARKER,
  // The node column is resolved by the batch name lookup, whose mock answers the ids it generated
  // rather than this list's, so no `ymock-` name reaches it. The state word is drawn from the row
  // the mock served, and an empty list draws none.
  '/nodes/config-backups': { kind: 'locator', sel: '.cfgbl-mark' },
  // Draws a search box and nothing else until words are entered; `configSearch.spec.ts` has the rest.
  '/nodes/config-search': { kind: 'locator', sel: '.cfgs-box' },
  '/nodes/config-rules': MARKER,
  '/nodes/collection': MARKER,
  '/nodes/collection/rules': MARKER,
  '/nodes/collection/reclassify': MARKER,
  '/nodes/duplicates': MARKER,
  // The tag list is patched to real-looking tags in bootstrap.ts (no `ymock-` string to find).
  '/nodes/tags': { kind: 'text', text: 'TeamA' },
  '/nodes/subnet-overlaps': MARKER,
  '/nodes/missing-prefixes': MARKER,
  '/nodes/collection/metric-sets': MARKER,
  '/nodes/collection/mib': MARKER,
  // An SVG box has no text a query reaches reliably (labels are cut to fit), so the box itself.
  '/topology/map': { kind: 'locator', sel: '.topomap-node' },
  // The one testid in the tree. An SVG `<g>` has no text for a query to reach, so without it the
  // walk could not tell "plotted the groups it was given" from "drew an empty world map".
  '/topology/geo': { kind: 'locator', sel: `[data-testid="${TEST_IDS.geoMapPin}"]` },
  '/alerts': MARKER,
  '/alerts/history': MARKER,
  '/events': MARKER,
  // The Exporters view names each row by the batch name lookup, whose mock answers the ids it
  // generated rather than this list's (as on Config backups), so no `ymock-` name reaches it. A
  // drawn row is what says the list it was given arrived.
  '/flows': { kind: 'locator', sel: '.dt-row' },
  '/alerts/rules': MARKER,
  '/alerts/routing': MARKER,
  '/alerts/rules/events': MARKER,
  '/events/webhooks': MARKER,
  '/alerts/maintenance': MARKER,
  '/troubleshoot': {
    kind: 'none',
    why: 'The tool catalog comes from the client-side registry, not the API. The only served data on it is the run counters, which are numbers.',
  },
  // The question cards come from the web's own registry and read nothing from the API.
  '/troubleshoot/investigate': { kind: 'locator', sel: '.investigate-card' },
  '/troubleshoot/runs': MARKER,
  '/troubleshoot/scheduled': MARKER,
  '/troubleshoot/findings': MARKER,
  '/settings/system-health': MARKER,
  '/settings/pollers': MARKER,
  '/events/forwarding': MARKER,
  '/settings/integrations': {
    kind: 'none',
    why: 'A static catalog card per integration. The Meraki connection state IS derived from the API but renders as a fixed phrase.',
  },
  '/settings/ai': MARKER,
  '/settings/system': {
    kind: 'none',
    why: 'Every field is a number or a checkbox (intervals, retention days, walk toggles) — no string for a marker to ride in on.',
  },
  '/settings/tls': MARKER,
  '/settings/config-bundle': {
    kind: 'none',
    why: 'Export/import buttons and prose only; the screen reads nothing until an operator picks a file.',
  },
  '/settings/support-bundle': {
    kind: 'none',
    why: 'A form the person fills in; the screen reads nothing until its button is pressed. The node picker does resolve names from the API, but only once opened.',
  },
  '/settings/relocation': MARKER,
  '/settings/upgrade': MARKER,
  '/nodes/credentials': MARKER,
  '/settings/users': MARKER,
  '/settings/roles': MARKER,
  '/settings/auth': MARKER,
  '/settings/api-tokens': MARKER,
  '/settings/audit': MARKER,
  '/settings/about': MARKER,
  '/nodes/00000000-0000-4000-8000-000000000001': MARKER,
  '/settings/integrations/meraki': MARKER,
  [MERAKI_ORG_SCREEN]: MARKER,
  '/settings/integrations/netbox': MARKER,
  '/settings/integrations/census': MARKER,
  '/settings/integrations/cloud/mist': MARKER,
  [CLOUD_ORG_SCREEN]: MARKER,
  [`/troubleshoot/report/${REPORT_TOOL}`]: MARKER,
  '/login': {
    kind: 'none',
    why: 'The sign-in form, reached unauthenticated by design. Its behaviour (success / 401 / 429) is Inc.2.',
  },
};
