// SPDX-License-Identifier: AGPL-3.0-only
// The network map canvas: an SVG render of one folder level (ADR-191) with wheel-zoom + drag-pan.
// The layout is in `graphLayout.ts` and is deterministic — see its header for why that and the
// fit-once guard below are both required and neither substitutes for the other.
//
// Controlled: the page owns what is selected and what a click means (select a node, enter a
// folder, follow a stub). Three kinds of box share one renderer; a stub is drawn dashed.
// Status color is the canonical palette (stateColorVar) — a node's color here is identical to its
// dot in the table and its threshold line in a chart. Device-supplied names render as React <text>
// children, so they're auto-escaped (no dangerouslySetInnerHTML) — device data is untrusted.
//
// With `placing` (ADR-274) the map is in edit mode and a box can be dragged: pressing a box moves
// the box, pressing the background still pans, and a click picks a box rather than opening it.
// Without it the map is only looked at, and `onEditLayout` draws the button that enters edit mode
// (Inc.4). Every judgement about where a box lands is in `placement.ts`.

import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { stateColorVar, stateLabel } from '../../lib/format';
import { SvgPlug, SvgPlugDisc } from '../ui/StatusDot';
import { stateMark } from '../ui/statusMark';
import { useStoredMapView } from '../../lib/storedMapView';
import { useMapViewStore, type MapViewKey } from '../../store';
import { AP_PITCH, type GraphLayout, type PlacedEdge, type PlacedNode } from './graphLayout';
import { centerOn, clampScale, fitView, zoomFloor } from './fitView';
import { boxEmphasis, edgeDimmed, type MapSearch } from './mapSearch';
import { activateOnKey, fitLabel, wheelZooms } from './topologyLevel';
import { rimArcs, troubleCounts } from './apBundle';
import {
  GRID,
  arrowMove,
  dragSet,
  dropDelta,
  ghostsFor,
  isPlaced,
  moveNodes,
  movedWhat,
  placeAfterDrop,
  type MovedWhat,
  type Placement,
} from './placement';
import { isUndoKey } from './placementHistory';
import { MOUSE_DRAG_DISTANCE_PX } from '../ui/sortableOrder';
import { EditIcon, FolderIcon, GridDotsIcon, MinusIcon, PinIcon, PlusIcon, WifiIcon } from '../ui/icons';
import { consumeEscape, escapeClearsSelection } from '../../lib/escapeDismiss';
import './TopologyMap.css';

/** How long the "hold Ctrl to zoom" hint stays up after a plain wheel turn. */
const WHEEL_HINT_MS = 1200;

/** The accent bar and dot take this much of a box's left edge. */
const LABEL_X = 34;

/** What every drawn thing on the map takes besides its own data. */
interface BoxProps {
  node: PlacedNode;
  selected: boolean;
  title: string;
  onActivate: (node: PlacedNode) => void;
  /** Placed by hand (ADR-274): a pin is drawn on it. */
  pinned: boolean;
  /** An arrow key on a box that may be moved; true when it was taken. */
  onArrow?: (node: PlacedNode, e: React.KeyboardEvent) => boolean;
}

function Box({
  node,
  selected,
  title,
  onActivate,
  emphasis,
  hits,
  pinned,
  onArrow,
}: BoxProps & {
  /** Under a search (ADR-191 Inc.11): picked out, faded, or neither. */
  emphasis: 'match' | 'dim' | null;
  /** Under a search, how many of a bundle's access points match. */
  hits?: number;
}) {
  const cls = [
    'topomap-node',
    `topomap-kind-${node.kind}`,
    node.suppressed ? 'suppressed' : '',
    selected ? 'selected' : '',
    emphasis ?? '',
  ]
    .filter(Boolean)
    .join(' ');
  const own: BoxProps = { node, selected, title, onActivate, pinned, onArrow };
  if (node.bundle) return <ApBundle {...own} cls={cls} hits={hits} />;
  if (node.ap) return <AccessPoint {...own} cls={cls} />;
  const external = node.kind === 'external';
  const nameY = node.sub ? node.h / 2 - 3 : node.h / 2 + 4;
  // A node's second line is the folder it is filed in, so a folder is drawn before it.
  const inFolder = node.kind === 'node' && !!node.sub;
  const subX = external ? 12 : LABEL_X + (inFolder ? 15 : 0);
  return (
    <g
      className={cls}
      transform={`translate(${node.cx - node.w / 2}, ${node.cy - node.h / 2})`}
      data-box-id={node.id}
      role="button"
      tabIndex={0}
      aria-label={title}
      aria-pressed={selected}
      onClick={() => onActivate(node)}
      onKeyDown={(e) => {
        if (onArrow?.(node, e)) return;
        activateOnKey(e, () => onActivate(node));
      }}
    >
      <title>{title}</title>
      <rect className="topomap-box" width={node.w} height={node.h} rx={6} />
      {pinned && <PinIcon className="topomap-pin" x={node.w - 18} y={4} width={13} height={13} />}
      {/* Status is carried by the left accent bar + dot, never color-alone: the <title> label
          reads the same state. A stub has no state of its own and carries neither. */}
      {!external && (
        <>
          <rect
            className="topomap-accent"
            width={4}
            height={node.h}
            rx={2}
            style={{ fill: stateColorVar(node.state) }}
          />
          {stateMark(node.state) === 'plug' ? (
            <SvgPlug cx={20} cy={node.h / 2} size={14} />
          ) : (
            <circle cx={20} cy={node.h / 2} r={5} style={{ fill: stateColorVar(node.state) }} />
          )}
        </>
      )}
      <text className="topomap-label" x={external ? 12 : LABEL_X} y={nameY}>
        {fitLabel(node.name, node.w, external ? 12 : LABEL_X)}
      </text>
      {inFolder && (
        <FolderIcon x={LABEL_X} y={nameY + 7} width={12} height={12} style={{ color: 'var(--text-secondary)' }} />
      )}
      {node.sub && (
        <text className="topomap-sub" x={subX} y={nameY + 17}>
          {fitLabel(node.sub, node.w, subX)}
        </text>
      )}
    </g>
  );
}

