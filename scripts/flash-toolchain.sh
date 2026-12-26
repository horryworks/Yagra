#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build the compiler image the flash scripts run cargo in: the `flash-toolchain` stage of
# docker/yagra-rust.Dockerfile. Run from the repo root.
#
# A dockerd without buildx cannot parse that Dockerfile at all (its `build` stage uses
# `RUN --mount`), although the two stages wanted here use nothing special. On such a machine the two
# stages are cut out of the same file and built alone, so there is still one copy of the recipe.
set -euo pipefail

BUILDER=${BUILDER:-yagra-builder:1.90}
FILE=docker/yagra-rust.Dockerfile

if docker buildx version >/dev/null 2>&1; then
  docker build -f "$FILE" --target flash-toolchain -t "$BUILDER" . >/dev/null
  exit 0
fi

stages=$(sed -n '/^FROM .* AS toolchain$/,/^FROM toolchain AS build$/p' "$FILE" | sed '$d')
grep -q '^FROM toolchain AS flash-toolchain$' <<<"$stages" \
  || { echo "flash-toolchain: the toolchain stages were not found in $FILE" >&2; exit 1; }
printf '%s\n' "$stages" | DOCKER_BUILDKIT=0 docker build -t "$BUILDER" - >/dev/null
