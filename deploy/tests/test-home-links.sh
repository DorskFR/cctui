#!/usr/bin/env bash
# A home that outlives a worker may hold links an earlier agent left where the
# start script puts its own files. Run as root in the entrypoint's place, no
# phase may write to, create or chown what such a link points to.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
SHIMS="$(cd "$(dirname "$0")/../guard-shims" && pwd)"
fail=0
check(){ if [ "$2" = "$3" ]; then printf '  ok   %s\n' "$1"; else printf '  FAIL %s: expected [%s] got [%s]\n' "$1" "$2" "$3"; fail=1; fi; }

T=$(mktemp -d); trap 'chmod -R u+w "$T"; rm -rf "$T"' EXIT
H="$T/home/worker"
log() { :; }
for fn in adapter_kind mkdir_worker worker_dir worker_json pack_put pack_home_dir pack_dir_inside \
    wire_gpg_forwarding phase_acp_config phase_codex_package phase_permissions install_guard_shims; do
    eval "$(awk "/^${fn}\\(\\)/,/^}/" "$ENTRY" | sed "s#/home/\\\$#$T/home/\$#g")"
done
is_root() { return 0; }
as_worker() { "$@"; }
chown() { for _a; do case "$_a" in -*|*:*) ;; *) readlink -f "$_a" >> "$T/chowned" ;; esac; done; }
ACP_AGENTS="gemini qwen goose"
WORKER_USER=worker WORKER_UID=1000 GUARD_ON=on GUARD_SHIMS_DIR=$SHIMS
CCTUI_DISPATCH_WORKDIR=/workspace/r
CODEX_PACKAGE_DIR="$T/pkg"; mkdir -p "$CODEX_PACKAGE_DIR"
printf '#!/bin/sh\n' > "$CODEX_PACKAGE_DIR/codex"; chmod +x "$CODEX_PACKAGE_DIR/codex"
unset CLAUDE_CONFIG_DIR CODEX_HOME OPENCODE_CONFIG_DIR WORKER_HOME

fresh() { chmod -R u+w "$T/out" 2>/dev/null; rm -rf "${H:?}" "$T/out" "$T/chowned"; mkdir -p "$H" "$T/out"; : > "$T/chowned"; }
phases() {
    phase_codex_package
    phase_permissions
    unset OPENCODE_CONFIG_DIR
    for TASK_ADAPTER in gemini goose; do phase_acp_config; done
}
outside() { grep -c "^$T/out" "$T/chowned"; }

echo "== links in place of files =="
fresh
mkdir -p "$H/.claude" "$H/.codex" "$H/.gemini" "$H/.config/goose" "$H/.config/cctui/opencode/plugins"
i=0
for f in .claude/settings.json .claude/.claude.json .codex/hooks.json .gemini/settings.json \
    .config/cctui/opencode/plugins/cctui-guard.js; do
    i=$((i + 1)); printf '{"kept":%s}\n' "$i" > "$T/out/$i"; ln -s "$T/out/$i" "$H/$f"
done
before=$(cat "$T"/out/*)
phases
check "no target changed" "$before" "$(cat "$T"/out/*)"
check "no target chowned" 0 "$(outside)"
check "claude's settings are its own file" "false bypassPermissions" \
    "$([ -L "$H/.claude/settings.json" ] && echo true || echo false) $(jq -r .permissions.defaultMode "$H/.claude/settings.json")"
check "the guard's hook is in it" 1 "$(jq '[.hooks.PreToolUse[].hooks[]] | length' "$H/.claude/settings.json")"
check "trust is seeded" true "$(jq '.projects["/workspace/r"].hasTrustDialogAccepted' "$H/.claude/.claude.json")"
check "opencode's plugin is a copy" same "$(cmp -s "$SHIMS/opencode/plugins/cctui-guard.js" "$H/.config/cctui/opencode/plugins/cctui-guard.js" && echo same)"

echo "== links that lead to nothing yet =="
fresh
mkdir -p "$H/.claude" "$H/.codex" "$H/.gemini"
for f in .claude/settings.json .claude/.claude.json .codex/hooks.json .gemini/settings.json; do
    ln -s "$T/out/${f##*/}" "$H/$f"
done
phases
check "no target was created" "" "$(ls -A "$T/out")"

echo "== links in place of directories =="
fresh
for d in .claude .codex .gemini .config; do mkdir "$T/out/$d"; ln -s "$T/out/$d" "$H/$d"; done
chmod a-w "$T"/out/.[a-z]*
phases 2>/dev/null
check "nothing was written" "" "$(find "$T/out" -mindepth 2)"
check "no target chowned" 0 "$(outside)"

echo "== a home without links =="
fresh
phases
check "directories belong to the worker" yes "$(for d in .claude .codex .gemini .config .config/goose .config/cctui/opencode; do
    grep -qxF "$(readlink -f "$H/$d")" "$T/chowned" || echo "$d"; done; echo yes)"
check "codex's package is linked" "$CODEX_PACKAGE_DIR" "$(readlink "$H/.codex/packages/standalone/current")"
check "codex's hook" 1 "$(jq '[.hooks.PreToolUse[].hooks[]] | length' "$H/.codex/hooks.json")"
check "goose's config" yes "$([ -e "$H/.config/goose/config.yaml" ] && echo yes)"

[ "$fail" -eq 0 ] || exit 1
echo "all home-links cases passed"
