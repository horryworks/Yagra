// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { backdropGround } from './geoBackdrop';
import {
  backdropBlits,
  easeShare,
  pictureCover,
  pictureShift,
  pinTransform,
  redrawMidMove,
  stepView,
  wheelFactor,
} from './geoMotion';
import {
  clampGeoView,
  fitWorld,
  type GeoView,
  MAP_HEIGHT,
  MAP_WIDTH,
  zoomGeoView,
} from './geoProjection';

const W = 1200;
const H = 600;
const at = (scale: number, mx: number, my: number): GeoView =>
  clampGeoView({ scale, tx: W / 2 - mx * scale, ty: H / 2 - my * scale }, W, H);
/** The map longitude (in map units, folded) under pane x. */
const under = (v: GeoView, px: number) =>
  ((((px - v.tx) / v.scale) % MAP_WIDTH) + MAP_WIDTH) % MAP_WIDTH;

describe('wheelFactor', () => {
  const wheel = (deltaY: number, more = {}) =>
    wheelFactor({ deltaY, deltaMode: 0, ctrlKey: false, ...more });

  it('is the old step for one notch, and in proportion for less', () => {
    expect(wheel(-100)).toBeCloseTo(1.15, 6);
    expect(wheel(100)).toBeCloseTo(1 / 1.15, 6);
    expect(wheel(-50) * wheel(-50)).toBeCloseTo(wheel(-100), 6);
    expect(wheel(0)).toBe(1);
  });

  it('reads lines as pixels, a pinch faster, and caps a spin', () => {
    expect(wheel(-3, { deltaMode: 1 })).toBeCloseTo(1.15, 6);
    expect(wheel(-10, { ctrlKey: true })).toBeGreaterThan(wheel(-10));
    // Ctrl with a mouse wheel is a whole notch, not a pinch.
    expect(wheel(-100, { ctrlKey: true })).toBeCloseTo(1.15, 6);
    expect(wheel(-1e6)).toBe(wheel(-400));
  });
});

describe('stepView', () => {
  const run = (from: GeoView, to: GeoView, dt = 16) => {
    const path = [from];
    for (let i = 0; i < 200 && path[path.length - 1] !== to; i++) {
      path.push(stepView(path[path.length - 1], to, easeShare(dt), W, H));
    }
    return path;
  };

  it('keeps the point under the cursor still all the way, and arrives', () => {
    const from = at(8, 300, 150);
    const to = zoomGeoView(from, 4, 900, 200, W, H);
    const path = run(from, to);
    expect(path[path.length - 1]).toBe(to);
    expect(path.length).toBeGreaterThan(10);
    for (const v of path) {
      expect(under(v, 900)).toBeCloseTo(under(from, 900), 3);
      expect((200 - v.ty) / v.scale).toBeCloseTo((200 - from.ty) / from.scale, 3);
    }
    // Always closer, never past it.
    for (let i = 1; i < path.length; i++) {
      expect(path[i].scale).toBeGreaterThanOrEqual(path[i - 1].scale);
    }
  });

  it('takes the short way across the date line', () => {
    const from = at(10, 715, 180);
    const to = at(10, 5, 180);
    const moved = run(from, to).map((v) => under(v, W / 2));
    // 10 units across the seam, not 710 back over the world.
    expect(moved.every((x) => x >= 714 || x <= 6)).toBe(true);
  });

  it('never leaves the world on the way out to the floor', () => {
    for (const v of run(at(60, 40, 30), fitWorld(W, H))) {
      expect(v).toEqual(clampGeoView(v, W, H));
    }
  });

  it('is one jump when asked for all of it', () => {
    const to = at(30, 100, 100);
    expect(stepView(at(5, 300, 150), to, 1, W, H)).toBe(to);
  });

  it('covers the same ground at 60 and at 120 frames a second', () => {
    const from = at(5, 300, 150);
    const to = at(20, 300, 150);
    const slow = stepView(from, to, easeShare(16), W, H);
    const half = stepView(from, to, easeShare(8), W, H);
    expect(stepView(half, to, easeShare(8), W, H).scale).toBeCloseTo(slow.scale, 6);
  });
});

