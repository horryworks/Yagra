// SPDX-License-Identifier: AGPL-3.0-only
// The settings card on a wireless controller's APs tab keeps its own height (ADR-064 Inc.B3).
//
// The tab is a column no taller than the screen, and a Card may shrink below its content. So the
// card gave way first: Save sat on the folder select, and on a phone the fields were drawn over the
// list. Every label was still there, which is why only measuring boxes finds it.

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

const NODE_ID = '00000000-0000-4000-8000-0000000000aa';

const controller = {
  node_id: NODE_ID,
  flavor: 'cisco_airespace',
  aps_reported: 40,
  aps_truncated_at: null,
  last_inventory_at: '2026-09-18T00:00:00Z',
  import_aps: true,
  max_aps: 1024,
  ap_group_id: null,
  aps_over_cap: 0,
};

const node = () =>
  ({
    ...(defaultBodyFor(`/api/v1/nodes/${NODE_ID}`) as object),
    kind: 'device',
    snmp_configured: true,
    meraki_device: null,
    wireless: { controller, ap: null },
  }) as unknown as Json;

const aps = () => {
  const page = defaultBodyFor('/api/v1/wireless/aps') as { aps: object[] };
  return {
    controller,
    next: null,
    aps: Array.from({ length: 40 }, (_, i) => ({
      ...page.aps[0],
      ap_id: `00000000-0000-4000-8000-${String(i).padStart(12, '0')}`,
      name: `ap-${String(i).padStart(2, '0')}`,
      state: 'associated',
    })),
  } as unknown as Json;
};

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/nodes/{node_id}': node,
      '/api/v1/wireless/aps': aps,
    },
  },
});

async function open(page: Page, uiMode: string, language: string) {
  await page.addInitScript(
    ([mode, lang]) =>
      localStorage.setItem(
        'yagra_prefs',
        JSON.stringify({ state: { theme: 'dark', language: lang, uiMode: mode }, version: 0 }),
      ),
    [uiMode, language],
  );
  await page.goto(`/nodes/${NODE_ID}?tab=ap`);
  await expect(page.getByText('ap-00', { exact: true })).toBeVisible({ timeout: 15_000 });
}

for (const { uiMode, width } of [
  { uiMode: 'desktop', width: 1200 },
  { uiMode: 'mobile', width: 390 },
]) {
  for (const language of ['en', 'ja']) {
    test(`${uiMode}, ${language}: the settings card holds what it draws and the list starts below it`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await open(page, uiMode, language);
      const box = async (selector: string) => {
        const found = await page.locator(selector).boundingBox();
        if (!found) throw new Error(`${selector} is not drawn`);
        return { top: found.y, bottom: found.y + found.height };
      };
      const card = await box('.nd-ap-settings');
      const fields = await box('.nd-ap-settings .card-body > :last-child');
      const footer = await box('.nd-ap-settings .card-footer');
      const list = await box('.nd-ap-table');
      expect(footer.top, 'Save is below the last field').toBeGreaterThanOrEqual(fields.bottom);
      expect(card.bottom, 'the card reaches past Save').toBeGreaterThanOrEqual(footer.bottom);
      expect(list.top, 'the list starts below the card').toBeGreaterThanOrEqual(card.bottom);
      // The list keeps a height of its own, or every row of a large controller is drawn at once.
      expect(list.bottom - list.top).toBeLessThanOrEqual(900);
    });
  }
}
