// SPDX-License-Identifier: AGPL-3.0-only
// Pure, side-effect-free layout for one level of the network map (ADR-043, ADR-191). Kept out of
// the React component so it unit-tests in the node env (no DOM) — and because Vitest only runs
// `.ts`, so a judgement left in the `.tsx` is a judgement nothing tests.
//
// This replaces the tidy-tree that served the dependency map. That layout assumed a forest of
// single-parent trees, which is what `nodes.parent_id` could express; the connectivity graph is
// undirected and keeps redundant links, so a tree layout cannot draw it at all — two paths to the
// same node is the case the whole feature exists to represent.
//
// Since ADR-191 a level holds three kinds of box — a node, a subfolder drawn as one box, and a
// dashed stub for links leaving the level — each with its own size. Every grid cell fits the
// largest, so boxes of different kinds never overlap.
//
// Since ADR-191 Inc.5 a Wi-Fi access point is not a box in the grid. The grid is laid out from the
// other boxes and the links between them (the backbone); each access point then hangs in a band
// under its parent — the backbone box it is linked to in the highest row. A column widens for
// whatever is drawn beside one of its boxes and a row grows by one band for whatever hangs under
// it, so nothing overlaps its neighbour. An island of access points with no backbone box to hang
// from is laid out as backbone, so it is still drawn.
//
// Since ADR-191 Inc.9 a parent carries one drawn thing at most: the access point itself when it
// has one, or a single bundle standing for all of them when it has two or more. The lines from the
// members collapse onto the bundle, and lines between two members of one bundle are not drawn. A
// parent with a backbone box in a row below it carries that thing beside its box instead of under
// it, so the bundle does not sit on the lines down to its children.
//
// Since ADR-191 Inc.6 the rows follow what each device does, as the server judged it: routers and
// firewalls on top, then switches that route, then switches that do not, and everything else (a
// wireless controller, a server, a folder or stub box, an island of access points) one row below
// the nearest box it is linked to. Inside one of those three bands a box linked to the band above
// starts it, and the band splits into rows by hops from those starts, so a daisy-chained access
// switch sits under the one it hangs off. A component with no router or switch in it at all keeps
// the plain layout below (rooted at its best-connected box), so such a level does not move.
//
// Since ADR-191 Inc.14 a level keeps a shape a pane can be fitted to. A rank holding more boxes than
// its component's cap (`rowCap`, about the square root of the component, never under eight) is drawn
// as several rows, and components that would run past one band's width (`shelfCols`) continue on a
// band below. Before that, a router with forty switches under it, or a folder of hundreds of
// islands, was one strip tens of thousands of pixels wide that no zoom could show. A level under
// both thresholds lays out exactly as before.
//
// Since ADR-274 Inc.5 every box stands on the grid a dragged box snaps to: its top-left corner on a
// multiple of `GRID`, and what hangs from it a multiple of `HANG_GRID` from its centre. So a box
// moved by hand lines up with the ones nobody moved.
//
// Since ADR-191 Inc.16 a node with no link is drawn as well, one by one in a grid under everything
// else: boxes first, in role order, then access points from a row of their own. They are placed
// after the rest, so they never move a linked box.
//
// ⚠️ DETERMINISM IS A REQUIREMENT, NOT A NICETY.
// The map re-fetches on a timer. A layout that depends on input order, on a random seed, or on
// iteration-until-converged would reshuffle every cycle and be unusable. So: adjacency lists are
// sorted, components are ordered by (size, lowest id), the barycentre pass runs a fixed number of
// sweeps with an id tiebreak, an access point's parent and its place in the group break ties on
// the id, and nothing here reads a clock or a random number.
//
// The fit-once guard in `TopologyMap.tsx` is the *other* half of that and neither replaces the
// other: the guard stops the viewport being reset under the operator, determinism stops the content
// moving underneath a preserved viewport. Removing either one brings the jumping back.

import { MAP_ROLES, type MapRole, type NodeState } from '../../types/api';
import { worstState } from '../../lib/nodeState';

/** The grid a box's top-left corner stands on, computed or dragged (ADR-274). */
export const GRID = 24;
/** What hangs from a box stands this fine a grid away from its parent's centre, so it can sit
 *  straight under the middle of it. */
export const HANG_GRID = GRID / 2;

/** `v` moved to the nearest multiple of `step`. */
export function snap(v: number, step: number): number {
  return Math.round(v / step) * step;
}

/** What a box on the map stands for: a node, a subfolder drawn as one box, or a stub for links
 *  that leave the level. */
export const GRAPH_NODE_KINDS = ['node', 'folder', 'external'] as const;
export type GraphNodeKind = (typeof GRAPH_NODE_KINDS)[number];

/** Box size per kind, in px. Exported so the renderer and tests agree on sizing. */
export const BOX_SIZE: Record<GraphNodeKind, { w: number; h: number }> = {
  node: { w: 150, h: 42 },
  folder: { w: 200, h: 76 },
  external: { w: 160, h: 56 },
};
/** A node box tall enough for a second line: the subfolder a node is filed in, on a level drawn
 *  flat (ADR-191 Inc.2). Still shorter than a folder box, so the grid cell does not grow. */
