// SPDX-License-Identifier: AGPL-3.0-only
// A place whose worst node is unreachable wears the pulled plug on the maps, not the red dot a
// critical one has (ADR-276).
//
// Why Tier1: the two states share one red, so only the drawn shape tells them apart, and the maps
// draw it in their own SVG rather than through `StatusDot`.
//
// Every body is the generated one, patched (testing.md).

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, MOCK_PREFIX, type Json } from '../support/openapi';

const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const [CRIT, GONE, PAIR_A, PAIR_B] = [id(1), id(2), id(3), id(4)];

function folders(): Json {
  const [t] = defaultBodyFor('/api/v1/node-groups') as Record<string, Json>[];
  const g = (gid: string, name: string, lat: number, lon: number) => ({
    ...t,
    id: gid,
    name: `${MOCK_PREFIX}${name}`,
    parent_id: null,
    origin: null,
    latitude: lat,
    longitude: lon,
    geo_group: gid,
  });
  return [
    g(CRIT, 'site-a', 35, 139),
    g(GONE, 'site-b', 51, 0),
    // One coordinate, so these two are always one marker.
    g(PAIR_A, 'site-c', -30, -60),
    g(PAIR_B, 'site-d', -30, -60),
  ] as unknown as Json;
}

const none = { critical: 0, maintenance: 0, ok: 0, unknown: 0, unreachable: 0, warning: 0 };

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/node-groups': folders(),
      '/api/v1/fleet/group-summary': {
        groups: {
          [CRIT]: { ...none, critical: 1 },
          [GONE]: { ...none, unreachable: 1 },
          [PAIR_A]: { ...none, ok: 1 },
          [PAIR_B]: { ...none, unreachable: 1 },
        },
      } as unknown as Json,
    },
  },
});

test('the Geo map draws an unreachable site as a plug and a critical one as a dot', async ({ page, errors }) => {
  await page.goto('/topology/geo');
  const pins = page.getByTestId('geo-map-pin');
  await expect(pins).toHaveCount(2);
  await expect(pins.locator('.plug-disc')).toHaveCount(1);
  // The plug is the unreachable site's: open it and read the name.
  await pins.filter({ has: page.locator('.plug-disc') }).click();
  await expect(page.getByRole('dialog', { name: `${MOCK_PREFIX}site-b` })).toBeVisible();

  const cluster = page.getByTestId('geo-map-cluster');
  await expect(cluster).toHaveCount(1);
  await expect(cluster.locator('.plug-disc')).toHaveCount(1);
  await expect(cluster).toContainText('2');
  expect(errors.uncaught).toEqual([]);
  expect(errors.logged).toEqual([]);
});

const AP_GONE = id(21);

/** A switch and an access point that do not answer, and a router whose readings are bad. */
function level(): Json {
  const body = defaultBodyFor('/api/v1/topology/map') as Record<string, unknown>;
  const [nodeT] = body.nodes as Record<string, unknown>[];
  const node = (nid: string, name: string, role: string, state: string, folder: string[]) => ({
    ...nodeT,
    id: nid,
    name: `${MOCK_PREFIX}${name}`,
    state,
    role,
    access_point: role === 'access_point',
    folder_path: folder.map((n, i) => ({ id: id(90 + i), name: n })),
    root_cause: null,
  });
  return {
    ...body,
    group: { id: CRIT, name: `${MOCK_PREFIX}site-a` },
    overflow: false,
    nodes: [
      node(id(10), 'router', 'edge', 'critical', []),
      node(id(11), 'sw', 'l2_switch', 'unreachable', ['floor-1', 'room-1']),
      node(AP_GONE, 'ap', 'access_point', 'unreachable', []),
    ],
    edges: [],
    folders: [],
    stubs: [],
    placement: [],
  } as unknown as Json;
}

test.describe('the network map', () => {
  test.use({
    mockConfig: {
      overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/node-groups': folders(), '/api/v1/topology/map': level() },
    },
  });

  test('draws the plug on a box, on the rim of an access point and in the legend', async ({ page, errors }) => {
    await page.goto(`/topology/map?group=${CRIT}`);
    const box = (nid: string) => page.locator(`.topomap [data-box-id="node:${nid}"]`);
    const dot = 'circle[r="5"]';
    await expect(box(id(10)).locator(dot)).toHaveCount(1);
    await expect(box(id(11)).locator(dot)).toHaveCount(0);
    // The plug, and the folder that stands before the place the switch is filed in.
    await expect(box(id(11)).locator('svg')).toHaveCount(2);
    await expect(box(id(11))).toContainText('floor-1 / room-1');
    await expect(box(AP_GONE).locator('.plug-disc')).toHaveCount(1);

    const legend = page.locator('.topomap-panel-legend li');
    await expect(legend.filter({ hasText: 'Unreachable' }).locator('.topomap-legend-dot svg')).toHaveCount(1);
    await expect(legend.filter({ hasText: 'Critical' }).locator('.topomap-legend-dot svg')).toHaveCount(0);
    expect(errors.uncaught).toEqual([]);
  });
});

test.describe('the dashboard', () => {
  const widgets = ['status-summary', 'geo-map', 'site-matrix'].map((type, i) => ({
    instanceId: `w${i}`,
    type,
    span: 12,
  }));
  test.use({
    viewport: { width: 1440, height: 900 },
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/dashboard': { version: 3, boards: [{ id: 'b1', name: 'Board', widgets }] } as unknown as Json,
        '/api/v1/node-groups': folders(),
        '/api/v1/fleet/summary': {
          ...(defaultBodyFor('/api/v1/fleet/summary') as Record<string, Json>),
          total: 3,
          states: { ...none, critical: 1, unreachable: 2 },
        } as unknown as Json,
        '/api/v1/fleet/group-summary': {
          groups: { [CRIT]: { ...none, critical: 1 }, [GONE]: { ...none, unreachable: 1 } },
        } as unknown as Json,
      },
    },
  });

  test('draws the plug in the status summary, the site map and the site matrix', async ({ page, errors }) => {
    await page.goto('/dashboard/my');
    const states = page.locator('.statussummary-item');
    await expect(states).toHaveCount(2);
    await expect(states.filter({ hasText: 'Unreachable' }).locator('.statussummary-dot svg')).toHaveCount(1);
    await expect(states.filter({ hasText: 'Critical' }).locator('.statussummary-dot svg')).toHaveCount(0);

    await expect(page.locator('.geo-pin')).not.toHaveCount(0);
    await expect(page.locator('.geo-pin.plug-disc')).toHaveCount(1);

    const tiles = page.locator('.matrix-tile');
    await expect(tiles).toHaveCount(2);
    await expect(tiles.filter({ hasText: 'site-b' }).locator('.statusdot-chip')).toHaveCount(1);
    await expect(tiles.filter({ hasText: 'site-a' }).locator('.statusdot-chip')).toHaveCount(0);
    expect(errors.uncaught).toEqual([]);
  });
});
