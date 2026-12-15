// SPDX-License-Identifier: AGPL-3.0-only
// The Flows screen's pure half (ADR-282): which view the URL asks for, where a drill-down goes, and
// when an exporter counts as having stopped. `FlowsPage.tsx` is the rest; Vitest cannot import a
// `.tsx`, so what is worth testing lives here.

import { nodeHref } from '../lib/entityHref';
import { toggleFlowValue } from '../components/NodeDetail/flowTabFilters';

/** The five ways the screen groups the same traffic. The first is what a bare `/flows` opens. */
export const FLOW_VIEWS = ['exporters', 'conversations', 'sources', 'ports', 'as'] as const;
export type FlowView = (typeof FLOW_VIEWS)[number];

/** The query key holding the view. Not one of the four drill-down keys (`proto`, `port`, `peer`,
 *  `asn`), which share the URL with it. */
export const FLOW_VIEW_PARAM = 'view';

/** The view a URL names. Anything else — absent, misspelt, an old link — opens the first. */
export function flowViewOf(params: URLSearchParams): FlowView {
  const v = params.get(FLOW_VIEW_PARAM);
  return (FLOW_VIEWS as readonly string[]).includes(v ?? '') ? (v as FlowView) : FLOW_VIEWS[0];
}

/** Put `view` into `params`, leaving the first view as a bare URL so `/flows` and the default agree. */
export function writeFlowView(params: URLSearchParams, view: FlowView): void {
  if (view === FLOW_VIEWS[0]) params.delete(FLOW_VIEW_PARAM);
  else params.set(FLOW_VIEW_PARAM, view);
}

/** Add one value to a drill-down set — what a Sources, Ports or AS row does when it opens
 *  Conversations. Unlike the Flow tab's click it never removes: the row is on another view, so a
 *  value already in the set is a value the operator wants kept. */
export function addFlowValue(
  current: string,
  clicked: string,
  spec: Parameters<typeof toggleFlowValue>[2],
): string {
  const count = (s: string) => s.split(',').filter(Boolean).length;
  const next = toggleFlowValue(current, clicked, spec);
  return count(next) < count(current) ? current : next;
}

/** The node-detail Flow tab of one exporter — where an Exporters row goes. */
export function exporterFlowTabPath(nodeId: string): string {
  return `${nodeHref(nodeId)}?tab=flow`;
}

/** How long an exporter may go without a bucket before its Last received reads as stopped.
 *
 *  A poller ships an exporter's buckets every minute while it sends; fifteen is long enough that a
 *  late batch or a poller restart does not paint a healthy exporter, short enough that one that
 *  really stopped shows within the quarter hour. */
export const EXPORTER_STALE_MS = 15 * 60_000;

/** Whether an exporter's newest bucket is older than {@link EXPORTER_STALE_MS} at `nowMs`. */
export function exporterIsStale(lastSeenUnixMs: number, nowMs: number): boolean {
  return nowMs - lastSeenUnixMs > EXPORTER_STALE_MS;
}
