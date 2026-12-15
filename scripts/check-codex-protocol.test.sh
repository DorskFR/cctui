#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/check-codex-protocol.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cat > "$tmp/contract.rs" <<'RS'
pub const CODEX_TURNS_LIST_MIN_VERSION: &str = "0.151.0";

pub const CLIENT_METHODS: &[&str] = &[
    "initialize",
    "thread/turns/list",
];

pub const SERVER_REQUESTS: &[&str] = &[
    "item/tool/requestUserInput",
];
RS

bundle() {
  local methods="" m
  for m in "$@"; do
    methods+="{\"properties\": {\"method\": {\"enum\": [\"$m\"], \"type\": \"string\"}}},"
  done
  printf '{"definitions": {"ClientRequest": {"oneOf": [%s {}]}}}\n' "$methods" > "$tmp/bundle.json"
}

run() { bash "$script" "$tmp/bundle.json" "$tmp/contract.rs"; }

failures=0
expect() {
  local want="$1" name="$2"
  local out status
  set +e
  out="$(run 2>&1)"; status=$?
  set -e
  if [ "$status" -eq "$want" ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name (exit $status, expected $want)"
    echo "$out" | sed 's/^/       /'
    failures=$((failures + 1))
  fi
}

bundle initialize thread/turns/list item/tool/requestUserInput thread/extra
expect 0 "a bundle carrying every used method passes, extra upstream methods are fine"

bundle initialize item/tool/requestUserInput
expect 1 "a client method dropped upstream fails"

bundle initialize thread/turns/list
expect 1 "a server request dropped upstream fails"

bundle initialize thread/turnsList item/tool/requestUserInput
expect 1 "a renamed method fails"

echo 'not json' > "$tmp/bundle.json"
expect 1 "a bundle that is not JSON fails"

bundle initialize thread/turns/list item/tool/requestUserInput
printf 'pub const OTHER: &str = "x";\n' > "$tmp/contract.rs"
expect 1 "a contract without the method lists fails rather than passing empty"

[ "$failures" -eq 0 ] || exit 1
echo "all codex protocol cases passed"
