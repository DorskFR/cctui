#!/usr/bin/env bash
# Server domain crates depend on no server crate but the kernel; the kernel on none.
# Usage: check-server-crate-deps.sh [cargo-metadata.json]
set -euo pipefail

metadata() {
  if [[ $# -gt 0 ]]; then cat "$1"; else cargo metadata --no-deps --format-version 1 --locked; fi
}

violations="$(metadata "$@" | jq -r '
  .packages[]
  | select(.name | startswith("cctui-server-"))
  | .name as $crate
  | .dependencies[]
  | select(.name | startswith("cctui-server"))
  | select($crate == "cctui-server-kernel" or .name != "cctui-server-kernel")
  | "\($crate) depends on \(.name)\(if .kind then " (" + .kind + ")" else "" end)"
')"

if [[ -n "$violations" ]]; then
  echo "server crate boundary violated (docs/server-core-split.md):" >&2
  echo "$violations" >&2
  exit 1
fi
echo "server crates depend only on the kernel"
