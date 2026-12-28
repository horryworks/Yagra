// SPDX-License-Identifier: AGPL-3.0-only
// The judgement behind NodeDetail ▸ Config (ADR-210 stages 2 and 3, ADR-240), out of the `.tsx` so
// a test reaches it: the form's state and the body it sends, the status card at the top and what
// it offers to fix, the one history the three records are merged into, which version a version is
// compared with, whether the tab wears its dot, and how often the tab reads itself again.

import type {
  AttemptOutcome,
  AttemptView,
  BackupInput,
  ConfigBackupView,
  ConfigVersion,
  Protocol,
  SaveRecord,
  ScanMode,
} from '../../types/api';
import { BACKUP_INPUTS, PROTOCOLS, SCAN_MODES } from '../../types/api';
import { lastAutoSave } from '../../pages/configAutoSave';

/** The settings a person edits. `order` is the node's own order of CLI logins, or null for "every
 *  CLI login in the try order"; `model` is '' for "from the profile", because a `<select>` holds
 *  strings. Whether the backup runs is not here: the Start and Stop buttons save it. */
export interface ConfigBackupForm {
  order: string[] | null;
  input: BackupInput;
  model: string;
  scanMode: ScanMode;
}

/** The form a stored configuration opens as. A stored `unknown` input (a newer core wrote it) opens
 *  as the default — Yagra picks SSH or telnet per attempt (ADR-242) — and saving replaces it. */
export function formOf(view: ConfigBackupView): ConfigBackupForm {
  const input = (BACKUP_INPUTS as readonly string[]).includes(view.input)
    ? (view.input as BackupInput)
    : 'ssh_then_telnet';
  // A mode a newer core wrote opens as the most careful one, which is how this core enforces it —
  // saving then never makes the node faster than it was.
  const scanMode = (SCAN_MODES as readonly string[]).includes(view.scan_mode)
    ? (view.scan_mode as ScanMode)
    : 'slow';
  return {
    order: view.login_order ?? null,
    input,
    model: view.model_override ?? '',
    scanMode,
  };
}

/** The "SSH only" box (ADR-242 decision 5): ticked keeps the node off telnet; unticked lets Yagra
 *  move to telnet when SSH does not connect. A node an API client set to telnet only shows unticked
 *  and stays telnet only until the box is ticked. */
export function sshOnly(form: ConfigBackupForm): boolean {
  return form.input === 'ssh';
}

/** The form with the "SSH only" box set. */
export function withSshOnly(form: ConfigBackupForm, on: boolean): ConfigBackupForm {
  if (on) return { ...form, input: 'ssh' };
  return { ...form, input: form.input === 'ssh' ? 'ssh_then_telnet' : form.input };
}

const sameOrder = (a: readonly string[] | null, b: readonly string[] | null): boolean =>
  a === null || b === null ? a === b : a.length === b.length && a.every((id, i) => id === b[i]);

/** The `login_order` a form's order is saved as (ADR-240 decision 15). Every CLI login ticked, in
 *  the try order Credentials & secrets lists them in, is sent as null: the node then follows that
 *  list, a login added or moved there included. Anything else is sent as the ids it names, so a node
 *  limited to some logins is not widened and an order of the node's own is not lost. `tryOrder` is
 *  every CLI login in the try order; while it is unknown (empty) nothing is turned into null. */
export function orderToSend(order: string[] | null, tryOrder: readonly string[]): string[] | null {
  if (order === null) return null;
  return tryOrder.length > 0 && sameOrder(order, tryOrder) ? null : order;
}

/** The `PUT …/config-backup` body for a form. `tryOrder` is every CLI login in the try order. */
export function bodyOf(
  form: ConfigBackupForm,
  enabled: boolean,
  tryOrder: readonly string[],
): {
  enabled: boolean;
  login_order: string[] | null;
  input: BackupInput;
  model_override: string | null;
  scan_mode: ScanMode;
} {
  return {
    enabled,
    login_order: orderToSend(form.order, tryOrder),
    input: form.input,
    model_override: form.model === '' ? null : form.model,
    scan_mode: form.scanMode,
  };
}

/** The body that switches a node off with its settings exactly as stored. The order is sent as
 *  stored, never through `orderToSend`: a stored copy of the whole try order becomes null only when
 *  a person saves it (ADR-240 decision 15), not as a side effect of stopping. */
