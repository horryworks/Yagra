// SPDX-License-Identifier: AGPL-3.0-only
// Config backups ▸ switching several nodes on at once (ADR-224 decision 6, ADR-240 Inc.2 decision 12).
//
// WHY A BROWSER. Which logins the dialog offers, that nothing is ticked at first, that it cannot be
// sent until one is, and what the switch then carries are wired in `ConfigBackupSwitchOnModal.tsx`
// and `ConfigBackupsPage.tsx`, which Vitest never runs, and so are the ways in from the inventory
// tree (`NodesPage.tsx`, `NodeTree.tsx`; decision 10). Which nodes are sent is
// `configBackupPlan.test.ts`'s.

import type { components } from '../../src/api/schema';
import type { Locator, Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES, TREE_SIBLING_IDS } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';
import { CHILD_ID, CHILD_NAME, groupSummary, membersByGroup, NODE_ID, twoLevelGroups } from '../support/twoLevelTree';

type Schemas = components['schemas'];

const FRESH = '00000000-0000-4000-8000-0000000000e1';
const STOPPED = '00000000-0000-4000-8000-0000000000e2';
const LOGIN = '00000000-0000-4000-8000-0000000000c1';
const SECOND = '00000000-0000-4000-8000-0000000000c3';

const row = (node_id: string, configured: boolean, over: Partial<Schemas['ConfigBackupRow']> = {}) =>
  ({
    node_id,
    name: `ymock-${node_id.slice(-2)}`,
    configured,
    enabled: false,
    login_confirmed: false,
    pending: false,
    logins_left: false,
    logins_total: 1,
    logins_failed: 0,
    logins_all_refused: false,
    model: 'ios',
    poller: 'ready',
    auto_save: false,
    auto_save_testing: false,
    fetch_waiting: false,
    save_supported: true,
    ...over,
  }) satisfies Schemas['ConfigBackupRow'];

const planned = (node_id: string, over: Partial<Schemas['PlanNode']> = {}) =>
  ({
    node_id,
    name: `ymock-${node_id.slice(-2)}`,
    enabled: false,
    configured: false,
    model: 'ios',
    ...over,
  }) satisfies Schemas['PlanNode'];

const plan = (nodes: Schemas['PlanNode'][], not_devices = 0) =>
  ({ nodes, not_devices, models: ['ios', 'vrp'], save_models: ['ios'] }) satisfies Schemas['ConfigBackupPlan'] as unknown as Json;

const bodyOf = (page: Page, path: string) =>
  page.waitForRequest((r) => r.method() === 'POST' && new URL(r.url()).pathname === path);

const credentials = (() => {
  const [first] = defaultBodyFor('/api/v1/credentials') as unknown as Schemas['CredentialSummary'][];
  return [
    { ...first, id: LOGIN, name: 'ymock-ops-login', kind: 'cli_login' },
    { ...first, id: '00000000-0000-4000-8000-0000000000c2', name: 'ymock-community', kind: 'snmp_v2c' },
    { ...first, id: SECOND, name: 'ymock-second-login', kind: 'cli_login' },
  ] as unknown as Json;
})();

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/config-backups': [row(FRESH, false), row(STOPPED, true)] as unknown as Json,
      '/api/v1/config-backups/plan': plan([planned(FRESH), planned(STOPPED, { configured: true })]),
      '/api/v1/credentials': credentials,
    },
  },
});

