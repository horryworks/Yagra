// SPDX-License-Identifier: AGPL-3.0-only
// Alerts ▸ Threshold rules — the view, the filter state and the request they become, as pure
// functions.
//
// **Server-side, and it has to be.** Thresholds are the one configuration table that grows with
// the fleet (a node-level override is per node × metric), which is why the list has always been
// capped at 500 with a `truncated` flag. A filter applied in the browser would run over that prefix
// only, so "show me the cpu_util rules" would silently examine the first 500 rules and report on
// those — exactly the failure Settings ▸ Audit had, on the table that decides when the fleet pages
// someone. The predicate goes in the query; `total` comes back counting the matches.
//
// **Since ADR-230 this screen is the one place a threshold rule is made or changed**, and the
// other screens link into it. That is why the one target a link names and the node being checked
// are in the URL and why the links are built here: a link that spelled the query by hand would be a
// second copy of these keys. Everything else that narrows the list is a column filter (ADR-230
// Inc.2 removed the level tabs, which were a second way of narrowing beside the headers).
//
// In a `.ts` because Vitest never executes a `.tsx` (testing.md).

import type { TFunction } from 'i18next';
import {
  decodeNumberRange,
  normalizeSets,
  type ColumnFilterSpec,
  type FilterState,
  type FilterableColumn,
} from '../lib/columnFilter';
import { decodeCondition } from '../lib/filterCondition';
import { unset } from '../lib/filterQuery';
import { DIRECTIONS, SCOPE_LEVELS, type ScopeLevel, type StoredThreshold } from '../types/api';
import { ALERT_RULES_PATH } from './alertRules';
import { thresholdFormFrom, type ThresholdForm } from './thresholdRequest';

/** The query keys the view owns. The filter columns own the rest, `scope_level` among them. */
export const VIEW_KEYS = { target: 'scope_id', check: 'check' } as const;

/** What a link opened the screen on, beside the column filters. */
export interface RuleView {
  /** A profile, folder or node id: only the rules naming it. Shown as a chip, never picked here. */
  target: string | null;
  /** A node id: show the rules that reach it rather than the list. */
  check: string | null;
}

/** The level a target id belongs to. An id says nothing about its kind, so it is looked up in the
 *  two lists the screen already holds; what is in neither is a node, whose list is never loaded
 *  whole. `null` until both lists have arrived, so a profile is not called a node meanwhile. */
export function targetLevel(
  target: string,
  lists: {
    profiles: readonly { id: string }[];
    groups: readonly { id: string }[];
    loaded: boolean;
  },
): 'profile' | 'group_id' | 'node' | null {
  if (lists.profiles.some((p) => p.id === target)) return 'profile';
  if (lists.groups.some((g) => g.id === target)) return 'group_id';
  return lists.loaded ? 'node' : null;
}

/** A target id worth sending. The API parses `scope_id` as a UUID and answers 400 to anything
 *  else, so a hand-edited URL opens the list unnarrowed rather than as an error. */
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

const uuidOrNull = (v: string | null) => (v && UUID.test(v) ? v : null);

/** Read the view from the query string. */
export function ruleViewFrom(params: URLSearchParams): RuleView {
  return {
    target: uuidOrNull(params.get(VIEW_KEYS.target)),
    check: uuidOrNull(params.get(VIEW_KEYS.check)),
  };
}

/** Write the view into `params`, removing what it does not set so a link stays short. */
export function writeRuleView(params: URLSearchParams, view: RuleView): void {
  const set = (k: string, v: string | null) => (v ? params.set(k, v) : params.delete(k));
  set(VIEW_KEYS.target, view.target);
  set(VIEW_KEYS.check, view.check);
}

/** The link another screen puts on a profile, a folder, a node or the port rules (ADR-230
 *  decisions 4 and 5). `level` presets the Scope type column's filter. */
export function thresholdRulesHref(link: Partial<RuleView> & { level?: ScopeLevel }): string {
  const params = new URLSearchParams();
  if (link.level) params.set('scope_level', link.level);
  writeRuleView(params, { target: link.target ?? null, check: link.check ?? null });
  const qs = params.toString();
  return qs ? `${ALERT_RULES_PATH}?${qs}` : ALERT_RULES_PATH;
}

/** The add dialog's opening state: the target a link named, already picked, or else the one level
 *  the list is narrowed to. Otherwise the dialog's own default, because no level was chosen. */
