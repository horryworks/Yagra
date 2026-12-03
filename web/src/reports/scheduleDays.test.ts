// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { TFunction } from 'i18next';
import {
  DELIVERY_BADGE,
  channelsToSave,
  dayFieldsToSave,
  defaultMessageLanguage,
  dialogStart,
} from './scheduleDays';
import { cadenceLabel, normalizeDays, weekdaysLabel } from '../lib/cadence';
import { runFromSearch, searchWithoutRun } from './runLink';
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
  it('is what a daily schedule that skips days shows in the list', () => {
    const base = { at_hour: 9, at_minute: 0, time_zone: 'UTC' };
    expect(cadenceLabel(t, { ...base, frequency: 'daily', days_of_week: [1, 2, 3, 4, 5] })).toBe(
      'Daily · Weekdays 09:00 UTC',
    );
    expect(cadenceLabel(t, { ...base, frequency: 'daily', days_of_week: [] })).toBe('Daily · 09:00 UTC');
    // Weekly fires on one day, named in full.
    expect(cadenceLabel(t, { ...base, frequency: 'weekly', day_of_week: 3, days_of_week: [3] })).toBe(
      'Weekly · Wednesday 09:00 UTC',
    );
  });
});

describe('normalizeDays', () => {
  it('drops repeats and non-days', () => {
    expect(normalizeDays([3, 3, 7, -1, 1.5, 0])).toEqual([0, 3]);
  });
});

describe('dialogStart', () => {
  it('opens a new schedule as daily on every day, Monday as the weekly day', () => {
    expect(dialogStart(null)).toEqual({
      frequency: 'daily',
      dailyDays: [0, 1, 2, 3, 4, 5, 6],
      weeklyDay: 1,
    });
  });
  it('opens a daily schedule on its days and a weekly one on its day', () => {
    expect(dialogStart({ frequency: 'daily', days_of_week: [1, 2, 3, 4, 5] }).dailyDays).toEqual([
      1, 2, 3, 4, 5,
    ]);
    expect(dialogStart({ frequency: 'daily', days_of_week: [] }).dailyDays).toHaveLength(7);
    expect(dialogStart({ frequency: 'weekly', day_of_week: 4, days_of_week: [4] })).toMatchObject({
      frequency: 'weekly',
      weeklyDay: 4,
    });
  });
  it('opens a weekly row holding several days as daily on those days', () => {
    expect(dialogStart({ frequency: 'weekly', day_of_week: 1, days_of_week: [1, 3, 5] })).toMatchObject({
      frequency: 'daily',
      dailyDays: [1, 3, 5],
    });
  });
});

describe('dayFieldsToSave', () => {
  it('sends a daily schedule its days, and every day as no list', () => {
    expect(dayFieldsToSave('daily', [5, 1, 2, 3, 4], 1)).toEqual({
      day_of_week: null,
      days_of_week: [1, 2, 3, 4, 5],
    });
    expect(dayFieldsToSave('daily', [0, 1, 2, 3, 4, 5, 6], 1)).toEqual({
      day_of_week: null,
      days_of_week: null,
    });
    expect(dayFieldsToSave('daily', [], 1)).toBeNull();
  });
  it('sends a weekly schedule its one day', () => {
    expect(dayFieldsToSave('weekly', [1, 2], 4)).toEqual({ day_of_week: 4, days_of_week: null });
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

describe('searchWithoutRun', () => {
  it('drops the run and keeps everything else', () => {
    expect(searchWithoutRun('?run=0f8fad5b-d9cb-469f-a165-70867728950e')).toBe('');
    expect(searchWithoutRun('?tab=saved&run=x')).toBe('?tab=saved');
    expect(searchWithoutRun('')).toBe('');
  });
});

describe('channelsToSave', () => {
  const offered = [
    { key: 'a', label: 'Chat' },
    { key: 'b', label: 'Mail' },
  ];
  it('drops a ticked channel the dialog no longer offers', () => {
    expect(channelsToSave(new Set(['a', 'gone']), offered)).toEqual(['a']);
  });
  it('keeps the selection while the list says nothing', () => {
    expect(channelsToSave(new Set(['a', 'gone']), [])).toEqual(['a', 'gone']);
  });
});
