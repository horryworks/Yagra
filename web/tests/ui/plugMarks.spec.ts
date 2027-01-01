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