export const NODE_TALL = { w: BOX_SIZE.node.w, h: 52 };

/** An access point is a circle this wide, with its name underneath (ADR-191 Inc.5). */
export const AP_SIZE = { w: 40, h: 40 };
/** A bundle of access points is a slightly larger circle (ADR-191 Inc.9). */
export const BUNDLE_SIZE = { w: 48, h: 48 };
/** The width an access point or a bundle takes, its label included; the label is cut to fit it. */
export const AP_PITCH = 104;
/** The band under a row that holds the access points hanging below it: the circle, two lines of
 *  text under it, and the gap below. */
export const AP_LINE_H = 96;
/** Gap between a parent's box and the access points drawn beside it. */
export const SIDE_GAP = 28;

/** The id of the bundle standing for the access points under `parent` (a box id). */
export function bundleId(parent: string): string {
  return `apgroup:${parent}`;
}

/** Whether a box id names a bundle of access points. */
export function isBundleId(id: string): boolean {
  return id.startsWith('apgroup:');
}

/** Re-exported for the map's own modules; the rule lives in `lib/nodeState`. */
export { worstState };

/** The size one box is drawn at. */
export function boxSize(n: Pick<GraphNode, 'kind' | 'sub' | 'ap' | 'bundle'>): { w: number; h: number } {
  if (n.bundle) return BUNDLE_SIZE;
  if (n.kind === 'node' && n.ap) return AP_SIZE;
  return n.kind === 'node' && n.sub ? NODE_TALL : BOX_SIZE[n.kind];
}

/** The largest box: every grid cell fits it. */
const BOX_W = Math.max(...GRAPH_NODE_KINDS.map((k) => BOX_SIZE[k].w));
const BOX_H = Math.max(...GRAPH_NODE_KINDS.map((k) => BOX_SIZE[k].h));
/** Gap between a box and the next column / row of the grid. With the largest box each makes a whole
 *  number of `GRID` steps (240 by 120), which is what keeps every row and column on the grid. */
const COL_GAP = 40;
const ROW_GAP = 44;
/** Outer padding around the whole diagram. */
export const PAD = GRID;
/** Gutter between two connected components laid out side by side. */
const COMPONENT_GAP = 2;

export const CELL_W = BOX_W + COL_GAP;
export const CELL_H = BOX_H + ROW_GAP;

/** Where a box's top-left corner goes inside its cell: the grid point nearest to centring it across,
 *  and the first one at or below centring it down, so every box shorter than a folder's shares one
 *  top edge along a row. */
function cornerInCell(size: { w: number; h: number }): { x: number; y: number } {
  return { x: snap((BOX_W - size.w) / 2, GRID), y: Math.ceil((BOX_H - size.h) / 2 / GRID) * GRID };
}

/** The lowest any box reaches in its row. */
const ROW_BOTTOM = Math.max(
  ...[...GRAPH_NODE_KINDS.map((k) => BOX_SIZE[k]), NODE_TALL, AP_SIZE].map((s) => cornerInCell(s).y + s.h),
);

/** A rank never wraps at fewer boxes than this, so a small site draws as it always has. */
export const ROW_WRAP_MIN = 8;
/** A level's components never start a second band below this many columns. */
export const SHELF_MIN_COLS = 16;

/** How many boxes one drawn row of a component of `size` boxes may hold before the rank wraps:
 *  about the square root, so a component comes out roughly as wide as it is tall in cells (a cell is
 *  wider than it is tall, which leaves the diagram a little wider than tall, like a screen). */
export function rowCap(size: number): number {
  return Math.max(ROW_WRAP_MIN, Math.ceil(Math.sqrt(size)));
}

/** One rank as the rows it is drawn in: unchanged when it fits `cap`, otherwise cut into the fewest
 *  rows that fit, as even as possible, the longer ones first. Order is kept. An empty rank is one
 *  empty row. */
export function wrapRow<T>(row: readonly T[], cap: number): T[][] {
  if (row.length <= cap) return [[...row]];
  const lines = Math.ceil(row.length / cap);
  const per = Math.ceil(row.length / lines);
  const out: T[][] = [];
  for (let i = 0; i < row.length; i += per) out.push(row.slice(i, i + per));
  return out;
}

/** How wide, in columns, one band of components may grow before the next starts under it: the
 *  square root of the area they cover, never narrower than the widest of them or `SHELF_MIN_COLS`. */
export function shelfCols(blocks: readonly { rows: readonly unknown[]; width: number }[]): number {
  const area = blocks.reduce((sum, b) => sum + (b.width + COMPONENT_GAP) * b.rows.length, 0);
  return Math.max(SHELF_MIN_COLS, ...blocks.map((b) => b.width), Math.ceil(Math.sqrt(area)));
}

/** Fixed barycentre sweeps. Two forward passes and two back; more buys almost nothing on the graph
 *  shapes a network produces, and "iterate until stable" would make the result depend on how the
 *  input happened to be ordered. */
const SWEEPS = 4;

