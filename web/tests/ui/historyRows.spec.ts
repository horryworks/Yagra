// SPDX-License-Identifier: AGPL-3.0-only
// Alerts ▸ History since ADR-270: a row opens to show what that transition sent, and the delivery
// log is the screen's second view rather than a page of its own.

import { expect, test } from '../support/app';
import { defaultBodyFor, type Json } from '../support/openapi';

test('a History row opens to the notifications that transition sent', async ({ page }) => {
  await page.goto('/alerts/history');
  const row = page.locator('.dt-row').first();
  await expect(row).toBeVisible();
  // Opening it asks the delivery log for this one alert, and only it.
  const asked = page.waitForRequest(
    (r) =>
      r.url().includes('/api/v1/notification-deliveries') &&
      r.url().includes('subject=') &&
      r.url().includes('check_id='),
  );
  await row.click();
  await asked;
  await expect(page.getByText('Notifications', { exact: true }).last()).toBeVisible();
  // A second click closes it again.
  await row.click();
  await expect(page.locator('.ui-facts')).toHaveCount(0);
});

// Sorted by severity, or filtered to fires, the clear that ended this outage is not on screen. The
// notifications asked for must still stop there, or a later outage's are shown as this one's.
test('an opened row ends its notifications at a clear the list does not hold', async ({ page }) => {
  const api = '/api/v1/alerts/history';
  const [template] = defaultBodyFor(api) as Record<string, Json>[];
  const at = (iso: string) => ({ at_unix_ms: Date.parse(iso), recorded_at: iso });
  const fire = {
    ...template,
    id: '00000000-0000-4000-8000-000000000101',
    subject_kind: 'node',
    metric: 'cpu_util_pct',
    resolved: false,
    rolled_up: false,
    ...at('2026-01-01T10:00:00.000Z'),
  };
  const clear = {
    ...fire,
    id: '00000000-0000-4000-8000-000000000102',
    resolved: true,
    ...at('2026-01-01T10:30:00.000Z'),
  };
  await page.route(
    (url) => url.pathname === api,
    (route) => {
      const q = new URL(route.request().url()).searchParams;
      return route.fulfill({ json: q.has('node_id') ? [fire, clear] : [fire] });
    },
  );
  await page.goto('/alerts/history?phase=fired');
  const asked = page.waitForRequest((r) => r.url().includes('/api/v1/notification-deliveries'));
  await page.locator('.dt-row').first().click();
  expect(new URL((await asked).url()).searchParams.get('until')).toBe('2026-01-01T10:30:00.000Z');
});

test('the delivery log is History’s Notifications view, and its old address leads there', async ({ page }) => {
  await page.goto('/alerts/history');
  const log = page.waitForRequest((r) => r.url().includes('/api/v1/notification-deliveries'));
  await page.getByRole('tab', { name: 'Notifications' }).click();
  await log;
  await expect(page).toHaveURL(/\/alerts\/history\?view=deliveries$/);

  // A bookmark of the old page keeps its filter, under the key the view reads.
  await page.goto('/alerts/deliveries?result=failed');
  await expect(page).toHaveURL(/\/alerts\/history\?sent\.result=failed&view=deliveries/);
  await expect(page.getByRole('tab', { name: 'Notifications' })).toHaveAttribute('aria-selected', 'true');
});

// ADR-295: a delivery that failed for now says it will be sent again, and the opened row says when
// each attempt was made.
test('a delivery waiting to be sent again says so, with the time of each attempt', async ({ page }) => {
  const api = '/api/v1/notification-deliveries';
  const [template] = defaultBodyFor(api) as Record<string, Json>[];
  const attempt = { duration_ms: 40, side: 'remote', status: 503, error: 'unexpected status 503' };
  const waiting = {
    ...template,
    result: 'retrying',
    side: 'remote',
    status: 503,
    attempts: 2,
    attempt_log: [
      { ...attempt, at: '2026-01-01T10:00:00.000Z' },
      { ...attempt, at: '2026-01-01T10:00:30.000Z' },
    ],
  };
  await page.route(
    (url) => url.pathname === api,
    (route) => route.fulfill({ json: [waiting] }),
  );
  await page.goto('/alerts/history?view=deliveries');
  const row = page.locator('.dt-row').first();
  await expect(row.getByText('Will retry', { exact: true })).toBeVisible();
  await row.click();
  const attempts = page.locator('.routing-log-attempts li');
  await expect(attempts).toHaveCount(2);
  await expect(attempts.nth(1)).toContainText(':00:30');
});
