// SPDX-License-Identifier: AGPL-3.0-only
// Judgement for Settings ▸ Support (ADR-297), kept out of the `.tsx` so tests can run it: what the
// form needs before it can be sent, how far back the logs reach, and what each file is called.

import type {
  DeviceClass,
  DeviceReadEnd,
  DeviceValue,
  GithubFailure,
  NodeDetail,
  ProblemArea,
  SupportConversation,
  SupportFailure,
  SupportFile,
  SupportFileEntry,
  SupportFileRequest,
  SupportNotice,
  SupportSection,
  SupportSendFailure,
  SupportStep,
} from '../types/api';
import { localInputToUnix } from '../lib/format';
import { ApiError } from '../services/api';
import { REPOSITORY } from './aboutLinks';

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

/** What can be asked for. The first two make a file; the others are posted on GitHub by the person
 *  who asks. */
export const SUPPORT_TOPICS = ['problem', 'device', 'feature', 'question'] as const;
export type SupportTopic = (typeof SUPPORT_TOPICS)[number];
export type GithubTopic = Exclude<SupportTopic, SupportKind>;
export const makesFile = (t: SupportTopic | ''): t is SupportKind => t === 'problem' || t === 'device';

/** What can be wrong, and whether it can be wrong with one node only. */
const AREA_ASKS_WHERE: Record<ProblemArea, boolean> = {
  alerts: true,
  values: true,
  discovery: false,
  display: false,
  upgrade: false,
  other: true,
};
export const PROBLEM_AREAS = Object.keys(AREA_ASKS_WHERE) as ProblemArea[];
export const asksWhere = (area: ProblemArea | ''): boolean => area !== '' && AREA_ASKS_WHERE[area];

export interface ProblemDraft {
  area: ProblemArea | '';
  what: string;
  /** `YYYY-MM-DDTHH:MM` in the display zone. */
  since: string;
  /** Unselected until the person chooses. */
  where: 'node' | 'all' | '';
  node: { id: string; name: string } | null;
}

/** Whether every question that decides what is asked next has its answer. */
export const problemRouted = (d: ProblemDraft): boolean =>
  d.area !== '' &&
  (!asksWhere(d.area) || d.where === 'all' || (d.where === 'node' && d.node !== null));

export type ProblemField = 'what' | 'since';

/** The fields still wrong, each with the last part of its `support.problem.error.*` key. */
export function problemErrors(d: ProblemDraft, nowS: number): Partial<Record<ProblemField, string>> {
  const out: Partial<Record<ProblemField, string>> = {};
  const what = d.what.trim();
  if (what === '') out.what = 'whatMissing';
  else if ([...what].length > WHAT_MAX) out.what = 'whatLong';
  const since = localInputToUnix(d.since);
  if (since === null) out.since = 'sinceMissing';
  else if (since > nowS + SKEW_S) out.since = 'sinceFuture';
  return out;
}

/** The moment the logs are asked from: an hour before it started, a week back at most. */
export function logsWantedFrom(since: string, nowS: number): number | null {
  const s = localInputToUnix(since);
  if (s === null || s > nowS + SKEW_S) return null;
  return Math.max(Math.min(s, nowS) - HOUR_S, nowS - LOG_MAX_S);
}

/** Whether an hour before it started is further back than logs are kept. */
export function logsCapped(since: string, nowS: number): boolean {
  const s = localInputToUnix(since);
  return s !== null && s - HOUR_S < nowS - LOG_MAX_S;
}

/** What the browser says about itself. */
export interface Client {
  userAgent: string;
  language: string;
  version: string;
  /** The zone the screen shows times in; the file is dated in it. */
  timeZone: string;
}

const clientBody = (c: Client) => ({
  user_agent: c.userAgent,
  language: c.language,
  web_version: c.version,
  time_zone: c.timeZone,
});

/** The request for a draft with no errors left. */
export function problemRequest(
  d: ProblemDraft,
  client: Client,
): SupportFileRequest | null {
  const since = localInputToUnix(d.since);
  if (since === null || d.area === '') return null;
  return {
    kind: 'problem',
    area: d.area,
    what: d.what.trim(),
    since: new Date(since * 1000).toISOString(),
    node_id: asksWhere(d.area) && d.where === 'node' ? (d.node?.id ?? null) : null,
    client: clientBody(client),
  };
}

/** The two things a file can be made for. */
export const SUPPORT_KINDS = ['problem', 'device'] as const satisfies readonly SupportFile['kind'][];
export type SupportKind = (typeof SUPPORT_KINDS)[number];

/** The values a device request can name. */
export const DEVICE_VALUES = [
  'cpu_percent',
  'memory_percent',
  'temperature',
  'power_supply',
  'fan',
] as const satisfies readonly DeviceValue[];
/** The longest texts core takes, in characters. */
export const NAME_MAX = 100;
export const OTHER_MAX = 1000;

