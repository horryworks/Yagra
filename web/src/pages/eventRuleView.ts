// SPDX-License-Identifier: AGPL-3.0-only
// Alerts ▸ Alert rules ▸ Events: what an event rule targets (ADR-232). Which targets the list shows
// is two column filters, Scope type and Scope, as on the threshold tab (`eventConfigFilters.ts`).
//
// In a `.ts` because Vitest never executes a `.tsx` (testing.md).

import type { FilterState } from '../lib/columnFilter';
import type { EventRule, EventRuleInput } from '../types/api';

/** What a rule targets, broadest first. A rule names at most one of a node and a folder; neither
 *  is every node. */
export const EVENT_TARGET_KINDS = ['global', 'folder', 'node'] as const;
export type EventTargetKind = (typeof EVENT_TARGET_KINDS)[number];

export function eventTargetOf(r: Pick<EventRule, 'node_id' | 'group_id'>): EventTargetKind {
  if (r.node_id) return 'node';
  if (r.group_id) return 'folder';
  return 'global';
}

/** The id a rule's target names, or `null` for a rule on every node. */
export function eventTargetId(r: Pick<EventRule, 'node_id' | 'group_id'>): string | null {
  return r.node_id ?? r.group_id ?? null;
}

/** What a new rule starts on: the one kind of target the list is narrowed to, else every node. */
export function startTargetKind(filters: FilterState): EventTargetKind {
  return EVENT_TARGET_KINDS.find((k) => k === filters.target_level) ?? 'global';
}

/** The two target fields of a request body, from the dialog's choice. Exactly one of them is set
 *  for a folder or a node; the server refuses both together. */
export function targetFields(
  kind: EventTargetKind,
  id: string,
): Pick<EventRuleInput, 'node_id' | 'group_id'> {
  switch (kind) {
    case 'global':
      return { node_id: null, group_id: null };
    case 'folder':
      return { node_id: null, group_id: id || null };
    case 'node':
      return { node_id: id || null, group_id: null };
  }
}
