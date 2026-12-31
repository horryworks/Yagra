// SPDX-License-Identifier: AGPL-3.0-only
// Judgement for Settings ▸ API / MCP ▸ API access (ADR-044 Inc.4), kept out of the .tsx so Vitest can
// reach it.

import type { ApiPortSettings, UpgradeStatus } from '../types/api';

/** How the API can be reached. There is no HTTP-only choice: the WebUI itself is served over HTTPS,
 *  so it would lock everyone out. */
export const API_ACCESS_MODES = ['https', 'both'] as const;
export type ApiAccessMode = (typeof API_ACCESS_MODES)[number];

export function apiAccessMode(s: Pick<ApiPortSettings, 'http_open'>): ApiAccessMode {
  return s.http_open ? 'both' : 'https';
}

/** The two base addresses, as a client on this browser's network would type them. */
export function apiUrls(
  location: { origin: string; hostname: string },
  port: number,
): { https: string; http: string } {
  return { https: `${location.origin}/api/v1`, http: `http://${location.hostname}:${port}` };
}

export type ApiAccessOutcome = 'waiting' | 'applied' | 'failed';

/** How a requested change stands. The port's own state decides success; the updater's report is asked
 *  only about this run, so an older failure is not blamed on it. */
export function apiAccessOutcome(
  wanted: ApiAccessMode,
  runId: string,
  settings: Pick<ApiPortSettings, 'http_open'>,
  lastRun: Pick<NonNullable<UpgradeStatus['last_run']>, 'id' | 'state'> | null | undefined,
): ApiAccessOutcome {
  if (apiAccessMode(settings) === wanted) return 'applied';
  if (lastRun?.id === runId && lastRun.state === 'failed') return 'failed';
  return 'waiting';
}
