// SPDX-License-Identifier: AGPL-3.0-only
// A widget is in the catalog, and placing it renders something (ADR-069).
//
// This exists because the same gap has now been left open three times. ADR-046 Inc.2 and Inc.3 both
// shipped a dashboard widget and both still carry "not seen on real hardware: does it appear in the
// catalogue, and does placing it draw anything" as an outstanding item — because nothing between
// `registry.test.ts` and a person's eyes covers it. `registry.test.ts` proves the entry exists and
// that its two strings resolve in both locales; it cannot prove the component mounts, because
// Vitest runs `environment: 'node'` and never executes `.tsx`.
//
// So the assertions here are deliberately about the seam those two cannot reach:
//   1. the catalogue *renders* the entry (registry → CatalogModal → translated card), and
//   2. clicking it puts a widget on the board whose body and header actions actually mount.
//
// Since ADR-072 it also carries the other half of that seam: *which* controls a card offers depends
// on whether the board is being customized, and the type system can only police what a control is
// allowed to write, never where it is drawn. So the assertions about the ⚙ split live here.
// A widget whose component throws blanks the screen with no HTTP error at all — the `pageerror`
// channel in `support/app.ts` is the only place that surfaces, and it fails the test.

import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import type { Json } from '../support/openapi';

const NODE_ID = '00000000-0000-4000-8000-0000000000aa';

/** An empty board, so the assertions are about what this test places rather than about whatever
 *  the generated mock happened to invent for the layout document. */
const EMPTY_BOARD = { version: 3, boards: [{ id: 'b1', name: 'Board', widgets: [] }] };

/**
 * The same board at the widget's NARROWEST allowed width — 4 of 12 columns, which ADR-069 Inc.2
 * lowered it to from 6. Seeded rather than dragged: the gesture belongs to `useResizeHandle` and
 * is tested in `resize.test.ts`; what no unit test can reach is whether the card is usable there.
 *
 * 🚨 **`rowSpan: 2`, and the reason is a defect this width made visible rather than caused.**
 * uPlot's legend wraps as the card narrows, and `MetricChart`'s `MIN_PLOT_HEIGHT` floors the
 * plot's TOTAL height — the time axis comes out of that 40px, so the drawable band is whatever
 * is left. Measured at the standard height (240px), one link: **58px of plot at span 12, 33px at
 * span 6, 7px at span 4** — and with three links, **0px at span 6**, which is today's shipped
 * minimum. So the narrow step does not introduce this; it reaches it sooner. Asserting the chart
 * at the standard height would mean either pinning the defect or failing for something this
 * change did not do. At `rowSpan: 2` the plot is 265px and the card is simply correct.
 */
const NARROW_BOARD = () => ({
  version: 3,
  boards: [
    {
      id: 'b1',
      name: 'Board',
      widgets: [{ ...SEEDED_BOARD.boards[0].widgets[0], span: 4, rowSpan: 2 }],
    },
  ],
});

/** A board that already plots one link, for the assertions about the chart itself. */
const SEEDED_BOARD = {
  version: 3,
  boards: [
    {
      id: 'b1',
      name: 'Board',
      widgets: [
        {
          instanceId: 'w1',
          type: 'interface-traffic',
          span: 12,
          settings: {
            links: [{ nodeId: NODE_ID, nodeName: 'router-a', ifindex: 3, ifName: 'Gi0/3' }],
            unit: 'bps',
            rangeSecs: 3600,
          },
        },
      ],
    },
  ],
};

/** Two interfaces on the node, so "the roster relabels the link" is provable and the picker has
 *  something to offer. */
const ROSTER = [
  { ifindex: 3, if_name: 'Gi0/3', if_alias: 'uplink', stale: false },
  { ifindex: 4, if_name: 'Gi0/4', if_alias: null, stale: false },
] as unknown as Json;

/** A series covering the window the client actually asked for.
 *
 *  ⚠️ The generated mock puts its single sample at Unix second 1 — an hour of 1970, outside every
 *  requested range — so uPlot reports no data in range and the idle legend never resolves. Reading
 *  `from`/`to` off the request keeps this honest whatever the widget's default window becomes. */
function seriesBody(url: URL): Json {
  const from = Number(url.searchParams.get('from'));
  const to = Number(url.searchParams.get('to'));
  const n = 8;
  const timestamps = Array.from({ length: n }, (_, i) =>
    Math.round(from + ((to - from) * i) / (n - 1)),
  );
  const flat = (v: number) => timestamps.map(() => v);
  return {
    timestamps,
    // Deliberately unequal, and both well above 1 kbps, so the two legend readouts are distinct
    // strings and neither can be confused with the other.
    in_bps: flat(8_000_000),
    out_bps: flat(2_000_000),
    in_ucast_pps: flat(1_000),
    out_ucast_pps: flat(250),
    in_errors: flat(0),
    out_errors: flat(0),
    in_discards: flat(0),
    out_discards: flat(0),
    rx_power_dbm: flat(-5),
    tx_power_dbm: flat(-3),
  } as unknown as Json;
}

test.use({
  viewport: { width: 1440, height: 900 },
  mockConfig: {
    overrides: {
      ...BOOTSTRAP_OVERRIDES,
      '/api/v1/dashboard': () => EMPTY_BOARD,
      '/api/v1/nodes/{node_id}/interfaces': () => ROSTER,
      '/api/v1/nodes/{node_id}/interfaces/{ifindex}/series': (url: URL) => seriesBody(url),
    },
  },
});

/** The catalogue card for one widget, matched on its TITLE.
 *
 *  ⚠️ Not `hasText`. A substring match over the whole card also reads the blurb, and
 *  `aggregate-throughput`'s blurb contains the words "interface traffic" — so the loose selector
 *  silently resolved to the wrong card and the section and copy assertions below passed about a
 *  widget this file is not testing. Caught by placing it: the board grew an Aggregate throughput.
 */
function card(page: import('@playwright/test').Page, title: string) {
  return page.locator(`.catalog-item:has(.catalog-item-title:text-is("${title}"))`);
}

