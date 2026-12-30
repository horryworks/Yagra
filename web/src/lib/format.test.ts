// SPDX-License-Identifier: AGPL-3.0-only
import { afterEach, describe, expect, it } from 'vitest';
import { setDisplayTimeZone } from './timeZone';
import i18n from '../i18n';
import { readSources } from '../testSupport/sources';
import metricUnits from '../api/metricUnits.json';
import {
  agoSec,
  formatTimestamp,
  formatScheduleTime,
  dateOnly,
  formatClockTime,
  formatExactTime,
  alertRowPart,
  alertPortPart,
  alertWhat,
  alertWhatOf,
  alertWhatParts,
  deriveMem,
  formatAsn,
  formatBps,
  formatBytes,
  formatBytesAxis,
  formatCount,
  formatDaysToExpiry,
  formatDbm,
  formatDuration,
  formatMetricValue,
  formatPps,
  formatSi,
  deviceUptimeTicks,
  formatUptimeTicks,
  formatUtil,
  httpStatusLabel,
  httpStatusTone,
  initials,
  isPercentMetric,
  localTimeZone,
  metricUnit,
  metricUnitSuffix,
  pointsToSeries,
  relativeTime,
  relativeTimeMs,
  scalarDisplay,
  scalarValueFormat,
  severityColorVar,
  severityRank,
  stateColorValue,
  stateColorVar,
  stateLabel,
  timeValue,
  localInputToIso,
  withUnit,
} from './format';

