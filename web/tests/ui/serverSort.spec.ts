// SPDX-License-Identifier: AGPL-3.0-only
// ADR-228 Inc.5: a list the server pages is sorted by the server. A press of a header has to reach
// the request, under the API's name for the column, and come off again on the third press; the
// browser never reorders the page it holds.

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { defaultBodyFor, type Json } from '../support/openapi';

const LISTS = [
  { name: 'alert history', url: '/alerts/history', api: '/api/v1/alerts/history', header: 'Node', key: 'sort=node_q', token: 'node' },
  {
    name: 'the delivery log',
    url: '/alerts/history?view=deliveries',
    api: '/api/v1/notification-deliveries',
    header: 'Channel',
    key: 'sent.sort=channel',
    token: 'channel',
  },
  { name: 'all findings', url: '/troubleshoot/findings', api: '/api/v1/analysis/findings', header: 'What', key: 'sort=q', token: 'what' },
];

/** Waits for a request to `api` that carries exactly this sort and starts from the top. Matching on
 *  the sort, not on "the next request", because the first load may still be on its way at the press. */
const asks = (page: Page, api: string, sort: string | null, dir: string | null) =>
  page.waitForRequest((r) => {
    const url = new URL(r.url());
    const q = url.searchParams;
    return url.pathname === api && q.get('sort') === sort && q.get('dir') === dir && !q.has('before');
  });

for (const list of LISTS) {
  test(`${list.name} asks the server for the order its header shows`, async ({ page }) => {
    await page.goto(list.url);
    const header = page.locator('.dt-head .dt-h-sort', { hasText: list.header });
    await expect(header).toHaveAttribute('aria-sort', 'none');

    let asked = asks(page, list.api, list.token, 'asc');
    await header.click();
    await asked;
    await expect(header).toHaveAttribute('aria-sort', 'ascending');
    expect(page.url()).toContain(list.key);

    asked = asks(page, list.api, list.token, 'desc');
    await header.click();
    await asked;

    asked = asks(page, list.api, null, null);
    await header.click();
    await asked;
    expect(page.url()).not.toContain('sort=');
  });
}

test('the event log and the audit log offer no sort', async ({ page }) => {
  for (const url of ['/events', '/settings/audit']) {
    await page.goto(url);
    await expect(page.locator('.dt-head .dt-h').first()).toBeVisible();
    await expect(page.locator('.dt-head .dt-h-sort')).toHaveCount(0);
  }
});

// A next page asked for in one order must not land in another. The page is held on the wire while
// the operator sorts, which is what a slow link does.
for (const list of LISTS) {
  test(`${list.name} drops a next page of the order before the sort`, async ({ page }) => {
    const [template] = defaultBodyFor(list.api) as Record<string, Json>[];
    const at = (n: number) => new Date(Date.UTC(2026, 0, 1, 0, 0, 1000 - n)).toISOString();
    // Numeric ids in one list, uuids in the others.
    const id = (n: number) =>
      typeof template.id === 'number' ? n : `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
    const rows = (from: number, count: number) =>
      Array.from({ length: count }, (_, i) => ({ ...template, id: id(from + i), at: at(from + i), recorded_at: at(from + i) }));

    let release: () => void = () => undefined;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    await page.route(
      (url) => url.pathname === list.api,
      async (route) => {
        const q = new URL(route.request().url()).searchParams;
        if (q.has('before')) {
          await held;
          await route.fulfill({ json: rows(500, 3) });
        } else {
          await route.fulfill({ json: q.has('sort') ? rows(1, 2) : rows(1, 100) });
        }
      },
    );
    const next = page.waitForRequest((r) => {
      const url = new URL(r.url());
      return url.pathname === list.api && url.searchParams.has('before');
    });
    await page.goto(list.url);
    await expect(page.locator('.dt-row').first()).toBeVisible();
    await page.locator('.dt-row').first().hover();
    await expect(async () => {
      await page.mouse.wheel(0, 20_000);
      await Promise.race([next, page.waitForTimeout(200).then(() => Promise.reject(new Error('not asked yet')))]);
    }).toPass();

    await page.locator('.dt-head .dt-h-sort', { hasText: list.header }).click();
    await expect(page.locator('.dt-row')).toHaveCount(2);
    const landed = page.waitForResponse((r) => new URL(r.url()).searchParams.has('before'));
    release();
    await (await landed).finished();
    await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
    await expect(page.locator('.dt-row'), 'rows of the old order were added').toHaveCount(2);
  });
}

// The other half of the same moment: the header is pressed with the list already scrolled to its
// end, so the table asks for more before the first page of the new order has landed. The rows on
// screen are the old order's, and their cursor means nothing in the new one.
test('alert history does not continue a new order from the old one', async ({ page }) => {
  const [list] = LISTS;
  const [template] = defaultBodyFor(list.api) as Record<string, Json>[];
  const at = (n: number) => new Date(Date.UTC(2026, 0, 1, 0, 0, 1000 - n)).toISOString();
  const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
  const rows = (from: number, count: number) =>
    Array.from({ length: count }, (_, i) => ({ ...template, id: id(from + i), at: at(from + i), recorded_at: at(from + i) }));

  let release: () => void = () => undefined;
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  const continued: string[] = [];
  let older = 0;
  await page.route(
    (url) => url.pathname === list.api,
    async (route) => {
      const q = new URL(route.request().url()).searchParams;
      if (q.has('before')) {
        if (q.has('sort')) continued.push(q.toString());
        older += 1;
        // Refused, so the last row on screen stays the one a next page would continue from.
        await route.fulfill({ status: 500, json: {} });
      } else if (q.has('sort')) {
        await held;
        await route.fulfill({ json: rows(1, 2) });
      } else {
        await route.fulfill({ json: rows(1, 100) });
      }
    },
  );
  await page.goto(list.url);
  await expect(page.locator('.dt-row').first()).toBeVisible();
  await page.locator('.dt-row').first().hover();
  await expect(async () => {
    await page.mouse.wheel(0, 20_000);
    await page.waitForTimeout(100);
    expect(older).toBeGreaterThan(0);
  }).toPass();

  const asked = asks(page, list.api, list.token, 'asc');
  await page.locator('.dt-head .dt-h-sort', { hasText: list.header }).click();
  await asked;
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
  release();
  await expect(page.locator('.dt-row')).toHaveCount(2);
  expect(continued, 'the new order was continued from a row of the old one').toEqual([]);
});
