// SPDX-License-Identifier: AGPL-3.0-only
// NodeDetail ▸ Config (ADR-210 stages 2 and 3, ADR-240).
//
// WHY A BROWSER. What the switch sends and that it then asks for a fetch, which fix the status card
// offers and what it sends, which logins the folded settings offer, which version "Compare" pairs
// with which, and the dot on the tab, are wired in `ConfigBackupTab.tsx` and `NodeDetail.tsx`, which
// Vitest never runs; the route walk opens the Overview tab and presses nothing. Which card a view
// becomes is `configBackupForm.test.ts`'s.

import type { components } from '../../src/api/schema';
import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES, deviceNode } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';
import { dragByKeys } from '../support/sortable';

type Schemas = components['schemas'];

const NODE_ID = '00000000-0000-4000-8000-0000000000cb';
const LOGIN = '00000000-0000-4000-8000-0000000000c1';
const SECOND = '00000000-0000-4000-8000-0000000000c3';
const NEW = 'b'.repeat(40);
const OLD = 'a'.repeat(40);

const off = {
  available: true,
  enabled: false,
  login_order: null,
  candidates: [LOGIN, SECOND],
  credential_id: null,
  login_confirmed: false,
  pending: false,
  try_after: null,
  exhausted: false,
  attempts: [],
  login_results: [],
  stale: false,
  input: 'ssh_then_telnet',
  login_protocols: [],
  protocol: 'ssh',
  scan_mode: 'normal',
  model_override: null,
  profile_model: 'ios',
  readiness: 'off',
  status: null,
  models: ['ios', 'nxos'],
  save_supported: true,
  auto_save: false,
  auto_save_testing: false,
  saves: [],
} satisfies Schemas['ConfigBackupView'];

const refused = {
  ...off,
  enabled: true,
  readiness: 'ready',
  credential_id: LOGIN,
  try_after: '2026-10-22T10:10:00Z',
  wait_reason: 'login_limit',
  login_failures: 5,
  due_credential_id: SECOND,
  login_results: [
    { at: '2026-10-22T10:00:00Z', credential_id: LOGIN, outcome: 'auth_failed', new_version: null, input: 'ssh' },
  ],
  attempts: [
    { at: '2026-10-22T10:00:00Z', credential_id: LOGIN, outcome: 'auth_failed', new_version: null, input: 'ssh' },
  ],
} satisfies Schemas['ConfigBackupView'];

// A login that works, and then the same node with a fetch out (ADR-210 stage 5 decisions 54-55).
// The success is "now" so the card does not read it as two days old.
const working = {
  ...refused,
  login_confirmed: true,
  try_after: null,
  wait_reason: null,
  login_failures: null,
  due_credential_id: null,
  login_results: [
    { at: '2026-10-22T10:00:00Z', credential_id: LOGIN, outcome: 'success', new_version: true, input: 'telnet' },
  ],
  // Found over telnet: SSH did not connect (ADR-242).
  protocol: 'telnet',
  attempts: [
    { at: new Date().toISOString(), credential_id: LOGIN, outcome: 'success', new_version: true, input: 'telnet' },
  ],
} satisfies Schemas['ConfigBackupView'];
const fetching = { ...working, pending: true } satisfies Schemas['ConfigBackupView'];
const saved = {
  ...working,
  saves: [
    {
      id: '00000000-0000-4000-8000-0000000000d1',
      origin: 'person',
      state: 'saved',
      requested_at: '2026-10-31T10:00:00Z',
      finished_at: '2026-10-31T10:01:00Z',
      kept_startup: true,
    },
  ],
} satisfies Schemas['ConfigBackupView'];

const credentials = (() => {
  const [first] = defaultBodyFor('/api/v1/credentials') as unknown as Schemas['CredentialSummary'][];
  return [
    { ...first, id: LOGIN, name: 'ymock-ops-login', kind: 'cli_login' },
    { ...first, id: '00000000-0000-4000-8000-0000000000c2', name: 'ymock-community', kind: 'snmp_v2c' },
    { ...first, id: SECOND, name: 'ymock-second-login', kind: 'cli_login' },
  ] as unknown as Json;
})();