/** A Wi-Fi access point (ADR-191 Inc.5): a ceiling-mount disc seen from below. Its rim carries the
 *  state colour, as a box's accent bar does, and the <title> reads the same state. The name sits
 *  under the circle, cut to the pitch the layout gives it; the whole group is the click target. */
function AccessPoint(props: BoxProps & { cls: string }) {
  const { node, cls, selected, title, onActivate, pinned } = props;
  const r = node.w / 2;
  const color = stateColorVar(node.state);
  const nameY = r + 16;
  return (
    <g
      className={`${cls} topomap-ap`}
      transform={`translate(${node.cx}, ${node.cy})`}
      data-box-id={node.id}
      role="button"
      tabIndex={0}
      aria-label={title}
      aria-pressed={selected}
      onClick={() => onActivate(node)}
      onKeyDown={(e) => {
        if (props.onArrow?.(node, e)) return;
        activateOnKey(e, () => onActivate(node));
      }}
    >
      <title>{title}</title>
      {/* Invisible, so the name under the circle is part of what can be clicked. */}
      <rect
        className="topomap-ap-hit"
        x={-AP_PITCH / 2 + 4}
        y={-r}
        width={AP_PITCH - 8}
        height={node.sub ? nameY + 20 : nameY + 6}
      />
      <circle className="topomap-ap-ring" r={r + 4} />
      <circle className="topomap-ap-disc" r={r} style={{ stroke: color }} />
      <WifiIcon x={-12} y={-13} width={24} height={24} style={{ color }} />
      {/* On the rim, because the Wi-Fi mark is what says this is an access point (ADR-276). */}
      {stateMark(node.state) === 'plug' && (
        <SvgPlugDisc cx={r * 0.8} cy={-r * 0.8} r={10} />
      )}
      {pinned && <PinIcon className="topomap-pin" x={-r - 18} y={-r} width={13} height={13} />}
      <text className="topomap-label" textAnchor="middle" y={nameY}>
        {fitLabel(node.name, AP_PITCH, 0)}
      </text>
      {node.sub && (
        <text className="topomap-sub" textAnchor="middle" y={nameY + 15}>
          {fitLabel(node.sub, AP_PITCH, 0)}
        </text>
      )}
    </g>
  );
}

/** Two or more Wi-Fi access points under one parent, drawn as one circle (ADR-191 Inc.9). Two
 *  offset discs behind it say "more than one"; the rim is cut into one arc per state, as long as
 *  that state's share of the members; the Wi-Fi mark takes the worst state's colour; the count sits
 *  top right, and "N APs" with what is not ok goes underneath. The <title> reads all of it, so
 *  nothing is carried by colour alone. */
