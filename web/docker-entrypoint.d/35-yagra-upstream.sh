#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
#
# Render the `yagra_core` upstream nginx.conf includes: where core is, and whether nginx looks the
# address up again while it runs.
#
# nginx resolves a plain upstream name once, when it starts. Recreating or restarting core can give
# it a new container address, and a web container left running then answered 502 to every API call
# while serving the page itself perfectly. `resolve` makes nginx ask again.
#
# Only on Docker's embedded DNS, which answers the bare name `core`. nginx's own resolver does not
# apply the `search` domains of /etc/resolv.conf, so elsewhere (Kubernetes) the short name would stop
# resolving altogether; there the name is looked up once by the system resolver.
#
# Runs in both TLS modes, before 40-yagra-tls.sh. `COPY --chmod=0755` in docker/web.Dockerfile is
# what makes it run at all (see the note in that script).
set -eu

UPSTREAM_CONF=/etc/nginx/yagra-upstream.conf
RESOLV_CONF=/etc/resolv.conf
DOCKER_DNS=127.0.0.11

log() { echo "35-yagra-upstream: $*"; }

if grep -Eq "^nameserver[[:space:]]+127\.0\.0\.11([[:space:]]|\$)" "$RESOLV_CONF" 2>/dev/null; then
    # `keepalive 0`: a new connection per request, as without an upstream block. A kept connection
    # to a core that has gone away would fail the next request sent on it.
    cat >"$UPSTREAM_CONF" <<EOF
upstream yagra_core {
    zone yagra_core 64k;
    resolver $DOCKER_DNS valid=5s;
    resolver_timeout 3s;
    server core:8080 resolve;
    keepalive 0;
}
EOF
    log "core's address is looked up again every 5s"
else
    printf 'upstream yagra_core {\n    server core:8080;\n    keepalive 0;\n}\n' >"$UPSTREAM_CONF"
    log "no Docker DNS in $RESOLV_CONF - core's address is looked up once, at start"
fi
