#!/bin/sh
set -eu

[ "$#" -eq 4 ] || { echo "usage: fetch-release.sh <owner/repo> <tag-regex> <asset> <out>" >&2; exit 2; }
repo="$1" tag_re="$2" asset="$3" out="$4"

fail() { echo "fetch-release: $repo: $*" >&2; exit 1; }

CURL="curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 --connect-timeout 20"
PER_PAGE=5
MAX_PAGES=20

api() {
  token="${GITHUB_TOKEN:-}"
  if [ -s /run/secrets/github_token ]; then token="$(cat /run/secrets/github_token)"; fi
  if [ -n "$token" ]; then
    $CURL -H 'Accept: application/vnd.github+json' \
      -H "Authorization: Bearer $token" -o "$2" "$1"
  else
    $CURL -H 'Accept: application/vnd.github+json' -o "$2" "$1"
  fi
}

page_file="$(mktemp)"
trap 'rm -f "$page_file"' EXIT

release=""
page=1
while [ -z "$release" ] && [ "$page" -le "$MAX_PAGES" ]; do
  api "https://api.github.com/repos/$repo/releases?per_page=$PER_PAGE&page=$page" "$page_file" \
    || fail "release list page $page could not be fetched"
  jq -e 'type == "array"' "$page_file" >/dev/null 2>&1 \
    || fail "release list page $page is not a JSON array (truncated or an error body)"
  [ "$(jq length "$page_file")" -gt 0 ] || break
  release="$(jq -c --arg re "$tag_re" '
    [ .[] | select((.draft | not) and (.prerelease | not) and (.tag_name | test($re))) ]
    | sort_by(.tag_name | [scan("[0-9]+") | tonumber]) | last // empty' "$page_file")"
  page=$((page + 1))
done
[ -n "$release" ] || fail "no stable release tag matches '$tag_re' in the newest $((PER_PAGE * MAX_PAGES)) releases"
tag="$(printf '%s' "$release" | jq -r .tag_name)"

asset_field() {
  printf '%s' "$release" | jq -r --arg a "$1" --arg f "$2" '.assets[] | select(.name == $a) | .[$f] // empty'
}

url="$(asset_field "$asset" browser_download_url)"
digest="$(asset_field "$asset" digest)"
[ -n "$url" ] || fail "release $tag has no asset $asset"
case "$digest" in
  sha256:*) ;;
  *) fail "release $tag records no sha256 digest for $asset" ;;
esac

$CURL "$url" -o "$out"
echo "${digest#sha256:}  $out" | sha256sum -c -

sums_url="$(asset_field SHA256SUMS browser_download_url)"
if [ -n "$sums_url" ]; then
  want="$($CURL "$sums_url" | awk -v a="$asset" '$2 == a || $2 == "*" a { print $1; exit }')"
  [ -n "$want" ] || fail "SHA256SUMS of $tag lists no $asset"
  echo "$want  $out" | sha256sum -c -
fi

echo "fetch-release: $repo $tag $asset verified" >&2
