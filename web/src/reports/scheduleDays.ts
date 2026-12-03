// SPDX-License-Identifier: AGPL-3.0-only
// What a sent report says about itself on screen, and the language a new schedule writes in
// (ADR-279). The weekday half is `lib/cadence.ts`, beside the cadence label that reads it.

import type { Tone } from '../components/ui/Badge';
import type { CheckItem } from '../components/ui/CheckList';
import type {
  Cadence,
  MessageLanguage,
  NotificationChannel,
  ReportDeliveryState,
} from '../types/api';
import { normalizeDays } from '../lib/cadence';

/** The language a new schedule's message starts in: the screen's, when it is one a message can be
 *  written in. */
export function defaultMessageLanguage(uiLanguage: string): MessageLanguage {
  return uiLanguage.startsWith('ja') ? 'ja' : 'en';
}

/** One badge per delivery state, keyed by the union so a new state is a compile error here rather
 *  than a run shown as sent (the `runStatus.ts` shape). */
export const DELIVERY_BADGE: Record<ReportDeliveryState, { labelKey: string; tone: Tone }> = {
  sent: { labelKey: 'runs.delivery.sent', tone: 'up' },
  partial: { labelKey: 'runs.delivery.partial', tone: 'warning' },
  failed: { labelKey: 'runs.delivery.failed', tone: 'critical' },
  // Neutral: a newer core wrote a word this one does not know; it says nothing about the send.
  unknown: { labelKey: 'runs.delivery.unknown', tone: 'neutral' },
};

/** The channels a report can be sent to: webhooks and mail, by name. PagerDuty and JSM are left
 *  out, because a report must not open an incident (ADR-279 decision 3); the server refuses them
 *  too. A channel that is switched off is still offered, marked by its kind. */
export function reportChannelOptions(channels: readonly NotificationChannel[]): CheckItem[] {
  return channels
    .filter((c) => c.kind === 'webhook' || c.kind === 'email')
    .map((c) => ({ key: c.id, label: c.name, detail: c.kind }))
    .sort((a, b) => a.label.localeCompare(b.label));
}

const EVERY_DAY = [0, 1, 2, 3, 4, 5, 6];

/** A stored schedule as the dialog reads it. */
type StoredCadence = {
  frequency: Cadence;
  day_of_week?: number | null;
  days_of_week?: number[] | null;
} | null;

/** What the schedule dialog opens on (ADR-279 decision 10). Daily ticks the days it runs on (all
 *  seven when none are named); weekly picks its one day. A weekly row holding several days, which
 *  only the build before this one could write, opens as daily on those days - what it meant. */
export function dialogStart(s: StoredCadence): {
  frequency: Cadence;
  dailyDays: number[];
  weeklyDay: number;
} {
  const named = normalizeDays(s?.days_of_week ?? []);
  const weeklyDay = s?.day_of_week ?? named[0] ?? 1;
  if (!s) return { frequency: 'daily', dailyDays: EVERY_DAY, weeklyDay };
  const legacySet = s.frequency === 'weekly' && named.length > 1;
  return {
    frequency: legacySet ? 'daily' : s.frequency,
    dailyDays:
      (s.frequency === 'daily' || legacySet) && named.length > 0 ? named : EVERY_DAY,
    weeklyDay,
  };
}

/** The day fields a save sends, or null when a daily schedule has no day ticked. Every day is
 *  sent as no list, so an older core reads it as plain daily. */
export function dayFieldsToSave(
  frequency: Cadence,
  dailyDays: Iterable<number>,
  weeklyDay: number,
): { day_of_week: number | null; days_of_week: number[] | null } | null {
  switch (frequency) {
    case 'daily': {
      const set = normalizeDays(dailyDays);
      if (set.length === 0) return null;
      return { day_of_week: null, days_of_week: set.length === 7 ? null : set };
    }
    case 'weekly':
      return { day_of_week: weeklyDay, days_of_week: null };
    case 'monthly':
    case 'unknown':
      return { day_of_week: null, days_of_week: null };
  }
}

/** The channel ids a save sends: the ticked ones the dialog can still offer. A channel deleted, or
 *  made a kind that cannot take a report, since the schedule was saved has no box to untick, so it
 *  is dropped here rather than sent back on every save. While the list has not answered (or is
 *  empty), nothing is known about which ids are gone, so the selection is kept as it is. */
export function channelsToSave(
  selected: Iterable<string>,
  offered: readonly CheckItem[],
): string[] {
  const ids = [...selected];
  if (offered.length === 0) return ids;
  const known = new Set(offered.map((o) => o.key));
  return ids.filter((id) => known.has(id));
}
