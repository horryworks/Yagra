// SPDX-License-Identifier: AGPL-3.0-only
// The inventory tree's per-group member cache (A-3 lazy load).
//
// The tree paints from the group skeleton plus the server's per-group health rollup, so it is
// instant at any fleet size; a group's member nodes are fetched only once that group is open. That
// policy needs five pieces of state that only make sense together — what is loaded, what is in
// flight, what came back truncated, what FAILED, and the members themselves — plus a queue, and
// three effects that must not race each other into fetching the same group twice. Kept out of
// NodesPage so the page reads as a page, and so "which groups do we want loaded" stays one question
// with three answers (visible-and-open, the selected group's subtree, and the subtree a filter
// revealed) rather than three tangled effects.
//
// ⚠️ **"Open" is not "on screen", and that is the remaining gap** (ADR-125). Collapse state
// defaults to empty ⇒ every folder open ⇒ a deployment with 500 folders asks for all 501 at once.
// The queue bounds how many of those are in flight; making the *set* itself follow the viewport is
// the next increment. Until then this file is what stops that burst from taking the server down.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api } from '../services/api';
import { revealedGroupKeys, UNGROUPED } from '../lib/nodeTree';
import { retryDelayMs } from './memberRetry';
import type { NodeGroup, NodeSummary } from '../types/api';

/** Cap on how many groups one filter term may reveal. A one-letter term matches most folders in a
 *  large fleet and each key is one `/nodes/by-group` request — the fan-out this lazy tree exists to
 *  avoid, and here it hangs off a text input. */
const REVEAL_GROUP_CAP = 200;

/** How many `/nodes/by-group` requests may be in flight at once.
 *
 *  🚨 **The browser used to enforce this and quietly stopped** (ADR-125). Over HTTP/1.1 a browser
 *  opens at most 6 connections per origin, so a burst of 501 requests reached the server 6 at a
 *  time whether anyone had designed that or not. ADR-044 made TLS the default, the TLS listener
 *  sets `http2 on`, and HTTP/2 multiplexes — so nginx now forwards up to
 *  `http2_max_concurrent_streams` (128 by default) at once. Each one takes four PostgreSQL
 *  connections concurrently against a pool of 20, which times out, which fails, which is where the
 *  retry loop above used to start.
 *
 *  6 is chosen to match the HTTP/1.1 ceiling **so the two deployment shapes behave the same** —
 *  a plaintext deployment behind someone else's TLS terminator and a default one must not have
 *  different failure modes, which is exactly what made this "impossible to reproduce". */
const MAX_INFLIGHT = 6;

/** How many folders one batched `/nodes/by-group` may name.
 *
 *  ⚠️ **Mirrors `BY_GROUP_BATCH_MAX` in `api/nodes.rs`, where exceeding it is a 400** — the server
 *  refuses rather than trimming, because a trimmed answer is indistinguishable from a complete one.
 *  Keep the two the same, or the client starts writing requests the server rejects. */
const BY_GROUP_BATCH_MAX = 64;

