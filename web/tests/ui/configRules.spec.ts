// SPDX-License-Identifier: AGPL-3.0-only
// Nodes ▸ Config rules (ADR-301 stage 2).
//
// WHY A BROWSER. That the dialog says how the fleet stands before anything is saved, what Save sends,
// and that a rule opens its nodes are wired in `ConfigRulesPage.tsx` and `ConfigRuleModal.tsx`, which
// Vitest never runs. The form's judgement is `configRules.test.ts`'s.

import type { components } from '../../src/api/schema';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import type { Json } from '../support/openapi';
import { NODE_ID } from '../support/twoLevelTree';

type Schemas = components['schemas'];
const RULES = '/api/v1/config-rules';
const ID = '00000000-0000-4000-8000-0000000000e1';

const rule = {
  id: ID,
  name: 'ymock-no-telnet',
  enabled: true,
  line: 'transport input telnet',
  must_exist: false,
  from_line_start: true,
  models: [],
  group_id: null,
  severity: 'warning',
  passed: 228,
  violations: 12,
  undecided: 0,
  not_checked: 5,
} satisfies Schemas['ConfigRuleView'];

const broken = {
  nodes: [
    {
      node_id: NODE_ID,
      name: 'ymock-sw-01',
      group_id: null,
      undecided: false,
      lines: [{ n: 120, text: ' transport input telnet' }],
    },
    { node_id: ID, name: 'ymock-sw-02', group_id: null, undecided: true, lines: [] },
  ],
  violations: 1,
  undecided: 1,
} satisfies Schemas['ConfigRuleViolations'];

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      [RULES]: [rule] as unknown as Json,
      [`${RULES}/test`]: { passed: 228, violations: 12, undecided: 0, not_checked: 5 },
      '/api/v1/config-rules/{id}/violations': broken as unknown as Json,
    },
  },
});

test('a new rule says what it will find before it is saved', async ({ page, errors }) => {
  const sent: { path: string; body: unknown }[] = [];
  page.on('request', (r) => {
    const path = new URL(r.url()).pathname;
    if (r.method() === 'POST' && path.startsWith(RULES)) sent.push({ path, body: r.postDataJSON() });
  });
  await page.goto('/nodes/config-rules');
  await page.getByRole('button', { name: 'Add rule' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Rule').fill('no telnet');
  const line = dialog.getByPlaceholder('transport input telnet');
  await line.fill('t');
  await expect(dialog.getByRole('button', { name: 'Add', exact: true })).toBeDisabled();
  await line.fill('transport input telnet');
  await expect(dialog.getByText('Violation 12 · Pass 228')).toBeVisible();
  await expect(dialog.getByText('Saving opens')).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Critical' }).click();
  await expect(dialog.getByText('Saving opens 12 alerts.')).toBeVisible();
  // Asked once for one line, and not again for a change of severity.
  const trial = { line: 'transport input telnet', must_exist: false, from_line_start: true, models: [], group_id: null };
  expect(sent).toEqual([{ path: `${RULES}/test`, body: trial }]);
  await dialog.getByRole('button', { name: 'Add', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(sent[1]).toEqual({
    path: RULES,
    body: { ...trial, name: 'no telnet', enabled: true, severity: 'critical' },
  });
  expect(errors.uncaught).toEqual([]);
});

test.describe('an account restricted to folders', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/auth/me': {
          ...(BOOTSTRAP_OVERRIDES['/api/v1/auth/me'] as object),
          scope: { Groups: [ID] },
        } as unknown as Json,
        [RULES]: [rule] as unknown as Json,
      },
    },
  });
  test('reads the results and is offered no change', async ({ page }) => {
    await page.goto('/nodes/config-rules');
    await expect(page.getByRole('link', { name: 'ymock-no-telnet' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Add rule' })).toHaveCount(0);
    await expect(page.locator('.ytable-actions')).toHaveCount(0);
  });
});

test('a rule opens the devices that break it, with their lines', async ({ page, errors }) => {
  await page.goto('/nodes/config-rules');
  await page.getByRole('link', { name: 'ymock-no-telnet' }).click();
  await expect(page).toHaveURL(new RegExp(`rule=${ID}`));
  await expect(page.locator('.cfg-line').first()).toContainText('120');
  await expect(page.locator('.cfg-line mark')).toHaveText('transport input telnet');
  await expect(page.getByText('Undecided')).toBeVisible();
  await expect(page.getByRole('link', { name: 'ymock-sw-01' })).toHaveAttribute(
    'href',
    `/nodes/${NODE_ID}?tab=config`,
  );
  await page.goBack();
  await expect(page.getByRole('button', { name: 'Add rule' })).toBeVisible();
  expect(errors.uncaught).toEqual([]);
});
