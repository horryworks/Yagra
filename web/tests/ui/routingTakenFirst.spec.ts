// SPDX-License-Identifier: AGPL-3.0-only
// A routing rule takes its severity and every one above it (ADR-277 Inc.2), so a lower rule placed
// above a higher one takes the higher one's alerts first on the nodes both reach. The coverage
// answer names those pairs in `taken_first`, and the rule list marks the rule that loses them.
//
// The generated mock cannot make this case: its `taken_first` names ids no rule has, so the walk
// never draws the mark. This pins the mark, its press, the "or above" words and the editor's
// options against a list where a Warning rule sits above a Critical one.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

const WARN = '00000000-0000-4000-8000-0000000000a1';
const CRIT = '00000000-0000-4000-8000-0000000000a2';

function rules(): Json {
  const [t] = defaultBodyFor('/api/v1/routing-rules') as Record<string, Json>[];
  return [
    { ...t, id: WARN, name: 'Warnings by mail', severity: 'warning', enabled: true, hold: false },
    { ...t, id: CRIT, name: 'Critical to on-call', severity: 'critical', enabled: true, hold: false },
  ] as unknown as Json;
}

function coverage(): Json {
  const body = defaultBodyFor('/api/v1/routing-coverage') as Record<string, Json>;
  return {
    ...body,
    taken_first: [{ rule_id: CRIT, by_rule_id: WARN, node_count: 12 }],
  } as unknown as Json;
}

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/routing-rules': rules(),
      '/api/v1/routing-coverage': coverage(),
    },
  },
});

test('the rule a lower rule above takes first is marked, and the mark names it', async ({
  page,
  errors,
}) => {
  await page.goto('/alerts/routing');
  const rulesSection = page
    .locator('section')
    .filter({ has: page.getByRole('heading', { name: 'Routing rules', exact: true }) });
  const warn = rulesSection.locator('.dt-row', { hasText: 'Warnings by mail' });
  const crit = rulesSection.locator('.dt-row', { hasText: 'Critical to on-call' });
  await expect(warn).toContainText('Warning or above');
  await expect(crit).toContainText('Critical or above');

  const mark = crit.getByRole('button', { name: /Taken first/ });
  await expect(mark).toBeVisible();
  await expect(warn.getByRole('button', { name: /Taken first/ })).toHaveCount(0);
  // The mark sits inside its cell rather than past its edge.
  const cell = await crit.locator('.dt-cell').nth(1).boundingBox();
  const box = await mark.boundingBox();
  expect(box && cell && box.x + box.width <= cell.x + cell.width + 1).toBe(true);

  await mark.click();
  const pop = page.locator('.infotip-pop');
  await expect(pop).toContainText('Warnings by mail');
  await expect(pop).toContainText('12');
  expect(errors.uncaught).toEqual([]);
});

test('the editor offers every severity but Info, worst first, as "or above"', async ({ page }) => {
  await page.goto('/alerts/routing');
  const row = page.locator('.dt-row', { hasText: 'Critical to on-call' });
  await row.hover();
  await row.getByRole('button', { name: 'Edit rule' }).click();
  const options = page.getByRole('dialog').getByLabel('Severity').locator('option');
  await expect(options).toHaveText(['any severity', 'Unreachable', 'Critical or above', 'Warning or above']);
});
