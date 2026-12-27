// SPDX-License-Identifier: AGPL-3.0-only
// Unit tests for the alert-history filter state (no DOM — Vitest node env).

import { describe, expect, it } from 'vitest';
import { unixToLocalInput } from '../lib/format';
import type { TFunction } from 'i18next';
import {
  defaultFilters,
  isAnyFiltered,
  readFilterParams,
  reservedKeyCollisions,
  specColumns,
  writeFilterParams,
  type FilterState,
} from '../lib/columnFilter';
import { decodeCondition, encodeCondition } from '../lib/filterCondition';
import { UNSORTED } from '../lib/tableSort';
import {
  HISTORY_SORT_TOKENS,
  historyFilters,
  queryFor,
  type HistoryColumns,
  nodeHistoryFilters,
  NODE_HISTORY_DROPPED,
} from './historyQuery';
import { readScope, writeScope, type ScopeIds } from '../troubleshoot/findingsQuery';
import { PAGE_SIZE } from './historyCursor';

const NOW = Date.parse('2026-08-12T00:00:00.000Z');
const t = ((k: string) => k) as unknown as TFunction;
const SITE_A = 'cccccccc-0000-0000-0000-00000000000a';
const SITE_B = 'cccccccc-0000-0000-0000-00000000000b';
const SITES = [
  { value: SITE_A, label: 'site-a' },
  { value: SITE_B, label: 'site-b' },
];
const COLUMNS: HistoryColumns = specColumns(historyFilters(t, SITES));
/** The state the screen opens with — derived from the specs, exactly as the page derives it. */
const DEFAULTS = defaultFilters(COLUMNS);
const NO_SCOPE: ScopeIds = { nodeId: '', groupId: '' };
const query = (
  over: Record<string, string> = {},
  scope: ScopeIds = NO_SCOPE,
  cursor: { before: string; before_id: string } | null = null,
) => queryFor(COLUMNS, { ...DEFAULTS, ...over }, scope, UNSORTED, cursor, NOW);
const contains = (term: string) => encodeCondition({ term, mode: 'contains', not: false });
/** What the page holds after the router hands it a query string. */
const read = (qs: string) => readFilterParams(COLUMNS, new URLSearchParams(qs));

