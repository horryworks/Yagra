// SPDX-License-Identifier: AGPL-3.0-only
// The delivery log (ADR-195): the Notifications view of Alerts ▸ History since ADR-270 (its own page
// under Monitor from ADR-262 decision 7 until then). One row per
// notification sent to a channel, newest first until a header is pressed, saying whether it arrived and - when it did not -
// whether Yagra, the network or the receiving service failed. A row opens in place to show every
// attempt and the start of what the receiving service answered.
//
// Server-side filters and keyset paging, like the audit log: the log grows with the fleet. The
// query logic is `deliveryLogQuery.ts`; this file is layout.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { TFunction } from 'i18next';
import { api, errMsg } from '../services/api';
import type { DeliveryRow, NotificationChannel } from '../types/api';
import { DataTable, type Column } from '../components/ui/DataTable';
import { ListToolbar } from '../components/ui/ListToolbar';
import { Badge } from '../components/ui/Badge';
import { Facts, type Fact } from '../components/ui/Facts';
import { Button } from '../components/ui/Button';
import { EntityName } from '../components/ui/EntityName';
import { ClippedText } from '../components/ui/ClippedText';
import { useEntityNames } from '../components/ui/entityNames';
import { TimeCell } from '../components/ui/tableCells';
import { LoadGate } from '../components/ui/LoadGate';
import { useLoad } from '../lib/useLoad';
import { useFilterParams } from '../lib/useFilterParams';
import { createPageGate } from '../lib/keysetPage';
import { useSortParams } from '../lib/useSortParams';
import { UNSORTED } from '../lib/tableSort';
import './DeliveryLog.css';
import { serverToolbarFilters } from '../lib/listToolbar';
import { isAnyFiltered, specColumns } from '../lib/columnFilter';
import { SEVERITY_TONE, severityLabel } from '../lib/format';
import {
  appendPage,
  channelLabel,
  DELIVERY_FILTER_PREFIX,
  DELIVERY_SORT_TOKENS,
  deliveryFilters,
  durationText,
  nextCursor,
  queryFor,
  resultTone,
  routeText,
  sideExplanationKey,
  subjectText,
  type DeliveryCursor,
} from './deliveryLogQuery';

function columnsFor(
  t: TFunction,
  specs: ReturnType<typeof deliveryFilters>,
  nodeName: (id: string) => string,
): Column<DeliveryRow>[] {
  const cols: Column<DeliveryRow>[] = [
    {
      key: 'range',
      header: t('routing.log.cols.time'),
      width: '170px',
      render: (r) => <TimeCell iso={r.at} />,
    },
    {
      key: 'channel',
      header: t('routing.log.cols.channel'),
      width: '1fr',
      render: (r) => {
        return <ClippedText text={channelLabel(t, r)} />;
      },
    },
    {
      key: 'route',
      header: t('routing.log.cols.route'),
      width: '1fr',
      render: (r) => {
        const text = routeText(t, r);
        return text ? <ClippedText text={text} /> : <span className="muted">—</span>;
      },
    },
    {
      key: 'subject',
      header: t('routing.log.cols.subject'),
      width: '1.2fr',
      render: (r) =>
        r.node_id ? (
          <EntityName name={nodeName(r.node_id)} id={r.node_id} />
        ) : (
          <ClippedText text={subjectText(t, r)} />
        ),
    },
    {
      key: 'event',
      header: t('routing.log.cols.event'),
      width: '120px',
      render: (r) => <Badge tone="neutral">{t(`routing.log.event.${r.event}`)}</Badge>,
    },
    {
      key: 'result',
      header: t('routing.log.cols.result'),
      width: '110px',
      render: (r) => (
        <Badge tone={resultTone(r.result)}>
          {t(`routing.log.result.${r.result}`)}
        </Badge>
      ),
    },
    {
      key: 'side',
      header: t('routing.log.cols.side'),
      width: '150px',
      render: (r) =>
        r.side ? (
          <span title={t(sideExplanationKey(r.side))}>{t(`routing.log.side.${r.side}`)}</span>
        ) : (
          <span className="muted">—</span>
        ),
    },
    {
      key: 'status',
      header: t('routing.log.cols.status'),
      width: '104px',
      render: (r) => (r.status != null ? <span className="mono">{r.status}</span> : <span className="muted">—</span>),
    },
    {
      key: 'attempts',
      header: t('routing.log.cols.attempts'),
      width: '70px',
      align: 'right',
      render: (r) => <span className="mono">{r.attempts}</span>,
    },
    {
      key: 'duration',
      header: t('routing.log.cols.duration'),
      width: '90px',
      align: 'right',
      render: (r) => <span className="mono">{durationText(r.duration_ms)}</span>,
    },
  ];
  for (const c of cols) {
    c.filter = specs[c.key];
    c.sortable = c.key in DELIVERY_SORT_TOKENS;
  }
  return cols;
}

