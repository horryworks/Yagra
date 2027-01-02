// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Support, from the first question to the request that was sent (ADR-297, ADR-300).
//
// Why a browser: what the page does between pressing the button and the file being there - the
// poll, the stop, the way back with the form still filled in - is state across requests in a
// `.tsx`, which Vitest does not load.

import type { Page } from '@playwright/test';
import { expect, test } from '../support/app';
import { BOOTSTRAP_OVERRIDES } from '../support/bootstrap';
import type { Override } from '../support/mockApi';
import { defaultBodyFor } from '../support/openapi';

const PATH = '/settings/support-bundle';
const FILES = '/api/v1/system/support-files';
const ONE = `${FILES}/{id}`;

const making = {
  id: '00000000-0000-4000-8000-0000000000aa',
  receipt: '7K3F-9Q2M',
  kind: 'problem',
  state: 'making',
  downloaded: false,
  step: 'poller_logs',
  contents: [],
  notices: [],
};
const ready = {
  ...making,
  state: 'ready',
  step: null,
  filename: 'yagra-report-20260101-7K3F-9Q2M.tar.gz',
  bytes: 1_234_567,
  contents: [
    { path: 'report.json', section: 'input', bytes: 300 },
    { path: 'alerts/active.json', section: 'alerts', bytes: 2_000 },
    { path: 'config/bundle.json', section: 'config', bytes: 90_000 },
    { path: 'health/hosts.json', section: 'yagra', bytes: 4_000 },
    { path: 'logs/remote/yagra-poller-site-b.2026-01-01-10.log', section: 'logs', bytes: 700_000 },
  ],
  notices: [{ kind: 'poller_silent', subject: 'poller-site-a' }],
};

const topic = (page: Page, name: string) =>
  page.getByLabel(/^What can we help with/).selectOption({ label: name });
const make = (page: Page) => page.getByRole('button', { name: 'Create the support bundle and continue' });
const next = (page: Page) => page.getByRole('button', { name: 'Download the support bundle and continue' });

async function send(page: Page) {
  await page.goto(PATH);
  await topic(page, 'Something is wrong');
  await page.getByLabel(/^What is wrong/).selectOption({ label: 'Alerts and notifications' });
  await page.getByLabel(/^Where/).selectOption({ label: 'All of Yagra' });
  await page.getByLabel(/What happened/).fill('sw-01 came back, but its alert stays open');
  // An empty box steps to now, which is never in the future.
  await page.getByLabel('When the problem began', { exact: true }).press('ArrowUp');
  await page.getByLabel('When the problem began time, hour').press('ArrowUp');
  await make(page).click();
}

test('each answer brings the next question, and only where it is asked', async ({ page }) => {
  await page.goto(PATH);
  await expect(make(page)).toHaveCount(0);
  await topic(page, 'Something is wrong');
  await page.getByLabel(/^What is wrong/).selectOption({ label: 'Upgrade' });
  await expect(page.getByLabel(/^Where/)).toHaveCount(0);
  await expect(make(page)).toBeVisible();
  await page.getByLabel(/^What is wrong/).selectOption({ label: 'Values and graphs' });
  await expect(make(page)).toHaveCount(0);
  await page.getByLabel(/^Where/).selectOption({ label: 'One node' });
  await expect(page.locator('.nodepick-trigger')).toBeVisible();
  await expect(make(page)).toHaveCount(0);
});