/** Open My Dashboard's catalogue. */
async function openCatalog(page: import('@playwright/test').Page) {
  await page.goto('/dashboard/my');
  await page.getByRole('button', { name: 'Customize' }).click();
  await page.getByRole('button', { name: 'Add widget' }).click();
  await expect(page.locator('.catalog')).toBeVisible({ timeout: 15_000 });
}

/**
 * Read one column of pixels out of the mirrored chart (ADR-128).
 *
 * Everything ADR-128 draws goes into a canvas, so no DOM assertion reaches it and
 * `scales.test.ts` — which runs a real uPlot in jsdom — reaches only the *scale*. This is the
 * only way to ask whether the draw hook ran at all.
 *
 * ⚠️ It resolves the tokens through the LIVE `getComputedStyle`, so it re-reads them per call.
 * That is what lets the same probe be pointed at a chart after a theme switch.
 */
async function probeMirror(cell: import('@playwright/test').Locator) {
  return cell.locator('canvas').first().evaluate((el) => {
    const canvas = el as HTMLCanvasElement;
    // `.u-over` is uPlot's own overlay for the plot box, so its rect IS the drawing area — the
    // alternative is re-deriving the axis width, which is the number under test.
    const over = canvas.closest('.uplot')?.querySelector('.u-over') as HTMLElement;
    const cr = canvas.getBoundingClientRect();
    const or = over.getBoundingClientRect();
    const sy = canvas.height / cr.height;
    const ctx = canvas.getContext('2d') as CanvasRenderingContext2D;

    const top = Math.round((or.top - cr.top) * sy);
    const height = Math.round(or.height * sy);
    const x = Math.round(((or.left - cr.left) + or.width / 2) * (canvas.width / cr.width));
    const column = ctx.getImageData(x, top, 1, height).data;
    const at = (row: number) => [0, 1, 2, 3].map((c) => column[row * 4 + c]);

    /** A token as the literal the canvas would have used — the same resolution the chart does. */
    const resolve = (name: string) => {
      const c = document.createElement('canvas');
      const cx = c.getContext('2d') as CanvasRenderingContext2D;
      cx.fillStyle = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
      cx.fillRect(0, 0, 1, 1);
      return [...cx.getImageData(0, 0, 1, 1).data].slice(0, 3);
    };
    const near = (row: number, rgb: number[]) =>
      Math.hypot(...rgb.map((v, i) => v - at(row)[i]));

    /** The colour most of a band is — the ground, since gridlines and series are a few rows.
     *  Several columns wide: near :00 and :30 the time axis puts a vertical gridline exactly on the
     *  middle column, and read alone that column is the grid's colour in both halves. */
    const wide = 9;
    const strip = ctx.getImageData(x - 4, top, wide, height).data;
    const ground = (from: number, to: number) => {
      const seen = new Map<string, number>();
      for (let p = from * wide; p < to * wide; p++) {
        const k = strip.slice(p * 4, p * 4 + 4).join(',');
        seen.set(k, (seen.get(k) ?? 0) + 1);
      }
      return [...seen].sort((a, b) => b[1] - a[1])[0][0].split(',').map(Number);
    };

    const mid = Math.round(height / 2);
    const rule = resolve('--text-secondary');
    const series = resolve('--series-1');
    let ruleRow = 0;
    for (let r = 1; r < height; r++) if (near(r, rule) < near(ruleRow, rule)) ruleRow = r;
    // Measured in the LOWER half, where the ground is the heavier of the two. A line painted over
    // by that ground reads ~20% darker; one drawn on top of it is the token exactly. Searching
    // the whole column instead would find the line in the UPPER half, which the 0.035 ground
    // barely touches — a difference too small for any threshold to sit inside, which is what the
    // first version of this check measured.
    // ⚠️ Which DIRECTION is down here changed with ADR-069 Inc.2 (receive now), and this check
    // does not care: the argument is about the weight of the two grounds, not about direction.
    let seriesBelow = Infinity;
    for (let r = mid + 2; r < height - 2; r++) seriesBelow = Math.min(seriesBelow, near(r, series));

    return {
      height,
      mid,
      ruleRow,
      ruleDistance: near(ruleRow, rule),
      seriesBelow,
      above: ground(4, mid - 4),
      below: ground(mid + 4, height - 4),
    };
  });
}
// The three widgets that shipped before this harness existed and each left "does it appear in the
// catalogue, and does placing it draw anything" as an outstanding manual check (ADR-046 Inc.2,
// Inc.3 and Inc.4). They are covered here rather than in three files because the seam is identical
// — and because a check nobody performed three times running is a check that wants mechanising.
//
// What is asserted is only the half a mock can answer: the card renders, and the placed widget
// mounts into a state it can reach without real hardware. The rest of each item's homework (a USG's
// `huawei_*` metrics appearing, a counter being refused a ranking) still needs a device.
const PRIOR_WIDGETS = [
  { title: 'Metric chart', section: /performance/i, placed: 'Choose a node' },
  { title: 'Top nodes by metric', section: /performance/i, placed: 'Choose a metric' },
  { title: 'Most interface discards', section: /performance/i, placed: null },
];

for (const w of PRIOR_WIDGETS) {
  test(`${w.title} is in the catalogue and mounts when placed`, async ({ page, errors }) => {
    await openCatalog(page);
    const item = card(page, w.title);
    await expect(item).toHaveCount(1);
    const section = item.locator('xpath=ancestor::div[contains(@class,"catalog-section")]');
    await expect(section.getByRole('heading')).toHaveText(w.section);

    await item.click();
    await page.locator('.modal').getByRole('button', { name: 'Done' }).click();
    const cell = page.locator('.mydash-cell').first();
    await expect(cell).toBeVisible({ timeout: 15_000 });
    // `placed` is the widget's own no-input prompt where it has one; the ranking widget just has to
    // render rows from the mocked Top-N, which `toBeVisible` above already establishes.
    if (w.placed) await expect(cell).toContainText(w.placed);
    expect(errors.uncaught, 'the widget threw while rendering').toEqual([]);
  });
}

