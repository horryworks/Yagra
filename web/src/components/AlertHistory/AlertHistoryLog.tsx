// SPDX-License-Identifier: AGPL-3.0-only
// The alert-history log: one row per transition (fire / clear / grouped into an outage, ADR-270),
// keyset-paged, newest first until a header is pressed, each row opening to what it was grouped into and what it sent.
//
// Drawn in two places (ADR-275 decision 2): Alerts ▸ History, over the whole fleet with the scope
// picker, and a node's Alerts tab, fixed to that node. Fixed to a node, the Site and Node columns
// and the scope picker go — every row is that node — and the filters live under the tab's URL
// prefix so they cannot collide with the inventory tree's keys on `/nodes`.

import { useCallback, useMemo, useRef, useState } from 'react';
import type { TFunction } from 'i18next';
import { useSearchParams } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import {
  alertWhat,
  formatTimestamp,
  severityLabel,
  stateLabel,
} from '../../lib/format';
import { api } from '../../services/api';
import { type AlertHistoryRow } from '../../types/api';
import { LoadGate } from '../ui/LoadGate';
import { useLoad } from '../../lib/useLoad';
import { Badge } from '../ui/Badge';
import { SeverityDot } from '../ui/StatusDot';
import { ACTION_TONE } from '../EventLog/eventTone';
import { useCan } from '../../store';
import { HistoryRowDetail } from '../../pages/HistoryRowDetail';
import { hasDetail, momentOf, phaseOf, type HistoryPhase } from '../../pages/historyRow';
import { siteOptions, useEntityNames } from '../ui/entityNames';
import { DataTable, type Column } from '../ui/DataTable';
import { ClippedText } from '../ui/ClippedText';
import { subjectNodeId } from '../../lib/alertSubject';
import { ListToolbar } from '../ui/ListToolbar';
import { serverToolbarFilters } from '../../lib/listToolbar';
import { isAnyFiltered, specColumns } from '../../lib/columnFilter';
import { useFilterParams } from '../../lib/useFilterParams';
import { useSortParams } from '../../lib/useSortParams';
import { UNSORTED } from '../../lib/tableSort';
import { AlertSubjectName } from '../../widgets/AlertSubjectName';
import { AlertWhatText } from '../../widgets/AlertWhatText';
import { appendPage, nextCursor } from '../../pages/historyCursor';
import {
  HISTORY_SORT_TOKENS,
  historyFilters,
  nodeHistoryFilters,
  queryFor,
} from '../../pages/historyQuery';
// Reused in place rather than moved: ScopePicker already answers "all / this group / this node"
// with a server-side node typeahead, which is exactly the node_id + group_id pair History filters
// on. It is mounted on the `troubleshoot` i18n namespace, so moving it to components/ means moving
// its strings and its consumers too — worth doing, but not inside this change.
import { ScopePicker } from '../ScopePicker/ScopePicker';
import { allScope, scopeFromUrl, scopeLabelOf, type ScopeValue } from '../ScopePicker/scope';
import { readScope, scopeFilter, writeScope } from '../../troubleshoot/findingsQuery';

/** The newest page, with the question it answers. */
interface FirstPage {
  ask: object | null;
  rows: AlertHistoryRow[];
}
const NO_PAGE: FirstPage = { ask: null, rows: [] };

/** The badge a row carries in the Event column: a fire and a clear in the lifecycle's colours
 *  (`eventTone.ts`), and a roll-up as one more thing that was suppressed. */
function phaseBadge(t: TFunction, r: AlertHistoryRow) {
  const p: HistoryPhase = phaseOf(r);
  const tone = ACTION_TONE[p === 'rolledUp' ? 'suppressed' : p];
  return <Badge tone={tone}>{t(`history.phase.${p}`)}</Badge>;
}

