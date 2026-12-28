// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { columnGroupSpans } from './columnGroups';

const a = { key: 'a', label: 'A', shaded: true };
const b = { key: 'b', label: 'B' };

describe('columnGroupSpans', () => {
  it('draws nothing for a table with no groups', () => {
    expect(columnGroupSpans([{}, {}])).toEqual([]);
  });

  it('runs one heading over neighbouring columns of a group', () => {
    expect(columnGroupSpans([{}, { group: a }, { group: a }, { group: b }])).toEqual([
      { ...a, from: 2, to: 4 },
      { ...b, from: 4, to: 5 },
    ]);
  });

  it('never runs a heading over a column outside the group', () => {
    expect(columnGroupSpans([{ group: a }, {}, { group: a }])).toEqual([
      { ...a, from: 1, to: 2 },
      { ...a, from: 3, to: 4 },
    ]);
  });
});
