// SPDX-License-Identifier: AGPL-3.0-only
// Time-series chart pane backed by uPlot (fast at many series). Series colors come from the
// theme's `--series-*` tokens (the same categorical palette every other chart surface uses), so
// charts adapt to light/dark and never collide with the status channel. A uPlot canvas stroke
// can't read a CSS var directly, so MetricChart resolves the `var(--series-N)` tokens against the
// element's computed style at build time (like it already does for the axis/grid/reference colors)
// — which is why the active theme is part of `structKey`: a resolved colour is a literal captured
// in a closure, so it can only follow a theme switch by the instance being rebuilt.
// Supports a single series (`values`) or multiple (`series`), and resizes to its container width.

import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import uPlot from 'uplot';
import 'uplot/dist/uPlot.min.css';
import { buildChartScales } from './scales';
import './MetricChart.css';
import { applyIdleLegend, resolveColor } from './chartColor';
import { timeLegend } from './legend';
import { formatTimestamp } from '../../lib/format';
import { LABEL_ROTATION, gutterLabels, labelFits, mirrorLayout, type MirrorAxis } from './mirror';
import { usePrefsStore } from '../../prefs';
import { PALETTE } from './palette';
import { MIN_PLOT_HEIGHT, fillSplit, showsTimeAxis } from './fillLayout';
import { displayTimeZone } from '../../lib/timeZone';

/** Static fallbacks for the `--series-*` tokens, used only if computed style can't resolve them
 *  (e.g. the var is missing). Mirror tokens.css so a fallback still looks right. */
const SERIES_FALLBACK = ['#4c8dd6', '#9b7bd4', '#4caf9b', '#d68a4c', '#b05c8e', '#7c9b4c'];

/** Resolve a color that may be a `var(--token)` reference against `cs` (the element's computed
 *  style). Non-var strings pass through unchanged; an unresolvable var falls back. */
// First-paint estimate of uPlot's title+legend chrome height (px) in `fill` mode, before the real
// elements exist to measure. Corrected to the exact measured value immediately after construction.
const FILL_CHROME_ESTIMATE = 28;

/** Width of the value-axis gutter on a `mirrored` chart (px). uPlot's default is 50, which the tick
 *  labels fill; the extra 18 is the lane the rotated IN/OUT labels stand in. Set at build time, so
 *  turning `mirrored` on or off is a structural change (see `structKey`). */
const MIRROR_AXIS_SIZE = 68;
/** Where the rotated gutter label's centre line sits, measured from the canvas' left edge (px).
 *  Left of the tick labels, which uPlot right-aligns against the plot. */
const MIRROR_LABEL_X = 13;

export interface ChartSeries {
  label: string;
  /** Y values aligned to `timestamps`; `null` renders a gap. */
  values: (number | null)[];
  /** Stroke color; falls back to the palette by index. */
  color?: string;
}

