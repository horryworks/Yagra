// SPDX-License-Identifier: AGPL-3.0-only
// Topology ▸ Network map, one folder level at a time (ADR-043, ADR-191). The derived connectivity
// graph — what is actually wired or routed to what — drawn for one folder: its own linked nodes one
// by one, each subfolder as a box carrying its counts, links between the same two things bundled
// into one line, and dashed stubs for links that leave the folder.
// Inside a site the server draws the level flat instead: every node of the site, each tagged with
// the subfolder it is filed in (ADR-191 Inc.2). The same level is drawn in a folder's pane on the
// Nodes page; both read it through `useTopologyLevel`.
//
// Not in the menu: it is opened from a folder's or a node's context menu in the Nodes tree, from a
// node's detail page, and from a Geo map pin. The URL carries the level (`?group=`) and the
// selection (`?sel=`, the Nodes page's spelling), so every one of those is a plain link.
//
// Data: GET /api/v1/topology/map?group= on a slow reconcile cadence, kept live via the node-state
// SSE stream (`useNodeStates`, S14) so state updates without re-fetching the level.
//
// The layout is hand-written SVG (`components/TopologyMap/graphLayout.ts`); every judgement this
// page makes lives in `components/TopologyMap/topologyLevel.ts`, where a test reaches it.
//
// Someone who may change the monitoring configuration can drag boxes into place (ADR-274). A drop
// saves the level's whole placement at once and offers the way back; until the level is read back
// the page draws what it sent, so a box that was let go does not jump back for a moment.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useSearchParams } from 'react-router-dom';
import { PageHeader } from '../components/ui/PageHeader';
import { Card } from '../components/ui/Card';
import { Page } from '../components/ui/Page';
import { TopologyMap } from '../components/TopologyMap/TopologyMap';
import { TopologyMapSidePanel } from '../components/TopologyMap/TopologyMapSidePanel';
import { isBundleId, type PlacedNode } from '../components/TopologyMap/graphLayout';
import { useMapTitles, useTopologyLevel } from '../components/TopologyMap/useTopologyLevel';
import {
  EMPTY_PLACEMENT,
  placementFrom,
  placementRows,
  samePlacement,
  type MovedWhat,
  type Placement,
} from '../components/TopologyMap/placement';
import type { MapPlacing } from '../components/TopologyMap/TopologyMap';
import { api, errMsg } from '../services/api';
import { useCan, useMapSnapStore, useScope } from '../store';
import {
  folderHref,
  levelNodesHref,
  levelTrail,
  mapEscapeTarget,
  selectedGraphId,
  selectionFromParam,
  splitGraphId,
  stubHref,
  withSearch,
  type MapSelection,
} from '../components/TopologyMap/topologyLevel';
import { escapeClearsSelection } from '../lib/escapeDismiss';
import { writeIdParam } from '../lib/filterParams';
import { MapSearchBox } from '../components/TopologyMap/MapSearchBox';
import { useMapSearch } from '../components/TopologyMap/useMapSearch';
import { parseSelection, selectionToParam } from '../lib/treeSelection';
import type { TreeSelection } from '../components/NodeTree/NodeTree';
import './TopologyMapPage.css';

