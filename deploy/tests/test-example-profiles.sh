#!/usr/bin/env bash
# The example profiles don't name the base image, which has no agent.
set -u
root="$(cd "$(dirname "$0")/../.." && pwd)"
fail=0
for profile in "$root"/deploy/examples/*/workerprofile.yaml; do
    name="$(basename "$(dirname "$profile")")"
    if grep -q 'image: ghcr.io/dorskfr/cctui-worker:' "$profile"; then
        printf '  FAIL %s names the base image\n' "$name"; fail=1
    else
        printf '  ok   %s\n' "$name"
    fi
done
exit "$fail"