export function stopBodyOf(view: ConfigBackupView): ReturnType<typeof bodyOf> {
  return { ...bodyOf(formOf(view), false, []), login_order: view.login_order ?? null };
}

/** Whether saving the form would change what is stored, so Save means something. The order is
 *  compared as it would be sent: a node stored with a copy of the whole try order is dirty, because
 *  saving turns that copy into null, and ticking every login of a node stored as null is not. */
export function isDirty(form: ConfigBackupForm, view: ConfigBackupView, tryOrder: readonly string[]): boolean {
  const stored = formOf(view);
  return (
    !sameOrder(orderToSend(form.order, tryOrder), stored.order) ||
    form.input !== stored.input ||
    form.model !== stored.model ||
    form.scanMode !== stored.scanMode
  );
}

/** The logins the picker shows ticked, in order: the form's own order, or every candidate. */
export function pickedLogins(form: ConfigBackupForm, view: ConfigBackupView): string[] {
  return form.order ?? view.candidates;
}

/** The form the tab opens with. A node switched off that never had its own order opens with no
 *  login ticked: starting it tries only the logins a person picked (ADR-240 Inc.2 decision 9).
 *  "Every CLI login" stays one press away (the picker's select-all row), and is sent as `null`
 *  when the rows are in the try order (`orderToSend`). */
export function openingFormOf(view: ConfigBackupView): ConfigBackupForm {
  const form = formOf(view);
  return !view.enabled && form.order === null ? { ...form, order: [] } : form;
}

/** What the form was opened from. The tab reads itself again while something is pending; only when
 *  this differs is there a stored setting to open the form on again, and an edit in progress is
 *  otherwise kept. */
export function openedFrom(nodeId: string, view: ConfigBackupView): string {
  return JSON.stringify([nodeId, view.enabled, openingFormOf(view)]);
}

/** The line the login picker shows while it lists nothing: still reading, the read failed, or there
 *  really is no CLI login. Without it a failed or slow read looked like an empty store, and the
 *  Start or Switch on button it disables gave no reason. */
export function loginsEmptyText(
  load: { loading: boolean; error: string | null },
  t: (key: string) => string,
): string {
  if (load.loading) return t('common:loading');
  return load.error ?? t('config.noLogins');
}

/** What still has to be picked before the form can be saved or started: a model when the profile
 *  names none, then at least one login. Null when nothing is missing (ADR-240 decision 24). */
export function missingIn(form: ConfigBackupForm, view: ConfigBackupView): 'model' | 'login' | null {
  if (form.model === '' && !view.profile_model) return 'model';
  return pickedLogins(form, view).length === 0 ? 'login' : null;
}

/** Whether saving the form also tries the logins (ADR-240 decision 26): core starts the search over
 *  whenever the stored order changes, and a node whose every login failed is only waiting for a
 *  change to be tried again. Anything else is saved and keeps the login that works. */
export function saveTriesLogins(
  form: ConfigBackupForm,
  view: ConfigBackupView,
  tryOrder: readonly string[],
): boolean {
  return view.exhausted || !sameOrder(orderToSend(form.order, tryOrder), view.login_order ?? null);
}

/** What a login shows at the right of its row (ADR-240 decisions 10 and 19): being tried, how its
 *  last try ended since the search last started over, waiting its turn, or not tried. Null while the
 *  backup is off and for a login the node does not try. */
export function loginMark(view: ConfigBackupView, id: string): Line | null {
  if (!view.enabled || !view.candidates.includes(id)) return null;
  if (id === view.credential_id && view.pending) return { key: 'config.loginMark.trying', tone: 'busy' };
  // One result per protocol: the newest, unless it says nothing about the login and another does.
  const results = view.login_results
    .filter((a) => a.credential_id === id)
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  const last = results.find((a) => MARK_TONE[a.outcome] !== 'none') ?? results[0];
  if (last) return attemptMark(last);
  const searching = !view.login_confirmed && !view.exhausted;
  return { key: searching ? 'config.loginMark.waiting' : 'config.loginMark.untried', tone: 'none' };
}

/** How one attempt ended, in the word its colour goes with. */
export const attemptMark = (a: AttemptView): Line => ({
  key: `config.loginMark.${a.outcome}`,
  tone: MARK_TONE[a.outcome],
});

