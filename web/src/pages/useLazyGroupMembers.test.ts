// SPDX-License-Identifier: AGPL-3.0-only
// @vitest-environment jsdom
import { renderHook, waitFor, act } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { NodeGroup, NodeSummary } from '../types/api';

// The inventory tree's lazy member cache. Its load-bearing property is *not* what it fetches but
// what it refuses to fetch twice: three effects (visible-and-open groups, the selected group's
// subtree, and the subtree a filter revealed) can all want the same group on the same render, and
// the in-flight set is the only thing standing between that and a duplicated request per group at
// fleet scale.
//
// `getGroupNodes` is mocked with a manually-resolved promise so the window where a fetch is
// in-flight — the exact window the guard exists for — can be held open and asserted on.

const getGroupNodes = vi.fn();
const getGroupNodesBatch = vi.fn();
vi.mock('../services/api', () => ({
  api: {
    getGroupNodes: (id: string | null) => getGroupNodes(id),
    getGroupNodesBatch: (ids: string[]) => getGroupNodesBatch(ids),
  },
}));

const group = (id: string, parent_id: string | null = null): NodeGroup =>
  ({ id, name: id, parent_id, group_type: 'generic', sort_order: 0 }) as unknown as NodeGroup;

const node = (id: string): NodeSummary => ({ id, name: id }) as unknown as NodeSummary;