test('the interface-traffic widget is offered in the catalogue, with real copy', async ({ page }) => {
  await openCatalog(page);

  const item = card(page, 'Interface traffic');
  await expect(item).toHaveCount(1);
  await expect(item).toBeVisible();

  // It is filed under Capacity, beside the fleet-wide throughput chart it is the per-link
  // counterpart of — a widget in the wrong section is found by nobody and reported by nothing.
  const section = item.locator('xpath=ancestor::div[contains(@class,"catalog-section")]');
  await expect(section.getByRole('heading')).toHaveText(/capacity/i);

  // The card's own copy, not a raw i18n key. `registry.test.ts` proves the two keys resolve in both
  // locales; only this proves the resolved strings are what the card puts on screen.
  const blurb = await item.locator('.catalog-item-blurb').innerText();
  expect(blurb.length).toBeGreaterThan(10);
  expect(blurb, 'raw i18n key rendered instead of copy').not.toMatch(/^registry\./);
});

test('placing it mounts a widget that says what it needs', async ({ page, errors }) => {
  await openCatalog(page);
  await card(page, 'Interface traffic').click();
  // Close the catalogue — its footer Done, not the edit bar's.
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();

  const cell = page.locator('.mydash-cell').first();
  await expect(cell).toBeVisible({ timeout: 15_000 });

  // The body mounted and is in its no-selection state. Asserting the prompt rather than merely
  // "a card exists" is what separates a mounted widget from an empty box. While customizing, the
  // choice is a button on the card (ADR-200), and it opens the same ⚙ panel the header's gear does.
  await expect(cell).toContainText('No interfaces chosen.');
  await cell.getByRole('button', { name: 'Choose interfaces' }).click();
  await expect(page.locator('.widgetframe-settings-pop')).toBeVisible();

  // Header actions only render in view mode, so leave customize first. Exactly the two view
  // controls must be there — the unit and the window. Outside Customize the ⚙ does not exist, so
  // the card names where the choice is made instead of offering a button that cannot open it.
  await page.getByRole('button', { name: 'Done' }).click();
  await expect(page.locator('.widgetframe-settings-pop')).toHaveCount(0);
  await expect(cell.locator('.iftraffic-actions select')).toHaveCount(2);
  await expect(cell).toContainText('No interfaces chosen. Set it up in Customize.');
  await expect(cell.getByRole('button', { name: 'Choose interfaces' })).toHaveCount(0);

  expect(errors.uncaught, 'the widget threw while rendering').toEqual([]);
});

// 🚨 The rule ADR-072 exists for, stated as what an operator can and cannot reach.
//
// The type system stops a subject control from *writing* through the view-mode slot; it says
// nothing about whether one is drawn. Only a browser can answer that, and only by looking at both
// modes of the same card — an absence on its own is equally consistent with the widget being
// broken, which is why every assertion below has its presence counterpart further down.
test('a card outside Customize offers no way to choose its subject', async ({ page }) => {
  await openCatalog(page);
  await card(page, 'Interface traffic').click();
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();
  await page.getByRole('button', { name: 'Done' }).click();

  const cell = page.locator('.mydash-cell').first();
  await expect(cell.locator('.iftraffic-actions select')).toHaveCount(2); // unit + window survive
  await expect(cell.locator('[aria-haspopup="dialog"]')).toHaveCount(0); // …the picker does not
  await expect(cell.locator('.widgetframe-gear')).toHaveCount(0); // and the ⚙ is Customize-only
});

test('the metric chart, whose every control is a subject, has an empty header outside Customize', async ({
  page,
}) => {
  await openCatalog(page);
  await card(page, 'Metric chart').click();
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();
  await page.getByRole('button', { name: 'Done' }).click();

  const cell = page.locator('.mydash-cell').first();
  // Node picker and metric select both gone: this widget has no window and no lens, so it is the
  // one that ends up with nothing at all in its view-mode header.
  await expect(cell.locator('.nodepick-control')).toHaveCount(0);
  await expect(cell.locator('.card-actions select')).toHaveCount(0);
});

test('Customize puts a ⚙ on the cards that have a subject, and only those', async ({ page }) => {
  await openCatalog(page);
  await card(page, 'Interface traffic').click();
  await card(page, 'Top CPU').click();
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();

  // Still in Customize. The traffic card chooses interfaces; a plain Top-N chooses nothing, and a
  // ⚙ on all 48 would read as "every card is configurable" while configuring nothing.
  const cells = page.locator('.mydash-cell');
  await expect(cells.nth(0).locator('.widgetframe-gear')).toHaveCount(1);
  await expect(cells.nth(1).locator('.widgetframe-gear')).toHaveCount(0);
  // Remove stays on both — the ⚙ is an addition, not a replacement.
  await expect(cells.nth(1).locator('.widgetframe-remove')).toHaveCount(1);
});

/** Place the traffic widget and open its ⚙ panel, staying in Customize. Returns the panel. */
async function openTrafficSettings(page: import('@playwright/test').Page) {
  await openCatalog(page);
  await card(page, 'Interface traffic').click();
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();
  await page.locator('.widgetframe-gear').first().click();
  // The popover is portalled to the body — asserting it from inside the cell would pass for the
  // wrong reason if someone "simplified" it back to an in-place absolute panel.
  const pop = page.locator('.apop.widgetframe-settings-pop');
  await expect(pop).toBeVisible({ timeout: 15_000 });
  return pop;
}

test('the link picker opens from the ⚙ and offers a node', async ({ page }) => {
  const pop = await openTrafficSettings(page);
  await expect(pop).toContainText('Nothing plotted yet.');
  // The interface select is present and refuses to be used before a node is chosen.
  await expect(pop.locator('select')).toBeDisabled();
});

