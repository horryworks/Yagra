// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { BusStatus, BusTlsView } from '../types/api';
import {
  BUS_CERT_WARN_DAYS,
  busCertState,
  busChangeSettled,
  busPollerEnv,
  coversName,
  externalBusNames,
  hasHandoff,
  INTERNAL_BUS_NAMES,
  namesNotCovered,
  normalizeBusHost,
  offersBusRestart,
  parseBusNames,
  uncoveredKitHost,
} from './busCert';
import busHostCases from './fixtures/busHostCoverage.cases.json';

function cert(over: Partial<BusTlsView> = {}): BusTlsView {
  return {
    certificate: '-----BEGIN CERTIFICATE-----\nx\n-----END CERTIFICATE-----\n',
    subject: 'CN=nats',
    issuer: 'CN=nats',
    sans: ['nats', 'localhost', '127.0.0.1'],
    not_before: '2026-01-01T00:00:00Z',
    not_after: '2027-02-01T00:00:00Z',
    fingerprint_sha256: 'ab'.repeat(32),
    key_algorithm: 'ECDSA P-256',
    expires_in_days: 300,
    issued_at: '2026-01-01T00:00:00Z',
    issued_by: null,
    materialized: true,
    key_unreadable: false,
    ...over,
  };
}

describe('busCertState', () => {
  it('reports one state, worst first', () => {
    // The ordering is the assertion. A certificate that is expired AND unmaterialized is one
    // problem to an operator, and showing the milder of the two would be actively misleading.
    expect(busCertState(null)).toBe('absent');
    expect(busCertState(cert({ key_unreadable: true, expires_in_days: -5 }))).toBe('unreadable');
    expect(busCertState(cert({ expires_in_days: -1, materialized: false }))).toBe('expired');
    expect(busCertState(cert({ materialized: false }))).toBe('not_materialized');
    expect(busCertState(cert({ expires_in_days: BUS_CERT_WARN_DAYS }))).toBe('expiring');
    expect(busCertState(cert())).toBe('ok');
  });

  it('warns with enough time to visit the sites', () => {
    // Not a style choice: reissuing means handing a new file to every remote poller, so the warning
    // has to arrive before a maintenance window has to be booked. Day 0 still counts as expiring.
    expect(BUS_CERT_WARN_DAYS).toBeGreaterThan(30);
    expect(busCertState(cert({ expires_in_days: 0 }))).toBe('expiring');
    expect(busCertState(cert({ expires_in_days: BUS_CERT_WARN_DAYS + 1 }))).toBe('ok');
  });
});

function status(over: Partial<BusStatus> = {}): BusStatus {
  return {
    certificate: cert({ materialized: false }),
    remote_enabled: true,
    can_switch: true,
    can_restart: true,
    ...over,
  };
}

describe('offersBusRestart', () => {
  it('offers it while a stored certificate is not being served', () => {
    expect(offersBusRestart(status())).toBe(true);
  });

  it('does not offer it when there is nothing to apply, or nothing to apply it with', () => {
    expect(offersBusRestart(null)).toBe(false);
    expect(offersBusRestart(status({ certificate: cert() }))).toBe(false);
    expect(offersBusRestart(status({ certificate: null }))).toBe(false);
    expect(offersBusRestart(status({ remote_enabled: false }))).toBe(false);
    expect(offersBusRestart(status({ can_restart: false }))).toBe(false);
  });
});

describe('busChangeSettled', () => {
  it('waits for the state each change ends in', () => {
    expect(busChangeSettled('restart', status())).toBe(false);
    expect(busChangeSettled('restart', status({ certificate: cert() }))).toBe(true);
    expect(busChangeSettled('off', status())).toBe(false);
    expect(busChangeSettled('off', status({ remote_enabled: false }))).toBe(true);
    expect(busChangeSettled('on', status({ remote_enabled: false }))).toBe(false);
    expect(busChangeSettled('on', status())).toBe(true);
  });
});

describe('hasHandoff', () => {
  const none = { id: 'r', maintenance_window_id: null, poller_secret: null, ca_certificate: null };
  it('is false for what turning acceptance off returns', () => {
    expect(hasHandoff(none)).toBe(false);
  });
  it('is true when there is something to copy', () => {
    expect(hasHandoff({ ...none, poller_secret: 's' })).toBe(true);
    expect(hasHandoff({ ...none, ca_certificate: 'c' })).toBe(true);
  });
});

describe('parseBusNames', () => {
  it('takes commas, spaces and newlines, because all three get pasted', () => {
    expect(parseBusNames('a.example.net, b.example.net\n 203.0.113.10')).toEqual([
      'a.example.net',
      'b.example.net',
      '203.0.113.10',
    ]);
  });

  it('deduplicates case-insensitively and drops blanks', () => {
    // Two SANs differing only in case are one certificate entry pretending to be two, which makes
    // the "not covered" list disagree with the certificate it describes.
    expect(parseBusNames('A.example.net, a.example.net,,  ')).toEqual(['A.example.net']);
    expect(parseBusNames('   ')).toEqual([]);
  });
});

describe('coversName', () => {
  it('matches case-insensitively', () => {
    expect(coversName(cert({ sans: ['Yagra.Example.Net'] }), 'yagra.example.net')).toBe(true);
  });

  it('never treats a wildcard as covering anything', () => {
    // The permissive direction is the dangerous one: it would tell an operator a site can connect
    // and send them there to debug a handshake this page promised would work. Generation never
    // emits a wildcard SAN, so there is nothing legitimate to match here.
    expect(coversName(cert({ sans: ['*.example.net'] }), 'a.example.net')).toBe(false);
    expect(coversName(cert({ sans: ['*.example.net'] }), '*.example.net')).toBe(true);
  });

  it('is false for no certificate and for an empty name', () => {
    expect(coversName(null, 'nats')).toBe(false);
    expect(coversName(cert(), '   ')).toBe(false);
  });
});

