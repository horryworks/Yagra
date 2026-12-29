// SPDX-License-Identifier: AGPL-3.0-only
// Placing boxes on a map level by hand (ADR-274), shared by the full map and a folder's pane
// (Inc.2): who may, the edit mode a box is moved in (Inc.4), saving a drop, the notice with its
// way back, and the placement drawn while the save is on its way.
//
// Two hooks, because the level reader needs the pending placement before the level exists:
// `useMapPlacementPending` comes first and is handed to `useTopologyLevel`; `useMapPlacing` then
// takes the level and the placement that reader drew.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { api } from '../../services/api';
import { useCan, useMapSnapStore, useScope } from '../../store';
import type { MapLevel } from '../../types/api';
import {
  EMPTY_PLACEMENT,
  placementRows,
  type MovedWhat,
  type Placement,
} from './placement';
import { recordStep, undoStep, type PlacementHistory } from './placementHistory';
import { createPlacementQueue, pendingSettled, type PlacementQueue } from './placementQueue';
import type { MapPlacing } from './TopologyMap';

/** How long the notice after a move stays up. */
const NOTICE_MS = 6000;

/** How long arrow keys must rest before their moves are saved. */
const SETTLE_MS = 450;

export interface PlacementPending {
  /** The placement just saved for this level and not read back yet, or null. */
  here: Placement | null;
  set: (p: { group: string | null; placement: Placement } | null) => void;
}

/** The placement sent and not yet read back, kept with the level it was made on. */
export function useMapPlacementPending(group: string | null): PlacementPending {
  const [pending, setPending] = useState<{ group: string | null; placement: Placement } | null>(null);
  return { here: pending && pending.group === group ? pending.placement : null, set: setPending };
}

export interface MapPlacingView {
  /** Present only while the map is in edit mode: boxes move, a click picks rather than opens. */
  placing: MapPlacing | undefined;
  /** Enter edit mode. Undefined when the caller may not place boxes here, or is already editing. */
  onEdit: (() => void) | undefined;
  notice: { text: string; onUndo?: () => void } | null;
}

