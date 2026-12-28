// SPDX-License-Identifier: AGPL-3.0-only
// Config backup switched on together with a Discovery import (ADR-224 Inc.3): which of the ticked
// devices have a model to be fetched with, and what the import sends. Which profile gives which
// model is the server's (`config_models` on a profile); only the word test is repeated here.

import type { BackupInput, LoginProtocol, ProfileSummary } from '../types/api';
import { orderToSend } from '../components/NodeDetail/configBackupForm';
import { picksOf, reachOf, type LoginPick } from '../components/NodeDetail/loginPicks';

/** One ticked row: the profile it will be imported with, and the `sysDescr` the scan read. */
export interface BackupRow {
  profile_id: string;
  sysdescr?: string | null;
}

type Profiles = ReadonlyMap<string, ProfileSummary>;

function modelRule(row: BackupRow, profiles: Profiles) {
  const descr = (row.sysdescr ?? '').toLowerCase();
  return (profiles.get(row.profile_id)?.config_models ?? []).find(
    (m) => m.sys_descr_word == null || descr.includes(m.sys_descr_word),
  );
}

/** Whether the row's device would have a model once imported. */
export function hasBackupModel(row: BackupRow, profiles: Profiles): boolean {
  return modelRule(row, profiles) !== undefined;
}

/** Whether the server may try logins on the row's device once the backup is on: it has a model, or
 *  its profile is not one this screen could read, so only the server knows. */
export function mayTryLogins(row: BackupRow, profiles: Profiles): boolean {
  return hasBackupModel(row, profiles) || (row.profile_id !== '' && !profiles.has(row.profile_id));
}

/** Whether automatic save could be switched on for it too (ADR-222 Inc.13): the model it would get,
 *  the first whose word matches as the server reads it, has a save command. */
export function hasSaveModel(row: BackupRow, profiles: Profiles): boolean {
  return modelRule(row, profiles)?.can_save ?? false;
}

/** The `sysDescr` to send with the row: only where the profile needs it to tell its models apart,
 *  so a wide import does not carry a text per device that the first poll stores anyway. */
export function sysDescrToSend(row: BackupRow, profiles: Profiles): string | undefined {
  const rules = profiles.get(row.profile_id)?.config_models ?? [];
  return rules.some((m) => m.sys_descr_word != null) ? (row.sysdescr ?? undefined) : undefined;
}

/** The logins a visit opens with: the remembered ones that still exist, in the order picked, each
 *  over the protocols it was picked for. */
export function rememberedLogins(
  remembered: readonly string[],
  only: readonly LoginProtocol[],
  logins: readonly { id: string }[],
): LoginPick[] {
  const known = new Set(logins.map((l) => l.id));
  return picksOf(
    remembered.filter((id) => known.has(id)),
    { input: 'ssh_then_telnet', only: [...only] },
  );
}

/** What the next visit remembers: the logins in order, and those held to one protocol. */
export function toRemember(picks: readonly LoginPick[]): { order: string[]; only: LoginProtocol[] } {
  return {
    order: picks.map((l) => l.id),
    only: picks
      .filter((l) => l.ssh !== l.telnet)
      .map((l) => ({ credential_id: l.id, protocol: l.ssh ? 'ssh' : 'telnet' })),
  };
}

/** Whether the import may be sent: with the backup on, a device that may try logins
 *  (`mayTryLogins`) needs one picked. */
export function backupReady(on: boolean, mayTry: number, picked: readonly LoginPick[]): boolean {
  return !on || mayTry === 0 || picked.length > 0;
}

/** The import's `config_backup`. `tryOrder` is every CLI login in the try order. */
export function importBackupOf(
  picked: readonly LoginPick[],
  tryOrder: readonly string[],
  autoSave: boolean,
): {
  input: BackupInput;
  login_order: string[] | null;
  login_protocols: LoginProtocol[];
  auto_save?: true;
} {
  const { input, only } = reachOf(picked);
  return {
    input,
    login_protocols: only,
    // None picked is only sent when no device may try a login (`backupReady`).
    login_order: picked.length > 0 ? orderToSend(picked.map((l) => l.id), tryOrder) : null,
    ...(autoSave && { auto_save: true }),
  };
}
