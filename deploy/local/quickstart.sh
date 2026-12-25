#!/usr/bin/env bash
# From a fresh clone to a first session on this computer: `make quickstart`.
# Starts the server, installs and enrolls the daemon, and launches Claude Code
# in ~/cctui-test. Running it again skips what is there already.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

env_file=deploy/local/.env
folder="$HOME/cctui-test"
bin="$HOME/.local/bin/cctui-daemon"
case "$(uname -s)" in
  Darwin) daemon_config="$HOME/Library/Application Support/cctui/daemon.toml" ;;
  *) daemon_config="${XDG_CONFIG_HOME:-$HOME/.config}/cctui/daemon.toml" ;;
esac

say() { printf '\n%s\n' "$*"; }
die() {
  printf '\nquickstart: %s\n' "$*" >&2
  exit 1
}
# Both print nothing while the file does not exist.
setting() { [ ! -f "$env_file" ] || sed -n "s/^$1=//p" "$env_file" | tail -n 1; }
enrolled() { [ ! -f "$daemon_config" ] || sed -n "s/^$1 *= *\"\(.*\)\"/\1/p" "$daemon_config"; }

# 1. Look before touching anything.
missing=''
for tool in docker git openssl curl claude; do
  command -v "$tool" >/dev/null || missing="$missing $tool"
done
[ -z "$missing" ] || die "not installed:$missing. Install what is missing, then run this again."
docker compose version >/dev/null 2>&1 || die "the Compose plugin of Docker is missing."
docker info >/dev/null 2>&1 || die "Docker does not answer. Start it, and check that 'docker ps' works without sudo."
[ "$(id -u)" != 0 ] || die "run this as the user who runs your agents, not as root."

port="$(setting CCTUI_UI_PORT)"
url="http://localhost:${port:-8088}"
other="$(enrolled server_url)"
if [ -f "$daemon_config" ] && [ "${other%/}" != "$url" ]; then
  die "this computer is enrolled at another server, ${other:-unknown}. Nothing was changed. To use this one instead, first remove the daemon: https://github.com/DorskFR/cctui/blob/main/site/content/enroll.md#remove-a-machine"
fi

# 2. The server.
say "Starting the server"
make --no-print-directory local/up
token="$(setting CCTUI_ADMIN_TOKENS)"
token="${token%%,*}"
api() { curl -fsS -H "Authorization: Bearer $token" "$url/api/v1/$1" "${@:2}"; }
for _ in $(seq 180); do
  if curl -fs -o /dev/null "$url/api/v1/version"; then break; fi
  sleep 1
done
curl -fs -o /dev/null "$url/api/v1/version" || die "the server does not answer at $url. Look at 'make local/logs'."

# 3. The daemon.
if [ -f "$daemon_config" ]; then
  say "This computer is enrolled already"
  machine="$(enrolled machine_id)"
  case "$(api machines/resources)" in
    *"\"$machine\""*) ;;
    *) die "the server does not know this computer any more. Enroll it with a new key: sh packaging/install.sh --again --server-url $url --token $token" ;;
  esac
  "$bin" status | grep -q '^service: running' || "$bin" service install
else
  say "Installing the daemon"
  sh packaging/install.sh --server-url "$url" --token "$token"
  machine="$(enrolled machine_id)"
fi

# 4. The first session.
mkdir -p "$folder"
case "$(api sessions)" in
  *"\"working_dir\":\"$folder\""*) say "There is a session in $folder already" ;;
  *)
    say "Starting a session in $folder"
    api sessions/spawn -o /dev/null --form-string "request={
      \"machine_id\": \"$machine\", \"working_dir\": \"$folder\", \"permission_mode\": \"ask\",
      \"prompt\": \"Create hello.txt with one short greeting.\"}"
    ;;
esac

say "Open $url and sign in with this token:"
echo "$token"
