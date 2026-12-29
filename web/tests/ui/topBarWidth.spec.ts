// SPDX-License-Identifier: AGPL-3.0-only
// The section tabs fit the window in Japanese, where they are widest.
//
// Why a browser: whether eight labels fit is text measured in a font. The row scrolls with its
// scrollbar hidden when they do not, so a tab that is cut off says nothing about itself.

import { expect, test } from '../support/app';

test('every section tab is in view at each desktop width, in Japanese', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem(
      'yagra_prefs',
      JSON.stringify({ state: { theme: 'dark', language: 'ja', uiMode: 'desktop' }, version: 0 }),
    );
  });
  await page.goto('/settings/support-bundle');
  const tabs = page.locator('.topbar-tabs');
  await expect(tabs.getByRole('link', { name: '設定', exact: true })).toBeAttached();
  await expect(tabs.locator('.topbar-tab')).toHaveCount(8);
  // Either side of each width the bar changes at.
  for (const width of [1000, 1080, 1081, 1180, 1200, 1320, 1321, 1440]) {
    await page.setViewportSize({ width, height: 800 });
    const cut = await tabs.evaluate((el) => el.scrollWidth - el.clientWidth);
    expect(cut, `${width}px`).toBeLessThanOrEqual(0);
  }
});
