// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import type { ConfigBackupPlanNode } from '../types/api';
import { autoSaveOwed, sharedPick, switchOnOf } from './configBackupPlan';

const node = (id: string, over: Partial<ConfigBackupPlanNode> = {}): ConfigBackupPlanNode => ({
  node_id: id,
  name: id,
  enabled: false,
  configured: false,
  model: 'ios',
  ...over,
});
const plan = {
  nodes: [
    node('on', { enabled: true, configured: true }),
    node('stopped', { configured: true }),
    node('fresh'),
    node('bare', { model: null }),
    node('bare-stopped', { model: null, configured: true }),
  ],
  not_devices: 1,
  models: ['ios', 'vrp'],
  save_models: ['vrp'],
};

describe('what the dialog switches on', () => {
  it('leaves out a node with no model until one is picked for it', () => {
    const none = switchOnOf(plan, {});
    expect(none.ids).toEqual(['stopped', 'fresh']);
    expect(none.unmodelled.map((n) => n.node_id)).toEqual(['bare', 'bare-stopped']);
    expect(none).toMatchObject({ models: {}, keeping: 1, fresh: 1, already: 1 });

    const picked = switchOnOf(plan, { bare: 'vrp', 'bare-stopped': '' });
    expect(picked.ids).toEqual(['stopped', 'fresh', 'bare']);
    expect(picked).toMatchObject({ models: { bare: 'vrp' }, keeping: 1, fresh: 2 });
  });

  it('counts the ones a save command is known for, a picked model included', () => {
    expect(switchOnOf(plan, {}).saveable).toBe(0);
    expect(switchOnOf(plan, { bare: 'vrp', 'bare-stopped': 'ios' }).saveable).toBe(1);
  });

  it('sends no model for a node whose model is known', () => {
    expect(switchOnOf(plan, { fresh: 'vrp' }).models).toEqual({});
  });

  it('owes automatic save to the nodes that were switched on and can be saved', () => {
    const picks = { bare: 'vrp', 'bare-stopped': 'ios' };
    expect(autoSaveOwed(plan, picks, ['fresh', 'bare', 'bare-stopped'])).toEqual(['bare']);
    // Not one the server left alone, however the dialog had it.
    expect(autoSaveOwed(plan, picks, ['fresh'])).toEqual([]);
  });

  it('says which pick the rows share, and that they differ', () => {
    const rows = switchOnOf(plan, {}).unmodelled;
    expect(sharedPick(rows, {})).toBe('');
    expect(sharedPick(rows, { bare: 'vrp', 'bare-stopped': 'vrp' })).toBe('vrp');
    expect(sharedPick(rows, { bare: 'vrp' })).toBeNull();
  });
});
