#!/usr/bin/env bash
# deploy/local/quickstart.sh against stand-ins for Docker, the server and the daemon.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf -- "${tmp:?}"' EXIT
repo="$tmp/repo"
home="$tmp/home"
config="$home/.config/cctui/daemon.toml"
mkdir -p "$repo/deploy/local" "$repo/packaging" "$tmp/bin"
cp "$here/../deploy/local/quickstart.sh" "$repo/deploy/local/"

fail() {
  echo "FAIL: $*" >&2
  cat "$tmp/out" >&2
  exit 1
}
fake() { cat > "$1" && chmod +x "$1"; }

# Only these, so that a tool of this computer never stands in for a missing one.
for tool in bash sh cat cp cut dirname grep mkdir sed seq sleep tail touch; do ln -s "$(command -v "$tool")" "$tmp/bin/$tool"; done
for tool in git openssl claude; do fake "$tmp/bin/$tool" <<< '#!/bin/sh'; done
fake "$tmp/bin/uname" <<< $'#!/bin/sh\necho Linux'
fake "$tmp/bin/id" <<< $'#!/bin/sh\necho "${FAKE_UID:-1000}"'
fake "$tmp/bin/docker" <<< $'#!/bin/sh\n[ "$1" != "$FAKE_DOCKER_FAILS" ]'
fake "$tmp/bin/make" <<FAKE
#!/bin/sh
echo "make \$*" >> "$tmp/calls"
[ -f deploy/local/.env ] || echo CCTUI_ADMIN_TOKENS=secret,second > deploy/local/.env
FAKE
fake "$tmp/bin/curl" <<FAKE
#!/bin/sh
case "\$*" in
  *sessions/spawn*) echo "spawn \$*" >> "$tmp/calls" && touch "$tmp/session" ;;
  */machines/resources*) echo "[{\"machine_id\":\"\${FAKE_MACHINE:-m-1}\"}]" ;;
  */sessions*) [ ! -f "$tmp/session" ] || echo "{\"sessions\":[{\"working_dir\":\"$home/cctui-test\"}]}" ;;
esac
FAKE
fake "$tmp/daemon" <<FAKE
#!/bin/sh
echo "daemon \$*" >> "$tmp/calls"
[ "\$1" != status ] || echo "service: \${FAKE_SERVICE:-running}"
FAKE
fake "$repo/packaging/install.sh" <<FAKE
#!/bin/sh
echo "install \$*" >> "$tmp/calls"
mkdir -p "$home/.config/cctui" "$home/.local/bin"
printf 'server_url = "%s"\nmachine_id = "m-1"\n' "\$2" > "$config"
cp "$tmp/daemon" "$home/.local/bin/cctui-daemon"
FAKE

run() {
  : > "$tmp/calls"
  env -i HOME="$home" PATH="$tmp/bin" "$@" bash "$repo/deploy/local/quickstart.sh" > "$tmp/out" 2>&1
}
fresh() {
  rm -rf -- "${home:?}" "$repo/deploy/local/.env" "$tmp/session"
  mkdir -p "$home"
}
said() { grep -qF -- "$1" "$tmp/out" || fail "it does not say: $1"; }
called() { grep -qF -- "$1" "$tmp/calls" || fail "not called: $1"; }
untouched() { [ ! -s "$tmp/calls" ] || fail "$1, yet it went on: $(cat "$tmp/calls")"; }

fresh
run || fail "a first run"
called "make --no-print-directory local/up"
called "install --server-url http://localhost:8088 --token secret"
called '"machine_id": "m-1"'
called "Bearer secret"
said "Open http://localhost:8088"
[ -d "$home/cctui-test" ] || fail "no folder for the session"

run || fail "a second run"
said "enrolled already"
said "There is a session"
! grep -qE 'install|spawn' "$tmp/calls" || fail "the second run installs or starts again"

run FAKE_SERVICE="not running" || fail "a stopped daemon"
called "daemon service install"

if run FAKE_MACHINE=m-2; then fail "a machine the server does not know"; fi
said "--again"

for tool in docker git openssl curl claude; do
  fresh
  mv "$tmp/bin/$tool" "$tmp/kept"
  if run; then fail "went on without $tool"; fi
  mv "$tmp/kept" "$tmp/bin/$tool"
  said "not installed: $tool."
  untouched "$tool is missing"
done

fresh
for broken in compose info; do
  if run FAKE_DOCKER_FAILS=$broken; then fail "went on without docker $broken"; fi
  untouched "docker $broken fails"
done
if run FAKE_UID=0; then fail "ran as root"; fi
untouched "it is root"

mkdir -p "$home/.config/cctui"
echo 'server_url = "https://cctui.example.net"' > "$config"
if run; then fail "took over the daemon of another server"; fi
said "another server, https://cctui.example.net"
untouched "the daemon belongs to another server"

fresh
echo CCTUI_UI_PORT=8089 > "$repo/deploy/local/.env"
echo CCTUI_ADMIN_TOKENS=secret >> "$repo/deploy/local/.env"
run || fail "another port"
called "install --server-url http://localhost:8089"

# The images are amd64 only: every service asks for that, whatever this computer is.
platforms() {
  env "$@" CCTUI_ADMIN_TOKENS=a CCTUI_VAULT_KEY=b docker compose -f "$here/../deploy/local/docker-compose.yaml" config > "$tmp/out" 2>&1 ||
    fail "docker compose cannot read the file"
  grep -E '^    (image|platform):' "$tmp/out" | sed 's/: .*:.*//; s/^ *//' | sort | uniq -c | tr -s ' \n' ' '
}
[ "$(platforms -u DOCKER_DEFAULT_PLATFORM)" = " 3 image 3 platform: linux/amd64 " ] || fail "a service without linux/amd64"
[ "$(platforms DOCKER_DEFAULT_PLATFORM=linux/arm64)" = " 3 image 3 platform: linux/arm64 " ] || fail "it overrides the platform of the user"

echo "quickstart: all cases passed"
