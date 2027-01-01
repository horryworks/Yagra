// SPDX-License-Identifier: AGPL-3.0-only
// Topology ▸ Geo map. A pin per placed node group on a bundled world outline, coloured by the
// worst state of everything that resolves to that pin — "which of my sites is in trouble, and
// where is it". "Everything that resolves here" is geo inheritance: a folder with no coordinates
// of its own belongs to its nearest placed ancestor, so a site pin covers its racks and floors
// rather than only the nodes filed directly under it. The server does that resolution
// (`groups.rs::resolve_group_geo` → `geo_group`); this page only folds by it.
//
// The **write** side of this already existed: `PUT /api/v1/node-groups/{id}/geo`, edited from the
// group dialog. What was missing was anywhere to look at the result except a small dashboard widget.
//
// It shares its data and its colour rules with that widget (`useGroupSummary` + `listNodeGroups`,
// `worstStateFromCounts`/`countsTotal`/`stateColorVar`), so a site can never read amber here and
// green there. What it does **not** share is the projection — see the warning in `geoProjection.ts`.
//
// All the geometry lives in `geoProjection.ts` because Vitest never runs `.tsx`; what is left here
// is markup and pointer plumbing, which tsc and the build cover.

import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useConfigChanges } from '../lib/configChanges';
import { Trans, useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router-dom';
import { Card } from '../components/ui/Card';
import { Page } from '../components/ui/Page';
import { PageHeader } from '../components/ui/PageHeader';
import { ScreenLink } from '../components/ui/ScreenLink';
import { useGroupSummary } from '../dashboard/useGroupSummary';
import { usePolled } from '../dashboard/usePolled';
import { countsTotal, pinLook, pinRollupFromCounts } from '../dashboard/widgets/util';
import { TEST_IDS } from '../testIds';
import {
  alertWhatOf,
  relativeTimeMs,
  stateColorVar,
  stateLabel,
} from '../lib/format';
import { DISPLAY_ORDER } from '../lib/nodeState';
import { formatCount } from '../lib/format';
import { SeverityDot, StateMark, SvgPlug } from '../components/ui/StatusDot';
import { stateMark } from '../components/ui/statusMark';
import { api } from '../services/api';
import { sortedAlerts, useAlertStore, useMapPaneStore } from '../store';
import { usePrefsStore } from '../prefs';
import { setGeoMapDayNight, setGeoMapPlace, setGeoMapRelief } from '../serverPrefs';
import {
  clampPaneHeight,
  defaultPaneHeight,
  heightFromDrag,
  heightFromKey,
} from './mapPaneHeight';
import {
  clampGeoScale,
  clampGeoView,
  fitPins,
  fitWorld,
  geoScaleBar,
  geoWraps,
  type GeoView,
  GEO_TILE_UNITS,
  MAP_HEIGHT,
  MAP_WIDTH,
  MAX_GEO_SCALE,
  placedOnly,
  placeFromView,
  project,
  viewFromPlace,
  visibleGeoTiles,
  wrapPinX,
  zoomGeoView,
} from './geoProjection';
import { pictureShift, pinTransform, wheelFactor } from './geoMotion';
import { type PaneSize, useGeoMotion } from './useGeoMotion';
import { backdropGround, drawBackdrop, paintBackdrop, whenIdle } from './geoBackdrop';
import { type GeoTile, placeGeoTiles, useGeoTiles, wantedTiles } from './geoTiles';
import {
  SKIES,
  type Sky,
  TWILIGHT_LEVELS,
  skyAt,
  sunAltitude,
  sunPosition,
  twilightPaths,
} from './geoDayNight';
import { WORLD_LAKES, WORLD_OUTLINE } from './worldOutline';
import { RELIEF_LEGEND, reliefLayers, useGeoRelief, type ReliefLayer } from './geoRelief';
import { nodeHref, nodesPageHref, topologyMapHref } from '../lib/entityHref';
import { AnchoredPopover } from '../components/ui/AnchoredPopover';
import { AlertWhatText } from '../widgets/AlertWhatText';
import type { NodeGroup } from '../types/api';
import type { StateCounts } from '../dashboard/widgets/util';
import {
  alertNodeIds,
  nodeNameBatches,
  PIN_ALERT_ROWS,
  pinAlertRows,
  placesFromNames,
  stateBreakdown,
  type NodePlace,
} from './geoPinAlerts';
import { clusterPins, splitsAt, type PinCluster } from './geoCluster';
import { MinusIcon, PlusIcon } from '../components/ui/icons';
import './GeoMapPage.css';

/** The legend's day/night swatches: how many of the four shades lie over a place with that sky. */
const SKY_DEPTH: Record<Sky, number> = {
  day: 0,
  twilight: 2,
  night: TWILIGHT_LEVELS.length,
};
const SKY_LEGEND = SKIES.map((sky) => ({ sky, depth: SKY_DEPTH[sky] }));

/** How long the map must rest before where it is looking is written down (ADR-218). A drag or a
 *  burst of wheel ticks is one move, not one save per frame. */
const PLACE_SAVE_QUIET_MS = 500;

/** The id the second copy of the world points at (ADR-218). One Geo map is mounted at a time. */
const WORLD_ID = 'geopage-world';

/** How far past each edge of the pane the world is drawn, so a short drag shows drawn map rather
 *  than the coarse backdrop (ADR-293). */
const OVERSCAN = 128;

/** A pin's radius, and the size of the count on a marker, in CSS pixels at every zoom. */
const PIN_R = 5;
const CLUSTER_COUNT_PX = 9;

/** A hair beyond a tile's square, as its filled shapes are, so two squares leave no seam. */
const TILE_PAD = 0.01;

/**
 * The fine tiles, drawn over the world outline (ADR-207): each tile's square in the ocean colour
 * first, so the coarser land cannot show past the finer coast, then every tile's land, its inland
 * water, and last the shoreline — the only stroked list, since the filled shapes' edges include
 * the cut along the square. Memoized, so a drag re-renders none of its paths.
 */
const GeoDetailLayer = memo(function GeoDetailLayer({ tiles }: { tiles: [string, GeoTile][] }) {
  if (tiles.length === 0) return null;
  const pad = TILE_PAD;
  const placed = placeGeoTiles(tiles);
  return (
    <g>
      {placed.map(({ key, o }) => (
        <rect
          className="geopage-ocean"
          key={key}
          x={o.x - pad}
          y={o.y - pad}
          width={GEO_TILE_UNITS + 2 * pad}
          height={GEO_TILE_UNITS + 2 * pad}
        />
      ))}
      {placed.map(({ key, tile, at }) => (
        <g transform={at} key={key}>
          {tile.land.map((d, i) => (
            <path className="geopage-detail-land" d={d} key={i} />
          ))}
        </g>
      ))}
      {placed.map(({ key, tile, at }) => (
        <g transform={at} key={key}>
          {tile.water.map((d, i) => (
            <path className="geopage-detail-water" d={d} key={i} />
          ))}
        </g>
      ))}
      {placed.map(({ key, tile, at }) => (
        <g transform={at} key={key}>
          {tile.coast.map((d, i) => (
            <path className="geopage-coast" d={d} key={i} />
          ))}
        </g>
      ))}
    </g>
  );
});

/** The id the relief's sea bands are drawn under, so the fine tiles can show them again. */
const RELIEF_SEA_ID = 'geopage-relief-sea';
/** The clip that limits that second showing to the squares whose fine tiles have loaded. */
const RELIEF_TILES_CLIP_ID = 'geopage-relief-tiles';
/** How far the relief runs past 180° on each side, in map units — the generator's `EW_OVERLAP`. */
const RELIEF_EW_OVERLAP = 0.1;

/**
 * The world in relief colours (ADR-220), in place of the ocean, outline, lakes and detail layer.
 * The order is the point: the sea bands under the land; under the fine tiles' land, the sea bands
 * again, clipped to the loaded squares, so the coarse outline's overhang into the sea takes the
 * right depth colour instead of a flat square; the land bands over every land; and the water
 * last, so a lake high in the mountains is not painted over by the band it sits in.
 */
const GeoReliefLayer = memo(function GeoReliefLayer({
  sea,
  land,
  tiles,
}: {
  sea: ReliefLayer[];
  land: ReliefLayer[];
  tiles: [string, GeoTile][];
}) {
  const pad = TILE_PAD;
  const placed = placeGeoTiles(tiles);
  return (
    <g>
      {/* A hair wider than the world, as the bands are, so the wrapped copy overlaps this one
          at 180° rather than leaving an anti-aliased line where the two meet. */}
      <rect
        className="geopage-relief-sea-0"
        x={-RELIEF_EW_OVERLAP}
        y={0}
        width={MAP_WIDTH + 2 * RELIEF_EW_OVERLAP}
        height={MAP_HEIGHT}
      />
      <g id={RELIEF_SEA_ID}>
        {sea.map((l) => (
          <path className={l.className} d={l.d} key={l.className} />
        ))}
      </g>
      {WORLD_OUTLINE.map((d, i) => (
        <path className="geopage-land geopage-relief-lowland" d={d} key={i} />
      ))}
      {placed.length > 0 && (
        <>
          <clipPath id={RELIEF_TILES_CLIP_ID}>
            {placed.map(({ key, o }) => (
              <rect
                key={key}
                x={o.x - pad}
                y={o.y - pad}
                width={GEO_TILE_UNITS + 2 * pad}
                height={GEO_TILE_UNITS + 2 * pad}
              />
            ))}
          </clipPath>
          <g clipPath={`url(#${RELIEF_TILES_CLIP_ID})`}>
            <rect
              className="geopage-relief-sea-0"
              x={0}
              y={0}
              width={MAP_WIDTH}
              height={MAP_HEIGHT}
            />
            <use href={`#${RELIEF_SEA_ID}`} />
          </g>
          {placed.map(({ key, tile, at }) => (
            <g transform={at} key={key}>
              {tile.land.map((d, i) => (
                <path className="geopage-detail-land geopage-relief-lowland" d={d} key={i} />
              ))}
            </g>
          ))}
        </>
      )}
      {land.map((l) => (
        <path className={l.className} d={l.d} key={l.className} />
      ))}
      {WORLD_LAKES.map((d, i) => (
        <path className="geopage-lake geopage-relief-sea-4" d={d} key={i} />
      ))}
      {placed.map(({ key, tile, at }) => (
        <g transform={at} key={key}>
          {tile.water.map((d, i) => (
            <path className="geopage-detail-water geopage-relief-sea-4" d={d} key={i} />
          ))}
        </g>
      ))}
      {placed.map(({ key, tile, at }) => (
        <g transform={at} key={key}>
          {tile.coast.map((d, i) => (
            <path className="geopage-coast" d={d} key={i} />
          ))}
        </g>
      ))}
    </g>
  );
});

/**
 * One world: the ground, the coast and the night side. Memoized on what it draws, so moving the map
 * re-renders none of its paths (ADR-293) — there are close to three thousand.
 */
const GeoWorldLayer = memo(function GeoWorldLayer({
  relief,
  tiles,
  night,
}: {
  relief: { sea: ReliefLayer[]; land: ReliefLayer[] } | null;
  tiles: [string, GeoTile][];
  night: string[];
}) {
  return (
    <g id={WORLD_ID}>
      {relief ? (
        <GeoReliefLayer sea={relief.sea} land={relief.land} tiles={tiles} />
      ) : (
        <>
          {/* Ocean, so the outline reads as land rather than as floating shapes. */}
          <rect className="geopage-ocean" x={0} y={0} width={MAP_WIDTH} height={MAP_HEIGHT} />
          {WORLD_OUTLINE.map((d, i) => (
            <path className="geopage-land" d={d} key={i} />
          ))}
          {/* Inland water, in the ocean colour, over the land it sits in. */}
          {WORLD_LAKES.map((d, i) => (
            <path className="geopage-lake" d={d} key={i} />
          ))}
          {/* The fine coastline over the world outline where it has loaded (ADR-207). */}
          <GeoDetailLayer tiles={tiles} />
        </>
      )}
      {/* The night side, four stacked shades from sunset to the end of astronomical twilight
          (ADR-189). Over the land, under the pins: a site's colour is its health and must read
          the same at midnight as at noon. */}
      {night.map((d, i) => (
        <path className="geopage-night" d={d} key={i} />
      ))}
    </g>
  );
});

export function GeoMapPage() {
  const { t } = useTranslation('topology');
  const navigate = useNavigate();
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const worldRef = useRef<SVGSVGElement | null>(null);
  const pinsRef = useRef<SVGSVGElement | null>(null);
  const pinLayerRef = useRef<SVGGElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const backdrop = useRef<HTMLCanvasElement | null>(null);
  const scaleRef = useRef<HTMLDivElement | null>(null);
  /** The pane's inner size: a ref for the movement, state for what is rendered from it. */
  const size = useRef<PaneSize>({ w: 0, h: 0 });
  const [pane, setPane] = useState<PaneSize>({ w: 0, h: 0 });

  /** Show `live` with the layers drawn for `drawn` (ADR-293): the world as one moved picture, the
   *  backdrop copied under it, each pin put where its site now is, and the scale bar re-measured. */
  const paint = useCallback((drawn: GeoView, live: GeoView) => {
    const { w, h } = size.current;
    if (worldRef.current) {
      const s = pictureShift(drawn, live, w);
      worldRef.current.style.transform = `translate(${s.dx}px, ${s.dy}px) scale(${s.k})`;
    }
    if (canvasRef.current && backdrop.current && w > 0 && h > 0) {
      drawBackdrop(canvasRef.current, backdrop.current, live, w, h);
    }
    for (const el of pinLayerRef.current?.children ?? []) {
      const { x, y } = (el as SVGGElement).dataset;
      el.setAttribute('transform', pinTransform(Number(x), Number(y), live));
    }
    const bar = geoScaleBar(live, w, h);
    if (scaleRef.current && bar) {
      scaleRef.current.style.width = `${bar.px}px`;
      scaleRef.current.textContent = t('geo.scale', { km: formatCount(bar.km) });
    }
  }, [t]);

  // Where the map is looking. Remembered on the account in degrees (ADR-218), not here in pixels:
  // `geoMapPlace` is read once the pane is measured, and written back once the operator has moved
  // the map and let it rest. `view` is what the map is drawn for; see `useGeoMotion.ts`.
  /** A press that has not turned into a drag: it may still be a click on a marker. */
  const pressed = useRef(false);
  const { view, live, target, jumpTo, glideTo, follow, settle } = useGeoMotion(
    size,
    OVERSCAN,
    pressed,
    paint,
  );
  const storedPlace = usePrefsStore((s) => s.geoMapPlace);
  /** Whether the operator has moved the map since this page opened. Until then the account's place
   *  may still replace the view when it arrives, and nothing is saved: opening the page and
   *  fitting the pins is not a choice anyone made (ADR-218 decision 6). */
  const touched = useRef(false);
  /** A move of the operator's that has not been written down yet. */
  const unsaved = useRef(false);
  /** Every move the operator makes goes through one of these two, which mark it as theirs. */
  const moveTo = useCallback(
    (next: GeoView) => {
      touched.current = true;
      unsaved.current = true;
      glideTo(next);
    },
    [glideTo],
  );
  const dragTo = useCallback(
    (next: GeoView) => {
      touched.current = true;
      unsaved.current = true;
      follow(next);
    },
    [follow],
  );
  const measure = useCallback((): PaneSize => {
    const el = wrapRef.current;
    if (el) size.current = { w: el.clientWidth, h: el.clientHeight };
    return size.current;
  }, []);
  const drag = useRef<{ x: number; y: number; tx: number; ty: number } | null>(null);
  // Live pointers by id: one pans, two pinch-zoom. Mirrors `TopologyMap`'s gesture handling so the
  // two maps in this product feel the same under a finger.
  const pointers = useRef<Map<number, { x: number; y: number }>>(new Map());
  const pinch = useRef<{
    dist: number;
    cx: number;
    cy: number;
    scale: number;
    tx: number;
    ty: number;
  } | null>(null);

  const { summary, loading, error } = useGroupSummary();
  // Re-read at once when someone changes a folder (its location lives on it), not only on the tick.
  const configChanges = useConfigChanges();
  const groups = usePolled(() => api.listNodeGroups(), [configChanges]);

  // Pane height: the operator's stored preference, or one derived from this window. Re-clamped on
  // read so a height saved on a big monitor cannot swallow a laptop screen.
  const storedHeight = useMapPaneStore((s) => s.geoHeight);
  const setStoredHeight = useMapPaneStore((s) => s.setGeoHeight);
  const viewportH = typeof window === 'undefined' ? 0 : window.innerHeight;
  const paneHeight =
    storedHeight == null ? defaultPaneHeight(viewportH) : clampPaneHeight(storedHeight, viewportH);
  const resize = useRef<{ y: number; h: number } | null>(null);

  const placed = useMemo(() => placedOnly(groups.data ?? []), [groups.data]);
  const placedById = useMemo(() => new Map(placed.map((g) => [g.id, g])), [placed]);

  // Day/night shading (ADR-189). On unless this account switched it off; the clock it is drawn for
  // moves once a minute, and only while the shading is showing.
  const dayNight = usePrefsStore((s) => s.geoMapDayNight) !== false;
  // Elevation colouring (ADR-220). Off unless this account switched it on; the bands are fetched
  // the first time it is, and the map stays grey until they arrive.
  const reliefOn = usePrefsStore((s) => s.geoMapRelief) === true;
  const relief = useGeoRelief(reliefOn);
  const reliefBands = useMemo(() => (relief ? reliefLayers(relief) : null), [relief]);
  const [skyTime, setSkyTime] = useState(() => new Date());
  /** The pin whose bubble is open, and where (ADR-191). */
  const [pinMenu, setPinMenu] = useState<{ id: string; at: { x: number; y: number } } | null>(null);
  const closePinMenu = useCallback(() => setPinMenu(null), []);
  /** The overlapping sites whose list is open (ADR-206): a snapshot of the members, so zooming
   *  while it is open cannot change what the list names. */
  const [clusterMenu, setClusterMenu] = useState<{
    cluster: PinCluster;
    at: { x: number; y: number };
  } | null>(null);
  const closeClusterMenu = useCallback(() => setClusterMenu(null), []);
  /** Counts the presses that opened a bubble, so each one replays the ripple on its marker
   *  (ADR-206 Inc.2) — pressing the same pin twice is a new key, not the same element. */
  const [pulse, setPulse] = useState(0);
  const openPin = useCallback((id: string, at: { x: number; y: number }) => {
    setPinMenu({ id, at });
    setPulse((n) => n + 1);
  }, []);
  const openCluster = useCallback((cluster: PinCluster, at: { x: number; y: number }) => {
    setClusterMenu({ cluster, at });
    setPulse((n) => n + 1);
  }, []);
  useEffect(() => {
    if (!dayNight) return;
    setSkyTime(new Date());
    const id = window.setInterval(() => setSkyTime(new Date()), 60_000);
    return () => window.clearInterval(id);
  }, [dayNight]);
  const nightPaths = useMemo(() => (dayNight ? twilightPaths(skyTime) : []), [dayNight, skyTime]);
  const sun = useMemo(() => sunPosition(skyTime), [skyTime]);

  const fit = useCallback(() => {
    const { w, h } = measure();
    if (w > 0) moveTo(fitPins(placed, w, h));
  }, [placed, measure, moveTo]);

  // Place the map: where the operator left it (ADR-218), or around the pins once the folders have
  // arrived; until either is known it shows the whole world, so there is a map to look at while the
  // server answers (ADR-293 decision 5). `fitted` is what stops the 15s poll refresh from stomping
  // the view every tick, `placedAt` does the same for the account's place (the pins change identity
  // with every poll, and placing it again would undo a resize, which holds the view), and `touched`
  // keeps a view the operator has moved. The account's place can
  // arrive after the pins were fitted (a sign-in moments ago) and still wins over the fit; the
  // page's own saves come back through here too, and are skipped by `touched`.
  // 🚨 `pane.w` is what makes this run once the pane has been measured: nothing else it watches
  // changes when that happens after the answers.
  const fitted = useRef(false);
  const placedAt = useRef<typeof storedPlace>(null);
  const foldersKnown = groups.data != null;
  useEffect(() => {
    if (touched.current || pane.w <= 0) return;
    const { w, h } = size.current;
    if (storedPlace) {
      if (placedAt.current !== storedPlace) jumpTo(viewFromPlace(storedPlace, w, h));
      placedAt.current = storedPlace;
    } else if (foldersKnown) {
      if (!fitted.current) jumpTo(fitPins(placed, w, h));
      fitted.current = true;
    } else {
      jumpTo(fitWorld(w, h));
    }
    // `pane` as a whole is not a dependency: a resize holds the view instead of placing it again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [placed, foldersKnown, storedPlace, pane.w > 0, jumpTo]);

  // Write down where the map is looking once it has rested (ADR-218), and on the way out, so a
  // move made just before leaving the page is not lost.
  useEffect(() => {
    if (!touched.current || !view) return;
    const place = placeFromView(view, size.current.w, size.current.h);
    if (!place) return;
    const id = window.setTimeout(() => {
      unsaved.current = false;
      setGeoMapPlace(place);
    }, PLACE_SAVE_QUIET_MS);
    return () => window.clearTimeout(id);
  }, [view]);
  useEffect(
    () => () => {
      // Where it was heading, not where it is drawn: the page may be left mid-move.
      const to = target.current;
      const place = unsaved.current && to && placeFromView(to, size.current.w, size.current.h);
      if (place) setGeoMapPlace(place);
    },
    [target],
  );

  // Refit when the operator resizes the pane. This deliberately *does* stomp the current pan/zoom,
  // unlike the poll refresh above: dragging the pane is a direct request for more (or less) map, and
  // leaving the old transform would just add empty space at the new size. The inline height is
  // applied in the same render, so `clientHeight` is already the new one by the time this runs.
  // Not on the first render: that height is the stored one, and the view is the placement above.
  const fittedHeight = useRef(paneHeight);
  useEffect(() => {
    if (fittedHeight.current === paneHeight) return;
    fittedHeight.current = paneHeight;
    const { w, h } = measure();
    if (w <= 0) return;
    touched.current = true;
    unsaved.current = true;
    jumpTo(fitPins(placed, w, h));
    // `placed` is intentionally not a dependency — a poll that returns the same sites must not
    // refit. Only a height change should.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [paneHeight]);

  // The map is drawn before the folders and their tallies arrive; its pins wait for both, because a
  // site without its tally would be drawn as one with no nodes.
  const busy = (loading && !summary) || (groups.loading && !groups.data);
  const mapShown = !error && !groups.error;

  // The pane's width follows the window, so hold the view inside the pane whenever the pane is
  // measured — first when it mounts, then on every resize (ADR-188).
  useEffect(() => {
    const el = wrapRef.current;
    if (!mapShown || !el || typeof ResizeObserver === 'undefined') return;
    const hold = () => {
      const { w, h } = measure();
      setPane((p) => (p.w === w && p.h === h ? p : { w, h }));
      if (w > 0 && h > 0 && live.current) jumpTo(clampGeoView(live.current, w, h));
    };
    const ro = new ResizeObserver(hold);
    ro.observe(el);
    return () => ro.disconnect();
  }, [mapShown, measure, jumpTo, live]);

  /** Zoom by `factor` from where the map is heading, so quick presses add up. */
  const zoomAround = useCallback(
    (factor: number, x: number, y: number) => {
      const { w, h } = size.current;
      if (target.current) moveTo(zoomGeoView(target.current, factor, x, y, w, h));
    },
    [moveTo, target],
  );
  /** Zoom around the pane's centre — the buttons have no cursor to anchor on. */
  const zoomCentre = useCallback(
    (factor: number) => zoomAround(factor, size.current.w / 2, size.current.h / 2),
    [zoomAround],
  );

  // Not React's `onWheel`: that listener is passive, so the page could not stop a trackpad pinch
  // from zooming the whole browser along with the map.
  useEffect(() => {
    const el = pinsRef.current;
    if (!mapShown || !el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = el.getBoundingClientRect();
      // Keep the point under the cursor fixed while zooming.
      zoomAround(wheelFactor(e), e.clientX - rect.left, e.clientY - rect.top);
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [mapShown, zoomAround]);

  const onPointerDown = useCallback(
    (e: React.PointerEvent) => {
      const now = live.current;
      if (!now) return;
      pressed.current = pointers.current.size === 0;
      // A press stops a zoom that is still running, where it is.
      if (target.current !== now) dragTo(now);
      (e.target as Element).setPointerCapture?.(e.pointerId);
      pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
      const el = wrapRef.current;
      if (pointers.current.size >= 2 && el) {
        const [p1, p2] = [...pointers.current.values()];
        const rect = el.getBoundingClientRect();
        pinch.current = {
          dist: Math.hypot(p2.x - p1.x, p2.y - p1.y) || 1,
          cx: (p1.x + p2.x) / 2 - rect.left,
          cy: (p1.y + p2.y) / 2 - rect.top,
          scale: now.scale,
          tx: now.tx,
          ty: now.ty,
        };
        drag.current = null;
      } else {
        drag.current = { x: e.clientX, y: e.clientY, tx: now.tx, ty: now.ty };
      }
    },
    [dragTo, live, target],
  );

  const onPointerMove = useCallback(
    (e: React.PointerEvent) => {
      if (!pointers.current.has(e.pointerId)) return;
      pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
      const p = pinch.current;
      const el = wrapRef.current;
      const now = live.current;
      if (!el || !now) return;
      const { w, h } = size.current;
      if (p && pointers.current.size >= 2) {
        pressed.current = false;
        const [p1, p2] = [...pointers.current.values()];
        const dist = Math.hypot(p2.x - p1.x, p2.y - p1.y) || 1;
        const rect = el.getBoundingClientRect();
        const mx = (p1.x + p2.x) / 2 - rect.left;
        const my = (p1.y + p2.y) / 2 - rect.top;
        const scale = clampGeoScale(p.scale * (dist / p.dist), w, h);
        const k = scale / p.scale;
        dragTo(
          clampGeoView(
            {
              scale,
              tx: p.cx - (p.cx - p.tx) * k + (mx - p.cx),
              ty: p.cy - (p.cy - p.ty) * k + (my - p.cy),
            },
            w,
            h,
          ),
        );
        return;
      }
      const d = drag.current;
      // A press that has not moved is not a drag.
      if (!d || (e.clientX === d.x && e.clientY === d.y && target.current === now)) return;
      pressed.current = false;
      dragTo(
        clampGeoView(
          { scale: now.scale, tx: d.tx + (e.clientX - d.x), ty: d.ty + (e.clientY - d.y) },
          w,
          h,
        ),
      );
    },
    [dragTo, live, target],
  );

  const onPointerUp = useCallback(
    (e: React.PointerEvent) => {
      // Also the leave handler, which fires for a pointer that never pressed.
      if (!pointers.current.delete(e.pointerId)) return;
      (e.target as Element).releasePointerCapture?.(e.pointerId);
      if (pointers.current.size < 2) pinch.current = null;
      const now = live.current;
      if (pointers.current.size === 1) {
        const [only] = [...pointers.current.values()];
        drag.current = now ? { x: only.x, y: only.y, tx: now.tx, ty: now.ty } : null;
      } else if (pointers.current.size === 0) {
        drag.current = null;
        if (pressed.current) {
          // The click follows this event; redraw after it, so the marker is still there to take it.
          pressed.current = false;
          window.setTimeout(settle, 0);
        } else {
          // Nothing is moving any more, so the redraw cannot be felt: do it now.
          settle();
        }
      }
    },
    [live, settle],
  );

  // ── Pane resize (the handle along the bottom edge) ─────────────────────────
  const onResizeDown = useCallback(
    (e: React.PointerEvent) => {
      (e.target as Element).setPointerCapture?.(e.pointerId);
      resize.current = { y: e.clientY, h: paneHeight };
    },
    [paneHeight],
  );
  const onResizeMove = useCallback(
    (e: React.PointerEvent) => {
      const r = resize.current;
      if (!r) return;
      setStoredHeight(heightFromDrag(r.h, r.y, e.clientY, window.innerHeight));
    },
    [setStoredHeight],
  );
  const onResizeUp = useCallback((e: React.PointerEvent) => {
    (e.target as Element).releasePointerCapture?.(e.pointerId);
    resize.current = null;
  }, []);
  const onResizeKey = useCallback(
    (e: React.KeyboardEvent) => {
      // Keyboard-operable, like every other primary control (ui-conventions.md).
      const dir = e.key === 'ArrowDown' ? 1 : e.key === 'ArrowUp' ? -1 : 0;
      if (dir === 0) return;
      e.preventDefault();
      setStoredHeight(heightFromKey(paneHeight, dir, window.innerHeight));
    },
    [paneHeight, setStoredHeight],
  );

  const v = view ?? { tx: 0, ty: 0, scale: 1 };
  // Per-pin totals, not per-folder: a group with no coordinates of its own is counted at the
  // nearest placed ancestor's pin (geo inheritance), which the server resolved into `geo_group`.
  const pins = useMemo(
    () => pinRollupFromCounts(summary?.groups ?? {}, groups.data ?? []),
    [summary, groups.data],
  );
  // The legend names the hollow ring only while one is on the map.
  const hasEmptyPin = !busy && placed.some((g) => pinLook(pins[g.id]) === 'empty');
  // Pins that overlap on screen are drawn as one marker (ADR-206). Grouped by scale only, so a
  // drag never moves a site from one marker to another.
  const clusters = useMemo(
    () =>
      clusterPins(
        placed.map((g) => ({
          id: g.id,
          name: g.name,
          ...project(g.latitude, g.longitude),
          counts: pins[g.id],
        })),
        v.scale,
      ),
    [placed, pins, v.scale],
  );

  // The fine coastline tiles under the pane (ADR-207), none below the detail zoom. Kept as state
  // so a drag that stays inside the same tiles changes nothing the tile layer reads.
  const [tileKeys, setTileKeys] = useState<string[]>([]);
  useEffect(() => {
    const { w, h } = pane;
    const next =
      view && w > 0
        ? wantedTiles(
            visibleGeoTiles(
              { ...view, tx: view.tx + OVERSCAN, ty: view.ty + OVERSCAN },
              w + 2 * OVERSCAN,
              h + 2 * OVERSCAN,
            ),
          )
        : [];
    setTileKeys((prev) => (prev.join(',') === next.join(',') ? prev : next));
  }, [view, pane]);
  const detailTiles = useGeoTiles(tileKeys);

  // The backdrop (ADR-293 decision 4), painted while the browser is idle: the ground when the
  // colouring or the theme changes, then the night over a copy of it once a minute.
  const theme = usePrefsStore((s) => s.theme);
  const [ground, setGround] = useState<HTMLCanvasElement | null>(null);
  useEffect(() => {
    if (!mapShown) return;
    return whenIdle(() => {
      const host = wrapRef.current;
      if (!host) return;
      const { ground: base, shapes } = backdropGround(reliefBands);
      setGround(paintBackdrop(host, base, shapes));
    });
  }, [mapShown, reliefBands, theme]);
  useEffect(() => {
    const host = wrapRef.current;
    if (!host || !ground) return;
    backdrop.current = paintBackdrop(
      host,
      ground,
      nightPaths.map((d) => ({ className: 'geopage-night', paths: [d] })),
    );
  }, [ground, nightPaths]);

  /** Zoom in around a marker, from its list. */
  const zoomAt = useCallback(
    (c: PinCluster) => {
      const cur = target.current;
      if (cur) zoomAround(3, wrapPinX(c.x, cur) * cur.scale + cur.tx, c.y * cur.scale + cur.ty);
    },
    [zoomAround, target],
  );

  return (
    <Page layout="canvas">
      <PageHeader title={t('geo.title')} />
      {/* Wrapped, so when it is the canvas's last child the wrapper fills the height, not the card. */}
      {(error || groups.error) && (
        <div>
          <Card>
            <p className="muted">{t('geo.error')}</p>
          </Card>
        </div>
      )}
      {mapShown && (
        <>
          {/* The empty state is a caption over a live map, not instead of one: an operator with no
              coordinates set needs to see what the page is for and be told where to set them. */}
          {!busy && placed.length === 0 && (
            <p className="muted">
              <Trans t={t} i18nKey="geo.empty" components={{ lnk: <ScreenLink to="/nodes" /> }} />
            </p>
          )}
          {/* No wider than the world is at this height (ADR-188 Inc.2), so a wide monitor does
              not get a band of grey either side of the map. The aspect comes from the projection,
              not from the stylesheet — see `.geopage-frame`. */}
          <div
            className="geopage-frame"
            style={
              {
                '--geo-pane-h': `${paneHeight}px`,
                '--geo-aspect': MAP_WIDTH / MAP_HEIGHT,
              } as React.CSSProperties
            }
          >
            <div className="geopage-map" ref={wrapRef} style={{ height: `${paneHeight}px` }}>
              <div className="geopage-controls">
                <button
                  className="geopage-ctl geopage-ctl-daynight"
                  onClick={() => setGeoMapDayNight(!dayNight)}
                  aria-pressed={dayNight}
                  title={t('geo.dayNight.toggle')}
                  aria-label={t('geo.dayNight.toggle')}
                >
                  <svg viewBox="0 0 16 16" aria-hidden="true">
                    <circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" strokeWidth="1.3" />
                    <path d="M8 2a6 6 0 0 1 0 12z" fill="currentColor" />
                  </svg>
                  {t('geo.dayNight.label')}
                </button>
                <button
                  className="geopage-ctl geopage-ctl-relief"
                  onClick={() => setGeoMapRelief(!reliefOn)}
                  aria-pressed={reliefOn}
                  title={t('geo.relief.toggle')}
                  aria-label={t('geo.relief.toggle')}
                >
                  <svg viewBox="0 0 16 16" aria-hidden="true">
                    <path d="M1 13.5 6 5l3 5 2-3 4 6.5z" fill="currentColor" />
                  </svg>
                  {t('geo.relief.label')}
                </button>
                <button
                  className="geopage-ctl"
                  onClick={fit}
                  title={t('map.control.fitToView')}
                  aria-label={t('map.control.fitToView')}
                >
                  {t('map.control.fit')}
                </button>
                <button
                  className="geopage-ctl"
                  onClick={() => zoomCentre(1.3)}
                  title={t('map.control.zoomIn')}
                  aria-label={t('map.control.zoomIn')}
                >
                  <PlusIcon />
                </button>
                <button
                  className="geopage-ctl"
                  onClick={() => zoomCentre(1 / 1.3)}
                  title={t('map.control.zoomOut')}
                  aria-label={t('map.control.zoomOut')}
                >
                  <MinusIcon />
                </button>
              </div>
              {busy && (
                <p className="geopage-loading" role="status">
                  {t('common:loading')}
                </p>
              )}
              <canvas className="geopage-backdrop" ref={canvasRef} aria-hidden="true" />
              {/* The world as a picture: drawn for `view`, a little past the pane on every side,
                  and only moved while the map is moving (ADR-293). */}
              <svg
                className="geopage-svg geopage-world"
                ref={worldRef}
                width={pane.w + 2 * OVERSCAN}
                height={pane.h + 2 * OVERSCAN}
                style={{
                  left: -OVERSCAN,
                  top: -OVERSCAN,
                  transformOrigin: `${OVERSCAN}px ${OVERSCAN}px`,
                }}
                aria-hidden="true"
              >
                <g
                  transform={`translate(${v.tx + OVERSCAN} ${v.ty + OVERSCAN}) scale(${v.scale})`}
                >
                  {/* One world, drawn once and shown a second time one width to the right by the
                      `<use>` below, so a drag across the date line keeps going (ADR-218). A pane
                      is never wider than one world, so two copies cover every view. */}
                  <GeoWorldLayer relief={reliefBands} tiles={detailTiles} night={nightPaths} />
                  {geoWraps(v.scale, pane.w) && <use href={`#${WORLD_ID}`} x={MAP_WIDTH} />}
                </g>
              </svg>
              {/* The pins, and the surface that takes every pointer. Drawn in the pane's own
                  pixels, so a pin keeps its size at any zoom; `paint` keeps each one on its site. */}
              <svg
                className="geopage-svg geopage-pins"
                ref={pinsRef}
                width="100%"
                height="100%"
                role="img"
                aria-label={t('geo.aria', { count: placed.length })}
                onPointerDown={onPointerDown}
                onPointerMove={onPointerMove}
                onPointerUp={onPointerUp}
                onPointerCancel={onPointerUp}
                onPointerLeave={onPointerUp}
              >
                <g ref={pinLayerRef}>
                  {(busy ? [] : clusters).map((c) => {
                    const r = PIN_R;
                    if (c.members.length > 1) {
                      const look = pinLook(c.counts);
                      const label = t('geo.cluster.title', {
                        count: c.members.length,
                      });
                      return (
                        <g
                          className="geopage-pin geopage-cluster"
                          data-testid={TEST_IDS.geoMapCluster}
                          key={`cluster:${c.key}`}
                          data-x={c.x}
                          data-y={c.y}
                          transform={pinTransform(c.x, c.y, v)}
                          role="button"
                          tabIndex={0}
                          aria-haspopup="dialog"
                          onClick={(e) => openCluster(c, { x: e.clientX, y: e.clientY })}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' || e.key === ' ') {
                              e.preventDefault();
                              const b = e.currentTarget.getBoundingClientRect();
                              openCluster(c, {
                                x: b.left + b.width / 2,
                                y: b.top + b.height / 2,
                              });
                            }
                          }}
                        >
                          <title>
                            {look === 'empty' ? label : `${label} — ${stateLabel(look)}`}
                          </title>
                          {clusterMenu?.cluster.key === c.key && (
                            <PressMark r={r * 3} pulse={pulse} />
                          )}
                          <circle className="geopage-pin-halo" r={r * 2.6} />
                          {look === 'empty' ? (
                            <circle className="geopage-pin-dot geopage-pin-empty" r={r * 1.7} />
                          ) : (
                            <circle
                              className="geopage-pin-dot"
                              r={r * 1.7}
                              style={{ fill: stateColorVar(look) }}
                            />
                          )}
                          {/* On the rim: the disc holds the number of sites. */}
                          {look !== 'empty' && stateMark(look) === 'plug' && (
                            <>
                              <circle className="geopage-pin-dot plug-disc" cx={r * 1.7} cy={-r * 1.7} r={r * 1.3} />
                              <SvgPlug cx={r * 1.7} cy={-r * 1.7} size={r * 2} />
                            </>
                          )}
                          <text
                            className="geopage-cluster-count"
                            textAnchor="middle"
                            dominantBaseline="central"
                            fontSize={CLUSTER_COUNT_PX}
                          >
                            {c.members.length}
                          </text>
                        </g>
                      );
                    }
                    const g = c.members[0];
                    const look = pinLook(g.counts);
                    const total = g.counts ? countsTotal(g.counts) : 0;
                    const lat = placedById.get(g.id)?.latitude ?? 0;
                    const lon = placedById.get(g.id)?.longitude ?? 0;
                    const sky = dayNight
                      ? t(`geo.dayNight.sky.${skyAt(sunAltitude(sun, lat, lon))}`)
                      : null;
                    return (
                      <g
                        className="geopage-pin"
                        data-testid={TEST_IDS.geoMapPin}
                        key={g.id}
                        data-x={g.x}
                        data-y={g.y}
                        transform={pinTransform(g.x, g.y, v)}
                        role="button"
                        tabIndex={0}
                        // ⚠️ The `group:` prefix is not decoration. `parseSelection` splits on the
                        // first colon and returns null without one, so a bare UUID landed on All
                        // nodes with nothing selected at all — the pin navigated, and then quietly
                        // did nothing. (`PollersPage` has always written the `node:` form.)
                        // A pin opens its bubble (ADR-191 Inc.15): the site, its alerting
                        // nodes, and where to go next. It opens at the pointer, or at the pin's
                        // centre for the keyboard.
                        aria-haspopup="dialog"
                        onClick={(e) => openPin(g.id, { x: e.clientX, y: e.clientY })}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            const r = e.currentTarget.getBoundingClientRect();
                            openPin(g.id, { x: r.left + r.width / 2, y: r.top + r.height / 2 });
                          }
                        }}
                      >
                        <title>
                          {look === 'empty'
                            ? t('geo.pinTitleEmpty', { name: g.name })
                            : t('geo.pinTitle', {
                                name: g.name,
                                state: stateLabel(look),
                                count: total,
                              })}
                          {sky && ` · ${sky}`}
                        </title>
                        {/* Halo first so the dot reads against both land and ocean. */}
                        {pinMenu?.id === g.id && <PressMark r={r * 2.3} pulse={pulse} />}
                        <circle className="geopage-pin-halo" r={r * 1.9} />
                        {/* A site with no nodes is a hollow ring: nothing there is monitored, so
                            it gets no state colour — not green, and not the grey of `unknown`. */}
                        {look === 'empty' ? (
                          <circle className="geopage-pin-dot geopage-pin-empty" r={r} />
                        ) : stateMark(look) === 'plug' ? (
                          <>
                            <circle className="geopage-pin-dot plug-disc" r={r * 1.7} />
                            <SvgPlug cx={0} cy={0} size={r * 2.6} />
                          </>
                        ) : (
                          <circle
                            className="geopage-pin-dot"
                            r={r}
                            style={{ fill: stateColorVar(look) }}
                          />
                        )}
                      </g>
                    );
                  })}
                </g>
              </svg>
              {/* Its length and its number are written by `paint`, every frame of a zoom. */}
              <div className="geopage-scale" aria-hidden="true">
                <div ref={scaleRef} />
              </div>
            </div>
            {/* Drag the bottom edge to make the map taller or shorter; the size is remembered.
                A slider role rather than a bare div so it is announced, focusable and arrow-key
                operable — the map is the content of this page, so how much of the screen it gets is
                a real control, not decoration. */}
            <div
              className="geopage-resize"
              role="slider"
              tabIndex={0}
              aria-label={t('geo.resize')}
              aria-orientation="vertical"
              aria-valuenow={paneHeight}
              onPointerDown={onResizeDown}
              onPointerMove={onResizeMove}
              onPointerUp={onResizeUp}
              onPointerCancel={onResizeUp}
              onKeyDown={onResizeKey}
              onDoubleClick={() => setStoredHeight(defaultPaneHeight(window.innerHeight))}
              title={t('geo.resize')}
            >
              <span className="geopage-resize-grip" aria-hidden="true" />
            </div>
            {/* Never colour alone (ui-conventions.md): the legend names each state in text. Derived
                from `DISPLAY_ORDER` rather than a local list, because a pin's colour comes from
                `worstStateFromCounts`, which walks the full `NodeState` union — a hand-written legend
                drops whichever state nobody remembered (it omitted `maintenance`, so a site whose
                only non-ok nodes were in a maintenance window drew a colour the legend never named). */}
            <ul className="geopage-legend">
              {DISPLAY_ORDER.map((s) => (
                <li key={s}>
                  <StateMark state={s} className="geopage-swatch" />
                  {stateLabel(s)}
                </li>
              ))}
              {hasEmptyPin && (
                <li>
                  <span className="geopage-swatch geopage-swatch-empty" />
                  {t('geo.noNodes')}
                </li>
              )}
              {reliefBands && (
                <>
                  <li className="geopage-legend-sep" aria-hidden="true" />
                  {RELIEF_LEGEND.map(({ className, level }) => (
                    <li key={className}>
                      <svg className="geopage-relief-swatch" aria-hidden="true">
                        <rect className={className} width="100%" height="100%" />
                      </svg>
                      {t('geo.relief.level', { level: formatCount(level) })}
                    </li>
                  ))}
                </>
              )}
              {dayNight && (
                <>
                  <li className="geopage-legend-sep" aria-hidden="true" />
                  {/* Each swatch is the map's ground with the night shade stacked as deep as the map
                      stacks it there, so the legend cannot drift from what is drawn. */}
                  {SKY_LEGEND.map(({ sky, depth }) => (
                    <li key={sky}>
                      <span className="geopage-sky-swatch">
                        {Array.from({ length: depth }, (_, k) => (
                          <span className="geopage-sky-shade" key={k} />
                        ))}
                      </span>
                      {t(`geo.dayNight.sky.${sky}`)}
                    </li>
                  ))}
                  <li className="geopage-legend-time">
                    {t('geo.dayNight.asOf', {
                      time: skyTime.toISOString().slice(0, 16).replace('T', ' '),
                    })}
                  </li>
                </>
              )}
            </ul>
          </div>
        </>
      )}
      {clusterMenu && (
        <ClusterBubble
          cluster={clusterMenu.cluster}
          at={clusterMenu.at}
          canZoom={
            v.scale < MAX_GEO_SCALE && splitsAt(clusterMenu.cluster.members, MAX_GEO_SCALE)
          }
          onClose={closeClusterMenu}
          onPick={(id) => {
            const at = clusterMenu.at;
            closeClusterMenu();
            openPin(id, at);
          }}
          onZoom={() => {
            const c = clusterMenu.cluster;
            closeClusterMenu();
            zoomAt(c);
          }}
        />
      )}
      {pinMenu && (
        <PinBubble
          pinId={pinMenu.id}
          at={pinMenu.at}
          name={placed.find((g) => g.id === pinMenu.id)?.name ?? ''}
          counts={pins[pinMenu.id]}
          groups={groups.data ?? []}
          onClose={closePinMenu}
          onOpen={(href) => {
            closePinMenu();
            navigate(href);
          }}
        />
      )}
    </Page>
  );
}

/**
 * The mark on the marker whose bubble is open (ADR-206 Inc.2): a ring that stays until the bubble
 * closes, and a ripple that runs once from it each time a press opens one. Drawn under the halo, so
 * the dot and its count stay on top. The ripple grows by a CSS transform, which leaves the radius
 * alone.
 */
function PressMark({ r, pulse }: { r: number; pulse: number }) {
  return (
    <>
      <circle className="geopage-pin-ripple" r={r} key={pulse} />
      <circle className="geopage-pin-ring" r={r} />
    </>
  );
}

/** The bubble a pin opens (ADR-191 Inc.15): the site's name, its state and size, the nodes under
 *  it that have an active alert, and the two places to go next. */
function PinBubble({
  pinId,
  at,
  name,
  counts,
  groups,
  onClose,
  onOpen,
}: {
  pinId: string;
  at: { x: number; y: number };
  name: string;
  counts: StateCounts | undefined;
  groups: NodeGroup[];
  onClose: () => void;
  onOpen: (href: string) => void;
}) {
  const { t } = useTranslation('topology');
  const alerts = useAlertStore((s) => s.alerts);
  const sorted = useMemo(() => sortedAlerts(alerts), [alerts]);
  const ids = useMemo(() => alertNodeIds(sorted), [sorted]);
  const idsKey = ids.join(',');
  // undefined = still asking; null = this core cannot say where a node is filed.
  const [places, setPlaces] = useState<Map<string, NodePlace> | null | undefined>(undefined);
  useEffect(() => {
    let live = true;
    const wanted = idsKey ? idsKey.split(',') : [];
    Promise.all(nodeNameBatches(wanted).map((b) => api.getNodeNames(b)))
      .then((answers) => {
        if (live) setPlaces(placesFromNames(answers.flat()));
      })
      .catch(() => {
        // A failed read places nothing; the bubble still offers both ways out.
        if (live) setPlaces(null);
      });
    return () => {
      live = false;
    };
  }, [idsKey]);

  const pinOf = useMemo(
    () => new Map(groups.flatMap((g) => (g.geo_group ? [[g.id, g.geo_group] as const] : []))),
    [groups],
  );
  const rows = places ? pinAlertRows(sorted, places, pinOf, pinId) : null;
  const total = counts ? countsTotal(counts) : 0;
  const empty = total === 0;

  return (
    <AnchoredPopover
      open
      at={at}
      role="dialog"
      label={name}
      className="geopage-pin-menu"
      onDismiss={onClose}
      // Focus the first thing to press once the bubble is placed (it is hidden while being
      // measured, and a hidden element cannot take focus), so a keyboard-opened bubble is usable.
      // An empty site's bubble has no way out but ✕, so that takes the focus instead.
      onPlacedChange={(placed) => {
        if (placed)
          document
            .querySelector<HTMLButtonElement>(
              `.geopage-pin-menu ${empty ? '.geopage-bubble-close' : '.geopage-bubble-go'}`,
            )
            ?.focus({ preventScroll: true });
      }}
    >
      <div className="geopage-bubble-head">
        <span className="geopage-bubble-name" title={name}>
          {name}
        </span>
        <button
          type="button"
          className="geopage-bubble-close"
          aria-label={t('common:actions.close')}
          onClick={onClose}
        >
          ✕
        </button>
      </div>
      <div className="geopage-bubble-sum">
        {stateBreakdown(counts).map(({ state, count }) => (
          <span key={state} className="geopage-bubble-state">
            <StateMark state={state} className="geopage-swatch" />
            {count} {stateLabel(state)}
          </span>
        ))}
        <span>{t('geo.bubble.nodes', { count: total })}</span>
        {rows && rows.length > 0 && <span>{t('geo.bubble.withAlerts', { count: rows.length })}</span>}
      </div>
      {/* An empty site has nothing to report and nowhere worth going: both ways out open an
          empty screen, and "No active alerts" would be true of nothing. */}
      {!empty && places === undefined && (
        <p className="geopage-bubble-note muted">{t('common:loading')}</p>
      )}
      {!empty && rows && rows.length === 0 && (
        <p className="geopage-bubble-note muted">{t('geo.bubble.noAlerts')}</p>
      )}
      {rows && rows.length > 0 && (
        <div className="geopage-bubble-list">
          {rows.slice(0, PIN_ALERT_ROWS).map((r) => (
            <button
              key={r.nodeId}
              type="button"
              className="geopage-bubble-go geopage-bubble-row"
              onClick={() => onOpen(nodeHref(r.nodeId))}
            >
              <SeverityDot severity={r.worst.severity} className="geopage-bubble-dot" />
              <span className="geopage-bubble-what">
                <span className="mono">{r.name}</span>{' '}
                <AlertWhatText what={alertWhatOf(r.worst)} />
              </span>
              <span className="geopage-bubble-age muted">{relativeTimeMs(r.worst.at_unix_ms)}</span>
            </button>
          ))}
          {rows.length > PIN_ALERT_ROWS && (
            <p className="geopage-bubble-more muted">
              {t('geo.bubble.more', { count: rows.length - PIN_ALERT_ROWS })}
            </p>
          )}
        </div>
      )}
      {!empty && (
        <div className="geopage-bubble-actions">
          <button
            type="button"
            className="geopage-bubble-go"
            onClick={() => onOpen(nodesPageHref({ kind: 'group', id: pinId }))}
          >
            {t('geo.pinMenu.nodes')}
          </button>
          <button
            type="button"
            className="geopage-bubble-go"
            onClick={() => onOpen(topologyMapHref({ group: pinId }))}
          >
            {t('geo.pinMenu.map')}
          </button>
        </div>
      )}
    </AnchoredPopover>
  );
}

/** The list an overlapping marker opens (ADR-206): each site under it, worst first. A row hands
 *  over to that site's own bubble; "Zoom in" is offered only while zooming can pull them apart. */
function ClusterBubble({
  cluster,
  at,
  canZoom,
  onClose,
  onPick,
  onZoom,
}: {
  cluster: PinCluster;
  at: { x: number; y: number };
  canZoom: boolean;
  onClose: () => void;
  onPick: (id: string) => void;
  onZoom: () => void;
}) {
  const { t } = useTranslation('topology');
  const title = t('geo.cluster.title', { count: cluster.members.length });
  return (
    <AnchoredPopover
      open
      at={at}
      role="dialog"
      label={title}
      className="geopage-pin-menu"
      onDismiss={onClose}
      onPlacedChange={(placed) => {
        if (placed)
          document
            .querySelector<HTMLButtonElement>('.geopage-pin-menu .geopage-bubble-row')
            ?.focus({ preventScroll: true });
      }}
    >
      <div className="geopage-bubble-head">
        <span className="geopage-bubble-name">{title}</span>
        <button
          type="button"
          className="geopage-bubble-close"
          aria-label={t('common:actions.close')}
          onClick={onClose}
        >
          ✕
        </button>
      </div>
      <div className="geopage-bubble-list geopage-cluster-list">
        {cluster.members.map((m) => {
          const look = pinLook(m.counts);
          const total = m.counts ? countsTotal(m.counts) : 0;
          return (
            <button
              key={m.id}
              type="button"
              className="geopage-bubble-go geopage-bubble-row"
              onClick={() => onPick(m.id)}
            >
              {look === 'empty' ? (
                <span className="geopage-bubble-dot geopage-bubble-dot-empty" />
              ) : (
                <StateMark state={look} className="geopage-bubble-dot" />
              )}
              <span className="geopage-bubble-what" title={m.name}>
                {m.name}
              </span>
              <span className="geopage-bubble-age muted">
                {look === 'empty' ? t('geo.noNodes') : t('geo.bubble.nodes', { count: total })}
              </span>
            </button>
          );
        })}
      </div>
      {canZoom && (
        <div className="geopage-bubble-actions">
          <button type="button" className="geopage-bubble-go" onClick={onZoom}>
            {t('geo.cluster.zoomIn')}
          </button>
        </div>
      )}
    </AnchoredPopover>
  );
}
