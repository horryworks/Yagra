// SPDX-License-Identifier: AGPL-3.0-only
// Flows ▸ All flows (ADR-282): every exporter's traffic in one place. A trend over the whole fleet,
// then one table grouped five ways — by exporter (the default; a row opens that node's Flow tab), by
// conversation as each exporter saw it, by source, by destination port and by destination AS (a row
// of the last three opens Conversations narrowed to it). The drill-downs, the view and the window
// are all in the URL, so a narrowed screen is a link.
//
// Reads the fleet `/flow/*` endpoints. Flow monitoring is opt-in, so a 503 `flow_unavailable` is the
// common answer and has its own state; a caller limited to some folders is refused the fleet-wide
// lists (`scope_unsupported`) and is told so in one line, with the node Flow tab still open to them.

import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router-dom';
import { api, ApiError } from '../services/api';
import { useRangeStore } from '../store';
import { formatAsn, formatBytes, relativeTimeMs } from '../lib/format';
import { portLabel, protoName } from '../lib/flowLabels';
import { useRefreshTick } from '../lib/refreshTick';
import { useFilterParams } from '../lib/useFilterParams';
import { writeFilterParams } from '../lib/columnFilter';
import { serverToolbarFilters } from '../lib/listToolbar';
import {
  chartIgnoresFilters,
  flowFilterColumns,
  flowFilterLabels,
  flowFilters,
  flowQueryFilters,
} from '../components/NodeDetail/flowTabFilters';
import type {
  FlowAsAgg,
  FlowDetail,
  FlowExporterAgg,
  FlowPoint,
  FlowPortAgg,
  FlowTalker,
} from '../types/api';
import { MetricChart } from '../components/MetricChart/MetricChart';
import { PALETTE } from '../components/MetricChart/palette';
import { flowTrendSeries } from '../dashboard/widgets/util';
import { RangeControl, resolveRange } from '../components/NodeDetail/RangeControl';
import { ListToolbar } from '../components/ui/ListToolbar';
import { DataTable, type Column } from '../components/ui/DataTable';
import { DrillLink } from '../components/ui/DrillLink';
import { EntityName } from '../components/ui/EntityName';
import { useEntityNames } from '../components/ui/entityNames';
import { Badge } from '../components/ui/Badge';
import { Card } from '../components/ui/Card';
import { Page, Stack } from '../components/ui/Page';
import { PageHeader } from '../components/ui/PageHeader';
import { Segmented } from '../components/ui/Segmented';
import {
  addFlowValue,
  exporterFlowTabPath,
  exporterIsStale,
  FLOW_VIEWS,
  flowViewOf,
  writeFlowView,
  type FlowView,
} from './flowsView';

/** How many rows a view's table holds. The store ranks them, so this is a top-N, not a page. */
const TOP_N = 50;

type DrillKey = 'port' | 'peer' | 'asn';

