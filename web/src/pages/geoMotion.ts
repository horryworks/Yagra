// SPDX-License-Identifier: AGPL-3.0-only
// The arithmetic of a moving Geo map (ADR-293).
//
// While the map moves nothing is redrawn: the picture drawn for one view (`drawn`) is shifted and
// scaled on the GPU to stand in for another (`live`), and the live view closes in on where the
// operator asked to go (`target`). A `.ts` file because Vitest never runs `.tsx`; the loop that
// applies these to the page is `useGeoMotion.ts`.

import { clampGeoView, geoWraps, type GeoView, MAP_WIDTH, wrapPinX } from './geoProjection';

/** How fast the live view closes in on its target: the gap shrinks to 1/e in this long, so about
 *  95 % of a zoom is done in 180 ms. */
const EASE_MS = 60;
/** Closer than this to the target is there: a hundredth of a percent of zoom, a third of a pixel. */
const DONE_LOG_SCALE = 1e-4;
const DONE_PX = 0.3;

/** Zoom per pixel of wheel travel: one notch of a mouse wheel (100 px) is the old 1.15 step. */
const WHEEL_RATE = Math.log(1.15) / 100;
/** A trackpad pinch arrives as a wheel with Ctrl held and far smaller deltas. */
const PINCH_RATE = 0.01;
/** The most one event may ask for, so a free-spinning wheel cannot cross the whole range at once. */
const WHEEL_MAX_PX = 400;
/** What one line and one page of travel are worth, for a wheel that does not report pixels. */
const LINE_PX = 100 / 3;
const PAGE_PX = 400;

/** The zoom factor one wheel event asks for, in proportion to how far the wheel turned. */
export function wheelFactor(e: { deltaY: number; deltaMode: number; ctrlKey: boolean }): number {
  const unit = e.deltaMode === 1 ? LINE_PX : e.deltaMode === 2 ? PAGE_PX : 1;
  const px = Math.max(-WHEEL_MAX_PX, Math.min(WHEEL_MAX_PX, e.deltaY * unit));
  // A mouse wheel with Ctrl held sends whole notches; the pinch rate is only for small deltas.
  const rate = e.ctrlKey && Math.abs(px) < 50 ? PINCH_RATE : WHEEL_RATE;
  return Math.exp(-px * rate);
}

/** The share of the remaining gap to close after `dtMs`. The same path at any frame rate. */
export function easeShare(dtMs: number): number {
  return 1 - Math.exp(-Math.max(0, dtMs) / EASE_MS);
}

/** `offset` moved by whole worlds to the copy nearest `wanted` — the map repeats east-west. */
function nearestCopy(offset: number, wanted: number, worldPx: number): number {
  return offset + Math.round((wanted - offset) / worldPx) * worldPx;
}

/**
 * The live view after closing `share` of the gap to `target`.
 *
 * `scale` moves evenly in ratio, and `tx`/`ty` move in a straight line with it. That line is what
 * keeps the point under the cursor still: a zoom about a point changes `tx` linearly in `scale`.
 * It also keeps every step inside the world when both ends are, the edges being linear too.
 */
export function stepView(
  live: GeoView,
  target: GeoView,
  share: number,
  vw: number,
  vh: number,
): GeoView {
  // The target's nearest copy: the one whose centre is closest to what the pane shows now.
  const r = target.scale / live.scale;
  const tx = geoWraps(target.scale, vw)
    ? nearestCopy(target.tx, vw / 2 - (vw / 2 - live.tx) * r, MAP_WIDTH * target.scale)
    : target.tx;
  if (
    share >= 1 ||
    (Math.abs(Math.log(r)) < DONE_LOG_SCALE &&
      Math.abs(tx - live.tx) < DONE_PX &&
      Math.abs(target.ty - live.ty) < DONE_PX)
  ) {
    return target;
  }
  const scale = live.scale * Math.pow(r, share);
  const along =
    Math.abs(target.scale - live.scale) > live.scale * 1e-9
      ? (scale - live.scale) / (target.scale - live.scale)
      : share;
  return clampGeoView(
    {
      scale,
      tx: live.tx + (tx - live.tx) * along,
      ty: live.ty + (target.ty - live.ty) * along,
    },
    vw,
    vh,
  );
}

