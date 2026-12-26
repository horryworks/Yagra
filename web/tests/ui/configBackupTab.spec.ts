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

// ADR-222 Inc.13: the save that shows automatic save works, asked for again from the node itself.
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
    // Nothing starts from the card any more: the settings are open and Start is their own button
    // (ADR-240 Inc.2 decisions 8 and 9).
    await expect(page.getByRole('switch')).toHaveCount(0);
    const picker = page.locator('.cfgb-settings .cred-picker');
    await expect(picker).toBeVisible();
    await expect(picker.getByRole('checkbox', { checked: true })).toHaveCount(0);
    const start = page.getByRole('button', { name: 'Start backup' });
    await expect(start).toBeDisabled();

    await picker.getByRole('checkbox', { name: /ymock-second-login/ }).check();
    await expect(page.locator('.cfgb-picked')).toHaveText('1 selected');
    // Under the settings and at their left edge, not out at the right (ADR-240 decision 14).
    const box = await start.boundingBox();
    const list = await picker.boundingBox();
    expect(box && list).toBeTruthy();
    expect(box?.y ?? 0).toBeGreaterThan((list?.y ?? 0) + (list?.height ?? 0));
    expect(Math.abs((box?.x ?? 0) - (list?.x ?? 0))).toBeLessThan(4);
    const put = page.waitForRequest(isPut('/config-backup'));
    const fetched = page.waitForRequest(isPost('/config-backup/fetch'));
    await start.click();
    expect((await put).postDataJSON()).toEqual({
      enabled: true,
      login_order: [SECOND],
      input: 'ssh_then_telnet',
      model_override: null,
      scan_mode: 'normal',
    });
    await fetched;
    expect(errors.uncaught).toEqual([]);
  });

  test('the logins can be put in order before any is ticked, and start in that order', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const picker = page.locator('.cfgb-settings .cred-picker');
    const names = picker.locator('.cred-picker-row-name');
    await expect(names).toHaveText(['ymock-ops-login', 'ymock-second-login']);
    // Nothing is ticked, and every row can still be moved (ADR-205 Inc.7).
    await dragByKeys(page, picker, 'ymock-second-login', -1);
    await expect(names).toHaveText(['ymock-second-login', 'ymock-ops-login']);
    await picker.getByRole('checkbox', { name: /ymock-ops-login/ }).check();
    await picker.getByRole('checkbox', { name: /ymock-second-login/ }).check();
    // Ticking moved nothing: the order tried is the rows top to bottom.
    await expect(names).toHaveText(['ymock-second-login', 'ymock-ops-login']);
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.getByRole('button', { name: 'Start backup' }).click();
    expect((await put).postDataJSON()).toMatchObject({ login_order: [SECOND, LOGIN] });
  });

  test("the picker's select-all row ticks every login and sends them as null, and SSH only goes with it", async ({
    page,
  }) => {
    // ADR-256 decision 9: the "Select all" button is gone; every login at once is the picker's own
    // box. Ticked in the try order it is sent as null (ADR-240 decision 15).
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.getByRole('button', { name: 'Select all' })).toHaveCount(0);
    const all = page.locator('.cfgb-settings .cred-picker-head').getByRole('checkbox');
    const head = page.locator('.cfgb-settings .cred-picker-head');
    // The box sits over the rows' boxes, not at the edge of the list.
    const headX = (await all.boundingBox())!.x;
    const rowX = (await page.locator('.cfgb-settings .cred-picker-row').first().getByRole('checkbox').boundingBox())!.x;
    expect(Math.abs(headX - rowX)).toBeLessThanOrEqual(1);
    await all.click();
    await expect(head).toContainText('2 / 2');
    // From "all" the same box clears every login, and ticks them all again.
    await all.click();
    await expect(head).toContainText('0 / 2');
    await all.click();
    await expect(page.locator('.cfgb-picked')).toHaveText('2 selected');
    await page.locator('.cfgb-settings').getByRole('checkbox', { name: 'SSH only' }).check();
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.getByRole('button', { name: 'Start backup' }).click();
    expect((await put).postDataJSON()).toMatchObject({ enabled: true, login_order: null, input: 'ssh' });
  });
});

