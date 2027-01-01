#!/bin/sh
# Claude Code PreToolUse hook: asks cctui-guard (POST /check?dialect=claude)
# and blocks with exit 2, the reason on stderr. Claude runs the tool when a
# hook crashes, exits non-2 or prints invalid JSON, so everything that is not
# an explicit guard allow exits 2. An allow prints nothing: it adds no grant.
#
# `pretool.sh watch [URL]` refuses nothing: the guard judges and logs the call,
# and whatever fails here, Claude goes on, about two seconds later at most.
#
# `pretool.sh managed [DIR]` is for Claude's managed settings: DIR/claude-mode
# says for each call whether to watch, DIR/guard.sock is the guard. The agent can
# write neither. Without a claude-mode no guard was started for this job.

# Nothing of the agent's may answer for these: its PATH, ~/.jq, ~/.curlrc.
PATH=/usr/local/bin:/usr/bin:/bin HOME=/
export PATH HOME
block() {
    printf '%s\n' "$1" >&2
    exit 2
}
mode='' limit=${CCTUI_GUARD_TIMEOUT:-10} socket=''
if [ "${1:-}" = managed ]; then
    dir=${2:-/var/run/workflow-guard}
    [ -e "$dir/claude-mode" ] || exit 0
    socket=$dir/guard.sock limit=10
    case "$(cat "$dir/claude-mode" 2>/dev/null)" in
        watch) set -- watch http://localhost ;;
        *) set -- enforce http://localhost ;;
    esac
fi
if [ "${1:-}" = watch ]; then
    # busybox sh ends with 2 when it can't fork, which Claude takes for a refusal.
    trap 'exit 0' EXIT
    block() { exit 0; }
    mode='&mode=watch' limit=2
fi
trap 'block "cctui-guard shim: interrupted — failing closed"' HUP INT TERM

url=${2:-${CCTUI_GUARD_URL:-}}
[ -n "$url" ] || block "cctui-guard shim: CCTUI_GUARD_URL is unset — failing closed"

input=$(cat) || block "cctui-guard shim: cannot read the hook input — failing closed"
body=$(printf '%s' "$input" | jq -ce '
    {tool_name: (.tool_name | select(type == "string" and . != "")),
     tool_input: (.tool_input // {})}
    + (if .cwd | type == "string" then {cwd} else {} end)' 2>/dev/null) \
    || block "cctui-guard shim: hook input is not a tool call — failing closed"

resp=$(printf '%s' "$body" | curl -q -sS -f --noproxy '*' --max-time "$limit" \
    ${socket:+--unix-socket "$socket"} \
    -H 'content-type: application/json' --data-binary @- \
    "${url%/}/check?dialect=claude$mode" 2>/dev/null) \
    || block "cctui-guard shim: guard unreachable or failing at $url — failing closed"

decision=$(printf '%s' "$resp" \
    | jq -er '.hookSpecificOutput.permissionDecision | strings' 2>/dev/null) \
    || block "cctui-guard shim: invalid guard response — failing closed"

case $decision in
    allow) exit 0 ;;
    deny | ask)
        reason=$(printf '%s' "$resp" \
            | jq -r '.hookSpecificOutput.permissionDecisionReason // empty' 2>/dev/null)
        block "${reason:-cctui-guard: blocked}"
        ;;
    *) block "cctui-guard shim: unknown guard decision '$decision' — failing closed" ;;
esac