export function useMapPlacing(
  group: string | null,
  level: MapLevel | null,
  placement: Placement,
  pending: PlacementPending,
): MapPlacingView {
  const { t } = useTranslation('topology');
  const { here: pendingHere, set: setPending } = pending;

  // Once the level reads back what was sent, or any level read after the server accepted it (a
  // save someone else made in between would otherwise keep this one drawn forever), the map draws
  // the level's own again.
  const levelRef = useRef(level);
  // The level as it was when the server accepted the last save: the next level read after it
  // has seen that save, whatever it says (`pendingSettled`).
  const ackedAt = useRef<{ group: string | null; level: MapLevel | null } | null>(null);
  useEffect(() => {
    levelRef.current = level;
  }, [level]);
  useEffect(() => {
    const acked = ackedAt.current && ackedAt.current.group === group ? ackedAt.current.level : undefined;
    if (pendingSettled(pendingHere, level, acked)) setPending(null);
  }, [group, level, pendingHere, setPending]);

  // Who may place boxes: whoever may change the monitoring, and on the whole network only someone
  // who sees all of it (a folder-scoped caller's whole network is a level of their own).
  const canConfig = useCan('manage_config');
  const scope = useScope();
  const canPlace = canConfig && (group !== null || scope === 'All') && !!level && !level.overflow;
  // Edit mode (Inc.4) is not remembered: a reload starts in view mode. It survives a move to
  // another level of the same map. While placing is not allowed (a level still loading, one too
  // big to place) the map is in view mode, and it is back in edit mode once placing is allowed
  // again, because the wish to edit is kept until Done.
  const [editingWanted, setEditing] = useState(false);
  const editing = editingWanted && canPlace;
  const snap = useMapSnapStore((s) => s.snap);
  const setSnap = useMapSnapStore((s) => s.setSnap);

  const [notice, setNotice] = useState<{ text: string; undoable: boolean } | null>(null);
  const noticeTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const say = useCallback((text: string, undoable: boolean) => {
    clearTimeout(noticeTimer.current);
    setNotice({ text, undoable });
    noticeTimer.current = setTimeout(() => setNotice(null), NOTICE_MS);
  }, []);
  useEffect(() => () => clearTimeout(noticeTimer.current), []);
  // A notice belongs to the level it was made on.
  useEffect(() => setNotice(null), [group]);

  // One save in flight at a time per level, the newest waiting behind it (`placementQueue.ts`):
  // two in flight could land in either order. Per level, so a save made on the next level never
  // replaces one still waiting for the last.
  const queues = useRef(new Map<string | null, PlacementQueue>());
  const send = useCallback(
    (g: string | null, next: Placement) => {
      let q = queues.current.get(g);
      if (!q) {
        q = createPlacementQueue();
        queues.current.set(g, q);
      }
      const rows = placementRows(next);
      q.send(
        () =>
          api.putTopologyPlacement(g, rows).then(() => {
            ackedAt.current = { group: g, level: levelRef.current };
          }),
        () => {
          setPending(null);
          // Not the server's text: it names the box by its id.
          say(t('map.place.saveFailed'), false);
        },
      );
    },
    [say, setPending, t],
  );
  // Arrow keys move boxes on screen at once and save once the keys rest: a held key would
  // otherwise send a save per step, and each save makes every open tab re-read.
  const settling = useRef<{
    group: string | null;
    next: Placement;
    timer: ReturnType<typeof setTimeout>;
  } | null>(null);
  const flushSettling = useCallback(() => {
    const s = settling.current;
    if (!s) return;
    clearTimeout(s.timer);
    settling.current = null;
    send(s.group, s.next);
  }, [send]);
  useEffect(() => flushSettling, [group, flushSettling]);
  // The moves that can be taken back, per level (Inc.7), for as long as this map is open.
  const [histories, setHistories] = useState<ReadonlyMap<string | null, PlacementHistory>>(new Map());
  const history = histories.get(group);
  const undone = useMemo(() => (history ? undoStep(history, placement) : null), [history, placement]);
  // `prev` is what a move is taken back to; null for the taking back itself, which is not a move.
  const save = useCallback(
    (next: Placement, prev: Placement | null, text: string | null, settle = false) => {
      setPending({ group, placement: next });
      ackedAt.current = null;
      const s = settling.current;
      if (prev) {
        // A run of key presses on the same boxes is one move.
        const merge = settle && s?.group === group;
        setHistories((all) =>
          new Map(all).set(group, recordStep(all.get(group) ?? [], { before: prev, after: next }, merge)),
        );
      }
      if (text) say(text, true);
      else setNotice(null);
      if (settle) {
        if (s) clearTimeout(s.timer);
        settling.current = {
          group,
          next,
          timer: setTimeout(flushSettling, SETTLE_MS),
        };
        return;
      }
      if (s) {
        clearTimeout(s.timer);
        settling.current = null;
      }
      send(group, next);
    },
    [group, say, setPending, send, flushSettling],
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
  const onUndo =
    canPlace && undone
      ? () => {
          setHistories((all) => new Map(all).set(group, undone.rest));
          save(undone.next, null, null);
        }
      : undefined;
  const placing: MapPlacing | undefined = editing
    ? {
        placement,
        snap,
        onToggleSnap: () => setSnap(!snap),
        onPlace: (next, what, settle) => save(next, placement, movedText(what), settle),
        onReset:
          placement.size > 0 ? () => save(EMPTY_PLACEMENT, placement, t('map.place.reset')) : undefined,
        onUndo,
        onDone: () => setEditing(false),
      }
    : undefined;
  return {
    placing,
    onEdit: canPlace && !editing ? () => setEditing(true) : undefined,
    notice: notice ? { text: notice.text, onUndo: notice.undoable ? onUndo : undefined } : null,
  };
}
