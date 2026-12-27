// SPDX-License-Identifier: AGPL-3.0-only
// Alerts ▸ History — the filter state and the request it becomes, as pure functions.
//
// Here rather than in the page because Vitest runs `environment: 'node'` with
// `include: ['src/**/*.test.ts']`, so a test written beside a `.tsx` is a file nothing runs
// (testing.md). Everything that decides *what is asked for* lives here; the page is layout.
//
// Paging itself lives in `historyCursor.ts` — it is correct on its own and was shipped on its own,
// because a cursor that skips rows is a bug whether or not anything is filtering.

import type { TFunction } from 'i18next';
import {
  CUSTOM_RANGE,
  decodeRange,
  normalizeSets,
  rangeSecondsIn,
  type ColumnFilterSpec,
  type FilterState,
  type FilterableColumn,
} from '../lib/columnFilter';
import { decodeCondition } from '../lib/filterCondition';
import { sinceIso, unset } from '../lib/filterQuery';
import { sortQuery, type SortState } from '../lib/tableSort';
import { rangePresets, type RangeToken } from '../lib/filterPresets';
import { localInputToIso, severityLabel, stateLabel } from '../lib/format';
import { SEVERITY_ORDER } from '../lib/nodeState';
import { PAGE_SIZE } from './historyCursor';
import { SEVERITIES, type AlertHistoryRow } from '../types/api';
import type { ScopeIds } from '../troubleshoot/findingsQuery';
import type { HistoryPhase } from './historyRow';

/** The phases the column offers: the API's `phase` tokens (ADR-270 Inc.4). A roll-up is a phase
 *  of its own, so "fired" asks for fires and not for the rows written when an alert was grouped
 *  into an outage. ⚠️ Keep the array on one line: a Rust test reads it against `HistoryPhase::ALL`
 *  (`alerts/history.rs`). */
export const HISTORY_PHASES = ['fired', 'cleared', 'rolled_up'] as const;
export type HistoryPhaseToken = (typeof HISTORY_PHASES)[number];

/** Each phase's label under `alerts:history.phase.*`: the words a row's own badge uses. */
const PHASE_LABEL: Record<HistoryPhaseToken, HistoryPhase> = {
  fired: 'fired',
  cleared: 'cleared',
  rolled_up: 'rolledUp',
};

/** The time windows the screen offers. The lengths are `filterPresets.ts`'s (ADR-053 Inc.10);
 *  `satisfies` is what makes a token added here without one there a compile error. */
export const HISTORY_RANGES = ['24h', '7d', '30d', 'all'] as const satisfies readonly RangeToken[];
export type HistoryRange = (typeof HISTORY_RANGES)[number];

/**
 * The Alerts ▸ History filter row, keyed by `Column.key` (ADR-053 Inc.4 / Inc.4b).
 *
 * The enums are multi-select: since Inc.4b `GET /api/v1/alerts/history` takes `severity` and
 * `state` as comma-separated sets, and since ADR-270 Inc.4 `phase` too. It used to map onto the
 * `resolved` boolean, which could not tell a fire from a roll-up: both are `resolved = false`.
 *
 * ⚠️ **The node / what columns had no filter until Inc.4b, and the reason mattered: neither
 * could be asked of the API.** A user reported them as missing twice, which is
 * the real lesson — *from the screen there is no difference between "deliberately absent" and
 * "forgotten"*, so a column with no filter looks like a bug whatever the reason. Each got a
 * parameter rather than a browser-side predicate, because filtering a keyset-paged list in the
 * browser hides older matches while looking like it worked.
 *
 * ⚠️ **Declared in the table's column order.** The page derives its filter list from this record
 * rather than from the columns — a display column closes over the resolved node name, so deriving
 * from it would refetch the first page every time a name batch lands, discarding the pages below —
 * and the mobile sheet lists filters in the order it is given.
 */
