// SPDX-License-Identifier: AGPL-3.0-only
// Unit tests for the Threshold rules view and filter state (no DOM — Vitest node env).

import { describe, expect, it } from 'vitest';
import type { TFunction } from 'i18next';
import {
  defaultFilters,
  isAnyFiltered,
  readFilterParams,
  specColumns,
  writeFilterParams,
} from '../lib/columnFilter';
import { encodeCondition } from '../lib/filterCondition';
import {
  queryFor,
  ruleViewFrom,
  startFormFor,
  targetLevel,
  thresholdFilters,
  thresholdRulesHref,
  writeRuleView,
  type RuleView,
} from './thresholdQuery';

const t = ((k: string) => k) as unknown as TFunction;
const COLUMNS = specColumns(thresholdFilters(t));
/** The state the screen opens with — derived from the specs, exactly as the page derives it. */
const DEFAULTS = defaultFilters(COLUMNS);
const ALL: RuleView = { target: null, check: null };
const ID = '0e7a3b52-6a0f-4f4f-9d0e-2b7c1a9d4e11';
const query = (over: Record<string, string> = {}, view: RuleView = ALL) =>
  queryFor(COLUMNS, { ...DEFAULTS, ...over }, view);
/** What the page holds after the router hands it a query string. */
const read = (qs: string) => readFilterParams(COLUMNS, new URLSearchParams(qs));
const view = (qs: string) => ruleViewFrom(new URLSearchParams(qs));

describe('the view in the URL', () => {
  it('reads the target and the node to check, and drops what is not an id', () => {
    expect(view('')).toEqual(ALL);
    expect(view(`scope_id=${ID}`)).toEqual({ target: ID, check: null });
    expect(view(`check=${ID}`)).toEqual({ target: null, check: ID });
    expect(view('scope_id=sw-01&check=sw-01')).toEqual(ALL);
  });

  it('round-trips, and leaves the column filters alone', () => {
    const params = new URLSearchParams('q=cpu&scope_level=node');
    writeRuleView(params, { target: ID, check: null });
    expect(ruleViewFrom(params)).toEqual({ target: ID, check: null });
    writeRuleView(params, ALL);
    expect(params.toString()).toBe('q=cpu&scope_level=node');
  });

  it('builds the links other screens use', () => {
    expect(thresholdRulesHref({})).toBe('/alerts/rules');
    expect(thresholdRulesHref({ target: ID })).toBe(`/alerts/rules?scope_id=${ID}`);
    expect(thresholdRulesHref({ check: ID })).toBe(`/alerts/rules?check=${ID}`);
    // The port rules: the level is a column filter, and the screen reads it back as one.
    const port = thresholdRulesHref({ level: 'interface' });
    expect(port).toBe('/alerts/rules?scope_level=interface');
    expect(read(port.split('?')[1]).scope_level).toBe('interface');
  });

  it('still opens a link saved while the level was a tab', () => {
    const qs = `scope_level=profile&scope_id=${ID}`;
    expect(queryFor(COLUMNS, read(qs), view(qs))).toMatchObject({
      scope_level: 'profile',
      scope_id: ID,
    });
  });
});

describe('the level a target belongs to', () => {
  const lists = { profiles: [{ id: 'p' }], groups: [{ id: 'g' }], loaded: true };

  it('is looked up, and what neither list holds is a node', () => {
    expect(targetLevel('p', lists)).toBe('profile');
    expect(targetLevel('g', lists)).toBe('group_id');
    expect(targetLevel('n', lists)).toBe('node');
  });

  it('is not guessed before the lists arrive', () => {
    expect(targetLevel('p', { profiles: [], groups: [], loaded: false })).toBeNull();
  });
});

describe('the add dialog from a narrowed list', () => {
  it('opens on the target a link named', () => {
    const f = startFormFor({ ...DEFAULTS, scope_level: 'node' }, { id: ID, level: 'profile' });
    expect(f?.level).toBe('profile');
    expect(f?.scopeIds).toEqual([ID]);
  });

  it('opens on the one level chosen, and on its own default for none or several', () => {
    const from = (scope_level: string) => startFormFor({ ...DEFAULTS, scope_level }, null);
    expect(from('node')?.level).toBe('node');
    expect(from('node')?.scopeIds).toEqual([]);
    expect(from('')).toBeUndefined();
    expect(from('node,profile')).toBeUndefined();
  });
});

