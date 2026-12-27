// SPDX-License-Identifier: AGPL-3.0-only
// ADR-228 Inc.5: a list the server pages is sorted by the server. A press of a header has to reach
// the request, under the API's name for the column, and come off again on the third press; the
// browser never reorders the page it holds.

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';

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