const overrides = (view: Schemas['ConfigBackupView']) => ({
  '/api/v1/nodes/{node_id}/config-backup/attempts': { attempts: view.attempts, next: null } as unknown as Json,
  ...BOOTSTRAP_OVERRIDES,
  '/api/v1/nodes/{node_id}': () => deviceNode(NODE_ID),
  '/api/v1/nodes/{node_id}/config-backup': view as unknown as Json,
  '/api/v1/nodes/{node_id}/config-backup/versions': [
    { oid: NEW, stored_at: '2026-10-22T09:00:00Z' },
    { oid: OLD, stored_at: '2026-10-21T09:00:00Z' },
  ] as unknown as Json,
  '/api/v1/nodes/{node_id}/config-backup/versions/{oid}': {
    oid: NEW,
    text: 'hostname ymock-sw\nntp server 192.0.2.1\n',
  } as unknown as Json,
  '/api/v1/nodes/{node_id}/config-backup/diff': {
    from: OLD,
    to: NEW,
    lines: [
      { kind: 'same', text: 'hostname ymock-sw' },
      { kind: 'removed', text: 'ntp server 192.0.2.9' },
      { kind: 'added', text: 'ntp server 192.0.2.1' },
    ],
  } as unknown as Json,
  '/api/v1/credentials': credentials,
});

const isPut = (path: string) => (r: { method(): string; url(): string }) =>
  r.method() === 'PUT' && new URL(r.url()).pathname.endsWith(path);
const isPost = (path: string) => (r: { method(): string; url(): string }) =>
  r.method() === 'POST' && new URL(r.url()).pathname.endsWith(path);

/** The attention dot on the Config tab alone; the mock node's other tabs may wear their own. */
const configTabDot = (page: Page) => page.getByRole('tab', { name: /^Config/ }).locator('.ui-tab-warn');

/** Press one of the actions kept behind the card's "more" button. */
async function fromMenu(page: Page, name: string): Promise<void> {
  await page.locator('.cfgb-card').getByRole('button', { name: 'More actions' }).click();
  await page.getByRole('menuitem', { name, exact: true }).click();
}

/** One login's box for one protocol, wherever the picker is drawn. */
const box = (page: Page, login: string, protocol: 'SSH' | 'Telnet') =>
  page.locator('.login-picker').getByRole('checkbox', { name: `${login} ${protocol}`, exact: true });

/** A whole column's box. */
const column = (page: Page, protocol: 'SSH' | 'Telnet') =>
  page.locator('.login-picker-head').getByRole('checkbox', { name: protocol, exact: true });

/** Open the settings of a node already backed up. */
async function openEditor(page: Page): Promise<void> {
  await page.locator('.cfgb-conn').getByRole('button', { name: 'Edit', exact: true }).click();
}

/** The config-backup writes the page sends from here on, in order. */
function writesOf(page: Page): string[] {
  const sent: string[] = [];
  page.on('request', (r) => {
    const path = new URL(r.url()).pathname;
    if (r.method() !== 'GET' && path.includes('/config-backup')) {
      sent.push(`${r.method()} ${path.split('/').at(-1)}`);
    }
  });
  return sent;
}

// ADR-222 Inc.13: the save that shows automatic save works, asked for again from the node itself.
test.describe('a node with automatic save on', () => {
  test.use({ mockConfig: { overrides: overrides({ ...working, auto_save: true }) } });

  test('is tested after a confirm that says what is sent', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.getByRole('button', { name: 'Test', exact: true }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText('Unsaved changes go into startup too.');
    const sent = page.waitForRequest(isPost('/config-backups/auto-save/test'));
    await dialog.getByRole('button', { name: 'Test', exact: true }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [NODE_ID] });
  });
});

test.describe('a node whose test is waiting', () => {
  test.use({
    mockConfig: { overrides: overrides({ ...working, auto_save: true, auto_save_testing: true }) },
  });

  test('says so, and is not asked twice', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.getByText('Waiting for test')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Test', exact: true })).toHaveCount(0);
  });
});

