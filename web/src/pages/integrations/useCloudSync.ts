// SPDX-License-Identifier: AGPL-3.0-only
// "Sync now" for one cloud-managed organization (ADR-299).

import { useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import { api } from '../../services/api';
import { useSyncRequest, type SyncRequest } from './useSyncRequest';

export function useCloudSync(orgId: string, onSynced: () => void): SyncRequest {
  const { t } = useTranslation('system');
  const request = useCallback(() => api.syncCloudOrg(orgId), [orgId]);
  return useSyncRequest(request, t('cloud.err.sync'), onSynced);
}