// The receiving side of the three absence assertions above. Without this, "the picker is gone from
// both modes" satisfies every one of them — a split and a demolition look identical from the
// outside, and this repo has shipped a green suite over exactly that shape before.
test('an interface picked through the ⚙ is actually plotted', async ({ page, errors }) => {
  const pop = await openTrafficSettings(page);

  await pop.locator('.nodepick-trigger').click();

  // ⚠️ A popover inside a popover, and the inner one does NOT portal — `.nodepick-pop` is
  // `position: absolute` inside the panel the frame drew. That is what keeps the outer popover
  // open (its outside-click test asks whether the click landed inside its own subtree, and this
  // one does), but it also means the list is laid out against a 340px-max surface instead of the
  // page. Check it landed somewhere a person can use rather than off the right edge.
  const list = await pop.locator('.nodepick-pop').boundingBox();
  expect(list, 'the node list did not open').not.toBeNull();
  const vw = page.viewportSize()!.width;
  expect(list!.x, 'the node list opened off the left edge').toBeGreaterThanOrEqual(0);
  expect(list!.x + list!.width, 'the node list opened off the right edge').toBeLessThanOrEqual(vw);
  expect(list!.width, 'the node list is too narrow to read a node name').toBeGreaterThan(140);

  await pop.locator('.nodepick-option').first().click();
  // The roster arrives before the select can offer anything.
  await expect(pop.locator('select')).toBeEnabled({ timeout: 15_000 });
  await pop.locator('select').selectOption({ index: 1 });
  await pop.getByRole('button', { name: 'Add' }).click();

  // Chosen, and said so in the panel's own list.
  await expect(pop.locator('.iftraffic-item')).toHaveCount(1);

  // …and on the chart, once Customize is left: one link ⇒ receive + transmit + uPlot's x row.
  await page.getByRole('button', { name: 'Done' }).click();
  const cell = page.locator('.mydash-cell').first();
  await expect(cell.locator('.metricchart-fill')).toBeVisible({ timeout: 15_000 });
  await expect(cell.locator('.u-legend .u-series')).toHaveCount(3);
  expect(errors.uncaught).toEqual([]);
});

test.describe('with a link already plotted', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/dashboard': () => SEEDED_BOARD,
        '/api/v1/nodes/{node_id}/interfaces': () => ROSTER,
        '/api/v1/nodes/{node_id}/interfaces/{ifindex}/series': (url: URL) => seriesBody(url),
      },
    },
  });

  test('draws both directions and reports each as a magnitude', async ({ page, errors }) => {
    await page.goto('/dashboard/my');
    const cell = page.locator('.mydash-cell').first();
    await expect(cell.locator('.metricchart-fill')).toBeVisible({ timeout: 15_000 });

    // One link ⇒ two series, plus uPlot's x-axis row: three legend rows. Two would mean one
    // direction never made it onto the chart.
    const legend = cell.locator('.u-legend .u-series');
    await expect(legend).toHaveCount(3);

    // 🚨 The assertion this file exists for. Receive is plotted BELOW zero since ADR-069 Inc.2,
    // so its stored value is negative — and if `legendFormat` did not take the magnitude, the
    // readout would say `-8.0 Mbps`, a rate that cannot exist. Read the value cell alone: the
    // label beside it contains `router-a`, whose hyphen would make a "no minus sign" check on
    // the whole row pass or fail for reasons that have nothing to do with the sign.
    // ⚠️ Transmit is row 1 now: the legend is ordered to match the chart, top-down.
    const outValue = await legend.nth(1).locator('.u-value').innerText();
    const inValue = await legend.nth(2).locator('.u-value').innerText();
    expect(outValue).toBe('2.0 Mbps');
    expect(inValue).toBe('8.0 Mbps');
    expect(inValue, 'receive reported as a negative rate').not.toContain('-');

    // The labels came from the roster, and each names its direction — in the order the chart
    // draws them, so a legend that stopped matching the halves would show up here.
    await expect(legend.nth(1)).toContainText('router-a · Gi0/3 Out');
    await expect(legend.nth(2)).toContainText('router-a · Gi0/3 In');

    expect(errors.uncaught).toEqual([]);
  });

  // ADR-128. Everything below is painted into the canvas, so no DOM assertion can reach it and
  // `scales.test.ts` — which runs a real uPlot in jsdom — can only reach the *scale*. The draw hook
  // itself is executed by nothing else in the suite, and its likeliest failure is not a wrong
  // colour: it is the block landing after `if (!referenceLine) return`, which this widget always
  // takes. Then the axis would centre correctly and not one pixel of the overlay would exist.
  test('centres zero, rules it, and gives each half its own ground', async ({ page, errors }) => {
    await page.goto('/dashboard/my');
    const cell = page.locator('.mydash-cell').first();
    await expect(cell.locator('.metricchart-fill')).toBeVisible({ timeout: 15_000 });
    await expect(cell.locator('.u-legend .u-series')).toHaveCount(3);

    const probe = await probeMirror(cell);

    // 🚨 The headline. Receive is 8 Mbps and transmit 2 Mbps in this fixture, so before ADR-128 the
    // window auto-fitted to one direction's extent and zero sat about three quarters of the way
    // along it. The rule being at the middle is the symmetric window, measured end to end.
    // (Which half holds the 8 Mbps swapped with ADR-069 Inc.2; the symmetry does not care.)
    expect(Math.abs(probe.ruleRow - probe.mid), 'the zero rule is not at the axis midpoint').
      toBeLessThanOrEqual(3);
    // …and it really is the rule, not the nearest thing to it: a plot with no rule at all would
    // still hand back *some* closest row, which is how this check could pass over an empty canvas.
    expect(probe.ruleDistance, 'nothing at the midpoint is the rule colour').toBeLessThan(40);

    // Each half has a ground, and the two are told apart — which is the whole of option C.
    expect(probe.above[3], 'the upper half has no ground').toBeGreaterThan(0);
    expect(probe.below[3], 'the lower half has no ground').toBeGreaterThan(0);
    expect(probe.above, 'both halves painted the same ground').not.toEqual(probe.below);

    // ⚠️ And the ground went UNDERNEATH, which nothing above can see: drop the `destination-over`
    // and every other assertion here still passes. The lower half's line must be the series token
    // exactly; a ground laid on top of it shifts it about 20% toward black — the gap this sits in.
    expect(probe.seriesBelow, 'the lower half’s line is tinted — the ground is on top of it').
      toBeLessThan(25);

    expect(errors.uncaught).toEqual([]);
  });

