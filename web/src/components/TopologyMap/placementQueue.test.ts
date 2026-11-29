// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { MapLevel } from '../../types/api';
import { placementFrom } from './placement';
import { createPlacementQueue, pendingSettled } from './placementQueue';

/** A level carrying only the placement the predicate reads. */
const levelWith = (rows: { box_id: string; x: number; y: number }[]) => ({ placement: rows }) as unknown as MapLevel;

describe('pendingSettled', () => {
  const sent = placementFrom([{ box_id: 'node:a', x: 24, y: 48 }]);
  it('gives way when the level reads back what was sent', () => {
    expect(pendingSettled(sent, levelWith([{ box_id: 'node:a', x: 24, y: 48 }]), undefined)).toBe(true);
  });
  it('holds while nothing was accepted and the level still says otherwise', () => {
    expect(pendingSettled(sent, levelWith([]), undefined)).toBe(false);
  });
  it('gives way on the first level read after the save was accepted, whatever it says', () => {
    const atAck = levelWith([]);
    expect(pendingSettled(sent, atAck, atAck)).toBe(false);
    expect(pendingSettled(sent, levelWith([{ box_id: 'node:a', x: 0, y: 0 }]), atAck)).toBe(true);
  });
  it('has nothing to settle with no pending placement or no level', () => {
    expect(pendingSettled(null, levelWith([]), undefined)).toBe(false);
    expect(pendingSettled(sent, null, null)).toBe(false);
  });
});

/** A request the test settles by hand. */
function deferred() {
  let resolve!: () => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

describe('placement queue', () => {
  it('sends one save at a time and only the newest of those that waited', async () => {
    const q = createPlacementQueue();
    const sent: string[] = [];
    const first = deferred();
    const last = deferred();
    q.send(() => (sent.push('a'), first.promise), () => {});
    q.send(() => (sent.push('b'), Promise.resolve()), () => {});
    q.send(() => (sent.push('c'), last.promise), () => {});
    expect(sent).toEqual(['a']);
    first.resolve();
    await flush();
    expect(sent).toEqual(['a', 'c']);
    last.resolve();
    await flush();
    q.send(() => (sent.push('d'), Promise.resolve()), () => {});
    expect(sent).toEqual(['a', 'c', 'd']);
  });

  it('reports a failure only when no newer save is waiting to replace it', async () => {
    const q = createPlacementQueue();
    const failed: string[] = [];
    const first = deferred();
    q.send(() => first.promise, () => failed.push('a'));
    q.send(() => Promise.reject(new Error('no')), () => failed.push('b'));
    first.reject(new Error('no'));
    await flush();
    await flush();
    expect(failed).toEqual(['b']);
  });
});
