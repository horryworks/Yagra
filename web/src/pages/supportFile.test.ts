// SPDX-License-Identifier: AGPL-3.0-only
import { ApiError } from '../services/api';
import { describe, expect, it } from 'vitest';
import { unixToLocalInput } from '../lib/format';
import {
  answered,
  talkFailure,
  addressOk,
  deviceErrors,
  deviceRequest,
  EMPTY_DEVICE,
  logsStartLate,
  logsWantedFrom,
  problemErrors,
  problemRequest,
  sectionRows,
  supportHref,
  WHAT_MAX,
  withKnown,
  withNode,
  type DeviceDraft,
  type ProblemDraft,
} from './supportFile';

// On a whole minute, so a value that went through the inputs comes back unchanged.
const NOW = 1_760_000_040 - (1_760_000_040 % 60);
const ok: ProblemDraft = {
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
    expect(problemErrors({ what: ' ', since: '', where: null, node: null }, NOW)).toEqual({
      what: 'whatMissing',
      since: 'sinceMissing',
      where: 'whereMissing',
    });
  });

  it('asks for the node only when one node was chosen', () => {
    expect(problemErrors({ ...ok, where: 'node' }, NOW)).toEqual({ node: 'nodeMissing' });
    expect(problemErrors({ ...ok, where: 'node', node: { id: 'n', name: 'sw-01' } }, NOW)).toEqual({});
  });

  it('refuses a start in the future and a description core would refuse', () => {
    expect(problemErrors({ ...ok, since: unixToLocalInput(NOW + 3600) }, NOW).since).toBe('sinceFuture');
    expect(problemErrors({ ...ok, what: 'x'.repeat(WHAT_MAX) }, NOW).what).toBeUndefined();
    expect(problemErrors({ ...ok, what: 'x'.repeat(WHAT_MAX + 1) }, NOW).what).toBe('whatLong');
  });
});

describe('logsWantedFrom', () => {
  it('starts an hour before it happened, a week back at most', () => {
    expect(logsWantedFrom(ok.since, NOW)).toBe(NOW - 7200 - 3600);
    expect(logsWantedFrom(unixToLocalInput(NOW - 30 * 86_400), NOW)).toBe(NOW - 7 * 86_400);
    expect(logsWantedFrom('', NOW)).toBeNull();
  });
});

describe('problemRequest', () => {
  const client = { userAgent: 'UA', language: 'ja', version: '1.0.0', timeZone: 'Asia/Tokyo' };

  it('sends the start as an instant and the words trimmed', () => {
    expect(problemRequest({ ...ok, what: ' x ' }, client)).toEqual({
      kind: 'problem',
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
  });
});

describe('a device request', () => {
  const client = { userAgent: 'UA', language: 'ja', version: '1.0.0', timeZone: 'Asia/Tokyo' };
  const node = { id: 'n', name: 'sw-01' };
  const draft: DeviceDraft = {
    node,
    deviceClass: 'switch',
    vendor: ' Example ',
    model: ' ',
    wanted: ['fan', 'cpu_percent'],
    other: ' ',
  };

  it('needs a node, what kind of device it is and its maker, and nothing more', () => {
    expect(deviceErrors(EMPTY_DEVICE)).toEqual({
      node: 'nodeMissing',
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
    // The answer for a node that is no longer the chosen one.
    expect(withKnown(picked, { ...known, id: 'm' })).toBe(picked);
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

  it('is answered while the last word is the developers\'', () => {
    expect(answered(said())).toBe(false);
    expect(answered(said('developer'))).toBe(true);
    expect(answered(said('developer', 'user'))).toBe(false);
  });

  it('names the failures it knows and calls every other one internal', () => {
    const failed = (code: string) => talkFailure(new ApiError(code, 'm', 400));
    expect(failed('text_holds_secret')).toBe('secret');
    expect(failed('toString')).toBe('internal');
    expect(talkFailure(new TypeError('no network'))).toBe('internal');
  });
});