function ApBundle(props: BoxProps & { cls: string; hits?: number }) {
  const { node, cls, selected, title, hits, onActivate, pinned } = props;
  const { t } = useTranslation('topology');
  const members = node.bundle!.members;
  const r = node.w / 2;
  const circumference = 2 * Math.PI * r;
  const trouble = troubleCounts(members);
  // Under a search the badge says how many of the members matched, out of how many (Inc.11).
  const count = hits === undefined ? String(members.length) : `${hits}/${members.length}`;
  const badgeW = 12 + count.length * 7;
  const nameY = r + 17;
  return (
    <g
      className={`${cls} topomap-ap topomap-bundle`}
      transform={`translate(${node.cx}, ${node.cy})`}
      data-box-id={node.id}
      role="button"
      tabIndex={0}
      aria-label={title}
      aria-pressed={selected}
      onClick={() => onActivate(node)}
      onKeyDown={(e) => {
        if (props.onArrow?.(node, e)) return;
        activateOnKey(e, () => onActivate(node));
      }}
    >
      <title>{title}</title>
      <rect className="topomap-ap-hit" x={-AP_PITCH / 2 + 4} y={-r - 10} width={AP_PITCH - 8} height={nameY + r + 34} />
      <circle className="topomap-bundle-stack" cx={7} cy={-5} r={r} />
      <circle className="topomap-bundle-stack" cx={3.5} cy={-2.5} r={r} />
      <circle className="topomap-ap-ring" r={r + 5} />
      <circle className="topomap-ap-disc topomap-bundle-disc" r={r} />
      {rimArcs(members, circumference).map((a) => (
        <circle
          key={a.state}
          className="topomap-bundle-arc"
          r={r}
          transform="rotate(-90)"
          strokeDasharray={`${a.length} ${circumference - a.length}`}
          strokeDashoffset={-a.offset}
          style={{ stroke: stateColorVar(a.state) }}
        />
      ))}
      <WifiIcon x={-13} y={-14} width={26} height={26} style={{ color: stateColorVar(node.state) }} />
      {pinned && <PinIcon className="topomap-pin" x={-r - 20} y={-r - 6} width={13} height={13} />}
      <g className="topomap-bundle-badge" transform={`translate(${r - 8}, ${-r - 10})`}>
        <rect width={badgeW} height={18} rx={9} />
        <text x={badgeW / 2} y={13} textAnchor="middle">
          {count}
        </text>
      </g>
      <text className="topomap-label" textAnchor="middle" y={nameY}>
        {t('map.bundle.label', { count: members.length })}
      </text>
      <text className={`topomap-sub${trouble.length ? ' topomap-bundle-trouble' : ''}`} textAnchor="middle" y={nameY + 15}>
        {trouble.length
          ? trouble.map(([st, c]) => t('map.bundle.part', { state: stateLabel(st), count: c })).join(t('map.bundle.sep'))
          : t('map.bundle.allOk')}
      </text>
    </g>
  );
}

function Edge({
  edge,
  selected,
  title,
  showChip,
  dimmed,
  onSelect,
}: {
  edge: PlacedEdge;
  selected: boolean;
  title: string;
  showChip: boolean;
  /** Under a search, neither end matched (ADR-191 Inc.11). */
  dimmed: boolean;
  onSelect: (id: string) => void;
}) {
  const cls = `topomap-edge ${edge.source}${edge.suppressed ? ' suppressed' : ''}${
    selected ? ' selected' : ''
  }`;
  const width = Math.min(1.5 + Math.log2(Math.max(1, edge.count)), 6);
  const shape = (className: string, strokeWidth?: number) =>
    edge.kind === 'bow' ? (
      <path className={className} d={edge.path} fill="none" style={{ strokeWidth }} />
    ) : (
      <line
        className={className}
        x1={edge.x1}
        y1={edge.y1}
        x2={edge.x2}
        y2={edge.y2}
        style={{ strokeWidth }}
      />
    );
  const label = String(edge.count);
  return (
    <g className={`topomap-edge-group${dimmed ? ' dim' : ''}`} onClick={() => onSelect(edge.id)}>
      <title>{title}</title>
      {/* A wide transparent twin makes a thin line clickable without making it look thick. */}
      {shape('topomap-edge-hit')}
      {shape(cls, width)}
      {showChip && (
        <g
          className={`topomap-chip${selected ? ' selected' : ''}`}
          transform={`translate(${edge.chip.x}, ${edge.chip.y})`}
          role="button"
          tabIndex={0}
          aria-label={title}
          aria-pressed={selected}
          onKeyDown={(e) => activateOnKey(e, () => onSelect(edge.id))}
        >
          <rect x={-(8 + label.length * 3.5)} y={-10} width={16 + label.length * 7} height={20} rx={10} />
          <text y={4} textAnchor="middle">
            {label}
          </text>
        </g>
      )}
    </g>
  );
}

