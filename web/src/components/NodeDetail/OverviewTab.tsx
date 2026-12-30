// SPDX-License-Identifier: AGPL-3.0-only
// Overview tab of the unified node detail. The compact core (per the redesign) is an ICMP section
// (RTT + packet loss) + a two-column facts grid. Below it sit the richer, relocated sections —
// Active alerts, Device health (CPU/Mem), and the generic metric cards filed by source (SNMP, one
// per built-in metric set, Other; ADR-046 Inc.8) — each of which self-hides when the node has no
// such data, so a simple ICMP-only node shows just the trend + facts, while a fully monitored
// device shows everything. Nothing from the old detail page is dropped, only restyled.
// The RTT chart followed the shared range control as of ADR-117; it was a fixed 30-minute sparkline
// before that, which on an ICMP-only node was the whole reason the period buttons looked broken.
// Since ADR-272 no section here draws that control: the node detail's tab row holds the only one,
// and every chart below and the availability graph follow it.

import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router-dom';
import { ActiveAlertList } from './ActiveAlertList';
import { collectionFaultNotice } from './collectionFault';
import { Badge } from '../ui/Badge';
import { EntityName } from '../ui/EntityName';
import { InfoPress } from '../ui/InfoTip';
import { InlineNotes } from '../ui/InlineNotes';
import { Facts } from '../ui/Facts';
import { Stack } from '../ui/Page';
import { Callout, SectionHead } from '../ui/Section';
import { isEntityResolved, useEntityNames } from '../ui/entityNames';
import { nodesPageHref } from '../../lib/entityHref';
import { api } from '../../services/api';
import { nodeProfileOf, type NodeProfile } from '../../lib/nodeProfile';
import { NEW_PROFILE_HREF } from '../../pages/collectionSetup';
import {
  deriveMem,
  formatBps,
  formatBytes,
  formatCount,
  formatDaysToExpiry,
  formatRtt,
  formatSi,
  formatTimestamp,
  deviceUptimeTicks,
  formatUptimeTicks,
  formatUtil,
  httpStatusLabel,
  httpStatusTone,
  metricUnitSuffix,
  pointsToSeries,
  scalarLabel,
  scalarValueFormat,
  severityColorVar,
  withUnit,
} from '../../lib/format';
import { groupPath } from '../../lib/nodeTree';
import { NODE_KIND_SPEC } from '../../lib/nodeKind';
import { poolFactLabel, polledByIsWarning, polledByLabel } from '../../lib/pool';
import type {
  MetricPoint,
  NodeAssignment,
  NodeDetail,
  NodeGroup,
  NodeStatus,
} from '../../types/api';
import { MetricChart } from '../MetricChart/MetricChart';
import {
  followedRow,
  limitRows,
  memHeadline,
  memRangeQuery,
  memRows,
  visibleRows,
  type MemRow,
  type RowValue,
} from './rowBreakdown';
import {
  cardUnit,
  claimedMetrics,
  hasAnyHealth,
  lastValue,
  METRIC_CARDS,
  overviewSections,
  resolveHealth,
  uncuratedCardScale,
  type MetricScale,
  type OverviewSection,
  type ResolvedHealth,
  type ResolvedMem,
  type ResolvedMetric,
} from './metricCards';
import { ICMP_LOSS_METRIC, kindCardClaims, MERAKI_CARD, URL_CARD } from './overviewClaims';
import { memPctSeries } from './overviewMetrics';
import {
  countAxisLabel,
  merakiApHistorySeries,
  merakiApRadioReadingsShown,
  merakiPairLine,
  merakiRadioLines,
  merakiTrafficSeries,
  merakiUplinkLines,
  merakiUplinkQualitySeries,
  merakiVpnLine,
  type MerakiRadioHistory,
  type MerakiRadioLine,
  type MerakiUplinkHistory,
  type MerakiUplinkLine,
  type MerakiVpnLine,
} from './merakiCard';
import { isMerakiAccessPoint } from '../../lib/nodeKind';
import { PALETTE } from '../MetricChart/palette';
import { mirrorAxisLabels } from '../../dashboard/widgets/interfaceTraffic';
import { overviewShowsIcmp, visibleFactRows, type FactRow } from './overviewFacts';
import { fetchNodeMetrics } from '../../lib/metricInventoryCache';
import { metricMeaningKey } from '../../lib/metricMeaning';
import { availabilityColorVar, certTone, httpToneVar } from './healthTone';
import { extractMetricKey, formatExtractedValue, metricsFromKey } from './urlExtracts';
import { resolveRange, type Range } from './RangeControl';
import { DnsHealth } from './DnsHealth';
import { AvailabilitySection } from './AvailabilitySection';
import { CheckConfigActions } from './CheckConfigActions';
import { useCan, useRangeStore } from '../../store';
import { useRefreshTick } from '../../lib/refreshTick';
import { addressText, hasAddress } from '../../lib/nodeAddress';
import { apAddress } from './apRows';
import './OverviewTab.css';

interface Props {
  node: NodeDetail;
  groups: NodeGroup[];
  status: NodeStatus | null;
  unreachable: boolean;
  /** Whether the viewer may reconfigure monitoring (ManageConfig). Gates the check-config edit. */
  canEdit?: boolean;
  /** Re-fetch the node after its check config changed, so the card shows what was just saved. */
  onChanged?: () => void;
}

export function OverviewTab({
  node,
  groups,
  status,
  unreachable,
  canEdit = false,
  onChanged,
}: Props) {
  // 'system' holds the failure reasons the stale-state notice quotes; named here so it is loaded.
  const { t } = useTranslation(['nodes', 'system']);
  const facts = useFacts(node, groups, unreachable);
  const fault = collectionFaultNotice(status);
  const faultService =
    fault?.kind === 'cloud_api' && node.cloud_device?.provider
      ? t(`cloud.provider.${node.cloud_device.provider}`, { ns: 'system' })
      : 'Meraki';
  return (
    <Stack gap={16} className="nd-overview">
      {/* First, because "has this node been up" is the question the page is opened with (ADR-223).
          Every kind has a liveness alert, so every kind gets the graph. */}
      <AvailabilitySection nodeId={node.id} />
      {/* Only an ordinary device is pinged at all — see `overviewShowsIcmp`. For the monitor kinds
          the equivalent chart lives in their own health card below, over their own metric. */}
      {overviewShowsIcmp(node.kind) && (
        <IcmpHealth kind={node.kind} nodeId={node.id} unreachable={unreachable} />
      )}

      {/* Above the facts grid, because a note is what a person wrote for the next person to read
          and the grid is what the machine knows. Two sections rather than one: a note and a set of
          labels are different things, and ui-conventions R8 is about not shelving them together.
          The note is written right here (ADR-239); an empty one shows only "Add note", and to a
          reader who may not write, nothing. */}
      <InlineNotes
        value={node.notes}
        canEdit={canEdit}
        errorFallback={t('err.saveNode')}
        placeholder={t('field.notesPlaceholder')}
        onSave={(notes) => api.setNodeNotes(node.id, notes)}
        onSaved={onChanged}
      />

      {/* Own labels and inherited ones as two marked groups, never one merged row: "why does this
          node carry JAPAN" has a different answer for each, and the answer for the second is a
          folder the operator has to go to in order to change it. The inherited group says which
          folder in words rather than only in a tooltip (ui-conventions R4). */}
      {((node.tags ?? []).length > 0 || (node.inherited_tags ?? []).length > 0) && (
        <Stack as="section" gap={8}>
          <SectionHead title={t('field.tags')} />
          {/* One box under the heading, so the inherited group keeps its own tighter spacing. */}
          <div>
            {(node.tags ?? []).length > 0 && (
              <div className="nd-tag-chips">
                {[...node.tags].sort((a, b) => a.localeCompare(b)).map((label) => (
                  <Badge tone="tag" key={label}>{label}</Badge>
                ))}
              </div>
            )}
            {(node.inherited_tags ?? []).length > 0 && (
              <>
                <div className="nd-tag-inherited-t">{t('field.tagsInheritedFrom')}</div>
                <div className="nd-tag-chips">
                  {[...node.inherited_tags].sort((a, b) => a.localeCompare(b)).map((label) => (
                    <Badge tone="tag" key={label}>{label}</Badge>
                  ))}
                </div>
              </>
            )}
          </div>
        </Stack>
      )}

      <Facts
        layout="grid"
        items={visibleFactRows(node.kind, node.snmp_configured).map((row) => {
          const f = facts[row];
          return {
            key: row,
            label: f.label,
            value: (
              <span className={`nd-fact-v${f.mono ? ' mono' : ''}${f.warn ? ' warn' : ''}`}>
                {f.value}
              </span>
            ),
          };
        })}
      />

      {/* The state above is the last one collected, not a current one (ADR-164 decision 18): the
          Meraki API is not answering this node's organization. There is one alert for that, and
          it is about the organization — so this node has none of its own, and without this line
          an `ok` from an hour ago reads exactly like an `ok` from a minute ago. */}
      {(fault?.kind === 'meraki_api' || fault?.kind === 'cloud_api') && (
        <Callout tone="warning" status>
          {fault.reasonKey
            ? t('overview.collectionFault', {
                service: faultService,
                org: fault.org,
                reason: t(fault.reasonKey, { ns: 'system', service: faultService }),
                since: formatTimestamp(fault.sinceUnixMs),
              })
            : t('overview.collectionFaultNoReason', {
                service: faultService,
                org: fault.org,
                since: formatTimestamp(fault.sinceUnixMs),
              })}
          {fault.orgPath && (
            <>
              {' '}
              <Link to={fault.orgPath}>{t('overview.collectionFaultLink')}</Link>
            </>
          )}
        </Callout>
      )}

      {/* No wireless controller has reported this access point lately (ADR-064 Inc.G), so the
          state above reads `unknown` — or stays down, if it was down when last heard of. Nothing is
          raised about the AP itself; this is what says why, and since when. No link: the "Wireless
          controller" row in the facts above already is one, narrowed to what this caller may see. */}
      {fault?.kind === 'wireless_controller' && (
        <Callout tone="warning" status>
          {t('overview.collectionFaultWireless', { since: formatTimestamp(fault.sinceUnixMs) })}
        </Callout>
      )}

      {status && status.alerts.length > 0 && (
        <Stack as="section" gap={8}>
          <SectionHead title={t('nav:alerts.active')} />
          <ActiveAlertList alerts={status.alerts} />
        </Stack>
      )}

      {/* Gated on `node.kind` — the kind the backend actually polls — not on which config happens
          to be non-null. A node can carry more than one of these rows (older ones predate the API
          guard that now refuses a second), and only one of them is ever probed; keying off the
          configs rendered a health card for every row, so a Meraki node could show a URL-monitor
          card whose metrics never arrive. The config check that follows is type narrowing. */}
      {node.kind === 'url' && node.url_check && (
        <UrlHealth
          nodeId={node.id}
          url={node.url_check.url}
          // The monitor's own rules are the only thing that knows which operator-named metrics
          // exist — they are not in any allowlist, by design (ADR-047 Inc.3).
          extracts={node.url_check.json_extract ?? []}
          actions={
            canEdit ? <CheckConfigActions nodeId={node.id} kind="url" onChanged={onChanged} /> : null
          }
        />
      )}
      {node.kind === 'dns' && node.dns_check && (
        <DnsHealth
          nodeId={node.id}
          check={node.dns_check}
          actions={
            canEdit ? <CheckConfigActions nodeId={node.id} kind="dns" onChanged={onChanged} /> : null
          }
        />
      )}
      {node.kind === 'meraki' && node.meraki_device && (
        <MerakiHealth nodeId={node.id} device={node.meraki_device} pair={node.meraki_pair} />
      )}
      <DeviceHealth nodeId={node.id} />
      <OverviewSections node={node} />
    </Stack>
  );
}

