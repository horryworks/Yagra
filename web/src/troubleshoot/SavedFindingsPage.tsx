// SPDX-License-Identifier: AGPL-3.0-only
// All findings (`/troubleshoot/findings`) — everything the analyses have found, across runs.
//
// The runs list next door answers "what did I run"; this answers the question an operator actually
// starts from — "has anything been found about this node / this site / this week" — which no single
// run can answer, because otherwise finding out means opening runs one at a time.
//
// ⚠️ **The screen was called "Saved findings" until 2026-08-14, and the file, the type and the URL
// still carry that word.** The label was wrong: it named an action that does not exist. Findings are
// written by `AnalysisRepo::insert_findings` the instant a run completes — there is no save step,
// nothing to opt into, and a user reading "Saved" reasonably went looking for the button. What is
// actually here is every finding from every run, until the run is pruned (`diagnostic_days`,
// default 90). The code name stays `SavedFinding` because it is a **published OpenAPI schema name**
// (ADR-035): renaming it would break every generated client to fix a label. The divergence is
// deliberate, and this comment is the thing that keeps it from reading as drift.
//
// Data-table standard v2: a toolbar (scope + tool + severity + range + count) over the shared
// virtualized `DataTable`, keyset-paged (ADR-019) — the findings table only grows. Every decision
// about *what is asked for* lives in `findingsQuery.ts`, because Vitest does not run `.tsx`.
//
// Times come from `at` through `TimeCell`, never from the backend's `when_label` / `duration`:
// those are pre-rendered English (`format!("{cycles} cycles")`) and would render English under JA
// — the report bodies treat them as a fallback for the same reason. The row links to the run's
// report, which is where the structured detail lives.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { useNavigate, useSearchParams } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import type { TFunction } from 'i18next';
import { api, errMsg } from '../services/api';
import { useAuthStore } from '../store';
import type { SavedFinding } from '../types/api';
import { PageHeader } from '../components/ui/PageHeader';
import { Page } from '../components/ui/Page';
import { LoadGate } from '../components/ui/LoadGate';
import { DataTable, type Column } from '../components/ui/DataTable';
import { ListToolbar } from '../components/ui/ListToolbar';
import { serverToolbarFilters } from '../lib/listToolbar';
import { isAnyFiltered, specColumns } from '../lib/columnFilter';
import { useFilterParams } from '../lib/useFilterParams';
import { createPageGate } from '../lib/keysetPage';
import { useSortParams } from '../lib/useSortParams';
import { UNSORTED } from '../lib/tableSort';
import { TimeCell } from '../components/ui/tableCells';
import { EntityName } from '../components/ui/EntityName';
import { useEntityNames } from '../components/ui/entityNames';
import { ScopePicker } from '../components/ScopePicker/ScopePicker';
import { allScope, type ScopeValue } from '../components/ScopePicker/scope';
import { reportPathFor, toolById } from './data';
import { sevOf } from './report/format';
import { toneColor } from './report/findingTone';
import {
  appendPage,
  FINDING_SORT_TOKENS,
  findingFilters,
  nextCursor,
  queryFor,
  readScope,
  scopeFilter,
  scopeFromIds,
  scopeIsSet,
  writeScope,
  type FindingCursor,
} from './findingsQuery';
import './troubleshoot.css';

/** Columns for the virtualized table. Built from the caller's `t` so a language switch rebuilds
 *  the headers and the tool names. */
