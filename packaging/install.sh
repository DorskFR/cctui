#!/bin/sh
# Installs cctui-daemon on this machine, enrolls it and starts it as a service.
#
#   curl -fsSL https://github.com/DorskFR/cctui/releases/download/<tag>/install.sh |
#     sh -s -- --server-url https://cctui.example.net --token <token>
#
# Options: --name NAME (default: this host's name), --again (enroll a machine
# that is enrolled already). The token can also come from CCTUI_ENROLL_TOKEN,
# which keeps it out of the process list and the shell history.
set -eu

REPO=https://github.com/DorskFR/cctui
# Set to the release's own tag when it is published.
TAG=@TAG@

say() { printf '%s\n' "$*"; }
die() {
  printf 'install.sh: %s\n' "$*" >&2
  exit 1
}

target() {
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64 | Linux/amd64) echo linux-amd64 ;;
    Linux/aarch64 | Linux/arm64) echo linux-arm64 ;;
    Darwin/arm64) echo darwin-arm64 ;;
    *) die "there is no cctui-daemon for $(uname -s) on $(uname -m)" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

config_file() {
  case "$(uname -s)" in
    Darwin) echo "$HOME/Library/Application Support/cctui/daemon.toml" ;;
    *) echo "${XDG_CONFIG_HOME:-$HOME/.config}/cctui/daemon.toml" ;;
  esac
}

install_binary() {
  asset="cctui-daemon-$1"
  case "$TAG" in
    v*) from="$REPO/releases/download/$TAG" ;;
    *) from="$REPO/releases/latest/download" ;;
  esac
  say "Downloading $asset from $from"
  if ! curl -fsSL --retry 3 -o "$work/$asset" "$from/$asset"; then
    # A release can come out before its Mac build, or without one.
    case "$1" in darwin-*) say "This release may have no Mac build yet. Nothing was changed; try again after the next release." ;; esac
    die "cannot download $from/$asset"
  fi
  curl -fsSL --retry 3 -o "$work/SHA256SUMS" "$from/SHA256SUMS" || die "cannot download $from/SHA256SUMS"
  wanted="$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1 }' "$work/SHA256SUMS")"
  [ -n "$wanted" ] || die "$asset is not listed in SHA256SUMS"
  [ "$(sha256_of "$work/$asset")" = "$wanted" ] || die "$asset does not match its checksum"
  mkdir -p "$bindir"
  chmod 755 "$work/$asset"
  # Beside the target first: a rename also replaces a program that is running.
  cp "$work/$asset" "$bindir/.cctui-daemon.new"
  mv -f "$bindir/.cctui-daemon.new" "$bin"
}

start_service() {
  # Without it a systemd user service ends when its user logs out.
  if command -v loginctl >/dev/null 2>&1; then
    loginctl enable-linger "$(id -un)" 2>/dev/null ||
      say "Could not enable lingering: the daemon stops when you log out."
  fi
  if ! "$bin" service install; then
    say "The machine is enrolled, but the service did not start. Run it yourself: $bin run"
    return 1
  fi
  # `install` leaves a daemon alone that already runs, with its old key.
  [ -z "$enrolled_before" ] || "$bin" service restart --yes
}

main() {
  server_url='' token="${CCTUI_ENROLL_TOKEN:-}" again='' name="$(uname -n)"
  unset CCTUI_ENROLL_TOKEN
  while [ $# -gt 0 ]; do
    case "$1" in
      --again) again=1 && shift && continue ;;
      --server-url | --token | --name) [ $# -ge 2 ] || die "$1 needs a value" ;;
      *) die "unknown option: $1" ;;
    esac
    case "$1" in
      --server-url) server_url=$2 ;;
      --token) token=$2 ;;
      --name) name=$2 ;;
    esac
    shift 2
  done
  [ -n "$server_url" ] || die "--server-url is missing"
  [ -n "$token" ] || die "--token is missing (or set CCTUI_ENROLL_TOKEN)"
  [ "$(id -u)" != 0 ] || [ -n "${CCTUI_ALLOW_ROOT:-}" ] ||
    die "run it as the user who runs your agents, not as root (CCTUI_ALLOW_ROOT=1 to do it anyway)"

  enrolled_before=''
  [ ! -f "$(config_file)" ] || enrolled_before=1
  if [ -n "$enrolled_before" ] && [ -z "$again" ]; then
    die "this machine is enrolled already ($(config_file)). Add --again to enroll it anew."
  fi

  bindir="$HOME/.local/bin"
  bin="$bindir/cctui-daemon"
  work="$(mktemp -d)"
  trap 'rm -rf -- "${work:?}"' EXIT
  # On its own: a failure inside an argument would not end the script.
  platform="$(target)"
  install_binary "$platform"
  CCTUI_ENROLL_TOKEN="$token" "$bin" enroll --server-url "$server_url" --name "$name"
  start_service
  [ -z "$enrolled_before" ] ||
    say "The old entry of this machine stays in cctui and its key stays valid: revoke it under Settings > Accounts > Machines, as an admin under Settings > Users & keys."
  say "Done. $name shows up in cctui within a few seconds."
}

# Called last, so a download that breaks off runs nothing.
main "$@"
