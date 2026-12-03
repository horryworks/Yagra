// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import {
  FLOW_RECEPTIONS,
  RECEPTION_NAME,
  firstRowError,
  receptionOutcome,
  receptionSettled,
  withRowError,
} from './flowReception';

describe('receptionSettled', () => {
  it('waits for a listener after switching on', () => {
    expect(receptionSettled({ enabled: true, listening_pollers: 0 })).toBe(false);
    expect(receptionSettled({ enabled: true, listening_pollers: 1 })).toBe(true);
  });

  it('waits for every listener to go after switching off', () => {
    expect(receptionSettled({ enabled: false, listening_pollers: 2 })).toBe(false);
    expect(receptionSettled({ enabled: false, listening_pollers: 0 })).toBe(true);
  });
});

describe('FLOW_RECEPTIONS', () => {
  it('names every switch, NetFlow first', () => {
    expect(FLOW_RECEPTIONS).toEqual(['netflow', 'sflow']);
    for (const kind of FLOW_RECEPTIONS) expect(RECEPTION_NAME[kind]).not.toBe('');
  });
});

describe('row errors', () => {
  it('a row that loads does not clear the other row’s failure', () => {
    const failed = withRowError({}, 'sflow', 'sFlow failed');
    const after = withRowError(failed, 'netflow', null);
    expect(firstRowError(after)).toBe('sFlow failed');
    expect(firstRowError(withRowError(after, 'sflow', null))).toBeNull();
  });

  it('shows the rows in the order the card draws them', () => {
    const both = withRowError(withRowError({}, 'sflow', 'b'), 'netflow', 'a');
    expect(firstRowError(both)).toBe('a');
  });

  it('keeps the same object when nothing changes, so a re-render does not loop', () => {
    const none = {};
    expect(withRowError(none, 'netflow', null)).toBe(none);
    const one = withRowError(none, 'netflow', 'x');
    expect(withRowError(one, 'netflow', 'x')).toBe(one);
  });
});

describe('receptionOutcome', () => {
  it('waits while the pollers have not caught up with the switch as sent', () => {
    expect(receptionOutcome(true, { enabled: true, listening_pollers: 0 })).toBe('waiting');
    expect(receptionOutcome(false, { enabled: false, listening_pollers: 1 })).toBe('waiting');
  });

  it('is applied once the pollers agree with the switch as sent', () => {
    expect(receptionOutcome(true, { enabled: true, listening_pollers: 1 })).toBe('applied');
    expect(receptionOutcome(false, { enabled: false, listening_pollers: 0 })).toBe('applied');
  });

  it('is reverted when core put the switch back after a failed run', () => {
    expect(receptionOutcome(true, { enabled: false, listening_pollers: 0 })).toBe('reverted');
    expect(receptionOutcome(false, { enabled: true, listening_pollers: 1 })).toBe('reverted');
  });
});
