// SPDX-License-Identifier: AGPL-3.0-only
// A reissued bus certificate can be put into service from the screen that reissued it, and turning
// acceptance off opens no empty hand-off dialog (ADR-065 Inc.11).
//
// Vitest covers the judgements (`lib/busCert.ts`); this is the wiring: which button is drawn, which
// request it sends, and what is left on screen afterwards.

import type { Route } from '@playwright/test';
import { expect, test } from '../support/app';

const json =
  (body: unknown, status = 200) =>
  (route: Route) =>
    route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const bus = (materialized: boolean) => ({
  remote_enabled: true,
  can_switch: true,
  can_restart: true,
  certificate: {
    certificate: '-----BEGIN CERTIFICATE-----\nx\n-----END CERTIFICATE-----\n',
    subject: 'CN=nats',
    issuer: 'CN=nats',
    sans: ['nats', 'localhost', '127.0.0.1', '::1', 'yagra.example.net'],
    not_before: '2026-01-01T00:00:00Z',
    not_after: '2099-02-01T00:00:00Z',
    fingerprint_sha256: 'ab'.repeat(32),
    key_algorithm: 'ECDSA P-256',
    expires_in_days: 300,
    issued_at: '2026-01-01T00:00:00Z',
    issued_by: null,
    materialized,
    key_unreadable: false,
  },
});

const RESTARTING = /The bus is being reconfigured now/;

test('a certificate the bus does not serve yet is put into service by a restart', async ({
  page,
}) => {
  await page.route('**/api/v1/settings/bus', json(bus(false)));
  const asked: string[] = [];
  await page.route('**/api/v1/settings/bus/restart', (route) => {
    asked.push(route.request().method());
    return json({ id: 'run', maintenance_window_id: null }, 202)(route);
  });
  await page.goto('/settings/pollers');

  const button = page.getByRole('button', { name: 'Restart the bus…' });
  await button.click();
  const modal = page.locator('.modal').last();
  // Nothing has been asked for yet: the button only opens the confirmation.
  expect(asked).toEqual([]);
  await modal.getByRole('button', { name: 'Restart', exact: true }).click();

  await expect(page.locator('.modal')).toHaveCount(0);
  await expect(page.getByRole('status').filter({ hasText: RESTARTING })).toBeVisible();
  // A second press would restart it twice.
  await expect(button).toHaveCount(0);
  expect(asked).toEqual(['POST']);
});

test('a certificate already in service offers no restart', async ({ page }) => {
  await page.route('**/api/v1/settings/bus', json(bus(true)));
  await page.goto('/settings/pollers');
  await expect(page.getByRole('button', { name: /^Reissue/ })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Restart the bus…' })).toHaveCount(0);
});

test('turning acceptance off opens no hand-off dialog', async ({ page }) => {
  await page.route('**/api/v1/settings/bus', json(bus(true)));
  await page.route(
    '**/api/v1/settings/bus/remote',
    json({ id: 'run', maintenance_window_id: null, poller_secret: null, ca_certificate: null }, 202),
  );
  await page.goto('/settings/pollers');
  await page.getByRole('button', { name: /^Stop accepting/ }).click();
  await page.locator('.modal').last().getByRole('button', { name: 'Turn off' }).click();

  await expect(page.getByRole('status').filter({ hasText: RESTARTING })).toBeVisible();
  await expect(page.locator('.modal')).toHaveCount(0);
});