// 🚨 Found by looking at a light-theme render, and it is NOT specific to this widget: every colour
  // on a uPlot canvas is resolved once with `getComputedStyle` and captured in the option closures,
  // so a theme switch changed nothing until the instance was rebuilt — and nothing rebuilt it. The
  // file's own header said a data tick picked the theme up; it did not, and on a 7d window that tick
  // is 15 minutes away. It was a mild wrongness while only the axis ink was stale. With ADR-128's
  // ground painted over half the plot, a dark theme's `rgba(0,0,0,0.2)` left on a light card is a
  // grey slab. Two things had to change: the chart subscribes to the theme (making the switch
  // structural), and `setTheme` stamps `<html data-theme>` itself — because a child's effect runs
  // BEFORE its parent's, so the rebuild was reading the theme the operator had just left.
  test('repaints when the theme changes, rather than keeping the one it was built in', async ({
    page,
    errors,
  }) => {
    await page.goto('/dashboard/my');
    const cell = page.locator('.mydash-cell').first();
    await expect(cell.locator('.metricchart-fill')).toBeVisible({ timeout: 15_000 });

    const canvas = cell.locator('canvas').first();
    const pixels = () => canvas.evaluate((c) => (c as HTMLCanvasElement).toDataURL());
    const dark = await pixels();

    await page.locator('.usermenu-avatar').click();
    await page.getByRole('button', { name: 'Preferences', exact: true }).click();
    await expect(page.locator('[role="dialog"]')).toBeVisible();
    await page.getByRole('radio', { name: 'Light' }).click();
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
    await page.keyboard.press('Escape');
    await expect(page.locator('[role="dialog"]')).toHaveCount(0);

    // Byte-identical means the canvas was never redrawn — the defect, exactly.
    await expect
      .poll(pixels, { message: 'the canvas kept the theme it was built in', timeout: 5_000 })
      .not.toBe(dark);

    // …and it is repainted in the RIGHT theme, not merely repainted. The probe resolves the tokens
    // live, so this compares the canvas against light's `--text-secondary`, which is the comparison
    // that failed while the rule was still drawn in dark's.
    const probe = await probeMirror(cell);
    expect(Math.abs(probe.ruleRow - probe.mid)).toBeLessThanOrEqual(3);
    expect(probe.ruleDistance, 'the zero rule is still the old theme’s colour').toBeLessThan(40);
    expect(probe.above, 'both halves painted the same ground').not.toEqual(probe.below);

    expect(errors.uncaught).toEqual([]);
  });

  test('switching to pps redraws from the packet counters without a refetch', async ({
    page,
    mock,
  }) => {
    await page.goto('/dashboard/my');
    const cell = page.locator('.mydash-cell').first();
    await expect(cell.locator('.metricchart-fill')).toBeVisible({ timeout: 15_000 });

    const seriesCalls = () =>
      mock.requests.filter((r) => /\/interfaces\/\d+\/series$/.test(r.pathname)).length;
    const before = seriesCalls();

    await cell.locator('.iftraffic-actions select').first().selectOption('pps');

    const legend = cell.locator('.u-legend .u-series');
    // Different numbers from the bps pair, so this cannot pass by drawing the same arrays under a
    // new axis label — and still magnitudes, so the mirroring survives the unit change.
    // Row 1 is transmit (the upper half), row 2 receive — the same order as the bps assertions.
    await expect(legend.nth(1).locator('.u-value')).toHaveText('250 pps');
    await expect(legend.nth(2).locator('.u-value')).toHaveText('1 kpps');

    // ADR-060 decision 5: the response carries both units, so the toggle re-reads what is already
    // in hand. A refetch here would be a regression in the dependency list, not a visible bug.
    expect(seriesCalls(), 'flipping the unit re-queried the store').toBe(before);
  });
});

// ADR-069 Inc.2 let this card be dragged down to 4 of 12 columns, where it had stopped at 6.
// The doubt that came with it was not whether the grid would do it — `.mydash-span-4` has existed
// since the board did and 29 other widgets use it — but whether THIS card is still usable there:
// its header carries a title plus two `<select>`s, and `WIDGET_RANGES` says in its own comment
// that the window list was trimmed to keep them fitting "at its narrowest allowed span", which
// this change moved under it. Neither tsc nor Vitest can answer that; only a layout engine can.
test.describe('at its narrowest width', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/dashboard': () => NARROW_BOARD(),
        '/api/v1/nodes/{node_id}/interfaces': () => ROSTER,
        '/api/v1/nodes/{node_id}/interfaces/{ifindex}/series': (url: URL) => seriesBody(url),
      },
    },
  });

  test('still draws the chart, and its header controls stay inside the card', async ({
    page,
    errors,
  }) => {
    await page.goto('/dashboard/my');
    const cell = page.locator('.mydash-cell').first();
    await expect(cell.locator('.metricchart-fill')).toBeVisible({ timeout: 15_000 });

    // The card really is at the narrow step — otherwise everything below is about a 6-wide card
    // and passes for the wrong reason.
    await expect(cell).toHaveClass(/mydash-span-4/);

    // Both directions still reach the chart…
    await expect(cell.locator('.u-legend .u-series')).toHaveCount(3);

    // …and there is somewhere to draw them. 🚨 The legend row count above is true of a card whose
    // plot has collapsed to nothing — that is exactly the state at the standard height (7px at
    // this width, see NARROW_BOARD) — so a legend check on its own reports a squashed card as a
    // healthy one. `.u-over` is uPlot's own plot box, which is the band the lines go in.
    const plot = await cell.locator('.u-over').first().boundingBox();
    expect(plot, 'the plot box has no geometry').not.toBeNull();
    expect(plot!.height, 'the plot collapsed at this width').toBeGreaterThan(100);

    const cardBox = await cell.locator('.card').first().boundingBox();
    expect(cardBox, 'the card has no box').not.toBeNull();

    // 🚨 Every header control, named individually. A bare "the card does not scroll sideways"
    // check cannot fail here: the header is a flex row, so an overflowing `<select>` is SHRUNK
    // or clipped rather than pushed past the edge — the card stays tidy and the control becomes
    // unreadable, which is the actual defect.
    const selects = cell.locator('.iftraffic-actions select');
    await expect(selects).toHaveCount(2);
    for (let i = 0; i < 2; i++) {
      const b = await selects.nth(i).boundingBox();
      expect(b, `header select ${i} has no box`).not.toBeNull();
      expect(b!.x, `header select ${i} starts left of the card`).toBeGreaterThanOrEqual(
        cardBox!.x - 1,
      );
      expect(b!.x + b!.width, `header select ${i} runs past the card`).toBeLessThanOrEqual(
        cardBox!.x + cardBox!.width + 1,
      );
      // Wide enough to read `24h` / `pps` plus the disclosure arrow. Below this the control is
      // present, inside the card, and useless — the state a containment check calls healthy.
      expect(b!.width, `header select ${i} is too narrow to read`).toBeGreaterThan(44);
    }

    // The header is one row, not two: a wrapped header eats the plot, and the wrap rule is
    // supposed to apply under the mobile shell only.
    const rows = await selects.evaluateAll((els) => new Set(els.map((e) => Math.round(e.getBoundingClientRect().top))).size);
    expect(rows, 'the header controls wrapped onto two rows').toBe(1);

    expect(errors.uncaught).toEqual([]);
  });
});

