// SPDX-License-Identifier: AGPL-3.0-only
// Status indicator (§1.3): a colored dot + text label. Status color is a domain concept —
// it comes from stateColorVar (the canonical status palette) and is NEVER reused for
// decoration. Pairs color with text so it's not color-alone (accessibility).
//
// `unreachable` is drawn as a pulled plug instead of a dot (ADR-276): it shares critical's red, and
// the shape is what tells a node that does not answer from one whose readings are bad.

import { severityColorVar, severityLabel, stateColorVar, stateLabel } from '../../lib/format';
import type { NodeState, Severity } from '../../types/api';
import { UnplugIcon } from './icons';
import { severityMark, stateMark } from './statusMark';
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

/** An alert's severity as a mark: the caller's dot, or the plug for `unreachable` (ADR-277), the
 *  same plug `StatusDot` draws for the node state. `className` is the dot's own class — each list
 *  sizes its dot — and the plug takes the shared 14px. No label: every caller writes the alert's
 *  words beside it. */
export function SeverityDot({ severity, className }: { severity: Severity; className: string }) {
  if (severityMark(severity) === 'plug') {
    const label = severityLabel(severity);
    return (
      <span
        className="statusdot-plug"
        role="img"
        style={{ color: severityColorVar(severity) }}
        title={label}
        aria-label={label}
      >
        <UnplugIcon />
      </span>
    );
  }
  return <span className={className} style={{ background: severityColorVar(severity) }} />;
}

/** A node state as a mark where the caller writes its words: the caller's dot, or the plug. The plug
 *  keeps the dot's box and is drawn over its edges, so names beside a column of marks stay in line. */
export function StateMark({ state, className }: { state: NodeState; className: string }) {
  if (stateMark(state) === 'plug') {
    return (
      <span className={`${className} statusdot-over`} style={{ color: stateColorVar(state) }} aria-hidden="true">
        <UnplugIcon />
      </span>
    );
  }
  return <span className={className} style={{ background: stateColorVar(state) }} />;
}

/** The plug inside an `<svg>` (the maps), centred on a point. `size` is in the drawing's own units. */
export function SvgPlug({ cx, cy, size }: { cx: number; cy: number; size: number }) {
  return (
    <UnplugIcon
      x={cx - size / 2}
      y={cy - size / 2}
      width={size}
      height={size}
      style={{ color: stateColorVar('unreachable') }}
    />
  );
}

/** The plug on a plain disc, for a mark on land or on another mark's rim: `r` is the disc's radius.
 *  `className` is the disc's own (a pin's outline). */
export function SvgPlugDisc({ cx, cy, r, className }: { cx: number; cy: number; r: number; className?: string }) {
  return (
    <>
      <circle className={className ? `${className} plug-disc` : 'plug-disc'} cx={cx} cy={cy} r={r} />
      <SvgPlug cx={cx} cy={cy} size={r * 1.5} />
    </>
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
