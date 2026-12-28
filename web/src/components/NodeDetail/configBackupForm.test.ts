// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { AttemptView, ConfigBackupView, SaveRecord } from '../../types/api';
import {
  attemptLine,
  bodyOf,
  orderToSend,
  stopBodyOf,
  canOfferSave,
  cardOf,
  historyRows,
  protocolFact,
  protocolMark,
  protocolsTried,
  lastSuccessAt,
  missingIn,
  saveTriesLogins,
  needsAttention,
  formOf,
  sshOnly,
  withSshOnly,
  isDirty,
  isQuietFetchRefusal,
  isSaving,
  loginLabel,
  loginMark,
  loginsEmptyText,
  openedFrom,
  openingFormOf,
  pickedLogins,
  previousOf,
  refreshMs,
  saveLine,
  shortOid,
  stateLine,
} from './configBackupForm';

const view = (over: Partial<ConfigBackupView> = {}): ConfigBackupView => ({
  available: true,
  enabled: false,
  login_order: null,
  candidates: ['a', 'b', 'c'],
  credential_id: null,
  login_confirmed: false,
  pending: false,
  try_after: null,
  exhausted: false,
  attempts: [],
  login_results: [],
  stale: false,
  input: 'ssh',
  scan_mode: 'normal',
  model_override: null,
  profile_model: 'ios',
  readiness: 'off',
  status: null,
  models: ['ios', 'nxos'],
  save_supported: true,
  auto_save: false,
  auto_save_testing: false,
  saves: [],
  ...over,
});

const save = (over: Partial<SaveRecord>): SaveRecord => ({
  id: 's1',
  origin: 'person',
  state: 'saved',
  requested_at: '2026-10-31T10:00:00Z',
  kept_startup: true,
  ...over,
});

describe('config save (ADR-222)', () => {
  const ready = view({ enabled: true, login_confirmed: true, readiness: 'ready', credential_id: 'b' });

  it('offers the button only for a backed-up node with a working login and a savable model', () => {
    expect(canOfferSave(ready)).toBe(true);
    expect(canOfferSave({ ...ready, save_supported: false })).toBe(false);
    expect(canOfferSave({ ...ready, login_confirmed: false })).toBe(false);
    expect(canOfferSave({ ...ready, enabled: false })).toBe(false);
    expect(canOfferSave({ ...ready, readiness: 'no_poller' })).toBe(false);
    expect(canOfferSave({ ...ready, available: false })).toBe(false);
  });

  it('keeps the button, held, while a save is waiting or running, and reads again fast meanwhile', () => {
    for (const state of ['pending', 'running'] as const) {
      const v = { ...ready, saves: [save({ state })] };
      expect(canOfferSave(v)).toBe(true);
      expect(isSaving(v)).toBe(true);
      // Not the main action while it cannot be pressed, even on a node read as unsaved.
      const unsaved = { since: '2026-10-31T10:00:00Z', checked_at: '2026-10-31T10:00:00Z', has_output: true };
      expect(cardOf({ ...v, unsaved })).toMatchObject({ main: null, also: ['fetch', 'save'] });
      expect(refreshMs(v)).toBe(3_000);
    }
    expect(isSaving({ ...ready, saves: [save({ state: 'saved' })] })).toBe(false);
    expect(refreshMs({ ...ready, saves: [save({ state: 'saved' })] })).toBeUndefined();
  });

  it('names a failure by its kind and a missing kind as other', () => {
    expect(saveLine(save({ state: 'saved' }))).toEqual({ key: 'config.saves.state.saved', tone: 'ok' });
    expect(saveLine(save({ state: 'failed', failure: 'denied' })).key).toBe(
      'config.saves.failure.denied',
    );
    expect(saveLine(save({ state: 'failed' })).key).toBe('config.saves.failure.other');
    expect(saveLine(save({ state: 'running' })).tone).toBe('busy');
  });
});

const attempt = (over: Partial<AttemptView>): AttemptView => ({
  at: '2026-10-22T10:00:00Z',
  credential_id: 'b',
  outcome: 'success',
  new_version: null,
  ...over,
});

