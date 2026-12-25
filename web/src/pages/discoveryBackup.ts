// SPDX-License-Identifier: AGPL-3.0-only
// Config backup switched on together with a Discovery import (ADR-224 Inc.3): which of the ticked
// devices have a model to be fetched with, and what the import sends. Which profile gives which
// model is the server's (`config_models` on a profile); only the word test is repeated here.

import type { ProfileSummary } from '../types/api';
import { orderToSend } from '../components/NodeDetail/configBackupForm';

/** One ticked row: the profile it will be imported with, and the `sysDescr` the scan read. */
export interface BackupRow {
  profile_id: string;
  sysdescr?: string | null;
}

type Profiles = ReadonlyMap<string, ProfileSummary>;

/** Whether the row's device would have a model once imported. */
export function hasBackupModel(row: BackupRow, profiles: Profiles): boolean {
  const descr = (row.sysdescr ?? '').toLowerCase();
  return (profiles.get(row.profile_id)?.config_models ?? []).some(
    (m) => m.sys_descr_word == null || descr.includes(m.sys_descr_word),
  );
}

/** The `sysDescr` to send with the row: only where the profile needs it to tell its models apart,
 *  so a wide import does not carry a text per device that the first poll stores anyway. */
export function sysDescrToSend(row: BackupRow, profiles: Profiles): string | undefined {
  const rules = profiles.get(row.profile_id)?.config_models ?? [];
  return rules.some((m) => m.sys_descr_word != null) ? (row.sysdescr ?? undefined) : undefined;
}

/** The logins a visit opens with: the remembered ones that still exist, in the order picked. */
export function rememberedLogins(
  remembered: readonly string[],
  logins: readonly { id: string }[],
): string[] {
  const known = new Set(logins.map((l) => l.id));
  return remembered.filter((id) => known.has(id));
}

/** Whether the import may be sent: with the backup on, a device that would try logins needs one. */
export function backupReady(on: boolean, withModel: number, picked: readonly string[]): boolean {
  return !on || withModel === 0 || picked.length > 0;
}

/** The import's `config_backup`. `tryOrder` is every CLI login in the try order. */
export function importBackupOf(
  sshOnly: boolean,
  picked: readonly string[],
  tryOrder: readonly string[],
): { input: 'ssh' | 'ssh_then_telnet'; login_order: string[] | null } {
  return {
    input: sshOnly ? 'ssh' : 'ssh_then_telnet',
    // None picked is only sent when no device has a model, so nothing would try them.
    login_order: picked.length > 0 ? orderToSend([...picked], tryOrder) : null,
  };
}
