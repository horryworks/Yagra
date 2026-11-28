// SPDX-License-Identifier: AGPL-3.0-only
// Boxes an operator placed by hand on one level of the network map (ADR-274). The computed layout
// (`graphLayout.ts`) is always made first; a placement only overrides the boxes it names, and every
// judgement about a drag — snapping, where a moved box's lines run, what is saved — lives here,
// where Vitest can reach it.
//
// A placement row is keyed by the map's own box id. A box's `x`/`y` is its top-left corner. What
// hangs from a box (one access point, or a bundle of them) is keyed `hang:<parent box id>` and its
// `x`/`y` is the offset of its centre from the parent's centre: keyed by the parent, so one access
// point becoming a bundle keeps its place.

import { PAD, type GraphLayout, type PlacedEdge, type PlacedNode } from './graphLayout';

/** The grid a box's top-left corner snaps to: the layout's own padding, so a computed level and a
 *  placed one share it. A box (168 by 48) is exactly 7 by 2 cells. */
export const GRID = PAD;

/** What hangs from a box snaps its centre to half a cell, which is where a box's centre lies, so it
 *  can sit straight under the middle of its parent. */
export const HANG_GRID = GRID / 2;

/** How far a key press moves a box with the grid switched off. */
export const FREE_STEP = 4;

const HANG_PREFIX = 'hang:';

/** One stored row, as the API spells it. */
export interface PlacementRow {
  box_id: string;
  x: number;
  y: number;
}

/** A level's placement: box id (or `hang:` key) to its stored point. */
export type Placement = ReadonlyMap<string, { x: number; y: number }>;

export const EMPTY_PLACEMENT: Placement = new Map();

/** The key a hung item is placed under: its parent's. */
export function hangKey(parent: string): string {
  return `${HANG_PREFIX}${parent}`;
}

export function placementFrom(rows: readonly PlacementRow[] | undefined): Placement {
  return new Map((rows ?? []).map((r) => [r.box_id, { x: r.x, y: r.y }]));
}

/** The rows to send, in id order, so two equal placements send the same body. */
export function placementRows(p: Placement): PlacementRow[] {
  return [...p]
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))
    .map(([box_id, { x, y }]) => ({ box_id, x, y }));
}

export function samePlacement(a: Placement, b: Placement): boolean {
  if (a.size !== b.size) return false;
  for (const [k, v] of a) {
    const w = b.get(k);
    if (!w || w.x !== v.x || w.y !== v.y) return false;
  }
  return true;
}

function snap(v: number, step: number): number {
  return Math.round(v / step) * step;
}

/** The key a node's stored point lives under. */
function keyOf(n: PlacedNode): string {
  return n.hungFrom ? hangKey(n.hungFrom) : n.id;
}

/** Whether `n` was placed by hand: a pin is drawn on it. */
export function isPlaced(p: Placement, n: PlacedNode): boolean {
  return p.has(keyOf(n));
}

/** A line between the centres of its two ends; a box is drawn over its own end of it. */
function straight(e: PlacedEdge, a: PlacedNode, b: PlacedNode): PlacedEdge {
  return {
    ...e,
    x1: a.cx,
    y1: a.cy,
    x2: b.cx,
    y2: b.cy,
    kind: 'line',
    path: undefined,
    chip: { x: (a.cx + b.cx) / 2, y: (a.cy + b.cy) / 2 },
  };
}

/** Redraw every line with an end in `moved`; the rest keep the shape the layout gave them. */
function redraw(nodes: PlacedNode[], edges: PlacedEdge[], moved: ReadonlySet<string>): PlacedEdge[] {
  if (moved.size === 0) return edges;
  const byId = new Map(nodes.map((n) => [n.id, n]));
  return edges.map((e) => {
    if (!moved.has(e.from) && !moved.has(e.to)) return e;
    const a = byId.get(e.from);
    const b = byId.get(e.to);
    return a && b ? straight(e, a, b) : e;
  });
}

/** The size the whole drawing takes, so Fit still shows every box. Never smaller than computed. */
function extent(layout: GraphLayout, nodes: PlacedNode[]): { width: number; height: number } {
  let width = layout.width;
  let height = layout.height;
  for (const n of nodes) {
    // A hung item carries two lines of text under its circle.
    const below = n.hungFrom ? 40 : 0;
    width = Math.max(width, n.cx + n.w / 2 + PAD);
    height = Math.max(height, n.cy + n.h / 2 + below + PAD);
  }
  return { width, height };
}

