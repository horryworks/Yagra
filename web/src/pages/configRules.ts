// SPDX-License-Identifier: AGPL-3.0-only
// Judgement for Nodes ▸ Config rules (ADR-301 stage 2): the form, what may be sent, and the list's
// filters. The server checks the same things (`api/config_rules.rs`).

import type { TFunction } from 'i18next';
import type { ColumnFilterSpec } from '../lib/columnFilter';
import { severityLabel } from '../lib/format';
import type { ConfigRuleCounts, ConfigRuleInput, ConfigRuleView, Severity } from '../types/api';
import { canSearch } from './configSearch';

/** What a config rule's alert may be. */
export const CONFIG_RULE_SEVERITIES = ['warning', 'critical'] as const satisfies readonly Severity[];
export type ConfigRuleSeverity = (typeof CONFIG_RULE_SEVERITIES)[number];

export const NEW_RULE: ConfigRuleInput = {
  name: '',
  enabled: true,
  line: '',
  must_exist: false,
  from_line_start: true,
  models: [],
  group_id: null,
  severity: null,
};

/** Every editable field of a stored rule, ready to submit again unchanged. */
export function ruleInput(r: ConfigRuleView): ConfigRuleInput {
  return {
    name: r.name,
    enabled: r.enabled,
    line: r.line,
    must_exist: r.must_exist,
    from_line_start: r.from_line_start,
    models: r.models,
    group_id: r.group_id,
    severity: r.severity,
  };
}

/** The part of a rule that decides its answer, or `null` while its line cannot be looked for. */
export function trialOf(r: ConfigRuleInput) {
  if (!canSearch(r.line)) return null;
  return {
    line: r.line.trim(),
    must_exist: r.must_exist,
    from_line_start: r.from_line_start,
    models: r.models,
    group_id: r.group_id,
  };
}

export function canSave(r: ConfigRuleInput): boolean {
  return r.name.trim() !== '' && canSearch(r.line);
}

const alerts = (r: ConfigRuleInput) => r.enabled && r.severity !== null;

/** How many alerts saving opens at once: none for a rule that only lists, or that alerted before. */
export function newAlerts(
  was: ConfigRuleInput | null,
  now: ConfigRuleInput,
  counts: ConfigRuleCounts,
): number {
  return alerts(now) && !(was !== null && alerts(was)) ? counts.violations : 0;
}

/** The models to offer: those the fleet's backups use, and those the rule already names. */
export function modelChoices(inUse: readonly string[], picked: readonly string[]): string[] {
  return [...new Set([...inUse, ...picked])].sort();
}

/** How a rule tells: its severity, in the list only, or not at all while it is switched off. */
export function notifyOf(r: ConfigRuleInput): ConfigRuleSeverity | 'list' | 'off' {
  if (!r.enabled) return 'off';
  return r.severity === 'warning' || r.severity === 'critical' ? r.severity : 'list';
}

export function notifyLabel(t: TFunction, r: ConfigRuleInput): string {
  const how = notifyOf(r);
  return how === 'off' || how === 'list' ? t(`configRules.notify.${how}`) : severityLabel(how);
}

/** What each column's filter reads off a row. */
export function configRuleFilters(t: TFunction): Record<string, ColumnFilterSpec<ConfigRuleView>> {
  return {
    name: {
      kind: 'text',
      modes: ['contains', 'regex'],
      readText: (r) => [r.name],
      containsSemantics: 'substring',
      placeholder: t('configRules.cols.name'),
    },
    line: {
      kind: 'text',
      modes: ['contains', 'regex'],
      readText: (r) => [r.line],
      containsSemantics: 'substring',
      placeholder: t('configRules.cols.line'),
    },
    notify: {
      kind: 'enum',
      options: [
        { value: 'list', label: t('configRules.notify.list') },
        ...CONFIG_RULE_SEVERITIES.map((s) => ({ value: s, label: severityLabel(s) })),
        { value: 'off', label: t('configRules.notify.off') },
      ],
      readValue: notifyOf,
      allLabel: t('configRules.notify.all'),
      counts: 'client',
    },
  };
}