test.describe('a node not backed up yet', () => {
  test.use({ mockConfig: { overrides: overrides(off) } });

  test('opens its settings with no login ticked, and starts with the one picked', async ({ page, errors }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.locator('.cfgb-card-off .cfgb-state')).toHaveText('Not backed up');
    // Three numbered steps, Start the last of them (ADR-240 decisions 9 and 24).
    await expect(page.locator('.cfgb-steps .ui-step-n')).toHaveText(['1', '2', '3']);
    await expect(page.locator('.cfgb-steps')).toContainText('Pick a login');
    await expect(page.locator('.cfgb-card').getByRole('button')).toHaveCount(0);
    await expect(page.getByRole('switch')).toHaveCount(0);
    const picker = page.locator('.cfgb-steps .login-picker');
    await expect(picker).toBeVisible();
    await expect(picker.getByRole('checkbox', { checked: true })).toHaveCount(0);
    const start = page.getByRole('button', { name: 'Start backup' });
    await expect(start).toBeDisabled();

    await box(page, 'ymock-second-login', 'SSH').check();
    await box(page, 'ymock-second-login', 'Telnet').check();
    await expect(page.locator('.cfgb-picked')).toHaveText('Up to 2 tries');
    await page.screenshot({ path: 'test-results/config-start.png', fullPage: true });
    // Under the settings and at their left edge, not out at the right (ADR-240 decision 14).
    const at = await start.boundingBox();
    const list = await picker.boundingBox();
    expect(at && list).toBeTruthy();
    expect(at?.y ?? 0).toBeGreaterThan((list?.y ?? 0) + (list?.height ?? 0));
    expect(Math.abs((at?.x ?? 0) - (list?.x ?? 0))).toBeLessThan(4);
    const put = page.waitForRequest(isPut('/config-backup'));
    const fetched = page.waitForRequest(isPost('/config-backup/fetch'));
    await start.click();
    expect((await put).postDataJSON()).toEqual({
      enabled: true,
      login_order: [SECOND],
      input: 'ssh_then_telnet',
      login_protocols: [],
      model_override: null,
      scan_mode: 'normal',
    });
    await fetched;
    expect(errors.uncaught).toEqual([]);
  });

  test('the logins can be put in order before any is ticked, and start in that order', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const picker = page.locator('.cfgb-steps .login-picker');
    const names = picker.locator('li .login-picker-name');
    await expect(names).toHaveText(['ymock-ops-login', 'ymock-second-login']);
    // Nothing is ticked, and every row can still be moved (ADR-205 Inc.7).
    await dragByKeys(page, picker, 'ymock-second-login', -1);
    await expect(names).toHaveText(['ymock-second-login', 'ymock-ops-login']);
    await box(page, 'ymock-ops-login', 'SSH').check();
    await box(page, 'ymock-second-login', 'SSH').check();
    await box(page, 'ymock-second-login', 'Telnet').check();
    // Ticking moved nothing: the order tried is the rows top to bottom.
    await expect(names).toHaveText(['ymock-second-login', 'ymock-ops-login']);
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.getByRole('button', { name: 'Start backup' }).click();
    expect((await put).postDataJSON()).toMatchObject({
      login_order: [SECOND, LOGIN],
      input: 'ssh_then_telnet',
      login_protocols: [{ credential_id: LOGIN, protocol: 'ssh' }],
    });
  });

  test("a column's box ticks every login over that protocol, and every login is sent as null", async ({ page }) => {
    // ADR-256 decision 9: the "Select all" button is gone; every login at once is the box over a
    // column. Ticked in the try order it is sent as null (ADR-240 decision 15).
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.getByRole('button', { name: 'Select all' })).toHaveCount(0);
    for (const p of ['SSH', 'Telnet'] as const) {
      const headX = (await column(page, p).boundingBox())!.x;
      const rowX = (await box(page, 'ymock-ops-login', p).boundingBox())!.x;
      expect(Math.abs(headX - rowX)).toBeLessThanOrEqual(1);
    }
    const ticked = page.locator('.login-picker li').getByRole('checkbox', { checked: true });
    await expect(page.getByRole('button', { name: 'Start backup' })).toBeDisabled();
    await column(page, 'SSH').click();
    await expect(ticked).toHaveCount(2);
    // From "all" the same box clears the column, and ticks it all again.
    await column(page, 'SSH').click();
    await expect(ticked).toHaveCount(0);
    await column(page, 'SSH').click();
    await expect(page.locator('.cfgb-picked')).toHaveText('Up to 2 tries');
    await column(page, 'Telnet').click();
    await expect(page.locator('.cfgb-picked')).toHaveText('Up to 4 tries');
    await column(page, 'Telnet').click();
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.getByRole('button', { name: 'Start backup' }).click();
    expect((await put).postDataJSON()).toMatchObject({
      enabled: true,
      login_order: null,
      input: 'ssh',
      login_protocols: [],
    });
  });
});

