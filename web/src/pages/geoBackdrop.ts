// SPDX-License-Identifier: AGPL-3.0-only
// The coarse world kept as a bitmap under the Geo map (ADR-293 decision 4). While the map moves,
// the drawn picture may leave part of the pane bare; this fills it, so zooming out never shows an
// empty edge. It is painted once per ground (theme, relief, minute of night) and only copied after.

import { BACKDROP_PX, backdropBlits } from './geoMotion';
import { type GeoView, MAP_HEIGHT, MAP_WIDTH } from './geoProjection';
import type { ReliefLayer } from './geoRelief';
import { WORLD_LAKES, WORLD_OUTLINE } from './worldOutline';

/** A run of paths that share one class, in the order the page paints them. */
export interface BackdropShapes {
  className: string;
  paths: readonly string[];
  /** Whether the class strokes a shoreline. */
  shore?: boolean;
}

/** What the backdrop paints, in the order `GeoWorldLayer` does, without the fine tiles. */
export function backdropGround(relief: { sea: ReliefLayer[]; land: ReliefLayer[] } | null): {
  ground: string;
  shapes: BackdropShapes[];
} {
  if (!relief) {
    return {
      ground: 'geopage-ocean',
      shapes: [
        { className: 'geopage-land', paths: WORLD_OUTLINE, shore: true },
        { className: 'geopage-lake', paths: WORLD_LAKES, shore: true },
      ],
    };
  }
  const bands = (ls: ReliefLayer[]) => ls.map((l) => ({ className: l.className, paths: [l.d] }));
  return {
    ground: 'geopage-relief-sea-0',
    shapes: [
      ...bands(relief.sea),
      { className: 'geopage-land geopage-relief-lowland', paths: WORLD_OUTLINE, shore: true },
      ...bands(relief.land),
      { className: 'geopage-lake geopage-relief-sea-4', paths: WORLD_LAKES, shore: true },
    ],
  };
}

const SVG_NS = 'http://www.w3.org/2000/svg';

/**
 * Paint the world into a bitmap. The colours are read off the page's own stylesheet through a
 * throwaway element of each class inside `host`, so the bitmap cannot drift from what the map draws.
 */
export function paintBackdrop(
  host: HTMLElement,
  /** The class of the open sea, or a bitmap to paint over. */
  ground: string | HTMLCanvasElement,
  shapes: readonly BackdropShapes[],
): HTMLCanvasElement | null {
  const canvas = document.createElement('canvas');
  canvas.width = MAP_WIDTH * BACKDROP_PX;
  canvas.height = MAP_HEIGHT * BACKDROP_PX;
  const ctx = canvas.getContext('2d');
  if (!ctx) return null;
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('width', '0');
  svg.setAttribute('height', '0');
  const probe = document.createElementNS(SVG_NS, 'path');
  svg.append(probe);
  host.append(svg);
  const paintAs = (className: string) => {
    probe.setAttribute('class', className);
    const cs = getComputedStyle(probe);
    ctx.fillStyle = cs.fill;
    ctx.strokeStyle = cs.stroke;
    ctx.globalAlpha = Number(cs.fillOpacity) || 1;
  };
  if (typeof ground === 'string') {
    paintAs(ground);
    ctx.fillRect(0, 0, canvas.width, canvas.height);
  } else {
    ctx.drawImage(ground, 0, 0);
  }
  ctx.scale(BACKDROP_PX, BACKDROP_PX);
  ctx.lineWidth = 0.5 / BACKDROP_PX;
  ctx.lineJoin = 'round';
  for (const { className, paths, shore } of shapes) {
    paintAs(className);
    for (const d of paths) {
      const p = new Path2D(d);
      ctx.fill(p, 'evenodd');
      if (shore) ctx.stroke(p);
    }
  }
  svg.remove();
  return canvas;
}

/** Show the bitmap at `v` on the pane's canvas. */
export function drawBackdrop(
  canvas: HTMLCanvasElement,
  bitmap: HTMLCanvasElement,
  v: GeoView,
  vw: number,
  vh: number,
): void {
  if (canvas.width !== vw) canvas.width = vw;
  if (canvas.height !== vh) canvas.height = vh;
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  ctx.clearRect(0, 0, vw, vh);
  for (const b of backdropBlits(v, vw, vh, MAP_HEIGHT)) {
    ctx.drawImage(bitmap, b.sx, b.sy, b.sw, b.sh, b.dx, b.dy, b.dw, b.dh);
  }
}

/** Run `work` when the browser is idle; the returned function cancels it. */
export function whenIdle(work: () => void): () => void {
  if (typeof window.requestIdleCallback === 'function') {
    const id = window.requestIdleCallback(work, { timeout: 1000 });
    return () => window.cancelIdleCallback(id);
  }
  const id = window.setTimeout(work, 200);
  return () => window.clearTimeout(id);
}