describe('config backup form (ADR-210)', () => {
  it('opens as what is stored and sends the default order and "from the profile" as null', () => {
    const form = formOf(view());
    expect(form).toEqual({ order: null, input: 'ssh', model: '', scanMode: 'normal' });
    expect(bodyOf(form, true, [])).toEqual({
      enabled: true,
      login_order: null,
      input: 'ssh',
      model_override: null,
      scan_mode: 'normal',
    });
    const picked = { ...form, order: ['c', 'a'], model: 'nxos', scanMode: 'rapid' as const };
    expect(bodyOf(picked, false, [])).toEqual({
      enabled: false,
      login_order: ['c', 'a'],
      input: 'ssh',
      model_override: 'nxos',
      scan_mode: 'rapid',
    });
  });

  it('opens a stored unknown input as the default, which is then a change', () => {
    const v = view({ input: 'unknown' });
    expect(formOf(v).input).toBe('ssh_then_telnet');
  });

  it('the SSH-only box keeps a node off telnet, and unticking it lets Yagra search (ADR-242)', () => {
    const auto = formOf(view({ input: 'ssh_then_telnet' }));
    expect(sshOnly(auto)).toBe(false);
    const on = withSshOnly(auto, true);
    expect(on.input).toBe('ssh');
    expect(sshOnly(on)).toBe(true);
    expect(withSshOnly(on, false).input).toBe('ssh_then_telnet');
    // telnet only (an API client set it) shows unticked and stays telnet only.
    const telnet = formOf(view({ input: 'telnet' }));
    expect(sshOnly(telnet)).toBe(false);
    expect(withSshOnly(telnet, false).input).toBe('telnet');
    expect(bodyOf(on, true, []).input).toBe('ssh');
  });

  it('opens a mode it does not know as the most careful one', () => {
    expect(formOf(view({ scan_mode: 'unknown' })).scanMode).toBe('slow');
    const v = view({ enabled: true, scan_mode: 'slow' });
    expect(isDirty({ ...formOf(v), scanMode: 'rapid' }, v, [])).toBe(true);
  });

  it('is dirty only when something differs, the order included', () => {
    const v = view({ enabled: true, login_order: ['a', 'b'] });
    expect(isDirty(formOf(v), v, [])).toBe(false);
    expect(isDirty({ ...formOf(v), input: 'telnet' }, v, [])).toBe(true);
    expect(isDirty({ ...formOf(v), order: ['b', 'a'] }, v, [])).toBe(true);
    expect(isDirty({ ...formOf(v), order: null }, v, [])).toBe(true);
  });

  it('ticks every candidate until the node has an order of its own', () => {
    const v = view();
    expect(pickedLogins(formOf(v), v)).toEqual(['a', 'b', 'c']);
    expect(pickedLogins({ ...formOf(v), order: ['c'] }, v)).toEqual(['c']);
  });
});