test.describe('a node still looking for its login', () => {
  test.use({ mockConfig: { overrides: overrides(refused) } });

  test('the card says it is looking and when, and the history names the refused login', async ({
    page,
  }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const card = page.locator('.cfgb-card-busy');
    await expect(card.locator('.cfgb-state')).toHaveText('Waiting to try ymock-second-login over SSH (2 of 2)');
    await expect(card.locator('.cfgb-facts')).toContainText('ymock-second-login failed 5 times in the last hour');
    await expect(card.locator('.cfgb-facts')).toContainText('at the earliest');
    const tried = page.locator('.cfgb-h li').filter({ hasText: 'ymock-ops-login' });
    await expect(tried).toContainText('SSH');
    await expect(tried).toContainText('Refused');
    // While a login is still being looked for, each one says where it stands (decision 25).
    const rows = page.locator('.cfgb-conn').getByRole('table').getByRole('row');
    await expect(rows.nth(0).getByRole('columnheader')).toHaveText(['Login', 'SSH', 'Telnet']);
    await expect(rows.nth(1).getByRole('cell')).toHaveText(['1. ymock-ops-login', 'Refused', 'Not tried']);
    await expect(rows.nth(2).getByRole('cell')).toHaveText(['2. ymock-second-login', 'Waiting', 'Not tried']);
    // One action stands out, and searching again waits in the menu (decision 22).
    await expect(card.locator('.btn-primary')).toHaveText(['Try now']);
    await expect(page.getByRole('button', { name: 'Search logins again' })).toHaveCount(0);
    await page.screenshot({ path: 'test-results/config-searching.png', fullPage: true });
    // Looking is not a problem: no dot on the tab.
    await expect(configTabDot(page)).toHaveCount(0);
  });

  test('Try now asks first, then sends the device on and asks for the fetch', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.locator('.cfgb-card').getByRole('button', { name: 'Try now', exact: true }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText('Try ymock-second-login on 1 device now?');
    await expect(dialog).toContainText('the authentication server may lock it');
    const sent = page.waitForRequest((r) => r.method() === 'POST' && r.url().endsWith('/config-backups/try-now'));
    const fetched = page.waitForRequest((r) => r.method() === 'POST' && r.url().endsWith('/config-backup/fetch'));
    await dialog.getByRole('button', { name: 'Try on 1 device' }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [NODE_ID] });
    await fetched;
    await expect(dialog).toHaveCount(0);
  });

  test('Turn off backup switches it off with the settings as stored', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    // An edit not saved is not saved by stopping.
    await openEditor(page);
    await column(page, 'Telnet').click();
    const put = page.waitForRequest(isPut('/config-backup'));
    await fromMenu(page, 'Turn off backup');
    expect((await put).postDataJSON()).toEqual({
      enabled: false,
      login_order: null,
      input: 'ssh_then_telnet',
      login_protocols: [],
      model_override: null,
      scan_mode: 'normal',
    });
  });

  test('the editor shows each result beside its box, and the table says a box that is off', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await openEditor(page);
    const row = (name: string) => page.locator('.login-picker li').filter({ hasText: name });
    await expect(row('ymock-ops-login').locator('.login-picker-cell').nth(0)).toHaveText('Refused');
    await expect(row('ymock-ops-login').locator('.login-picker-cell').nth(1)).toHaveText('Not tried');
    await expect(row('ymock-second-login').locator('.login-picker-cell').nth(0)).toHaveText('Waiting');
    await expect(page.locator('.cfgb-edit .cfgb-picked')).toHaveCount(0);
    // A login with both boxes off is not tried: it loses its place in the order.
    await box(page, 'ymock-ops-login', 'SSH').uncheck();
    await box(page, 'ymock-ops-login', 'Telnet').uncheck();
    await expect(row('ymock-ops-login')).toHaveClass(/unused/);
    await expect(page.locator('.login-picker-n')).toHaveText(['', '1']);
    await expect(page.locator('.cfgb-edit .cfgb-picked')).toHaveText('Up to 2 tries');
    await page.screenshot({ path: 'test-results/config-edit-protocols.png', fullPage: true });
  });

  test('a version opens as text under its row, and Compare pairs it with the one before', async ({
    page,
  }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const compares = page.getByRole('button', { name: 'Compare' });
    // The oldest version has nothing before it.
    await expect(compares).toHaveCount(1);

    await page.getByRole('button', { name: 'View' }).first().click();
    await expect(page.locator('.cfgb-h-viewer .cfgb-text')).toContainText('ntp server 192.0.2.1');

    const diff = page.waitForRequest((r) => new URL(r.url()).pathname.endsWith('/config-backup/diff'));
    await compares.click();
    const url = new URL((await diff).url());
    expect([url.searchParams.get('from'), url.searchParams.get('to')]).toEqual([OLD, NEW]);
    await expect(page.locator('.cfgb-h-viewer .cfgb-line-removed')).toContainText('192.0.2.9');
  });
});

