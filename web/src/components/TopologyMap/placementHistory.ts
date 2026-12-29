// SPDX-License-Identifier: AGPL-3.0-only
// Taking back moves on a map level, one at a time (ADR-274 Inc.7). Kept per level for as long as
// the map is open; nothing of it is stored on the server.
//
// A step remembers what the placement was before and after it, and going back touches only the rows
// that step changed. Sending the older placement whole would also take back whatever someone else
// placed since, and the further back an operator goes the likelier that is.

import type { Placement } from './placement';

interface PlacementStep {
  before: Placement;
  after: Placement;
}

export type PlacementHistory = readonly PlacementStep[];

/** How many moves can be taken back. */
export const HISTORY_MAX = 50;

type Point = { x: number; y: number } | undefined;
const same = (a: Point, b: Point) => a?.x === b?.x && a?.y === b?.y;

/** The boxes a step moved. */
function moved({ before, after }: PlacementStep): Set<string> {
  const keys = [...before.keys(), ...after.keys()];
  return new Set(keys.filter((k) => !same(before.get(k), after.get(k))));
}

function movedTheSame(a: PlacementStep, b: PlacementStep): boolean {
  const [x, y] = [moved(a), moved(b)];
  return x.size === y.size && [...x].every((k) => y.has(k));
}

/** Add a move. `merge` folds it into the last one when it moves the same boxes, so a run of arrow
 *  keys is one step and a second box moved right after the first is another. */
export function recordStep(history: PlacementHistory, step: PlacementStep, merge = false): PlacementHistory {
  const last = history[history.length - 1];
  if (merge && last && movedTheSame(last, step)) {
    return [...history.slice(0, -1), { before: last.before, after: step.after }];
  }
  return [...history, step].slice(-HISTORY_MAX);
}

/** `current` with one step taken back, or null when that changes nothing. A row the step changed
 *  that no longer stands where the step left it was moved by someone else, and stays. */
function takeBack(current: Placement, { before, after }: PlacementStep): Placement | null {
  const next = new Map(current);
  let changed = false;
  for (const key of new Set([...before.keys(), ...after.keys()])) {
    const was = before.get(key);
    if (same(was, after.get(key)) || !same(current.get(key), after.get(key))) continue;
    if (was) next.set(key, was);
    else next.delete(key);
    changed = true;
  }
  return changed ? next : null;
}

/** The placement after taking back the newest move that still can be, and the history left. Moves
 *  with nothing left to take back (a save that failed, boxes moved again elsewhere) are passed
 *  over, so a press always does something. Null when there is none. */
export function undoStep(
  history: PlacementHistory,
  current: Placement,
): { next: Placement; rest: PlacementHistory } | null {
  for (let i = history.length - 1; i >= 0; i--) {
    const next = takeBack(current, history[i]);
    if (next) return { next, rest: history.slice(0, i) };
  }
  return null;
}

/** Whether a key press asks for Undo: Ctrl or ⌘ with Z, and not Shift, which asks for Redo. */
export function isUndoKey(e: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'metaKey' | 'shiftKey' | 'altKey'>): boolean {
  return (e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'z';
}