/** ICMP: the round-trip time and, when the node reports it, the packet-loss share — two cards
 *  over the shared chart window.
 *
 *  It was a fixed last-30-minute sparkline fed from `NodeDetail`'s liveness fetch, which is what
 *  made the range selector look dead on an ICMP-only node: the only chart on its Overview ignored
 *  the buttons — and Device health and the generic sections both self-hide there, so that tab in
 *  fact carried no range control at all. It has its own fetch now (ADR-117 decision 6), and since
 *  ADR-046 Inc.8 both charts are the same `MetricCard` every other section draws, so the loss
 *  share is drawn once, here, instead of under a "System (SNMP)" heading below — and the RTT is
 *  no longer drawn twice.
 *
 *  ⚠️ `NodeDetail` keeps its 30-minute fetch. That one is the source of the header's "seen …", not
 *  of this chart; widening it would coarsen the step (120s over 7d) and make "last seen" up to two
 *  minutes stale.
 *
 *  The RTT metric comes from `NODE_KIND_SPEC` rather than being spelled `icmp_rtt_ms` here.
 *  `overviewShowsIcmp` admits only `device`, so it is always that today — but which metric means
 *  "we heard from this kind" is already written down in one place. The loss card is offered only
 *  when the inventory has the metric with data, the rule every generic card follows; the RTT card
 *  is always drawn, because this section *is* the liveness chart and an empty one says
 *  "unreachable" in words. */
