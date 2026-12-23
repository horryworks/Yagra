// SPDX-License-Identifier: AGPL-3.0-only
// Is the server serving a newer WebUI than the one running in this tab (ADR-290)?
//
// A single-page app keeps running the JavaScript it was loaded with, so an upgrade reaches an open
// tab only when it is reloaded. This says when there is something to reload for; when a reload is
// safe is `buildReload.ts`'s question.
//
// A build is identified by the hashed asset names its index.html lists, never by the version
// number: a deployment can ship different code under the same version, and Vite already renames a
// file whenever its content changes.
//
// ⚠️ This file imports nothing on purpose: another Vite app can copy it as it is. It asks two
// things of the server: index.html is served with `no-cache`, and assets live under /assets/.

/** The asset names one index.html lists, sorted and joined. */
export type BuildId = string;

/** How long one read of index.html may take before it counts as no answer. */
const READ_TIMEOUT_MS = 3_000;

/** Reads closer together than this share one answer: several streams reconnect at once. */
export const MIN_CHECK_GAP_MS = 10_000;

/** The build an index.html names, or null when it names none: the dev server's page, a proxy's
 *  error page, a login page of something in front. Null means "cannot tell", never "changed". */
export function buildIdFromHtml(html: string): BuildId | null {
  const names = new Set<string>();
  for (const m of html.matchAll(/<(?:script|link)\b[^>]*?\s(?:src|href)="([^"]*\/assets\/[^"]+)"/gi)) {
    names.add(m[1]);
  }
  return names.size === 0 ? null : [...names].sort().join(' ');
}

/** The build the server serves now, or null when it did not say. */
async function readServedBuild(): Promise<BuildId | null> {
  try {
    const res = await fetch('/index.html', {
      // Revalidate: an unchanged page costs a 304.
      cache: 'no-cache',
      signal: AbortSignal.timeout(READ_TIMEOUT_MS),
    });
    return res.ok ? buildIdFromHtml(await res.text()) : null;
  } catch {
    return null;
  }
}

export interface BuildWatch {
  /** Ask the server, unless it was asked less than `MIN_CHECK_GAP_MS` ago (`force` asks anyway).
   *  Resolves to what this read answered; null when it could not tell or was not asked. */
  check: (force?: boolean) => Promise<BuildId | null>;
  /** The served build when it differs from the running one, else null. */
  newer: () => BuildId | null;
  /** Called when `newer()` changes; returns the unsubscribe function. */
  subscribe: (listener: () => void) => () => void;
}

export function createBuildWatch(
  running: BuildId | null,
  readServed: () => Promise<BuildId | null> = readServedBuild,
  now: () => number = Date.now,
): BuildWatch {
  let newer: BuildId | null = null;
  let askedAt = -Infinity;
  const listeners = new Set<() => void>();

  return {
    check: async (force = false) => {
      if (running === null) return null;
      if (!force && now() - askedAt < MIN_CHECK_GAP_MS) return null;
      askedAt = now();
      const served = await readServed();
      // No answer changes nothing: mid-upgrade the web server is away for a moment.
      if (served === null) return null;
      const next = served === running ? null : served;
      if (next !== newer) {
        newer = next;
        for (const l of listeners) l();
      }
      return served;
    },
    newer: () => newer,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

/** This tab's watch.
 *
 *  ⚠️ `main.tsx` imports this file first: the running build is read from the page as this module
 *  evaluates, before any lazy chunk has added its own `<link>` to the head. */
export const buildWatch = createBuildWatch(
  typeof document === 'undefined' ? null : buildIdFromHtml(document.documentElement.outerHTML),
);
