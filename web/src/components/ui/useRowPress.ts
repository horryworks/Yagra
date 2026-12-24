// SPDX-License-Identifier: AGPL-3.0-only
// Shift+click for a run of rows and Ctrl/⌘+click for one more, on any list whose rows are ticked
// (ADR-256 Inc.5). A click with a modifier counts anywhere on the row, not only on its box; one
// without is left to whatever the row already does. What a press selects is `lib/selectAll.ts`;
// this file reads the event and remembers the last row pressed.

import { useMemo, useRef } from 'react';
import type { ChangeEvent, MouseEvent } from 'react';
import { pressRow } from '../../lib/selectAll';

/** What answers a click itself: a link's Ctrl+click must stay "open in a new tab". */
const CONTROL = 'a, button, input, select, textarea, label, [role="button"], [role="switch"]';

/** The control inside the row that was hit. The row itself may be a `<label>`, which is no hit. */
function controlHit(e: MouseEvent<HTMLElement>): Element | null {
  const hit = (e.target as Element).closest(CONTROL);
  return hit !== null && hit !== e.currentTarget && e.currentTarget.contains(hit) ? hit : null;
}

/** A popover a cell opens is drawn elsewhere, yet React bubbles its clicks to the row. */
const isOutside = (e: MouseEvent<HTMLElement>) => !e.currentTarget.contains(e.target as Node);

export interface RowPressHandlers {
  /** The row box's `onChange`. */
  onBox: (e: ChangeEvent<HTMLInputElement>, key: string) => void;
  /** The row's `onClick`. True when it was a selecting press, so the row does nothing else. */
  onRow: (e: MouseEvent<HTMLElement>, key: string) => boolean;
  /** The row's `onMouseDown`: stops Shift+click from highlighting the text in between. */
  onRowMouseDown: (e: MouseEvent<HTMLElement>) => void;
}

/** `visibleKeys` are the rows on screen that can be ticked, in the order they are drawn. */
export function useRowPress(
  visibleKeys: readonly string[],
  selected: ReadonlySet<string>,
  onChange: ((next: Set<string>) => void) | undefined,
  disabled = false,
): RowPressHandlers {
  const anchor = useRef<string | null>(null);
  return useMemo(() => {
    const press = (key: string, range: boolean, on: boolean) => {
      const next = pressRow(visibleKeys, selected, anchor.current, { key, range, on });
      anchor.current = key;
      onChange?.(next);
    };
    return {
      onBox: (e, key) =>
        // A checkbox's change is dispatched from its click, which carries the modifier keys.
        press(key, (e.nativeEvent as unknown as { shiftKey?: boolean }).shiftKey === true, e.target.checked),
      onRow: (e, key) => {
        if (!e.shiftKey && !e.ctrlKey && !e.metaKey) return false;
        if (disabled || isOutside(e) || controlHit(e) || !visibleKeys.includes(key)) return false;
        // A `<label>` row would also press its box, and browsers disagree on whether it does so
        // with a modifier held.
        e.preventDefault();
        press(key, e.shiftKey, e.shiftKey || !selected.has(key));
        return true;
      },
      onRowMouseDown: (e) => {
        if (!e.shiftKey || isOutside(e)) return;
        const hit = controlHit(e);
        if (hit === null || hit.matches('input[type="checkbox"]')) e.preventDefault();
      },
    };
  }, [visibleKeys, selected, onChange, disabled]);
}
