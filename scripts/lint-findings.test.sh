#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
failures=0

check() {
  local name="$1" want="$2" got=0
  printf '%b' "$3" >"$tmp/log"
  bash "$here/lint-findings.sh" "$tmp/log" >"$tmp/out" 2>&1 || got=$?
  if [ "$got" -eq "$want" ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name: exit $got, want $want"
    sed 's/^/       /' "$tmp/out"
    failures=$((failures + 1))
  fi
}

compiled='   Compiling cctui-tui v0.1.0 (/w/crates/cctui-tui)\n'
coloured='\033[1m\033[92m   Compiling\033[0m cctui-tui v0.1.0 (/w/crates/cctui-tui)\n'
finding='warning: `cctui-tui` (bin "cctui" test) generated 1 warning\n'
# As cargo printed it in a CI job that passed in spite of it.
coloured_finding='\033[1m\033[33mwarning\033[0m\033[1m:\033[0m `cctui-tui` (bin "cctui" test) generated 1 warning\n'

check "a clean build passes" 0 "$compiled"
check "a clean coloured build passes" 0 "$coloured"
check "a finding fails" 1 "$compiled$finding"
check "a coloured finding fails" 1 "$coloured$coloured_finding"
check "several findings fail" 1 "${compiled}warning: \`cctui-server\` (lib test) generated 5 warnings (2 duplicates)\n"
check "a warning of cargo itself passes" 0 "${compiled}warning: unused manifest key: package.x\n"
check "a proc macro's note passes" 0 "${compiled}warning: failed to parse serde attribute\n"
check "an empty log fails" 1 ""
check "a log without a workspace crate fails" 1 '   Compiling serde v1.0.0\n'

[ "$failures" -eq 0 ] || exit 1
echo "all lint-findings cases passed"
