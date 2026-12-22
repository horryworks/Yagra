// SPDX-License-Identifier: AGPL-3.0-only
// What "Pinned only" keeps in the inventory tree (ADR-146).
//
// A pin is one account saying "I look at this often". Pinned only shows every pinned folder with
// everything beneath it, every pinned node, and the folders above both — as a path, without their
// own members. The decision lives here rather than in `NodeTree.tsx`, because Vitest never runs a
// `.tsx` (`tsxJudgement.test.ts`).

import type { NodeGroup, NodeSummary } from '../types/api';

/** Which folders and nodes Pinned only keeps. */
export interface PinnedView {
  /** Pinned folders — the ones that carry the pin mark. */
  groups: ReadonlySet<string>;
  /** Pinned nodes. */
  nodes: ReadonlySet<string>;
  /** Pinned folders and every folder beneath them: shown whole, members and all. */
  subtree: ReadonlySet<string>;
  /** Folders above something pinned that are not themselves inside a pinned folder: shown as a
   *  path, with only the pinned things beneath them. */
  ancestors: ReadonlySet<string>;
}

/**
 * Work out what Pinned only keeps.
 *
 * ⚠️ **A pinned node's folder comes from `pinnedNodes`, the server's rows** — not from the members
 * the tree happens to have loaded. That is the whole reason the pins endpoint returns full rows: a
 * pinned node usually sits in a folder nobody has opened, and without its `group_id` there is no
 * path to draw.
 *
 * A pinned folder missing from `groups` (deleted since, or outside the caller's scope) draws
 * nothing. The walk up is bounded by the folder count, like `groupTrail`, so cyclic data cannot loop.
 */
export function pinnedView(
  groups: readonly NodeGroup[],
  pinnedGroupIds: ReadonlySet<string>,
  pinnedNodeIds: ReadonlySet<string>,
  pinnedNodes: readonly Pick<NodeSummary, 'id' | 'group_id'>[],
): PinnedView {
  const byId = new Map(groups.map((g) => [g.id, g]));
  const childrenOf = new Map<string, string[]>();
  for (const g of groups) {
    if (!g.parent_id) continue;
    const list = childrenOf.get(g.parent_id) ?? [];
    list.push(g.id);
    childrenOf.set(g.parent_id, list);
  }

  const subtree = new Set<string>();
  const walkDown = (id: string) => {
    if (subtree.has(id)) return;
    subtree.add(id);
    for (const child of childrenOf.get(id) ?? []) walkDown(child);
  };
  for (const id of pinnedGroupIds) if (byId.has(id)) walkDown(id);

  const ancestors = new Set<string>();
  const walkUp = (start: string | null | undefined) => {
    let id = start;
    for (let i = 0; id && i <= groups.length; i++) {
      const g = byId.get(id);
      if (!g) return;
      if (!subtree.has(id)) ancestors.add(id);
      id = g.parent_id;
    }
  };
  for (const id of pinnedGroupIds) {
    const g = byId.get(id);
    if (g) walkUp(g.parent_id);
  }
  // The node's own folder is walked too: it is the last step of the node's path.
  for (const n of pinnedNodes) if (pinnedNodeIds.has(n.id)) walkUp(n.group_id);

  return { groups: pinnedGroupIds, nodes: pinnedNodeIds, subtree, ancestors };
}

/** Whether Pinned only keeps this folder's row. */
export function pinnedGroupShown(view: PinnedView, groupId: string): boolean {
  return view.subtree.has(groupId) || view.ancestors.has(groupId);
}

/** Whether Pinned only keeps this node's row: it is pinned itself, or it sits somewhere inside a
 *  pinned folder. */
export function pinnedNodeShown(
  view: PinnedView,
  node: Pick<NodeSummary, 'id' | 'group_id'>,
): boolean {
  return view.nodes.has(node.id) || (node.group_id != null && view.subtree.has(node.group_id));
}

/**
 * What two such views keep together - both switches on at once (ADR-100 decision 12: Pinned only
 * and the NetBox switch narrow the same tree, so they are an AND, as Pinned only and Folders with
 * nodes only are).
 *
 * Built from seeds rather than by intersecting the four sets, because the folders kept as a path
 * have to be worked out again: a folder above a pin and above a NetBox folder is not necessarily
 * above anything both keep. What both keep whole is a folder one view keeps whole that sits inside
 * the other's whole subtree, and a node one view names that sits inside the other's.
 *
 * `aNodes` are `a`'s named nodes with their folders (a view built by `focusView` names none).
 */
export function bothViews(
  groups: readonly NodeGroup[],
  a: PinnedView,
  aNodes: readonly Pick<NodeSummary, 'id' | 'group_id'>[],
  b: PinnedView,
): PinnedView {
  const seedGroups = new Set<string>();
  for (const id of a.groups) if (b.subtree.has(id)) seedGroups.add(id);
  for (const id of b.groups) if (a.subtree.has(id)) seedGroups.add(id);
  const seedNodes = aNodes.filter(
    (n) => a.nodes.has(n.id) && n.group_id != null && b.subtree.has(n.group_id),
  );
  return pinnedView(groups, seedGroups, new Set(seedNodes.map((n) => n.id)), seedNodes);
}

/** The view that keeps `groupIds` whole and the folders above them as a path - the same shape
 *  Pinned only draws, for a set of folders that is not the account's pins (the NetBox switch). */
export function focusView(groups: readonly NodeGroup[], groupIds: ReadonlySet<string>): PinnedView {
  return pinnedView(groups, groupIds, new Set(), []);
}

/**
 * What the tree says when the NetBox switch leaves it empty (ADR-100 decision 12).
 *
 * - `loading`: the folders have not arrived, so "none missing" is not yet known - an empty folder
 *   list builds an empty view too.
 * - `noneMissing`: the switch on its own keeps nothing, so every synced folder is still in its source.
 * - `nothingPinned`: Pinned only is on and nothing is pinned - the pin hint, as without the switch.
 * - `none`: missing folders exist but Pinned only keeps none of them. A blank body, as a filter with
 *   no match draws; the chips above say what is narrowing it.
 */
export type FocusEmpty = 'loading' | 'noneMissing' | 'nothingPinned' | 'none';

export function focusEmptyReason(opts: {
  loading: boolean;
  /** The NetBox switch's view before Pinned only narrowed it. */
  aloneEmpty: boolean;
  /** Pinned only is on and the account has pinned nothing. */
  nothingPinned: boolean;
}): FocusEmpty {
  if (opts.loading) return 'loading';
  if (opts.aloneEmpty) return 'noneMissing';
  if (opts.nothingPinned) return 'nothingPinned';
  return 'none';
}

/** Nothing is pinned — Pinned only then says how to pin rather than drawing an empty tree
 *  (ADR-055 R6: say it where the operator is looking). */
export function nothingPinned(view: PinnedView): boolean {
  return view.groups.size === 0 && view.nodes.size === 0;
}

/** `set` with `id` in it (`on`) or out of it. A copy, so a store holding the result sees a change. */
export function withMember(set: ReadonlySet<string>, id: string, on: boolean): Set<string> {
  const next = new Set(set);
  if (on) next.add(id);
  else next.delete(id);
  return next;
}