export interface DeviceDraft {
  node: { id: string; name: string } | null;
  /** Yagra knows what the device is, so there is nothing to ask about it. */
  known: boolean;
  deviceClass: DeviceClass | '';
  vendor: string;
  model: string;
  wanted: readonly DeviceValue[];
  other: string;
}

export const EMPTY_DEVICE: DeviceDraft = {
  node: null,
  known: false,
  deviceClass: '',
  vendor: '',
  model: '',
  wanted: [],
  other: '',
};

export type DeviceField = 'class' | 'vendor';

/** The fields still wrong, each with the last part of its `support.device.error.*` key. */
export function deviceErrors(d: DeviceDraft): Partial<Record<DeviceField, string>> {
  const out: Partial<Record<DeviceField, string>> = {};
  if (d.deviceClass === '') out.class = 'classMissing';
  if (d.vendor.trim() === '') out.vendor = 'vendorMissing';
  return out;
}

/** Another node, and so another device: what described the last one goes. */
export const withNode = (d: DeviceDraft, node: DeviceDraft['node']): DeviceDraft => ({
  ...d,
  node,
  known: false,
  deviceClass: '',
  vendor: '',
  model: '',
});

/** Fill in what Yagra knows the chosen node to be, over nothing that was entered meanwhile. */
export function withKnown(
  d: DeviceDraft,
  n: Pick<NodeDetail, 'id' | 'name' | 'device_class' | 'vendor' | 'model'>,
): DeviceDraft {
  if (d.node && d.node.id !== n.id) return d;
  return {
    ...d,
    node: { id: n.id, name: n.name },
    known: d.deviceClass === '' && d.vendor === '' && !!n.device_class && !!n.vendor,
    deviceClass: d.deviceClass || (n.device_class ?? ''),
    vendor: d.vendor || (n.vendor ?? ''),
    model: d.model || (n.model ?? ''),
  };
}

/** The request for a draft with no errors left. */
export function deviceRequest(
  d: DeviceDraft,
  wide: boolean,
  client: Client,
): SupportFileRequest | null {
  if (d.node === null || d.deviceClass === '') return null;
  return {
    kind: 'device',
    node_id: d.node.id,
    device_class: d.deviceClass,
    vendor: d.vendor.trim(),
    model: d.model.trim() || null,
    wanted: DEVICE_VALUES.filter((v) => d.wanted.includes(v)),
    other: d.other.trim() || null,
    wide,
    client: clientBody(client),
  };
}

export const DEVICE_READ_ENDS = [
  'rows',
  'time',
  'silent',
] as const satisfies readonly DeviceReadEnd[];

/** Why core made no file. */
export const SUPPORT_FAILURES = [
  'no_snmp',
  'no_poller',
  'poller_too_old',
  'poller_silent',
  'no_answer',
  'rejected',
  'credentials_unreadable',
  'internal',
] as const satisfies readonly SupportFailure[];

export const SUPPORT_STEPS = [
  'collecting',
  'reading_device',
  'poller_logs',
  'checking',
] as const satisfies readonly SupportStep[];

export const SUPPORT_SECTIONS = [
  'input',
  'node',
  'device',
  'alerts',
  'config_backup',
  'config',
  'yagra',
  'audit',
  'logs',
] as const satisfies readonly SupportSection[];

type SectionHolds = 'namesAndAddresses' | 'nodeNames' | 'userNames' | 'namesMayRemain';

/** What a section says about the network it came from, as the last part of a `support.holds.*` key.
 *  `null` for one that names nothing. */
export const SECTION_HOLDS: Record<SupportSection, SectionHolds | null> = {
  input: null,
  node: 'namesAndAddresses',
  device: 'namesMayRemain',
  alerts: 'nodeNames',
  config_backup: 'nodeNames',
  config: 'namesAndAddresses',
  yagra: null,
  audit: 'userNames',
  logs: 'namesAndAddresses',
};

/** Why a file did not reach the developers. */
export const SEND_FAILURES = [
  'unreachable',
  'daily_limit',
  'full',
  'too_large',
  'refused',
  'internal',
] as const satisfies readonly SupportSendFailure[];
const everySendFailureListed: Exclude<
  SupportSendFailure,
  (typeof SEND_FAILURES)[number]
> extends never
  ? true
  : never = true;
void everySendFailureListed;

/** Why GitHub gave no permission, or took no issue. */
export const GITHUB_FAILURES = [
  'unreachable',
  'denied',
  'expired',
  'refused',
] as const satisfies readonly GithubFailure[];

/** Whether something is going on that ends without this screen: the file is being made or sent, its
 *  issue is being posted, or GitHub is waiting for the person. */
export const isMoving = (f: SupportFile): boolean =>
  f.state === 'making' ||
  f.send?.state === 'sending' ||
  f.issue?.state === 'posting' ||
  f.github?.state === 'waiting';

