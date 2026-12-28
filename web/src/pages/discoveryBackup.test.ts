// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { ProfileSummary } from '../types/api';
import {
  backupReady,
  hasBackupModel,
  hasSaveModel,
  importBackupOf,
  mayTryLogins,
  rememberedLogins,
  toRemember,
  sysDescrToSend,
} from './discoveryBackup';

const both = (...ids: string[]) => ids.map((id) => ({ id, ssh: true, telnet: true }));

const profile = (id: string, config_models: ProfileSummary['config_models']): ProfileSummary => ({
  id,
  name: id,
  category: 'router',
  fallback: false,
  config_models,
});
const profiles = new Map(
  [
    profile('ios', [{ model: 'ios', can_save: true }]),
    profile('wlc', [
      { sys_descr_word: 'cisco controller', model: 'aireos', can_save: false },
      { sys_descr_word: 'c9800', model: 'ios', can_save: true },
    ]),
    profile('linux', []),
  ].map((p) => [p.id, p]),
);

describe('which devices have a model', () => {
  it('takes the profile alone, or a word of the sysDescr whatever its case', () => {
    expect(hasBackupModel({ profile_id: 'ios' }, profiles)).toBe(true);
    expect(hasBackupModel({ profile_id: 'wlc', sysdescr: 'Cisco Controller' }, profiles)).toBe(true);
    expect(hasBackupModel({ profile_id: 'wlc', sysdescr: 'other' }, profiles)).toBe(false);
    expect(hasBackupModel({ profile_id: 'wlc' }, profiles)).toBe(false);
    expect(hasBackupModel({ profile_id: 'linux' }, profiles)).toBe(false);
    expect(hasBackupModel({ profile_id: '' }, profiles)).toBe(false);
  });

  it('counts a profile it could not read as one that may try logins', () => {
    expect(mayTryLogins({ profile_id: 'ios' }, profiles)).toBe(true);
    expect(mayTryLogins({ profile_id: 'linux' }, profiles)).toBe(false);
    expect(mayTryLogins({ profile_id: '' }, new Map())).toBe(false);
    // The profile list did not load: the server still knows this one has a model.
    expect(mayTryLogins({ profile_id: 'ios' }, new Map())).toBe(true);
  });

  it('counts for automatic save only a model with a save command', () => {
    expect(hasSaveModel({ profile_id: 'ios' }, profiles)).toBe(true);
    expect(hasSaveModel({ profile_id: 'wlc', sysdescr: 'Cisco Controller' }, profiles)).toBe(false);
    expect(hasSaveModel({ profile_id: 'wlc', sysdescr: 'Cisco C9800' }, profiles)).toBe(true);
    expect(hasSaveModel({ profile_id: 'linux' }, profiles)).toBe(false);
  });

  it('sends the sysDescr only where the profile needs it', () => {
    expect(sysDescrToSend({ profile_id: 'wlc', sysdescr: 'Cisco Controller' }, profiles)).toBe(
      'Cisco Controller',
    );
    expect(sysDescrToSend({ profile_id: 'ios', sysdescr: 'Cisco IOS' }, profiles)).toBeUndefined();
  });
});

describe('what the import sends', () => {
  it('waits for a login only when a device would try one', () => {
    expect(backupReady(false, 2, [])).toBe(true);
    expect(backupReady(true, 2, [])).toBe(false);
    expect(backupReady(true, 2, both('a'))).toBe(true);
    expect(backupReady(true, 0, [])).toBe(true);
  });

  it('keeps the picked order, and says "all" when it is the whole try order', () => {
    const auto = { input: 'ssh_then_telnet', login_protocols: [] };
    expect(importBackupOf(both('b', 'a'), ['a', 'b'], false)).toEqual({ ...auto, login_order: ['b', 'a'] });
    expect(importBackupOf(both('a', 'b'), ['a', 'b'], false)).toEqual({ ...auto, login_order: null });
    expect(importBackupOf([], ['a'], false)).toEqual({ ...auto, login_order: null });
  });

  it('sends the protocols picked, and remembers them for the next visit', () => {
    const picks = [...both('a'), { id: 'b', ssh: false, telnet: true }];
    const only = [{ credential_id: 'b', protocol: 'telnet' }];
    expect(importBackupOf(picks, ['a', 'b'], false).login_protocols).toEqual(only);
    const kept = toRemember(picks);
    expect(kept).toEqual({ order: ['a', 'b'], only });
    expect(rememberedLogins(kept.order, kept.only, [{ id: 'a' }, { id: 'b' }])).toEqual(picks);
    // All held to one protocol is sent as that input, and is remembered per login all the same.
    const ssh = [{ id: 'a', ssh: true, telnet: false }];
    expect(importBackupOf(ssh, ['a', 'b'], false)).toMatchObject({ input: 'ssh', login_protocols: [] });
    expect(rememberedLogins(toRemember(ssh).order, toRemember(ssh).only, [{ id: 'a' }])).toEqual(ssh);
  });

  it('asks for automatic save only when it is ticked', () => {
    expect(importBackupOf(both('a'), ['a', 'b'], true)).toEqual({
      input: 'ssh_then_telnet',
      login_protocols: [],
      login_order: ['a'],
      auto_save: true,
    });
  });

  it('drops a remembered login that was deleted', () => {
    expect(rememberedLogins(['b', 'gone', 'a'], [], [{ id: 'a' }, { id: 'b' }])).toEqual(both('b', 'a'));
  });
});