test('a question goes to GitHub, filled in, and nothing goes to core', async ({ page, mock, context }) => {
  await context.route('https://github.com/**', (r) => r.fulfill({ body: 'github' }));
  await page.goto(PATH);
  await topic(page, 'I have a question');
  await expect(page.getByRole('link', { name: /See everyone's questions/ })).toHaveAttribute('href', /label%3Aquestion/);
  const post = page.getByRole('button', { name: 'Post on GitHub (account required)' });
  await post.click();
  await expect(page.getByText('Fill this in')).toBeVisible();
  await page.getByLabel(/^Your question/).fill('x'.repeat(9000));
  await post.click();
  await expect(page.getByText(/too long to hand to GitHub/)).toBeVisible();
  await page.getByLabel(/^Your question/).fill('Does a node in maintenance count?');
  const opened = context.waitForEvent('page');
  await post.click();
  const at = new URL((await opened).url());
  expect(at.pathname).toBe('/horryworks/Yagra/issues/new');
  expect(at.searchParams.get('question')).toBe('Does a node in maintenance count?');
  expect(mock.served.filter((r) => r.startsWith(`POST ${FILES}`))).toEqual([]);
});

test('an empty form names what is missing and asks core for nothing', async ({ page, mock }) => {
  await page.goto(PATH);
  await topic(page, 'Something is wrong');
  await page.getByLabel(/^What is wrong/).selectOption({ label: 'Upgrade' });
  await make(page).click();
  await expect(page.getByText('Say what happened')).toBeVisible();
  await expect(page.getByText('Enter a date and a time')).toBeVisible();
  expect(mock.served).not.toContain(`POST ${FILES}`);
});

test('a node opened from its own page is already chosen', async ({ page }) => {
  await page.goto(`${PATH}?node=00000000-0000-4000-8000-000000000001`);
  await topic(page, 'Something is wrong');
  await page.getByLabel(/^What is wrong/).selectOption({ label: 'Alerts and notifications' });
  await expect(page.getByLabel(/^Where/)).toHaveValue('node');
  await expect(page.locator('.nodepick-clear')).toBeVisible();
  await expect(make(page)).toBeVisible();
});

test.describe('while the file is being made', () => {
  test.use({
    mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, [FILES]: making, [ONE]: making } },
  });

  test('it says where the work is, and Stop gives the form back', async ({ page, mock }) => {
    await send(page);
    await expect(page.getByText("Waiting for the pollers' logs…")).toBeVisible();
    await expect(page.getByLabel(/What happened/)).toBeDisabled();
    // Every control looks switched off, the ones drawn as a frame round a box included.
    await expect(page.locator('.sup-fields .wt-box').first()).toHaveCSS('opacity', '0.5');
    await page.getByRole('button', { name: 'Stop' }).click();
    await expect(page.getByLabel(/What happened/)).toHaveValue(/sw-01/);
    await expect(page.getByLabel(/What happened/)).toBeEnabled();
    await expect.poll(() => mock.served).toContain(`DELETE ${FILES}/${making.id}`);
  });
});

test.describe('when the file is there', () => {
  test.use({
    mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, [FILES]: making, [ONE]: ready } },
  });

  test('it lists what is inside, says what is missing, and goes back to the filled form', async ({
    page,
  }) => {
    await send(page);
    await expect(page.getByText('7K3F-9Q2M', { exact: true })).toBeVisible();
    await expect(page.getByText(/log of poller-site-a is missing/)).toBeVisible();
    const logs = page.locator('.sup-row').filter({ hasText: 'Logs' });
    await expect(logs.getByText('Names and IP addresses')).toBeVisible();
    // One line high: an icon with no size of its own once filled the whole card.
    expect((await logs.locator('summary').boundingBox())!.height).toBeLessThan(50);
    await logs.locator('summary').click();
    await expect(logs.getByText('yagra-poller-site-b.2026-01-01-10.log')).toBeVisible();
    await page.getByRole('button', { name: 'Back to the form' }).click();
    await expect(page.getByLabel(/What happened/)).toHaveValue(/sw-01/);
  });
});

