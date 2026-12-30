// SPDX-License-Identifier: AGPL-3.0-only
/** The Credentials table's client-side view: which rows are shown, and in what order.
 *
 *  Client-side filtering is deliberate here — the credential list is bounded by what an operator
 *  typed in, not by fleet size (ui-conventions, "scale-aware lists"), so the whole list is in the
 *  browser and this is the only thing deciding what an operator sees. Which makes it worth testing:
 *  a search that quietly stops matching the id column, or a sort that ignores its direction, is
 *  invisible until someone is hunting for one credential among fifty.
 *
 *  Lives in a `.ts` for the usual reason — Vitest here runs `environment: 'node'` with
 *  `include: ['src/ **\/*.test.ts']`, so inside `CredentialsPage.tsx` this was untestable.
 *
 *  **ADR-053 Inc.5** moved the toolbar's search box and type dropdown into the filter row, and the
 *  row predicate with them (`lib/filterPredicate.ts`). Two things went with `visibleCredentials`:
 *
 *  - The **`'all'` sentinel**. The old type filter used the literal string `'all'` for "no filter",
 *    which meant `kindFilter === 'all'` was a magic value every caller had to know and one wrong
 *    comparison away from filtering for a credential of kind "all". A filter cell's unset value is
 *    `''`, and `buildPredicate` skips an empty column entirely, so there is nothing to compare.
 *  - The **name-or-id search**. It matched both fields in one box, and the filter row cannot say
 *    that honestly — each column filters itself. That is the better control (an operator can now
 *    ask about the id without also matching a *name* containing those characters), and it is why
 *    the Credential ID column gained a filter it never had.
 *
 *  The sort stayed, because the sort was never the problem: `sortRows` from `lib/tableSort.ts` now
 *  applies it, and this module supplies the per-column accessors. */

import type { TFunction } from 'i18next';
import type { ColumnFilterSpec } from '../lib/columnFilter';
import type { SortState, SortValues } from '../lib/tableSort';
import type { CredentialSummary } from '../types/api';
import { CREDENTIAL_GROUPS, credentialGroupOf, type CredentialGroup } from '../lib/credentialKinds';

/** The counts of what uses a credential. `used_by` is **nodes only** — the name predates the
 *  others (ADR-164 Inc.6), and for a Meraki key it is always zero. */
type CredentialUsage = Pick<
  CredentialSummary,
  | 'used_by'
  | 'used_by_meraki_orgs'
  | 'used_by_netbox_servers'
  | 'used_by_census_servers'
  | 'used_by_cloud_orgs'
  | 'used_by_config_backups'
>;

/** The fields this module reads. Generic over the row so the page passes real `CredentialSummary`
 *  values and gets them back unchanged, rather than a re-declared copy of the API shape. */
type CredentialRow = Pick<CredentialSummary, 'id' | 'name' | 'kind'> & CredentialUsage;

/** The try order (ADR-205 Inc.2) by default: the order the server lists the credentials in, which
 *  is the order Discovery starts from — so what the table shows first is what is tried first. */
export const DEFAULT_CREDENTIAL_SORT: SortState = { by: 'order', dir: 'asc' };

/** The columns the credentials table sorts on, derived from the sort values rather than listed again. */
export const CREDENTIAL_SORT_KEYS: readonly string[] = Object.keys(credentialSortValues());

/** Per-column sort accessors. The usage is a number, so it sorts numerically rather than as text —
 *  a string sort would put 10 before 9.
 *
 *  ⚠️ The "Used by" column sorts on everything that uses the credential, not on `used_by` alone:
 *  that field counts nodes, so a Meraki key polling three organizations would sort as unused —
 *  next to the rows an operator sorts this column to find and delete. The key stays `used_by`
 *  because it is the column's key, and with it the `?sort=` value already in people's URLs. */
export function credentialSortValues<T extends CredentialRow>(
  orderOf: (id: string) => number = () => 0,
): SortValues<T> {
  return {
    // The place in the try order, which the page passes in from the list as the server sent it.
    order: (c) => orderOf(c.id),
    name: (c) => c.name,
    used_by: (c) => totalUsage(c),
  };
}