export interface TopologyMapProps {
  layout: GraphLayout;
  /** The selected box's id, or null. */
  selectedId: string | null;
  /** The selected edge's id, or null. */
  selectedEdge: string | null;
  /** Changes when the level changes; a new level starts from a fresh fit. */
  fitKey: string;
  /** The tooltip for a box. */
  boxTitle: (node: PlacedNode) => string;
  /** The tooltip for an edge. */
  edgeTitle: (edge: PlacedEdge) => string;
  /** Whether an edge shows its count chip. */
  showChip: (edge: PlacedEdge) => boolean;
  onActivate: (node: PlacedNode) => void;
  onSelectEdge: (id: string) => void;
  /** Which remembered view this drawing uses. The full map and a folder pane's map keep separate
   *  ones (ADR-191 Inc.2). */
  viewKey?: MapViewKey;
  /** Inside a scrolling pane: the plain wheel scrolls the page and Ctrl/⌘ + wheel zooms. */
  wheelNeedsModifier?: boolean;
  /** The hint shown when the plain wheel is left to the page. */
  wheelHint?: string;
  /** Whether one finger pans the map. Off inside a pane, where one finger scrolls the page. */
  touchPans?: boolean;
  /** What a search on this level picked out (ADR-191 Inc.11); absent or empty draws as usual. */
  search?: MapSearch;
  /** A box to bring to the middle of the pane. `seq` changes on every request, so asking for the
   *  same box twice centres it twice. */
  focus?: { id: string; seq: number } | null;
  /** Edit mode: boxes may be dragged into place (ADR-274). Absent: the map is only looked at. */
  placing?: MapPlacing;
  /** Enter edit mode (Inc.4). Absent when the caller may not place boxes, or is already editing. */
  onEditLayout?: () => void;
  /** A line in the top-left corner: what was just done, and the way back. */
  notice?: { text: string; onUndo?: () => void } | null;
}

/** What a map whose boxes may be dragged needs from its page (ADR-274). */
export interface MapPlacing {
  /** The placement `layout` was drawn with. */
  placement: Placement;
  /** Whether a dropped box snaps to the grid. */
  snap: boolean;
  onToggleSnap: () => void;
  /** A drag or a key move was let go: the level's whole new placement, and what moved. `settle`
   *  is set for a key move, which is saved once the keys rest rather than per press. */
  onPlace: (next: Placement, what: MovedWhat, settle?: boolean) => void;
  /** Return the level to the computed layout. Absent when nothing is placed. */
  onReset?: () => void;
  /** Take back the last move, one per call (Inc.7). Absent when there is none left. */
  onUndo?: () => void;
  /** Leave edit mode. */
  onDone: () => void;
}

const NO_MARKS: ReadonlySet<string> = new Set();

/** A press on a box that may still become a drag. */
interface BoxPress {
  id: string;
  pointerId: number;
  x: number;
  y: number;
  started: boolean;
}

/** A drag in flight: what moves, by how much under the pointer (`fx`/`fy`), and where it would land. */
interface Drag {
  ids: Set<string>;
  lead: PlacedNode;
  fx: number;
  fy: number;
  dx: number;
  dy: number;
  alt: boolean;
}

