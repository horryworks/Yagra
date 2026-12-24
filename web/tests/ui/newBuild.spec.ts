// SPDX-License-Identifier: AGPL-3.0-only
// An open tab moves to a newer WebUI by itself (ADR-290).
//
// The upgrade is played by answering `/index.html` — the one file the page re-reads to learn which
// build is served — with other asset names. A reload fetches the screen's own address, so it always
// brings the same bundle back: every test here therefore also runs the case a deployment must
// survive, a server that still looks newer after the reload. One reload, never a second.

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import type { Json } from '../support/openapi';

const NEW_INDEX =
  '<!doctype html><html><head><script type="module" src="/assets/index-NEXT.js"></script></head></html>';

const button = (page: Page) => page.getByRole('button', { name: 'Load new version' });

/** Serve a newer build from now on, and count the documents this tab loads. */
async function serveNewBuild(page: Page): Promise<() => number> {
  let documents = 0;
  page.on('domcontentloaded', () => {
    documents += 1;
  });
  await page.route('**/index.html', (r) =>
    r.fulfill({ status: 200, contentType: 'text/html', body: NEW_INDEX }),
  );
  return () => documents;
}

/** Start signed out. The harness seeds a session into every document, so this takes it away again:
 *  from every document, or only from the first when the test signs in. */
async function signedOut(page: Page, { firstDocumentOnly = false } = {}) {
  await page.addInitScript((once) => {
    if (once && sessionStorage.getItem('test_started')) return;
    sessionStorage.setItem('test_started', '1');
    localStorage.removeItem('yagra_token');
  }, firstDocumentOnly);
}

/** Long enough for a reload that should not happen to have happened. */
const settle = (page: Page) => page.waitForTimeout(1500);

const alertsTab = (page: Page) =>
  page.locator('.topbar-tabs').getByRole('link', { name: 'Alerts', exact: true });

test('nothing is offered while the served build is the running one', async ({ page }) => {
  const asked = page.waitForResponse('**/index.html');
  await page.goto('/dashboard');
  await asked;
  await settle(page);
  await expect(button(page)).toHaveCount(0);
});

test('the button says so and loads the new build', async ({ page }) => {
  const documents = await serveNewBuild(page);
  await page.goto('/dashboard');
  await expect(button(page)).toBeVisible();
  expect(documents()).toBe(1);
  await button(page).click();
  await expect.poll(documents).toBe(2);
});

test('moving to another screen reloads there, once', async ({ page }) => {
  const documents = await serveNewBuild(page);
  await page.goto('/dashboard');
  await expect(button(page)).toBeVisible();

  await alertsTab(page).click();
  await expect.poll(documents).toBe(2);
  await expect(page).toHaveURL(/\/alerts$/);

  // The server still names another build, so the button is back — and no move reloads again.
  await expect(button(page)).toBeVisible();
  await page.locator('.topbar-home').click();
  await expect(page).toHaveURL(/\/dashboard$/);
  await settle(page);
  expect(documents()).toBe(2);
});

test('a change in the query string is not another screen', async ({ page }) => {
  const documents = await serveNewBuild(page);
  await page.goto('/alerts');
  await expect(button(page)).toBeVisible();
  await page.evaluate(() => {
    history.pushState({}, '', '/alerts?severity=critical');
    window.dispatchEvent(new PopStateEvent('popstate'));
  });
  await settle(page);
  expect(documents()).toBe(1);
});

test('a write still being sent puts the reload off', async ({ page }) => {
  const documents = await serveNewBuild(page);
  await page.goto('/dashboard');
  await expect(button(page)).toBeVisible();

  // A preference saved by the shell: held open, so the move happens while it is on its way.
  let answer = () => {};
  const held = new Promise<void>((resolve) => {
    answer = resolve;
  });
  await page.route('**/api/v1/preferences', async (r) => {
    if (r.request().method() !== 'PUT') return r.fallback();
    await held;
    await r.fallback();
  });
  await page.locator('.zclock button').first().click();
  await page.getByText('Tokyo').first().click();
  await alertsTab(page).click();
  await page.waitForTimeout(4_000); // past the three seconds it waits for the write
  expect(documents()).toBe(1);

  const saved = page.waitForResponse('**/api/v1/preferences');
  answer();
  await saved;
  await page.locator('.topbar-home').click();
  await expect.poll(documents).toBe(2);
});

test('an open dialog puts the reload off', async ({ page }) => {
  const documents = await serveNewBuild(page);
  await page.goto('/alerts/maintenance');
  await expect(button(page)).toBeVisible();
  await page.evaluate(() => {
    // A dialog that outlives the move, as one owned by the shell does.
    const dialog = document.createElement('div');
    dialog.setAttribute('aria-modal', 'true');
    document.body.append(dialog);
  });
  await alertsTab(page).click();
  await settle(page);
  expect(documents()).toBe(1);
});

