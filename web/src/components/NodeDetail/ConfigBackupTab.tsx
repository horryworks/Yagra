// SPDX-License-Identifier: AGPL-3.0-only
// NodeDetail ▸ Config (ADR-210 stages 2 and 3, ADR-240): the node's configuration as the bundled
// oxidized fetches it. A status card at the top says whether the backup works and holds everything
// there is to press: one action that stands out, what goes beside it, the rest behind "more"
// (decision 22). Before it is started the settings are three numbered steps; after, they are one
// line and an editor. The stored versions, the saves to startup and the failed fetches are one
// history, newest first.
//
// The text and the comparison need `manage_config` (the server's `remove_secret` is model by model
// and can miss one), so a Viewer sees the card, the settings line and the history and nothing of
// the text. Switching the backup on hands the logins to the device, so the switch and the settings'
// Save also need `manage_credentials` (ADR-210 stage 8); logins are named only for a caller who may
// list credentials. The judgement - the card, the history, the form - is `configBackupForm.ts`.
//
// "Save to startup now" (ADR-222) is the one control here that writes to the device: it takes
// `save_device_config` (Admin), confirms, and is always on the card, standing out while something is
// unsaved: a Cisco IOS is never marked unsaved here (ADR-222 Inc.16).

import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router-dom';
import { api, ApiError, errMsg } from '../../services/api';
import { useCan, useScope } from '../../store';
import { useLoad } from '../../lib/useLoad';
import { LoadGate } from '../ui/LoadGate';
import { ActionMenu } from '../ui/ActionMenu';
import { Button } from '../ui/Button';
import { IconButton } from '../ui/IconButton';
import { CheckIcon, CloseIcon, MoreIcon } from '../ui/icons';
import { Segmented } from '../ui/Segmented';
import { Field, Select } from '../ui/Field';
import { FieldGroup } from '../ui/FormLayout';
import { EmptyState } from '../ui/EmptyState';
import { Inline, Stack } from '../ui/Page';
import { Callout, Disclosure, SectionHead } from '../ui/Section';
import { Steps } from '../ui/Steps';
import { ScreenLink } from '../ui/ScreenLink';
import { ConfirmDeleteModal } from '../ui/ConfirmDeleteModal';
import { TryNowModal } from './TryNowModal';
import { ConfigLines } from '../ui/ConfigLines';
import { Switch } from '../ui/Switch';
import { AutoSaveWhen } from '../../pages/AutoSaveWhen';
import {
  autoSaveResult,
  savePlan,
  waitingFor,
  canAutoSave,
  lastAutoSave,
  type AutoSaveResult,
} from '../../pages/configAutoSave';
import { formatExactTime, relativeTime } from '../../lib/format';
import { isCliCredentialKind } from '../../lib/credentialKinds';
import {
  SCAN_MODES,
  type ConfigAttemptLog,
  type ConfigBackupView,
  type ConfigDiff,
  type ConfigVersion,
  type NodeConfigRule,
  type NodeDetail,
  type Protocol,
  type ScanMode,
} from '../../types/api';
import {
  HISTORY_FILTERS,
  bodyOf,
  cardOf,
  stopBodyOf,
  historyRows,
  boxMark,
  loginsEmptyText,
  openedFrom,
  openingFormOf,
  namesNextLogin,
  withPicks,
  isDirty,
  isQuietFetchRefusal,
  isSaving,
  lastSuccessAt,
  missingIn,
  saveTriesLogins,
  loginLabel,
  pickedLogins,
  refreshMs,
  saveLine,
  shortOid,
  type CardAction,
  type ConfigBackupForm,
  type HistoryFilter,
  type HistoryRow,
} from './configBackupForm';
import { compareColumns, compareRows } from './compareOutput';
import { AttemptRow, LoginResults } from './ConfigLogins';
import { LoginPicker } from './LoginPicker';
import { triesOf } from './loginPicks';
import './ConfigBackupTab.css';

/** What the viewer under a history row shows: one version's text, a version beside the one before
 *  it, or the startup configuration a save replaced. */
type Shown =
  | { kind: 'text'; oid: string }
  | { kind: 'diff'; from: string; to: string }
  | { kind: 'startup'; save: string };

// Drawn, not typed: a dash, dots, a tick and an exclamation mark each sit at a height of the font's
// own, and only a drawing is centred in the disc.
const CARD_MARK = {
  off: 'M7 12h10',
  busy: 'M6 12h.01M12 12h.01M18 12h.01',
  ok: 'M6 12.5l4 4 8-9',
  fix: 'M12 6v7M12 18h.01',
} as const;

