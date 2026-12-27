// SPDX-License-Identifier: AGPL-3.0-only
// Column sorting for `DataTable`, as pure functions.
//
// ⚠️ **`DataTable` renders the affordance and never sorts.** That is the whole design, and it is
// there to stop one specific bug: a table fed by a keyset cursor holds the pages that have been
// scrolled to, not the list. Sorting those in the browser reorders a prefix and presents it as the
// order — the same lie the Audit filters told before they moved into SQL, wearing a different
// control. A component that sorted its own `rows` would make that the default and the correct
// behaviour the special case.
//
// So the caller decides, and there are exactly two right answers:
//
//   - **Bounded by what an operator configured** (tokens, schedules, templates, channels): sort in
//     the browser with `sortRows` below. Every row is present, so the order is the real one.
//   - **Grows with the fleet** (alert history, the delivery log, all findings): the sort goes in
//     the query, beside the filters, and the cursor pages in the same order (`sortQuery` below;
//     `runtime/keyset_sort.rs` writes the statement). The event log and the audit log are read in
//     time order and offer no other, by decision (ADR-228 decision 16).
//
// A list the server cuts at a row cap (thresholds, the MIB catalog) is the first kind while it is
// whole and neither once it is cut: `useClientSort`'s `complete` withdraws the sort then.
//
// In a `.ts` because Vitest never executes a `.tsx` (testing.md).

/** Ascending or descending. "Not sorted by any column" is a `SortState` of its own (`UNSORTED`),
 *  not a third direction. */
export type SortDir = 'asc' | 'desc';

export interface SortState {
  /** The `Column.key` being sorted on. */
  by: string;
  dir: SortDir;
}

/** The next sort state after clicking `key`.
 *
 *  Clicking the active column goes ascending → descending → `UNSORTED` (ADR-228 Inc.3); clicking a
 *  different one moves to it and starts ascending. Starting ascending rather than keeping the previous direction is the convention every
 *  spreadsheet uses, and the alternative — inheriting a `desc` from an unrelated column — reads as
 *  the click not having worked. */
export function nextSort(current: SortState, key: string): SortState {
  if (current.by !== key) return { by: key, dir: 'asc' };
  if (current.dir === 'asc') return { by: key, dir: 'desc' };
  return UNSORTED;
}

/**
 * No column chosen: the table shows its own order and marks no header (ADR-228 Inc.3).
 *
 * The third press of a header lands here. This used to be refused, on the ground that "back to
 * whatever the server sent" is a state an operator cannot name — but every table's own order has a
 * name (a device's port numbering, newest token first, the order credentials are tried, the order
 * a list arrived in), and the screen applies it through `sortOrDefault`. The user asked for the
 * three-step cycle after trying it in a mock.
 */
export const UNSORTED: SortState = { by: '', dir: 'asc' };

/** The order to apply: the chosen one, or the table's own when none is chosen. */
export function sortOrDefault(sort: SortState, natural: SortState): SortState {
  return sort.by === '' ? natural : sort;
}

/** The URL keys a sort is held under (ADR-153). Both are in `RESERVED_URL_KEYS`, which is what stops
 *  a filter column from ever taking either. */
export const SORT_PARAM = 'sort';
export const DIR_PARAM = 'dir';

/** Read a sort out of the query string.
 *
 *  A column this table does not sort on falls back to the table's default — a stale bookmark from a
 *  build with one more sortable column opens the default order, never an order the header cannot
 *  show an arrow for. A `dir` that is not `desc` reads as `asc`, which is where a click starts. */
/** The text comparison, built once: `localeCompare` with options obtains a collator for every
 *  comparison, which `lib/nodeTree.ts` measured and removed (ADR-133). The options are the ones the
 *  per-call form passed, so the order does not change; `tableSort.test.ts` pins that. */
export const SORT_COLLATOR = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

export function readSortParams(
  params: URLSearchParams,
  sortable: readonly string[],
  fallback: SortState,
  /** The table's key prefix when its route holds another table (`interfaces.`), as filters take. */
  prefix = '',
): SortState {
  const by = params.get(prefix + SORT_PARAM);
  if (!by || !sortable.includes(by)) return fallback;
  return { by, dir: params.get(prefix + DIR_PARAM) === 'desc' ? 'desc' : 'asc' };
}

/** Write a sort into `params`, deleting both keys when it is the table's default — so a bare URL is
 *  the default order, the same rule every filter key follows. Both keys move together: a sort is one
 *  state, and `?dir=` with no `?sort=` would be a key nothing reads. */
export function writeSortParams(
  params: URLSearchParams,
  next: SortState,
  fallback: SortState,
  prefix = '',
): void {
  if (next.by === fallback.by && next.dir === fallback.dir) {
    params.delete(prefix + SORT_PARAM);
    params.delete(prefix + DIR_PARAM);
    return;
  }
  params.set(prefix + SORT_PARAM, next.by);
  params.set(prefix + DIR_PARAM, next.dir);
}

/** The `sort` / `dir` a server-sorted list's request carries. `tokens` maps the list's column keys,
 *  which are its filters' URL keys, to the API's names for them; no column chosen sends neither and
 *  gets the endpoint's own order. */
export function sortQuery(
  sort: SortState,
  tokens: Readonly<Record<string, string>>,
): { sort?: string; dir?: SortDir } {
  const token = tokens[sort.by];
  return token === undefined ? {} : { sort: token, dir: sort.dir };
}

/** How one column's value is extracted for comparison, per column key.
 *
 *  A `Record` keyed by the column key rather than a `compare` on the column itself: the value a
 *  column *renders* is a `ReactNode`, and sorting on rendered output is how a "12" ends up after a
 *  "9". The caller says what the cell means. */
export type SortValues<T> = Record<string, (row: T) => string | number | null | undefined>;

/**
 * A sorted copy of `rows`.
 *
 * Never mutates: the array usually comes straight from a store or a fetch, and sorting it in place
 * would reorder something another component is rendering from.
 *
 * Rules that matter, because each is a way a table looks broken:
 *
 * - **Strings compare with `localeCompare`**, so `ä` sorts beside `a` and Japanese sorts by its own
 *   collation rather than by code point. Numeric-aware too, so `sw-2` precedes `sw-10`.
 * - **A missing value sorts last in both directions.** Reversing the sort must not fill the top of
 *   the screen with blanks — the operator flipped the direction to see the *other end* of the data,
 *   not to see the rows that have none.
 * - **The order is total.** Ties fall back to the original position, so re-sorting a stable list
 *   does not shuffle equal rows and make the table look like it refreshed.
 */
export function sortRows<T>(rows: readonly T[], sort: SortState, values: SortValues<T>): T[] {
  const value = values[sort.by];
  if (!value) return [...rows];
  const sign = sort.dir === 'asc' ? 1 : -1;
  return rows
    .map((row, index) => ({ row, index }))
    .sort((a, b) => {
      const av = value(a.row);
      const bv = value(b.row);
      const aMissing = av === null || av === undefined || av === '';
      const bMissing = bv === null || bv === undefined || bv === '';
      // Missing last regardless of direction, so flipping the sort never shows a screen of blanks.
      if (aMissing || bMissing) {
        if (aMissing && bMissing) return a.index - b.index;
        return aMissing ? 1 : -1;
      }
      let cmp: number;
      if (typeof av === 'number' && typeof bv === 'number') {
        cmp = av - bv;
      } else {
        cmp = SORT_COLLATOR.compare(String(av), String(bv));
      }
      // Stable: equal rows keep the order they arrived in.
      return cmp === 0 ? a.index - b.index : cmp * sign;
    })
    .map((x) => x.row);
}
