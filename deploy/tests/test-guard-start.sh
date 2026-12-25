#!/usr/bin/env bash
# A guard that refuses its prompt or rules ends the worker with a failure; one
# that is only slow to answer does not. The guard itself says whether the prompt
# needs it, and without that answer the agent does not start. Nor does it where a
# rule would go unguarded: a prompt file nobody finds, rules in a prompt sent as
# text.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
ENTRY="${1:-$here/../worker-entrypoint.sh}"
fail=0
check() { if [ "$2" = "$3" ]; then printf '  ok   %s\n' "$1"; else printf '  FAIL %s: expected [%s] got [%s]\n' "$1" "$2" "$3"; fail=1; fi; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
mkdir -p "$work/ctx/prompts" "$work/prompts"
printf '# Step 1: Go\n[allowed]: *\n' > "$work/ctx/prompts/prompt.md"
printf 'other' > "$work/prompts/prompt.md"
printf '# Step 1: Go\n[allowed]: *\n' > "$work/prompts/mounted.md"
printf '#!/bin/sh\nexit 22\n' > "$work/bin/curl"
chmod +x "$work/bin/curl"

{
    echo 'set -eu'
    echo 'log() { echo "cctui-worker: $*"; }'
    echo 'url_hostport() { :; }; gateway_hostports() { :; }; guard_proxy_ready_addr() { :; }'
    echo 'guard_exec_on() { return 1; }; is_root() { return 0; }'
    echo 'CONTEXT_DIR=$WORK/ctx CCTUI_DISPATCH_PROMPT_DIRS=$WORK/ctx/prompts:$WORK/prompts GUARD_STATE=$WORK/s/state POLICY_FILE=$WORK/s/policy GUARD_PORT=1 GUARD_PID= CCTUI_BASE_URL=x GUARD_ON=off RESULT_FILE=$WORK/result.json TERMINATION_LOG=$WORK/termination'
    for fn in guard_ended fail_dispatch resolve_prompt_path prompt_wants_guard unguarded phase_guard; do awk "/^${fn}\\(\\)/,/^}/" "$ENTRY"; done
    echo 'phase_guard'
    echo 'echo "agent started, guard $GUARD_ON"'
    echo 'kill "$GUARD_PID" 2>/dev/null || true'
} > "$work/start.sh"

start() {
    printf '#!/bin/sh\n[ "$1" != wants ] || { %s; }\n%s\n' "${2:-exit 0}" "$1" > "$work/bin/cctui-guard"
    chmod +x "$work/bin/cctui-guard"
    out=$(WORK="$work" PATH="$work/bin:$PATH" TASK_PROMPT_FILE="${FILE-prompt.md}" TASK_PAYLOAD_JSON="${PAYLOAD:-}" \
        sh "$work/start.sh" 2>&1)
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
check "and nothing says that tools are not gated" 0 "$(grep -c 'tools=ALL' <<<"$out")"
start 'exec sleep 30' 'echo "no steps with rules"; exit 3'
check "a prompt without rules runs without a guard" "0 1" "$code $(grep -c 'agent started, guard off' <<<"$out")"
check "and the log says so" 1 "$(grep -c 'tools=ALL' <<<"$out")"
for answer in 'echo "unrecognized subcommand" >&2; exit 2' 'exit 1' 'exit 101' 'kill -9 $$'; do
    start 'exec sleep 30' "$answer"
    check "no answer, no agent: $answer" "1 0" "$code $started"
done
start 'exec sleep 30' 'printf "error: unrecognized subcommand\n\nFor more information, try --help.\n" >&2; exit 2'
check "the caller reads the first line of the answer" 1 "$(jq -r .error "$work/result.json" | grep -c 'exit 2.*unrecognized subcommand')"

FILE=mounted.md start 'exec sleep 30'
check "a prompt mounted at /prompts gets its guard" "0 1" "$code $(grep -c "guard: started (prompt=$work/prompts/mounted.md" <<<"$out")"
FILE=prompt.md start 'exec sleep 30'
check "the pack's prompt comes first" 1 "$(grep -c "guard: started (prompt=$work/ctx/prompts/prompt.md" <<<"$out")"
for file in none.md /none/none.md; do
    FILE=$file start 'exec sleep 30'
    check "no file, no agent: $file" "1 0 1" "$code $started $(jq -r .error "$work/result.json" | grep -c "$file not found")"
done

# The fake guard says yes to a text with a rule in it.
asks='grep -q "^\[" "$2" && exit 0; echo "no rules"; exit 3'
FILE='' PAYLOAD='{"prompt":"Fix it.\n[disallowed]: git push"}' start 'exec sleep 30' "$asks"
check "rules in a prompt sent as text, no agent" "1 0 1" "$code $started $(jq -r .error "$work/result.json" | grep -c 'send it as prompt_file')"
for payload in '{"prompt":"Fix it.\nIt is \"quoted\"."}' '{"prompt":""}' '{"prompt":null}' '{}'; do
    FILE='' PAYLOAD=$payload start 'exec sleep 30' "$asks"
    check "a plain prompt sent as text runs: $payload" "0 1" "$code $(grep -c 'agent started, guard off' <<<"$out")"
done
PAYLOAD='{"prompt":"Fix it."}' start 'exec sleep 30' "$asks"
check "a file named beside the text still brings its guard" "0 1" "$code $(grep -c 'agent started, guard on' <<<"$out")"
FILE=none.md PAYLOAD='{"prompt":"Fix it."}' start 'exec sleep 30' "$asks"
check "a missing file beside the text does not matter" "0 1" "$code $(grep -c 'agent started, guard off' <<<"$out")"

rm "$work/bin/cctui-guard"
out=$(WORK="$work" PATH="$work/bin:$PATH" TASK_PROMPT_FILE=prompt.md sh "$work/start.sh" 2>&1)
check "no guard installed, no agent" "1 0" "$? $(grep -c 'agent started' <<<"$out")"
exit "$fail"
