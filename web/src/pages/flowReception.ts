// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Monitoring defaults ▸ Flow reception (ADR-278): the judgement behind the card, kept
// out of the .tsx so a test can reach it.

import type { ReceptionSettings } from '../types/api';

/** The two switches, in the order the card draws them. */
export const FLOW_RECEPTIONS = ['netflow', 'sflow'] as const;
export type FlowReception = (typeof FLOW_RECEPTIONS)[number];

/** The protocol's own name, which is not translated. */
export const RECEPTION_NAME: Record<FlowReception, string> = {
  netflow: 'NetFlow',
  sflow: 'sFlow',
};

/** How often a row re-reads after a change, and for how long, while the poller restarts. */
export const RECEPTION_RECHECK_MS = 3_000;
export const RECEPTION_RECHECK_LIMIT_MS = 90_000;

/** Whether what the pollers report has caught up with the switch: something listens when it is on,
 *  nothing does when it is off. The row stops re-reading once this holds. */
export function receptionSettled(
  s: Pick<ReceptionSettings, 'enabled' | 'listening_pollers'>,
): boolean {
  return s.enabled ? s.listening_pollers > 0 : s.listening_pollers === 0;
}

/** One row's error set or cleared, leaving the other row's alone. */
export function withRowError(
  errors: Partial<Record<FlowReception, string>>,
  kind: FlowReception,
  msg: string | null,
): Partial<Record<FlowReception, string>> {
  if (msg === null) {
    if (!(kind in errors)) return errors;
    const rest = { ...errors };
    delete rest[kind];
    return rest;
  }
  return errors[kind] === msg ? errors : { ...errors, [kind]: msg };
}

/** The error the card shows: the first row's, in the order the card draws them. */
export function firstRowError(errors: Partial<Record<FlowReception, string>>): string | null {
  for (const kind of FLOW_RECEPTIONS) {
    const msg = errors[kind];
    if (msg) return msg;
  }
  return null;
}

/** Where a change stands once the row re-reads: still waiting for the pollers, applied, or put back
 *  by core because the updater could not apply it (the stored switch no longer reads as sent). */
export type ReceptionOutcome = 'waiting' | 'applied' | 'reverted';

export function receptionOutcome(
  sent: boolean,
  s: Pick<ReceptionSettings, 'enabled' | 'listening_pollers'>,
): ReceptionOutcome {
  if (!receptionSettled(s)) return 'waiting';
  return s.enabled === sent ? 'applied' : 'reverted';
}