/** A promise whose resolution this test controls, so "still in flight" is an observable state. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const OPTS = {
  groups: [group('g1'), group('g2')],
  // The folders the tree says are on screen and waiting (ADR-125). It used to be `collapsed: {}`
  // and the hook derived the set itself from "every folder with no collapsed ancestor" — which on
  // a real deployment meant all of them. Now the viewport decides, and a test says so outright.
  visibleGroupKeys: ['g1', 'g2'],
  ready: true,
  browsing: true,
  selectedGroupId: null as string | null,
  filterTerm: '',
};

describe('useLazyGroupMembers', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getGroupNodes.mockResolvedValue({ nodes: [], truncated: false });
    // ⚠️ The default batch answer ECHOES what it was asked (`answered`), because that echo is what
    // says "this core understood the question". A mock that omitted it would put every test on the
    // N-1 fallback path without saying so.
    getGroupNodesBatch.mockImplementation((ids: string[]) =>
      Promise.resolve({ nodes: [], truncated: false, answered: ids }),
    );
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('fetches nothing until the group skeleton is ready', async () => {
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    renderHook(() => useLazyGroupMembers({ ...OPTS, ready: false }));
    expect(getGroupNodes).not.toHaveBeenCalled();
  });

  it('fetches nothing in filter mode for a term that matches no group name', async () => {
    // The server-side search owns the tree here: every match it can find is already in its page.
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    renderHook(() => useLazyGroupMembers({ ...OPTS, browsing: false, filterTerm: 'zzz' }));
    expect(getGroupNodes).not.toHaveBeenCalled();
  });

  it("loads a name-matched group's whole subtree, even in filter mode", async () => {
    // The point of the whole feature: the search page matches node names/addresses and knows
    // nothing about groups, so a folder matched by name has to fetch its own contents.
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const groups = [group('g1'), group('g1a', 'g1'), group('g2')];
    const { result } = renderHook(() =>
      useLazyGroupMembers({ ...OPTS, groups, browsing: false, filterTerm: 'g1' }),
    );

    await waitFor(() => expect(result.current.loadedGroups.has('g1a')).toBe(true));
    // Both folders leave in ONE request (ADR-125) — hence reading the batch's argument rather than
    // a call per folder.
    const asked = [
      ...getGroupNodesBatch.mock.calls.flatMap((c) => c[0] as string[]),
      ...getGroupNodes.mock.calls.map((c) => c[0] as string),
    ];
    expect(asked).toContain('g1');
    expect(asked).toContain('g1a');
    // g2 did not match and is not under a match — browse mode is off, so nothing should have asked.
    expect(asked).not.toContain('g2');
  });

  it('reports the revealed set so the tree can place its loading rows', async () => {
    // Returned rather than re-derived by the page: the set that is fetched and the set the tree
    // draws placeholders for must be the same one.
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const groups = [group('g1'), group('g1a', 'g1'), group('g2')];
    const { result } = renderHook(() =>
      useLazyGroupMembers({ ...OPTS, groups, browsing: false, filterTerm: 'g1' }),
    );
    expect([...result.current.revealedGroups].sort()).toEqual(['g1', 'g1a']);
    expect(result.current.revealTruncated).toBe(false);
  });

  it('never fetches a group twice when the filter and the selection both want it', async () => {
    // The third effect joins the same race the in-flight set already guards.
    const d = deferred<{ nodes: NodeSummary[]; truncated: boolean }>();
    getGroupNodes.mockReturnValue(d.promise);

    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const props = { ...OPTS, groups: [group('g1')], browsing: false, filterTerm: 'g1' };
    const { rerender } = renderHook((p: typeof props) => useLazyGroupMembers(p), {
      initialProps: props,
    });
    await waitFor(() => expect(getGroupNodes).toHaveBeenCalled());

    rerender({ ...props, selectedGroupId: 'g1' });
    expect(getGroupNodes.mock.calls.filter((c) => c[0] === 'g1')).toHaveLength(1);

    await act(async () => {
      d.resolve({ nodes: [node('n1')], truncated: false });
    });
  });

  it('flattens every loaded group into one node list', async () => {
    getGroupNodes.mockImplementation((id: string | null) =>
      Promise.resolve({ nodes: [node(`${id ?? 'ungrouped'}-a`)], truncated: false }),
    );
    // 🚨 The batch answers with ONE flat list for several folders, so the hook has to split it by
    // `group_id` — which means the fixture has to set it. A node with no `group_id` would be
    // dropped, and the folder would look loaded but empty.
    getGroupNodesBatch.mockImplementation((ids: string[]) =>
      Promise.resolve({
        nodes: ids.map((id) => ({ ...node(`${id}-a`), group_id: id })),
        truncated: false,
        answered: ids,
      }),
    );
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result } = renderHook(() => useLazyGroupMembers(OPTS));

    await waitFor(() => expect(result.current.nodes.length).toBeGreaterThan(0));
    const ids = result.current.nodes.map((n) => n.id).sort();
    expect(ids).toContain('g1-a');
    expect(ids).toContain('g2-a');
    // Each group is reported as loaded, which is what suppresses the tree's placeholder row.
    expect(result.current.loadedGroups.has('g1')).toBe(true);
    expect(result.current.loadedGroups.has('g2')).toBe(true);
  });

  it('never fetches the same group twice while its first fetch is still in flight', async () => {
    // The race this guards: the browse effect and the selected-subtree effect both want g1, and
    // neither has seen a result yet, so `loadedGroups` cannot tell them apart — only the
    // in-flight set can.
    const d = deferred<{ nodes: NodeSummary[]; truncated: boolean }>();
    getGroupNodes.mockReturnValue(d.promise);

    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { rerender } = renderHook((props: typeof OPTS) => useLazyGroupMembers(props), {
      initialProps: { ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'] },
    });
    await waitFor(() => expect(getGroupNodes).toHaveBeenCalled());
    const afterFirst = getGroupNodes.mock.calls.length;

    // Select the same group: its subtree is {g1}, which the browse effect is already fetching.
    rerender({ ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'], selectedGroupId: 'g1' });
    expect(getGroupNodes.mock.calls.filter((c) => c[0] === 'g1')).toHaveLength(
      afterFirst === 0 ? 0 : 1,
    );

    await act(async () => {
      d.resolve({ nodes: [node('n1')], truncated: false });
    });
  });

  it('does not re-fetch a group it has already loaded', async () => {
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result, rerender } = renderHook((props: typeof OPTS) => useLazyGroupMembers(props), {
      initialProps: { ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'] },
    });
    await waitFor(() => expect(result.current.loadedGroups.has('g1')).toBe(true));
    const calls = getGroupNodes.mock.calls.filter((c) => c[0] === 'g1').length;

    rerender({ ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'], selectedGroupId: 'g1' });
    await waitFor(() => expect(result.current.loadedGroups.has('g1')).toBe(true));
    expect(getGroupNodes.mock.calls.filter((c) => c[0] === 'g1')).toHaveLength(calls);
  });

  it('reports truncation so the page can say the list is capped', async () => {
    getGroupNodes.mockResolvedValue({ nodes: [node('n1')], truncated: true });
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result } = renderHook(() => useLazyGroupMembers(OPTS));
    await waitFor(() => expect(result.current.anyTruncated).toBe(true));
  });

  it('leaves a failed group unloaded so opening it again retries', async () => {
    // A transient 500 must not poison the cache: marking it loaded would show an empty group
    // forever, which reads as "this group has no nodes".
    getGroupNodes.mockRejectedValue(new Error('boom'));
    getGroupNodesBatch.mockRejectedValue(new Error('boom'));
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result } = renderHook(() => useLazyGroupMembers(OPTS));

    await waitFor(() => expect(getGroupNodes).toHaveBeenCalled());
    expect(result.current.loadedGroups.has('g1')).toBe(false);
    expect(result.current.nodes).toEqual([]);
  });

  it('stops after one attempt — a failed group is not retried on every render', async () => {
    // 🚨 The half the test above cannot see, and the reason ADR-125 exists. `toHaveBeenCalled()`
    // means "at least once" and `waitFor` returns on the first call, so an **unbounded retry loop
    // satisfies every assertion up there**. The loop was real: `.catch` left the key in neither
    // the loaded nor the in-flight set, and `.finally` published a fresh `loadingGroups` Set,
    // which changed `loadMissing`'s identity, which re-ran all three effects, which fetched the
    // key again — at whatever speed the server returns failures. So this one COUNTS.
    getGroupNodes.mockRejectedValue(new Error('boom'));
    getGroupNodesBatch.mockRejectedValue(new Error('boom'));
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    renderHook(() => useLazyGroupMembers({ ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'] }));

    await waitFor(() => expect(getGroupNodes).toHaveBeenCalled());
    // Let every queued microtask and re-render settle. A loop runs straight through this.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    });
    expect(getGroupNodes.mock.calls.filter((c) => c[0] === 'g1')).toHaveLength(1);
    // The bounded retry (ADR-125 Inc.2) waits seconds before asking again; nothing here may.
  });

  describe('the bounded automatic retry (ADR-125 Inc.2)', () => {
    // The case it exists for: an upgrade restarts core, the folders on screen fail while it is down,
    // and before this they stayed "Could not load this folder's nodes" until a browser reload.
    const ONE = { ...OPTS, groups: [group('g1'), group('g2')], visibleGroupKeys: ['g1'] };
    const callsFor = (key: string) => getGroupNodes.mock.calls.filter((c) => c[0] === key).length;
    /** Run the timers forward and let every answer and re-render settle. */
    const advance = (ms: number) =>
      act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
      });
    /** `g1` (and any key in `failing`) answers with the given sequence; the ungrouped bucket loads. */
    const answer = (byKey: Record<string, Array<'fail' | 'ok'>>) => {
      const seen: Record<string, number> = {};
      getGroupNodes.mockImplementation((id: string | null) => {
        const key = id ?? '';
        const plan = byKey[key];
        if (!plan) return Promise.resolve({ nodes: [], truncated: false });
        const i = seen[key] ?? 0;
        seen[key] = i + 1;
        const step = plan[Math.min(i, plan.length - 1)];
        return step === 'ok'
          ? Promise.resolve({ nodes: [node(`${key}-n`)], truncated: false })
          : Promise.reject(new Error('core is restarting'));
      });
    };

    beforeEach(() => {
      vi.useFakeTimers();
    });
    afterEach(() => {
      vi.useRealTimers();
    });

    it('asks a failed folder again after the first wait, and shows it once it answers', async () => {
      answer({ g1: ['fail', 'ok'] });
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(ONE));
      await advance(0);
      expect(callsFor('g1')).toBe(1);
      expect(result.current.failedGroups.has('g1')).toBe(true);

      await advance(4_999);
      expect(callsFor('g1')).toBe(1);
      await advance(1);
      expect(callsFor('g1')).toBe(2);
      expect(result.current.loadedGroups.has('g1')).toBe(true);
      expect(result.current.failedGroups.has('g1')).toBe(false);
    });

    it('🚨 stops after four retries — a folder that stays broken is not asked for ever', async () => {
      // The loop ADR-125 decision 2 closed must stay closed: the retry empties the failed set
      // itself, so a count that restarted on "empty" would ask every 5 seconds without end.
      answer({ g1: ['fail'] });
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(ONE));
      await advance(0);
      for (const wait of [5_000, 15_000, 45_000, 90_000]) await advance(wait);
      expect(callsFor('g1')).toBe(5);

      await advance(10 * 60_000);
      expect(callsFor('g1')).toBe(5);
      // The operator's Retry is what is left, as before.
      expect(result.current.failedGroups.has('g1')).toBe(true);
    });

    it('starts the count over once the retried folders have loaded', async () => {
      answer({ g1: ['fail', 'fail', 'ok'], g2: ['fail'] });
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result, rerender } = renderHook((p: typeof ONE) => useLazyGroupMembers(p), {
        initialProps: ONE,
      });
      await advance(0);
      await advance(5_000);
      await advance(15_000);
      expect(result.current.loadedGroups.has('g1')).toBe(true);

      // A new outage, later: it gets the first wait again, not the third.
      rerender({ ...ONE, visibleGroupKeys: ['g1', 'g2'] });
      await advance(0);
      expect(callsFor('g2')).toBe(1);
      await advance(5_000);
      expect(callsFor('g2')).toBe(2);
    });

    it('starts the count over when a folder that failed left the screen before the retry', async () => {
      // `g1` fails and scrolls away; the retry clears it without asking, so it can never load.
      // Counted as outstanding, it held the count at 1 and its next failure waited 15 s, not 5.
      answer({ g1: ['fail'] });
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const AWAY = { ...ONE, visibleGroupKeys: [] as string[] };
      const { rerender } = renderHook((p: typeof ONE) => useLazyGroupMembers(p), {
        initialProps: ONE,
      });
      await advance(0);
      expect(callsFor('g1')).toBe(1);

      rerender(AWAY);
      await advance(5_000);
      expect(callsFor('g1')).toBe(1);

      rerender(ONE);
      await advance(0);
      expect(callsFor('g1')).toBe(2);
      await advance(5_000);
      expect(callsFor('g1')).toBe(3);
    });

    it('a folder failing during the wait joins the retry instead of putting it off', async () => {
      // An operator scrolling during an outage makes a new folder fail every few seconds; a timer
      // re-armed on each one never fired.
      answer({ g1: ['fail'], g2: ['fail'] });
      const askedFor = (key: string) =>
        callsFor(key) +
        getGroupNodesBatch.mock.calls.filter((c) => (c[0] as string[]).includes(key)).length;
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { rerender } = renderHook((p: typeof ONE) => useLazyGroupMembers(p), {
        initialProps: ONE,
      });
      await advance(0);
      await advance(3_000);
      rerender({ ...ONE, visibleGroupKeys: ['g1', 'g2'] });
      await advance(0);
      expect(askedFor('g2')).toBe(1);

      await advance(2_000);
      expect(askedFor('g1')).toBe(2);
      expect(askedFor('g2')).toBe(2);
    });

    it('asks a failed folder again at once when the live stream reconnects', async () => {
      answer({ g1: ['fail', 'ok'] });
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(ONE));
      await advance(0);
      expect(callsFor('g1')).toBe(1);

      act(() => result.current.refresh());
      await advance(0);
      expect(callsFor('g1')).toBe(2);
      expect(result.current.loadedGroups.has('g1')).toBe(true);
    });

    it('asks nothing once the screen is gone', async () => {
      answer({ g1: ['fail'] });
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { unmount } = renderHook(() => useLazyGroupMembers(ONE));
      await advance(0);
      unmount();
      await advance(10 * 60_000);
      expect(callsFor('g1')).toBe(1);
    });
  });

  it('a whole screenful of folders leaves in one request', async () => {
    // The point of the batch form (ADR-125): twenty folders on screen is one round trip, not
    // twenty — and, crucially, ONE run of the server's five-read row builder rather than twenty.
    const many = Array.from({ length: 20 }, (_, i) => group(`g${i}`));

    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result } = renderHook(() =>
      useLazyGroupMembers({ ...OPTS, groups: many, visibleGroupKeys: many.map((g) => g.id) }),
    );

    await waitFor(() => expect(result.current.loadedGroups.has('g19')).toBe(true));
    expect(getGroupNodesBatch.mock.calls).toHaveLength(1);
    expect(getGroupNodesBatch.mock.calls[0][0]).toHaveLength(20);
    // ⚠️ The ungrouped bucket goes on its own, always: the batch matches `group_id = ANY(...)`
    // and SQL NULL is not a value ANY can match.
    expect(getGroupNodes.mock.calls).toEqual([[null]]);
  });

  it('falls back to one folder at a time against a core that does not know the batch form', async () => {
    // 🚨 **The N-1 trap this exists for.** An older core ignores the unknown `groups=`, finds no
    // `group=` either, and answers with the UNGROUPED bucket — a perfectly ordinary 200. Believing
    // it would file every ungrouped node under all thirty folders the tree asked about. The absent
    // `answered` echo is the only thing that distinguishes the two.
    getGroupNodesBatch.mockResolvedValue({ nodes: [node('stray')], truncated: false });
    const many = Array.from({ length: 20 }, (_, i) => group(`g${i}`));

    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result } = renderHook(() =>
      useLazyGroupMembers({ ...OPTS, groups: many, visibleGroupKeys: many.map((g) => g.id) }),
    );

    await waitFor(() => expect(result.current.loadedGroups.has('g19')).toBe(true));
    // The batch was tried once and never again.
    expect(getGroupNodesBatch.mock.calls).toHaveLength(1);
    // Every folder then went out singly — the shape that works against any core.
    const singly = getGroupNodes.mock.calls.map((c) => c[0] as string | null);
    for (const g of many) expect(singly).toContain(g.id);
    expect(singly).toContain(null);
    // 🚨 And the stray row from the misread answer is nowhere: no folder was given contents it
    // never had.
    expect(result.current.nodes.map((n) => n.id)).not.toContain('stray');
  });

  it('🚨 stops asking for a folder the echo does not claim to cover', async () => {
    // The loop this whole change began with, arriving through the door its own fix opened. A folder
    // named in the request but absent from `answered` is in neither the loaded set nor the failed
    // one — so the effects queue it again on the very next render, and again, at the speed the
    // server answers. Found by the browser suite (its generated mock echoes a set unrelated to the
    // request): 179 requests and climbing.
    getGroupNodesBatch.mockResolvedValue({
      nodes: [],
      truncated: false,
      answered: ['someone-else'], // a real echo, covering none of what was asked
    });
    const many = Array.from({ length: 5 }, (_, i) => group(`g${i}`));

    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result } = renderHook(() =>
      useLazyGroupMembers({ ...OPTS, groups: many, visibleGroupKeys: many.map((g) => g.id) }),
    );

    await waitFor(() => expect(getGroupNodesBatch).toHaveBeenCalled());
    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    });
    // Tried once, then left alone — the operator gets a failed row with a retry, not a spinner
    // over a request storm.
    expect(getGroupNodesBatch.mock.calls).toHaveLength(1);
    for (const g of many) expect(result.current.failedGroups.has(g.id)).toBe(true);
    expect(result.current.loadedGroups.has('g0')).toBe(false);
  });

  it('never has more than the concurrency budget in flight, and frees one slot per answer', async () => {
    // 🚨 The browser used to enforce this for us and quietly stopped (ADR-125): over HTTP/1.1 it
    // opens at most 6 connections per origin, so a burst reached the server 6 at a time by
    // accident. ADR-044 made TLS — and so HTTP/2 multiplexing — the default, and the accident went
    // away.
    //
    // ⚠️ Measured on the FALLBACK path, because that is the only one that still sends a request per
    // folder — which is exactly the path an N-1 core puts a modern WebUI on, and therefore the one
    // where the budget still has work to do.
    getGroupNodesBatch.mockResolvedValue({ nodes: [], truncated: false }); // no echo ⇒ fall back
    const pending: Array<{ resolve: (v: { nodes: NodeSummary[]; truncated: boolean }) => void }> =
      [];
    getGroupNodes.mockImplementation(() => {
      const d = deferred<{ nodes: NodeSummary[]; truncated: boolean }>();
      pending.push(d);
      return d.promise;
    });
    const many = Array.from({ length: 20 }, (_, i) => group(`g${i}`));

    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    renderHook(() =>
      useLazyGroupMembers({
        ...OPTS,
        groups: many,
        // A tall enough window that every folder is on screen at once — the burst this bounds.
        visibleGroupKeys: many.map((g) => g.id),
      }),
    );

    await waitFor(() => expect(getGroupNodes).toHaveBeenCalled());
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
    // 21 keys want fetching (20 folders + the ungrouped bucket). Six of them may.
    expect(getGroupNodes.mock.calls).toHaveLength(6);

    await act(async () => {
      pending[0].resolve({ nodes: [], truncated: false });
    });
    expect(getGroupNodes.mock.calls).toHaveLength(7);

    // Drain, so no unsettled promise outlives the test.
    await act(async () => {
      for (const d of pending) d.resolve({ nodes: [], truncated: false });
    });
  });

  it('an answer asked for BEFORE invalidate is not adopted after it', async () => {
    // The window the next test never opens: it invalidates after every fetch has settled. Here a
    // node is moved out of g1 while g1 is still loading, and g1's pre-move answer lands last.
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const one = { ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'] };
    const first = deferred<{ nodes: NodeSummary[]; truncated: boolean }>();
    const second = deferred<{ nodes: NodeSummary[]; truncated: boolean }>();
    const ungrouped = { nodes: [], truncated: false };
    const g1Answers = [first, second];
    getGroupNodes.mockImplementation((id: string | null) =>
      id === null ? Promise.resolve(ungrouped) : g1Answers.shift()!.promise,
    );

    const { result } = renderHook(() => useLazyGroupMembers(one));
    await waitFor(() => expect(getGroupNodes).toHaveBeenCalledWith('g1'));

    await act(async () => {
      result.current.invalidate(); // the write happened; g1 is still in flight
    });
    // It is asked again — `enqueue` used to refuse, because the key was still in `inflight`.
    await waitFor(() =>
      expect(getGroupNodes.mock.calls.filter(([id]) => id === 'g1')).toHaveLength(2),
    );

    await act(async () => {
      first.resolve({ nodes: [node('moved-away')], truncated: false }); // the pre-move answer
    });
    expect(result.current.nodes.map((n) => n.id)).not.toContain('moved-away');
    expect(result.current.loadedGroups.has('g1')).toBe(false);

    await act(async () => {
      second.resolve({ nodes: [node('still-here')], truncated: false });
    });
    await waitFor(() => expect(result.current.loadedGroups.has('g1')).toBe(true));
    expect(result.current.nodes.map((n) => n.id)).toEqual(['still-here']);
  });

  describe('refresh — the re-read a missed-frames resync asks for (ADR-133 増分 7 決定 4)', () => {
    type Answer = { nodes: NodeSummary[]; truncated: boolean };
    /** One folder, loaded once with `before`; every later ask of it is handed back to the test. */
    async function loadedOnce(before: NodeSummary[]) {
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const one = { ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'] };
      const later: ReturnType<typeof deferred<Answer>>[] = [];
      let asked = 0;
      getGroupNodes.mockImplementation((id: string | null) => {
        if (id === null) return Promise.resolve({ nodes: [], truncated: false });
        asked += 1;
        if (asked === 1) return Promise.resolve({ nodes: before, truncated: false });
        const d = deferred<Answer>();
        later.push(d);
        return d.promise;
      });
      const hook = renderHook(() => useLazyGroupMembers(one));
      await waitFor(() => expect(hook.result.current.loadedGroups.has('g1')).toBe(true));
      return { ...hook, later, asks: () => asked };
    }

    it('keeps the rows on screen while the re-read is in flight, and swaps them when it lands', async () => {
      // 🚨 The defect: the resync went through `invalidate`, which empties the cache first — every
      // row vanished for a round trip, and a key pressed in that window was dropped.
      const { result, later, asks } = await loadedOnce([node('n1')]);
      await act(async () => {
        result.current.refresh();
      });
      await waitFor(() => expect(asks()).toBe(2));
      expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']);
      expect(result.current.loadedGroups.has('g1')).toBe(true);

      await act(async () => {
        later[0].resolve({ nodes: [node('n1'), node('n2')], truncated: false });
      });
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['n1', 'n2']));
    });

    it('a failed re-read keeps the rows it had, and does not mark the folder failed', async () => {
      // The folder works — one read of it failed. Drawing the failed row would hide its members.
      const { result, later } = await loadedOnce([node('n1')]);
      await act(async () => {
        result.current.refresh();
      });
      await waitFor(() => expect(later).toHaveLength(1));
      await act(async () => {
        later[0].reject(new Error('503'));
      });
      // Settled: a fresh ask would be the proof it was queued again, and none comes.
      await act(async () => {
        await new Promise((r) => setTimeout(r, 20));
      });
      expect(result.current.failedGroups.has('g1')).toBe(false);
      expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']);
    });

    it('a FIRST load that failed still becomes a failed row — only a re-read is spared', async () => {
      // The other direction: without it, "never mark failed" would pass this suite too.
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const one = { ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'] };
      getGroupNodes.mockImplementation((id: string | null) =>
        id === null ? Promise.resolve({ nodes: [], truncated: false }) : Promise.reject(new Error('503')),
      );
      const { result } = renderHook(() => useLazyGroupMembers(one));
      await waitFor(() => expect(result.current.failedGroups.has('g1')).toBe(true));
    });

    it('an answer asked for BEFORE the refresh is not adopted, and a first load in flight is asked again', async () => {
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const one = { ...OPTS, groups: [group('g1')], visibleGroupKeys: ['g1'] };
      const answers: ReturnType<typeof deferred<Answer>>[] = [];
      getGroupNodes.mockImplementation((id: string | null) => {
        if (id === null) return Promise.resolve({ nodes: [], truncated: false });
        const d = deferred<Answer>();
        answers.push(d);
        return d.promise;
      });
      const { result } = renderHook(() => useLazyGroupMembers(one));
      await waitFor(() => expect(answers).toHaveLength(1)); // g1's first load, still in flight

      await act(async () => {
        result.current.refresh();
      });
      // Asked again — otherwise it would sit in `loadingGroups` with nothing on its way, forever.
      await waitFor(() => expect(answers).toHaveLength(2));

      await act(async () => {
        answers[0].resolve({ nodes: [node('before-the-gap')], truncated: false });
      });
      expect(result.current.nodes.map((n) => n.id)).not.toContain('before-the-gap');

      await act(async () => {
        answers[1].resolve({ nodes: [node('after-the-gap')], truncated: false });
      });
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['after-the-gap']));
    });
  });

  it('invalidate drops the cache so open groups fetch again', async () => {
    // Called after any write that can change membership — without it the tree would keep showing
    // the pre-edit members until the page is reloaded.
    const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
    const { result } = renderHook(() => useLazyGroupMembers(OPTS));
    await waitFor(() => expect(result.current.loadedGroups.size).toBeGreaterThan(0));
    const before = getGroupNodes.mock.calls.length;

    await act(async () => {
      result.current.invalidate();
    });
    await waitFor(() => expect(getGroupNodes.mock.calls.length).toBeGreaterThan(before));
  });

  describe('reconcile — someone else changed the inventory (ADR-019 増分 2)', () => {
    const member = (id: string, group_id: string | null) =>
      ({ id, name: id, group_id }) as unknown as NodeSummary;

    it('swaps every loaded folder together, so a moved node is never in two folders or none', async () => {
      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({ nodes: [member('n1', 'g1')], truncated: false, answered: ids }),
      );
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']));

      // n1 moved from g1 to g2. Hold both answers so the in-between states can be looked at.
      const batch = deferred<{ nodes: NodeSummary[]; truncated: boolean; answered: string[] }>();
      const ungrouped = deferred<{ nodes: NodeSummary[]; truncated: boolean }>();
      getGroupNodesBatch.mockImplementation(() => batch.promise);
      getGroupNodes.mockImplementation(() => ungrouped.promise);
      act(() => result.current.reconcile());

      // Nothing leaves the screen while it is asked again.
      expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']);
      await act(async () => {
        batch.resolve({ nodes: [member('n1', 'g2')], truncated: false, answered: ['g1', 'g2'] });
      });
      // One answer in, one still out: the swap waits.
      expect(result.current.nodes.map((n) => n.group_id)).toEqual(['g1']);
      await act(async () => {
        ungrouped.resolve({ nodes: [], truncated: false });
      });
      await waitFor(() => expect(result.current.nodes.map((n) => n.group_id)).toEqual(['g2']));
      expect(result.current.nodes).toHaveLength(1);
    });

    it('a failure keeps what is on screen', async () => {
      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({ nodes: [member('n1', 'g1')], truncated: false, answered: ids }),
      );
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']));

      getGroupNodesBatch.mockRejectedValue(new Error('503'));
      await act(async () => {
        result.current.reconcile();
      });
      await new Promise((r) => setTimeout(r, 20));
      expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']);
      expect(result.current.failedGroups.size).toBe(0);
    });

    it('an invalidate after it has the last word (this tab wrote)', async () => {
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.loadedGroups.size).toBeGreaterThan(0));

      const late = deferred<{ nodes: NodeSummary[]; truncated: boolean; answered: string[] }>();
      getGroupNodesBatch.mockImplementationOnce(() => late.promise);
      act(() => result.current.reconcile());
      await act(async () => {
        result.current.invalidate();
      });
      await act(async () => {
        late.resolve({ nodes: [member('stale', 'g1')], truncated: false, answered: ['g1', 'g2'] });
      });
      await new Promise((r) => setTimeout(r, 20));
      expect(result.current.nodes.map((n) => n.id)).not.toContain('stale');
    });
  });

  describe('rereadAfterWrite — this tab wrote (ADR-203)', () => {
    const member = (id: string, group_id: string | null) =>
      ({ id, name: id, group_id }) as unknown as NodeSummary;

    it('keeps every loaded row on screen while it asks again, then swaps them together', async () => {
      // 🚨 THE REGRESSION. The write path used `invalidate`, which emptied every loaded folder for a
      // round trip; the tree got shorter than its scroll offset and the browser clamped it.
      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({ nodes: [member('n1', 'g1')], truncated: false, answered: ids }),
      );
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']));

      const batch = deferred<{ nodes: NodeSummary[]; truncated: boolean; answered: string[] }>();
      getGroupNodesBatch.mockImplementation(() => batch.promise);
      act(() => result.current.rereadAfterWrite());

      expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']);
      expect(result.current.loadedGroups.has('g1')).toBe(true);
      await act(async () => {
        batch.resolve({ nodes: [member('n1', 'g2')], truncated: false, answered: ['g1', 'g2'] });
      });
      await waitFor(() => expect(result.current.nodes.map((n) => n.group_id)).toEqual(['g2']));
    });

    it('a failed re-read falls back to emptying the cache — the pre-write rows do not stay', async () => {
      // The accept side of the difference from `reconcile`: after the operator's own write, the old
      // membership on screen would read as the answer to what they just did.
      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({ nodes: [member('n1', 'g1')], truncated: false, answered: ids }),
      );
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']));

      const failing = deferred<{ nodes: NodeSummary[]; truncated: boolean; answered: string[] }>();
      getGroupNodesBatch.mockImplementationOnce(() => failing.promise);
      getGroupNodesBatch.mockImplementation(() => new Promise(() => undefined));
      act(() => result.current.rereadAfterWrite());
      await act(async () => {
        failing.reject(new Error('503'));
      });
      await waitFor(() => expect(result.current.loadedGroups.has('g1')).toBe(false));
      expect(result.current.nodes).toEqual([]);
    });

    it('a reconcile that supersedes the write\'s own swap and then fails still empties the cache', async () => {
      // The config-change push for this tab's own write starts a `reconcile` right behind it. That
      // one wins the token; when it failed, its "keep what is there" left the pre-write membership.
      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({ nodes: [member('n1', 'g1')], truncated: false, answered: ids }),
      );
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']));

      const own = deferred<{ nodes: NodeSummary[]; truncated: boolean; answered: string[] }>();
      const pushed = deferred<{ nodes: NodeSummary[]; truncated: boolean; answered: string[] }>();
      getGroupNodesBatch.mockImplementationOnce(() => own.promise);
      getGroupNodesBatch.mockImplementationOnce(() => pushed.promise);
      getGroupNodesBatch.mockImplementation(() => new Promise(() => undefined));
      act(() => result.current.rereadAfterWrite());
      act(() => result.current.reconcile());
      await act(async () => {
        pushed.reject(new Error('503'));
      });
      await waitFor(() => expect(result.current.loadedGroups.has('g1')).toBe(false));
      expect(result.current.nodes).toEqual([]);
    });

    it('a re-read that comes back capped says so', async () => {
      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({ nodes: [member('n1', 'g1')], truncated: false, answered: ids }),
      );
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.nodes.map((n) => n.id)).toEqual(['n1']));
      expect(result.current.anyTruncated).toBe(false);

      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({ nodes: [member('n1', 'g1')], truncated: true, answered: ids }),
      );
      await act(async () => {
        result.current.rereadAfterWrite();
      });
      await waitFor(() => expect(result.current.anyTruncated).toBe(true));
    });

    it('a folder that failed is asked again — the write may have fixed it', async () => {
      getGroupNodesBatch.mockRejectedValueOnce(new Error('503'));
      const { useLazyGroupMembers } = await import('./useLazyGroupMembers');
      const { result } = renderHook(() => useLazyGroupMembers(OPTS));
      await waitFor(() => expect(result.current.failedGroups.size).toBeGreaterThan(0));
      const before = getGroupNodesBatch.mock.calls.length;

      await act(async () => {
        result.current.rereadAfterWrite();
      });
      await waitFor(() => expect(result.current.failedGroups.size).toBe(0));
      await waitFor(() => expect(getGroupNodesBatch.mock.calls.length).toBeGreaterThan(before));
    });
  });

  describe('readMembersTogether', () => {
    it('sends the ungrouped bucket alone and the folders in one batch', async () => {
      getGroupNodesBatch.mockImplementation((ids: string[]) =>
        Promise.resolve({
          nodes: [{ id: 'a', group_id: 'g1' }, { id: 'b', group_id: 'g2' }],
          truncated: false,
          answered: ids,
        }),
      );
      getGroupNodes.mockResolvedValue({ nodes: [{ id: 'u', group_id: null }], truncated: false });
      const { readMembersTogether } = await import('./useLazyGroupMembers');
      const { UNGROUPED } = await import('../lib/nodeTree');
      const out = await readMembersTogether([UNGROUPED, 'g1', 'g2'], true);
      expect(getGroupNodes).toHaveBeenCalledWith(null);
      expect(getGroupNodesBatch).toHaveBeenCalledWith(['g1', 'g2']);
      expect(Object.fromEntries(Object.entries(out).map(([k, v]) => [k, v.map((n) => n.id)]))).toEqual({
        [UNGROUPED]: ['u'],
        g1: ['a'],
        g2: ['b'],
      });
    });

    it('a folder the echo does not claim is gone — it comes back empty', async () => {
      getGroupNodesBatch.mockResolvedValue({ nodes: [], truncated: false, answered: ['g1'] });
      const { readMembersTogether } = await import('./useLazyGroupMembers');
      expect(await readMembersTogether(['g1', 'deleted'], true)).toEqual({ g1: [], deleted: [] });
    });

    it('rejects an answer with no echo — an older core answering a different question', async () => {
      getGroupNodesBatch.mockResolvedValue({ nodes: [], truncated: false });
      const { readMembersTogether } = await import('./useLazyGroupMembers');
      await expect(readMembersTogether(['g1'], true)).rejects.toThrow();
    });
  });
});
