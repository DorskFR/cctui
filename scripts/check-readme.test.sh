#!/usr/bin/env bash
set -euo pipefail

check="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-readme.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/docs/assets" "$tmp/site/content"
for f in icon.svg a.webp b.webp; do echo x > "$tmp/docs/assets/$f"; done
printf '# Install\n\n## Back up\n' > "$tmp/site/content/install.md"
echo '# Start' > "$tmp/site/content/index.md"
echo x > "$tmp/LICENSE"

picture='<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/a.webp">
  <img alt="The list" src="docs/assets/b.webp">
</picture>'
good="<img src=\"docs/assets/icon.svg\" alt=\"logo\">

$picture

$picture

[Start](https://dorskfr.github.io/cctui/) [Back up](https://dorskfr.github.io/cctui/install/#back-up) [MIT](LICENSE)"

failures=0
case_is() { # NAME passes|fails TEXT
  local got=passes
  printf '%s\n' "$3" > "$tmp/README.md"
  bash "$check" "$tmp" >/dev/null 2>&1 || got=fails
  if [ "$got" = "$2" ]; then echo "ok   — $1"; else echo "FAIL — $1 ($got)"; failures=$((failures + 1)); fi
}
case_is "logo, pictures and links" passes "$good"
case_is "no logo" fails "${good#*$'\n'}"
case_is "one picture" fails "${good/"$picture"/}"
case_is "a picture that is not there" fails "${good/a.webp/gone.webp}"
case_is "a picture without a dark version" fails "${good/'  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/a.webp">'/}"
case_is "a picture without a description" fails "${good/'alt="The list" '/}"
case_is "a page the website lacks" fails "${good/install/instal}"
case_is "a heading the page lacks" fails "${good/back-up/restore}"
case_is "a file that is not there" fails "${good/(LICENSE)/(LICENCE)}"
[ "$failures" -eq 0 ] || exit 1