describe('starting from picked logins (ADR-240 Inc.2)', () => {
  it('opens a node that is off and never had an order with nothing ticked, and cannot start it', () => {
    const v = view();
    const form = openingFormOf(v);
    expect(form.order).toEqual([]);
    expect(missingIn(form, v)).toBe('login');
    expect(missingIn({ ...form, order: ['b'] }, v)).toBeNull();
    // A node stored with null (every CLI login) can still start, and is sent as stored.
    expect(missingIn({ ...form, order: null }, v)).toBeNull();
    expect(bodyOf({ ...form, order: null }, true, ['a', 'b', 'c']).login_order).toBeNull();
  });

  it('asks for the model first when neither the profile nor the form names one (decision 24)', () => {
    const v = view({ profile_model: null });
    const form = openingFormOf(v);
    expect(missingIn(form, v)).toBe('model');
    expect(missingIn({ ...form, model: 'nxos' }, v)).toBe('login');
    expect(missingIn({ ...form, model: 'nxos', order: ['a'] }, v)).toBeNull();
  });

  it('says a save tries the logins when their order changes or every one had failed (decision 26)', () => {
    const tryOrder = ['a', 'b', 'c'];
    const on = view({ enabled: true, readiness: 'ready', login_confirmed: true, login_order: ['a', 'b'] });
    const form = formOf(on);
    expect(saveTriesLogins(form, on, tryOrder)).toBe(false);
    expect(saveTriesLogins({ ...form, scanMode: 'rapid', model: 'nxos' }, on, tryOrder)).toBe(false);
    expect(saveTriesLogins({ ...form, order: ['b', 'a'] }, on, tryOrder)).toBe(true);
    // Every login ticked in the try order is what null already means, so nothing is tried again.
    const all = { ...on, login_order: null };
    expect(saveTriesLogins({ ...form, order: ['a', 'b', 'c'] }, all, tryOrder)).toBe(false);
    expect(saveTriesLogins(form, { ...on, login_confirmed: false, exhausted: true }, tryOrder)).toBe(true);
  });

  // ADR-240 decision 15: every login ticked in the try order follows Credentials & secrets.
  it('saves every login ticked in the try order as null, and any other order as its ids', () => {
    const tryOrder = ['a', 'b', 'c'];
    expect(orderToSend(['a', 'b', 'c'], tryOrder)).toBeNull();
    // Some of them, or all of them in an order of the node's own, stay as picked.
    expect(orderToSend(['a', 'b'], tryOrder)).toEqual(['a', 'b']);
    expect(orderToSend(['c', 'a', 'b'], tryOrder)).toEqual(['c', 'a', 'b']);
    expect(orderToSend([], tryOrder)).toEqual([]);
    expect(orderToSend(null, tryOrder)).toBeNull();
    // Before the logins are read nothing is known about the try order: nothing becomes null.
    expect(orderToSend(['a'], [])).toEqual(['a']);
    expect(orderToSend([], [])).toEqual([]);
    const form = formOf(view());
    expect(bodyOf({ ...form, order: ['a', 'b', 'c'] }, true, tryOrder).login_order).toBeNull();
    expect(bodyOf({ ...form, order: ['b', 'a', 'c'] }, true, tryOrder).login_order).toEqual(['b', 'a', 'c']);
  });

  it('switches off with the order exactly as stored, a copy of the whole try order included', () => {
    const copy = view({ enabled: true, login_order: ['a', 'b', 'c'] });
    expect(stopBodyOf(copy)).toEqual({ ...bodyOf(formOf(copy), false, []), login_order: ['a', 'b', 'c'] });
    expect(stopBodyOf(view({ enabled: true, login_order: null })).login_order).toBeNull();
    expect(stopBodyOf(copy).enabled).toBe(false);
  });

  it('counts a stored copy of the whole try order as unsaved, and all ticked over null as saved', () => {
    const tryOrder = ['a', 'b', 'c'];
    const copy = view({ login_order: ['a', 'b', 'c'] });
    expect(isDirty(formOf(copy), copy, tryOrder)).toBe(true);
    const all = view({ login_order: null });
    expect(isDirty({ ...formOf(all), order: ['a', 'b', 'c'] }, all, tryOrder)).toBe(false);
    const own = view({ login_order: ['c', 'a'] });
    expect(isDirty(formOf(own), own, tryOrder)).toBe(false);
  });

  it('keeps an order chosen before, and a node that is on opens as stored', () => {
    expect(openingFormOf(view({ login_order: ['c', 'a'] })).order).toEqual(['c', 'a']);
    expect(openingFormOf(view({ enabled: true })).order).toBeNull();
  });

  it('opens again only when what is stored changed, not on every re-read', () => {
    const waiting = view({ enabled: true, auto_save_testing: true, login_order: ['a'] });
    const from = openedFrom('n1', waiting);
    expect(openedFrom('n1', { ...waiting, auto_save_testing: false, pending: true })).toBe(from);
    expect(openedFrom('n1', { ...waiting, model_override: 'nxos' })).not.toBe(from);
    expect(openedFrom('n1', { ...waiting, login_order: ['b'] })).not.toBe(from);
    expect(openedFrom('n1', { ...waiting, enabled: false })).not.toBe(from);
    expect(openedFrom('n2', waiting)).not.toBe(from);
  });

  it('marks each login: tried, waiting its turn, how its last try ended, or not tried', () => {
    const searching = view({
      enabled: true,
      readiness: 'ready',
      credential_id: 'b',
      pending: true,
      login_results: [attempt({ credential_id: 'a', outcome: 'auth_failed' })],
    });
    expect(loginMark(searching, 'a')).toEqual({ key: 'config.loginMark.auth_failed', tone: 'bad' });
    expect(loginMark(searching, 'b')).toEqual({ key: 'config.loginMark.trying', tone: 'busy' });
    expect(loginMark(searching, 'c')).toEqual({ key: 'config.loginMark.waiting', tone: 'none' });
    // Between tries the one handed out is waiting too, and so is every one before the first try.
    expect(loginMark({ ...searching, pending: false }, 'b')?.key).toBe('config.loginMark.waiting');
    const fresh = view({ enabled: true, readiness: 'ready' });
    expect(['a', 'b', 'c'].map((id) => loginMark(fresh, id)?.key)).toEqual(Array(3).fill('config.loginMark.waiting'));
    // Once a login works, or the search has ended, the rest were not tried.
    const found = {
      ...searching,
      pending: false,
      login_confirmed: true,
      login_results: [attempt({ credential_id: 'b', outcome: 'success' }), ...searching.login_results],
    };
    expect(loginMark(found, 'b')).toEqual({ key: 'config.loginMark.success', tone: 'ok' });
    expect(loginMark(found, 'a')?.key).toBe('config.loginMark.auth_failed');
    expect(loginMark(found, 'c')).toEqual({ key: 'config.loginMark.untried', tone: 'none' });
    expect(loginMark({ ...found, login_confirmed: false, exhausted: true }, 'c')?.key).toBe('config.loginMark.untried');
    // Another failure is told from a refusal; a device that does not answer says nothing against it.
    const ended = (outcome: 'other' | 'unreachable') =>
      loginMark({ ...found, login_results: [attempt({ credential_id: 'b', outcome })] }, 'b');
    expect(ended('other')).toEqual({ key: 'config.loginMark.other', tone: 'bad' });
    expect(ended('unreachable')?.tone).toBe('none');
  });

  it('reads one word out of a login tried over SSH and telnet: the newest that says something', () => {
    const both = view({
      enabled: true,
      login_results: [
        attempt({ credential_id: 'a', outcome: 'auth_failed', input: 'ssh' }),
        attempt({ credential_id: 'a', outcome: 'unreachable', input: 'telnet', at: '2026-10-22T11:00:00Z' }),
        attempt({ credential_id: 'b', outcome: 'auth_failed', input: 'ssh' }),
        attempt({ credential_id: 'b', outcome: 'success', input: 'telnet', at: '2026-10-22T11:00:00Z' }),
      ],
    });
    expect(loginMark(both, 'a')?.key).toBe('config.loginMark.auth_failed');
    expect(loginMark(both, 'b')?.key).toBe('config.loginMark.success');
  });

  it('says per protocol how each login ended, and only the protocol in turn has logins waiting', () => {
    const telnet = view({
      enabled: true,
      input: 'ssh_then_telnet',
      protocol: 'telnet',
      credential_id: 'a',
      pending: true,
      login_results: [
        attempt({ credential_id: 'a', outcome: 'auth_failed', input: 'ssh' }),
        attempt({ credential_id: 'b', outcome: 'auth_failed', input: 'ssh' }),
      ],
    });
    const said = (v: ConfigBackupView, id: string) =>
      protocolsTried(v.input).map((p) => protocolMark(v, id, p).key.split('.').at(-1));
    expect(said(telnet, 'a')).toEqual(['auth_failed', 'trying']);
    expect(said(telnet, 'b')).toEqual(['auth_failed', 'waiting']);
    expect(said(telnet, 'c')).toEqual(['untried', 'waiting']);
    // On SSH the telnet column promises nothing: it is used only if every login fails first.
    expect(said({ ...telnet, protocol: 'ssh', pending: false, login_results: [] }, 'c')).toEqual(['waiting', 'untried']);
    expect(said({ ...telnet, exhausted: true, pending: false }, 'c')).toEqual(['untried', 'untried']);
    expect(protocolsTried('ssh')).toEqual(['ssh']);
    expect(protocolsTried('unknown')).toEqual(['ssh', 'telnet']);
  });

  it('says nothing while off, or for a login the node does not try', () => {
    expect(loginMark(view({ login_results: [attempt({ credential_id: 'a' })] }), 'a')).toBeNull();
    expect(loginMark(view({ enabled: true }), 'z')).toBeNull();
  });
});

