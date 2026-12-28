// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import {
  BOTH,
  pickRows,
  picksOf,
  reachOf,
  reordered,
  sameReach,
  tickedOver,
  triesOf,
  withTicked,
  type LoginPick,
  type LoginReach,
} from './loginPicks';

const pick = (id: string, over: 'both' | 'ssh' | 'telnet'): LoginPick => ({
  id,
  ssh: over !== 'telnet',
  telnet: over !== 'ssh',
});

describe('the SSH and telnet boxes of each login (ADR-242 decision 11)', () => {
  it('sends the boxes and reads them back the same', () => {
    const cases: [LoginPick[], LoginReach][] = [
      [[pick('a', 'both'), pick('b', 'both')], BOTH],
      [[pick('a', 'ssh'), pick('b', 'ssh')], { input: 'ssh', only: [] }],
      [[pick('a', 'telnet')], { input: 'telnet', only: [] }],
      [
        [pick('a', 'both'), pick('b', 'telnet'), pick('c', 'ssh')],
        {
          input: 'ssh_then_telnet',
          only: [
            { credential_id: 'b', protocol: 'telnet' },
            { credential_id: 'c', protocol: 'ssh' },
          ],
        },
      ],
      [
        [pick('a', 'ssh'), pick('b', 'telnet')],
        {
          input: 'ssh_then_telnet',
          only: [
            { credential_id: 'a', protocol: 'ssh' },
            { credential_id: 'b', protocol: 'telnet' },
          ],
        },
      ],
    ];
    for (const [picks, reach] of cases) {
      expect(reachOf(picks)).toEqual(reach);
      expect(picksOf(picks.map((l) => l.id), reach)).toEqual(picks);
    }
    expect(reachOf([])).toEqual(BOTH);
  });

  it('compares two reaches whatever order the logins are listed in', () => {
    const only = [
      { credential_id: 'a', protocol: 'ssh' as const },
      { credential_id: 'b', protocol: 'telnet' as const },
    ];
    expect(sameReach({ ...BOTH, only }, { ...BOTH, only: [...only].reverse() })).toBe(true);
    expect(sameReach({ ...BOTH, only }, BOTH)).toBe(false);
    expect(sameReach({ input: 'ssh', only: [] }, BOTH)).toBe(false);
  });

  it('counts one try per ticked box', () => {
    expect(triesOf([pick('a', 'both'), pick('b', 'ssh')])).toBe(3);
    expect(triesOf([])).toBe(0);
  });

  it('gives a login its place where it is drawn, and drops one with both boxes off', () => {
    const rows = pickRows([{ id: 'a' }, { id: 'b' }, { id: 'c' }], [pick('c', 'both')], null);
    expect(rows).toEqual(['c', 'a', 'b']);
    const one = withTicked(rows, [pick('c', 'both')], 'telnet', new Set(['c', 'b']));
    expect(one).toEqual([pick('c', 'both'), pick('b', 'telnet')]);
    expect(tickedOver(one, 'ssh')).toEqual(new Set(['c']));
    const noTelnet = withTicked(rows, one, 'telnet', new Set());
    expect(noTelnet).toEqual([pick('c', 'ssh')]);
    // A row stays where it was drawn after its last box is cleared.
    expect(pickRows([{ id: 'a' }, { id: 'b' }, { id: 'c' }], noTelnet, rows)).toEqual(rows);
    expect(reordered(['b', 'a', 'c'], one)).toEqual([pick('b', 'telnet'), pick('c', 'both')]);
  });
});
