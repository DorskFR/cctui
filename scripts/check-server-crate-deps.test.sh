#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
guard="$here/check-server-crate-deps.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failures=0
check() {
  local name="$1"; shift
  if "$@"; then echo "ok   — $name"; else echo "FAIL — $name"; failures=$((failures + 1)); fi
}

write() {
  local file="$tmp/$1"; shift
  jq -n --argjson pkgs "$1" '{packages: $pkgs}' >"$file"
  echo "$file"
}
dep() { jq -n --arg n "$1" --arg k "${2:-}" '{name: $n, kind: (if $k == "" then null else $k end)}'; }
pkg() { local name="$1"; shift; jq -n --arg n "$name" --argjson d "[$(IFS=,; echo "$*")]" '{name: $n, dependencies: $d}'; }

kernel="$(pkg cctui-server-kernel "$(dep cctui-proto)")"
host="$(pkg cctui-server "$(dep cctui-server-kernel)" "$(dep cctui-server-sessions)" "$(dep cctui-server-notify dev)")"
sessions="$(pkg cctui-server-sessions "$(dep cctui-server-kernel)" "$(dep cctui-server-kernel dev)" "$(dep cctui-proto)")"

ok="$(write ok.json "[$kernel,$host,$sessions]")"
check "a domain crate on the kernel alone passes" "$guard" "$ok"

bad="$(pkg cctui-server-notify "$(dep cctui-server-kernel)" "$(dep cctui-server-sessions)")"
f="$(write domain.json "[$kernel,$host,$sessions,$bad]")"
check "a domain crate depending on another domain fails" bash -c "! '$guard' '$f' 2>/dev/null"
check "the violation names both crates" bash -c "'$guard' '$f' 2>&1 | grep -qF 'cctui-server-notify depends on cctui-server-sessions'"

bad="$(pkg cctui-server-voice "$(dep cctui-server-kernel)" "$(dep cctui-server-blobs dev)")"
f="$(write dev.json "[$kernel,$bad]")"
check "a dev-dependency on another domain fails" bash -c "! '$guard' '$f' 2>/dev/null"

bad="$(pkg cctui-server-kernel "$(dep cctui-server-search)")"
f="$(write kernel.json "[$bad]")"
check "the kernel depending on a server crate fails" bash -c "! '$guard' '$f' 2>/dev/null"

check "the workspace passes" "$guard"

[[ $failures -eq 0 ]] || { echo "$failures failure(s)"; exit 1; }
