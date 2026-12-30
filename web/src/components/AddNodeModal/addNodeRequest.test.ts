// SPDX-License-Identifier: AGPL-3.0-only
// What the add-node form actually sends. The form keeps every kind's fields in one object, so the
// interesting cases are the ones where a field belongs to a kind other than the one being created.

import { describe, expect, it } from 'vitest';
import { ADDABLE_KINDS } from '../../pages/monitorKinds';
import {
  createRequest,
  duplicateWarning,
  DUPLICATE_ADDRESS_KINDS,
  EMPTY_ADD_NODE_FORM,
  needsAddressLookup,
  type AddNodeForm,
} from './addNodeRequest';

const form = (over: Partial<AddNodeForm> = {}): AddNodeForm => ({
  ...EMPTY_ADD_NODE_FORM,
  name: 'edge-1',
  ...over,
});

describe('needsAddressLookup', () => {
  it('asks before creating a device at an address nobody has confirmed', () => {
    expect(needsAddressLookup('device', '10.0.0.1', null)).toBe(true);
  });

  it('does not ask again for the address the operator already confirmed, however it is spaced', () => {
    expect(needsAddressLookup('device', ' 10.0.0.1 ', '10.0.0.1')).toBe(false);
    // A different address typed after confirming is a new question.
    expect(needsAddressLookup('device', '10.0.0.2', '10.0.0.1')).toBe(true);
  });

  it('does not ask for a blank address, or for a URL or DNS monitor', () => {
    expect(needsAddressLookup('device', '   ', null)).toBe(false);
    expect(needsAddressLookup('url', '10.0.0.1', null)).toBe(false);
    expect(needsAddressLookup('dns', '10.0.0.1', null)).toBe(false);
  });
});

describe('duplicateWarning', () => {
  const there = [{ id: 'n1', name: 'as001' }];

  it('stops to warn when a device is already monitored at the address', () => {
    // The PoC box's duplicates were made by an import, but the manual add had no check at all.
    expect(duplicateWarning('device', '10.0.0.1', there, null)).toEqual(there);
  });

  it('goes ahead once the operator has confirmed that address', () => {
    // A warning, never a refusal: sites behind NAT legitimately reuse private addresses.
    expect(duplicateWarning('device', ' 10.0.0.1 ', there, '10.0.0.1')).toBeNull();
  });

  it('asks again when the address changed after confirming', () => {
    expect(duplicateWarning('device', '10.0.0.2', there, '10.0.0.1')).toEqual(there);
  });

  it('goes ahead when nothing is there, and when the lookup failed', () => {
    expect(duplicateWarning('device', '10.0.0.1', [], null)).toBeNull();
    // A read that failed must not stop a create the API would have accepted.
    expect(duplicateWarning('device', '10.0.0.1', null, null)).toBeNull();
  });

  it('never warns for a URL or DNS monitor', () => {
    expect(duplicateWarning('url', '10.0.0.1', there, null)).toBeNull();
    expect(duplicateWarning('dns', '10.0.0.1', there, null)).toBeNull();
  });
});

describe('DUPLICATE_ADDRESS_KINDS', () => {
  it('counts devices, a cloud service’s devices and imported APs, never URL or DNS monitors (ADR-139 決定 1)', () => {
    expect([...DUPLICATE_ADDRESS_KINDS].sort()).toEqual(['cloud', 'device', 'meraki', 'wireless_ap']);
  });
});

describe('createRequest', () => {
  it('drops a credential the ping-only profile has hidden, and sends it otherwise', () => {
    const f = form({ address: '10.0.0.1', profileId: 'p', credentialId: 'c' });
    expect(createRequest('device', f, true).body.credential_id).toBeUndefined();
    expect(createRequest('device', f, false).body.credential_id).toBe('c');
  });

  it('sends only the fields belonging to the kind being created', () => {
    // The operator can fill in an address, then switch the select to "URL monitor" — the address
    // stays in state. Carrying it into the URL body would bind a monitor to a device address it
    // never polls; carrying a URL into a device body would be rejected by the API at best.
    const filled = form({ address: '10.0.0.1', url: 'https://example.com', dnsName: 'example.com' });

    const url = createRequest('url', filled, false);
    expect(url.body).not.toHaveProperty('address');
    expect(url.body).not.toHaveProperty('dns_name');
    expect(url.body.url).toBe('https://example.com');

    const dns = createRequest('dns', filled, false);
    expect(dns.body).not.toHaveProperty('address');
    expect(dns.body).not.toHaveProperty('url');
    expect(dns.body.dns_name).toBe('example.com');

    const device = createRequest('device', filled, false);
    expect(device.body).not.toHaveProperty('url');
    expect(device.body).not.toHaveProperty('dns_name');
    expect(device.body.address).toBe('10.0.0.1');
  });

  it('omits a blank pool rather than sending an empty one', () => {
    // `pool: ''` is not "inherit" — it names a pool called "", which no poller serves, so the node
    // would be created and then never polled by anything.
    for (const kind of ADDABLE_KINDS) {
      expect(createRequest(kind, form({ pool: '   ' }), false).body.pool).toBeUndefined();
      expect(createRequest(kind, form({ pool: ' site-a ' }), false).body.pool).toBe('site-a');
    }
  });

  it('omits a blank DNS resolver so the poller uses its system resolver', () => {
    expect(createRequest('dns', form(), false).body.resolver).toBeUndefined();
    expect(createRequest('dns', form({ dnsResolver: ' 1.1.1.1 ' }), false).body.resolver).toBe('1.1.1.1');
  });

  it('omits blank maker/model but keeps the address verbatim', () => {
    const req = createRequest('device', form({ vendor: '  ', model: ' MX240 ', address: '10.0.0.1' }), false);
    expect(req.body.vendor).toBeUndefined();
    expect(req.body.model).toBe('MX240');
    // Not trimmed: the address is validated server-side, and quietly rewriting what the operator
    // typed would hide a paste error rather than surface it.
    expect(req.body.address).toBe('10.0.0.1');
  });

  it('tags each request with the kind it was built for', () => {
    for (const kind of ADDABLE_KINDS) expect(createRequest(kind, form(), false).kind).toBe(kind);
  });
});
