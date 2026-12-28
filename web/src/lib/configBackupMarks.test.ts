// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { ConfigBackupRow } from '../types/api';
import { BACKUP_STANDINGS, backupStanding, markOf, marksOf, standingLine } from './configBackupMarks';

const row = (over: Partial<ConfigBackupRow>): ConfigBackupRow => ({
  node_id: 'n1',
    name: 'sw-01',
  enabled: true,
  configured: true,
  credential_id: 'c1',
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
});

const at = '2026-10-22T10:00:00Z';

type Outcome = NonNullable<ConfigBackupRow['last']>['outcome'];
const last = (outcome: Outcome) => ({ last: { at, credential_id: 'c1', outcome, new_version: null } });
const stands = (over: Partial<ConfigBackupRow>) => backupStanding(row({ logins_total: 5, ...over }));

describe('where a backup stands', () => {
  it('says why no poller can carry it, whatever else is true', () => {
    expect(stands({ login_confirmed: true, ...last('success'), poller: 'no_poller' })).toBe('no_poller');
    expect(stands({ pending: true, poller: 'poller_too_old' })).toBe('poller_too_old');
    expect(standingLine(row({ poller: 'relay_refused' })).key).toBe('config.readiness.relay_refused');
  });

  it('tells a search still going from one that ended', () => {
    const left = { logins_left: true };
    expect(stands(left)).toBe('next_login');
    expect(stands({ ...left, pending: true })).toBe('trying');
    expect(stands({ ...left, ...last('auth_failed'), logins_failed: 2 })).toBe('next_login');
    expect(stands({ ...left, ...last('cancelled') })).toBe('next_login');
    expect(stands({ ...last('auth_failed'), logins_failed: 5, logins_all_refused: true })).toBe('none_worked');
    expect(stands({ ...last('other'), logins_failed: 5 })).toBe('none_worked');
    // Telnet did not connect after SSH refused them all: the logins, not a silent device.
    expect(stands({ ...last('unreachable'), logins_failed: 5 })).toBe('none_worked');
    expect(stands({ ...left, ...last('unreachable') })).toBe('unreachable');
    // The last of them is being tried: not over yet.
    expect(stands({ ...last('auth_failed'), logins_failed: 4, pending: true })).toBe('trying');
  });

  it('counts the login being tried or tried next, never past the last', () => {
    const line = (over: Partial<ConfigBackupRow>) => standingLine(row({ logins_total: 5, ...over }));
    expect(line({ logins_left: true })).toEqual({ key: 'config.list.stands.next_login', params: { n: 1, total: 5 } });
    // What holds it back is named when it is a limit (ADR-240 decision 17), not once it is being tried.
    const held = { logins_left: true, wait_reason: 'login_limit' as const };
    expect(line(held)).toEqual({ key: 'config.list.stands.login_limit', params: { n: 1, total: 5 } });
    expect(line({ ...held, wait_reason: 'device_limit' }).key).toBe('config.list.stands.device_limit');
    expect(line({ ...held, wait_reason: 'cancelled' }).key).toBe('config.list.stands.next_login');
    expect(line({ ...held, pending: true }).key).toBe('config.list.stands.trying');
    expect(line({ pending: true, logins_failed: 2 })).toEqual({ key: 'config.list.stands.trying', params: { n: 3, total: 5 } });
    expect(line({ pending: true, logins_failed: 5 }).params).toEqual({ n: 5, total: 5 });
    expect(line({ ...last('auth_failed'), logins_failed: 5, logins_all_refused: true })).toEqual({
      key: 'config.list.stands.none_worked',
      params: { count: 5 },
    });
  });

  it('with a login that works, says what the fetch is doing or how it ended', () => {
    const works = { login_confirmed: true };
    expect(stands({ ...works, ...last('success') })).toBe('ok');
    expect(stands({ ...works, ...last('cancelled') })).toBe('ok');
    expect(stands({ ...works, ...last('success'), pending: true })).toBe('fetching');
    expect(stands({ ...works, ...last('success'), fetch_waiting: true })).toBe('queued');
    expect(stands({ ...works, ...last('lost') })).toBe('lost');
  });

  it('a silent device is said even with logins left, and so is having none to try', () => {
    expect(stands({ ...last('unreachable'), logins_left: true })).toBe('unreachable');
    expect(stands({ logins_total: 0 })).toBe('no_login');
    // Neither moving nor finished: its address changed, say.
    expect(stands({ ...last('auth_failed'), logins_failed: 1 })).toBe('trouble');
  });

  it('sorts what needs a person before what is moving, and that before what is fine', () => {
    expect(BACKUP_STANDINGS[0]).toBe('none_worked');
    expect(BACKUP_STANDINGS.at(-1)).toBe('ok');
  });
});

describe('the tree mark', () => {
  it('takes the backup, or trouble when the automatic save failed beside a good backup', () => {
    const fine = { login_confirmed: true, ...last('success') };
    expect(markOf(row(fine))).toBe('ok');
    expect(markOf(row({ logins_left: true }))).toBe('busy');
    expect(markOf(row({ ...last('auth_failed'), logins_failed: 1, logins_all_refused: true }))).toBe('trouble');
    const failed = row({
      ...fine,
      auto_save: true,
      last_auto_save: { id: 's', origin: 'auto', state: 'failed', failure: 'no_answer', requested_at: at, kept_startup: true },
    });
    expect(markOf(failed)).toBe('trouble');
    expect(backupStanding(failed)).toBe('ok');
  });

  it('is keyed by node', () => {
    expect([...marksOf([row({ node_id: 'a' }), row({ node_id: 'b', pending: true })]).keys()]).toEqual(['a', 'b']);
  });
});
