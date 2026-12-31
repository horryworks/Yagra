// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { formatCount } from '../../lib/format';
import en from '../../locales/en/system.json';
import ja from '../../locales/ja/system.json';
import {
  CLOUD_MAX_DEVICES,
  addOrgStep,
  cloudChip,
  cloudDeviceName,
  cloudOrgPath,
  cloudProviderOf,
  cloudSiteLabel,
  cloudSyncPending,
  parseCloudInterval,
  savedTokenId,
  tokenFields,
} from './cloudOrgs';

describe('a cloud service screen', () => {
  it('opens only for a service this build knows', () => {
    expect(cloudProviderOf('mist')).toBe('mist');
    expect(cloudProviderOf('meraki')).toBeNull();
    expect(cloudProviderOf(undefined)).toBeNull();
    expect(cloudOrgPath({ provider: 'mist', id: 'abc' })).toBe('/settings/integrations/cloud/mist/abc');
  });

  it('says on the tile what most needs seeing', () => {
    const org = (over: Partial<Parameters<typeof cloudChip>[1][number]> = {}) => ({
      provider: 'mist' as const,
      enabled: true,
      last_sync_ok: true,
      collect_failure: null,
      ...over,
    });
    expect(cloudChip('mist', []).labelKey).toBe('integrations.status.notConfigured');
    expect(cloudChip('mist', [org(), org({ last_sync_ok: null })])).toEqual({
      labelKey: 'integrations.status.connected',
      count: 2,
      tone: 'ok',
    });
    expect(cloudChip('mist', [org(), org({ last_sync_ok: false })]).labelKey).toBe(
      'integrations.status.readFailed',
    );
    // One that is paused is not among the connected.
    expect(cloudChip('mist', [org(), org({ enabled: false })]).count).toBe(1);
    // A paused organization's old failure is not a failure now.
    expect(cloudChip('mist', [org({ enabled: false, last_sync_ok: false })]).labelKey).toBe(
      'integrations.status.pollingPaused',
    );
  });

  it('sends one token field, and none it cannot use', () => {
    expect(tokenFields('typed', ' t ', 'id')).toEqual({ token: 't' });
    expect(tokenFields('typed', '  ', 'id')).toBeNull();
    expect(tokenFields('saved', 't', 'id')).toEqual({ credential_id: 'id' });
    expect(tokenFields('saved', 't', '')).toBeNull();
  });

  it('uses the first saved token until one is picked, however late the list arrives', () => {
    expect(savedTokenId('', [])).toBe('');
    expect(savedTokenId('', [{ id: 'a' }, { id: 'b' }])).toBe('a');
    expect(savedTokenId('b', [{ id: 'a' }, { id: 'b' }])).toBe('b');
  });

  it('asks for the organization id only when the token named none', () => {
    expect(addOrgStep(null)).toBe('token');
    expect(addOrgStep([])).toBe('orgId');
    expect(addOrgStep([{ id: 'a', name: 'A', already_added: true }])).toBe('choose');
  });

  it('is waiting for a sync that was asked for, or for the first one', () => {
    const org = { enabled: true, sync_requested: false, last_sync_ok: null };
    expect(cloudSyncPending(org)).toBe(true);
    expect(cloudSyncPending({ ...org, last_sync_ok: false })).toBe(false);
    expect(cloudSyncPending({ ...org, last_sync_ok: true, sync_requested: true })).toBe(true);
    expect(cloudSyncPending({ ...org, enabled: false, sync_requested: true })).toBe(false);
  });

  it('takes whole seconds inside the band', () => {
    expect(['60', ' 300 ', '3600'].map(parseCloudInterval)).toEqual([60, 300, 3600]);
    expect(['59', '3601', '1.5', '', '-60'].map(parseCloudInterval)).toEqual([null, null, null, null, null]);
  });

  it('always has something to call a device and its site', () => {
    expect(cloudDeviceName({ name: '', serial: null, device_id: 'd' })).toBe('d');
    expect(cloudDeviceName({ name: '', serial: 's', device_id: 'd' })).toBe('s');
    expect(cloudSiteLabel({ site_id: 'x', site_name: null })).toBe('x');
    expect(cloudSiteLabel({ site_id: null, site_name: null })).toBe('—');
  });

  it('names the limit the form holds, in both languages', () => {
    for (const { cloud } of [en, ja]) expect(cloud.note).toContain(formatCount(CLOUD_MAX_DEVICES));
  });
});
