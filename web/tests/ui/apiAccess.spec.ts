// SPDX-License-Identifier: AGPL-3.0-only
// The plain HTTP API port is opened and closed from Settings ▸ API / MCP (ADR-044 Inc.4). Vitest covers the
// judgements (`pages/apiAccess.ts`); this is the wiring: nothing is sent before the confirmation, what
// is sent, and that a deployment that cannot switch is offered no choice.

import type { Route } from '@playwright/test';
import { expect, test } from '../support/app';

const json =
  (body: unknown, status = 200) =>
  (route: Route) =>
    route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const RESTARTING = /Yagra core is restarting/;

test('closing the port asks first, then follows the change until it lands', async ({ page }) => {
  let open = true;
  const asked: unknown[] = [];
  await page.route('**/api/v1/settings/api-port', (route) => {
    if (route.request().method() === 'PUT') {
      asked.push(route.request().postDataJSON());
      return json({ id: 'run', maintenance_window_id: null }, 202)(route);
    }
    return json({ http_open: open, port: 8080, can_switch: true })(route);
  });
  await page.goto('/settings/api-tokens');

  const https = page.getByRole('radio', { name: /^HTTPS only/ });
  const both = page.getByRole('radio', { name: /^HTTPS and HTTP/ });
  await expect(both).toBeChecked();
  await https.click();

  const modal = page.locator('.modal').last();
  await expect(modal).toContainText(':8080');
  expect(asked).toEqual([]);
  await modal.getByRole('button', { name: 'Cancel' }).click();
  await expect(both).toBeChecked();

  await https.click();
  await modal.getByRole('button', { name: 'Close HTTP' }).click();
  await expect(page.getByRole('status').filter({ hasText: RESTARTING })).toBeVisible();
  // A second change on top of a running one would be refused.
  await expect(both).toBeDisabled();
  expect(asked).toEqual([{ http_open: false }]);

  open = false;
  await expect(page.getByRole('status').filter({ hasText: RESTARTING })).toHaveCount(0);
  await expect(https).toBeChecked();
  await expect(both).toBeEnabled();
});

test('a deployment that cannot switch shows the state and no choice', async ({ page }) => {
  await page.route(
    '**/api/v1/settings/api-port',
    json({ http_open: true, port: 8080, can_switch: false }),
  );
  await page.goto('/settings/api-tokens');
  await expect(page.getByText('HTTPS and HTTP')).toBeVisible();
  await expect(page.getByRole('radio')).toHaveCount(0);
});
