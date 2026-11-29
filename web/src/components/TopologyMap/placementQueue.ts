// SPDX-License-Identifier: AGPL-3.0-only
// Saving a map level's placement one request at a time (ADR-274). Every save carries the level's
// whole placement, so only the newest one matters: while a save is in flight the next one waits,
// and a later one replaces it. Two in flight at once could land in either order and leave the
// older placement stored while the screen draws the newer.

interface Job {
  send: () => Promise<unknown>;
  onFail: (e: unknown) => void;
}

export interface PlacementQueue {
  /** Send now, or after the save in flight, replacing any save still waiting. `onFail` runs only
   *  when no newer save is waiting to replace this one. */
  send: (send: () => Promise<unknown>, onFail: (e: unknown) => void) => void;
}

export function createPlacementQueue(): PlacementQueue {
  let busy = false;
  let waiting: Job | null = null;
  const run = (job: Job) => {
    busy = true;
    void job
      .send()
      .then(undefined, (e: unknown) => {
        if (!waiting) job.onFail(e);
      })
      .finally(() => {
        busy = false;
        const next = waiting;
        waiting = null;
        if (next) run(next);
      });
  };
  return {
    send(send, onFail) {
      const job = { send, onFail };
      if (busy) waiting = job;
      else run(job);
    },
  };
}
