// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { ConfigBackupRow, SaveRecord } from '../types/api';
import {
  autoSaveFailed,
  autoSaveResult,
  autoSaveTargets,
  canAutoSave,
  lastAutoSave,
  listRefreshMs,
  savePlan,
  saveStanding,
  saveTargets,
} from './configAutoSave';

function row(id: string, over: Partial<ConfigBackupRow>): ConfigBackupRow {
  return {
    node_id: id,
    name: 'sw-01',
    enabled: true,
    configured: true,
    model: 'vrp',
    input: 'ssh',
    credential_id: null,
    login_confirmed: true,
    pending: false,
    logins_left: false,
    logins_total: 1,
    logins_failed: 0,
    logins_all_refused: false,
    try_after: null,
    last: null,
    last_success_at: null,
    poller: 'ready',
    auto_save: false,
    auto_save_testing: false,
    fetch_waiting: false,
    save_supported: true,
    last_auto_save: null,
    last_save: null,
    last_saved_at: null,
    ...over,
  };
}

function save(over: Partial<SaveRecord>): SaveRecord {
  return {
    id: 's',
    origin: 'auto',
    state: 'saved',
    requested_at: '2026-11-19T05:56:00Z',
    finished_at: '2026-11-19T05:56:30Z',
    kept_startup: true,
    ...over,
  };
}

describe('automatic save per node', () => {
  it('can be switched only on a node backed up with a model Yagra can save', () => {
    expect(canAutoSave(row('a', {}))).toBe(true);
    expect(canAutoSave(row('b', { enabled: false }))).toBe(false);
    expect(canAutoSave(row('c', { save_supported: false }))).toBe(false);
  });

  it('switches only the rows that would change', () => {
    const rows = [
      row('on', { auto_save: true }),
      row('off', {}),
      row('stopped', { enabled: false }),
      row('asa', { save_supported: false }),
    ];
    expect(autoSaveTargets(rows, true)).toEqual(['off']);
    expect(autoSaveTargets(rows, false)).toEqual(['on']);
  });

  it('reads the newest automatic save, not a person’s', () => {
    const person = save({ id: 'p', origin: 'person' });
    const auto = save({ id: 'a' });
    expect(lastAutoSave([person, auto])?.id).toBe('a');
    expect(lastAutoSave([person])).toBeNull();
  });

  it('marks a failure only while the node is switched on', () => {
    const failed = save({ state: 'failed', failure: 'denied' });
    expect(autoSaveFailed(row('a', { auto_save: true, last_auto_save: failed }))).toBe(true);
    expect(autoSaveFailed(row('a', { auto_save: false, last_auto_save: failed }))).toBe(false);
    expect(autoSaveFailed(row('a', { auto_save: true, last_auto_save: save({}) }))).toBe(false);
    expect(autoSaveFailed(row('a', { auto_save: true }))).toBe(false);
  });

  it('saves only the rows a save can reach, and not one being saved already', () => {
    const works = { login_confirmed: true, poller: 'ready' as const };
    const rows = [
      row('ready', works),
      row('auto', { ...works, auto_save: true, auto_save_testing: true }),
      row('no-login', { ...works, login_confirmed: false }),
      row('no-poller', { ...works, poller: 'no_poller' }),
      row('stopped', { ...works, enabled: false }),
      row('no-command', { ...works, save_supported: false }),
      row('queued', { ...works, last_save: save({ state: 'pending' }) }),
      row('running', { ...works, last_save: save({ state: 'running' }) }),
      row('failed', { ...works, last_save: save({ state: 'failed' }) }),
    ];
    expect(saveTargets(rows)).toEqual(['ready', 'auto', 'failed']);
  });

  it('shows the newest save whoever asked, a waiting test over it, and nothing where there is none', () => {
    const failed = save({ state: 'failed', failure: 'denied' });
    expect(saveStanding(row('a', {}))).toBeNull();
    expect(saveStanding(row('a', { last_save: failed, enabled: false }))).toBeNull();
    expect(saveStanding(row('a', { last_save: { ...failed, origin: 'person' } }))?.kind).toBe('failed');
    expect(saveStanding(row('a', { auto_save: true }))?.kind).toBe('none');
    const waiting = row('a', { auto_save: true, auto_save_testing: true, login_confirmed: true, last_save: failed });
    expect(saveStanding(waiting)?.kind).toBe('testing');
    // A save already asked for is what happens next, so it is said before the test.
    const queued = row('a', { ...waiting, last_save: save({ state: 'pending' }) });
    expect(saveStanding(queued)?.kind).toBe('queued');
    expect(listRefreshMs([row('b', {}), waiting])).toBe(10_000);
    expect(listRefreshMs([row('b', {})])).toBe(30_000);
    expect(listRefreshMs([row('b', { fetch_waiting: true })])).toBe(10_000);
    expect(listRefreshMs([row('b', { last_save: save({ state: 'running' }) })])).toBe(10_000);
  });

  it('says how the last automatic save went', () => {
    expect(autoSaveResult(null)).toEqual({ kind: 'none' });
    expect(autoSaveResult(save({}))).toEqual({ kind: 'saved', at: '2026-11-19T05:56:30Z' });
    expect(autoSaveResult(save({ state: 'failed', failure: 'auth', finished_at: undefined }))).toEqual({
      kind: 'failed',
      at: '2026-11-19T05:56:00Z',
      failure: 'auth',
    });
    expect(autoSaveResult(save({ state: 'failed' }))).toMatchObject({ failure: 'other' });
    expect(autoSaveResult(save({ state: 'running' }))).toEqual({ kind: 'busy' });
  });
});

describe('when the save goes out', () => {
  it('waits for a login rather than its turn where none works yet', () => {
    const waiting = row('a', { auto_save: true, auto_save_testing: true, login_confirmed: false });
    expect(saveStanding(waiting)?.kind).toBe('login');
    expect(listRefreshMs([waiting])).toBe(10_000);
  });

  it('names the login each node saves with, and counts the ones that wait', () => {
    const plan = savePlan([
      { login_confirmed: true, credential_id: 'x', reachable: true },
      { login_confirmed: true, credential_id: 'x', reachable: true },
      { login_confirmed: true, credential_id: 'y', reachable: false },
      { login_confirmed: false, credential_id: 'x', reachable: true },
    ]);
    expect(plan).toEqual({ now: [{ credential_id: 'x', count: 2 }], noLogin: 1, noPoller: 1 });
  });
});
