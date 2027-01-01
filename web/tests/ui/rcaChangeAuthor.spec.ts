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
