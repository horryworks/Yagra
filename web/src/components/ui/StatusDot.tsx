// SPDX-License-Identifier: AGPL-3.0-only
// Status indicator (§1.3): a colored dot + text label. Status color is a domain concept —
// it comes from stateColorVar (the canonical status palette) and is NEVER reused for
// decoration. Pairs color with text so it's not color-alone (accessibility).
//
// `unreachable` is drawn as a pulled plug instead of a dot (ADR-276): it shares critical's red, and
// the shape is what tells a node that does not answer from one whose readings are bad.

import { stateColorVar, stateLabel } from '../../lib/format';
import type { NodeState } from '../../types/api';
import { UnplugIcon } from './icons';
import { stateMark } from './statusMark';
import './StatusDot.css';

interface Props {
  state: NodeState;
  /** Show the text label next to the dot (default true). */
  withLabel?: boolean;
}

export function StatusDot({ state, withLabel = true }: Props) {
  const label = stateLabel(state);
  return (
    <span className="statusdot-wrap">
      {stateMark(state) === 'plug' ? (
        <span className="statusdot-plug" role="img" style={{ color: stateColorVar(state) }} title={label} aria-label={label}>
          <UnplugIcon />
        </span>
      ) : (
        <span className="statusdot" style={{ background: stateColorVar(state) }} title={label} aria-label={label} />
      )}
      {withLabel && <span className="statusdot-label">{label}</span>}
    </span>
  );
}

/** The plug and a count: how many nodes of a set do not answer. Draws nothing at zero. `label` is
 *  the caller's sentence for the count, since only the caller knows what the set is. */
export function UnreachableChip({ count, label }: { count: number; label: string }) {
  if (count <= 0) return null;
  return (
    <span className="statusdot-chip" role="img" title={label} aria-label={label}>
      <UnplugIcon />
      {count}
    </span>
  );
}
