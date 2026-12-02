// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { FLOW_RECEPTIONS, RECEPTION_NAME, receptionSettled } from './flowReception';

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