test.describe('sending the file', () => {
  const text = {
    title: 'sw-01 came back',
    body: 'sw-01 came back\nbut its alert stays open',
    facts: [{ name: 'Yagra', value: '1.0.0' }],
  };
  const state = (send: { state: string; failure?: string } | null) => ({
    ...ready,
    text,
    send: send && { state: send.state, failure: send.failure ?? null },
  });
  const failed = { ...state({ state: 'failed', failure: 'unreachable' }), downloaded: true };
  const config = (one: Override, start: Override, can = true) => ({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        [FILES]: making,
        [ONE]: one,
        [`${ONE}/send`]: start,
        '/api/v1/system/support-requests': { can_send: can, items: [] },
      },
    },
  });
  const press = (page: Page) => page.getByRole('button', { name: 'Agree and send' });
  const agree = async (page: Page) => {
    await page.getByLabel(/^I have checked the contents/).check();
    await page.getByLabel(/^The developers accept no liability/).check();
  };

  test.describe('that does not arrive', () => {
    test.use(config(state(null), failed));

    test('waits for the download and both agreements, publishes what was rewritten, and can be tried again', async ({
      page,
    }) => {
      await send(page);
      const step = page.locator('.ui-stepbar [aria-current=step]');
      await expect(step).toContainText('Check the contents');
      await expect(press(page)).toHaveCount(0);
      const saved = page.waitForEvent('download');
      await next(page).click();
      await saved;
      await expect(next(page)).toHaveCount(0);
      await expect(step).toContainText('Send');

      await page.getByLabel('Contact email (optional)').fill('nobody');
      await press(page).click();
      await expect(page.getByText('Enter an email address')).toBeVisible();
      await expect(page.getByText('It cannot be sent unchecked')).toBeVisible();
      await expect(page.getByText('It cannot be sent without agreeing')).toBeVisible();
      await page.getByLabel('Contact email (optional)').fill('user@example.com');
      await agree(page);

      await expect(page.locator('.sup-published')).toHaveCount(0);
      await page.getByLabel(/^Publish a summary on GitHub/).check();
      await page.getByRole('button', { name: "Yagra's developers" }).click();
      const shown = page.locator('.sup-published');
      await expect(shown).toContainText('1.0.0');
      await expect(shown.getByLabel('Body')).toHaveValue(text.body);
      await shown.getByLabel(/^Title/).fill('');
      await press(page).click();
      await expect(page.getByText('Fill this in')).toBeVisible();
      await shown.getByLabel(/^Title/).fill('An alert stays open');
      await shown.getByLabel('Body').fill('It came back.');

      const asked = page.waitForRequest((r) => r.url().endsWith('/send'));
      await press(page).click();
      expect((await asked).postDataJSON()).toEqual({
        public: { title: 'An alert stays open', body: 'It came back.', publisher: 'developers' },
        contact: 'user@example.com',
      });
      await expect(page.getByText(/could not be reached/)).toBeVisible();
      await expect(press(page)).toBeEnabled();
      await expect(shown.getByLabel(/^Title/)).toHaveValue('An alert stays open');
    });
  });

  test.describe('that arrives', () => {
    test.use(config(state(null), { ...state({ state: 'sent' }), downloaded: true }));

    test('says so, and a new request starts from nothing', async ({ page, mock }) => {
      await send(page);
      await next(page).click();
      await agree(page);
      const asked = page.waitForRequest((r) => r.url().endsWith('/send'));
      await press(page).click();
      expect((await asked).postDataJSON()).toEqual({ public: null, contact: null });
      await expect(page.getByText('Sent', { exact: true })).toBeVisible();
      await expect(page.getByText('Not published')).toBeVisible();
      await expect(press(page)).toHaveCount(0);
      await expect(page.getByRole('button', { name: 'Download the support bundle' })).toBeVisible();
      await page.getByRole('button', { name: 'New request' }).click();
      await expect(page.getByLabel(/^What can we help with/)).toHaveValue('');
      await expect.poll(() => mock.served).toContain(`DELETE ${FILES}/${ready.id}`);
    });
  });

  test.describe('with an issue of the sender\'s own', () => {
    const github = (g: { state: string; user_code?: string; account?: string; failure?: string }) => ({
      ...state(null),
      downloaded: true,
      github: { user_code: null, account: null, failure: null, ...g },
    });
    const allowed = github({ state: 'allowed', account: 'alice' });
    const after = (issue: object) => ({
      ...state({ state: 'sent' }),
      downloaded: true,
      issue: { number: null, url: null, failure: null, ...issue },
    });
    const URL_7 = 'https://github.com/example/example/issues/7';
    const run = (one: Override, sent: Override) => {
      const c = config(one, sent);
      return {
        mockConfig: {
          overrides: {
            ...c.mockConfig.overrides,
            [ONE]: { ...state(null), downloaded: true },
            [`${ONE}/github`]: one,
            [`${ONE}/issue`]: after({ state: 'posted', number: 7, url: URL_7 }),
          },
        },
      };
    };
    const toSend = async (page: Page) => {
      await send(page);
      await agree(page);
      await page.getByLabel(/^Publish a summary on GitHub/).check();
    };
    const allow = (page: Page) => page.getByRole('button', { name: 'Allow on GitHub' });

    test.describe('that is allowed, and fails once', () => {
      test.use(run(allowed, { ...after({ state: 'failed', failure: 'unreachable' }), github: allowed.github }));

      test('needs the permission, names the account, and is posted again without the file', async ({ page, mock }) => {
        await toSend(page);
        await press(page).click();
        await expect(page.getByText('Allow it on GitHub')).toBeVisible();
        await allow(page).click();
        await expect(page.getByText('alice', { exact: true })).toBeVisible();
        const asked = page.waitForRequest((r) => r.url().endsWith('/send'));
        await press(page).click();
        expect((await asked).postDataJSON().public.publisher).toBe('sender');
        await expect(page.getByText('Sent', { exact: true })).toBeVisible();
        await expect(page.getByText(/does not make a second one/)).toBeVisible();
        const listed = () => mock.served.filter((r) => r === 'GET /api/v1/system/support-requests').length;
        const before = listed();
        await page.getByRole('button', { name: 'Publish again' }).click();
        await expect(page.getByRole('link', { name: '#7' })).toHaveAttribute('href', URL_7);
        // The row learns the address of its issue: it was read before there was one.
        await expect.poll(listed).toBeGreaterThan(before);
        expect(mock.served.filter((r) => r.endsWith('/send'))).toHaveLength(1);
      });
    });

    test.describe('that waits for GitHub', () => {
      const waiting = github({ state: 'waiting', user_code: 'WDJB-MJHT' });
      test.use(run(waiting, waiting));

      test('shows the code, opens GitHub, and can be stopped', async ({ page, mock, context }) => {
        await context.route('https://github.com/**', (r) => r.fulfill({ body: 'github' }));
        // The page asks again while it waits; core then still says "waiting".
        await page.route(`**${FILES}/${ready.id}`, (r) =>
          mock.served.includes(`POST ${FILES}/${ready.id}/github`) ? r.fulfill({ json: waiting }) : r.fallback(),
        );
        await toSend(page);
        await allow(page).click();
        await expect(page.getByText('WDJB-MJHT')).toBeVisible();
        const opened = context.waitForEvent('page');
        await page.getByRole('button', { name: 'Open GitHub' }).click();
        expect((await opened).url()).toBe('https://github.com/login/device');
        await page.getByRole('button', { name: 'Stop' }).click();
        await expect(allow(page)).toBeVisible();
        await expect.poll(() => mock.served).toContain(`DELETE ${FILES}/${ready.id}/github`);
      });
    });

    test.describe('that was declined', () => {
      const declined = github({ state: 'failed', failure: 'denied' });
      test.use(run(declined, declined));

      test('says so and leaves the developers as the other way', async ({ page }) => {
        await toSend(page);
        await allow(page).click();
        await expect(page.getByText('It was not allowed on GitHub.')).toBeVisible();
        await page.getByRole('button', { name: "Yagra's developers" }).click();
        await expect(allow(page)).toHaveCount(0);
      });
    });
  });

  test.describe('where nothing may be sent out', () => {
    test.use(config(state(null), state(null), false));

    test('offers the download only', async ({ page }) => {
      await send(page);
      const download = page.getByRole('button', { name: 'Download the support bundle', exact: true });
      const saved = page.waitForEvent('download');
      await download.click();
      await saved;
      await expect(download).toBeVisible();
      await expect(press(page)).toHaveCount(0);
      await expect(page.getByLabel('Contact email (optional)')).toHaveCount(0);
    });
  });
});