test.describe('a node still looking for its login', () => {
  test.use({ mockConfig: { overrides: overrides(refused) } });

  test('the card says it is looking and when, and the history names the refused login', async ({
    page,
  }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const card = page.locator('.cfgb-card-busy');
    await expect(card.locator('.cfgb-state')).toHaveText('Waiting to try ymock-second-login (2 of 2)');
    await expect(card.locator('.cfgb-facts')).toContainText('ymock-second-login failed 5 times in the last hour');
    await expect(card.locator('.cfgb-facts')).toContainText('at the earliest');
    await expect(page.locator('.cfgb-h')).toContainText('ymock-ops-login was refused');
    await expect(page.locator('.cfgb-h .cfgb-h-proto').first()).toHaveText('SSH');
    // While a login is still being looked for, the settings stay open and each login says where
    // it stands (ADR-240 Inc.2 decision 10).
    const rows = page.locator('.cfgb-settings .cred-picker-row');
    await expect(rows.filter({ hasText: 'ymock-ops-login' }).locator('.cred-picker-row-status')).toHaveText(
      'Refused',
    );
    await expect(rows.filter({ hasText: 'ymock-second-login' }).locator('.cred-picker-row-status')).toHaveText(
      'Waiting',
    );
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

  test('Stop backup switches it off with the settings as stored', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    // An edit not saved is not saved by stopping.
    await page.locator('.cfgb-settings').getByRole('checkbox', { name: 'SSH only' }).check();
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.getByRole('button', { name: 'Stop backup' }).click();
    expect((await put).postDataJSON()).toEqual({
      enabled: false,
      login_order: null,
      input: 'ssh_then_telnet',
      model_override: null,
      scan_mode: 'normal',
    });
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

test.describe('a node whose login works', () => {
  test.use({ mockConfig: { overrides: overrides(working) } });

  test('the settings fold into one line naming the login, and open to the order', async ({
    page,
  }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.locator('.cfgb-card-ok .cfgb-state')).toHaveText('Backed up');
    // The protocol the login works over is one of the card's facts (ADR-242).
    await expect(page.locator('.cfgb-card-ok .cfgb-facts')).toContainText('Telnet');
    const summary = page.locator('.cfgb-settings summary');
    await expect(summary).toContainText('ymock-ops-login');
    await expect(page.locator('.cred-picker')).toBeHidden();

    await summary.click();
    await expect(page.locator('.cred-picker')).toContainText('ymock-second-login');
    await expect(page.locator('.cred-picker')).not.toContainText('ymock-community');
    await expect(page.getByRole('link', { name: 'Add a CLI login' })).toHaveAttribute(
      'href',
      '/nodes/credentials?tab=cli',
    );

    // Nothing was edited, so nothing is saved; the search restarts and the first login is tried now.
    const sent = writesOf(page);
    await page.getByRole('button', { name: 'Search logins again' }).click();
    await expect.poll(() => sent).toEqual(['POST rescan', 'POST fetch']);
  });

  test('a search started while another device is being fetched is not an error', async ({ page }) => {
    await page.route('**/config-backup/fetch', (r) =>
      r.fulfill({ status: 409, json: { error: { code: 'config_backup_busy', message: 'another fetch is out' } } }),
    );
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.locator('.cfgb-settings summary').click();
    const refused = page.waitForResponse((r) => r.url().endsWith('/config-backup/fetch'));
    await page.getByRole('button', { name: 'Search logins again' }).click();
    await refused;
    await expect(page.getByRole('button', { name: 'Search logins again' })).toBeEnabled();
    await expect(page.getByRole('alert')).toHaveCount(0);
    // A fetch asked for on its own still says why it could not start.
    await page.getByRole('button', { name: 'Fetch now' }).click();
    await expect(page.getByText('another fetch is out')).toBeVisible();
  });

  test('Search logins again saves the logins as picked, then tries them now', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.locator('.cfgb-settings summary').click();
    await page.locator('.cred-picker').getByRole('checkbox', { name: /ymock-ops-login/ }).uncheck();
    const sent = writesOf(page);
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.getByRole('button', { name: 'Search logins again' }).click();
    expect((await put).postDataJSON()).toMatchObject({ enabled: true, login_order: [SECOND] });
    await expect.poll(() => sent).toEqual(['PUT config-backup', 'POST rescan', 'POST fetch']);
  });

  test('Save sends the order and "SSH only" as edited', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.locator('.cfgb-settings summary').click();
    await page.locator('.cred-picker').getByRole('checkbox', { name: /ymock-second-login/ }).uncheck();
    await page.locator('.cfgb-settings').getByRole('checkbox', { name: 'SSH only' }).check();
    await page.locator('#cfgb-speed').selectOption('rapid');
    const put = page.waitForRequest(isPut('/config-backup'));
    await page.locator('.cfgb-settings').getByRole('button', { name: 'Save', exact: true }).click();
    expect((await put).postDataJSON()).toEqual({
      enabled: true,
      login_order: [LOGIN],
      input: 'ssh',
      model_override: null,
      scan_mode: 'rapid',
    });
  });
});

test.describe('a node with a fetch out', () => {
  test.use({ mockConfig: { overrides: overrides(fetching) } });

  test('does not offer to search again until the fetch has answered', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await page.locator('.cfgb-settings summary').click();
    await expect(page.getByRole('button', { name: 'Search logins again' })).toBeDisabled();
  });

  test('offers Cancel fetch instead of Fetch now, and cancelling posts it', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.getByRole('button', { name: 'Fetch now' })).toHaveCount(0);
    const cancel = page.waitForRequest(isPost('/config-backup/cancel'));
    await page.getByRole('button', { name: 'Cancel fetch' }).click();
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
    const go = card.getByRole('button', { name: 'Save and fetch' });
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

  test('the card offers a new login and another try', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    const card = page.locator('.cfgb-card-fix');
    await expect(card.locator('.cfgb-state')).toHaveText('No login worked.');
    await expect(card.getByRole('link', { name: 'Add a CLI login' })).toHaveAttribute(
      'href',
      '/nodes/credentials?tab=cli',
    );
    // It saves the logins as picked, so with none picked it cannot be pressed.
    const again = card.getByRole('button', { name: 'Try again' });
    const all = page.locator('.cred-picker').getByRole('checkbox', { name: 'Select all' });
    if (!(await all.isVisible())) await page.locator('.cfgb-settings summary').click();
    await all.uncheck();
    await expect(again).toBeDisabled();
    await all.check();
    const rescan = page.waitForRequest(isPost('/config-backup/rescan'));
    await card.getByRole('button', { name: 'Try again' }).click();
    await rescan;
    await page.screenshot({ path: 'test-results/config-card-fix.png', fullPage: true });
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

  // ADR-222 Inc.16: a Cisco IOS is never marked unsaved here, so the button cannot wait for that.
  test('is saved again though nothing reads as unsaved, after the confirmation', async ({ page }) => {
    await page.goto(`/nodes/${NODE_ID}?tab=config`);
    await expect(page.locator('.cfgb-unsaved')).toHaveCount(0);
    const posted = page.waitForRequest(isPost('/config-backup/save'));
    await page.locator('.cfgb-card').getByRole('button', { name: 'Save to startup' }).click();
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
    const settingsBox = await page.locator('.cfgb-settings').boundingBox();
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
    const save = page.getByRole('button', { name: 'Save to startup' });
    await expect(save).toHaveCount(1);
    await page.locator('.cfgb-card').getByRole('button', { name: 'Save to startup' }).click();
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
    const settings = page.locator('.cfgb-settings');
    await settings.locator('summary').click();
    const sshOnly = settings.getByRole('checkbox', { name: 'SSH only' });
    await sshOnly.check();
    const again = page.waitForResponse((r) => new URL(r.url()).pathname.endsWith('/config-backup'));
    await page.clock.runFor(11_000);
    await again;
    await page.clock.runFor(100);
    await expect(sshOnly).toBeChecked();
  });
});
