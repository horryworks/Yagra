// SPDX-License-Identifier: AGPL-3.0-only
// Sorting for a list held entirely in the browser, by any column that can say what a row is worth
// (ADR-228 Inc.2). The values come from `clientSort.ts`; the state lives in the URL beside the
// filters, under the same prefix (ADR-153), so a reload keeps it.
//
// It opens in the order the list arrived in (`UNSORTED`); a header's presses go ascending,
// descending, then back to that order (`nextSort`).

import { useMemo } from 'react';
import { clientSortValues, type ClientSortColumn } from './clientSort';
import { sortRows, UNSORTED, type SortState } from './tableSort';
import { useSortParams } from './useSortParams';

export interface ClientSort<T, C> {
  /** `rows` in the chosen order — the arrival order until a header is pressed. */
  rows: T[];
  /** The columns with `sortable` set on every one that can be sorted. Hand these to `DataTable`. */
  columns: (C & { sortable?: boolean })[];
  sort: SortState;
  setSort: (next: SortState) => void;
}

export function useClientSort<T, C extends ClientSortColumn<T>>(
  columns: readonly C[],
  rows: readonly T[],
  opts?: {
    prefix?: string;
    /** Whether `rows` is the whole list. While the server has cut it short no column is offered:
     *  sorting what arrived would present part of the list as the order of all of it. */
    complete?: boolean;
  },
): ClientSort<T, C> {
  const complete = opts?.complete ?? true;
  const values = useMemo(() => (complete ? clientSortValues(columns) : {}), [columns, complete]);
  const keys = useMemo(() => Object.keys(values), [values]);
  const [sort, setSort] = useSortParams(keys, UNSORTED, opts?.prefix ?? '');
  const sorted = useMemo(
    () => (sort.by === '' ? [...rows] : sortRows(rows, sort, values)),
    [rows, sort, values],
  );
  const sortable = useMemo(
    () => columns.map((c) => (c.key in values ? { ...c, sortable: true } : c)),
    [columns, values],
  );
  return { rows: sorted, columns: sortable, sort, setSort };
}
