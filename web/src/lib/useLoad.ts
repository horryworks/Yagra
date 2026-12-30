// SPDX-License-Identifier: AGPL-3.0-only
// A list screen's read, once (ADR-184 increment 24).
//
// Twenty screens held the same fifteen lines: `rows`, `block`, `loading`, a `load` callback whose
// `.catch` asked `classifyLoadError`, an effect to run it, and — on some — a config-change
// subscription or a timer. The copies had drifted the way copies do: most applied whatever answer
// arrived last rather than the one asked for last, some emptied a side list on a failed re-read,
// and the two timers kept polling in a hidden tab. What stays on the screen is what is genuinely
// per-screen: which call to make, and what to draw.
//
// The judgement is `loadReducer` in `loadState.ts`, where a node-environment test runs; this file
// is the wiring, tested under jsdom in `useLoad.test.ts`.
import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { useOnConfigChange } from './configChanges';
import {
  initialLoadState,
  loadReducer,
  type LoadEvent,
  type LoadMachine,
  type LoadState,
} from './loadState';
import { createReadGate, pollWhileVisible } from './sharedPoll';

export interface LoadOptions<T> {
  /** `data` before the first answer. */
  initial: T;
  /** False ⇒ no request, and `loading` settles. For a read that waits on something else. */
  enabled?: boolean;
  /** Re-read whenever anyone changes the configuration (`lib/configChanges.ts`). */
  onConfigChange?: boolean;
  /** Re-read on this cadence while the tab is visible (`pollWhileVisible`), skipping a tick while
   *  the last read is still out (`createReadGate`). */
  intervalMs?: number;
  /** Turn a failure that is not a block into `error` text, with this as the fallback message. */
  errorFallback?: string;
}

export interface Loaded<T> extends LoadState<T> {
  /** Read again now — after a write, say. The answer replaces the rows in place. */
  reload: () => void;
  /** The same, resolving once the answer (or the failure) is in. For a form that follows the
   *  stored values again after its save. */
  reloadDone: () => Promise<void>;
}

/**
 * Read `fetcher` on mount and whenever `deps` change.
 *
 * CONTRACT — the one `usePolled` states: every value the fetcher closes over belongs in `deps`, or
 * the read keeps asking with the first render's value.
 *
 * `data` keeps its identity until an answer replaces it, so a memo keyed on it (`useClientFilters`
 * is one) does not recompute on every render.
 */
export function useLoad<T>(
  fetcher: () => Promise<T>,
  deps: readonly unknown[],
  opts: LoadOptions<T>,
): Loaded<T> {
  const [state, dispatch] = useReducer(
    (s: LoadMachine<T>, e: LoadEvent<T>) => loadReducer(s, e),
    opts.initial,
    initialLoadState,
  );
  const seq = useRef(0);
  const [gate] = useState(createReadGate);
  const latest = useRef({ fetcher, fallback: opts.errorFallback });
  useEffect(() => {
    latest.current = { fetcher, fallback: opts.errorFallback };
  });

  const reloadDone = useCallback((): Promise<void> => {
    const mine = ++seq.current;
    const done = gate.begin();
    return latest.current.fetcher().then(
      (data) => {
        done();
        dispatch({ type: 'loaded', seq: mine, data });
      },
      (error: unknown) => {
        done();
        dispatch({ type: 'failed', seq: mine, error, fallback: latest.current.fallback });
      },
    );
  }, [gate]);
  const reload = useCallback(() => void reloadDone(), [reloadDone]);
  const tick = useCallback(() => {
    if (!gate.busy()) reload();
  }, [gate, reload]);

  const enabled = opts.enabled ?? true;
  useEffect(() => {
    if (!enabled) {
      dispatch({ type: 'skipped', seq: ++seq.current });
      return;
    }
    reload();
    // `deps` is the caller's list, spread in on purpose — the contract above.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [enabled, reload, ...deps]);

  const onConfig = !!opts.onConfigChange && enabled;
  useOnConfigChange(
    useCallback(() => {
      if (onConfig) reload();
    }, [onConfig, reload]),
  );

  const intervalMs = enabled ? opts.intervalMs : undefined;
  useEffect(
    () => (intervalMs ? pollWhileVisible(tick, intervalMs) : undefined),
    [intervalMs, tick],
  );

  const { data, block, error, loading } = state;
  return useMemo(
    () => ({ data, block, error, loading, reload, reloadDone }),
    [data, block, error, loading, reload, reloadDone],
  );
}
