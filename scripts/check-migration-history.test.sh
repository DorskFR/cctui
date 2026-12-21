#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
guard="$here/check-migration-history.sh"

# Inherited git env would point `git init`/`git config` below at the caller's
# real repository instead of the scratch one.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_COMMON_DIR
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failures=0
check() {
  local name="$1"; shift
  if "$@"; then echo "ok   — $name"; else echo "FAIL — $name"; failures=$((failures + 1)); fi
}
passes() { bash "$guard" "$@" >/dev/null 2>&1; }
says() {
  local want="$1" out; shift
  out="$(bash "$guard" "$@" 2>&1)" && return 1
  grep -qF "$want" <<<"$out"
}

ws=crates/cctui-server/schema
cd "$tmp"
git init -q -b main
git config user.email t@example.com
git config user.name t
git config commit.gpgsign false
mkdir -p "$ws" crates/cctui-server-kernel/schema/core
echo 'CREATE TABLE a ();' >"$ws/0001_workspace.sql"
echo 'CREATE TABLE c ();' >crates/cctui-server-kernel/schema/core/0001_core.sql
git add -A && git commit -qm base
base="$(git rev-parse HEAD)"

git checkout -q -b line "$base"
echo 'ALTER TABLE n ADD COLUMN t uuid;' >"$ws/0053_notification_claim_token.sql"
git add -A && git commit -qm claim
git update-ref refs/remotes/origin/0.9.0 HEAD

git checkout -q main
echo 'DROP TABLE IF EXISTS redteam_runs;' >"$ws/0053_drop_redteam_runs.sql"
git add -A && git commit -qm drop
git update-ref refs/remotes/origin/main HEAD

change() {
  git checkout -q --detach "$1"
  shift
  "$@"
  git add -A && git commit -qm change
}

renumbered_line() {
  git show origin/main:"$ws/0053_drop_redteam_runs.sql" >"$ws/0054_drop_redteam_runs.sql"
}
change origin/0.9.0 renumbered_line
check "a renumbered copy of main's migration onto a version branch fails" \
  says "a renumbered copy of 0053_drop_redteam_runs.sql on origin/main" origin/0.9.0

add_new() { echo 'CREATE TABLE z ();' >"$ws/0054_session_z.sql"; }
change origin/0.9.0 add_new
check "a new migration with a free number passes" passes origin/0.9.0

add_core() { echo 'CREATE TABLE z ();' >crates/cctui-server-kernel/schema/core/0053_core_z.sql; }
change origin/0.9.0 add_core
check "the same number in another stream passes" passes origin/0.9.0

take_number() { echo 'CREATE TABLE y ();' >"$ws/0053_other.sql"; }
change "$base" take_number
check "a new migration on main reusing a version branch's number fails" \
  says "origin/0.9.0 already numbers 0053 as 0053_notification_claim_token.sql" origin/main

edit() { echo '-- amended' >>"$ws/0053_notification_claim_token.sql"; }
change origin/0.9.0 edit
check "editing a released migration fails" says "edits $ws/0053_notification_claim_token.sql" origin/0.9.0

delete() { git rm -q "$ws/0053_notification_claim_token.sql"; }
change origin/0.9.0 delete
check "deleting a released migration fails" says "deletes $ws/0053_notification_claim_token.sql" origin/0.9.0

rename() { git mv "$ws/0053_notification_claim_token.sql" "$ws/0054_notification_claim_token.sql"; }
change origin/0.9.0 rename
check "renaming a released migration fails" says "renames $ws/0053_notification_claim_token.sql" origin/0.9.0

edit_main() { echo '-- amended' >>"$ws/0053_drop_redteam_runs.sql"; }
change origin/main edit_main
check "editing main's migration fails" says "edits $ws/0053_drop_redteam_runs.sql" origin/main

change origin/0.9.0 renumbered_line
git update-ref refs/remotes/origin/0.9.0 HEAD
merged() { git commit-tree "$1" -p origin/main -p origin/0.9.0 -m merge; }
into_main="$(merged "origin/0.9.0^{tree}")"
check "merging the version line into main retires main's renumbered file" \
  passes origin/main "$into_main"
check "the same retirement onto another target fails" \
  says "renames $ws/0053_drop_redteam_runs.sql" "$(git rev-parse origin/main)" "$into_main"

git checkout -q --detach origin/0.9.0
git rm -q "$ws/0054_drop_redteam_runs.sql"
check "retiring main's file without its replacement fails" \
  says "deletes $ws/0053_drop_redteam_runs.sql" origin/main "$(merged "$(git write-tree)")"

[ "$failures" -eq 0 ] || { echo "$failures check(s) failed" >&2; exit 1; }
