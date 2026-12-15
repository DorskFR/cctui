#!/usr/bin/env bash
# Every agent in a worker image built from deploy/examples/worker-agents with
# every switch on must run and print an x.y.z version. Which version is the
# image's business: the sample installs the latest of each.
set -euo pipefail

image="${1:-}"

fail() { echo "::error::$*" >&2; exit 1; }

[ "$#" -eq 1 ] && [ -n "$image" ] || fail "usage: $(basename "$0") <worker-image>"

docker_bin="${DOCKER:-docker}"

AGENTS=(claude codex opencode gemini qwen goose)

echo "worker image = $image"
for bin in "${AGENTS[@]}"; do
  out="$("$docker_bin" run --rm --entrypoint "$bin" "$image" --version 2>&1)" \
    || fail "could not run '$bin --version' in $image: $out"
  version="$(printf '%s\n' "$out" | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -n1 || true)"
  [ -n "$version" ] || fail "'$bin --version' in $image printed no x.y.z version: $out"
  printf '%-10s %s\n' "$bin" "$version"
done

echo "OK: every agent in $image runs and reports a version."