export function ConfigBackupTab({ node }: { node: NodeDetail }) {
  const { t } = useTranslation('nodes');
  const canConfig = useCan('manage_config');
  const canCreds = useCan('manage_credentials');
  // A save and the automatic-save switch both refuse a caller restricted to folders
  // (`require_fleet_wide`), so neither is drawn for one - as on the Config backups list.
  const fleetWide = useScope() === 'All';
  const canSave = useCan('save_device_config') && fleetWide;
  const [confirmSave, setConfirmSave] = useState(false);
  const [confirmAuto, setConfirmAuto] = useState(false);
  const [confirmTest, setConfirmTest] = useState(false);
  const [poll, setPoll] = useState<number | undefined>(undefined);
  const view = useLoad(() => api.getConfigBackup(node.id), [node.id], {
    initial: null as ConfigBackupView | null,
    intervalMs: poll,
    errorFallback: t('config.err.load'),
  });
  useEffect(() => setPoll(refreshMs(view.data)), [view.data]);
  const available = view.data?.available ?? false;
  const enabled = view.data?.enabled ?? false;
  const confirmed = view.data?.login_confirmed ?? false;
  const versions = useLoad(
    () => api.listConfigVersions(node.id),
    [node.id, available, confirmed, view.data?.attempts[0]?.at],
    {
      initial: [] as ConfigVersion[],
      enabled: available,
      errorFallback: t('config.err.versions'),
    },
  );
  // The log of login attempts, a page more at each "Show older" and every page read again when a new
  // attempt lands. Until it answers, the newest few the view carries stand in.
  const [pages, setPages] = useState(1);
  useEffect(() => setPages(1), [node.id]);
  const log = useLoad(
    () => api.listConfigAttempts(node.id, pages),
    [node.id, pages, view.data?.attempts[0]?.at],
    {
      initial: null as ConfigAttemptLog | null,
      enabled: available,
      errorFallback: t('config.err.attempts'),
    },
  );
  // When the next daily run starts. Its failure is not worth a line: the card simply leaves it out.
  const schedule = useLoad(() => api.getConfigBackupSchedule(), [enabled], {
    initial: null,
    enabled: available && enabled,
  });
  // The config rules this node breaks (ADR-301). A failure is not worth a line here: the rules have
  // a screen of their own.
  const broken = useLoad(
    () => api.listNodeConfigRules(node.id).then((r) => r.filter((x) => !x.undecided)),
    [node.id, versions.data],
    { initial: [] as NodeConfigRule[], enabled: available && canConfig },
  );
  // Re-read on a configuration change: the try order below decides what "every CLI login" is sent
  // as, so a login added or moved in Credentials & secrets while this tab is open must reach it.
  const creds = useLoad(() => api.listCredentials(), [], {
    initial: [],
    enabled: canCreds,
    errorFallback: t('config.err.logins'),
    onConfigChange: true,
  });
  const logins = useMemo(() => creds.data.filter((c) => isCliCredentialKind(c.kind)), [creds.data]);
  const names = useMemo(() => new Map(logins.map((c) => [c.id, c.name])), [logins]);
  // Every CLI login in the try order: a form ticking all of them, in this order, is saved as null.
  const tryOrder = useMemo(() => logins.map((c) => c.id), [logins]);

  const [form, setForm] = useState<ConfigBackupForm | null>(null);
  const openedAs = useRef<string | null>(null);
  useEffect(() => {
    if (!view.data) return;
    const from = openedFrom(node.id, view.data);
    if (from === openedAs.current) return;
    openedAs.current = from;
    setForm(openingFormOf(view.data));
    setEditing(false);
  }, [node.id, view.data]);
  const [busy, setBusy] = useState(false);
  // "Try now" is asked first (ADR-240 decision 18).
  const [trying, setTrying] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [shown, setShown] = useState<Shown | null>(null);
  const [filter, setFilter] = useState<HistoryFilter>('changes');
  // The settings of a node already backed up are read as one line until a person edits them.
  const [editing, setEditing] = useState(false);
  const [pickedModel, setPickedModel] = useState('');
  // Which unsaved spell the comparison was opened for: a node saved and then changed again starts
  // a new one, so the panel does not reopen on its own.
  const [diffOpenFor, setDiffOpenFor] = useState<string | null>(null);

  const candidates = view.data?.candidates;
  const loginText = useMemo(
    () => (id: string | null | undefined) => {
      const l = loginLabel(id, names, candidates ?? []);
      if (l.kind === 'name') return l.name;
      if (l.kind === 'index') return t('config.loginIndex', { n: l.index });
      return t('config.loginGone');
    },
    [names, candidates, t],
  );

  /** Run one change, then read the view again whatever happened. `done` runs only if it worked. */
  const act = (work: () => Promise<unknown>, fallback: string, done?: () => void) => {
    setBusy(true);
    setError(null);
    work()
      .then(done)
      .catch((e: unknown) => setError(errMsg(e, fallback)))
      .finally(() => {
        setBusy(false);
        view.reload();
      });
  };
  /** Fetch now. A fetch the limits hold back, or one already out, is not an error: the card says
   *  until when. */
  const fetchQuietly = () =>
    api.fetchConfigNow(node.id).catch((e: unknown) => {
      if (!(e instanceof ApiError && isQuietFetchRefusal(e.status, e.code))) throw e;
    });
  /** The first try of a search, now. While another device's fetch is out it cannot start, and the
   *  search tries it within a minute by itself. */
  const fetchFirst = () =>
    fetchQuietly().catch((e: unknown) => {
      if (!(e instanceof ApiError && e.code === 'config_backup_busy')) throw e;
    });
  /** Switch on with `f` and ask for the first fetch. */
  const start = (f: ConfigBackupForm) =>
    act(async () => {
      await api.putConfigBackup(node.id, bodyOf(f, true, tryOrder));
      await fetchFirst();
    }, t('config.err.save'));
  /** Switch off with the settings as stored: an unsaved edit in the form is not saved by stopping. */
  const stop = () => {
    const stored = view.data;
    if (stored) act(() => api.putConfigBackup(node.id, stopBodyOf(stored)), t('config.err.save'));
  };
  /** Save the settings with nothing edited: after the node's address changed, saving is what says
   *  the logins may go to the new one. */
  const resave = () => {
    if (form) act(() => api.putConfigBackup(node.id, bodyOf(form, enabled, tryOrder)), t('config.err.save'));
  };
  const fetchNow = () => act(fetchQuietly, t('config.err.fetch'));
  const cancelFetch = () => act(() => api.cancelConfigFetch(node.id), t('config.err.cancel'));
  /** Search again with the logins as stored, and try the first one now (ADR-240 decision 16).
   *  Nothing is sent while a fetch is out, read afresh because the view can be 30 s old:
   *  restarting the search then would start a second fetch and record its result against the wrong
   *  login. */
  const searchAgain = async (change?: () => Promise<unknown>) => {
    const current = await api.getConfigBackup(node.id);
    // Refused aloud rather than dropped: with an edit in hand, silence would read as saved.
    if (current.pending) throw new Error('a fetch is out');
    await change?.();
    await api.rescanConfigLogins(node.id);
    await fetchFirst();
  };
  const search = () => act(() => searchAgain(), t('config.err.rescan'));
  const openEditor = () => {
    if (view.data) setForm(openingFormOf(view.data));
    setEditing(true);
  };
  const closeEditor = () => {
    if (view.data) setForm(openingFormOf(view.data));
    setEditing(false);
  };
  /** Save the editor, trying the logins when the button said so (decision 26). */
  const saveEdit = (tries: boolean) => {
    if (!form) return;
    const put = () => api.putConfigBackup(node.id, bodyOf(form, true, tryOrder));
    act(tries ? () => searchAgain(put) : put, t('config.err.save'), () => setEditing(false));
  };

  const v = view.data;
  const vers = versions.data;
  const lastOk = useMemo(() => (v ? lastSuccessAt(v, vers) : null), [v, vers]);
  const card = useMemo(() => (v ? cardOf(v) : null), [v]);
  const more = log.data?.more ?? false;
  const rows = useMemo(
    () => (v ? historyRows(vers, v.saves, log.data?.attempts ?? v.attempts, filter, more) : []),
    [v, vers, log.data, filter, more],
  );
  const protocolText = v?.protocol ? t(`config.protocol.${v.protocol}`) : '';
  const canStart = canConfig && canCreds;

  /** How a login did when it was last tried over a protocol, in its colour. */
  function boxMarkText(id: string, protocol: Protocol): ReactNode {
    const m = v && boxMark(v, id, protocol);
    return m && <span className={`cfgb-tone-${m.tone}`}>{t(m.key)}</span>;
  }

  /** One of the card's actions as a control, or nothing for a caller who may not use it. */
  const cardControl = (action: CardAction, main: boolean): ReactNode => {
    if (!v || !form) return null;
    const button = (label: string, onClick: () => void, allowed: boolean, held = false): ReactNode =>
      allowed ? (
        <Button key={action} variant={main ? 'primary' : 'outline'} onClick={onClick} disabled={busy || held}>
          {label}
        </Button>
      ) : null;
    switch (action) {
      case 'pickModel':
        return canStart ? (
          <span key={action} className="cfgb-fix-model">
            <Select
              id="cfgb-fix-model"
              aria-label={t('config.model')}
              value={pickedModel}
              onChange={(e) => setPickedModel(e.target.value)}
            >
              <option value="">{t('config.modelPick')}</option>
              {v.models.map((m) => (
                <option key={m} value={m}>
                  {m}
                </option>
              ))}
            </Select>
            <Button
              variant="primary"
              disabled={busy || pickedModel === ''}
              onClick={() => start({ ...form, model: pickedModel })}
            >
              {t('config.card.saveAndFetch')}
            </Button>
          </span>
        ) : null;
      case 'addLogin':
        return canCreds ? (
          <Link key={action} className="btn btn-primary" to="/nodes/credentials?tab=cli">
            {t('config.addLogin')}
          </Link>
        ) : null;
      case 'changeLogins':
        return button(t('config.card.changeLogins'), openEditor, canStart);
      case 'settings':
        return button(t('common:actions.edit'), openEditor, canStart);
      case 'resave':
        return button(t('config.card.saveAgain'), resave, canStart);
      case 'pollers':
        return <ScreenLink key={action} to="/settings/pollers" />;
      // Searching hands the logins out again, so it takes what switching on takes.
      case 'search':
        return button(t('config.rescan'), search, canStart);
      case 'tryNow':
        return button(t('config.tryNow.button'), () => setTrying(true), canStart && fleetWide);
      case 'fetch':
        return button(t('config.fetchNow'), fetchNow, canConfig);
      case 'save':
        return isSaving(v)
          ? button(t('config.saves.saving'), () => undefined, canSave, true)
          : button(t('config.saves.button'), () => setConfirmSave(true), canSave);
      case 'cancelFetch':
        return button(t('config.cancelFetch'), cancelFetch, canConfig);
      // Stopping hands nothing out, so it takes what editing the node takes.
      case 'stop':
        return button(t('config.stop'), stop, canConfig);
    }
  };
  /** The actions kept behind "more". A search waits while the editor is open: it would try the
   *  stored logins, not the ones being picked (decision 25). */
  const menuItems = !card
    ? []
    : [
        { key: 'search' as const, label: t('config.rescan'), onSelect: search, allowed: canStart && !editing },
        { key: 'stop' as const, label: t('config.stop'), onSelect: stop, allowed: canConfig },
      ]
        .filter((i) => i.allowed && card.menu.includes(i.key))
        .map(({ key, label, onSelect }) => ({ key, label, onSelect, disabled: busy }));

  // The three groups of settings, drawn as steps before the start and as an editor after it.
  const missing = v && form ? missingIn(form, v) : null;
  const tries = v && form ? saveTriesLogins(form, v, tryOrder) : false;
  const modelField = v && form && (
    <Field label={t('config.model')}>
      <Select
        id="cfgb-model"
        className="cfgb-short"
        value={form.model}
        disabled={busy}
        onChange={(e) => setForm({ ...form, model: e.target.value })}
      >
        <option value="">
          {v.profile_model ? t('config.modelFromProfile', { model: v.profile_model }) : t('config.modelPick')}
        </option>
        {v.models.map((m) => (
          <option key={m} value={m}>
            {m}
          </option>
        ))}
      </Select>
    </Field>
  );
  const loginsField = v && form && (
    // Every login at once is the box over each column (ADR-256 decision 9). A node stored with
    // `null` (every CLI login, the try order) shows every row ticked.
    <div className="cfgb-logins">
      <FieldGroup
        label={t('config.logins')}
        action={
          <Link className="cfgb-add-login" to="/nodes/credentials?tab=cli">
            {t('config.addLogin')}
          </Link>
        }
      >
        <LoginPicker
          options={logins}
          picks={pickedLogins(form, v)}
          onChange={(picks) => setForm(withPicks(form, picks))}
          disabled={busy}
          emptyText={loginsEmptyText(creds, t)}
          mark={boxMarkText}
        />
      </FieldGroup>
    </div>
  );
  const speedField = form && (
    <Field label={t('config.scanMode')}>
      <Select
        id="cfgb-speed"
        className="cfgb-short"
        value={form.scanMode}
        disabled={busy}
        onChange={(e) => setForm({ ...form, scanMode: e.target.value as ScanMode })}
      >
        {SCAN_MODES.map((m) => (
          <option key={m} value={m}>
            {t(`config.scanModes.${m}`)}
          </option>
        ))}
      </Select>
    </Field>
  );
  const missingText = missing && (
    <p className="form-status">{t(missing === 'model' ? 'config.modelPick' : 'config.loginPick')}</p>
  );
  // Beside a button that starts trying: how often a wrong password may reach the device.
  const triesText = v && form && !missing && (
    <p className="form-status cfgb-picked">
      {t('config.tries', { count: triesOf(pickedLogins(form, v)) })}
    </p>
  );

  /** Whether the viewer is open under this row. */
  const opensUnder = (r: HistoryRow): boolean => {
    if (!shown || !canConfig) return false;
    if (r.kind === 'version') {
      return (shown.kind === 'text' && shown.oid === r.oid) || (shown.kind === 'diff' && shown.to === r.oid);
    }
    return r.kind === 'save' && shown.kind === 'startup' && shown.save === r.save.id;
  };

  const historyRow = (r: HistoryRow, i: number): ReactNode => {
    const at = <span className="cfgb-h-at">{r.at ? formatExactTime(r.at) : ''}</span>;
    switch (r.kind) {
      case 'version':
        return (
          <li key={`v:${r.oid}`} className="cfgb-h-row">
            {at}
            <span className="cfgb-h-mark cfgb-h-version" aria-hidden="true" />
            <span className="cfgb-h-what">
              {t(r.prev ? 'config.history.version' : 'config.history.first')}{' '}
              <code className="mono cfgb-h-oid">{shortOid(r.oid)}</code>
            </span>
            <span className="cfgb-h-acts">
              {canConfig && (
                <>
                  <Button onClick={() => setShown({ kind: 'text', oid: r.oid })}>{t('config.view')}</Button>
                  {r.prev && (
                    <Button onClick={() => setShown({ kind: 'diff', from: r.prev ?? '', to: r.oid })}>
                      {t('config.compare')}
                    </Button>
                  )}
                </>
              )}
            </span>
          </li>
        );
      case 'save': {
        const line = saveLine(r.save);
        return (
          <li key={`s:${r.save.id}`} className="cfgb-h-row">
            {at}
            <span className="cfgb-h-mark cfgb-h-save" aria-hidden="true" />
            <span className="cfgb-h-what">
              {t('config.history.save', { who: t(`config.saves.origin.${r.save.origin}`) })}{' '}
              <span className={`cfgb-tone-${line.tone}`}>{t(line.key)}</span>
            </span>
            <span className="cfgb-h-acts">
              {canConfig && r.save.kept_startup && (
                <Button onClick={() => setShown({ kind: 'startup', save: r.save.id })}>
                  {t('config.saves.viewStartup')}
                </Button>
              )}
            </span>
          </li>
        );
      }
      case 'attempt':
        return (
          <AttemptRow key={`a:${r.at}:${i}`} attempt={r.attempt} login={loginText(r.attempt.credential_id)} />
        );
      case 'failed':
        return (
          <li key={`f:${r.at}:${i}`} className="cfgb-h-row">
            {at}
            <span className="cfgb-h-mark cfgb-h-fail" aria-hidden="true" />
            <span className="cfgb-h-what cfgb-tone-bad">
              {t('config.history.failedN', { count: r.count, n: r.open ? `${r.count}+` : r.count })}
            </span>
            <span className="cfgb-h-acts">
              <Button onClick={() => setFilter('logins')}>{t('config.view')}</Button>
            </span>
          </li>
        );
      case 'same':
        return (
          <li key={`n:${r.at}:${i}`} className="cfgb-h-row cfgb-h-same">
            {at}
            <span className="cfgb-h-mark cfgb-h-quiet" aria-hidden="true" />
            <span className="cfgb-h-what">
              {r.count > 1 ? t('config.history.sameN', { count: r.count }) : t('config.result.noChange')}
            </span>
            <span className="cfgb-h-acts" />
          </li>
        );
    }
  };

  return (
    <LoadGate load={view}>
      {view.error && (
        <p className="form-error" role="alert">
          {view.error}
        </p>
      )}
      {v && form && card && (
        <Stack gap={12} className="nd-tabpad">
          {!v.available && <p className="form-status">{t('config.unavailable')}</p>}
          {v.available && (
            <section className={`cfgb-card cfgb-card-${card.kind}`} aria-label={t('config.switch.label')}>
              <span className="cfgb-card-mark" aria-hidden="true">
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor">
                  <path d={CARD_MARK[card.kind]} />
                </svg>
              </span>
              <div className="cfgb-card-text">
                <p className="cfgb-state" role="status">
                  {t(card.line.key, {
                    ...card.line.params,
                    login: loginText(card.line.login),
                    protocol: protocolText,
                  })}
                </p>
                {v.enabled && (
                  <p className="cfgb-facts">
                    {lastOk && <span>{t('config.card.last', { ago: relativeTime(lastOk) })}</span>}
                    {namesNextLogin(v, card.line) && (
                      <span>
                        {t('config.card.nextTry', { login: loginText(v.due_credential_id), protocol: protocolText })}
                      </span>
                    )}
                    {v.wait_reason && (
                      <span>
                        {t(`config.wait.${v.wait_reason}`, {
                          login: loginText(v.due_credential_id),
                          count: v.login_failures ?? 0,
                        })}
                      </span>
                    )}
                    {v.try_after ? (
                      <span>{t('config.state.nextTry', { time: formatExactTime(v.try_after) })}</span>
                    ) : (
                      // A problem the run cannot fix (no model, every login refused) is not
                      // waiting for the next run, so the card does not promise one.
                      (card.kind !== 'fix' || [card.main, ...card.also].includes('fetch')) &&
                      schedule.data?.upcoming_start_at && (
                        <span>{t('config.card.next', { time: formatExactTime(schedule.data.upcoming_start_at) })}</span>
                      )
                    )}
                    {vers.length > 0 && <span>{t('config.card.versions', { count: vers.length })}</span>}
                    {!canSave && canAutoSave(v) && v.auto_save && <span>{t('config.autoSave.factOn')}</span>}
                  </p>
                )}
              </div>
              <div className="cfgb-card-right">
                {/* One thing at a time: while the editor is open its own buttons are the next step.
                    Saving to startup has nothing to do with the logins, so it stays. */}
                {editing
                  ? [card.main, ...card.also].map(
                      (a) => (a === 'cancelFetch' || a === 'save') && cardControl(a, false),
                    )
                  : [card.main && cardControl(card.main, true), ...card.also.map((a) => cardControl(a, false))]}
                <ActionMenu
                  label={t('common:actions.more')}
                  items={menuItems}
                  trigger={(props) => (
                    <IconButton title={t('common:actions.more')} {...props}>
                      <MoreIcon />
                    </IconButton>
                  )}
                />
              </div>
              {canSave && canAutoSave(v) && (
                // A row of its own under the text: the name, the switch, the last result.
                <div className="cfgb-card-auto">
                  <span>{t('config.autoSave.label')}</span>
                  <Switch
                    checked={v.auto_save}
                    disabled={busy}
                    ariaLabel={t('config.autoSave.switchOne', { name: node.name })}
                    onChange={(next) =>
                      next
                        ? setConfirmAuto(true)
                        : act(
                            () => api.switchConfigAutoSave({ node_ids: [node.id], enabled: false }),
                            t('config.autoSave.err'),
                          )
                    }
                  />
                  <AutoSaveResultText
                    result={v.auto_save_testing ? waitingFor(v) : autoSaveResult(lastAutoSave(v.saves))}
                  />
                  {v.auto_save && !v.auto_save_testing && (
                    <Button variant="ghost" onClick={() => setConfirmTest(true)} disabled={busy}>
                      {t('config.autoSave.test')}
                    </Button>
                  )}
                </div>
              )}
            </section>
          )}
          {v.enabled && v.unsaved && (
            <Callout tone="warning">
              <Inline gap={12} align="baseline" className="cfgb-unsaved">
                <span className="cfgb-unsaved-t">
                  {t('config.unsaved.since', { time: formatExactTime(v.unsaved.since) })}
                </span>
                {canConfig && v.unsaved.has_output && (
                  <Button
                    aria-expanded={diffOpenFor === v.unsaved.since}
                    onClick={() => setDiffOpenFor((o) => (o === v.unsaved?.since ? null : (v.unsaved?.since ?? null)))}
                  >
                    {diffOpenFor === v.unsaved.since ? t('config.unsaved.hide') : t('config.unsaved.view')}
                  </Button>
                )}
              </Inline>
            </Callout>
          )}
          {v.enabled && v.unsaved && canConfig && v.unsaved.has_output && diffOpenFor === v.unsaved.since && (
            <UnsavedDiff nodeId={node.id} checkedAt={v.unsaved.checked_at} />
          )}
          {broken.data.length > 0 && (
            <Callout tone="warning">
              {t('configRules.broken')}
              {broken.data.map((r) => (
                <div key={r.id}>
                  <Link to={`/nodes/config-rules?rule=${r.id}`}>{r.name}</Link>
                  {r.lines.length > 0 && <ConfigLines lines={r.lines} mark={r.line} />}
                </div>
              ))}
            </Callout>
          )}
          {error && (
            <p className="form-error" role="alert">
              {error}
            </p>
          )}

          {v.available && !v.enabled && canStart && (
            <Steps className="cfgb-panel cfgb-steps">
              {modelField}
              <>
                {loginsField}
                {speedField}
              </>
              {/* The button comes last and at the left: read top to bottom and press at the end
                  (ADR-240 decision 14), as Discovery's Scan (ADR-244 Inc.2). */}
              <Inline gap={8}>
                <Button variant="primary" onClick={() => start(form)} disabled={busy || missing !== null}>
                  {t('config.start')}
                </Button>
                {missingText || triesText}
              </Inline>
            </Steps>
          )}
          {v.available && v.enabled && !editing && (
            <Stack as="section" gap={8} className="cfgb-panel cfgb-conn">
              <Inline gap={12} align="baseline">
                <h3 className="ui-section-title">{t('config.settings.title')}</h3>
                <span className="cfgb-conn-sum">
                  {[
                    v.model_override ?? v.profile_model ?? t('config.settings.noModel'),
                    v.login_confirmed && v.credential_id
                      ? loginText(v.credential_id)
                      : t(`config.scanModes.${openingFormOf(v).scanMode}`),
                  ].join(' · ')}
                </span>
                {/* Not beside a card button that opens the same editor. */}
                {canStart && card.main !== 'changeLogins' && card.main !== 'settings' && (
                  <Button onClick={openEditor} disabled={busy}>
                    {t('common:actions.edit')}
                  </Button>
                )}
              </Inline>
              {/* While a login is still being looked for, each one says how it did over SSH and
                  over telnet. Once one works that is a thing of the past, so it folds. */}
              {!v.login_confirmed && v.candidates.length > 0 && <LoginResults view={v} nameOf={loginText} />}
              {v.login_confirmed && v.login_results.length > 0 && (
                <Disclosure summary={<span>{t('config.settings.results')}</span>}>
                  <LoginResults view={v} nameOf={loginText} />
                </Disclosure>
              )}
            </Stack>
          )}
          {v.available && v.enabled && editing && canStart && (
            <Stack as="section" gap={12} className="cfgb-panel cfgb-edit">
              <h3 className="ui-section-title">{t('config.settings.edit')}</h3>
              {modelField}
              {loginsField}
              {speedField}
              <Inline gap={8}>
                <Button
                  variant="primary"
                  onClick={() => saveEdit(tries)}
                  // Trying waits for the fetch that is out; the card above offers to cancel it.
                  disabled={busy || missing !== null || !isDirty(form, v, tryOrder) || (tries && v.pending)}
                >
                  {tries ? t('config.saveAndTry') : t('common:actions.save')}
                </Button>
                <Button onClick={closeEditor} disabled={busy}>
                  {t('common:actions.cancel')}
                </Button>
                {missingText || (tries && triesText)}
              </Inline>
            </Stack>
          )}

          {v.available && (v.enabled || vers.length > 0) && (
            <Stack as="section" gap={8} className="cfgb-history">
              <SectionHead
                title={t('config.history.title')}
                actions={
                  <Segmented
                    ariaLabel={t('config.history.title')}
                    options={HISTORY_FILTERS.map((f) => ({ value: f, label: t(`config.history.filter.${f}`) }))}
                    value={filter}
                    onChange={(f) => setFilter(f as HistoryFilter)}
                  />
                }
              />
              {versions.error && (
                <p className="form-error" role="alert">
                  {versions.error}
                </p>
              )}
              {log.error && (
                <p className="form-error" role="alert">
                  {log.error}
                </p>
              )}
              {rows.length === 0 ? (
                <EmptyState text={t('config.noVersions')} />
              ) : (
                <ol className="cfgb-h">
                  {rows.map((r, i) => [
                    historyRow(r, i),
                    shown && opensUnder(r) ? (
                      <li key={`viewer:${i}`} className="cfgb-h-viewer">
                        <ConfigViewer nodeId={node.id} shown={shown} onClose={() => setShown(null)} />
                      </li>
                    ) : null,
                  ])}
                </ol>
              )}
              {more && (
                <Inline>
                  <Button onClick={() => setPages((n) => n + 1)} disabled={log.loading}>
                    {t('config.history.older')}
                  </Button>
                </Inline>
              )}
            </Stack>
          )}
          {confirmSave && (
            <ConfirmDeleteModal
              title={t('config.saves.confirmTitle')}
              confirmLabel={t('config.saves.confirmLabel')}
              errorFallback={t('config.saves.err')}
              onConfirm={() => api.saveConfigNow(node.id)}
              onClose={() => setConfirmSave(false)}
              onDone={() => {
                setConfirmSave(false);
                view.reload();
              }}
            >
              {t('config.saves.confirm', { node: node.name })}
            </ConfirmDeleteModal>
          )}
          {confirmAuto && (
            <ConfirmDeleteModal
              title={t('config.autoSave.confirmTitle', { what: node.name })}
              confirmLabel={t('config.autoSave.confirmLabel')}
              errorFallback={t('config.autoSave.err')}
              onConfirm={() =>
                api.switchConfigAutoSave({ node_ids: [node.id], enabled: true }).then((r) => {
                  // Declined by core (its backup or model changed since this view was read): the
                  // dialog says it could not, rather than closing as if it had.
                  if (r.unsupported.length > 0) throw new Error('not switched');
                })
              }
              onClose={() => setConfirmAuto(false)}
              onDone={() => {
                setConfirmAuto(false);
                view.reload();
              }}
            >
              <AutoSaveWhen plan={savePlan([{ ...v, reachable: v.readiness === 'ready' }])} names={names} />
              {t('config.autoSave.after')}
            </ConfirmDeleteModal>
          )}
          {trying && (
            <TryNowModal
              ask={{ ids: [node.id], login: names.get(v.due_credential_id ?? '') ?? null }}
              after={fetchFirst}
              onClose={() => setTrying(false)}
              onDone={() => {
                setTrying(false);
                view.reload();
              }}
            />
          )}
          {confirmTest && (
            <ConfirmDeleteModal
              title={t('config.autoSave.testTitle', { what: node.name })}
              confirmLabel={t('config.autoSave.test')}
              errorFallback={t('config.autoSave.testErr')}
              onConfirm={() => api.testConfigAutoSave({ node_ids: [node.id] })}
              onClose={() => setConfirmTest(false)}
              onDone={() => {
                setConfirmTest(false);
                view.reload();
              }}
            >
              <AutoSaveWhen plan={savePlan([{ ...v, reachable: v.readiness === 'ready' }])} names={names} />
              {t('config.autoSave.testAfter')}
            </ConfirmDeleteModal>
          )}
        </Stack>
      )}
    </LoadGate>
  );
}

