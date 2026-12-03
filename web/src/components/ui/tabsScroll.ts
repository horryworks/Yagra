// SPDX-License-Identifier: AGPL-3.0-only
// Moving a tab list that is wider than its pane (ADR-272 Inc.2 decision 3). Shift + wheel and a
// trackpad already scroll it natively; this adds the two a mouse-and-keyboard operator reaches for
// first: dragging the row, and the arrow keys on a focused tab.
//
// The judgements are pure functions so Vitest can reach them; `useTabListGestures` only wires them
// to the DOM.

import { useCallback, useRef } from 'react';
import type { KeyboardEvent, MouseEvent, PointerEvent } from 'react';

/** How far the pointer must travel before a press on the row is a drag rather than a click. */
export const DRAG_THRESHOLD_PX = 4;

/** Whether a press that has moved `dx` pixels sideways has become a drag. */
export function isDrag(dx: number): boolean {
  return Math.abs(dx) >= DRAG_THRESHOLD_PX;
}

/** The row's scroll position while dragging: the content follows the pointer. Computed from where
 *  the gesture started, never by adding up moves, so a dropped `pointermove` cannot make it creep. */
export function dragScrollLeft(startScrollLeft: number, startX: number, x: number): number {
  return startScrollLeft - (x - startX);
}

/** The tab an arrow key moves focus to, or null when the key is not one of ours or focus is
 *  already at that end. It stops at the ends: no wrap-around to the other side. */
export function nextTabIndex(current: number, key: string, count: number): number | null {
  if (count <= 0 || current < 0) return null;
  let next: number;
  switch (key) {
    case 'ArrowRight':
      next = current + 1;
      break;
    case 'ArrowLeft':
      next = current - 1;
      break;
    case 'Home':
      next = 0;
      break;
    case 'End':
      next = count - 1;
      break;
    default:
      return null;
  }
  if (next < 0 || next >= count || next === current) return null;
  return next;
}

interface DragState {
  pointerId: number;
  startX: number;
  startScrollLeft: number;
  dragging: boolean;
}

/** Handlers for the element carrying `role="tablist"` — the one that scrolls. */
export function useTabListGestures() {
  const drag = useRef<DragState | null>(null);
  // Set when a drag ends, read by the click that the release produces, so the tab under the
  // pointer does not open.
  const swallowClick = useRef(false);

  const onPointerDown = useCallback((e: PointerEvent<HTMLElement>) => {
    if (e.pointerType !== 'mouse' || e.button !== 0) return;
    const list = e.currentTarget;
    if (list.scrollWidth <= list.clientWidth) return;
    drag.current = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startScrollLeft: list.scrollLeft,
      dragging: false,
    };
  }, []);

  const onPointerMove = useCallback((e: PointerEvent<HTMLElement>) => {
    const d = drag.current;
    if (!d || d.pointerId !== e.pointerId) return;
    const list = e.currentTarget;
    if (!d.dragging) {
      if (!isDrag(e.clientX - d.startX)) return;
      d.dragging = true;
      list.setPointerCapture(e.pointerId);
      list.classList.add('ui-tabs-dragging');
    }
    list.scrollLeft = dragScrollLeft(d.startScrollLeft, d.startX, e.clientX);
  }, []);

  const end = useCallback((e: PointerEvent<HTMLElement>) => {
    const d = drag.current;
    if (!d || d.pointerId !== e.pointerId) return;
    drag.current = null;
    if (!d.dragging) return;
    swallowClick.current = true;
    const list = e.currentTarget;
    list.classList.remove('ui-tabs-dragging');
    if (list.hasPointerCapture(e.pointerId)) list.releasePointerCapture(e.pointerId);
    // A release outside the row produces no click; do not let the flag eat the next real one.
    window.setTimeout(() => {
      swallowClick.current = false;
    }, 0);
  }, []);

  const onClickCapture = useCallback((e: MouseEvent<HTMLElement>) => {
    if (!swallowClick.current) return;
    swallowClick.current = false;
    e.preventDefault();
    e.stopPropagation();
  }, []);

  const onKeyDown = useCallback((e: KeyboardEvent<HTMLElement>) => {
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const tabs = Array.from(e.currentTarget.querySelectorAll<HTMLElement>('[role="tab"]'));
    const current = tabs.indexOf(e.target as HTMLElement);
    const next = nextTabIndex(current, e.key, tabs.length);
    if (next === null) {
      // At an end, an arrow still belongs to the row: do not let it scroll the page instead.
      if (current >= 0 && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) e.preventDefault();
      return;
    }
    e.preventDefault();
    const target = tabs[next];
    target.focus({ preventScroll: true });
    target.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }, []);

  return {
    onPointerDown,
    onPointerMove,
    onPointerUp: end,
    onPointerCancel: end,
    onClickCapture,
    onKeyDown,
  };
}
