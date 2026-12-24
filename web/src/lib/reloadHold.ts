// SPDX-License-Identifier: AGPL-3.0-only
// Work a reload would lose although moving to another screen does not (ADR-290 decision 6): a
// request still being sent, a save waiting out its debounce, a completion notice someone asked
// for. While any of it is pending, `buildReload.ts` does not reload the page by itself.

let holds = 0;
const guards = new Set<() => boolean>();

/** Hold automatic reloads until the returned function is called. Calling it twice is harmless. */
export function holdReload(): () => void {
  holds += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    holds -= 1;
  };
}

/** Hold automatic reloads until `work` settles. */
export async function holdReloadWhile<T>(work: Promise<T>): Promise<T> {
  const release = holdReload();
  try {
    return await work;
  } finally {
    release();
  }
}

/** Register a question asked at the moment of a reload, for work whose end no one announces. */
export function addReloadGuard(isPending: () => boolean): () => void {
  guards.add(isPending);
  return () => {
    guards.delete(isPending);
  };
}

/** Whether a save, a write or a transfer is still on its way. */
export function workHeld(): boolean {
  return holds > 0;
}

/** Whether something would be lost by reloading now. */
export function reloadHeld(): boolean {
  return holds > 0 || [...guards].some((isPending) => isPending());
}

/** How often a wait looks again. A guard announces nothing, so there is no event to wait for. */
const LOOK_AGAIN_MS = 50;

/** Resolves to true as soon as nothing is pending, or to false after `waitMs`. */
export async function reloadReleased(
  waitMs: number,
  held: () => boolean = reloadHeld,
): Promise<boolean> {
  const until = Date.now() + waitMs;
  while (held()) {
    if (Date.now() >= until) return false;
    await new Promise((resolve) => setTimeout(resolve, LOOK_AGAIN_MS));
  }
  return true;
}
