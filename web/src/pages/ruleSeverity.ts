// SPDX-License-Identifier: AGPL-3.0-only
// A routing rule's severity (ADR-277 Inc.2): the lowest severity it takes. A rule takes that one
// and every one above it, so a Warning rule also takes Critical and Unreachable, and Info takes
// everything — the same as naming none, which is why the editor does not offer it.
//
// Kept out of the `.tsx` so a test can reach it (`tsxJudgement.test.ts`). `ruleTakes` is the WebUI's
// copy of core's `Severity::routes_to`; both run `fixtures/ruleSeverity.cases.json`.

import i18n from '../i18n';
import { SEVERITY_TONE, severityLabel } from '../lib/format';
import type { Tone } from '../components/ui/Badge';
import { SEVERITIES, type RoutingRule, type Severity, type TakenFirst } from '../types/api';

/** The severities a rule can be set to in the editor, worst first. Info is not one: it takes every
 *  alert, which is what "Any severity" already says. */
export const RULE_SEVERITIES = ['unreachable', 'critical', 'warning'] as const satisfies readonly Severity[];

export type RuleSeverity = (typeof RULE_SEVERITIES)[number];

/** Whether a rule set to `rule` (none = any) takes an alert of `alert`: that severity and every one
 *  above it. */
export function ruleTakes(rule: Severity | null | undefined, alert: Severity): boolean {
  if (!rule) return true;
  return SEVERITIES.indexOf(alert) >= SEVERITIES.indexOf(rule);
}

/** The editor's value for a stored rule. A rule stored as `info` takes everything (core stores a
 *  new one as none), so it opens as "Any severity" rather than as a value the list does not offer. */
export function ruleSeverityValue(s: Severity | null | undefined): '' | RuleSeverity {
  return s && s !== 'info' ? s : '';
}

/** The words for a rule's severity in the list: "Unreachable" (the top takes only itself),
 *  "Critical or above", "Warning or above", or the list's "any" word for none and for `info`. */
export function ruleSeverityLabel(s: Severity | null | undefined): string {
  const v = ruleSeverityValue(s);
  if (v === '') return i18n.t('alertsConfig:routing.rules.any');
  if (v === 'unreachable') return severityLabel(v);
  return i18n.t('alertsConfig:routing.orAbove', { label: severityLabel(v) });
}

/** The badge tone for a rule's severity: the severity's own, or neutral for any. */
export function ruleSeverityTone(s: Severity | null | undefined): Tone {
  const v = ruleSeverityValue(s);
  return v === '' ? 'neutral' : SEVERITY_TONE[v];
}

/** The rule placed above `ruleId` that takes its alerts first on the nodes both reach, with how many
 *  nodes that is (ADR-277 Inc.2 decision 14); `null` when none does, or when the taker is not in
 *  `rules` (the list and the coverage were read at different moments). */
export function takenFirstBy(
  takenFirst: readonly TakenFirst[],
  rules: readonly RoutingRule[],
  ruleId: string,
): { rule: RoutingRule; nodes: number } | null {
  const hit = takenFirst.find((x) => x.rule_id === ruleId);
  const rule = hit ? rules.find((r) => r.id === hit.by_rule_id) : undefined;
  return hit && rule ? { rule, nodes: hit.node_count } : null;
}