// 🚨 Layout, and specifically the kind of layout bug nothing else in this repo can see: tsc does not
// read CSS and Vitest runs with no layout engine.
//
// The add row's controls overlapped on the real deployment — `NodePicker`'s `.nodepick-control`
// carries `min-width: 180px`, which is wider than the flex track it was given, so it spilled over
// the interface select and covered the interface name. `.metricchart-actions` overrides that same
// rule for the same reason; this widget did not.
//
// ⚠️ The first version of this test asserted only that each control sat inside the PANEL, and it
// passed while the bug was on screen: the overflowing element was `.nodepick-control`, which is
// inside the panel and merely outside its own parent. A containment check that does not name the
// element that overflows is a check that cannot fail. Assert what the operator actually lost —
// the select being covered — and assert the parent/child relation directly.
test('the picker controls do not overlap each other', async ({ page }) => {
  const pop = await openTrafficSettings(page);
  const box = async (sel: string) => {
    const b = await pop.locator(sel).first().boundingBox();
    expect(b, `${sel} has no box`).not.toBeNull();
    return b!;
  };

  const panel = (await pop.boundingBox())!;
  const node = await box('.iftraffic-node');
  const control = await box('.nodepick-control');
  const select = await box('select');
  const add = await box('.btn');

  // The node picker's inner control must fit the slot it was given. This is the assertion that
  // fails when the shared `min-width: 180px` is not overridden.
  expect(
    control.x + control.width,
    'the node picker control overflows its own wrapper',
  ).toBeLessThanOrEqual(node.x + node.width + 1);

  // Nothing covers the interface select.
  //
  // ⚠️ Overlap is a two-axis question, and asserting it on x alone is wrong in a way that looks
  // right: the controls are stacked, so the select legitimately starts to the LEFT of the node
  // picker's right edge while sitting on the row below it. Test the actual rectangle intersection
  // so the assertion survives the layout being changed again.
  const overlaps = (a: typeof control, b: typeof select) =>
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
  expect(overlaps(control, select), 'the node picker covers the interface select').toBe(false);

  // And it is wide enough to show a name rather than just its caret — `GigabitEthernet0/0/1` is an
  // ordinary interface name on the devices this monitors.
  expect(select.width, 'the interface select is too narrow to read a name').toBeGreaterThan(140);

  // And everything is still inside the panel it was drawn in.
  for (const [name, b] of [['add row', await box('.iftraffic-add')], ['select', select], ['add button', add]] as const) {
    expect(b.x, `${name} starts left of the panel`).toBeGreaterThanOrEqual(panel.x - 1);
    expect(b.x + b.width, `${name} overflows the panel`).toBeLessThanOrEqual(panel.x + panel.width + 1);
  }
});

// 🚨 A card near the bottom of the board. Reported from the running deployment: the ⚙ panel opens,
// and the node list inside it runs off the bottom of the window showing two rows.
//
// Neither of the two surfaces can be scrolled to. The ⚙ panel is `position: fixed` (the shared
// popover, so a virtualized row's transform cannot re-anchor it) and the node list inside it is
// `position: absolute` against that panel — so the page scrollbar moves neither, and whatever falls
// past the fold is simply unreachable. `AnchoredPopover` flips its own panel when it does not fit;
// the list it contains had no such rule and always dropped downwards.
//
// The short viewport is the reproduction, not a shortcut: it is the same geometry as a tall board
// scrolled to its end, and it is deterministic.
test.describe('with the card near the bottom of the window', () => {
  // A fleet, not a node. The generated mock answers the picker's search with one row, and a
  // one-row list fits anywhere — the bug needs the list at its 240px cap, which is what an
  // operator with a real inventory always has.
  const FLEET = Array.from({ length: 20 }, (_, i) => ({
    id: `00000000-0000-4000-8000-0000000001${String(i).padStart(2, '0')}`,
    name: `node-${i}`,
    address: `10.0.0.${i + 1}`,
  })) as unknown as Json;

  test.use({
    viewport: { width: 1440, height: 560 },
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/dashboard': () => EMPTY_BOARD,
        '/api/v1/nodes/search': () => FLEET,
        '/api/v1/nodes/{node_id}/interfaces': () => ROSTER,
        '/api/v1/nodes/{node_id}/interfaces/{ifindex}/series': (url: URL) => seriesBody(url),
      },
    },
  });

  test('the node list inside the ⚙ panel stays on screen', async ({ page }) => {
    const pop = await openTrafficSettings(page);
    await pop.locator('.nodepick-trigger').click();

    const list = await pop.locator('.nodepick-pop').boundingBox();
    expect(list, 'the node list did not open').not.toBeNull();
    const vh = page.viewportSize()!.height;

    // Both edges, because a flip that trades the bottom for the top fixes nothing.
    expect(list!.y, 'the node list opened above the top of the window').toBeGreaterThanOrEqual(0);
    expect(
      list!.y + list!.height,
      'the node list runs off the bottom of the window',
    ).toBeLessThanOrEqual(vh);

    // And enough of it is on screen to choose from: a list clipped to a row and a half is
    // technically "within the viewport" the moment it is short enough.
    const rows = pop.locator('.nodepick-option');
    await expect(rows.first()).toBeVisible();
    const first = (await rows.first().boundingBox())!;
    const last = (await rows.last().boundingBox())!;
    expect(last.y + last.height - first.y, 'barely any of the node list is usable').toBeGreaterThan(
      60,
    );
  });
});