describe('format', () => {
  it('maps severity to status/theme color variables', () => {
    expect(severityColorVar('critical')).toBe('var(--status-critical)');
    expect(severityColorVar('warning')).toBe('var(--status-warning)');
    expect(severityColorVar('info')).toBe('var(--severity-info)');
  });

  it('maps node state to status color variables', () => {
    expect(stateColorVar('unreachable')).toBe('var(--status-unreachable)');
    expect(stateColorVar('ok')).toBe('var(--status-up)');
    expect(stateColorVar('warning')).toBe('var(--status-warning)');
    expect(stateColorVar('maintenance')).toBe('var(--status-maintenance)');
  });

  it('formats an AS label, or null when the ASN is unknown', () => {
    expect(formatAsn(15169, 'GOOGLE')).toBe('AS15169 · GOOGLE');
    expect(formatAsn(15169)).toBe('AS15169');
    expect(formatAsn(15169, null)).toBe('AS15169');
    // 0 / undefined ⇒ unknown, caller omits the AS line.
    expect(formatAsn(0, 'ignored')).toBeNull();
    expect(formatAsn(undefined)).toBeNull();
  });

  it('resolves a node state to a concrete color (never a CSS var), falling back without a DOM', () => {
    // Canvas charts (uPlot) can't read CSS vars, so this must return a concrete color. In the node
    // test env there's no document, so it returns the concrete fallback — and never a `var(...)`.
    expect(stateColorValue('critical', '#fallback')).toBe('#fallback');
    expect(stateColorValue('warning')).not.toContain('var(');
    expect(stateColorValue('unknown')).not.toContain('var(');
  });

  it('ranks severities for sorting', () => {
    expect(severityRank('critical')).toBeGreaterThan(severityRank('warning'));
    expect(severityRank('warning')).toBeGreaterThan(severityRank('info'));
  });

  it('describes WHAT an alert fired on (alertWhat)', () => {
    // Legacy row with no captured metric → "—".
    expect(alertWhat({})).toEqual({ kind: 'none' });
    expect(alertWhat({ metric: null })).toEqual({ kind: 'none' });

    // Liveness up/down sentinel reads as "Reachability" (never the raw sentinel).
    expect(alertWhat({ metric: '__liveness__' })).toEqual({ kind: 'liveness' });

    // Threshold breach: metric + crossed condition + observed value.
    expect(
      alertWhat({
        metric: 'icmp_rtt_ms',
        direction: 'above',
        threshold_value: 100,
        observed_value: 450,
      }),
    ).toEqual({
      kind: 'metric',
      metric: 'icmp_rtt_ms',
      name: 'Ping response time',
      condition: 'above 100',
      observed: 'was 450',
      ifindex: null,
      ifName: null,
      row: null,
      rowName: null,
    });

    // 🚨 Both numbers are formatted, and the case above cannot tell that: 100 and 450 are integers,
    // so `formatSi` returns exactly what interpolating them raw did. The defect this pins was found
    // on a live alert — `cisco_mem_used_pct`, whose sample arrived as 83.86047908238002 and was
    // printed to all seventeen digits, pushing the metric name and the bound off a phone-width row.
    // A fractional sample is therefore the only input that distinguishes formatted from raw, which
    // is why it is here and not folded into the integer case.
    expect(
      alertWhat({
        metric: 'cisco_mem_used_pct',
        direction: 'above',
        threshold_value: 80,
        observed_value: 83.86047908238002,
      }),
    ).toMatchObject({ condition: 'above 80', observed: 'was 83.9' });

    // Large values take the SI suffix rather than running to ten digits.
    expect(
      alertWhat({
        metric: 'ifHCInOctets',
        direction: 'above',
        threshold_value: 1_500_000_000,
        observed_value: 2_400_000_000,
      }),
    ).toMatchObject({ condition: 'above 1.5G', observed: 'was 2.4G' });

    // A metric with no numeric breach (e.g. partial data) still shows the metric, no condition.
    expect(alertWhat({ metric: 'http_up' })).toEqual({
      kind: 'metric',
      metric: 'http_up',
      name: 'URL not responding as expected',
      condition: null,
      observed: null,
      ifindex: null,
      ifName: null,
      row: null,
      rowName: null,
    });

    // A per-interface breach names its port (ADR-076). Two alerts on one node differ only here,
    // so dropping it would render them as two identical lines an operator cannot tell apart.
    expect(
      alertWhat({
        metric: 'if_in_util_pct',
        direction: 'above',
        threshold_value: 90,
        observed_value: 94.2,
        ifindex: 7,
      }),
    ).toEqual({
      kind: 'metric',
      metric: 'if_in_util_pct',
      name: 'Inbound utilization',
      condition: 'above 90',
      observed: 'was 94.2',
      ifindex: 7,
      ifName: null,
      row: null,
      rowName: null,
    });

    // Port 0 is a real ifIndex on some agents, so it must survive as 0 rather than collapsing to
    // null through a falsy check — that would silently relabel one port's alert as node-wide.
    expect(alertWhat({ metric: 'if_in_util_pct', ifindex: 0 })).toMatchObject({ ifindex: 0 });

    // A table-row breach names its row (ADR-143) — the C2960S's I/O pool, which the node-wide alert
    // could not tell apart from the Processor pool. Row 0 survives as 0 for the port's reason.
    expect(
      alertWhat({
        metric: 'cisco_mem_used_pct',
        direction: 'above',
        threshold_value: 80,
        observed_value: 83.9,
        row: 2,
        row_name: 'I/O',
      }),
    ).toMatchObject({ ifindex: null, row: 2, rowName: 'I/O' });
    expect(alertWhat({ metric: 'huawei_mem_usage', row: 0 })).toMatchObject({
      row: 0,
      rowName: null,
    });
    // The live shape and the history shape agree about a row too.
    expect(
      alertWhatOf({
        metric: 'cisco_mem_used_pct',
        breach: { value: 83.9, threshold: 80, direction: 'above' },
        row: 2,
        row_name: 'I/O',
      }),
    ).toEqual(
      alertWhat({
        metric: 'cisco_mem_used_pct',
        direction: 'above',
        threshold_value: 80,
        observed_value: 83.9,
        row: 2,
        row_name: 'I/O',
      }),
    );
  });

  // ADR-196: the name an operator reads instead of the metric, and what a 0/1 name leaves off.
  it('names an alert, and a 0/1 alert carries no condition or value (alertWhat, ADR-196)', () => {
    // The case the ADR was opened for: "snmp_up below 0.5 (was 0)" on a device that still pings.
    const snmp = alertWhat({
      metric: 'snmp_up',
      direction: 'below',
      threshold_value: 0.5,
      observed_value: 0,
    });
    expect(snmp).toMatchObject({
      kind: 'metric',
      name: 'SNMP not responding',
      condition: null,
      observed: null,
    });
    expect(alertWhatParts(snmp).map((p) => p.text)).toEqual(['SNMP not responding', 'snmp_up']);

    // A numeric metric keeps its condition and value after the name, and the raw metric closes
    // the line so it can still be matched to the rule that fired.
    const cpu = alertWhat({
      metric: 'cisco_cpu_5min',
      direction: 'above',
      threshold_value: 80,
      observed_value: 92,
    });
    expect(alertWhatParts(cpu)).toEqual([
      { text: 'CPU usage (5 min)', style: 'name' },
      { text: 'above 80', style: 'muted' },
      { text: '(was 92)', style: 'muted' },
      { text: 'cisco_cpu_5min', style: 'metric' },
    ]);

    // A metric Yagra has no name for leads with its raw spelling and is not repeated.
    const unknown = alertWhat({ metric: 'my_custom_gauge', direction: 'above', threshold_value: 1 });
    expect(unknown).toMatchObject({ name: null, condition: 'above 1' });
    expect(alertWhatParts(unknown).map((p) => p.text)).toEqual(['my_custom_gauge', 'above 1']);

    // An event rule's alert is named after the rule.
    expect(alertWhat({ metric: 'event:BGP flap' })).toMatchObject({ name: 'Event rule: BGP flap' });

    // Liveness and an empty row.
    expect(alertWhatParts(alertWhat({ metric: '__liveness__' }))).toEqual([
      { text: 'Node not responding', style: 'name' },
    ]);
    expect(alertWhatParts(alertWhat({}))).toEqual([]);
  });

  // ADR-196 decision 6: the port by its name when the server resolved one.
  it('names a port when it can, numbers it when it cannot (alertPortPart)', () => {
    const named = alertWhat({ metric: 'if_in_util_pct', ifindex: 12, if_name: 'Gi0/12' });
    expect(named).toMatchObject({ ifindex: 12, ifName: 'Gi0/12' });
    expect(alertPortPart(named as { ifindex: number; ifName: string })).toEqual({
      text: 'on Gi0/12',
      mono: true,
    });
    expect(alertPortPart({ ifindex: 0, ifName: null })?.text).toBe('port 0');
    // An empty name from the server is no name.
    expect(alertWhat({ metric: 'if_in_util_pct', ifindex: 3, if_name: '' })).toMatchObject({
      ifName: null,
    });
    expect(alertPortPart({ ifindex: null, ifName: null })).toBeNull();
    // The live shape passes the name through too.
    expect(alertWhatOf({ metric: 'if_out_util_pct', ifindex: 4, if_name: 'Te1/0/1' })).toMatchObject({
      ifName: 'Te1/0/1',
    });
  });

  // ADR-143 Inc.2: the name-or-key decision used to sit in AlertWhatText.tsx, where no test runs.
  it('names a row when it can, keys it when it cannot, and says nothing about no row (alertRowPart)', () => {
    const named = alertRowPart({ row: 2, rowName: 'I/O' });
    expect(named).toEqual({ text: i18n.t('format:alertOnRow', { name: 'I/O' }), mono: false });
    expect(named?.text).toContain('I/O');

    // Row 0 is a real row, and a row with no name yet is keyed in mono — a number, not a word.
    const keyed = alertRowPart({ row: 0, rowName: null });
    expect(keyed).toEqual({ text: i18n.t('format:alertOnRowKey', { row: 0 }), mono: true });
    expect(keyed?.text).toContain('0');
    expect(alertRowPart({ row: 7, rowName: '' })?.mono).toBe(true);

    expect(alertRowPart({ row: null, rowName: null })).toBeNull();
  });

  it('describes a LIVE alert the same way as its history row (alertWhatOf)', () => {
    // The nested `breach` and the flattened history columns are the same fact in two shapes; the
    // whole point of the adapter is that they can never render differently.
    const live = {
      metric: 'icmp_rtt_ms',
      breach: { value: 450, threshold: 100, direction: 'above' },
    };
    const historyRow = {
      metric: 'icmp_rtt_ms',
      direction: 'above',
      threshold_value: 100,
      observed_value: 450,
    };
    expect(alertWhatOf(live)).toEqual(alertWhat(historyRow));

    // The same must hold for a per-interface breach: the live alert keeps `ifindex` beside the
    // nested breach while history flattens it into a column, and the two must still agree.
    expect(
      alertWhatOf({
        metric: 'if_in_util_pct',
        breach: { value: 94.2, threshold: 90, direction: 'above' },
        ifindex: 7,
      }),
    ).toEqual(
      alertWhat({
        metric: 'if_in_util_pct',
        direction: 'above',
        threshold_value: 90,
        observed_value: 94.2,
        ifindex: 7,
      }),
    );

    // A liveness alert carries no breach at all.
    expect(alertWhatOf({ metric: '__liveness__', breach: null })).toEqual({ kind: 'liveness' });

    // A threshold alert whose committed severity has no bound at that level: value, no threshold.
    expect(
      alertWhatOf({ metric: 'cpu_pct', breach: { value: 91, threshold: null, direction: 'above' } }),
    ).toEqual({
      kind: 'metric',
      metric: 'cpu_pct',
      name: null,
      condition: null,
      observed: 'was 91',
      ifindex: null,
      ifName: null,
      row: null,
      rowName: null,
    });

    // An alert with no metric at all (an N-1 core that predates migration 0036) → "—".
    expect(alertWhatOf({})).toEqual({ kind: 'none' });
  });

  it('capitalizes state labels', () => {
    expect(stateLabel('maintenance')).toBe('Maintenance');
  });

  it('splits time-series points into parallel arrays', () => {
    const { timestamps, values } = pointsToSeries([
      { t: 100, v: 8 },
      { t: 160, v: 9.5 },
    ]);
    expect(timestamps).toEqual([100, 160]);
    expect(values).toEqual([8, 9.5]);
    expect(pointsToSeries([])).toEqual({ timestamps: [], values: [] });
  });

  it('formats bits-per-second with SI units and a dash when unknown', () => {
    expect(formatBps(null)).toBe('—');
    expect(formatBps(500)).toBe('500 bps');
    expect(formatBps(2_500)).toBe('2.5 kbps');
    expect(formatBps(1_000_000_000)).toBe('1.0 Gbps');
  });

  it('formats packets-per-second with SI units and a dash when unknown', () => {
    expect(formatPps(null)).toBe('—');
    expect(formatPps(12)).toBe('12 pps');
    expect(formatPps(2_500)).toBe('2.5 kpps');
    // A whole number keeps no decimal — "1 Mpps", where formatBps would say "1.0 Gbps". The two
    // deliberately differ: see below and formatPps's own doc.
    expect(formatPps(1_000_000)).toBe('1 Mpps');
    // ⚠️ Unlike formatBps, a sub-1 rate keeps its decimal. The dock only shows an error/discard
    // tile *because* the value is non-zero, so rounding 0.4 to "0 pps" would contradict the
    // reason it is on screen — and a flat zero reads as "no problem here".
    expect(formatPps(0.4)).toBe('0.4 pps');
  });

  it('formats a count: rounds to whole, groups via the active-language locale, dash when non-finite', () => {
    // Grouping follows the interface language's locale (en → en-US here). Assert against the same
    // explicit locale rather than a hardcoded separator so the test is host-locale-independent.
    expect(formatCount(0)).toBe('0');
    expect(formatCount(12_840)).toBe((12_840).toLocaleString('en-US'));
    expect(formatCount(1_234_567)).toBe((1_234_567).toLocaleString('en-US'));
    expect(formatCount(199.6)).toBe((200).toLocaleString('en-US')); // rounds to whole
    expect(formatCount(Number.NaN)).toBe('—');
    expect(formatCount(Number.POSITIVE_INFINITY)).toBe('—');
  });

  it('formats utilization percentage and a dash when unknown', () => {
    expect(formatUtil(null)).toBe('—');
    expect(formatUtil(0)).toBe('0%');
    expect(formatUtil(2.5)).toBe('2.5%');
    expect(formatUtil(73)).toBe('73%');
    expect(formatUtil(100)).toBe('100%');
  });

  it('formats byte counts with binary-scaled units and a dash when unknown', () => {
    expect(formatBytes(null)).toBe('—');
    expect(formatBytes(-1)).toBe('—');
    expect(formatBytes(512)).toBe('512 B');
    expect(formatBytes(1024)).toBe('1 KB');
    expect(formatBytes(32 * 1024 ** 3)).toBe('32 GB');
    expect(formatBytes(1.5 * 1024 ** 3)).toBe('1.5 GB');
    expect(formatBytes(128 * 1024 ** 3)).toBe('128 GB');
  });

  it('shortens a byte count for a chart axis without changing its base', () => {
    // Same 1024 base as the legend: 14,000,000 bytes is 13.4 MB there and must be 13.4M here, not
    // formatSi's 14M (ADR-137 decision 10).
    expect(formatBytesAxis(14_000_000)).toBe('13.4M');
    expect(formatBytesAxis(214 * 1024 ** 2)).toBe('214M');
    expect(formatBytesAxis(1024)).toBe('1K');
    expect(formatBytesAxis(512)).toBe('512');
    expect(formatBytesAxis(0)).toBe('0');
    expect(formatBytesAxis(null)).toBe('—');
    expect(formatBytesAxis(-1)).toBe('—');
    // Short enough for a 50 px gutter at every scale the page reaches.
    for (const n of [999, 1023 * 1024, 1000 * 1024 ** 2, 1023.9 * 1024 ** 3]) {
      expect(formatBytesAxis(n).length).toBeLessThanOrEqual(5);
    }
  });

  it('derives memory used/total bytes and % per source shape', () => {
    // Huawei: total + free (bytes) → used = total − free.
    expect(
      deriveMem('huawei', { huawei_mem_total: 4_000_000_000, huawei_mem_free: 1_000_000_000 }),
    ).toEqual({ usedBytes: 3_000_000_000, totalBytes: 4_000_000_000, pct: 75 });

    // HP ProVision: total + free (bytes), the shape a 2530 answered (ADR-273).
    expect(deriveMem('hp', { hp_mem_total: 67_108_864, hp_mem_free: 40_100_692 })).toEqual({
      usedBytes: 27_008_172,
      totalBytes: 67_108_864,
      pct: (27_008_172 / 67_108_864) * 100,
    });

    // Cisco: used + free → total = used + free.
    expect(deriveMem('cisco', { cisco_mem_used: 750, cisco_mem_free: 250 })).toEqual({
      usedBytes: 750,
      totalBytes: 1000,
      pct: 75,
    });

    // Cisco AireOS: total + free (KB), the shape an AP3802 running the controller answered.
    expect(
      deriveMem(
        'cisco-wlc',
        { cisco_wlc_mem_total_kb: 1_028_200, cisco_wlc_mem_free_kb: 206_140 },
        1024,
      ),
    ).toEqual({
      usedBytes: 822_060 * 1024,
      totalBytes: 1_028_200 * 1024,
      pct: (822_060 / 1_028_200) * 100,
    });

    // UCD: KB inputs scaled to bytes; used = total − avail.
    expect(deriveMem('ucd', { ucd_mem_total_kb: 1000, ucd_mem_avail_kb: 250 }, 1024)).toEqual({
      usedBytes: 750 * 1024,
      totalBytes: 1000 * 1024,
      pct: 75,
    });

    // Partial inputs ⇒ derive what's possible, null the rest; no divide-by-zero.
    expect(deriveMem('huawei', { huawei_mem_total: 4_000_000_000 })).toEqual({
      usedBytes: null,
      totalBytes: 4_000_000_000,
      pct: null,
    });
    expect(deriveMem('cisco', { cisco_mem_used: 100 })).toEqual({
      usedBytes: 100,
      totalBytes: null,
      pct: null,
    });
    expect(deriveMem('ucd', { ucd_mem_total_kb: 0, ucd_mem_avail_kb: 0 }, 1024)).toEqual({
      usedBytes: 0,
      totalBytes: 0,
      pct: null,
    });
  });

  /// Three Cisco memory MIBs, and no measured device answers more than one (ADR-070).
  it('derives memory from each Cisco family, including the kilobyte one', () => {
    // CISCO-ENHANCED-MEMPOOL — 64-bit bytes. The real N3K figures.
    expect(
      deriveMem('cisco-cemp', {
        cisco_cemp_mem_used: 2_589_782_016,
        cisco_cemp_mem_free: 1_406_861_312,
      }),
    ).toEqual({
      usedBytes: 2_589_782_016,
      totalBytes: 3_996_643_328,
      pct: (2_589_782_016 / 3_996_643_328) * 100,
    });

    // CISCO-PROCESS cpmCPUMemory — the same shape but in **kilobytes**, so the caller passes 1024.
    // Getting this scale wrong would under-report a Catalyst 9000's memory by 1000× while still
    // producing a believable percentage, which is why the byte figures are asserted and not just
    // the percent.
    expect(
      deriveMem('cisco-cpu', { cisco_cpu_mem_used: 2_528_860, cisco_cpu_mem_free: 1_374_112 }, 1024),
    ).toEqual({
      usedBytes: 2_528_860 * 1024,
      totalBytes: (2_528_860 + 1_374_112) * 1024,
      pct: (2_528_860 / (2_528_860 + 1_374_112)) * 100,
    });

    // Each family reads only its own metric names: feeding one family's values under another's id
    // must yield nothing rather than silently borrowing the wrong pair.
    expect(deriveMem('cisco-cemp', { cisco_mem_used: 750, cisco_mem_free: 250 })).toEqual({
      usedBytes: null,
      totalBytes: null,
      pct: null,
    });
  });

  it('formats SNMP TimeTicks as a compact human uptime (mo + HH:MM)', () => {
    // The screenshot value: 337326072 ticks ≈ 39 days 1h 1m.
    expect(formatUptimeTicks(337326072)).toBe('1mo 9d 01:01');
    // Years through minutes, all populated — month is "mo", minutes after the colon.
    expect(formatUptimeTicks(3702444000)).toBe('1y 2mo 3d 12:34');
    // Sub-day uptime drops the y/mo/d head and keeps zero-padded HH:MM.
    expect(formatUptimeTicks(540000)).toBe('01:30');
    expect(formatUptimeTicks(0)).toBe('00:00');
    // Missing / nonsensical values fall back to a dash.
    expect(formatUptimeTicks(-1)).toBe('—');
    expect(formatUptimeTicks(Number.NaN)).toBe('—');
  });

  it('returns a non-empty time-zone label for datetime hints', () => {
    const tz = localTimeZone();
    expect(typeof tz).toBe('string');
    expect(tz.length).toBeGreaterThan(0);
  });

  it('maps HTTP status to the status-palette tone (2xx/4xx/5xx)', () => {
    expect(httpStatusTone(200)).toBe('up');
    expect(httpStatusTone(201)).toBe('up');
    expect(httpStatusTone(401)).toBe('warning');
    expect(httpStatusTone(409)).toBe('warning');
    expect(httpStatusTone(500)).toBe('critical');
  });

  it('labels HTTP status codes for humans', () => {
    expect(httpStatusLabel(200)).toBe('OK');
    expect(httpStatusLabel(401)).toBe('Denied');
    expect(httpStatusLabel(403)).toBe('Denied');
    expect(httpStatusLabel(409)).toBe('Conflict');
    expect(httpStatusLabel(404)).toBe('Client error');
    expect(httpStatusLabel(503)).toBe('Server error');
  });

  it('labels a TLS certificate days-to-expiry (future / today / expired)', () => {
    expect(formatDaysToExpiry(45)).toBe('45 days left');
    expect(formatDaysToExpiry(1)).toBe('1 day left');
    expect(formatDaysToExpiry(29.6)).toBe('30 days left'); // rounds to whole days
    expect(formatDaysToExpiry(0.4)).toBe('expires today');
    expect(formatDaysToExpiry(-3)).toBe('expired 3d ago');
  });

  it('derives up to two monogram initials', () => {
    expect(initials('k.tanaka')).toBe('KT');
    expect(initials('noc-shift')).toBe('NS');
    expect(initials('admin')).toBe('AD');
    expect(initials('unknown')).toBe('?');
    expect(initials('')).toBe('?');
  });

  it('formats relative time against an injected now', () => {
    const now = Date.UTC(2026, 5, 15, 9, 0, 0); // 2026-06-15T09:00:00Z
    expect(relativeTime(null, now)).toBe('Never');
    expect(relativeTime('2026-06-15T08:59:40Z', now)).toBe('just now');
    expect(relativeTime('2026-06-15T08:42:00Z', now)).toBe('18m ago');
    expect(relativeTime('2026-06-15T07:00:00Z', now)).toBe('2h ago');
    expect(relativeTime('2026-06-14T06:00:00Z', now)).toBe('Yesterday'); // 27h → 24-48h band
    expect(relativeTime('2026-06-10T09:00:00Z', now)).toBe('5d ago');
  });

  it('relativeTimeMs is the same buckets from epoch millis, and empty for a missing instant', () => {
    const now = Date.UTC(2026, 5, 15, 9, 0, 0);
    expect(relativeTimeMs(null, now)).toBe('');
    expect(relativeTimeMs(undefined, now)).toBe('');
    expect(relativeTimeMs(0, now)).toBe('');
    expect(relativeTimeMs(now - 5_000, now)).toBe('just now');
    expect(relativeTimeMs(now - 18 * 60_000, now)).toBe('18m ago');
    expect(relativeTimeMs(now - 2 * 3_600_000, now)).toBe('2h ago');
    // The bucket Troubleshoot's own copy did not have (ADR-184).
    expect(relativeTimeMs(now - 30 * 3_600_000, now)).toBe('Yesterday');
    expect(relativeTimeMs(now - 3 * 86_400_000, now)).toBe('3d ago');
  });

  it('formatDuration shows the largest unit and the one below it, truncating', () => {
    expect(formatDuration(0)).toBe('0s');
    expect(formatDuration(42)).toBe('42s');
    expect(formatDuration(90)).toBe('1m 30s');
    expect(formatDuration(3599)).toBe('59m 59s');
    expect(formatDuration(3700)).toBe('1h 1m');
    expect(formatDuration(90_061)).toBe('1d 1h');
    expect(formatDuration(90_061, { units: 1 })).toBe('1d');
  });

  it('formatDuration counts years only when asked, so an uptime stays in days', () => {
    expect(formatDuration(400 * 86_400)).toBe('400d 0h');
    expect(formatDuration(400 * 86_400, { years: true })).toBe('1y 35d');
  });

  it('a value in seconds reads as a length of time in an alert (was 1.3G)', () => {
    const m = 'device_clock_offset_seconds';
    expect(formatMetricValue(m, 1_432_330_665.78)).toBe('45y 152d 21h');
    expect(formatMetricValue(m, -828_285_645.13)).toBe('-26y 96d 15h');
    expect(formatMetricValue(m, 60)).toBe('1m');
    expect(formatMetricValue(m, 7_205)).toBe('2h 5s');
    expect(formatMetricValue(m, -0.3698)).toBe('-0.4s');
    expect(formatMetricValue('config_unsaved_seconds', 90_000)).toBe('1d 1h');
    expect(formatMetricValue('cpu_percent', 1_300_000_000)).toBe('1.3G');
    const what = alertWhat({
      metric: m,
      direction: 'above',
      threshold_value: 60,
      observed_value: 1_432_330_665.78,
    });
    expect(what.kind === 'metric' && what.observed).toBe('was 45y 152d 21h');
    expect(what.kind === 'metric' && what.condition).toContain('1m');
  });

  it('formatDuration can leave out the zeros of a round length (a maintenance window)', () => {
    const length = (s: number) => formatDuration(s, { units: 3, smallest: 'm', skipZero: true });
    expect(length(7_200)).toBe('2h');
    expect(length(27_000)).toBe('7h 30m');
    expect(length(86_400 + 1_800)).toBe('1d 30m');
    expect(length(86_400 + 6 * 3_600 + 1_800)).toBe('1d 6h 30m');
    expect(length(1_800)).toBe('30m');
    // The first unit is always shown, even when it is all there is and it is zero.
    expect(length(0)).toBe('0m');
  });

  it('formatDuration never goes finer than `smallest` (the core-uptime row)', () => {
    // Moved from upgradeStatus.ts's own `uptime`, whose outputs these are.
    const up = (s: number) => formatDuration(s, { smallest: 'm' });
    expect(up(0)).toBe('0m');
    expect(up(59)).toBe('0m');
    expect(up(60)).toBe('1m');
    expect(up(3600)).toBe('1h 0m');
    expect(up(3660)).toBe('1h 1m');
    expect(up(86_400)).toBe('1d 0h');
    expect(up(90_000)).toBe('1d 1h');
    // A process up for weeks is read for "is this the restart I just did"; minutes are noise.
    expect(up(1_000_000)).toBe('11d 13h');
  });

  it('deviceUptimeTicks reads past the 497-day ceiling, and only when the two readings agree', () => {
    const DAY = 8_640_000;
    const days = (ticks: number, engine: number | null) =>
      Math.floor(deviceUptimeTicks(ticks, engine) / DAY);
    // Stopped at the ceiling: a Cisco AireOS controller.
    expect(days(4_294_967_295, 90_472_440)).toBe(1047);
    // Wrapped twice.
    expect(days(3_513_586_236, 121_035_207)).toBe(1400);
    // An agent whose engine started long after the device, and one whose engine time is unrelated.
    expect(days(3_069_172_508, 3_966_955)).toBe(355);
    expect(days(100 * DAY, 300 * 86_400)).toBe(100);
    // Not wrapped, and not reported at all.
    expect(days(4_190_182_580, 41_902_087)).toBe(484);
    expect(days(4_294_967_295, null)).toBe(497);
    // Read seconds apart, `sysUpTime` first and just before it wraps.
    expect(deviceUptimeTicks(100 * DAY, 100 * 86_400 + 5)).toBe(100 * DAY + 500);
  });

  it('formatDuration speaks the interface language', async () => {
    await i18n.changeLanguage('ja');
    try {
      expect(formatDuration(3700)).toBe('1 時間 1 分');
    } finally {
      await i18n.changeLanguage('en');
    }
  });

  it('gives known scalars a friendly label + formatted value, unknowns the raw name', () => {
    const up = scalarDisplay('snmp_sys_uptime_ticks', 337326072);
    expect(up).toEqual({ label: 'Uptime', value: '1mo 9d 01:01', known: true });

    const raw = scalarDisplay('snmp_oid_1_3_6', 42);
    expect(raw).toEqual({ label: 'snmp_oid_1_3_6', value: '42', known: false });
  });
});

