// SPDX-License-Identifier: AGPL-3.0-only
// 04 · Sites & topology widgets. Each computes from the server-side per-group health rollup
// (`useGroupSummary`, A-1) joined to the node-group tree — so they aggregate the WHOLE fleet per
// group, not the first page of a node slice (the old `useNodes()` path under-counted every group
// past the first 100 nodes). Site matrix = a tile per group (worst direct-member state + up/total);
// region rollup = % healthy per top-level group summing descendants; geo map = a pin per group,
// drawn over the world coastline at its true position
// carrying its own coordinates, coloured by every group that resolves to that pin (geo inheritance
// — `pinRollupFromCounts`). The site matrix stays direct-member: a folder tile is about that
// folder, whereas a pin is about a place, and a place contains its racks.

import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { stateColorVar, stateLabel } from '../../lib/format';
import { MAP_HEIGHT, MAP_WIDTH, placedOnly, project } from '../../pages/geoProjection';
import { api } from '../../services/api';
import { RankedBars } from '../primitives/RankedBars';
import { useGroupSummary } from '../useGroupSummary';
import { usePolled } from '../usePolled';
import {
  countsTotal,
  pinLook,
  pinRollupFromCounts,
  topLevelRollupFromCounts,
  worstStateFromCounts,
} from './util';
import { DrillLink } from '../../components/ui/DrillLink';
import { SvgPlug, UnreachableChip } from '../../components/ui/StatusDot';
import { stateMark } from '../../components/ui/statusMark';
import { useLinksEnabled } from '../../components/ui/linksEnabled';
import { folderDrill } from './drill';
import { geoWidgetBox, pinRadius } from './geoWidgetBox';
import { loadOutline, type Outline } from '../../lib/worldOutlineLoad';

export function SiteHealthMatrixWidget() {
  const { t } = useTranslation('dashboard');
  const { summary, loading, error } = useGroupSummary();
  const groups = usePolled(() => api.listNodeGroups(), []);
  if (error || groups.error) return <p className="muted">{t('widgets.siteMatrix.error')}</p>;
  if ((loading && !summary) || (groups.loading && !groups.data)) {
    return <p className="muted">{t('common:loading')}</p>;
  }
  const counts = summary?.groups ?? {};
  const tiles = (groups.data ?? [])
    .map((g) => ({ id: g.id, name: g.name, c: counts[g.id] }))
    .filter((tile) => tile.c != null && countsTotal(tile.c) > 0);
  if (tiles.length === 0) return <p className="muted">{t('widgets.siteMatrix.empty')}</p>;
  return (
    <div className="matrix">
      {tiles.map((tile) => {
        const c = tile.c!;
        const worst = worstStateFromCounts(c);
        const up = c.ok ?? 0;
        const total = countsTotal(c);
        return (
          <DrillLink
            block
            to={folderDrill(tile.id)}
            className="matrix-tile"
            key={tile.id}
            title={`${tile.name}: ${stateLabel(worst)}`}
          >
            <span className="matrix-bar" style={{ background: stateColorVar(worst) }} />
            <span className="matrix-info">
              <span className="matrix-name">{tile.name}</span>
              <span className="matrix-count mono">
                {up}/{total}
              </span>
            </span>
            <UnreachableChip
              count={c.unreachable ?? 0}
              label={t('nodes:tree.unreachableCount', { count: c.unreachable ?? 0 })}
            />
          </DrillLink>
        );
      })}
    </div>
  );
}