export function AlertHistoryLog({
  nodeId,
  prefix = '',
}: {
  /** Fix the log to one node: its Alerts tab. Absent on Alerts ▸ History. */
  nodeId?: string;
  /** The URL-key prefix of the filters — `nodeTabFilterPrefix('alerts')` on a node page. */
  prefix?: string;
}) {
  const { t } = useTranslation('alerts');
  // Re-entrancy guard: DataTable fires onReachEnd on every render while the last row is in view,
  // so coalesce overlapping page loads into one in-flight request.
  const loadingMore = useRef(false);
  const { nodeName, nodeSite, groupName, groups, groupsLoaded } = useEntityNames();
  const fixed = nodeId !== undefined;

  // ⚠️ **`filterCols` comes from the specs, not from `filterableColumns(columns)`.**
  // `useFilterParams` derives the filter state from whatever list it is given and the fetch effect
  // depends on that state, so the list has to be stable — and the display columns are not: they
  // close over `nodeName`, whose identity changes every time a name batch resolves. Deriving from
  // them would refetch the first page at that moment and discard every "load older" page below it.
  const sites = useMemo(() => siteOptions(groups), [groups]);
  const specs = useMemo(
    () => (fixed ? nodeHistoryFilters(t) : historyFilters(t, sites)),
    [fixed, t, sites],
  );
  const filterCols = useMemo(() => specColumns(specs), [specs]);
  // Columns close over `nodeName`, so they rebuild when the inventory resolves — which is what the
  // rendered names need and exactly what the filter list must not do.
  const columns = useMemo<Column<AlertHistoryRow>[]>(() => {
    const cols: Column<AlertHistoryRow>[] = [
      {
        key: 'severity',
        header: t('history.cols.severity'),
        width: '110px',
        render: (r) => (
          <span className="yt-status">
            <SeverityDot severity={r.severity} className="yt-status-dot" />
            <span className="muted">{severityLabel(r.severity)}</span>
          </span>
        ),
      },
      {
        // ADR-248: the nearest Site folder above the node, as it is filed NOW; blank for none and
        // for a pool alert. Its filter is the server's `site` (Inc.2).
        key: 'site',
        header: t('history.cols.site'),
        // The floors here and on Node and What keep the table at 870px, inside a 1152px window
        // (`filterGeometry.spec.ts`); three columns at the default 160px floor pushed When's funnel
        // off the edge.
        width: 'minmax(100px, 0.8fr)',
        render: (r) => {
          const node = subjectNodeId(r);
          return <ClippedText text={node === null ? '' : nodeSite(node)} />;
        },
      },
      {
        // ⚠️ Keyed `node_q`, not `node`: the column key **is** the filter's URL key (ADR-053
        // decision 12) and this one carries a node-*name* substring, not the id `node_id` already
        // means. Nothing type-checks the `specs[c.key]` lookup below — a mismatch here silently
        // ships a column with no filter row cell.
        key: 'node_q',
        header: t('history.cols.node'),
        width: 'minmax(140px, 1.4fr)',
        // A row whose subject is not a node has nothing to resolve through the inventory — see
        // `lib/alertSubject` for why reading `node` without the kind is the mistake to avoid.
        render: (r) => <AlertSubjectName alert={r} nodeName={nodeName} />,
      },
      {
        // `metric` rather than `what`: the API parameter is the metric name, and the column key is
        // the URL key.
        key: 'metric',
        header: t('history.cols.what'),
        width: 'minmax(140px, 1.6fr)',
        render: (r) => <AlertWhatText what={alertWhat(r)} />,
      },
      {
        key: 'state',
        header: t('history.cols.state'),
        width: '120px',
        render: (r) => stateLabel(r.state),
      },
      {
        key: 'phase',
        header: t('history.cols.event'),
        width: '116px',
        render: (r) => phaseBadge(t, r),
      },
      {
        key: 'range',
        header: t('history.cols.when'),
        width: '1fr',
        // `title` because the column is `1fr`: the formatted stamp is a fixed ~20 characters and
        // does not shrink with the window, so on a narrow viewport it is the first cell to lose its
        // tail — and half a timestamp is not a weaker answer, it is no answer (ADR-088).
        // A clear's or a roll-up's own moment, not the fire it follows (`momentOf`), so it sits where it is listed.
        render: (r) => {
          const when = formatTimestamp(momentOf(r));
          return (
            <span className="muted" title={when}>
              {when}
            </span>
          );
        },
      },
    ];
    // Every column has a filter, so a column with no spec in this view is one this view does not
    // draw: the node's own tab drops Site and Node (`NODE_HISTORY_DROPPED`).
    const shown = cols.filter((c) => c.key in specs);
    for (const c of shown) {
      c.filter = specs[c.key];
      c.sortable = c.key in HISTORY_SORT_TOKENS;
    }
    return shown;
  }, [nodeName, nodeSite, specs, t]);

  // The filters live in the URL — the only source of truth for them, so a node page can deep-link
  // to "this node's alert history" and a narrowed view survives a reload and can be shared. Since
  // Inc.10 that is the shared codec: the column key **is** the query key, and these were already
  // named after the parameters this screen shipped with, so saved links still resolve.
  const [params] = useSearchParams();
  const { filters, setFilters, nowMs } = useFilterParams(filterCols, prefix);
  // Every column this view draws has a filter, so these are the columns a link may sort by.
  const sortKeys = useMemo(() => filterCols.map((c) => c.key), [filterCols]);
  const [sort, setSort] = useSortParams(sortKeys, UNSORTED, prefix);
  // The two scope ids are not columns, so they ride alongside — read here, written through
  // `setFilters`' `also` callback so a change to both is still ONE write to the query string.
  // Fixed to a node, the URL has no say: `node_id` on `/nodes/:id` is not this log's key.
  const urlScope = useMemo(() => readScope(params), [params]);
  const scopeIds = useMemo(
    () => (fixed ? { nodeId: nodeId ?? '', groupId: '' } : urlScope),
    [fixed, nodeId, urlScope],
  );
  const filtered =
    isAnyFiltered(filterCols, filters) || (!fixed && (!!scopeIds.nodeId || !!scopeIds.groupId));

  // The URL decides the scope (it is what filters the list); the picked value only keeps its label
  // while it is still the one the URL names, so a deep link and Back move the picker too.
  const [picked, setScope] = useState<ScopeValue>(() => allScope(t));
  const scope = scopeFromUrl(picked, scopeIds, t);
  const scopeLabel = scopeLabelOf(scope, nodeName, groupName, t);
  const onScope = (v: ScopeValue) => {
    setScope(v);
    setFilters(filters, writeScope(scopeFilter(v)));
  };

  // Refetch from the top whenever the filter or the sort changes — a cursor is only meaningful
  // within one filter and one order, so carrying it across a change would page into the previous query's results.
  //
  // Through useLoad since ADR-184: this read used to swallow every failure, so a 403 and a 500 both
  // looked like an empty log. A refusal now says so instead of the table.
  //
  // The answer carries the question it was asked under: until the new one lands, the rows on screen
  // still belong to the old order, and their cursor must not continue the new one.
  const ask = useMemo(
    () => ({ filterCols, filters, scopeIds, sort, nowMs }),
    [filterCols, filters, scopeIds, sort, nowMs],
  );
  const firstPage = useLoad(
    () =>
      api
        .listAlertHistory(queryFor(filterCols, filters, scopeIds, sort, null, nowMs))
        .then((page): FirstPage => ({ ask, rows: page })),
    [ask],
    // Wait for the folder list on History, always. A site named in the URL has no option to match
    // until it answers, and `normalizeSets` would drop it — asking for the whole log under a Site
    // filter. And the Site options are part of `filterCols`, so the list arriving changes `filters`
    // identity: asking before it would fetch the first page twice on every visit. A node's tab has
    // no Site column, so nothing there waits on it.
    { initial: NO_PAGE, enabled: fixed || groupsLoaded },
  );
  const { loading } = firstPage;
  /** The pages scrolled to below the first, and the cursor past them — kept against the first page
   *  they were loaded under, so a new first page (another filter) starts from the top again. */
  const [older, setOlder] = useState<{
    under: FirstPage;
    rows: AlertHistoryRow[];
    cursor: { before: string; before_id: string } | null;
  } | null>(null);
  const current = older?.under === firstPage.data ? older : null;
  const rows = current?.rows ?? firstPage.data.rows;
  /** Keyset cursor for the next (older) page; `null` once the log is exhausted. */
  const cursor = current ? current.cursor : nextCursor(firstPage.data.rows);

  // Keyset "load older": fetch the page that follows the last loaded row. The log is
  // append-only and can grow without bound, so we page on scroll instead of one capped fetch.
  //
  // The cursor is the (recorded_at, id) pair, not the timestamp alone. A whole flush of alerts is
  // written in one transaction and shares one recorded_at, so the old timestamp-only cursor skipped
  // that flush's remaining rows whenever a page boundary landed inside it — silently, and most
  // often during the fleet-wide events this log exists to explain.
  const loadMore = useCallback(() => {
    const under = firstPage.data;
    if (loadingMore.current || cursor === null || under.ask !== ask) return;
    loadingMore.current = true;
    api
      .listAlertHistory(queryFor(filterCols, filters, scopeIds, sort, cursor, nowMs))
      .then((page) => {
        setOlder((prev) => ({
          under,
          rows: appendPage(prev?.under === under ? prev.rows : under.rows, page),
          cursor: nextCursor(page),
        }));
      })
      .catch(() => undefined)
      .finally(() => {
        loadingMore.current = false;
      });
  }, [cursor, ask, filterCols, filters, scopeIds, sort, nowMs, firstPage.data]);

  // One row open at a time, by its id (ADR-270). A row with nothing to show does not open.
  const [open, setOpen] = useState<string | null>(null);
  const canDeliveries = useCan('manage_system');

  // Everything the two tables share. They are two DataTable elements rather than one because they are
  // two tables to the column-width store — different columns, so different ids (`tableIds.ts`).
  const table = {
    rows,
    columns,
    filters,
    onFiltersChange: setFilters,
    sort,
    onSortChange: setSort,
    // The row's own id. The composite key this replaces was not unique — two transitions of the
    // same subject and check, in the same millisecond, collided — and a duplicate React key is a
    // silent misrender rather than an error.
    rowKey: (r: AlertHistoryRow) => r.id,
    // Only a row with something to open looks pressable (ADR-270).
    rowClickable: (r: AlertHistoryRow) => hasDetail(r, canDeliveries),
    onRowClick: (r: AlertHistoryRow) => setOpen((cur) => (cur === r.id ? null : r.id)),
    expanded: (r: AlertHistoryRow) =>
      open === r.id ? <HistoryRowDetail row={r} rows={rows} nodeName={nodeName} /> : null,
    expandedKey: open,
    onReachEnd: cursor === null ? undefined : loadMore,
    // Keyed off the filter, never off `rows.length`: with the predicate in SQL, a filtered query
    // that legitimately returns zero is indistinguishable from an empty log.
    empty: filtered ? t('history.emptyFiltered') : t('history.empty'),
    loading,
    // No facet counts: every count here would be a second aggregate query over a table that
    // reaches millions of rows, per popover open. ADR-023 puts UI load third.
  };

  return (
    <>
      {/* Fixed toolbar order (design-system §4.1): search → filters → spacer → count → primary action.
          There is no search box: the only free-text column is `metric`, unindexed on a table that
          reaches millions of rows, so an ILIKE there would turn the keyset seek into a seq scan.
          "Which node" is what ScopePicker answers instead. */}
      <LoadGate load={firstPage}>
        {/* The scope is counted and cleared with the columns: it is not a column filter, but it
            narrows this list, and a "clear all" that leaves a node selected is a lie. Both go into
            ONE write — the columns through `setFilters`, the two ids through its `also` callback. */}
        <ListToolbar
          list={serverToolbarFilters(
            filterCols,
            { filters, setFilters },
            fixed
              ? undefined
              : {
                  active: !!scopeIds.nodeId || !!scopeIds.groupId,
                  clear: writeScope({ nodeId: '', groupId: '' }),
                  onClear: () => setScope(allScope(t)),
                },
          )}
          labels={{
            severity: t('history.cols.severity'),
            site: t('history.cols.site'),
            state: t('history.cols.state'),
            phase: t('history.cols.event'),
            range: t('history.cols.when'),
          }}
          count={{
            shown: rows.length,
            noun: () =>
              cursor === null ? t('history.transitions') : t('history.transitionsLoaded'),
          }}
          leading={
            fixed ? undefined : (
              <ScopePicker value={{ ...scope, label: scopeLabel }} onChange={onScope} className="table-filter" />
            )
          }
        />
        {fixed ? (
          <DataTable tableId="node.alerts" {...table} />
        ) : (
          <DataTable tableId="alerts.history" {...table} />
        )}
      </LoadGate>
    </>
  );
}
