// SPDX-License-Identifier: AGPL-3.0-only
// Discovery ▸ config backup turned on together with the import (ADR-224 Inc.3).
//
// WHY A BROWSER. The switch, the logins it opens, the count that follows each row's profile and what
// the import then carries are wired in `DiscoveryPage.tsx`, which Vitest never runs.

import type { components } from '../../src/api/schema';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

type Schemas = components['schemas'];

const IOS = '00000000-0000-4000-8000-0000000000a1';
const WLC = '00000000-0000-4000-8000-0000000000a2';
const PLAIN = '00000000-0000-4000-8000-0000000000a3';
const LOGIN = '00000000-0000-4000-8000-0000000000c1';
const BARE = '00000000-0000-4000-8000-0000000000e3';
const IMPORT = '/api/v1/discovery/import';

const profile = (id: string, name: string, config_models: Schemas['ConfigModelRule'][]) =>
  ({ id, name, category: 'router', fallback: false, config_models }) satisfies Schemas['ProfileSummary'];

const credentials = (() => {
  const [first] = defaultBodyFor('/api/v1/credentials') as unknown as Schemas['CredentialSummary'][];
  return [
    { ...first, id: LOGIN, name: 'ymock-ops-login', kind: 'cli_login' },
    { ...first, id: '00000000-0000-4000-8000-0000000000c2', name: 'ymock-community', kind: 'snmp_v2c' },
    { ...first, id: '00000000-0000-4000-8000-0000000000c3', name: 'ymock-second-login', kind: 'cli_login' },
  ] as unknown as Json;
})();

const scan = (url: URL): Json => {
  const base = defaultBodyFor('/api/v1/discovery/scan/{id}') as unknown as Schemas['ScanView'];
  return {
    ...base,
    scan_id: url.pathname.split('/').pop() ?? base.scan_id,
    state: 'done',
    done: true,
    candidates: [
      { address: '192.0.2.1', reachable: true, sysdescr: 'Ymock IOS', suggested_profile_id: IOS },
      { address: '192.0.2.2', reachable: true, sysdescr: 'Cisco Controller', suggested_profile_id: WLC },
      { address: '192.0.2.3', reachable: true, sysdescr: 'Ymock server', suggested_profile_id: PLAIN },
    ],
    existing: [],
    same_device: [],
  } as unknown as Json;
};

const overrides = {
  ...BOOTSTRAP_OVERRIDES,
  '/api/v1/credentials': credentials,
  '/api/v1/discovery/scan/{id}': scan,
  '/api/v1/profiles': [
    profile(IOS, 'ymock-ios', [{ model: 'ios', can_save: true }]),
    profile(WLC, 'ymock-wlc', [{ sys_descr_word: 'cisco controller', model: 'aireos', can_save: false }]),
    profile(PLAIN, 'ymock-server', []),
  ] as unknown as Json,
  '/api/v1/config-backups/plan': {
    nodes: [{ node_id: BARE, name: 'ymock-bare', enabled: false, configured: false, model: null }],
    not_devices: 0,
    models: ['ios', 'vrp'],
    save_models: ['ios', 'vrp'],
  } as unknown as Json,
};

test.use({ mockConfig: { overrides } });

/** Answer the import by hand: the mock's body carries no `config_backup`. */
const answerImport = (page: import('@playwright/test').Page, config_backup: Record<string, unknown>) =>
  page.route(`**${IMPORT}`, (route) =>
    route.fulfill({ status: 201, json: { created: 3, skipped_existing: 0, config_backup } }),
  );

const tickAll = async (page: import('@playwright/test').Page) => {
  const rows = page.locator('.disco-row');
  await expect(rows).toHaveCount(3);
  for (let i = 0; i < 3; i += 1) await rows.nth(i).getByRole('checkbox').check();
};

test('the switch starts off, opens the CLI logins, and the import carries what was picked', async ({
  page,
  errors,
}) => {
  await answerImport(page, { switched: ['a', 'b'], no_model: [BARE], failed: false });
  await page.goto('/nodes/discovery');
  await tickAll(page);
  const box = page.locator('.disco-backup');
  const toggle = box.getByRole('checkbox', { name: 'Back up configs: 2/3' });
  await expect(toggle).not.toBeChecked();
  await expect(box.locator('.login-picker')).toHaveCount(0);

  await toggle.check();
  const picker = box.locator('.login-picker');
  await expect(picker).toContainText('ymock-second-login');
  await expect(picker).not.toContainText('ymock-community');
  await expect(picker.getByRole('checkbox', { checked: true })).toHaveCount(0);
  const go = page.getByRole('button', { name: 'Import 3 selected' });
  await expect(go).toBeDisabled();

  await picker.getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
  await picker.getByRole('checkbox', { name: 'ymock-ops-login Telnet' }).check();
  const sent = page.waitForRequest((r) => new URL(r.url()).pathname === IMPORT);
  await go.click();
  const body = (await sent).postDataJSON() as {
    config_backup: unknown;
    nodes: { address: string; sys_descr?: string }[];
  };
  expect(body.config_backup).toEqual({
    input: 'ssh_then_telnet',
    login_order: [LOGIN],
    login_protocols: [],
  });
  // Only the profile that tells its models apart by the sysDescr has it sent.
  expect(body.nodes.map((n) => n.sys_descr)).toEqual([undefined, 'Cisco Controller', undefined]);
  await expect(page.locator('.disco-import-ok')).toContainText('Config backup on: 2.');

  // What had no model is one press away, in the dialog the inventory tree opens.
  const asked = page.waitForRequest(
    (r) => new URL(r.url()).pathname === '/api/v1/config-backups/plan',
  );
  await page.getByRole('button', { name: 'Pick a model: 1' }).click();
  expect((await asked).postDataJSON()).toEqual({ node_ids: [BARE] });
  await expect(page.getByRole('dialog')).toContainText('ymock-bare');
  expect(errors.uncaught).toEqual([]);
});