/** What a row shows when it is opened: the verdict, every attempt, and what the remote answered.
 *  `nested` is for inside another opened row (History's), which already carries the frame. */
export function DeliveryDetail({ row, nested = false }: { row: DeliveryRow; nested?: boolean }) {
  const { t } = useTranslation('alertsConfig');
  const facts: Fact[] = [];
  if (row.destination) {
    facts.push({
      key: 'destination',
      label: t('routing.log.detail.destination'),
      value: <span className="mono">{row.destination}</span>,
    });
  }
  if (row.route) {
    facts.push({
      key: 'route',
      label: t('routing.log.detail.route'),
      value: (
        <>
          {t(`routing.log.route.${row.route}`)}
          {row.route_rules.length > 0 && ` — ${row.route_rules.map((r) => r.name).join(', ')}`}
        </>
      ),
    });
  }
  if (row.severity) {
    facts.push({
      key: 'severity',
      label: t('routing.log.detail.severity'),
      value: <Badge tone={SEVERITY_TONE[row.severity]}>{severityLabel(row.severity)}</Badge>,
    });
  }
  if (row.error) {
    facts.push({
      key: 'error',
      label: t('routing.log.detail.error'),
      value: <span className="mono">{row.error}</span>,
    });
  }
  return (
    // Nested, the frame and the type size are the opened row's around it.
    <div className={nested ? undefined : 'routing-log-detail'}>
      {row.side && <p className="routing-log-verdict">{t(sideExplanationKey(row.side))}</p>}
      {facts.length > 0 && (
        <div className="routing-log-line">
          <Facts items={facts} />
        </div>
      )}
      {row.response && (
        <div className="routing-log-line">
          {t('routing.log.detail.response')}
          <pre className="routing-log-response mono">{row.response}</pre>
        </div>
      )}
      <ol className="routing-log-attempts">
        {row.attempt_log.map((a, i) => (
          <li key={i}>
            {a.at && <TimeCell iso={a.at} />}{' '}
            <span className="mono">{durationText(a.duration_ms)}</span>{' '}
            {a.side ? (
              <>
                {t(`routing.log.side.${a.side}`)}
                {a.status != null && <span className="mono"> {a.status}</span>}
                {a.error && <span className="muted"> — {a.error}</span>}
              </>
            ) : (
              t('routing.log.detail.attemptOk')
            )}
          </li>
        ))}
      </ol>
    </div>
  );
}

/** The Notifications view of Alerts ▸ History. The channel list is what the channel filter offers;
 *  a channel row on Notification delivery links here with `?view=deliveries&sent.channel=<id>`
 *  (`deliveryLogFor`). */
export function DeliveryLogView() {
  const channels = useLoad<NotificationChannel[]>(() => api.listNotificationChannels(), [], {
    initial: [],
  });
  return (
    <LoadGate load={channels} permission="manage_system">
      <DeliveryLog channels={channels.data} />
    </LoadGate>
  );
}

const SORT_KEYS = Object.keys(DELIVERY_SORT_TOKENS);