/** Move `ids` by (dx, dy), and with each box what hangs from it, then redraw their lines. Used both
 *  for a placement and for the picture while a drag is in flight. */
export function moveNodes(layout: GraphLayout, ids: ReadonlySet<string>, dx: number, dy: number): GraphLayout {
  if (ids.size === 0 || (dx === 0 && dy === 0)) return layout;
  const moved = new Set<string>();
  const nodes = layout.nodes.map((n) => {
    const own = ids.has(n.id);
    const carried = !own && n.hungFrom !== undefined && ids.has(n.hungFrom);
    if (!own && !carried) return n;
    moved.add(n.id);
    return { ...n, cx: n.cx + dx, cy: n.cy + dy };
  });
  return { ...layout, nodes, edges: redraw(nodes, layout.edges, moved), ...extent(layout, nodes) };
}

/** Lay the stored placement over the computed layout. A box with a row goes where it was put; a
 *  hung item goes to its parent's centre plus its stored offset, or the offset the layout gave it
 *  when it has none, so it follows a parent that was moved. A row naming a box the level does not
 *  draw is ignored. Nothing is drawn left of or above the origin. */
export function applyPlacement(layout: GraphLayout, p: Placement): GraphLayout {
  if (p.size === 0) return layout;
  const auto = new Map(layout.nodes.map((n) => [n.id, n]));
  const moved = new Set<string>();
  const boxes = new Map<string, PlacedNode>();
  for (const n of layout.nodes) {
    if (n.hungFrom) continue;
    const at = p.get(n.id);
    if (!at) {
      boxes.set(n.id, n);
      continue;
    }
    const cx = Math.max(0, at.x) + n.w / 2;
    const cy = Math.max(0, at.y) + n.h / 2;
    if (cx !== n.cx || cy !== n.cy) moved.add(n.id);
    boxes.set(n.id, { ...n, cx, cy });
  }
  const nodes = layout.nodes.map((n) => {
    if (!n.hungFrom) return boxes.get(n.id)!;
    const parentAuto = auto.get(n.hungFrom);
    const parent = boxes.get(n.hungFrom);
    if (!parentAuto || !parent) return n;
    const off = p.get(hangKey(n.hungFrom)) ?? { x: n.cx - parentAuto.cx, y: n.cy - parentAuto.cy };
    const cx = Math.max(n.w / 2, parent.cx + off.x);
    const cy = Math.max(n.h / 2, parent.cy + off.y);
    if (cx === n.cx && cy === n.cy) return n;
    moved.add(n.id);
    return { ...n, cx, cy };
  });
  return { ...layout, nodes, edges: redraw(nodes, layout.edges, moved), ...extent(layout, nodes) };
}

/** What a drag of `ids`, held by `lead`, moves them by once it is let go. The grid is the lead's:
 *  a box's top-left corner lands on a cell, a hung item's offset from its parent on half a cell, and
 *  the others keep where they stand from the lead. Alt, or the grid switched off, places freely.
 *  The result never takes any of them left of or above the origin. */
export function dropDelta(
  nodes: readonly PlacedNode[],
  ids: ReadonlySet<string>,
  lead: PlacedNode,
  dx: number,
  dy: number,
  opts: { snap: boolean; alt: boolean },
): { dx: number; dy: number } {
  let ox = dx;
  let oy = dy;
  const parent = lead.hungFrom ? nodes.find((n) => n.id === lead.hungFrom) : undefined;
  // A hung item dragged with its parent goes where the parent goes: the parent's grid decides.
  if (parent && ids.has(parent.id)) lead = parent;
  if (opts.snap && !opts.alt) {
    if (lead.hungFrom && parent) {
      // Snapped by its offset from the parent, which is what is stored, so it can always sit
      // straight under the parent's middle, wherever the parent stands.
      ox = snap(lead.cx + dx - parent.cx, HANG_GRID) - (lead.cx - parent.cx);
      oy = snap(lead.cy + dy - parent.cy, HANG_GRID) - (lead.cy - parent.cy);
    } else if (lead.hungFrom) {
      ox = snap(lead.cx + dx, HANG_GRID) - lead.cx;
      oy = snap(lead.cy + dy, HANG_GRID) - lead.cy;
    } else {
      const left = lead.cx - lead.w / 2;
      const top = lead.cy - lead.h / 2;
      ox = snap(left + dx, GRID) - left;
      oy = snap(top + dy, GRID) - top;
    }
  }
  return clampToOrigin(nodes, ids, ox, oy);
}

