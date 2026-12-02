// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Monitoring defaults ▸ sFlow reception (ADR-278): the judgement behind the card, kept
// out of the .tsx so a test can reach it.

import type { SflowSettings } from '../types/api';

/** How often the card re-reads after a change, and for how long, while the poller restarts. */
export const SFLOW_RECHECK_MS = 3_000;
export const SFLOW_RECHECK_LIMIT_MS = 90_000;

/** Whether what the pollers report has caught up with the switch: something listens when it is on,
 *  nothing does when it is off. The card stops re-reading once this holds. */
export function sflowSettled(s: Pick<SflowSettings, 'enabled' | 'listening_pollers'>): boolean {
  return s.enabled ? s.listening_pollers > 0 : s.listening_pollers === 0;
}
