#!/usr/bin/env bash
set -euo pipefail

guard="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-pr-base.sh"
failures=0
check() {
  local name="$1"; shift
  if "$@"; then echo "ok   — $name"; else echo "FAIL — $name"; failures=$((failures + 1)); fi
}
passes() { bash "$guard" "$@" >/dev/null 2>&1; }
fails() { ! bash "$guard" "$@" >/dev/null 2>&1; }

check "a version branch may target main" passes main 0.36.0
check "a 1.x version branch may target main" passes main 1.0.0
check "a Dependabot branch may target main" passes main dependabot/cargo/serde-1.0.300
check "a wave branch may not target main" fails main wave/0.36.0-beta.10
check "a feature branch may not target main" fails main fix-thing
check "a branch named like main's prefix may not target main" fails main main-hotfix
check "any branch may target a version branch" passes 0.36.0 wave/0.36.0-beta.10

[ "$failures" -eq 0 ] || { echo "$failures check(s) failed" >&2; exit 1; }
