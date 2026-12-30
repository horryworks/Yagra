// SPDX-License-Identifier: AGPL-3.0-only
// "Sync now": the request, its busy flag and its failure (ADR-164, shared since ADR-299).
//
// The server answers 202 at once and the read it asked for runs in the background, so `busy` covers
// the request, not the read.

import { useCallback, useState } from 'react';
import { errMsg } from '../../services/api';

export interface SyncRequest {
  busy: boolean;
  /** The request's own failure (a 409 for a paused organization). */
  error: string | null;
  run: () => void;
}

/**
 * @param request stable (`useCallback`), or `run` changes with every render.
 * @param onSynced called when the request settles, **whichever way** — on success the organization
 *   now carries the request, and on failure the reload shows what the row says.
 */
export function useSyncRequest(
  request: () => Promise<unknown>,
  errorFallback: string,
  onSynced: () => void,
): SyncRequest {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(() => {
    setBusy(true);
    setError(null);
    request()
      .catch((e: unknown) => setError(errMsg(e, errorFallback)))
      .finally(() => {
        setBusy(false);
        onSynced();
      });
  }, [request, errorFallback, onSynced]);

  return { busy, error, run };
}