describe('namesNotCovered', () => {
  it('names exactly what an operator has to reissue for', () => {
    const missing = namesNotCovered(cert(), ['nats', 'yagra.example.net', '127.0.0.1']);
    expect(missing).toEqual(['yagra.example.net']);
    expect(namesNotCovered(cert(), ['nats'])).toEqual([]);
  });
});

describe('externalBusNames', () => {
  it('leaves out the four names the deployment keeps for itself', () => {
    expect(INTERNAL_BUS_NAMES).toEqual(['nats', 'localhost', '127.0.0.1', '::1']);
    expect(externalBusNames(['nats', 'yagra.example.net', '::1', '203.0.113.10'])).toEqual([
      'yagra.example.net',
      '203.0.113.10',
    ]);
    expect(externalBusNames(null)).toEqual([]);
  });
});

describe('normalizeBusHost', () => {
  it('trims the way core trims', () => {
    expect(normalizeBusHost('  yagra.example.net  ')).toBe('yagra.example.net');
    // U+0085 is whitespace to Rust and not to JavaScript, which is what made the dialog refuse
    // an address core would have accepted.
    expect(normalizeBusHost('\u0085yagra.example.net\u0085')).toBe('yagra.example.net');
  });

  it('drops a pasted U+FEFF, which the reissue field already drops from a SAN', () => {
    // Core keeps it, so an address carrying one can never match a certificate whose SAN list
    // was typed into a field that splits on JavaScript whitespace. Leaving it in would refuse
    // the operator with an error naming an address that looks exactly like the covered one.
    expect(parseBusNames('\ufeffyagra.example.net')).toEqual(['yagra.example.net']);
    expect(normalizeBusHost('\ufeffyagra.example.net\ufeff')).toBe('yagra.example.net');
  });

  it('changes nothing else', () => {
    expect(normalizeBusHost('Yagra.Example.Net')).toBe('Yagra.Example.Net');
    expect(normalizeBusHost('')).toBe('');
    expect(normalizeBusHost('   ')).toBe('');
  });
});

describe('uncoveredKitHost', () => {
  const withSite = cert({ sans: ['nats', 'yagra.example.net'] });

  it('names a typed address the certificate does not carry', () => {
    // The warning the panel promised since ADR-065 and never drew: the dialog is the only place
    // the address is known, so the comparison happens here or nowhere.
    expect(uncoveredKitHost(withSite, ' 203.0.113.10 ')).toEqual(['203.0.113.10']);
  });

  it('accepts a covered address, in any case', () => {
    expect(uncoveredKitHost(withSite, 'Yagra.Example.Net')).toEqual([]);
  });

  it('says nothing for a blank field or an unknown certificate', () => {
    // Blank means "the server's default", which is a certificate name by construction. An unknown
    // certificate is a failed read, and refusing on it would block an address the server accepts.
    expect(uncoveredKitHost(withSite, '   ')).toEqual([]);
    expect(uncoveredKitHost(null, '203.0.113.10')).toEqual([]);
  });

  // The same table runs against core's `api/pollers.rs::uncovered_bus_host`
  // (`uncovered_bus_host_answers_the_case_table_the_kit_dialog_shares`). The rows that earn it are
  // the invisible characters and the case fold: this copy first used JavaScript's `trim` and
  // `toLowerCase`, which strip U+FEFF where Rust keeps it, keep U+0085 where Rust strips it, and
  // fold the whole of Unicode where `eq_ignore_ascii_case` folds only A-Z. The first of those held
  // the Issue button closed over an address core would have accepted.
  it('answers every case of the table core runs', () => {
    expect(busHostCases.cases.length).toBeGreaterThanOrEqual(40);
    const wrong = busHostCases.cases
      .map((c) => {
        const sans = (c as { sans?: string[] }).sans ?? busHostCases.sans;
        const got = uncoveredKitHost(cert({ sans }), c.typed)[0] ?? null;
        const want = c.uncovered ?? null;
        return got === want
          ? null
          : `${JSON.stringify(c.typed)}: expected ${JSON.stringify(want)}, got ${JSON.stringify(got)}`;
      })
      .filter((m) => m !== null);
    expect(wrong).toEqual([]);
  });
});

describe('busPollerEnv', () => {
  it('carries the secret, the CA path and the TLS scheme', () => {
    // The one artifact the operator carries off this screen, and the secret is shown once — a wrong
    // line here has no second chance to be noticed before the site is configured.
    const env = busPollerEnv({
      pollerId: 'site-a',
      pool: 'site-a',
      host: 'yagra.example.net',
      secret: 'S3cretSecretSecret',
    });
    expect(env).toContain('YAGRA_POLLER_ID=site-a');
    expect(env).toContain('YAGRA_BUS_URL=tls://poller:S3cretSecretSecret@yagra.example.net:4222');
    expect(env).toContain('YAGRA_BUS_CA_FILE=/etc/nats/certs/server-cert.pem');
    // Plaintext would put device credentials on the WAN in the clear (ADR-020).
    expect(env).not.toContain('nats://');
  });

  it('honours a non-default port', () => {
    const env = busPollerEnv({
      pollerId: 'p',
      pool: 'default',
      host: 'h',
      port: 14222,
      secret: 'abcdefghijklmnop',
    });
    expect(env).toContain('@h:14222');
  });
});