// ADR-222 Inc.13: automatic save with the import. Off at first, counted by what can be saved, and
// it says it writes to the devices before it is sent.
test('automatic save is offered for the devices it can save, and sent once ticked', async ({ page }) => {
  await answerImport(page, {
    switched: ['a', 'b'],
    no_model: [],
    failed: false,
    auto_save: [],
    auto_save_failed: true,
  });
  await page.goto('/nodes/discovery');
  await tickAll(page);
  const box = page.locator('.disco-backup');
  await expect(box.getByRole('checkbox', { name: /auto save/ })).toHaveCount(0);
  await box.getByRole('checkbox', { name: 'Back up configs: 2/3' }).check();
  await box.getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
  const auto = box.getByRole('checkbox', { name: 'Turn on auto save too: 1/3' });
  await expect(auto).not.toBeChecked();
  await expect(box).not.toContainText('save command');
  await auto.check();
  await expect(box).toContainText('Sends the save command as soon as each device is backed up (devices: 1)');

  const sent = page.waitForRequest((r) => new URL(r.url()).pathname === IMPORT);
  await page.getByRole('button', { name: 'Import 3 selected' }).click();
  expect(((await sent).postDataJSON() as { config_backup: unknown }).config_backup).toEqual({
    input: 'ssh',
    login_protocols: [],
    login_order: [LOGIN],
    auto_save: true,
  });
  await expect(page.locator('.disco-import-err')).toHaveText('Could not switch automatic save');
});

// "None picked" is sent as every CLI login, so it may only go out when the screen knows that nothing
// would try one.
test('a profile list that did not load still asks for a login before importing', async ({ page }) => {
  await page.route('**/api/v1/profiles', (route) => route.fulfill({ status: 500, json: {} }));
  await page.goto('/nodes/discovery');
  await tickAll(page);
  const box = page.locator('.disco-backup');
  const go = page.getByRole('button', { name: 'Import 3 selected' });
  await expect(go).toBeEnabled();
  await box.getByRole('checkbox', { name: 'Back up configs: 0/3' }).check();
  await expect(go).toBeDisabled();
  await box.getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
  await expect(go).toBeEnabled();
});

test('logins that could not be read are not called missing', async ({ page }) => {
  await page.route('**/api/v1/credentials', (route) => route.fulfill({ status: 500, json: {} }));
  await page.goto('/nodes/discovery');
  await tickAll(page);
  const box = page.locator('.disco-backup');
  await box.getByRole('checkbox', { name: 'Back up configs: 2/3' }).check();
  await expect(box).toContainText('Logins could not load');
});

test('the count follows a row whose profile is changed', async ({ page }) => {
  await page.goto('/nodes/discovery');
  await tickAll(page);
  const box = page.locator('.disco-backup');
  await expect(box).toContainText('2/3');
  // The row's selects: folder, profile, credential.
  await page.locator('.disco-row').nth(2).locator('select').nth(1).selectOption(IOS);
  await expect(box).toContainText('3/3');
});

test('a backup that failed is said in red beside the import that worked', async ({ page }) => {
  await answerImport(page, { switched: [], no_model: [], failed: true });
  await page.goto('/nodes/discovery');
  await tickAll(page);
  const box = page.locator('.disco-backup');
  await box.getByRole('checkbox').first().check();
  await box.getByRole('checkbox', { name: 'ymock-ops-login SSH' }).check();
  await page.getByRole('button', { name: 'Import 3 selected' }).click();
  await expect(page.locator('.disco-import-ok')).toContainText('Imported 3 nodes');
  await expect(page.locator('.disco-import-err')).toHaveText('Config backup stayed off.');
});

test.describe('an account restricted to a folder', () => {
  const me = BOOTSTRAP_OVERRIDES['/api/v1/auth/me'] as Record<string, Json>;
  test.use({
    mockConfig: {
      overrides: {
        ...overrides,
        '/api/v1/auth/me': { ...me, scope: { Groups: [IOS] } } as unknown as Json,
      },
    },
  });

  test('is not offered the switch', async ({ page }) => {
    await page.goto('/nodes/discovery');
    await tickAll(page);
    await expect(page.getByRole('button', { name: 'Import 3 selected' })).toBeEnabled();
    await expect(page.locator('.disco-backup')).toHaveCount(0);
  });
});
