// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { censusChip, isShallower } from './censusStatus';

describe('censusChip', () => {
  const connected = {
    kind: 'connected' as const,
    servers: 1,
    anyEnabled: true,
    lastSyncFailed: false,
    blockedByNetbox: false,
  };

  it('says not configured, connected, paused, failed', () => {
    expect(censusChip({ kind: 'not-configured' }).labelKey).toBe('integrations.status.notConfigured');
    expect(censusChip(connected)).toEqual({ labelKey: 'census.status.connected', count: 1, tone: 'ok' });
    expect(censusChip({ ...connected, anyEnabled: false }).labelKey).toBe(
      'integrations.status.pollingPaused',
    );
    expect(censusChip({ ...connected, lastSyncFailed: true }).labelKey).toBe('census.status.syncFailed');
  });

  it('says blocked before anything else, because nothing else can change while it holds', () => {
    expect(censusChip({ ...connected, lastSyncFailed: true, blockedByNetbox: true }).labelKey).toBe(
      'census.status.blocked',
    );
  });
});

describe('folder depth', () => {
  it('is shallower only when the new depth leaves a level out', () => {
    expect(isShallower('room', 'site')).toBe(true);
    expect(isShallower('building', 'site')).toBe(true);
    expect(isShallower('room', 'building')).toBe(true);
    expect(isShallower('site', 'room')).toBe(false);
    expect(isShallower('building', 'building')).toBe(false);
  });

});
