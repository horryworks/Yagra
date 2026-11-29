// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { createPlacementQueue } from './placementQueue';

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
