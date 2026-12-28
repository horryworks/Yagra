// SPDX-License-Identifier: AGPL-3.0-only
// ADR-294: one thing has one name on the screen.
//
// The boxes in the inventory tree were called "group" in some strings and "folder" in others, in
// both languages. ADR-209 settled the wording once and nothing checked it, so it was mixed again
// two months later. This reads every string of both locales and refuses a retired word.
//
// A retired word that is right somewhere because it names a DIFFERENT thing (an LDAP group, a PoE
// group) is listed in `OTHER_MEANING` with what it names. A row nothing uses any more fails too, so
// the table cannot outlive its reasons.
import { describe, expect, it } from 'vitest';
import { flattenStrings, loadLocales } from './testSupport/locales';

type Lang = 'en' | 'ja';

interface Retired {
  lang: Lang;
  word: RegExp;
  use: string;
}

/** `{{placeholders}}` are removed before matching: they are code, not text. */
const RETIRED: Retired[] = [
  { lang: 'en', word: /\b(sub)?groups?\b|\bungrouped\b/i, use: 'folder / subfolder / No folder' },
  { lang: 'ja', word: /(?<!ポーリン)グループ(?!化)/, use: 'フォルダ' },
  { lang: 'ja', word: /フォルダー/, use: 'フォルダ' },
  { lang: 'en', word: /\bsweep(s|ing)?\b|\bswept\b/i, use: 'scan' },
  { lang: 'ja', word: /掃引/, use: 'スキャン' },
  { lang: 'en', word: /\bIP prefix(es)?\b/i, use: 'IP range' },
  { lang: 'en', word: /neighbour/i, use: 'neighbor' },
  { lang: 'ja', word: /拠点/, use: 'サイト' },
  // The Settings page, renamed because only one of its five cards is a default (ADR-055 Inc.13).
  { lang: 'en', word: /\bmonitoring defaults\b/i, use: 'Monitoring settings' },
  { lang: 'ja', word: /監視の?既定値/, use: '監視の設定' },
];

/** `<namespace>:<key or key prefix>` → what the retired word names there. */
const OTHER_MEANING: Record<string, string> = {
  'settings-auth:': 'a group in the LDAP directory or the identity provider',
  'access:users.kindInfo.ldap.info': 'a group in the LDAP directory',
  'metricMeanings:poe_power_capacity_w': 'a PoE group of the switch (pethMainPseGroupIndex)',
  'metricMeanings:poe_power_used_pct': 'a PoE group of the switch (pethMainPseGroupIndex)',
  'monitoring:duplicates.': 'a set of nodes that look like one device',
  'alertsConfig:routing.template.vars.grouped_count.desc': 'the verb: an outage groups its nodes',
  'nodes:flowsPage.viewAria': 'the verb: group the rows by',
  'troubleshoot:report.event_flap.groupBy': 'the verb: group the rows by',
  'system:integrations.census.desc': 'Yagra Census calls its places 拠点',
  'system:census.': 'Yagra Census calls its places 拠点',
};

const visible = (text: string) => text.replace(/\{\{.*?\}\}/g, '');

const strings = Object.entries(loadLocales()).flatMap(([ns, byLang]) =>
  (['en', 'ja'] as const).flatMap((lang) =>
    Object.entries(flattenStrings(byLang[lang])).map(([key, text]) => ({
      lang,
      id: `${ns}:${key}`,
      text,
    })),
  ),
);

const hits = strings.flatMap((s) =>
  RETIRED.filter((r) => r.lang === s.lang && r.word.test(visible(s.text))).map((r) => ({
    ...s,
    use: r.use,
  })),
);

const rowsFor = (id: string) => Object.keys(OTHER_MEANING).filter((row) => id.startsWith(row));

describe('one thing has one name on the screen', () => {
  it('read the locales it is supposed to be reading', () => {
    expect(strings.length).toBeGreaterThan(5000);
  });

  it('tells a retired word from its look-alikes', () => {
    const refused = (lang: Lang, text: string) =>
      RETIRED.some((r) => r.lang === lang && r.word.test(visible(text)));
    for (const text of ['Add group', 'No subgroups', 'Stop sweep', 'IP prefixes', 'a neighbour'])
      expect(refused('en', text), text).toBe(true);
    for (const text of ['グループを追加', 'サブグループ', 'フォルダー', '拠点ごと'])
      expect(refused('ja', text), text).toBe(true);
    for (const text of ['Grouped nodes', 'Alert grouping', 'sysObjectID prefix', '{{group}}'])
      expect(refused('en', text), text).toBe(false);
    for (const text of ['ポーリングループ', 'グループ化', 'フォルダを追加'])
      expect(refused('ja', text), text).toBe(false);
  });

  it('uses no retired word', () => {
    const wrong = hits
      .filter((h) => rowsFor(h.id).length === 0)
      .map((h) => `${h.lang} ${h.id}: "${h.text}" — say ${h.use}`);
    expect(wrong).toEqual([]);
  });

  it('lists no exception that nothing needs', () => {
    const used = new Set(hits.flatMap((h) => rowsFor(h.id)));
    expect(Object.keys(OTHER_MEANING).filter((row) => !used.has(row))).toEqual([]);
  });
});
