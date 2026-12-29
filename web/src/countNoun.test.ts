// SPDX-License-Identifier: AGPL-3.0-only
// The word beside a list's result count reads right in both languages.
//
// `common:resultCountNoTotal` puts the number and the noun together: "12 events" in English,
// "<noun> 12 <counter>" in Japanese. The noun is therefore a bare noun. One that carries the
// Japanese counter itself was drawn twice ("counter events 100 counter"), and one that carries
// `{{count}}` printed the number twice. Parity cannot see either: both locales have the key.

import { describe, expect, it } from 'vitest';
import { flattenStrings, loadLocales } from './testSupport/locales';
import { codeOnly, readSources } from './testSupport/sources';

/** The i18n keys a file hands to `noun:`, with the namespaces the file reads from. */
export function countNouns(src: string): { keys: string[]; namespaces: string[] } {
  const code = codeOnly(src);
  const keys: string[] = [];
  for (const m of code.matchAll(/\bnoun:\s*\([^)]*\)\s*=>/g)) {
    // The expression ends at the first `,` or `}` outside every bracket.
    let depth = 0;
    let end = m.index + m[0].length;
    for (; end < code.length; end++) {
      const c = code[end];
      if ('({['.includes(c)) depth++;
      else if (')}]'.includes(c) && --depth < 0) break;
      else if (c === ',' && depth === 0) break;
    }
    const body = code.slice(m.index + m[0].length, end);
    for (const k of body.matchAll(/\bt\('([^']+)'/g)) keys.push(k[1]);
  }
  const namespaces = [...code.matchAll(/useTranslation\(\s*\[?\s*'([^']+)'/g)].map((m) => m[1]);
  return { keys, namespaces };
}

const COUNTER = '\u4ef6';

describe('the noun beside a result count', () => {
  const locales = loadLocales();
  const found = readSources().flatMap(([file, src]) => {
    const { keys, namespaces } = countNouns(src);
    return keys.map((key) => ({ file, key, namespaces }));
  });

  /** Every string a key can resolve to, plural forms included. */
  const strings = (lng: 'en' | 'ja', key: string, namespaces: string[]): string[] => {
    const [ns, path] = key.includes(':') ? key.split(':') : [null, key];
    return (ns ? [ns] : namespaces).flatMap((n) => {
      const flat = flattenStrings(locales[n]?.[lng] ?? {});
      return [path, `${path}_one`, `${path}_other`].flatMap((p) => (p in flat ? [flat[p]] : []));
    });
  };

  it('reads both branches of a noun, and stops at its end', () => {
    const src = `const { t } = useTranslation('alerts');
      count={{ shown: 1, noun: () => (done ? t('a.all') : t('a.some')), title: t('a.not') }}
      count={{ noun: (n) => t('common:noun.rule', { count: n }) }}`;
    expect(countNouns(src)).toEqual({
      keys: ['a.all', 'a.some', 'common:noun.rule'],
      namespaces: ['alerts'],
    });
  });

  it('finds the lists', () => {
    expect(found.length).toBeGreaterThanOrEqual(30);
  });

  it('is a bare noun in both languages', () => {
    const bad: string[] = [];
    for (const { file, key, namespaces } of found) {
      const ja = strings('ja', key, namespaces);
      const en = strings('en', key, namespaces);
      if (ja.length === 0 || en.length === 0) bad.push(`${file}: ${key} resolves to nothing`);
      for (const s of ja) {
        if (s.startsWith(COUNTER) || s.includes('{{')) bad.push(`${file}: ${key} (ja) = ${s}`);
      }
      for (const s of en) if (s.includes('{{')) bad.push(`${file}: ${key} (en) = ${s}`);
    }
    expect(bad).toEqual([]);
  });
});
