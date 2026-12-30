// SPDX-License-Identifier: AGPL-3.0-only
// What the Credentials table shows and in what order.
//
// The whole list is client-side, so this module is the entire answer to "why can I not find that
// credential" — and the failure modes are silent: a filter that stops matching the id column looks
// like an empty result set, and a sort that inherits the previous column's direction looks like a
// table that is simply ordered oddly.
//
// ADR-053 Inc.5 replaced `visibleCredentials` (search + kind filter + sort in one function) with a
// filter row over the shared predicate, and the sort with `lib/tableSort.ts`. The properties below
// are the ones that survived the move, plus the two the move fixed.

import { describe, expect, it } from 'vitest';
import type { CredentialSummary } from '../types/api';
import {
  CREDENTIAL_ADD_TITLE_KEYS,
  CREDENTIAL_GROUP_LABEL_KEYS,
  CREDENTIAL_KIND_LABEL_KEYS,
  CREDENTIAL_TABLE_PREFIX,
  DEFAULT_CREDENTIAL_SORT,
  canReorderCredentials,
  credentialSortIn,
  credentialGroupCounts,
  visibleCredentialGroups,
  credentialFilters,
  credentialSortValues,
  integrationUsageLabel,
  isHeldByIntegration,
  kindLabel,
  totalUsage,
  usageLabel,
  clearedUsageLabel,
  cliAuthLabelKey,
} from './credentialList';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import type { TFunction } from 'i18next';
import { specColumns, type ColumnFilterSpec, type FilterState } from '../lib/columnFilter';
import { buildPredicate } from '../lib/filterPredicate';
import { encodeCondition } from '../lib/filterCondition';
import { nextSort, sortRows } from '../lib/tableSort';

const cred = (
  id: string,
  name: string,
  kind: string,
  used_by = 0,
  used_by_meraki_orgs = 0,
  used_by_netbox_servers = 0,
  used_by_config_backups = 0,
  used_by_census_servers = 0,
  used_by_cloud_orgs = 0,
): CredentialSummary => ({
  id,
  name,
  kind,
  used_by,
  used_by_meraki_orgs,
  used_by_netbox_servers,
  used_by_census_servers,
  used_by_cloud_orgs,
  server_auth: null,
  used_by_config_backups,
});

// The Meraki key is the row that matters: no NODE references one (`used_by` is 0), and three
// organizations are polled with it. Read through `used_by` alone it is indistinguishable from
// `Edge v3`, which really is unused.
const rows = [
  cred('11111111-aaaa-0000-0000-000000000001', 'core-ro', 'snmp_v2c', 12),
  cred('22222222-bbbb-0000-0000-000000000002', 'Edge v3', 'snmp_v3', 0),
  cred('33333333-cccc-0000-0000-000000000003', 'meraki-org', 'meraki_api', 0, 3),
];

const t = ((k: string) => k) as unknown as Parameters<typeof credentialFilters>[0];
const kinds = [...new Set(rows.map((c) => c.kind))].sort();
const specs = credentialFilters(t, kinds, (k) => k);
const term = (s: string) => encodeCondition({ term: s, mode: 'contains', not: false });

function shown(state: FilterState): string[] {
  const keep = buildPredicate(specColumns(specs as Record<string, ColumnFilterSpec<CredentialSummary>>), state, 0);
  return rows.filter(keep).map((c) => c.name);
}

