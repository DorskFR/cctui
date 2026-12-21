#!/usr/bin/env bash
# Usage: check-pr-base.sh <base-branch> <head-branch>
# Only a version branch or a Dependabot bump may target main: every other
# change lands on a version branch, which merges into main at release.
set -euo pipefail

base="${1:?base branch}" head="${2:?head branch}"
[ "$base" = main ] || exit 0
case "$head" in
  0.* | 1.* | dependabot/*) echo "check-pr-base: $head may target main" ;;
  *)
    echo "check-pr-base: $head targets main; open it against the version branch (0.x.y) instead" >&2
    exit 1
    ;;
esac