/** One box to place. */
export interface GraphNode {
  id: string;
  kind: GraphNodeKind;
  name: string;
  /** The colour it is drawn with: a node's state, a folder's worst member. */
  state: NodeState;
  /** A second line under the name (a folder's counts, where a stub leads, the subfolder a node is
   *  filed in on a flat level), or null. */
  sub: string | null;
  /** Upstream root-cause node id (dependency suppression), or null. */
  rootCause: string | null;
  /** A Wi-Fi access point: drawn as a circle under its parent rather than as a box in the grid.
   *  Only a `node` can be one. */
  ap: boolean;
  /** What the node does in the network, which decides its row (ADR-191 Inc.6). A folder or stub
   *  box is `other`. */
  role: MapRole;
  /** Set by the layout only, on the box standing for two or more access points under one parent
   *  (ADR-191 Inc.9). Never part of the input. */
  bundle?: ApBundleInfo;
}

/** One access point inside a bundle. */
export interface BundleMember {
  /** Its box id, the one it would have had on its own. */
  id: string;
  name: string;
  state: NodeState;
}

/** What a bundle stands for. */
export interface ApBundleInfo {
  /** The box id of the parent the access points hang from. */
  parent: string;
  /** In name order, then id. */
  members: BundleMember[];
}

/** The band a role is drawn in, top first. Everything at `UNTIERED` takes the row under the
 *  nearest box it is linked to instead of a band of its own. */
const TIER_OF_ROLE: Record<MapRole, number> = {
  edge: 0,
  l3_switch: 1,
  l2_switch: 2,
  access_point: 3,
  other: 3,
};
const UNTIERED = 3;

/** The rows of a tiered level, top first, as the side panel names them (ADR-200 replaced the
 *  sentence that spelled this out). An access point hangs under its parent rather than taking a
 *  row, so it is not one of them. Derived from `TIER_OF_ROLE`, so the legend cannot disagree with
 *  the layout. */
export const ROW_ORDER: readonly MapRole[] = MAP_ROLES.filter((r) => r !== 'access_point').sort(
  (a, b) => TIER_OF_ROLE[a] - TIER_OF_ROLE[b],
);

function tierOf(n: GraphNode): number {
  // An N-1 core sends no `role`; such a node takes the untiered row rather than no row at all.
  return n.kind === 'node' ? (TIER_OF_ROLE[n.role] ?? UNTIERED) : UNTIERED;
}

/** One line to draw between two boxes. */
export interface GraphLink {
  id: string;
  a: string;
  b: string;
  /** The strongest evidence behind it — what to colour and label it with. */
  source: string;
  /** How many links it bundles. */
  count: number;
}

/** A box placed at a pixel center, ready to render. */
export interface PlacedNode extends GraphNode {
  /** Center coordinates in the SVG's own (untransformed) coordinate space. */
  cx: number;
  cy: number;
  w: number;
  h: number;
  /** This node's alert is suppressed under an upstream cause. */
  suppressed: boolean;
  /** Set on a hung access point or bundle: the box id of the parent it hangs from (ADR-274 keys
   *  where it is placed by that parent). */
  hungFrom?: string;
}

/** An edge as pixel endpoints. Rank-adjacent edges are straight lines; everything else bows so it
 *  does not run through the boxes between its ends. */
export interface PlacedEdge {
  id: string;
  /** The box ids at its two ends, in no particular order (ADR-274 redraws a line whose end moved). */
  from: string;
  to: string;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  /** `line` for a rank-adjacent edge, `bow` for a same-rank or rank-skipping one. */
  kind: 'line' | 'bow';
  /** SVG path data, for `bow` edges only. */
  path?: string;
  /** The strongest evidence behind this link — what to colour and label it with. */
  source: string;
  /** How many links it bundles. */
  count: number;
  /** Where the count chip sits: the middle of the line, or of the bow. */
  chip: { x: number; y: number };
  /** The end farther from the anchor is suppressed under an upstream cause — drawn muted. */
  suppressed: boolean;
  /** Set on a line drawn for a bundle of access points (ADR-191 Inc.9): it stands for several of
   *  the level's lines, so selecting it selects this box (the bundle) instead. */
  box?: string;
}

export interface GraphLayout {
  nodes: PlacedNode[];
  edges: PlacedEdge[];
  /** The top-left corner of the diagram: 0, 0 as computed, negative once a box was placed left of
   *  or above that (ADR-274 Inc.6). */
  left: number;
  top: number;
  /** Full diagram size in px from that corner (before pan/zoom), so the caller can fit-to-view. */
  width: number;
  height: number;
  /** How many connected components the graph has. More than one is normal, not an error: a device
   *  that speaks no discovery protocol, or a site reached over a link nothing reported, is its own
   *  island. */
  componentCount: number;
}

export interface GraphInput {
  nodes: GraphNode[];
  links: GraphLink[];
  /** Where to root the layout. Without one, the highest-degree box stands in, which puts the most
   *  connected thing at the top. */
  anchorId?: string | null;
}

function byText(x: string, y: string): number {
  return x < y ? -1 : x > y ? 1 : 0;
}

/** The caller's anchor when it is among `ids`, otherwise the box with the most backbone links,
 *  ties broken by the lowest id. `ids` must be sorted and non-empty. */
function anchorOf(ids: string[], badj: Map<string, string[]>, anchorId: string | null): string {
  if (anchorId && ids.includes(anchorId)) return anchorId;
  return ids.reduce((best, id) => {
    const d = (badj.get(id) ?? []).length;
    const bd = (badj.get(best) ?? []).length;
    return d > bd || (d === bd && id < best) ? id : best;
  }, ids[0]);
}

