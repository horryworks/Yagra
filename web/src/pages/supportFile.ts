// SPDX-License-Identifier: AGPL-3.0-only
// Judgement for Settings ▸ Support (ADR-297), kept out of the `.tsx` so tests can run it: what the
// form needs before it can be sent, how far back the logs reach, and what each file is called.

import type {
  SupportFile,
  SupportFileEntry,
  SupportFileRequest,
  SupportNotice,
  SupportSection,
  SupportStep,
} from '../types/api';
import { localInputToUnix } from '../lib/format';

/** Longest description core takes, in characters. */
export const WHAT_MAX = 4000;
/** How often the screen asks how far the file is. */
export const PROGRESS_POLL_MS = 1000;
const HOUR_S = 3600;
/** Core carries a week of logs at most. */
const LOG_MAX_S = 168 * HOUR_S;
/** Core's own allowance for a browser clock that runs ahead. */
const SKEW_S = 5 * 60;

/** Now, in Unix seconds. */
export const nowS = (): number => Math.floor(Date.now() / 1000);
export const isoOf = (s: number): string => new Date(s * 1000).toISOString();

export interface ProblemDraft {
  what: string;
  /** `YYYY-MM-DDTHH:MM` in the display zone. */
  since: string;
  /** Unselected until the person chooses. */
  where: 'node' | 'all' | null;
  node: { id: string; name: string } | null;
}

export type ProblemField = 'what' | 'since' | 'where' | 'node';

/** The fields still wrong, each with the last part of its `support.problem.error.*` key. */
export function problemErrors(d: ProblemDraft, nowS: number): Partial<Record<ProblemField, string>> {
  const out: Partial<Record<ProblemField, string>> = {};
  const what = d.what.trim();
  if (what === '') out.what = 'whatMissing';
  else if ([...what].length > WHAT_MAX) out.what = 'whatLong';
  const since = localInputToUnix(d.since);
  if (since === null) out.since = 'sinceMissing';
  else if (since > nowS + SKEW_S) out.since = 'sinceFuture';
  if (d.where === null) out.where = 'whereMissing';
  else if (d.where === 'node' && d.node === null) out.node = 'nodeMissing';
  return out;
}

/** The moment the logs are asked from: an hour before it started, a week back at most. */
export function logsWantedFrom(since: string, nowS: number): number | null {
  const s = localInputToUnix(since);
  if (s === null || s > nowS + SKEW_S) return null;
  return Math.max(Math.min(s, nowS) - HOUR_S, nowS - LOG_MAX_S);
}

/** The request for a draft with no errors left. */
export function problemRequest(
  d: ProblemDraft,
  client: { userAgent: string; language: string; version: string },
): SupportFileRequest | null {
  const since = localInputToUnix(d.since);
  if (since === null) return null;
  return {
    kind: 'problem',
    what: d.what.trim(),
    since: new Date(since * 1000).toISOString(),
    node_id: d.where === 'node' ? (d.node?.id ?? null) : null,
    client: {
      user_agent: client.userAgent,
      language: client.language,
      web_version: client.version,
    },
  };
}

export const SUPPORT_STEPS = [
  'collecting',
  'poller_logs',
  'checking',
] as const satisfies readonly SupportStep[];

export const SUPPORT_SECTIONS = [
  'input',
  'node',
  'alerts',
  'config_backup',
  'config',
  'yagra',
  'audit',
  'logs',
] as const satisfies readonly SupportSection[];

/** What a section says about the network it came from, as the last part of a `support.holds.*` key.
 *  `null` for one that names nothing. */
export const SECTION_HOLDS: Record<SupportSection, 'namesAndAddresses' | 'nodeNames' | 'userNames' | null> = {
  input: null,
  node: 'namesAndAddresses',
  alerts: 'nodeNames',
  config_backup: 'nodeNames',
  config: 'namesAndAddresses',
  yagra: null,
  audit: 'userNames',
  logs: 'namesAndAddresses',
};

export const SUPPORT_NOTICES = [
  'secret_found',
  'unreadable',
  'poller_silent',
  'logs_unchecked',
  'logs_cut',
  'truncated',
] as const satisfies readonly SupportNotice['kind'][];

/** The archive's fixed paths and the last part of their `support.file.*` key. A path that is not
 *  here - a log file, one a newer core adds - is shown as it is. */
export const FILE_KEYS: Readonly<Record<string, string>> = {
  'report.json': 'report',
  'public.json': 'public',
  'node/identity.json': 'nodeIdentity',
  'node/interfaces.json': 'nodeInterfaces',
  'node/collection.json': 'nodeCollection',
  'node/metrics.json': 'nodeMetrics',
  'node/alerts.json': 'nodeAlerts',
  'alerts/active.json': 'alertsActive',
  'alerts/history.json': 'alertsHistory',
  'alerts/deliveries.json': 'deliveries',
  'alerts/routing.json': 'routing',
  'alerts/maintenance.json': 'maintenance',
  'config-backup/nodes.json': 'backupNodes',
  'config-backup/attempts.json': 'backupAttempts',
  'config/bundle.json': 'configBundle',
  'audit/recent.json': 'auditRecent',
  'provenance.json': 'provenance',
  'env.json': 'env',
  'health/version.json': 'version',
  'health/deployment.json': 'deployment',
  'health/dependencies.json': 'dependencies',
  'health/pollers.json': 'pollers',
  'health/poller_health.json': 'pollLoop',
  'health/pools.json': 'pools',
  'health/monitoring_gaps.json': 'gaps',
  'health/hosts.json': 'hosts',
  'health/upgrade.json': 'upgrade',
  'health/forwarding.json': 'forwarding',
  'health/credentials.json': 'credentials',
  'db/migrations.json': 'dbMigrations',
  'db/tables.json': 'dbTables',
  'db/connections.json': 'dbConnections',
  'metrics/core.prom': 'coreMetrics',
};

export interface SectionRow {
  section: SupportSection;
  bytes: number;
  files: SupportFileEntry[];
}

/** The file's contents, one row per section that has any, in the order the screen shows them. */
export function sectionRows(contents: readonly SupportFileEntry[]): SectionRow[] {
  return SUPPORT_SECTIONS.map((section) => {
    const files = contents.filter((f) => f.section === section);
    return { section, files, bytes: files.reduce((n, f) => n + f.bytes, 0) };
  }).filter((r) => r.files.length > 0);
}

/** Whether the logs start clearly later than asked: they are kept in files of an hour, so less
 *  than one is not a gap. */
export function logsStartLate(file: Pick<SupportFile, 'logs_from'>, wantedS: number | null): boolean {
  if (!file.logs_from || wantedS === null) return false;
  return Date.parse(file.logs_from) / 1000 >= wantedS + HOUR_S;
}

/** The screen, asked about one node (`Settings ▸ Support`). */
export function supportHref(nodeId: string): string {
  return `/settings/support-bundle?node=${encodeURIComponent(nodeId)}`;
}