// ADR-242 decision 10: SSH refused every login, telnet's turn has come and waits for another device.
const FAILED = [50, 40, 30, 20].map((m, i) => ({
  at: `2026-10-22T09:${m}:00Z`,
  credential_id: i % 2 ? LOGIN : SECOND,
  outcome: 'auth_failed',
  new_version: null,
  input: 'ssh',
})) satisfies Schemas['AttemptView'][];
const telnetNext = {
  ...refused,
  stale: true,
  try_after: null,
  login_failures: null,
  wait_reason: 'other_backup',
  protocol: 'telnet',
  due_credential_id: LOGIN,
  login_results: FAILED.slice(0, 2),
  attempts: FAILED.slice(0, 2),
} satisfies Schemas['ConfigBackupView'];

test.describe('a node about to be tried over telnet', () => {
  test.use({ mockConfig: { overrides: overrides(telnetNext) } });

  test('says what is next and why it waits, and the log pages back through every try', async ({ page, errors }) => {
    const asked: string[] = [];
    await page.route('**/config-backup/attempts*', (r) => {
      const q = new URL(r.request().url()).searchParams;
      asked.push(q.get('before_id') ?? '');
      return r.fulfill({
        json: q.has('before_id')
          ? { attempts: FAILED.slice(2), next: null }
          : { attempts: FAILED.slice(0, 2), next: { before_at: FAILED[1]!.at, before_id: 7 } },
      });
    });
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const card = page.locator('.cfgb-card');
    await expect(card.locator('.cfgb-facts')).toContainText('Next: ymock-ops-login over Telnet');
    await expect(card.locator('.cfgb-facts')).toContainText("Waiting for another device's backup");
    // Searching again would start over from SSH: it is not offered in front.
    await expect(page.getByRole('button', { name: 'Search logins again' })).toHaveCount(0);

    const history = page.locator('.cfgb-h');
    await expect(history).toContainText('2+ login attempts failed');
    await page.getByRole('button', { name: 'Show older' }).click();
    await expect(history).toContainText('4 login attempts failed');
    await expect(page.getByRole('button', { name: 'Show older' })).toHaveCount(0);
    expect(asked).toContain('7');
    await history.locator('li').filter({ hasText: 'login attempts failed' }).getByRole('button').click();
    await expect(history.locator('.cfgl-try')).toHaveCount(4);
    await expect(history.locator('.cfgl-try').first()).toContainText('ymock-second-login');
    await page.screenshot({ path: 'test-results/config-attempts.png', fullPage: true });
    expect(errors.uncaught).toEqual([]);
  });
});

