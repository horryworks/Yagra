// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { addReloadGuard, holdReload, holdReloadWhile, reloadHeld, reloadReleased } from './reloadHold';

describe('reloadHold', () => {
  it('holds until every holder has let go, however often one lets go', () => {
    const a = holdReload();
    const b = holdReload();
    a();
    a();
    expect(reloadHeld()).toBe(true);
    b();
    expect(reloadHeld()).toBe(false);
  });

  it('holds for a request, and lets go when it fails', async () => {
    const work = holdReloadWhile(Promise.reject(new Error('refused')));
    expect(reloadHeld()).toBe(true);
    await expect(work).rejects.toThrow('refused');
    expect(reloadHeld()).toBe(false);
  });

  it('waits for the work to finish, but not for ever', async () => {
    expect(await reloadReleased(0)).toBe(true);
    const release = holdReload();
    expect(await reloadReleased(60)).toBe(false);
    setTimeout(release, 60);
    expect(await reloadReleased(2_000)).toBe(true);
  });

  it('asks its guards at the time', () => {
    let pending = true;
    const remove = addReloadGuard(() => pending);
    expect(reloadHeld()).toBe(true);
    pending = false;
    expect(reloadHeld()).toBe(false);
    pending = true;
    remove();
    expect(reloadHeld()).toBe(false);
  });
});
