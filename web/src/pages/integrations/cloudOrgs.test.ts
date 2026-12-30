// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import {
  addOrgStep,
  cloudDeviceName,
  cloudOrgPath,
  cloudProviderOf,
  cloudSiteLabel,
  cloudSyncPending,
  parseCloudInterval,
  tokenFields,
} from './cloudOrgs';

describe('a cloud service screen', () => {
  it('opens only for a service this build knows', () => {
    expect(cloudProviderOf('mist')).toBe('mist');
    expect(cloudProviderOf('meraki')).toBeNull();
    expect(cloudProviderOf(undefined)).toBeNull();
    expect(cloudOrgPath({ provider: 'mist', id: 'abc' })).toBe('/settings/integrations/cloud/mist/abc');
  });

  it('sends one token field, and none it cannot use', () => {
    expect(tokenFields('typed', ' t ', 'id')).toEqual({ token: 't' });
    expect(tokenFields('typed', '  ', 'id')).toBeNull();
    expect(tokenFields('saved', 't', 'id')).toEqual({ credential_id: 'id' });
    expect(tokenFields('saved', 't', '')).toBeNull();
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
});