test('the dialog offers the CLI logins unticked and sends the ones picked', async ({ page, errors }) => {
  await page.goto('/nodes/config-backups');
  await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
  await page.getByRole('button', { name: 'Backup on 2' }).click();

  const dialog = page.getByRole('dialog');
  const picker = dialog.locator('.login-picker');
  await expect(picker).toContainText('ymock-second-login');
  await expect(picker).not.toContainText('ymock-community');
  await expect(picker.getByRole('checkbox', { checked: true })).toHaveCount(0);
  // The stopped node has settings of its own and keeps its logins.
  await expect(dialog.locator('.form-status')).toHaveText('1 already set up keeps its own logins');
  const submit = dialog.getByRole('button', { name: 'Turn on 2' });
  await expect(submit).toBeDisabled();

  await picker.getByRole('checkbox', { name: 'ymock-second-login SSH' }).check();
  const sent = page.waitForRequest(
    (r) => r.method() === 'POST' && new URL(r.url()).pathname === '/api/v1/config-backups/switch',
  );
  await submit.click();
  expect((await sent).postDataJSON()).toEqual({
    node_ids: [FRESH, STOPPED],
    enabled: true,
    input: 'ssh',
    login_protocols: [],
    login_order: [SECOND],
  });
  expect(errors.uncaught).toEqual([]);
});

// ADR-222 Inc.13: the same dialog can switch automatic save on too.
test('automatic save is off until ticked, and then goes with the switch', async ({ page }) => {
  await page.goto('/nodes/config-backups');
  await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
  await page.getByRole('button', { name: 'Backup on 2' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.locator('.login-picker').getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
  const auto = dialog.getByRole('checkbox', { name: 'Turn on auto save too: 2/2' });
  await expect(auto).not.toBeChecked();
  await auto.check();
  await expect(dialog).toContainText('Sends the save command as soon as each device is backed up (devices: 2)');
  const sent = bodyOf(page, '/api/v1/config-backups/switch');
  await dialog.getByRole('button', { name: 'Turn on 2' }).click();
  expect((await sent).postDataJSON()).toMatchObject({ auto_save: true });
});

// The backups are on by then, so sending the switch again would answer success with automatic save
// still off. What is left is asked for by itself, for the nodes the switch took.
test.describe('automatic save that failed beside the switch', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/config-backups': [row(FRESH, false), row(STOPPED, true)] as unknown as Json,
        '/api/v1/config-backups/plan': plan([
          planned(FRESH),
          planned(STOPPED, { configured: true, model: 'vrp' }),
        ]),
        '/api/v1/credentials': credentials,
        '/api/v1/config-backups/switch': {
          switched: [FRESH, STOPPED],
          no_model: [],
          unchanged: 0,
          auto_save: [],
          auto_save_failed: true,
        },
        '/api/v1/config-backups/auto-save': { switched: [FRESH], unsupported: [], unchanged: 0 },
      },
    },
  });

  test('the retry asks for automatic save alone', async ({ page, errors }) => {
    await page.goto('/nodes/config-backups');
    await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
    await page.getByRole('button', { name: 'Backup on 2' }).click();
    const dialog = page.getByRole('dialog');
    await dialog.locator('.login-picker').getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
    await dialog.getByRole('checkbox', { name: 'Turn on auto save too: 1/2' }).check();
    await dialog.getByRole('button', { name: 'Turn on 2' }).click();

    await expect(dialog).toContainText('Turn on automatic save for 1 device?');
    await expect(dialog.getByRole('alert')).toHaveText('Could not switch automatic save');
    const sent = bodyOf(page, '/api/v1/config-backups/auto-save');
    await dialog.getByRole('button', { name: 'Turn on', exact: true }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [FRESH], enabled: true });
    await expect(dialog).toHaveCount(0);
    expect(errors.uncaught).toEqual([]);
  });

  test('a retry the server declines keeps the dialog open and says so', async ({ page }) => {
    await page.route('**/api/v1/config-backups/auto-save', (route) =>
      route.fulfill({ json: { switched: [], unsupported: [FRESH], unchanged: 0 } }),
    );
    await page.goto('/nodes/config-backups');
    await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
    await page.getByRole('button', { name: 'Backup on 2' }).click();
    const dialog = page.getByRole('dialog');
    await dialog.locator('.login-picker').getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
    await dialog.getByRole('checkbox', { name: 'Turn on auto save too: 1/2' }).check();
    await dialog.getByRole('button', { name: 'Turn on 2' }).click();
    await expect(dialog).toContainText('Turn on automatic save for 1 device?');

    const answered = page.waitForResponse('**/api/v1/config-backups/auto-save');
    const submit = dialog.getByRole('button', { name: 'Turn on', exact: true });
    await submit.click();
    await answered;
    await expect(submit).toBeEnabled();
    await expect(dialog.getByRole('alert')).toHaveText('Could not switch automatic save');
  });
});

