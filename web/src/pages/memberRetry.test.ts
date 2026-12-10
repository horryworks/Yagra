// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { MEMBER_RETRY_DELAYS_MS, retryDelayMs } from './memberRetry';

describe('retryDelayMs', () => {
  it('waits longer before each attempt', () => {
    expect([0, 1, 2, 3].map(retryDelayMs)).toEqual([5_000, 15_000, 45_000, 90_000]);
  });

  it('stops after the last attempt, so a folder that stays broken is not asked forever', () => {
    expect(retryDelayMs(MEMBER_RETRY_DELAYS_MS.length)).toBeNull();
    expect(retryDelayMs(100)).toBeNull();
  });

  it('answers nothing for an attempt that cannot be counted', () => {
    expect(retryDelayMs(-1)).toBeNull();
    expect(retryDelayMs(1.5)).toBeNull();
    expect(retryDelayMs(Number.NaN)).toBeNull();
  });

  it('outlasts an upgrade: the waits add up to more than its measured 65 seconds', () => {
    const total = MEMBER_RETRY_DELAYS_MS.reduce((a, b) => a + b, 0);
    expect(total).toBeGreaterThan(65_000);
  });
});
