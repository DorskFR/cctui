#!/usr/bin/env bash
# A job that tells its guard it is done still ends its turn: its closing report is not cut off.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
fail=0
check() { if [ "$2" = "$3" ]; then printf '  ok   %s\n' "$1"; else printf '  FAIL %s: expected [%s] got [%s]\n' "$1" "$2" "$3"; fail=1; fi; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
{
    echo 'log() { echo "$*" >> "$WORK/log"; }'
    echo 'RESULT_FILE=$WORK/result.json TERMINATION_LOG=$WORK/termination GUARD_STATE_FILE=$WORK/state GUARD_ON=on'
    echo 'DISPATCH_DONE_MARKER=$WORK/dispatch_done _SHORT=abcdef12 SESSION_ID=abcdef12-0 _SEEN_ALIVE=1'
    echo 'WAIT_POLL_SECS=1 PREFLIGHT_RECHECK_SECS=0 WORKER_RESULT_GRACE_SECS=60 WORKER_LIVENESS_POLL_SECS=0'
    echo 'WORKER_BOOT_DEADLINE_SECS=60 WORKER_TEARDOWN_GRACE_SECS=5 WORKER_EXIT_GRACE_SECS=5'
    # The server ends a guarded session on its guard's exit.
    echo 'probe_session() { echo ended; }'
    for fn in guard_ended guard_exited guard_lost result_valid result_ready dispatch_done_marker writes_done_marker \
        fail_dispatch stop_daemon_gracefully await_dispatch_done; do awk "/^${fn}\\(\\)/,/^}/" "$ENTRY"; done
    echo 'sleep 60 & DAEMON_PID=$!; sleep 60 & GUARD_PID=$!; echo "{\"step\":-1}" > $GUARD_STATE_FILE'
    echo 'await_dispatch_done & WAIT=$!; sleep 2.5; kill -0 $WAIT 2>/dev/null && echo waits || echo gone'
    echo 'eval "$THEN"; sleep 1.5; kill -0 $WAIT 2>/dev/null && echo waits || echo gone; wait $WAIT; echo "ended $?"'
    echo 'jq -r .status $RESULT_FILE 2>/dev/null; kill $DAEMON_PID $GUARD_PID 2>/dev/null'
} > "$work/run.sh"

run() {
    mkdir -p "$work/$1"
    out=$(WORK="$work/$1" TASK_ADAPTER="$2" THEN="$3" bash "$work/run.sh" 2>/dev/null | paste -sd, -)
}
(run report '' 'echo "{\"status\":\"late\"}" > $RESULT_FILE; : > $DISPATCH_DONE_MARKER'
    check "it waits for the end of the turn, and the last result counts" "waits,gone,ended 0,late" "$out"; exit $fail) & a=$!
(run endless claude-code ':'; check "a turn that never ends holds the pod for the grace only" "waits,waits,ended 0" "$out"; exit $fail) & b=$!
(run killed '' 'kill -9 $DAEMON_PID'; check "a daemon that is killed ends the wait" "waits,gone,ended 0" "$out"; exit $fail) & c=$!
(run codex codex ':'; check "no wait for a harness whose turns are not marked" "gone,gone,ended 0" "$out"; exit $fail) & d=$!
for p in $a $b $c $d; do wait "$p" || fail=1; done
[ "$fail" -eq 0 ] || exit 1
echo "all guard-exit cases passed"