describe('formatDbm', () => {
  it('shows an em dash when the port reports no level', () => {
    expect(formatDbm(null)).toBe('—');
    expect(formatDbm(undefined)).toBe('—');
    expect(formatDbm(Number.NaN)).toBe('—');
  });

  // Optical levels are normally negative — the formatters beside this one mishandle that, which is
  // why dBm gets its own rather than reusing formatBps/formatBytes.
  it('keeps the sign on a normal receive level', () => {
    expect(formatDbm(-7.42)).toBe('-7.4 dBm');
    expect(formatDbm(-20)).toBe('-20.0 dBm');
  });

  // 0 dBm is one milliwatt: a real, strong reading, not an absence.
  it('renders 0 dBm as a value', () => {
    expect(formatDbm(0)).toBe('0.0 dBm');
  });

  // Half a dB matters in a link budget, so the decimal stays even on whole numbers — otherwise a
  // link drifting past an integer would look flat on exactly those ticks.
  it('always keeps one decimal, including on whole numbers', () => {
    expect(formatDbm(3)).toBe('3.0 dBm');
    expect(formatDbm(-7)).toBe('-7.0 dBm');
  });

  // ⚠️ dBm is logarithmic: it must never be SI-scaled the way bit rates are.
  it('never applies an SI prefix', () => {
    expect(formatDbm(-1500)).toBe('-1500.0 dBm');
  });
});