test.describe('a node whose login works', () => {
  test.use({ mockConfig: { overrides: overrides(working) } });

  test('the settings are one line naming the login, and Edit opens the order', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.locator('.cfgb-card-ok .cfgb-state')).toHaveText('Backed up');
    // The protocol the login works over is in the results, not a bare word on the card (ADR-242).
    await expect(page.locator('.cfgb-card-ok .cfgb-facts')).not.toContainText('Telnet');
    await expect(page.locator('.cfgb-conn-sum')).toContainText('ymock-ops-login');
    // How each login did is folded once one works.
    await expect(page.getByRole('table', { name: 'Login results' })).toBeHidden();
    await page.getByText('Login results', { exact: true }).click();
    await expect(page.getByRole('table', { name: 'Login results' })).toContainText('Worked');
    await expect(page.locator('.login-picker')).toHaveCount(0);
    await page.screenshot({ path: 'test-results/config-ok.png', fullPage: true });

    await openEditor(page);
    await expect(page.locator('.login-picker')).toContainText('ymock-second-login');
    await expect(page.locator('.login-picker')).not.toContainText('ymock-community');
    await expect(page.getByRole('link', { name: 'Add a CLI login' })).toHaveAttribute(
      'href',
      '/nodes/credentials?tab=cli',
    );
    // Saving to startup touches no login, so it stays.
    await expect(page.getByRole('button', { name: 'Save to startup now' })).toBeVisible();
    // While it is open the card offers no search: that would try the stored logins (decision 25).
    await expect(page.getByRole('button', { name: 'Backup now' })).toHaveCount(0);
    await page.locator('.cfgb-card').getByRole('button', { name: 'More actions' }).click();
    await expect(page.getByRole('menuitem', { name: 'Turn off backup' })).toBeVisible();
    await expect(page.getByRole('menuitem', { name: 'Search logins again' })).toHaveCount(0);
  });

  test('Search logins again is in the menu, restarts the search and tries the first login now', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const sent = writesOf(page);
    await fromMenu(page, 'Search logins again');
    await expect.poll(() => sent).toEqual(['POST rescan', 'POST fetch']);
  });

  test('a search started while another device is being fetched is not an error', async ({ page }) => {
    await page.route('**/config-backup/fetch', (r) =>
      r.fulfill({ status: 409, json: { error: { code: 'config_backup_busy', message: 'another fetch is out' } } }),
    );
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const refused = page.waitForResponse((r) => r.url().endsWith('/config-backup/fetch'));
    await fromMenu(page, 'Search logins again');
    await refused;
    await expect(page.getByRole('button', { name: 'Backup now' })).toBeEnabled();
    await expect(page.getByRole('alert')).toHaveCount(0);
    // A fetch asked for on its own still says why it could not start.
    await page.getByRole('button', { name: 'Backup now' }).click();
    await expect(page.getByText('another fetch is out')).toBeVisible();
  });

  test('changing the logins saves them, then tries them now, and closes the editor', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await openEditor(page);
    await box(page, 'ymock-ops-login', 'SSH').uncheck();
    await box(page, 'ymock-ops-login', 'Telnet').uncheck();
    await page.screenshot({ path: 'test-results/config-edit.png', fullPage: true });
    const sent = writesOf(page);
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.getByRole('button', { name: 'Save and try logins' }).click();
    expect((await put).postDataJSON()).toMatchObject({ enabled: true, login_order: [SECOND] });
    await expect.poll(() => sent).toEqual(['PUT config-backup', 'POST rescan', 'POST fetch']);
    await expect(page.locator('.cfgb-edit')).toHaveCount(0);
  });

  test('changing only the speed and a protocol that is not in use saves them and tries nothing', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await openEditor(page);
    const save = page.locator('.cfgb-edit').getByRole('button', { name: 'Save', exact: true });
    await expect(save).toBeDisabled();
    // The login works over telnet, so keeping it off SSH loses nothing.
    await box(page, 'ymock-ops-login', 'SSH').uncheck();
    await page.locator('#cfgb-speed').selectOption('rapid');
    const sent = writesOf(page);
    const put = page.waitForRequest(isPut('/config-backup'));
    await save.click();
    expect((await put).postDataJSON()).toEqual({
      enabled: true,
      login_order: null,
      input: 'ssh_then_telnet',
      login_protocols: [{ credential_id: LOGIN, protocol: 'telnet' }],
      model_override: null,
      scan_mode: 'rapid',
    });
    await expect(page.locator('.cfgb-edit')).toHaveCount(0);
    expect(sent).toEqual(['PUT config-backup']);
  });

  test('a save that fails keeps the editor and what was picked', async ({ page }) => {
    await page.route('**/config-backup', (r) =>
      r.request().method() === 'PUT'
        ? r.fulfill({ status: 500, json: { error: { code: 'internal', message: 'could not store it' } } })
        : r.fallback(),
    );
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await openEditor(page);
    const ssh = box(page, 'ymock-ops-login', 'SSH');
    await ssh.uncheck();
    await page.locator('.cfgb-edit').getByRole('button', { name: 'Save', exact: true }).click();
    await expect(page.getByRole('alert')).toBeVisible();
    await expect(ssh).not.toBeChecked();
  });

  test('Cancel drops the edit', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await openEditor(page);
    await box(page, 'ymock-ops-login', 'SSH').uncheck();
    await page.locator('.cfgb-edit').getByRole('button', { name: 'Cancel' }).click();
    await openEditor(page);
    await expect(box(page, 'ymock-ops-login', 'SSH')).toBeChecked();
  });
});

