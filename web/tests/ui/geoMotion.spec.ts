// SPDX-License-Identifier: AGPL-3.0-only
// The Geo map moves smoothly and is there before its data (ADR-293).
//
// Why Tier1: the arithmetic of a move is unit-tested (`geoMotion.test.ts`). What Vitest cannot run
// is the page applying it frame by frame: the world moved as one picture and not redrawn, the pins
// kept on their sites by a different layer, and the map drawn while the server has not answered.
//
// Every body is the generated one, patched (testing.md).

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import { defaultBodyFor, MOCK_PREFIX, type Json } from '../support/openapi';

const SITE = '00000000-0000-4000-8000-000000000001';
const LAT = 35.68;
const LON = 139.76;

function folders(): Json {
  const [t] = defaultBodyFor('/api/v1/node-groups') as Record<string, Json>[];
  return [
    {
      ...t,
      id: SITE,
      name: `${MOCK_PREFIX}site-tokyo`,
      parent_id: null,
      origin: null,
      latitude: LAT,
      longitude: LON,
      geo_group: SITE,
    },
  ] as unknown as Json;
}

function summary(): Json {
  const none = { critical: 0, maintenance: 0, ok: 0, unknown: 0, unreachable: 0, warning: 0 };
  return { groups: { [SITE]: { ...none, ok: 3 } } } as unknown as Json;
}

test.use({
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/node-groups': folders(),
      '/api/v1/fleet/group-summary': summary(),
    },
  },
});

interface Frame {
  /** The width of the world on screen. */
  world: number;
  /** The transform the paths are drawn with: it changes only when they are redrawn. */
  drawn: string;
  /** How far the pin is from where its site is on the drawn world. */
  off: number;
}

/** Record every frame for `ms`, starting now. The caller moves the map meanwhile. */
function record(page: Page, ms: number): Promise<Frame[]> {
  return page.evaluate(
    ({ ms, lat, lon }) =>
      new Promise<Frame[]>((resolve) => {
        const frames: Frame[] = [];
        const end = performance.now() + ms;
        const look = () => {
          const ocean = document.querySelector('.geopage-ocean')!.getBoundingClientRect();
          const pin = document
            .querySelector('[data-testid="geo-map-pin"] .geopage-pin-dot')!
            .getBoundingClientRect();
          const dx = pin.x + pin.width / 2 - (ocean.x + ((lon + 180) / 360) * ocean.width);
          const dy = pin.y + pin.height / 2 - (ocean.y + ((90 - lat) / 180) * ocean.height);
          frames.push({
            world: ocean.width,
            drawn: document.querySelector('.geopage-world > g')!.getAttribute('transform')!,
            // Either copy of the world will do.
            off: Math.hypot(dx - Math.round(dx / ocean.width) * ocean.width, dy),
          });
          if (performance.now() < end) requestAnimationFrame(look);
          else resolve(frames);
        };
        requestAnimationFrame(look);
      }),
    { ms, lat: LAT, lon: LON },
  );
}

test('a wheel zoom runs through the sizes between, and is redrawn once it rests', async ({
  page,
  errors,
}) => {
  await page.goto('/topology/geo');
  await expect(page.getByTestId('geo-map-pin')).toHaveCount(1);
  const pane = (await page.locator('.geopage-map').boundingBox())!;
  await page.mouse.move(pane.x + pane.width / 3, pane.y + pane.height / 3);

  const recording = record(page, 1500);
  for (let i = 0; i < 3; i++) await page.mouse.wheel(0, -100);
  const frames = await recording;

  const first = frames[0];
  const last = frames[frames.length - 1];
  expect(last.world / first.world, 'three notches').toBeCloseTo(1.15 ** 3, 2);
  const sizes = new Set(frames.map((f) => Math.round(f.world)));
  expect(sizes.size, 'the zoom jumped instead of running through').toBeGreaterThan(4);
  for (let i = 1; i < frames.length; i++) {
    expect(frames[i].world, 'the zoom went backwards').toBeGreaterThanOrEqual(frames[i - 1].world - 0.5);
  }
  expect(new Set(frames.map((f) => f.drawn)).size, 'the paths were redrawn while moving').toBe(2);
  expect(Math.max(...frames.map((f) => f.off)), 'the pin left its site').toBeLessThan(1.5);
  // At rest the picture is the drawn one, not a stretched one.
  const rest = await page
    .locator('.geopage-world')
    .evaluate((el) => new DOMMatrix(getComputedStyle(el).transform));
  expect(rest.a).toBeCloseTo(1, 6);
  expect(rest.e).toBeCloseTo(0, 3);

  expect(errors.uncaught).toEqual([]);
  expect(errors.logged).toEqual([]);
});

test('while zooming out, the backdrop fills what the picture leaves bare', async ({ page, errors }) => {
  await page.goto('/topology/geo');
  await expect(page.getByTestId('geo-map-pin')).toHaveCount(1);
  const filled = () =>
    page.locator('.geopage-backdrop').evaluate((el) => {
      const c = el as HTMLCanvasElement;
      const data = c.getContext('2d')!.getImageData(0, 0, c.width, c.height).data;
      let bare = 0;
      for (let i = 3; i < data.length; i += 4) if (data[i] === 0) bare++;
      return { bare: bare / (c.width * c.height), wide: c.width };
    });
  await page.getByRole('button', { name: 'Zoom out' }).click();
  // The bitmap is painted when the browser is idle; the next move shows it.
  await expect
    .poll(async () => {
      await page.getByRole('button', { name: 'Zoom out' }).click();
      return (await filled()).bare;
    })
    .toBeLessThan(0.01);
  const pane = (await page.locator('.geopage-map').boundingBox())!;
  expect((await filled()).wide).toBeGreaterThan(pane.width - 4);

  expect(errors.uncaught).toEqual([]);
  expect(errors.logged).toEqual([]);
});

