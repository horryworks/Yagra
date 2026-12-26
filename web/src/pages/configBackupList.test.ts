// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { ConfigBackupRow } from '../types/api';
import { specColumns } from '../lib/columnFilter';
import { applyFilters } from '../lib/filterPredicate';
import { configBackupFilters, modelsIn, NO_MODEL } from './configBackupFilters';
import { countsOf, defaultFilter, fetchTargets, loginHolds, openingFilter, planSwitch, rowsIn, sharedNextLogin, stateOf, tryTargets } from './configBackupList';

function row(id: string, over: Partial<ConfigBackupRow>): ConfigBackupRow {
  return {
    node_id: id,
    name: id,
    group_id: null,
    enabled: false,
    configured: false,
    model: 'ios',
    input: null,
    credential_id: null,
    login_confirmed: false,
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

const running = row('a', { enabled: true, configured: true, input: 'ssh' });
const stopped = row('b', { configured: true, input: 'telnet' });
const fresh = row('c', {});
const noModel = row('d', { configured: true, input: 'ssh', model: null });

describe('config backup list', () => {
  it('puts each row in one state and counts them', () => {
    expect([running, stopped, fresh].map(stateOf)).toEqual(['on', 'off', 'never']);
    expect(countsOf([running, stopped, fresh, noModel])).toEqual({ on: 1, off: 2, never: 1, all: 4 });
    expect(rowsIn([running, stopped, fresh], 'off')).toEqual([stopped]);
    expect(rowsIn([running, stopped, fresh], 'all')).toHaveLength(3);
  });

  it('switches off only what is on', () => {
    expect(planSwitch([running, stopped], false)).toEqual({ ids: ['a'], ask: false });
  });

  it('switches on what is off, and asks first when a model or the logins are missing', () => {
    expect(planSwitch([running, stopped], true)).toEqual({ ids: ['b'], ask: false });
    expect(planSwitch([stopped, fresh], true)).toEqual({ ids: ['b', 'c'], ask: true });
    expect(planSwitch([stopped, noModel], true)).toEqual({ ids: ['b', 'd'], ask: true });
  });
});

describe('narrowing the list', () => {
  const rows = [
    row('a', { name: 'sw-01', group_id: 'rack' }),
    row('b', { name: 'sw-02', group_id: null, model: 'vrp' }),
    row('c', { name: 'ap-01', group_id: 'rack', model: null, configured: true }),
  ];
  const cols = specColumns(
    configBackupFilters(((k: string) => k) as never, modelsIn(rows), (r) => (r.group_id ? 'site-a / rack-1' : '')),
  );
  const ids = (f: Record<string, string>) => applyFilters(rows, cols, f, 0).map((r) => r.node_id);

  it('matches a folder on its whole path, a name, and the absence of a model', () => {
    expect(ids({ folder: 'site-a' })).toEqual(['a', 'c']);
    expect(ids({ node: 'sw' })).toEqual(['a', 'b']);
    expect(ids({ model: NO_MODEL })).toEqual(['c']);
    expect(modelsIn(rows)).toEqual(['ios', 'vrp']);
  });

  it('narrows the switches by on and off, and the results by their own columns', () => {
    const all = [
      row('on', { enabled: true, configured: true, auto_save: true, auto_save_testing: true }),
      row('off', { configured: true }),
      row('nosave', { enabled: true, configured: true, save_supported: false }),
    ];
    const pick = (f: Record<string, string>) => applyFilters(all, cols, f, 0).map((r) => r.node_id);
    expect(pick({ backup: 'off' })).toEqual(['off']);
    expect(pick({ autoSave: 'on' })).toEqual(['on']);
    expect(pick({ autoSave: 'off' })).toEqual([]);
    expect(pick({ saveState: 'login' })).toEqual(['on']);
    // A node switched off has no backup state to match.
    expect(pick({ state: 'trouble,next_login' })).not.toContain('off');
  });
});

describe('the view the list opens on', () => {
  it('is what is backed up once anything is, and everything while nothing is', () => {
    expect(defaultFilter({ on: 2, off: 1, never: 5, all: 8 })).toBe('on');
    expect(defaultFilter({ on: 0, off: 1, never: 5, all: 6 })).toBe('all');
    expect(defaultFilter({ on: 0, off: 0, never: 0, all: 0 })).toBe('on');
  });
});

describe('the view a link opens on', () => {
  it('is everything when the link narrows the Backup switch, and nobody has picked otherwise', () => {
    expect(openingFilter(new URLSearchParams('backup=off'))).toBe('all');
    expect(openingFilter(new URLSearchParams('backup=on&saveState=failed'))).toBe('all');
    expect(openingFilter(new URLSearchParams('saveState=failed'))).toBeNull();
    expect(openingFilter(new URLSearchParams('backup='))).toBeNull();
  });
});

describe('back up now', () => {
  it('takes only a node backed up now, with a working login and nothing under way', () => {
    const on = { enabled: true, configured: true, login_confirmed: true };
    const rows = [
      row('ready', on),
      row('off', { ...on, enabled: false }),
      row('searching', { ...on, login_confirmed: false }),
      row('out', { ...on, pending: true }),
      row('waiting', { ...on, fetch_waiting: true }),
      row('unreached', { ...on, poller: 'no_poller' }),
    ];
    expect(fetchTargets(rows)).toEqual(['ready']);
  });
});

describe('devices held by a login they share (ADR-240 decisions 17 and 18)', () => {
  const held = (id: string, over: Partial<ConfigBackupRow> = {}) =>
    row(id, {
      enabled: true,
      logins_left: true,
      wait_reason: 'login_limit',
      login_failures: 5,
      due_credential_id: 'x',
      try_after: '2026-12-25T08:08:00Z',
      ...over,
    });

  it('gives one line per login, the one holding the most first, with the soonest try', () => {
    const rows = [
      held('a', { due_credential_id: 'y' }),
      held('b'),
      held('c', { try_after: '2026-12-25T08:05:00Z' }),
      held('d', { wait_reason: 'device_limit' }),
      held('e', { fetch_waiting: true }),
    ];
    expect(loginHolds(rows)).toEqual([
      { login: 'x', ids: ['b', 'c'], failures: 5, until: '2026-12-25T08:05:00Z' },
      { login: 'y', ids: ['a'], failures: 5, until: '2026-12-25T08:08:00Z' },
    ]);
    expect(loginHolds([running, stopped])).toEqual([]);
  });

  it('sends on only devices still looking, reachable, and not being tried', () => {
    const rows = [held('a'), held('b', { pending: true }), held('c', { poller: 'no_poller' }), held('d', { logins_left: false })];
    expect(tryTargets(rows).map((r) => r.node_id)).toEqual(['a']);
    expect(sharedNextLogin([held('a'), held('b')])).toBe('x');
    expect(sharedNextLogin([held('a'), held('b', { due_credential_id: 'y' })])).toBeNull();
  });
});
