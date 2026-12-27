// SPDX-License-Identifier: AGPL-3.0-only
// ADR-228 Inc.2: a list held in the browser sorts by any column that can say what a row is worth,
// from the first press of its header, and keeps the order in the URL beside its filters.
//
// The values themselves are `lib/clientSort.ts`'s and tested there. What only a browser shows is
// the wiring: that the header became a button, that the press reached the URL, and that the rows
// moved.

import { expect, test } from '../support/app';

test('Pollers opens unsorted, and a header goes ascending, descending, then off', async ({ page }) => {
  await page.goto('/settings/pollers');
  const header = page.locator('.dt-head .dt-h-sort', { hasText: 'Poller' });
  await expect(header).toBeVisible();
  // Unsorted: no column is marked, and every sortable one shows the faint pair (ADR-228 Inc.4).
  await expect(page.locator('.dt-head .dt-h-sort.active')).toHaveCount(0);
  const arrows = page.locator('.dt-head .dt-h-arrow');
  const pairs = page.locator('.dt-head .dt-h-arrow[data-dir="none"]');
  const sortable = await page.locator('.dt-head .dt-h-sort').count();
  await expect(arrows).toHaveCount(sortable);
  await expect(pairs).toHaveCount(sortable);
  await expect(header.locator('.dt-h-arrow')).toBeVisible();
  const atRest = await header.boundingBox();

  await header.click();
  await expect(header.locator('.dt-h-arrow')).toHaveAttribute('data-dir', 'asc');
  await expect(pairs).toHaveCount(sortable - 1);
  // The three pictures share one box, so the press moves nothing.
  expect(await header.boundingBox()).toEqual(atRest);
  await expect(page).toHaveURL(/[?&]sort=poller&dir=asc/);
  await expect(header).toHaveAttribute('aria-sort', 'ascending');

  await header.click();
  await expect(page).toHaveURL(/[?&]dir=desc/);
  await expect(header).toHaveAttribute('aria-sort', 'descending');

  // The third press takes the sort off (ADR-228 Inc.3): no key in the URL, no header marked, the
  // list back in the order it arrived in.
  await header.click();
  await expect(page).not.toHaveURL(/[?&]sort=/);
  await expect(header).toHaveAttribute('aria-sort', 'none');
  await expect(pairs).toHaveCount(sortable);
  await header.click();
  await header.click();

  // A reload keeps it: the order is in the URL, not in component state (ADR-153).
  await page.goto(page.url());
  await expect(page.locator('.dt-head .dt-h-sort', { hasText: 'Poller' })).toHaveAttribute(
    'aria-sort',
    'descending',
  );
});

test('every data column of the Pollers list can sort; only the actions cannot', async ({ page }) => {
  await page.goto('/settings/pollers');
  await expect(page.locator('.dt-head .dt-h').first()).toBeVisible();
  const unsortable = await page.evaluate(() =>
    Array.from(document.querySelectorAll('.dt-head > .dt-h'))
      .filter((c) => !c.querySelector('.dt-h-sort'))
      .map((c) => (c.textContent || '').trim()),
  );
  expect(unsortable).toEqual(['Actions']);
});
