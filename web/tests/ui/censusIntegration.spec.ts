// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Integrations ▸ Yagra Census (ADR-286 Inc.1), against the mock API.
//
// Why Tier1: the rule that a shallower depth is confirmed (`censusStatus.ts::isShallower`) is
// unit-tested, but the order the page does things in is not — ask the core how many folders would
// go, show that number, and save only on the second press. And the blocked state has to take the
// Sync now button away rather than offer one the core refuses.

import type { components } from '../../src/api/schema';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

type Server = components['schemas']['CensusServerView'];

function serversWith(over: Partial<Server>): Json {
  const [first] = defaultBodyFor('/api/v1/census/servers') as unknown as Server[];
  return [
    {
      ...first,
      name: 'ymock-census',
      base_url: 'http://192.0.2.10:8280',
      enabled: true,
      has_token: false,
      folder_depth: 'room',
      site_code_prefix: false,
      sync: null,
      last_sync_ok: true,
      last_sync_at: '2026-12-21T00:00:00Z',
      last_sync_error: null,
      last_sync_sites: 4,
      missing_folders: 0,
      blocked_by_netbox: false,
      ...over,
    },
  ] as unknown as Json;
}

test.describe('a shallower depth', () => {
  const puts: string[] = [];
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/census/servers': serversWith({}),
        '/api/v1/census/servers/{id}/depth-preview': { folders: 2, nodes: 3 },
        '/api/v1/census/servers/{id}': (_url, request) => {
          puts.push(request.postData() ?? '');
          return { folders: 2, nodes: 3 };
        },
      },
    },
  });

  test('is saved only after a confirmation that says how much goes', async ({ page }) => {
    await page.goto('/settings/integrations/census');
    await expect(page.getByText('ymock-census')).toBeVisible();
    await page.getByRole('button', { name: 'Edit' }).first().click();
    const dialog = page.getByRole('dialog');
    await dialog.getByLabel('Folders down to').selectOption('site');
    await dialog.getByRole('button', { name: 'Save' }).click();

    // The core's own count, before anything is written.
    const confirm = page.getByRole('dialog');
    await expect(
      confirm.getByText('2 folders below the new depth are removed, and 3 nodes in them move up', {
        exact: false,
      }),
    ).toBeVisible();
    expect(puts).toHaveLength(0);

    await confirm.getByRole('button', { name: 'Remove and save' }).click();
    await expect(page.getByRole('dialog')).toHaveCount(0);
    expect(puts).toHaveLength(1);
    expect(JSON.parse(puts[0])).toMatchObject({ folder_depth: 'site', enabled: true });
  });
});

test.describe('while NetBox folders exist', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/census/servers': serversWith({ blocked_by_netbox: true }),
      },
    },
  });

  test('the row says so, links to NetBox, and offers no Sync now', async ({ page }) => {
    await page.goto('/settings/integrations/census');
    await expect(page.getByText('Not syncing while NetBox folders exist.')).toBeVisible();
    await expect(page.getByRole('link', { name: 'NetBox' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Sync now' })).toHaveCount(0);
  });
});