test.describe('the requests that were sent', () => {
  const LIST = '/api/v1/system/support-requests';
  const row = (n: number, over = {}) => ({
    id: `00000000-0000-4000-8000-0000000001${String(n).padStart(2, '0')}`,
    receipt: '7K3F-9Q2M',
    kind: 'problem',
    title: `request ${n}`,
    body: `what request ${n} says` as string | null,
    issue_url: null as string | null,
    public: true,
    file_sent: true,
    created_by: 'admin',
    created_at: '2026-01-01T00:00:00Z',
    ...over,
  });
  const talk = {
    public: 'published',
    public_url: 'https://github.com/example/example/issues/1',
    messages: [
      { id: 1, sender: 'developer', text: 'Which version is it?', at: '2026-01-02T00:00:00Z' },
    ],
  };
  const config = (items: ReturnType<typeof row>[], conversation: typeof talk) => ({
    mockConfig: {
      overrides: {
        ...BOOTSTRAP_OVERRIDES,
        [LIST]: { can_send: true, items },
        [`${LIST}/{id}`]: conversation,
        [`${LIST}/{id}/messages`]: {
          ...talk,
          messages: [...talk.messages, { id: 2, sender: 'user', text: '1.0.0', at: '2026-01-03T00:00:00Z' }],
        },
      },
    },
  });

  test.describe('and open or closed', () => {
    test.use(config([1, 2, 3, 4, 5].map((n) => row(n)), talk));

    test('say so, and wait for an answer only while open', async ({ page }) => {
      const reply = talk.messages;
      const told: [string | null, typeof reply, string[]][] = [
        ['open', [], ['Open', 'Waiting for an answer']],
        ['open', reply, ['Open', 'Answered']],
        ['closed', reply, ['Closed', 'Answered']],
        ['closed', [], ['Closed']],
        [null, [], ['Waiting for an answer']],
      ];
      for (const [i, [state, messages]] of told.entries()) {
        const id = row(i + 1).id;
        await page.route(`**${LIST}/${id}`, (route) => route.fulfill({ json: { ...talk, state, messages } }));
      }
      await page.goto(PATH);
      for (const [i, [, , marks]] of told.entries()) {
        const one = page.locator('.sup-row', { hasText: `request ${i + 1}` });
        await expect(one.locator('summary .badge')).toHaveText(marks);
      }
    });
  });

  test.describe('and answered', () => {
    test.use(config([row(1, { file_sent: false })], talk));

    test('show the answer, take one back, and lead to the public issue', async ({ page }) => {
      await page.goto(PATH);
      const one = page.locator('.sup-row', { hasText: 'request 1' });
      await expect(one.getByText('Answered')).toBeVisible();
      await one.locator('summary').click();
      await expect(one.getByText('Which version is it?')).toBeVisible();
      await expect(one.getByText('Did not arrive')).toBeVisible();
      // The line under the title is a line of its own.
      const top = async (c: string) => (await one.locator(c).boundingBox())!.y;
      expect(await top('.sup-under')).toBeGreaterThan((await top('.sup-title')) + 15);
      await expect(one.getByRole('link', { name: 'Open on GitHub' })).toHaveAttribute('href', talk.public_url);
      const say = one.getByRole('button', { name: 'Send reply' });
      await expect(say).toBeDisabled();
      await one.getByLabel('Reply').fill(' 1.0.0 ');
      const asked = page.waitForRequest((r) => r.url().endsWith('/messages'));
      await say.click();
      expect((await asked).postDataJSON()).toEqual({ text: '1.0.0' });
      // Newest first, and what was asked at the end.
      await expect(one.locator('.sup-said')).toHaveText(['1.0.0', 'Which version is it?', 'what request 1 says']);
      await expect(one.getByText('Waiting for an answer')).toBeVisible();
      await expect(one.getByLabel('Reply')).toHaveValue('');
    });
  });

  test.describe('and talked about for long', () => {
    const issue = 'https://github.com/example/example/issues/2';
    const long = Array.from({ length: 20 }, (_, n) => `line ${n}`).join('\n');
    const said = [`Published by its sender: ${issue}`, 'one', 'two', 'three', 'four', long];
    const messages = said.map((text, n) => ({
      id: n + 1,
      sender: n % 2 ? 'developer' : 'user',
      text,
      at: `2026-01-0${n + 2}T00:00:00Z`,
    }));
    // The second was sent before core kept the text.
    test.use(config([row(1, { issue_url: issue }), row(2, { body: null })], { ...talk, messages }));

    test('show the two ends, and the rest when asked', async ({ page }) => {
      await page.goto(PATH);
      const one = page.locator('.sup-row', { hasText: 'request 1' });
      await one.locator('summary').click();
      const cards = one.locator('.sup-said');
      await expect(cards).toHaveText([long, 'four', 'three', 'what request 1 says']);
      await expect(one.locator('.sup-event')).toContainText('Published on GitHub');
      await one.getByRole('button', { name: 'Show 2 in between' }).click();
      await expect(cards).toHaveText([long, 'four', 'three', 'two', 'one', 'what request 1 says']);

      const height = () => cards.first().evaluate((e) => e.clientHeight);
      expect(await height()).toBeLessThan(160);
      await one.getByRole('button', { name: 'Show more' }).click();
      await expect.poll(height).toBeGreaterThan(300);
      await one.getByRole('button', { name: 'Collapse' }).first().click();
      await expect.poll(height).toBeLessThan(160);

      const two = page.locator('.sup-row', { hasText: 'request 2' });
      await two.locator('summary').click();
      await expect(two.locator('.sup-said')).toHaveCount(3);
      await expect(two.getByText('says')).toHaveCount(0);
    });
  });

  test.describe('and are many', () => {
    test.use(config(Array.from({ length: 12 }, (_, n) => row(n)), { ...talk, messages: [] }));

    test('are asked about only once they are shown', async ({ page, mock }) => {
      await page.goto(PATH);
      const asked = () => mock.served.filter((r) => r.startsWith(`GET ${LIST}/`)).length;
      await expect.poll(asked).toBe(10);
      await page.getByRole('button', { name: 'Show all 12' }).click();
      await expect.poll(asked).toBe(12);
      await expect(page.locator('.sup-row')).toHaveCount(12);
    });
  });

  test.describe('and answered while the screen is open', () => {
    test.use(config([row(1)], talk));

    test('show the answer by themselves, and keep what is being written', async ({ page }) => {
      let messages = talk.messages.slice(0, 0);
      let gone = false;
      let asked = 0;
      await page.route(`**${LIST}/*`, (route) => {
        asked += 1;
        return gone
          ? route.fulfill({ status: 404, json: { error: { code: 'support_request_not_found', message: 'm' } } })
          : route.fulfill({ json: { ...talk, messages } });
      });
      await page.clock.install();
      await page.goto(PATH);
      await expect(page.getByText('Waiting for an answer')).toBeVisible();
      await page.locator('.sup-row summary').click();
      await page.getByLabel('Reply').fill('half a sen');
      messages = talk.messages;
      await page.clock.runFor(61_000);
      await expect(page.getByText('Which version is it?')).toBeVisible();
      await expect(page.getByText('Answered')).toBeVisible();
      await expect(page.getByLabel('Reply')).toHaveValue('half a sen');

      // Once the developers no longer keep it, it is not asked about again.
      gone = true;
      await page.clock.runFor(60_000);
      await expect(page.getByText('The developers no longer keep this request.')).toBeVisible();
      await expect(page.getByLabel('Reply')).toHaveCount(0);
      const until = asked;
      await page.clock.runFor(180_000);
      expect(asked).toBe(until);
    });
  });

  test.describe('and written to while the answer is lost', () => {
    test.use(config([row(1)], talk));

    test('do not offer to send what arrived once more', async ({ page }) => {
      let sent = 0;
      const mine = { id: 2, sender: 'user', text: '1.0.0', at: '2026-01-03T00:00:00Z' };
      await page.route(`**${LIST}/*/messages`, (route) => {
        sent += 1;
        return route.abort();
      });
      await page.route(`**${LIST}/*`, (route) =>
        route.fulfill({ json: { ...talk, messages: sent ? [...talk.messages, mine] : talk.messages } }),
      );
      await page.goto(PATH);
      const one = page.locator('.sup-row', { hasText: 'request 1' });
      await one.locator('summary').click();
      await one.getByLabel('Reply').fill('1.0.0');
      await one.getByRole('button', { name: 'Send reply' }).click();
      await expect(one.locator('.sup-said').first()).toHaveText('1.0.0');
      await expect(one.getByLabel('Reply')).toHaveValue('');
      expect(sent).toBe(1);
    });
  });

  test.describe('and cannot be asked about', () => {
    test.use(config([row(1)], talk));

    test('say why and can be asked again', async ({ page }) => {
      let down = true;
      await page.route(`**${LIST}/*`, (route) =>
        down
          ? route.fulfill({ status: 502, json: { error: { code: 'support_unreachable', message: 'm' } } })
          : route.fallback(),
      );
      await page.goto(PATH);
      await expect(page.getByText('Could not check')).toBeVisible();
      await page.locator('.sup-row summary').click();
      await expect(page.getByText('support.yagra.dev could not be reached.')).toBeVisible();
      down = false;
      await page.getByRole('button', { name: 'Try again' }).click();
      await expect(page.getByText('Which version is it?')).toBeVisible();
    });
  });
});