interface Props {
  title: string;
  /** X axis: Unix seconds. */
  timestamps: number[];
  /** Single-series convenience. Ignored when `series` is given. */
  values?: number[];
  /** Multiple series (takes precedence over `values`). */
  series?: ChartSeries[];
  /** Chart height in px (default 220). Ignored when `fill` is set. */
  height?: number;
  /** Fill the container's height instead of using a fixed `height` — the chart tracks the pane's
   *  height (as well as its width) via the ResizeObserver. Used by dashboard widgets whose cell can
   *  be resized taller. The wrapper must have a definite height (a flex/grid child that stretches). */
  fill?: boolean;
  /** Optional Y-axis tick formatter (e.g. SI suffixes so big numbers don't clip). */
  yFormat?: (v: number) => string;
  /** Fixed Y-axis `[min, max]`; omit to auto-fit the data (uPlot default). Bounded gauges like
   *  CPU/Mem % pass `[0, 100]` so the baseline is 0, not the data's min. **Dropping it releases the
   *  axis back to the data** on the next update — that is the `auto` half of the Interfaces
   *  throughput chart's Bandwidth ⇄ Auto toggle. Pass a new array only when the value changes (state
   *  or `useMemo`): the data effect keys on it by reference, so a fresh one each render redraws. */
  yRange?: [number, number];
  /** Fixed X-axis `[from, to]` in unix seconds — pins the time window so a chart whose data
   *  doesn't fill the requested range renders the full window (the empty span stays visible)
   *  instead of auto-fitting to the data extent. Omit to auto-fit (uPlot default).
   *
   *  **Changing it moves the axis in place**: a range switch, or a relative window advancing on the
   *  next poll, lands on the following data update with no rebuild. It did not, for as long as this
   *  prop existed — see `buildChartScales` for why it must not be handed to uPlot as a bare array
   *  (ADR-117). Pass a new array only when the window changes; the data effect keys on it by
   *  reference. */
  xRange?: [number, number];
  /** Formatter for the cursor-legend value (the "Value" readout on hover). Use it to show a unit
   *  the compact axis omits (e.g. ms / bps). Falls back to `yFormat` when not given. */
  legendFormat?: (v: number) => string;
  /** Optional horizontal reference line (e.g. an interface's configured bandwidth) drawn in the
   *  `--status-critical` colour. When the value sits above the visible Y range it is pinned to the
   *  top edge and labelled, so it's always visible and slides into the plot as data nears it. */
  referenceLine?: { value: number; label?: string };
  /** Shaded horizontal ranges drawn UNDER the series — "the values in here are the healthy ones".
   *
   *  Distinct from `referenceLine`, which draws one dashed line over the plot. A band answers a
   *  different question: not "where is the limit" but "am I inside the window", which is what an
   *  optical link budget is (ADR-062 Inc.4). Several are allowed because a chart can carry more
   *  than one series with its own window, and each band is tinted with its series' own colour so
   *  a line and its lane are matched by hue rather than by the reader's memory.
   *
   *  Drawn first, so the series stay legible on top. A band whose bounds are not finite, or whose
   *  `from` is not below its `to`, is skipped rather than drawn inside-out. */
  referenceBands?: { from: number; to: number; color: string; label?: string }[];
  /** Declare that this chart plots one direction above zero and the other below it, and name the
   *  two halves (ADR-128). Four things follow from that one fact, which is why they are one prop
   *  rather than four flags a caller could half-apply:
   *
   *  1. the value axis is pinned **symmetrically about zero**, so the boundary is always the
   *     midpoint — an explicit `yRange` still outranks it;
   *  2. the zero line is drawn as a **rule over** the series, beating uPlot's own gridline there;
   *  3. each half gets its **own ground** (`--chart-zone-above` / `--chart-zone-below`);
   *  4. the gutter carries the two names, rotated, with a direction mark added here (`mirror.ts`
   *     picks the glyph for how it looks AFTER the rotation — see the note on `ABOVE_MARK`).
   *
   *  Pass the already-translated words (`IN` / `OUT`, or their Japanese words) — the marks are not theirs
   *  to carry. */
  mirrored?: MirrorAxis;
  /** Share the cursor with every other chart given the same key: hovering one moves the crosshair
   *  and the live legend of all of them, so charts stacked over the same time window can be read at
   *  a single instant instead of one at a time. Only the cursor position is shared — series
   *  toggling and focus stay per chart, because synced charts plot different series and matching
   *  them by position would toggle an unrelated line. Omit for an independent chart. */
  syncKey?: string;
  /** Pressing the plot reports the instant under the cursor (unix seconds, the nearest sample) —
   *  how a dashboard chart opens the screen for that moment (ADR-250 Inc.3). Omit and the plot is
   *  not pressable. Read through a ref, so a new function each render does not rebuild the chart. */
  onPick?: (unixSeconds: number) => void;
}