describe('an empty login picker', () => {
  const t = (key: string) => `<${key}>`;
  it('says it is reading, that the read failed, or that there is no login', () => {
    expect(loginsEmptyText({ loading: true, error: null }, t)).toBe('<common:loading>');
    expect(loginsEmptyText({ loading: false, error: 'Logins could not load' }, t)).toBe(
      'Logins could not load',
    );
    expect(loginsEmptyText({ loading: false, error: null }, t)).toBe('<config.noLogins>');
  });
});

describe('naming a login', () => {
  it('uses the name when it is known, else its place in the order, else says it is gone', () => {
    const names = new Map([['a', 'ops-a']]);
    expect(loginLabel('a', names, ['a', 'b'])).toEqual({ kind: 'name', name: 'ops-a' });
    expect(loginLabel('b', names, ['a', 'b'])).toEqual({ kind: 'index', index: 2 });
    expect(loginLabel('z', names, ['a', 'b'])).toEqual({ kind: 'gone' });
    expect(loginLabel(null, names, ['a'])).toEqual({ kind: 'gone' });
  });
});

describe('the state line', () => {
  it('says off, then why it is not fetched, before anything else', () => {
    expect(stateLine(view()).key).toBe('config.readiness.off');
    expect(stateLine(view({ enabled: true, readiness: 'no_model' })).key).toBe(
      'config.readiness.no_model',
    );
  });

  it('names the login being tried and its place among the candidates', () => {
    const line = stateLine(
      view({ enabled: true, readiness: 'ready', pending: true, credential_id: 'b' }),
    );
    expect(line).toEqual({
      key: 'config.state.trying',
      login: 'b',
      params: { n: 2, total: 3 },
      tone: 'busy',
    });
    const known = stateLine(
      view({
        enabled: true,
        readiness: 'ready',
        pending: true,
        credential_id: 'b',
        login_confirmed: true,
      }),
    );
    expect(known.key).toBe('config.state.fetching');
  });

  it('says no login worked, else what the last attempt did, else that it waits', () => {
    const on = { enabled: true, readiness: 'ready' as const };
    expect(stateLine(view({ ...on, exhausted: true })).key).toBe('config.state.exhausted');
    // Stopped because the device went on not answering, which is not "no login worked".
    expect(
      stateLine(
        view({ ...on, exhausted: true, attempts: [attempt({ outcome: 'unreachable' })] }),
      ).key,
    ).toBe('config.state.gaveUp');
    // Telnet that does not connect once SSH refused every login is a closed port, not silence.
    const closed = [
      attempt({ outcome: 'unreachable', input: 'telnet' }),
      attempt({ outcome: 'auth_failed', input: 'ssh' }),
    ];
    expect(stateLine(view({ ...on, exhausted: true, attempts: closed })).key).toBe('config.state.exhausted');
    // Core counts a fetch that never reported back as a failed login, so the pass ends the same way.
    const lost = [closed[0], attempt({ outcome: 'lost', input: 'ssh' })];
    expect(stateLine(view({ ...on, exhausted: true, attempts: lost })).key).toBe('config.state.exhausted');
    // Silent over both, whatever came before, is still a device that stopped answering.
    const silent = [closed[0], attempt({ outcome: 'unreachable', input: 'ssh' }), closed[1]];
    expect(stateLine(view({ ...on, exhausted: true, attempts: silent })).key).toBe('config.state.gaveUp');
    expect(stateLine(view({ ...on, attempts: [attempt({ new_version: true })] })).key).toBe(
      'config.result.newVersion',
    );
    expect(stateLine(view(on)).key).toBe('config.state.waiting');
  });
});

