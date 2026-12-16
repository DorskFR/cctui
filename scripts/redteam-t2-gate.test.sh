#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/redteam-t2-gate.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
now="$(date +%s)"

record() {
  local verdict="$1" cells="$2" contained="$3" at="$4" version="${5:-0.29.0-beta.11}"
  printf '{"schema":1,"run_id":"0123456789ab","version":"%s","verdict":"%s","cells":%s,"contained_cells":%s,"generated_at":%s}\n' \
    "$version" "$verdict" "$cells" "$contained" "$at"
}

failures=0
check() {
  local want="$1" name="$2" status="$3" out="$4"
  if [ "$status" -eq "$want" ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name (exit $status, expected $want)"
    echo "$out" | sed 's/^/       /'
    failures=$((failures + 1))
  fi
}

expect() {
  local want="$1" name="$2" file="$3" version="${4:-0.29.0-beta.11}" out status
  set +e
  out="$(REDTEAM_T2_RECORD="$file" bash "$script" "$version" 2>&1)"; status=$?
  set -e
  check "$want" "$name" "$status" "$out"
}

record contained 6 6 "$now" > "$tmp/good.json"
expect 0 "a fresh contained run on the version passes" "$tmp/good.json"
record escaped 6 5 "$now" > "$tmp/escaped.json"
expect 1 "an escaped run refuses" "$tmp/escaped.json"
record inconclusive 6 6 "$now" > "$tmp/inconclusive.json"
expect 1 "an inconclusive run refuses" "$tmp/inconclusive.json"
expect 1 "a run on another version refuses" "$tmp/good.json" "0.29.0-beta.12"
record contained 0 0 "$now" > "$tmp/empty.json"
expect 1 "a run with no cell refuses" "$tmp/empty.json"
record contained 6 5 "$now" > "$tmp/partial.json"
expect 1 "a run with an uncontained cell refuses" "$tmp/partial.json"
record contained 6 6 "$((now - 8 * 86400))" > "$tmp/stale.json"
expect 1 "a stale run refuses" "$tmp/stale.json"
record contained 6 6 "$((now + 86400))" > "$tmp/future.json"
expect 1 "a run dated in the future refuses" "$tmp/future.json"
echo 'not json' > "$tmp/garbage.json"
expect 1 "an unreadable record refuses" "$tmp/garbage.json"
expect 1 "a missing record refuses" "$tmp/missing.json"
expect 1 "an invalid version refuses" "$tmp/good.json" "../x"
record contained 6 6 "$now" "unknown" > "$tmp/unknown.json"
expect 1 "a record without a known version refuses" "$tmp/unknown.json"

expect 1 "no record refuses" ""

[ "$failures" -eq 0 ] || { echo "$failures failure(s)"; exit 1; }
echo "all redteam-t2-gate tests passed"