describe('queryFor', () => {
  it('sends only the page size when nothing is filtered', () => {
    expect(query()).toEqual({
      limit: PAGE_SIZE,
      severity: undefined,
      state: undefined,
      phase: undefined,
      metric: undefined,
      node_id: undefined,
      node_q: undefined,
      site: undefined,
      group_id: undefined,
      since: undefined,
      before: undefined,
      before_id: undefined,
    });
  });

  it('maps each control to its own parameter', () => {
    expect(
      query(
        {
          // Several severities in one request — the point of Inc.4b. The joined spelling is what
          // the API takes, so nothing re-encodes it on the way out.
          severity: 'warning,critical',
          state: 'unreachable',
          phase: 'fired',
          site: `${SITE_A},${SITE_B}`,
          node_q: contains('core-sw'),
          metric: contains('cpu'),
          range: '7d',
        },
        { nodeId: 'n1', groupId: '' },
      ),
    ).toMatchObject({
      severity: 'warning,critical',
      state: 'unreachable',
      phase: 'fired',
      metric: 'cpu',
      node_id: 'n1',
      node_q: 'core-sw',
      site: `${SITE_A},${SITE_B}`,
      group_id: undefined,
      since: '2026-08-05T00:00:00.000Z',
    });
  });

  it('drops a site the folder list does not offer rather than sending it', () => {
    // Why the page waits for the folder list before asking (ADR-248 Inc.2): with no options yet,
    // a site from the URL would be dropped and the whole log asked for.
    expect(query({ site: `${SITE_A},gone` }).site).toBe(SITE_A);
    const bare = specColumns(historyFilters(t, []));
    expect(queryFor(bare, { ...defaultFilters(bare), site: SITE_A }, NO_SCOPE, UNSORTED, null, NOW).site).toBeUndefined();
  });

  it('sends the ticked phases as a set, so "fired" leaves the roll-ups out (ADR-270 Inc.4)', () => {
    // A roll-up row is `resolved = false` like a fire, which is why the boolean is no longer sent:
    // it could not tell them apart. "Fired and cleared" is now a real filter that drops roll-ups.
    expect(query({ phase: 'fired,cleared' }).phase).toBe('fired,cleared');
    expect(query({ phase: 'rolled_up' }).phase).toBe('rolled_up');
    expect(query({ phase: 'fired' })).not.toHaveProperty('resolved');
    expect(query().phase).toBeUndefined();
  });

  it('drops a token the column does not offer instead of forwarding it', () => {
    // 🚨 The trap decision AA had to close: the URL is read without validation on purpose, so
    // `?severity=bogus` would otherwise reach an endpoint that rejects unknown severities. It is
    // also what keeps `?phase=exploded` from reaching the API, which rejects it.
    expect(query({ severity: 'bogus' }).severity).toBeUndefined();
    expect(query({ severity: 'bogus,critical' }).severity).toBe('critical');
    expect(query({ phase: 'exploded' }).phase).toBeUndefined();
  });

  it('sends a custom window as since and until (ADR-250)', () => {
    // The dashboard's alert-volume bar opens one hour; the instants round-trip through the wall
    // time the range editor shows, whatever the display zone is.
    const from = 1_786_000_800;
    const to = from + 3600;
    const q = query({ range: `custom:${unixToLocalInput(from)}|${unixToLocalInput(to)}` });
    expect(q.since).toBe(new Date(from * 1000).toISOString());
    expect(q.until).toBe(new Date(to * 1000).toISOString());
    // An open end sends only the bound it has.
    expect(query({ range: `custom:${unixToLocalInput(from)}|` }).until).toBeUndefined();
  });

  it('falls back to the default window for a preset a stale URL names', () => {
    // Not to a *narrower* one and not to a wider one by accident: the length is looked up in the
    // spec's own presets after `decodeRange` has replaced anything unknown with the default.
    expect(query({ range: 'last-fortnight' }).since).toBeUndefined();
    expect(query({ range: '24h' }).since).toBe('2026-08-11T00:00:00.000Z');
  });

  it('keeps the window while the cursor advances', () => {
    // `since` is what the operator asked to see; the cursor is where this page starts. Conflating
    // them would reset the window on every scroll.
    const page2 = query({ range: '24h' }, NO_SCOPE, { before: 'ts', before_id: 'id' });
    expect(page2.since).toBe('2026-08-11T00:00:00.000Z');
    expect(page2.before).toBe('ts');
    expect(page2.before_id).toBe('id');
  });
});

describe('the empty state discriminator', () => {
  it('is false for the default view and flips for every column', () => {
    // ⚠️ Must not be replaced by a `rows.length` check: with the filter in SQL, a filtered query
    // that legitimately returns zero is indistinguishable from an empty log. Derived from the
    // specs, so a column added without a clause cannot slip past it.
    expect(isAnyFiltered(COLUMNS, DEFAULTS)).toBe(false);
    for (const c of COLUMNS) {
      const state = { ...DEFAULTS, [c.key]: c.key === 'range' ? '24h' : 'x' };
      expect(isAnyFiltered(COLUMNS, state), `${c.key} did not register as a filter`).toBe(true);
    }
  });
});

