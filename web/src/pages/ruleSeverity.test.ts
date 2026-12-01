// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import cases from './fixtures/ruleSeverity.cases.json';
import { SEVERITIES, type RoutingRule, type Severity } from '../types/api';
import {
  RULE_SEVERITIES,
  ruleSeverityLabel,
  ruleSeverityTone,
  ruleSeverityValue,
  ruleTakes,
  takenFirstBy,
} from './ruleSeverity';

describe('ruleTakes (ADR-277 Inc.2)', () => {
  it('answers the case table core runs too', () => {
    // Core's `Severity::routes_to` reads the same file; a new case goes there, not here.
    expect(cases.cases.length).toBeGreaterThanOrEqual(20);
    for (const c of cases.cases) {
      expect(ruleTakes(c.rule as Severity | null, c.alert as Severity), JSON.stringify(c)).toBe(c.takes);
    }
  });
});

describe('the editor and the list', () => {
  it('offers every severity but info, worst first', () => {
    expect([...RULE_SEVERITIES]).toEqual([...SEVERITIES].reverse().filter((s) => s !== 'info'));
  });

  it('opens an info rule as any, since it takes everything', () => {
    expect(ruleSeverityValue('info')).toBe('');
    expect(ruleSeverityValue(null)).toBe('');
    expect(ruleSeverityValue('warning')).toBe('warning');
  });

  it('says "or above" for every severity but the top', () => {
    expect(ruleSeverityLabel('critical')).toBe('Critical or above');
    expect(ruleSeverityLabel('warning')).toBe('Warning or above');
    expect(ruleSeverityLabel('unreachable')).toBe('Unreachable');
    expect(ruleSeverityLabel('info')).toBe(ruleSeverityLabel(null));
    expect(ruleSeverityTone(null)).toBe('neutral');
    expect(ruleSeverityTone('unreachable')).toBe('critical');
  });
});

describe('takenFirstBy', () => {
  const rule = (id: string, name: string) => ({ id, name }) as RoutingRule;
  const rules = [rule('a', 'Warnings by mail'), rule('b', 'Critical to on-call')];

  it('names the rule above that takes this one first, with its node count', () => {
    const hit = takenFirstBy([{ rule_id: 'b', by_rule_id: 'a', node_count: 12 }], rules, 'b');
    expect(hit?.rule.name).toBe('Warnings by mail');
    expect(hit?.nodes).toBe(12);
  });

  it('names nothing for a rule nobody shadows, or a taker the list no longer has', () => {
    expect(takenFirstBy([{ rule_id: 'b', by_rule_id: 'a', node_count: 1 }], rules, 'a')).toBeNull();
    expect(takenFirstBy([{ rule_id: 'b', by_rule_id: 'gone', node_count: 1 }], rules, 'b')).toBeNull();
  });
});
