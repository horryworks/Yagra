// SPDX-License-Identifier: AGPL-3.0-only
// The judgements behind dragging and arrow-keying a tab row (ADR-272 Inc.2 decision 3).
// tabsScroll.ts touches no DOM at import time, so this node-environment test can load it.

import { describe, expect, it } from 'vitest';
import { DRAG_THRESHOLD_PX, dragScrollLeft, isDrag, nextTabIndex } from './tabsScroll';

describe('nextTabIndex', () => {
  it('moves one tab with the arrows', () => {
    expect(nextTabIndex(2, 'ArrowRight', 9)).toBe(3);
    expect(nextTabIndex(2, 'ArrowLeft', 9)).toBe(1);
  });
  it('stops at the ends instead of wrapping round', () => {
    expect(nextTabIndex(8, 'ArrowRight', 9)).toBeNull();
    expect(nextTabIndex(0, 'ArrowLeft', 9)).toBeNull();
  });
  it('Home and End go to the ends, and do nothing when already there', () => {
    expect(nextTabIndex(4, 'Home', 9)).toBe(0);
    expect(nextTabIndex(4, 'End', 9)).toBe(8);
    expect(nextTabIndex(0, 'Home', 9)).toBeNull();
    expect(nextTabIndex(8, 'End', 9)).toBeNull();
  });
  it('ignores other keys and a focus outside the tabs', () => {
    expect(nextTabIndex(2, 'ArrowDown', 9)).toBeNull();
    expect(nextTabIndex(2, 'Enter', 9)).toBeNull();
    expect(nextTabIndex(-1, 'ArrowRight', 9)).toBeNull();
    expect(nextTabIndex(0, 'ArrowRight', 0)).toBeNull();
  });
});

describe('drag', () => {
  it('is a click until the pointer has travelled the threshold, either way', () => {
    expect(isDrag(DRAG_THRESHOLD_PX - 1)).toBe(false);
    expect(isDrag(-(DRAG_THRESHOLD_PX - 1))).toBe(false);
    expect(isDrag(DRAG_THRESHOLD_PX)).toBe(true);
    expect(isDrag(-DRAG_THRESHOLD_PX)).toBe(true);
  });
  it('moves the content with the pointer, from where the gesture started', () => {
    // Dragging left by 50px shows 50px more of the right-hand tabs.
    expect(dragScrollLeft(10, 300, 250)).toBe(60);
    expect(dragScrollLeft(60, 300, 340)).toBe(20);
  });
});