// ADR-222 Inc.14: only the rows whose login works are fetched, and one the server declines is named.
test.describe('back up now', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/config-backups': [
          row(FRESH, true, { enabled: true, login_confirmed: true }),
          row(STOPPED, true, { enabled: true }),
        ] as unknown as Json,
        '/api/v1/config-backups/fetch': { asked: [], not_ready: [FRESH] },
      },
    },
  });

  test('the selected devices with a working login are fetched', async ({ page, errors }) => {
    await page.goto('/nodes/config-backups');
    await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
    const sent = bodyOf(page, '/api/v1/config-backups/fetch');
    await page.getByRole('button', { name: 'Back up 1 now' }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [FRESH] });
    await expect(page.locator('.form-error')).toContainText('No working login or poller (1)');
    expect(errors.uncaught).toEqual([]);
  });
});

test.describe('automatic save in the list', () => {
  const SAVED = '00000000-0000-4000-8000-0000000000e4';
  const WAITING = '00000000-0000-4000-8000-0000000000e5';
  const outcome = (state: 'saved' | 'failed', failure?: 'no_answer') => ({
    id: SAVED,
    origin: 'auto' as const,
    state,
    failure,
    requested_at: '2026-12-25T01:00:00Z',
    finished_at: '2026-12-25T01:00:20Z',
    kept_startup: true,
  });
  const on = { enabled: true, auto_save: true };
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/config-backups': [
          row(FRESH, true, { ...on, login_confirmed: true, last_save: outcome('failed', 'no_answer') }),
          row(SAVED, true, { ...on, last_save: outcome('saved') }),
          row(WAITING, true, { ...on, login_confirmed: true, auto_save_testing: true }),
        ] as unknown as Json,
      },
    },
  });

  test('each row says how its save went, and the failed ones are saved again together', async ({
    page,
    errors,
  }) => {
    await page.goto('/nodes/config-backups');
    const rows = page.locator('.dt-row');
    await expect(rows).toHaveCount(3);
    await expect(rows.filter({ hasText: 'ymock-e4' })).toContainText('✓ Saved');
    await expect(rows.filter({ hasText: 'ymock-e5' })).toContainText('Waiting for test');
    // The longest reason stays on the row's one line, uncut.
    const reason = rows.filter({ hasText: 'ymock-e1' }).getByText('✕ No confirmation from the device');
    const beside = rows.filter({ hasText: 'ymock-e1' }).getByRole('switch').last();
    const [a, b] = [await reason.boundingBox(), await beside.boundingBox()];
    expect(Math.abs((a?.y ?? 0) + (a?.height ?? 0) / 2 - ((b?.y ?? 99) + (b?.height ?? 0) / 2))).toBeLessThan(6);

    await page.goto('/nodes/config-backups?saveState=failed');
    await expect(rows).toHaveCount(1);
    await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
    await page.getByRole('button', { name: 'Save 1 to startup now' }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText('Saves now (devices: 1)');
    const sent = bodyOf(page, '/api/v1/config-backups/save');
    await dialog.getByRole('button', { name: 'Save now', exact: true }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [FRESH] });
    await expect(dialog).toHaveCount(0);
    expect(errors.uncaught).toEqual([]);
  });
});