// Per-card names (ADR-071). The decisive assertion is that the widget TYPE survives: the name is
// drawn beside it, never instead of it, and a test that only looked for the operator's words would
// pass just as well against the replace-the-heading design this ADR started as and abandoned.
test('a placed card can be given its own name beside the type', async ({ page, errors }) => {
  await openCatalog(page);
  await card(page, 'Interface traffic').click();
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();

  const cell = page.locator('.mydash-cell').first();
  // Still in Customize, which is where the rename box lives.
  const box = cell.locator('.widgetframe-name');
  await expect(box).toBeVisible();
  await box.fill('HQ uplink');
  await box.press('Enter');

  // Leave edit mode: the box becomes text, and both halves are on screen.
  await page.getByRole('button', { name: 'Done' }).click();
  await expect(cell.locator('.widgetframe-kind')).toHaveText('Interface traffic');
  await expect(cell.locator('.widgetframe-own')).toHaveText('HQ uplink');

  // The controls that name this card announce the same line the screen shows — neither the type
  // alone (six cards would sound identical) nor the name alone (the screen shows two things).
  await page.getByRole('button', { name: 'Customize' }).click();
  await expect(
    cell.getByRole('button', { name: 'Remove Interface traffic · HQ uplink' }),
  ).toBeVisible();

  // Clearing the box is the undo: the type is left standing on its own.
  await cell.locator('.widgetframe-name').fill('');
  await cell.locator('.widgetframe-name').press('Enter');
  await page.getByRole('button', { name: 'Done' }).click();
  await expect(cell.locator('.widgetframe-kind')).toHaveText('Interface traffic');
  await expect(cell.locator('.widgetframe-own')).toHaveCount(0);

  expect(errors.uncaught).toEqual([]);
});

// The rename box must fit what is typed into it (ADR-071). It sits in `.card-title`, which is
// shrink-to-fit by default — so the box was sized to its own content and clipped a name of any
// length while several hundred pixels of the card header sat empty beside it.
test('the rename box is wide enough for a long name', async ({ page }) => {
  await openCatalog(page);
  await card(page, 'Interface traffic').click();
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();

  const name = page.locator('.mydash-cell').first().locator('.widgetframe-name');
  await expect(name).toBeVisible();
  await name.fill('Home Matsuyama Aggregation uplink');

  // The direct statement of "all of it is visible": the content is not wider than the box. Reading
  // the geometry rather than the text matters — the value is in the DOM either way, so an
  // assertion on `inputValue()` passes while the operator can only see half of it.
  const fits = await name.evaluate(
    (el: HTMLInputElement) => el.scrollWidth <= el.clientWidth + 1,
  );
  expect(fits, 'the typed name is clipped by the box').toBe(true);
});

// ── VPN sessions (ADR-136) ───────────────────────────────────────────────────
//
// Two seams, and the second is the one nothing else in this repo can reach.
//
// The first is the standard one this file exists for: the card renders from the registry and the
// placed widget mounts. The second is ADR-136 decision 3 — three vendor metrics that do NOT mean the
// same thing are plotted on one chart, and the only thing making that honest is that each number
// carries its own unit noun. `vpnSessions.test.ts` can prove every candidate *has* a unit; it
// cannot prove the noun reaches the screen, because that crosses `metricUnitSuffix`, i18n and the
// component — and Vitest never executes the `.tsx`. If the noun is dropped in rendering, a Cisco
// session count and a FortiGate user count become two bare numbers side by side, which reads as
// one measurement taken twice.

/** A second device, so the mixed-unit assertion has something to mix. */
const VPN_NODE_B = '00000000-0000-4000-8000-0000000000bb';

/** A board already plotting both devices, so the assertions are about the chart rather than about
 *  the picker. */
const VPN_BOARD = {
  version: 3,
  boards: [
    {
      id: 'b1',
      name: 'Board',
      widgets: [
        {
          instanceId: 'w1',
          type: 'vpn-sessions',
          span: 12,
          // `rowSpan: 2` for the same reason `NARROW_BOARD` gives: `MIN_PLOT_HEIGHT` floors the
          // plot's TOTAL height, and this card spends some of the standard 240px on the readings
          // strip above the chart.
          rowSpan: 2,
          settings: {
            nodes: [
              { nodeId: NODE_ID, nodeName: 'asa-tokyo' },
              { nodeId: VPN_NODE_B, nodeName: 'fgt-osaka' },
            ],
            rangeSecs: 3600,
          },
        },
      ],
    },
  ],
};

/** A node's inventory with neither VPN metric — what a switch looks like, and the state every
 *  device on a fleet with no VPN head is in. */
const NO_VPN_INVENTORY = [
  { metric: 'icmp_rtt_ms', metric_kind: 'gauge', dimension: 'none', series_count: 1, status: 'ok' },
] as unknown as Json;

/** Each device reports a different vendor's metric — which is the whole point. The generated mock
 *  invents a metric name of its own, so without this the widget correctly reports that neither
 *  device is a VPN head and the interesting half never renders. */
function vpnInventory(url: URL): Json {
  const nodeId = /\/nodes\/([^/]+)\/metrics$/.exec(url.pathname)?.[1] ?? '';
  const forti = nodeId === VPN_NODE_B;
  return [
    ...(NO_VPN_INVENTORY as unknown as Json[]),
    {
      metric: forti ? 'fortinet_sslvpn_users' : 'cisco_ra_sessions',
      metric_kind: 'gauge',
      // FortiGate's is a per-VDOM table, so it collapses with `agg=max`; the Cisco one is a plain
      // scalar. Both shapes go through the widget here rather than only the easy one.
      dimension: forti ? 'entity' : 'none',
      series_count: 1,
      status: 'ok',
    },
  ] as unknown as Json;
}

/** A series covering the window the client actually asked for, ending on a value distinct per
 *  device — so "148" and "74" can only have come from the right node's response. */