export interface LazyGroupMembers {
  /** Every member loaded so far, flattened — what the tree renders in browse mode. */
  nodes: NodeSummary[];
  /** Which groups have been fetched. The tree shows a placeholder row under the others. */
  loadedGroups: Set<string>;
  /** Which groups are queued or in flight. A reveal waits for the ones above its row, whose
   *  answer would push the row down after it has been scrolled to (ADR-073 Inc.2). */
  loadingGroups: ReadonlySet<string>;
  /** The groups the active filter revealed (see `revealedGroupKeys`). Returned rather than derived
   *  a second time by the caller, so the set that gets FETCHED and the set the tree draws loading
   *  rows for cannot disagree. Empty while browsing. */
  revealedGroups: Set<string>;
  /** Groups whose fetch failed. They are NOT retried at once — see `pump`'s `.catch` for the loop
   *  that caused. They are retried a bounded number of times after a growing wait
   *  (`memberRetry.ts`, ADR-125 Inc.2) and when the live stream reconnects (`refresh`); after that
   *  they wait for the operator. The tree draws a failed row for them (with a retry control)
   *  instead of a placeholder that never resolves. */
  failedGroups: Set<string>;
  /** The term matched more groups than the cap, so some matched folders show no members. */
  revealTruncated: boolean;
  /** Whether any group's members came back capped by the server (the page says so). */
  anyTruncated: boolean;
  /** Drop everything so open groups re-fetch. Every loaded row leaves the screen for a round trip,
   *  which is what scrolled the tree after every write (ADR-203) — use `rereadAfterWrite` instead.
   *  Kept as that one's fallback, and for tests. */
  invalidate: () => void;
  /** This tab wrote (ADR-203): re-read every loaded folder and swap them ALL AT ONCE, like
   *  `reconcile`, so nothing leaves the screen and the tree does not move. Two things `reconcile`
   *  does not do: a failed folder is asked again (the write may have fixed it), and a re-read that
   *  fails falls back to `invalidate` — after the operator's own write, the pre-write membership
   *  must not stay on screen as if it were the answer. */
  rereadAfterWrite: () => void;
  /** Re-read every loaded group IN PLACE: its rows stay on screen and are swapped when its answer
   *  lands. For "the states on screen may be stale" (the live stream missed frames) — never after a
   *  write, which can move a node between groups and so needs `rereadAfterWrite` (ADR-133 Inc.7
   *  decision 4, ADR-203). */
  refresh: () => void;
  /** Someone ELSE changed the inventory (ADR-019 Inc.2): re-read every loaded folder and swap them
   *  ALL AT ONCE, when the last answer is in. Unlike `refresh` this is safe after a move — each
   *  folder swapped as its own answer landed would show a moved node in two folders, or in none, for
   *  a round trip. Unlike `invalidate` nothing leaves the screen: a failure keeps what is there —
   *  unless this tab's own write is still waiting for its answer (`rereadAfterWrite`). */
  reconcile: () => void;
  /** Clear one group's failure so it is fetched again, driven by the operator pressing the failed
   *  row's control. The automatic retries are the bounded backoff, `refresh` and `invalidate`. */
  retry: (key: string) => void;
}

/** Cancel the armed member retry, if any. */
function stopTimer(timer: { current: ReturnType<typeof setTimeout> | null }): void {
  if (timer.current === null) return;
  clearTimeout(timer.current);
  timer.current = null;
}

