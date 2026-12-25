#!/usr/bin/env bash
# Exercises pack_wire_instructions() from deploy/worker-entrypoint.sh against a
# fake context dir + workspace. Extracts the function so the entrypoint's main()
# never runs.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
fail=0
ok()   { printf '  ok   %s\n' "$1"; }
bad()  { printf '  FAIL %s\n' "$1"; fail=1; }
check(){ if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: expected [$2] got [$3]"; fi; }

eval "$(awk '/^pack_dir_src\(\)/,/^}/' "$ENTRY")"
eval "$(awk '/^pack_put\(\)/,/^}/' "$ENTRY")"
eval "$(awk '/^pack_wire_instructions\(\)/,/^}/' "$ENTRY")"
eval "$(awk '/^check_task_repo\(\)/,/^}/' "$ENTRY")"
log() { :; }
is_root() { return 1; }
as_worker() { "$@"; }
WORKER_UID=$(id -u)

setup() {
  rm -rf "$T/ctx" "$T/workspace"
  mkdir -p "$T/ctx" "$T/workspace"
  CONTEXT_DIR="$T/ctx"
}
run() { PACK_WORKSPACE_DIR="$T/workspace" pack_wire_instructions; }

echo "== 1. AGENTS.md + CLAUDE.md pack (the new _base shape) =="
setup
printf 'BASE INSTRUCTIONS\n' > "$CONTEXT_DIR/AGENTS.md"
printf '@AGENTS.md\n'        > "$CONTEXT_DIR/CLAUDE.md"
_dirs="projects projects"; TASK_REPO=ownrepo
run
check "AGENTS.md staged"  "BASE INSTRUCTIONS" "$(cat "$T/workspace/AGENTS.md")"
check "CLAUDE.md imports" "@AGENTS.md"        "$(cat "$T/workspace/CLAUDE.md")"

echo "== 2. legacy pack: CLAUDE.md only =="
setup
printf 'LEGACY\n' > "$CONTEXT_DIR/CLAUDE.md"
_dirs=""; TASK_REPO=""
run
check "AGENTS.md from CLAUDE.md" "LEGACY"     "$(cat "$T/workspace/AGENTS.md")"
check "CLAUDE.md synthesized"    "@AGENTS.md" "$(cat "$T/workspace/CLAUDE.md")"

echo "== 3. projects/<repo> overlay appended =="
setup
printf 'BASE\n' > "$CONTEXT_DIR/AGENTS.md"
printf '@AGENTS.md\n' > "$CONTEXT_DIR/CLAUDE.md"
mkdir -p "$CONTEXT_DIR/projects/workrepo"
printf 'REPO OVERLAY\n' > "$CONTEXT_DIR/projects/workrepo/CLAUDE.md"
_dirs="projects projects"; TASK_REPO=workrepo
run
check "overlay appended" "BASE

REPO OVERLAY" "$(cat "$T/workspace/AGENTS.md")"

echo "== 4. overlay for a DIFFERENT repo is not appended =="
setup
printf 'BASE\n' > "$CONTEXT_DIR/AGENTS.md"
mkdir -p "$CONTEXT_DIR/projects/workrepo"
printf 'REPO OVERLAY\n' > "$CONTEXT_DIR/projects/workrepo/CLAUDE.md"
_dirs="projects projects"; TASK_REPO=ownrepo
run
check "no cross-repo leak" "BASE" "$(cat "$T/workspace/AGENTS.md")"

echo "== 5. pack with no instructions writes nothing =="
setup
_dirs=""; TASK_REPO=ownrepo
run
check "no AGENTS.md" "absent" "$([ -e "$T/workspace/AGENTS.md" ] && echo present || echo absent)"
check "no CLAUDE.md" "absent" "$([ -e "$T/workspace/CLAUDE.md" ] && echo present || echo absent)"

echo "== 6. nothing is written inside the checkout =="
setup
printf 'BASE\n' > "$CONTEXT_DIR/AGENTS.md"
mkdir -p "$T/workspace/ownrepo"
printf 'REPO OWN\n' > "$T/workspace/ownrepo/AGENTS.md"
_dirs=""; TASK_REPO=ownrepo
run
check "repo AGENTS.md untouched" "REPO OWN" "$(cat "$T/workspace/ownrepo/AGENTS.md")"

echo "== 7. a projects path that leaves the pack is not read =="
setup
printf 'BASE\n' > "$CONTEXT_DIR/AGENTS.md"
mkdir -p "$T/workspace/ownrepo"; printf 'ELSEWHERE\n' > "$T/workspace/ownrepo/x.md"
_dirs="projects ../workspace"; TASK_REPO=ownrepo
run
check "nothing appended" "BASE" "$(cat "$T/workspace/AGENTS.md")"

echo "== 8. what is in the way is replaced or left, never written through =="
setup
printf 'BASE\n' > "$CONTEXT_DIR/AGENTS.md"; printf 'CLAUDE\n' > "$CONTEXT_DIR/CLAUDE.md"
printf 'TARGET\n' > "$T/target"
ln -s "$T/target" "$T/workspace/AGENTS.md"; ln -s "$T/target" "$T/workspace/CLAUDE.md"
_dirs=""; TASK_REPO=ownrepo
run
check "links: the target is untouched" "TARGET" "$(cat "$T/target")"
check "links: AGENTS.md" "BASE" "$(cat "$T/workspace/AGENTS.md")"
check "links: CLAUDE.md" "CLAUDE" "$(cat "$T/workspace/CLAUDE.md")"
check "readable by all" 644 "$(stat -c %a "$T/workspace/AGENTS.md")"
setup
printf 'BASE\n' > "$CONTEXT_DIR/AGENTS.md"
mkdir "$T/workspace/AGENTS.md"; ln -s "$T/target" "$T/workspace/AGENTS.md/AGENTS.md"
run
check "a directory: the target is untouched" "TARGET" "$(cat "$T/target")"

echo "== 9. TASK_REPO names a place of its own below /workspace =="
for repo in "" notes owner/name . .github a..b; do
    check "[$repo] passes" 0 "$(TASK_REPO=$repo; (check_task_repo) 2>/dev/null; echo $?)"
done
for repo in .. ../x a/../../x /etc AGENTS.md CLAUDE.md AGENTS.md/x ./AGENTS.md; do
    check "[$repo] is refused" 1 "$(TASK_REPO=$repo; (check_task_repo) 2>/dev/null; echo $?)"
done

echo
[ "$fail" = 0 ] && echo "ALL PASS" || echo "FAILURES"
exit "$fail"
