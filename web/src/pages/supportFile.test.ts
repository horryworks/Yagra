// SPDX-License-Identifier: AGPL-3.0-only
import { readFileSync } from 'node:fs';
import { ApiError } from '../services/api';
import { describe, expect, it } from 'vitest';
import { unixToLocalInput } from '../lib/format';
import {
  answered,
  wordOf,
  talkFailure,
  addressOk,
  deviceErrors,
  deviceRequest,
  EMPTY_DEVICE,
  EMPTY_GITHUB,
  GITHUB_FIELDS,
  githubForm,
  githubFormFits,
  githubList,
  isPosted,
  logsCapped,
  logsStartLate,
  logsWantedFrom,
  problemErrors,
  problemRequest,
  problemRouted,
  sectionRows,
  supportHref,
  threadOf,
  WHAT_MAX,
  gained,
  withKnown,
  withNode,
  type DeviceDraft,
  type ProblemDraft,
} from './supportFile';

// On a whole minute, so a value that went through the inputs comes back unchanged.
const NOW = 1_760_000_040 - (1_760_000_040 % 60);
const ok: ProblemDraft = {
  area: 'values',
  what: 'the graphs went blank',
  since: unixToLocalInput(NOW - 7200),
  where: 'all',
  node: null,
};

describe('problemErrors', () => {
  it('has nothing to say about a finished form', () => {
    expect(problemErrors(ok, NOW)).toEqual({});
  });

  it('names every field still empty', () => {
    expect(problemErrors({ ...ok, what: ' ', since: '' }, NOW)).toEqual({
      what: 'whatMissing',
      since: 'sinceMissing',
    });
  });


  it('refuses a start in the future and a description core would refuse', () => {
    expect(problemErrors({ ...ok, since: unixToLocalInput(NOW + 3600) }, NOW).since).toBe('sinceFuture');
    expect(problemErrors({ ...ok, what: 'x'.repeat(WHAT_MAX) }, NOW).what).toBeUndefined();
    expect(problemErrors({ ...ok, what: 'x'.repeat(WHAT_MAX + 1) }, NOW).what).toBe('whatLong');
  });
});

describe('problemRouted', () => {
  it('asks where only about what can be wrong with one node, and which node when it is one', () => {
    expect(problemRouted({ ...ok, area: '' })).toBe(false);
    expect(problemRouted({ ...ok, area: 'upgrade', where: '' })).toBe(true);
    expect(problemRouted({ ...ok, area: 'alerts', where: '' })).toBe(false);
    expect(problemRouted({ ...ok, area: 'alerts', where: 'node' })).toBe(false);
    expect(problemRouted({ ...ok, area: 'alerts', where: 'node', node: { id: 'n', name: 'sw-01' } })).toBe(true);
  });
});

describe('logsWantedFrom', () => {
  it('starts an hour before it happened, a week back at most', () => {
    expect(logsWantedFrom(ok.since, NOW)).toBe(NOW - 7200 - 3600);
    expect(logsWantedFrom(unixToLocalInput(NOW - 30 * 86_400), NOW)).toBe(NOW - 7 * 86_400);
    expect(logsWantedFrom('', NOW)).toBeNull();
  });

  it('says when a week was not enough', () => {
    expect(logsCapped(ok.since, NOW)).toBe(false);
    expect(logsCapped(unixToLocalInput(NOW - 7 * 86_400), NOW)).toBe(true);
    expect(logsCapped('', NOW)).toBe(false);
  });
});

describe('problemRequest', () => {
  const client = { userAgent: 'UA', language: 'ja', version: '1.0.0', timeZone: 'Asia/Tokyo' };

  it('sends the start as an instant and the words trimmed', () => {
    expect(problemRequest({ ...ok, what: ' x ' }, client)).toEqual({
      kind: 'problem',
      area: 'values',
      what: 'x',
      since: new Date((NOW - 7200) * 1000).toISOString(),
      node_id: null,
      client: { user_agent: 'UA', language: 'ja', web_version: '1.0.0', time_zone: 'Asia/Tokyo' },
    });
  });

  it('leaves out a node chosen before the answer was changed to all of Yagra', () => {
    const node = { id: 'n', name: 'sw-01' };
    expect(problemRequest({ ...ok, where: 'node', node }, client)).toMatchObject({ node_id: 'n' });
    expect(problemRequest({ ...ok, where: 'all', node }, client)).toMatchObject({ node_id: null });
    expect(problemRequest({ ...ok, area: 'upgrade', where: 'node', node }, client)).toMatchObject({ node_id: null });
  });
});

