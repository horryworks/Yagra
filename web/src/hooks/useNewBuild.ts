// SPDX-License-Identifier: AGPL-3.0-only
// The screens' side of moving to a newer WebUI (ADR-290): when to look for one, and which moments
// are right for a reload.

import { useEffect, useRef, useSyncExternalStore } from 'react';
import { useLayoutStore, usePublicLayoutStore, useSharedLayoutStore } from '../dashboard/layoutStore';
import { autoReload, isUnattendedBoard } from '../lib/buildReload';
import { buildWatch } from '../lib/buildWatch';
import { pollWhileVisible } from '../lib/sharedPoll';

/** How often an open screen looks for a newer build. */
const CHECK_INTERVAL_MS = 60_000;

/** Whether a newer WebUI than this tab's is being served. */
export function useNewBuild(): boolean {
  return useSyncExternalStore(buildWatch.subscribe, () => buildWatch.newer() !== null);
}

/** Look for a newer build now and every `intervalMs`, and move to it while `allowed()` holds. */
export function useAutoReload(allowed: () => boolean, intervalMs: number = CHECK_INTERVAL_MS): void {
  const latest = useRef(allowed);
  useEffect(() => {
    latest.current = allowed;
  });
  useEffect(() => {
    const beat = () => void buildWatch.check().then(() => autoReload(() => latest.current()));
    beat();
    return pollWhileVisible(beat, intervalMs);
  }, [intervalMs]);
}

/** The signed-in shell's rules: reload on a move to another screen, and on a dashboard nobody has
 *  touched for a while. */
export function useShellReload(pathname: string): void {
  // The path only: a filter or a tab in the query string is not another screen. Also runs as the
  // shell mounts, which is how somebody who was typing at the sign-in form gets the new build.
  useEffect(() => {
    void autoReload();
  }, [pathname]);

  const touchedAt = useRef(Date.now());
  useEffect(() => {
    const touched = () => {
      touchedAt.current = Date.now();
    };
    const events = ['pointerdown', 'keydown', 'wheel'] as const;
    for (const e of events) document.addEventListener(e, touched, { capture: true, passive: true });
    return () => {
      for (const e of events) document.removeEventListener(e, touched, { capture: true });
    };
  }, []);
  useAutoReload(() =>
    isUnattendedBoard(
      window.location.pathname,
      [useLayoutStore, useSharedLayoutStore, usePublicLayoutStore].some((s) => s.getState().editing),
      Date.now() - touchedAt.current,
    ),
  );
}