test.describe('a device support request', () => {
  const NODE = '00000000-0000-4000-8000-000000000001';
  const nodeOf = (kind: string) => ({
    '/api/v1/nodes/{node_id}': {
      ...(defaultBodyFor('/api/v1/nodes/{node_id}') as object),
      id: NODE,
      kind,
      device_class: 'switch',
      vendor: 'Example',
      model: '100',
    },
    '/api/v1/nodes': { nodes: [{ id: NODE, name: 'sw-01', address: '192.0.2.10', kind }], next_cursor: null },
  });
  const device = {
    ...ready,
    kind: 'device',
    filename: 'yagra-device-20260101-7K3F-9Q2M.tar.gz',
    contents: [
      { path: 'request.json', section: 'input', bytes: 300 },
      { path: 'device/walk.snmprec', section: 'device', bytes: 900_000 },
    ],
    notices: [],
    device: {
      rows: 12_345,
      stopped: 'time',
      left_out: 2,
      wide: false,
    },
  };
  test.use({
    mockConfig: {
      overrides: { ...BOOTSTRAP_OVERRIDES, ...nodeOf('device'), [FILES]: device, [ONE]: device },
    },
  });

  test('fills in what the device is, says what is missing, and reads more when asked', async ({ page, mock }) => {
    await page.goto(`${PATH}?node=${NODE}`);
    await topic(page, 'I want a device or a value monitored');
    // Known, so shown and not asked.
    await expect(page.locator('.sup-fields .ui-facts')).toContainText('Example');
    await expect(page.getByLabel(/^Maker/)).toHaveCount(0);
    const sent = page.waitForRequest((r) => r.method() === 'POST' && r.url().endsWith(FILES));
    await make(page).click();
    expect((await sent).postDataJSON()).toMatchObject({
      device_class: 'switch',
      vendor: 'Example',
      model: '100',
      wanted: [],
    });

    await expect(page.getByText(/time limit was reached/)).toBeVisible();
    await expect(page.getByText(/^2 values are left out/)).toBeVisible();
    await expect(page.getByText('Names may remain')).toBeVisible();
    await page.getByRole('button', { name: 'Read more of the device' }).click();
    await expect
      .poll(() => mock.served.filter((r) => r === `POST ${FILES}`).length)
      .toBe(2);
  });

  test('another device takes the place of the one that was filled in', async ({ page }) => {
    await page.goto(`${PATH}?node=${NODE}`);
    await topic(page, 'I want a device or a value monitored');
    const maker = page.getByLabel(/^Maker/);
    await page.getByRole('button', { name: 'Change' }).click();
    await expect(page.getByLabel(/^Device class/)).toHaveValue('switch');
    await expect(maker).toHaveValue('Example');
    await maker.fill('something else');
    await page.locator('.nodepick-clear').click();
    await expect(maker).toHaveCount(0);
    await expect(make(page)).toHaveCount(0);
    await page.locator('.nodepick-trigger').click();
    await page.locator('.nodepick-pop').getByRole('option').first().click();
    await expect(page.locator('.sup-fields .ui-facts')).toContainText('Example');
  });

  test('only devices are offered', async ({ page }) => {
    await page.goto(PATH);
    await topic(page, 'I want a device or a value monitored');
    const asked = page.waitForRequest((r) => new URL(r.url()).searchParams.get('kind') === 'device');
    await page.locator('.nodepick-trigger').click();
    expect(new URL((await asked).url()).pathname).toBe('/api/v1/nodes');
  });

  test.describe('opened from a node that is not a device', () => {
    test.use({ mockConfig: { overrides: { ...BOOTSTRAP_OVERRIDES, ...nodeOf('meraki') } } });

    test('keeps the node in the problem report only', async ({ page }) => {
      const read = page.waitForResponse((r) => r.url().endsWith(`/api/v1/nodes/${NODE}`));
      await page.goto(`${PATH}?node=${NODE}`);
      await read;
      await topic(page, 'Something is wrong');
      await page.getByLabel(/^What is wrong/).selectOption({ label: 'Alerts and notifications' });
      await expect(page.locator('.nodepick-clear')).toBeVisible();
      await topic(page, 'I want a device or a value monitored');
      await expect(page.locator('.nodepick-trigger')).toHaveText('Choose a node');
    });
  });

  test('a node that is not there yet can be added from the picker', async ({ page }) => {
    await page.goto(PATH);
    await topic(page, 'I want a device or a value monitored');
    await page.locator('.nodepick-trigger').click();
    await page.getByRole('button', { name: 'Add node' }).click();
    await expect(page.getByRole('dialog')).toBeVisible();
  });
});
