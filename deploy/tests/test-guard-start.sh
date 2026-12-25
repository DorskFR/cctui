#!/usr/bin/env bash
# A guard that refuses its prompt or rules ends the worker with a failure; one
# that is only slow to answer does not. The guard itself says whether the prompt
# needs it, and without that answer the agent does not start.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
ENTRY="${1:-$here/../worker-entrypoint.sh}"
fail=0
check() { if [ "$2" = "$3" ]; then printf '  ok   %s\n' "$1"; else printf '  FAIL %s: expected [%s] got [%s]\n' "$1" "$2" "$3"; fail=1; fi; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
printf '# Step 1: Go\n[allowed]: *\n' > "$work/prompt.md"
printf '#!/bin/sh\nexit 22\n' > "$work/bin/curl"
chmod +x "$work/bin/curl"

{
    echo 'set -eu'
    echo 'log() { echo "cctui-worker: $*"; }'
    echo 'resolve_prompt_path() { echo "$WORK/prompt.md"; }'
    echo 'url_hostport() { :; }; gateway_hostports() { :; }; guard_proxy_ready_addr() { :; }'
    echo 'guard_exec_on() { return 1; }; is_root() { return 0; }'
    echo 'CONTEXT_DIR=$WORK GUARD_STATE=$WORK/s/state POLICY_FILE=$WORK/s/policy GUARD_PORT=1 GUARD_PID= CCTUI_BASE_URL=x GUARD_ON=off RESULT_FILE=$WORK/result.json TERMINATION_LOG=$WORK/termination'
    for fn in guard_ended fail_dispatch phase_guard; do awk "/^${fn}\\(\\)/,/^}/" "$ENTRY"; done
    echo 'phase_guard'
    echo 'echo "agent started, guard $GUARD_ON"'
    echo 'kill "$GUARD_PID" 2>/dev/null || true'
} > "$work/start.sh"

start() {
    printf '#!/bin/sh\n[ "$1" != wants ] || { %s; }\n%s\n' "${2:-exit 0}" "$1" > "$work/bin/cctui-guard"
    chmod +x "$work/bin/cctui-guard"
    out=$(WORK="$work" PATH="$work/bin:$PATH" sh "$work/start.sh" 2>&1)
    code=$?
    started=$(grep -c 'agent started' <<<"$out")
}

start 'echo "step 1 is defined twice" >&2; exit 1'
check "a guard that refuses ends the worker" "1 0" "$code $started"
check "the caller learns why" 1 "$(jq -r .error "$work/result.json" | grep -c 'defined twice')"
check "so does the pod's end" 1 "$(grep -c 'defined twice' "$work/termination")"
start 'exec sleep 30'
check "a slow guard does not" "0 1" "$code $started"
check "with the guard on" 1 "$(grep -c 'agent started, guard on' <<<"$out")"
start 'exec sleep 30' 'echo "no steps with rules"; exit 3'
check "a prompt without rules runs without a guard" "0 1" "$code $(grep -c 'agent started, guard off' <<<"$out")"
for answer in 'echo "unrecognized subcommand" >&2; exit 2' 'exit 1' 'exit 101' 'kill -9 $$'; do
    start 'exec sleep 30' "$answer"
    check "no answer, no agent: $answer" "1 0" "$code $started"
done
rm "$work/bin/cctui-guard"
out=$(WORK="$work" PATH="$work/bin:$PATH" sh "$work/start.sh" 2>&1)
check "no guard installed, no agent" "1 0" "$? $(grep -c 'agent started' <<<"$out")"
exit "$fail"
