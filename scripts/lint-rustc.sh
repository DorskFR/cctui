#!/usr/bin/env bash
# RUSTC_WORKSPACE_WRAPPER of CI's test jobs: workspace crates compile through
# clippy, so the build the tests need is also the lint pass. Findings stay
# warnings here and fail the job after the tests, so one run reports both.
# Not sh: dash drops CARGO_BIN_EXE_* variables whose name holds a hyphen.
set -euo pipefail

test='' lib='' prev=''
for a in "$@"; do
  case "$prev $a" in
    *' --test') test=1 ;;
    '--crate-type lib') lib=1 ;;
  esac
  prev="$a"
done

# The library's test build holds the same code and its tests: clippy reads it
# there. rustc's own lints (dead code outside tests) still run here.
if [ -n "${CARGO_PKG_NAME:-}" ] && [ -n "$lib" ] && [ -z "$test" ]; then
  exec "$@" --cap-lints warn
fi
exec clippy-driver "$@" --cap-lints warn
