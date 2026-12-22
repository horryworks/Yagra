// SPDX-License-Identifier: AGPL-3.0-only
// Removing the last NetBox server lets a waiting Yagra Census start and make a second set of folders
// (ADR-286), so the confirmation says so - and says nothing where no Census is waiting.
//
// Why Tier1: when it applies is unit-tested (`censusStatus.ts`), but that the dialog reads the Census
// servers at all is wiring no Vitest run executes.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, type Json } from '../support/openapi';

const WARNING = 'Yagra Census then makes its own folders beside them.';

const first = (path: string) => (defaultBodyFor(path) as Record<string, Json>[])[0];
const bodies = (censusOn: boolean) => ({
  ...BOOTSTRAP_OVERRIDES,
  '/api/v1/netbox/servers': [{ ...first('/api/v1/netbox/servers'), name: 'ymock-nb' }] as Json,
  '/api/v1/census/servers': [
    { ...first('/api/v1/census/servers'), enabled: censusOn, blocked_by_netbox: true },
  ] as Json,
});

for (const censusOn of [true, false]) {
  test.describe(`with a Yagra Census switched ${censusOn ? 'on' : 'off'}`, () => {
    test.use({ mockConfig: { overrides: bodies(censusOn) } });

    test('the remove dialog says what follows', async ({ page }) => {
      await page.goto('/settings/integrations/netbox');
      await expect(page.getByText('ymock-nb')).toBeVisible();
      await page.getByRole('button', { name: 'Delete' }).first().click();
      const dialog = page.getByRole('dialog');
      await expect(dialog.getByText('Its folders and nodes stay.', { exact: false })).toBeVisible();
      await expect(dialog.getByText(WARNING)).toHaveCount(censusOn ? 1 : 0);
    });
  });
}
