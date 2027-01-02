// SPDX-License-Identifier: AGPL-3.0-only
// Nodes ▸ Config search (ADR-301).
//
// WHY A BROWSER. That nothing is asked before the button, that the words stay out of the address and
// survive Back, and that words looking for a secret get a warning are wired in `ConfigSearchPage.tsx`,
// which Vitest never runs. What may be sent is `configSearch.test.ts`'s.

import type { components } from '../../src/api/schema';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES, deviceNode } from '../support/bootstrap';
import type { Json } from '../support/openapi';
import { NODE_ID } from '../support/twoLevelTree';

const PATH = '/api/v1/config-backups/search';

const found = (over: Partial<components['schemas']['ConfigSearchResult']> = {}) =>
  ({
    nodes: [
      {
        node_id: NODE_ID,
        name: 'ymock-sw-01',
        group_id: null,
        matched_lines: 7,
        lines: [
          { n: 120, text: ' transport input telnet' },
          { n: 131, text: ' transport input telnet ssh' },
        ],
      },
    ],
    matched_nodes: 1,
    searched: 240,
    not_searched: 5,
    asks_for_secret: false,
    ...over,
  }) satisfies components['schemas']['ConfigSearchResult'] as unknown as Json;

test.describe('a search', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/nodes/{node_id}': () => deviceNode(NODE_ID),
        [PATH]: found(),
      },
    },
  });

  test('names the device and its lines, and the words stay out of the address', async ({
    page,
    errors,
  }) => {
    const asked: string[] = [];
    page.on('request', (r) => {
      if (new URL(r.url()).pathname === PATH) asked.push(r.postData() ?? '');
    });
    await page.goto('/nodes/config-search');
    const box = page.locator('.cfgs-box input');
    const go = page.locator('.cfgs-form button[type="submit"]');
    await expect(go).toBeDisabled();
    await box.fill('input telnet');
    await box.press('Enter');
    await expect(page.locator('.cfgs-counts')).toContainText('240 searched');
    await expect(page.locator('.cfgs-counts')).toContainText('5 not searched');
    await expect(page.locator('.cfgs-line').first()).toContainText('120');
    await expect(page.locator('.cfgs-line mark').first()).toHaveText('input telnet');
    await expect(page.locator('.cfgs-lines')).toContainText('5 more lines');
    expect(asked).toEqual([JSON.stringify({ query: 'input telnet' })]);
    expect(page.url()).not.toContain('telnet');

    const name = page.getByRole('link', { name: 'ymock-sw-01' });
    await expect(name).toHaveAttribute('href', `/nodes/${NODE_ID}?tab=config`);
    await name.click();
    await expect(page.getByRole('tab', { name: 'Config', selected: true })).toBeVisible();
    await page.goBack();
    await expect(box).toHaveValue('input telnet');
    await expect(page.locator('.cfgs-line').first()).toBeVisible();
    expect(errors.uncaught).toEqual([]);
  });
});

test.describe('words that look for a secret', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        [PATH]: found({ nodes: [], matched_nodes: 0, asks_for_secret: true }),
      },
    },
  });

  test('say that its value cannot be searched', async ({ page }) => {
    await page.goto('/nodes/config-search');
    await page.locator('.cfgs-box input').fill('community example');
    await page.locator('.cfgs-form button[type="submit"]').click();
    await expect(page.locator('.ui-callout')).toContainText("can't be searched");
  });
});