/** Hop distance from `starts` (all at 0), moving only through `within`. */
function hops(starts: string[], within: Set<string>, badj: Map<string, string[]>): Map<string, number> {
  const depth = new Map<string, number>(starts.map((id) => [id, 0]));
  const queue = [...starts];
  while (queue.length > 0) {
    const cur = queue.shift()!;
    const d = depth.get(cur)!;
    for (const next of badj.get(cur) ?? []) {
      if (within.has(next) && !depth.has(next)) {
        depth.set(next, d + 1);
        queue.push(next);
      }
    }
  }
  return depth;
}

/**
 * The row of every box of one connected component (`members`, sorted).
 *
 * With no router or switch in the component this is the plain layout: hop distance from the
 * anchor. Otherwise each role band (edge, L3, L2) gets consecutive rows — a band starts from its
 * boxes linked to a higher band and splits by hops inside itself; an empty band takes no row — and
 * every other box sits one row under the nearest box it is linked to.
 */
function rankComponent(
  members: string[],
  badj: Map<string, string[]>,
  byId: Map<string, GraphNode>,
  anchorId: string | null,
): Map<string, number> {
  const tier = new Map(members.map((id) => [id, tierOf(byId.get(id)!)]));
  if (members.every((id) => tier.get(id) === UNTIERED)) {
    return hops([anchorOf(members, badj, anchorId)], new Set(members), badj);
  }
  const rank = new Map<string, number>();
  let base = 0;
  for (let t = 0; t < UNTIERED; t++) {
    const band = members.filter((id) => tier.get(id) === t);
    if (band.length === 0) continue;
    let starts = band.filter((id) => (badj.get(id) ?? []).some((n) => tier.get(n)! < t));
    if (starts.length === 0) starts = [anchorOf(band, badj, anchorId)];
    const depth = hops(starts, new Set(band), badj);
    let deepest = 0;
    for (const id of band) {
      const d = depth.get(id) ?? 0;
      rank.set(id, base + d);
      deepest = Math.max(deepest, d);
    }
    base += deepest + 1;
  }
  // Everything else: one row under the nearest ranked box, relaxed to a fixed point so a chain of
  // such boxes (a controller behind a server) steps down one row per hop. The fixed point is the
  // shortest distance, so it does not depend on the order the boxes are visited in.
  const rest = members.filter((id) => tier.get(id) === UNTIERED);
  let changed = true;
  while (changed) {
    changed = false;
    for (const id of rest) {
      let best = Infinity;
      for (const n of badj.get(id) ?? []) {
        const r = rank.get(n);
        if (r !== undefined) best = Math.min(best, r + 1);
      }
      if (best < (rank.get(id) ?? Infinity)) {
        rank.set(id, best);
        changed = true;
      }
    }
  }
  return rank;
}

/**
 * Lay out one level of the map.
 *
 * The output depends only on the *content* of the input, never on its order — see the file header.
 */