describe('an attempt', () => {
  it('tells a new version from no change, and names the login that was refused', () => {
    expect(attemptLine(attempt({ new_version: true })).key).toBe('config.result.newVersion');
    expect(attemptLine(attempt({ new_version: false })).key).toBe('config.result.noChange');
    expect(attemptLine(attempt({})).key).toBe('config.outcome.success');
    expect(attemptLine(attempt({ outcome: 'auth_failed' }))).toEqual({
      key: 'config.outcome.auth_failed',
      login: 'b',
      tone: 'bad',
    });
    // A device that did not answer is not a failed login.
    expect(attemptLine(attempt({ outcome: 'unreachable' })).tone).toBe('none');
  });
});

describe('reading again', () => {
  it('is fast while a fetch is out, slow while a login is looked for, off once settled', () => {
    expect(refreshMs(null)).toBeUndefined();
    expect(refreshMs(view())).toBeUndefined();
    expect(refreshMs(view({ enabled: true, pending: true }))).toBe(3_000);
    expect(refreshMs(view({ enabled: true }))).toBe(30_000);
    expect(refreshMs(view({ enabled: true, login_confirmed: true }))).toBeUndefined();
    expect(refreshMs(view({ enabled: true, exhausted: true }))).toBeUndefined();
  });

  it('treats an already-running fetch as nothing to report, and anything else as an error', () => {
    expect(isQuietFetchRefusal(409, 'config_backup_pending')).toBe(true);
    expect(isQuietFetchRefusal(409, 'config_backup_not_ready')).toBe(true);
    expect(isQuietFetchRefusal(409, 'config_backup_busy')).toBe(false);
    expect(isQuietFetchRefusal(429, 'config_backup_wait')).toBe(false);
    expect(isQuietFetchRefusal(502, 'oxidized_unreachable')).toBe(false);
  });
});