describe('a device request', () => {
  const client = { userAgent: 'UA', language: 'ja', version: '1.0.0', timeZone: 'Asia/Tokyo' };
  const node = { id: 'n', name: 'sw-01' };
  const draft: DeviceDraft = {
    node,
    known: false,
    deviceClass: 'switch',
    vendor: ' Example ',
    model: ' ',
    wanted: ['fan', 'cpu_percent'],
    other: ' ',
  };

  it('needs what kind of device it is and its maker, and nothing more', () => {
    expect(deviceErrors(EMPTY_DEVICE)).toEqual({
      class: 'classMissing',
      vendor: 'vendorMissing',
    });
    expect(deviceErrors({ ...draft, wanted: [] })).toEqual({});
  });

  it('sends the ticked values in the order of the form, and blanks as nothing', () => {
    expect(deviceRequest(draft, true, client)).toEqual({
      kind: 'device',
      node_id: 'n',
      device_class: 'switch',
      vendor: 'Example',
      model: null,
      wanted: ['cpu_percent', 'fan'],
      other: null,
      wide: true,
      client: { user_agent: 'UA', language: 'ja', web_version: '1.0.0', time_zone: 'Asia/Tokyo' },
    });
    expect(deviceRequest({ ...draft, node: null }, false, client)).toBeNull();
  });

  it('fills in what Yagra knows, over nothing that was entered', () => {
    const known = { ...node, device_class: 'router' as const, vendor: 'Example', model: null };
    const picked = withNode({ ...draft, model: '100' }, node);
    expect(picked).toMatchObject({ node, deviceClass: '', vendor: '', model: '', wanted: draft.wanted });
    expect(withKnown(picked, known)).toMatchObject({ deviceClass: 'router', vendor: 'Example', model: '' });
    expect(withKnown({ ...picked, vendor: 'Other' }, known).vendor).toBe('Other');
    // Asked about only while Yagra does not know both.
    expect(withKnown(picked, known).known).toBe(true);
    expect(withKnown(picked, { ...known, vendor: null }).known).toBe(false);
    expect(withKnown({ ...picked, vendor: 'Other' }, known).known).toBe(false);
    // The answer for a node that is no longer the chosen one.
    expect(withKnown(picked, { ...known, id: 'm' })).toBe(picked);
  });
});

describe('a reply whose answer was lost', () => {
  it('arrived when the conversation holds one more of it from here', () => {
    const m = (id: number, sender: 'user' | 'developer', text: string) => ({ id, sender, text, at: '' });
    const before = { messages: [m(1, 'user', 'yes'), m(2, 'developer', 'which?')] };
    const after = { messages: [...before.messages, m(3, 'user', 'yes')] };
    expect(gained(before, after, 'yes')).toBe(true);
    expect(gained(before, before, 'yes')).toBe(false);
    expect(gained(before, { messages: [...before.messages, m(3, 'developer', 'no')] }, 'no')).toBe(false);
  });
});

describe('what is posted on GitHub', () => {
  const read = (url: string) => new URL(url).searchParams;

  it('opens the form with the words in the fields the template declares', () => {
    const d = { ...EMPTY_GITHUB, problem: ' a & b\nmore ', proposal: '# c' };
    const p = read(githubForm('feature', d, '1.0.0'));
    expect(Object.fromEntries(p)).toEqual({
      template: 'feature_request.yml',
      title: '[Feature]: a & b',
      problem: 'a & b\nmore',
      proposal: '# c',
    });
    expect(read(githubForm('question', { ...d, question: 'why' }, '1.0.0')).get('version')).toBe('1.0.0');
    for (const topic of ['feature', 'question'] as const) {
      const form = readFileSync(`../.github/ISSUE_TEMPLATE/${read(githubForm(topic, d, '')).get('template')}`, 'utf8');
      const ids = [...form.matchAll(/^ {4}id: (\w+)/gm)].map((m) => m[1]);
      expect(ids).toEqual(expect.arrayContaining([...GITHUB_FIELDS[topic]]));
      // GitHub reads these names as its own.
      expect(ids).not.toEqual(expect.arrayContaining(['body']));
      expect(ids).not.toEqual(expect.arrayContaining(['title']));
      expect(form).toContain(read(githubList(topic)).get('q')!.match(/label:(\w+)/)![1]);
    }
  });

  it('knows when the words are too many for an address', () => {
    const of = (question: string) => githubFormFits(githubForm('question', { ...EMPTY_GITHUB, question }, '1.0.0'));
    expect(of('x'.repeat(5000))).toBe(true);
    expect(of('x'.repeat(6000))).toBe(false);
    expect(of('\u3042'.repeat(300))).toBe(true);
    expect(of('\u3042'.repeat(450))).toBe(false);
  });
});