export function layoutGraph(input: GraphInput): GraphLayout {
  const byId = new Map(input.nodes.map((n) => [n.id, n]));

  // 1. Adjacency, with every list sorted. This single sort is what makes every later step
  //    order-independent; without it, BFS visit order would follow the input array.
  const adj = new Map<string, string[]>();
  const edgeOf = new Map<string, GraphLink>();
  for (const link of [...input.links].sort((x, y) => byText(x.id, y.id))) {
    const { a, b } = link;
    if (!a || !b || a === b) continue;
    if (!byId.has(a) || !byId.has(b)) continue;
    const key = a < b ? `${a}|${b}` : `${b}|${a}`;
    if (edgeOf.has(key)) continue;
    edgeOf.set(key, link);
    if (!adj.has(a)) adj.set(a, []);
    if (!adj.has(b)) adj.set(b, []);
    adj.get(a)!.push(b);
    adj.get(b)!.push(a);
  }
  for (const list of adj.values()) list.sort();

  const looseFolders = input.nodes
    .filter((n) => n.kind === 'folder' && !adj.has(n.id))
    .sort((x, y) => byText(x.name, y.name) || byText(x.id, y.id));

  // 1b. Which access points hang under a parent. An access point linked to no backbone box, even
  //     through other access points, belongs to an island of access points only; there is nothing
  //     to hang it from, so it joins the backbone and is laid out like any box.
  const isAp = (id: string) => {
    const n = byId.get(id)!;
    return n.kind === 'node' && n.ap;
  };
  const hung = new Set<string>();
  const visited = new Set<string>();
  for (const start of [...adj.keys()].sort()) {
    if (!isAp(start) || visited.has(start)) continue;
    const cluster: string[] = [];
    let attached = false;
    const queue = [start];
    visited.add(start);
    while (queue.length > 0) {
      const cur = queue.shift()!;
      cluster.push(cur);
      for (const next of adj.get(cur) ?? []) {
        if (!isAp(next)) {
          attached = true;
        } else if (!visited.has(next)) {
          visited.add(next);
          queue.push(next);
        }
      }
    }
    if (attached) for (const id of cluster) hung.add(id);
  }
  // The backbone: every linked box but the hung access points, and the links between them. A box
  // whose only links go to access points is still a member — it is their parent.
  const badj = new Map<string, string[]>();
  for (const [id, list] of adj) {
    if (!hung.has(id)) badj.set(id, list.filter((n) => !hung.has(n)));
  }
  const linked = [...badj.keys()].sort();

  // 2. Connected components of the backbone, by iterative BFS. Each component is identified by its
  //    lowest id, and components are ordered by (size desc, lowest id) so the biggest island reads
  //    first and the order never depends on which box the input happened to list first.
  const seen = new Set<string>();
  const components: string[][] = [];
  for (const start of linked) {
    if (seen.has(start)) continue;
    const members: string[] = [];
    const queue = [start];
    seen.add(start);
    while (queue.length > 0) {
      const cur = queue.shift()!;
      members.push(cur);
      for (const next of badj.get(cur) ?? []) {
        if (!seen.has(next)) {
          seen.add(next);
          queue.push(next);
        }
      }
    }
    members.sort();
    components.push(members);
  }
  components.sort((x, y) => y.length - x.length || (x[0] < y[0] ? -1 : 1));

  const cell = new Map<string, { col: number; rank: number }>();
  let maxRank = -1;

  // Each component as the rows it is drawn in, top first, before it is given a place.
  const blocks: { rows: string[][]; width: number }[] = [];
  for (const members of components) {
    // 3-4. Rows. See the file header: role bands when the component holds a router or switch,
    //      otherwise hop distance from one anchor.
    const rank = rankComponent(members, badj, byId, input.anchorId ?? null);

    const rows = new Map<number, string[]>();
    for (const id of members) {
      const r = rank.get(id) ?? 0;
      if (!rows.has(r)) rows.set(r, []);
      rows.get(r)!.push(id);
    }
    for (const list of rows.values()) list.sort();
    const ranks = [...rows.keys()].sort((x, y) => x - y);

    // 5. Barycentre ordering: place each box near the average position of its neighbours in the
    //    adjacent rank, a fixed number of times. Classic Sugiyama crossing reduction — cheap, and
    //    deterministic because the sweep count is fixed and ties break on the id.
    const pos = new Map<string, number>();
    for (const r of ranks) rows.get(r)!.forEach((id, i) => pos.set(id, i));
    for (let sweep = 0; sweep < SWEEPS; sweep++) {
      const order = sweep % 2 === 0 ? ranks : [...ranks].reverse();
      const towards = sweep % 2 === 0 ? -1 : 1;
      for (const r of order) {
        const row = rows.get(r)!;
        const bary = new Map<string, number>();
        for (const id of row) {
          const neighbours = (badj.get(id) ?? []).filter((n) => (rank.get(n) ?? -1) === r + towards);
          const sum = neighbours.reduce((acc, n) => acc + (pos.get(n) ?? 0), 0);
          bary.set(id, neighbours.length > 0 ? sum / neighbours.length : (pos.get(id) ?? 0));
        }
        row.sort((x, y) => bary.get(x)! - bary.get(y)! || (x < y ? -1 : 1));
        row.forEach((id, i) => pos.set(id, i));
      }
    }

    // 6. A rank wider than the component's cap is drawn as several rows, in the order step 5 left
    //    it, so twenty access switches under one router read as a block rather than a strip a map
    //    cannot be fitted to (ADR-191 Inc.14). A rank with no box keeps its empty row.
    const cap = rowCap(members.length);
    const drawn: string[][] = [];
    const lastRank = ranks.length > 0 ? ranks[ranks.length - 1] : -1;
    for (let r = 0; r <= lastRank; r++) drawn.push(...wrapRow(rows.get(r) ?? [], cap));
    blocks.push({ rows: drawn, width: Math.max(0, ...drawn.map((row) => row.length)) });
  }

  // 6a. Cells. Components are laid left to right, the biggest first, and a component that would
  //     take the band past `shelfWidth` starts a new band under the tallest one so far — so a level
  //     of many islands is a block, not a line (ADR-191 Inc.14). A level narrower than
  //     `SHELF_MIN_COLS` stays on one band, as before.
  const shelfWidth = shelfCols(blocks);
  let xOffsetCells = 0;
  let shelfTop = 0;
  let shelfRows = 0;
  for (const block of blocks) {
    if (xOffsetCells > 0 && xOffsetCells + block.width > shelfWidth) {
      shelfTop += shelfRows;
      xOffsetCells = 0;
      shelfRows = 0;
    }
    block.rows.forEach((row, r) => {
      row.forEach((id, i) => cell.set(id, { col: xOffsetCells + i, rank: shelfTop + r }));
    });
    maxRank = Math.max(maxRank, shelfTop + block.rows.length - 1);
    shelfRows = Math.max(shelfRows, block.rows.length);
    xOffsetCells += block.width + COMPONENT_GAP;
  }

  // 6b. A folder with no link on this level still gets its box — the box is the way down a level.
  //     They go in a grid below everything linked, in name order.
  if (looseFolders.length > 0) {
    const cols = Math.max(4, Math.ceil(Math.sqrt(looseFolders.length)));
    const top = maxRank >= 0 ? maxRank + 2 : 0;
    looseFolders.forEach((f, i) => {
      const rank = top + Math.floor(i / cols);
      cell.set(f.id, { col: i % cols, rank });
      maxRank = Math.max(maxRank, rank);
    });
  }

  // 6b'. A node with no link (ADR-191 Inc.16), under the loose folders: boxes in role order, then
  //      access points from a row of their own. The grid is as wide as the level already is, so it
  //      adds height before it adds width.
  const looseNodes = input.nodes.filter((n) => n.kind === 'node' && !adj.has(n.id));
  if (looseNodes.length > 0) {
    let used = 0;
    for (const { col } of cell.values()) used = Math.max(used, col + 1);
    const cols = Math.max(4, Math.ceil(Math.sqrt(looseNodes.length)), used);
    let top = maxRank >= 0 ? maxRank + 2 : 0;
    for (const group of [looseNodes.filter((n) => !n.ap), looseNodes.filter((n) => n.ap)]) {
      group.sort((x, y) => tierOf(x) - tierOf(y) || byText(x.name, y.name) || byText(x.id, y.id));
      group.forEach((n, i) => {
        const rank = top + Math.floor(i / cols);
        cell.set(n.id, { col: i % cols, rank });
        maxRank = Math.max(maxRank, rank);
      });
      if (group.length > 0) top = maxRank + 1;
    }
  }

  // 6c. Each hung access point's parent: of its backbone neighbours, the one in the highest row,
  //     then the lowest id. One linked only to other access points takes the parent of the nearest
  //     one that has its own (fewest hops, then lowest id) — a mesh repeater hangs beside the AP it
  //     repeats. Step 1b moved every island to the backbone, so every hung one finds a parent.
  const parentOf = hangAccessPoints(hung, adj, cell);
  const groups = new Map<string, string[]>();
  for (const [ap, parent] of parentOf) {
    if (!groups.has(parent)) groups.set(parent, []);
    groups.get(parent)!.push(ap);
  }
  for (const list of groups.values()) {
    list.sort((x, y) => byText(byId.get(x)!.name, byId.get(y)!.name) || byText(x, y));
  }

  // 6c'. One drawn thing per parent (Inc.9): the access point itself, or one bundle for two or
  //      more. `itemOf` maps every hung access point to the box that stands for it.
  const items = new Map<string, GraphNode>();
  const itemOf = new Map<string, string>();
  const parentOfItem = new Map<string, string>();
  for (const [parent, list] of [...groups].sort((x, y) => byText(x[0], y[0]))) {
    let item: GraphNode;
    if (list.length === 1) {
      item = byId.get(list[0])!;
    } else {
      const members = list.map((id) => {
        const n = byId.get(id)!;
        return { id, name: n.name, state: n.state };
      });
      item = {
        id: bundleId(parent),
        kind: 'node',
        name: byId.get(parent)!.name,
        state: worstState(members.map((m) => m.state)),
        sub: null,
        rootCause: null,
        ap: true,
        role: 'access_point',
        bundle: { parent, members },
      };
    }
    items.set(parent, item);
    parentOfItem.set(item.id, parent);
    for (const id of list) itemOf.set(id, item.id);
  }
  // A parent with a backbone box in a lower row carries its thing beside its box, off the lines down.
  const beside = new Set<string>();
  for (const parent of items.keys()) {
    const r = cell.get(parent)!.rank;
    if ((badj.get(parent) ?? []).some((n) => (cell.get(n)?.rank ?? -1) > r)) beside.add(parent);
  }
  const besideOffset = (parent: string) =>
    Math.ceil((boxSize(byId.get(parent)!).w / 2 + SIDE_GAP + AP_PITCH / 2) / HANG_GRID) * HANG_GRID;

  // 6d. Column widths and row heights. A column is centred on its boxes and reaches out on the
  //     right for anything drawn beside one; a row grows by one band when something hangs under it.
  //     With no access point every column is CELL_W and every row CELL_H. A widened column is
  //     rounded up to the grid, so the columns after it stay on it.
  let maxCol = 0;
  for (const { col } of cell.values()) maxCol = Math.max(maxCol, col);
  const colL = new Array<number>(maxCol + 1).fill(BOX_W / 2);
  const colR = new Array<number>(maxCol + 1).fill(BOX_W / 2);
  const apBands = new Array<number>(Math.max(maxRank, 0) + 1).fill(0);
  for (const parent of items.keys()) {
    const { col, rank } = cell.get(parent)!;
    if (beside.has(parent)) colR[col] = Math.max(colR[col], besideOffset(parent) + AP_PITCH / 2);
    else apBands[rank] = 1;
  }
  const colLeft: number[] = [];
  let x = PAD;
  for (let c = 0; c <= maxCol; c++) {
    colLeft.push(x);
    x += Math.ceil((colL[c] + colR[c] + COL_GAP) / GRID) * GRID;
  }
  const rowTop: number[] = [];
  let y = PAD;
  for (let r = 0; r <= maxRank; r++) {
    rowTop.push(y);
    y += CELL_H + apBands[r] * AP_LINE_H;
  }

  const placed: PlacedNode[] = [];
  const at = new Map<string, { cx: number; cy: number; w: number; h: number; rootCause: string | null }>();
  const put = (n: GraphNode, cx: number, cy: number) => {
    const size = boxSize(n);
    at.set(n.id, { cx, cy, w: size.w, h: size.h, rootCause: n.rootCause });
    placed.push({ ...n, cx, cy, w: size.w, h: size.h, suppressed: n.rootCause != null });
  };
  for (const [id, { col, rank }] of cell) {
    const n = byId.get(id)!;
    const size = boxSize(n);
    const corner = cornerInCell(size);
    put(n, colLeft[col] + corner.x + size.w / 2, rowTop[rank] + corner.y + size.h / 2);
  }
  for (const [parent, item] of items) {
    const p = at.get(parent)!;
    if (beside.has(parent)) {
      put(item, p.cx + besideOffset(parent), p.cy);
    } else {
      const middle = rowTop[cell.get(parent)!.rank] + CELL_H + boxSize(item).h / 2;
      put(item, p.cx, p.cy + snap(middle - p.cy, HANG_GRID));
    }
    placed[placed.length - 1].hungFrom = parent;
  }
  placed.sort((a, b) => byText(a.id, b.id));

  // 7. Edges. A rank-adjacent pair is a straight line from the bottom of one box to the top of the
  //    next. A same-rank or rank-skipping pair bows sideways so it does not run through the boxes
  //    between its ends; the bow's direction and size come from the endpoints' own coordinates, so
  //    it is deterministic. A line touching a hung access point is drawn to the thing standing for
  //    it (Inc.9): the lines from one bundle to one box collapse into one, and a line between two
  //    members of one bundle is not drawn. The line from a parent to its own thing is straight —
  //    sideways when the thing is beside it — and any other bows off the straight line.
  const edges: PlacedEdge[] = [];
  const drawHung = (id: string, a: string, b: string, source: string, count: number, box?: string) => {
    const qa = at.get(a)!;
    const qb = at.get(b)!;
    // Draw from the higher end, so the far end is the one whose suppression mutes the line.
    const aFirst = qa.cy < qb.cy || (qa.cy === qb.cy && qa.cx <= qb.cx);
    const fromId = aFirst ? a : b;
    const [from, to] = aFirst ? [qa, qb] : [qb, qa];
    const suppressed = to.rootCause != null;
    const parent = parentOfItem.get(a) === b ? b : parentOfItem.get(b) === a ? a : null;
    let edge: PlacedEdge;
    if (parent !== null && beside.has(parent)) {
      const p = at.get(parent)!;
      const it = parent === a ? qb : qa;
      const x1 = p.cx + p.w / 2;
      const x2 = it.cx - it.w / 2;
      edge = {
        id,
        from: a,
        to: b,
        x1,
        y1: p.cy,
        x2,
        y2: it.cy,
        kind: 'line',
        source,
        count,
        chip: { x: (x1 + x2) / 2, y: p.cy },
        suppressed: it.rootCause != null,
      };
    } else if (parent === fromId) {
      const y1 = from.cy + from.h / 2;
      const y2 = to.cy - to.h / 2;
      const chip = { x: (from.cx + to.cx) / 2, y: (y1 + y2) / 2 };
      edge = { id, from: a, to: b, x1: from.cx, y1, x2: to.cx, y2, kind: 'line', source, count, chip, suppressed };
    } else {
      edge = { ...bowBelow(id, from, to, source, count, suppressed), from: a, to: b };
    }
    edges.push(box ? { ...edge, box } : edge);
  };
  // Lines that collapse onto a bundle, keyed by their two drawn ends. `keys` is sorted, so the
  // first link seen — whose evidence colours the line — does not depend on input order.
  const collapsed = new Map<string, { a: string; b: string; source: string; count: number }>();
  const keys = [...edgeOf.keys()].sort();
  for (const key of keys) {
    const link = edgeOf.get(key)!;
    const [a, b] = key.split('|');
    const source = link.source || 'l3_subnet';
    const count = link.count;

    if (hung.has(a) || hung.has(b)) {
      const ea = itemOf.get(a) ?? a;
      const eb = itemOf.get(b) ?? b;
      if (ea === eb) continue;
      if (!isBundleId(ea) && !isBundleId(eb)) {
        drawHung(link.id, ea, eb, source, count);
        continue;
      }
      const k = ea < eb ? `${ea}|${eb}` : `${eb}|${ea}`;
      const prev = collapsed.get(k);
      if (prev) prev.count += count;
      else collapsed.set(k, { a: ea < eb ? ea : eb, b: ea < eb ? eb : ea, source, count });
      continue;
    }

    const pa = cell.get(a);
    const pb = cell.get(b);
    if (!pa || !pb) continue;
    // Draw from the shallower end so a bow's direction does not depend on which id sorted first.
    const aFirst = pa.rank <= pb.rank;
    const [from, to] = aFirst ? [pa, pb] : [pb, pa];
    const [fromId, toId] = aFirst ? [a, b] : [b, a];
    const qFrom = at.get(fromId)!;
    const qTo = at.get(toId)!;
    const x1 = qFrom.cx;
    const x2 = qTo.cx;
    const adjacent = to.rank - from.rank === 1;
    const y1 = adjacent ? qFrom.cy + qFrom.h / 2 : qFrom.cy;
    const y2 = adjacent ? qTo.cy - qTo.h / 2 : qTo.cy;
    const suppressed = byId.get(toId)?.rootCause != null;

    if (adjacent) {
      const chip = { x: (x1 + x2) / 2, y: (y1 + y2) / 2 };
      edges.push({ id: link.id, from: a, to: b, x1, y1, x2, y2, kind: 'line', source, count, chip, suppressed });
    } else {
      // Bow outwards by an amount that grows with the span.
      const span = Math.max(Math.abs(x2 - x1), Math.abs(to.rank - from.rank) * CELL_H);
      const bow = Math.min(CELL_W, span / 3 + BOX_W / 2);
      const dir = from.col <= to.col ? 1 : -1;
      const mx = (x1 + x2) / 2 + dir * bow;
      const my = (y1 + y2) / 2;
      // The point on the quadratic curve at t = 1/2.
      const chip = { x: 0.25 * x1 + 0.5 * mx + 0.25 * x2, y: 0.25 * y1 + 0.5 * my + 0.25 * y2 };
      edges.push({
        id: link.id,
        from: a,
        to: b,
        x1,
        y1,
        x2,
        y2,
        kind: 'bow',
        path: `M ${x1} ${y1} Q ${mx} ${my} ${x2} ${y2}`,
        source,
        count,
        chip,
        suppressed,
      });
    }
  }
  for (const [k, c] of [...collapsed].sort((x, y) => byText(x[0], y[0]))) {
    drawHung(`apgroup-edge:${k}`, c.a, c.b, c.source, c.count, isBundleId(c.a) ? c.a : c.b);
  }
  edges.sort((p, q) => byText(p.id, q.id));

  // The last row ends at its boxes, or at the bottom of the band under it: the circle and the two
  // lines of text a bundle carries under it.
  const bottomOf = (r: number) => (apBands[r] > 0 ? CELL_H + AP_LINE_H - 8 : ROW_BOTTOM);
  const hasNodes = placed.length > 0;
  return {
    nodes: placed,
    edges,
    left: 0,
    top: 0,
    width: hasNodes ? colLeft[maxCol] + colL[maxCol] + colR[maxCol] + PAD : 0,
    height: hasNodes ? rowTop[maxRank] + bottomOf(maxRank) + PAD : 0,
    componentCount: components.length,
  };
}