describe('the filter row', () => {
  it('shows everything when nothing is set', () => {
    expect(shown({})).toHaveLength(3);
  });

  it('matches the name case-insensitively', () => {
    expect(shown({ name: term('EDGE') })).toEqual(['Edge v3']);
    expect(shown({ name: term('or') })).toEqual(['core-ro', 'meraki-org']);
    expect(shown({ name: term('no-such-thing') })).toEqual([]);
  });

  it('matches the credential id under its own column, not the name box', () => {
    // The id is the handle that appears in a node's config and in an error message, so pasting one
    // has to find its row. It used to share the name's search box, which meant a term could match
    // either and the operator could not say which they meant.
    expect(shown({ id: term('22222222-BBBB') })).toEqual(['Edge v3']);
    expect(shown({ name: term('22222222-bbbb') })).toEqual([]);
  });

  it('finds the CLI logins an authentication server checks', () => {
    const cli = [true, false].map((server_auth, i) => ({
      ...cred(`44444444-dddd-0000-0000-00000000000${i}`, `cli-${server_auth}`, 'cli_login'),
      server_auth,
    }));
    const columns = specColumns(specs as Record<string, ColumnFilterSpec<CredentialSummary>>);
    const kept = (auth: string) =>
      cli.filter(buildPredicate(columns, { auth }, 0)).map((c) => c.name);
    expect(kept('server')).toEqual(['cli-true']);
    expect(kept('device')).toEqual(['cli-false']);
    expect(cli.map(cliAuthLabelKey)).toEqual(['cred.auth.server', 'cred.auth.device']);
  });

  it('offers every kind that is on screen, including ones nobody can create', () => {
    // 🚨 The old dropdown hardcoded three kinds, so a `meraki_api` row — created by the integration
    // rather than by an operator — sat in the table and could not be filtered for at all.
    const type = specs.type;
    expect(type.kind === 'enum' && type.options.map((o) => o.value)).toEqual([
      'meraki_api',
      'snmp_v2c',
      'snmp_v3',
    ]);
    expect(shown({ type: 'meraki_api' })).toEqual(['meraki-org']);
  });

  it('selects several kinds at once, which the old dropdown could not', () => {
    expect(shown({ type: 'snmp_v2c,snmp_v3' })).toEqual(['core-ro', 'Edge v3']);
  });

  it('ANDs the columns', () => {
    expect(shown({ type: 'snmp_v2c', name: term('core') })).toEqual(['core-ro']);
    expect(shown({ type: 'snmp_v3', name: term('core') })).toEqual([]);
  });
});

describe('the sort', () => {
  const values = credentialSortValues<CredentialSummary>();

  it('starts on the try order, ascending (ADR-205 Inc.2)', () => {
    expect(DEFAULT_CREDENTIAL_SORT).toEqual({ by: 'order', dir: 'asc' });
  });

  it('orders by the place in the try order it is handed', () => {
    const place = new Map(rows.map((c, i) => [c.id, rows.length - i]));
    const byOrder = credentialSortValues<CredentialSummary>((id) => place.get(id) ?? 0);
    const asc = sortRows(rows, { by: 'order', dir: 'asc' }, byOrder).map((c) => c.id);
    expect(asc).toEqual(rows.map((c) => c.id).reverse());
  });

  it('orders by usage numerically, not as text', () => {
    // A string sort puts 12 before 3. The usage is a count, so the accessor must return a number.
    const desc = sortRows(rows, { by: 'used_by', dir: 'desc' }, values).map((c) => totalUsage(c));
    expect(desc).toEqual([12, 3, 0]);
  });

  it('orders by everything that uses a credential, not by nodes alone', () => {
    // 🚨 `used_by` counts nodes. Sorted on that field, the Meraki key (0 nodes, 3 organizations)
    // ties with the unused row and lands beside it — in the corner of the table an operator sorts
    // this column to reach when looking for something safe to delete.
    const asc = sortRows(rows, { by: 'used_by', dir: 'asc' }, values).map((c) => c.name);
    expect(asc).toEqual(['Edge v3', 'meraki-org', 'core-ro']);
    expect(totalUsage(cred('x', 'x', 'netbox_token', 1, 2, 4))).toBe(7);
  });

  it('counts a field an older core does not send as zero, not as NaN', () => {
    const old = { id: 'x', name: 'x', kind: 'snmp_v2c', used_by: 4 } as CredentialSummary;
    expect(totalUsage(old)).toBe(4);
    expect(isHeldByIntegration(old)).toBe(false);
  });

  it('starts a new column ascending rather than inheriting the previous direction', () => {
    // Inheriting `desc` from an unrelated column reads as the click not having worked.
    const afterDesc = nextSort({ by: 'name', dir: 'asc' }, 'name');
    expect(afterDesc).toEqual({ by: 'name', dir: 'desc' });
    expect(nextSort(afterDesc, 'used_by')).toEqual({ by: 'used_by', dir: 'asc' });
  });
});

