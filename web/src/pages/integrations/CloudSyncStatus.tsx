// SPDX-License-Identifier: AGPL-3.0-only
// How one cloud-managed organization's last sync went, and the button that asks for one (ADR-299).
// Shared by the organization's row and its own page; wears `MerakiSyncStatus`'s styles, because the
// line says the same things.

import { useTranslation } from 'react-i18next';
import type { CloudOrg } from '../../types/api';
import { Button } from '../../components/ui/Button';
import { formatDuration, formatTimestamp } from '../../lib/format';
import { cloudSyncPending } from './cloudOrgs';
import { orgHasInventory, orgSyncSummary } from './merakiOrgRow';
import type { SyncRequest } from './useSyncRequest';
import './MerakiSyncStatus.css';

export function CloudSyncStatus({ org, error }: { org: CloudOrg; error?: string | null }) {
  const { t } = useTranslation('system');
  const service = t(`cloud.provider.${org.provider}`);
  const summary = orgSyncSummary(org);
  const when = (iso: string) => formatTimestamp(Date.parse(iso));
  return (
    <div className="meraki-org-sync">
      {summary.kind === 'never' && (
        <span className="muted">
          {cloudSyncPending(org) ? t('meraki.sync.firstPending') : t('meraki.sync.never')}
        </span>
      )}
      {summary.kind === 'ok' && <span>{t('meraki.sync.ok', { when: when(summary.at) })}</span>}
      {summary.kind === 'failed' && (
        <>
          <span className="meraki-org-sync-failed">
            {t('meraki.sync.failed', { reason: t(`cloud.reason.${summary.reason}`, { service }) })}
          </span>
          {summary.lastGoodAt && (
            <span className="muted">
              {t('meraki.sync.lastGood', { when: when(summary.lastGoodAt) })}
            </span>
          )}
        </>
      )}
      {orgHasInventory(org) && (
        <>
          <span>{t('cloud.sync.sites', { count: org.sites })}</span>
          <span>
            {t('meraki.sync.devices', { monitored: org.devices.monitored, seen: org.devices.seen })}
          </span>
          {org.devices.missing > 0 && (
            <span className="meraki-org-sync-failed">
              {t('cloud.sync.missing', { count: org.devices.missing, service })}
            </span>
          )}
        </>
      )}
      {org.collect_failure && (
        <span className="meraki-org-sync-failed">
          {t('meraki.sync.collectFailing', {
            reason: t(`cloud.reason.${org.collect_failure.reason}`, { service }),
          })}
        </span>
      )}
      {org.usage && (
        <span>{t('cloud.sync.usage', { requests: org.usage.requests, limit: org.usage.limit })}</span>
      )}
      {org.slowed_to_secs != null && (
        <span>
          {t('cloud.sync.slowed', { every: formatDuration(org.slowed_to_secs, { skipZero: true }) })}
        </span>
      )}
      {error && <span className="meraki-org-sync-failed">{error}</span>}
    </div>
  );
}

/** The caller decides whether it is drawn: `useCan('manage_config')`, and never while paused. */
export function CloudSyncButton({ org, sync }: { org: CloudOrg; sync: SyncRequest }) {
  const { t } = useTranslation('system');
  const pending = sync.busy || cloudSyncPending(org);
  return (
    <Button variant="outline" onClick={sync.run} disabled={pending}>
      {pending ? t('meraki.sync.running') : t('meraki.sync.now')}
    </Button>
  );
}