export function FlowsPage() {
  const { t } = useTranslation('nodes');
  const tick = useRefreshTick();
  const range = useRangeStore((s) => s.range);
  const setRange = useRangeStore((s) => s.setRange);
  const [searchParams] = useSearchParams();
  const view = flowViewOf(searchParams);
  const filterCols = useMemo(() => flowFilterColumns(t), [t]);
  const specs = useMemo(() => flowFilters(t), [t]);
  const labels = useMemo(() => flowFilterLabels(t), [t]);
  const { filters, setFilters } = useFilterParams(filterCols);
  const { proto: qProto, port: qPort, peer: qPeer, asn: qAsn } = flowQueryFilters(filters);
  const names = useEntityNames();

  const [state, setState] = useState<'loading' | 'ready' | 'disabled' | 'scoped'>('loading');
  const [error, setError] = useState<string | null>(null);
  const [series, setSeries] = useState<FlowPoint[]>([]);
  const [xRange, setXRange] = useState<[number, number] | undefined>(undefined);
  const [exporters, setExporters] = useState<FlowExporterAgg[]>([]);
  const [details, setDetails] = useState<FlowDetail[]>([]);
  const [sources, setSources] = useState<FlowTalker[]>([]);
  const [ports, setPorts] = useState<FlowPortAgg[]>([]);
  const [asAgg, setAsAgg] = useState<FlowAsAgg[]>([]);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    let cancelled = false;
    const { from, to } = resolveRange(range);
    const f = { proto: qProto, port: qPort, peer: qPeer, asn: qAsn };
    const q = { from, to, limit: TOP_N, ...f };
    // Only the view on screen is asked for; the trend is asked for on every view.
    const list: Promise<unknown> = {
      exporters: () => api.getFlowExporters(q).then((r) => !cancelled && setExporters(r)),
      conversations: () => api.getFlowTopFlows(q).then((r) => !cancelled && setDetails(r)),
      sources: () => api.getFlowTopTalkers(q).then((r) => !cancelled && setSources(r)),
      ports: () => api.getFlowTopPorts(q).then((r) => !cancelled && setPorts(r)),
      as: () => api.getFlowTopAs({ ...q, dir: 'dst' }).then((r) => !cancelled && setAsAgg(r)),
    }[view]();
    setLoading(true);
    void Promise.allSettled([api.getFlowSeries({ from, to, ...f }), list]).then(
      ([sRes, lRes]) => {
        if (cancelled) return;
        const rejected = [sRes, lRes].find((r) => r.status === 'rejected') as
          | PromiseRejectedResult
          | undefined;
        const code = rejected?.reason instanceof ApiError ? rejected.reason.code : null;
        setLoading(false);
        if (code === 'flow_unavailable') return setState('disabled');
        if (code === 'scope_unsupported') return setState('scoped');
        if (sRes.status === 'fulfilled') setSeries(sRes.value);
        setXRange([from, to]);
        setError(
          rejected
            ? rejected.reason instanceof ApiError
              ? rejected.reason.message
              : t('flow.loadError')
            : null,
        );
        setState('ready');
      },
    );
    return () => {
      cancelled = true;
    };
  }, [view, range, tick, t, qProto, qPort, qPeer, qAsn]);

  const trend = useMemo(() => flowTrendSeries(series, protoName, PALETTE), [series]);

  /** The address of Conversations narrowed by one more value — what a row on another view links to. */
  const drillTo = (key: DrillKey, value: string): string => {
    const p = new URLSearchParams(searchParams);
    writeFilterParams(filterCols, p, {
      ...filters,
      [key]: addFlowValue(filters[key] ?? '', value, specs[key]),
    });
    writeFlowView(p, 'conversations');
    return `/flows?${p.toString()}`;
  };

  const setView = (next: string) =>
    setFilters(filters, (p) => writeFlowView(p, next as FlowView));

  const bytes = <T extends { bytes: number }>(): Column<T> => ({
    key: 'bytes',
    header: t('flow.col.bytes'),
    width: '120px',
    align: 'right',
    render: (r) => formatBytes(r.bytes),
  });
  const packets = <T extends { packets: number }>(): Column<T> => ({
    key: 'packets',
    header: t('flow.col.packets'),
    width: '120px',
    align: 'right',
    render: (r) => r.packets.toLocaleString(),
  });
  const flowsCol = <T extends { flows: number }>(): Column<T> => ({
    key: 'flows',
    header: t('flowsPage.col.flows'),
    width: '100px',
    align: 'right',
    render: (r) => r.flows.toLocaleString(),
  });
  const nowMs = Date.now();

  const table = (() => {
    const common = { loading, empty: t('flow.none') };
    switch (view) {
      case 'exporters':
        return (
          <DataTable
            tableId="flows.exporters"
            rows={exporters}
            rowKey={(r) => r.node_id}
            columns={[
              {
                key: 'exporter',
                header: t('flowsPage.col.exporter'),
                width: '1.4fr',
                render: (r) => (
                  <EntityName
                    name={names.nodeName(r.node_id)}
                    id={r.node_id}
                    to={exporterFlowTabPath(r.node_id)}
                  />
                ),
              },
              {
                key: 'folder',
                header: t('flowsPage.col.folder'),
                width: '1fr',
                render: (r) => {
                  const g = names.nodeGroup(r.node_id);
                  return g ? names.groupName(g) : '';
                },
              },
              bytes<FlowExporterAgg>(),
              packets<FlowExporterAgg>(),
              flowsCol<FlowExporterAgg>(),
              {
                key: 'last',
                header: t('flowsPage.col.lastReceived'),
                width: '140px',
                render: (r) => {
                  const ago = relativeTimeMs(r.last_seen_unix_ms, nowMs);
                  return exporterIsStale(r.last_seen_unix_ms, nowMs) ? (
                    <Badge tone="warning">{ago}</Badge>
                  ) : (
                    ago
                  );
                },
              },
            ]}
            {...common}
          />
        );
      case 'conversations':
        return (
          <DataTable
            tableId="flows.conversations"
            rows={details}
            rowKey={(r) => `${r.node_id}|${r.src}|${r.dst}|${r.dst_port}|${r.proto}`}
            columns={[
              {
                key: 'src',
                header: t('flow.col.source'),
                width: '1fr',
                render: (r) => <span className="mono">{r.src}</span>,
              },
              {
                key: 'dst',
                header: t('flow.col.destination'),
                width: '1.2fr',
                render: (r) => (
                  <Stack gap={2}>
                    <span className="mono">{r.dst}</span>
                    {formatAsn(r.dst_asn, r.dst_as_name) && (
                      <span className="muted">{formatAsn(r.dst_asn, r.dst_as_name)}</span>
                    )}
                  </Stack>
                ),
              },
              {
                key: 'port',
                header: t('flowsPage.col.port'),
                width: '140px',
                render: (r) => `${portLabel(r.dst_port)} / ${protoName(r.proto)}`,
              },
              {
                key: 'seenOn',
                header: t('flowsPage.col.seenOn'),
                width: '1fr',
                render: (r) => (
                  <EntityName
                    name={names.nodeName(r.node_id)}
                    id={r.node_id}
                    to={exporterFlowTabPath(r.node_id)}
                  />
                ),
              },
              bytes<FlowDetail>(),
              packets<FlowDetail>(),
            ]}
            {...common}
          />
        );
      case 'sources':
        return (
          <DataTable
            tableId="flows.sources"
            rows={sources}
            rowKey={(r) => r.addr}
            columns={[
              {
                key: 'src',
                header: t('flow.col.source'),
                width: '1.4fr',
                render: (r) => (
                  <DrillLink to={drillTo('peer', r.addr)}>
                    <span className="mono">{r.addr}</span>
                  </DrillLink>
                ),
              },
              bytes<FlowTalker>(),
              packets<FlowTalker>(),
              flowsCol<FlowTalker>(),
            ]}
            {...common}
          />
        );
      case 'ports':
        return (
          <DataTable
            tableId="flows.ports"
            rows={ports}
            rowKey={(r) => String(r.port)}
            columns={[
              {
                key: 'port',
                header: t('flowsPage.col.port'),
                width: '1.4fr',
                render: (r) => (
                  <DrillLink to={drillTo('port', String(r.port))}>{portLabel(r.port)}</DrillLink>
                ),
              },
              bytes<FlowPortAgg>(),
              packets<FlowPortAgg>(),
              flowsCol<FlowPortAgg>(),
            ]}
            {...common}
          />
        );
      case 'as':
        return (
          <DataTable
            tableId="flows.as"
            rows={asAgg}
            rowKey={(r) => String(r.asn)}
            columns={[
              {
                key: 'as',
                header: t('flowsPage.col.as'),
                width: '1.4fr',
                render: (r) => (
                  <DrillLink to={drillTo('asn', String(r.asn))}>
                    {formatAsn(r.asn, r.name) ?? t('flow.as.unknown')}
                  </DrillLink>
                ),
              },
              bytes<FlowAsAgg>(),
              packets<FlowAsAgg>(),
              flowsCol<FlowAsAgg>(),
            ]}
            {...common}
          />
        );
    }
  })();

  const header = (
    <PageHeader
      title={t('nav:flows.all')}
      trail={[{ label: t('nav:sections.flows') }, { label: t('nav:flows.all') }]}
      actions={<RangeControl value={range} onChange={setRange} />}
    />
  );

  if (state === 'disabled' || state === 'scoped') {
    return (
      <Page layout="list">
        {header}
        <p className="muted">{state === 'disabled' ? t('flow.disabled') : t('flowsPage.scoped')}</p>
      </Page>
    );
  }

  return (
    <Page layout="list">
      {header}
      {error && <p className="error">{error}</p>}
      <Card title={t('flow.trend')}>
        {trend.timestamps.length > 0 ? (
          <MetricChart
            title={t('flow.trend')}
            timestamps={trend.timestamps}
            series={trend.series}
            xRange={xRange}
            height={200}
            yFormat={formatBytes}
            legendFormat={formatBytes}
          />
        ) : (
          <p className="muted">{t('flow.noTrend')}</p>
        )}
        {chartIgnoresFilters(filters) && <p className="muted">{t('flow.filter.chartHint')}</p>}
      </Card>
      <ListToolbar
        leading={
          <Segmented
            ariaLabel={t('flowsPage.viewAria')}
            value={view}
            onChange={setView}
            options={FLOW_VIEWS.map((v) => ({ value: v, label: t(`flowsPage.view.${v}`) }))}
          />
        }
        list={serverToolbarFilters(filterCols, { filters, setFilters })}
        labels={labels}
        menu
      />
      {table}
    </Page>
  );
}
