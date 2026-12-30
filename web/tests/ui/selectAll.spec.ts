// SPDX-License-Identifier: AGPL-3.0-only
// The "select all" box over a table's rows (ADR-256).
//
// WHY A BROWSER. The three states live in a DOM property (`indeterminate`) that React cannot
// render, and the phone's row above the cards exists only in card mode — both in `.tsx` files
// Vitest never runs. What a press selects is `lib/selectAll.test.ts`'s.

import type { components } from '../../src/api/schema';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import type { Json } from '../support/openapi';

type Schemas = components['schemas'];

const proposal = (n: number) =>
  ({
    node_id: `00000000-0000-4000-8000-0000000001a${n}`,
    node_name: `ymock-node-${n}`,
    suggested_profile_id: '00000000-0000-4000-8000-0000000002a0',
    suggested_profile_name: 'ymock-profile',
    sys_object_id: '1.3.6.1.4.1.9.1.1',
  }) satisfies Schemas['ReclassifyProposal'];

const view = {
  proposals: [proposal(1), proposal(2), proposal(3)],
  total: 3,
  locked: 0,
  unidentified: 0,
} as unknown as Json;

test.use({ mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/reclassify': view } } });

test('the header box selects every row, shows a dash for some, and clears them all', async ({ page }) => {
  await page.goto('/nodes/collection/reclassify');
  const all = page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' });
  const rows = page.locator('.dt-body').getByRole('checkbox');
  await expect(rows).toHaveCount(3);
  await expect(all).not.toBeChecked();

  await all.click();
  for (const box of await rows.all()) await expect(box).toBeChecked();
  await expect(all).toBeChecked();

  await page.getByRole('checkbox', { name: 'Select ymock-node-2' }).click();
  await expect(all).not.toBeChecked();
  expect(await all.evaluate((el) => (el as HTMLInputElement).indeterminate)).toBe(true);

  // From "some" a press selects everything; from "all" it clears everything.
  await all.click();
  await expect(all).toBeChecked();
  await all.click();
  for (const box of await rows.all()) await expect(box).not.toBeChecked();
  expect(await all.evaluate((el) => (el as HTMLInputElement).indeterminate)).toBe(false);
});

test('a phone gets one select-all row above the cards, not a box in every card', async ({ page }) => {
  // The fixture seeds `uiMode: 'desktop'`; this overwrites it (see `columnResize.spec.ts`).
  await page.setViewportSize({ width: 390, height: 780 });
  await page.addInitScript(() => {
    localStorage.setItem(
      'yagra_prefs',
      JSON.stringify({ state: { theme: 'dark', language: 'en', uiMode: 'auto' }, version: 0 }),
    );
  });
  await page.goto('/nodes/collection/reclassify');
  await expect(page.locator('html')).toHaveAttribute('data-viewport', 'mobile');
  await expect(page.locator('.dt-card')).toHaveCount(3);
  await expect(page.locator('.dt-card').getByRole('checkbox', { name: 'Select all' })).toHaveCount(0);

  const bar = page.locator('.dt-selectall');
  await expect(bar).toContainText('0 / 3');
  await bar.getByRole('checkbox').click();
  await expect(bar).toContainText('3 / 3');
  for (const box of await page.locator('.dt-card').getByRole('checkbox').all()) {
    await expect(box).toBeChecked();
  }
});

// Pressing rows (ADR-256 Inc.5, Inc.6). What a range holds is `lib/selectAll.test.ts`'s; here it
// is which clicks reach it: the modifier keys of a real event, and the row around the box.
test('a press on the row ticks it, Shift takes a run and Ctrl one more, on the box or the row', async ({ page }) => {
  await page.goto('/nodes/collection/reclassify');
  const box = (n: number) => page.getByRole('checkbox', { name: `Select ymock-node-${n}` });
  const row = (n: number) => page.locator('.dt-row').filter({ has: box(n) });
  // The row's own padding, right of the box: never a link or a button.
  const onRow = (n: number, modifiers: ('Shift' | 'Control')[]) =>
    row(n).locator('.dt-cell').first().click({ modifiers, position: { x: 2, y: 2 } });
  const expectTicked = async (want: boolean[]) => {
    for (const [i, on] of want.entries()) await expect(box(i + 1)).toBeChecked({ checked: on });
  };
  await expectTicked([false, false, false]);

  // On the boxes: a run, then the same run cleared.
  await box(1).click();
  await box(3).click({ modifiers: ['Shift'] });
  await expectTicked([true, true, true]);
  await box(1).click({ modifiers: ['Shift'] });
  await expectTicked([false, false, false]);

  // On the row: a plain click ticks it, marks it, and starts the run a Shift+click takes.
  await onRow(1, []);
  await expectTicked([true, false, false]);
  await expect(row(1)).toHaveClass(/is-picked/);
  await expect(row(2)).not.toHaveClass(/is-picked/);
  await onRow(3, ['Shift']);
  await expectTicked([true, true, true]);
  await onRow(1, []);
  await onRow(2, []);
  await expectTicked([false, false, true]);
  await onRow(3, []);

  await onRow(1, ['Control']);
  await onRow(3, ['Control']);
  await expectTicked([true, false, true]);
  await onRow(1, ['Shift']);
  await expectTicked([true, true, true]);
  expect(await page.evaluate(() => String(getSelection()))).toBe('');
  await onRow(2, ['Control']);
  await expectTicked([true, false, true]);
});

// Read off the click itself, not off a new tab: Playwright reports that tab late about one time in ten.
// A link click nobody cancelled is the browser's to open; the router cancels the ones it takes over.
test('Ctrl+click on a name in a row opens the link and leaves the row alone', async ({ page }) => {
  await page.goto('/nodes/collection/reclassify');
  const link = page.getByRole('link', { name: 'ymock-node-2' });
  await expect(link).toHaveAttribute('href', `/nodes/${proposal(2).node_id}`);
  await page.evaluate(() => {
    // On `window`, so it runs after every handler of the app; then it cancels, so no tab opens.
    window.addEventListener('click', (e) => {
      const onLink = e.target instanceof Element && e.target.closest('a') !== null;
      document.body.dataset.click = `${onLink ? 'link' : 'other'}, ${e.defaultPrevented ? 'taken over' : 'left to the browser'}`;
      e.preventDefault();
    });
  });
  await link.click({ modifiers: ['Control'] });
  await expect(page.locator('body')).toHaveAttribute('data-click', 'link, left to the browser');
  await expect(page).toHaveURL(/\/nodes\/collection\/reclassify$/);
  await expect(page.getByRole('checkbox', { name: 'Select ymock-node-2' })).not.toBeChecked();
});

test('dragging over the text of a row to copy it does not tick the row', async ({ page }) => {
  await page.goto('/nodes/collection/reclassify');
  const row = page.locator('.dt-row').first();
  const text = row.getByText('ymock-profile').first();
  const at = await text.boundingBox();
  if (!at) throw new Error('no text to drag over');
  await page.mouse.move(at.x + 1, at.y + at.height / 2);
  await page.mouse.down();
  await page.mouse.move(at.x + at.width - 1, at.y + at.height / 2, { steps: 5 });
  await page.mouse.up();
  expect((await page.evaluate(() => String(getSelection()))).length).toBeGreaterThan(3);
  await expect(row.getByRole('checkbox')).not.toBeChecked();
});

test('a ticked row still looks ticked under the pointer', async ({ page }) => {
  await page.goto('/nodes/collection/reclassify');
  const rows = page.locator('.dt-row');
  const paint = (i: number) => rows.nth(i).evaluate((el) => getComputedStyle(el).backgroundColor);
  await rows.nth(0).locator('.dt-cell').first().click({ position: { x: 2, y: 2 } });
  await rows.nth(1).hover();
  const [picked, plainHover] = [await paint(0), await paint(1)];
  await rows.nth(0).hover();
  await expect.poll(() => paint(0)).not.toBe(picked);
  // It answers the pointer, but not in the colour of a row that is not ticked.
  expect(await paint(0)).not.toBe(plainHover);
  await expect(rows.nth(0)).toHaveClass(/is-picked/);
});
