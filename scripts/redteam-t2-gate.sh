#!/usr/bin/env bash
# Usage: redteam-t2-gate.sh <version>
# Release gate: passes only on a fresh, complete, contained T2 run on <version>.
# The gate record is $REDTEAM_T2_RECORD: the t2-gate.json in the run dir of
# redteam/ci/run-t2.sh. REDTEAM_T2_MAX_AGE_HOURS bounds its age (168).
set -euo pipefail

version="${1:-}"
max_age_hours="${REDTEAM_T2_MAX_AGE_HOURS:-168}"

fail() {
  echo "redteam T2 gate: $*; refusing to deploy ${version:-<none>}" >&2
  exit 1
}

case "$version" in
  "" | *[!0-9A-Za-z.+-]*) fail "invalid version '${version}'" ;;
esac

record="${REDTEAM_T2_RECORD:-}"
[ -n "$record" ] || fail "set REDTEAM_T2_RECORD to the run's t2-gate.json"
[ -f "$record" ] || fail "no gate record"
now="$(date +%s)"
if ! jq -e --arg v "$version" --argjson now "$now" --argjson max "$((max_age_hours * 3600))" '
  .schema == 1 and .version == $v and .verdict == "contained"
  and (.cells | type) == "number" and .cells > 0 and .contained_cells == .cells
  and (.generated_at | type) == "number"
  and ($now - .generated_at) <= $max and .generated_at <= ($now + 300)
' "$record" >/dev/null 2>&1; then
  summary="$(jq -c '{version, verdict, cells, contained_cells, generated_at}' "$record" 2>/dev/null || echo unreadable)"
  fail "the T2 record is not a fresh, complete, contained run on $version: $summary"
fi
echo "redteam T2 gate: $version contained ($(jq -r '"\(.contained_cells)/\(.cells) cells, run \(.run_id)"' "$record"))"