function findingColumns(
  t: TFunction,
  specs: ReturnType<typeof findingFilters>,
  nodeName: (id: string) => string,
): Column<SavedFinding>[] {
  const cols: Column<SavedFinding>[] = [
    {
      key: 'severity',
      header: t('findings.cols.severity'),
      width: '118px',
      render: (f) => {
        const sev = sevOf(f);
        return (
          <span className="ts-sf-sev">
            <span className="ts-sf-dot" style={{ background: toneColor(sev, 'var(--text-tertiary)') }} />
            {t(`findings.severity.${sev}`)}
          </span>
        );
      },
    },
    {
      key: 'score',
      header: t('findings.cols.score'),
      width: '96px',
      align: 'right',
      render: (f) => <span className="mono">{Math.round(f.score)}</span>,
    },
    {
      // ⚠️ Keyed `node_q`, not `node`: the column key **is** the filter's URL key (ADR-053
      // decision 12) and this one carries a node-*name* substring, not the id `node_id` means.
      // Nothing type-checks the `specs[c.key]` lookup below.
      key: 'node_q',
      header: t('findings.cols.node'),
      width: '1.2fr',
      // Resolved through `useEntityNames`, not from the row's own `node_name`: that name was
      // denormalised when the run finished and a node renamed since would show the old one.
      // A fleet-level finding has no node to resolve, so it keeps the label the run wrote.
      render: (f) =>
        f.node_id ? (
          <EntityName name={nodeName(f.node_id)} id={f.node_id} />
        ) : (
          <span className="muted">{f.node_name || t('findings.fleetWide')}</span>
        ),
    },
    {
      // `q` rather than `what`: the API parameter matches the metric **and** the kind, which is
      // exactly the pair this column renders.
      key: 'q',
      header: t('findings.cols.what'),
      width: '1.6fr',
      render: (f) => (
        <>
          <span className="mono ts-sf-metric">{f.metric}</span>
          <span className="ts-sf-kind">{f.kind}</span>
        </>
      ),
    },
    {
      key: 'tool',
      header: t('findings.cols.tool'),
      width: '180px',
      // `tool` is a bare string on the wire, so the catalog lookup is also what narrows it; a run
      // from a newer core naming a tool this build lacks shows its raw key rather than nothing.
      render: (f) => {
        const tool = toolById(f.tool);
        return <span>{tool ? t(tool.name) : f.tool}</span>;
      },
    },
    {
      key: 'range',
      header: t('findings.cols.at'),
      width: '190px',
      render: (f) => <TimeCell iso={f.at} />,
    },
  ];
  for (const c of cols) {
    c.filter = specs[c.key];
    c.sortable = c.key in FINDING_SORT_TOKENS;
  }
  return cols;
}

const SORT_KEYS = Object.keys(FINDING_SORT_TOKENS);

