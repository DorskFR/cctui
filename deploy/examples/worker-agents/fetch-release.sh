#!/bin/sh
set -eu

[ "$#" -eq 4 ] || { echo "usage: fetch-release.sh <owner/repo> <tag-regex> <asset> <out>" >&2; exit 2; }
repo="$1" tag_re="$2" asset="$3" out="$4"

fail() { echo "fetch-release: $repo: $*" >&2; exit 1; }

api() {
  if [ -s /run/secrets/github_token ]; then
    curl -fsSL --retry 3 -H 'Accept: application/vnd.github+json' \
      -H "Authorization: Bearer $(cat /run/secrets/github_token)" "$1"
  else
    curl -fsSL --retry 3 -H 'Accept: application/vnd.github+json' "$1"
  fi
}

release="$(api "https://api.github.com/repos/$repo/releases?per_page=100" | jq -c --arg re "$tag_re" '
  [ .[] | select((.draft | not) and (.prerelease | not) and (.tag_name | test($re))) ]
  | sort_by(.tag_name | [scan("[0-9]+") | tonumber]) | last // empty')"
[ -n "$release" ] || fail "no stable release tag matches '$tag_re'"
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

curl -fsSL --retry 3 "$url" -o "$out"
echo "${digest#sha256:}  $out" | sha256sum -c -

sums_url="$(asset_field SHA256SUMS browser_download_url)"
if [ -n "$sums_url" ]; then
  want="$(curl -fsSL --retry 3 "$sums_url" | awk -v a="$asset" '$2 == a || $2 == "*" a { print $1; exit }')"
  [ -n "$want" ] || fail "SHA256SUMS of $tag lists no $asset"
  echo "$want  $out" | sha256sum -c -
fi

echo "fetch-release: $repo $tag $asset verified" >&2
