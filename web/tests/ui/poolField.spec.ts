// SPDX-License-Identifier: AGPL-3.0-only
// A poller pool is picked from the pools that exist, never typed (ADR-107 Inc.6). As a text box, a
// mistyped name was saved as a new pool that nothing polls.

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { CHILD_ID, membersByGroup, twoLevelGroups } from '../support/twoLevelTree';

const POOLS = {
  pools: [
    { name: 'default', live: true },
    { name: 'site-a', live: false },
  ],
};

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/pools': POOLS,
      '/api/v1/node-groups': twoLevelGroups(),
      '/api/v1/nodes/by-group': membersByGroup,
    },
  },
});

async function openEditFolder(page: Page) {
  await page.goto(`/nodes?sel=group:${CHILD_ID}`);
  await page
    .locator('.nd-actions')
    .getByRole('button', { name: 'Edit folder', exact: true })
    .click();
  const dialog = page.getByRole('dialog');
  return { dialog, pool: dialog.getByRole('combobox', { name: 'Poller pool (optional)' }) };
}

test('the folder dialog offers the pools, marks the unserved one, and saves the pick', async ({
  page,
}) => {
  const { dialog, pool } = await openEditFolder(page);
  await expect(pool.locator('option')).toHaveText([
    /^Inherited: /,
    'default',
    'site-a (no live poller)',
    // The folder's own pool, which the list lacks: kept, or the select would show "Inherited".
    'ymock-pool',
  ]);
  await expect(pool).toHaveValue('ymock-pool');
  await pool.selectOption('site-a');
  const put = page.waitForRequest(
    (r) => r.method() === 'PUT' && r.url().endsWith(`/node-groups/${CHILD_ID}`),
  );
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  expect((await put).postDataJSON()).toMatchObject({ pool: 'site-a' });
});

test('a pool list that cannot be read says so instead of looking empty', async ({ page }) => {
  await page.route('**/api/v1/pools', (route) => route.fulfill({ status: 500, json: {} }));
  const { dialog } = await openEditFolder(page);
  await expect(dialog.locator('.field-error')).toBeVisible();
});
