// SPDX-License-Identifier: AGPL-3.0-only
// "Sync now" for one Meraki organization (ADR-164): the shared request, asked of Meraki's endpoint.
// The read it asks for runs for minutes and is shown by the organization's `full_sync`
// (`orgFullRead`, `useSyncWatch`).

import { useCallback } from 'react';
import { api } from '../../services/api';
import { useSyncRequest, type SyncRequest } from './useSyncRequest';

export type MerakiSync = SyncRequest;

export function useMerakiSync(
  orgId: string,
  errorFallback: string,
  onSynced: () => void,
): MerakiSync {
  const request = useCallback(() => api.syncMerakiOrg(orgId), [orgId]);
  return useSyncRequest(request, errorFallback, onSynced);
}
