#!/usr/bin/env bash
# Runs the step of .github/workflows/main-source.yml as it is written there.
set -euo pipefail

workflow="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/.github/workflows/main-source.yml"
step="$(awk 'on { print } /^        run: \|$/ { on = 1 }' "$workflow")"
[ -n "$step" ] || { echo "no step found in $workflow" >&2; exit 1; }

failures=0
check() {
  local want="$1" repo="$2" ref="$3" got=passes
  REPO=acme/widgets HEAD_REPO="$repo" HEAD_REF="$ref" bash -e -c "$step" >/dev/null 2>&1 || got=fails
  if [ "$got" = "$want" ]; then echo "ok   — $ref of ${repo:-a deleted fork} $want"
  else echo "FAIL — $ref of ${repo:-a deleted fork}: $got, not $want"; failures=$((failures + 1)); fi
}

check passes acme/widgets 0.38.0
check passes acme/widgets 1.0.12
check fails alice/widgets 0.38.0
check fails "" 0.38.0
check fails acme/widgets 0.38.0-beta.3
check fails acme/widgets 0.38
check fails acme/widgets wave/0.38.0
check fails acme/widgets fix-thing
check fails acme/widgets dependabot/cargo/serde-1.0.300

[ "$failures" -eq 0 ] || { echo "$failures check(s) failed" >&2; exit 1; }