/** Step 6c of `layoutGraph`: which backbone box each hung access point sits under. */
function hangAccessPoints(
  hung: Set<string>,
  adj: Map<string, string[]>,
  cell: Map<string, { col: number; rank: number }>,
): Map<string, string> {
  const direct = new Map<string, string>();
  for (const ap of hung) {
    let best: string | null = null;
    let bestRank = Infinity;
    // `adj` lists are sorted, so the first neighbour at the best rank is the lowest id.
    for (const n of adj.get(ap) ?? []) {
      if (hung.has(n)) continue;
      const r = cell.get(n)!.rank;
      if (r < bestRank) {
        best = n;
        bestRank = r;
      }
    }
    if (best !== null) direct.set(ap, best);
  }
  const parentOf = new Map(direct);
  for (const ap of [...hung].sort()) {
    if (parentOf.has(ap)) continue;
    const reached = new Set([ap]);
    let layer = [ap];
    while (layer.length > 0 && !parentOf.has(ap)) {
      const next: string[] = [];
      for (const cur of layer) {
        for (const n of adj.get(cur) ?? []) {
          if (hung.has(n) && !reached.has(n)) {
            reached.add(n);
            next.push(n);
          }
        }
      }
      next.sort();
      const found = next.find((n) => direct.has(n));
      if (found !== undefined) parentOf.set(ap, direct.get(found)!);
      layer = next;
    }
  }
  return parentOf;
}

