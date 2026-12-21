#!/usr/bin/env bash
# Usage: check-migration-history.sh [target-ref [head-ref]]
# A migration on origin/main or a version branch (origin/X.Y.Z) is immutable,
# and one number means one file on every line. The target defaults to the line
# head is closest to.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"
head="${2:-HEAD}"

# Main's file a merge into main may retire, and the file it lives on as. The
# workspace runner realigns databases that recorded the retired number.
retired_on_main="crates/cctui-server/schema/0053_drop_redteam_runs.sql"
retired_as="crates/cctui-server/schema/0054_drop_redteam_runs.sql"

migration_re='^crates/[^/]+/schema/([a-z0-9_]+/)?[0-9]{4}_[a-z0-9_]+\.sql$'

lines=()
git rev-parse -q --verify origin/main >/dev/null && lines+=(origin/main)
while read -r ref; do
  git merge-base --is-ancestor "$ref" origin/main 2>/dev/null || lines+=("$ref")
done < <(git for-each-ref --format='%(refname:short)' 'refs/remotes/origin/' |
  grep -E '^origin/[0-9]+\.[0-9]+\.[0-9]+$' || true)
if [ "${#lines[@]}" -eq 0 ]; then
  echo "check-migration-history: no origin/main or version branch to compare with" >&2
  exit 1
fi

target="${1:-}"
if [ -z "$target" ]; then
  best=""
  for ref in "${lines[@]}"; do
    ahead="$(git rev-list --count "$ref..$head")"
    if [ -z "$best" ] || [ "$ahead" -lt "$best" ]; then best="$ahead" target="$ref"; fi
  done
fi
lines+=("$target")
onto_main=false
[[ "$target" == origin/main || "$target" == main ]] && onto_main=true

base="$(git merge-base "$target" "$head")"

declare -A released=()
for ref in "${lines[@]}"; do
  while read -r path; do
    [[ "$path" =~ $migration_re ]] && released["$ref $path"]=1
  done < <(git ls-tree -r --name-only "$ref" -- crates)
done

errors=0
fail() {
  echo "check-migration-history: $*" >&2
  errors=$((errors + 1))
}

retirable() {
  $onto_main && [ "$1" = "$retired_on_main" ] &&
    git cat-file -e "$head:$retired_as" 2>/dev/null
}

released_on() {
  local ref
  for ref in "${lines[@]}"; do
    if [ -n "${released["$ref $1"]:-}" ]; then
      echo "$ref"
      return 0
    fi
  done
  return 1
}

changed_released() {
  local path="$1" verb="$2" to="${3:-}" ref
  [[ "$path" =~ $migration_re ]] || return 0
  ref="$(released_on "$path")" || return 0
  if { [ "$verb" = "deletes" ] || [ "$to" = "$retired_as" ]; } && retirable "$path"; then
    return 0
  fi
  fail "$verb $path, released on $ref; migrations are immutable: add a new one instead"
}

added() {
  local path="$1" dir name number blob ref key other other_name
  [[ "$path" =~ $migration_re ]] || return 0
  dir="${path%/*}" name="${path##*/}" number="${name%%_*}"
  blob="$(git rev-parse "$head:$path")"
  for key in "${!released[@]}"; do
    ref="${key%% *}" other="${key#* }"
    [ "${other%/*}" = "$dir" ] && [ "$other" != "$path" ] || continue
    if $onto_main && [ "$other" = "$retired_on_main" ]; then continue; fi
    other_name="${other##*/}"
    if [ "${other_name%%_*}" = "$number" ]; then
      fail "adds $path, but $ref already numbers $number as $other_name"
    elif [ "$(git rev-parse "$ref:$other")" = "$blob" ]; then
      fail "adds $path, a renumbered copy of $other_name on $ref; keep one number on every line"
    fi
  done
}

while IFS=$'\t' read -r status first second; do
  case "$status" in
    A) added "$first" ;;
    M | T) changed_released "$first" "edits" ;;
    D) changed_released "$first" "deletes" ;;
    R* | C*)
      [ "${status:0:1}" = R ] && changed_released "$first" "renames" "$second"
      added "$second"
      ;;
  esac
done < <(git diff --name-status --find-renames "$base" "$head" -- crates)

if [ "$errors" -gt 0 ]; then
  echo "check-migration-history: $errors problem(s) between ${base:0:12} and $head (target $target)" >&2
  exit 1
fi
echo "check-migration-history: ok between ${base:0:12} and $head (target $target)"
