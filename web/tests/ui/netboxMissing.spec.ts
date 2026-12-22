// SPDX-License-Identifier: AGPL-3.0-only
// A folder NetBox made and no longer lists says so, and the inventory filter keeps just those
// folders (ADR-100 decision 12).
//
// Why Tier1: what the switch keeps is `lib/pins.ts::focusView`, unit-tested. What Vitest cannot
// run is the tree drawing it, the badge's struck-through letter, the folder's state line and the
// link from the NetBox page arriving with the switch already on. The walk cannot stand in: the
// generated folders carry `netbox_missing: false`, so every walked screen stays green with none
// of this drawn. The lab NetBox lists every site it ever had, so a running box cannot show it
// either.
//
// The folders are the generated row, patched — a hand-written one would be a second copy of the
// contract (testing.md).

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, MOCK_PREFIX, type Json } from '../support/openapi';
import { filterChips, inventorySwitch, pressInventorySwitch } from './inventoryFilter';

const label = (s: string) => `${MOCK_PREFIX}${s}`;
const id = (n: number) => `00000000-0000-4000-8000-0000000000f${n}`;

// Region ─┬─ Gone (NetBox no longer lists it)
//         └─ Kept
// Hand-made
function folders(): Json {
  const [template] = defaultBodyFor('/api/v1/node-groups') as Record<string, Json>[];
  const folder = (
    n: number,
    name: string,
    parent: number | null,
    origin: string | null,
    missing: boolean,
  ) => ({
    ...template,
    id: id(n),
    name: label(name),
    parent_id: parent === null ? null : id(parent),
    group_type: 'generic',
    sort_order: n,
    origin,
    netbox_missing: missing,
  });
  return [
    folder(1, 'region', null, 'netbox', false),
    folder(2, 'gone', 1, 'netbox', true),
    folder(3, 'kept', 1, 'netbox', false),
    folder(4, 'by-hand', null, null, false),
  ] as unknown as Json;
}

test.use({
  mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/node-groups': folders() } },
});

const row = (page: import('@playwright/test').Page, name: string) =>
  page.locator('.ntree-grow').filter({ hasText: label(name) });

test('a folder NetBox no longer lists is marked, and its pane says so', async ({ page, errors }) => {
  await page.goto('/nodes');
  const gone = row(page, 'gone').locator('.ntree-badge');
  const kept = row(page, 'kept').locator('.ntree-badge');
  await expect(gone).toHaveText('N');
  await expect(gone).toHaveAttribute('title', 'No longer synced from NetBox');
  await expect(kept).toHaveAttribute('title', 'Created by the NetBox integration');
  // Struck through, on no tint: a mark that differs from the kept folder's in the browser, not
  // only in its class.
  const look = (badge: typeof gone) =>
    badge.evaluate((el) => {
      const cs = getComputedStyle(el);
      return [cs.textDecorationLine, cs.backgroundColor, cs.color];
    });
  const [goneLine, goneGround, goneInk] = await look(gone);
  const [keptLine, keptGround, keptInk] = await look(kept);
  expect(goneLine).toBe('line-through');
  expect(keptLine).toBe('none');
  expect(goneGround).not.toBe(keptGround);
  expect(goneInk).not.toBe(keptInk);

  await row(page, 'gone').click();
  const band = page.locator('.nd-netbox-missing');
  await expect(band).toHaveText('The last NetBox sync did not include this folder.');
  await expect(band.getByRole('link', { name: 'NetBox sync' })).toHaveAttribute(
    'href',
    '/settings/integrations/netbox',
  );
  await row(page, 'kept').click();
  await expect(page.locator('.nd-netbox-missing')).toHaveCount(0);

  expect(errors.uncaught).toEqual([]);
});

test('the switch keeps the folder NetBox no longer lists and the folder above it', async ({
  page,
  errors,
}) => {
  await page.goto('/nodes');
  // Every row is there before the switch, so the ones that vanish are the switch's doing.
  for (const name of ['region', 'gone', 'kept', 'by-hand']) {
    await expect(row(page, name)).toHaveCount(1);
  }
  await pressInventorySwitch(page, 'No longer synced');
  await expect(inventorySwitch(page, 'No longer synced')).toBeChecked();
  await expect(page).toHaveURL(/[?&]netbox=missing/);
  await expect(row(page, 'gone')).toHaveCount(1);
  await expect(row(page, 'region')).toHaveCount(1);
  await expect(row(page, 'kept')).toHaveCount(0);
  await expect(row(page, 'by-hand')).toHaveCount(0);
  await expect(filterChips(page)).toContainText('No longer synced');

  expect(errors.uncaught).toEqual([]);
});

test('the link the NetBox page gives opens the tree with the switch on', async ({ page, errors }) => {
  await page.goto('/nodes?netbox=missing');
  await expect(row(page, 'gone')).toHaveCount(1);
  await expect(row(page, 'kept')).toHaveCount(0);
  // The chip's ✕ turns it off and the whole tree comes back.
  await filterChips(page)
    .getByRole('button', { name: 'Remove No longer synced' })
    .click();
  await expect(row(page, 'kept')).toHaveCount(1);
  await expect(row(page, 'by-hand')).toHaveCount(1);
  await expect(page).not.toHaveURL(/netbox=missing/);

  expect(errors.uncaught).toEqual([]);
});

test.describe('with Yagra Census folders and no NetBox', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/node-groups': (folders() as Record<string, Json>[]).map((f) =>
          f.origin === null ? f : { ...f, origin: 'census' },
        ) as unknown as Json,
      },
    },
  });

  test('the same switch is offered, and names no NetBox', async ({ page, errors }) => {
    await page.goto('/nodes');
    await expect(row(page, 'kept')).toHaveCount(1);
    await pressInventorySwitch(page, 'No longer synced');
    await expect(row(page, 'gone')).toHaveCount(1);
    await expect(row(page, 'kept')).toHaveCount(0);
    await expect(filterChips(page)).not.toContainText('NetBox');
    expect(errors.uncaught).toEqual([]);
  });
});
