// SPDX-License-Identifier: AGPL-3.0-only
// Runs of neighbouring columns that belong together, for the heading row a `DataTable` draws over
// them (ADR-224 Inc.5). It lives in a `.ts` because Vitest runs no component.

/** What a column says about the group it is in. The same object goes on every column of the group. */
export interface ColumnGroup {
  /** Tells one group from its neighbour. */
  key: string;
  label: string;
  /** Tint the group from the heading to the last row, so it reads apart from what is beside it. */
  shaded?: boolean;
}

/** One heading and the grid lines it runs between (`grid-column: from / to`). */
export interface ColumnGroupSpan extends ColumnGroup {
  from: number;
  to: number;
}

/** The headings to draw, left to right. A group split by another column gets one heading per part:
 *  a heading that ran over a column outside its group would name that column wrongly. */
export function columnGroupSpans(columns: readonly { group?: ColumnGroup }[]): ColumnGroupSpan[] {
  const spans: ColumnGroupSpan[] = [];
  columns.forEach(({ group }, i) => {
    if (!group) return;
    const last = spans[spans.length - 1];
    if (last && last.key === group.key && last.to === i + 1) last.to = i + 2;
    else spans.push({ ...group, from: i + 1, to: i + 2 });
  });
  return spans;
}
