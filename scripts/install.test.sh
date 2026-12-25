#!/usr/bin/env bash
# packaging/install.sh against a stand-in for curl, uname and the daemon.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf -- "${tmp:?}"' EXIT
mkdir -p "$tmp/bin" "$tmp/release"
sed 's/@TAG@/v9.9.9/' "$here/../packaging/install.sh" > "$tmp/install.sh"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

cat > "$tmp/release/daemon" <<FAKE
#!/bin/sh
echo "\$*" >> "$tmp/daemon.calls"
echo "\${CCTUI_ENROLL_TOKEN:-none}" >> "$tmp/daemon.tokens"
FAKE
for t in linux-amd64 linux-arm64 darwin-arm64; do cp "$tmp/release/daemon" "$tmp/release/cctui-daemon-$t"; done
(cd "$tmp/release" && sha256sum cctui-daemon-* > SHA256SUMS)

cat > "$tmp/bin/curl" <<FAKE
#!/bin/sh
while [ \$# -gt 0 ]; do
  case "\$1" in -o) out=\$2; shift 2 ;; --retry) shift 2 ;; -*) shift ;; *) url=\$1; shift ;; esac
done
echo "\$url" >> "$tmp/curl.calls"
cp "$tmp/release/\${url##*/}" "\$out"
FAKE
cat > "$tmp/bin/uname" <<'FAKE'
#!/bin/sh
case "$1" in -s) echo "$FAKE_OS" ;; -m) echo "$FAKE_ARCH" ;; -n) echo workstation ;; esac
FAKE
printf '#!/bin/sh\n' > "$tmp/bin/loginctl"
chmod +x "$tmp/bin/"*

run() {
  local os=$1 arch=$2
  shift 2
  : > "$tmp/daemon.calls"
  : > "$tmp/daemon.tokens"
  : > "$tmp/curl.calls"
  env -i HOME="$tmp/home" PATH="$tmp/bin:$PATH" CCTUI_ALLOW_ROOT=1 FAKE_OS="$os" FAKE_ARCH="$arch" \
    ${env_token:+CCTUI_ENROLL_TOKEN="$env_token"} \
    sh "$tmp/install.sh" "$@" > "$tmp/out" 2>&1
}
fresh() {
  rm -rf -- "${tmp:?}/home"
  mkdir -p "$tmp/home"
}
args=(--server-url https://cctui.example.net --token cctui_u_x)

for case in "Linux x86_64 linux-amd64" "Linux aarch64 linux-arm64" "Darwin arm64 darwin-arm64"; do
  read -r os arch want <<< "$case"
  fresh
  run "$os" "$arch" "${args[@]}" || { cat "$tmp/out"; fail "$case"; }
  grep -qx "https://github.com/DorskFR/cctui/releases/download/v9.9.9/cctui-daemon-$want" "$tmp/curl.calls" ||
    fail "$case took another binary: $(cat "$tmp/curl.calls")"
  printf '%s\n' "enroll --server-url https://cctui.example.net --name workstation" \
    "service install" | cmp - "$tmp/daemon.calls" || fail "$case: wrong steps"
  printf 'cctui_u_x\nnone\n' | cmp - "$tmp/daemon.tokens" || fail "$case: the token goes to enroll alone"
  if grep -q "old entry" "$tmp/out"; then fail "$case: a new machine has no old entry"; fi
  [ -x "$tmp/home/.local/bin/cctui-daemon" ] || fail "$case: not installed"
done

fresh
if run Darwin x86_64 "${args[@]}"; then fail "an Intel Mac has no binary"; fi
[ ! -s "$tmp/curl.calls" ] || fail "downloaded for a machine without a binary"

fresh
mv "$tmp/release/cctui-daemon-darwin-arm64" "$tmp/kept"
if run Darwin arm64 "${args[@]}"; then fail "installed a Mac build that is not there"; fi
grep -q "no Mac build yet" "$tmp/out" || fail "a release without a Mac build is not explained"
mv "$tmp/kept" "$tmp/release/cctui-daemon-darwin-arm64"

fresh
if run Linux x86_64 --server-url https://cctui.example.net; then fail "no token"; fi
[ ! -s "$tmp/curl.calls" ] || fail "downloaded without a token"

fresh
env_token=cctui_u_env run Linux x86_64 --server-url https://cctui.example.net || fail "the token of the environment"
head -1 "$tmp/daemon.tokens" | grep -qx cctui_u_env || fail "the token of the environment is not used"
fresh
env_token=cctui_u_env run Linux x86_64 "${args[@]}" || fail "both tokens"
head -1 "$tmp/daemon.tokens" | grep -qx cctui_u_x || fail "--token does not win"

fresh
mkdir -p "$tmp/home/.config/cctui"
touch "$tmp/home/.config/cctui/daemon.toml"
if run Linux x86_64 "${args[@]}"; then fail "enrolled twice unasked"; fi
[ ! -s "$tmp/daemon.calls" ] || fail "touched an enrolled machine"
run Linux x86_64 "${args[@]}" --again --name desk || fail "--again"
grep -q -- "--name desk" "$tmp/daemon.calls" || fail "--name is ignored"
grep -q "old entry of this machine stays" "$tmp/out" || fail "--again does not name the old entry"
tail -1 "$tmp/daemon.calls" | grep -qx "service restart --yes" || fail "the old daemon keeps running"

fresh
echo tampered >> "$tmp/release/cctui-daemon-linux-amd64"
if run Linux x86_64 "${args[@]}"; then fail "a wrong checksum passed"; fi
[ ! -e "$tmp/home/.local/bin/cctui-daemon" ] || fail "a wrong binary was installed"

echo "install.sh: ok"