describe('URL round trip', () => {
  // The codec is the shared one now (`readFilterParams`/`writeFilterParams` through
  // `useFilterParams`). The keys did not move — a column key **is** its query key, and these were
  // already named after the parameters this screen shipped with — so saved links still resolve.
  const write = (state: FilterState, scope: ScopeIds = NO_SCOPE) => {
    const p = new URLSearchParams();
    writeFilterParams(COLUMNS, p, state);
    writeScope(scope)(p);
    return p;
  };

  it('restores every filter from the query string', () => {
    const state: FilterState = {
      ...DEFAULTS,
      severity: 'warning,critical',
      state: 'critical',
      phase: 'cleared',
      node_q: contains('core-sw'),
      metric: contains('cpu_util'),
      range: '30d',
    };
    const scope: ScopeIds = { nodeId: 'n1', groupId: 'g1' };
    const p = write(state, scope);
    expect(read(p.toString())).toEqual(state);
    expect(readScope(p)).toEqual(scope);
  });

  it('leaves no query string for the default view', () => {
    // "?" in the URL then means "something is narrowing this", which is also what makes a shared
    // link unambiguous.
    expect(write(DEFAULTS).toString()).toBe('');
    expect(read('')).toEqual(DEFAULTS);
  });

  it('accepts a node deep-link on its own', () => {
    // The reason these filters are in the URL at all: a node page links to its own alert history.
    expect(readScope(new URLSearchParams('node_id=abc'))).toEqual({ nodeId: 'abc', groupId: '' });
    expect(read('node_id=abc')).toEqual(DEFAULTS);
  });

  it('keeps a stale bookmark on the default view rather than on a broken control', () => {
    // ⚠️ The division of labour changed with Inc.10 and this is the pair that shows it: reading no
    // longer drops an unknown token (the control simply has nothing ticked), and `queryFor` is
    // what stops it reaching the API. An unknown *range* still resolves at read time, because
    // `decodeRange` is what the control itself reads through.
    expect(query({ severity: 'fatal', state: 'melted', phase: 'exploded' })).toMatchObject({
      severity: undefined,
      state: undefined,
      phase: undefined,
    });
    expect(queryFor(COLUMNS, read('range=forever'), NO_SCOPE, UNSORTED, null, NOW).since).toBeUndefined();
  });

  it('round-trips a search term whose first character means something to the codec', () => {
    // ⚠️ **The one place Inc.10 changed what the URL looks like.** A text column now writes the
    // encoded condition (`filterCondition.ts`), where it used to write the bare term, so a term
    // starting with `!`, `~` or `\` gains a backslash — `?node_q=%5C%21core` for `!core`. What
    // must hold is that the term survives the round trip unchanged, in the URL and in the request.
    for (const term of ['!core', '~core', '\\core', 'core-sw', '!']) {
      const state = { ...DEFAULTS, node_q: contains(term) };
      const back = read(write(state).toString());
      expect(decodeCondition(back.node_q ?? '').term, term).toBe(term);
      expect(queryFor(COLUMNS, back, NO_SCOPE, UNSORTED, null, NOW).node_q, term).toBe(term);
    }
  });

  it('reads a pre-Inc.10 bookmark as a search for the rest of the word', () => {
    // The accepted cost, stated rather than hidden (2026-08-14): a link saved before this change
    // spells `?node_q=!core`, which the shared codec now reads as a *negated* `core`. The column
    // offers no NOT and the request carries only the term, so the row is "core" rather than
    // "!core" — a wider search, on a name no fleet actually uses.
    expect(queryFor(COLUMNS, read('node_q=%21core'), NO_SCOPE, UNSORTED, null, NOW).node_q).toBe('core');
  });
});

