#!/usr/bin/env bash
# Exercises phase_codex_package() from deploy/worker-entrypoint.sh: the baked
# codex package is linked where `codex app-server daemon` looks for it.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
fail=0
ok()   { printf '  ok   %s\n' "$1"; }
bad()  { printf '  FAIL %s\n' "$1"; fail=1; }
check(){ if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: expected [$2] got [$3]"; fi; }
log()  { :; }

for fn in worker_dir phase_codex_package; do
    eval "$(awk "/^$fn\\(\\)/,/^}/" "$ENTRY")"
done
is_root() { return 1; }
as_worker() { "$@"; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/pkg/bin"
printf '#!/bin/sh\n' > "$tmp/pkg/bin/codex"
chmod +x "$tmp/pkg/bin/codex"
ln -s bin/codex "$tmp/pkg/codex"
WORKER_UID="$(id -u)"
WORKER_USER=worker

echo "== 1. links current to the package =="
CODEX_PACKAGE_DIR="$tmp/pkg" CODEX_HOME="$tmp/home1" phase_codex_package
check "current target" "$tmp/pkg" "$(readlink "$tmp/home1/packages/standalone/current")"
check "current/codex runnable" "yes" "$([ -x "$tmp/home1/packages/standalone/current/codex" ] && echo yes)"
check "daemon target" "$tmp/pkg" "$(readlink "$tmp/home1/packages/app-server-daemon/current")"
check "daemon bin/codex runnable" "yes" "$([ -x "$tmp/home1/packages/app-server-daemon/current/bin/codex" ] && echo yes)"

echo "== 2. an existing install is left alone =="
mkdir -p "$tmp/home2/packages/standalone/current"
CODEX_PACKAGE_DIR="$tmp/pkg" CODEX_HOME="$tmp/home2" phase_codex_package
check "not a symlink" "" "$(readlink "$tmp/home2/packages/standalone/current")"
check "the other one is linked" "$tmp/pkg" "$(readlink "$tmp/home2/packages/app-server-daemon/current")"

echo "== 3. no baked package is a no-op =="
CODEX_PACKAGE_DIR="$tmp/missing" CODEX_HOME="$tmp/home3" phase_codex_package
check "nothing created" "no" "$([ -e "$tmp/home3" ] && echo yes || echo no)"
unset CODEX_PACKAGE_DIR
CODEX_HOME="$tmp/home4" phase_codex_package
check "unset dir is a no-op" "no" "$([ -e "$tmp/home4" ] && echo yes || echo no)"

echo "== 4. config.toml and AGENTS.md replace a link and keep the user's own keys =="
for fn in pack_put phase_codex_config phase_codex_pack; do
    eval "$(awk "/^$fn\\(\\)/,/^}/" "$ENTRY")"
done
adapter_is_codex() { return 0; }
CODEX_MARKER_BEGIN='# begin'; CODEX_MARKER_END='# end'
CONTEXT_DIR="$tmp/ctx"; mkdir -p "$CONTEXT_DIR/prompts" "$tmp/home5"
printf 'PACK\n' > "$CONTEXT_DIR/AGENTS.md"; printf 'PROMPT\n' > "$CONTEXT_DIR/prompts/go.md"
printf 'own = 1\nmodel = "old"\n' > "$tmp/target"
ln -s "$tmp/target" "$tmp/home5/config.toml"; ln -s "$tmp/target" "$tmp/home5/AGENTS.md"
export CODEX_HOME="$tmp/home5" OPENAI_API_KEY=k OPENAI_BASE_URL=https://example.invalid
for _ in 1 2; do phase_codex_config; phase_codex_pack; done
check "the target is untouched" 'own = 1
model = "old"' "$(cat "$tmp/target")"
check "own key kept once" 1 "$(grep -c '^own = 1$' "$tmp/home5/config.toml")"
check "one model" 'model = "gpt-5.6-sol"' "$(grep '^model = ' "$tmp/home5/config.toml")"
check "one managed block" 1 "$(grep -c '^# begin$' "$tmp/home5/config.toml")"
check "closed to others" 600 "$(stat -c %a "$tmp/home5/config.toml")"
check "AGENTS.md" PACK "$(cat "$tmp/home5/AGENTS.md")"
check "prompts" PROMPT "$(cat "$tmp/home5/prompts/go.md")"

[ "$fail" -eq 0 ] || exit 1
echo "all codex-package cases passed"