describe('helpers lifted out of the .tsx screens', () => {
  it('agoSec renders a relative time, and an em dash for no timestamp', () => {
    expect(agoSec(null)).toBe('—');
    expect(typeof agoSec(Math.floor(Date.now() / 1000) - 120)).toBe('string');
    expect(agoSec(Math.floor(Date.now() / 1000) - 120)).not.toBe('—');
  });

  it('localInputToIso turns a datetime-local value into UTC, and refuses rather than throws', () => {
    // Both suppression dialogs had their own copy of this (`toRfc3339`), which threw on a value it
    // could not parse. The property that matters is that the browser's local zone is applied on
    // the way in — the server stores UTC.
    const local = '2026-03-01T12:30';
    const iso = localInputToIso(local) as string;
    expect(iso).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/);
    expect(new Date(iso).getTime()).toBe(new Date(local).getTime());
    expect(localInputToIso('not a date')).toBeUndefined();
  });

  it('timeValue zero-pads a schedule’s time of day', () => {
    expect(timeValue(0, 0)).toBe('00:00');
    expect(timeValue(9, 5)).toBe('09:05');
    expect(timeValue(23, 59)).toBe('23:59');
  });
});

// ADR-046 Inc.7 — metric units. The table itself lives in Rust
// (`crates/yagra-core/src/tsdb/metric_meaning.rs`) and reaches here as the generated
// `src/api/metricUnits.json`, so nothing below re-declares which metric has which unit. What these
// pin is the *rendering* of a unit, and the two places a missing answer is invisible: a `scaled`
// metric with no formatter, and a `counted` noun with no string.
describe('metric units', () => {
  it('puts % and /s tight against the number and everything else a space away', () => {
    expect(withUnit('50', '%')).toBe('50%');
    expect(withUnit('12', '/s')).toBe('12/s');
    expect(withUnit('2', 'ms')).toBe('2 ms');
    expect(withUnit('59', '°C')).toBe('59 °C');
    expect(withUnit('28', 'sessions')).toBe('28 sessions');
  });

  it('adds no separator at all when there is no unit', () => {
    expect(withUnit('42', null)).toBe('42');
    expect(withUnit('42', undefined)).toBe('42');
    expect(withUnit('42', '')).toBe('42');
  });

  it('reads the kind and payload off the generated table', () => {
    expect(metricUnit('icmp_loss_pct')).toEqual({ kind: 'symbol', unit: '%' });
    expect(metricUnit('cisco_ra_users')).toEqual({ kind: 'counted', unit: 'users' });
    expect(metricUnit('ucd_mem_total_kb')).toEqual({ kind: 'scaled', unit: 'kilobytes' });
    // A code, not a quantity — `1` = up. Deliberately unitless, not merely absent.
    expect(metricUnit('if_oper_status')).toBeNull();
    // An operator's own collection item is not in the table at all, and reads the same way.
    expect(metricUnit('snmp_oid_1_3_6')).toBeNull();
  });

  it('localizes a counted noun and leaves a symbol alone', () => {
    expect(metricUnitSuffix('icmp_rtt_ms')).toBe('ms');
    expect(metricUnitSuffix('cisco_ike_active_tunnels')).toBe('tunnels');
    expect(metricUnitSuffix('ssl_cert_days_to_expiry')).toBe('days');
  });

  // The suffix and the rescaling are mutually exclusive by construction. If this ever returns a
  // string, every scaled card prints its unit twice ("15.6 GB kilobytes").
  it('offers no suffix for a metric whose value is rescaled', () => {
    expect(metricUnitSuffix('ucd_mem_total_kb')).toBeNull();
    expect(metricUnitSuffix('snmp_sys_uptime_ticks')).toBeNull();
    expect(metricUnitSuffix('ucd_load_1min')).toBeNull();
  });

  it('recognises a percentage wherever it is drawn, including the ones with no _pct suffix', () => {
    // The counter-example ADR-046 Inc.6 decision J named: these two are percentages and neither says so
    // in its name. A suffix rule would miss exactly the vendor the lab runs.
    expect(isPercentMetric('huawei_cpu_usage')).toBe(true);
    expect(isPercentMetric('huawei_mem_usage')).toBe(true);
    expect(isPercentMetric('icmp_loss_pct')).toBe(true);
    expect(isPercentMetric('snmp_neighbor_count')).toBe(false);
    expect(isPercentMetric('icmp_rtt_ms')).toBe(false);
    expect(isPercentMetric('snmp_oid_1_3_6')).toBe(false);
  });

  it('rescales the stored number for each unit the table can carry', () => {
    // 16,331,908 kB is a 16 GB host. Read as bytes it would say "15.6 MB", which is the failure
    // this exists to prevent — plausible, and three orders out.
    expect(scalarValueFormat('ucd_mem_total_kb')?.(16_331_908)).toBe('15.6 GB');
    expect(scalarValueFormat('cisco_mem_used')?.(134_217_728)).toBe('128 MB');
    expect(scalarValueFormat('ucd_load_1min')?.(100)).toBe('1.00');
    expect(scalarValueFormat('ucd_load_per_core')?.(250)).toBe('2.50');
    expect(scalarValueFormat('snmp_sys_uptime_ticks')?.(337_326_072)).toBe('1mo 9d 01:01');
  });

  it('leaves a metric alone when the stored number is the number to show', () => {
    expect(scalarValueFormat('icmp_loss_pct')).toBeUndefined();
    expect(scalarValueFormat('cisco_ra_users')).toBeUndefined();
    expect(scalarValueFormat('if_oper_status')).toBeUndefined();
  });

  it('puts the unit on the Collection tab too, so one screen does not disagree with itself', () => {
    expect(scalarDisplay('icmp_loss_pct', 0).value).toBe('0%');
    expect(scalarDisplay('cisco_ra_users', 28).value).toBe('28 users');
    // Rescaled: the formatter owns the whole string and the suffix stays out of it.
    expect(scalarDisplay('ucd_mem_total_kb', 16_331_908).value).toBe('15.6 GB');
  });

  // 🚨 The check this file exists for. `scalarValueFormat` switches on the *stored unit*, so a new
  // `MetricUnit::Scaled("watt-hours")` in Rust falls through its `default` and returns undefined —
  // and undefined is exactly what a metric with no conversion returns, so the card would silently
  // print the raw stored number. Nothing else would notice: the Rust side only counts the Scaled
  // population, and the WebUI would render a plausible wrong figure.
  it('has a formatter for every metric Rust marked as rescaled, and for nothing else', () => {
    const scaled = Object.keys(metricUnits.scaled);
    // A floor on what was *inspected*: an empty or renamed `scaled` group would make every
    // assertion below vacuous, and a vacuous check reads exactly like a healthy one.
    expect(scaled.length).toBe(22);

    const unhandled = scaled.filter((m) => scalarValueFormat(m) === undefined);
    expect(unhandled).toEqual([]);

    // The other direction: nothing outside the group may claim a conversion, or the stored value
    // and the displayed value diverge for a metric whose threshold rules nobody adjusted.
    const symbolAndCounted = [
      ...Object.keys(metricUnits.symbol),
      ...Object.keys(metricUnits.counted),
    ];
    expect(symbolAndCounted.filter((m) => scalarValueFormat(m) !== undefined)).toEqual([]);
  });

  // The counted nouns are the only part of a unit that is language-dependent, so they are the only
  // part that can be missing from a locale. `i18nEnumKeys.test.ts` owns EN⟷JA; this owns the
  // weaker but load-bearing half — that the key resolves at all rather than rendering
  // `format:unit.tunnels` on screen.
  it('resolves a string for every counted noun in the generated table', () => {
    const nouns = [...new Set(Object.values(metricUnits.counted))];
    expect(nouns.length).toBeGreaterThanOrEqual(14);
    for (const noun of nouns) {
      const rendered = i18n.t(`format:unit.${noun}`);
      expect(rendered).not.toBe(`format:unit.${noun}`);
      expect(rendered).not.toBe('');
    }
  });
});

