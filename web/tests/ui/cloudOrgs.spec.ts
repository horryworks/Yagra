// SPDX-License-Identifier: AGPL-3.0-only
// Adding a cloud-managed organization (ADR-299), against the mock API.
//
// Why Tier1: which step the dialog is on and which token field a request carries are unit-tested
// (`cloudOrgs.ts`). What Vitest cannot run is a token that names no organization: the dialog has to
// turn into a box for an id, ask again with it, and only then create.

import type { components } from '../../src/api/schema';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

type Schemas = components['schemas'];
const ORG = '00000000-0000-4000-8000-0000000000a1';

const orgs = (() => {
  const [first] = defaultBodyFor('/api/v1/cloud/orgs') as unknown as Schemas['CloudOrgView'][];
  return [
    { ...first, id: ORG, name: 'ymock-cloud-org', enabled: true, last_sync_ok: false, last_sync_error: 'auth', slowed_to_secs: 900 },
  ] as unknown as Json;
})();

const asked: Record<string, unknown>[] = [];
const created: Record<string, unknown>[] = [];

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/cloud/orgs': (_url, request) => {
        if (request.method() === 'POST') {
          created.push(request.postDataJSON() as Record<string, unknown>);
          return { created: [], already_added: 0 } as unknown as Json;
        }
        return orgs;
      },
      '/api/v1/cloud/orgs/discover': (_url, request) => {
        const body = request.postDataJSON() as Record<string, unknown>;
        asked.push(body);
        return (body.org_id
          ? [{ id: ORG, name: 'ymock-found-org', already_added: false }]
          : []) as unknown as Json;
      },
    },
  },
});

test('a token that names no organization asks for its id, and then adds it', async ({ page }) => {
  asked.length = 0;
  created.length = 0;
  await page.goto('/settings/integrations/cloud/mist');
  await expect(
    page.getByText('Sync failed: Juniper Mist refused the API token', { exact: true }),
  ).toBeVisible();

  await page.getByRole('button', { name: '+ Add organization' }).click();
  const dialog = page.getByRole('dialog');
  const find = dialog.getByRole('button', { name: 'Find organizations' });
  await expect(find).toBeDisabled();
  await expect(dialog.getByLabel('Organization ID')).toHaveCount(0);
  await dialog.locator('input[type="password"]').fill('ymock-token');
  await find.click();

  await dialog.getByLabel('Organization ID').fill(` ${ORG} `);
  await find.click();
  await expect(dialog.getByText('ymock-found-org')).toBeVisible();
  await dialog.getByRole('button', { name: 'Add 1 organization' }).click();
  await expect(dialog).toHaveCount(0);

  const host = asked[0]?.api_host;
  const base = { provider: 'mist', api_host: host, token: 'ymock-token' };
  expect(asked).toEqual([base, { ...base, org_id: ORG }]);
  expect(created).toEqual([{ ...base, org_ids: [ORG] }]);
});

// A link from an alert knows only the organization (`cloudOrgPathById`), so the page has to find the
// service itself; and the import settings go out alone.
test('the page an alert links to is the organization’s, and saves what was changed', async ({
  page,
  errors,
}) => {
  await page.goto(`/settings/integrations/cloud/org/${ORG}`);
  await expect(page.getByText('Sync failed: Juniper Mist refused the API token')).toBeVisible();
  const settings = page.locator('.meraki-orgpage-settings input[type="checkbox"]');
  const before = await settings.first().isChecked();
  await settings.first().click();
  const put = page.waitForRequest((r) => r.method() === 'PUT');
  await page.getByRole('button', { name: 'Save' }).click();
  const request = await put;
  expect(new URL(request.url()).pathname).toBe(`/api/v1/cloud/orgs/${ORG}`);
  // Not `enabled` or the interval: sent along, they would undo a pause made since the page was read.
  const sent = request.postDataJSON() as Record<string, unknown>;
  expect(Object.keys(sent).sort()).toEqual(['file_by_prefix', 'import_devices']);
  expect(sent.import_devices).toBe(!before);
  expect(errors.uncaught).toEqual([]);
});

test('an interval longer than the one set is said, and Pause sends only the pause', async ({
  page,
}) => {
  await page.goto('/settings/integrations/cloud/mist');
  await expect(
    page.getByText('Read every 15m (API request limit)'),
  ).toBeVisible();
  const put = page.waitForRequest((r) => r.method() === 'PUT');
  await page.getByRole('button', { name: 'Pause' }).click();
  expect((await put).postDataJSON()).toEqual({ enabled: false });
});

test('only the Mist tile is marked Beta, and it says the organization cannot be read', async ({ page }) => {
  await page.goto('/settings/integrations');
  const tiles = page.locator('.integration-card');
  const mist = tiles.filter({ hasText: 'Juniper Mist' });
  await expect(mist.getByText('Beta', { exact: true })).toBeVisible();
  await expect(mist.locator('.integration-chip')).toHaveText('Last read failed');
  await expect(tiles.getByText('Beta', { exact: true })).toHaveCount(1);
  expect(await tiles.count()).toBeGreaterThan(3);
  await mist.click();
  await expect(page).toHaveURL(/\/settings\/integrations\/cloud\/mist$/);
});
