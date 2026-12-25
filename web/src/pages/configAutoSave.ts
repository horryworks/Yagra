// SPDX-License-Identifier: AGPL-3.0-only
// Automatic save per node (ADR-222 Inc.11): which nodes can take the switch, what switching many
// sends, and how the last automatic save reads. Shared by Nodes ▸ Config backups and the node's
// Config tab, so the two cannot disagree. Pure, so the rules are tested on their own.

import type { ConfigBackupRow, SaveRecord } from '../types/api';

/** What decides whether a node can take the switch: backed up now, with a model Yagra can save
 *  (decisions 15 and 16). Both the list row and the node's view carry these two. */
interface Switchable {
  enabled: boolean;
  save_supported: boolean;
}

/** Whether automatic save can be switched on or off for this node. A node that cannot shows "—". */
export function canAutoSave(row: Switchable): boolean {
  return row.enabled && row.save_supported;
}

/** The nodes switching `rows` to `on` would change: off ones that can take it, or on ones. */
export function autoSaveTargets(rows: readonly ConfigBackupRow[], on: boolean): string[] {
  return rows.filter((r) => canAutoSave(r) && r.auto_save !== on).map((r) => r.node_id);
}

/** The nodes a test would be asked for (Inc.13): switched on, and not waiting for one already. */
export function saveTestTargets(rows: readonly ConfigBackupRow[]): string[] {
  return rows
    .filter((r) => canAutoSave(r) && r.auto_save && !r.auto_save_testing)
    .map((r) => r.node_id);
}

/** The node's newest automatic save, from its saves listed newest first. */
export function lastAutoSave(saves: readonly SaveRecord[]): SaveRecord | null {
  return saves.find((s) => s.origin === 'auto') ?? null;
}

/** Whether the node is switched on and its newest automatic save failed: the list marks it as
 *  needing attention (decision 20). It is tried again after the next fetch (decision 21). */
export function autoSaveFailed(row: { auto_save: boolean; last_auto_save?: SaveRecord | null }): boolean {
  return row.auto_save && row.last_auto_save?.state === 'failed';
}

/** How the last automatic save reads beside the switch. `at` is when it ended, or was asked for. */
export type AutoSaveResult =
  | { kind: 'none' }
  | { kind: 'saved'; at: string }
  | { kind: 'failed'; at: string; failure: NonNullable<SaveRecord['failure']> | 'other' }
  | { kind: 'busy' }
  /** Waiting for the one save that shows it works. */
  | { kind: 'testing' }
  /** The same, on a node no login works for yet: nothing is sent until one does. */
  | { kind: 'login' };

export function autoSaveResult(save: SaveRecord | null | undefined): AutoSaveResult {
  if (!save) return { kind: 'none' };
  const at = save.finished_at ?? save.requested_at;
  switch (save.state) {
    case 'saved':
      return { kind: 'saved', at };
    case 'failed':
      return { kind: 'failed', at, failure: save.failure ?? 'other' };
    case 'pending':
    case 'running':
      return { kind: 'busy' };
  }
}

/** What a save test still to be made waits for. */
export function waitingFor(node: { login_confirmed: boolean }): AutoSaveResult {
  return { kind: node.login_confirmed ? 'testing' : 'login' };
}

/** How automatic save stands, in its own column of the list (ADR-224 Inc.4): `null` where it is
 *  off or cannot be switched on. */
export function autoSaveStanding(row: ConfigBackupRow): AutoSaveResult | null {
  if (!canAutoSave(row) || !row.auto_save) return null;
  return row.auto_save_testing ? waitingFor(row) : autoSaveResult(row.last_auto_save);
}

/** What the Auto save state column narrows to and, in this order, sorts by: worst first. */
export const AUTO_SAVE_FILTERS = ['failed', 'login', 'testing', 'busy', 'none', 'saved'] as const satisfies readonly AutoSaveResult['kind'][];

/** What the confirm says about when the save goes out (ADR-224 Inc.4 decision 29). */
export interface SavePlan {
  /** Saved at once, by the login each node's backup works with. */
  now: { credential_id: string | null; count: number }[];
  /** Saved once a login works. */
  noLogin: number;
  /** Has a login, but no poller to carry it. */
  noPoller: number;
}

export function savePlan(
  nodes: readonly { login_confirmed: boolean; credential_id?: string | null; reachable: boolean }[],
): SavePlan {
  const now = new Map<string | null, number>();
  let noLogin = 0;
  let noPoller = 0;
  for (const n of nodes) {
    if (!n.login_confirmed) noLogin += 1;
    else if (!n.reachable) noPoller += 1;
    else now.set(n.credential_id ?? null, (now.get(n.credential_id ?? null) ?? 0) + 1);
  }
  return {
    now: [...now].map(([credential_id, count]) => ({ credential_id, count })),
    noLogin,
    noPoller,
  };
}

/** How often the list reads itself again: faster while a test or a fetch is waiting. */
export function listRefreshMs(rows: readonly ConfigBackupRow[]): number {
  return rows.some((r) => r.fetch_waiting || r.auto_save_testing) ? 10_000 : 30_000;
}
