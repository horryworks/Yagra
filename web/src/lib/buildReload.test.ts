// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it, vi } from 'vitest';
import {
  claimReload,
  createAutoReload,
  isUnattendedBoard,
  reloadOnRequest,
  UNATTENDED_AFTER_MS,
  type ReloadDeps,
} from './buildReload';
import { createBuildWatch } from './buildWatch';
import { addReloadGuard, holdReload } from './reloadHold';

function memoryStorage(): Storage {
  const m = new Map<string, string>();
  return {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => void m.set(k, v),
  } as unknown as Storage;
}

/** A tab running `running` in front of a server serving `server.build`. */
async function tab(
  running: string,
  server: { build: string | null },
  storage: Storage | undefined,
  over: Partial<ReloadDeps> = {},
) {
  const watch = createBuildWatch(running, () => Promise.resolve(server.build));
  await watch.check(true);
  const reload = vi.fn();
  const auto = createAutoReload({
    watch,
    coreAnswers: () => Promise.resolve(true),
    released: () => Promise.resolve(true),
    dialogOpen: () => false,
    watchTouch: () => () => false,
    storage: () => storage,
    reload,
    ...over,
  });
  return { auto, reload };
}

describe('createAutoReload', () => {
  it('reloads for a newer build, and not for the same one', async () => {
    const newer = await tab('A', { build: 'B' }, memoryStorage());
    await newer.auto();
    expect(newer.reload).toHaveBeenCalledTimes(1);
    const same = await tab('A', { build: 'A' }, memoryStorage());
    await same.auto();
    expect(same.reload).not.toHaveBeenCalled();
  });

  it('stops when two builds are served in turn', async () => {
    const storage = memoryStorage();
    let reloads = 0;
    for (const [running, build] of [['A', 'B'], ['B', 'A'], ['A', 'B'], ['B', 'A']]) {
      const t = await tab(running, { build }, storage);
      await t.auto();
      reloads += t.reload.mock.calls.length;
    }
    expect(reloads).toBe(2);
  });

  it('puts it off while the web server or core does not answer, and can still do it later', async () => {
    const storage = memoryStorage();
    const server: { build: string | null } = { build: 'B' };
    let core = true;
    const { auto, reload } = await tab('A', server, storage, {
      coreAnswers: () => Promise.resolve(core),
    });
    server.build = null;
    await auto();
    server.build = 'B';
    core = false;
    await auto();
    expect(reload).not.toHaveBeenCalled();
    core = true;
    await auto();
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it.each<[string, Partial<ReloadDeps>]>([
    ['work stays pending', { released: () => Promise.resolve(false) }],
    ['a dialog is open', { dialogOpen: () => true }],
    ['somebody touched the screen during the checks', { watchTouch: () => () => true }],
    ['the tab cannot remember it', { storage: () => undefined }],
  ])('does not reload while %s', async (_why, over) => {
    const { auto, reload } = await tab('A', { build: 'B' }, memoryStorage(), over);
    await auto();
    expect(reload).not.toHaveBeenCalled();
  });

  it('asks the caller again after the checks', async () => {
    const { auto, reload } = await tab('A', { build: 'B' }, memoryStorage());
    const allowed = vi.fn().mockReturnValueOnce(true).mockReturnValue(false);
    await auto(allowed);
    expect(allowed).toHaveBeenCalledTimes(2);
    expect(reload).not.toHaveBeenCalled();
  });
});

describe('claimReload', () => {
  it('refuses when the answer cannot be stored', () => {
    const full = {
      getItem: () => null,
      setItem: () => {
        throw new Error('quota');
      },
    } as unknown as Storage;
    expect(claimReload(full, 'B')).toBe(false);
  });
});

describe('reloadOnRequest', () => {
  it('lets a save leave first', async () => {
    const release = holdReload();
    const reload = vi.fn();
    const asked = reloadOnRequest(reload, 5_000);
    await new Promise((resolve) => setTimeout(resolve, 80));
    expect(reload).not.toHaveBeenCalled();
    release();
    await asked;
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it('reloads after the wait even when a write never ends', async () => {
    const release = holdReload();
    const reload = vi.fn();
    await reloadOnRequest(reload, 60);
    release();
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it('does not wait for a notice', async () => {
    const remove = addReloadGuard(() => true);
    const reload = vi.fn();
    const started = Date.now();
    await reloadOnRequest(reload, 5_000);
    remove();
    expect(reload).toHaveBeenCalledTimes(1);
    expect(Date.now() - started).toBeLessThan(1_000);
  });
});

describe('isUnattendedBoard', () => {
  it('is a board nobody edits or touches', () => {
    expect(isUnattendedBoard('/dashboard/my', false, UNATTENDED_AFTER_MS)).toBe(true);
    expect(isUnattendedBoard('/dashboard/my', false, UNATTENDED_AFTER_MS - 1)).toBe(false);
    expect(isUnattendedBoard('/dashboard/my', true, UNATTENDED_AFTER_MS)).toBe(false);
    expect(isUnattendedBoard('/dashboard/reports', false, UNATTENDED_AFTER_MS)).toBe(false);
    expect(isUnattendedBoard('/settings/ai', false, UNATTENDED_AFTER_MS)).toBe(false);
  });
});
