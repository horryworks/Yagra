// SPDX-License-Identifier: AGPL-3.0-only
// Two things a list draws that only a browser can judge: a long folder path stays inside its row
// (it wrapped to three lines and covered the rows beside it), and the Japanese result count reads
// as "<noun> <n> <counter>" once the translation has put the two halves together.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

const ids = [1, 2, 3].map((n) => `00000000-0000-4000-8000-0000000000d${n}`);
const names = ['ymock-region-east', 'ymock-prefecture-with-a-long-name', 'ymock-building-seven-third-floor'];

const groups = (() => {
  const [template] = defaultBodyFor('/api/v1/node-groups') as Record<string, Json>[];
  return ids.map((id, i) => ({ ...template, id, name: names[i], parent_id: ids[i - 1] ?? null })) as unknown as Json;
})();

const backups = (() => {
  const [template] = defaultBodyFor('/api/v1/config-backups') as Record<string, Json>[];
  return ids.map((node_id, i) => ({
    ...template,
    node_id,
    name: `ymock-sw-${i}`,
    group_id: ids[2],
    enabled: true,
    configured: true,
  })) as unknown as Json;
})();

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/node-groups': groups,
      '/api/v1/config-backups': backups,
    },
  },
});

test('a long folder path stays inside its row, the folder itself first', async ({ page }) => {
  await page.goto('/nodes/config-backups');
  const cell = page.locator('.yt-folder').first();
  await expect(cell).toBeVisible();
  await expect(cell.locator('.clipped-text').first()).toHaveText(names[2]);
  await expect(cell).toHaveAttribute('title', names.join(' / '));
  const spill = await page.locator('.dt-row').evaluateAll((rows) =>
    rows.map((row) => {
      const r = row.getBoundingClientRect();
      const c = row.querySelector('.yt-folder')!.getBoundingClientRect();
      return Math.max(r.top - c.top, c.bottom - r.bottom);
    }),
  );
  expect(spill).toHaveLength(3);
  for (const px of spill) expect(px).toBeLessThanOrEqual(0);
});

test('the Japanese count says the noun once, before the number', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem(
      'yagra_prefs',
      JSON.stringify({ state: { theme: 'dark', language: 'ja', uiMode: 'desktop' }, version: 0 }),
    );
  });
  await page.goto('/events');
  await expect(page.locator('.table-count').first()).toHaveText(/^(読み込み済みの)?イベント \d+ 件$/);
  await page.goto('/alerts/history');
  await expect(page.locator('.table-count').first()).toHaveText(/^(読み込み済みの)?遷移 \d+ 件$/);
});