// ADR-240 decision 15: every login ticked in the try order is sent as null, so the nodes follow
// Credentials & secrets, a login added there later included.
test("a column ticked whole in the dialog sends every CLI login as null", async ({ page }) => {
  await page.goto('/nodes/config-backups');
  await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
  await page.getByRole('button', { name: 'Backup on 2' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('button', { name: 'Select all' })).toHaveCount(0);
  await dialog.locator('.login-picker-head').getByRole('checkbox', { name: 'SSH' }).click();
  await dialog.getByRole('checkbox', { name: 'ymock-ops-login Telnet' }).check();
  const sent = page.waitForRequest(
    (r) => r.method() === 'POST' && new URL(r.url()).pathname === '/api/v1/config-backups/switch',
  );
  await dialog.getByRole('button', { name: 'Turn on 2' }).click();
  expect((await sent).postDataJSON()).toMatchObject({
    login_order: null,
    input: 'ssh_then_telnet',
    login_protocols: [{ credential_id: SECOND, protocol: 'ssh' }],
  });
});

test.describe('a list with folders and a device of no known model', () => {
  const BARE = '00000000-0000-4000-8000-0000000000e3';
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/node-groups': twoLevelGroups(),
        '/api/v1/config-backups': [
          row(FRESH, false, { group_id: CHILD_ID }),
          row(STOPPED, true),
          row(BARE, true, { group_id: CHILD_ID, model: null }),
        ] as unknown as Json,
        '/api/v1/config-backups/plan': plan([planned(FRESH), planned(BARE, { configured: true, model: null })]),
        '/api/v1/credentials': credentials,
      },
    },
  });

  test('narrowed by folder, select-all takes only what is left, and a model is picked in the dialog', async ({
    page,
    errors,
  }) => {
    // The parent's name: the folder is matched on its whole path.
    await page.goto('/nodes/config-backups?folder=region');
    await expect(page.locator('.dt-row')).toHaveCount(2);
    await expect(page.locator('.dt-row').first()).toContainText(CHILD_NAME);
    await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
    const planAsked = bodyOf(page, '/api/v1/config-backups/plan');
    await page.getByRole('button', { name: 'Backup on 2' }).click();
    expect((await planAsked).postDataJSON()).toEqual({ node_ids: [FRESH, BARE] });

    const dialog = page.getByRole('dialog');
    // Off until a model is picked for it.
    await expect(dialog.getByRole('button', { name: 'Turn on 1' })).toBeDisabled();
    // The name keeps its room beside the select (it was squeezed to nothing once).
    const name = dialog.locator('.checklist-rows .checklist-label');
    expect(await name.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
    await dialog.getByLabel('ymock-e3').selectOption('vrp');
    await dialog.locator('.login-picker').getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
    const sent = bodyOf(page, '/api/v1/config-backups/switch');
    await dialog.getByRole('button', { name: 'Turn on 2' }).click();
    expect((await sent).postDataJSON()).toEqual({
      node_ids: [FRESH, BARE],
      enabled: true,
      input: 'ssh',
      login_protocols: [],
      login_order: [LOGIN],
      models: { [BARE]: 'vrp' },
    });
    expect(errors.uncaught).toEqual([]);
  });
});

test.describe('from the inventory tree', () => {
  const overrides = {
    ...BOOTSTRAP_OVERRIDES,
    '/api/v1/node-groups': twoLevelGroups(),
    '/api/v1/node-groups/summary': groupSummary(),
    '/api/v1/nodes/by-group': membersByGroup,
    '/api/v1/config-backups/plan': plan(
      [planned(NODE_ID, { configured: true }), planned(FRESH, { enabled: true, configured: true })],
      1,
    ),
    '/api/v1/credentials': credentials,
  };
  test.use({ mockConfig: { overrides } });

  test('a folder is planned whole, and devices with settings are switched on without logins', async ({
    page,
    errors,
  }) => {
    await page.goto('/nodes');
    await page.locator('.ntree-grow', { hasText: CHILD_NAME }).click({ button: 'right' });
    const planAsked = bodyOf(page, '/api/v1/config-backups/plan');
    await page.getByRole('menu').getByRole('button', { name: 'Turn on config backup…', exact: true }).click();
    expect((await planAsked).postDataJSON()).toEqual({ group_id: CHILD_ID });

    const dialog = page.getByRole('dialog');
    await expect(dialog.locator('.form-status')).toHaveText([
      '1 already set up keeps its own logins',
      'Already on: 1',
      'Not a device: 1',
    ]);
    await expect(dialog.locator('.login-picker')).toHaveCount(0);
    const sent = bodyOf(page, '/api/v1/config-backups/switch');
    await dialog.getByRole('button', { name: 'Turn on 1' }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [NODE_ID], enabled: true });
    await expect(dialog).toHaveCount(0);
    expect(errors.uncaught).toEqual([]);
  });
});

