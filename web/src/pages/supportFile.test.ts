// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { unixToLocalInput } from '../lib/format';
import {
  canReadWider,
  deviceErrors,
  deviceRequest,
  logsStartLate,
  logsWantedFrom,
  problemErrors,
  problemRequest,
  sectionRows,
  shownText,
  supportHref,
  WHAT_MAX,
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
  const draft: DeviceDraft = { node, wanted: { fan: ' ', cpu_percent: ' 12 ' }, other: ' ' };

  it('needs a node and something to monitor, in words or by a tick', () => {
    expect(deviceErrors({ node: null, wanted: {}, other: ' ' })).toEqual({
      node: 'nodeMissing',
      wanted: 'wantedMissing',
    });
    expect(deviceErrors(draft)).toEqual({});
    expect(deviceErrors({ node, wanted: {}, other: 'VPN sessions' })).toEqual({});
  });

  it('sends the ticked values in the order of the form, an empty one without a number', () => {
    expect(deviceRequest(draft, true, client)).toEqual({
      kind: 'device',
      node_id: 'n',
      wanted: [
        { value: 'cpu_percent', shown: '12' },
        { value: 'fan', shown: null },
      ],
      other: null,
      wide: true,
      client: { user_agent: 'UA', language: 'ja', web_version: '1.0.0', time_zone: 'Asia/Tokyo' },
    });
    expect(deviceRequest({ ...draft, node: null }, false, client)).toBeNull();
  });

  it('shows a bare number with its unit, and anything else as it was written', () => {
    expect(shownText('cpu_percent', '12')).toBe('12 %');
    expect(shownText('temperature', '38.5 °C')).toBe('38.5 °C');
    expect(shownText('fan', '5400')).toBe('5400');
  });

  it('offers a wider read only while one could still find a number', () => {
    const outcome = (wide: boolean, result: 'found' | 'not_found' | 'unchecked') => ({
      rows: 1,
      left_out: 0,
      wide,
      values: [{ value: 'fan' as const, result }],
    });
    expect(canReadWider(outcome(false, 'not_found'))).toBe(true);
    expect(canReadWider(outcome(true, 'not_found'))).toBe(false);
    expect(canReadWider(outcome(false, 'unchecked'))).toBe(false);
    expect(canReadWider(outcome(false, 'found'))).toBe(false);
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
