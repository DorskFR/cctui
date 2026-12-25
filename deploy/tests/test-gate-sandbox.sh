#!/usr/bin/env bash
# The guard starts gate and judge commands behind the sandbox the agent gets.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
fail=0
check() { if [ "$2" = "$3" ]; then printf '  ok   %s\n' "$1"; else printf '  FAIL %s: expected [%s] got [%s]\n' "$1" "$2" "$3"; fail=1; fi; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
printf '# Step 1: Go\n[allowed]: *\n' > "$work/prompt.md"
printf '#!/bin/sh\nexit 0\n' > "$work/bin/curl"
printf '#!/bin/sh\nprintf "%%s\\n" "$@" > "$WORK/guard"\nexec sleep 30\n' > "$work/bin/cctui-guard"
printf '#!/bin/sh\nprintf "%%s\\n" cctui-supervisor "$@" > "$WORK/agent"\n' > "$work/bin/cctui-supervisor"
chmod +x "$work/bin/"*

{
    echo 'set -eu'
    echo 'log() { :; }'
    echo 'resolve_prompt_path() { echo "$WORK/prompt.md"; }'
    echo 'url_hostport() { :; }; gateway_hostports() { :; }; guard_proxy_ready_addr() { :; }'
    echo 'is_root() { return 0; }; prompt_wants_guard() { :; }; unguarded() { :; }; fail_dispatch() { exit 1; }'
    echo 'CONTEXT_DIR=/opt/context WORKER_USER=worker WORKER_UID=1000 GUARD_PORT=1 GUARD_ON=off CCTUI_BASE_URL=x'
    echo 'GUARD_STATE=$WORK/s/state POLICY_FILE=$WORK/s/policy'
    grep -E '^(GUARD_EXEC_SOCKET=|guard_exec_on\(\)|landlock_strict_on\(\))' "$ENTRY"
    for fn in extra_ro_flags extra_rw_flags agent_sandbox guard_exec_flags landlock_strict_flags \
        guard_ended phase_guard run_supervised_daemon; do
        awk "/^${fn}\\(\\)/,/^}/" "$ENTRY"
    done
    echo 'phase_guard'
    echo '_i=0; while [ ! -s "$WORK/guard" ] && [ "$_i" -lt 50 ]; do _i=$((_i + 1)); sleep 0.1; done'
    echo 'kill "$GUARD_PID" 2>/dev/null || true'
    echo '(run_supervised_daemon)'
} > "$work/start.sh"

run() {
    rm -f "$work/guard" "$work/agent"
    env WORK="$work" PATH="$work/bin:$PATH" "$@" sh "$work/start.sh"
    gate=$(sed -n 's/^--gate-wrapper=//p' "$work/guard")
    agent=$(sed '/^--report$/,$d' "$work/agent")
}

echo "== the same words as for the agent =="
run CCTUI_WORKER_EXTRA_RO=/opt/a:/opt/b CCTUI_WORKER_EXTRA_RW=/srv/c
check "gate and agent get one sandbox" "$agent" "$(sed '$d' <<<"$gate")"
check "the gate's command follows it" "--" "$(tail -n 1 <<<"$gate")"
check "as the worker's uid" 1000 "$(grep -A1 -x -e --user <<<"$gate" | tail -n 1)"
check "with the added paths" 3 "$(grep -cxE '/opt/a|/opt/b|/srv/c' <<<"$gate")"
check "Landlock is required" 1 "$(grep -cx -e --strict <<<"$gate")"

echo "== the operator's choices =="
run CCTUI_LANDLOCK_STRICT=0
check "best-effort Landlock holds for both" "0 0" \
    "$(grep -cx -e --strict <<<"$gate") $(grep -cx -e --strict <<<"$agent")"
run CCTUI_GUARD_EXEC=1
check "only the agent hands over an exec listener" "0 1" \
    "$(grep -cx -e --guard-exec <<<"$gate") $(grep -cx -e --guard-exec <<<"$agent")"
exit "$fail"
