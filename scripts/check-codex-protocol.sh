#!/usr/bin/env bash
# Every method in contract::CLIENT_METHODS and contract::SERVER_REQUESTS must be
# in a codex app-server schema bundle (`codex app-server generate-json-schema`,
# stable methods only). CI runs it on the latest codex release's bundle.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bundle="${1:-$repo_root/crates/cctui-daemon/src/adapters/codex/schema/codex_app_server_protocol.schemas.json}"
contract="${2:-$repo_root/crates/cctui-daemon/src/adapters/codex/contract.rs}"

fail() { echo "::error::$*" >&2; exit 1; }

[ -f "$bundle" ]   || fail "schema bundle not found: $bundle"
[ -f "$contract" ] || fail "contract file not found: $contract"

const_list() {
  awk -v name="$1" '
    $0 ~ "pub const " name ": &\\[&str\\] = &\\[" { inlist = 1; next }
    inlist && /^\];/ { exit }
    inlist { if (match($0, /"[^"]+"/)) print substr($0, RSTART + 1, RLENGTH - 2) }
  ' "$contract"
}

methods="$(const_list CLIENT_METHODS; const_list SERVER_REQUESTS)"
[ -n "$(const_list CLIENT_METHODS)" ]  || fail "no CLIENT_METHODS in $contract"
[ -n "$(const_list SERVER_REQUESTS)" ] || fail "no SERVER_REQUESTS in $contract"

known="$(jq -r '[.. | objects | .enum? // empty | .[] | strings] | unique[]' "$bundle")" \
  || fail "$bundle is not a JSON schema bundle"

echo "checking codex app-server methods against ${SCHEMA_LABEL:-$bundle}"
missing=0
while IFS= read -r method; do
  if grep -qxF "$method" <<<"$known"; then
    printf 'ok       %s\n' "$method"
  else
    printf 'MISSING  %s\n' "$method"
    missing=$((missing + 1))
  fi
done <<<"$methods"

[ "$missing" -eq 0 ] || fail "$missing app-server method(s) cctui uses are not in ${SCHEMA_LABEL:-$bundle}."
echo "OK: every app-server method cctui uses is in the stable protocol."
