// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { bundleId, layoutGraph, type GraphLink, type GraphNode, type PlacedNode } from './graphLayout';
import {
  EMPTY_PLACEMENT,
  GRID,
  HANG_GRID,
  applyPlacement,
  arrowMove,
  dragSet,
  dropDelta,
  ghostsFor,
  hangKey,
  isPlaced,
  moveNodes,
  movedWhat,
  placeAfterDrop,
  placementFrom,
  placementRows,
  samePlacement,
  type Placement,
} from './placement';

function node(id: string, extra: Partial<GraphNode> = {}): GraphNode {
  return { id, kind: 'node', name: id, state: 'ok', sub: null, rootCause: null, ap: false, role: 'other', ...extra };
}

let n = 1;
function link(a: string, b: string): GraphLink {
  return { id: `l${n++}`, a, b, source: 'lldp', count: 1 };
}

/** A switch with one access point and another switch with two (a bundle), under one router. */
function level() {
  const nodes = [
    node('node:r', { role: 'edge' }),
    node('node:s1', { role: 'l2_switch' }),
    node('node:s2', { role: 'l2_switch' }),
    node('node:ap1', { ap: true, role: 'access_point' }),
    node('node:ap2', { ap: true, role: 'access_point' }),
    node('node:ap3', { ap: true, role: 'access_point' }),
  ];
  const links = [
    link('node:r', 'node:s1'),
    link('node:r', 'node:s2'),
    link('node:s1', 'node:ap1'),
    link('node:s2', 'node:ap2'),
    link('node:s2', 'node:ap3'),
  ];
  return layoutGraph({ nodes, links });
}

const at = (l: { nodes: PlacedNode[] }, id: string) => l.nodes.find((x) => x.id === id)!;
const set = (...ids: string[]) => new Set(ids);

describe('the layout says what hangs from what', () => {
  it('names the parent of a single access point and of a bundle, and the ends of every line', () => {
    const l = level();
    expect(at(l, 'node:ap1').hungFrom).toBe('node:s1');
    expect(at(l, bundleId('node:s2')).hungFrom).toBe('node:s2');
    expect(at(l, 'node:s1').hungFrom).toBeUndefined();
    const ids = new Set(l.nodes.map((x) => x.id));
    for (const e of l.edges) {
      expect(ids.has(e.from), e.id).toBe(true);
      expect(ids.has(e.to), e.id).toBe(true);
    }
    const bundleLine = l.edges.find((e) => e.box === bundleId('node:s2'))!;
    expect([bundleLine.from, bundleLine.to].sort()).toEqual([bundleId('node:s2'), 'node:s2'].sort());
  });
});

describe('applyPlacement', () => {
  it('draws the computed layout when nothing is placed', () => {
    const l = level();
    expect(applyPlacement(l, EMPTY_PLACEMENT)).toBe(l);
  });

  it('puts a placed box where it was put, and what hangs from it follows', () => {
    const l = level();
    const s1 = at(l, 'node:s1');
    const ap1 = at(l, 'node:ap1');
    const p = placementFrom([{ box_id: 'node:s1', x: 480, y: 600 }]);
    const out = applyPlacement(l, p);
    expect(at(out, 'node:s1').cx).toBe(480 + s1.w / 2);
    expect(at(out, 'node:s1').cy).toBe(600 + s1.h / 2);
    // The access point keeps the offset the layout gave it.
    expect(at(out, 'node:ap1').cx - at(out, 'node:s1').cx).toBe(ap1.cx - s1.cx);
    expect(at(out, 'node:ap1').cy - at(out, 'node:s1').cy).toBe(ap1.cy - s1.cy);
    expect(out.height).toBeGreaterThanOrEqual(600 + s1.h);
  });

  it('redraws only the lines touching what moved, as straight lines between centres', () => {
    const l = level();
    const out = applyPlacement(l, placementFrom([{ box_id: 'node:s1', x: 480, y: 600 }]));
    for (const e of out.edges) {
      const before = l.edges.find((x) => x.id === e.id)!;
      const touches = [e.from, e.to].some((id) => id === 'node:s1' || id === 'node:ap1');
      if (!touches) {
        expect(e).toBe(before);
        continue;
      }
      const a = at(out, e.from);
      const b = at(out, e.to);
      expect(e.kind).toBe('line');
      expect(e.path).toBeUndefined();
      expect({ x1: e.x1, y1: e.y1, x2: e.x2, y2: e.y2 }).toEqual({ x1: a.cx, y1: a.cy, x2: b.cx, y2: b.cy });
      expect(e.chip).toEqual({ x: (a.cx + b.cx) / 2, y: (a.cy + b.cy) / 2 });
    }
  });

  it('places what hangs from a box by its own offset, keyed by the parent', () => {
    const l = level();
    const s2 = at(l, 'node:s2');
    const p = placementFrom([{ box_id: hangKey('node:s2'), x: -120, y: 0 }]);
    const out = applyPlacement(l, p);
    const b = at(out, bundleId('node:s2'));
    expect(b.cx).toBe(s2.cx - 120);
    expect(b.cy).toBe(s2.cy);
    expect(isPlaced(p, b)).toBe(true);
    expect(isPlaced(p, at(out, 'node:s2'))).toBe(false);
  });

  it('keeps the place of one access point when it becomes a bundle, since the key is the parent', () => {
    const offset = { box_id: hangKey('node:s1'), x: 168, y: 0 };
    const one = applyPlacement(level(), placementFrom([offset]));
    // The same parent with a second access point: now a bundle, same key.
    const nodes = [
      node('node:r', { role: 'edge' }),
      node('node:s1', { role: 'l2_switch' }),
      node('node:ap1', { ap: true, role: 'access_point' }),
      node('node:ap9', { ap: true, role: 'access_point' }),
    ];
    const two = applyPlacement(
      layoutGraph({ nodes, links: [link('node:r', 'node:s1'), link('node:s1', 'node:ap1'), link('node:s1', 'node:ap9')] }),
      placementFrom([offset]),
    );
    const single = at(one, 'node:ap1');
    const bundle = at(two, bundleId('node:s1'));
    expect(single.cx - at(one, 'node:s1').cx).toBe(168);
    expect(bundle.cx - at(two, 'node:s1').cx).toBe(168);
  });

  it('ignores a row for a box the level does not draw, and draws one left of and above the origin', () => {
    const l = level();
    const out = applyPlacement(
      l,
      placementFrom([
        { box_id: 'node:gone', x: 24, y: 24 },
        { box_id: 'node:r', x: -500, y: -500 },
      ]),
    );
    const r = at(out, 'node:r');
    expect(r.cx - r.w / 2).toBe(-500);
    expect(r.cy - r.h / 2).toBe(-500);
    // The drawing starts a margin outside that box and still reaches the computed far corner.
    expect([out.left, out.top]).toEqual([-500 - GRID, -500 - GRID]);
    expect(out.left + out.width).toBe(l.width);
    expect(out.top + out.height).toBe(l.height);
    expect(out.nodes.length).toBe(l.nodes.length);
  });
});