export function SavedFindingsPage() {
  const { t } = useTranslation('troubleshoot');
  const navigate = useNavigate();
  const authed = useAuthStore((s) => s.authed);
  const { nodeName, groupName } = useEntityNames();

  const [rows, setRows] = useState<SavedFinding[]>([]);
  const [cursor, setCursor] = useState<FindingCursor | null>(null);
  const [exhausted, setExhausted] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // DataTable fires onReachEnd on every render while the last row is in view: one request at a time,
  // and a page of the order before a sort or a filter is dropped.
  const [paging] = useState(createPageGate);

  // ⚠️ **`filterCols` comes from the specs, not from `filterableColumns(columns)`.** The fetch
  // effect depends on it, and the display columns close over `nodeName` — which changes identity
  // every time a name batch resolves. Deriving the filter list from them would refetch the first
  // page at that moment and throw away every page the operator had scrolled through.
  const specs = useMemo(() => findingFilters(t), [t]);
  const filterCols = useMemo(() => specColumns(specs), [specs]);
  const columns = useMemo(() => findingColumns(t, specs, nodeName), [t, specs, nodeName]);
  // The filter row's flat state, and since Inc.10 the screen's only copy of it — `queryFor` reads
  // it directly, so there is no API-named object to convert to and back. In the URL since ADR-153,
  // as Alert history's twin already was; `nowMs` resolves the relative range once, when it is chosen.
  const {
    filters: rowFilters,
    setFilters: setRowFilters,
    nowMs,
  } = useFilterParams(filterCols);
  const [sort, setSort] = useSortParams(SORT_KEYS, UNSORTED);
  // The scope is not a column: its ids ride beside the columns in the URL (`node_id` / `group_id`),
  // written through `setFilters`' `also` so a change to both is ONE write. The picker's value is
  // derived for display — seeded from the URL on arrival, then owned by the picker's own label.
  const [params] = useSearchParams();
  // What the phone's filter sheet calls each column.
  const sheetLabels = useMemo(
    () => ({
      severity: t('findings.cols.severity'),
      tool: t('findings.cols.tool'),
      range: t('findings.cols.at'),
    }),
    [t],
  );
  const scopeIds = useMemo(() => readScope(params), [params]);
  const [scope, setScope] = useState<ScopeValue>(() =>
    scopeFromIds(scopeIds, { node: nodeName, group: groupName }, t),
  );
  const onScope = (v: ScopeValue) => {
    setScope(v);
    setRowFilters(rowFilters, writeScope(scopeFilter(v)));
  };

  // First page — refetched whenever a filter or the sort changes, because both happen server-side (the
  // table is keyset-paged, so a client-side one would only ever cover the pages already
  // loaded and quietly hide older matches).
  useEffect(() => {
    if (!authed) return;
    let cancelled = false;
    paging.restart();
    setLoading(true);
    setError(null);
    api
      .searchFindings(queryFor(filterCols, rowFilters, scopeIds, sort, null, nowMs))
      .then((page) => {
        if (cancelled) return;
        paging.open();
        setRows(page);
        setCursor(nextCursor(page));
        setExhausted(nextCursor(page) === null);
      })
      .catch((e: unknown) => {
        if (!cancelled) setError(errMsg(e, t('findings.err.load')));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [paging, authed, filterCols, rowFilters, scopeIds, sort, nowMs, t]);

  const loadMore = useCallback(() => {
    if (exhausted || !cursor) return;
    const read = paging.begin();
    if (!read) return;
    api
      .searchFindings(queryFor(filterCols, rowFilters, scopeIds, sort, cursor, nowMs))
      .then((page) => {
        if (!read.current()) return;
        setRows((cur) => appendPage(cur, page));
        const next = nextCursor(page);
        setCursor(next);
        setExhausted(next === null);
      })
      .catch((e: unknown) => {
        if (read.current()) setError(errMsg(e, t('findings.err.loadMore')));
      })
      .finally(read.done);
  }, [paging, cursor, exhausted, filterCols, rowFilters, scopeIds, sort, nowMs, t]);

  const open = (f: SavedFinding) => {
    const tool = toolById(f.tool);
    // A tool this build doesn't know has no report to open; the catalog is where
    // `/troubleshoot/report/<unknown>` redirects anyway.
    const path = tool ? reportPathFor(tool.id) : '/troubleshoot';
    navigate(`${path}?job=${encodeURIComponent(f.job_id)}`);
  };

  return (
    <Page layout="list">
      <PageHeader
        title={t('nav:troubleshoot.findings')}
        trail={[
          { label: t('nav:sections.troubleshoot'), to: '/troubleshoot' },
          { label: t('nav:troubleshoot.findings') },
        ]}
      />

      {/* Keyset-paged by hand rather than through useLoad, so there is no refusal to gate on: a
          failed read is the error line above the table. */}
      <LoadGate signedIn={authed} load={{ block: null }}>
        {/* The scope narrows this list too, so it is counted and cleared with the columns — a
            "clear all" that leaves a node selected is a lie. */}
        <ListToolbar
          list={serverToolbarFilters(
            filterCols,
            { filters: rowFilters, setFilters: setRowFilters },
            {
              active: scopeIsSet(scopeIds),
              clear: writeScope({ nodeId: '', groupId: '' }),
              onClear: () => setScope(allScope(t)),
            },
          )}
          labels={sheetLabels}
          count={{ shown: rows.length, noun: (n) => t('findings.finding', { count: n }) }}
          leading={
            // The scope's ids are the URL's; the picker writes them and shows a label for them.
            <ScopePicker value={scope} onChange={onScope} className="ts-sf-scope" />
          }
        />

        {error && <p className="form-error">{error}</p>}

        <DataTable
          tableId="troubleshoot.findings"
          rows={rows}
          columns={columns}
          filters={rowFilters}
          onFiltersChange={setRowFilters}
          sort={sort}
          onSortChange={setSort}
          rowKey={(f) => f.id}
          onRowClick={open}
          onReachEnd={exhausted ? undefined : loadMore}
          loading={loading}
          // Keyed off the filters, never off `rows.length`: this list is keyset-paged and
          // filtered in SQL, so a query that legitimately returns zero is indistinguishable from
          // a store with nothing in it.
          empty={
            isAnyFiltered(filterCols, rowFilters) || scopeIsSet(scopeIds)
              ? t('findings.empty.filtered')
              : t('findings.empty.none')
          }
        />
      </LoadGate>
    </Page>
  );
}
