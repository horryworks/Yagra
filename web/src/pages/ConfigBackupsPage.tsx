// SPDX-License-Identifier: AGPL-3.0-only
// Nodes ▸ Config backups (ADR-210 stage 3): every node whose configuration the bundled oxidized
// backs up, and how that is going. The columns come in two groups, the backup's and then the save to
// startup's (ADR-222 Inc.17); when the lockout limits allow the next try is said under the state. A node's own settings are its
// Config tab; this list is where to see at a glance which nodes are backed up and which need
// attention. The state word is `lib/configBackupMarks.ts`, the same one the tree's mark draws.
// Since ADR-224 it also lists the nodes switched off and those that could be, and switches them on
// or off one row at a time or many at once; the rules are `configBackupList.ts`. Since ADR-222
// Inc.11 automatic save is a second switch beside the backup's, per node (`configAutoSave.ts`).

import { useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { api, errMsg } from '../services/api';
import { useCan, useScope } from '../store';
import type { ConfigBackupRow } from '../types/api';
import { Inline, Page, Stack } from '../components/ui/Page';
import { PageHeader } from '../components/ui/PageHeader';
import { ListToolbar } from '../components/ui/ListToolbar';
import { DataTable, type Column } from '../components/ui/DataTable';
import { EmptyState } from '../components/ui/EmptyState';
import { EntityName } from '../components/ui/EntityName';
import { useEntityNames } from '../components/ui/entityNames';
import { FolderCell, TimeCell } from '../components/ui/tableCells';
import { useLoad } from '../lib/useLoad';
import { LoadGate } from '../components/ui/LoadGate';
import { nodeHref } from '../lib/entityHref';
import { columnLabels } from '../lib/listToolbar';
import { folderPaths } from '../lib/nodeTree';
import type { FilterState } from '../lib/columnFilter';
import { useClientFilters } from '../lib/useClientFilters';
import { isCliCredentialKind } from '../lib/credentialKinds';
import { useClientSort } from '../lib/useClientSort';
import { backupStanding, standingLine, standingMark } from '../lib/configBackupMarks';
import { attemptLine, loginLabel } from '../components/NodeDetail/configBackupForm';
import { GIT_REMOTE_PATH, pushLine } from './integrations/gitRemote';
import { formatExactTime, formatTimestamp } from '../lib/format';
import { Button } from '../components/ui/Button';
import { Switch } from '../components/ui/Switch';
import { Segmented } from '../components/ui/Segmented';
import {
  LIST_FILTERS,
  canSwitchOn,
  countsOf,
  defaultFilter,
  fetchTargets,
  loginHolds,
  openingFilter,
  planSwitch,
  rowsIn,
  sharedNextLogin,
  stateOf,
  tryTargets,
  type ListFilter,
} from './configBackupList';
import { configBackupFilters, modelsIn } from './configBackupFilters';
import { ConfigBackupSwitchOnModal } from './ConfigBackupSwitchOnModal';
import { scheduleLine } from './configBackupSchedule';
import { ConfigBackupScheduleModal } from './ConfigBackupScheduleModal';
import { ConfigSwitchModal } from './ConfigSwitchModal';
import { ConfirmDeleteModal } from '../components/ui/ConfirmDeleteModal';
import {
  autoSaveTargets,
  canAutoSave,
  listRefreshMs,
  savePlan,
  saveStanding,
  saveTargets,
} from './configAutoSave';
import { AutoSaveWhen } from './AutoSaveWhen';
import { TryNowModal, type TryNowAsk } from '../components/NodeDetail/TryNowModal';
import { Callout } from '../components/ui/Section';
import { CheckIcon, CloseIcon } from '../components/ui/icons';
import './ConfigBackupsPage.css';

export function ConfigBackupsPage() {
  const { t } = useTranslation('nodes');
  const canCreds = useCan('manage_credentials');
  const { groups } = useEntityNames();
  const [poll, setPoll] = useState(() => listRefreshMs([]));
  const list = useLoad(() => api.listConfigBackups('all'), [], {
    initial: [] as ConfigBackupRow[],
    intervalMs: poll,
    errorFallback: t('config.err.list'),
  });
  useEffect(() => setPoll(listRefreshMs(list.data)), [list.data]);
  const creds = useLoad(() => api.listCredentials(), [], { initial: [], enabled: canCreds });
  // Where the backups go (ADR-210 stage 4). Said only once a destination is set: with none, the
  // backups simply stay on the box, which is not a fault.
  const push = useLoad(() => api.getConfigBackupRemoteStatus(), [], {
    initial: null,
    intervalMs: 60_000,
  });
  const line = push.data?.configured ? pushLine(push.data) : null;
  // When the backups are fetched (ADR-210 stage 6): the daily start and how far a run has got.
  const canConfig = useCan('manage_config');
  // The schedule and both switches are deployment-wide: the server refuses a folder-scoped caller.
  const fleetWide = useScope() === 'All';
  const canSave = useCan('save_device_config') && fleetWide;
  const canSystem = useCan('manage_system') && fleetWide;
  const [mcpTextOpen, setMcpTextOpen] = useState(false);
  // Turning automatic save on is said at the moment it is chosen (ADR-222 Inc.11 decision 19).
  const [autoAsk, setAutoAsk] = useState<string[] | null>(null);
  // The nodes about to be saved now (ADR-222 Inc.15).
  const [saveAsk, setSaveAsk] = useState<string[] | null>(null);
  // The devices about to be tried past the shared limit (ADR-240 decision 18).
  const [tryAsk, setTryAsk] = useState<TryNowAsk | null>(null);
  const [editing, setEditing] = useState(false);
  const schedule = useLoad(() => api.getConfigBackupSchedule(), [], {
    initial: null,
    intervalMs: 30_000,
  });
  const sched = schedule.data ? scheduleLine(schedule.data) : null;
  const names = useMemo(
    () =>
      new Map(creds.data.filter((c) => isCliCredentialKind(c.kind)).map((c) => [c.id, c.name])),
    [creds.data],
  );

  // Switching (ADR-224): off takes ManageConfig, on also ManageCredentials (ADR-210 stage 8), as
  // the Config tab.
  const canOff = canConfig;
  const canOn = canConfig && canCreds;
  // `null` until a person picks one: then the list opens on what is backed up, or on everything
  // while nothing is yet — an empty first view would hide the nodes there are to switch on. A link
  // that narrows the Backup switch picks everything (`openingFilter`).
  const [params] = useSearchParams();
  const [picking, setFilter] = useState<ListFilter | null>(() => openingFilter(params));
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [switching, setSwitching] = useState(false);
  const [switchError, setSwitchError] = useState<string | null>(null);
  const [asking, setAsking] = useState<string[] | null>(null);
  // From every row, not the narrowed ones: typing in a column filter must not move the view.
  const filter: ListFilter = picking ?? defaultFilter(countsOf(list.data));
  const paths = useMemo(() => folderPaths(groups), [groups]);
  const models = useMemo(() => modelsIn(list.data), [list.data]);

  const pickFilter = (next: ListFilter) => {
    setFilter(next);
    setSelected(new Set());
  };
  const reload = list.reload;
  // The list carries every name it shows, so none is asked for again (ADR-292 decision 4).
  const rowNames = useMemo(() => new Map(list.data.map((r) => [r.node_id, r.name])), [list.data]);
  const nodeName = useCallback((id: string) => rowNames.get(id) ?? id, [rowNames]);
  /** Switch `rows`: off at once; on at once when every one has a model and settings, else ask
   *  first for what is missing. */
  const onSwitch = useCallback(
    (rows: readonly ConfigBackupRow[], enabled: boolean) => {
      const plan = planSwitch(rows, enabled);
      if (plan.ids.length === 0) return;
      if (plan.ask) {
        setFilter((p) => p ?? filter);
        setAsking(plan.ids);
        return;
      }
      // Keep the view the operator is working in: the reload changes the counts the unpicked
      // default is worked out from, and the rows still to switch would vanish from under them.
      setFilter((p) => p ?? filter);
      setSwitching(true);
      setSwitchError(null);
      api
        .switchConfigBackups({ node_ids: plan.ids, enabled })
        .then((res) => {
          setSelected(new Set());
          // Their model went away after the list was read: the server left them out.
          if (res.no_model.length > 0) {
            setSwitchError(
              t('config.list.switchOn.skipped', {
                count: res.no_model.length,
                names: res.no_model.map(nodeName).join(', '),
              }),
            );
          }
        })
        .catch((e: unknown) => setSwitchError(errMsg(e, t('config.err.save'))))
        .finally(() => {
          setSwitching(false);
          reload();
        });
    },
    [filter, nodeName, reload, t],
  );

  /** Fetch these now, a few at a time (ADR-222 Inc.14). */
  const onFetch = (ids: string[]) => {
    setFilter((p) => p ?? filter);
    setSwitching(true);
    setSwitchError(null);
    api
      .fetchConfigBackups({ node_ids: ids })
      .then((res) => {
        setSelected(new Set());
        // Their login or poller went away after the list was read.
        if (res.not_ready.length > 0) {
          setSwitchError(
            t('config.list.fetchSkipped', {
              count: res.not_ready.length,
              names: res.not_ready.map(nodeName).join(', '),
            }),
          );
        }
      })
      .catch((e: unknown) => setSwitchError(errMsg(e, t('config.err.fetch'))))
      .finally(() => {
        setSwitching(false);
        reload();
      });
  };

  /** Switch automatic save for `ids`: off at once, on after the confirm. */
  const onAutoSave = useCallback(
    (ids: string[], on: boolean) => {
      if (ids.length === 0) return;
      setFilter((p) => p ?? filter);
      if (on) {
        setAutoAsk(ids);
        return;
      }
      setSwitching(true);
      setSwitchError(null);
      api
        .switchConfigAutoSave({ node_ids: ids, enabled: false })
        .then(() => setSelected(new Set()))
        .catch((e: unknown) => setSwitchError(errMsg(e, t('config.autoSave.err'))))
        .finally(() => {
          setSwitching(false);
          reload();
        });
    },
    [filter, reload, t],
  );

  const columns = useMemo<Column<ConfigBackupRow>[]>(() => {
    const login = (id: string | null | undefined) => {
      const l = loginLabel(id, names, []);
      return l.kind === 'name' ? l.name : '—';
    };
    const pathOf = (r: ConfigBackupRow) => (r.group_id ? (paths.get(r.group_id) ?? []) : []);
    const folderOf = (r: ConfigBackupRow) => pathOf(r).join(' / ');
    const deviceGroup = { key: 'device', label: t('config.list.groups.device') };
    const backupGroup = { key: 'backup', label: t('config.list.groups.backup'), shaded: true };
    const saveGroup = { key: 'save', label: t('config.list.groups.save') };
    const cols: Column<ConfigBackupRow>[] = [
      {
        key: 'node',
        header: t('config.list.cols.node'),
        group: deviceGroup,
        width: '1fr',
        render: (r) => (
          <EntityName name={r.name} id={r.node_id} to={`${nodeHref(r.node_id)}?tab=config`} />
        ),
      },
      {
        key: 'folder',
        header: t('config.list.cols.folder'),
        group: deviceGroup,
        width: '1fr',
        render: (r) => <FolderCell path={pathOf(r)} />,
      },
      {
        key: 'model',
        header: t('config.model'),
        group: deviceGroup,
        width: '120px',
        render: (r) => r.model ?? '—',
      },
      ...(canCreds
        ? [
            {
              key: 'login',
              header: t('config.list.cols.login'),
              group: deviceGroup,
              width: '160px',
              // While one is looked for, the login tried next: "Last backup attempt" names the one before.
              sortValue: (r: ConfigBackupRow) => names.get(r.due_credential_id ?? r.credential_id ?? ''),
              render: (r: ConfigBackupRow) => login(r.due_credential_id ?? r.credential_id),
            },
          ]
        : []),
      {
        key: 'backup',
        header: t('config.switch.label'),
        group: backupGroup,
        groupedHeader: t('config.list.short.backup'),
        width: '90px',
        render: (r) => {
          // A switch is drawn only where this caller can move it (ADR-056).
          const movable = r.enabled ? canOff : canOn && canSwitchOn(r);
          if (!movable) return t(r.enabled ? 'config.switch.on' : 'config.switch.off');
          return (
            <Switch
              checked={r.enabled}
              disabled={switching}
              ariaLabel={t('config.list.switchOne', { name: r.name })}
              onChange={(next) => onSwitch([r], next)}
            />
          );
        },
      },
      {
        key: 'state',
        header: t('config.list.cols.state'),
        group: backupGroup,
        groupedHeader: t('config.list.short.state'),
        width: '250px',
        render: (r) => {
          const state = stateOf(r);
          if (state !== 'on') {
            if (r.model == null) {
              return <Link to={`${nodeHref(r.node_id)}?tab=config`}>{t('config.list.pickModel')}</Link>;
            }
            return <span className="cfgbl-mark cfgbl-mark-busy">{t(`config.list.state.${state}`)}</span>;
          }
          const line = standingLine(r);
          return (
            <span className="yt-time">
              <span className={`cfgbl-mark cfgbl-mark-${standingMark(backupStanding(r))}`}>
                {t(line.key, line.params)}
              </span>
              {r.try_after && (
                <span className="yt-time-rel">
                  {t('config.state.nextTry', { time: formatExactTime(r.try_after) })}
                </span>
              )}
            </span>
          );
        },
      },
      {
        key: 'last',
        header: t('config.list.cols.last'),
        group: backupGroup,
        groupedHeader: t('config.list.short.last'),
        width: '1.4fr',
        sortValue: (r) => {
          if (!r.last) return null;
          const line = attemptLine(r.last);
          return t(line.key, { login: login(line.login) });
        },
        render: (r) => {
          if (!r.last) return '—';
          const line = attemptLine(r.last);
          return t(line.key, { login: login(line.login) });
        },
      },
      {
        key: 'success',
        header: t('config.list.cols.success'),
        group: backupGroup,
        groupedHeader: t('config.list.short.success'),
        width: '170px',
        sortValue: (r) => r.last_success_at,
        render: (r) => (r.last_success_at ? <TimeCell iso={r.last_success_at} /> : '—'),
      },
      {
        key: 'autoSave',
        header: t('config.autoSave.label'),
        group: saveGroup,
        groupedHeader: t('config.list.short.autoSave'),
        width: '96px',
        render: (r) => {
          if (!canAutoSave(r)) return '—';
          if (!canSave) return t(r.auto_save ? 'config.switch.on' : 'config.switch.off');
          return (
            <Switch
              checked={r.auto_save}
              disabled={switching}
              ariaLabel={t('config.autoSave.switchOne', { name: r.name })}
              onChange={(next) => onAutoSave([r.node_id], next)}
            />
          );
        },
      },
      {
        key: 'saveState',
        header: t('config.list.cols.saveState'),
        group: saveGroup,
        groupedHeader: t('config.list.short.saveState'),
        width: '230px',
        render: (r) => {
          const result = saveStanding(r);
          if (!result) return '—';
          return (
            <>
              {result.kind === 'testing' && (
                <span className="cfgbl-mark cfgbl-mark-busy">{t('config.autoSave.is.testing')}</span>
              )}
              {(result.kind === 'login' || result.kind === 'none' || result.kind === 'queued') && (
                <span className="cfgbl-mark cfgbl-mark-busy">{t(`config.autoSave.is.${result.kind}`)}</span>
              )}
              {result.kind === 'busy' && (
                <span className="cfgbl-mark cfgbl-mark-busy">{t('config.saves.state.running')}</span>
              )}
              {result.kind === 'saved' && (
                <span className="cfgbl-mark cfgbl-mark-ok"><CheckIcon className="glyph" /> {t('config.autoSave.is.saved')}</span>
              )}
              {result.kind === 'failed' && (
                <span className="cfgbl-mark cfgbl-mark-trouble">
                  <CloseIcon className="glyph" /> {t(`config.saves.failure.${result.failure}`)}
                </span>
              )}
            </>
          );
        },
      },
      {
        key: 'saved',
        header: t('config.list.cols.saved'),
        group: saveGroup,
        groupedHeader: t('config.list.short.saved'),
        width: '170px',
        sortValue: (r) => r.last_saved_at,
        render: (r) => (r.last_saved_at ? <TimeCell iso={r.last_saved_at} /> : '—'),
      },
    ];
    const filters = configBackupFilters(t, models, folderOf);
    for (const c of cols) c.filter = filters[c.key];
    return cols;
  }, [t, names, paths, models, canCreds, canOff, canOn, canSave, switching, onSwitch, onAutoSave]);
  const filtering = useClientFilters(columns, list.data);
  // The states count what the column filters leave, so "Not set up 12" is what pressing it shows.
  const counts = useMemo(() => countsOf(filtering.shown), [filtering.shown]);
  const inView = useMemo(() => rowsIn(filtering.shown, filter), [filtering.shown, filter]);
  const sorting = useClientSort(columns, inView);
  const shown = sorting.rows;
  /** Narrowing by the Backup switch shows every state: under "Backed up", Off would match nothing. */
  const onFilters = (next: FilterState) => {
    if (next.backup !== filtering.filters.backup) setFilter('all');
    filtering.setFilters(next);
  };
  // Only rows still on screen count as picked: a filter change or a reload drops the rest.
  const picked = useMemo(() => shown.filter((r) => selected.has(r.node_id)), [shown, selected]);

  const onPlan = planSwitch(picked, true);
  const offPlan = planSwitch(picked, false);
  const autoOn = autoSaveTargets(picked, true);
  const autoOff = autoSaveTargets(picked, false);
  const toFetch = fetchTargets(picked);
  const toSave = saveTargets(picked);
  const toTry = canOn && fleetWide ? tryTargets(picked) : [];
  // From every row, not the narrowed ones: a filter must not hide why the rest stand still.
  const holds = useMemo(() => loginHolds(list.data), [list.data]);
  const planOf = (ids: readonly string[]) =>
    savePlan(
      list.data
        .filter((r) => ids.includes(r.node_id))
        .map((r) => ({ ...r, reachable: r.poller === 'ready' })),
    );
  const whatOf = (ids: readonly string[]) =>
    ids.length === 1 ? nodeName(ids[0]) : t('config.autoSave.devices', { count: ids.length });

  return (
    <Page layout="list">
      <PageHeader
        title={t('nav:nodes.configBackups')}
        writePermission="manage_config"
        trail={[{ label: t('nav:sections.nodes') }, { label: t('nav:nodes.configBackups') }]}
      />
      {/* Drawn only with a line in it: an empty box would still take the page's gap. */}
      {(schedule.data || line) && (
        <Stack gap={8}>
          {sched && schedule.data && (
            <p className="cfgbl-sched">
              <span>{t('config.schedule.rule', { time: sched.time, zone: sched.zone, count: sched.count })}</span>
              <span>
                {sched.state.key === 'config.schedule.next' &&
                  t(sched.state.key, { at: formatTimestamp(Date.parse(sched.state.at)) })}
                {sched.state.key === 'config.schedule.running' &&
                  t(sched.state.key, { done: sched.state.done, total: sched.state.total })}
                {sched.state.key === 'config.schedule.runningBare' && t(sched.state.key)}
              </span>
              {canConfig && fleetWide && (
                <Button onClick={() => setEditing(true)} aria-label={t('config.schedule.title')}>
                  {t('config.schedule.change')}
                </Button>
              )}
            </p>
          )}
          {schedule.data && (
            <p className="cfgbl-sched">
              <span>
                {schedule.data.mcp_config_text.enabled
                  ? t('config.mcpText.lineOn')
                  : t('config.mcpText.lineOff')}
              </span>
              {canSystem && (
                <Button onClick={() => setMcpTextOpen(true)} aria-label={t('config.mcpText.title')}>
                  {t('config.mcpText.change')}
                </Button>
              )}
            </p>
          )}
          {line && (
            <p className={`cfgbl-push ${line.key === 'git.push.failed' ? 'bad' : ''}`}>
              <Link to={GIT_REMOTE_PATH}>{t('system:git.name')}</Link>
              {': '}
              {line.key === 'git.push.ok' &&
                t(`system:${line.key}`, { at: formatTimestamp(Date.parse(line.at)), head: line.head })}
              {line.key === 'git.push.failed' &&
                t(`system:${line.key}`, {
                  at: formatTimestamp(Date.parse(line.at)),
                  why: t(`system:git.failure.${line.failure}`),
                })}
              {(line.key === 'git.push.waiting' || line.key === 'git.push.none') &&
                t(`system:${line.key}`)}
            </p>
          )}
        </Stack>
      )}
      {/* The filter and the switches act on the list, so a refused read shows the notice instead
          of them (LoadGate), not above them. */}
      <LoadGate load={list}>
        {holds.map((h) => {
          const name = names.get(h.login);
          const said = {
            count: h.ids.length,
            login: name ?? t('config.list.sharedLogin'),
            failures: h.failures,
            time: formatTimestamp(Date.parse(h.until)),
          };
          return (
            <Callout key={h.login} tone="warning" status className="cfgbl-hold">
              <Inline gap={12} justify="between" align="baseline">
                <span>{t('config.list.hold', said)}</span>
                {canOn && fleetWide && (
                  <Button variant="primary" onClick={() => setTryAsk({ ids: h.ids, login: name ?? null })}>
                    {t('config.tryNow.button')}
                  </Button>
                )}
              </Inline>
            </Callout>
          );
        })}
        <ListToolbar
          list={{ ...filtering, setFilters: onFilters }}
          labels={columnLabels(columns)}
          leading={
          <div className="cfgbl-filter">
            <Segmented
              ariaLabel={t('config.list.filter')}
              options={LIST_FILTERS.map((f) => ({
                value: f,
                label: f === 'all' ? t('config.list.state.all') : `${t(`config.list.state.${f}`)} ${counts[f]}`,
              }))}
              value={filter}
              onChange={(next) => pickFilter(next as ListFilter)}
            />
          </div>
          }
        >
          {picked.length > 0 && (
            <Inline className="cfgbl-bulk">
              <span>{t('config.list.picked', { count: picked.length })}</span>
              {canOn && onPlan.ids.length > 0 && (
                <Button disabled={switching} onClick={() => onSwitch(picked, true)}>
                  {t('config.list.switchOnN', { count: onPlan.ids.length })}
                </Button>
              )}
              {offPlan.ids.length > 0 && (
                <Button disabled={switching} onClick={() => onSwitch(picked, false)}>
                  {t('config.list.switchOffN', { count: offPlan.ids.length })}
                </Button>
              )}
              {canSave && autoOn.length > 0 && (
                <Button disabled={switching} onClick={() => onAutoSave(autoOn, true)}>
                  {t('config.autoSave.onN', { count: autoOn.length })}
                </Button>
              )}
              {canSave && autoOff.length > 0 && (
                <Button disabled={switching} onClick={() => onAutoSave(autoOff, false)}>
                  {t('config.autoSave.offN', { count: autoOff.length })}
                </Button>
              )}
              {canSave && toSave.length > 0 && (
                <Button
                  disabled={switching}
                  onClick={() => {
                    setFilter((p) => p ?? filter);
                    setSaveAsk(toSave);
                  }}
                >
                  {t('config.list.saveN', { count: toSave.length })}
                </Button>
              )}
              {toTry.length > 0 && (
                <Button
                  disabled={switching}
                  onClick={() => {
                    setFilter((p) => p ?? filter);
                    setTryAsk({
                      ids: toTry.map((r) => r.node_id),
                      login: names.get(sharedNextLogin(toTry) ?? '') ?? null,
                    });
                  }}
                >
                  {t('config.tryNow.buttonN', { count: toTry.length })}
                </Button>
              )}
              {/* The one that acts on a device without changing it, and the usual reason to pick rows. */}
              {canConfig && toFetch.length > 0 && (
                <Button variant="primary" disabled={switching} onClick={() => onFetch(toFetch)}>
                  {t('config.list.fetchN', { count: toFetch.length })}
                </Button>
              )}
            </Inline>
          )}
        </ListToolbar>
        {switchError && <p className="form-error">{switchError}</p>}
        <DataTable
          tableId="nodes.configBackups"
          rows={shown}
          columns={sorting.columns}
          sort={sorting.sort}
          onSortChange={sorting.setSort}
          filters={filtering.filters}
          onFiltersChange={onFilters}
          filterCounts={filtering.counts}
          rowKey={(r) => r.node_id}
          selection={
            canOff
              ? {
                  selected,
                  onChange: setSelected,
                  nameOf: (r) => r.name,
                  disabled: switching,
                }
              : undefined
          }
          loading={list.loading}
          empty={
            list.error ?? (
              <EmptyState
                text={filtering.anyFiltered ? t('common:filter.noMatch') : t(`config.list.emptyOf.${filter}`)}
              />
            )
          }
        />
      </LoadGate>
      {autoAsk && (
        <ConfirmDeleteModal
          title={t('config.autoSave.confirmTitle', { what: whatOf(autoAsk) })}
          confirmLabel={t('config.autoSave.confirmLabel')}
          errorFallback={t('config.autoSave.err')}
          onConfirm={() =>
            api.switchConfigAutoSave({ node_ids: autoAsk, enabled: true }).then((r) => {
              // A node core declined (its backup or model changed since the list was read) is
              // said rather than passed off as switched; the reload shows which ones stayed off.
              setSwitchError(r.unsupported.length > 0 ? t('config.autoSave.err') : null);
            })
          }
          onClose={() => setAutoAsk(null)}
          onDone={() => {
            setAutoAsk(null);
            setSelected(new Set());
            reload();
          }}
        >
          <AutoSaveWhen plan={planOf(autoAsk)} names={names} />
          {t('config.autoSave.after')}
        </ConfirmDeleteModal>
      )}
      {saveAsk && (
        <ConfirmDeleteModal
          title={t('config.list.saveTitle', { what: whatOf(saveAsk) })}
          confirmLabel={t('config.list.saveSubmit')}
          errorFallback={t('config.err.saveNow')}
          onConfirm={() =>
            api.saveConfigBackups({ node_ids: saveAsk }).then((r) => {
              // Their login or poller went away after the list was read.
              setSwitchError(
                r.not_ready.length > 0
                  ? t('config.list.fetchSkipped', {
                      count: r.not_ready.length,
                      names: r.not_ready.map(nodeName).join(', '),
                    })
                  : null,
              );
            })
          }
          onClose={() => setSaveAsk(null)}
          onDone={() => {
            setSaveAsk(null);
            setSelected(new Set());
            reload();
          }}
        >
          <AutoSaveWhen plan={planOf(saveAsk)} names={names} />
          {t('config.autoSave.testAfter')}
        </ConfirmDeleteModal>
      )}
      {tryAsk && (
        <TryNowModal
          ask={tryAsk}
          onClose={() => setTryAsk(null)}
          onDone={() => {
            setTryAsk(null);
            setSelected(new Set());
            reload();
          }}
        />
      )}
      {mcpTextOpen && schedule.data && (
        <ConfigSwitchModal
          keys="config.mcpText"
          enabled={schedule.data.mcp_config_text.enabled}
          save={(enabled) => api.putConfigMcpText({ enabled })}
          onClose={() => setMcpTextOpen(false)}
          onSaved={() => {
            setMcpTextOpen(false);
            schedule.reload();
          }}
        />
      )}
      {editing && schedule.data && (
        <ConfigBackupScheduleModal
          schedule={schedule.data}
          onClose={() => setEditing(false)}
          onSaved={() => {
            setEditing(false);
            schedule.reload();
          }}
        />
      )}
      {asking && (
        <ConfigBackupSwitchOnModal
          target={{ kind: 'nodes', ids: asking }}
          onClose={() => setAsking(null)}
          onSaved={() => {
            setAsking(null);
            setSelected(new Set());
            list.reload();
          }}
        />
      )}
    </Page>
  );
}
