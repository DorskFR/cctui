#!/usr/bin/env bash
# Exercises phase_context_pack() from deploy/worker-entrypoint.sh: a pack's
# subdir, base layer and links stay inside the pack, and later layers replace
# earlier ones.
set -u

ENTRY="${1:-$(cd "$(dirname "$0")/.." && pwd)/worker-entrypoint.sh}"
T=$(cd "$(mktemp -d)" && pwd -P); trap 'chmod -R u+rwx "$T"; rm -rf "$T"' EXIT
fail=0
ok()   { printf '  ok   %s\n' "$1"; }
bad()  { printf '  FAIL %s\n' "$1"; fail=1; }
check(){ if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: expected [$2] got [$3]"; fi; }

for fn in git_retry pack_dir_src pack_put pack_home_dir pack_dir_inside pack_link_roots pack_link_allowed pack_drop_foreign_links phase_context_pack; do
    eval "$(awk "/^$fn\\(\\)/,/^}/" "$ENTRY")"
done
log() { echo "cctui-worker: $*"; }
DIRS=""
pack_dirs() { printf '%s' "$DIRS"; }
pack_dir_target() { printf '%s' "${DIRS:+$1}"; }
mkdir_worker() { mkdir -p "$1"; }
pack_wire_instructions() { :; }
adapter_kind() { echo codex; }
chown() { :; }
export TMPDIR="$T/tmp" CCTUI_GIT_RETRY_DELAYS=""
# The entrypoint wires into /home/$WORKER_USER.
WORKER_USER="..$T/home"
# What the agent may read outside the pack, beside the built-in list.
CCTUI_WORKER_EXTRA_RO="$T/host"
mkdir -p "$T/bin" "$T/tmp" "$T/host/open"
if [ "$(id -u)" = 0 ]; then
    unset -f chown
    WORKER_UID=65534
    chmod 755 "$T" "$T/bin"; chmod 1777 "$T/tmp"
    as_worker() { setpriv --reuid=65534 --regid=65534 --clear-groups "$@"; }
else
    WORKER_UID=$(id -u)
    as_worker() { "$@"; }
fi
ROOT=0
is_root() { return "$ROOT"; }

# Clones by unpacking $PACK.
cat > "$T/bin/git" <<'EOF'
#!/bin/sh
for a; do dest=$a; done
cp -a "$PACK/." "$dest/"
EOF
chmod 755 "$T/bin/git"
PATH="$T/bin:$PATH"

setup() {
    CONTEXT_DIR="$T/ctx"; CONTEXT_PACK_URL=https://example.invalid/packs
    chmod -R u+rwx "$T/host"; rm -rf "$T/ctx" "$T/pack" "$T/host" "$T/fence"
    mkdir -p "$T/pack/sub" "$T/pack/_base" "$T/host/open" "$T/host/closed" "$T/host/mixed" \
        "$T/fence" "$T/ctx"
    printf 'CLOSED\n' > "$T/host/closed/file"
    printf 'FENCED\n' > "$T/fence/file"
    ln -s "$T/fence/file" "$T/host/mixed/file"
    printf 'SHARED\n' > "$T/host/open/skill.md"
    printf 'TARGET\n' > "$T/host/target"
    printf 'PACK\n' > "$T/pack/sub/AGENTS.md"
    printf 'BASE\n' > "$T/pack/_base/BASE.md"
    export PACK="$T/pack"
    chmod 0 "$T/host/closed/file"
    unset CONTEXT_PACK_REF TASK_PAYLOAD_JSON
    rm -rf "$T/home"; DIRS=""
    CONTEXT_PACK_SUBDIR=sub
}
run() { ( set -eu; phase_context_pack ) > "$T/out" 2>&1; echo $?; }
state() { if [ -L "$1" ]; then echo link; elif [ -e "$1" ]; then echo file; else echo absent; fi; }

echo "== 1. an ordinary pack: base, overlay, links inside it =="
setup
ln -s AGENTS.md "$T/pack/sub/CLAUDE.md"; ln -s BASE.md "$T/pack/_base/AGENTS.md"
check "exit status" 0 "$(run)"
check "pack wins over the base's link" PACK "$(cat "$T/ctx/AGENTS.md")"
check "the base file keeps its text" BASE "$(cat "$T/ctx/BASE.md")"
check "an inner link stays" link "$(state "$T/ctx/CLAUDE.md")"
check "and reads" PACK "$(cat "$T/ctx/CLAUDE.md")"
setup; CONTEXT_PACK_SUBDIR=""
check "a pack without a subdir" "0 PACK" "$(run) $(cat "$T/ctx/sub/AGENTS.md")"

echo "== 2. a subdir outside the clone is refused =="
setup; CONTEXT_PACK_SUBDIR=../../host/open
check "with .." 1 "$(run)"
check "nothing copied" absent "$(state "$T/ctx/skill.md")"
setup; ln -s "$T/host/open" "$T/pack/out"; CONTEXT_PACK_SUBDIR=out
check "through a link" 1 "$(run)"
check "nothing copied" absent "$(state "$T/ctx/skill.md")"

echo "== 3. a base outside the clone is ignored =="
setup; rm -rf "$T/pack/_base"; ln -s "$T/host/open" "$T/pack/_base"
check "exit status" 0 "$(run)"
check "no base" absent "$(state "$T/ctx/skill.md")"
check "the pack is there" PACK "$(cat "$T/ctx/AGENTS.md")"
setup; printf 'base = "../../../host/open"\n' > "$T/pack/sub/pack.toml"
check "pack.toml: exit status" 0 "$(run)"
check "pack.toml: no base" absent "$(state "$T/ctx/skill.md")"

