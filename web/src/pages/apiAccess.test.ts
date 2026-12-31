// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';

import { apiAccessMode, apiAccessOutcome, apiUrls } from './apiAccess';

describe('apiUrls', () => {
  it('names the address the browser is on, and the plain port beside it', () => {
    expect(
      apiUrls({ origin: 'https://yagra.example.com:8443', hostname: 'yagra.example.com' }, 8080),
    ).toEqual({
      https: 'https://yagra.example.com:8443/api/v1',
      http: 'http://yagra.example.com:8080',
    });
  });

  it('keeps the brackets of an IPv6 address', () => {
    const { http } = apiUrls({ origin: 'https://[2001:db8::1]', hostname: '[2001:db8::1]' }, 9090);
    expect(http).toBe('http://[2001:db8::1]:9090');
  });
});

describe('apiAccessOutcome', () => {
  const open = { http_open: true };
  const closed = { http_open: false };

  it('is applied once the port is in the state asked for', () => {
    expect(apiAccessMode(closed)).toBe('https');
    expect(apiAccessOutcome('https', 'r1', closed, null)).toBe('applied');
    expect(apiAccessOutcome('both', 'r1', open, null)).toBe('applied');
  });

  it('is failed only when this run failed', () => {
    expect(apiAccessOutcome('https', 'r1', open, { id: 'r1', state: 'failed' })).toBe('failed');
    expect(apiAccessOutcome('https', 'r1', open, { id: 'r0', state: 'failed' })).toBe('waiting');
    expect(apiAccessOutcome('https', 'r1', open, { id: 'r1', state: 'running' })).toBe('waiting');
    expect(apiAccessOutcome('https', 'r1', open, undefined)).toBe('waiting');
  });
});
