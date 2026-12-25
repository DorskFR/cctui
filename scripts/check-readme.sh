#!/usr/bin/env bash
# Usage: check-readme.sh [root]
# The README keeps its logo and pictures, and what it links to exists.
set -euo pipefail

cd "${1:-.}"
readme=README.md site=https://dorskfr.github.io/cctui/
failures=0
fail() { echo "✖ $readme: $*" >&2; failures=$((failures + 1)); }

head -n 1 "$readme" | grep -q '<img src="docs/assets/icon.svg"' || fail "the first line is not the logo"
[ "$(grep -c '^<picture>$' "$readme")" -ge 2 ] || fail "fewer than two pictures of the page"
dark="$(grep -cE '<source media="\(prefers-color-scheme: dark\)" srcset="docs/assets/' "$readme" || true)"
[ "$dark" = "$(grep -c '^<picture>$' "$readme" || true)" ] || fail "a picture has no version for dark pages"
if grep -E '<img ' "$readme" | grep -vqE ' alt="[^"]+"'; then fail "a picture has no description (alt)"; fi

while IFS= read -r target; do
  case "$target" in
    "$site"*)
      page="${target#"$site"}" anchor=""
      case "$page" in *'#'*) anchor="${page#*#}" page="${page%%#*}" ;; esac
      page="${page%/}"
      file="site/content/${page:-index}.md"
      if [ ! -f "$file" ]; then
        fail "$target has no page $file"
      elif [ -n "$anchor" ] && ! grep -E '^#{2,3} ' "$file" | sed -E 's/^#+ //' | tr '[:upper:]' '[:lower:]' \
        | sed -E 's/[^a-z0-9 -]//g; s/ /-/g' | grep -qx -- "$anchor"; then
        fail "$target: $file has no heading for #$anchor"
      fi
      ;;
    *://* | mailto:* | '#'*) ;;
    *) [ -s "${target%%#*}" ] || [ -d "${target%%#*}" ] || fail "$target does not exist" ;;
  esac
done < <({ grep -oE '(src|srcset|href)="[^"]+"' "$readme" | sed -E 's/^[a-z]+="//; s/"$//'
  grep -oE '\]\([^) ]+\)' "$readme" | sed -E 's/^\]\(//; s/\)$//'; } | sort -u)

[ "$failures" -eq 0 ] || exit 1
echo "README: logo, pictures and links are there"
