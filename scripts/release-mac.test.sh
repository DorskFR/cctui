#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/release-mac.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin" "$tmp/stub"

# Each file in stub/ is the answer to one question; `calls` collects what changes something.
cat > "$tmp/bin/gh" <<'STUB'
#!/usr/bin/env bash
case "$1 $2" in
  "release list") case "$*" in *"== true"*) cat "$GH_STUB/betas" ;; *) cat "$GH_STUB/stables" ;; esac ;;
  "api "*"/runs?event=push&branch="*) tag="${2##*branch=}"; cat "$GH_STUB/run-${tag%%&*}" 2>/dev/null || true ;;
  "api "*"/jobs?"*) run="${2##*/runs/}"; cat "$GH_STUB/job-${run%%/*}" ;;
  "api "*"/contents/"*) [ -e "$GH_STUB/adds-${2##*ref=}" ] ;;
  "release view") case "$*" in *assets*) cat "$GH_STUB/assets" ;; *) cat "$GH_STUB/notes" ;; esac ;;
  "release edit") cat > "$GH_STUB/notes"; echo "edit $3" >> "$GH_STUB/calls" ;;
  "run rerun" | "release upload") echo "$*" | sed 's# --repo o/r##; s#[^ ]*/##g' >> "$GH_STUB/calls" ;;
  *) echo "unexpected gh call: $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$tmp/bin/gh"

now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
reset() {
  rm -rf "$tmp/stub"/*
  touch "$tmp/stub"/{betas,stables,calls,assets}
  printf '**New**\n- A thing\n' > "$tmp/stub/notes"
}
release() { # list tag run "run status" "job result" [published]
  printf '%s\t%s\n' "$2" "${6:-$now}" >> "$tmp/stub/$1"
  echo "$3 $4" > "$tmp/stub/run-$2"
  echo "$5" > "$tmp/stub/job-$3"
  touch "$tmp/stub/adds-$2"
}

failures=0
expect() { # name, wanted calls, first line of the notes, args...
  local name="$1" calls="$2" first="$3" out
  shift 3
  if out="$(PATH="$tmp/bin:$PATH" GH_STUB="$tmp/stub" bash "$script" "$@" 2>&1)" \
    && [ "$(cat "$tmp/stub/calls")" = "$calls" ] && grep -q -- "$first" <<<"$(head -n 1 "$tmp/stub/notes")" \
    && grep -qxF -- '- A thing' "$tmp/stub/notes"; then
    echo "ok   — $name"
  else
    echo "FAIL — $name"
    { echo "$out"; cat "$tmp/stub/calls" "$tmp/stub/notes"; } | sed 's/^/       /'
    failures=$((failures + 1))
  fi
}

reset; release betas v2-beta.2 7 completed cancelled
expect "a cancelled Mac build is repeated and the notes say so" "edit v2-beta.2
run rerun 7 --failed" "still missing" retry o/r
: > "$tmp/stub/calls"
expect "the note is written once" "run rerun 7 --failed" "still missing" retry o/r

reset; release betas v2-beta.2 7 completed success; release betas v2-beta.1 6 completed cancelled
expect "only the newest build of a channel counts" "" "New" retry o/r

reset; release betas v2-beta.2 7 completed skipped; release betas v2-beta.1 6 completed cancelled
expect "a release that carries its binaries leads to the one that built them" "edit v2-beta.1
run rerun 6 --failed" "still missing" retry o/r

reset; release betas v2-beta.2 7 in_progress cancelled
expect "a run that is not over is left alone" "" "New" retry o/r
reset; release betas v2-beta.2 7 queued running
expect "a Mac build that waits is left alone" "" "New" retry o/r

reset; release betas v2-beta.2 7 completed cancelled 2020-01-01T00:00:00Z
expect "an old release is given up" "edit v2-beta.2" "no files for it" retry o/r

reset; release betas v2-beta.2 7 completed cancelled; rm "$tmp/stub/adds-v2-beta.2"
expect "a release whose workflow would replace the notes is left alone" "" "New" retry o/r

reset; release betas v2-beta.2 7 completed success; release stables v1 5 completed cancelled
expect "a stable release is looked after too" "edit v1
run rerun 5 --failed" "still missing" retry o/r

files=(d/cctui-daemon-linux-amd64 d/SHA256SUMS d/SHA256SUMS.minisig d/install.sh)
mac=(d/cctui-daemon-darwin-arm64 d/cctui-daemon-darwin-arm64.minisig)
reset; printf '%s\n' "${files[@]##*/}" > "$tmp/stub/assets"
bash "$script" note missing < "$tmp/stub/notes" > "$tmp/n" && mv "$tmp/n" "$tmp/stub/notes"
expect "only the missing files are added, then the checksums, and the note goes" \
  "release upload v1 cctui-daemon-darwin-arm64 cctui-daemon-darwin-arm64.minisig
release upload v1 --clobber SHA256SUMS SHA256SUMS.minisig
edit v1" "New" attach o/r v1 "${files[@]}" "${mac[@]}"

reset; printf '%s\n' "${files[@]##*/}" > "$tmp/stub/assets"
bash "$script" note missing < "$tmp/stub/notes" > "$tmp/n" && mv "$tmp/n" "$tmp/stub/notes"
expect "a repeat without a Mac build changes nothing" "" "still missing" attach o/r v1 "${files[@]}"

[ "$failures" -eq 0 ] || exit 1
echo "all release-mac cases passed"