/** The protocols a node may be reached over, a column each (ADR-242 decision 10). */
export function protocolsTried(input: ConfigBackupView['input']): readonly Protocol[] {
  return input === 'ssh' || input === 'telnet' ? [input] : PROTOCOLS;
}

/** What a login shows under one protocol. Only the protocol the search is on now has logins waiting
 *  their turn: whether the other one is used at all depends on how this one ends. */
export function protocolMark(view: ConfigBackupView, id: string, protocol: Protocol): Line {
  const now = view.protocol === protocol;
  if (now && view.pending && id === view.credential_id) return { key: 'config.loginMark.trying', tone: 'busy' };
  const last = view.login_results.find((a) => a.credential_id === id && a.input === protocol);
  if (last) return attemptMark(last);
  const waits = now && !view.login_confirmed && !view.exhausted;
  return { key: waits ? 'config.loginMark.waiting' : 'config.loginMark.untried', tone: 'none' };
}

/** What the card says about SSH or telnet: the one in use, or the one the next try goes over, which
 *  is named with its login so it does not read as how the last try failed (ADR-242 decision 10).
 *  Null where the card's own line says it, and where nothing will be tried. */
export function protocolFact(view: ConfigBackupView, line: Line): 'inUse' | 'next' | null {
  if (!view.protocol || view.exhausted) return null;
  if (view.login_confirmed || view.pending) return 'inUse';
  return view.due_credential_id && line.key !== 'config.card.nextLogin' ? 'next' : null;
}

/** A device that did not answer, or a fetch cut short, says nothing against the login. */
const MARK_TONE: Record<AttemptOutcome, Line['tone']> = {
  success: 'ok',
  auth_failed: 'bad',
  other: 'bad',
  unknown: 'bad',
  lost: 'none',
  unreachable: 'none',
  cancelled: 'none',
};

/** How a login is named on this screen: its name when the caller may list credentials, otherwise
 *  its place in the node's order ("Login 2"), or "a deleted login" for one no longer there. */
export type LoginLabel =
  | { kind: 'name'; name: string }
  | { kind: 'index'; index: number }
  | { kind: 'gone' };

export function loginLabel(
  id: string | null | undefined,
  names: ReadonlyMap<string, string>,
  candidates: readonly string[],
): LoginLabel {
  if (!id) return { kind: 'gone' };
  const name = names.get(id);
  if (name !== undefined) return { kind: 'name', name };
  const i = candidates.indexOf(id);
  return i >= 0 ? { kind: 'index', index: i + 1 } : { kind: 'gone' };
}

/** The colour a line is drawn in. */
export type LineTone = 'ok' | 'bad' | 'busy' | 'none';

/** One sentence: an i18n key under `nodes:`, the login it names (if any), its parameters. */
export interface Line {
  key: string;
  login?: string | null;
  params?: Record<string, number>;
  tone: LineTone;
}

/** The sentence one attempt is shown as. A success says whether it stored a new version. */
export function attemptLine(a: AttemptView): Line {
  if (a.outcome === 'success') {
    const key =
      a.new_version === true
        ? 'config.result.newVersion'
        : a.new_version === false
          ? 'config.result.noChange'
          : 'config.outcome.success';
    return { key, tone: 'ok' };
  }
  return {
    key: `config.outcome.${a.outcome}`,
    login: a.credential_id,
    // Neither a silent device nor a cancelled fetch says anything is wrong with the login.
    tone: a.outcome === 'unreachable' || a.outcome === 'cancelled' ? 'none' : 'bad',
  };
}

/** A save still waiting for its fetch, or running. */
export const saveOpen = (s: SaveRecord): boolean => s.state === 'pending' || s.state === 'running';

/** The sentence one save is shown as (ADR-222). A failure names why. */
export function saveLine(s: SaveRecord): Line {
  switch (s.state) {
    case 'saved':
      return { key: 'config.saves.state.saved', tone: 'ok' };
    case 'failed':
      return { key: `config.saves.failure.${s.failure ?? 'other'}`, tone: 'bad' };
    case 'pending':
    case 'running':
      return { key: `config.saves.state.${s.state}`, tone: 'busy' };
  }
}

/** Whether the save button is offered: the node is backed up with a login that works and its
 *  model can be saved. While a save is out it stays and `isSaving` holds it. */
