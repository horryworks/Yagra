// SPDX-License-Identifier: AGPL-3.0-only
// The addresses Settings ▸ About points at.

export const REPOSITORY = 'https://github.com/horryworks/Yagra';
const WEBSITE = 'https://yagra.dev';

/** A page of the product site: English at the root, Japanese under /ja. */
export function siteUrl(language: string, path: string): string {
  return `${WEBSITE}${language.startsWith('ja') ? '/ja' : ''}${path}`;
}

/** What a tile prints under its name: the address without the scheme or the last slash. */
export function shownUrl(url: string): string {
  return url.replace(/^https:\/\//, '').replace(/\/$/, '');
}