export function startFormFor(
  filters: FilterState,
  target: { id: string; level: ScopeLevel } | null,
): ThresholdForm | undefined {
  if (target) return { ...thresholdFormFrom(), level: target.level, scopeIds: [target.id] };
  const level = SCOPE_LEVELS.find((l) => l === filters.scope_level);
  return level && { ...thresholdFormFrom(), level, scopeIds: [] };
}

/** The API parses a breach count as a 32-bit integer and answers 400 to anything wider. The column
 *  is that wide too, so the nearest value it can hold asks the same question. */
const inInt32 = (n: number) => Math.min(Math.max(n, -(2 ** 31)), 2 ** 31 - 1);

/** The columns this module's functions read (ADR-053 Inc.10, decision AA). */
export type ThresholdColumns = readonly FilterableColumn<StoredThreshold>[];

/**
 * The request for one page.
 *
 * Every unset filter is `undefined`, never `''`: the client drops `undefined` from the query string,
 * whereas `scope_level=` would arrive as an empty string and be rejected as an unknown level — a
 * filter nobody set turning into a 400.
 *
 * ⚠️ **`normalizeSets` is what keeps `?direction=sideways` out of that same 400.** The URL is read
 * without validation on purpose (`readFilterParams`' rule: a stale bookmark opens the default view
 * rather than a broken control), so the token this screen does not offer has to be dropped here.
 */
export function queryFor(columns: ThresholdColumns, s: FilterState, view: RuleView) {
  const f = normalizeSets(columns, s);
  // A text column stores an encoded condition; only its term reaches this API, which has neither a
  // regex parameter nor a negated form.
  const term = (key: string) => unset(decodeCondition(f[key] ?? '').term);
  const dwell = decodeNumberRange(f.dwell ?? '');
  return {
    q: term('q'),
    scope_level: unset(f.scope_level),
    scope_name: term('scope_name'),
    meaning: term('meaning'),
    // Whole numbers only: the API answers a fraction with a 400, and rounding inwards asks the same
    // question of a column that holds nothing else.
    dwell_min: dwell.min === null ? undefined : inInt32(Math.ceil(dwell.min)),
    dwell_max: dwell.max === null ? undefined : inInt32(Math.floor(dwell.max)),
    scope_id: view.target ?? undefined,
    direction: unset(f.direction),
  };
}

/**
 * The Alerts ▸ Threshold rules filters beside the column headers, keyed by `Column.key`.
 *
 * ⚠️ The keys are the query parameters this screen already used (`q` / `direction`), so bookmarks
 * taken before the filter row shipped still resolve. The Scope column's is `scope_name`, not
 * `scope_id`: that key holds the one target a link names, by id, and is the view's.
 *
 * ⚠️ **Declared in the table's column order.** The page derives its filter list from this record
 * rather than from the columns — a display column closes over the resolved scope name, so deriving
 * from it would refetch the ruleset every time a name batch lands — and the mobile sheet lists
 * filters in the order it is given.
 */
export function thresholdFilters(t: TFunction): Record<string, ColumnFilterSpec<StoredThreshold>> {
  // Contains only — the endpoint does a substring match and has no regex parameter to carry a
  // pattern to, and no negated form on the wire.
  const text = (placeholder: string): ColumnFilterSpec<StoredThreshold> => ({
    kind: 'text',
    modes: ['contains'],
    containsSemantics: 'substring',
    placeholder,
  });
  return {
    // ⚠️ **No column here carries a row accessor** (ADR-053 Inc.10). This list is capped at 500
    // server-side with a `truncated` flag, so a browser-side predicate would examine that prefix
    // and report on it — the exact failure the file header opens with, re-entered through the back
    // door. The absence is the declaration.
    scope_level: {
      kind: 'enum',
      options: SCOPE_LEVELS.map((l) => ({ value: l, label: t(`thresholds.scopeLevel.${l}`) })),
      allLabel: t('thresholds.filter.allLevels'),
    },
    scope_name: text(t('thresholds.cols.scopeId')),
    q: text(t('thresholds.cols.metric')),
    meaning: text(t('thresholds.cols.meaning')),
    direction: {
      kind: 'enum',
      options: DIRECTIONS.map((d) => ({ value: d, label: t(`thresholds.direction.${d}`) })),
      allLabel: t('thresholds.filter.allDirections'),
    },
    dwell: { kind: 'number', min: 1, step: 1 },
  };
}
