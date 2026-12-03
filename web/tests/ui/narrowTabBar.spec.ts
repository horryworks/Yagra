// SPDX-License-Identifier: AGPL-3.0-only
// ADR-272 Inc.2: on a narrow pane nothing in a header row may be painted over something else in
// it. Before, the node detail's time range sat on top of the last tabs (a press on "Events" hit
// "90d"), and the inventory pane's buttons sat on top of its heading. Each check asks the browser
// what a press at the centre of the element would hit, which is what an operator would get.

import type { Locator, Page } from '@playwright/test';
import { expect, test } from '../support/app';

const NODE_ID = '00000000-0000-4000-8000-000000000001';

/** Whether a press at the centre of `el` lands on `el` itself (or something inside it). */
async function hitsItself(el: Locator): Promise<boolean> {
  return el.evaluate((node) => {
    const r = node.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return hit !== null && node.contains(hit);
  });
}

async function expectEveryTabPressable(page: Page) {
  const tabs = page.locator('.ui-tabs-list .ui-tab');
  const count = await tabs.count();
  // The walk saw something: a node has at least Overview, Interfaces, Events and Alerts.
  expect(count).toBeGreaterThanOrEqual(4);
  for (let i = 0; i < count; i++) {
    const tab = tabs.nth(i);
    await tab.scrollIntoViewIfNeeded();
    expect(await hitsItself(tab), `tab ${await tab.innerText()}`).toBe(true);
  }
  const range = page.locator('.ui-tabs-end').getByRole('group', { name: 'Time range' });
  for (const name of ['1h', '90d']) {
    expect(await hitsItself(range.getByRole('button', { name, exact: true }))).toBe(true);
  }
}

for (const width of [780, 900]) {
  test(`at ${width}px the node detail's tabs and time range do not overlap`, async ({ page }) => {
    await page.setViewportSize({ width, height: 800 });
    await page.goto(`/nodes/${NODE_ID}?tab=overview`);
    await expect(page.locator('.ui-tabs-end')).toBeVisible({ timeout: 15_000 });
    await expectEveryTabPressable(page);
  });
}

test('in the All nodes split the detail tabs and time range do not overlap', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto(`/nodes?sel=node:${NODE_ID}`);
  await expect(page.locator('.ui-tabs-end')).toBeVisible({ timeout: 15_000 });
  await expectEveryTabPressable(page);
});

test('at 900px the inventory heading is not covered by its buttons', async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 800 });
  await page.goto('/nodes');
  const heading = page.locator('.nodes-pane-head .ui-section-title');
  await expect(heading).toBeVisible({ timeout: 15_000 });
  expect(await hitsItself(heading)).toBe(true);
  // Every button sits whole inside the head: wrapped below the heading, none is pushed past an edge.
  const head = (await page.locator('.nodes-pane-head').boundingBox())!;
  const buttons = await page.locator('.nodes-pane-tools button').all();
  expect(buttons.length).toBeGreaterThanOrEqual(3);
  for (const btn of buttons) {
    expect(await hitsItself(btn)).toBe(true);
    const box = (await btn.boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(head.x);
    expect(box.x + box.width).toBeLessThanOrEqual(head.x + head.width);
  }
});

// ADR-272 Inc.2 decision 3: a row wider than its pane also moves by a mouse drag and by the arrow
// keys on a focused tab. The pane is narrowed until the mock's tabs overflow.
test('a tab row wider than its pane moves by dragging and by the arrow keys', async ({ page }) => {
  await page.setViewportSize({ width: 780, height: 800 });
  await page.goto(`/nodes/${NODE_ID}?tab=overview`);
  const list = page.locator('.ui-tabs-list');
  await expect(list).toBeVisible({ timeout: 15_000 });
  await list.evaluate((el) => {
    el.style.maxWidth = '220px';
  });
  const scroll = () => list.evaluate((el) => el.scrollLeft);
  const overflow = await list.evaluate((el) => el.scrollWidth - el.clientWidth);
  expect(overflow, 'the row overflows, or nothing here could move').toBeGreaterThan(40);

  // Drag left: the row follows the pointer, and the release opens no tab.
  const box = (await list.boundingBox())!;
  const y = box.y + box.height / 2;
  await page.mouse.move(box.x + box.width - 10, y);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 60, y, { steps: 5 });
  await page.mouse.up();
  expect(await scroll()).toBeGreaterThan(30);
  await expect(page).toHaveURL(/tab=overview/);
  await expect(list.locator('.ui-tab.active')).toHaveText(/Overview/);

  // A press without moving is still a click.
  await list.evaluate((el) => {
    el.scrollLeft = 0;
  });
  await list.getByRole('tab', { name: /Interfaces/ }).click();
  await expect(page).toHaveURL(/tab=interfaces/);

  // Arrow keys: End reaches the last tab and brings it into view; → there stays put; ← steps back.
  const tabs = list.getByRole('tab');
  const last = tabs.last();
  await tabs.first().focus();
  await page.keyboard.press('End');
  await expect(last).toBeFocused();
  expect(await scroll()).toBeGreaterThan(30);
  const lastBox = (await last.boundingBox())!;
  const listBox = (await list.boundingBox())!;
  expect(lastBox.x + lastBox.width).toBeLessThanOrEqual(listBox.x + listBox.width + 1);
  await page.keyboard.press('ArrowRight');
  await expect(last).toBeFocused();
  await page.keyboard.press('ArrowLeft');
  await expect(tabs.nth((await tabs.count()) - 2)).toBeFocused();
  await page.keyboard.press('Home');
  await expect(tabs.first()).toBeFocused();
  expect(await scroll()).toBe(0);
  // Moving focus opens nothing.
  await expect(page).toHaveURL(/tab=interfaces/);
});