/** The tabs whose rows carry a try order a person sets: SNMP, which Discovery tries in that order
 *  (ADR-205 Inc.2), and CLI, which a config backup with no order of its own tries in that order
 *  (Inc.5). The other tabs try nothing in order. */
export const ORDERED_CREDENTIAL_GROUPS = ['snmp', 'cli'] as const satisfies readonly CredentialGroup[];

/** Whether a tab draws the `#` column and can be put in its try order. */
export function hasTryOrder(group: CredentialGroup): boolean {
  return (ORDERED_CREDENTIAL_GROUPS as readonly CredentialGroup[]).includes(group);
}

/** The sort a tab actually applies. The tabs share one `?sort=`, and only a tab with a try order
 *  draws the `#` column: on the others the try order means nothing, and a sort on a column that is
 *  not drawn shows no arrow anywhere. So there the default, and any `order` sort, reads as name
 *  ascending — the order those tabs opened in before the try order existed. */
export function credentialSortIn(group: CredentialGroup, sort: SortState): SortState {
  return !hasTryOrder(group) && sort.by === 'order' ? { by: 'name', dir: 'asc' } : sort;
}

/** Whether a tab's rows can be dragged into a new order (ADR-205 Inc.2, Inc.5, ADR-255): only a tab
 *  with a try order, and only while the table shows that order whole — sorted on it ascending and
 *  narrowed by nothing. A drop in a list sorted by name, or with rows hidden between two neighbours,
 *  would move a credential somewhere other than where the operator sees it go. */
export function canReorderCredentials(
  group: CredentialGroup,
  sort: SortState,
  filtered: boolean,
): boolean {
  return hasTryOrder(group) && sort.by === 'order' && sort.dir === 'asc' && !filtered;
}

/**
 * The Settings ▸ Credentials filter row, keyed by `Column.key`.
 *
 * `kinds` comes from the **rows**, not from `lib/credentialKinds.ts::CREDENTIAL_KINDS`, and the
 * difference is not cosmetic: that constant is the list an operator may *create*, and it
 * deliberately excludes `meraki_api` (created by the integration, shown read-only). The old
 * dropdown hardcoded three of the five, so `http_auth` and `meraki_api` credentials existed in the
 * table and could not be filtered for at all. Reading the kinds off the rows means every kind that
 * is on screen is selectable, which is the property that actually matters here.
 */
export function credentialFilters(
  t: TFunction,
  kinds: readonly string[],
  kindLabel: (kind: string) => string,
): Record<string, ColumnFilterSpec<CredentialSummary>> {
  return {
    name: {
      kind: 'text',
      modes: ['contains', 'regex'],
      readText: (c) => [c.name],
      containsSemantics: 'substring',
      placeholder: t('cred.cols.name'),
    },
    type: {
      kind: 'enum',
      options: kinds.map((k) => ({ value: k, label: kindLabel(k) })),
      readValue: (c) => c.kind,
      allLabel: t('cred.filter.allTypes'),
      counts: 'client',
    },
    auth: {
      kind: 'enum',
      options: CLI_AUTHS.map((a) => ({ value: a, label: t(CLI_AUTH_LABEL_KEYS[a]) })),
      readValue: cliAuthOf,
      allLabel: t('cred.filter.allAuth'),
      counts: 'client',
    },
    // The id is the handle that appears in a node's config and in an error message, so pasting one
    // has to find its row. Under its own column now rather than folded into the name search.
    id: {
      kind: 'text',
      modes: ['contains'],
      readText: (c) => [c.id],
      containsSemantics: 'substring',
      placeholder: t('cred.cols.credentialId'),
    },
  };
}

/** Who checks a CLI login: an authentication server, whose account every device shares, or each
 *  device by itself (ADR-240 decision 20). */
const CLI_AUTHS = ['server', 'device'] as const;
type CliAuth = (typeof CLI_AUTHS)[number];

const CLI_AUTH_LABEL_KEYS = {
  server: 'cred.auth.server',
  device: 'cred.auth.device',
} as const satisfies Record<CliAuth, string>;

const cliAuthOf = (c: Pick<CredentialSummary, 'server_auth'>): CliAuth =>
  c.server_auth ? 'server' : 'device';

