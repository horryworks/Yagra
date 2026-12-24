// SPDX-License-Identifier: AGPL-3.0-only
// Discovery's Scan a range card (ADR-244): the IP range | Site toggle, the target, the folded
// settings, and Scan under them at the left (Inc.2).
//
// WHY A BROWSER. The layout is the whole change. The first build drew the toggle across the full
// width of the card because the shared segmented control stretches its buttons, and nothing but a
// laid-out page can see that.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

/** One folder that carries an IP range, so the toggle is drawn. */
const groups = (() => {
  const [first] = defaultBodyFor('/api/v1/node-groups') as unknown as Record<string, unknown>[];
  return [
    {
      ...first,
      id: '00000000-0000-4000-8000-0000000000c1',
      parent_id: null,
      origin: null,
      name: 'ymock-site',
      prefixes: [
        { prefix: '192.0.2.0/24', description: 'ymock-lan', source: 'manual' },
        { prefix: '198.51.100.0/24', description: 'ymock-nas', source: 'manual' },
        // Never sweepable: listed with its reason, never ticked and never counted.
        { prefix: '2001:db8::/64', description: '', source: 'manual' },
      ],
    },
  ] as unknown as Json;
})();

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/node-groups': groups,
      '/api/v1/discovery/scans': [],
    },
  },
});

test('the toggle is as wide as its two words, and Scan sits under the settings at the left', async ({
  page,
  errors,
}) => {
  await page.goto('/nodes/discovery');
  const toggle = page.locator('.disco-toggle .ts-seg');
  await expect(toggle.getByRole('button', { name: 'IP range' })).toHaveAttribute(
    'aria-pressed',
    'true',
  );
  const width = (await toggle.boundingBox())?.width ?? 0;
  expect(width).toBeGreaterThan(80);
  expect(width).toBeLessThan(260);

  const field = await page.locator('textarea.disco-range').boundingBox();
  const settings = await page.locator('.disco-how').boundingBox();
  const scan = await page.getByRole('button', { name: 'Scan', exact: true }).boundingBox();
  expect(field && settings && scan).toBeTruthy();
  // Read top to bottom, pressed at the end (ADR-244 Inc.2): below the folded settings, and at the
  // left edge the range field starts at rather than out at the right.
  expect(scan?.y ?? 0).toBeGreaterThanOrEqual((settings?.y ?? 0) + (settings?.height ?? 0));
  expect(Math.abs((scan?.x ?? 0) - (field?.x ?? 0))).toBeLessThan(4);

  // Site swaps the range field for the site picker and its ranges, and keeps the toggle's width.
  await toggle.getByRole('button', { name: 'Site' }).click();
  await expect(page.locator('textarea.disco-range')).toHaveCount(0);
  await expect(page.locator('.disco-site-ranges .checklist-label .mono')).toHaveText([
    '192.0.2.0/24',
    '198.51.100.0/24',
    '2001:db8::/64',
  ]);
  expect((await toggle.boundingBox())?.width ?? 0).toBeLessThan(260);
  expect(errors.uncaught).toEqual([]);
});

// ADR-256 Inc.4: one box over a site's ranges ticks them all or none.
test("a site's ranges are ticked and cleared together, except one that cannot be swept", async ({
  page,
  errors,
}) => {
  await page.goto('/nodes/discovery?group=00000000-0000-4000-8000-0000000000c1');
  const list = page.locator('.disco-site-ranges .checklist');
  const all = list.getByRole('checkbox', { name: 'Select all' });
  const lan = list.getByRole('checkbox', { name: '192.0.2.0/24' });
  const nas = list.getByRole('checkbox', { name: '198.51.100.0/24' });
  const v6 = list.getByRole('checkbox', { name: '2001:db8::/64' });

  // A chosen site opens with everything sweepable ticked, so the first press clears.
  await expect(all).toBeChecked();
  await expect(list.locator('.checklist-head')).toContainText('2 / 2');
  await expect(v6).toBeDisabled();
  await expect(v6).not.toBeChecked();
  await expect(list).toContainText('IPv6');
  await all.click();
  await expect(lan).not.toBeChecked();
  await expect(nas).not.toBeChecked();

  // One ticked: the box shows a dash, and a press takes the rest - but not the IPv6 row.
  await lan.click();
  await expect(all).toHaveAttribute('aria-checked', 'mixed');
  await all.click();
  await expect(nas).toBeChecked();
  await expect(v6).not.toBeChecked();
  await expect(page.locator('.disco-site-ranges')).toContainText('508 addresses');

  // Inc.5: the row is a label, so a modifier click on its text must press it once, not twice.
  const text = (s: string) => list.locator('.checklist-label .mono', { hasText: s });
  await text('198.51.100.0/24').click({ modifiers: ['Control'] });
  await expect(nas).not.toBeChecked();
  await expect(lan).toBeChecked();
  await text('192.0.2.0/24').click({ modifiers: ['Shift'] });
  await expect(lan).toBeChecked();
  await expect(nas).toBeChecked();
  await text('2001:db8::/64').click({ modifiers: ['Control'], force: true });
  await expect(v6).not.toBeChecked();
  expect(errors.uncaught).toEqual([]);
});

// The shell reopens each screen at its last URL (ADR-134), so the toggle has to leave the URL
// saying which side it is on. It used to keep a `?group=` from the node tree's menu after
// switching to IP range, and the operator came back to Site.
test('coming back to Discovery opens the side the toggle was left on', async ({ page, errors }) => {
  await page.goto('/nodes/discovery?group=00000000-0000-4000-8000-0000000000c1');
  const toggle = page.locator('.disco-toggle .ts-seg');
  await expect(toggle.getByRole('button', { name: 'Site' })).toHaveAttribute('aria-pressed', 'true');

  await toggle.getByRole('button', { name: 'IP range' }).click();
  await expect(page).not.toHaveURL(/[?&]group=/);

  await page.goto('/nodes');
  await page.locator('.sidebar-item', { hasText: 'Discovery' }).first().click();
  await expect(toggle.getByRole('button', { name: 'IP range' })).toHaveAttribute(
    'aria-pressed',
    'true',
  );

  // And the other way: a site chosen here is the one the page comes back to.
  await toggle.getByRole('button', { name: 'Site' }).click();
  await expect(page).toHaveURL(/[?&]group=00000000-0000-4000-8000-0000000000c1/);
  expect(errors.uncaught).toEqual([]);
});
