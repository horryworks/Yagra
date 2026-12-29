// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { EMPTY_PLACEMENT, placementRows, type Placement } from './placement';
import { HISTORY_MAX, isUndoKey, recordStep, undoStep, type PlacementHistory } from './placementHistory';

const p = (rows: Record<string, [number, number]>): Placement =>
  new Map(Object.entries(rows).map(([k, [x, y]]) => [k, { x, y }]));

/** Make the given placements one after another, as moves. */
function moves(...states: Placement[]): PlacementHistory {
  let h: PlacementHistory = [];
  for (let i = 1; i < states.length; i++) h = recordStep(h, { before: states[i - 1], after: states[i] });
  return h;
}

describe('taking moves back', () => {
  it('goes back one move at a time to where it began, and then has nothing left', () => {
    const states = [EMPTY_PLACEMENT, p({ a: [0, 0] }), p({ a: [24, 0] }), p({ a: [24, 0], b: [48, 0] })];
    let h = moves(...states);
    let now = states[3];
    for (const want of [states[2], states[1], states[0]]) {
      const u = undoStep(h, now)!;
      expect(placementRows(u.next)).toEqual(placementRows(want));
      now = u.next;
      h = u.rest;
    }
    expect(undoStep(h, now)).toBeNull();
  });

  it('brings every box back after a return to the computed layout', () => {
    const placed = p({ a: [0, 0], b: [48, 24] });
    const u = undoStep(moves(placed, EMPTY_PLACEMENT), EMPTY_PLACEMENT)!;
    expect(placementRows(u.next)).toEqual(placementRows(placed));
  });

  it('keeps what someone else placed since', () => {
    const h = moves(EMPTY_PLACEMENT, p({ a: [0, 0] }));
    const u = undoStep(h, p({ a: [0, 0], other: [96, 96] }))!;
    expect(placementRows(u.next)).toEqual(placementRows(p({ other: [96, 96] })));
  });

  it('passes over a move whose box someone else moved again, and takes back the one before', () => {
    const h = moves(EMPTY_PLACEMENT, p({ a: [0, 0] }), p({ a: [0, 0], b: [24, 0] }));
    const u = undoStep(h, p({ a: [0, 0], b: [240, 0] }))!;
    expect(placementRows(u.next)).toEqual(placementRows(p({ b: [240, 0] })));
    expect(u.rest).toEqual([]);
  });

  it('counts a run of arrow keys as one move', () => {
    let h = moves(EMPTY_PLACEMENT, p({ a: [0, 0] }));
    h = recordStep(h, { before: p({ a: [0, 0] }), after: p({ a: [24, 0] }) });
    h = recordStep(h, { before: p({ a: [24, 0] }), after: p({ a: [48, 0] }) }, true);
    expect(h).toHaveLength(2);
    expect(placementRows(undoStep(h, p({ a: [48, 0] }))!.next)).toEqual(placementRows(p({ a: [0, 0] })));
  });

  it('keeps a second box moved within the same run as a move of its own', () => {
    const states = [EMPTY_PLACEMENT, p({ a: [24, 0] }), p({ a: [24, 0], b: [0, 24] })];
    let h = moves(states[0], states[1]);
    h = recordStep(h, { before: states[1], after: states[2] }, true);
    expect(h).toHaveLength(2);
    expect(placementRows(undoStep(h, states[2])!.next)).toEqual(placementRows(states[1]));
  });

  it('drops the oldest move past the limit', () => {
    const states = Array.from({ length: HISTORY_MAX + 6 }, (_, i) => p({ a: [i, 0] }));
    const h = moves(...states);
    expect(h).toHaveLength(HISTORY_MAX);
    expect(h[0].before.get('a')).toEqual({ x: 5, y: 0 });
  });
});

describe('isUndoKey', () => {
  const key = (o: Partial<KeyboardEvent>) =>
    isUndoKey({ key: 'z', ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, ...o });
  it('is Ctrl or Command with Z alone', () => {
    expect(key({ ctrlKey: true })).toBe(true);
    expect(key({ metaKey: true, key: 'Z' })).toBe(true);
    expect(key({})).toBe(false);
    expect(key({ ctrlKey: true, shiftKey: true })).toBe(false);
    expect(key({ ctrlKey: true, key: 'x' })).toBe(false);
  });
});
