// SPDX-License-Identifier: AGPL-3.0-only
// The judgement behind Settings ▸ Integrations ▸ Yagra Census (ADR-286 Inc.1), apart from the page so
// a test can reach it (`testing.md`). The sync columns read exactly as NetBox's do, so those helpers
// are reused from `netboxStatus.ts` rather than copied.

import type { Chip } from './chip';
import { CENSUS_FOLDER_DEPTHS, type CensusFolderDepth } from '../../types/api';

/** What the catalogue tile says. Same states as NetBox's, plus one: NetBox folders exist, so no
 *  Census server syncs in this version — configured, and on purpose doing nothing. */
export type CensusStatus =
  | { kind: 'not-configured' }
  | {
      kind: 'connected';
      servers: number;
      anyEnabled: boolean;
      /** ⚠️ From `last_sync_ok === false`: null means "never ran", not "failed". */
      lastSyncFailed: boolean;
      blockedByNetbox: boolean;
    };

export function censusChip(s: CensusStatus): Chip {
  switch (s.kind) {
    case 'not-configured':
      return { labelKey: 'integrations.status.notConfigured', tone: 'idle' };
    case 'connected':
      if (s.blockedByNetbox) return { labelKey: 'census.status.blocked', tone: 'paused' };
      if (s.lastSyncFailed) return { labelKey: 'census.status.syncFailed', tone: 'muted' };
      if (!s.anyEnabled) return { labelKey: 'integrations.status.pollingPaused', tone: 'paused' };
      return { labelKey: 'census.status.connected', count: s.servers, tone: 'ok' };
  }
}

/** Whether removing one NetBox server lets a waiting Yagra Census start: it was the last one, and a
 *  Census server is switched on. Its folders then appear beside the ones NetBox leaves behind. */
export function censusStartsAfterRemoval(
  netboxServers: number,
  census: readonly { enabled: boolean }[],
): boolean {
  return netboxServers === 1 && census.some((s) => s.enabled);
}

/** The row for `loaded` in a list read again, or `loaded` itself when it is no longer there. */
export function currentServer<T extends { id: string }>(list: readonly T[], loaded: T): T {
  return list.find((s) => s.id === loaded.id) ?? loaded;
}

/** Whether saving `next` over `stored` makes the tree shallower — the one save that removes folders,
 *  and so the one that is confirmed first (ADR-286 decision 4). Compared by position in the ordered
 *  list, so a depth added between two existing ones still compares right. */
export function isShallower(stored: CensusFolderDepth, next: CensusFolderDepth): boolean {
  return CENSUS_FOLDER_DEPTHS.indexOf(next) < CENSUS_FOLDER_DEPTHS.indexOf(stored);
}