describe('rounding that carries a value over a unit boundary', () => {
  // Each formatter picked the unit first and rounded second, so the last half-step below a
  // boundary printed a number the unit loop would have rescaled.
  it('formatBps steps up instead of printing 1000 of the smaller unit', () => {
    expect(formatBps(999_999_999)).toBe('1.0 Gbps');
    expect(formatBps(999_950)).toBe('1.0 Mbps');
    // …and leaves everything that was already right alone.
    expect(formatBps(999_400_000)).toBe('999 Mbps');
    expect(formatBps(1_000_000_000)).toBe('1.0 Gbps');
    expect(formatBps(999)).toBe('999 bps');
  });

  it('formatPps does the same', () => {
    expect(formatPps(999_999)).toBe('1.0 Mpps');
    expect(formatPps(999_400)).toBe('999 kpps');
  });

  it('formatBytes carries at 1024, not 1000', () => {
    expect(formatBytes(1_073_741_823)).toBe('1.0 GB');
    expect(formatBytes(1023 * 1024 ** 3)).toBe('1023 GB');
    expect(formatBytes(1023 * 1024 ** 2)).toBe('1023 MB');
  });

  it('formatSi carries on an axis tick, on either side of zero', () => {
    expect(formatSi(999_999)).toBe('1.0M');
    expect(formatSi(-999_999)).toBe('-1.0M');
    expect(formatSi(999_400)).toBe('999k');
  });

  it('the largest unit has nowhere to carry to, and says so rather than overflowing the table', () => {
    expect(formatBps(999_999_999_999_999)).toBe('1000 Tbps');
  });
});