test.describe('core is down', () => {
  test.use({
    mockConfig: { overrides: BOOTSTRAP_OVERRIDES, failures: { '/api/v1/config': 503 } },
  });
  test('the reload waits for it', async ({ page }) => {
    const documents = await serveNewBuild(page);
    await signedOut(page);
    await page.goto('/dashboard');
    // Two retries five seconds apart, then the form.
    await expect(page.getByLabel('Username')).toBeVisible({ timeout: 20_000 });
    await settle(page);
    expect(documents()).toBe(1);
  });
});

test('an untouched sign-in form reloads at once, and keeps the address', async ({ page }) => {
  const documents = await serveNewBuild(page);
  await signedOut(page);
  await page.goto('/alerts/history?severity=critical');
  await expect.poll(documents).toBe(2);
  await expect(page.getByLabel('Username')).toBeVisible();
  await expect(page).toHaveURL(/\/alerts\/history\?severity=critical$/);
  await settle(page);
  expect(documents()).toBe(2);
});

test('a sign-in form being filled in reloads after the sign-in', async ({ page }) => {
  test.setTimeout(60_000); // up to 15 s of it is the wait below, which left a busy machine no room
  await signedOut(page, { firstDocumentOnly: true });
  let documents = () => 0;
  await page.goto('/alerts');
  await page.getByLabel('Username').fill('someone');
  documents = await serveNewBuild(page);
  await page.waitForResponse('**/index.html', { timeout: 20_000 }); // the form asks every 15 s
  await settle(page);
  expect(documents()).toBe(0);
  await expect(page.getByLabel('Username')).toHaveValue('someone');

  await page.getByLabel('Password').fill('something');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  await expect.poll(documents).toBe(1);
  await expect(page).toHaveURL(/\/alerts$/);
  await expect(page.locator('.topbar')).toBeVisible();
});

test.describe('the public board', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/config': {
          ...(BOOTSTRAP_OVERRIDES['/api/v1/config'] as Record<string, Json>),
          public_dashboard: true,
        },
      },
    },
  });
  test('reloads by itself, once', async ({ page }) => {
    const documents = await serveNewBuild(page);
    await signedOut(page);
    await page.goto('/dashboard/public');
    await expect.poll(documents).toBe(2);
    await expect(page.locator('.public-shell')).toBeVisible();
    await settle(page);
    expect(documents()).toBe(2);
  });
});

test.describe('a dashboard on a wall', () => {
  test('reloads after five untouched minutes', async ({ page }) => {
    await page.clock.install();
    const documents = await serveNewBuild(page);
    await page.goto('/dashboard/my');
    await expect(button(page)).toBeVisible();
    await page.clock.runFor(4 * 60_000);
    expect(documents()).toBe(1);
    await page.clock.runFor(2 * 60_000);
    await expect.poll(documents).toBe(2);
  });

  test('stays while its layout is being edited', async ({ page }) => {
    await page.clock.install();
    const documents = await serveNewBuild(page);
    await page.goto('/dashboard/my');
    await page.getByRole('button', { name: 'Customize' }).first().click();
    await page.clock.runFor(7 * 60_000);
    await page.waitForTimeout(500);
    expect(documents()).toBe(1);
  });

  test('another screen left alone stays', async ({ page }) => {
    await page.clock.install();
    const documents = await serveNewBuild(page);
    await page.goto('/alerts');
    await expect(button(page)).toBeVisible();
    await page.clock.runFor(7 * 60_000);
    await page.waitForTimeout(500);
    expect(documents()).toBe(1);
  });
});

test('a chunk the upgrade removed brings the new build', async ({ page }) => {
  await page.goto('/dashboard');
  await expect(page.getByRole('navigation').first()).toBeVisible();
  await page.route('**/assets/*.js', (r) => r.fulfill({ status: 404, body: 'gone' }));
  const documents = await serveNewBuild(page);
  await page.evaluate(() => {
    history.pushState({}, '', '/settings/about');
    window.dispatchEvent(new PopStateEvent('popstate'));
  });
  await expect.poll(documents).toBe(1);
});

test.describe('phone', () => {
  test.use({ viewport: { width: 390, height: 844 } });
  test('the bar offers the mark, and the drawer’s move reloads', async ({ page }) => {
    const documents = await serveNewBuild(page);
    await page.addInitScript(() => {
      localStorage.setItem(
        'yagra_prefs',
        JSON.stringify({ state: { theme: 'dark', language: 'en', uiMode: 'auto' }, version: 0 }),
      );
    });
    await page.goto('/alerts');
    await expect(button(page)).toBeVisible();
    const box = await button(page).boundingBox();
    expect(box!.width).toBeGreaterThanOrEqual(44);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
    await page.getByRole('button', { name: 'Menu', exact: true }).click();
    await page.getByRole('dialog', { name: 'Menu' }).getByRole('link', { name: 'History' }).click();
    await expect.poll(documents).toBe(2);
    await expect(page).toHaveURL(/\/alerts\/history$/);
  });
});