export function canOfferSave(view: ConfigBackupView): boolean {
  return (
    view.available &&
    view.enabled &&
    view.save_supported &&
    view.login_confirmed &&
    view.readiness === 'ready'
  );
}

/** Whether a save is waiting or running: its button stays, and cannot be pressed. */
export const isSaving = (view: ConfigBackupView): boolean => view.saves.some(saveOpen);

/** Where the backup stands, as the one line under the buttons. */
export function stateLine(view: ConfigBackupView): Line {
  if (!view.enabled) return { key: 'config.readiness.off', tone: 'none' };
  if (view.readiness !== 'ready') return { key: `config.readiness.${view.readiness}`, tone: 'bad' };
  if (view.pending) {
    if (view.login_confirmed) {
      return { key: 'config.state.fetching', login: view.credential_id, tone: 'busy' };
    }
    const n = view.credential_id ? view.candidates.indexOf(view.credential_id) + 1 : 0;
    return {
      key: 'config.state.trying',
      login: view.credential_id,
      params: { n: Math.max(n, 1), total: view.candidates.length },
      tone: 'busy',
    };
  }
  if (view.exhausted) {
    // Given up on because the device stopped answering, not because every login was refused. Telnet
    // that does not connect right after SSH failed the last login is a closed port, not silence; a
    // fetch that never reported back counts as a failed login there, as core counts it.
    const [last, before] = view.attempts;
    const telnetClosed =
      last?.input === 'telnet' &&
      before?.input === 'ssh' &&
      (MARK_TONE[before.outcome] === 'bad' || before.outcome === 'lost');
    const gaveUp = last?.outcome === 'unreachable' && !telnetClosed;
    return { key: gaveUp ? 'config.state.gaveUp' : 'config.state.exhausted', tone: 'bad' };
  }
  const last = view.attempts[0];
  if (last) return attemptLine(last);
  return { key: 'config.state.waiting', tone: 'none' };
}

/** How often the tab reads itself again: fast while a fetch is out, slowly while a login is still
 *  being looked for (the leader moves the rotation on every minute), not at all once settled. */
export function refreshMs(view: ConfigBackupView | null): number | undefined {
  if (!view?.enabled) return undefined;
  if (view.pending || view.saves.some(saveOpen)) return 3_000;
  if (view.auto_save_testing) return 10_000;
  if (!view.login_confirmed && !view.exhausted) return 30_000;
  return undefined;
}

/** A version id as the list shows it. */
export const shortOid = (oid: string): string => oid.slice(0, 8);

/** The version stored just before `oid` — what "Compare" compares it with — or null for the oldest.
 *  The list is newest first, as oxidized gives it. */
export function previousOf(versions: readonly ConfigVersion[], oid: string): string | null {
  const i = versions.findIndex((v) => v.oid === oid);
  return i >= 0 && i + 1 < versions.length ? versions[i + 1].oid : null;
}

/** Whether a refused "fetch now" is nothing to report: a fetch is already out for this node, or the
 *  node has nothing to fetch with — the state line already says which. Another node's fetch holding
 *  this one back (`config_backup_busy`) is reported, with the server's sentence. The lockout limits
 *  never refuse it: a press tries at once (ADR-210 stage 3 decision 25). */
export function isQuietFetchRefusal(status: number, code: string): boolean {
  return status === 409 && (code === 'config_backup_pending' || code === 'config_backup_not_ready');
}

/** What the status card at the top of the tab is (ADR-240 decision 1). */
export type CardKind = 'off' | 'busy' | 'ok' | 'fix';

/** Everything the card can offer to do (ADR-240 decision 22). `search` starts the login search
 *  again; `resave` saves the settings as they are; `changeLogins` and `settings` both open the
 *  editor and differ in what the button says. */
export type CardAction =
  | 'pickModel'
  | 'addLogin'
  | 'changeLogins'
  | 'settings'
  | 'resave'
  | 'pollers'
  | 'search'
  | 'tryNow'
  | 'fetch'
  | 'save'
  | 'cancelFetch'
  | 'stop';

/** What the card says and offers: one action that stands out, the ones beside it, and the rest
 *  behind the "more" button. No action is offered in two of the three. */
export interface Card {
  kind: CardKind;
  line: Line;
  main: CardAction | null;
  also: CardAction[];
  menu: CardAction[];
}

/** The fix each reason the node is not fetched points at. Keyed by every readiness so a new one
 *  cannot compile without an answer; `ready` and `off` never reach it. */