/**
 * ADR-184: relative time and durations are bucketed in this module only. Troubleshoot had its own
 * relative-time copy (with no "Yesterday"), and the poller-gap and core-uptime columns each had a
 * duration formatter, one of them English-only. A screen that asks for `format:relative.*` or
 * `format:duration.*` itself is doing the bucketing again.
 *
 * ⚠️ Assembled at runtime, or it would match this file.
 */
describe('no screen buckets a relative time or a duration by hand', () => {
  const NEEDLES = [`format:${'relative'}.`, `format:${'duration'}.`];

  it('only lib/format.ts asks for those keys', () => {
    const offenders = readSources()
      .filter(([p, src]) => p !== 'lib/format.ts' && NEEDLES.some((n) => src.includes(n)))
      .map(([p]) => p);
    expect(
      offenders,
      `use relativeTime / relativeTimeMs / formatDuration from lib/format:\n  ${offenders.join('\n  ')}`,
    ).toEqual([]);
  });

  it('finds the sources it is supposed to be reading', () => {
    const files = readSources();
    expect(files.length).toBeGreaterThan(300);
    const own = files.find(([p]) => p === 'lib/format.ts')?.[1] ?? '';
    expect(NEEDLES.every((n) => own.includes(n))).toBe(true);
    expect(files.filter(([, src]) => src.includes('relativeTimeMs(')).length).toBeGreaterThanOrEqual(6);
  });
});

