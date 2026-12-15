#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/check-worker-image-harness.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# A docker stand-in answering `--version` per agent; `name=output` replaces
# that agent's answer and `name=!` makes it fail to run.
fake_docker() {
  local claude="2.1.400 (Claude Code)" codex="codex-cli 0.177.4" opencode="2.5.1"
  local gemini="0.70.0" qwen="0.30.1" goose="1.63.0"
  local kv
  for kv in "$@"; do
    printf -v "${kv%%=*}" '%s' "${kv#*=}"
  done
  cat > "$tmp/docker" <<FAKE
#!/usr/bin/env bash
answer() { [ "\$1" = "!" ] && { echo "exec: not found" >&2; exit 127; }; echo "\$1"; exit 0; }
for a in "\$@"; do
  case "\$a" in
    claude)   answer "$claude" ;;
    codex)    answer "$codex" ;;
    opencode) answer "$opencode" ;;
    gemini)   answer "$gemini" ;;
    qwen)     answer "$qwen" ;;
    goose)    answer "$goose" ;;
  esac
done
echo "unexpected: \$*" >&2; exit 1
FAKE
  chmod +x "$tmp/docker"
  echo "$tmp/docker"
}

failures=0
expect() {
  local want="$1" name="$2"; shift 2
  local out status
  set +e
  out="$("$@" 2>&1)"; status=$?
  set -e
  if [ "$status" -eq "$want" ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name (exit $status, expected $want)"
    echo "$out" | sed 's/^/       /'
    failures=$((failures + 1))
  fi
}

expect 0 "an image whose agents all report a version passes" \
  env DOCKER="$(fake_docker)" bash "$script" worker:test
expect 0 "any version passes, old or new: there is no floor or pin" \
  env DOCKER="$(fake_docker claude=0.0.1 codex=99.0.0 goose=0.1.0)" bash "$script" worker:test
expect 0 "a version printed with a prefix is read" \
  env DOCKER="$(fake_docker "gemini=gemini-cli v0.70.0")" bash "$script" worker:test
for agent in claude codex opencode gemini qwen goose; do
  expect 1 "an image whose $agent does not run fails" \
    env DOCKER="$(fake_docker "$agent=!")" bash "$script" worker:test
  expect 1 "an image whose $agent prints no x.y.z version fails" \
    env DOCKER="$(fake_docker "$agent=unknown")" bash "$script" worker:test
done

cat > "$tmp/broken" <<'FAKE'
#!/usr/bin/env bash
echo "Error response from daemon: no such image" >&2; exit 125
FAKE
chmod +x "$tmp/broken"
expect 1 "an unrunnable image fails rather than skipping the check" \
  env DOCKER="$tmp/broken" bash "$script" worker:test

expect 1 "a missing image argument fails" bash "$script"
expect 1 "an extra argument fails" bash "$script" worker:test extra

[ "$failures" -eq 0 ] || exit 1
echo "all worker-image harness cases passed"
