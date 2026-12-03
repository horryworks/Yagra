// SPDX-License-Identifier: AGPL-3.0-only
// Reports (Dashboard ▸ Reports). Three tabs: Saved reports (generated runs, live over SSE),
// Templates (reusable report definitions), and Schedules (preset cadences). Reports are a shared
// resource — everyone views, only admins create/edit/run/delete (the write controls are hidden for
// non-admins; the server enforces it too).

import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { PageHeader } from '../components/ui/PageHeader';
import { Inline, Page } from '../components/ui/Page';
import { ClippedText } from '../components/ui/ClippedText';
import { Tabs } from '../components/ui/Tabs';
import { Button } from '../components/ui/Button';
import { Badge } from '../components/ui/Badge';
import { ConfirmDeleteModal } from '../components/ui/ConfirmDeleteModal';
import { DataTable, type Column } from '../components/ui/DataTable';
import { EmptyState } from '../components/ui/EmptyState';
import { ListToolbar } from '../components/ui/ListToolbar';
import { useClientFilters } from '../lib/useClientFilters';
import { useClientSort } from '../lib/useClientSort';
import { useEnumParam } from '../lib/useEnumParam';
import {
  definitionFilters,
  REPORT_TABLE_PREFIX,
  REPORT_TABS,
  reportScheduleFilters,
  savedRunFilters,
  type ReportTab,
} from './reportListFilters';
import { usePolled } from '../dashboard/usePolled';
import { api, errMsg } from '../services/api';
import { subscribeReportRuns } from '../services/sse';
import { useCan } from '../store';
import { formatTimestamp } from '../lib/format';
import type {
  ReportDefinition,
  ReportRun,
  ReportSchedule,
  ReportSectionDef,
  ReportSpec,
} from '../types/api';
import { useReportRunsStore } from './store';
import { cadenceLabel } from '../lib/cadence';
import { RUN_STATUS } from './runStatus';
import { DELIVERY_BADGE } from './scheduleDays';
import { runFromSearch, searchWithoutRun } from './runLink';
import { ReportBuilder } from './ReportBuilder';
import { ReportViewer } from './ReportViewer';
import { ScheduleModal } from './ScheduleModal';
import { useStableOrder } from '../lib/stableOrder';
import './reports.css';

const NO_SCHEDULES: ReportSchedule[] = [];

/** Status chip for a run (live progress while generating). Read from the registry rather than a
 *  switch, so a state added to the backend cannot fall through to "failed" — see `runStatus.ts`. */
function RunStatus({ run }: { run: ReportRun }) {
  const { t } = useTranslation('reports');
  const spec = RUN_STATUS[run.state];
  return (
    <Badge tone={spec.tone}>
      {spec.showsPct ? t(spec.labelKey, { pct: run.pct }) : t(spec.labelKey)}
    </Badge>
  );
}

/** What became of sending a run: a badge, and why when not everything took it (ADR-279). */
function RunDelivery({ run }: { run: ReportRun }) {
  const { t } = useTranslation('reports');
  if (!run.delivery_state) return <span className="muted">—</span>;
  const spec = DELIVERY_BADGE[run.delivery_state];
  return (
    <Inline gap={6}>
      <Badge tone={spec.tone}>{t(spec.labelKey)}</Badge>
      {run.delivery_error && <ClippedText text={run.delivery_error} />}
    </Inline>
  );
}