describe('versions', () => {
  const versions = [
    { oid: 'c'.repeat(40), stored_at: null },
    { oid: 'b'.repeat(40), stored_at: null },
    { oid: 'a'.repeat(40), stored_at: null },
  ];
  it('compares a version with the one stored before it, and the oldest with nothing', () => {
    expect(previousOf(versions, 'c'.repeat(40))).toBe('b'.repeat(40));
    expect(previousOf(versions, 'a'.repeat(40))).toBeNull();
    expect(previousOf(versions, 'z')).toBeNull();
    expect(shortOid('abcdef0123456789')).toBe('abcdef01');
  });
});

describe('the status card (ADR-240)', () => {
  const now = Date.parse('2026-11-06T12:00:00Z');
  const hoursAgo = (h: number) => new Date(now - h * 3600_000).toISOString();
  const working = view({ enabled: true, readiness: 'ready', login_confirmed: true, credential_id: 'b' });

  it('asks for attention while the last automatic save failed, and only while it is switched on (ADR-222 Inc.11)', () => {
    const auto = (state: SaveRecord['state']): SaveRecord => ({
      id: 's',
      origin: 'auto',
      state,
      failure: state === 'failed' ? 'denied' : undefined,
      requested_at: hoursAgo(1),
      kept_startup: false,
    });
    const person: SaveRecord = { ...auto('saved'), id: 'p', origin: 'person' };
    expect(cardOf({ ...working, auto_save: true, saves: [auto('failed')] })).toMatchObject({
      kind: 'fix',
      line: { key: 'config.card.autoSaveFailed' },
    });
    // A person's save after it is not Yagra's own: the failure still stands.
    expect(cardOf({ ...working, auto_save: true, saves: [person, auto('failed')] }).kind).toBe('fix');
    expect(cardOf({ ...working, auto_save: true, saves: [auto('saved')] }).kind).toBe('ok');
    expect(cardOf({ ...working, auto_save: false, saves: [auto('failed')] }).kind).toBe('ok');
  });

  it('is off, then a problem with its one fix, before anything about fetching', () => {
    expect(cardOf(view()).kind).toBe('off');
    const noModel = cardOf(view({ enabled: true, readiness: 'no_model' }));
    expect(noModel).toMatchObject({ kind: 'fix', main: 'pickModel', line: { key: 'config.readiness.no_model' } });
    expect(cardOf(view({ enabled: true, readiness: 'no_credential' })).main).toBe('addLogin');
    expect(cardOf(view({ enabled: true, readiness: 'address_changed' })).main).toBe('resave');
    expect(cardOf(view({ enabled: true, readiness: 'relay_refused' })).main).toBe('pollers');
  });

  it('is busy while a fetch is out or a login is still being looked for', () => {
    expect(cardOf({ ...working, pending: true })).toMatchObject({
      kind: 'busy',
      line: { key: 'config.state.fetching' },
    });
    // Between two tries the card names which login is next and how many there are (ADR-240 Inc.2).
    const next = cardOf({ ...working, login_confirmed: false });
    expect(next).toMatchObject({ kind: 'busy', line: { key: 'config.card.searchingN' } });
    expect(next.line.params).toEqual({ n: working.candidates.indexOf(working.credential_id ?? '') + 1, total: 3 });
    expect(cardOf({ ...working, login_confirmed: false, credential_id: null }).line.key).toBe('config.card.searching');
    // Core names the login that is next, even before one was tried (decision 17).
    const id = working.candidates[1] ?? '';
    expect(cardOf({ ...working, login_confirmed: false, credential_id: null, due_credential_id: id }).line).toMatchObject({
      key: 'config.card.nextLogin',
      login: id,
      params: { n: 2, total: 3 },
    });
  });

  it('offers a new login only when every login was refused, not when the device went quiet', () => {
    const refused = { ...working, login_confirmed: false, exhausted: true, attempts: [attempt({ outcome: 'auth_failed' })] };
    expect(cardOf(refused)).toMatchObject({ main: 'changeLogins', also: ['search'], menu: ['stop'] });
    const quiet = { ...refused, attempts: [attempt({ outcome: 'unreachable' })] };
    expect(cardOf(quiet)).toMatchObject({ kind: 'fix', main: 'search', also: [], line: { key: 'config.state.gaveUp' } });
  });

  it("is stale on core's verdict, offering a fetch for a working login and a new search otherwise", () => {
    expect(cardOf(working).kind).toBe('ok');
    expect(cardOf({ ...working, stale: true })).toMatchObject({ kind: 'fix', main: 'fetch', line: { key: 'config.card.stale' } });
    // The alert is open for a node still looking for a login too, so the card says so rather than "searching".
    expect(cardOf({ ...working, login_confirmed: false, stale: true })).toMatchObject({ kind: 'fix', main: 'search' });
    // A fetch out is said first.
    expect(cardOf({ ...working, pending: true, stale: true }).kind).toBe('busy');
  });

  it('makes Try now the main action only while the next login is held back', () => {
    const looking = { ...working, login_confirmed: false };
    expect(cardOf(looking).main).toBeNull();
    const held = { ...looking, try_after: hoursAgo(-1), due_credential_id: 'b' };
    expect(cardOf(held)).toMatchObject({ kind: 'busy', main: 'tryNow', menu: ['search', 'stop'] });
    expect(cardOf({ ...held, stale: true })).toMatchObject({ kind: 'fix', main: 'tryNow', also: [], menu: ['search', 'stop'] });
    // Due and only waiting its turn: a new search would start over from SSH, so it stays in the menu.
    expect(cardOf({ ...held, try_after: null, stale: true })).toMatchObject({ main: null, menu: ['search', 'stop'] });
  });

  it('names SSH or telnet with the login it is next for, and alone only once it is in use', () => {
    const next = { ...working, login_confirmed: false, protocol: 'telnet' as const, due_credential_id: 'b' };
    const fact = (v: ConfigBackupView) => protocolFact(v, cardOf(v).line);
    // The card's own line already says which login is next, over what.
    expect(cardOf(next).line.key).toBe('config.card.nextLogin');
    expect(fact(next)).toBeNull();
    expect(fact({ ...next, stale: true })).toBe('next');
    expect(fact({ ...next, pending: true })).toBe('inUse');
    expect(fact({ ...next, login_confirmed: true })).toBe('inUse');
    expect(fact({ ...next, exhausted: true })).toBeNull();
  });

  it('makes saving stand out while unsaved or after a failed automatic save, and keeps it beside otherwise', () => {
    const savable = { ...working, save_supported: true };
    const unsaved = { since: hoursAgo(3), checked_at: hoursAgo(1), has_output: true };
    expect(cardOf(savable)).toMatchObject({ main: null, also: ['fetch', 'save'], menu: ['search', 'stop'] });
    expect(cardOf({ ...savable, unsaved })).toMatchObject({ main: 'save', also: ['fetch'], menu: ['search', 'stop'] });
    // A problem keeps its own way out in front; the save goes beside it.
    expect(cardOf({ ...savable, unsaved, stale: true })).toMatchObject({ main: 'fetch', also: ['save'] });
    expect(cardOf({ ...savable, auto_save: true, saves: [save({ origin: 'auto', state: 'failed' })] })).toMatchObject({
      main: 'save',
      also: ['fetch'],
    });
    expect(cardOf({ ...savable, save_supported: false, unsaved }).main).toBeNull();
  });

  it('offers no new search while a fetch is out, and no action in two places', () => {
    expect(cardOf({ ...working, pending: true })).toMatchObject({ main: null, also: ['cancelFetch', 'save'] });
    expect(cardOf({ ...working, pending: true }).menu).not.toContain('search');
    expect(cardOf(view()).menu).toEqual([]);
    const unsaved = { since: hoursAgo(3), checked_at: hoursAgo(1), has_output: true };
    const bools = [false, true];
    let seen = 0;
    for (const pending of bools)
      for (const exhausted of bools)
        for (const stale of bools)
          for (const login_confirmed of bools)
            for (const held of bools)
              for (const dirty of bools) {
                const c = cardOf({
                  ...working,
                  save_supported: true,
                  pending,
                  exhausted,
                  stale,
                  login_confirmed,
                  try_after: held ? hoursAgo(-1) : null,
                  due_credential_id: held ? 'b' : null,
                  unsaved: dirty ? unsaved : undefined,
                });
                const all = [c.main, ...c.also, ...c.menu].filter((a) => a !== null);
                expect(new Set(all).size).toBe(all.length);
                expect(all).toContain('stop');
                seen += 1;
              }
    expect(seen).toBe(64);
  });

  it('reads the last success from core first, then from the attempts, then from the newest version', () => {
    const v = [{ oid: 'x', stored_at: hoursAgo(5) }];
    expect(lastSuccessAt(view({ last_success_at: hoursAgo(80), attempts: [attempt({ outcome: 'unreachable' })] }), v)).toBe(hoursAgo(80));
    expect(lastSuccessAt(view({ attempts: [attempt({ outcome: 'auth_failed' }), { ...attempt({ outcome: 'success' }), at: hoursAgo(1) }] }), v)).toBe(
      hoursAgo(1),
    );
    expect(lastSuccessAt(view({ attempts: [attempt({ outcome: 'auth_failed' })] }), v)).toBe(hoursAgo(5));
    expect(lastSuccessAt(view(), [])).toBeNull();
  });

  it('puts the dot on the tab for a problem or an unsaved device, never on a switched-off one', () => {
    expect(needsAttention(null)).toBe(false);
    expect(needsAttention(working)).toBe(false);
    expect(needsAttention({ ...working, readiness: 'no_poller' })).toBe(true);
    const unsaved = { since: hoursAgo(3), checked_at: hoursAgo(1), has_output: true };
    expect(needsAttention({ ...working, unsaved })).toBe(true);
    expect(needsAttention({ ...working, unsaved, enabled: false })).toBe(false);
    expect(needsAttention({ ...working, readiness: 'no_poller', available: false })).toBe(false);
    // The dot follows the card: a node core calls stale wears it whatever its newest attempts say.
    expect(needsAttention({ ...working, stale: true, attempts: [attempt({ outcome: 'unreachable' })] })).toBe(true);
  });
});