export function useLazyGroupMembers(opts: {
  groups: NodeGroup[];
  /** False while the group skeleton is still loading: there is no tree to walk yet. */
  ready: boolean;
  /** False in filter mode, where a server-side search owns the tree instead of the cache. */
  browsing: boolean;
  /** The folders currently on screen and still waiting for members (`pendingGroupKeys`, published
   *  by the tree). This is the browse-mode fetch set: it follows the viewport, so a fleet with
   *  hundreds of folders asks for the few the operator can see rather than all of them.
   *
   *  ⚠️ **Its identity must be stable when the contents are**, because it is in this hook's effect
   *  deps. The tree gets that from debouncing the keys as a joined string: the settle it needs
   *  anyway (so a momentum scroll queues where it lands, not everything it passes) compares content
   *  for free, and only publishes when the answer actually changed. */
  visibleGroupKeys: string[];
  /** The selected group, if any. Its direct members load so the detail pane can list them —
   *  independent of `browsing`, since a group stays selected while the operator types a filter. */
  selectedGroupId: string | null;
  /** The folder a selected NODE lives in, while the tree is bringing that node back into view
   *  after a filter was cleared (ADR-073 Inc.2). Loaded like the selected group: without it the
   *  row would exist only once the operator scrolled the folder on screen themselves — which they
   *  cannot do, because they do not know where it is. `UNGROUPED` for a node with no folder. */
  revealGroupId?: string | null;
  /** The APPLIED (debounced) inventory filter. A term matching a group's NAME reveals that group's
   *  whole subtree: its members load so the operator sees the folder's contents rather than an empty
   *  folder. Loaded independently of `browsing`, like the selected subtree — filter mode is exactly
   *  when it matters, because the server search page only carries nodes that matched. A plain string
   *  (not a precomputed array) so a re-render cannot churn the effect on identity alone. */
  filterTerm: string;
}): LazyGroupMembers {
  const { groups, ready, browsing, visibleGroupKeys, selectedGroupId, revealGroupId, filterTerm } =
    opts;

  const [loadedNodes, setLoadedNodes] = useState<Record<string, NodeSummary[]>>({});
  const [loadedGroups, setLoadedGroups] = useState<Set<string>>(new Set());
  const [loadingGroups, setLoadingGroups] = useState<Set<string>>(new Set());
  /** Whether any answer came back capped by the server. A boolean, not a set: the batch form
   *  reports truncation for the whole answer, so naming a folder would be inventing an attribution
   *  the server did not give. The page only ever asked whether ANY was capped. */
  const [anyTruncated, setAnyTruncated] = useState(false);
  const [failedGroups, setFailedGroups] = useState<Set<string>>(new Set());

  /** The bounded automatic retry of failed folders (ADR-125 Inc.2).
   *
   *  `attempt` counts the retries spent since the folders last all loaded; `outstanding` holds the
   *  keys the last retry cleared, until every one of them has loaded.
   *
   *  🚨 **The count goes back to 0 only when every retried folder has LOADED — never merely because
   *  the failed set is empty.** The retry itself empties that set, so resetting on "empty" would
   *  restart the count on every attempt: a folder that stays broken would be asked every 5 seconds
   *  for ever, which is the loop ADR-125 decision 2 exists to prevent. Nor does one success reset
   *  it, for the same reason with one broken folder among working ones.
   *
   *  ⚠️ **`outstanding` holds only the keys the retry actually asked for again.** A folder that
   *  failed and then scrolled off screen is cleared by the retry but not fetched, so it can never
   *  load; kept, it pinned the count above 0 and the next outage got fewer retries or none.
   *  `cleared` marks the render right after a retry, when the fetch effects have queued what they
   *  will ask and the rest can be dropped. */
  const autoRetry = useRef<{ attempt: number; outstanding: Set<string>; cleared: boolean }>({
    attempt: 0,
    outstanding: new Set(),
    cleared: false,
  });
  /** The pending retry, if one is armed, and the failed set it will clear when it fires. */
  const retryTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const failedNow = useRef<Set<string>>(new Set());

  /** The fetch queue: keys waiting for a slot, and the keys occupying one.
   *
   *  🚨 **In a ref, not state.** A queue change that re-rendered would change `loadMissing`'s
   *  identity and re-run all three effects — the very churn the failed-set fix exists to stop.
   *  Nothing on screen is derived from it (`loadingGroups` is the state the tree reads), so it has
   *  no business causing a render.
   *
   *  `rereads` are the keys `refresh` queued: loaded already, and asked again. A failure of one of
   *  those keeps the rows it has rather than turning the folder into a failed row. */
  const queue = useRef<{ waiting: string[]; inflight: Set<string>; rereads: Set<string> }>({
    waiting: [],
    inflight: new Set(),
    rereads: new Set(),
  });

  /** Whether this core understands the batch form. Flipped to `false` the first time an answer
   *  comes back without its `answered` echo — see `settle` for why that is the only safe reading. */
  const batchSupported = useRef(true);

  /** Which cache the in-flight requests were asked for. `invalidate()` moves it on.
   *
   *  🚨 A request already in flight when the cache is invalidated answers a question about the
   *  inventory AS IT WAS. Adopted, it marked that folder loaded with its pre-write members — and a
   *  loaded folder is never asked again, so a node moved out of folder A while A was loading was
   *  drawn under A and under its new folder, with two rows sharing one key, until a reload. The
   *  re-queue could not save it either: `enqueue` returns early for a key still in `inflight`. */
  const generation = useRef(0);

  /** Start as many queued fetches as the concurrency budget allows, and again as each settles.
   *
   *  A named function expression so it can call itself from `.finally` without a `useCallback`
   *  cycle. It closes over nothing but state setters (stable) and two refs, so `[]` is honest. */
  const pump = useCallback(function pump() {
    const q = queue.current;
    while (q.inflight.size < MAX_INFLIGHT && q.waiting.length > 0) {
      // ⚠️ **The ungrouped bucket can never ride in a batch.** The batch matches
      // `group_id = ANY($2)`, and SQL `NULL` is not a value `ANY` can match — which is precisely
      // why the single-group query keeps `IS NOT DISTINCT FROM`. Take it out and send it alone.
      const ungroupedAt = q.waiting.indexOf(UNGROUPED);
      const keys =
        ungroupedAt >= 0
          ? q.waiting.splice(ungroupedAt, 1)
          : q.waiting.splice(0, batchSupported.current ? BY_GROUP_BATCH_MAX : 1);
      for (const k of keys) q.inflight.add(k);
      const askedIn = generation.current;
      // Every callback below asks this first. A stale answer touches nothing — not the rows, not
      // the failure set, and not `inflight`, which by then belongs to the new generation.
      const stale = () => askedIn !== generation.current;

      // One folder goes through the single-group endpoint, which every core has always understood.
      // Only a real batch needs the echo, and only a real batch can be misread without it.
      const request =
        keys.length === 1
          ? api.getGroupNodes(keys[0] === UNGROUPED ? null : keys[0])
          : api.getGroupNodesBatch(keys);

      request
        .then((res) => {
          if (stale()) return;
          if (keys.length === 1) {
            const key = keys[0];
            setLoadedNodes((prev) => ({ ...prev, [key]: res.nodes }));
            setLoadedGroups((prev) => new Set(prev).add(key));
            if (res.truncated) setAnyTruncated(true);
            return;
          }
          // 🚨 **An answer with no `answered` is not an empty answer — it is a DIFFERENT answer.**
          // A core older than ADR-125 ignores the unknown `groups=`, finds no `group=` either, and
          // returns the UNGROUPED bucket with an ordinary 200. Filing those nodes under the folders
          // we asked about would be silently, confidently wrong. So: believe nothing, stop using
          // the batch form, and put the keys back for the one-at-a-time path.
          if (!res.answered) {
            batchSupported.current = false;
            q.waiting.unshift(...keys);
            return;
          }
          const covered = new Set(res.answered);
          const byGroup: Record<string, NodeSummary[]> = {};
          for (const k of keys) if (covered.has(k)) byGroup[k] = [];
          for (const n of res.nodes) {
            if (n.group_id && byGroup[n.group_id]) byGroup[n.group_id].push(n);
          }
          setLoadedNodes((prev) => ({ ...prev, ...byGroup }));
          setLoadedGroups((prev) => {
            const next = new Set(prev);
            for (const k of keys) if (covered.has(k)) next.add(k);
            return next;
          });
          // 🚨 **A folder we asked about that the echo does not claim is a FAILURE, not a wait.**
          // Without this it is in neither `loadedGroups` nor `failedGroups`, so the effects queue
          // it again on the next render, forever — the exact loop this whole change began with,
          // arriving through the door the fix for it opened. Found by the browser suite, whose
          // generated mock echoes a set unrelated to the request: 179 requests and climbing.
          const missing = keys.filter((k) => !covered.has(k) && !q.rereads.has(k));
          if (missing.length > 0) {
            setFailedGroups((prev) => {
              const next = new Set(prev);
              for (const k of missing) next.add(k);
              return next;
            });
          }
          if (res.truncated) setAnyTruncated(true);
        })
        .catch(() => {
          if (stale()) return;
          // 🚨 **Recording the failure is what stops an unbounded retry loop, and the loop was
          // real** (ADR-125). This used to be an empty catch whose comment said the group would be
          // "retried when it is next opened/selected". It was not: `.finally` below publishes a
          // fresh `loadingGroups` Set, that changes `loadMissing`'s identity, all three effects
          // re-run, and the key is then in NEITHER the loaded nor the in-flight set — so it fetched
          // again immediately, at whatever speed the server returned failures. With 501 folders in
          // flight the pool times out, the timeouts become failures, and the failures become more
          // load. Measured: the loop saturates the microtask queue so completely that a
          // `setTimeout(50)` never fires (`useLazyGroupMembers.test.ts`).
          //
          // Leaving it out of `loadedGroups` is still right — marking it loaded would show an empty
          // folder forever, which reads as "this folder has no nodes". What was missing is the third
          // set, so the retry becomes a decision rather than a side effect of a Set identity.
          //
          // A folder `refresh` was re-reading keeps the rows it had: the previous answer stands, as
          // it does for the rollups, and a passing failure must not hide a folder that works.
          const failed = keys.filter((k) => !q.rereads.has(k));
          if (failed.length === 0) return;
          setFailedGroups((prev) => {
            const next = new Set(prev);
            for (const k of failed) next.add(k);
            return next;
          });
        })
        .finally(() => {
          if (stale()) return;
          for (const k of keys) {
            q.inflight.delete(k);
            // Not while it is queued again (the N-1 fallback above puts keys back): it is still a
            // re-read until that attempt settles.
            if (!q.waiting.includes(k)) q.rereads.delete(k);
          }
          setLoadingGroups((prev) => {
            const next = new Set(prev);
            for (const k of keys) next.delete(k);
            return next;
          });
          pump();
        });
    }
  }, []);

  /** Queue one group's (or the ungrouped bucket's) direct members for fetching.
   *
   *  🚨 **Queues only — it does NOT pump.** The pump is what turns the queue into requests, and
   *  batching only works if there is something to batch: draining after each enqueue leaves exactly
   *  one key in the queue every time, so every folder went out as its own request and the batch form
   *  was never reached. `loadMissing` drains once, after the whole set is in.
   *
   *  ⚠️ **The queue's own membership is what de-duplicates within a single render.** `loadingGroups`
   *  is state, so two effects running in the same commit both see it un-updated and both ask for
   *  the same key — the older comment claimed the in-flight *set* prevented that, and across
   *  renders it does, but not within one. The ref is read and written synchronously, so it does. */
  const enqueue = useCallback((key: string) => {
    const q = queue.current;
    if (q.inflight.has(key) || q.waiting.includes(key)) return;
    q.waiting.push(key);
    setLoadingGroups((prev) => new Set(prev).add(key));
  }, []);

  const loadMissing = useCallback(
    (keys: string[]) => {
      for (const key of keys) {
        if (!loadedGroups.has(key) && !loadingGroups.has(key) && !failedGroups.has(key)) {
          enqueue(key);
        }
      }
      // Drain once, with the whole set queued — see `enqueue`'s note. This is what lets a screenful
      // of folders leave as one request instead of one each.
      pump();
    },
    // ⚠️ All three sets belong here, and `failedGroups` is what makes the effects CONVERGE rather
    // than churn: adding a key changes this identity and re-runs them, but the key is now refused,
    // so nothing fires. Removing one (`retry` / `invalidate`) re-runs them and the key fires once.
    [loadedGroups, loadingGroups, failedGroups, enqueue, pump],
  );

  // The folders the operator can actually SEE waiting for members (ADR-125). The tree derives this
  // from the rows the virtualizer is showing (`pendingGroupKeys`), so the fetch follows the
  // viewport the way the rendering already does.
  //
  // 🚨 **This replaced `visibleOpenGroupKeys(groups, collapsed)`, whose "visible" meant "no
  // collapsed ancestor" rather than "on screen".** Collapse state defaults to empty, so on a
  // deployment with 500 folders that set was all 501 keys on first paint. Nothing about the screen
  // changes: a folder row is drawn from the server rollup (`/fleet/group-summary`) whether or not
  // its members are loaded, which is why this can follow the viewport without the tree going blank.
  useEffect(() => {
    if (!ready || !browsing) return;
    // The ungrouped bucket has no folder row and therefore never appears in `visibleGroupKeys`,
    // but its header always does — and it counts from what is LOADED, not from the server rollup
    // (`/fleet/group-summary` skips ungrouped nodes deliberately). Leaving it to the viewport would
    // show "0" for as long as that header is off screen, which is worse than what this replaced.
    loadMissing([UNGROUPED, ...visibleGroupKeys]);
  }, [ready, browsing, visibleGroupKeys, loadMissing]);

  // The selected group, so the detail pane can show its direct members.
  //
  // ⚠️ **Its subtree used to load too** — `subtreeGroupIds(groups, selectedGroupId)` — which meant
  // selecting a root folder fetched every folder under it (500 requests on the deployment this was
  // measured on). That existed only because the detail pane rolled its tally up from LOADED
  // members; since ADR-125 it reads the same server counts the tree row does, so there is nothing
  // left that needs the descendants.
  useEffect(() => {
    if (!ready || !selectedGroupId) return;
    loadMissing([selectedGroupId]);
  }, [ready, selectedGroupId, loadMissing]);

  // The folder a reveal is waiting on (ADR-073 Inc.2) — the same one-key load as the selected group.
  useEffect(() => {
    if (!ready || !revealGroupId) return;
    loadMissing([revealGroupId]);
  }, [ready, revealGroupId, loadMissing]);

  const revealedGroups = useMemo(
    () => new Set(revealedGroupKeys(groups, filterTerm, REVEAL_GROUP_CAP)),
    [groups, filterTerm],
  );

  // The subtree a filter revealed by matching a group's own name. Independent of `browsing` for the
  // same reason as the selected subtree: filter mode is when it is needed. The in-flight set is what
  // keeps this from racing the other two into a duplicate request per group.
  useEffect(() => {
    if (!ready || revealedGroups.size === 0) return;
    loadMissing([...revealedGroups]);
  }, [ready, revealedGroups, loadMissing]);

  /** Set by `rereadAfterWrite` until a swap answers or fails. While it is set, a failed swap falls
   *  back to `invalidate` — whichever swap it is. 🚨 Not a per-call choice: the config-change push
   *  for this tab's own write starts a `reconcile` a moment later, which supersedes the write's own
   *  swap, and a reconcile that then failed kept the pre-write membership on screen (ADR-203). */
  const writeUnsettled = useRef(false);

  const invalidate = useCallback(() => {
    // Before the state resets, so the effects they trigger queue against an empty queue: every
    // request still in flight is disowned (`generation`), and its key is free to be asked again.
    generation.current += 1;
    queue.current.waiting = [];
    queue.current.inflight = new Set();
    queue.current.rereads = new Set();
    writeUnsettled.current = false;
    setLoadedNodes({});
    setLoadedGroups(new Set());
    setLoadingGroups(new Set());
    setAnyTruncated(false);
    // ⚠️ The failures go too, or a folder that failed once stays failed until the page is
    // reloaded — including across the write that might have fixed it.
    setFailedGroups(new Set());
    stopTimer(retryTimer);
    autoRetry.current = { attempt: 0, outstanding: new Set(), cleared: false };
  }, []);

  /** The groups loaded so far, for `refresh` — a ref, so `refresh` keeps one identity. */
  const loaded = useRef(loadedGroups);
  useEffect(() => {
    loaded.current = loadedGroups;
  }, [loadedGroups]);

  // 🚨 **Not `invalidate`, and the difference is the whole point** (ADR-133 Inc.7 decision 4). The page
  // first answered a resync with the reload it uses after a write, which empties the cache: every
  // loaded row vanished for a round trip, the tree flashed "Loading…" on each reconnect, and an arrow
  // key pressed meanwhile was dropped (a cursor whose row is not on screen is cleared, not written).
  // A resync means STATES were missed, not moves, so no node can end up in two folders here — each
  // folder keeps its rows until its own answer replaces them.
  const refresh = useCallback(() => {
    const q = queue.current;
    // What was already on its way is asked again as well: it was asked before the frames were
    // missed. `generation` disowns those answers, exactly as `invalidate` does.
    const pending = [...q.waiting, ...q.inflight];
    const reread = [...loaded.current];
    generation.current += 1;
    q.waiting = [...new Set([...reread, ...pending])];
    q.inflight = new Set();
    q.rereads = new Set(reread);
    // `loadingGroups` needs no change: the pending keys are in it already, and a loaded key is
    // refused by `loadMissing` whatever it says.
    pump();
    // A reconnect is the sign the server is back (ADR-125 Inc.2): the folders that failed while it
    // was gone are asked again now, through the viewport fetch, and the backoff starts over.
    stopTimer(retryTimer);
    autoRetry.current = { attempt: 0, outstanding: new Set(), cleared: false };
    setFailedGroups((prev) => (prev.size === 0 ? prev : new Set()));
  }, [pump]);

  /** Bumped by each `reconcile`, so an older one still in flight never swaps over a newer one. */
  const reconcileToken = useRef(0);

  /** The swap behind both `reconcile` and `rereadAfterWrite`; what a failed read does is decided
   *  by `writeUnsettled`, not by which of the two started it. */
  const swapTogether = useCallback(() => {
    const q = queue.current;
    // Folders still loading were asked BEFORE the change and would land the old membership:
    // disown them and ask again, exactly as `refresh` does.
    const pending = [...new Set([...q.waiting, ...q.inflight])];
    generation.current += 1;
    q.waiting = pending;
    q.inflight = new Set();
    q.rereads = new Set(pending.filter((k) => q.rereads.has(k)));
    pump();

    const keys = [...loaded.current];
    if (keys.length === 0) {
      // Nothing on screen to keep, so nothing pre-write can be left standing.
      writeUnsettled.current = false;
      return;
    }
    const mine = ++reconcileToken.current;
    const askedIn = generation.current;
    let capped = false;
    readMembersTogether(keys, batchSupported.current, () => {
      capped = true;
    })
      .then((byGroup) => {
        // A newer reconcile, or an `invalidate` (the operator's own write), has the last word.
        if (mine !== reconcileToken.current || askedIn !== generation.current) return;
        writeUnsettled.current = false;
        setLoadedNodes((prev) => ({ ...prev, ...byGroup }));
        // The per-folder loads say this; a swap is the same answer and must too, or a write that
        // pushed a folder past the server's cap would show it short with nothing saying so.
        if (capped) setAnyTruncated(true);
      })
      .catch(() => {
        if (mine !== reconcileToken.current || askedIn !== generation.current) return;
        // Someone else's change: the previous answer stands — a passing failure must not empty
        // folders that work. After this tab's own write it must not stand (see `writeUnsettled`).
        if (writeUnsettled.current) invalidate();
      });
  }, [pump, invalidate]);

  const reconcile = swapTogether;

  const rereadAfterWrite = useCallback(() => {
    // Before the swap: a folder that failed is not loaded, so it is not part of the swap either —
    // clearing the mark is what lets the viewport fetch ask for it again.
    setFailedGroups((prev) => (prev.size === 0 ? prev : new Set()));
    writeUnsettled.current = true;
    swapTogether();
  }, [swapTogether]);

  const retry = useCallback((key: string) => {
    setFailedGroups((prev) => {
      if (!prev.has(key)) return prev;
      const next = new Set(prev);
      next.delete(key);
      return next;
    });
  }, []);

  // Right after a retry: keep in `outstanding` only the folders the fetch effects above queued
  // again (or that have loaded). This effect must stay below them — effects run in the order they
  // are declared, and the queue is a ref they fill synchronously. With nothing left to wait for, the
  // count starts over, as it would once every retried folder had loaded.
  useEffect(() => {
    const r = autoRetry.current;
    if (!r.cleared) return;
    r.cleared = false;
    const q = queue.current;
    const done = loaded.current;
    const kept = [...r.outstanding].filter(
      (k) => q.waiting.includes(k) || q.inflight.has(k) || done.has(k),
    );
    autoRetry.current = kept.every((k) => done.has(k))
      ? { attempt: 0, outstanding: new Set(), cleared: false }
      : { attempt: r.attempt, outstanding: new Set(kept), cleared: false };
  }, [failedGroups]);

  // The backoff (ADR-125 Inc.2). One timer at most, armed by the first failure of an attempt: a
  // folder failing during the wait joins that retry. 🚨 It used to be re-armed on every change to
  // the failed set, so an operator scrolling through a tree whose folders kept failing pushed the
  // retry back each time, and it never fired. When it fires it clears every failure, and the fetch
  // effects ask again for the ones on screen. With every attempt spent, `retryDelayMs` answers null
  // and the failed rows wait for the operator.
  useEffect(() => {
    failedNow.current = failedGroups;
    if (failedGroups.size === 0 || retryTimer.current !== null) return;
    const delay = retryDelayMs(autoRetry.current.attempt);
    if (delay === null) return;
    retryTimer.current = setTimeout(() => {
      retryTimer.current = null;
      const keys = [...failedNow.current];
      if (keys.length === 0) return;
      autoRetry.current = {
        attempt: autoRetry.current.attempt + 1,
        outstanding: new Set([...autoRetry.current.outstanding, ...keys]),
        cleared: true,
      };
      setFailedGroups((prev) => (prev.size === 0 ? prev : new Set()));
    }, delay);
  }, [failedGroups]);

  // The screen is gone: no retry may fire after it.
  useEffect(() => () => stopTimer(retryTimer), []);

  // The count starts over once every folder a retry asked for again has loaded — the server is
  // answering, so a later failure is a new outage and gets the whole backoff again.
  useEffect(() => {
    const r = autoRetry.current;
    if (r.outstanding.size === 0) return;
    for (const k of r.outstanding) if (!loadedGroups.has(k)) return;
    autoRetry.current = { attempt: 0, outstanding: new Set(), cleared: false };
  }, [loadedGroups]);

  const nodes = useMemo(() => Object.values(loadedNodes).flat(), [loadedNodes]);

  return {
    nodes,
    loadedGroups,
    loadingGroups,
    revealedGroups,
    failedGroups,
    revealTruncated: revealedGroups.size >= REVEAL_GROUP_CAP,
    anyTruncated,
    invalidate,
    rereadAfterWrite,
    refresh,
    reconcile,
    retry,
  };
}