function DeliveryLog({ channels }: { channels: NotificationChannel[] }) {
  const { t } = useTranslation('alertsConfig');
  const { nodeName } = useEntityNames();
  const [rows, setRows] = useState<DeliveryRow[]>([]);
  const [cursor, setCursor] = useState<DeliveryCursor | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  // Refresh re-reads the log without touching the URL: writing the same filters back is the same
  // query string, which `useSearchParams` hands back as the same object, so nothing would refetch.
  const [reloadNonce, setReloadNonce] = useState(0);
  // DataTable fires onReachEnd on every render while the last row is in view: one request at a time,
  // and a page of the order before a sort or a filter is dropped.
  const [paging] = useState(createPageGate);

  // Specs depend on the channel list (its names are the filter's options); the columns also on the
  // name resolver. The fetch reads the specs only, so a name resolving does not refetch the log.
  const specs = useMemo(() => deliveryFilters(t, channels), [t, channels]);
  const filterCols = useMemo(() => specColumns(specs), [specs]);
  const { filters, setFilters, nowMs } = useFilterParams(filterCols, DELIVERY_FILTER_PREFIX);
  const [sort, setSort] = useSortParams(SORT_KEYS, UNSORTED, DELIVERY_FILTER_PREFIX);
  const columns = useMemo(() => columnsFor(t, specs, nodeName), [t, specs, nodeName]);
  const filtered = isAnyFiltered(filterCols, filters);

  useEffect(() => {
    let cancelled = false;
    paging.restart();
    setLoading(true);
    setError(null);
    api
      .listNotificationDeliveries(queryFor(filterCols, filters, sort, null, nowMs))
      .then((page) => {
        if (cancelled) return;
        paging.open();
        setRows(page);
        setCursor(nextCursor(page));
      })
      .catch((e: unknown) => {
        if (!cancelled) setError(errMsg(e, t('routing.log.err.load')));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [paging, filterCols, filters, sort, nowMs, t, reloadNonce]);

  const loadMore = useCallback(() => {
    if (cursor === null) return;
    const read = paging.begin();
    if (!read) return;
    api
      .listNotificationDeliveries(queryFor(filterCols, filters, sort, cursor, nowMs))
      .then((page) => {
        if (!read.current()) return;
        setRows((cur) => appendPage(cur, page));
        setCursor(nextCursor(page));
      })
      .catch((e: unknown) => {
        if (read.current()) setError(errMsg(e, t('routing.log.err.load')));
      })
      .finally(read.done);
  }, [paging, cursor, filterCols, filters, sort, nowMs, t]);

  const reload = () => setReloadNonce((n) => n + 1);

  return (
    <>
        <ListToolbar
          list={serverToolbarFilters(filterCols, { filters, setFilters })}
          labels={{
            range: t('routing.log.cols.time'),
            channel: t('routing.log.cols.channel'),
            event: t('routing.log.cols.event'),
            result: t('routing.log.cols.result'),
            side: t('routing.log.cols.side'),
          }}
          count={{ shown: rows.length, noun: (n) => t('routing.log.noun', { count: n }) }}
        >
          <Button variant="outline" onClick={reload}>
            {t('routing.log.refresh')}
          </Button>
        </ListToolbar>
        {error && <p className="form-error">{error}</p>}
          <DataTable
            tableId="settings.notificationDeliveries"
            rows={rows}
            columns={columns}
            filters={filters}
            onFiltersChange={setFilters}
            sort={sort}
            onSortChange={setSort}
            rowKey={(r) => String(r.id)}
            onRowClick={(r) => setOpen((cur) => (cur === String(r.id) ? null : String(r.id)))}
            expanded={(r) => (open === String(r.id) ? <DeliveryDetail row={r} /> : null)}
            expandedKey={open}
            onReachEnd={cursor === null ? undefined : loadMore}
            loading={loading}
            empty={filtered ? t('common:filter.noMatch') : t('routing.log.empty')}
          />
    </>
  );
}
