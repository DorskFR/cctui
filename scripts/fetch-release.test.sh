#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/../deploy/examples/worker-agents/fetch-release.sh"
tmp="$(mktemp -d)"
trap 'rm -rf -- "${tmp:?}"' EXIT
mkdir -p "$tmp/bin" "$tmp/pages"

printf 'payload' > "$tmp/asset.bin"
digest="$(sha256sum "$tmp/asset.bin" | cut -d' ' -f1)"

release() {
  printf '{"tag_name":"%s","draft":false,"prerelease":%s,"assets":[{"name":"a.tgz","browser_download_url":"https://dl/a.tgz","digest":"sha256:%s"}]}' \
    "$1" "$2" "${3:-$digest}"
}

# A curl stand-in: page N of the release list is $tmp/pages/N (missing = []),
# $tmp/pages/N.fail makes that page fail, anything else downloads asset.bin.
cat > "$tmp/bin/curl" <<FAKE
#!/usr/bin/env bash
out="" url=""
while [ "\$#" -gt 0 ]; do
  case "\$1" in
    -o) out="\$2"; shift 2 ;;
    -H|--retry|--retry-delay|--connect-timeout) shift 2 ;;
    -*) shift ;;
    *) url="\$1"; shift ;;
  esac
done
echo "\$url" >> "$tmp/calls"
case "\$url" in
  *releases\?*)
    page="\${url##*page=}"
    [ -f "$tmp/pages/\$page.fail" ] && exit 92
    if [ -f "$tmp/pages/\$page" ]; then cat "$tmp/pages/\$page" > "\$out"; else echo '[]' > "\$out"; fi ;;
  *) cat "$tmp/asset.bin" > "\${out:-/dev/stdout}" ;;
esac
FAKE
chmod +x "$tmp/bin/curl"

failures=0
expect() {
  local want="$1" name="$2" pattern="${3:-}"
  local out status
  : > "$tmp/calls"
  set +e
  out="$(PATH="$tmp/bin:$PATH" sh "$script" o/r '^v[0-9]+\.[0-9]+\.[0-9]+$' a.tgz "$tmp/out" 2>&1)"; status=$?
  set -e
  if [ "$status" -eq "$want" ] && { [ -z "$pattern" ] || grep -qE "$pattern" <<<"$out"; }; then
    echo "ok   — $name"
  else
    echo "FAIL — $name (exit $status, expected $want${pattern:+, output matching \"$pattern\"})"
    echo "$out" | sed 's/^/       /'
    failures=$((failures + 1))
  fi
}

pages() {
  find "$tmp/pages" -type f -delete
  local i=1 p
  for p in "$@"; do printf '%s' "$p" > "$tmp/pages/$i"; i=$((i + 1)); done
}

pages "[$(release v2.0.0-rc.1 true),$(release v1.9.0 false),$(release v1.10.0 false)]"
expect 0 "the highest stable match on the first page wins" "o/r v1\.10\.0 a\.tgz verified"

pages "[$(release v3.0.0-alpha.1 true),$(release cli-v9.0.0 false)]" "[$(release v2.5.1 false)]" "[$(release v9.9.9 false)]"
expect 0 "pages are walked past prereleases and other release lines" "v2\.5\.1"
if grep -q 'page=2' "$tmp/calls" && ! grep -q 'page=3' "$tmp/calls"; then
  echo "ok   — the walk stops at the first page with a match"
else
  echo "FAIL — the walk stops at the first page with a match"
  failures=$((failures + 1))
fi

pages '[{"tag_name":"v1.0.0","assets":[{"name":"a.tg'
expect 1 "a truncated page fails loudly instead of feeding jq garbage" "not a JSON array"

pages '{"message":"API rate limit exceeded"}'
expect 1 "an error object instead of a list fails loudly" "not a JSON array"

pages
touch "$tmp/pages/1.fail"
expect 1 "a page curl cannot fetch fails loudly" "page 1 could not be fetched"

pages "[$(release v1.0.0-rc.1 true)]"
expect 1 "no stable match fails loudly" "no stable release tag matches"

pages "[$(release v1.0.0 false 0000000000000000000000000000000000000000000000000000000000000000)]"
expect 1 "a download that does not match the recorded digest fails"

[ "$failures" -eq 0 ] || exit 1
echo "all fetch-release cases passed"
