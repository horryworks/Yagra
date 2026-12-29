// SPDX-License-Identifier: AGPL-3.0-only
// Dragging boxes into place on the network map (ADR-274): boxes move only in edit mode (Inc.4), a
// dropped box is saved on the grid, the line in the top-left corner offers the way back, an access
// point can be moved on its own, and someone who may not change the monitoring cannot edit at all.
//
// Why Tier1: where a box lands is unit-tested (`placement.test.ts`). What Vitest cannot run is the
// pointer handling that tells a drag from a click and a pan, and the page that saves the result.
//
// The level is the generated `MapLevel`, patched — a hand-written one would be a second copy of the
// contract (testing.md).

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, MOCK_PREFIX, type Json } from '../support/openapi';

const FOLDER_ID = '00000000-0000-4000-8000-00000000c100';
const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const ROUTER = id(1);
const SW0 = id(10);
const SW1 = id(11);
const AP = id(20);
const PLACEMENT = '/api/v1/topology/map/placement';

/** A router with two switches, and one access point under the second. Nothing placed yet. */
function level(url: URL): Json {
  const body = defaultBodyFor('/api/v1/topology/map') as Record<string, unknown>;
  const [nodeT] = body.nodes as Record<string, unknown>[];
  const [edgeT] = body.edges as Record<string, unknown>[];
  const node = (nid: string, name: string, role: string, accessPoint: boolean) => ({
    ...nodeT,
    id: nid,
    name: `${MOCK_PREFIX}${name}`,
    state: 'ok',
    role,
    access_point: accessPoint,
    folder_path: [],
    root_cause: null,
  });
  const edge = (a: string, b: string) => ({
    ...edgeT,
    id: `node:${a}|node:${b}`,
    a: { kind: 'node', id: a },
    b: { kind: 'node', id: b },
    source: 'lldp',
    sources: ['lldp'],
    count: 1,
    members: [],
  });
  const group = url.searchParams.get('group');
  return {
    ...body,
    group: group ? { id: group, name: `${MOCK_PREFIX}site` } : null,
    overflow: false,
    nodes: [
      node(ROUTER, 'router', 'edge', false),
      node(SW0, 'sw-0', 'l2_switch', false),
      node(SW1, 'sw-1', 'l2_switch', false),
      node(AP, 'ap-0', 'access_point', true),
    ],
    edges: [edge(ROUTER, SW0), edge(ROUTER, SW1), edge(SW1, AP)],
    folders: [],
    stubs: [],
    placement: [],
  } as unknown as Json;
}

function folders(): Json {
  const [template] = defaultBodyFor('/api/v1/node-groups') as Record<string, Json>[];
  return [
    { ...template, id: FOLDER_ID, name: `${MOCK_PREFIX}site`, parent_id: null, group_type: 'generic' },
  ] as unknown as Json;
}

const overrides = {
  ...BOOTSTRAP_OVERRIDES,
  '/api/v1/topology/map': level,
  '/api/v1/node-groups': folders(),
};

/** Press the middle of `selector`, move by (dx, dy) screen pixels in steps, and let go. */
async function dragBy(page: Page, selector: string, dx: number, dy: number) {
  // A folder's map can run past the bottom of its pane, and the mouse cannot take hold of what is cut off.
  await page.locator(selector).scrollIntoViewIfNeeded();
  const box = (await page.locator(selector).boundingBox())!;
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + dx / 4, y + dy / 4, { steps: 3 });
  await page.mouse.move(x + dx, y + dy, { steps: 6 });
  await page.mouse.up();
}

/** Press Edit layout on the map inside `scope`. */
async function enterEdit(page: Page, scope = '.topomap') {
  await page.locator(scope).getByRole('button', { name: 'Edit layout' }).click();
  await expect(page.locator(scope).getByRole('button', { name: 'Done' })).toBeVisible();
}

function boxesOf(body: string | null): { box_id: string; x: number; y: number }[] {
  return (JSON.parse(body ?? '{}') as { boxes: { box_id: string; x: number; y: number }[] }).boxes;
}

