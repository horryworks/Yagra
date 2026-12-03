// SPDX-License-Identifier: AGPL-3.0-only
// The query parameter a sent report's link opens a saved run with (ADR-279):
// `/dashboard/reports?run=<id>`. Core builds that link (`reports/message.rs::REPORT_RUN_PATH`) and a
// Rust test reads this file, so the two cannot drift apart without a build failing.

export const REPORT_RUN_PARAM = 'run';

/** The run a page URL asks to open, or null. Only a UUID is taken: anything else in the parameter
 *  would be sent to the API as a path segment. */
export function runFromSearch(search: string): string | null {
  const v = new URLSearchParams(search).get(REPORT_RUN_PARAM);
  return v && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(v) ? v : null;
}

/** The page's query string with the run parameter taken out, for when the viewer it opened is
 *  closed: otherwise a reload opens that run again. Answers `''` when nothing else is left. */
export function searchWithoutRun(search: string): string {
  const params = new URLSearchParams(search);
  params.delete(REPORT_RUN_PARAM);
  const rest = params.toString();
  return rest ? `?${rest}` : '';
}