describe('queryFor', () => {
  it('asks for every level, ports included, when nothing is chosen', () => {
    expect(query()).toEqual({
      q: undefined,
      scope_level: undefined,
      scope_name: undefined,
      meaning: undefined,
      dwell_min: undefined,
      dwell_max: undefined,
      scope_id: undefined,
      direction: undefined,
    });
  });

  it('sends the target beside the columns', () => {
    expect(query({ scope_level: 'global,node' }, { target: ID, check: null })).toMatchObject({
      scope_level: 'global,node',
      scope_id: ID,
    });
  });

  it('sends the breach range as whole numbers, rounded inwards', () => {
    expect(query({ dwell: '2:5' })).toMatchObject({ dwell_min: 2, dwell_max: 5 });
    expect(query({ dwell: '3:' })).toMatchObject({ dwell_min: 3, dwell_max: undefined });
    expect(query({ dwell: '1.5:4.5' })).toMatchObject({ dwell_min: 2, dwell_max: 4 });
  });

  it('keeps the breach range inside what the API can parse', () => {
    // Past 32 bits the API answers 400, and the list turned into an error.
    expect(query({ dwell: '3000000000:1e21' })).toMatchObject({
      dwell_min: 2147483647,
      dwell_max: 2147483647,
    });
    expect(query({ dwell: '-3000000000:' }).dwell_min).toBe(-2147483648);
  });

  it('never sends an empty string, which the backend would reject', () => {
    // `buildUrl` drops undefined but keeps '', so `direction=` would reach the API as an unknown
    // value and 400 — a filter nobody set turning into an error.
    for (const v of Object.values(query({ q: '   ' }))) expect(v === '').toBe(false);
    expect(query({ q: '   ' }).q).toBeUndefined();
  });

  it('passes each filter through under the name the API takes', () => {
    expect(
      query({
        q: encodeCondition({ term: 'cpu', mode: 'contains', not: false }),
        scope_name: encodeCondition({ term: 'site-a', mode: 'contains', not: false }),
        meaning: encodeCondition({ term: 'optical', mode: 'contains', not: false }),
        direction: 'below',
      }),
    ).toMatchObject({ q: 'cpu', scope_name: 'site-a', meaning: 'optical', direction: 'below' });
  });

  it('trims the search term', () => {
    expect(query({ q: '  cpu_util  ' }).q).toBe('cpu_util');
  });

  it('drops a token the column does not offer instead of forwarding it', () => {
    expect(query({ direction: 'sideways' }).direction).toBeUndefined();
  });
});

describe('the empty state discriminator', () => {
  it('is false for the default view and flips for every column', () => {
    // ⚠️ Must not be replaced by a `rows.length` check: with the predicate in SQL, a filtered
    // query that legitimately returns zero is indistinguishable from an empty ruleset.
    expect(isAnyFiltered(COLUMNS, DEFAULTS)).toBe(false);
    for (const c of COLUMNS) {
      expect(isAnyFiltered(COLUMNS, { ...DEFAULTS, [c.key]: 'x' }), c.key).toBe(true);
    }
  });
});

describe('the URL codec', () => {
  it('reads an empty query as the default view', () => {
    expect(read('')).toEqual(DEFAULTS);
  });

  it('round-trips every field', () => {
    const all = {
      q: encodeCondition({ term: 'cpu_util', mode: 'contains', not: false }),
      scope_level: 'profile,node',
      scope_name: encodeCondition({ term: 'site-a', mode: 'contains', not: false }),
      meaning: encodeCondition({ term: 'optical', mode: 'contains', not: false }),
      direction: 'above',
      dwell: '2:5',
    };
    const params = new URLSearchParams();
    writeFilterParams(COLUMNS, params, { ...DEFAULTS, ...all });
    expect(read(params.toString())).toEqual({ ...DEFAULTS, ...all });
  });

  it('leaves the view keys alone', () => {
    // The view and the columns share one query string; writing one must not erase the other.
    const params = new URLSearchParams(`scope_id=${ID}&q=cpu`);
    writeFilterParams(COLUMNS, params, DEFAULTS);
    expect(params.toString()).toBe(`scope_id=${ID}`);
  });
});
