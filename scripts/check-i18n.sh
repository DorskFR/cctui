#!/usr/bin/env bash
# Guards webui/messages/*.json: no sentence-fragment keys, no words only the
# code knows, and every locale carries the same key set as the base locale.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dir="${1:-$root/webui/messages}"
base="$dir/en.json"

keys() { grep -oE '^[[:space:]]*"[A-Za-z0-9_$]+"[[:space:]]*:' "$1" | tr -d ' \t":' | sort; }

# Words and signs that only say something to whoever knows the code. A person
# reads these texts: say what happens for them. The list grows with each find.
# A number compared with a sign ("weekly < %", "≥ 5") is a sentence instead.
WORDS='at-wall|au mur|\bRPM\b|\bTPM\b|ceiling|\b429\b|retry-after|re-?bind|re-?parent|\bPTY\b|MANAGED/SYSTEM|env seed|cold cache|warm cache|cache (is|goes|went) cold|cache[- ](cold|warm|busts?)|cache (est )?froid|window hits|headroom|nothing is consumed|\brested\b|\banew\b|rien n.est consommé'
SIGNS='[≥≤]|[<>]=? ?[%0-9{]'

status=0

for f in "$dir"/*.json; do
  while read -r k; do
    [ -n "$k" ] || continue
    echo "✖ ${f#"$root"/}: fragment key \"$k\""
    status=1
  done < <(keys "$f" | grep -E '_(pre|post|before|after|prefix|suffix)$' || true)
done

if [ "$status" -ne 0 ]; then
  echo "  A message key ending in _pre|_post|_before|_after|_prefix|_suffix is a"
  echo "  sentence fragment. Merge the pair into one message with a named param"
  echo "  (e.g. \"Install {daemon} on the target machine.\") and render the inline"
  echo "  markup with src/lib/components/atoms/InlineCode.svelte."
fi

for f in "$dir"/*.json; do
  found=$(sed -E 's/^([[:space:]]*"([^"]+)":)?[[:space:]]*/\2: /' "$f" | grep -iE "^[^ ]*: .*($WORDS|$SIGNS)" || true)
  [ -n "$found" ] || continue
  echo "✖ ${f#"$root"/}: words or signs a person can't read:"
  echo "$found" | sed 's/^/  /'
  status=1
done

for f in "$dir"/*.json; do
  [ "$f" = "$base" ] && continue
  if ! diff_out=$(diff <(keys "$base") <(keys "$f")); then
    echo "✖ ${f#"$root"/} key set differs from en.json:"
    echo "$diff_out" | sed -n 's/^< /  only in en.json: /p;s/^> /  only in this locale: /p'
    status=1
  fi
done

if [ "$status" -eq 0 ]; then
  n=$(keys "$base" | wc -l | tr -d ' ')
  echo "✓ no fragment keys, no code words; all locales in sync ($n keys)"
fi

exit "$status"
