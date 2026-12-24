// SPDX-License-Identifier: AGPL-3.0-only
// The one judgement behind every "select all" box over a table's rows (ADR-256).
//
// The box is about the rows the operator can see and tick: a row hidden by a column filter, or one
// that draws no checkbox, is neither counted nor selected. Clearing is wider on purpose: it drops
// every selection, hidden rows included, so a row the operator cannot see never rides along on the
// next bulk action after they "cleared" the list.

export type SelectAllState = 'none' | 'some' | 'all';

/** What the box shows for the rows that can be ticked right now. */
export function selectAllState(
  visibleKeys: readonly string[],
  selected: ReadonlySet<string>,
): SelectAllState {
  if (visibleKeys.length === 0) return 'none';
  let on = 0;
  for (const k of visibleKeys) if (selected.has(k)) on += 1;
  if (on === 0) return 'none';
  return on === visibleKeys.length ? 'all' : 'some';
}

/** The selection after a press on the box: everything visible when it was not all ticked,
 *  nothing at all (hidden rows included) when it was. */
export function nextSelection(
  visibleKeys: readonly string[],
  selected: ReadonlySet<string>,
): Set<string> {
  if (visibleKeys.length > 0 && selectAllState(visibleKeys, selected) === 'all') return new Set();
  return new Set([...selected, ...visibleKeys]);
}

/** The selection after one row's box changes. */
export function toggleOne(selected: ReadonlySet<string>, key: string, on: boolean): Set<string> {
  const next = new Set(selected);
  if (on) next.add(key);
  else next.delete(key);
  return next;
}

export interface RowPress {
  key: string;
  /** Shift was held: every row from `anchor` to `key`, rather than `key` alone. */
  range: boolean;
  /** What the pressed rows become. */
  on: boolean;
}

/** The selection after one row is pressed (ADR-256 decisions 17 and 18).
 *
 *  A range runs over `visibleKeys` in the order they are drawn, so a hidden row or one that cannot
 *  be ticked is never in it. With no anchor on screen, or nothing selected, only the pressed row
 *  changes: a bulk action empties the selection, and a range from a row pressed before it would
 *  pick rows nobody pointed at. */
export function pressRow(
  visibleKeys: readonly string[],
  selected: ReadonlySet<string>,
  anchor: string | null,
  { key, range, on }: RowPress,
): Set<string> {
  const from = range && anchor !== null && selected.size > 0 ? visibleKeys.indexOf(anchor) : -1;
  const to = visibleKeys.indexOf(key);
  if (from < 0 || to < 0) return toggleOne(selected, key, on);
  const next = new Set(selected);
  for (const k of visibleKeys.slice(Math.min(from, to), Math.max(from, to) + 1)) {
    if (on) next.add(k);
    else next.delete(k);
  }
  return next;
}
