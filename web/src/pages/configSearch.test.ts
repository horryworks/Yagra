// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { canSearch, MAX_CHARS, searchedWords } from './configSearch';

describe('config search', () => {
  it('sends what the server takes, counting characters after the trim', () => {
    expect(canSearch(' a ')).toBe(false);
    expect(canSearch('ab')).toBe(true);
    expect(canSearch('x'.repeat(MAX_CHARS))).toBe(true);
    expect(canSearch('x'.repeat(MAX_CHARS + 1))).toBe(false);
  });

  it('reads the words of a search entry and of nothing else', () => {
    expect(searchedWords({ words: 'ntp server' })).toBe('ntp server');
    for (const other of [null, undefined, 'ntp', {}, { words: 3 }, { words: 'a' }]) {
      expect(searchedWords(other)).toBeNull();
    }
  });
});
