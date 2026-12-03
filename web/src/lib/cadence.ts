// SPDX-License-Identifier: AGPL-3.0-only
// How a preset firing cadence is presented — as a map keyed by the union, not a switch.
//
// Here rather than in `reports/` because two features schedule things now: a report definition and
// a Troubleshoot analysis. They share one backend type (`Cadence`, Rust `crate::cadence`), so they
// share one presentation of it — a second copy is how "weekly on Monday" and "weekly on Mon" end up
// on two screens, and how an unknown cadence ends up rendered as "Daily" on one of them.
//
// The label keys stay in the `reports` namespace, fully qualified. They are bundled eagerly for
// every namespace (`i18n.ts`), so `reports:cadence.weekly` resolves from a Troubleshoot screen just
// as well; moving the strings would churn both locale files to no operator-visible effect.

import type { TFunction } from 'i18next';
import { CADENCES, type Cadence } from '../types/api';
import { zoneAbbreviation } from './timeZone';

/** Cadence label key + which extra field it interpolates.
 *
 *  A `Record` and not a `switch`: `cadenceLabel` was a switch ending in `default:`, which rendered
 *  a cadence this build does not know as **"Daily"** — the one reading that is actively misleading,
 *  because the operator then believes a monthly schedule fires every night. */
export const CADENCE: Record<Cadence, { labelKey: string; part: 'day' | 'dom' | 'none' }> = {
  daily: { labelKey: 'reports:cadence.daily', part: 'none' },
  weekly: { labelKey: 'reports:cadence.weekly', part: 'day' },
  monthly: { labelKey: 'reports:cadence.monthly', part: 'dom' },
  unknown: { labelKey: 'reports:cadence.unknown', part: 'none' },
};

/** The cadences an operator may actually choose — `unknown` is a storage degradation, never a
 *  selectable option. A deliberate subset of the union, pinned by a test (the `monitorKinds.ts`
 *  pattern) so a fourth cadence forces the question rather than being silently excluded. */
export const SELECTABLE_CADENCES = CADENCES.filter(
  (f) => f !== 'unknown',
) as readonly Exclude<Cadence, 'unknown'>[];

/** Weekday tokens in `Date.getDay()` order — index **is** the day number, so this is positional and
 *  must not be re-sorted.
 *
 *  Exported and `as const` because a second consumer appeared: the alert-calendar widget had its own
 *  byte-identical copy under a different name, which is the shape §3 of `extensibility.md` warns
 *  about — two lists that must stay in the same *order* with nothing tying them together. The key
 *  prefix stays per-call-site (`reports:weekday.` here, `widgets.alertCalendar.dow.` there); it is
 *  only the tokens that are shared, and `i18nEnumKeys.test.ts` iterates this array for both. */
export const WEEKDAY_KEYS = ['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat'] as const;

/** A weekday token, derived from the array so the two cannot disagree (§4). */
export type WeekdayKey = (typeof WEEKDAY_KEYS)[number];

/** Weekday name for 0=Sun..6=Sat (clamped). `t` is threaded in (non-component module) so the label
 *  re-resolves on language change. */
export function weekdayName(t: TFunction, dow: number): string {
  const key = WEEKDAY_KEYS[Math.max(0, Math.min(6, dow))] ?? 'sun';
  return t(`reports:weekday.${key}`);
}

/** Human-readable cadence for a schedule (e.g. "Weekly · Monday 09:00 JST"), in the schedule's own
 *  zone. Word order comes from
 *  the translation so a language like Japanese can reorder it. */
export function cadenceLabel(
  t: TFunction,
  // The day fields are optional as well as nullable: a stored schedule simply omits the one its
  // cadence does not use, and Rust's Option<i16> generates as `number | null | undefined`.
  // Accepting that here removes the narrowing wrapper each calling page would otherwise need —
  // and there were about to be two of them.
  s: {
    frequency: Cadence;
    day_of_week?: number | null;
    /** The days a daily report schedule runs on (ADR-279); empty is every day. An analysis
     *  schedule has only `day_of_week`. */
    days_of_week?: number[] | null;
    day_of_month?: number | null;
    at_hour: number;
    at_minute: number;
    /** The schedule's zone (ADR-221); absent or null is UTC. */
    time_zone?: string | null;
  },
): string {
  const zone = zoneAbbreviation(s.time_zone || 'UTC');
  const time = `${String(s.at_hour).padStart(2, '0')}:${String(s.at_minute).padStart(2, '0')} ${zone}`;
  // Registry-driven, not a switch: the `default:` this replaces rendered an unrecognised cadence as
  // "Daily", which is a claim about when the report fires rather than an admission of ignorance.
  const spec = CADENCE[s.frequency];
  switch (spec.part) {
    case 'day':
      return t(spec.labelKey, {
        // A weekly schedule fires on one day, named in full. Only a row from the one build that
        // stored several days on a weekly schedule reads as a set.
        day:
          (s.days_of_week?.length ?? 0) > 1
            ? weekdaysLabel(t, s.days_of_week ?? [])
            : weekdayName(t, s.day_of_week ?? s.days_of_week?.[0] ?? 0),
        time,
      });
    case 'dom':
      return t(spec.labelKey, { day: s.day_of_month ?? 1, time });
    case 'none': {
      // A daily schedule that skips some weekdays says which it runs on ("Daily · Weekdays 09:00").
      const days = normalizeDays(s.days_of_week ?? []);
      return s.frequency === 'daily' && days.length > 0 && days.length < 7
        ? t('reports:cadence.dailyDays', { day: weekdaysLabel(t, days), time })
        : t(spec.labelKey, { time });
    }
  }
}

/** The order the weekday boxes are drawn in: Monday first, Sunday last. The values are still
 *  0=Sun … 6=Sat, the numbers the API takes. */
export const WEEKDAY_ORDER = [1, 2, 3, 4, 5, 6, 0] as const;

const WORKWEEK = [1, 2, 3, 4, 5];
const WEEKEND = [0, 6];

/** Sorted, de-duplicated, only 0 … 6. */
export function normalizeDays(days: Iterable<number>): number[] {
  return [...new Set([...days].filter((d) => Number.isInteger(d) && d >= 0 && d <= 6))].sort(
    (a, b) => a - b,
  );
}

const same = (a: readonly number[], b: readonly number[]) =>
  a.length === b.length && a.every((v, i) => v === b[i]);

/** "Weekdays", "Every day", "Weekends", or the short names in Monday-first order
 *  ("Mon, Wed, Fri"). */
export function weekdaysLabel(t: TFunction, days: readonly number[]): string {
  const set = normalizeDays(days);
  if (set.length === 7) return t('reports:days.everyDay');
  if (same(set, WORKWEEK)) return t('reports:days.workweek');
  if (same(set, WEEKEND)) return t('reports:days.weekend');
  return WEEKDAY_ORDER.filter((d) => set.includes(d))
    .map((d) => t(`reports:weekdayShort.${WEEKDAY_KEYS[d]}`))
    .join(t('reports:days.sep'));
}

/** The weekly day picker's options, Monday first like every other weekday list on screen. */
export const WEEKDAY_OPTIONS = WEEKDAY_ORDER.map((value) => ({
  value,
  labelKey: `reports:weekday.${WEEKDAY_KEYS[value]}`,
}));