describe('sectionRows', () => {
  it('adds up each section and leaves out the empty ones, in screen order', () => {
    const rows = sectionRows([
      { path: 'logs/a.log', section: 'logs', bytes: 5 },
      { path: 'env.json', section: 'yagra', bytes: 2 },
      { path: 'provenance.json', section: 'yagra', bytes: 3 },
    ]);
    expect(rows.map((r) => [r.section, r.bytes])).toEqual([
      ['yagra', 5],
      ['logs', 5],
    ]);
  });
});

describe('logsStartLate', () => {
  const at = (s: number) => ({ logs_from: new Date(s * 1000).toISOString() });

  it('speaks up only when an hour or more is missing', () => {
    expect(logsStartLate(at(NOW - 60), NOW)).toBe(false);
    expect(logsStartLate(at(NOW + 1800), NOW)).toBe(false);
    expect(logsStartLate(at(NOW + 3600), NOW)).toBe(true);
    expect(logsStartLate({ logs_from: null }, NOW)).toBe(false);
  });
});

it('links to the screen with the node chosen', () => {
  expect(supportHref('a b')).toBe('/settings/support-bundle?node=a%20b');
});

describe('the address to answer to', () => {
  it('may be left empty and is otherwise an email address', () => {
    for (const ok of ['', '  ', 'user@example.com', ' user@example.com ']) expect(addressOk(ok)).toBe(true);
    const long = `${'x'.repeat(250)}@example.com`;
    for (const bad of ['user', '@example.com', 'user@', 'a b@example.com', 'a@b@c', long]) {
      expect(addressOk(bad), bad).toBe(false);
    }
  });
});

describe('what was said about a request', () => {
  const said = (...senders: ('developer' | 'user')[]) => ({
    messages: senders.map((sender, id) => ({ id, sender, text: 't', at: '2026-01-01T00:00:00Z' })),
  });

  it('folds between the three newest and the start, never a single message', () => {
    expect(threadOf([1, 2])).toEqual({ newest: [2, 1], between: 0, rest: [] });
    expect(threadOf([1, 2, 3, 4])).toEqual({ newest: [4, 3, 2], between: 0, rest: [1] });
    expect(threadOf([1, 2, 3, 4, 5])).toEqual({ newest: [5, 4, 3], between: 2, rest: [2, 1] });
  });

  it('knows the line core wrote itself', () => {
    const url = 'https://github.com/example/example/issues/2';
    const m = { sender: 'user', text: `Published by its sender: ${url}` };
    expect(isPosted(m, url)).toBe(true);
    expect(isPosted(m, null)).toBe(false);
    expect(isPosted({ ...m, sender: 'developer' }, url)).toBe(false);
    expect(isPosted({ ...m, text: url }, url)).toBe(false);
  });

  it('is answered while the last word is the developers\'', () => {
    expect(answered(said())).toBe(false);
    expect(answered(said('developer'))).toBe(true);
    expect(answered(said('developer', 'user'))).toBe(false);
  });

  it('waits for an answer only while the request is not closed', () => {
    const word = (state: 'open' | 'closed' | null, ...senders: ('developer' | 'user')[]) => wordOf({ ...said(...senders), state });
    expect([word('open'), word(null), word('closed')]).toEqual(['waiting', 'waiting', null]);
    expect([word('open', 'developer'), word('closed', 'developer')]).toEqual(['answered', 'answered']);
    expect(word('closed', 'developer', 'user')).toBe(null);
  });

  it('names the failures it knows and calls every other one internal', () => {
    const failed = (code: string) => talkFailure(new ApiError(code, 'm', 400));
    expect(failed('text_holds_secret')).toBe('secret');
    expect(failed('toString')).toBe('internal');
    expect(talkFailure(new TypeError('no network'))).toBe('internal');
  });
});
