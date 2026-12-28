// SPDX-License-Identifier: AGPL-3.0-only
// Which nodes have their configuration backed up, and whether that is going well (ADR-210 stage 3):
// the mark the inventory tree draws on a node's row and the state column of Nodes ▸ Config backups.
// Both read `GET /api/v1/config-backups`, so the two cannot disagree.

import type { ConfigBackupRow } from '../types/api';
import { autoSaveFailed } from '../pages/configAutoSave';

/** The three colours a backup is drawn in: going well, still moving, or needing a person. Which
 *  standing takes which is `standingMark`. */
export const BACKUP_MARKS = ['ok', 'busy', 'trouble'] as const;
export type BackupMark = (typeof BACKUP_MARKS)[number];

/** Where a node's backup stands, worst first: the order the Backup state column sorts in, and what
 *  its filter offers (ADR-224 Inc.4). Each says what is happening; `trouble` is what is left when
 *  nothing more exact fits. */
export const BACKUP_STANDINGS = [
  'none_worked',
  'unreachable',
  'lost',
  'no_poller',
  'poller_too_old',
  'relay_refused',
  'no_login',
  'trouble',
  'next_login',
  'trying',
  'queued',
  'fetching',
  'ok',
] as const;
export type BackupStanding = (typeof BACKUP_STANDINGS)[number];

/** The backup alone: automatic save has a column of its own and does not change this. */
export function backupStanding(row: ConfigBackupRow): BackupStanding {
  if (row.poller !== 'ready') return row.poller;
  if (row.pending) return row.login_confirmed ? 'fetching' : 'trying';
  if (row.fetch_waiting) return 'queued';
  const outcome = row.last?.outcome;
  // A silent device is said even while a login is left: it is the device that needs looking at.
  // With every login failed, it is only telnet that did not connect after SSH refused them all.
  const allFailed = !row.login_confirmed && !row.logins_left && row.logins_total > 0 && row.logins_failed >= row.logins_total;
  if (outcome === 'unreachable' && !allFailed) return 'unreachable';
  if (row.login_confirmed) {
    // A refusal makes the server forget the login, so a node that still has one was fetched, was
    // cancelled by a person (it stands where it stood), or did not report back.
    if (outcome === 'lost') return 'lost';
    return outcome === 'auth_failed' || outcome === 'other' || outcome === 'unknown' ? 'trouble' : 'ok';
  }
  if (row.logins_total === 0) return 'no_login';
  if (row.logins_left) return 'next_login';
  // Refused by all or failed some other way, none got in: one state (ADR-240 decision 19). Which login
  // ended how is on the node's Config tab.
  return row.logins_failed >= row.logins_total ? 'none_worked' : 'trouble';
}

/** The colour a standing is drawn in. */
export function standingMark(standing: BackupStanding): BackupMark {
  switch (standing) {
    case 'ok':
      return 'ok';
    case 'next_login':
    case 'trying':
    case 'queued':
    case 'fetching':
      return 'busy';
    case 'none_worked':
    case 'unreachable':
    case 'lost':
    case 'no_poller':
    case 'poller_too_old':
    case 'relay_refused':
    case 'no_login':
    case 'trouble':
      return 'trouble';
  }
}

/** The one mark the tree has room for: the backup's, or trouble when automatic save failed. */
export function markOf(row: ConfigBackupRow): BackupMark {
  return autoSaveFailed(row) ? 'trouble' : standingMark(backupStanding(row));
}

/** The Backup state column's words, as an i18n key under `nodes:` and its parameters. */
export function standingLine(row: ConfigBackupRow): { key: string; params?: Record<string, number> } {
  const standing = backupStanding(row);
  switch (standing) {
    case 'no_poller':
    case 'poller_too_old':
    case 'relay_refused':
      return { key: `config.readiness.${standing}` };
    case 'none_worked':
      return { key: `config.list.stands.${standing}`, params: { count: row.logins_total } };
    case 'next_login':
    case 'trying':
      return {
        // What holds the next login back, when it is a limit (ADR-240 decision 17).
        key:
          standing === 'next_login' && (row.wait_reason === 'login_limit' || row.wait_reason === 'device_limit')
            ? `config.list.stands.${row.wait_reason}`
            : `config.list.stands.${standing}`,
        params: { n: Math.min(row.logins_failed + 1, row.logins_total), total: row.logins_total },
      };
    default:
      return { key: `config.list.standing.${standing}` };
  }
}

/** Every listed node's mark, by node id. */
export function marksOf(rows: readonly ConfigBackupRow[]): Map<string, BackupMark> {
  return new Map(rows.map((r) => [r.node_id, markOf(r)]));
}