describe('pictureShift', () => {
  it('puts every point of the picture where the live view has it', () => {
    const drawn = at(8, 300, 150);
    const live = zoomGeoView(drawn, 1.7, 200, 500, W, H);
    const s = pictureShift(drawn, live, W);
    for (const [mx, my] of [[290, 140], [320, 160]]) {
      expect((mx * drawn.scale + drawn.tx) * s.k + s.dx).toBeCloseTo(mx * live.scale + live.tx, 6);
      expect((my * drawn.scale + drawn.ty) * s.k + s.dy).toBeCloseTo(my * live.scale + live.ty, 6);
    }
  });

  it('does not jump a world when the view folds', () => {
    const drawn = clampGeoView({ scale: 4, tx: -10, ty: -200 }, W, H);
    const live = clampGeoView({ scale: 4, tx: 40, ty: -200 }, W, H);
    expect(live.tx).toBeLessThan(-2000);
    expect(pictureShift(drawn, live, W).dx).toBeCloseTo(50, 6);
  });
});

describe('redrawMidMove', () => {
  const drawn = at(50, 300, 150);
  const panned = (px: number) => clampGeoView({ ...drawn, tx: drawn.tx + px }, W, H);

  it('waits while the picture still covers the pane', () => {
    expect(pictureCover(pictureShift(drawn, drawn, W), W, H, 0)).toBe(1);
    expect(redrawMidMove(drawn, panned(100), W, H, 128)).toBe(false);
  });

  it('redraws after a long pan or a deep zoom', () => {
    expect(redrawMidMove(drawn, panned(900), W, H, 128)).toBe(true);
    expect(redrawMidMove(drawn, zoomGeoView(drawn, 3.5, 600, 300, W, H), W, H, 128)).toBe(true);
  });

  it('leaves it to the backdrop while that is still sharp enough', () => {
    expect(redrawMidMove(at(5, 300, 150), fitWorld(W, H), W, H, 0)).toBe(false);
  });
});

describe('backdropBlits', () => {
  it('fills the pane exactly, with two pieces across the seam', () => {
    for (const v of [fitWorld(W, H), at(10, 5, 180), at(10, 715, 180), at(240, 300, 100)]) {
      const blits = backdropBlits(v, W, H, MAP_HEIGHT);
      const area = blits.reduce((sum, b) => sum + b.dw * b.dh, 0);
      expect(area).toBeCloseTo(W * H, 3);
      for (const b of blits) expect(b.sw / b.dw).toBeCloseTo(3 / v.scale, 6);
    }
    expect(backdropBlits(at(10, 5, 180), W, H, MAP_HEIGHT)).toHaveLength(2);
  });
});

describe('pinTransform', () => {
  it('puts a pin on its site, in the copy of the world the pane shows', () => {
    const v = at(10, 715, 180);
    expect(pinTransform(715, 180, v)).toBe('translate(600 300)');
    // Ten units past the date line: drawn in the second copy, not 7,200 px to the left.
    expect(pinTransform(5, 180, v)).toBe('translate(700 300)');
  });
});

describe('backdropGround', () => {
  const layer = (className: string) => ({ className, d: 'M0 0' });
  it('paints water last, so a lake is not covered by the band it sits in', () => {
    const names = backdropGround({ sea: [layer('sea')], land: [layer('land')] }).shapes.map(
      (s) => s.className,
    );
    expect(names[0]).toBe('sea');
    expect(names[1]).toContain('geopage-relief-lowland');
    expect(names[2]).toBe('land');
    expect(names[3]).toContain('geopage-lake');
    expect(backdropGround(null).ground).toBe('geopage-ocean');
  });
});
