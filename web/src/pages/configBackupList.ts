// SPDX-License-Identifier: AGPL-3.0-only
// Nodes ▸ Config backups as a list of every node that can be backed up (ADR-224): which of the
// three states a row is in, how many rows each holds, and what a switch would send. Pure, so the
// page stays a renderer and these rules are tested on their own.

import type { ConfigBackupListState, ConfigBackupRow } from '../types/api';

/** The list's filter: one state, or all three — the server's `state` values, in display order. */
export const LIST_FILTERS = ['on', 'off', 'never', 'all'] as const satisfies readonly ConfigBackupListState[];
export type ListFilter = (typeof LIST_FILTERS)[number];
/** Where a node stands: fetched, switched off with its settings kept, or never switched on. */
export type RowState = Exclude<ListFilter, 'all'>;

export function stateOf(row: ConfigBackupRow): RowState {
  if (row.enabled) return 'on';
  return row.configured ? 'off' : 'never';
}

export function countsOf(rows: readonly ConfigBackupRow[]): Record<ListFilter, number> {
  const counts: Record<ListFilter, number> = { on: 0, off: 0, never: 0, all: rows.length };
  for (const r of rows) counts[stateOf(r)] += 1;
  return counts;
}

/** The view the list opens on until a person picks one: what is backed up, or everything while
 *  nothing is yet — an empty first view would hide the nodes there are to switch on. */
export function defaultFilter(counts: Record<ListFilter, number>): ListFilter {
  return counts.on > 0 || counts.all === 0 ? 'on' : 'all';
}

/** The view picked before anyone presses one: everything when the address already narrows the Backup
 *  switch, because a view of its own would hide what `?backup=off` asks for; else none. */
export function openingFilter(params: URLSearchParams): ListFilter | null {
  return params.get('backup') ? 'all' : null;
}

export function rowsIn(rows: readonly ConfigBackupRow[], filter: ListFilter): ConfigBackupRow[] {
  return filter === 'all' ? [...rows] : rows.filter((r) => stateOf(r) === filter);
}

/** Whether a row can be switched on from the list: it needs a model to be fetched with. */
export function canSwitchOn(row: ConfigBackupRow): boolean {
  return !row.enabled && row.model != null;
}

/** What switching `rows` on or off acts on. `ask` says the dialog must open first: a row has no
 *  model yet, or was never set up and so needs its logins picked. */
export interface SwitchPlan {
  ids: string[];
  ask: boolean;
}

export function planSwitch(rows: readonly ConfigBackupRow[], enabled: boolean): SwitchPlan {
  const take = rows.filter((r) => r.enabled !== enabled);
  return {
    ids: take.map((r) => r.node_id),
    ask: enabled && take.some((r) => !r.configured || r.model == null),
  };
}

/** The nodes a fetch can be asked for together (ADR-222 Inc.14): backed up now with a login that
 *  works and a poller to carry it, and none under way. The server says the same of the rest. */
export function fetchTargets(rows: readonly ConfigBackupRow[]): string[] {
  return rows
    .filter((r) => r.enabled && r.login_confirmed && r.poller === 'ready' && !r.pending && !r.fetch_waiting)
    .map((r) => r.node_id);
}

/** The nodes "Try now" can send on (ADR-240 decision 18): still looking for a login, with a poller
 *  to carry it, and none being tried or waiting its turn. */
export function tryTargets(rows: readonly ConfigBackupRow[]): ConfigBackupRow[] {
  return rows.filter(
    (r) => r.enabled && r.logins_left && r.poller === 'ready' && !r.pending && !r.fetch_waiting,
  );
}

/** The one login every row tries next, or null when they differ. */
export function sharedNextLogin(rows: readonly ConfigBackupRow[]): string | null {
  const first = rows[0]?.next_credential_id ?? null;
  return rows.every((r) => r.next_credential_id === first) ? first : null;
}

/** A login that has failed too often across every device, and the devices waiting for it. */
export interface LoginHold {
  login: string;
  ids: string[];
  failures: number;
  /** When the first of them may be tried. */
  until: string;
}

/** Every login the shared limit holds back, the one holding the most devices first (decision 17). */
export function loginHolds(rows: readonly ConfigBackupRow[]): LoginHold[] {
  const holds = new Map<string, LoginHold>();
  for (const r of tryTargets(rows)) {
    if (r.wait_reason !== 'login_limit' || !r.next_credential_id || !r.try_after) continue;
    const h = holds.get(r.next_credential_id);
    if (!h) {
      holds.set(r.next_credential_id, {
        login: r.next_credential_id,
        ids: [r.node_id],
        failures: r.login_failures ?? 0,
        until: r.try_after,
      });
      continue;
    }
    h.ids.push(r.node_id);
    if (Date.parse(r.try_after) < Date.parse(h.until)) h.until = r.try_after;
  }
  return [...holds.values()].sort((a, b) => b.ids.length - a.ids.length);
}
