#!/usr/bin/env bash
# Usage: lint-findings.sh <cargo output>
# Fails when clippy or rustc warned about a workspace crate in that output, and
# when it shows no workspace crate being compiled: then nothing was linted.
set -euo pipefail

log="${1:?usage: lint-findings.sh <cargo output>}"
# cargo colours its output in CI, between the start of a line and its first word.
plain="$(sed -E 's/\x1b\[[0-9;]*[A-Za-z]//g' "$log")"

if ! grep -qE '^ *Compiling cctui-' <<<"$plain"; then
  echo "::error::no workspace crate was compiled in $log, so nothing was linted" >&2
  exit 1
fi
if grep -E '^warning: `[^`]+` .*generated [0-9]+ warnings?' <<<"$plain" | sort -u; then
  echo "::error::clippy or rustc warnings, listed in the build step above" >&2
  exit 1
fi
echo "no lint findings"