export function TopologyMapPage() {
  const { t } = useTranslation('topology');
  const navigate = useNavigate();
  const [params, setParams] = useSearchParams();
  const group = params.get('group');
  const selParam = params.get('sel');
  const urlSel = useMemo(() => selectionFromParam(parseSelection(selParam)), [selParam]);
  // The search (ADR-191 Inc.11): the column filter's condition, held in `?q=` like a list's filter.
  const q = params.get('q') ?? '';
  // A placement just saved and not read back yet (ADR-274), kept with the level it was made on.
  const [pending, setPending] = useState<{ group: string | null; placement: Placement } | null>(null);
  const pendingHere = pending && pending.group === group ? pending.placement : null;
  const {
    level,
    error,
    layout: viewLayout,
    placement,
    edge,
    selectEdge,
    clearEdge: clearLine,
  } = useTopologyLevel(group, pendingHere);

  // Once the level reads back what was sent, the page draws the level's own again.
  useEffect(() => {
    if (pendingHere && level && samePlacement(placementFrom(level.placement), pendingHere)) setPending(null);
  }, [level, pendingHere]);

  // Who may place boxes: whoever may change the monitoring, and on the whole network only someone
  // who sees all of it (a folder-scoped caller's whole network is a level of their own).
  const canConfig = useCan('manage_config');
  const scope = useScope();
  const canPlace = canConfig && (group !== null || scope === 'All') && !!level && !level.overflow;
  const snap = useMapSnapStore((s) => s.snap);
  const setSnap = useMapSnapStore((s) => s.setSnap);

  const [notice, setNotice] = useState<{ text: string; undo: Placement | null } | null>(null);
  const noticeTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const say = useCallback((text: string, undo: Placement | null) => {
    clearTimeout(noticeTimer.current);
    setNotice({ text, undo });
    noticeTimer.current = setTimeout(() => setNotice(null), 6000);
  }, []);
  useEffect(() => () => clearTimeout(noticeTimer.current), []);
  // A notice belongs to the level it was made on.
  useEffect(() => setNotice(null), [group]);

  const save = useCallback(
    (next: Placement, prev: Placement, text: string | null) => {
      setPending({ group, placement: next });
      if (text) say(text, prev);
      else setNotice(null);
      api.putTopologyPlacement(group, placementRows(next)).catch((e) => {
        setPending(null);
        say(errMsg(e, t('map.place.saveFailed')), null);
      });
    },
    [group, say, t],
  );
  const movedText = useCallback(
    (what: MovedWhat) =>
      what.kind === 'one'
        ? t('map.place.moved', { name: what.name })
        : what.kind === 'aps'
          ? t('map.place.movedAps', { name: what.parent })
          : t('map.place.movedMany', { count: what.count }),
    [t],
  );
  const placing: MapPlacing | undefined = canPlace
    ? {
        placement,
        snap,
        onToggleSnap: () => setSnap(!snap),
        onPlace: (next, what) => save(next, placement, movedText(what)),
        onReset:
          placement.size > 0 ? () => save(EMPTY_PLACEMENT, placement, t('map.place.reset')) : undefined,
      }
    : undefined;
  const mapNotice = notice
    ? {
        text: notice.text,
        onUndo: notice.undo ? () => save(notice.undo!, placement, null) : undefined,
      }
    : null;

  // A bundle of access points (ADR-191 Inc.9) is selected in the page only, like a line: it names
  // something that exists on this level and nowhere else.
  const [bundleSel, setBundleSel] = useState<{ group: string | null; id: string } | null>(null);
  const bundle = bundleSel && bundleSel.group === group ? bundleSel.id : null;
  const clearEdge = useCallback(() => {
    clearLine();
    setBundleSel(null);
  }, [clearLine]);
  const onSelectEdge = useCallback(
    (id: string) => {
      setBundleSel(null);
      selectEdge(id);
    },
    [selectEdge],
  );

  const setSelection = useCallback(
    (sel: TreeSelection) => {
      const next = new URLSearchParams(params);
      const value = selectionToParam(sel);
      if (value) next.set('sel', value);
      else next.delete('sel');
      setParams(next, { replace: true });
    },
    [params, setParams],
  );

  const onActivate = useCallback(
    (box: PlacedNode) => {
      if (isBundleId(box.id)) {
        // A second press lets it go, as on a node (ADR-073).
        clearLine();
        setBundleSel((cur) => (cur?.id === box.id && cur.group === group ? null : { group, id: box.id }));
        return;
      }
      const ref = splitGraphId(box.id);
      if (!ref || !level) return;
      clearEdge();
      if (ref.kind === 'folder') {
        navigate(withSearch(folderHref(ref.id), q));
      } else if (ref.kind === 'external') {
        const stub = level.stubs.find((s) => s.id === ref.id);
        if (stub) navigate(withSearch(stubHref(stub), q));
      } else {
        // A second press on the selected node lets it go (ADR-073).
        const same = urlSel?.kind === 'node' && urlSel.id === ref.id;
        setSelection(same ? null : { kind: 'node', id: ref.id });
      }
    },
    [level, navigate, setSelection, urlSel, clearEdge, clearLine, group, q],
  );
  const clearAll = useCallback(() => {
    clearEdge();
    setSelection(null);
  }, [setSelection, clearEdge]);

  // Escape unwinds the line first, then the URL's selection (`mapEscapeTarget`). One listener.
  useEffect(() => {
    if (!edge && !bundle && !urlSel) return;
    const onKey = (e: KeyboardEvent) => {
      if (!escapeClearsSelection(e)) return;
      const target = mapEscapeTarget(!!edge || !!bundle, !!urlSel);
      if (target === 'edge') clearEdge();
      else if (target === 'selection') setSelection(null);
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [edge, bundle, urlSel, setSelection, clearEdge]);

  const { boxTitle, edgeTitle, showChip } = useMapTitles(level);

  const writeQ = useCallback(
    (value: string) => {
      const p = new URLSearchParams(params);
      writeIdParam(p, 'q', value || null);
      setParams(p, { replace: true });
    },
    [params, setParams],
  );
  const mapSearch = useMapSearch(level, viewLayout, q, writeQ, group ?? '');
  const { cond, search, focus } = mapSearch;

  const selection: MapSelection = edge
    ? { kind: 'edge', id: edge }
    : bundle
      ? { kind: 'bundle', id: bundle }
      : urlSel;
  const bundleNode = bundle ? (viewLayout.nodes.find((n) => n.id === bundle) ?? null) : null;
  const levelName = level?.group?.name ?? t('map.root');

  function body() {
    // A state card is wrapped, so the canvas's last child (which fills the height) is the wrapper
    // and the card keeps its own height.
    if (error && !level) return <div><Card><p className="muted">{error}</p></Card></div>;
    if (!level) return <div><Card><p className="muted">{t('map.loading')}</p></Card></div>;
    const nothing =
      level.folders.length === 0 && level.nodes.length === 0 && level.direct_node_count === 0;
    if (nothing && !level.group) {
      return <div><Card><p className="muted">{t('map.emptyInventory')}</p></Card></div>;
    }
    return (
      <>
        {level.overflow && (
          <Card title={t('map.overflow.title')}>
            <p className="muted">
              {t('map.overflow.body', { count: level.linked_node_count, max: level.node_limit })}
            </p>
            <Link to={levelNodesHref(level)}>{t('map.overflow.openNodes')}</Link>
          </Card>
        )}
        <div className="topomap-page-body">
          <div className="topomap-page-canvas">
            {viewLayout.nodes.length === 0 && !level.overflow ? (
              <p className="muted topomap-page-empty">{t('map.empty.level')}</p>
            ) : (
              <TopologyMap
                layout={viewLayout}
                selectedId={bundle ?? selectedGraphId(urlSel)}
                selectedEdge={edge}
                fitKey={group ?? ''}
                boxTitle={boxTitle}
                edgeTitle={edgeTitle}
                showChip={showChip}
                onActivate={onActivate}
                onSelectEdge={onSelectEdge}
                search={search}
                focus={focus}
                placing={placing}
                notice={mapNotice}
              />
            )}
          </div>
          <TopologyMapSidePanel
            level={level}
            selection={selection}
            bundle={bundleNode}
            cond={search.matched ? cond : null}
            levelName={levelName}
            onSelectEdge={onSelectEdge}
            onClear={clearAll}
          />
        </div>
      </>
    );
  }

  const trail = [
    { label: t('nav:sections.topology') },
    ...(level
      ? levelTrail(level, t('map.root')).map((c) => (c.to ? { ...c, to: withSearch(c.to, q) } : c))
      : [{ label: t('map.root') }]),
  ];

  return (
    <Page layout="canvas">
      <PageHeader
        title={t('nav:topology.map')}
        trail={trail}
        note={t('map.note.level')}
        writePermission="manage_config"
        actions={level ? <MapSearchBox state={mapSearch} /> : undefined}
      />
      {body()}
    </Page>
  );
}
