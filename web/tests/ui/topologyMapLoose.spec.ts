// SPDX-License-Identifier: AGPL-3.0-only
// A node with no link is on the network map (ADR-191 Inc.16): drawn on its own below the linked
// ones, pressable like any other, and the side panel says "not drawn" only when it is true.
//
// Why Tier1: where the boxes land is unit-tested (`graphLayout.test.ts`). What Vitest cannot run is
// the page that draws them and the panel beside it.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, MOCK_PREFIX, type Json } from '../support/openapi';

const FOLDER_ID = '00000000-0000-4000-8000-00000000c100';
const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const ROUTER = id(1);
const SW = id(10);
const LOOSE_SERVER = id(30);
const LOOSE_AP = id(31);

/** A router and a switch with a line between them, and a server and an access point with none.
 *  `leftOut` is a level too large for its unlinked nodes: counted, not listed. */
const level = (leftOut: boolean) => (url: URL): Json => {
  const body = defaultBodyFor('/api/v1/topology/map') as Record<string, unknown>;
  const [nodeT] = body.nodes as Record<string, unknown>[];
  const [edgeT] = body.edges as Record<string, unknown>[];
  const node = (nid: string, name: string, role: string) => ({
    ...nodeT,
    id: nid,
    name: `${MOCK_PREFIX}${name}`,
    state: 'ok',
    role,
    access_point: role === 'access_point',
    folder_path: [],
    root_cause: null,
  });
  const group = url.searchParams.get('group');
  return {
    ...body,
    group: group ? { id: group, name: `${MOCK_PREFIX}site` } : null,
    overflow: false,
    nodes: [
      node(ROUTER, 'router', 'edge'),
      node(SW, 'sw', 'l2_switch'),
      ...(leftOut ? [] : [node(LOOSE_SERVER, 'server', 'other'), node(LOOSE_AP, 'ap-loose', 'access_point')]),
    ],
    edges: [
      {
        ...edgeT,
        id: `node:${ROUTER}|node:${SW}`,
        a: { kind: 'node', id: ROUTER },
        b: { kind: 'node', id: SW },
        source: 'lldp',
        sources: ['lldp'],
        count: 1,
        members: [],
      },
    ],
    folders: [],
    stubs: [],
    placement: [],
    direct_node_count: 4,
    linked_node_count: 2,
    isolated_count: 2,
    edge_count: 1,
  } as unknown as Json;
};

test.describe('a level with unlinked nodes', () => {
  test.use({ mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/topology/map': level(false) } } });

  test('they are drawn below the linked ones, and an access point opens when pressed', async ({ page, errors }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const box = (n: string) => page.locator(`.topomap [data-box-id="node:${n}"]`);
    await expect(box(LOOSE_AP)).toBeVisible();
    const y = async (n: string) => (await box(n).boundingBox())!.y;
    expect(await y(LOOSE_SERVER)).toBeGreaterThan(await y(SW));
    expect(await y(LOOSE_AP)).toBeGreaterThan(await y(LOOSE_SERVER));

    const panel = page.locator('.topomap-panel');
    await expect(panel.getByText('Nodes with no link', { exact: true })).toBeVisible();
    await expect(panel.getByText('(not drawn)')).toHaveCount(0);

    await box(LOOSE_AP).click();
    await expect.poll(() => new URL(page.url()).searchParams.get('sel')).toBe(`node:${LOOSE_AP}`);
    expect(errors.uncaught).toEqual([]);
  });
});

test.describe('a level too large for its unlinked nodes', () => {
  test.use({ mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, '/api/v1/topology/map': level(true) } } });

  test('the panel says they are not drawn', async ({ page }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    await expect(page.locator('.topomap-panel').getByText('Nodes with no link (not drawn)')).toBeVisible();
  });
});

/** Every node left out: more of them than one level draws, and not one with a link. */
const allLeftOut = (url: URL): Json => ({
  ...(level(true)(url) as Record<string, Json>),
  nodes: [],
  edges: [],
  direct_node_count: 2500,
  linked_node_count: 0,
  isolated_count: 2500,
  edge_count: 0,
});

/** The folder itself, so that the tree can select it. */
const folders = (() => {
  const [first] = defaultBodyFor('/api/v1/node-groups') as unknown as Record<string, unknown>[];
  return [{ ...first, id: FOLDER_ID, parent_id: null, name: `${MOCK_PREFIX}site` }] as unknown as Json;
})();

test.describe('a level too large for its nodes, none of them linked', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/topology/map': allLeftOut,
        '/api/v1/node-groups': folders,
      },
    },
  });

  // The drawing is empty, the level is not: "No nodes" beside a count of 2,500 is false.
  for (const [where, url] of [
    ['the full map', `/topology/map?group=${FOLDER_ID}`],
    ["the folder's own map", `/nodes?sel=group:${FOLDER_ID}`],
  ]) {
    test(`${where} says why nothing is drawn, not that there are no nodes`, async ({ page }) => {
      await page.goto(url);
      await expect(page.getByText('The 2500 nodes here have no link and are too many to draw.')).toBeVisible();
      // The health legend above the map counts the mock's empty tree in the same words; it is not
      // the map's answer.
      const saysEmpty = page
        .getByText(/^No nodes (on this level|in this folder)\.$/)
        .and(page.locator(':not(.nd-grp-legend) > *'));
      await expect(saysEmpty).toHaveCount(0);
    });
  }
});