test('the working set reaches the same dialog from the bar and from the right-click menu', async ({ page }) => {
  await page.goto('/nodes');
  const nodes = page.locator('.ntree-node');
  await expect(nodes).toHaveCount(3);
  await nodes.nth(0).click();
  await nodes.nth(2).click({ modifiers: ['Shift'] });
  await page.locator('.nodes-selbar').getByRole('button', { name: 'More…' }).click();
  let planAsked = bodyOf(page, '/api/v1/config-backups/plan');
  await page.getByRole('menuitem', { name: 'Turn on config backup…' }).click();
  const { node_ids } = (await planAsked).postDataJSON() as { node_ids: string[] };
  expect(node_ids).toHaveLength(3);
  await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();

  await nodes.nth(1).click({ button: 'right' });
  planAsked = bodyOf(page, '/api/v1/config-backups/plan');
  await page.getByRole('menu').getByRole('button', { name: 'Turn on config backup for 3 selected…' }).click();
  expect((await planAsked).postDataJSON()).toEqual({ node_ids });
});

test.describe("one row's own menu", () => {
  // The three ungrouped nodes the mock answers: an access point, a device, a device backed up already.
  const members = BOOTSTRAP_OVERRIDES['/api/v1/nodes/by-group'] as (url: URL) => Json;
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/nodes/by-group': (url: URL) => {
          const body = members(url) as unknown as Schemas['GroupNodes'];
          const nodes = body.nodes.map((n, i) => ({ ...n, kind: i === 0 ? 'wireless_ap' : 'device' }));
          return { ...body, nodes } as unknown as Json;
        },
        '/api/v1/config-backups': [row(TREE_SIBLING_IDS[2], true, { enabled: true })] as unknown as Json,
        '/api/v1/config-backups/plan': plan([planned(TREE_SIBLING_IDS[1])]),
        '/api/v1/credentials': credentials,
      },
    },
  });

  test('offers one device, and neither an access point nor a device backed up already', async ({ page }) => {
    await page.goto('/nodes');
    const nodes = page.locator('.ntree-node');
    await expect(nodes).toHaveCount(3);
    await expect(nodes.nth(2).locator('.ntree-backup')).toBeVisible();
    const menu = page.getByRole('menu');
    const item = menu.getByRole('button', { name: 'Turn on config backup…', exact: true });
    for (const other of [0, 2]) {
      await nodes.nth(other).click({ button: 'right' });
      await expect(menu.getByRole('button', { name: 'Edit node…' })).toBeVisible();
      await expect(item).toHaveCount(0);
      await page.keyboard.press('Escape');
      await expect(menu).toHaveCount(0);
    }

    await nodes.nth(1).click({ button: 'right' });
    const planAsked = bodyOf(page, '/api/v1/config-backups/plan');
    await item.click();
    expect((await planAsked).postDataJSON()).toEqual({ node_ids: [TREE_SIBLING_IDS[1]] });
    await expect(page.getByRole('dialog').getByRole('button', { name: 'Turn on 1' })).toBeVisible();
    await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();

    // With other rows picked, the item says which one device it is about.
    await nodes.nth(0).click();
    await nodes.nth(2).click({ modifiers: ['Control'] });
    await nodes.nth(1).click({ button: 'right' });
    await expect(menu.getByRole('button', { name: /^Turn on config backup for “.+-b”…$/ })).toBeVisible();
  });
});