export const cliAuthLabelKey = (c: Pick<CredentialSummary, 'server_auth'>) =>
  CLI_AUTH_LABEL_KEYS[cliAuthOf(c)];

/** The i18n key per credential kind. ⚠️ The **label** half of what used to be one `KIND_META`
 *  map in the page; the icon half stays there, because an icon is a component and this file is
 *  loaded by a test in a node environment. Both halves are keyed by the same strings. */
export const CREDENTIAL_KIND_LABEL_KEYS: Record<string, string> = {
  snmp_v2c: 'cred.kind.snmp_v2c',
  snmp_v3: 'cred.kind.snmp_v3',
  http_auth: 'cred.kind.http_auth',
  api_token: 'cred.kind.api_token',
  cli_login: 'cred.kind.cli_login',
  meraki_api: 'cred.kind.meraki_api',
  netbox_token: 'cred.kind.netbox_token',
  census_token: 'cred.kind.census_token',
  mist_api: 'cred.kind.mist_api',
  git_remote: 'cred.kind.git_remote',
};

/** A credential kind's display label, falling back to the raw token for a kind this build does not
 *  know. A newer core can store a kind this WebUI has never heard of; showing `snmp_v4` is honest,
 *  and showing nothing would make the row look broken. */
export const kindLabel = (kind: string, t: TFunction) => {
  const key = CREDENTIAL_KIND_LABEL_KEYS[kind];
  return key ? t(key) : kind;
};

/** A count as the server sent it, or zero from a core that predates the field. The WebUI and the
 *  core are separate containers and are not always the same version for the length of an upgrade;
 *  `undefined` here would sort a row as `NaN` and total it as "in use". */
function countOf(n: number | undefined): number {
  return n ?? 0;
}

/** Everything that uses a credential: nodes, the config backups that try it, Meraki organizations
 *  and NetBox servers together. What the "Used by" column sorts on, and what decides whether a row
 *  reads as unused. */
export function totalUsage(c: CredentialUsage): number {
  return (
    countOf(c.used_by) +
    countOf(c.used_by_config_backups) +
    countOf(c.used_by_meraki_orgs) +
    countOf(c.used_by_netbox_servers) +
    countOf(c.used_by_census_servers) +
    countOf(c.used_by_cloud_orgs)
  );
}

/** The uses a delete takes the credential away from without refusing: nodes polled with it, and
 *  the config backups that try it (ADR-205 Inc.6), each as its own phrase. */
function clearedUsageParts(c: CredentialUsage, t: TFunction): string[] {
  const parts: string[] = [];
  const nodes = countOf(c.used_by);
  const backups = countOf(c.used_by_config_backups);
  if (nodes > 0) parts.push(t('cred.usage.count', { count: nodes }));
  if (backups > 0) parts.push(t('cred.usage.configBackups', { count: backups }));
  return parts;
}

/** Whether an integration still uses this credential — a Meraki organization is polled with it, or
 *  a NetBox server is read with it.
 *
 *  🚨 Not the same kind of "in use" as a node's. A node's binding is cleared by the delete
 *  (`ON DELETE SET NULL`), so that delete is offered with a warning. These two are `ON DELETE
 *  RESTRICT`: the server answers `409 credential_in_use`, so the page does not offer a delete it
 *  knows will be refused (ADR-056) and says where the credential has to be released instead. */
export function isHeldByIntegration(c: CredentialUsage): boolean {
  return (
    countOf(c.used_by_meraki_orgs) +
      countOf(c.used_by_netbox_servers) +
      countOf(c.used_by_census_servers) +
      countOf(c.used_by_cloud_orgs) >
    0
  );
}

/** The non-zero integration counts, each as its own phrase. */
function integrationUsageParts(c: CredentialUsage, t: TFunction): string[] {
  const parts: string[] = [];
  const orgs = countOf(c.used_by_meraki_orgs);
  const servers = countOf(c.used_by_netbox_servers);
  if (orgs > 0) parts.push(t('cred.usage.merakiOrgs', { count: orgs }));
  if (servers > 0) parts.push(t('cred.usage.netboxServers', { count: servers }));
  const census = countOf(c.used_by_census_servers);
  if (census > 0) parts.push(t('cred.usage.censusServers', { count: census }));
  const cloud = countOf(c.used_by_cloud_orgs);
  if (cloud > 0) parts.push(t('cred.usage.cloudOrgs', { count: cloud }));
  return parts;
}