/** How the node's last automatic save went, beside its switch (ADR-222 Inc.11 decision 20). */
function AutoSaveResultText({ result }: { result: AutoSaveResult }) {
  const { t } = useTranslation('nodes');
  switch (result.kind) {
    case 'none':
      return <span className="cfgb-tone-none">{t('config.autoSave.none')}</span>;
    case 'queued':
      return <span className="cfgb-tone-none">{t('config.saves.state.pending')}</span>;
    case 'busy':
      return <span className="cfgb-tone-none">{t('config.saves.state.running')}</span>;
    case 'testing':
    case 'login':
      return <span className="cfgb-tone-none">{t(`config.autoSave.is.${result.kind}`)}</span>;
    case 'saved':
      return (
        <span className="cfgb-tone-ok">
          <CheckIcon className="glyph" /> {t('config.autoSave.saved', { at: formatExactTime(result.at) })}
        </span>
      );
    case 'failed':
      return (
        <span className="cfgb-tone-bad">
          <CloseIcon className="glyph" />{' '}
          {t('config.autoSave.failed', {
            at: formatExactTime(result.at),
            why: t(`config.saves.failure.${result.failure}`),
          })}
        </span>
      );
  }
}

/** One version's text, or two versions side by side, read when it is opened. */
function ConfigViewer({
  nodeId,
  shown,
  onClose,
}: {
  nodeId: string;
  shown: Shown;
  onClose: () => void;
}) {
  const { t } = useTranslation('nodes');
  const key =
    shown.kind === 'text'
      ? shown.oid
      : shown.kind === 'startup'
        ? `startup:${shown.save}`
        : `${shown.from}:${shown.to}`;
  const loaded = useLoad<string | ConfigDiff | null>(
    () =>
      shown.kind === 'text'
        ? api.getConfigVersion(nodeId, shown.oid).then((r) => r.text)
        : shown.kind === 'startup'
          ? api.getConfigSaveStartup(nodeId, shown.save).then((r) => r.text)
          : api.diffConfigVersions(nodeId, shown.from, shown.to),
    [nodeId, key],
    { initial: null, errorFallback: t('config.err.text') },
  );
  const data = loaded.data;
  return (
    <div className="cfgb-viewer">
      <div className="cfgb-viewer-head">
        <span className="mono">
          {shown.kind === 'text'
            ? shortOid(shown.oid)
            : shown.kind === 'startup'
              ? t('config.saves.viewStartup')
              : `${shortOid(shown.from)} → ${shortOid(shown.to)}`}
        </span>
        <Button variant="outline" onClick={onClose}>
          {t('common:actions.close')}
        </Button>
      </div>
      {loaded.error && (
        <p className="form-error" role="alert">
          {loaded.error}
        </p>
      )}
      {typeof data === 'string' && <pre className="cfgb-text mono">{data}</pre>}
      {data && typeof data !== 'string' && (
        <pre className="cfgb-text mono">
          {data.lines.map((l, i) => (
            <div key={i} className={`cfgb-line cfgb-line-${l.kind}`}>
              {l.kind === 'added' ? '+ ' : l.kind === 'removed' ? '- ' : '  '}
              {l.text}
            </div>
          ))}
        </pre>
      )}
    </div>
  );
}

