// SPDX-License-Identifier: AGPL-3.0-only
// Ticking rows by pressing them, on any list whose rows are ticked (ADR-256 Inc.5, Inc.6). A click
// anywhere on the row does what its box does, Ctrl/⌘+click the same, and Shift+click takes the run
// from the last row pressed. What a press selects is `lib/selectAll.ts`; this file reads the event
// and remembers that row.

import { useMemo, useRef } from 'react';
import type { ChangeEvent, MouseEvent } from 'react';
import { pressRow } from '../../lib/selectAll';
import './RowPress.css';

/** What answers a click itself: a link's Ctrl+click must stay "open in a new tab". */
const CONTROL = 'a, button, input, select, textarea, label, [role="button"], [role="switch"]';

/** The control inside the row that was hit. The row itself may be a `<label>`, which is no hit. */
function controlHit(e: MouseEvent<HTMLElement>): Element | null {
  const hit = (e.target as Element).closest(CONTROL);
  return hit !== null && hit !== e.currentTarget && e.currentTarget.contains(hit) ? hit : null;
}

/** A popover a cell opens is drawn elsewhere, yet React bubbles its clicks to the row. */
const isOutside = (e: MouseEvent<HTMLElement>) => !e.currentTarget.contains(e.target as Node);

/** A drag that selected text in the row ends in a click too, and that one is not a press. */
function draggedText(e: MouseEvent<HTMLElement>): boolean {
  const s = window.getSelection();
  return s !== null && !s.isCollapsed && e.currentTarget.contains(s.anchorNode);
}

/** The classes of a row that can be pressed. None for one that cannot: it has no box either. */
export const rowPressClass = (pressable: boolean, picked: boolean): string =>
  pressable ? (picked ? 'row-press is-picked' : 'row-press') : '';

export interface RowPressHandlers {
  /** The row box's `onChange`. */
  onBox: (e: ChangeEvent<HTMLInputElement>, key: string) => void;
  /** The row's `onClick`. */
  onRow: (e: MouseEvent<HTMLElement>, key: string) => void;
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
        if (disabled || isOutside(e) || controlHit(e) || !visibleKeys.includes(key)) return;
        if (!e.shiftKey && !e.ctrlKey && !e.metaKey) {
          // A `<label>` row presses its own box.
          if (e.currentTarget instanceof HTMLLabelElement || draggedText(e)) return;
        }
        // Browsers disagree on whether a label presses its box with a modifier held.
        e.preventDefault();
        press(key, e.shiftKey, e.shiftKey || !selected.has(key));
      },
      onRowMouseDown: (e) => {
        if (!e.shiftKey || isOutside(e)) return;
        const hit = controlHit(e);
        if (hit === null || hit.matches('input[type="checkbox"]')) e.preventDefault();
      },
    };
  }, [visibleKeys, selected, onChange, disabled]);
}