export function RegionRollupWidget() {
  const { t } = useTranslation('dashboard');
  const { summary, loading, error } = useGroupSummary();
  const groups = usePolled(() => api.listNodeGroups(), []);
  if (error || groups.error) return <p className="muted">{t('widgets.regionRollup.error')}</p>;
  if ((loading && !summary) || (groups.loading && !groups.data)) {
    return <p className="muted">{t('common:loading')}</p>;
  }
  const regions = topLevelRollupFromCounts(summary?.groups ?? {}, groups.data ?? []);
  const rows = regions
    .sort((a, b) => a.pct - b.pct) // worst-first so problems surface at the top
    .map((r) => ({
      label: r.name,
      value: r.pct,
      valueText: `${r.pct}% · ${r.up}/${r.total}`,
      href: folderDrill(r.id),
      // % up reads as health — use the status channel, green→amber→red by threshold.
      color:
        r.pct >= 90
          ? 'var(--status-up)'
          : r.pct >= 60
            ? 'var(--status-warning)'
            : 'var(--status-critical)',
    }));
  return <RankedBars rows={rows} max={100} empty={t('widgets.regionRollup.empty')} />;
}

export function GeoMapWidget() {
  const { t } = useTranslation('dashboard');
  const { summary, loading, error } = useGroupSummary();
  const groups = usePolled(() => api.listNodeGroups(), []);
  const [outline, setOutline] = useState<Outline | null>(null);
  // A pin opens its folder (ADR-250). The pin is SVG, so it navigates on press; the same folder is
  // a keyboard stop in the Site matrix and the tree.
  const navigate = useNavigate();
  const links = useLinksEnabled();
  useEffect(() => {
    let live = true;
    // A failed fetch leaves the pins on the ocean colour: the widget still answers its question.
    loadOutline()
      .then((o) => live && setOutline(o))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, []);
  if (error || groups.error) return <p className="muted">{t('widgets.geoMap.error')}</p>;
  if ((loading && !summary) || (groups.loading && !groups.data)) {
    return <p className="muted">{t('common:loading')}</p>;
  }
  // A pin per group carrying its OWN coordinates, counting everything that resolves to it — a
  // site whose nodes all sit in rack sub-folders is the normal case, and it read as empty before.
  const pins = pinRollupFromCounts(summary?.groups ?? {}, groups.data ?? []);
  const placed = placedOnly(groups.data ?? []);
  if (placed.length === 0) {
    return <p className="muted">{t('widgets.geoMap.empty')}</p>;
  }
  // Absolute projection over the coastline (a coordinate means one place), framed around the pins.
  const box = geoWidgetBox(placed);
  const r = pinRadius(box);
  return (
    <svg
      className="geo"
      role="img"
      aria-label={t('widgets.geoMap.aria')}
      viewBox={`${box.x} ${box.y} ${box.w} ${box.h}`}
      preserveAspectRatio="xMidYMid meet"
    >
      <rect className="geo-ocean" x={0} y={0} width={MAP_WIDTH} height={MAP_HEIGHT} />
      {outline?.land.map((d, i) => <path className="geo-land" d={d} key={`l${i}`} />)}
      {outline?.lakes.map((d, i) => <path className="geo-lake" d={d} key={`w${i}`} />)}
      {placed.map((g) => {
        const c = pins[g.id];
        const look = pinLook(c);
        const count = c ? countsTotal(c) : 0;
        const p = project(g.latitude, g.longitude);
        return (
          <g
            key={g.id}
            className={links ? 'drill' : undefined}
            onClick={links ? () => navigate(folderDrill(g.id)) : undefined}
          >
            <title>
              {look === 'empty'
                ? t('widgets.geoMap.pinTitleEmpty', { name: g.name })
                : t('widgets.geoMap.pinTitle', {
                    name: g.name,
                    state: stateLabel(look),
                    count,
                  })}
            </title>
            {look === 'empty' ? (
              <circle className="geo-pin geo-pin-empty" cx={p.x} cy={p.y} r={r} />
            ) : stateMark(look) === 'plug' ? (
              <>
                <circle className="geo-pin plug-disc" cx={p.x} cy={p.y} r={r * 1.7} />
                <SvgPlug cx={p.x} cy={p.y} size={r * 2.6} />
              </>
            ) : (
              <circle className="geo-pin" cx={p.x} cy={p.y} r={r} style={{ fill: stateColorVar(look) }} />
            )}
          </g>
        );
      })}
    </svg>
  );
}
