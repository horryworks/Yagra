// SPDX-License-Identifier: AGPL-3.0-only
// What the "turn on config backup" dialog would send (ADR-224 decisions 10-12): the nodes the plan
// says are off, with a model known or picked here. Pure, so the dialog stays a renderer.

import type { ConfigBackupPlan, ConfigBackupPlanNode } from '../types/api';

/** What the dialog is about: nodes picked by hand, or everything under one folder. */
export type SwitchOnTarget = { kind: 'nodes'; ids: string[] } | { kind: 'group'; id: string };

/** Node id → the model picked for it in the dialog. */
export type ModelPicks = Readonly<Record<string, string>>;

/** How many of the nodes with no model get a row of their own. Each row holds every model Yagra
 *  offers, so a folder of thousands would be more than a browser can draw; "all" still sets them. */
export const MODEL_ROWS_MAX = 100;

export interface SwitchOn {
  /** The nodes that will be switched on. */
  ids: string[];
  /** The picks among them, for the nodes no model is known for. */
  models: Record<string, string>;
  /** Off, and no model is known: each needs a pick or stays off. */
  unmodelled: ConfigBackupPlanNode[];
  /** How many of `ids` have settings of their own, and so keep their own logins. */
  keeping: number;
  /** How many of `ids` were never set up, and so take the logins picked in the dialog. */
  fresh: number;
  /** How many nodes are switched on already. */
  already: number;
  /** How many of `ids` have a model Yagra can save, so can take automatic save too. */
  saveable: number;
}

export function switchOnOf(plan: ConfigBackupPlan, picks: ModelPicks): SwitchOn {
  const off = plan.nodes.filter((n) => !n.enabled);
  const unmodelled = off.filter((n) => n.model == null);
  const take = off.filter((n) => n.model != null || !!picks[n.node_id]);
  const models: Record<string, string> = {};
  for (const n of unmodelled) if (picks[n.node_id]) models[n.node_id] = picks[n.node_id];
  const canSave = new Set(plan.save_models);
  const keeping = take.filter((n) => n.configured).length;
  return {
    ids: take.map((n) => n.node_id),
    models,
    unmodelled,
    keeping,
    fresh: take.length - keeping,
    already: plan.nodes.length - off.length,
    saveable: take.filter((n) => canSave.has(n.model ?? picks[n.node_id])).length,
  };
}

/**
 * The nodes still owed automatic save when the switch turned their backups on and only that part
 * failed. `switched` is the server's answer. Sending the switch again cannot ask for it: those
 * nodes are on by then, so the server switches none and reaches automatic save for none.
 */
export function autoSaveOwed(
  plan: ConfigBackupPlan,
  picks: ModelPicks,
  switched: readonly string[],
): string[] {
  const canSave = new Set(plan.save_models);
  const models = new Map(plan.nodes.map((n) => [n.node_id, n.model ?? picks[n.node_id]]));
  return switched.filter((id) => canSave.has(models.get(id) ?? ''));
}

/** The one pick every node in `nodes` shares, or `null` when they differ. `''` is "leave off". */
export function sharedPick(nodes: readonly ConfigBackupPlanNode[], picks: ModelPicks): string | null {
  const values = new Set(nodes.map((n) => picks[n.node_id] ?? ''));
  return values.size === 1 ? [...values][0] : null;
}