/** Why a conversation is not known or a message did not arrive: core's error code, and the last part
 *  of its `support.requests.failure.*` key. */
export const TALK_FAILURES = {
  support_unreachable: 'unreachable',
  support_request_not_found: 'gone',
  support_message_limit: 'limit',
  support_refused: 'refused',
  text_holds_secret: 'secret',
} as const;
export type TalkFailure = (typeof TALK_FAILURES)[keyof typeof TALK_FAILURES] | 'internal';

export const talkFailure = (e: unknown): TalkFailure =>
  Object.entries(TALK_FAILURES).find(([c]) => e instanceof ApiError && c === e.code)?.[1] ??
  'internal';

/** Whether `after` holds one more message with these words from here than `before`. */
export function gained(
  before: Pick<SupportConversation, 'messages'> | null,
  after: Pick<SupportConversation, 'messages'>,
  words: string,
): boolean {
  const count = (c: Pick<SupportConversation, 'messages'> | null) =>
    c?.messages.filter((m) => m.sender === 'user' && m.text === words).length ?? 0;
  return count(after) > count(before);
}

/** Whose turn it is. */
export const answered = (c: Pick<SupportConversation, 'messages'>): boolean =>
  c.messages.at(-1)?.sender === 'developer';

/** Whose turn it is. Nobody waits for an answer to a closed request. */
export const wordOf = (c: Pick<SupportConversation, 'messages' | 'state'>): 'answered' | 'waiting' | null =>
  answered(c) ? 'answered' : c.state === 'closed' ? null : 'waiting';

/** How many of the newest messages are shown before the rest folds. */
const NEWEST = 3;

/** The messages newest first, and how many fold. Folding a single one would save no room. */
export function threadOf<M>(said: readonly M[]): { newest: M[]; between: number; rest: M[] } {
  const all = [...said].reverse();
  const over = all.length - NEWEST;
  return { newest: all.slice(0, NEWEST), between: over > 1 ? over : 0, rest: all.slice(NEWEST) };
}

/** The line core adds when a sender published the request, which nobody wrote. */
export const isPosted = (m: { sender: string; text: string }, url?: string | null): boolean =>
  m.sender === 'user' && !!url && m.text === `Published by its sender: ${url}`;

/** Whether an entered address can be sent: nothing, or what core takes for an email address. */
export const addressOk = (s: string): boolean => {
  const a = s.trim();
  return a === '' || (a.length <= 254 && /^[^\s@]+@[^\s@]+$/.test(a));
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
  'request.json': 'request',
  'public.json': 'public',
  'device/identity.json': 'deviceIdentity',
  'device/walk.snmprec': 'deviceWalk',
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

/** Where the code is entered. Written here, not taken from an answer: people sign in there. */
export const GITHUB_DEVICE_URL = 'https://github.com/login/device';

/** Longest title and body core publishes, in characters. */
export const TITLE_MAX = 200;
export const BODY_MAX = 8000;

export interface GithubDraft {
  problem: string;
  proposal: string;
  question: string;
}
export type GithubField = keyof GithubDraft;
export const EMPTY_GITHUB: GithubDraft = { problem: '', proposal: '', question: '' };

/** Which fields each topic asks for. Their names are the ids in `.github/ISSUE_TEMPLATE/`. */
export const GITHUB_FIELDS: Record<GithubTopic, readonly GithubField[]> = {
  feature: ['problem', 'proposal'],
  question: ['question'],
};
const GITHUB_FORM: Record<GithubTopic, { template: string; title: string; label: string }> = {
  feature: { template: 'feature_request.yml', title: '[Feature]: ', label: 'enhancement' },
  question: { template: 'question.yml', title: '[Question]: ', label: 'question' },
};

/** What others asked for or about, the most wanted first. */
export const githubList = (topic: GithubTopic): string =>
  `${REPOSITORY}/issues?${new URLSearchParams({
    q: `is:issue label:${GITHUB_FORM[topic].label} sort:reactions-+1-desc`,
  })}`;

/** GitHub's own form, opened with what was typed already in it. */
export function githubForm(topic: GithubTopic, d: GithubDraft, version: string): string {
  const { template, title } = GITHUB_FORM[topic];
  const fields = Object.fromEntries(GITHUB_FIELDS[topic].map((f) => [f, d[f].trim()]));
  const first = [...Object.values(fields)[0].split('\n')[0]].slice(0, 80).join('');
  return `${REPOSITORY}/issues/new?${new URLSearchParams({
    template,
    title: title + first,
    ...fields,
    ...(topic === 'question' ? { version } : {}),
  })}`;
}

/** Whether GitHub takes the address. Someone who is not signed in is sent through a sign-in address
 *  that carries it encoded once more; measured, that one fails between 6,100 and 7,600 characters
 *  and the text is lost, so it is the tighter limit. */
export const githubFormFits = (url: string): boolean => encodeURIComponent(url).length <= 6000;
