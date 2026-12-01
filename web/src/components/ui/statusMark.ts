// SPDX-License-Identifier: AGPL-3.0-only
// Which mark a node state is drawn with (ADR-276). Kept out of the `.tsx` so a test can reach it.

import type { NodeState, Severity } from '../../types/api';

/** The shape a state is drawn with. `plug` is `unreachable` alone: it shares `critical`'s red, so
 *  the shape is the only thing on screen that tells the two apart. */
export type StatusMark = 'dot' | 'plug';

const MARKS: Record<NodeState, StatusMark> = {
  ok: 'dot',
  warning: 'dot',
  critical: 'dot',
  unreachable: 'plug',
  unknown: 'dot',
  maintenance: 'dot',
};

export function stateMark(state: NodeState): StatusMark {
  return MARKS[state];
}

/** The same question for an alert's severity (ADR-277): `unreachable` is node-down, drawn with
 *  the plug its node state is drawn with, so the alert lists and the tree agree. */
const SEVERITY_MARKS: Record<Severity, StatusMark> = {
  info: 'dot',
  warning: 'dot',
  critical: 'dot',
  unreachable: 'plug',
};

export function severityMark(severity: Severity): StatusMark {
  return SEVERITY_MARKS[severity];
}

/** How many nodes a folder's tally holds that do not answer — the count on its row's plug chip. A
 *  tally not yet answered (`null`) counts none, so the chip waits with the bar beside it. */
export function unreachableCount(tally: { counts: Record<NodeState, number> } | null | undefined): number {
  return tally?.counts.unreachable ?? 0;
}