test.describe('an account limited to some folders', () => {
  const me = BOOTSTRAP_OVERRIDES['/api/v1/auth/me'] as Record<string, Json>;
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/auth/me': { ...me, scope: { Groups: [CHILD_ID] } } as unknown as Json,
        '/api/v1/node-groups': twoLevelGroups(),
      },
    },
  });

  // The server refuses it, so the item is not drawn (ADR-056).
  test('is not offered it on a folder', async ({ page }) => {
    await page.goto('/nodes');
    await page.locator('.ntree-grow', { hasText: CHILD_NAME }).click({ button: 'right' });
    const menu = page.getByRole('menu');
    await expect(menu.getByRole('button', { name: 'Edit / move…' })).toBeVisible();
    await expect(menu.getByRole('button', { name: /config backup/ })).toHaveCount(0);
  });
});

// ADR-224 Inc.4: the backup and automatic save have a state column each, and every column sorts.
test.describe('the two state columns', () => {
  const GOOD = '00000000-0000-4000-8000-0000000000d1';
  const REFUSED = '00000000-0000-4000-8000-0000000000d2';
  const SEARCHING = '00000000-0000-4000-8000-0000000000d3';
  const OFF = '00000000-0000-4000-8000-0000000000d4';
  const last = (outcome: 'success' | 'auth_failed') => ({
    at: '2026-12-25T01:00:00Z',
    credential_id: LOGIN,
    outcome,
    new_version: null,
  });
  const failedSave = {
    id: GOOD,
    origin: 'auto' as const,
    state: 'failed' as const,
    failure: 'no_answer' as const,
    requested_at: '2026-12-25T01:00:00Z',
    kept_startup: true,
  };
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/config-backups': [
          row(GOOD, true, {
            enabled: true,
            login_confirmed: true,
            credential_id: LOGIN,
            last: last('success'),
            auto_save: true,
            last_auto_save: failedSave,
            last_save: failedSave,
            last_success_at: '2026-12-26T14:07:50Z',
            last_saved_at: '2026-12-20T14:08:30Z',
          }),
          row(REFUSED, true, {
            enabled: true,
            last: last('auth_failed'),
            logins_total: 5,
            logins_failed: 5,
            logins_all_refused: true,
          }),
          row(SEARCHING, true, {
            enabled: true,
            logins_left: true,
            logins_total: 5,
            logins_failed: 1,
            try_after: '2026-12-27T01:20:00Z',
            wait_reason: 'device_limit',
          }),
          row(OFF, true),
        ] as unknown as Json,
        '/api/v1/credentials': credentials,
      },
    },
  });

  test('a failed save leaves the backup reading well, and a finished search says so', async ({ page, errors }) => {
    await page.goto('/nodes/config-backups');
    const rows = page.locator('.dt-row');
    await expect(rows).toHaveCount(3);
    await expect(rows.filter({ hasText: 'ymock-d1' })).toContainText('Backed up');
    await expect(rows.filter({ hasText: 'ymock-d1' })).toContainText('✕ No confirmation from the device');
    await expect(rows.filter({ hasText: 'ymock-d2' })).toContainText('No login worked (5 tried)');
    await expect(rows.filter({ hasText: 'ymock-d3' })).toContainText(/at the earliest/);

    // The backup's columns, then the save's; the next try is under the state of the row that waits
    // and nowhere else (ADR-222 Inc.17).
    await expect(page.locator('.dt-head .dt-h-sort')).toHaveText([
      'Node',
      'Folder',
      'Model',
      'Login',
      'On',
      'State',
      'Last result',
      'Last success',
      'Auto',
      'State',
      'Last success',
    ]);
    // Each run of columns sits under its own heading (ADR-224 Inc.5): the heading starts where its
    // first column does and ends where its last one does.
    const box = async (l: Locator) => (await l.boundingBox())!;
    const cols = page.locator('.dt-head > .dt-h');
    for (const [label, first, last] of [
      ['Device', 'Node', 'Login'],
      ['Backup', 'Backup: On', 'Backup: Last success'],
      ['Save', 'Save: Auto', 'Save: Last success'],
    ]) {
      const heading = await box(page.locator('.dt-group-h').filter({ hasText: label }));
      const column = (name: string) =>
        box(cols.filter({ has: page.getByRole('button', { name, exact: true }) }));
      const [a, z] = [await column(first), await column(last)];
      expect(Math.abs(heading.x - a.x), label).toBeLessThan(1);
      expect(Math.abs(heading.x + heading.width - (z.x + z.width)), label).toBeLessThan(1);
      expect(heading.y + heading.height, label).toBeLessThanOrEqual(a.y + 1);
    }
    // The tint runs behind the backup's columns, in the header and over the whole of every row.
    const tinted = await page.locator('.dt-row').first().evaluate((row) => {
      const band = row.querySelector(':scope > .dt-band')!.getBoundingClientRect();
      const r = row.getBoundingClientRect();
      return { x: band.x, width: band.width, short: r.height - band.height };
    });
    const heading = await box(page.locator('.dt-group-h').filter({ hasText: 'Backup' }));
    expect(Math.abs(tinted.x - heading.x)).toBeLessThan(1);
    expect(Math.abs(tinted.width - heading.width)).toBeLessThan(1);
    expect(tinted.short).toBeLessThan(2);
    await expect(page.getByText('at the earliest')).toHaveCount(1);
    // A failed save keeps the time of the one that worked.
    await expect(rows.filter({ hasText: 'ymock-d1' })).toContainText('2026-12-20');

    // Every column sorts; the worst comes first.
    await expect(page.locator('.dt-head .dt-h-sort')).toHaveCount(11);
    const state = page.locator('.dt-head').getByRole('button', { name: 'Backup: State', exact: true });
    await state.click();
    await expect(rows.first()).toContainText('ymock-d2');
    await state.click();
    await expect(rows.first()).toContainText('ymock-d1');
    expect(errors.uncaught).toEqual([]);
  });

  test('narrowing Backup to Off shows the ones that are off', async ({ page }) => {
    await page.goto('/nodes/config-backups');
    await expect(page.locator('.dt-row')).toHaveCount(3);
    await page.locator('.dt-head').getByRole('button', { name: 'Filter by Backup', exact: true }).click();
    await page.getByRole('dialog').getByText('Off', { exact: true }).click();
    await expect(page.locator('.dt-row')).toHaveCount(1);
    await expect(page.locator('.dt-row')).toContainText('ymock-d4');
    // The address carries it, so a reload shows the same rows.
    await page.reload();
    await expect(page.locator('.dt-row')).toHaveCount(1);
    await expect(page.locator('.dt-row')).toContainText('ymock-d4');
  });

  test('the confirm names the login it saves with, or says none works yet', async ({ page }) => {
    await page.goto('/nodes/config-backups');
    const dialog = page.getByRole('dialog');
    await page.locator('.dt-row', { hasText: 'ymock-d2' }).locator('.ysw-track').last().click();
    await expect(dialog).toContainText('No working login yet. Saves once one works.');
    await dialog.getByRole('button', { name: 'Cancel' }).click();
    await page.locator('.dt-row', { hasText: 'ymock-d1' }).getByRole('checkbox').click();
    await page.getByRole('button', { name: 'Save 1 to startup now' }).click();
    await expect(dialog).toContainText('Saves now with the backup login: ymock-ops-login');
  });

  // Settings first, then what acts at once, and only the fetch filled (ADR-222 Inc.15 decision 48).
  test('the bulk buttons say what they switch, in one order', async ({ page }) => {
    await page.goto('/nodes/config-backups');
    await page.getByRole('radio', { name: /^All/ }).or(page.getByRole('button', { name: /^All$/ })).first().click();
    await expect(page.locator('.dt-row')).toHaveCount(4);
    await page.locator('.dt-head').getByRole('checkbox', { name: 'Select all' }).click();
    const buttons = page.locator('.cfgbl-bulk').getByRole('button');
    await expect(buttons).toHaveText([
      'Backup on 1',
      'Backup off 3',
      'Auto save on 2',
      'Auto save off 1',
      'Save 1 to startup now',
      'Try now 1',
      'Back up 1 now',
    ]);
    const colour = (name: string) =>
      page.getByRole('button', { name }).evaluate((e) => getComputedStyle(e).backgroundColor);
    expect(await colour('Back up 1 now')).not.toBe(await colour('Save 1 to startup now'));
    expect(await colour('Save 1 to startup now')).toBe(await colour('Backup off 3'));
  });

  // The labels grew past the row and broke inside 30px buttons, over the table below.
  test('no bulk button breaks its label or leaves a phone screen', async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    // The seeded `uiMode` pins the desktop shell however narrow the window is; this one wins.
    await page.addInitScript(() => {
      const state = { theme: 'dark', language: 'en', uiMode: 'auto' };
      localStorage.setItem('yagra_prefs', JSON.stringify({ state, version: 0 }));
    });
    await page.goto('/nodes/config-backups');
    await expect(page.locator('html')).toHaveAttribute('data-viewport', 'mobile');
    await page.locator('input[type=checkbox]:visible').first().click();
    const buttons = page.locator('.cfgbl-bulk').getByRole('button');
    await expect(buttons).toHaveCount(6);
    const bad = await buttons.evaluateAll((all) =>
      all
        .filter((b) => {
          const text = document.createRange();
          text.selectNodeContents(b);
          const [box, label] = [b.getBoundingClientRect(), text.getBoundingClientRect()];
          return label.height > box.height || label.width > box.width || box.right > window.innerWidth;
        })
        .map((b) => b.textContent),
    );
    expect(bad).toEqual([]);
  });
});

