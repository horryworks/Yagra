// SPDX-License-Identifier: AGPL-3.0-only
// Generic polled-fetch hook for dashboard widgets that read a snapshot endpoint (maintenance
// windows, audit, discovery, alert history, Top-N). Fetches on mount and re-fetches every
// `intervalMs` (default 15s, matching the dashboard cadence) while the tab is visible — reading at
// once on return — cancelling in-flight updates on unmount/dep-change so a slow response can't
// write into a torn-down widget. A tick is skipped while the last read is still out, and an answer
// older than the one shown is dropped (ADR-292 decision 2). The timer is `pollWhileVisible`, shared with `useLoad` (ADR-184).

import { useEffect, useState } from 'react';
import i18n from '../i18n';
import { ApiError, errMsg } from '../services/api';
import { POLL_INTERVAL_MS, createReadGate, pollWhileVisible } from '../lib/sharedPoll';

export interface Polled<T> {
  data: T | null;
  loading: boolean;
  /** A human-readable error message, or null. */
  error: string | null;
  /** The HTTP status behind `error`, when the failure had one. For the caller that must tell
   *  "you may not read this" (403) from "this could not be read" — they are different sentences. */
  errorStatus: number | null;
}

/** Poll `fetcher` on mount and every `intervalMs`, re-arming whenever `deps` change.
 *
 *  CONTRACT — avoid a stale closure: every value the `fetcher` closes over (query args, props,
 *  state) MUST appear in `deps`. An inline arrow is fine — pass `[]` only when the fetcher
 *  captures nothing that changes. Passing `[]` while the fetcher reads a changing prop/state
 *  would keep polling with the first render's value. (e.g. `() => api.getTopMetrics(metric,
 *  { agg })` needs `deps: [metric, agg]`.) */
export function usePolled<T>(
  fetcher: () => Promise<T>,
  deps: readonly unknown[] = [],
  intervalMs: number = POLL_INTERVAL_MS,
): Polled<T> {
  const [state, setState] = useState<Polled<T>>({
    data: null,
    loading: true,
    error: null,
    errorStatus: null,
  });

  useEffect(() => {
    let cancelled = false;
    const gate = createReadGate();
    let asked = 0;
    let applied = 0;
    // An error is about the request that failed. Once the deps change it describes a request
    // nobody is making any more, and a caller that reads `error` beside data it has not received
    // yet would report the old failure as the new one. The data stays: not blanking is the point.
    setState((s) => (s.error === null ? s : { ...s, error: null, errorStatus: null }));
    const run = () => {
      const mine = ++asked;
      const done = gate.begin();
      /** Whether this answer is the newest to arrive; also marks the read as over. */
      const lands = () => {
        done();
        if (cancelled || mine < applied) return false;
        applied = mine;
        return true;
      };
      fetcher()
        .then((data) => {
          if (lands()) setState({ data, loading: false, error: null, errorStatus: null });
        })
        .catch((e: unknown) => {
          if (lands()) {
            setState((s) => ({
              ...s,
              loading: false,
              error: errMsg(e, i18n.t('dashboard:err.requestFailed')),
              errorStatus: e instanceof ApiError ? e.status : null,
            }));
          }
        });
    };
    run();
    const stop = pollWhileVisible(() => {
      if (!gate.busy()) run();
    }, intervalMs);
    return () => {
      cancelled = true;
      stop();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);

  return state;
}
