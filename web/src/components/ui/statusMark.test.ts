// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { STATE_ORDER } from '../../lib/nodeTree';
import { stateMark, unreachableCount } from './statusMark';

describe('stateMark (ADR-276)', () => {
  it('draws unreachable as a plug and every other state as a dot', () => {
    for (const s of STATE_ORDER) {
      expect(stateMark(s)).toBe(s === 'unreachable' ? 'plug' : 'dot');
    }
  });

  it('keeps critical a dot, so the two reds differ by shape', () => {
    expect(stateMark('critical')).not.toBe(stateMark('unreachable'));
  });
});

describe('unreachableCount', () => {
  const counts = { ok: 4, warning: 0, critical: 2, unreachable: 3, unknown: 0, maintenance: 0 };

  it('reads the unreachable count, not critical', () => {
    expect(unreachableCount({ counts })).toBe(3);
  });

  it('counts none while the rollup has not answered', () => {
    expect(unreachableCount(null)).toBe(0);
    expect(unreachableCount(undefined)).toBe(0);
  });
});
