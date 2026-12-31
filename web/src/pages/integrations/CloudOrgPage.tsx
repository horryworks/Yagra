// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Integrations ▸ <a cloud service> ▸ <organization> (ADR-299): the devices the last sync
// found, monitored here or not. Laid out as `MerakiOrgPage` is, and wearing its styles.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useParams } from 'react-router-dom';
import { api } from '../../services/api';
import { useCan } from '../../store';
import type { CloudDevice, CloudOrg } from '../../types/api';
import { PageHeader } from '../../components/ui/PageHeader';
import { Card } from '../../components/ui/Card';
import { Page } from '../../components/ui/Page';
import { Callout } from '../../components/ui/Section';
import { DataTable, type Column } from '../../components/ui/DataTable';
import { ListToolbar } from '../../components/ui/ListToolbar';
import { LoadGate } from '../../components/ui/LoadGate';
import { useLoad } from '../../lib/useLoad';
import { useClientFilters } from '../../lib/useClientFilters';
import { useClientSort } from '../../lib/useClientSort';
import { nodeHref } from '../../lib/entityHref';
import { useSyncWatch } from './useSyncWatch';
import {
  CLOUD_DEVICE_FILTER_KEYS,
  CLOUD_MAX_DEVICES,
  cloudDeviceFilters,
  cloudDeviceName,
  cloudKindLabel,
  cloudProviderOf,
  cloudProviderPath,
  cloudSiteLabel,
  cloudSyncPending,
} from './cloudOrgs';
import { CloudSyncButton, CloudSyncStatus } from './CloudSyncStatus';
import { OrgImportSettingsCard } from './OrgImportSettingsCard';
import { useCloudSync } from './useCloudSync';
import './MerakiOrgPage.css';

const NOTHING = { org: null as CloudOrg | null, devices: [] as CloudDevice[] };