/** A line between two points that bows off the straight path, towards the side below it (or to the
 *  right, for a vertical one): a bow between two access points on one line dips under the row
 *  instead of running through the circles between them. */
function bowBelow(
  id: string,
  from: { cx: number; cy: number },
  to: { cx: number; cy: number },
  source: string,
  count: number,
  suppressed: boolean,
): Omit<PlacedEdge, 'from' | 'to'> {
  const dx = to.cx - from.cx;
  const dy = to.cy - from.cy;
  const len = Math.hypot(dx, dy) || 1;
  let nx = -dy / len;
  let ny = dx / len;
  if (ny < 0 || (ny === 0 && nx < 0)) {
    nx = -nx;
    ny = -ny;
  }
  const bow = Math.min(AP_LINE_H, len / 3 + AP_SIZE.h);
  const mx = (from.cx + to.cx) / 2 + nx * bow;
  const my = (from.cy + to.cy) / 2 + ny * bow;
  return {
    id,
    x1: from.cx,
    y1: from.cy,
    x2: to.cx,
    y2: to.cy,
    kind: 'bow',
    path: `M ${from.cx} ${from.cy} Q ${mx} ${my} ${to.cx} ${to.cy}`,
    source,
    count,
    chip: { x: 0.25 * from.cx + 0.5 * mx + 0.25 * to.cx, y: 0.25 * from.cy + 0.5 * my + 0.25 * to.cy },
    suppressed,
  };
}
