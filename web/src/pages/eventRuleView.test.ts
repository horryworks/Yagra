// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { eventTargetOf, startTargetKind, targetFields } from './eventRuleView';

const NODE = '11111111-1111-4111-8111-111111111111';
const FOLDER = '22222222-2222-4222-8222-222222222222';

const every = { node_id: null, group_id: null };
const onFolder = { node_id: null, group_id: FOLDER };
const onNode = { node_id: NODE, group_id: null };

describe('event rule targets (ADR-232)', () => {
  it('names what a rule targets', () => {
    expect(eventTargetOf(every)).toBe('global');
    expect(eventTargetOf(onFolder)).toBe('folder');
    expect(eventTargetOf(onNode)).toBe('node');
  });

  it('a new rule starts on the one kind the list is narrowed to, else on every node', () => {
    expect(startTargetKind({ target_level: 'folder' })).toBe('folder');
    expect(startTargetKind({ target_level: 'folder,node' })).toBe('global');
    expect(startTargetKind({ target_level: 'port' })).toBe('global');
    expect(startTargetKind({})).toBe('global');
  });

  it('a request names one target at most, and never an empty one', () => {
    expect(targetFields('global', NODE)).toEqual({ node_id: null, group_id: null });
    expect(targetFields('folder', FOLDER)).toEqual({ node_id: null, group_id: FOLDER });
    expect(targetFields('node', NODE)).toEqual({ node_id: NODE, group_id: null });
    expect(targetFields('node', '')).toEqual({ node_id: null, group_id: null });
  });
});
