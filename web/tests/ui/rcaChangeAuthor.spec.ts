// SPDX-License-Identifier: AGPL-3.0-only
// Who made a change is withheld from a reader who may not read the audit log (ADR-172 increment 3),
// and the row then gives the action the room the name had instead of leaving it blank.
//
// Why Tier1: it is where a grid cell lands, which only a layout engine can say.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, MOCK_PREFIX, type Json } from '../support/openapi';

const ACTION = `PUT /api/v1/nodes/${MOCK_PREFIX}x`;

function report(): Json {
  const out = defaultBodyFor('/api/v1/rca', 'post') as unknown as {
    body: { evidence: { recent_changes: Record<string, unknown>[] } };
  };
  const change = (username: string | null) => ({ at: '2026-01-01T00:00:00Z', username, action: ACTION, status: 200 });
  out.body.evidence.recent_changes = [change(`${MOCK_PREFIX}ops`), change(null)];
  return out as unknown as Json;
}

test.use({ mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/rca': report() } } });

test('a change with no author leaves no blank column', async ({ page, errors }) => {
  await page.goto('/alerts');
  await page.locator('.active-alerts-explain').first().click();
  const actions = page.getByText(ACTION);
  await expect(actions).toHaveCount(2);
  const named = (await actions.nth(0).boundingBox())!;
  const unnamed = (await actions.nth(1).boundingBox())!;
  expect(named.x - unnamed.x).toBeGreaterThan(90);
  expect(Math.abs(named.x + named.width - unnamed.x - unnamed.width)).toBeLessThan(1);
  expect(errors.uncaught).toEqual([]);
});

test.describe('an explanation read by someone with fewer rights', () => {
  /** What core sends a scoped caller without the audit permission: no names, a count and a flag. */
  function narrowed(): Json {
    const out = report() as unknown as Record<string, unknown> & {
      body: { evidence: Record<string, unknown> };
    };
    out.created_by = null;
    out.generated_at = '2026-01-01T00:00:00Z';
    out.body.evidence.cause_outside_scope = true;
    out.body.evidence.dependents = { named: [], total: 3 };
    return out as unknown as Json;
  }
  test.use({ mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/rca': narrowed() } } });

  test('says the cause is elsewhere, how many nodes hang on it, and nobody by name', async ({ page, errors }) => {
    await page.goto('/alerts');
    await page.locator('.active-alerts-explain').first().click();
    const dialog = page.getByRole('dialog');
    await expect(dialog.getByText('The cause is on a node outside your folders.')).toBeVisible();
    await expect(dialog.locator('.rca-ev-label', { hasText: '(3)' })).toBeVisible();
    const meta = dialog.locator('.rca-meta');
    await expect(meta).toContainText('Generated ');
    await expect(meta).not.toContainText(' by ');
    await expect(dialog).not.toContainText('null');
    expect(errors.uncaught).toEqual([]);
  });
});