echo "== 4. the pack replaces a link of its base =="
setup; ln -s "$T/host/target" "$T/pack/_base/x"; printf 'SECOND\n' > "$T/pack/sub/x"
check "exit status" 0 "$(run)"
check "the target is untouched" TARGET "$(cat "$T/host/target")"
check "the pack's file is a file" "file SECOND" "$(state "$T/ctx/x") $(cat "$T/ctx/x")"

echo "== 5. links to paths closed to the agent are dropped, others stay =="
setup
ln -s "$T/host/closed/file" "$T/pack/sub/shut"
ln -s "$T/host/closed" "$T/pack/sub/shuts"
ln -s "$T/host/closed/file" "$T/pack/sub/$(printf 'two\nlines')"
ln -s "$T/host/open" "$T/pack/sub/shared"
ln -s "$T/fence/file" "$T/pack/sub/fenced"
ln -s "$T/host/mixed" "$T/pack/sub/mixed"
ln -s /etc/hosts "$T/pack/sub/hosts"
ln -s /proc/self/environ "$T/pack/sub/environ"
check "exit status" 0 "$(run)"
check "file" absent "$(state "$T/ctx/shut")"
check "directory" absent "$(state "$T/ctx/shuts")"
check "name with a newline" absent "$(state "$T/ctx/$(printf 'two\nlines')")"
check "outside the list" absent "$(state "$T/ctx/fenced")"
check "a directory that leads outside the list" absent "$(state "$T/ctx/mixed")"
check "/proc" absent "$(state "$T/ctx/environ")"
check "/etc" link "$(state "$T/ctx/hosts")"
check "readable target" SHARED "$(cat "$T/ctx/shared/skill.md")"

echo "== 6. the same holds for a worker that is not root =="
setup; ROOT=1
ln -s "$T/fence/file" "$T/pack/sub/fenced"
ln -s "$T/host/open" "$T/pack/sub/shared"
check "exit status" 0 "$(run)"
check "outside the list" absent "$(state "$T/ctx/fenced")"
check "readable target" SHARED "$(cat "$T/ctx/shared/skill.md")"
ROOT=0

echo "== 7. two dirs wired to one target: the second replaces a link of the first =="
setup; mkdir "$T/pack/sub/a" "$T/pack/sub/b"
ln -s "$T/host/target" "$T/pack/sub/a/x"; printf 'SECOND\n' > "$T/pack/sub/b/x"
DIRS="skills a
skills b"
check "exit status" 0 "$(run)"
check "the target is untouched" TARGET "$(cat "$T/host/target")"
check "the second file is a file" "file SECOND" "$(state "$T/home/skills/x") $(cat "$T/home/skills/x")"

echo "== 8. a home directory that is a link =="
setup; mkdir -p "$T/pack/sub/a" "$T/home/own" "$T/host/system"
printf 'PACK\n' > "$T/pack/sub/a/x"; DIRS="skills a"
command chown -R "$WORKER_UID" "$T/home" 2>/dev/null
ln -s own "$T/home/skills"
check "inside the home: exit status" 0 "$(run)"
check "inside the home: wired" PACK "$(cat "$T/home/own/x")"
if [ "$(id -u)" = 0 ]; then
    setup; mkdir -p "$T/pack/sub/a" "$T/home" "$T/host/system"
    printf 'PACK\n' > "$T/pack/sub/a/x"; DIRS="skills a"
    ln -s "$T/host/system" "$T/home/skills"
    check "outside it: exit status" 0 "$(run)"
    check "outside it: nothing written" absent "$(state "$T/host/system/x")"
    check "outside it: the owner stays" 0 "$(stat -c %u "$T/host/system")"
fi

echo "== 9. MCP servers are merged into the home's file with the worker's rights =="
adapter_kind() { echo claude; }
servers() { as_worker jq -r '[.mcpServers // {} | keys[]] + [.secret // empty] | join(" ")' "$T/home/.mcp.json"; }
setup_mcp() {
    setup; mkdir -p "$T/home"
    printf '{"mcpServers":{"pack":{}}}' > "$T/pack/sub/mcp.json"
    command chown "$WORKER_UID" "$T/home" 2>/dev/null
}
setup_mcp
check "no file yet" "0 pack" "$(run) $(servers)"
setup_mcp; printf '{"secret":"kept","mcpServers":{"own":{}}}' > "$T/home/.mcp.json"
chmod 644 "$T/home/.mcp.json"
check "beside the worker's own" "0 own pack kept" "$(run) $(servers)"
setup_mcp; printf 'not json' > "$T/home/.mcp.json"
check "no JSON stays as it is" "0 not json" "$(run) $(cat "$T/home/.mcp.json")"
setup_mcp; printf '{"secret":"ROOT","mcpServers":{}}' > "$T/host/closed/json"
chmod 0 "$T/host/closed/json"; ln -s "$T/host/closed/json" "$T/home/.mcp.json"
check "through a link to a closed file" "0 pack" "$(run) $(servers)"
check "the link is replaced" file "$(state "$T/home/.mcp.json")"
setup_mcp; mkfifo "$T/home/.mcp.json"
# Ends a reader that waits at the pipe.
{ sleep 5; [ ! -p "$T/home/.mcp.json" ] || timeout 1 sh -c ': > "$1"' _ "$T/home/.mcp.json"; } 2>/dev/null &
_from=$(date +%s)
check "a pipe is replaced" "0 pack file" "$(run) $(servers) $([ -f "$T/home/.mcp.json" ] && echo file)"
check "and nobody waits at it" yes "$([ $(($(date +%s) - _from)) -lt 4 ] && echo yes)"

echo
[ "$fail" = 0 ] && echo "ALL PASS" || echo "FAILURES"
exit "$fail"
