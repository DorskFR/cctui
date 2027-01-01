#!/usr/bin/env bash
# phase_workspace() from deploy/worker-entrypoint.sh prepares the task's repo
# outside the agent's sandbox: no hook of the checked-out ref runs, and the
# repo's hook setting is still there for the agent.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
fail=0
check(){ if [ "$2" = "$3" ]; then printf '  ok   %s\n' "$1"; else printf '  FAIL %s: expected [%s] got [%s]\n' "$1" "$2" "$3"; fail=1; fi; }

log() { :; }
git_retry() { shift; "$@"; }
is_root() { return 1; }
eval "$(grep '^ws_git() ' "$ENTRY")"
for fn in ensure_base_branch phase_workspace; do
    # /workspace is fixed in the entrypoint
    eval "$(awk "/^$fn\\(\\)/,/^}/" "$ENTRY" | sed "s,/workspace,$T/workspace,g")"
done
export WORKER_UID; WORKER_UID=$(id -u)
export HOME="$T/home" GIT_CONFIG_NOSYSTEM=1 RAN="$T/ran" TASK_REPO=app
mkdir -p "$HOME"
git config --global user.name t; git config --global user.email t@example.invalid
git config --global init.defaultBranch main
git config --global uploadpack.allowAnySHA1InWant true
git config --global protocol.file.allow always

O="$T/origin"
git init -q "$O"; echo 1 > "$O/file"; git -C "$O" add .; git -C "$O" commit -qm base
git clone -q "$O" "$T/baked"
git -C "$O" checkout -qb task; mkdir "$O/.githooks"
for h in post-checkout reference-transaction post-index-change fsmonitor; do
    printf '#!/bin/sh\necho %s >> "$RAN"\n' "$h" > "$O/.githooks/$h"; chmod +x "$O/.githooks/$h"
done
echo 2 > "$O/file"; git -C "$O" add .; git -C "$O" commit -qm task
TASK_REPO_REF=$(git -C "$O" rev-parse task)
git -C "$O" checkout -q main; echo 3 > "$O/file"; git -C "$O" commit -qam newer

ran() { if [ -e "$RAN" ]; then sort -u "$RAN" | tr '\n' ' '; else echo none; fi; }
head_of() { git -c core.hooksPath=/dev/null -C "$T/workspace/app" rev-parse "$1"; }

echo "== repo baked into the image, with a hooks path of its own =="
mkdir "$T/workspace"; mv "$T/baked" "$T/workspace/app"; echo test > "$T/workspace/.warm-baked"
git -C "$T/workspace/app" config core.hooksPath .githooks
git -C "$T/workspace/app" config core.fsmonitor .githooks/fsmonitor
phase_workspace
check "hooks run" none "$(ran)"
check "ref checked out" "$TASK_REPO_REF" "$(head_of HEAD)"
check "base branch updated" "$(git -C "$O" rev-parse main)" "$(head_of main)"
check "the agent keeps the setting" .githooks "$(git -C "$T/workspace/app" config core.hooksPath)"

echo "== clone at start, hooks path in the image's own git config =="
rm -rf "$T/workspace" "$RAN"
git config --global core.hooksPath .githooks
export TASK_REPO_URL="$O"; unset GITHUB_TOKEN TASK_IDENTITY WARM_REPO_DIR
phase_workspace
check "hooks run" none "$(ran)"
check "ref checked out" "$TASK_REPO_REF" "$(head_of HEAD)"
check "the clone has no setting of its own" "" "$(git -C "$T/workspace/app" config --local core.hooksPath)"

echo
[ "$fail" = 0 ] && echo "ALL PASS" || echo "FAILURES"
exit "$fail"