function IcmpHealth({
  kind,
  nodeId,
  unreachable,
}: {
  kind: NodeDetail['kind'];
  nodeId: string;
  unreachable: boolean;
}) {
  const { t } = useTranslation('nodes');
  // The tab row's control sets it (ADR-272); this section only reads it.
  const range = useRangeStore((s) => s.range);
  const metric = NODE_KIND_SPEC[kind].livenessMetric;
  const [hasLoss, setHasLoss] = useState(false);

  useEffect(() => {
    let cancelled = false;
    // Through the shared cache: this, Device health and the generic sections make one request.
    fetchNodeMetrics(nodeId)
      .then((items) => {
        if (cancelled) return;
        setHasLoss(items.some((i) => i.metric === ICMP_LOSS_METRIC && i.status !== 'no_data'));
      })
      // Device health below is where a failed inventory read is reported; here it only means the
      // loss series is not offered.
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [nodeId]);

  const rtt: ResolvedMetric = { metric, read: { kind: 'latest' }, chart: { kind: 'range' } };
  const loss: ResolvedMetric = {
    metric: ICMP_LOSS_METRIC,
    read: { kind: 'latest' },
    chart: { kind: 'range' },
  };
  return (
    <Stack as="section" gap={8}>
      <SectionHead
        title={t('overview.family.icmp')}
      />
      <div className="nd-health-metrics">
        <MetricCard
          nodeId={nodeId}
          label={t('overview.icmpRtt')}
          scale="count"
          unit={metricUnitSuffix(metric) ?? undefined}
          format={formatRtt}
          emptyText={unreachable ? t('overview.unreachableDash') : t('overview.noRttHistory')}
          resolved={rtt}
          range={range}
        />
        {hasLoss && (
          <MetricCard
            nodeId={nodeId}
            label={t('overview.icmpLoss')}
            scale="percent"
            resolved={loss}
            range={range}
          />
        )}
      </div>
    </Stack>
  );
}

/** URL-monitor health: availability (`http_up`), the last HTTP status code, the response time, and
 *  (for HTTPS) the TLS certificate's days-to-expiry. Mirrors the Device-health card layout;
 *  self-refreshes. Shown only for URL-monitor nodes (the caller guards on `node.url_check`).
 *
 *  The response time is time-to-response-headers, not time-to-body-complete — the probe never reads
 *  the body. The label says so, because "response time" otherwise reads as the whole transfer. */
function UrlHealth({
  nodeId,
  url,
  extracts,
  actions,
}: {
  nodeId: string;
  url: string;
  extracts: { metric: string; path: string }[];
  actions?: React.ReactNode;
}) {
  const { t } = useTranslation('nodes');
  const range = useRangeStore((s) => s.range);
  const tick = useRefreshTick();
  const [up, setUp] = useState<number | null>(null);
  const [statusCode, setStatusCode] = useState<number | null>(null);
  const [certDays, setCertDays] = useState<number | null>(null);
  const [responseMs, setResponseMs] = useState<number | null>(null);
  const [series, setSeries] = useState<{ timestamps: number[]; values: number[] }>({
    timestamps: [],
    values: [],
  });
  const [responseSeries, setResponseSeries] = useState<{ timestamps: number[]; values: number[] }>({
    timestamps: [],
    values: [],
  });
  const [bodyMatch, setBodyMatch] = useState<number | null>(null);
  const [bodyTruncated, setBodyTruncated] = useState<number | null>(null);
  // Keyed by metric name — a rule whose path found nothing records no sample at all, so a missing
  // entry here is the honest "no reading", not a zero (ADR-047 decision 3).
  const [extracted, setExtracted] = useState<Record<string, number>>({});
  const [win, setWin] = useState<[number, number] | null>(null);

  // The rule list drives the fetch, so it must be a stable dependency rather than a new array
  // identity on every render — otherwise the effect re-runs forever. Key and parse are one pair in
  // `urlExtracts.ts`; they used to be two independent spellings here and disagreed.
  const extractNames = extractMetricKey(extracts);

  useEffect(() => {
    let cancelled = false;
    const load = () => {
      const { from, to } = resolveRange(range);
      void Promise.allSettled([
        api.getNodeMetric(nodeId, URL_CARD.up),
        api.getNodeMetric(nodeId, URL_CARD.status),
        api.getNodeMetric(nodeId, URL_CARD.cert),
        api.getNodeMetricRange(nodeId, URL_CARD.status, { from, to }),
        api.getNodeMetric(nodeId, URL_CARD.responseMs),
        api.getNodeMetricRange(nodeId, URL_CARD.responseMs, { from, to }),
        api.getNodeMetric(nodeId, URL_CARD.bodyMatch),
        api.getNodeMetric(nodeId, URL_CARD.bodyTruncated),
      ]).then(([u, s, c, r, rt, rtr, bm, bt]) => {
        if (cancelled) return;
        setUp(u.status === 'fulfilled' ? u.value.value : null);
        setStatusCode(s.status === 'fulfilled' ? s.value.value : null);
        setCertDays(c.status === 'fulfilled' ? c.value.value : null);
        setSeries(
          r.status === 'fulfilled' ? pointsToSeries(r.value.points) : { timestamps: [], values: [] },
        );
        setResponseMs(rt.status === 'fulfilled' ? rt.value.value : null);
        setResponseSeries(
          rtr.status === 'fulfilled'
            ? pointsToSeries(rtr.value.points)
            : { timestamps: [], values: [] },
        );
        setBodyMatch(bm.status === 'fulfilled' ? bm.value.value : null);
        setBodyTruncated(bt.status === 'fulfilled' ? bt.value.value : null);
        setWin([from, to]);
      });
      const names = metricsFromKey(extractNames);
      if (names.length > 0) {
        void Promise.allSettled(names.map((m) => api.getNodeMetric(nodeId, m))).then((rs) => {
          if (cancelled) return;
          const next: Record<string, number> = {};
          rs.forEach((r, i) => {
            // A rule that has never produced a sample simply has no key — the card is then absent
            // rather than showing a 0 the monitor never observed.
            if (r.status === 'fulfilled' && r.value.value != null) next[names[i]] = r.value.value;
          });
          setExtracted(next);
        });
      } else {
        setExtracted({});
      }
    };
    load();
    return () => {
      cancelled = true;
    };
  }, [nodeId, range, tick, extractNames]);

  const code = statusCode == null ? null : Math.round(statusCode);

  return (
    <Stack as="section" gap={8}>
      <SectionHead
        title={t('overview.urlMonitor')}
        actions={actions}
      />
      <Stack gap={12}>
        <div className="nd-fact-v mono nd-url-target">{url}</div>
        <div className="nd-health-metrics">
          <div className="nd-health-metric">
            <div className="nd-health-metric-head">
              <span className="nd-health-metric-label">{t('overview.availability')}</span>
              <span
                className="nd-health-metric-value"
                style={{ color: availabilityColorVar(up) }}
              >
                {up == null ? '—' : up === 1 ? t('overview.up') : t('overview.down')}
              </span>
            </div>
            <div className="nd-url-status-line">
              {code == null ? (
                <span className="nd-muted">{t('overview.noResponse')}</span>
              ) : (
                <span style={{ color: httpToneVar(httpStatusTone(code)) }}>
                  HTTP {code} · {httpStatusLabel(code)}
                </span>
              )}
            </div>
            {series.timestamps.length > 0 && (
              <MetricChart
                title=""
                timestamps={series.timestamps}
                values={series.values}
                yFormat={(v) => `${Math.round(v)}`}
                legendFormat={(v) => `HTTP ${Math.round(v)}`}
                xRange={win ?? undefined}
              />
            )}
          </div>
          {/* Absent while the endpoint is unreachable — the poller writes no response time when
              there was no response, so the card disappears rather than showing the timeout. */}
          {responseMs != null && (
            <div className="nd-health-metric">
              <div className="nd-health-metric-head">
                <span className="nd-health-metric-label">{t('overview.responseTime')}</span>
                <span className="nd-health-metric-value">{Math.round(responseMs)} ms</span>
              </div>
              {responseSeries.timestamps.length > 0 && (
                <MetricChart
                  title=""
                  timestamps={responseSeries.timestamps}
                  values={responseSeries.values}
                  yFormat={(v) => `${Math.round(v)} ms`}
                  legendFormat={(v) => `${Math.round(v)} ms`}
                  xRange={win ?? undefined}
                />
              )}
            </div>
          )}
          {/* Only for a monitor that carries a content rule — the poller emits nothing otherwise.
              A 0 has two causes and the operator needs to know which: the keyword really was
              wrong, or the page outgrew its read budget so the rule could not be decided. The
              truncation line is the only thing that tells them apart. */}
          {bodyMatch != null && (
            <div className="nd-health-metric">
              <div className="nd-health-metric-head">
                <span className="nd-health-metric-label">{t('overview.bodyMatch')}</span>
                <span
                  className="nd-health-metric-value"
                  style={{ color: httpToneVar(bodyMatch === 1 ? 'up' : 'critical') }}
                >
                  {bodyMatch === 1 ? t('overview.bodyMatchOk') : t('overview.bodyMatchFailed')}
                </span>
              </div>
              {bodyTruncated === 1 && (
                <div className="nd-url-status-line">
                  <span className="nd-muted">{t('overview.bodyTruncated')}</span>
                </div>
              )}
            </div>
          )}
          {/* Operator-named values lifted out of the JSON body. The label is the metric name the
              operator chose — there is nothing to translate, and inventing a prettier one would
              hide the string they have to type into a threshold. A rule with no reading yet is
              simply absent (the poller records nothing rather than a zero). */}
          {extracts.map((e) =>
            extracted[e.metric] == null ? null : (
              <div className="nd-health-metric" key={e.metric}>
                <div className="nd-health-metric-head">
                  <span className="nd-health-metric-label mono">{e.metric}</span>
                  <span className="nd-health-metric-value">
                    {formatExtractedValue(extracted[e.metric])}
                  </span>
                </div>
                <div className="nd-url-status-line">
                  <span className="nd-muted mono">{e.path}</span>
                </div>
              </div>
            ),
          )}
          {certDays != null && (
            <div className="nd-health-metric">
              <div className="nd-health-metric-head">
                <span className="nd-health-metric-label">{t('overview.tlsCertificate')}</span>
                <span
                  className="nd-health-metric-value"
                  style={{ color: httpToneVar(certTone(certDays)) }}
                >
                  {formatDaysToExpiry(certDays)}
                </span>
              </div>
            </div>
          )}
        </div>
      </Stack>
    </Stack>
  );
}

/** A radio utilization chart's fixed axis. One array for the module, never a literal at the call
 *  site: `MetricChart` compares `yRange` by reference and redraws on a new one. */
const PCT_Y_RANGE: [number, number] = [0, 100];

/** Cisco Meraki device health (ADR-164 Inc.13 and 14): availability (`meraki_device_up`), an MX's Auto
 *  VPN reach and warm-spare pair as tiles, its WAN uplinks as one row each (state, loss, latency,
 *  average send and receive), and the WAN traffic those rows were stored as, charted over the range. Shown only for
 *  Meraki nodes (the caller guards on `node.meraki_device`). What each line says is decided in
 *  `merakiCard.ts`.
 *
 *  ⚠️ **Not the shared `.nd-health-metric` layout** (decision 27). That one puts the label and the value
 *  side by side with a 24px value that never wraps — right for one number, and exactly what pushed
 *  "Standby · sent 14.1 kbps / received …" over the next tile. A tile here stacks the label over a
 *  value that may wrap, and the uplinks are a table whose numbers never wrap while the name shrinks.
 *
 *  The chart asks Meraki nothing: it reads back what each collect already stored. */
function MerakiHealth({
  nodeId,
  device,
  pair,
}: {
  nodeId: string;
  device: NonNullable<NodeDetail['meraki_device']>;
  pair: NodeDetail['meraki_pair'];
}) {
  const { t } = useTranslation('nodes');
  const tick = useRefreshTick();
  const range = useRangeStore((s) => s.range);
  const [up, setUp] = useState<number | null>(null);
  const [uplinks, setUplinks] = useState<MerakiUplinkLine[]>([]);
  const [vpn, setVpn] = useState<MerakiVpnLine | null>(null);
  const [history, setHistory] = useState<MerakiUplinkHistory[]>([]);
  const [win, setWin] = useState<[number, number] | null>(null);
  const [clients, setClients] = useState<number | null>(null);
  const [ssids, setSsids] = useState<number | null>(null);
  const [radios, setRadios] = useState<MerakiRadioLine[]>([]);
  const [apHistory, setApHistory] = useState<{
    clients: MetricPoint[];
    ssids: MetricPoint[];
    radios: MerakiRadioHistory[];
  }>({ clients: [], ssids: [], radios: [] });
  const [apWin, setApWin] = useState<[number, number] | null>(null);
  const appliance = device.product_type === 'appliance';
  const accessPoint = isMerakiAccessPoint(device.product_type);

  useEffect(() => {
    let cancelled = false;
    const load = () => {
      const { from, to } = resolveRange(range);
      void Promise.allSettled([
        api.getNodeMetric(nodeId, MERAKI_CARD.up),
        api.getNodeMetric(nodeId, MERAKI_CARD.sentBps, { agg: 'max', rows: true }),
        api.getNodeMetric(nodeId, MERAKI_CARD.recvBps, { agg: 'max', rows: true }),
        api.getNodeMetric(nodeId, MERAKI_CARD.status, { agg: 'max', rows: true }),
        api.getNodeMetric(nodeId, MERAKI_CARD.vpnHubsReachable),
        api.getNodeMetric(nodeId, MERAKI_CARD.vpnHubsUnreachable),
        api.getNodeMetric(nodeId, MERAKI_CARD.vpnSpokesUnreachable),
        api.getNodeMetric(nodeId, MERAKI_CARD.lossPct, { agg: 'max', rows: true }),
        api.getNodeMetric(nodeId, MERAKI_CARD.latencyMs, { agg: 'max', rows: true }),
      ]).then(([u, s, r, st, hr, hu, su, lo, la]) => {
        if (cancelled) return;
        const value = (p: typeof hr) => (p.status === 'fulfilled' ? p.value.value : null);
        setVpn(merakiVpnLine(value(hr), value(hu), value(su)));
        setUp(u.status === 'fulfilled' ? u.value.value : null);
        const lines = merakiUplinkLines(
          s.status === 'fulfilled' ? (s.value.rows ?? []) : [],
          r.status === 'fulfilled' ? (r.value.rows ?? []) : [],
          st.status === 'fulfilled' ? (st.value.rows ?? []) : [],
          lo.status === 'fulfilled' ? (lo.value.rows ?? []) : [],
          la.status === 'fulfilled' ? (la.value.rows ?? []) : [],
        );
        setUplinks(lines);
        // The charts' uplinks are the ones the rows read just named — each uplink's four series
        // (traffic both ways, loss, latency), by its row key. A read that fails costs that series,
        // not the chart.
        const per = [MERAKI_CARD.sentBps, MERAKI_CARD.recvBps, MERAKI_CARD.lossPct, MERAKI_CARD.latencyMs];
        void Promise.allSettled(
          lines.flatMap((l) => per.map((m) => api.getNodeMetricRange(nodeId, m, { from, to, row: l.row }))),
        ).then((ranges) => {
          if (cancelled) return;
          const points = (i: number) => {
            const p = ranges[i];
            return p.status === 'fulfilled' ? p.value.points : [];
          };
          const n = per.length;
          setHistory(
            lines.map((l, i) => ({
              row: l.row,
              name: l.name,
              sent: points(n * i),
              recv: points(n * i + 1),
              loss: points(n * i + 2),
              latency: points(n * i + 3),
            })),
          );
          setWin([from, to]);
        });
      });
    };
    load();
    return () => {
      cancelled = true;
    };
  }, [nodeId, tick, range]);

  // A Meraki access point's readings (ADR-168): asked only of one, so an MX or a switch card makes
  // no request for a number it can never have.
  useEffect(() => {
    if (!accessPoint) return;
    let cancelled = false;
    void Promise.allSettled([
      api.getNodeMetric(nodeId, MERAKI_CARD.clients),
      api.getNodeMetric(nodeId, MERAKI_CARD.ssids),
      api.getNodeMetric(nodeId, MERAKI_CARD.radioUtil, { agg: 'max', rows: true }),
      api.getNodeMetric(nodeId, MERAKI_CARD.radioNonWifi, { agg: 'max', rows: true }),
      api.listNodeInterfaces(nodeId),
    ]).then(([c, s, u, n, ifs]) => {
      if (cancelled) return;
      setClients(c.status === 'fulfilled' ? c.value.value : null);
      setSsids(s.status === 'fulfilled' ? s.value.value : null);
      const names = new Map<number, string>(
        ifs.status === 'fulfilled'
          ? ifs.value.flatMap((i) => (i.if_name ? [[i.ifindex, i.if_name] as [number, string]] : []))
          : [],
      );
      const lines = merakiRadioLines(
        u.status === 'fulfilled' ? (u.value.rows ?? []) : [],
        n.status === 'fulfilled' ? (n.value.rows ?? []) : [],
        names,
      );
      setRadios(lines);
      // The history charts read back what each collect stored: the two counts, and each radio's
      // two series by its row key — the radios the rows read just named, offline or not. A read
      // that fails costs that line, not the chart.
      const { from, to } = resolveRange(range);
      const points = (p: PromiseSettledResult<{ points: MetricPoint[] }>) =>
        p.status === 'fulfilled' ? p.value.points : [];
      void Promise.allSettled([
        api.getNodeMetricRange(nodeId, MERAKI_CARD.clients, { from, to }),
        api.getNodeMetricRange(nodeId, MERAKI_CARD.ssids, { from, to }),
        ...lines.flatMap((l) => [
          api.getNodeMetricRange(nodeId, MERAKI_CARD.radioUtil, { from, to, row: l.row }),
          api.getNodeMetricRange(nodeId, MERAKI_CARD.radioNonWifi, { from, to, row: l.row }),
        ]),
      ]).then(([hc, hs, ...hr]) => {
        if (cancelled) return;
        setApHistory({
          clients: points(hc),
          ssids: points(hs),
          radios: lines.map((l, i) => ({
            row: l.row,
            band: l.band,
            util: points(hr[2 * i]),
            nonWifi: points(hr[2 * i + 1]),
          })),
        });
        setApWin([from, to]);
      });
    });
    return () => {
      cancelled = true;
    };
  }, [nodeId, tick, accessPoint, range]);

  const pairLine = merakiPairLine(pair);
  // An access point the Dashboard reports offline has no live SSID count or radio utilization:
  // the collect stops writing them, and the latest-value read would otherwise draw the last ones
  // beside "Offline" for half an hour (ADR-168 decision 4).
  const radioReadings = merakiApRadioReadingsShown(up);
  // Memoised on what they are built from: `MetricChart` keys its data effect on these arrays by
  // reference, so building them afresh on every render redrew up to three charts per render.
  const apCharts = useMemo(
    () =>
      merakiApHistorySeries(apHistory.clients, apHistory.ssids, apHistory.radios, PALETTE, {
        clients: t('overview.apSeries.clients'),
        ssids: t('overview.apSeries.ssids'),
        nonWifi: (band) => t('overview.apSeries.nonWifi', { band }),
      }),
    [apHistory, t],
  );
  const traffic = useMemo(
    () =>
      merakiTrafficSeries(history, PALETTE, {
        sent: t('overview.trafficAxis.sent'),
        recv: t('overview.trafficAxis.received'),
      }),
    [history, t],
  );
  const quality = useMemo(() => merakiUplinkQualitySeries(history, PALETTE), [history]);

  return (
    <Stack as="section" gap={8}>
      <SectionHead title="Cisco Meraki" />
      <Stack gap={12}>
        <div className="nd-fact-v mono nd-url-target">
          {t('overview.merakiIdentity', { productType: device.product_type, serial: device.serial })}
        </div>
        <Stack gap={16}>
          <div className="nd-mk-tiles">
            <div className="nd-mk-tile">
              <div className="nd-mk-tile-label">{t('overview.availability')}</div>
              <div className="nd-mk-tile-value" style={{ color: availabilityColorVar(up) }}>
                {up == null ? '—' : up === 1 ? t('overview.online') : t('overview.offline')}
              </div>
            </div>
            {vpn && !pairLine?.vpnNotRead && (
              <div className="nd-mk-tile">
                <div className="nd-mk-tile-label">{t('overview.vpn')}</div>
                <div
                  className="nd-mk-tile-value"
                  style={vpn.tone === 'ok' ? undefined : { color: severityColorVar(vpn.tone) }}
                >
                  {vpn.total > 0 && t('overview.vpnHubs', { reached: vpn.reached, total: vpn.total })}
                  {vpn.total > 0 && vpn.spokesDown != null ? ' · ' : ''}
                  {vpn.spokesDown != null ? t('overview.vpnSpokesDown', { count: vpn.spokesDown }) : ''}
                </div>
              </div>
            )}
            {pairLine?.vpnNotRead && (
              <div className="nd-mk-tile">
                <div className="nd-mk-tile-label">{t('overview.vpn')}</div>
                <div className="nd-mk-tile-value">—</div>
                <div className="nd-mk-tile-sub">{t('overview.vpnNotRead')}</div>
              </div>
            )}
            {pairLine && (
              <div className="nd-mk-tile">
                <div className="nd-mk-tile-label">{t('overview.warmSpare')}</div>
                <div
                  className="nd-mk-tile-value"
                  style={
                    pairLine.tone && pairLine.tone !== 'ok'
                      ? { color: severityColorVar(pairLine.tone) }
                      : undefined
                  }
                >
                  {t(`overview.pairState.${pairLine.state}`)}
                </div>
                {/* Two lines, each naming whose role it is: "Primary · partner X (Spare)" left the
                    reader to work out that the first word was this MX's. "(configured)" because it
                    is the role set in the Dashboard, not which MX is carrying traffic — that is the
                    state above. The partner's name is device-supplied, so the line is assembled
                    from parts rather than passed through `Trans`, which would parse a name that
                    looks like a tag. */}
                <div className="nd-mk-tile-sub">
                  {t('overview.pairSelf', { role: t(`overview.haRole.${pairLine.role}`) })}
                </div>
                <div className="nd-mk-tile-sub">
                  {pairLine.partner ? (
                    <>
                      {t('overview.pairPartnerLabel')}{' '}
                      {pairLine.partner.nodeId ? (
                        <Link
                          to={nodesPageHref({ kind: 'node', id: pairLine.partner.nodeId })}
                          title={pairLine.partner.name}
                        >
                          {pairLine.partner.name}
                        </Link>
                      ) : (
                        pairLine.partner.name
                      )}
                      {pairLine.partner.role &&
                        t('overview.pairPartnerRole', {
                          role: t(`overview.haRole.${pairLine.partner.role}`),
                        })}
                    </>
                  ) : (
                    t('overview.pairPartnerNone')
                  )}
                </div>
              </div>
            )}
            {accessPoint && (
              <>
                <div className="nd-mk-tile">
                  <div className="nd-mk-tile-label">{t('overview.merakiClients')}</div>
                  <div className="nd-mk-tile-value">{clients == null ? '—' : formatCount(clients)}</div>
                </div>
                <div className="nd-mk-tile">
                  <div className="nd-mk-tile-label">{t('overview.merakiSsids')}</div>
                  <div className="nd-mk-tile-value">
                    {ssids == null || !radioReadings ? '—' : formatCount(ssids)}
                  </div>
                </div>
                {(radioReadings ? radios : []).map((r) => (
                  <div className="nd-mk-tile" key={r.row}>
                    <div className="nd-mk-tile-label">
                      {t('overview.merakiChannelUtil', { band: r.band })}
                    </div>
                    <div className="nd-mk-tile-value">{formatUtil(r.utilPct)}</div>
                    {r.nonWifiPct != null && (
                      <div className="nd-mk-tile-sub">
                        {t('overview.merakiNonWifi', { pct: formatUtil(r.nonWifiPct) })}
                      </div>
                    )}
                  </div>
                ))}
              </>
            )}
            {uplinks.length === 0 && appliance && (
              <div className="nd-mk-tile">
                <div className="nd-mk-tile-label">{t('overview.wanTraffic')}</div>
                <div className="nd-mk-tile-value">—</div>
              </div>
            )}
          </div>
          {uplinks.length > 0 && (
            <div className="nd-mk-uplinks" role="table" aria-label={t('overview.wanTraffic')}>
              <div className="nd-mk-uplink nd-mk-uplink-head" role="row">
                <span role="columnheader">{t('overview.uplinkCols.uplink')}</span>
                <span role="columnheader">{t('overview.uplinkCols.state')}</span>
                <span role="columnheader" className="nd-mk-num">
                  {t('overview.uplinkCols.loss')}
                </span>
                <span role="columnheader" className="nd-mk-num">
                  {t('overview.uplinkCols.latency')}
                </span>
                <span role="columnheader" className="nd-mk-num">
                  {t('overview.uplinkCols.sent')}
                </span>
                <span role="columnheader" className="nd-mk-num">
                  {t('overview.uplinkCols.received')}
                </span>
              </div>
              {uplinks.map((l) => (
                <div className="nd-mk-uplink" role="row" key={l.row}>
                  <span role="cell" className="nd-mk-uplink-name" title={l.name}>
                    {l.name}
                  </span>
                  <span
                    role="cell"
                    style={l.state === 'failed' ? { color: severityColorVar('critical') } : undefined}
                  >
                    {l.state ? t(`overview.uplinkState.${l.state}`) : '—'}
                  </span>
                  <span role="cell" className="nd-mk-num">
                    {formatUtil(l.lossPct)}
                  </span>
                  <span role="cell" className="nd-mk-num">
                    {l.latencyMs == null ? '—' : formatRtt(l.latencyMs)}
                  </span>
                  <span role="cell" className="nd-mk-num">
                    {l.sentBps == null ? '—' : formatBps(l.sentBps)}
                  </span>
                  <span role="cell" className="nd-mk-num">
                    {l.recvBps == null ? '—' : formatBps(l.recvBps)}
                  </span>
                </div>
              ))}
            </div>
          )}
          {accessPoint && apCharts.counts.timestamps.length > 0 && (
            <div className="nd-mk-chart">
              <div className="nd-mk-tile-label">{t('overview.apCountsChart')}</div>
              <MetricChart
                title=""
                timestamps={apCharts.counts.timestamps}
                series={apCharts.counts.series}
                xRange={apWin ?? undefined}
                yFormat={(v) => countAxisLabel(v, formatCount)}
                legendFormat={(v) => formatCount(v)}
              />
            </div>
          )}
          {accessPoint && apCharts.util.timestamps.length > 0 && (
            <div className="nd-mk-chart">
              <div className="nd-mk-tile-label">{t('overview.apUtilChart')}</div>
              <MetricChart
                title=""
                timestamps={apCharts.util.timestamps}
                series={apCharts.util.series}
                xRange={apWin ?? undefined}
                yRange={PCT_Y_RANGE}
                yFormat={(v) => formatUtil(v)}
                legendFormat={(v) => formatUtil(v)}
              />
            </div>
          )}
          {traffic.timestamps.length > 0 && (
            <div className="nd-mk-chart">
              <div className="nd-mk-tile-label">{t('overview.wanTraffic')}</div>
              <MetricChart
                title=""
                timestamps={traffic.timestamps}
                series={traffic.series}
                xRange={win ?? undefined}
                yFormat={(v) => formatSi(Math.abs(v))}
                legendFormat={(v) => formatBps(Math.abs(v))}
                mirrored={mirrorAxisLabels({
                  in: t('overview.trafficAxis.received'),
                  out: t('overview.trafficAxis.sent'),
                })}
              />
            </div>
          )}
          {quality.latency.timestamps.length > 0 && (
            <div className="nd-mk-chart">
              <div className="nd-mk-tile-label">{t('overview.wanLatency')}</div>
              <MetricChart
                title=""
                timestamps={quality.latency.timestamps}
                series={quality.latency.series}
                xRange={win ?? undefined}
                yRange={quality.latency.yRange}
                yFormat={(v) => `${formatSi(v)} ms`}
                legendFormat={formatRtt}
              />
            </div>
          )}
          {quality.loss.timestamps.length > 0 && (
            <div className="nd-mk-chart">
              <div className="nd-mk-tile-label">{t('overview.wanLoss')}</div>
              <MetricChart
                title=""
                timestamps={quality.loss.timestamps}
                series={quality.loss.series}
                xRange={win ?? undefined}
                yRange={quality.loss.yRange}
                yFormat={(v) => formatUtil(v)}
                legendFormat={(v) => formatUtil(v)}
              />
            </div>
          )}
        </Stack>
      </Stack>
    </Stack>
  );
}

interface Fact {
  label: string;
  /** A node, not a string: the wireless-controller row is a link to the controller's own pane. */
  value: ReactNode;
  mono?: boolean;
  /** Render the value as a warning (paired with text, never colour alone). */
  warn?: boolean;
}

/** Resolve every facts-grid row for a node: group breadcrumb, poll-pool + current poller, address,
 *  maker/model, the profile/credential names (looked up by id), the parent-node name, uptime and
 *  the DNS resolver.
 *
 *  Returns all of them keyed by [`FactRow`] — the caller renders `visibleFactRows(kind, snmpConfigured)`. Building
 *  the full record and filtering at render (rather than assembling a per-kind array here) is what
 *  makes the map exhaustive to the compiler: a new row cannot be added without a value. */
function useFacts(
  node: NodeDetail,
  groups: NodeGroup[],
  unreachable: boolean,
): Record<FactRow, Fact> {
  const { t } = useTranslation('nodes');
  const [profile, setProfile] = useState<NodeProfile | null>(null);
  const canConfig = useCan('manage_config');
  const [credentialName, setCredentialName] = useState<string | null>(null);
  const [uptime, setUptime] = useState<string | null>(null);
  const [assignment, setAssignment] = useState<NodeAssignment | undefined>(undefined);

  // The rows a kind does not show are not fetched for. `visibleFactRows` is the one place that
  // decides, so a row and the request that fills it cannot disagree about whether it is needed.
  const rows = visibleFactRows(node.kind, node.snmp_configured);
  const wantsCredential = rows.includes('credential');
  const wantsUptime = rows.includes('uptime');

  useEffect(() => {
    let cancelled = false;
    if (node.profile_id) {
      api
        .listProfiles()
        .then((ps) => !cancelled && setProfile(nodeProfileOf(ps, node.profile_id)))
        .catch(() => undefined);
    } else setProfile(null);
    if (node.credential_id && wantsCredential) {
      api
        .listCredentials()
        .then(
          (cs) =>
            !cancelled && setCredentialName(cs.find((c) => c.id === node.credential_id)?.name ?? null),
        )
        .catch(() => undefined);
    } else setCredentialName(null);
    return () => {
      cancelled = true;
    };
  }, [node.profile_id, node.credential_id, wantsCredential]);

  // Uptime from the SNMP sysUpTime scalar (TimeTicks), and from the engine time where the device's
  // profile collects it: sysUpTime runs out after 497 days (ADR-048 Inc.2). Only asked for when the row is shown — the
  // monitor kinds and a device with no SNMP binding are never SNMP-walked, so this could only ever
  // 404 for them.
  useEffect(() => {
    let cancelled = false;
    setUptime(null);
    if (!wantsUptime) return;
    Promise.all([
      api.getNodeMetric(node.id, 'snmp_sys_uptime_ticks'),
      api.getNodeMetric(node.id, 'snmp_engine_time_seconds').catch(() => null),
    ])
      .then(([sys, engine]) => {
        if (cancelled) return;
        setUptime(formatUptimeTicks(deviceUptimeTicks(sys.value, engine?.value ?? null)));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [node.id, wantsUptime]);

  // Effective pool + current poller (ADR-009/020). Live coordinator state, so it is its own read
  // rather than part of the node row; an older core without the endpoint just leaves it undefined
  // and both facts render an em dash.
  useEffect(() => {
    let cancelled = false;
    setAssignment(undefined);
    api
      .getNodeAssignment(node.id)
      .then((a) => !cancelled && setAssignment(a))
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
    // The pool and the folder (which the pool inherits from) are in the deps because an edit no
    // longer remounts this tab (ADR-203): the read has to notice them changing by itself.
  }, [node.id, node.pool, node.group_id]);

  const path = groupPath(groups, node.group_id ?? null);
  const groupName = (id: string) => groups.find((g) => g.id === id)?.name;
  // Null for an AP whose serving controller is outside the caller's scope: `node_wireless` blanks
  // the id rather than naming a node the token may not see.
  const ap = node.wireless?.ap;
  const controllerNode = ap?.controller_node_id ?? null;
  return {
    group: { label: t('field.group'), value: path.length ? path.join(' / ') : t('ungrouped') },
    // Placement facts sit together: which folder, which pool, which poller.
    pool: { label: t('field.pool'), value: poolFactLabel(assignment, groupName, t), mono: true },
    // An imported AP is collected by its controller, and *which* controller is the half worth
    // printing: every number on this page comes from that one, and since the AP is filed in the
    // controller's own folder nothing else here identifies it (ADR-064 Inc.B2 rework). So the row
    // is relabelled and names it. An em dash means no controller has reported this AP in service
    // yet — the only state in which "Its wireless controller" was ever the whole answer.
    polledBy:
      node.kind === 'wireless_ap'
        ? {
            label: t('field.wirelessController'),
            value: controllerNode ? <ControllerFact id={controllerNode} /> : '—',
          }
        : {
            label: t('field.polledBy'),
            value: polledByLabel(assignment?.polled_by, t),
            mono: assignment?.polled_by.state === 'assigned',
            warn: polledByIsWarning(assignment?.polled_by),
          },
    address: {
      label: t('field.ipAddress'),
      // An AP working away from its static address shows both (ADR-064 Inc.I).
      value: ap?.static_ip_moved_from
        ? apAddress(ap)
        : addressText(node.address, t, { meshRepeater: node.meraki_repeater }),
      mono: hasAddress(node.address),
    },
    maker: { label: t('field.maker'), value: node.vendor || '—' },
    model: { label: t('field.model'), value: node.model || '—', mono: true },
    // ADR-284. The source rides beside the class because the LLDP/CDP one is the weakest signal
    // (lldpd on a Docker host advertises a bridge), and an operator has to be able to tell it apart.
    deviceClass: {
      label: t('field.deviceClass'),
      value: node.device_class ? (
        <span>
          {t(`deviceClass.${node.device_class}`)}
          {node.device_class_source && (
            <>
              {' '}
              <span className="nd-muted">{t(`deviceClassSource.${node.device_class_source}`)}</span>
            </>
          )}
        </span>
      ) : (
        '—'
      ),
    },
    // Observed, not configured (ADR-147): a stack lists every member, and a dash means ENTITY-MIB
    // keeps no chassis serial for this device, or it has not been read yet.
    serialNumber: { label: t('field.serialNumber'), value: node.serial_number || '—', mono: true },
    // Observed, not configured (ADR-138): the poller re-reads it hourly, so it can trail an upgrade
    // by up to an hour, and a dash means the version table does not know this device. A Meraki
    // node's is the Dashboard's `firmware`, followed by the inventory sync (ADR-285).
    osVersion: { label: t('field.osVersion'), value: node.os_version || '—', mono: true },
    // The generic profile is where a device lands when no rule recognised it, so the row offers
    // to make it one of its own (ADR-231 decision 7) — to whoever may.
    profile: {
      label: t('field.deviceProfile'),
      value: profile ? (
        <span className="nd-profile">
          {profile.name}
          {profile.fallback && <Badge tone="warning">{t('profile.generic')}</Badge>}
          {profile.fallback && canConfig && <Link to={NEW_PROFILE_HREF}>{t('profile.makeOwn')}</Link>}
        </span>
      ) : (
        '—'
      ),
    },
    credential: { label: t('field.snmpCredential'), value: credentialName ?? '—' },
    uptime: {
      label: t('field.uptime'),
      value: unreachable ? t('overview.unreachableDash') : (uptime ?? '—'),
    },
    // DNS monitors only: the resolver being queried. Blank means the poller container's own
    // resolver, which is a real answer, not a missing one.
    resolver: {
      label: t('field.resolver'),
      value: node.dns_check?.resolver ?? t('overview.systemResolver'),
      mono: !!node.dns_check?.resolver,
    },
  };
}

/** The wireless controller serving an imported AP: its name, linking to its own pane.
 *
 *  Falls back to [`EntityName`]'s raw-handle treatment when the name cannot be resolved — a bare
 *  UUID must never be the visible primary (design-system §4.1), and an unresolvable controller is
 *  not somewhere to navigate to either. */
function ControllerFact({ id }: { id: string }) {
  const { nodeName } = useEntityNames();
  const name = nodeName(id);
  if (!isEntityResolved(name, id)) return <EntityName name={name} id={id} />;
  return (
    <Link to={nodesPageHref({ kind: 'node', id })} title={id}>
      {name}
    </Link>
  );
}

/** ifOperStatus (1 = up) → a node-state colour for status dots/charts. (Shared with the
 *  Interfaces tab via a re-export.) */

/** A bounded gauge's Y range — CPU/Mem read as 0–100%, so the chart baseline is 0, not the
 *  window's min. Module-level + stable so MetricChart isn't rebuilt on every refresh. */
const PCT_RANGE: [number, number] = [0, 100];

/** A real device's total RAM is never a handful of bytes — below this floor a "total memory"
 *  reading is bogus (e.g. a vendor size OID unsupported on the device, or one whose value
 *  overflows a 32-bit SNMP INTEGER so the node-wide `max()` lands on a tiny wrong row). When
 *  the total isn't trustworthy we show the % only rather than a wrong size like "90 B". */
const MIN_MEM_TOTAL_BYTES = 1024 * 1024;

/** Device health: every gauge in [`METRIC_CARDS`] the node actually collects, plus its memory
 *  source, over the shared range control. Resolution happens once, in `resolveHealth`, so the two
 *  render guards below are derived from the card list rather than repeating it — forgetting a card
 *  in either guard used to hide the *whole* section, silently, for every node. */
function DeviceHealth({ nodeId }: { nodeId: string }) {
  const { t } = useTranslation('nodes');
  // `null` = still resolving. Once set, every card's presence is known at once.
  const [health, setHealth] = useState<ResolvedHealth | 'failed' | null>(null);
  const range = useRangeStore((s) => s.range);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      // The metric inventory, not the collection set: it needs only read permission (the collection
      // endpoint is ManageConfig, so this whole section used to be invisible to a viewer), and it
      // reports whether each metric has actually reported rather than only that it was asked for.
      // Through the shared cache, so this and the scalar strip below make one request between them
      // (and so the dashboard's fleet Top-N learns the names this node has).
      try {
        const items = await fetchNodeMetrics(nodeId);
        if (!cancelled) setHealth(resolveHealth(items));
      } catch {
        if (!cancelled) setHealth('failed');
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [nodeId]);

  if (!health) return null; // still resolving
  // 🚨 Said, not hidden. A missing section reads as "this device reports nothing".
  if (health === 'failed') {
    return (
      <Stack as="section" gap={8}>
        <SectionHead title={t('overview.deviceHealth')} />
        <p className="form-error">{t('overview.healthLoadFailed')}</p>
      </Stack>
    );
  }
  if (!hasAnyHealth(health)) return null; // nothing to show

  return (
    <Stack as="section" gap={8}>
      <SectionHead
        title={t('overview.deviceHealth')}
      />
      <div className="nd-health-metrics">
        {METRIC_CARDS.map((spec) => {
          const resolved = health.cards[spec.id];
          return (
            resolved && (
              <MetricCard
                key={spec.id}
                nodeId={nodeId}
                label={t(spec.labelKey)}
                scale={spec.scale}
                // Which unit wins is `cardUnit`'s decision (ADR-046 Inc.7 decision 5), in a `.ts`
                // where a test reaches it.
                unit={cardUnit(spec, resolved.metric)}
                resolved={resolved}
                range={range}
              />
            )
          );
        })}
        {health.mem && <MemHealth nodeId={nodeId} mem={health.mem} range={range} />}
      </div>
    </Stack>
  );
}

/** One metric card: current value + a trend chart over the selected window.
 *
 *  Used by both sections on this tab — the curated Device-health gauges above, and the node's
 *  remaining node-level metrics below. One component rather than two because they differ only in
 *  where the label comes from: a curated card has a translated name, a generic one shows its raw
 *  metric name, which opens the catalogue's explanation when pressed.
 *
 *  The two scales were two components that differed only in how a number is rendered. A `percent`
 *  card pins the Y axis to 0–100 so a CPU hovering at 40% doesn't fill the chart; a `count` card
 *  auto-fits, since session counts vary by orders of magnitude per device, and its axis uses compact
 *  SI suffixes ("12.8k") while the headline and hover show the full count ("12,840").
 *
 *  **A generic card used to be `count` unconditionally**, on the grounds that nothing in the API
 *  said a metric was a percentage and guessing from the name gets `huawei_cpu_usage` wrong. ADR-046
 *  Inc.7 says so in data — a hand-written table in `metric_meaning.rs`, still not a name rule — so
 *  `scale` and `unit` now come from `isPercentMetric` / `metricUnitSuffix` and a percentage is
 *  pinned to 0–100 wherever it is drawn, instead of only when Device health resolved onto it.
 *
 *  ⚠️ **How it reads is `resolved`'s decision, never this component's.** `read`/`chart` come from
 *  `metricView`; a counter is charted as a rate and its headline is taken from that series' last
 *  sample, because its stored value is an odometer. */
function MetricCard({
  nodeId,
  label,
  labelMono,
  meaning,
  scale,
  unit,
  format,
  emptyText,
  resolved,
  range,
}: {
  nodeId: string;
  label: string;
  /** The label is a raw metric name, so render it mono and un-uppercased. */
  labelMono?: boolean;
  /** What the metric measures, opened by pressing the label (ADR-200 Inc.18). */
  meaning?: string | null;
  scale: MetricScale;
  /** Appended to the headline and hover value — `/s` for a rate. */
  unit?: string;
  /** Overrides the headline and hover formatter (SNMP TimeTicks are not a count). */
  format?: (v: number) => string;
  /** What the card says instead of a chart while it has no history — the ICMP card says
   *  "unreachable" rather than "no history yet", because on that card the absence is the fact. */
  emptyText?: string;
  resolved: ResolvedMetric;
  range: Range;
}) {
  const { t } = useTranslation('nodes');
  const [value, setValue] = useState<number | null>(null);
  const [series, setSeries] = useState<{ timestamps: number[]; values: number[] }>({
    timestamps: [],
    values: [],
  });
  const [win, setWin] = useState<[number, number] | null>(null);
  // Each table row's latest value and name, for a metric with one series per row (ADR-143). The
  // headline stays the node maximum; this is what says which row it is.
  const [rows, setRows] = useState<RowValue[]>([]);
  const tick = useRefreshTick();
  const { metric } = resolved;
  const readKind = resolved.read.kind;
  const chartKind = resolved.chart.kind;

  useEffect(() => {
    let cancelled = false;
    const load = () => {
      const { from, to } = resolveRange(range);
      const points = api
        .getNodeMetricRange(nodeId, metric, {
          from,
          to,
          ...(chartKind === 'rate' ? { rate: true } : {}),
          ...(chartKind === 'aggregate' ? { agg: 'max' as const } : {}),
        })
        .then((r) => r.points)
        .catch(() => [] as MetricPoint[]);
      // A counter has no readable current value — `getNodeMetric` would answer with the odometer,
      // which is what printed a since-boot session total as "/s". Its headline comes from the rate
      // series below instead, so there is nothing to ask for here.
      const latest =
        readKind === 'none'
          ? Promise.resolve(null)
          : api
              .getNodeMetric(
                nodeId,
                metric,
                readKind === 'aggregate' ? { agg: 'max', rows: true } : undefined,
              )
              .then((r) => ({ value: r.value as number | null, rows: r.rows ?? [] }))
              // 404 is the documented answer for "no reading yet", not an error to surface.
              .catch(() => null);
      void Promise.all([points, latest]).then(([pts, reading]) => {
        if (cancelled) return;
        const next = pointsToSeries(pts);
        setSeries(next);
        setValue(readKind === 'none' ? lastValue(next.values) : (reading?.value ?? null));
        setRows(visibleRows(reading?.rows ?? []));
        setWin([from, to]);
      });
    };
    load();
    return () => {
      cancelled = true;
    };
  }, [nodeId, metric, readKind, chartKind, range, tick]);

  const pct = scale === 'percent';
  // `withUnit` rather than concatenation: `%` and `/s` sit tight against the number while `ms` and
  // `°C` take a space, and that rule lives in one place (`format.ts`) rather than as an invisible
  // leading space inside each of 108 unit strings.
  const fmt = format ?? ((v: number) => (pct ? formatUtil(v) : withUnit(formatCount(v), unit)));
  return (
    <div className="nd-health-metric">
      <div className="nd-health-metric-head">
        {/* The meaning is behind the name rather than under it (ADR-200 Inc.18): a line of tertiary
            text in every card made the grid read as prose. `title` because a raw metric name is
            clipped to one line in a narrow cell. */}
        <span
          className={`nd-health-metric-label${labelMono ? ' mono' : ''}`}
          title={labelMono ? label : undefined}
        >
          {meaning ? <InfoPress text={meaning}>{label}</InfoPress> : label}
        </span>
        <span className="nd-health-metric-value">{value == null ? '—' : fmt(value)}</span>
      </div>
      {series.timestamps.length > 0 ? (
        <MetricChart
          title=""
          timestamps={series.timestamps}
          values={series.values}
          yFormat={pct ? formatUtil : formatSi}
          yRange={pct ? PCT_RANGE : undefined}
          legendFormat={pct ? undefined : fmt}
          xRange={win ?? undefined}
        />
      ) : (
        <p className="nd-muted">{emptyText ?? t('overview.noHistory')}</p>
      )}
      <RowList
        rows={rows}
        render={(r) => {
          const name = r.name ?? t('overview.unnamedRow', { row: r.row });
          return (
            <li key={r.row} className="nd-row">
              <span className="nd-row-name" title={name}>
                {name}
              </span>
              <span className="nd-row-value mono">{fmt(r.value)}</span>
            </li>
          );
        }}
      />
    </div>
  );
}

/** A Device-health card's per-row list (ADR-143): nothing for a single row, and at most
 *  `ROW_LIST_MAX` lines followed by an "and N more" line (Inc.2). The rows differ per card, so each
 *  card says how one is drawn. */
function RowList<T extends { row: number }>({
  rows,
  render,
}: {
  rows: readonly T[];
  render: (row: T) => React.ReactNode;
}) {
  const { t } = useTranslation('nodes');
  if (rows.length <= 1) return null;
  const { shown, more } = limitRows(rows);
  return (
    <ul className="nd-row-list" aria-label={t('overview.breakdown')}>
      {shown.map(render)}
      {more > 0 && <li className="nd-row nd-muted">{t('overview.moreRows', { count: more })}</li>}
    </ul>
  );
}

/** Memory health: current usage as absolute used/total (e.g. "2.6 GB / 3.4 GB") with a 0–100%
 *  usage trend chart. Both the headline and the chart derive from the source's two byte/KB
 *  inputs via `deriveMem`; the chart derives % per point by aligning the inputs on timestamps.
 *  Falls back to a bare % when the total isn't a plausible RAM size. */
function MemHealth({
  nodeId,
  mem,
  range,
}: {
  nodeId: string;
  mem: ResolvedMem;
  range: Range;
}) {
  const { t } = useTranslation('nodes');
  const [usedBytes, setUsedBytes] = useState<number | null>(null);
  const [totalBytes, setTotalBytes] = useState<number | null>(null);
  const [pct, setPct] = useState<number | null>(null);
  // Every pool, fullest first (ADR-143). Empty on a core that does not return rows, where the card
  // falls back to the node-wide maxima it always showed.
  const [pools, setPools] = useState<MemRow[]>([]);
  const [series, setSeries] = useState<{ timestamps: number[]; values: number[] }>({
    timestamps: [],
    values: [],
  });
  const [win, setWin] = useState<[number, number] | null>(null);
  const tick = useRefreshTick();

  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      const { from, to } = resolveRange(range);
      // The current values first, rows included: which pool the chart follows is decided by them.
      const scalars = await Promise.allSettled(
        mem.metrics.map((m) => api.getNodeMetric(nodeId, m, { agg: 'max', rows: true })),
      );
      if (cancelled) return;
      const reading = (i: number) => {
        const s = scalars[i];
        return s.status === 'fulfilled' ? s.value : null;
      };
      const rows = memRows(
        mem.id,
        mem.metrics,
        mem.unitToBytes,
        reading(0)?.rows ?? [],
        reading(1)?.rows ?? [],
      );
      // 🚨 The fullest pool, never the node-wide maxima while there are pools — `memHeadline` says why.
      const d = memHeadline(rows, () =>
        deriveMem(
          mem.id,
          {
            [mem.metrics[0]]: reading(0)?.value ?? null,
            [mem.metrics[1]]: reading(1)?.value ?? null,
          },
          mem.unitToBytes,
        ),
      );
      setPools(rows);
      setPct(d.pct);
      setUsedBytes(d.usedBytes);
      // Only trust a total that's plausibly a real RAM size (guards bad vendor readings).
      setTotalBytes(d.totalBytes != null && d.totalBytes >= MIN_MEM_TOTAL_BYTES ? d.totalBytes : null);
      // Trend: the followed pool's own two series when there are several, the node's otherwise.
      const query = memRangeQuery(rows);
      const ranges = await Promise.allSettled(
        mem.metrics.map((m) => api.getNodeMetricRange(nodeId, m, { from, to, ...query })),
      );
      if (cancelled) return;
      const byMetric: Record<string, MetricPoint[]> = {};
      mem.metrics.forEach((m, i) => {
        const r = ranges[i];
        byMetric[m] = r.status === 'fulfilled' ? r.value.points : [];
      });
      setSeries(memPctSeries(mem, byMetric));
      setWin([from, to]);
    };
    void load();
    return () => {
      cancelled = true;
    };
  }, [nodeId, mem, range, tick]);

  // Headline: absolute used / total when we have a trustworthy total, else a bare usage %.
  const absolute = usedBytes != null && totalBytes != null;
  const followed = followedRow(pools);
  return (
    <div className="nd-health-metric">
      <div className="nd-health-metric-head">
        <span className="nd-health-metric-label">{t('overview.memory')}</span>
        <span className="nd-health-metric-value">
          {absolute ? (
            <>
              {formatBytes(usedBytes)}
              <span className="nd-health-metric-sub"> / {formatBytes(totalBytes)}</span>
            </>
          ) : (
            formatUtil(pct)
          )}
        </span>
      </div>
      {followed ? (
        <p className="nd-health-metric-meaning">
          {t('overview.followsRow', {
            name: followed.name ?? t('overview.unnamedRow', { row: followed.row }),
          })}
        </p>
      ) : null}
      {series.timestamps.length > 0 ? (
        <MetricChart
          title=""
          timestamps={series.timestamps}
          values={series.values}
          yFormat={formatUtil}
          yRange={PCT_RANGE}
          xRange={win ?? undefined}
        />
      ) : (
        <p className="nd-muted">{t('overview.noHistory')}</p>
      )}
      <RowList
        rows={pools}
        render={(p) => {
          const name = p.name ?? t('overview.unnamedRow', { row: p.row });
          return (
            <li key={p.row} className="nd-row nd-row-mem">
              <span className="nd-row-name" title={name}>
                {name}
              </span>
              <span className="nd-row-value mono">
                {formatBytes(p.usedBytes)} / {formatBytes(p.totalBytes)}
              </span>
              <span className="nd-row-value mono">{formatUtil(p.pct)}</span>
            </li>
          );
        }}
      />
    </div>
  );
}

/** The node's remaining node-level metrics, as one section per source (ADR-046 Inc.8): the
 *  leftovers of the kind card's own family, then SNMP (Yagra's `snmp_*` checks and the standard
 *  set's sysUpTime), then one section per built-in metric set under that set's own name, then
 *  whatever the built-in catalog does not know — an operator's own collection items. Hidden when
 *  there is nothing (an ICMP-only node), so it never shows an empty heading.
 *
 *  This was one section, "System (SNMP)", until Inc.8 — a heading that named none of what it held
 *  on a URL node and half of it on a router — and it subtracted only what Device health drew, so
 *  the URL/DNS/Meraki card's own metrics and the ICMP round-trip time were charted twice.
 *  `overviewSections` decides the filing and `claimedMetrics` + `kindCardClaims` the subtraction,
 *  all in a `.ts` a test reaches; this component only draws the result.
 *
 *  Sourced from the metric inventory, which is what lets this show metrics no collection set
 *  contains — the neighbour count, values extracted from a monitored JSON response — and lets a
 *  viewer see it at all. Counters have no glanceable value and per-interface metrics have their
 *  own tab, so neither is here.
 *
 *  The values were a `name: value` strip until ADR-046 Inc.6 — true and useless, since `60` does
 *  not say whether the temperature has been 60 all week or was 40 an hour ago. The window is the
 *  shared one (`useRangeStore`), set by the one range control at the right end of the tab row
 *  (ADR-272) — no section on this tab carries a control of its own.
 *
 *  Every effect on this tab reads the inventory through `fetchNodeMetrics`, which dedupes — this,
 *  `IcmpHealth` and `DeviceHealth` make one request between them. */
function OverviewSections({ node }: { node: NodeDetail }) {
  const { t } = useTranslation('nodes');
  const [sections, setSections] = useState<OverviewSection[] | null>(null);
  const range = useRangeStore((s) => s.range);
  // A string, so the effect re-runs when the *claims* change (a URL check gained an extraction)
  // and not on every re-render that hands down a fresh `node` object.
  const claimKey = [...kindCardClaims(node)].sort().join('|');

  useEffect(() => {
    let cancelled = false;
    (async () => {
      // An empty inventory (skeleton mode, or the node is gone) yields no sections; the component
      // hides itself below. `resolveHealth` over the same items is what the subtraction needs — it
      // is the only thing that knows which candidate each curated card actually landed on.
      // A failed read draws nothing here on purpose: Device health above reports it once, and a
      // second copy of the same sentence under it would say nothing new.
      const items = await fetchNodeMetrics(node.id).catch(() => null);
      if (cancelled || items === null) return;
      const claimed = new Set([
        ...claimedMetrics(resolveHealth(items)),
        ...claimKey.split('|').filter((m) => m !== ''),
      ]);
      setSections(overviewSections(items, claimed));
    })();
    return () => {
      cancelled = true;
    };
  }, [node.id, claimKey]);

  if (!sections || sections.length === 0) return null;
  return (
    <>
      {sections.map((s) => {
        const { key } = s;
        const heading =
          key.kind === 'family'
            ? t(`overview.family.${key.family}`)
            : key.kind === 'set'
              ? key.name
              : t('overview.other');
        // No section carries a note under its heading (ADR-200 Inc.18): each card's name opens what
        // it measures, and "Other" is the name of what the catalog does not know.
        const kindAttr = key.kind === 'family' ? key.family : key.kind;
        const reactKey = key.kind === 'set' ? `set:${key.name}` : kindAttr;
        return (
          <Stack
            as="section"
            gap={8}
            key={reactKey}
            data-overview-section={kindAttr}
            data-set={key.kind === 'set' ? key.name : undefined}
          >
            <SectionHead title={heading} />
            <div className="nd-health-metrics">
              {s.cards.map((c) => {
                const { label, known } = scalarLabel(c.metric);
                const meaning = metricMeaningKey(c.metric);
                return (
                  <MetricCard
                    key={c.metric}
                    nodeId={node.id}
                    label={label}
                    labelMono={!known}
                    meaning={meaning ? t(meaning) : null}
                    // Both come from the generated unit table rather than from this component
                    // (ADR-046 Inc.7). `scale` decides the Y range and so has to agree with what
                    // a curated card would have drawn for the same metric; `unit` is ignored on
                    // the percent branch and by `format`, so none of the three can double up.
                    scale={uncuratedCardScale(c.metric)}
                    unit={metricUnitSuffix(c.metric) ?? undefined}
                    format={scalarValueFormat(c.metric)}
                    resolved={c}
                    range={range}
                  />
                );
              })}
            </div>
          </Stack>
        );
      })}
    </>
  );
}
