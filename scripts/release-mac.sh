#!/usr/bin/env bash
# Usage: release-mac.sh retry <owner/repo>
#          Repeats the cancelled Mac build of the newest release of each channel.
#        release-mac.sh attach <owner/repo> <tag> <file>...
#          Adds the files a published release lacks and renews its checksums.
#        release-mac.sh note missing|gone|none < notes
#          Prints the notes with, or without, the line about the Mac files.
# GitHub cancels a job that waits 15 minutes for a macOS runner, and the release
# is published without that build (release.yml).
#   DRY_RUN  set: `retry` says what it would do
set -euo pipefail

job="build darwin-arm64"
mac_file=cctui-daemon-darwin-arm64
# The repeated run needs the Linux binaries of the first one, kept for a day.
max_age="${MAC_RETRY_SECONDS:-72000}"
missing="> **Mac:** the files are still missing, GitHub had no Mac machine free. They are added here as soon as they are built."
gone="> **Mac:** this release has no files for it, GitHub had no Mac machine free. The next release brings them."

note() {
  local text
  text="$(cat)"
  text="${text#"$missing"}" text="${text#"$gone"}"
  text="$(sed '/./,$!d' <<<"$text")"
  case "$1" in
    missing) printf '%s\n\n%s\n' "$missing" "$text" ;;
    gone) printf '%s\n\n%s\n' "$gone" "$text" ;;
    none) printf '%s\n' "$text" ;;
    *) echo "release-mac: unknown note '$1'" >&2; exit 2 ;;
  esac
}

set_note() {
  local kind="$1" repo="$2" tag="$3" before after
  before="$(gh release view "$tag" --repo "$repo" --json body --jq .body | tr -d '\r')"
  after="$(note "$kind" <<<"$before")"
  [ "$after" != "$before" ] || return 0
  if [ -n "${DRY_RUN:-}" ]; then echo "$tag: would set the note '$kind'"; return 0; fi
  gh release edit "$tag" --repo "$repo" --notes-file - <<<"$after" >/dev/null
}

retry_channel() {
  local repo="$1" prerelease="$2" tag created run status state
  while IFS=$'\t' read -r tag created; do
    run="$(gh api "repos/$repo/actions/workflows/release.yml/runs?event=push&branch=$tag&per_page=1" \
      --jq '.workflow_runs[0] | select(.) | "\(.id) \(.status)"')"
    [ -n "$run" ] || continue
    read -r run status <<<"$run"
    state="$(gh api "repos/$repo/actions/runs/$run/jobs?per_page=100" \
      --jq ".jobs[] | select(.name == \"$job\") | .conclusion // \"running\"")"
    case "$state" in
      # Its binaries are those of an older release, which is the one to complete.
      skipped | "") continue ;;
      cancelled) ;;
      *) echo "$tag: Mac build is '$state'"; return 0 ;;
    esac
    if [ "$status" != completed ]; then echo "$tag: run $run is '$status'"; return 0; fi
    # Without it a repeated run would replace the notes and every file.
    if ! gh api "repos/$repo/contents/scripts/release-mac.sh?ref=$tag" --silent 2>/dev/null; then
      echo "$tag: its release.yml cannot add files later"
      return 0
    fi
    if [ $(($(date +%s) - $(date -d "$created" +%s))) -gt "$max_age" ]; then
      echo "$tag: too old, the next release brings the Mac files"
      set_note gone "$repo" "$tag"
      return 0
    fi
    set_note missing "$repo" "$tag"
    if [ -n "${DRY_RUN:-}" ]; then echo "$tag: would repeat run $run"; return 0; fi
    gh run rerun "$run" --repo "$repo" --failed
    echo "$tag: repeated the Mac build in run $run"
    return 0
  done < <(gh release list --repo "$repo" --exclude-drafts --limit 30 --json tagName,isPrerelease,publishedAt \
    --jq ".[] | select(.isPrerelease == $prerelease) | [.tagName, .publishedAt] | @tsv" | head -n 10)
}

attach() {
  local repo="$1" tag="$2" have f
  shift 2
  have="$(gh release view "$tag" --repo "$repo" --json assets --jq '.assets[].name')"
  local new=() sums=()
  for f in "$@"; do
    case "${f##*/}" in
      SHA256SUMS*) sums+=("$f") ;;
      *) grep -qxF "${f##*/}" <<<"$have" || new+=("$f") ;;
    esac
  done
  if [ "${#new[@]}" -eq 0 ]; then echo "$tag lacks none of these files"; return 0; fi
  # The checksums last: they must not name a file that is not there yet.
  gh release upload "$tag" --repo "$repo" "${new[@]}"
  gh release upload "$tag" --repo "$repo" --clobber "${sums[@]}"
  printf 'added to %s: %s\n' "$tag" "${new[*]##*/}"
  # A repeat whose Mac build was cancelled again has nothing new to say.
  if printf '%s\n' "${new[@]##*/}" | grep -qxF "$mac_file"; then set_note none "$repo" "$tag"; fi
}

case "${1:-}" in
  retry) retry_channel "$2" true; retry_channel "$2" false ;;
  attach) shift; attach "$@" ;;
  note) note "$2" ;;
  *) sed -n '2,11p' "$0" >&2; exit 2 ;;
esac
