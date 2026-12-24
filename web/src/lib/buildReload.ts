// SPDX-License-Identifier: AGPL-3.0-only
// Reload into a newer WebUI without losing anything (ADR-290). `buildWatch.ts` says a newer build
// is being served; the screens say when a moment looks right (`hooks/useNewBuild.ts`); this decides
// whether the reload happens.

import { api } from '../services/api';
import { buildWatch, type BuildId, type BuildWatch } from './buildWatch';
import { reloadReleased, workHeld } from './reloadHold';

/** The builds this tab has already reloaded for, as a JSON array in sessionStorage. */
export const RELOADED_FOR_KEY = 'yagra_reloaded_for';

/** How long core may take to answer, and pending work to finish, before the reload is put off. */
const WAIT_MS = 3_000;

/** A signed-in dashboard untouched for this long is taken to be a wall display. */
export const UNATTENDED_AFTER_MS = 5 * 60_000;

/** The screens that are left open on a wall. */
const BOARD_PATHS: readonly string[] = ['/dashboard', '/dashboard/my', '/dashboard/public'];

/** Whether the screen looks unattended: a board, nobody editing it, and no touch for a while. */
export function isUnattendedBoard(pathname: string, editing: boolean, idleMs: number): boolean {
  return BOARD_PATHS.includes(pathname) && !editing && idleMs >= UNATTENDED_AFTER_MS;
}

/** Remember that this tab reloads for `build`. False when it already did, or when the answer
 *  cannot be kept — then nothing would stop the next page from reloading again.
 *
 *  A list, not the last one: behind a load balancer that serves two builds in turn, "not the same
 *  as last time" is true forever. */
export function claimReload(storage: Storage | undefined, build: BuildId): boolean {
  if (!storage) return false;
  try {
    const stored: unknown = JSON.parse(storage.getItem(RELOADED_FOR_KEY) ?? '[]');
    const done = Array.isArray(stored) ? stored : [];
    if (done.includes(build)) return false;
    storage.setItem(RELOADED_FOR_KEY, JSON.stringify([...done, build]));
    return true;
  } catch {
    return false;
  }
}

/** What an automatic reload depends on, so a test can stand in for the browser. */
export interface ReloadDeps {
  watch: BuildWatch;
  /** Core answers. Reloading while it is down turns the public board into the sign-in form, and
   *  nothing would bring it back (`appGate.ts`: an unreadable config is closed). */
  coreAnswers: () => Promise<boolean>;
  /** Resolves to true once nothing is pending, or to false after a short wait. A screen's own
   *  reads can be POSTs, so work is often pending for a moment right after a move. */
  released: () => Promise<boolean>;
  dialogOpen: () => boolean;
  /** Watch for a press or a key; the returned function stops watching and says whether there was
   *  one. Somebody already at work on the screen is not interrupted. */
  watchTouch: () => () => boolean;
  storage: () => Storage | undefined;
  reload: () => void;
}

/** Build the one entry point for automatic reloads. It resolves once it has reloaded or decided
 *  not to; `allowed` is the caller's own condition, asked again after the checks. */
export function createAutoReload(deps: ReloadDeps) {
  let deciding = false;
  return async (allowed: () => boolean = () => true): Promise<void> => {
    if (deciding || deps.watch.newer() === null || !allowed()) return;
    deciding = true;
    const touched = deps.watchTouch();
    try {
      const [served, coreUp] = await Promise.all([deps.watch.check(true), deps.coreAnswers()]);
      // The dialog is looked for only here: the phone's navigation drawer is one, and it is still
      // closing when the move it made asks for this.
      if (served === null || deps.watch.newer() === null || !coreUp) return;
      // Last, so that nothing has time to start again between this answer and the reload.
      if (!(await deps.released()) || touched()) return;
      if (!allowed() || deps.dialogOpen()) return;
      if (claimReload(deps.storage(), served)) deps.reload();
    } finally {
      touched();
      deciding = false;
    }
  };
}

async function coreAnswers(): Promise<boolean> {
  const late = new Promise<boolean>((resolve) => {
    setTimeout(() => resolve(false), WAIT_MS);
  });
  return Promise.race([
    api.getConfig().then(
      () => true,
      () => false,
    ),
    late,
  ]);
}

const TOUCHES = ['pointerdown', 'keydown', 'input'] as const;

function watchTouch(): () => boolean {
  let touched = false;
  const onTouch = () => {
    touched = true;
  };
  for (const e of TOUCHES) document.addEventListener(e, onTouch, true);
  return () => {
    for (const e of TOUCHES) document.removeEventListener(e, onTouch, true);
    return touched;
  };
}

/** Reload because somebody asked for it: a save still on its way gets a moment to leave, and then
 *  the page reloads whatever happened. A waited-for notice does not count, or the button would seem
 *  dead while an analysis runs. */
export async function reloadOnRequest(
  reload: () => void = () => window.location.reload(),
  waitMs: number = WAIT_MS,
): Promise<void> {
  await reloadReleased(waitMs, workHeld);
  reload();
}

/** Reload into the newer build if there is one and nothing would be lost; otherwise do nothing. */
export const autoReload = createAutoReload({
  watch: buildWatch,
  coreAnswers,
  released: () => reloadReleased(WAIT_MS),
  dialogOpen: () => document.querySelector('[aria-modal="true"]') !== null,
  watchTouch,
  storage: () => {
    try {
      return window.sessionStorage;
    } catch {
      return undefined; // Storage blocked by the browser's settings.
    }
  },
  reload: () => window.location.reload(),
});