export function historyFilters(
  t: TFunction,
  sites: readonly { value: string; label: string }[],
): Record<string, ColumnFilterSpec<AlertHistoryRow>> {
  return {
    // ⚠️ The keys are the query parameters this screen has always used — the column keys were `sev`
    // and `at`, and were renamed to these. That is the cheap direction: a column key is internal,
    // whereas the URL is a bookmark someone holds.
    // ⚠️ **Not one column here carries a row accessor, and that absence IS the declaration that
    // this list is answered by the server** (ADR-053 Inc.10). They used to be supplied "because the
    // spec type asks for them"; Inc.8 made four of the five optional and Inc.10 made the last one
    // optional, so the reason expired twice over. Supplying one on a server-side column is not
    // free: it arms a browser-side predicate that runs over **one keyset page**, so the moment
    // anything on this screen calls `applyFilters` it would hide older rows the query legitimately
    // returned — and only for the columns that happen to have an accessor, which is the worst
    // shape (half the filter row silently means something different from the other half).
    severity: {
      kind: 'enum',
      options: SEVERITIES.map((s) => ({ value: s, label: severityLabel(s) })),
      allLabel: t('history.filter.allSeverities'),
    },
    // ADR-248 Inc.2: Site folder ids, answered by the server (`site`) — the nearest Site above the
    // node's folder **now**, the same rule the column draws. ⚠️ The options are the folder list,
    // so until it loads `normalizeSets` would drop a site named in the URL and ask for everything:
    // the page holds its fetch until the list has answered.
    site: {
      kind: 'enum',
      options: [...sites],
      allLabel: t('history.filter.allSites'),
    },
    // The node's **current** name, matched as a substring by the server (`node_q`). Deliberately
    // not the same question as the action row's ScopePicker, which selects exactly one node — "every
    // node called core-sw…" could not be asked at all before this.
    node_q: {
      kind: 'text',
      // Contains only: `node_q` is a substring parameter with no regex and no negated form. Offering
      // either toggle would promise something there is nothing to send.
      modes: ['contains'],
      // ⚠️ **No `readText`, and this column is why the accessor became optional** (Inc.10). There is
      // nothing honest to read: the row carries the subject's **id**, and the name it displays is
      // resolved separately through `useEntityNames`. It used to return `[]` to satisfy a required
      // field — a predicate that rejects every row, sitting one `useClientFilters` call away from
      // blanking the page. The predicate is the server's, against `nodes.name`.
      containsSemantics: 'substring',
      placeholder: t('history.cols.node'),
    },
    // The metric name or the alert's name (English or Japanese), matched as a substring by the
    // server (`metric`, ADR-196 decision 7).
    //
    // ⚠️ **A more selective term is the slower one here**, which is the opposite of the intuition:
    // the index still serves the ordering and the page size, so the planner walks it until the page
    // is full — a metric matching one row in a million walks the whole index.
    metric: {
      kind: 'text',
      modes: ['contains'],
      containsSemantics: 'substring',
      placeholder: t('history.cols.what'),
    },
    state: {
      kind: 'enum',
      options: SEVERITY_ORDER.map((s) => ({ value: s, label: stateLabel(s) })),
      allLabel: t('history.filter.allStates'),
    },
    phase: {
      kind: 'enum',
      options: HISTORY_PHASES.map((v) => ({ value: v, label: t(`history.phase.${PHASE_LABEL[v]}`) })),
      allLabel: t('history.filter.allPhases'),
    },
    range: {
      kind: 'range',
      // The window becomes `since` in the query, and the missing `readTime` — not a nulled
      // `seconds` — is what stops a client predicate re-applying it against a different clock
      // (Inc.10; `filterPredicate.ts` returns at the accessor, before it reads a length).
      presets: rangePresets(HISTORY_RANGES, t),
      // `all` rather than a bounded window. `alert_history_cursor_idx` orders the table by exactly
      // the columns the cursor pages on, so an unfiltered first page is an index seek of 100 rows
      // however large the log is — and History showing everything on open is what it has always
      // done. (All findings defaults to 7d for the opposite reason: it has no such index.)
      //
      // ⚠️ This literal is the screen's whole default state now (Inc.10): `defaultFilters(columns)`
      // derives the rest, so there is no hand-written defaults object to forget a key in — and no
      // second URL codec either, since `useFilterParams` reads and writes these keys directly.
      defaultPreset: 'all',
      // Two instants as well as the presets (ADR-250 Inc.3): a dashboard bar or calendar cell opens
      // the hour it is about. The window goes out as `since` / `until`.
      custom: true,
    },
  };
}