export function CloudOrgPage() {
  const { t } = useTranslation('system');
  const { orgId = '', provider: segment } = useParams();
  const canConfig = useCan('manage_config');

  const list = useLoad(
    async () => {
      const org = (await api.listCloudOrgs()).find((o) => o.id === orgId) ?? null;
      // The device list answers 404 for an organization that is not there, and the page says so.
      return org ? { org, devices: await api.listCloudDevices(orgId) } : NOTHING;
    },
    [orgId],
    { initial: NOTHING, errorFallback: t('meraki.err.loadOrg') },
  );
  const { data, loading, error, reload: load } = list;
  const { devices } = data;
  /** The organization as the poll below last saw it, until the next full read. */
  const [polled, setPolled] = useState<CloudOrg | null>(null);
  useEffect(() => setPolled(null), [data]);
  const org = polled ?? data.org;
  // The organization's own service first: a link from an alert knows only the organization
  // (`cloudOrgPathById`).
  const provider = org?.provider ?? cloudProviderOf(segment);
  const service = provider ? t(`cloud.provider.${provider}`) : '';
  const sync = useCloudSync(orgId, load);
  // While a sync is out only the organization is read again; its devices, thousands of rows, are read
  // once when it has ended.
  const pollOrg = useCallback(() => {
    api
      .listCloudOrgs()
      .then((all) => setPolled(all.find((o) => o.id === orgId) ?? null))
      // The next one is seconds away, and the page's own read reports what it cannot read.
      .catch(() => undefined);
  }, [orgId]);
  useSyncWatch(org !== null && cloudSyncPending(org), pollOrg, load);

  // The filter specs apart from the drawn columns, so a filter hook is not handed a new list with
  // every render (`merakiDeviceFilterColumns`).
  const filterColumns = useMemo(() => {
    const specs = cloudDeviceFilters(t, service);
    return CLOUD_DEVICE_FILTER_KEYS.map((key) => ({ key, filter: specs[key] }));
  }, [t, service]);
  const twoLines = useCallback(
    (line: string, sub: string, mono = false) => (
      <span className="meraki-dev-stack">
        <span className="meraki-dev-line" title={line}>
          {line}
        </span>
        <span className={mono ? 'meraki-dev-sub mono' : 'meraki-dev-sub'} title={sub}>
          {sub}
        </span>
      </span>
    ),
    [],
  );
  const columns = useMemo(() => {
    const cols: Column<CloudDevice>[] = [
      {
        key: 'name',
        header: t('cloud.devices.cols.name'),
        width: '1.6fr',
        render: (d) =>
          d.node_id ? (
            <Link
              className="meraki-dev-line meraki-dev-link"
              to={nodeHref(d.node_id)}
              title={cloudDeviceName(d)}
            >
              {cloudDeviceName(d)}
            </Link>
          ) : (
            twoLines(cloudDeviceName(d), d.serial ?? '', true)
          ),
      },
      {
        key: 'model',
        header: t('cloud.devices.cols.model'),
        width: '1.1fr',
        render: (d) => twoLines(d.model ?? '—', cloudKindLabel(d, t)),
      },
      {
        key: 'site',
        header: t('cloud.devices.cols.site'),
        width: '1.3fr',
        render: (d) => <span title={cloudSiteLabel(d)}>{cloudSiteLabel(d)}</span>,
      },
      {
        key: 'address',
        header: t('cloud.devices.cols.address'),
        width: '1.1fr',
        render: (d) => (
          <span className="mono" title={d.address ?? undefined}>
            {d.address ?? '—'}
          </span>
        ),
      },
      {
        key: 'state',
        header: t('cloud.devices.cols.state'),
        width: '180px',
        render: (d) => {
          const state = t(`cloud.devices.state.${d.state}`, { service });
          return <span title={state}>{state}</span>;
        },
      },
    ];
    for (const { key, filter } of filterColumns) {
      const drawn = cols.find((c) => c.key === key);
      if (drawn) drawn.filter = filter;
    }
    return cols;
  }, [t, service, filterColumns, twoLines]);

  const filtering = useClientFilters(filterColumns, devices);
  const { filters, setFilters, shown, counts, anyFiltered } = filtering;
  const sorting = useClientSort(columns, shown);

  return (
    <Page layout="sections">
      <PageHeader
        title={org?.name ?? (service || t('nav:settings.integrations'))}
        writePermission="manage_config"
        trail={[
          { label: t('nav:sections.settings') },
          { label: t('nav:settings.integrations'), to: '/settings/integrations' },
          ...(provider ? [{ label: service, to: cloudProviderPath(provider) }] : []),
          ...(org ? [{ label: org.name }] : []),
        ]}
        note={t('cloud.devices.note')}
        actions={
          org && canConfig && org.enabled ? <CloudSyncButton org={org} sync={sync} /> : undefined
        }
      />
      <LoadGate load={list}>
        {org ? (
          <>
            <div className="meraki-orgpage-status">
              <span className="meraki-orgpage-orgid mono">{org.org_id}</span>
              <span>
                {org.enabled ? t('meraki.orgs.stateEnabled') : t('meraki.orgs.statePaused')}
              </span>
              <CloudSyncStatus org={org} error={sync.error} />
            </div>
            <OrgImportSettingsCard
              org={org}
              importLabel={t('meraki.settings.importSeenOnline')}
              canConfig={canConfig}
              maxDevices={CLOUD_MAX_DEVICES}
              save={(settings) => api.updateCloudOrg(org.id, settings)}
              onSaved={list.reloadDone}
            />
            {org.devices_over_cap > 0 && (
              <Callout>{t('meraki.settings.overCap', { count: org.devices_over_cap })}</Callout>
            )}
            <ListToolbar
              list={filtering}
              labels={{
                name: t('cloud.devices.cols.name'),
                site: t('cloud.devices.cols.site'),
                state: t('cloud.devices.cols.state'),
              }}
              count={{
                shown: shown.length,
                total: devices.length,
                noun: (n) => t('meraki.devices.noun', { count: n }),
              }}
            />
            <div className="meraki-orgpage-table">
              <DataTable
                tableId="settings.cloudDevices"
                rows={sorting.rows}
                columns={sorting.columns}
                sort={sorting.sort}
                onSortChange={sorting.setSort}
                filters={filters}
                onFiltersChange={setFilters}
                filterCounts={counts}
                rowKey={(d) => d.device_id}
                empty={anyFiltered ? t('common:filter.noMatch') : t('meraki.devices.empty')}
              />
            </div>
          </>
        ) : loading ? (
          <p className="muted">{t('common:loading')}</p>
        ) : error ? (
          <Callout tone="critical">{error}</Callout>
        ) : (
          <Card>
            <p className="muted">{t('meraki.orgPage.notFound')}</p>
          </Card>
        )}
      </LoadGate>
    </Page>
  );
}
