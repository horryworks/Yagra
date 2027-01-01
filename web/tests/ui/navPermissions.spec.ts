// SPDX-License-Identifier: AGPL-3.0-only
// A screen the account cannot open is not in the menu (ADR-304). The rule is pure and tested in
// `src/nav.test.ts`; what is checked here is that the sidebar, the top bar and the tabs ask it.

import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { expect, test } from '../support/app';
import type { Json } from '../support/openapi';

const viewOnly = (() => {
  const base = BOOTSTRAP_OVERRIDES['/api/v1/roles'] as unknown as {
    roles: { key: string; permissions: string[] }[];
  };
  return {
    ...base,
    roles: base.roles.map((r) => ({ ...r, permissions: ['view'] })),
  } as unknown as Json;
})();

test.describe('with View alone', () => {
  test.use({ mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/roles': viewOnly } } });

  test('the sidebar leaves out what would be refused and keeps the rest', async ({ page }) => {
    await page.goto('/settings/about');
    const menu = page.locator('.sidebar');
    await expect(menu.locator('a[href="/settings/system-health"]')).toBeVisible();
    await expect(menu.locator('a[href="/settings/users"]')).toHaveCount(0);
    await expect(menu.locator('a[href="/settings/upgrade"]')).toHaveCount(0);
    // Every section still has a screen anyone can read, so every tab is there.
    await expect(page.locator('.topbar-tab')).toHaveCount(8);
  });

  test('Collection setup opens on the tab that can be read, and offers only that', async ({
    page,
  }) => {
    await page.goto('/nodes');
    await page.locator('.sidebar a[href="/nodes/collection/mib"]').click();
    await expect(page).toHaveURL(/\/nodes\/collection\/mib$/);
    await expect(page.locator('[role="tablist"] .ui-tab')).toHaveCount(1);
  });
});

test('an account that may do everything sees every screen', async ({ page }) => {
  await page.goto('/settings/about');
  await expect(page.locator('.sidebar a[href="/settings/users"]')).toBeVisible();
});
