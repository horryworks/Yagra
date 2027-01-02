// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { ConfigRuleInput, ConfigRuleView } from '../types/api';
import { canSave, modelChoices, newAlerts, NEW_RULE, notifyOf, ruleInput, trialOf } from './configRules';

const rule = (over: Partial<ConfigRuleInput> = {}): ConfigRuleInput => ({
  ...NEW_RULE,
  name: 'no telnet',
  line: 'transport input telnet',
  ...over,
});
const counts = { passed: 228, violations: 12, undecided: 1, not_checked: 5 };

describe('config rule form', () => {
  it('sends back every field of a stored rule, and nothing that is not one', () => {
    const input = rule({ must_exist: true, models: ['ios'], group_id: 'g', severity: 'critical' });
    const stored: ConfigRuleView = { id: 'r', ...input, ...counts };
    expect(ruleInput(stored)).toEqual(input);
  });

  it('tries a line only once it can be looked for', () => {
    expect(trialOf(rule({ line: ' x ' }))).toBeNull();
    expect(trialOf(rule({ line: ' ip http server ' }))?.line).toBe('ip http server');
    expect(canSave(rule({ name: '  ' }))).toBe(false);
    expect(canSave(rule())).toBe(true);
  });

  it('counts the alerts saving opens, and none for a rule that alerted already', () => {
    const on = rule({ severity: 'warning' });
    expect(newAlerts(null, on, counts)).toBe(12);
    expect(newAlerts(null, rule(), counts)).toBe(0);
    expect(newAlerts(rule(), on, counts)).toBe(12);
    expect(newAlerts(on, rule({ severity: 'critical' }), counts)).toBe(0);
    expect(newAlerts(rule({ severity: 'warning', enabled: false }), on, counts)).toBe(12);
    expect(newAlerts(null, rule({ severity: 'warning', enabled: false }), counts)).toBe(0);
  });

  it('offers a model the rule names though no device uses it now', () => {
    expect(modelChoices(['vrp', 'ios'], ['nxos', 'ios'])).toEqual(['ios', 'nxos', 'vrp']);
  });

  it('a switched-off rule tells nobody, whatever its severity', () => {
    expect(notifyOf(rule({ severity: 'critical', enabled: false }))).toBe('off');
    expect(notifyOf(rule({ severity: 'critical' }))).toBe('critical');
    expect(notifyOf(rule())).toBe('list');
  });
});
