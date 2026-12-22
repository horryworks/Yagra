// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { censusChip, censusStartsAfterRemoval, currentServer, isShallower } from './censusStatus';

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

describe('the row a write is built from', () => {
  it('is the one just read, or the loaded one when it has gone', () => {
    const loaded = { id: 'a', depth: 'site' };
    const now = { id: 'a', depth: 'room' };
    expect(currentServer([{ id: 'b', depth: 'site' }, now], loaded)).toBe(now);
    expect(currentServer([{ id: 'b', depth: 'site' }], loaded)).toBe(loaded);
  });
});

describe('removing a NetBox server', () => {
  it('starts a waiting Census only when it was the last one and a Census is on', () => {
    expect(censusStartsAfterRemoval(1, [{ enabled: false }, { enabled: true }])).toBe(true);
    expect(censusStartsAfterRemoval(2, [{ enabled: true }])).toBe(false);
    expect(censusStartsAfterRemoval(1, [{ enabled: false }])).toBe(false);
    expect(censusStartsAfterRemoval(1, [])).toBe(false);
  });
});