/** Every folder in `keys`, read in as few requests as the batch form allows, as one answer.
 *
 *  Resolves only when ALL of them have answered, so the caller can swap them together; rejects if
 *  any request fails, so the caller keeps what it had. A folder the batch echo does not claim (it
 *  was deleted, or is no longer visible to this account) comes back empty — it is gone. A batch
 *  answer with no echo at all is an older core answering a different question (see `pump`), so it
 *  rejects rather than being believed. */
export async function readMembersTogether(
  keys: string[],
  batch: boolean,
  /** Told when any answer came back capped by the server, so the caller can say so. */
  onTruncated?: () => void,
): Promise<Record<string, NodeSummary[]>> {
  const singles = batch ? keys.filter((k) => k === UNGROUPED) : keys;
  const batched = batch ? keys.filter((k) => k !== UNGROUPED) : [];
  const chunks: string[][] = [];
  for (let i = 0; i < batched.length; i += BY_GROUP_BATCH_MAX) {
    chunks.push(batched.slice(i, i + BY_GROUP_BATCH_MAX));
  }
  const out: Record<string, NodeSummary[]> = {};
  await Promise.all([
    ...singles.map(async (k) => {
      const res = await api.getGroupNodes(k === UNGROUPED ? null : k);
      out[k] = res.nodes;
      if (res.truncated) onTruncated?.();
    }),
    ...chunks.map(async (chunk) => {
      const res = await api.getGroupNodesBatch(chunk);
      if (!res.answered) throw new Error('batch answer without an echo');
      if (res.truncated) onTruncated?.();
      for (const k of chunk) out[k] = [];
      for (const n of res.nodes) {
        if (n.group_id && out[n.group_id]) out[n.group_id].push(n);
      }
    }),
  ]);
  return out;
}