test.describe('someone who may change the monitoring', () => {
  test.use({ mockConfig: { overrides } });

  test('a dropped box is saved on the grid, and Undo sends the level back as it was', async ({ page, errors }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const sw0 = `.topomap [data-box-id="node:${SW0}"]`;
    await expect(page.locator(sw0)).toBeVisible();
    await enterEdit(page);
    await expect(page.getByRole('button', { name: 'Snap' })).toHaveAttribute('aria-pressed', 'true');

    const put = page.waitForRequest((r) => r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT);
    await dragBy(page, sw0, 150, 70);
    const sent = await put;
    expect(new URL(sent.url()).searchParams.get('group')).toBe(FOLDER_ID);
    const rows = boxesOf(sent.postData());
    expect(rows.map((r) => r.box_id)).toEqual([`node:${SW0}`]);
    expect(Math.abs(rows[0].x % 24), 'x on the grid').toBe(0);
    expect(Math.abs(rows[0].y % 24), 'y on the grid').toBe(0);

    // The line is in the top-left corner, clear of the last row of the map.
    const notice = page.locator('.topomap-notice');
    await expect(notice).toContainText(`Moved ${MOCK_PREFIX}sw-0`);
    const n = (await notice.boundingBox())!;
    const pane = (await page.locator('.topomap').boundingBox())!;
    expect(n.y - pane.y).toBeLessThan(40);
    expect(n.x - pane.x).toBeLessThan(40);

    // The dragged box was not opened as a selection by the release.
    expect(new URL(page.url()).searchParams.get('sel')).toBeNull();

    const undo = page.waitForRequest((r) => r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT);
    await notice.getByRole('button', { name: 'Undo' }).click();
    expect(boxesOf((await undo).postData())).toEqual([]);

    expect(errors.uncaught).toEqual([]);
  });

  test('Undo takes the moves back one at a time, by the button and by Ctrl+Z', async ({ page, errors }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const map = page.locator('.topomap');
    const sw0 = `.topomap [data-box-id="node:${SW0}"]`;
    const router = `.topomap [data-box-id="node:${ROUTER}"]`;
    await expect(page.locator(sw0)).toBeVisible();
    await enterEdit(page);
    const undo = map.locator('.topomap-controls').getByRole('button', { name: 'Undo' });
    await expect(undo).toBeDisabled();

    const saved = async (act: () => Promise<void>) => {
      const put = page.waitForRequest((r) => r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT);
      await act();
      return boxesOf((await put).postData());
    };
    const first = await saved(() => dragBy(page, sw0, -150, 70));
    const second = await saved(() => dragBy(page, sw0, -100, 0));
    const third = await saved(() => dragBy(page, router, 0, -100));
    expect(third).toHaveLength(2);
    expect(second[0].x).toBeLessThan(first[0].x);

    // The button stays where it is, so the next press meets it again.
    const at = (await undo.boundingBox())!;
    expect(await saved(() => undo.click())).toEqual(second);
    expect((await undo.boundingBox())!.x).toBeCloseTo(at.x, 0);
    expect(await saved(() => page.keyboard.press('Control+z'))).toEqual(first);
    expect(await saved(() => undo.click())).toEqual([]);
    await expect(undo).toBeDisabled();
    expect((await undo.boundingBox())!.x).toBeCloseTo(at.x, 0);
    expect(errors.uncaught).toEqual([]);
  });

  for (const [language, width] of [['en', 1280], ['ja', 1280], ['en', 390], ['ja', 390]] as const) {
    test(`the line after a move covers no button, and no label breaks (${language}, ${width}px)`, async ({ page }) => {
      await page.setViewportSize({ width, height: 800 });
      await page.addInitScript(
        (l) => window.localStorage.setItem('yagra_prefs', JSON.stringify({ state: { language: l } })),
        language,
      );
      await page.goto(`/topology/map?group=${FOLDER_ID}`);
      await page.getByRole('button', { name: language === 'en' ? 'Edit layout' : '配置を編集' }).click();
      await dragBy(page, `.topomap [data-box-id="node:${SW0}"]`, 30, 60);
      const notice = (await page.locator('.topomap-notice').boundingBox())!;
      const buttons = page.locator('.topomap-ctl');
      await expect(buttons).toHaveCount(7);
      for (const b of await buttons.all()) {
        const r = (await b.boundingBox())!;
        const apart =
          r.x >= notice.x + notice.width || r.x + r.width <= notice.x || r.y + r.height <= notice.y || r.y >= notice.y + notice.height;
        expect(apart, `"${await b.textContent()}" is clear of the line`).toBe(true);
        const lines = await b.evaluate((el) => {
          const range = document.createRange();
          range.selectNodeContents(el);
          return range.getBoundingClientRect().height < 28;
        });
        expect(lines, `"${await b.textContent()}" is on one line`).toBe(true);
      }
    });
  }

  test('a box can be dropped left of where the computed level starts', async ({ page, errors }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const sw0 = `.topomap [data-box-id="node:${SW0}"]`;
    await expect(page.locator(sw0)).toBeVisible();
    await enterEdit(page);
    const put = page.waitForRequest((r) => r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT);
    await dragBy(page, sw0, -300, 0);
    const rows = boxesOf((await put).postData());
    expect(rows[0].x).toBeLessThan(0);
    expect(Math.abs(rows[0].x % 24), 'x on the grid').toBe(0);
    expect(errors.uncaught).toEqual([]);
  });

  test('a box nobody moved already stands on the grid', async ({ page }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const boxes = page.locator('.topomap .topomap-node:not(.topomap-ap)');
    await expect(boxes).toHaveCount(3);
    const corners = await boxes.evaluateAll((els) => els.map((el) => el.getAttribute('transform')!));
    for (const c of corners) {
      const [x, y] = /translate\((\S+), (\S+)\)/.exec(c)!.slice(1).map(Number);
      expect([x % 24, y % 24], c).toEqual([0, 0]);
    }
  });

  test('an access point moves on its own and is saved by its parent, on half a cell', async ({ page, errors }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const ap = `.topomap [data-box-id="node:${AP}"]`;
    await expect(page.locator(ap)).toBeVisible();
    await enterEdit(page);

    const put = page.waitForRequest((r) => r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT);
    await dragBy(page, ap, -120, 30);
    const rows = boxesOf((await put).postData());
    expect(rows.map((r) => r.box_id)).toEqual([`hang:node:${SW1}`]);
    expect(Math.abs(rows[0].x % 12), 'x offset on half a cell').toBe(0);
    expect(Math.abs(rows[0].y % 12), 'y offset on half a cell').toBe(0);
    expect(errors.uncaught).toEqual([]);
  });

  test("a box in a folder's map is placed the same way, and the folder stays selected", async ({ page, errors }) => {
    await page.goto(`/nodes?sel=group:${FOLDER_ID}`);
    const sw0 = `.nd-grpmap [data-box-id="node:${SW0}"]`;
    await expect(page.locator(sw0)).toBeVisible();
    await enterEdit(page, '.nd-grpmap');
    await expect(page.locator('.nd-grpmap').getByRole('button', { name: 'Snap' })).toBeVisible();

    const put = page.waitForRequest((r) => r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT);
    await dragBy(page, sw0, 150, 70);
    const sent = await put;
    expect(new URL(sent.url()).searchParams.get('group')).toBe(FOLDER_ID);
    expect(boxesOf(sent.postData()).map((r) => r.box_id)).toEqual([`node:${SW0}`]);
    await expect(page.locator('.nd-grpmap .topomap-notice')).toContainText(`Moved ${MOCK_PREFIX}sw-0`);
    // The release did not select the switch in the tree.
    expect(new URL(page.url()).searchParams.get('sel')).toBe(`group:${FOLDER_ID}`);

    // Escape leaves edit mode and nothing else: the folder stays selected.
    await page.keyboard.press('Escape');
    await expect(page.locator('.nd-grpmap').getByRole('button', { name: 'Edit layout' })).toBeVisible();
    expect(new URL(page.url()).searchParams.get('sel')).toBe(`group:${FOLDER_ID}`);
    expect(errors.uncaught).toEqual([]);
  });

  test('outside edit mode a drag on a box pans the map and saves nothing', async ({ page }) => {
    let placed = 0;
    page.on('request', (r) => {
      if (r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT) placed++;
    });
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const sw0 = `.topomap [data-box-id="node:${SW0}"]`;
    const router = `.topomap [data-box-id="node:${ROUTER}"]`;
    await expect(page.locator(sw0)).toBeVisible();
    await expect(page.getByRole('button', { name: 'Snap' })).toHaveCount(0);
    const before = (await page.locator(router).boundingBox())!;
    await dragBy(page, sw0, 150, 70);
    const after = (await page.locator(router).boundingBox())!;
    // Every box moved with the map.
    expect(Math.round(after.x - before.x)).toBe(150);
    await expect(page.locator('.topomap-notice')).toHaveCount(0);
    expect(placed).toBe(0);
  });

  test('in edit mode a click picks a box instead of opening it, and Done leaves', async ({ page }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const sw0 = page.locator(`.topomap [data-box-id="node:${SW0}"]`);
    await expect(sw0).toBeVisible();
    await enterEdit(page);
    await sw0.click();
    await expect(sw0).toHaveAttribute('aria-pressed', 'true');
    expect(new URL(page.url()).searchParams.get('sel')).toBeNull();
    await page.getByRole('button', { name: 'Done' }).click();
    await expect(page.getByRole('button', { name: 'Edit layout' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Snap' })).toHaveCount(0);
    await expect(sw0).toHaveAttribute('aria-pressed', 'false');
  });

  test('a press without a move still opens the box', async ({ page }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const sw0 = page.locator(`.topomap [data-box-id="node:${SW0}"]`);
    await expect(sw0).toBeVisible();
    await sw0.click();
    await expect.poll(() => new URL(page.url()).searchParams.get('sel')).toBe(`node:${SW0}`);
  });
});

test.describe('someone who may not change the monitoring', () => {
  const roles = (() => {
    const base = BOOTSTRAP_OVERRIDES['/api/v1/roles'] as unknown as {
      permissions: { key: string }[];
      roles: { key: string; permissions: string[] }[];
    };
    return {
      ...base,
      roles: base.roles.map((r) => ({ ...r, permissions: r.permissions.filter((p) => p !== 'manage_config') })),
    } as unknown as Json;
  })();
  test.use({ mockConfig: { overrides: { ...overrides, '/api/v1/roles': roles } } });

  test('sees no Edit layout, and a drag pans the map instead of placing anything', async ({ page }) => {
    let placed = 0;
    page.on('request', (r) => {
      if (r.method() === 'PUT' && new URL(r.url()).pathname === PLACEMENT) placed++;
    });
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const sw0 = `.topomap [data-box-id="node:${SW0}"]`;
    await expect(page.locator(sw0)).toBeVisible();
    await expect(page.getByRole('button', { name: 'Edit layout' })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Snap' })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Auto layout' })).toHaveCount(0);
    await dragBy(page, sw0, 150, 70);
    await expect(page.locator('.topomap-notice')).toHaveCount(0);
    expect(placed).toBe(0);
  });
});

test.describe('a level with a box placed left of and above the computed ones', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...overrides,
        '/api/v1/topology/map': (url: URL): Json =>
          ({
            ...(level(url) as Record<string, unknown>),
            placement: [{ box_id: `node:${SW0}`, x: -960, y: -480 }],
          }) as unknown as Json,
      },
    },
  });

  test('Fit shows every box inside the pane', async ({ page, errors }) => {
    await page.goto(`/topology/map?group=${FOLDER_ID}`);
    const boxes = page.locator('.topomap .topomap-node');
    await expect(boxes).toHaveCount(4);
    await page.locator('.topomap').getByRole('button', { name: 'Fit' }).click();
    const pane = (await page.locator('.topomap').boundingBox())!;
    for (const box of await boxes.all()) {
      const b = (await box.boundingBox())!;
      expect(b.x).toBeGreaterThanOrEqual(pane.x);
      expect(b.y).toBeGreaterThanOrEqual(pane.y);
      expect(b.x + b.width).toBeLessThanOrEqual(pane.x + pane.width);
      expect(b.y + b.height).toBeLessThanOrEqual(pane.y + pane.height);
    }
    expect(errors.uncaught).toEqual([]);
  });
});
