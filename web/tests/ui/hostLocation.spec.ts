// SPDX-License-Identifier: AGPL-3.0-only
// The line above the inventory tree that says where a searched address is plugged in (ADR-303).
//
// Vitest covers which terms ask and which sentence an answer earns (`lib/hostSearch.ts`). What it
// cannot run is the wiring: that a half-typed address asks nothing, that the link opens that port,
// that the line says nothing while the tree itself answers, and that it leaves the tree its room.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import type { Json } from '../support/openapi';

const SWITCH = '00000000-0000-4000-8000-0000000000c1';
const port = (n: number, over: Record<string, unknown> = {}) => ({
  node_id: SWITCH,
  node_name: 'sw-01',
  ifindex: n,
  if_name: `Gi1/0/${n}`,
  if_alias: null,
  vlans: [20],
  current: true,
  seen_at: '2026-01-01T00:00:00Z',
  uplink: false,
  ...over,
});
const found = {
  hosts: [
    {
      mac: '00:00:5e:00:53:25',
      ips: ['192.0.2.25'],
      port: port(12),
      other_ports: [port(48, { uplink: true })],
      other_ports_total: 3,
    },
    // Another host that holds the same address.
    {
      mac: '00:00:5e:00:53:26',
      ips: ['192.0.2.25'],
      port: port(7),
      other_ports: [],
      other_ports_total: 0,
    },
  ],
  coverage: { fdb_nodes: 3, fdb_partial: 0, arp_nodes: 1, arp_partial: 0 },
} as unknown as Json;
const nothing = (fdb_nodes: number) =>
  ({ hosts: [], coverage: { fdb_nodes, fdb_partial: 0, arp_nodes: 1, arp_partial: 0 } }) as Json;
const NO_NODES = { nodes: [], truncated: false, next: null } as unknown as Json;

const line = (page: import('@playwright/test').Page) => page.locator('.host-line');
const box = (page: import('@playwright/test').Page) => page.getByPlaceholder('Name, IP or folder');

test.describe('an address a switch has', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/nodes': NO_NODES,
        '/api/v1/host-location': found,
      },
    },
  });

  test('is one line whose link opens the port, and half an address asks nothing', async ({
    page,
    errors,
  }) => {
    const asked: string[] = [];
    page.on('request', (r) => {
      if (r.url().includes('/host-location')) asked.push(r.url());
    });
    await page.goto('/nodes');
    await box(page).fill('192.0.2');
    // The node search for the half address is the clock: once it has gone out, so would this.
    await page.waitForRequest((r) => r.url().includes('/api/v1/nodes?') && r.url().includes('192.0.2'));
    expect(asked).toEqual([]);

    await box(page).fill('192.0.2.25');
    await expect(line(page)).toContainText('00:00:5e:00:53:25');
    await expect(line(page)).toContainText('VLAN 20');
    const link = line(page).getByRole('link', { name: 'sw-01 Gi1/0/12' });
    await expect(link).toHaveAttribute(
      'href',
      `/nodes/${SWITCH}?tab=interfaces&interfaces.port=12`,
    );
    // Anchors are reset to the text around them, so a bare one does not look pressable.
    await expect(link).toHaveCSS('text-decoration-line', 'underline');
    await expect(line(page).getByRole('link')).toHaveCount(2);
    await expect(line(page)).toContainText('00:00:5e:00:53:26');
    await line(page).getByRole('button', { name: '3 more ports' }).click();
    await expect(line(page)).toContainText('behind another switch');
    await expect(line(page).getByRole('link')).toHaveCount(3);
    await expect(line(page)).toContainText('The first 1 of 3');

    await box(page).fill('');
    await expect(line(page)).toHaveCount(0);
    expect(errors.uncaught).toEqual([]);
  });
});

for (const [name, answer, says] of [
  ['nothing collected', nothing(0), 'ARP or MAC address tables have not been read.'],
  ['nothing found', nothing(3), 'No host with this address was seen.'],
] as const) {
  test.describe(name, () => {
    test.use({
      mockConfig: {
        overrides: {
          ...BOOTSTRAP_OVERRIDES,
          '/api/v1/nodes': NO_NODES,
          '/api/v1/host-location': answer,
        },
      },
    });
    test('is said as what it is', async ({ page }) => {
      await page.goto('/nodes');
      await box(page).fill('0000.5e00.5325');
      await expect(line(page)).toContainText(says);
      await expect(line(page).getByRole('link')).toHaveCount(name === 'nothing collected' ? 1 : 0);
    });
  });
}