/** How running differed from startup the last time the device compared them, opened right under
 *  the line that says so (ADR-222 Inc.9): the two sides side by side, a changed row marked. Output
 *  in any other shape is shown as it came. Read again when the script compares again. */
function UnsavedDiff({ nodeId, checkedAt }: { nodeId: string; checkedAt: string }) {
  const { t } = useTranslation('nodes');
  const loaded = useLoad(() => api.getConfigUnsaved(nodeId).then((r) => r.text), [nodeId, checkedAt], {
    initial: null as string | null,
    errorFallback: t('config.err.text'),
  });
  const columns = useMemo(() => (loaded.data === null ? null : compareColumns(loaded.data)), [loaded.data]);
  const rows = useMemo(() => (columns ? compareRows(columns) : []), [columns]);
  return (
    <div className="cfgb-udiff">
      {loaded.error && (
        <p className="form-error" role="alert">
          {loaded.error}
        </p>
      )}
      {loaded.data !== null && !columns && <pre className="cfgb-text mono">{loaded.data}</pre>}
      {columns && (
        <div className="cfgb-udiff-grid mono" role="table">
          <div className="cfgb-udiff-head" role="row">
            <span role="columnheader">{t('config.unsaved.running', { n: columns.running.line })}</span>
            <span role="columnheader">{t('config.unsaved.saved', { n: columns.saved.line })}</span>
          </div>
          {rows.map((r, i) => (
            <div key={i} role="row" className={`cfgb-udiff-row${r.differs ? ' cfgb-udiff-differs' : ''}`}>
              <span role="cell" className={r.differs && r.running !== undefined ? 'cfgb-line-added' : ''}>
                {r.running ?? ''}
              </span>
              <span role="cell" className={r.differs && r.saved !== undefined ? 'cfgb-line-removed' : ''}>
                {r.saved ?? ''}
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
