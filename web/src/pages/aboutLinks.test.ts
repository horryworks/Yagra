// SPDX-License-Identifier: AGPL-3.0-only
import { describe, expect, it } from 'vitest';
import { shownUrl, siteUrl } from './aboutLinks';

describe('the About page links', () => {
  it('opens the site in the language of the screen', () => {
    expect(siteUrl('en', '/')).toBe('https://yagra.dev/');
    expect(siteUrl('ja', '/')).toBe('https://yagra.dev/ja/');
    expect(siteUrl('ja-JP', '/docs/')).toBe('https://yagra.dev/ja/docs/');
  });

  it('prints the address without the scheme or the last slash', () => {
    expect(shownUrl('https://yagra.dev/')).toBe('yagra.dev');
    expect(shownUrl('https://yagra.dev/ja/docs/')).toBe('yagra.dev/ja/docs');
  });
});