/** Pin the live legend to the most recent sample whenever the cursor is away, so an unhovered
 *  chart reports its current values instead of a column of `--`. Runs after uPlot has set the
 *  legend itself (the `setCursor` hook fires at the end of `updateCursor`), and only when uPlot has
 *  no index of its own — a real hover, including one arriving over `syncKey`, always wins. */
export function MetricChart({
  title,
  timestamps,
  values,
  series,
  height = 220,
  fill = false,
  yFormat,
  yRange,
  xRange,
  legendFormat,
  referenceLine,
  referenceBands,
  mirrored,
  syncKey,
  onPick,
}: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const pickRef = useRef(onPick);
  pickRef.current = onPick;
  const plotRef = useRef<uPlot | null>(null);
  // 🚨 **Every colour on this canvas is resolved once, at build time**, and captured in the option
  // closures — the axis, the grid, the reference line, the palette and (ADR-128) the two grounds.
  // So a theme switch changed nothing until something else rebuilt the chart: a poll tick calls
  // `setData`, which redraws with the colours already captured. The header of this file claimed the
  // data tick picked a theme up; it never did, and on a 7d window the next tick is 15 minutes away.
  // Subscribing here is what makes the switch a structural change, below. It was a mild wrongness
  // while only the axis ink was stale; with a ground painted over half the plot, a dark theme's
  // `rgba(0,0,0,0.2)` left on a light card is a grey slab.
  const theme = usePrefsStore((s) => s.theme);
  // The legend's time row is named and formatted here, not by uPlot (whose defaults are English).
  // Its label is in `structKey` for the reason the series labels are: a language switch repaints.
  const { t, i18n } = useTranslation('common');
  const timeLabel = t('chart.time');
  // Latest render-varying props, read by the uPlot option closures at draw AND scale time. This is
  // what lets a poll tick refresh data WITHOUT rebuilding the chart: fresh inline formatters / a
  // fresh `referenceLine` object each render don't change the instance, only what its closures read.
  // The axis pins belong here for the same reason — `buildChartScales` reads them through this ref
  // on every scale pass, which is what makes a range switch land without a rebuild (ADR-117).
  const live = useRef({
    yFormat,
    legendFormat,
    referenceLine,
    referenceBands,
    xRange,
    yRange,
    mirrored,
  });
  live.current = { yFormat, legendFormat, referenceLine, referenceBands, xRange, yRange, mirrored };

  const resolved: ChartSeries[] =
    series ?? (values ? [{ label: title, values, color: PALETTE[0] }] : []);
  // A full rebuild is needed only when the chart *shape* changes (title, height, series
  // count/labels/colors) — not when the data values, axis ranges, or formatters change. Those
  // update the existing instance in place (see the data effect below).
  // `mirrored` is in here because the gutter it needs is an axis `size`, which uPlot reads once at
  // construction. Its two words are in as well, for the reason the series labels are: they are
  // translated, so a language switch has to repaint them rather than wait for the next poll tick.
  const structKey =
    `${title}|${height}|${syncKey ?? ''}|${theme}|${timeLabel}|${i18n.language}|` +
    `${mirrored ? `mirror:${mirrored.above}/${mirrored.below}` : ''}|` +
    resolved.map((s) => `${s.label}:${s.color ?? ''}`).join('|');
  // Content signature of the optional reference line, so a value/label change redraws in place.
  // Overlay identity, in the data effect's deps so a changed overlay repaints without rebuilding
  // the instance. The bands belong here for the same reason the line does: `live.current` makes the
  // draw hook read the newest value, but nothing would ask it to draw again on its own.
  const refKey = [
    referenceLine ? `${referenceLine.value}:${referenceLine.label ?? ''}` : '',
    ...(referenceBands ?? []).map((b) => `${b.from}:${b.to}:${b.color}`),
  ].join('|');

  // Bumped when a `fill` pane is resized across the height that decides the time axis. uPlot reads
  // an axis's `show` once, so crossing it needs a new instance; the effect below reads the pane.
  const [axisRebuild, setAxisRebuild] = useState(0);

  // ── Create (or structurally rebuild) the uPlot instance ──────────────────────────────────
  useEffect(() => {
    const el = ref.current;
    if (!el) return;

    // Canvas can't read CSS variables, so resolve the theme's axis/grid colors here (adapts
    // to light/dark). ⚠️ Everything resolved in this block is a literal from here on — a redraw
    // reuses it. The theme is in `structKey`, so a switch runs this effect again; nothing else
    // would, and the note that used to sit here said a data tick was enough. It is not.
    const cs = getComputedStyle(el);
    const axisColor = cs.getPropertyValue('--text-tertiary').trim() || '#8a8f98';
    const gridColor = cs.getPropertyValue('--border-color').trim() || 'rgba(255,255,255,0.1)';
    const refColor = cs.getPropertyValue('--status-critical').trim() || '#ef5350';
    const uiFont = cs.getPropertyValue('--ui-font-family').trim() || 'sans-serif';
    // The two grounds of a mirrored chart, and the rule between them (ADR-128). The grounds are
    // their own registered channel; the rule borrows `--text-secondary` the way the reference line
    // borrows `--status-critical` — it is structure, so it wears the ink the axis wears, one step
    // brighter than the tick labels. Fallbacks are hue-free on purpose: a zone that fell back to a
    // colour would say something about the direction, which is exactly what the split must not do.
    const zoneAbove = cs.getPropertyValue('--chart-zone-above').trim() || 'rgba(128,128,128,0.05)';
    const zoneBelow = cs.getPropertyValue('--chart-zone-below').trim() || 'rgba(0,0,0,0.12)';
    const zeroColor = cs.getPropertyValue('--text-secondary').trim() || '#a7aebb';
    // Resolve the theme's categorical series palette once for this build (canvas needs concrete
    // colors). A series' own `color` (which may itself be a `var(--series-N)`) wins over the palette.
    const pal = PALETTE.map((v, i) => resolveColor(v, cs, SERIES_FALLBACK[i % SERIES_FALLBACK.length]));
    const axis = {
      stroke: axisColor,
      grid: { stroke: gridColor, width: 1 },
      ticks: { stroke: gridColor, width: 1 },
    };
    const yAxis = {
      ...axis,
      // A mirrored chart needs a wider gutter to stand its IN/OUT labels in. uPlot reads `size`
      // once, which is why `mirrored` is part of `structKey`.
      ...(mirrored ? { size: MIRROR_AXIS_SIZE } : {}),
      // Compact Y tick labels (e.g. SI suffixes) so wide numbers aren't clipped. Reads the live
      // formatter so a formatter swap is picked up on the next redraw without a rebuild.
      values: (_u: uPlot, splits: number[]) =>
        splits.map((s) => {
          const f = live.current.yFormat;
          return s == null ? '' : f ? f(s) : String(s);
        }),
    };

    // A short pane gives the time labels' room to the lines (`fillLayout.ts`).
    const timeAxis = !fill || showsTimeAxis(el.clientHeight || height);

    const opts: uPlot.Options = {
      title,
      width: el.clientWidth || 460,
      height: fill
        ? Math.max(MIN_PLOT_HEIGHT, (el.clientHeight || height) - FILL_CHROME_ESTIMATE)
        : height,
      axes: [{ ...axis, show: timeAxis }, yAxis],
      // The time axis and the legend read the display zone (ADR-221). Read once per instance:
      // `AppShell` remounts the page when the zone changes, which rebuilds the chart.
      tzDate: (ts: number) => uPlot.tzDate(new Date(ts * 1000), displayTimeZone()),
      // Pin the Y range (e.g. 0–100% gauges) and/or the X window when the caller asks; each axis
      // auto-fits its data otherwise. A getter, NOT the values: uPlot keeps whatever it is handed
      // here for the life of the instance, so the axes have to be able to ask for the pins that are
      // in force now rather than the ones that were in force at construction (ADR-117).
      scales: buildChartScales(() => live.current),
      ...(syncKey ? { cursor: { sync: { key: syncKey, setSeries: false } } } : {}),
      series: [
        timeLegend(timeLabel, (ms) => formatTimestamp(ms)),
        ...resolved.map((s, i) => ({
          label: s.label,
          stroke: s.color ? resolveColor(s.color, cs, pal[i % pal.length]) : pal[i % pal.length],
          width: 2,
          // Cursor-legend "Value" readout — format with units so a hover reads "75%" / "12 ms",
          // not a bare number. Reads the live formatters (explicit legend formatter, else the axis
          // one) so a formatter swap is picked up on redraw without rebuilding the chart.
          value: (_u: uPlot, v: number | null) => {
            const f = live.current.legendFormat ?? live.current.yFormat;
            return v == null ? '--' : f ? f(v) : `${v}`;
          },
        })),
      ],
      // Horizontal reference line (e.g. configured bandwidth), drawn over the series. Always
      // installed and reads the *live* reference line, so it can appear/disappear/change between
      // data ticks without rebuilding the chart. Canvas works in device pixels, so scale
      // stroke/text by the pixel ratio. When the value sits inside the visible range it's drawn at
      // its true Y; when it's off-scale the line is pinned to the nearest edge and its label gets a
      // ↑/↓ marker — so the operator can still see the threshold and that the real value is beyond
      // the edge, rather than the line silently vanishing.
      hooks: {
        draw: [
          (u: uPlot) => {
            // Canvas works in device pixels, so every stroke width and font size below is scaled by
            // it. Hoisted out of the reference-line block because the mirror overlay needs it too.
            const dpr = Math.max(1, Math.round(window.devicePixelRatio || 1));

            // Bands first: they are context for the series, so they belong underneath it. The
            // series are drawn by uPlot before `draw` fires, so "underneath" is achieved with
            // `destination-over` rather than by ordering — repainting the series here would mean
            // reimplementing gap handling.
            const bands = live.current.referenceBands;
            if (bands?.length) {
              const { left, top, width, height } = u.bbox;
              const ctx = u.ctx;
              ctx.save();
              ctx.globalCompositeOperation = 'destination-over';
              for (const band of bands) {
                if (!Number.isFinite(band.from) || !Number.isFinite(band.to)) continue;
                if (!(band.from < band.to)) continue;
                // Clamp to the plot: a window wider than the visible range still shades what of it
                // is on screen, rather than painting outside the axes.
                const yTo = Math.min(top + height, Math.max(top, u.valToPos(band.to, 'y', true)));
                const yFrom = Math.min(
                  top + height,
                  Math.max(top, u.valToPos(band.from, 'y', true)),
                );
                if (yFrom <= yTo) continue;
                ctx.fillStyle = band.color;
                ctx.fillRect(left, yTo, width, yFrom - yTo);
              }
              ctx.restore();
            }

            // The mirror overlay (ADR-128). ⚠️ It must sit ABOVE the early return below: the
            // Interface traffic widget passes no `referenceLine`, so anything after that line never
            // runs for the one chart this is for.
            const mirror = live.current.mirrored;
            if (mirror) {
              const layout = mirrorLayout(u.bbox, u.valToPos(0, 'y', true));
              // `null` ⇒ zero is not inside the plot, and then nothing is drawn rather than a
              // boundary pinned to an edge. See `mirrorLayout`.
              if (layout) {
                const ctx = u.ctx;
                // The grounds go under everything already painted — grid and series alike — by the
                // same `destination-over` route the bands take. Drawn after the bands, so they land
                // below those too: this is the ground, and a band is context on top of it.
                ctx.save();
                ctx.globalCompositeOperation = 'destination-over';
                ctx.fillStyle = zoneAbove;
                ctx.fillRect(u.bbox.left, layout.above.y, u.bbox.width, layout.above.height);
                ctx.fillStyle = zoneBelow;
                ctx.fillRect(u.bbox.left, layout.below.y, u.bbox.width, layout.below.height);
                ctx.restore();

                // The rule goes OVER the series, so it beats the gridline uPlot drew at zero.
                // Underneath, that thin gridline would sit in the middle of the thick rule and
                // muddy the one line the reader is meant to find.
                ctx.save();
                ctx.strokeStyle = zeroColor;
                ctx.lineWidth = 1.75 * dpr;
                ctx.beginPath();
                ctx.moveTo(u.bbox.left, layout.zeroY);
                ctx.lineTo(u.bbox.left + u.bbox.width, layout.zeroY);
                ctx.stroke();
                ctx.restore();

                // The two names, rotated to read bottom-to-top, centred in their own half — each
                // drawn only if its half is tall enough to hold it. A dashboard cell can be
                // dragged short, and rotated text is as tall as it is wide: at a 60px plot the two
                // ran together into one unreadable `OUT ▼IN ▲`.
                const names = gutterLabels(mirror);
                ctx.save();
                ctx.font = `600 ${10.5 * dpr}px ${uiFont}`;
                ctx.fillStyle = axisColor;
                ctx.textAlign = 'center';
                ctx.textBaseline = 'middle';
                for (const [text, y, half] of [
                  [names.above, layout.aboveLabelY, layout.above.height],
                  [names.below, layout.belowLabelY, layout.below.height],
                ] as const) {
                  if (!labelFits(half, ctx.measureText(text).width)) continue;
                  ctx.save();
                  ctx.translate(MIRROR_LABEL_X * dpr, y);
                  // 🚨 `LABEL_ROTATION`, never a literal: the ▲/▼ marks are chosen for how they
                  // look after exactly this rotation, and a second copy of the angle is a way for
                  // the two to drift. They shipped pointing sideways once already.
                  ctx.rotate(LABEL_ROTATION);
                  ctx.fillText(text, 0, 0);
                  ctx.restore();
                }
                ctx.restore();
              }
            }

            const referenceLine = live.current.referenceLine;
            if (!referenceLine) return;
            const refv = referenceLine.value;
            if (!Number.isFinite(refv)) return;
            const { left, top, width, height } = u.bbox;
                const trueY = u.valToPos(refv, 'y', true);
                const aboveRange = trueY < top; // value greater than the visible max
                const belowRange = trueY > top + height; // value less than the visible min
                const y = Math.min(top + height, Math.max(top, trueY)); // pin to the edge
                const ctx = u.ctx;
                ctx.save();
                ctx.strokeStyle = refColor;
                ctx.lineWidth = 1.5 * dpr;
                ctx.setLineDash([5 * dpr, 4 * dpr]);
                ctx.beginPath();
                ctx.moveTo(left, y);
                ctx.lineTo(left + width, y);
                ctx.stroke();
                if (referenceLine.label) {
                  ctx.setLineDash([]);
                  ctx.fillStyle = refColor;
                  ctx.font = `${11 * dpr}px ${uiFont}`;
                  ctx.textAlign = 'left';
                  // Mark an off-scale threshold so a pinned line is never read as the true value.
                  const label = aboveRange
                    ? `↑ ${referenceLine.label}`
                    : belowRange
                      ? `↓ ${referenceLine.label}`
                      : referenceLine.label;
                  // Keep the label inside the plot: below the line when it's near the top edge,
                  // above it otherwise.
                  const nearTop = y - top < 14 * dpr;
                  ctx.textBaseline = nearTop ? 'top' : 'bottom';
                  ctx.fillText(label, left + 4 * dpr, y + (nearTop ? 2 * dpr : -2 * dpr));
                }
                ctx.restore();
              },
            ],
        // Both hooks exist to put the latest values back after uPlot has blanked the legend:
        // `setCursor` covers the cursor leaving (and a synced neighbour's leaving), `setData` the
        // refresh tick. Neither can loop — `setLegend(_, false)` fires no hook.
        setCursor: [applyIdleLegend],
        setData: [applyIdleLegend],
      },
    };
    const data = [timestamps, ...resolved.map((s) => s.values)] as uPlot.AlignedData;
    const plot = new uPlot(opts, data, el);
    plotRef.current = plot;
    applyIdleLegend(plot);
    // A press on the plot is a pick when the chart was given somewhere to send it.
    const onPlotClick = () => {
      const idx = plot.cursor.idx;
      const t = idx == null ? undefined : plot.data[0][idx];
      if (pickRef.current && t != null) pickRef.current(t);
    };
    plot.over.addEventListener('click', onPlotClick);
    if (pickRef.current) plot.over.style.cursor = 'pointer';

    // Resize the plot to its pane. Width always tracks the container; height tracks too in `fill`
    // mode (a resizable dashboard cell). CRITICAL: in fill mode the plot height must be the pane
    // height MINUS uPlot's own title+legend chrome — those render as extra DOM below the plot, so
    // sizing the plot to the full pane makes `.uplot` taller than the pane, card-body shows a
    // scrollbar, the scrollbar shrinks the pane, and the ResizeObserver oscillates (flickering
    // scrollbar + doubled baseline). Deferring to rAF also avoids the synchronous RO loop.
    let raf = 0;
    // The legend is capped at a share of the pane and scrolls inside it (`fillLayout.ts`): with
    // many series it wraps to many lines, and before the cap it took the whole pane and left the
    // plot its floor. `scrollHeight` is the legend's full height whatever cap it carries now.
    const plotHeight = () => {
      const title = el.querySelector<HTMLElement>('.u-title');
      const legend = el.querySelector<HTMLElement>('.u-legend');
      const split = fillSplit(el.clientHeight, title?.offsetHeight ?? 0, legend?.scrollHeight ?? 0);
      if (legend) legend.style.maxHeight = `${split.legendCap}px`;
      return split.plotHeight;
    };
    const applySize = () => {
      const w = el.clientWidth;
      if (w <= 0) return;
      if (fill && el.clientHeight > 0 && showsTimeAxis(el.clientHeight) !== timeAxis) {
        setAxisRebuild((n) => n + 1);
        return;
      }
      plot.setSize({ width: w, height: fill ? plotHeight() : height });
    };
    // Correct the first-paint estimate now that the real chrome elements are in the DOM.
    if (fill) applySize();

    const ro = new ResizeObserver(() => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(applySize);
    });
    ro.observe(el);

    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
      plot.over.removeEventListener('click', onPlotClick);
      plot.destroy();
      plotRef.current = null;
    };
    // Rebuild only on a structural/theme-affecting change; data & ranges update in place below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [structKey, height, axisRebuild]);

  // ── Update data, axis ranges, and the reference line in place (no rebuild per poll tick) ──
  useEffect(() => {
    const plot = plotRef.current;
    if (!plot) return;
    const data = [timestamps, ...resolved.map((s) => s.values)] as uPlot.AlignedData;
    // `setData` runs uPlot's scale pass, and both range functions read `live.current` — so a changed
    // (or dropped) axis pin lands here, with no rebuild. 🚨 That is the whole mechanism: this effect
    // must keep calling `setData` unconditionally. An early return added above would leave the axes
    // frozen and nothing would fail. A `setScale('x', …)` would not help either — the x range
    // function is re-run on every pass and would overwrite it (ADR-117).
    plot.setData(data);
    // `live` already holds the current formatters / reference line; setData triggered the redraw.
    // The axis pins are in the deps because nothing else would ask uPlot to re-scale — they are read
    // from `live.current` at scale time, not passed in. They key by *reference* (the reference line
    // keys by `refKey`, its content), so a caller must hand over a new array only when the window
    // actually changes; every call site does, out of state.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [timestamps, values, series, xRange, yRange, refKey, structKey]);

  return <div ref={ref} className={fill ? 'metricchart-fill' : undefined} />;
}
