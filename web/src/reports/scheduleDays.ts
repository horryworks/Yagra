// SPDX-License-Identifier: AGPL-3.0-only
// What a sent report says about itself on screen, and the language a new schedule writes in
// (ADR-279). The weekday half is `lib/cadence.ts`, beside the cadence label that reads it.

import type { Tone } from '../components/ui/Badge';
import type { CheckItem } from '../components/ui/CheckList';
import type { MessageLanguage, NotificationChannel, ReportDeliveryState } from '../types/api';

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
