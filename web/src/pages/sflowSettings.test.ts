// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { sflowSettled } from './sflowSettings';

describe('sflowSettled', () => {
  it('waits for a listener after switching on', () => {
    expect(sflowSettled({ enabled: true, listening_pollers: 0 })).toBe(false);
    expect(sflowSettled({ enabled: true, listening_pollers: 1 })).toBe(true);
  });

  it('waits for every listener to go after switching off', () => {
    expect(sflowSettled({ enabled: false, listening_pollers: 2 })).toBe(false);
    expect(sflowSettled({ enabled: false, listening_pollers: 0 })).toBe(true);
  });
});