/** How to place a finished picture: scale it by `k` about the pane's corner, then shift it. */
export interface PictureShift {
  dx: number;
  dy: number;
  k: number;
}

/** What makes the picture drawn for `drawn` show `live`, by the copy of the world nearest the pane
 *  — the view folds east-west as it moves, and the picture must not jump a world when it does. */
export function pictureShift(drawn: GeoView, live: GeoView, vw: number): PictureShift {
  const k = live.scale / drawn.scale;
  const dx = live.tx - drawn.tx * k;
  return {
    k,
    dx: geoWraps(live.scale, vw)
      ? nearestCopy(dx, (vw / 2) * (1 - k), MAP_WIDTH * live.scale)
      : dx,
    dy: live.ty - drawn.ty * k,
  };
}

/** The backdrop's resolution, in pixels per map unit. */
export const BACKDROP_PX = 3;
/** Up to this zoom the backdrop alone is good enough to fill whatever the picture leaves bare. */
const BACKDROP_GOOD_TO = 2 * BACKDROP_PX;
/** Redraw mid-move once the picture is stretched this far … */
const MAX_STRETCH = 3;
/** … or covers less than this much of the pane. */
const MIN_COVER = 0.6;

/** The share of the pane a shifted picture covers, for a picture drawn `over` px past each edge. */
export function pictureCover(s: PictureShift, vw: number, vh: number, over: number): number {
  const span = (from: number, to: number, len: number) =>
    Math.max(0, Math.min(len, to) - Math.max(0, from)) / len;
  return (
    span(s.dx - over * s.k, s.dx + (vw + over) * s.k, vw) *
    span(s.dy - over * s.k, s.dy + (vh + over) * s.k, vh)
  );
}

/** Whether the picture has to be redrawn while the map is still moving. Redrawing costs a frame or
 *  more, so it is only for a long move at a zoom where the backdrop is visibly coarse. */
export function redrawMidMove(
  drawn: GeoView,
  live: GeoView,
  vw: number,
  vh: number,
  over: number,
): boolean {
  if (live.scale <= BACKDROP_GOOD_TO) return false;
  const s = pictureShift(drawn, live, vw);
  return s.k > MAX_STRETCH || pictureCover(s, vw, vh, over) < MIN_COVER;
}

/** One `drawImage` call: the part of the world's bitmap to read, and where in the pane it goes. */
export interface BackdropBlit {
  sx: number;
  sy: number;
  sw: number;
  sh: number;
  dx: number;
  dy: number;
  dw: number;
  dh: number;
}

/** The pieces of the world bitmap that fill the pane at `v`: only what is on screen, so the numbers
 *  stay small at any zoom, and a second piece where the world repeats. `mapH` is in map units. */
export function backdropBlits(v: GeoView, vw: number, vh: number, mapH: number): BackdropBlit[] {
  const out: BackdropBlit[] = [];
  const y0 = Math.max(0, -v.ty / v.scale);
  const y1 = Math.min(mapH, (vh - v.ty) / v.scale);
  for (const copy of geoWraps(v.scale, vw) ? [0, MAP_WIDTH] : [0]) {
    const x0 = Math.max(0, -v.tx / v.scale - copy);
    const x1 = Math.min(MAP_WIDTH, (vw - v.tx) / v.scale - copy);
    if (x1 <= x0 || y1 <= y0) continue;
    out.push({
      sx: x0 * BACKDROP_PX,
      sy: y0 * BACKDROP_PX,
      sw: (x1 - x0) * BACKDROP_PX,
      sh: (y1 - y0) * BACKDROP_PX,
      dx: (x0 + copy) * v.scale + v.tx,
      dy: y0 * v.scale + v.ty,
      dw: (x1 - x0) * v.scale,
      dh: (y1 - y0) * v.scale,
    });
  }
  return out;
}

/** Where a pin is drawn, in the pane's pixels. */
export function pinTransform(x: number, y: number, v: GeoView): string {
  return `translate(${wrapPinX(x, v) * v.scale + v.tx} ${y * v.scale + v.ty})`;
}