function vpnRange(url: URL): Json {
  const m = /\/nodes\/([^/]+)\/metrics\/([^/]+)\/range$/.exec(url.pathname);
  const nodeId = m?.[1] ?? '';
  const from = Number(url.searchParams.get('from'));
  const to = Number(url.searchParams.get('to'));
  const n = 8;
  const last = nodeId === VPN_NODE_B ? 74 : 148;
  return {
    metric: m?.[2] ?? '',
    node_id: nodeId,
    points: Array.from({ length: n }, (_, i) => ({
      t: Math.round(from + ((to - from) * i) / (n - 1)),
      // The final sample differs from the rest, so the headline is provably the LAST point rather
      // than the first one the reader happened to reach.
      v: i === n - 1 ? last : last - 20,
    })),
  } as unknown as Json;
}

test.describe('VPN sessions, on devices that report one', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/dashboard': () => VPN_BOARD,
        '/api/v1/nodes/{node_id}/metrics': (url: URL) => vpnInventory(url),
        '/api/v1/nodes/{node_id}/metrics/{metric}/range': (url: URL) => vpnRange(url),
      },
    },
  });

  test('shows each device its own count and unit, and draws both lines', async ({
    page,
    errors,
  }) => {
    await page.goto('/dashboard/my');
    const cell = page.locator('.mydash-cell').first();
    const chips = cell.locator('.vpnsess-chip');
    await expect(chips).toHaveCount(2, { timeout: 15_000 });

    // 🚨 The assertion ADR-136 decision 3 turns on. Both halves matter: the number proves the right
    // node's series was read, and the noun proves the unit survived `metricUnitSuffix` → i18n →
    // render. Two bare numbers here would be a plausible, wrong card — "148 and 74 of the same
    // thing" — and nothing else in the repo looks at this.
    await expect(chips.nth(0)).toContainText('asa-tokyo');
    await expect(chips.nth(0)).toContainText('148');
    await expect(chips.nth(1)).toContainText('fgt-osaka');
    await expect(chips.nth(1)).toContainText('74');

    // 🚨 The unit is asserted on its own element, EXACTLY, and the first version of this test was
    // wrong in a way worth keeping: it read `toContainText('sessions')` over the whole chip. Broken
    // deliberately — rendering `r.metric` where the unit belongs — that version stayed green,
    // because `cisco_ra_sessions` contains "sessions" and `fortinet_sslvpn_users` contains "users".
    // A substring of the metric name is exactly what a dropped unit would leave behind, so the
    // loose assertion could not see the only failure it existed for.
    await expect(chips.nth(0).locator('.vpnsess-chip-unit')).toHaveText('sessions');
    await expect(chips.nth(1).locator('.vpnsess-chip-unit')).toHaveText('users');

    // One line per device: uPlot's legend carries the x series plus one row per plotted series.
    await expect(cell.locator('.u-legend .u-series')).toHaveCount(3);

    // …and there is somewhere to draw them. The legend row count above is equally true of a card
    // whose plot has collapsed to nothing, which is the failure the readings strip makes newly
    // possible by taking height off the chart.
    const plot = await cell.locator('.u-over').first().boundingBox();
    expect(plot, 'the plot box has no geometry').not.toBeNull();
    expect(plot!.height, 'the plot collapsed under the readings strip').toBeGreaterThan(100);

    expect(errors.uncaught, 'the widget threw while rendering').toEqual([]);
  });
});

test.describe('VPN sessions, on devices that report none', () => {
  test.use({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        '/api/v1/dashboard': () => VPN_BOARD,
        '/api/v1/nodes/{node_id}/metrics': () => NO_VPN_INVENTORY,
        '/api/v1/nodes/{node_id}/metrics/{metric}/range': (url: URL) => vpnRange(url),
      },
    },
  });

  test('names the devices rather than drawing an empty chart', async ({ page, errors }) => {
    await page.goto('/dashboard/my');
    const cell = page.locator('.mydash-cell').first();
    await expect(cell).toContainText('Reports no VPN session count', { timeout: 15_000 });

    // Both devices are named. A sentence that mentions one of two is worse than none: it reads as
    // "the other one is fine".
    await expect(cell).toContainText('asa-tokyo');
    await expect(cell).toContainText('fgt-osaka');

    // And nothing is drawn — a chart with no lines under that sentence would invite the operator
    // to read the flat nothing as "zero sessions".
    await expect(cell.locator('.u-legend')).toHaveCount(0);
    await expect(cell.locator('.vpnsess-chip')).toHaveCount(0);

    expect(errors.uncaught, 'the widget threw while rendering').toEqual([]);
  });
});

test('the VPN-sessions widget is in the catalogue and mounts when placed', async ({
  page,
  errors,
}) => {
  await openCatalog(page);

  const item = card(page, 'VPN sessions');
  await expect(item).toHaveCount(1);

  // Filed with the other inventory-driven widgets rather than under Capacity — a widget in the
  // wrong section is found by nobody and reported by nothing.
  const section = item.locator('xpath=ancestor::div[contains(@class,"catalog-section")]');
  await expect(section.getByRole('heading')).toHaveText(/performance/i);

  // The card's own copy, not a raw i18n key.
  const blurb = await item.locator('.catalog-item-blurb').innerText();
  expect(blurb.length).toBeGreaterThan(10);
  expect(blurb, 'raw i18n key rendered instead of copy').not.toMatch(/^registry\./);

  await item.click();
  await page.locator('.modal').getByRole('button', { name: 'Done' }).click();
  const cell = page.locator('.mydash-cell').first();
  await expect(cell).toBeVisible({ timeout: 15_000 });

  // Mounted and in its no-selection state, with the choice offered as a button while customizing
  // (ADR-200).
  await expect(cell).toContainText('No VPN devices chosen.');
  await expect(cell.getByRole('button', { name: 'Choose devices' })).toHaveCount(1);

  // The ⚙ is offered while customizing: the device list is the subject, so that is where it goes.
  await expect(cell.locator('.widgetframe-gear')).toHaveCount(1);

  // Header actions only render in view mode. Exactly one view control — the window. A second one
  // here would mean a subject control had been drawn in the header, which is the thing ADR-072
  // forbids and the type system cannot see.
  await page.getByRole('button', { name: 'Done' }).click();
  await expect(cell.locator('.vpnsess-actions select')).toHaveCount(1);
  await expect(cell.locator('.widgetframe-gear')).toHaveCount(0);

  expect(errors.uncaught, 'the widget threw while rendering').toEqual([]);
});