/** The columns one node's history leaves out (ADR-275 decision 2): every row is that node, so a
 *  Site and a node-name column would say the same thing on every row, and their filters could only
 *  narrow to that node or to nothing. */
export const NODE_HISTORY_DROPPED: readonly string[] = ['site', 'node_q'];

/** The filter row of a node's Alerts tab: History's, less the columns about which node it was. */
export function nodeHistoryFilters(t: TFunction): Record<string, ColumnFilterSpec<AlertHistoryRow>> {
  const all = historyFilters(t, []);
  return Object.fromEntries(
    Object.entries(all).filter(([key]) => !NODE_HISTORY_DROPPED.includes(key)),
  );
}

/** The custom window as RFC 3339 instants, or null when the range is on a preset. */
export function customWindow(
  columns: HistoryColumns,
  s: FilterState,
): { since?: string; until?: string } | null {
  const col = columns.find((c) => c.filter.kind === 'range');
  if (!col || col.filter.kind !== 'range') return null;
  const v = decodeRange(s[col.key] ?? '', col.filter);
  if (v.preset !== CUSTOM_RANGE) return null;
  return { since: localInputToIso(v.from), until: localInputToIso(v.to) };
}

/** The API's `sort` token for each column (`HistorySort` in `alerts/history.rs`, which reads this). */
export const HISTORY_SORT_TOKENS: Readonly<Record<string, string>> = {
  severity: 'severity',
  site: 'site',
  node_q: 'node',
  metric: 'metric',
  state: 'state',
  phase: 'phase',
  range: 'at',
};

/** The columns this module's functions read (ADR-053 Inc.10, decision AA). */
export type HistoryColumns = readonly FilterableColumn<AlertHistoryRow>[];

/**
 * The request for one page.
 *
 * Every unset filter is `undefined`, never `''`: the client drops `undefined` from the query string,
 * whereas `severity=` would reach the backend as an empty string and be rejected as an unknown
 * severity — a filter nobody set turning into a 400.
 *
 * ⚠️ **`normalizeSets` is what keeps a hand-typed `?severity=bogus` out of that same 400.**
 *
 * The scope is a parameter rather than a column because it is not one — the ScopePicker in the
 * action row answers "all / this group / this node", and its two ids ride in the URL beside the
 * columns (`useFilterParams.setFilters(next, also)`).
 *
 * `nowMs` is a parameter so a relative range is testable without faking the clock.
 */
export function queryFor(
  columns: HistoryColumns,
  s: FilterState,
  scope: ScopeIds,
  sort: SortState,
  cursor: { before: string; before_id: string } | null,
  nowMs: number,
) {
  const f = normalizeSets(columns, s);
  const custom = customWindow(columns, f);
  return {
    limit: PAGE_SIZE,
    severity: unset(f.severity),
    state: unset(f.state),
    phase: unset(f.phase),
    // The text columns store an encoded condition; only the term reaches this API, which has
    // neither a regex nor a negated form for either parameter.
    metric: unset(decodeCondition(f.metric ?? '').term),
    node_id: unset(scope.nodeId),
    node_q: unset(decodeCondition(f.node_q ?? '').term),
    site: unset(f.site),
    group_id: unset(scope.groupId),
    since: custom ? custom.since : sinceIso(rangeSecondsIn(columns, f), nowMs),
    until: custom?.until,
    ...sortQuery(sort, HISTORY_SORT_TOKENS),
    before: cursor?.before,
    before_id: cursor?.before_id,
  };
}

// `readScope` / `writeScope` lived here until ADR-153 gave Troubleshoot ▸ Saved findings the same
// URL scope; they moved beside `ScopeIds` in `troubleshoot/findingsQuery.ts`, which both screens
// already imported `scopeFilter` from.