/** What separates the parts of a usage label. Not translated: it is punctuation between phrases
 *  that are, and the same mark the health bar's tooltip joins its per-state counts with. */
const USAGE_SEPARATOR = ' · ';

/** Only the integrations that hold a credential — the `{{usage}}` of the sentence explaining why
 *  it cannot be deleted. The node count is left out on purpose: nodes do not block a delete, and
 *  naming them there would send the operator to unbind nodes that were never the obstacle. */
export function integrationUsageLabel(c: CredentialUsage, t: TFunction): string {
  return integrationUsageParts(c, t).join(USAGE_SEPARATOR);
}

/** What uses a credential, as the "Used by" cell says it: each non-zero count as its own phrase.
 *  "Unused" is its own phrase rather than "0 nodes", because unused is the state an operator is
 *  looking for when deciding what may be deleted — which is why it has to mean *nothing* uses it,
 *  not merely no node. It takes the row rather than a number so no caller can hand it `used_by`
 *  alone again: that read "Unused" for a Meraki key three organizations were being polled with. */
export function usageLabel(c: CredentialUsage, t: TFunction): string {
  const parts = [...clearedUsageParts(c, t), ...integrationUsageParts(c, t)];
  return parts.length === 0 ? t('cred.usage.unused') : parts.join(USAGE_SEPARATOR);
}

/** The `{{usage}}` of the delete's "they will lose this binding" sentence: what the delete takes the
 *  credential away from, or null when nothing does. Integrations are left out — by the time this
 *  sentence shows, none holds the credential (they refuse the delete instead). */
export function clearedUsageLabel(c: CredentialUsage, t: TFunction): string | null {
  const parts = clearedUsageParts(c, t);
  return parts.length === 0 ? null : parts.join(USAGE_SEPARATOR);
}

/** How many rows each tab holds (ADR-205 Inc.1). */
export function credentialGroupCounts(rows: readonly { kind: string }[]): Record<CredentialGroup, number> {
  const counts: Record<CredentialGroup, number> = { snmp: 0, http: 0, cli: 0, integration: 0, other: 0 };
  for (const r of rows) counts[credentialGroupOf(r.kind)] += 1;
  return counts;
}

/** The tabs to draw: the three fixed ones always, `other` only while a row needs it — a row of a
 *  kind this build does not know must stay reachable, and an empty fourth tab would only puzzle. */
export function visibleCredentialGroups(
  counts: Record<CredentialGroup, number>,
): CredentialGroup[] {
  return CREDENTIAL_GROUPS.filter((g) => g !== 'other' || counts.other > 0);
}

/** Each tab's URL-key prefix (ADR-153 decision 3), keyed by the tab so a new tab cannot be added
 *  without one. The route ledger in `filterSpecRegistry.test.ts` checks they are disjoint. */
export const CREDENTIAL_TABLE_PREFIX: Record<CredentialGroup, string> = {
  snmp: 'snmp.',
  http: 'http.',
  cli: 'cli.',
  integration: 'keys.',
  other: 'other.',
};

/** Each tab's label key. Literal keys in one table so the i18n checks can find every one. */
export const CREDENTIAL_GROUP_LABEL_KEYS: Record<CredentialGroup, string> = {
  snmp: 'cred.tab.snmp',
  http: 'cred.tab.http',
  cli: 'cred.tab.cli',
  integration: 'cred.tab.integration',
  other: 'cred.tab.other',
};

/** The "+ Add" button and dialog title per tab that offers one (`creatableKindsIn` is non-empty). */
export const CREDENTIAL_ADD_TITLE_KEYS: Partial<Record<CredentialGroup, string>> = {
  snmp: 'cred.add.snmpTitle',
  http: 'cred.add.httpTitle',
  cli: 'cred.add.cliTitle',
};
