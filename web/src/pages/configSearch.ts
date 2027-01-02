// SPDX-License-Identifier: AGPL-3.0-only
// What the config search page may send, and what it was asked for (ADR-301). The server checks the
// same lengths (`api/config_search.rs`); here they only decide whether the button can be pressed.

const MIN_CHARS = 2;
export const MAX_CHARS = 200;

export function canSearch(text: string): boolean {
  const n = [...text.trim()].length;
  return n >= MIN_CHARS && n <= MAX_CHARS;
}

/** The words a history entry carries, or `null` for one that is not a search. */
export function searchedWords(state: unknown): string | null {
  if (typeof state !== 'object' || state === null || !('words' in state)) return null;
  const { words } = state;
  return typeof words === 'string' && canSearch(words) ? words : null;
}
