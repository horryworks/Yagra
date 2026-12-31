// SPDX-License-Identifier: AGPL-3.0-only
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const read = (path: string) =>
  readFileSync(new URL(path, import.meta.url), 'utf8')
    .split('\n')
    .filter((line) => !line.trim().startsWith('#'))
    .join('\n');

/**
 * nginx looks core's address up again only through the `yagra_core` upstream. A `proxy_pass` that
 * names `core:8080` itself holds the address core had when nginx started, and answers 502 once core
 * moves, with the page still loading and nothing else failing.
 */
describe('the web edge follows core to a new address', () => {
  it('sends every proxied location through the upstream', () => {
    const targets = [...read('../nginx.conf').matchAll(/proxy_pass\s+(\S+?);/g)].map((m) => m[1]);
    expect(targets.length).toBeGreaterThanOrEqual(4);
    expect(targets.filter((t) => !/^http:\/\/yagra_core(\/|$)/.test(t))).toEqual([]);
  });

  it('includes the file the entrypoint renders, which asks for the address again', () => {
    const script = read('../docker-entrypoint.d/35-yagra-upstream.sh');
    expect(read('../nginx.conf')).toContain('include /etc/nginx/yagra-upstream.conf;');
    expect(script).toContain('UPSTREAM_CONF=/etc/nginx/yagra-upstream.conf');
    expect(script).toContain('server core:8080 resolve;');
    expect(script).toMatch(/resolver \$DOCKER_DNS valid=\d+s;/);
  });

  it('is executable in the image, or nginx skips it in silence', () => {
    expect(read('../../docker/web.Dockerfile')).toMatch(
      /COPY --chmod=0755 docker-entrypoint\.d\/35-yagra-upstream\.sh /,
    );
  });
});
