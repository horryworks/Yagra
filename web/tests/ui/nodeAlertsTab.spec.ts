// SPDX-License-Identifier: AGPL-3.0-only
// A node's Alerts tab (ADR-275): that node's alert history, left of Events.
//
// WHY A BROWSER. Which nodes offer the tab and what the request carries are unit-tested
// (`tabs.test.ts`, `historyQuery.test.ts`). What is not: that the tab draws History's log with the
// node fixed — the request names this node, the Site and Node columns are gone, a filter lands
// under the tab's own URL prefix — and that Alerts ▸ History, which now draws the same component,
// still offers its scope picker and both columns. All of that is `.tsx`.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES, deviceNode } from '../support/bootstrap';

const NODE_ID = '00000000-0000-4000-8000-0000000000af';

test.use({
  viewport: { width: 1400, height: 900 },
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/nodes/{node_id}': () => deviceNode(NODE_ID),
    },
  },
});

test('the Alerts tab sits left of Events and reads this node’s history', async ({ page }) => {
  const asked = page.waitForRequest(
    (r) => r.url().includes('/api/v1/alerts/history') && r.url().includes(`node_id=${NODE_ID}`),
  );
  await page.goto(`/nodes/${NODE_ID}`);
  // The bar draws once the node has loaded; reading its names before that reads an empty list.
  await expect(page.getByRole('tab', { name: 'Events' })).toBeVisible();
  const tabs = page.getByRole('tab');
  const names = await tabs.allInnerTexts();
  const at = (name: string) => names.findIndex((n) => n.trim().startsWith(name));
  expect(at('Alerts')).toBeGreaterThan(-1);
  expect(at('Alerts')).toBe(at('Events') - 1);

  await page.getByRole('tab', { name: 'Alerts' }).click();
  await asked;
  await expect(page).toHaveURL(/[?&]tab=alerts/);
  await expect(page.locator('.dt-row').first()).toBeVisible();

  const headers = page.locator('.dt-head');
  await expect(headers.getByText('What', { exact: true })).toBeVisible();
  await expect(headers.getByText('Site', { exact: true })).toHaveCount(0);
  await expect(headers.getByText('Node', { exact: true })).toHaveCount(0);
});

test('a filter on the tab lives under its own prefix and narrows the request', async ({ page }) => {
  await page.goto(`/nodes/${NODE_ID}?tab=alerts&alerts.severity=critical`);
  await page.waitForRequest(
    (r) =>
      r.url().includes('/api/v1/alerts/history') &&
      r.url().includes(`node_id=${NODE_ID}`) &&
      r.url().includes('severity=critical'),
  );
  await expect(page.locator('.dt-row').first()).toBeVisible();
});

test('Alerts ▸ History still offers the scope picker and the Site and Node columns', async ({ page }) => {
  await page.goto('/alerts/history');
  await expect(page.locator('.dt-row').first()).toBeVisible();
  const headers = page.locator('.dt-head');
  await expect(headers.getByText('Site', { exact: true })).toBeVisible();
  await expect(headers.getByText('Node', { exact: true })).toBeVisible();
  await expect(page.locator('.table-filter').first()).toBeVisible();
});