describe('times in the display zone (ADR-221)', () => {
  afterEach(() => setDisplayTimeZone(null));
  const iso = '2026-10-31T15:30:45Z';

  it('shows an instant as a clock in the chosen zone reads it', () => {
    setDisplayTimeZone('Asia/Tokyo');
    expect(formatExactTime(iso)).toBe('2026-11-01 00:30:45');
    expect(dateOnly(iso)).toBe('2026-11-01');
    expect(formatClockTime(Date.parse(iso))).toBe('00:30');
  });

  it('answers an invalid date the way toLocaleString did, rather than throwing', () => {
    expect(formatExactTime('not a date')).toBe('Invalid Date');
    expect(dateOnly('')).toBe('Invalid Date');
    expect(formatScheduleTime('x')).toBe('Invalid Date');
    expect(formatTimestamp(Number.NaN)).toBe('Invalid Date');
  });

  it('follows a change of zone rather than keeping the formatter it built first', () => {
    setDisplayTimeZone('Asia/Tokyo');
    expect(formatExactTime(iso)).toBe('2026-11-01 00:30:45');
    setDisplayTimeZone('UTC');
    expect(formatExactTime(iso)).toBe('2026-10-31 15:30:45');
    expect(dateOnly(iso)).toBe('2026-10-31');
  });
});