export function ReportsPage() {
  const { t } = useTranslation('reports');
  // Every action below writes: definitions, schedules, run-now and deleting a run are all
  // ManageConfig at the edge (`api/reports.rs`).
  const canConfig = useCan('manage_config');
  // The tab is `?tab=` (ADR-153), so a reload reopens the tab the operator was on.
  const [tab, setTab] = useEnumParam('tab', REPORT_TABS, 'saved');

  // Saved runs: seed from the API, keep live over SSE.
  const runs = useReportRunsStore((s) => s.runs);
  const runsLoaded = useReportRunsStore((s) => s.loaded);
  const setRuns = useReportRunsStore((s) => s.setRuns);
  const upsertRun = useReportRunsStore((s) => s.upsertRun);
  const removeRun = useReportRunsStore((s) => s.removeRun);
  const runsFailed = useReportRunsStore((s) => s.loadFailed);
  const setRunsFailed = useReportRunsStore((s) => s.setLoadFailed);
  // 🚨 The failure is recorded. It was swallowed, and `loaded` is set by `setRuns` alone — so one
  // failed seed left Saved reports on "Loading…" for as long as the page stayed open, with no
  // error and nothing to press.
  const seedRuns = useCallback(() => {
    setRunsFailed(false);
    api
      .listReportRuns(100)
      .then(setRuns)
      .catch(() => setRunsFailed(true));
  }, [setRuns, setRunsFailed]);
  useEffect(() => {
    seedRuns();
    // Re-seed on a resync — nothing is replayed after a reconnect (ADR-019 Inc.1).
    return subscribeReportRuns((run) => upsertRun(run), undefined, seedRuns);
  }, [seedRuns, upsertRun]);

  // Catalog + definitions + schedules. Manual reload bumps refetch immediately after a mutation.
  const sections = usePolled(() => api.listReportSections(), [], 300_000);
  const [defsReload, setDefsReload] = useState(0);
  const defs = usePolled(() => api.listReportDefinitions(), [defsReload], 30_000);
  const [schedReload, setSchedReload] = useState(0);
  const scheds = usePolled(() => api.listReportSchedules(), [schedReload], 30_000);

  const reloadDefs = () => setDefsReload((n) => n + 1);
  const reloadScheds = () => setSchedReload((n) => n + 1);

  // Modal targets: a definition (or 'new') for the builder; a run id for the viewer; a schedule
  // (or 'new') for the schedule editor.
  const [builderFor, setBuilderFor] = useState<ReportDefinition | 'new' | null>(null);
  // A sent report's link opens its run here (`?run=`, ADR-279).
  const [viewerRunId, setViewerRunId] = useState<string | null>(() =>
    runFromSearch(window.location.search),
  );
  const [scheduleFor, setScheduleFor] = useState<ReportSchedule | 'new' | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [runError, setRunError] = useState<string | null>(null);
  // Destructive-action consent via the shared ConfirmDeleteModal — a failed delete keeps the
  // dialog open and shows the message rather than closing silently.
  const [confirm, setConfirm] = useState<{ text: string; run: () => Promise<void> } | null>(null);
  // All three tabs filter in the browser. Templates and schedules because they are bounded by what
  // an admin authored rather than by fleet size (ui-conventions); saved runs because the store
  // behind it is SSE-fed and would undo a filtered fetch on the next progress frame — the reason is
  // written out in `reportListFilters.ts`, beside the predicate it explains.

  const catalog: ReportSectionDef[] = sections.data ?? [];
  const definitions: ReportDefinition[] = defs.data ?? [];
  // The server lists the next run first, so a save — and every run, which the 30-second poll then
  // reads — moves a schedule. The re-read keeps the order on screen; switching tabs takes it
  // afresh (ADR-216).
  const schedules: ReportSchedule[] = useStableOrder(scheds.data ?? NO_SCHEDULES, (s) => s.id, tab);
  // A first read that failed has no answer yet, and "none yet" is an answer. `usePolled` keeps
  // the last good data and asks again on its interval, so this only covers the gap before the
  // first success — which is exactly when these tabs told an operator to create what they had.
  const defsUnread = defs.data === null ? defs.error : null;
  const schedsUnread = scheds.data === null ? (scheds.error ?? defsUnread) : defsUnread;

  async function runNow(def: ReportDefinition) {
    setBusy(def.id);
    setRunError(null);
    try {
      const run = await api.runReport(def.id);
      upsertRun(run);
      setTab('saved');
    } catch (e: unknown) {
      // Said here. The comment used to promise "surfaced by the next list refresh" — but a POST
      // that failed created no run, so there was never a row for a refresh to surface, and the
      // button simply went back to "Run now" as if the click had not registered.
      setRunError(errMsg(e, t('defs.err.runFailed')));
    } finally {
      setBusy(null);
    }
  }

  function deleteDefinition(def: ReportDefinition) {
    setConfirm({
      text: t('confirm.deleteTemplate', { name: def.name }),
      run: async () => {
        await api.deleteReportDefinition(def.id);
        reloadDefs();
      },
    });
  }

  function deleteRun(run: ReportRun) {
    setConfirm({
      text: t('confirm.deleteRun', { name: run.name }),
      run: async () => {
        await api.deleteReportRun(run.id);
        removeRun(run.id);
      },
    });
  }

  /** Close the viewer, and drop a sent report's `?run=` so a reload does not reopen it. */
  function closeViewer() {
    setViewerRunId(null);
    const { pathname, search, hash } = window.location;
    const rest = searchWithoutRun(search);
    if (rest !== search) window.history.replaceState(window.history.state, '', `${pathname}${rest}${hash}`);
  }

  async function sendNow(s: ReportSchedule) {
    setBusy(s.id);
    setRunError(null);
    try {
      const run = await api.sendReportSchedule(s.id);
      upsertRun(run);
      setTab('saved');
    } catch (e: unknown) {
      setRunError(errMsg(e, t('scheds.err.sendFailed')));
    } finally {
      setBusy(null);
    }
  }

  function deleteSchedule(s: ReportSchedule) {
    setConfirm({
      text: t('confirm.deleteSchedule', { name: s.definition_name }),
      run: async () => {
        await api.deleteReportSchedule(s.id);
        reloadScheds();
      },
    });
  }

  // ── Column sets ──
  const runSpecs = savedRunFilters(t);
  const runColumns: Column<ReportRun>[] = [
    { key: 'name', header: t('runs.cols.report'), width: '1.6fr', render: (r) => <ClippedText text={r.name} /> },
    { key: 'status', header: t('runs.cols.status'), width: '160px', render: (r) => <RunStatus run={r} /> },
    {
      key: 'trigger',
      header: t('runs.cols.trigger'),
      width: '110px',
      render: (r) => <span className="muted">{t(`trigger.${r.trigger}`)}</span>,
    },
    {
      key: 'delivery',
      header: t('runs.cols.delivery'),
      width: '1fr',
      render: (r) => <RunDelivery run={r} />,
    },
    {
      key: 'when',
      header: t('runs.cols.generated'),
      width: '1fr',
      render: (r) => <span className="muted">{formatTimestamp(r.created_ms)}</span>,
    },
    {
      key: 'actions',
      header: '',
      width: '160px',
      align: 'right',
      render: (r) => (
        <div className="rp-actions" onClick={(e) => e.stopPropagation()}>
          <Button variant="ghost" onClick={() => setViewerRunId(r.id)}>
            {t('runs.view')}
          </Button>
          {canConfig && (
            <Button variant="ghost" onClick={() => deleteRun(r)}>
              {t('common:actions.delete')}
            </Button>
          )}
        </div>
      ),
    },
  ];
  for (const c of runColumns) c.filter = runSpecs[c.key];

  const defSpecs = definitionFilters(t);
  const defColumns: Column<ReportDefinition>[] = [
    { key: 'name', header: t('defs.cols.template'), width: '1.6fr', render: (d) => <ClippedText text={d.name} /> },
    {
      key: 'sections',
      header: t('defs.cols.sections'),
      width: '110px',
      // `spec` is opaque JSON to the backend, hence `unknown` on the wire; this is the WebUI's
      // reading of the document it owns.
      render: (d) => (
        <span className="muted">{(d.spec as ReportSpec | null)?.sections?.length ?? 0}</span>
      ),
    },
    {
      key: 'updated',
      header: t('defs.cols.updated'),
      width: '1fr',
      render: (d) => <span className="muted">{formatTimestamp(d.updated_ms)}</span>,
    },
    {
      key: 'actions',
      header: '',
      width: '260px',
      align: 'right',
      render: (d) => (
        <div className="rp-actions">
          {canConfig && (
            <Button variant="primary" disabled={busy === d.id} onClick={() => runNow(d)}>
              {busy === d.id ? t('defs.running') : t('defs.runNow')}
            </Button>
          )}
          {canConfig && (
            <Button variant="ghost" onClick={() => setBuilderFor(d)}>
              {t('common:actions.edit')}
            </Button>
          )}
          {canConfig && (
            <Button variant="ghost" onClick={() => deleteDefinition(d)}>
              {t('common:actions.delete')}
            </Button>
          )}
        </div>
      ),
    },
  ];
  for (const c of defColumns) c.filter = defSpecs[c.key];

  const schedSpecs = reportScheduleFilters(t);
  const schedColumns: Column<ReportSchedule>[] = [
    { key: 'name', header: t('scheds.cols.report'), width: '1.4fr', render: (s) => <ClippedText text={s.definition_name} /> },
    {
      key: 'cadence',
      header: t('scheds.cols.cadence'),
      width: '1.4fr',
      render: (s) => cadenceLabel(t, s),
    },
    {
      key: 'next',
      header: t('scheds.cols.nextRun'),
      width: '1fr',
      render: (s) => <span className="muted">{formatTimestamp(s.next_run_ms)}</span>,
    },
    {
      key: 'enabled',
      header: t('scheds.cols.state'),
      width: '110px',
      render: (s) =>
        s.enabled ? (
          <Badge tone="up">{t('scheds.enabled')}</Badge>
        ) : (
          <Badge tone="neutral">{t('scheds.paused')}</Badge>
        ),
    },
    {
      key: 'actions',
      header: '',
      width: '280px',
      align: 'right',
      render: (s) =>
        canConfig ? (
          <div className="rp-actions">
            {s.channel_ids.length > 0 && (
              <Button variant="ghost" disabled={busy === s.id} onClick={() => sendNow(s)}>
                {busy === s.id ? t('scheds.sending') : t('scheds.sendNow')}
              </Button>
            )}
            <Button variant="ghost" onClick={() => setScheduleFor(s)}>
              {t('common:actions.edit')}
            </Button>
            <Button variant="ghost" onClick={() => deleteSchedule(s)}>
              {t('common:actions.delete')}
            </Button>
          </div>
        ) : (
          <span className="muted">—</span>
        ),
    },
  ];
  for (const c of schedColumns) c.filter = schedSpecs[c.key];

  // Three tables on one route, so each carries its tab's name as a URL-key prefix (ADR-153).
  const runF = useClientFilters(runColumns, runs, { prefix: REPORT_TABLE_PREFIX.saved });
  const defF = useClientFilters(defColumns, definitions, { prefix: REPORT_TABLE_PREFIX.templates });
  const schedF = useClientFilters(schedColumns, schedules, { prefix: REPORT_TABLE_PREFIX.schedules });
  const runS = useClientSort(runColumns, runF.shown, { prefix: REPORT_TABLE_PREFIX.saved });
  const defS = useClientSort(defColumns, defF.shown, { prefix: REPORT_TABLE_PREFIX.templates });
  const schedS = useClientSort(schedColumns, schedF.shown, { prefix: REPORT_TABLE_PREFIX.schedules });

  const tabs: { key: ReportTab; label: string; count: number }[] = [
    { key: 'saved', label: t('tabs.saved'), count: runs.length },
    { key: 'templates', label: t('tabs.templates'), count: definitions.length },
    { key: 'schedules', label: t('tabs.schedules'), count: schedules.length },
  ];

  return (
    <Page layout="list">
      <PageHeader
        title={t('nav:dashboard.reports')}
        writePermission="manage_config"
        trail={[{ label: t('nav:sections.dashboard') }, { label: t('nav:dashboard.reports') }]}
      />

      <Tabs tabs={tabs} active={tab} onChange={setTab} />

      {runError && (
        <p className="form-error" role="alert">
          {runError}
        </p>
      )}

      {tab === 'saved' && (
        <>
          {runsFailed && (
            <p className="form-error" role="alert">
              {t('runs.loadFailed')}{' '}
              <Button onClick={seedRuns}>{t('common:actions.retry')}</Button>
            </p>
          )}
          <ListToolbar
            list={runF}
            labels={{
              name: t('runs.cols.report'),
              status: t('runs.cols.status'),
              trigger: t('runs.cols.trigger'),
              delivery: t('runs.cols.delivery'),
              when: t('runs.cols.generated'),
            }}
            count={{
              shown: runF.shown.length,
              total: runs.length,
              noun: (n) => t('noun.savedReport', { count: n }),
            }}
          />
          <DataTable
            tableId="reports.runs"
            rows={runS.rows}
            columns={runS.columns}
            sort={runS.sort}
            onSortChange={runS.setSort}
            filters={runF.filters}
            onFiltersChange={runF.setFilters}
            filterCounts={runF.counts}
            rowKey={(r) => r.id}
            onRowClick={(r) => setViewerRunId(r.id)}
            empty={
              runsFailed
                ? t('runs.loadFailed')
                : runF.anyFiltered
                  ? t('common:filter.noMatch')
                  : t('runs.empty')
            }
            loading={!runsLoaded && !runsFailed}
          />
        </>
      )}

      {tab === 'templates' && (
        <>
          <ListToolbar
            list={defF}
            labels={{ name: t('defs.cols.template'), updated: t('defs.cols.updated') }}
            count={{
              shown: defF.shown.length,
              total: definitions.length,
              noun: (n) => t('common:noun.template', { count: n }),
            }}
          >
            {canConfig && (
              <Button variant="primary" onClick={() => setBuilderFor('new')}>
                {t('defs.newReport')}
              </Button>
            )}
          </ListToolbar>
          <DataTable
            tableId="reports.definitions"
            rows={defS.rows}
            columns={defS.columns}
            sort={defS.sort}
            onSortChange={defS.setSort}
            filters={defF.filters}
            onFiltersChange={defF.setFilters}
            filterCounts={defF.counts}
            rowKey={(d) => d.id}
            empty={
              defsUnread
                ? defsUnread
                : defF.anyFiltered
                  ? t('common:filter.noMatch')
                  : canConfig
                  ? (
                      <EmptyState
                        text={t('defs.empty')}
                        action={
                          <Button type="button" onClick={() => setBuilderFor('new')}>
                            {t('defs.newReport')}
                          </Button>
                        }
                      />
                    )
                  : t('defs.empty')
            }
            loading={defs.loading && definitions.length === 0}
          />
        </>
      )}

      {tab === 'schedules' && (
        <>
          <ListToolbar
            list={schedF}
            labels={{
              name: t('scheds.cols.report'),
              next: t('scheds.cols.nextRun'),
              enabled: t('scheds.cols.state'),
            }}
            count={{
              shown: schedF.shown.length,
              total: schedules.length,
              noun: (n) => t('noun.schedule', { count: n }),
            }}
          >
            {canConfig && (
              <Button
                variant="primary"
                disabled={definitions.length === 0}
                onClick={() => setScheduleFor('new')}
              >
                {t('scheds.newSchedule')}
              </Button>
            )}
          </ListToolbar>
          <DataTable
            tableId="reports.schedules"
            rows={schedS.rows}
            columns={schedS.columns}
            sort={schedS.sort}
            onSortChange={schedS.setSort}
            filters={schedF.filters}
            onFiltersChange={schedF.setFilters}
            filterCounts={schedF.counts}
            rowKey={(s) => s.id}
            empty={
              schedsUnread
                ? schedsUnread
                : schedF.anyFiltered
                  ? t('common:filter.noMatch')
                  : definitions.length === 0
                  ? t('scheds.emptyNoDefs')
                  : t('scheds.empty')
            }
            loading={scheds.loading && schedules.length === 0}
          />
        </>
      )}

      {builderFor && (
        <ReportBuilder
          catalog={catalog}
          definition={builderFor === 'new' ? null : builderFor}
          onClose={() => setBuilderFor(null)}
          onSaved={() => {
            setBuilderFor(null);
            reloadDefs();
          }}
        />
      )}

      {viewerRunId && (
        <ReportViewer runId={viewerRunId} onClose={closeViewer} />
      )}

      {scheduleFor && (
        <ScheduleModal
          definitions={definitions}
          schedule={scheduleFor === 'new' ? null : scheduleFor}
          onClose={() => setScheduleFor(null)}
          onSaved={() => {
            setScheduleFor(null);
            reloadScheds();
          }}
        />
      )}

      {confirm && (
        <ConfirmDeleteModal
          title={t('common:actions.delete')}
          onConfirm={confirm.run}
          errorFallback={t('err.delete')}
          onClose={() => setConfirm(null)}
          onDone={() => setConfirm(null)}
        >
          {confirm.text}
        </ConfirmDeleteModal>
      )}
    </Page>
  );
}