describe('credential kind and usage labels', () => {
  const t = ((key: string, opts?: Record<string, unknown>) =>
    opts && 'count' in opts ? `${key}=${opts.count}` : key) as unknown as TFunction;

  it('labels every kind this build knows', () => {
    expect(kindLabel('snmp_v2c', t)).toBe('cred.kind.snmp_v2c');
    expect(kindLabel('meraki_api', t)).toBe('cred.kind.meraki_api');
  });

  it('shows the raw token for a kind a newer core stored', () => {
    // Honest beats blank: an empty cell reads as a broken row, `snmp_v4` reads as "upgrade me".
    expect(kindLabel('snmp_v4', t)).toBe('snmp_v4');
    expect(kindLabel('', t)).toBe('');
  });

  const usage = (nodes: number, orgs = 0, servers = 0, backups = 0) =>
    cred('x', 'x', 'x', nodes, orgs, servers, backups);

  it('gives "unused" its own phrase rather than counting to zero', () => {
    // Unused is the state an operator looks for when deciding what may be deleted.
    expect(usageLabel(usage(0), t)).toBe('cred.usage.unused');
    expect(usageLabel(usage(1), t)).toBe('cred.usage.count=1');
    expect(usageLabel(usage(12), t)).toBe('cred.usage.count=12');
  });

  it('does not call a credential unused while an integration uses it', () => {
    // 🚨 The defect this replaced: the cell was handed `used_by`, which counts nodes, so a Meraki
    // key three organizations were polled with read "Unused" — the word that means "safe to
    // delete" — on a row whose delete the server refuses.
    expect(usageLabel(usage(0, 3), t)).toBe('cred.usage.merakiOrgs=3');
    expect(usageLabel(usage(0, 0, 1), t)).toBe('cred.usage.netboxServers=1');
    // A Census server holds its token the same way (ADR-286), and the delete is refused alike.
    const census = cred('x', 'x', 'census_token', 0, 0, 0, 0, 2);
    expect(usageLabel(census, t)).toBe('cred.usage.censusServers=2');
    expect(isHeldByIntegration(census)).toBe(true);
    expect(totalUsage(census)).toBe(2);
    // And a cloud-managed organization its token (ADR-299).
    const cloud = cred('x', 'x', 'mist_api', 0, 0, 0, 0, 0, 3);
    expect(usageLabel(cloud, t)).toBe('cred.usage.cloudOrgs=3');
    expect(isHeldByIntegration(cloud)).toBe(true);
    expect(totalUsage(cloud)).toBe(3);
  });

  it('names every non-zero count, nodes first, and leaves the zero ones out', () => {
    expect(usageLabel(usage(2, 3, 1), t)).toBe(
      'cred.usage.count=2 · cred.usage.merakiOrgs=3 · cred.usage.netboxServers=1',
    );
    expect(usageLabel(usage(2, 0, 1), t)).toBe('cred.usage.count=2 · cred.usage.netboxServers=1');
  });

  it('counts the config backups that try a CLI login, and lists them after the nodes (ADR-205 Inc.6)', () => {
    // 🚨 The defect this replaced: a CLI login every backed-up node tried read "Unused".
    expect(usageLabel(usage(0, 0, 0, 4), t)).toBe('cred.usage.configBackups=4');
    expect(usageLabel(usage(2, 0, 1, 4), t)).toBe(
      'cred.usage.count=2 · cred.usage.configBackups=4 · cred.usage.netboxServers=1',
    );
    expect(totalUsage(usage(0, 0, 0, 4))).toBe(4);
    // A backup does not hold a login: the delete takes it out of their orders and is offered.
    expect(isHeldByIntegration(usage(0, 0, 0, 4))).toBe(false);
  });

  it('names what a delete takes the credential away from, or nothing', () => {
    expect(clearedUsageLabel(usage(0), t)).toBeNull();
    expect(clearedUsageLabel(usage(3), t)).toBe('cred.usage.count=3');
    expect(clearedUsageLabel(usage(0, 0, 0, 2), t)).toBe('cred.usage.configBackups=2');
    // An integration is not part of it: it refuses the delete instead.
    expect(clearedUsageLabel(usage(1, 2, 0, 2), t)).toBe('cred.usage.count=1 · cred.usage.configBackups=2');
  });

  it('is held by an integration only when an organization or a server uses it', () => {
    expect(isHeldByIntegration(usage(0, 1))).toBe(true);
    expect(isHeldByIntegration(usage(0, 0, 1))).toBe(true);
    // Nodes do not hold a credential: deleting it clears their binding, and that delete is offered.
    expect(isHeldByIntegration(usage(40))).toBe(false);
    expect(isHeldByIntegration(usage(0))).toBe(false);
  });

  it('names only the integrations in the sentence that says why a delete is refused', () => {
    // The nodes are not the obstacle, so naming them there would send the operator to unbind them.
    expect(integrationUsageLabel(usage(5, 3), t)).toBe('cred.usage.merakiOrgs=3');
    expect(integrationUsageLabel(usage(5, 3, 2), t)).toBe(
      'cred.usage.merakiOrgs=3 · cred.usage.netboxServers=2',
    );
    expect(integrationUsageLabel(usage(5), t)).toBe('');
  });
});