describe('the filter row (ADR-053 Inc.4)', () => {
  it('keys its columns by the query parameters this screen already used', () => {
    // ⚠️ The column key IS the URL key (ADR-053 decision 12). The columns were `sev` and `at`; they
    // were renamed to `severity` and `range` so that every bookmark taken before the filter row
    // shipped still resolves. A column key is internal — a URL someone saved is not. The Inc.4b
    // columns follow the same rule: `node_q` and `metric` are the API's names, not `node`/`what`.
    expect(reservedKeyCollisions(COLUMNS)).toEqual([]);
  });

  it('offers a multi-select on every enum, because the endpoint takes a set', () => {
    // 🚨 What must stay true is the *pairing*: a multi-select over a parameter that accepts one
    // value drops rows with nothing on screen saying so. `phase` was the exception — a set in the
    // control and a boolean on the wire — until ADR-270 Inc.4 gave it a set on the wire too.
    const specs = historyFilters(t, SITES);
    for (const key of ['severity', 'site', 'state', 'phase']) {
      expect(specs[key].kind, key).toBe('enum');
      expect('single' in specs[key], `${key} still carries the removed single flag`).toBe(false);
    }
  });

  it('mounts a filter on every column, so none reads as forgotten', () => {
    // The user-visible half of Inc.4b. Node / What each had a *reason* to be unfilterable —
    // no API parameter existed — and from the screen that is indistinguishable from an oversight,
    // which is why it was reported twice. If a column here loses its filter again, that is a
    // decision someone has to make deliberately.
    expect(COLUMNS.map((c) => c.key).sort()).toEqual(
      ['metric', 'node_q', 'phase', 'range', 'severity', 'site', 'state'].sort(),
    );
  });

  it('carries no row accessor at all, because the server answers this list', () => {
    // A `readTime` would re-apply the window in the browser against a different clock reading than
    // the server used; any other accessor would filter one keyset page and hide older matches.
    for (const c of COLUMNS) {
      const spec = c.filter as unknown as Record<string, unknown>;
      for (const accessor of ['readValue', 'readText', 'readTime', 'readNumber', 'readValues']) {
        expect(spec[accessor], `${c.key}.${accessor}`).toBeUndefined();
      }
    }
    expect(DEFAULTS.range).toBe('all');
  });
});

// A node's Alerts tab (ADR-275): History's filter row fixed to one node.
describe("one node's alert history", () => {
  const NODE = 'aaaaaaaa-0000-0000-0000-000000000001';
  const NODE_COLUMNS: HistoryColumns = specColumns(nodeHistoryFilters(t));

  it("drops the columns about which node it was, and keeps the rest in History's order", () => {
    const all = Object.keys(historyFilters(t, SITES));
    expect(Object.keys(nodeHistoryFilters(t))).toEqual(
      all.filter((k) => !NODE_HISTORY_DROPPED.includes(k)),
    );
    expect(Object.keys(nodeHistoryFilters(t))).toEqual(['severity', 'metric', 'state', 'phase', 'range']);
  });

  it('sends the sort under the names the API gives the columns, and the cursor with it', () => {
    const cursor = { before: '2026-08-01T00:00:00Z', before_id: 'h1' };
    const ask = (by: string, dir: 'asc' | 'desc') =>
      queryFor(COLUMNS, DEFAULTS, NO_SCOPE, { by, dir }, cursor, NOW);
    expect(ask('node_q', 'desc')).toMatchObject({ sort: 'node', dir: 'desc', ...cursor });
    expect(ask('range', 'asc')).toMatchObject({ sort: 'at', dir: 'asc' });
    expect('sort' in queryFor(COLUMNS, DEFAULTS, NO_SCOPE, UNSORTED, null, NOW)).toBe(false);
    // Every column the screen draws can be asked for.
    expect(Object.keys(HISTORY_SORT_TOKENS)).toEqual(COLUMNS.map((c) => c.key));
  });

  it('asks for that node only, with no site and no node-name term', () => {
    const q = queryFor(
      NODE_COLUMNS,
      { ...defaultFilters(NODE_COLUMNS), severity: 'critical' },
      { nodeId: NODE, groupId: '' },
      UNSORTED,
      null,
      NOW,
    );
    expect(q.node_id).toBe(NODE);
    expect(q.group_id).toBeUndefined();
    expect(q.site).toBeUndefined();
    expect(q.node_q).toBeUndefined();
    expect(q.severity).toBe('critical');
  });
});