const READINESS_FIX: Record<ConfigBackupView['readiness'], CardAction | null> = {
  ready: null,
  off: null,
  no_model: 'pickModel',
  no_credential: 'addLogin',
  unknown_input: 'settings',
  address_changed: 'resave',
  no_poller: 'pollers',
  poller_too_old: 'pollers',
  relay_refused: 'pollers',
};

/** When the node was last fetched: core's answer, read from every attempt. A core older than that
 *  field leaves it out, and then the newest successful attempt, or the newest stored version, says.
 *  `null` when none does. */
export function lastSuccessAt(view: ConfigBackupView, versions: readonly ConfigVersion[]): string | null {
  const ok = view.attempts.find((a) => a.outcome === 'success');
  return view.last_success_at ?? ok?.at ?? versions[0]?.stored_at ?? null;
}

/** Where the node stands, and the way out of it. */
function verdictOf(view: ConfigBackupView): Omit<Card, 'menu'> {
  if (!view.enabled) return { kind: 'off', line: { key: 'config.card.off', tone: 'none' }, main: null, also: [] };
  if (view.readiness !== 'ready') {
    return { kind: 'fix', line: stateLine(view), main: READINESS_FIX[view.readiness], also: [] };
  }
  if (view.pending) return { kind: 'busy', line: stateLine(view), main: null, also: ['cancelFetch'] };
  if (view.exhausted) {
    const line = stateLine(view);
    // A device that went quiet says nothing against its logins, so only a new search is offered.
    return line.key === 'config.state.gaveUp'
      ? { kind: 'fix', line, main: 'search', also: [] }
      : { kind: 'fix', line, main: 'changeLogins', also: ['search'] };
  }
  // The next login is held back until a time, which a person may skip (decision 18).
  const held = !view.login_confirmed && !!view.try_after && !!view.due_credential_id;
  if (view.stale) {
    // A working login is fetched again; a search that has gone on this long is started again.
    const line: Line = { key: 'config.card.stale', tone: 'bad' };
    if (view.login_confirmed) return { kind: 'fix', line, main: 'fetch', also: [] };
    // While a login is still to be tried the search stays in the menu: it starts over from SSH, and
    // the telnet tries about to be made would be lost (ADR-242 decision 10).
    if (held) return { kind: 'fix', line, main: 'tryNow', also: [] };
    return { kind: 'fix', line, main: view.due_credential_id ? null : 'search', also: [] };
  }
  if (!view.login_confirmed) {
    const main = held ? 'tryNow' : null;
    // Between two tries the card names the login that is next (ADR-240 decision 17).
    const next = view.due_credential_id ? view.candidates.indexOf(view.due_credential_id) + 1 : 0;
    if (next > 0) {
      const params = { n: next, total: view.candidates.length };
      const line: Line = { key: 'config.card.nextLogin', login: view.due_credential_id, params, tone: 'busy' };
      return { kind: 'busy', line, main, also: [] };
    }
    const n = view.credential_id ? view.candidates.indexOf(view.credential_id) + 1 : 0;
    const line: Line =
      n > 0
        ? { key: 'config.card.searchingN', params: { n, total: view.candidates.length }, tone: 'busy' }
        : { key: 'config.card.searching', tone: 'busy' };
    return { kind: 'busy', line, main, also: [] };
  }
  // The backup works but Yagra's own save of the device did not (ADR-222 Inc.11 decision 20). It is
  // tried again after the next fetch; saving by hand is the way out until then.
  if (autoSaveFailed(view)) {
    return { kind: 'fix', line: { key: 'config.card.autoSaveFailed', tone: 'bad' }, main: null, also: ['fetch'] };
  }
  return { kind: 'ok', line: { key: 'config.card.ok', tone: 'ok' }, main: null, also: ['fetch'] };
}

const autoSaveFailed = (view: ConfigBackupView): boolean =>
  view.auto_save && lastAutoSave(view.saves)?.state === 'failed';

/** The status card for a node. Whether it is stale is core's verdict (`view.stale`), the one that
 *  opens its "config backup not fetched" alert, so the card, the tab's dot and the alert agree -
 *  a node still looking for a login included.
 *
 *  Saving to startup is always on the card, for a device never read as unsaved too (ADR-222 Inc.16);
 *  it stands out while something is unsaved or Yagra's own save failed (ADR-240 decision 27).
 *  Turning the backup off is always in the menu. */
