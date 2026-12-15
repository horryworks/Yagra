// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import i18n from '../i18n';
import { flowFilters } from '../components/NodeDetail/flowTabFilters';
import {
  addFlowValue,
  EXPORTER_STALE_MS,
  FLOW_VIEWS,
  exporterFlowTabPath,
  exporterIsStale,
  flowViewOf,
  writeFlowView,
} from './flowsView';

describe('flowViewOf', () => {
  it('reads each view and falls back to the first for anything else', () => {
    for (const v of FLOW_VIEWS) {
      expect(flowViewOf(new URLSearchParams({ view: v }))).toBe(v);
    }
    expect(flowViewOf(new URLSearchParams())).toBe('exporters');
    expect(flowViewOf(new URLSearchParams({ view: 'talkers' }))).toBe('exporters');
  });

  it('round-trips through writeFlowView, and the first view stays a bare URL', () => {
    for (const v of FLOW_VIEWS) {
      const p = new URLSearchParams({ port: '443' });
      writeFlowView(p, v);
      expect(flowViewOf(p)).toBe(v);
      expect(p.get('port')).toBe('443');
    }
    const p = new URLSearchParams({ view: 'as' });
    writeFlowView(p, 'exporters');
    expect(p.toString()).toBe('');
  });
});

describe('addFlowValue', () => {
  const specs = flowFilters(i18n.getFixedT('en', 'nodes'));
  it('adds a value, and keeps one that is already there', () => {
    expect(addFlowValue('', '443', specs.port)).toBe('443');
    expect(addFlowValue('80', '443', specs.port)).toBe('80,443');
    expect(addFlowValue('80,443', '443', specs.port)).toBe('80,443');
    expect(addFlowValue('', '192.0.2.1', specs.peer)).toBe('192.0.2.1');
  });
});

describe('exporters', () => {
  it('links an exporter to its Flow tab', () => {
    expect(exporterFlowTabPath('abc')).toBe('/nodes/abc?tab=flow');
  });

  it('reads as stopped only past the threshold', () => {
    const now = 10_000_000;
    expect(exporterIsStale(now - EXPORTER_STALE_MS, now)).toBe(false);
    expect(exporterIsStale(now - EXPORTER_STALE_MS - 1, now)).toBe(true);
    expect(exporterIsStale(now - 60_000, now)).toBe(false);
  });
});
