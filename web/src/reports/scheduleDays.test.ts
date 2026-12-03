// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { TFunction } from 'i18next';
import { DELIVERY_BADGE, defaultMessageLanguage } from './scheduleDays';
import { cadenceLabel, normalizeDays, storedDays, weekdaysLabel } from '../lib/cadence';
import { runFromSearch } from './runLink';
import { REPORT_DELIVERY_STATES } from '../types/api';
import en from '../locales/en/reports.json';

// Resolves `reports:a.b` against the English file, so the test reads what an operator would.
const t = ((key: string, vars: Record<string, unknown> = {}) => {
  const path = key.replace(/^reports:/, '').split('.');
  let v: unknown = en;
  for (const p of path) v = (v as Record<string, unknown>)?.[p];
  if (typeof v !== 'string') return key;
  return v.replace(/\{\{(\w+)\}\}/g, (_, k: string) => String(vars[k] ?? ''));
}) as unknown as TFunction;

describe('weekdaysLabel', () => {
  it('names the common sets and lists the rest Monday first', () => {
    expect(weekdaysLabel(t, [5, 1, 2, 3, 4])).toBe('Weekdays');
    expect(weekdaysLabel(t, [0, 1, 2, 3, 4, 5, 6])).toBe('Every day');
    expect(weekdaysLabel(t, [6, 0])).toBe('Weekends');
    expect(weekdaysLabel(t, [0, 3, 1])).toBe('Mon, Wed, Sun');
  });
  it('is what a weekly schedule with several days shows in the list', () => {
    const base = { frequency: 'weekly' as const, at_hour: 9, at_minute: 0, time_zone: 'UTC' };
    expect(cadenceLabel(t, { ...base, day_of_week: 1, days_of_week: [1, 2, 3, 4, 5] })).toContain('Weekdays');
    // One day keeps its full name, as before.
    expect(cadenceLabel(t, { ...base, day_of_week: 3, days_of_week: [3] })).toContain('Wednesday');
  });
});

describe('normalizeDays / storedDays', () => {
  it('drops repeats and non-days', () => {
    expect(normalizeDays([3, 3, 7, -1, 1.5, 0])).toEqual([0, 3]);
  });
  it('reads the set, or the single day an older core wrote', () => {
    expect(storedDays({ days_of_week: [5, 1], day_of_week: 1 })).toEqual([1, 5]);
    expect(storedDays({ days_of_week: [], day_of_week: 4 })).toEqual([4]);
    expect(storedDays({})).toEqual([1]);
  });
});

describe('defaultMessageLanguage', () => {
  it('follows a Japanese screen and falls back to English', () => {
    expect(defaultMessageLanguage('ja-JP')).toBe('ja');
    expect(defaultMessageLanguage('fr')).toBe('en');
  });
});

describe('DELIVERY_BADGE', () => {
  it('has a label for every state', () => {
    for (const s of REPORT_DELIVERY_STATES) {
      const key = DELIVERY_BADGE[s].labelKey.split('.');
      let v: unknown = en;
      for (const p of key) v = (v as Record<string, unknown>)?.[p];
      expect(typeof v, s).toBe('string');
    }
  });
});

describe('runFromSearch', () => {
  it('takes a run id and nothing else', () => {
    const id = '0f8fad5b-d9cb-469f-a165-70867728950e';
    expect(runFromSearch(`?run=${id}`)).toBe(id);
    expect(runFromSearch('?run=../../admin')).toBeNull();
    expect(runFromSearch('?tab=saved')).toBeNull();
  });
});