/** Keep every moved box, and what hangs from it, at or right of and below the origin. */
function clampToOrigin(
  nodes: readonly PlacedNode[],
  ids: ReadonlySet<string>,
  dx: number,
  dy: number,
): { dx: number; dy: number } {
  let minX = Infinity;
  let minY = Infinity;
  for (const n of nodes) {
    if (!ids.has(n.id) && !(n.hungFrom && ids.has(n.hungFrom))) continue;
    minX = Math.min(minX, n.cx - n.w / 2);
    minY = Math.min(minY, n.cy - n.h / 2);
  }
  if (minX === Infinity) return { dx, dy };
  return { dx: Math.max(dx, -minX), dy: Math.max(dy, -minY) };
}

/** The placement after `ids` moved by (dx, dy) from where `layout` draws them. A box stores its new
 *  top-left; a hung item stores its new offset from its parent (unchanged when the parent moved
 *  with it). Other rows are kept as they were. */
export function placeAfterDrop(
  layout: GraphLayout,
  p: Placement,
  ids: ReadonlySet<string>,
  dx: number,
  dy: number,
): Placement {
  const byId = new Map(layout.nodes.map((n) => [n.id, n]));
  const next = new Map(p);
  for (const id of ids) {
    const n = byId.get(id);
    if (!n) continue;
    if (n.hungFrom) {
      const parent = byId.get(n.hungFrom);
      if (!parent) continue;
      const pdx = ids.has(parent.id) ? dx : 0;
      const pdy = ids.has(parent.id) ? dy : 0;
      next.set(keyOf(n), {
        x: Math.round(n.cx + dx - (parent.cx + pdx)),
        y: Math.round(n.cy + dy - (parent.cy + pdy)),
      });
    } else {
      next.set(n.id, { x: Math.round(n.cx - n.w / 2 + dx), y: Math.round(n.cy - n.h / 2 + dy) });
    }
  }
  return next;
}

/** Where every dragged thing, and what hangs from a dragged box, would land: the dashed outlines
 *  drawn while a drag is in flight. */
export function ghostsFor(
  layout: GraphLayout,
  ids: ReadonlySet<string>,
  dx: number,
  dy: number,
): { id: string; x: number; y: number; w: number; h: number; round: boolean }[] {
  return layout.nodes
    .filter((n) => ids.has(n.id) || (n.hungFrom !== undefined && ids.has(n.hungFrom)))
    .map((n) => ({
      id: n.id,
      x: n.cx + dx - n.w / 2,
      y: n.cy + dy - n.h / 2,
      w: n.w,
      h: n.h,
      round: n.hungFrom !== undefined,
    }));
}

const ARROWS: Record<string, [number, number]> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

/** The move one arrow key asks for, before snapping: a cell (half a cell for a hung item), or a
 *  few pixels with the grid off. Null for any other key. */
export function arrowMove(key: string, lead: PlacedNode, snapOn: boolean): { dx: number; dy: number } | null {
  const d = ARROWS[key];
  if (!d) return null;
  const step = snapOn ? (lead.hungFrom ? HANG_GRID : GRID) : FREE_STEP;
  return { dx: d[0] * step, dy: d[1] * step };
}

/** Which things a drag moves: the whole marked set when the held thing is in it, otherwise the held
 *  thing alone. */
export function dragSet(marked: ReadonlySet<string>, lead: string): Set<string> {
  return marked.has(lead) && marked.size > 1 ? new Set(marked) : new Set([lead]);
}

/** What the "moved" notice names: one box by name, a bundle by its parent, several by count. */
export type MovedWhat =
  | { kind: 'one'; name: string }
  | { kind: 'aps'; parent: string }
  | { kind: 'many'; count: number };

export function movedWhat(layout: GraphLayout, ids: ReadonlySet<string>): MovedWhat {
  if (ids.size !== 1) return { kind: 'many', count: ids.size };
  const [id] = ids;
  const n = layout.nodes.find((x) => x.id === id);
  if (n?.bundle) return { kind: 'aps', parent: n.name };
  return { kind: 'one', name: n?.name ?? id };
}