export function TopologyMap({
  layout,
  selectedId,
  selectedEdge,
  fitKey,
  boxTitle,
  edgeTitle,
  showChip,
  onActivate,
  onSelectEdge,
  viewKey = 'topo',
  wheelNeedsModifier = false,
  wheelHint,
  touchPans = true,
  search,
  focus,
  placing,
  onEditLayout,
  notice,
}: TopologyMapProps) {
  const { t } = useTranslation('topology');
  const gridId = useId();
  // A box drag (ADR-274). `press` is a press on a box that has not yet moved far enough; `dragged`
  // mirrors `drag` for the pointer handlers, which must not wait for a render to read it.
  const press = useRef<BoxPress | null>(null);
  const [boxDrag, setBoxDrag] = useState<Drag | null>(null);
  const dragged = useRef<Drag | null>(null);
  const showDrag = useCallback((d: Drag | null) => {
    dragged.current = d;
    setBoxDrag(d);
  }, []);
  // The click that ends a drag is not a click on the box.
  const swallowClick = useRef(false);
  // Boxes marked with Shift + click, which move together.
  const [marked, setMarked] = useState<ReadonlySet<string>>(new Set());
  const placingRef = useRef(placing);
  useEffect(() => {
    placingRef.current = placing;
  }, [placing]);
  const wrapRef = useRef<HTMLDivElement | null>(null);
  // Where the operator panned and zoomed to, remembered for the session (ADR-134). The `view ===
  // null` guard below stops the refresh from re-fitting the diagram; a new level clears it.
  const [view, setView] = useStoredMapView(viewKey);
  // The hint is toggled on the element itself: a state change here would redraw every box and line
  // of the map twice per wheel turn, for a label.
  const hintRef = useRef<HTMLDivElement | null>(null);
  const drag = useRef<{ x: number; y: number; tx: number; ty: number } | null>(null);
  // Live pointers by id. One pointer pans; two pointers pinch-zoom (touch). `pinch` freezes the
  // view at the moment the second finger lands so scale/pan stay anchored to the gesture.
  const pointers = useRef<Map<number, { x: number; y: number }>>(new Map());
  const pinch = useRef<{ dist: number; cx: number; cy: number; scale: number; tx: number; ty: number } | null>(
    null,
  );

  // A different level than the one the stored view belongs to: fit again. The level is stored with
  // the view (sessionStorage), so a reload keeps the position rather than reading as a new level.
  const enterLevel = useMapViewStore((s) => s.enterLevel);
  useEffect(() => {
    if (enterLevel(viewKey, fitKey)) setView(null);
  }, [enterLevel, fitKey, viewKey, setView]);

  // The smallest zoom a gesture may reach: the fit itself when the level only fits below MIN_SCALE
  // (ADR-191 Inc.14). Read at gesture time from the pane as it is now, through a ref so the wheel
  // listener is not re-attached on every refresh.
  const layoutRef = useRef(layout);
  useEffect(() => {
    layoutRef.current = layout;
  }, [layout]);
  const minScale = useCallback(() => {
    const el = wrapRef.current;
    return zoomFloor(el ? fitView(layoutRef.current, el.clientWidth, el.clientHeight).scale : 1);
  }, []);

  // Manual "Fit to view" (also the initial fit). Re-measures the current container each call.
  const fit = useCallback(() => {
    const el = wrapRef.current;
    if (!el) return;
    setView(fitView(layout, el.clientWidth, el.clientHeight));
  }, [layout, setView]);

  // Fit once, on the first render that has both a measured container and a laid-out diagram.
  useEffect(() => {
    if (view === null && wrapRef.current && layout.width > 0) {
      setView(fitView(layout, wrapRef.current.clientWidth, wrapRef.current.clientHeight));
    }
  }, [view, layout, setView]);

  // The wheel is a native listener, not React's `onWheel`: React registers wheel listeners as
  // passive, so a `preventDefault()` there cannot stop the page from scrolling under the zoom.
  const svgRef = useRef<SVGSVGElement | null>(null);
  useEffect(() => {
    const svg = svgRef.current;
    const el = wrapRef.current;
    if (!svg || !el) return;
    let hintTimer: ReturnType<typeof setTimeout> | undefined;
    const onWheel = (e: WheelEvent) => {
      if (!wheelZooms(e, wheelNeedsModifier)) {
        // Left to the page; say once, briefly, how to zoom instead.
        hintRef.current?.classList.add('on');
        clearTimeout(hintTimer);
        hintTimer = setTimeout(() => hintRef.current?.classList.remove('on'), WHEEL_HINT_MS);
        return;
      }
      e.preventDefault();
      const rect = el.getBoundingClientRect();
      const mx = e.clientX - rect.left;
      const my = e.clientY - rect.top;
      setView((v) => {
        if (!v) return v;
        const factor = e.deltaY < 0 ? 1.1 : 1 / 1.1;
        const scale = clampScale(v.scale * factor, minScale());
        const k = scale / v.scale;
        // Keep the point under the cursor fixed while zooming.
        return { scale, tx: mx - (mx - v.tx) * k, ty: my - (my - v.ty) * k };
      });
    };
    svg.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      svg.removeEventListener('wheel', onWheel);
      clearTimeout(hintTimer);
    };
  }, [setView, wheelNeedsModifier, minScale]);

  const endPress = useCallback(() => {
    press.current = null;
  }, []);

  const startDrag = useCallback(
    (pr: BoxPress) => {
      const lead = layoutRef.current.nodes.find((n) => n.id === pr.id);
      if (!lead) return;
      pr.started = true;
      swallowClick.current = true;
      showDrag({ ids: dragSet(markedRef.current, pr.id), lead, fx: 0, fy: 0, dx: 0, dy: 0, alt: false });
    },
    [showDrag],
  );

  const onPointerDown = useCallback(
    (e: React.PointerEvent) => {
      if (!view) return;
      const boxEl = placingRef.current ? (e.target as Element).closest?.('[data-box-id]') : null;
      const boxId = boxEl?.getAttribute('data-box-id') ?? null;
      // One finger scrolls the pane instead (`touch-action: pan-y`); buttons still move the map. In
      // edit mode a finger on a box moves the box (`touch-action: none` on the boxes).
      if (!touchPans && e.pointerType === 'touch' && !boxId) return;
      // A second finger: whatever the first was doing on a box gives way to the pinch.
      if (press.current && pointers.current.size >= 1) {
        endPress();
        showDrag(null);
      }
      if (placingRef.current && !boxId) setMarked(new Set());
      if (boxId && e.button === 0 && pointers.current.size === 0) {
        if (e.shiftKey) {
          // Shift + click marks a box to move with the others, and is not a click on it.
          swallowClick.current = true;
          setMarked((cur) => {
            const next = new Set(cur);
            if (next.has(boxId)) next.delete(boxId);
            else next.add(boxId);
            return next;
          });
          return;
        }
        if (!markedRef.current.has(boxId)) setMarked(new Set());
        (e.target as Element).setPointerCapture?.(e.pointerId);
        pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
        // Edit mode was asked for, so a finger moves the box at once, as the mouse does: no long
        // press to tell a drag from a pan.
        press.current = { id: boxId, pointerId: e.pointerId, x: e.clientX, y: e.clientY, started: false };
        drag.current = null;
        return;
      }
      // Capture on the actual target (bubbles to this SVG either way) so a box's click/keyboard
      // action keeps working.
      (e.target as Element).setPointerCapture?.(e.pointerId);
      pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
      const el = wrapRef.current;
      if (pointers.current.size >= 2 && el) {
        // Second finger down → begin a pinch. Freeze the current view + finger midpoint as the
        // baseline the move handler scales/translates against.
        const [p1, p2] = [...pointers.current.values()];
        const rect = el.getBoundingClientRect();
        pinch.current = {
          dist: Math.hypot(p2.x - p1.x, p2.y - p1.y) || 1,
          cx: (p1.x + p2.x) / 2 - rect.left,
          cy: (p1.y + p2.y) / 2 - rect.top,
          scale: view.scale,
          tx: view.tx,
          ty: view.ty,
        };
        drag.current = null; // a pan in progress yields to the pinch
      } else {
        drag.current = { x: e.clientX, y: e.clientY, tx: view.tx, ty: view.ty };
      }
    },
    [view, touchPans, endPress, showDrag],
  );
  const onPointerMove = useCallback((e: React.PointerEvent) => {
    if (!pointers.current.has(e.pointerId)) return;
    pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
    const pr = press.current;
    if (pr && pr.pointerId === e.pointerId) {
      const far = Math.hypot(e.clientX - pr.x, e.clientY - pr.y);
      if (!pr.started) {
        if (far < MOUSE_DRAG_DISTANCE_PX) return;
        startDrag(pr);
      }
      const d = dragged.current;
      const pl = placingRef.current;
      if (pr.started && d && pl) {
        const scale = viewRef.current?.scale ?? 1;
        const fx = (e.clientX - pr.x) / scale;
        const fy = (e.clientY - pr.y) / scale;
        const at = dropDelta(layoutRef.current.nodes, d.ids, d.lead, fx, fy, { snap: pl.snap, alt: e.altKey });
        showDrag({ ...d, fx, fy, dx: at.dx, dy: at.dy, alt: e.altKey });
        return;
      }
    }
    const p = pinch.current;
    const el = wrapRef.current;
    if (p && pointers.current.size >= 2 && el) {
      const [p1, p2] = [...pointers.current.values()];
      const dist = Math.hypot(p2.x - p1.x, p2.y - p1.y) || 1;
      const rect = el.getBoundingClientRect();
      const mx = (p1.x + p2.x) / 2 - rect.left;
      const my = (p1.y + p2.y) / 2 - rect.top;
      setView((v) => {
        if (!v) return v;
        const scale = clampScale(p.scale * (dist / p.dist), minScale());
        const k = scale / p.scale;
        // Zoom anchored on the pinch's start midpoint (keeps that world point fixed), then translate
        // by however far the live midpoint has drifted since — that's the two-finger pan.
        return {
          scale,
          tx: p.cx - (p.cx - p.tx) * k + (mx - p.cx),
          ty: p.cy - (p.cy - p.ty) * k + (my - p.cy),
        };
      });
      return;
    }
    const d = drag.current;
    if (!d) return;
    setView((v) => (v ? { ...v, tx: d.tx + (e.clientX - d.x), ty: d.ty + (e.clientY - d.y) } : v));
  }, [setView, minScale, showDrag, startDrag]);
  const onPointerUp = useCallback((e: React.PointerEvent) => {
    const pr = press.current;
    if (pr && pr.pointerId === e.pointerId) {
      endPress();
      const d = dragged.current;
      const pl = placingRef.current;
      if (pr.started && d && pl && (d.dx !== 0 || d.dy !== 0)) {
        const l = layoutRef.current;
        pl.onPlace(placeAfterDrop(l, pl.placement, d.ids, d.dx, d.dy), movedWhat(l, d.ids));
      }
      if (pr.started) showDrag(null);
      // The click that follows this release is the end of the drag, not a press on the box.
      setTimeout(() => {
        swallowClick.current = false;
      }, 0);
    }
    pointers.current.delete(e.pointerId);
    (e.target as Element).releasePointerCapture?.(e.pointerId);
    if (pointers.current.size < 2) pinch.current = null;
    if (pointers.current.size === 1) {
      // Lifted one finger of a pinch → hand off to a pan anchored on the finger still down, from
      // the current view (read via the setView updater so we don't need `view` in the deps).
      const [only] = [...pointers.current.values()];
      setView((v) => {
        drag.current = v ? { x: only.x, y: only.y, tx: v.tx, ty: v.ty } : null;
        return v;
      });
    } else if (pointers.current.size === 0) {
      drag.current = null;
    }
  }, [setView, endPress, showDrag]);

  // A line drawn for a bundle stands for several of the level's lines, so pressing it selects the
  // bundle (ADR-191 Inc.9).
  const selectBox = useCallback(
    (id: string) => {
      const box = layout.nodes.find((n) => n.id === id);
      if (box) onActivate(box);
    },
    [layout.nodes, onActivate],
  );

  // Bring a requested box to the middle, at the scale already in use (Inc.11). Keyed on `seq` alone:
  // a refetch that moves nothing must not pull the view back to a box the operator has panned from.
  const focusSeq = focus?.seq;
  useEffect(() => {
    if (focusSeq === undefined || !focus) return;
    const el = wrapRef.current;
    const box = layout.nodes.find((n) => n.id === focus.id);
    if (!el || !box) return;
    setView((cur) => centerOn(box.cx, box.cy, el.clientWidth, el.clientHeight, cur?.scale ?? 1));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focusSeq]);

  const matched = search?.matched ?? null;

  const markedRef = useRef(marked);
  const viewRef = useRef(view);
  useEffect(() => {
    markedRef.current = marked;
    viewRef.current = view;
  }, [marked, view]);
  useEffect(() => () => endPress(), [endPress]);

  const activate = useCallback(
    (n: PlacedNode) => {
      if (swallowClick.current) {
        swallowClick.current = false;
        return;
      }
      // In edit mode a click picks the box to move (Shift adds more) rather than opening it.
      if (placingRef.current) {
        setMarked(new Set([n.id]));
        return;
      }
      onActivate(n);
    },
    [onActivate],
  );

  // Leaving edit mode drops what was picked, so it is not picked again on the way back in.
  const leaveEdit = useCallback(() => {
    setMarked(new Set());
    placingRef.current?.onDone();
  }, []);
  // Escape leaves edit mode. Capture phase, and marked as handled, so a page that clears its own
  // selection on Escape (the Nodes split's `?sel=`) does not also lose the folder this map is in.
  const editing = !!placing;
  useEffect(() => {
    if (!editing) return;
    const onKey = (e: KeyboardEvent) => {
      if (isUndoKey(e)) {
        // A text field and an open dialog keep their own Undo; a box in the air is let go first.
        const el = document.activeElement;
        if (e.defaultPrevented || press.current || el?.closest('input, textarea, select, [contenteditable], [role="dialog"]')) return;
        e.preventDefault();
        placingRef.current?.onUndo?.();
        return;
      }
      if (!escapeClearsSelection(e)) return;
      consumeEscape(e);
      leaveEdit();
    };
    document.addEventListener('keydown', onKey, true);
    return () => document.removeEventListener('keydown', onKey, true);
  }, [editing, leaveEdit]);
  const onArrow = useCallback(
    (n: PlacedNode, e: React.KeyboardEvent) => {
      const pl = placingRef.current;
      if (!pl || e.altKey || e.ctrlKey || e.metaKey) return false;
      const step = arrowMove(e.key, n, pl.snap);
      if (!step) return false;
      e.preventDefault();
      const l = layoutRef.current;
      const ids = dragSet(markedRef.current, n.id);
      const at = dropDelta(l.nodes, ids, n, step.dx, step.dy, { snap: pl.snap, alt: false });
      if (at.dx !== 0 || at.dy !== 0) pl.onPlace(placeAfterDrop(l, pl.placement, ids, at.dx, at.dy), movedWhat(l, ids), true);
      return true;
    },
    [],
  );

  // While a drag is in flight the moved boxes follow the pointer and dashed outlines show where they
  // land; nothing is stored until they are let go.
  const shown = boxDrag ? moveNodes(layout, boxDrag.ids, boxDrag.fx, boxDrag.fy) : layout;
  const ghosts =
    boxDrag && (boxDrag.dx !== boxDrag.fx || boxDrag.dy !== boxDrag.fy)
      ? ghostsFor(layout, boxDrag.ids, boxDrag.dx, boxDrag.dy)
      : [];
  // In edit mode the grid's dots are always there while snapping is on; holding Alt in a drag
  // takes them away with the snap.
  const gridOn = !!placing?.snap && !boxDrag?.alt;
  const shownMarks = placing ? marked : NO_MARKS;

  const v = view ?? { tx: 0, ty: 0, scale: 1 };

  return (
    <div className={`topomap${placing ? ' editing' : ''}`} ref={wrapRef}>
      <div className="topomap-top">
        {boxDrag && placing?.snap ? (
          <div className="topomap-notice topomap-notice-hint" aria-hidden="true">
            {t('map.place.altHint')}
          </div>
        ) : (
          notice && (
            <div className="topomap-notice" role="status">
              <span>{notice.text}</span>
              {notice.onUndo && (
                <button type="button" className="topomap-notice-undo" onClick={notice.onUndo}>
                  {t('map.place.undo')}
                </button>
              )}
            </div>
          )
        )}
        <div className="topomap-controls">
          {onEditLayout && !placing && (
            <div className="topomap-ctl-group">
              <button type="button" className="topomap-ctl topomap-ctl-toggle" onClick={onEditLayout}>
                <EditIcon width={14} height={14} />
                {t('map.control.editLayout')}
              </button>
            </div>
          )}
          {placing && (
            <div className="topomap-ctl-group">
              <button
                className="topomap-ctl topomap-ctl-toggle"
                onClick={placing.onToggleSnap}
                aria-pressed={placing.snap}
              >
                <GridDotsIcon width={14} height={14} />
                {t('map.control.snap')}
              </button>
              {/* These two are disabled rather than taken away when they have nothing to do: a button that
                  came and went would move Undo from under a pointer pressing it repeatedly. */}
              <button type="button" className="topomap-ctl" onClick={placing.onReset} disabled={!placing.onReset}>
                {t('map.control.autoLayout')}
              </button>
              <button type="button" className="topomap-ctl" onClick={placing.onUndo} disabled={!placing.onUndo}>
                {t('map.place.undo')}
              </button>
              <button type="button" className="topomap-ctl topomap-ctl-primary" onClick={leaveEdit}>
                {t('map.control.done')}
              </button>
            </div>
          )}
          <div className="topomap-ctl-group">
            <button
              className="topomap-ctl"
              onClick={fit}
              title={t('map.control.fitToView')}
              aria-label={t('map.control.fitToView')}
            >
              {t('map.control.fit')}
            </button>
            <button
              className="topomap-ctl topomap-ctl-toggle"
              onClick={() => setView((s) => (s ? { ...s, scale: clampScale(s.scale * 1.2, minScale()) } : s))}
              title={t('map.control.zoomIn')}
              aria-label={t('map.control.zoomIn')}
            >
              <PlusIcon width={14} height={14} />
            </button>
            <button
              className="topomap-ctl topomap-ctl-toggle"
              onClick={() => setView((s) => (s ? { ...s, scale: clampScale(s.scale / 1.2, minScale()) } : s))}
              title={t('map.control.zoomOut')}
              aria-label={t('map.control.zoomOut')}
            >
              <MinusIcon width={14} height={14} />
            </button>
          </div>
        </div>
      </div>
      {wheelHint && (
        <div ref={hintRef} className="topomap-wheel-hint" aria-hidden="true">
          {wheelHint}
        </div>
      )}
      <svg
        ref={svgRef}
        className={`topomap-svg${touchPans ? '' : ' scrolls'}${placing ? ' placing' : ''}`}
        width="100%"
        height="100%"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onPointerLeave={onPointerUp}
      >
        {placing && (
          <defs>
            {/* The pattern is offset by half a cell so its dots land on multiples of GRID. */}
            <pattern id={gridId} x={-GRID / 2} y={-GRID / 2} width={GRID} height={GRID} patternUnits="userSpaceOnUse">
              <circle className="topomap-grid-dot" cx={GRID / 2} cy={GRID / 2} r={1.3} />
            </pattern>
          </defs>
        )}
        <g transform={`translate(${v.tx}, ${v.ty}) scale(${v.scale})`}>
          {gridOn && (
            <rect
              className="topomap-grid"
              x={shown.left - GRID * 400}
              y={shown.top - GRID * 400}
              width={shown.width + GRID * 800}
              height={shown.height + GRID * 800}
              fill={`url(#${gridId})`}
            />
          )}
          {shown.edges.map((e) => (
            <Edge
              key={e.id}
              edge={e}
              selected={e.id === selectedEdge || (!!e.box && e.box === selectedId)}
              title={edgeTitle(e)}
              showChip={showChip(e)}
              dimmed={edgeDimmed(e.id, matched)}
              onSelect={e.box ? () => selectBox(e.box!) : onSelectEdge}
            />
          ))}
          {ghosts.map((g) =>
            g.round ? (
              <circle key={g.id} className="topomap-ghost" cx={g.x + g.w / 2} cy={g.y + g.h / 2} r={g.w / 2 + 3} />
            ) : (
              <rect key={g.id} className="topomap-ghost" x={g.x} y={g.y} width={g.w} height={g.h} rx={6} />
            ),
          )}
          {shown.nodes.map((n) => (
            <Box
              key={n.id}
              node={n}
              selected={n.id === selectedId || shownMarks.has(n.id)}
              title={boxTitle(n)}
              onActivate={activate}
              pinned={!!placing && isPlaced(placing.placement, n)}
              onArrow={placing ? onArrow : undefined}
              emphasis={boxEmphasis(n.id, matched)}
              hits={matched ? search?.bundleHits.get(n.id) : undefined}
            />
          ))}
        </g>
      </svg>
    </div>
  );
}