describe('the history (ADR-240)', () => {
  const versions = [
    { oid: 'v2', stored_at: '2026-11-05T03:00:00Z' },
    { oid: 'v1', stored_at: '2026-11-01T03:00:00Z' },
  ];
  const attempts = [
    { ...attempt({ outcome: 'success' }), at: '2026-11-06T03:00:00Z', new_version: false },
    { ...attempt({ outcome: 'success' }), at: '2026-11-05T03:00:00Z', new_version: true },
    { ...attempt({ outcome: 'success' }), at: '2026-11-04T03:00:00Z', new_version: false },
    { ...attempt({ outcome: 'success' }), at: '2026-11-03T03:00:00Z', new_version: false },
    { ...attempt({ outcome: 'unreachable' }), at: '2026-11-02T14:00:00Z' },
  ];
  const saves = [save({ requested_at: '2026-11-05T03:01:00Z' })];

  it('merges the three records newest first, every attempt in a row of its own', () => {
    const rows = historyRows(versions, saves, attempts, 'all');
    expect(rows.map((r) => r.kind)).toEqual(['attempt', 'save', 'version', 'attempt', 'attempt', 'attempt', 'attempt', 'version']);
    expect(rows[2]).toMatchObject({ oid: 'v2', prev: 'v1' });
    expect(rows[7]).toMatchObject({ oid: 'v1', prev: null });
  });

  it('folds each run of unchanged fetches into one row under "changes"', () => {
    const rows = historyRows(versions, saves, attempts, 'changes');
    expect(rows.map((r) => (r.kind === 'same' ? `same×${r.count}` : r.kind))).toEqual([
      'same×1',
      'save',
      'version',
      'same×2',
      'attempt',
      'version',
    ]);
    // Folding builds new rows: asking again gives the same counts.
    expect(historyRows(versions, saves, attempts, 'changes')).toEqual(rows);
  });

  it('folds a run of failures under "changes" and lists every try under "login attempts"', () => {
    const tries = [6, 5, 4, 3].map((h) => attempt({ outcome: 'auth_failed', at: `2026-11-06T0${h}:00:00Z` }));
    expect(historyRows([], [], tries, 'changes')).toEqual([
      { kind: 'failed', at: '2026-11-06T06:00:00Z', count: 4, open: false },
    ]);
    // Older failures not read yet: the count is a floor, and says so.
    expect(historyRows([], [], tries, 'changes', true)).toMatchObject([{ count: 4, open: true }]);
    expect(historyRows([], [], tries.slice(0, 1), 'changes').map((r) => r.kind)).toEqual(['attempt']);
    // A save between two runs keeps them apart, and so does a backup someone cancelled.
    const cut = [...tries.slice(0, 2), attempt({ outcome: 'cancelled', at: '2026-11-06T04:30:00Z' }), ...tries.slice(2)];
    expect(historyRows([], [], cut, 'changes', true)).toMatchObject([
      { kind: 'failed', count: 2, open: false },
      { kind: 'attempt' },
      { kind: 'failed', count: 2, open: true },
    ]);
    expect(historyRows(versions, saves, tries, 'logins').map((r) => r.at)).toEqual(tries.map((a) => a.at));
  });

  it('puts a version whose time could not be read last, in its own order', () => {
    const rows = historyRows(
      [
        { oid: 'b', stored_at: null },
        { oid: 'a', stored_at: null },
      ],
      saves,
      [],
      'all',
    );
    expect(rows.map((r) => (r.kind === 'version' ? r.oid : r.kind))).toEqual(['save', 'b', 'a']);
  });
});
