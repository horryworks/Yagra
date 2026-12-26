// SPDX-License-Identifier: AGPL-3.0-only
// Whether an authentication server checks a CLI login (ADR-240 decision 20).
//
// WHY A BROWSER. The box, the question asked before it is cleared, and what the request carries are
// wired in `CredentialsPage.tsx`, which Vitest never runs.

import type { components } from '../../src/api/schema';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

type Schemas = components['schemas'];

const SHARED = '00000000-0000-4000-8000-0000000000e1';
const BOX = 'Checked by an authentication server (TACACS+ / RADIUS)';

const credentials = (() => {
  const [first] = defaultBodyFor('/api/v1/credentials') as unknown as Schemas['CredentialSummary'][];
  return [
    { ...first, id: SHARED, name: 'ymock-shared', kind: 'cli_login', server_auth: true },
    {
      ...first,
      id: '00000000-0000-4000-8000-0000000000e2',
      name: 'ymock-local',
      kind: 'cli_login',
      server_auth: false,
    },
  ] as unknown as Json;
})();

test.use({
  mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/credentials': credentials } },
});

test('the list says who checks each login, and a new one starts unticked', async ({ page }) => {
  await page.goto('/nodes/credentials?tab=cli');
  const row = (name: string) => page.locator('.dt-row', { hasText: name });
  await expect(row('ymock-shared')).toContainText('Authentication server');
  await expect(row('ymock-local')).toContainText('The device');

  await page.getByRole('button', { name: /^\+ Add/ }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByLabel(BOX)).not.toBeChecked();
  await dialog.getByLabel('Name', { exact: true }).fill('ymock-new');
  await dialog.locator('#cred-cli-password').fill('pw');
  const post = page.waitForRequest(
    (r) => r.method() === 'POST' && new URL(r.url()).pathname === '/api/v1/credentials',
  );
  await dialog.getByRole('button', { name: /^Add/ }).click();
  expect((await post).postDataJSON()).toMatchObject({ kind: 'cli_login', server_auth: false });
});

test('clearing the box asks first, and saves without the password', async ({ page, errors }) => {
  await page.goto('/nodes/credentials?tab=cli');
  await page
    .locator('.dt-row', { hasText: 'ymock-shared' })
    .getByRole('button', { name: 'Edit' })
    .click();
  const dialog = page.getByRole('dialog');
  const sent: unknown[] = [];
  page.on('request', (r) => {
    if (r.method() === 'PUT') sent.push(r.postDataJSON());
  });
  await dialog.getByLabel(BOX).uncheck();
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog.getByText(/failed logins can lock it there/)).toBeVisible();
  expect(sent).toEqual([]);
  await dialog.getByRole('button', { name: 'Save' }).click();
  await expect(dialog).toBeHidden();
  expect(sent).toEqual([{ name: 'ymock-shared', server_auth: false }]);
  expect(errors.uncaught).toEqual([]);
});