test('the map is there before the server answers, and its pins wait', async ({ page, errors }) => {
  let release: () => void = () => undefined;
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route('**/api/v1/fleet/group-summary', async (route) => {
    await held;
    await route.fallback();
  });
  await page.goto('/topology/geo');
  await expect(page.locator('.geopage-ocean')).toBeVisible();
  await expect(page.locator('.geopage-loading')).toBeVisible();
  // Not a hollow ring: without its tally a site would read as one with no nodes.
  await expect(page.getByTestId('geo-map-pin')).toHaveCount(0);
  await expect(page.locator('.geopage-swatch-empty'), 'a state no pin shows yet').toHaveCount(0);
  release();
  await expect(page.getByTestId('geo-map-pin')).toHaveCount(1);
  await expect(page.locator('.geopage-loading')).toHaveCount(0);

  expect(errors.uncaught).toEqual([]);
  expect(errors.logged).toEqual([]);
});

test.describe('opened at the account’s place', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/node-groups': folders(),
        '/api/v1/fleet/group-summary': summary(),
        '/api/v1/preferences': { geoMapPlace: { lon: 139.8, lat: 35.5, zoom: 8 } } as unknown as Json,
      },
    },
  });

  test('a folder read leaves the map where a resize held it', async ({ page, errors }) => {
    await page.goto('/topology/geo');
    await expect(page.getByTestId('geo-map-pin')).toHaveCount(1);
    const drawn = () => page.locator('.geopage-world > g').getAttribute('transform');
    const placed = await drawn();
    const wide = page.viewportSize()!;
    await page.setViewportSize({ width: wide.width - 300, height: wide.height });
    await page.waitForTimeout(500);
    const held = await drawn();
    const pin = (await page.getByTestId('geo-map-pin').boundingBox())!;

    // The poll reads again at once when the tab is shown, which spares the test its 15 seconds.
    const read = page.waitForResponse((r) => r.url().includes('/api/v1/node-groups'));
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await (await read).finished();
    await page.waitForTimeout(500);
    expect(placed).not.toBeNull();
    expect(await drawn(), 'the map moved on its own').toBe(held);
    const after = (await page.getByTestId('geo-map-pin').boundingBox())!;
    expect(after.x).toBeCloseTo(pin.x, 0);

    expect(errors.uncaught).toEqual([]);
    expect(errors.logged).toEqual([]);
  });
});

// The redraw at rest regroups the pins. Done on release it took the marker away between the press
// and its click, and the press did nothing (caught by `geoCluster.spec.ts` while this was built).
test('a pin pressed while the map is still zooming opens its bubble', async ({ page, errors }) => {
  await page.goto('/topology/geo');
  const pin = page.getByTestId('geo-map-pin');
  await expect(pin).toHaveCount(1);
  const at = (await pin.boundingBox())!;
  await page.mouse.move(at.x + at.width / 2, at.y + at.height / 2);
  await page.mouse.wheel(0, -400);
  await page.mouse.down();
  const held = await page.locator('.geopage-world > g').getAttribute('transform');
  await page.waitForTimeout(400);
  expect(
    await page.locator('.geopage-world > g').getAttribute('transform'),
    'redrawn under the press',
  ).toBe(held);
  await page.mouse.up();
  await expect(page.getByRole('dialog', { name: `${MOCK_PREFIX}site-tokyo` })).toBeVisible();

  expect(errors.uncaught).toEqual([]);
  expect(errors.logged).toEqual([]);
});

test('with reduced motion the zoom is one step', async ({ page, errors }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.goto('/topology/geo');
  await expect(page.getByTestId('geo-map-pin')).toHaveCount(1);
  const recording = record(page, 800);
  await page.getByRole('button', { name: 'Zoom in' }).click();
  const frames = await recording;
  expect(new Set(frames.map((f) => Math.round(f.world))).size).toBe(2);

  expect(errors.uncaught).toEqual([]);
  expect(errors.logged).toEqual([]);
});

test('the scale bar sits in the bottom right corner and follows the zoom', async ({ page }) => {
  await page.goto('/topology/geo');
  await expect(page.getByTestId('geo-map-pin')).toHaveCount(1);
  const pane = (await page.locator('.geopage-map').boundingBox())!;
  const bar = page.locator('.geopage-scale > div');
  const km = async () => Number((await bar.textContent())!.replace(/[^0-9]/g, ''));
  await expect(bar).toHaveText(/^[125][0,]* km$/);
  const before = await km();
  for (let i = 0; i < 6; i++) await page.getByRole('button', { name: 'Zoom out' }).click();
  await expect.poll(km).toBeGreaterThan(before);

  // As long as it says, measured on the world drawn behind it: 360 degrees at the middle's latitude.
  await page.waitForTimeout(600);
  const world = (await page.locator('.geopage-ocean').first().boundingBox())!;
  const lat = 90 - ((pane.y + pane.height / 2 - world.y) / world.height) * 180;
  const kmPerPx = (40030 * Math.cos((lat * Math.PI) / 180)) / world.width;
  const box = (await bar.boundingBox())!;
  expect((box.width * kmPerPx) / (await km())).toBeCloseTo(1, 1);

  const frame = (await page.locator('.geopage-scale').boundingBox())!;
  expect(pane.x + pane.width - (frame.x + frame.width)).toBeLessThan(12);
  expect(pane.y + pane.height - (frame.y + frame.height)).toBeLessThan(12);
});