test.describe('a node with a fetch out', () => {
  test.use({ mockConfig: { overrides: overrides(fetching) } });

  test('does not offer to search again until the fetch has answered', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.locator('.cfgb-card').getByRole('button', { name: 'More actions' }).click();
    await expect(page.getByRole('menuitem', { name: 'Turn off backup' })).toBeVisible();
    await expect(page.getByRole('menuitem', { name: 'Search logins again' })).toHaveCount(0);
    await page.keyboard.press('Escape');
    // Nor to try newly picked ones.
    await openEditor(page);
    await column(page, 'Telnet').click();
    await expect(page.getByRole('button', { name: 'Save and try logins' })).toBeDisabled();
    await expect(page.getByRole('button', { name: 'Cancel backup' })).toBeVisible();
  });

  test('offers Cancel backup instead of Backup now, and cancelling posts it', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.getByRole('button', { name: 'Backup now' })).toHaveCount(0);
    const cancel = page.waitForRequest(isPost('/config-backup/cancel'));
    await page.getByRole('button', { name: 'Cancel backup' }).click();
    await cancel;
  });
});

// The problems the card offers a fix for (ADR-240 decision 2).
const noModel = {
  ...off,
  enabled: true,
  readiness: 'no_model',
  profile_model: null,
} satisfies Schemas['ConfigBackupView'];
const everyLoginRefused = {
  ...refused,
  exhausted: true,
  try_after: null,
} satisfies Schemas['ConfigBackupView'];

test.describe('a node whose profile names no model', () => {
  test.use({ mockConfig: { overrides: overrides(noModel) } });

  test('the card asks for the model and saves it with the first fetch', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const card = page.locator('.cfgb-card-fix');
    await expect(card.locator('.cfgb-state')).toContainText('No model');
    await expect(configTabDot(page)).toHaveCount(1);
    const go = card.getByRole('button', { name: 'Save and back up' });
    await expect(go).toBeDisabled();
    await card.locator('#cfgb-fix-model').selectOption('nxos');
    const put = page.waitForRequest(isPut('/config-backup'));
    const fetched = page.waitForRequest(isPost('/config-backup/fetch'));
    await go.click();
    expect((await put).postDataJSON()).toMatchObject({ enabled: true, model_override: 'nxos' });
    await fetched;
  });
});

test.describe('a node no login gets into', () => {
  test.use({ mockConfig: { overrides: overrides(everyLoginRefused) } });

  test('the card offers other logins first, and another search beside them', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const card = page.locator('.cfgb-card-fix');
    await expect(card.locator('.cfgb-state')).toHaveText('No login worked.');
    await expect(card.locator('.btn-primary')).toHaveText(['Change logins']);
    // One search button on the whole tab, where there were two of different names (decision 23).
    await expect(page.getByRole('button', { name: /Search logins again|Try again/ })).toHaveCount(1);
    await page.screenshot({ path: 'test-results/config-card-fix.png', fullPage: true });
    const rescan = page.waitForRequest(isPost('/config-backup/rescan'));
    await card.getByRole('button', { name: 'Search logins again' }).click();
    await rescan;
  });

  test('Change logins opens the editor, which needs at least one login', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.getByRole('button', { name: 'Change logins' }).click();
    await column(page, 'SSH').uncheck();
    await column(page, 'Telnet').uncheck();
    await expect(page.locator('.cfgb-edit')).toContainText('Pick a login');
    const go = page.getByRole('button', { name: 'Save and try logins' });
    await expect(go).toBeDisabled();
    await box(page, 'ymock-second-login', 'Telnet').check();
    await expect(go).toBeEnabled();
  });
});

test.describe('a node Yagra has saved (ADR-222)', () => {
  test.use({ mockConfig: { overrides: overrides(saved) } });

  test('the save is a row of the history, with the startup it replaced', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const history = page.locator('.cfgb-h');
    await expect(history).toContainText('Save to startup (A person): Saved');
    await expect(history.getByRole('button', { name: 'Replaced startup' })).toHaveCount(1);
    await page.screenshot({ path: 'test-results/config-history.png', fullPage: true });
  });

  // ADR-222 Inc.16: a Cisco IOS is never marked unsaved here, so the action cannot wait for that.
  test('is saved again though nothing reads as unsaved, after the confirmation', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.locator('.cfgb-unsaved')).toHaveCount(0);
    const posted = page.waitForRequest(isPost('/config-backup/save'));
    await page.locator('.cfgb-card').getByRole('button', { name: 'Save to startup now' }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText('Yagra keeps a copy');
    await dialog.getByRole('button', { name: 'Save', exact: true }).click();
    await posted;
    await expect(dialog).toHaveCount(0);
  });
});

