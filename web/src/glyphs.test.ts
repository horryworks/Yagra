// SPDX-License-Identifier: AGPL-3.0-only
// A cross, a tick, a caret or a gear on a screen is an icon from `components/ui/icons.tsx`, never a
// character. A character takes its shape, size and height from whichever font the reader has, so it
// sits off the middle of the text beside it, and some are drawn as colour emoji.
//
// What stays a character: an arrow or a sign inside a sentence or a value ("3 down now -> 1
// notification", "x1.5"), and text that cannot hold a drawing (a canvas, a tooltip, an <option>).

import { describe, expect, it } from 'vitest';
import { flattenStrings, loadLocales } from './testSupport/locales';
import { SRC, readSources } from './testSupport/sources';

/** Shapes that are only ever a mark. */
const MARK = /[◀▶▸▾▲▼◆○●✓✕✗✎⚙⋮⌄⊘◷▤⤡⤢↗‹›«»＋⚠\u{1F300}-\u{1FAFF}]/gu;
/** Shapes that are fine inside a sentence, and a mark when they stand alone. */
const ALONE = /(?:>|^)\s*([×→←])\s*(?:<|$)|\{'([×→←])'\}/gm;

/** Files that keep one, with the reason. Checked both ways. */
const ALLOWED: Record<string, string> = {
  'components/MetricChart/mirror.ts': 'an axis label, drawn by a canvas',
  'components/ui/SecretInput.tsx': 'the dots of a hidden password, as the browser draws them',
};

/** The source without its comments, with every line kept in place. */
function code(src: string): string {
  return src
    .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
    .replace(/(^|\s)\/\/.*$/gm, '$1');
}

function marksIn(src: string): string[] {
  const text = code(src);
  return [...(text.match(MARK) ?? []), ...[...text.matchAll(ALONE)].map((m) => m[1] ?? m[2])];
}

describe('marks are drawn, not typed', () => {
  const files = readSources(SRC, { exts: ['.ts', '.tsx', '.css'], skipDirs: ['testSupport', 'api'] });

  it('tells a mark from a sentence', () => {
    expect(marksIn('<button>\n  ×\n</button>')).toEqual(['×']);
    expect(marksIn('<span>→</span>')).toEqual(['→']);
    expect(marksIn("{open ? '▾' : '▸'}")).toEqual(['▾', '▸']);
    expect(marksIn("content: '✓';")).toEqual(['✓']);
    expect(marksIn("{t('view')} {'→'}")).toEqual(['→']);
    expect(marksIn('// the ▾ beside it\n/* ✕ */ const a = `${x} × ${y}`;')).toEqual([]);
  });

  it('finds none outside the allowed files', () => {
    expect(files.length).toBeGreaterThan(400);
    const found = files.filter(([, text]) => marksIn(text).length > 0).map(([path]) => path);
    expect(found.sort()).toEqual(Object.keys(ALLOWED).sort());
  });

  it('finds none in the words of a screen', () => {
    const hits: string[] = [];
    for (const [ns, { en, ja }] of Object.entries(loadLocales())) {
      // (A full-width plus inside a Japanese sentence joins two words.)
      // Generated from `metric_meaning.rs`, which API clients read as text; `WarnText` draws it.
      if (ns === 'metricMeanings') continue;
      for (const [lang, json] of [['en', en], ['ja', ja]] as const)
        for (const [key, value] of Object.entries(flattenStrings(json)))
          if (value.replace(/(?!^)＋/g, '').match(MARK) || /(^|\s)→$/.test(value)) hits.push(`${lang} ${ns}:${key}`);
    }
    expect(hits).toEqual([]);
  });
});