test.describe('devices waiting on the limit of a login they share', () => {
  const A = '00000000-0000-4000-8000-0000000000e1';
  const B = '00000000-0000-4000-8000-0000000000e2';
  const C = '00000000-0000-4000-8000-0000000000e3';
  const held = {
    enabled: true,
    logins_left: true,
    logins_total: 5,
    due_credential_id: LOGIN,
    try_after: '2026-12-25T08:08:00Z',
  };
  const limit = { ...held, wait_reason: 'login_limit' as const, login_failures: 5 };
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/config-backups': [
          row(A, true, limit),
          row(B, true, limit),
          row(C, true, { ...held, logins_failed: 1, wait_reason: 'device_limit' }),
        ] as unknown as Json,
        '/api/v1/credentials': credentials,
      },
    },
  });
  const isTry = (r: { method(): string; url(): string }) =>
    r.method() === 'POST' && r.url().endsWith('/config-backups/try-now');

  test('a band says which login and sends every device waiting for it, whatever the filter', async ({ page, errors }) => {
    await page.goto('/nodes/config-backups');
    const band = page.locator('.cfgbl-hold');
    await expect(band).toHaveCount(1);
    await expect(band).toContainText('2 devices are waiting:');
    await expect(band).toContainText('failed 5 times in the last hour. Next try');
    const rows = page.locator('.dt-row');
    await expect(rows.filter({ hasText: 'ymock-e1' })).toContainText('Waiting: login limit (1 of 5)');
    const other = rows.filter({ hasText: 'ymock-e3' });
    await expect(other).toContainText('Waiting: device limit (2 of 5)');
    // The words fit their column.
    const cut = await page
      .locator('.cfgbl-mark')
      .evaluateAll((els) => els.filter((e) => e.scrollWidth > e.clientWidth + 1).length);
    expect(cut).toBe(0);

    await band.getByRole('button', { name: 'Try now' }).click();
    const sent = page.waitForRequest(isTry);
    await page.getByRole('dialog').getByRole('button', { name: 'Try on 2 devices' }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [A, B] });
    expect(errors.uncaught).toEqual([]);
  });

  test('picked devices are sent on together', async ({ page }) => {
    await page.goto('/nodes/config-backups');
    for (const name of ['ymock-e1', 'ymock-e3']) {
      await page.locator('.dt-row').filter({ hasText: name }).getByRole('checkbox').click();
    }
    await page.getByRole('button', { name: 'Try now 2' }).click();
    const sent = page.waitForRequest(isTry);
    await page.getByRole('dialog').getByRole('button', { name: 'Try on 2 devices' }).click();
    expect((await sent).postDataJSON()).toEqual({ node_ids: [A, C] });
  });
});
