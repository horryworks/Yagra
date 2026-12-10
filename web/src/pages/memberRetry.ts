// SPDX-License-Identifier: AGPL-3.0-only
// How long the inventory tree waits before asking again for folders whose members failed to load
// (ADR-125 Inc.2).
//
// ADR-125 decision 2 stopped every automatic retry, because a failure retried at once became a loop
// that took the server down. What it left behind is a folder that stays failed after the server
// comes back: an upgrade restarts core, the folders on screen fail while it is down or still
// starting, and the tree shows "Could not load this folder's nodes" until someone presses Retry or
// reloads the browser. This table is the bounded retry that replaces "never": a few attempts,
// spaced out, and then the failed row stays exactly as before.
//
// The waits cover an upgrade's measured downtime (about 65 seconds, ADR-050) with room to spare.

/** The wait before each automatic retry, in order. Its length is the number of attempts. */
export const MEMBER_RETRY_DELAYS_MS: readonly number[] = [5_000, 15_000, 45_000, 90_000];

/** The wait before automatic retry number `attempt` (0 for the first), or `null` once every
 *  attempt has been spent — the failed rows then wait for the operator's Retry. */
export function retryDelayMs(attempt: number): number | null {
  if (!Number.isInteger(attempt) || attempt < 0) return null;
  return MEMBER_RETRY_DELAYS_MS[attempt] ?? null;
}
