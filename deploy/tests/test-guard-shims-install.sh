#!/usr/bin/env bash
# Exercises install_guard_shims() from deploy/worker-entrypoint.sh: with a live
# guard the OpenCode plugin lands in OPENCODE_CONFIG_DIR and the Codex shim is
# registered once in $CODEX_HOME/hooks.json; without one nothing is installed.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
ENTRY="${1:-$here/../worker-entrypoint.sh}"
fail=0
ok()   { printf '  ok   %s\n' "$1"; }
bad()  { printf '  FAIL %s\n' "$1"; fail=1; }
check(){ if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: expected [$2] got [$3]"; fi; }
log()  { :; }

for _fn in is_root as_worker worker_dir worker_json pack_put install_guard_shims; do
    eval "$(awk "/^${_fn}\\(\\)/,/^}/" "$ENTRY")"
done
type install_guard_shims >/dev/null 2>&1 || { echo "FAIL install_guard_shims not found"; exit 1; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
WORKER_USER=worker
WORKER_UID="$(id -u)"
GUARD_SHIMS_DIR="$(cd "$here/../guard-shims" && pwd)"
CLAUDE_CONFIG_DIR="$tmp/claude"
CCTUI_GUARD_URL=http://127.0.0.1:9999
CLAUDE_MANAGED_SETTINGS="$tmp/managed.json"
GUARD_STATE="$tmp/guard/state"
fail_dispatch() { echo "$1" > "$tmp/failed"; exit 1; }
claude_cmds() { jq -c '[.hooks.PreToolUse[] | .matcher as $m | .hooks[] | "\($m) \(.command)"]' "$CLAUDE_CONFIG_DIR/settings.json"; }
shim_cmd="$GUARD_SHIMS_DIR/codex/pretool.sh"
count_cmd() { jq --arg c "$shim_cmd" '[.hooks.PreToolUse[].hooks[] | select(.command == $c)] | length' "$1"; }

echo "== 1. guard off installs nothing =="
(GUARD_ON=off; CODEX_HOME="$tmp/c1"; OPENCODE_CONFIG_DIR="$tmp/o1"; install_guard_shims)
check "no codex dir" no "$([ -e "$tmp/c1" ] && echo yes || echo no)"
check "nothing for claude" no "$([ -e "$tmp/claude" ] && echo yes || echo no)"
check "no opencode dir" no "$([ -e "$tmp/o1" ] && echo yes || echo no)"

echo "== 2. guard on installs both shims =="
got_dir=$(GUARD_ON=on; CODEX_HOME="$tmp/c2"; OPENCODE_CONFIG_DIR="$tmp/o2"
    install_guard_shims; printf '%s' "$OPENCODE_CONFIG_DIR")
check "OPENCODE_CONFIG_DIR exported" "$tmp/o2" "$got_dir"
check "plugin copied" same \
    "$(cmp -s "$GUARD_SHIMS_DIR/opencode/plugins/cctui-guard.js" "$tmp/o2/plugins/cctui-guard.js" && echo same)"
check "codex shim registered once" 1 "$(count_cmd "$tmp/c2/hooks.json")"
check "shim is executable" yes "$([ -x "$shim_cmd" ] && echo yes)"

echo "== 3. re-run is idempotent =="
(GUARD_ON=on; CODEX_HOME="$tmp/c2"; OPENCODE_CONFIG_DIR="$tmp/o2"; install_guard_shims)
check "still one entry" 1 "$(count_cmd "$tmp/c2/hooks.json")"

echo "== 4. existing codex hooks are kept =="
mkdir -p "$tmp/c4"
printf '%s\n' '{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"/x/own.sh"}]}],"Stop":[{"hooks":[{"type":"command","command":"/x/stop.sh"}]}]}}' \
    > "$tmp/c4/hooks.json"
(GUARD_ON=on; CODEX_HOME="$tmp/c4"; OPENCODE_CONFIG_DIR="$tmp/o4"; install_guard_shims)
check "own PreToolUse kept" "/x/own.sh" "$(jq -r '.hooks.PreToolUse[0].hooks[0].command' "$tmp/c4/hooks.json")"
check "Stop kept" "/x/stop.sh" "$(jq -r '.hooks.Stop[0].hooks[0].command' "$tmp/c4/hooks.json")"
check "shim appended" 1 "$(count_cmd "$tmp/c4/hooks.json")"

echo "== claude is watched, or enforced when the operator says so =="
own='{"permissions":{"defaultMode":"x"},"hooks":{"PreToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"/x/pack.sh"}]}]}}'
watching="* $GUARD_SHIMS_DIR/claude/pretool.sh watch $CCTUI_GUARD_URL"
enforcing="* $GUARD_SHIMS_DIR/claude/pretool.sh enforce $CCTUI_GUARD_URL"
printf '%s\n' "$own" > "$tmp/claude/settings.json"
for value in '' watch nonsense; do
    (GUARD_ON=on; CCTUI_GUARD_CLAUDE=$value; CODEX_HOME="$tmp/c7"; OPENCODE_CONFIG_DIR="$tmp/o7"; install_guard_shims)
    check "[$value] watches, once, beside the pack's hook" "[\"* /x/pack.sh\",\"$watching\"]" "$(claude_cmds)"
done
(GUARD_ON=on; CCTUI_GUARD_CLAUDE=enforce; CODEX_HOME="$tmp/c7"; OPENCODE_CONFIG_DIR="$tmp/o7"; install_guard_shims)
check "enforce replaces it" "[\"* /x/pack.sh\",\"$enforcing\"]" "$(claude_cmds)"
check "other settings stay" x "$(jq -r .permissions.defaultMode "$tmp/claude/settings.json")"
check "shim is executable" yes "$([ -x "$GUARD_SHIMS_DIR/claude/pretool.sh" ] && echo yes)"
printf 'not json' > "$tmp/claude/settings.json"
(GUARD_ON=on; CODEX_HOME="$tmp/c7"; OPENCODE_CONFIG_DIR="$tmp/o7"; install_guard_shims)
check "invalid settings are left untouched" "not json" "$(cat "$tmp/claude/settings.json")"
rm -rf "${tmp:?}/claude"

echo "== an image with managed settings gets the mode only =="
sed "s#/usr/local/share/cctui/guard-shims#$GUARD_SHIMS_DIR#" "$here/../claude-managed-settings.json" > "$tmp/managed.json"
check "its hook is this shim" "$GUARD_SHIMS_DIR/claude/pretool.sh managed" \
    "$(jq -r '.hooks.PreToolUse[0].hooks[0].command' "$tmp/managed.json")"
managed() { (GUARD_ON=on; CCTUI_GUARD_CLAUDE=$1; CODEX_HOME="$tmp/c8"; OPENCODE_CONFIG_DIR="$tmp/o8"; install_guard_shims); }
managed enforce
check "no mode, no agent" 1 "$(grep -c "can't be written" "$tmp/failed")"
mkdir "$tmp/guard"
for value in '' enforce; do
    managed "$value"
    check "[$value] is written down" "${value:-watch}" "$(cat "$tmp/guard/claude-mode")"
done
check "nothing in the agent's own settings" no "$([ -e "$tmp/claude/settings.json" ] && echo yes || echo no)"
rm -f "$tmp/managed.json"

echo "== 5. invalid hooks.json is left untouched =="
mkdir -p "$tmp/c5"
printf 'not json' > "$tmp/c5/hooks.json"
(GUARD_ON=on; CODEX_HOME="$tmp/c5"; OPENCODE_CONFIG_DIR="$tmp/o5"; install_guard_shims)
check "file unchanged" "not json" "$(cat "$tmp/c5/hooks.json")"

rm -rf "${tmp:?}/claude"
echo "== 6. missing shims dir is a no-op =="
(GUARD_ON=on; GUARD_SHIMS_DIR="$tmp/none"; CODEX_HOME="$tmp/c6"; OPENCODE_CONFIG_DIR="$tmp/o6"; install_guard_shims)
check "no codex dir" no "$([ -e "$tmp/c6" ] && echo yes || echo no)"
check "no opencode dir" no "$([ -e "$tmp/o6" ] && echo yes || echo no)"
check "nothing for claude" no "$([ -e "$tmp/claude" ] && echo yes || echo no)"

[ "$fail" -eq 0 ] || exit 1
echo "all guard-shims install cases passed"