describe('a drag', () => {
  it('lands a box on the grid by its top-left corner, and a hung item by its centre on half a cell', () => {
    const l = applyPlacement(level(), placementFrom([{ box_id: 'node:s1', x: 240, y: 240 }]));
    const s1 = at(l, 'node:s1');
    const d = dropDelta(l.nodes, set('node:s1'), s1, 37, 11, { snap: true, alt: false });
    expect(((s1.cx - s1.w / 2 + d.dx) % GRID + GRID) % GRID).toBe(0);
    expect(((s1.cy - s1.h / 2 + d.dy) % GRID + GRID) % GRID).toBe(0);
    expect(d).toEqual({ dx: 48, dy: 0 });

    // A hung item snaps by its offset from its parent, wherever the parent stands.
    const ap = at(l, 'node:ap1');
    const h = dropDelta(l.nodes, set('node:ap1'), ap, 17, 5, { snap: true, alt: false });
    expect(((ap.cx + h.dx - s1.cx) % HANG_GRID + HANG_GRID) % HANG_GRID).toBe(0);
    expect(((ap.cy + h.dy - s1.cy) % HANG_GRID + HANG_GRID) % HANG_GRID).toBe(0);
  });

  it('lines an access point up straight under a parent that stands off the grid', () => {
    const l = level();
    const s1 = at(l, 'node:s1');
    const ap = at(l, 'node:ap1');
    // Nudged off the parent's middle by a few pixels, it snaps back onto it.
    const h = dropDelta(l.nodes, set('node:ap1'), ap, s1.cx - ap.cx + 3, 0, { snap: true, alt: false });
    expect(ap.cx + h.dx).toBe(s1.cx);
  });

  it('moves a hung item dragged with its parent on the parent grid', () => {
    const l = applyPlacement(level(), placementFrom([{ box_id: 'node:s1', x: 240, y: 240 }]));
    const s1 = at(l, 'node:s1');
    const ap = at(l, 'node:ap1');
    const d = dropDelta(l.nodes, set('node:s1', 'node:ap1'), ap, 37, 11, { snap: true, alt: false });
    expect(((s1.cx - s1.w / 2 + d.dx) % GRID + GRID) % GRID).toBe(0);
  });

  it('places freely with Alt held or the grid off', () => {
    const l = level();
    const s1 = at(l, 'node:s1');
    expect(dropDelta(l.nodes, set('node:s1'), s1, 37, 11, { snap: true, alt: true })).toEqual({ dx: 37, dy: 11 });
    expect(dropDelta(l.nodes, set('node:s1'), s1, 37, 11, { snap: false, alt: false })).toEqual({ dx: 37, dy: 11 });
  });

  it('goes left of and above the origin, on the grid, and is drawn where it was dropped', () => {
    const l = level();
    const r = at(l, 'node:r');
    const d = dropDelta(l.nodes, set('node:r'), r, -10_000, -10_000, { snap: true, alt: false });
    const x = r.cx - r.w / 2 + d.dx;
    const y = r.cy - r.h / 2 + d.dy;
    expect(x).toBeLessThan(-9000);
    expect(y).toBeLessThan(-9000);
    expect([Math.abs(x % GRID), Math.abs(y % GRID)]).toEqual([0, 0]);
    const out = applyPlacement(l, placeAfterDrop(l, EMPTY_PLACEMENT, set('node:r'), d.dx, d.dy));
    const placed = at(out, 'node:r');
    expect([placed.cx - placed.w / 2, placed.cy - placed.h / 2]).toEqual([x, y]);
  });

  it('keeps an access point where it hangs when its parent goes past the origin', () => {
    const l = level();
    const s1 = at(l, 'node:s1');
    const ap = at(l, 'node:ap1');
    const out = applyPlacement(l, placementFrom([{ box_id: 'node:s1', x: -480, y: -240 }]));
    expect(at(out, 'node:ap1').cx - at(out, 'node:s1').cx).toBe(ap.cx - s1.cx);
    expect(at(out, 'node:ap1').cy - at(out, 'node:s1').cy).toBe(ap.cy - s1.cy);
  });

  it('moves several together and keeps where they stand from each other', () => {
    const l = level();
    const ids = set('node:s1', 'node:s2');
    const s1 = at(l, 'node:s1');
    const s2 = at(l, 'node:s2');
    const d = dropDelta(l.nodes, ids, s1, 50, 20, { snap: true, alt: false });
    const p = placeAfterDrop(l, EMPTY_PLACEMENT, ids, d.dx, d.dy);
    const a = p.get('node:s1')!;
    const b = p.get('node:s2')!;
    expect(b.x - a.x).toBe(s2.cx - s1.cx);
    expect(b.y - a.y).toBe(s2.cy - s1.cy);
  });

  it('saves a hung item as its offset from the parent, unchanged when the parent moves with it', () => {
    const l = level();
    const s1 = at(l, 'node:s1');
    const ap = at(l, 'node:ap1');
    const alone = placeAfterDrop(l, EMPTY_PLACEMENT, set('node:ap1'), 24, 12);
    expect(alone.get(hangKey('node:s1'))).toEqual({ x: ap.cx + 24 - s1.cx, y: ap.cy + 12 - s1.cy });
    const together = placeAfterDrop(l, EMPTY_PLACEMENT, set('node:s1', 'node:ap1'), 24, 12);
    expect(together.get(hangKey('node:s1'))).toEqual({ x: ap.cx - s1.cx, y: ap.cy - s1.cy });
  });

  it('carries what hangs from a dragged box in the picture and in the outlines', () => {
    const l = level();
    const moved = moveNodes(l, set('node:s1'), 10, 20);
    expect(at(moved, 'node:ap1').cx).toBe(at(l, 'node:ap1').cx + 10);
    expect(at(moved, 'node:s2').cx).toBe(at(l, 'node:s2').cx);
    const g = ghostsFor(l, set('node:s1'), 10, 20).map((x) => [x.id, x.round]);
    expect(g).toEqual([
      ['node:ap1', true],
      ['node:s1', false],
    ]);
  });

  it('moves the marked set only when the held box is in it', () => {
    expect([...dragSet(set('a', 'b'), 'a')].sort()).toEqual(['a', 'b']);
    expect([...dragSet(set('a', 'b'), 'c')]).toEqual(['c']);
    expect([...dragSet(set('a'), 'a')]).toEqual(['a']);
  });

  it('moves one cell per arrow key, half a cell for a hung item, a few pixels with the grid off', () => {
    const l = level();
    expect(arrowMove('ArrowRight', at(l, 'node:s1'), true)).toEqual({ dx: GRID, dy: 0 });
    expect(arrowMove('ArrowUp', at(l, 'node:ap1'), true)).toEqual({ dx: 0, dy: -HANG_GRID });
    expect(arrowMove('ArrowDown', at(l, 'node:s1'), false)).toEqual({ dx: 0, dy: 4 });
    expect(arrowMove('Enter', at(l, 'node:s1'), true)).toBeNull();
  });

  it('names what moved: one by name, a bundle by its parent, several by count', () => {
    const l = level();
    expect(movedWhat(l, set('node:s1'))).toEqual({ kind: 'one', name: 'node:s1' });
    expect(movedWhat(l, set(bundleId('node:s2')))).toEqual({ kind: 'aps', parent: 'node:s2' });
    expect(movedWhat(l, set('node:s1', 'node:s2'))).toEqual({ kind: 'many', count: 2 });
  });
});

describe('the rows sent and compared', () => {
  it('round-trips, sends in id order, and compares by value', () => {
    const rows = [
      { box_id: 'node:b', x: 24, y: 0 },
      { box_id: 'node:a', x: 0, y: 48 },
    ];
    const p: Placement = placementFrom(rows);
    expect(placementRows(p).map((r) => r.box_id)).toEqual(['node:a', 'node:b']);
    expect(samePlacement(p, placementFrom([...rows].reverse()))).toBe(true);
    expect(samePlacement(p, placementFrom(rows.slice(1)))).toBe(false);
    expect(samePlacement(p, placementFrom([{ ...rows[0], x: 1 }, rows[1]]))).toBe(false);
  });
});
