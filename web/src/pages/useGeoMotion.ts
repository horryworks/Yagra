// SPDX-License-Identifier: AGPL-3.0-only
// The Geo map's movement (ADR-293): every pan and zoom goes through here.
//
// Three views are kept. `view` is React state: the one the map is *drawn* for. `live` is what the
// pane shows this frame, and `target` is where the operator asked to go. While the map moves only
// `live` changes, and `paint` shows it by moving the layers already drawn; `view` follows once the
// map has rested, which is the one moment the paths are drawn again.

import { type MutableRefObject, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { type GeoView } from './geoProjection';
import { easeShare, redrawMidMove, stepView } from './geoMotion';

/** How long the map must be still before it is redrawn sharp. Longer than the gap between two
 *  notches of a turning wheel, so a zoom is not interrupted by a redraw at every notch. */
const REST_MS = 120;
/** At most one redraw this often while the map is still moving. */
const MID_MOVE_REDRAW_MS = 250;
/** The most one frame may count for, so a stall is not followed by a leap. */
const MAX_FRAME_MS = 50;

export interface PaneSize {
  w: number;
  h: number;
}

export interface GeoMotion {
  /** The view the map is drawn for, or `null` before it has been placed. */
  view: GeoView | null;
  /** Where the map is heading; equal to what is shown when it is still. */
  target: MutableRefObject<GeoView | null>;
  /** What the pane shows right now. */
  live: MutableRefObject<GeoView | null>;
  /** Be there at once, and draw it. */
  jumpTo: (v: GeoView) => void;
  /** Move there smoothly. */
  glideTo: (v: GeoView) => void;
  /** Follow a finger or the mouse: show it this frame, with no easing. */
  follow: (v: GeoView) => void;
  /** Draw what is shown now, without waiting for the map to rest. */
  settle: () => void;
}

function prefersReducedMotion(): boolean {
  return (
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

/** `paint(drawn, live)` places the drawn layers so that they show `live`. It is called every frame
 *  of a move, and after every render, because a render puts the layers back where `view` has them.
 *  While `pressed`, resting redraws nothing: a redraw may regroup the pins, and the marker under the
 *  finger would be gone before its click arrives. The page settles once the press is over. */
export function useGeoMotion(
  size: MutableRefObject<PaneSize>,
  overscan: number,
  pressed: MutableRefObject<boolean>,
  paint: (drawn: GeoView, live: GeoView) => void,
): GeoMotion {
  const [view, setView] = useState<GeoView | null>(null);
  const live = useRef<GeoView | null>(null);
  const target = useRef<GeoView | null>(null);
  const drawn = useRef<GeoView | null>(null);
  const frame = useRef(0);
  const rest = useRef(0);
  const lastFrame = useRef(0);
  const lastDraw = useRef(0);
  const paintRef = useRef(paint);

  const settle = useCallback(() => {
    window.clearTimeout(rest.current);
    lastDraw.current = performance.now();
    setView(live.current);
  }, []);

  const tick = useCallback(
    (now: number) => {
      frame.current = 0;
      const to = target.current;
      const from = live.current;
      if (!to || !from) return;
      const { w, h } = size.current;
      const dt = Math.min(MAX_FRAME_MS, now - lastFrame.current);
      lastFrame.current = now;
      const next = from === to ? to : stepView(from, to, easeShare(dt), w, h);
      live.current = next;
      if (drawn.current) {
        paintRef.current(drawn.current, next);
        if (
          now - lastDraw.current > MID_MOVE_REDRAW_MS &&
          redrawMidMove(drawn.current, next, w, h, overscan)
        ) {
          settle();
        }
      }
      if (next !== to) frame.current = requestAnimationFrame(tick);
      window.clearTimeout(rest.current);
      if (next === to) {
        rest.current = window.setTimeout(() => {
          if (!pressed.current) settle();
        }, REST_MS);
      }
    },
    [size, overscan, pressed, settle],
  );

  const run = useCallback(() => {
    if (frame.current) return;
    window.clearTimeout(rest.current);
    // The first frame of a move counts as an ordinary one, not as the time since the last move.
    lastFrame.current = performance.now() - 8;
    frame.current = requestAnimationFrame(tick);
  }, [tick]);

  const jumpTo = useCallback((v: GeoView) => {
    cancelAnimationFrame(frame.current);
    frame.current = 0;
    window.clearTimeout(rest.current);
    live.current = v;
    target.current = v;
    setView(v);
  }, []);

  const glideTo = useCallback(
    (v: GeoView) => {
      target.current = v;
      if (!live.current || prefersReducedMotion()) live.current = v;
      run();
    },
    [run],
  );

  const follow = useCallback(
    (v: GeoView) => {
      target.current = v;
      live.current = v;
      run();
    },
    [run],
  );

  // No dependency list: any render may have put a layer back, and the paint is a few style writes.
  useLayoutEffect(() => {
    paintRef.current = paint;
    drawn.current = view;
    if (view && live.current) paint(view, live.current);
  });

  useEffect(
    () => () => {
      cancelAnimationFrame(frame.current);
      window.clearTimeout(rest.current);
      frame.current = 0;
    },
    [],
  );

  return { view, target, live, jumpTo, glideTo, follow, settle };
}
