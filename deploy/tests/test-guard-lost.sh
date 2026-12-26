#!/usr/bin/env bash
# A job whose guard ends before its work is done is stopped, with a reason its session shows.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
fail=0
check() { if [ "$2" = "$3" ]; then printf '  ok   %s\n' "$1"; else printf '  FAIL %s: expected [%s] got [%s]\n' "$1" "$2" "$3"; fail=1; fi; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
{
    echo 'log() { echo "$*" >> "$WORK/log"; }'
    echo 'RESULT_FILE=$WORK/result.json TERMINATION_LOG=$WORK/termination GUARD_STATE_FILE=$WORK/state'
    echo 'DISPATCH_DONE_MARKER=$WORK/dispatch_done _SHORT=abcdef12 SESSION_ID=abcdef12-0 _SEEN_ALIVE=1'
    echo 'WAIT_POLL_SECS=1 PREFLIGHT_RECHECK_SECS=0 WORKER_RESULT_GRACE_SECS=60 WORKER_LIVENESS_POLL_SECS=60'
    echo 'WORKER_BOOT_DEADLINE_SECS=60 WORKER_TEARDOWN_GRACE_SECS=5'
    echo 'probe_session() { echo registered; }'
    for fn in guard_ended guard_exited guard_lost result_valid result_ready dispatch_done_marker fail_dispatch \
        stop_daemon_gracefully await_dispatch_done; do awk "/^${fn}\\(\\)/,/^}/" "$ENTRY"; done
    echo 'sleep 60 & DAEMON_PID=$!; sleep 60 & GUARD_PID=$!'
    echo 'await_dispatch_done & WAIT=$!; sleep 1.5; eval "$THEN"; sleep 2.5'
    echo 'if kill -0 $WAIT 2>/dev/null; then echo "still waiting"; else wait $WAIT; echo "ended $?"; fi'
    echo 'kill -0 $DAEMON_PID 2>/dev/null && [ "$(cut -d" " -f3 /proc/$DAEMON_PID/stat)" != Z ] && echo "agent runs" || echo "agent stopped"'
    echo 'kill $WAIT $DAEMON_PID $GUARD_PID 2>/dev/null'
} > "$work/run.sh"

run() {
    mkdir -p "$work/$1"
    out=$(WORK="$work/$1" GUARD_ON="$2" THEN="$3" bash "$work/run.sh" 2>/dev/null | paste -sd, -)
}
(run lives on ':'; check "the guard lives: the job goes on" "still waiting,agent runs" "$out"; exit $fail) & a=$!
(run lost on 'kill -9 $GUARD_PID'
    check "the guard ends: the job is stopped as failed" "ended 1,agent stopped" "$out"
    check "the pod's end says why" "stopped: the guard of this job ended while the job was running" "$(cat "$work/lost/termination")"
    check "and so does the result" failed "$(jq -r .status "$work/lost/result.json")"
    exit $fail) & b=$!
(run after on 'echo "{}" > $RESULT_FILE; kill -9 $GUARD_PID'
    check "it ends after the result: nothing is lost" "still waiting,agent runs,{}" "$out,$(cat "$work/after/result.json")"
    exit $fail) & c=$!
(run none off 'kill -9 $GUARD_PID'; check "a job without a guard goes on" "still waiting,agent runs" "$out"; exit $fail) & d=$!
for p in $a $b $c $d; do wait "$p" || fail=1; done
[ "$fail" -eq 0 ] || exit 1
echo "all guard-lost cases passed"
