#!/usr/bin/env bash
# The release branches around a stable release; see docs/release-branches.md.
#
#   release-line.sh close X.Y.Z NEXT [--keep PR]   open NEXT as NEXT-beta.1, move the open pull requests there
#   release-line.sh dependabot NEXT                point .github/dependabot.yml at NEXT
#   release-line.sh lock X.Y.Z                     after the stable release: make X.Y.Z final
#
# close needs gh with write rights, lock with admin rights. Each can be run again.
# CCTUI_REPO overrides the repository.
set -euo pipefail

repo="${CCTUI_REPO:-DorskFR/cctui}"
ruleset="final releases"

die() { echo "release-line: $*" >&2; exit 1; }
version() { [[ "${1:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "not a release branch: '${1:-}'"; }
head_of() { gh api "repos/$repo/git/matching-refs/heads/$1" --jq ".[] | select(.ref == \"refs/heads/$1\") | .object.sha"; }

# Rewrites the workspace version in a copy of the four version files under $1.
set_version() {
  local dir="$1" new="$2" file count
  awk -v new="$new" '/^\[/ { section = $0 }
    section == "[workspace.package]" && /^version *= *"/ { $0 = "version = \"" new "\"" } { print }' \
    "$dir/Cargo.toml" >"$dir/out" && mv "$dir/out" "$dir/Cargo.toml"
  awk -v new="$new" 'ours && /^version = "/ { $0 = "version = \"" new "\"" }
    { ours = /^name = "cctui-/; print }' "$dir/Cargo.lock" >"$dir/out" && mv "$dir/out" "$dir/Cargo.lock"
  # The lock file names the package twice, before any dependency.
  for file in package.json:1 package-lock.json:2; do
    count="${file#*:}" file="$dir/webui/${file%:*}"
    awk -v new="$new" -v left="$count" 'left && /^ +"version": "/ { sub(/"version": "[^"]*"/, "\"version\": \"" new "\""); left-- }
      { print }' "$file" >"$dir/out" && mv "$dir/out" "$file"
  done
}

# Commits the first beta version to branch $1, unless it has a version of that line.
first_beta() {
  local next="$1" files="Cargo.toml Cargo.lock webui/package.json webui/package-lock.json" file dir
  dir="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '$dir'" EXIT
  mkdir "$dir/webui"
  for file in $files; do
    gh api "repos/$repo/contents/$file?ref=$next" -H 'Accept: application/vnd.github.raw' >"$dir/$file"
  done
  if grep -qE "^version = \"${next//./\\.}(-|\")" "$dir/Cargo.toml"; then
    echo "$next has its version"
    return
  fi
  set_version "$dir" "$next-beta.1"
  for file in $files; do
    base64 <"$dir/$file" | tr -d '\n' | jq -Rs --arg path "$file" '{path: $path, contents: .}'
  done | jq -s --arg repo "$repo" --arg branch "$next" --arg head "$(head_of "$next")" '{
      query: "mutation($input: CreateCommitOnBranchInput!) { createCommitOnBranch(input: $input) { commit { oid } } }",
      variables: {input: {branch: {repositoryNameWithOwner: $repo, branchName: $branch}, expectedHeadOid: $head,
        message: {headline: "The version is \($branch)-beta.1"}, fileChanges: {additions: .}}}}' \
    | gh api graphql --input - >/dev/null
  echo "$next has the version $next-beta.1"
}

close_line() {
  local from="${1:-}" next="${2:-}" keep="" from_sha next_sha prs bumps pr
  version "$from"; version "$next"
  [ "$from" != "$next" ] || die "$next is the branch being closed"
  case "${3:-}" in
    "") ;;
    --keep) keep="${4:?--keep needs a pull request number}" ;;
    *) die "unknown option $3" ;;
  esac

  from_sha="$(head_of "$from")"
  [ -n "$from_sha" ] || die "no branch $from"
  next_sha="$(head_of "$next")"
  if [ -z "$next_sha" ]; then
    gh api -X POST "repos/$repo/git/refs" -f ref="refs/heads/$next" -f sha="$from_sha" >/dev/null
    echo "$next opened at ${from_sha:0:9}"
  else
    echo "$next exists at ${next_sha:0:9}"
  fi
  first_beta "$next"

  prs="$(gh pr list -R "$repo" --state open --base "$from" --limit 200 --json number --jq '.[].number')"
  bumps="$(gh pr list -R "$repo" --state open --base main --author app/dependabot --limit 200 --json number --jq '.[].number')"
  for pr in $prs $bumps; do
    [ "$pr" != "$keep" ] || continue
    gh pr edit "$pr" -R "$repo" --base "$next" >/dev/null
    gh pr comment "$pr" -R "$repo" --body "The base of this pull request is now \`$next\`, the open release branch. Nothing else changed." >/dev/null
    echo "#$pr moved to $next"
  done
}

dependabot() {
  local next="${1:-}" file="${CCTUI_DEPENDABOT_FILE:-.github/dependabot.yml}" entries lines
  version "$next"
  sed -i.bak -E "s/^( +target-branch:).*/\1 \"$next\"/" "$file"
  rm -f "$file.bak"
  entries="$(grep -c 'package-ecosystem:' "$file")"
  lines="$(grep -c "target-branch: \"$next\"" "$file" || true)"
  [ "$entries" = "$lines" ] || die "$file: $entries entries, $lines with target-branch"
  echo "$file points at $next"
}

lock() {
  local v="${1:-}" state id current wanted got settings
  version "$v"
  state="$(gh release view "v$v" -R "$repo" --json isDraft,isPrerelease --jq '"\(.isDraft) \(.isPrerelease)"')" || die "no release v$v"
  [ "$state" = "false false" ] || die "v$v is a draft or a pre-release"
  [ -n "$(head_of "$v")" ] || die "no branch $v"

  id="$(gh api "repos/$repo/rulesets" --jq ".[] | select(.name == \"$ruleset\") | .id")"
  [ -n "$id" ] || die "no ruleset '$ruleset'"
  current="$(gh api "repos/$repo/rulesets/$id")"
  wanted="$(jq --arg ref "refs/heads/$v" \
    '{name, target, enforcement, bypass_actors, conditions, rules}
     | .conditions.ref_name.include |= (if index($ref) then . else . + [$ref] end)' <<<"$current")"
  gh api -X PUT "repos/$repo/rulesets/$id" --input - <<<"$wanted" >/dev/null
  got="$(gh api "repos/$repo/rulesets/$id")"
  jq -e --arg ref "refs/heads/$v" --argjson before "$current" \
    '.enforcement == "active" and (.conditions.ref_name.include | index($ref)) != null
     and ($before.conditions.ref_name.include - .conditions.ref_name.include) == []' <<<"$got" >/dev/null \
    || die "the ruleset does not hold $v"
  echo "$v is final"

  settings="$(gh api "repos/$repo/contents/.github/dependabot.yml?ref=main" -H 'Accept: application/vnd.github.raw')"
  if grep -q "target-branch: \"$v\"" <<<"$settings"; then
    echo "release-line: Dependabot on main still points at $v" >&2
  fi
}

command="${1:-}"
shift || true
case "$command" in
  close) close_line "$@" ;;
  dependabot) dependabot "$@" ;;
  lock) lock "$@" ;;
  *) sed -n '2,9s/^# \{0,1\}//p' "$0" >&2; exit 2 ;;
esac