export function cardOf(view: ConfigBackupView): Card {
  const { kind, line, main, also } = verdictOf(view);
  const urgent = !isSaving(view) && (!!view.unsaved || autoSaveFailed(view));
  const shown: Pick<Card, 'main' | 'also'> = !canOfferSave(view)
    ? { main, also }
    : main === null && urgent
      ? { main: 'save', also }
      : { main, also: [...also, 'save'] };
  const menu: CardAction[] = [];
  // Never while a fetch is out: a search started then would file its result under the wrong login.
  const canSearch = view.enabled && view.readiness === 'ready' && !view.pending;
  if (canSearch && main !== 'search' && !also.includes('search')) menu.push('search');
  if (view.enabled) menu.push('stop');
  return { kind, line, ...shown, menu };
}

/** Whether the Config tab wears the attention dot (decision 5): the card asks for a fix, or the
 *  running configuration is unsaved. */
export function needsAttention(view: ConfigBackupView | null): boolean {
  if (!view?.available || !view.enabled) return false;
  return cardOf(view).kind === 'fix' || !!view.unsaved;
}

/** Which rows the history shows: what changed (failures included), every login tried, or both. */
export const HISTORY_FILTERS = ['changes', 'logins', 'all'] as const;
export type HistoryFilter = (typeof HISTORY_FILTERS)[number];

/** One row of the history (decision 4). Under `changes` a fetch that stored a new version is its
 *  version's row, and each run of unchanged fetches or of failed ones is folded into one row
 *  (ADR-242 decision 10). `open`: older failures of the run have not been read yet. */
export type HistoryRow =
  | { kind: 'version'; at: string | null; oid: string; prev: string | null }
  | { kind: 'save'; at: string; save: SaveRecord }
  | { kind: 'attempt'; at: string; attempt: AttemptView }
  | { kind: 'same'; at: string | null; count: number }
  | { kind: 'failed'; at: string; count: number; open: boolean };

const timeOf = (at: string | null): number => (at === null ? Number.NEGATIVE_INFINITY : Date.parse(at));

/** The stored versions, the saves and the attempts as one list, newest first. A version whose time
 *  could not be read sorts after everything timed and keeps its place among the others. `more` says
 *  older attempts exist than the ones given. */
export function historyRows(
  versions: readonly ConfigVersion[],
  saves: readonly SaveRecord[],
  attempts: readonly AttemptView[],
  filter: HistoryFilter,
  more = false,
): HistoryRow[] {
  if (filter === 'logins') return attempts.map((a) => ({ kind: 'attempt', at: a.at, attempt: a }));
  const rows: HistoryRow[] = [
    ...versions.map(
      (v): HistoryRow => ({ kind: 'version', at: v.stored_at ?? null, oid: v.oid, prev: previousOf(versions, v.oid) }),
    ),
    ...saves.map((s): HistoryRow => ({ kind: 'save', at: s.requested_at, save: s })),
    ...attempts.flatMap((a): HistoryRow[] => {
      if (filter === 'all' || a.outcome !== 'success') return [{ kind: 'attempt', at: a.at, attempt: a }];
      // A new version is already its version's row.
      return a.new_version === true ? [] : [{ kind: 'same', at: a.at, count: 1 }];
    }),
  ];
  const sorted = rows
    .map((r, i) => ({ r, i }))
    .sort((x, y) => timeOf(y.r.at) - timeOf(x.r.at) || x.i - y.i)
    .map((x) => x.r);
  if (filter === 'all') return sorted;
  const folded: HistoryRow[] = [];
  for (const r of sorted) {
    const last = folded.at(-1);
    if (r.kind === 'same' && last?.kind === 'same') last.count += 1;
    else if (r.kind === 'attempt' && r.attempt.outcome !== 'cancelled') {
      const open = more && r.attempt === attempts.at(-1);
      if (last?.kind === 'failed') Object.assign(last, { count: last.count + 1, open });
      else if (last?.kind === 'attempt' && last.attempt.outcome !== 'cancelled') {
        folded[folded.length - 1] = { kind: 'failed', at: last.at, count: 2, open };
      } else folded.push(r);
    } else folded.push(r.kind === 'same' ? { ...r } : r);
  }
  return folded;
}