// A VRP device the save script read as unsaved, with what `compare configuration` printed
// (ADR-222 Inc.9).
const unsaved = {
  ...working,
  unsaved: { since: '2026-11-01T02:06:47Z', checked_at: '2026-11-04T14:06:06Z', has_output: true },
} satisfies Schemas['ConfigBackupView'];
const COMPARE =
  ' ====== Current configuration line 12 ======\nvlan batch 500 905 1000\n\n' +
  ' ====== Configuration file line 12 ======\nvlan batch 500 1000';

test.describe('a node being saved', () => {
  const running = { ...saved.saves[0], state: 'running', finished_at: null } as const;
  test.use({ mockConfig: { overrides: overrides({ ...working, saves: [running] }) } });

  test('keeps the button in its place, held, until the save ends', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const card = page.locator('.cfgb-card');
    await expect(card.getByRole('button', { name: 'Saving…' })).toBeDisabled();
    await expect(card.getByRole('button', { name: 'Save to startup now' })).toHaveCount(0);
  });
});

test.describe('a node read as unsaved (ADR-222 Inc.9)', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...overrides(unsaved),
        '/api/v1/nodes/{node_id}/config-backup/unsaved': {
          since: '2026-11-01T02:06:47Z',
          checked_at: '2026-11-04T14:06:06Z',
          text: COMPARE,
        } as unknown as Json,
      },
    },
  });

  test('opens the two sides under the line, the changed row marked', async ({ page, errors }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(configTabDot(page)).toHaveCount(1);
    const line = page.locator('.cfgb-unsaved');
    await expect(line).toContainText('Unsaved since');
    await page.getByRole('button', { name: 'View differences' }).click();
    const panel = page.locator('.cfgb-udiff');
    await expect(panel).toContainText('Running · from line 12');
    await expect(panel).toContainText('Saved file · from line 12');
    // One changed row, the running side on the left, the saved side on the right.
    const changed = panel.locator('.cfgb-udiff-differs');
    await expect(changed).toHaveCount(1);
    await expect(changed.locator('[role="cell"]').first()).toHaveText('vlan batch 500 905 1000');
    await expect(changed.locator('[role="cell"]').last()).toHaveText('vlan batch 500 1000');
    // It opens directly under the line, above the settings, not at the bottom of the tab.
    const lineBox = await line.boundingBox();
    const panelBox = await panel.boundingBox();
    const settingsBox = await page.locator('.cfgb-conn').boundingBox();
    expect(lineBox && panelBox && settingsBox).toBeTruthy();
    if (lineBox && panelBox && settingsBox) {
      expect(panelBox.y).toBeGreaterThan(lineBox.y);
      expect(panelBox.y + panelBox.height).toBeLessThanOrEqual(settingsBox.y);
    }
    await page.screenshot({ path: 'test-results/config-unsaved.png' });
    await page.getByRole('button', { name: 'Hide differences' }).click();
    await expect(panel).toHaveCount(0);
    expect(errors.uncaught).toEqual([]);
  });

  test('offers one save, on the card, only after the confirmation', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const posted = page.waitForRequest(isPost('/config-backup/save'));
    const save = page.getByRole('button', { name: 'Save to startup now' });
    await expect(save).toHaveCount(1);
    await expect(save).toHaveClass(/btn-primary/);
    await page.locator('.cfgb-card').getByRole('button', { name: 'Save to startup now' }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText('Yagra keeps a copy');
    await dialog.getByRole('button', { name: 'Save', exact: true }).click();
    await posted;
  });
});

// While a test of automatic save waits, the tab reads itself again every 10 seconds.
test.describe('an edit in progress', () => {
  test.use({
    mockConfig: { overrides: overrides({ ...working, auto_save: true, auto_save_testing: true }) },
  });

  test('is kept when the tab reads itself again', async ({ page }) => {
    await page.clock.install();
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await openEditor(page);
    const ssh = box(page, 'ymock-ops-login', 'SSH');
    await ssh.uncheck();
    const again = page.waitForResponse((r) => new URL(r.url()).pathname.endsWith('/config-backup'));
    await page.clock.runFor(11_000);
    await again;
    await page.clock.runFor(100);
    await expect(ssh).not.toBeChecked();
  });
});
