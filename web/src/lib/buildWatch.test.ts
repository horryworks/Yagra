// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it, vi } from 'vitest';
import { buildIdFromHtml, createBuildWatch, MIN_CHECK_GAP_MS } from './buildWatch';

const page = (js: string, css = 'index-c1.css') => `<!doctype html><html><head>
  <link rel="icon" href="/favicon.svg" />
  <script type="module" crossorigin src="/assets/${js}"></script>
  <link rel="stylesheet" crossorigin href="/assets/${css}">
</head><body><div id="root"></div></body></html>`;

describe('buildIdFromHtml', () => {
  it('names the hashed assets and nothing else', () => {
    expect(buildIdFromHtml(page('index-a1.js'))).toBe('/assets/index-a1.js /assets/index-c1.css');
  });

  it('tells apart two builds that differ only in the stylesheet', () => {
    expect(buildIdFromHtml(page('index-a1.js', 'index-c2.css'))).not.toBe(
      buildIdFromHtml(page('index-a1.js')),
    );
  });

  it('does not depend on the order of the tags', () => {
    const a = '<script src="/assets/a.js"></script><link href="/assets/b.css">';
    const b = '<link href="/assets/b.css"><script src="/assets/a.js"></script>';
    expect(buildIdFromHtml(a)).toBe(buildIdFromHtml(b));
  });

  it('cannot tell from a page that lists none', () => {
    expect(buildIdFromHtml('<script type="module" src="/src/main.tsx"></script>')).toBeNull();
    expect(buildIdFromHtml('<h1>502 Bad Gateway</h1>')).toBeNull();
  });
});

describe('createBuildWatch', () => {
  it('reports a different build, tells its subscribers once, and forgets it on a rollback', async () => {
    let served: string | null = 'A';
    const watch = createBuildWatch('A', () => Promise.resolve(served));
    const heard = vi.fn();
    watch.subscribe(heard);

    await watch.check(true);
    expect(watch.newer()).toBeNull();
    served = 'B';
    await watch.check(true);
    await watch.check(true);
    expect(watch.newer()).toBe('B');
    expect(heard).toHaveBeenCalledTimes(1);
    served = 'A';
    await watch.check(true);
    expect(watch.newer()).toBeNull();
  });

  it('keeps what it knew when the server does not answer', async () => {
    let served: string | null = 'B';
    const watch = createBuildWatch('A', () => Promise.resolve(served));
    await watch.check(true);
    served = null;
    expect(await watch.check(true)).toBeNull();
    expect(watch.newer()).toBe('B');
  });

  it('asks at most once per gap unless forced', async () => {
    let now = 0;
    const read = vi.fn().mockResolvedValue('A');
    const watch = createBuildWatch('A', read, () => now);
    await watch.check();
    await watch.check();
    expect(read).toHaveBeenCalledTimes(1);
    await watch.check(true);
    expect(read).toHaveBeenCalledTimes(2);
    now += MIN_CHECK_GAP_MS;
    await watch.check();
    expect(read).toHaveBeenCalledTimes(3);
  });

  it('asks nothing when it does not know its own build', async () => {
    const read = vi.fn().mockResolvedValue('B');
    const watch = createBuildWatch(null, read);
    await watch.check(true);
    expect(read).not.toHaveBeenCalled();
    expect(watch.newer()).toBeNull();
  });
});
