// SPDX-License-Identifier: AGPL-3.0-only
// What the screens of a cloud-managed service decide (ADR-299): Juniper Mist, and whatever comes
// after it. The service is a path segment, so a second one is an entry in `CLOUD_PROVIDERS` and its
// strings.
//
// A `.ts` because Vitest never loads a `.tsx` (`testing.md`). ⚠️ It builds a filter row, so it has a
// line in `lib/filterSpecRegistry.test.ts`.

import type { TFunction } from 'i18next';
import type { ColumnFilterSpec } from '../../lib/columnFilter';
import { sortRows } from '../../lib/tableSort';
import type { Chip } from './chip';
import {
  CLOUD_PROVIDERS,
  MERAKI_DEVICE_STATES,
  type CloudDevice,
  type CloudOrg,
  type CloudOrgOption,
  type CloudProvider,
  type CredentialSummary,
} from '../../types/api';

/** The service a path names, or `null` for one this build has no screen for. */
export function cloudProviderOf(segment: string | undefined): CloudProvider | null {
  return CLOUD_PROVIDERS.find((p) => p === segment) ?? null;
}

export function cloudProviderPath(provider: CloudProvider): string {
  return `/settings/integrations/cloud/${provider}`;
}

/** One organization's page, by its Yagra uuid. */
export function cloudOrgPath(org: Pick<CloudOrg, 'provider' | 'id'>): string {
  return `${cloudProviderPath(org.provider)}/${encodeURIComponent(org.id)}`;
}

/** The same page, for a link that knows the organization and not its service: an alert, a node's
 *  collection fault. The page reads the service off the organization. */
export function cloudOrgPathById(id: string): string {
  return `/settings/integrations/cloud/org/${encodeURIComponent(id)}`;
}

/** The catalogue tile's chip. A failure comes before a pause, and a pause before the count: the
 *  other order lets "3 orgs" cover one that cannot be read. */
export function cloudChip(
  provider: CloudProvider,
  orgs: readonly Pick<CloudOrg, 'provider' | 'enabled' | 'last_sync_ok' | 'collect_failure'>[],
): Chip {
  const mine = orgs.filter((o) => o.provider === provider);
  const on = mine.filter((o) => o.enabled);
  if (mine.length === 0) return { labelKey: 'integrations.status.notConfigured', tone: 'idle' };
  // `=== false`: null is an organization that has not been read yet.
  if (on.some((o) => o.last_sync_ok === false || o.collect_failure != null)) {
    return { labelKey: 'integrations.status.readFailed', tone: 'muted' };
  }
  if (on.length === 0) return { labelKey: 'integrations.status.pollingPaused', tone: 'paused' };
  return { labelKey: 'integrations.status.connected', count: mine.length, tone: 'ok' };
}

/** The one token field a request carries, or `null` while it cannot be sent. Never both: the server
 *  refuses that, and a token typed before switching to a saved one must not ride along. */
export function tokenFields(
  source: 'typed' | 'saved',
  token: string,
  credentialId: string,
): { token: string } | { credential_id: string } | null {
  if (source === 'saved') return credentialId ? { credential_id: credentialId } : null;
  const typed = token.trim();
  return typed ? { token: typed } : null;
}

/** The stored tokens of one service, by name. */
export function savedTokens(creds: readonly CredentialSummary[], kind: string): CredentialSummary[] {
  return sortRows(
    creds.filter((c) => c.kind === kind),
    { by: 'name', dir: 'asc' },
    { name: (c) => c.name },
  );
}

/** The saved token a dialog uses: the one picked, or the first until one is. Read at each render,
 *  because the credentials can arrive after the dialog has opened. */
export function savedTokenId(picked: string, saved: readonly Pick<CredentialSummary, 'id'>[]): string {
  return saved.find((c) => c.id === picked)?.id ?? saved[0]?.id ?? '';
}

/** What the "Add organization" dialog is asking for.
 *
 *  `orgId` is the token that works and names no organization: the operator then says which. */
export type AddOrgStep = 'token' | 'orgId' | 'choose';

export function addOrgStep(found: readonly CloudOrgOption[] | null): AddOrgStep {
  if (found === null) return 'token';
  return found.length === 0 ? 'orgId' : 'choose';
}

/** Whether a sync has been asked for, or this organization's first one is about to run. */
export function cloudSyncPending(
  org: Pick<CloudOrg, 'enabled' | 'sync_requested' | 'last_sync_ok'>,
): boolean {
  // `== null`, not `!`: a first sync that failed is not pending.
  return org.enabled && (org.sync_requested || org.last_sync_ok == null);
}

/** The most devices of one organization that may be nodes: core's `yagra_cloud::MAX_DEVICES`. */
export const CLOUD_MAX_DEVICES = 10_000;

export const CLOUD_INTERVAL_MIN = 60;
export const CLOUD_INTERVAL_MAX = 3600;

/** A typed interval in seconds, or `null` when it is not one the server takes. */
export function parseCloudInterval(raw: string): number | null {
  const text = raw.trim();
  if (!/^\d+$/.test(text)) return null;
  const n = Number(text);
  return n >= CLOUD_INTERVAL_MIN && n <= CLOUD_INTERVAL_MAX ? n : null;
}

/** What a device is, in words: its kind, or the service's own word for one this version does not
 *  know. */
export function cloudKindLabel(d: Pick<CloudDevice, 'kind' | 'reported_kind'>, t: TFunction): string {
  return d.kind ? t(`cloud.devices.kind.${d.kind}`) : (d.reported_kind ?? '—');
}

export function cloudDeviceName(d: Pick<CloudDevice, 'name' | 'serial' | 'device_id'>): string {
  return d.name || d.serial || d.device_id;
}

/** The site's name, or its id when the sync recorded none. */
export function cloudSiteLabel(d: Pick<CloudDevice, 'site_id' | 'site_name'>): string {
  return d.site_name || d.site_id || '—';
}

export const CLOUD_DEVICE_FILTER_KEYS = ['name', 'site', 'state'] as const;
export type CloudDeviceFilterKey = (typeof CLOUD_DEVICE_FILTER_KEYS)[number];

/** The device list's filter row, keyed by `Column.key` (ADR-053). */
export function cloudDeviceFilters(
  t: TFunction,
  service: string,
): Record<CloudDeviceFilterKey, ColumnFilterSpec<CloudDevice>> {
  return {
    name: {
      kind: 'text',
      modes: ['contains', 'regex'],
      not: true,
      readText: (d) => [cloudDeviceName(d), d.serial ?? '', d.mac ?? ''],
      containsSemantics: 'substring',
      placeholder: t('cloud.devices.cols.name'),
    },
    site: {
      kind: 'text',
      modes: ['contains', 'regex'],
      not: true,
      readText: (d) => [cloudSiteLabel(d)],
      containsSemantics: 'substring',
      placeholder: t('cloud.devices.cols.site'),
    },
    state: {
      kind: 'enum',
      options: MERAKI_DEVICE_STATES.map((s) => ({
        value: s,
        label: t(`cloud.devices.state.${s}`, { service }),
      })),
      readValue: (d) => d.state,
      allLabel: t('cloud.devices.allStates'),
      counts: 'client',
    },
  };
}