describe('the credential-kind maps are two halves of one thing', () => {
  // The labels live here and the icons live in `CredentialsPage.tsx`, because an icon is a
  // component and this module is loaded by a test in a node environment. Nothing but this makes
  // them agree — a kind added to one and not the other renders with a key for a label, or with the
  // generic key icon, and both look plausible.
  //
  // Read as TEXT rather than imported: importing the page would pull React and every modal it
  // renders into a node-environment test, to check a five-line object literal.
  const src = readFileSync(join(__dirname, 'CredentialsPage.tsx'), 'utf8');

  it('finds the map it is supposed to be reading', () => {
    // Without this, a renamed const makes every assertion below vacuously true.
    expect(src).toContain('const KIND_ICONS: Record<string, ComponentType> = {');
  });

  it('names exactly the same kinds on both sides', () => {
    const block = src.slice(src.indexOf('const KIND_ICONS'));
    const body = block.slice(block.indexOf('{'), block.indexOf('};') + 1);
    const iconKinds = [...body.matchAll(/^\s{2}(\w+):/gm)].map((m) => m[1]).sort();
    expect(iconKinds.length).toBeGreaterThan(3);
    expect(iconKinds).toEqual(Object.keys(CREDENTIAL_KIND_LABEL_KEYS).sort());
  });
});

describe('the tabs of Credentials & secrets (ADR-205 Inc.1)', () => {
  const row = (kind: string) => ({ kind });

  it('counts each tab, and an unknown kind under Other', () => {
    const counts = credentialGroupCounts([
      row('snmp_v2c'),
      row('snmp_v3'),
      row('snmp_v2c'),
      row('api_token'),
      row('meraki_api'),
      row('snmp_v4'),
    ]);
    expect(counts).toEqual({ snmp: 3, http: 1, cli: 0, integration: 1, other: 1 });
  });

  it('draws the Other tab only while a row needs it', () => {
    expect(visibleCredentialGroups({ snmp: 2, http: 0, cli: 0, integration: 0, other: 0 })).toEqual([
      'snmp',
      'http',
      'cli',
      'integration',
    ]);
    expect(visibleCredentialGroups({ snmp: 0, http: 0, cli: 0, integration: 0, other: 1 })).toEqual([
      'snmp',
      'http',
      'cli',
      'integration',
      'other',
    ]);
  });

  it('gives every tab a label and a filter prefix of its own, and an Add title where it can add', () => {
    const prefixes = Object.values(CREDENTIAL_TABLE_PREFIX);
    expect(new Set(prefixes).size).toBe(prefixes.length);
    expect(Object.keys(CREDENTIAL_GROUP_LABEL_KEYS).sort()).toEqual(Object.keys(CREDENTIAL_TABLE_PREFIX).sort());
    expect(Object.keys(CREDENTIAL_ADD_TITLE_KEYS).sort()).toEqual(['cli', 'http', 'snmp']);
  });
});

describe('when a credential can be moved (ADR-205 Inc.2)', () => {
  const order = { by: 'order', dir: 'asc' } as const;

  it('only on the SNMP tab, sorted by the try order ascending, with nothing filtered', () => {
    expect(canReorderCredentials('snmp', order, false)).toBe(true);
    // A config backup with no order of its own tries the CLI logins in this order (ADR-205 Inc.5).
    expect(canReorderCredentials('cli', order, false)).toBe(true);
    expect(canReorderCredentials('cli', order, true)).toBe(false);
    expect(canReorderCredentials('http', order, false)).toBe(false);
    expect(canReorderCredentials('integration', order, false)).toBe(false);
    expect(canReorderCredentials('snmp', { by: 'name', dir: 'asc' }, false)).toBe(false);
    expect(canReorderCredentials('snmp', { by: 'order', dir: 'desc' }, false)).toBe(false);
    expect(canReorderCredentials('snmp', order, true)).toBe(false);
  });
});

describe('the sort a tab applies (ADR-205 Inc.2)', () => {
  const order = { by: 'order', dir: 'asc' } as const;

  // Only the SNMP tab draws the `#` column. Sorted on it elsewhere, the rows come in an order that
  // means nothing for those kinds and no header carries the arrow.
  it('reads the try order as name ascending on a tab without the # column', () => {
    expect(credentialSortIn('snmp', order)).toEqual(order);
    expect(credentialSortIn('cli', order)).toEqual(order);
    for (const g of ['http', 'integration', 'other'] as const) {
      expect(credentialSortIn(g, order)).toEqual({ by: 'name', dir: 'asc' });
      expect(credentialSortIn(g, { by: 'order', dir: 'desc' })).toEqual({ by: 'name', dir: 'asc' });
    }
  });

  it('leaves any other sort alone', () => {
    const byUse = { by: 'used_by', dir: 'desc' } as const;
    expect(credentialSortIn('http', byUse)).toEqual(byUse);
    expect(credentialSortIn('snmp', byUse)).toEqual(byUse);
  });
});
