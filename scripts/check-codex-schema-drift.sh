#!/usr/bin/env bash
# Every key codex-catalog.toml lists must exist in a codex config.schema.json
# with the type cctui renders it as. Expected types come from CURATED first,
# then the catalog's own `type`. CI runs it against the latest codex release.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
schema="${1:-$repo_root/crates/cctui-server-accounts/src/settings_catalog/codex-config.schema.json}"
catalog="${2:-$repo_root/crates/cctui-server-accounts/src/settings_catalog/codex-catalog.toml}"
curated="${3:-$repo_root/crates/cctui-proto/src/codex_config.rs}"

fail() { echo "::error::$*" >&2; exit 1; }

for f in "$schema" "$catalog" "$curated"; do
  [ -f "$f" ] || fail "file not found: $f"
done

echo "checking codex-catalog.toml against ${SCHEMA_LABEL:-$schema}"

spec="$(
  sed -n 's/.*k("\([^"]*\)", TomlType::\([A-Za-z]*\)).*/C\t\1\t\2/p' "$curated"
  awk '
    /^\[\[/ { if (name != "") print "K\t" name "\t" ty; name = ""; ty = ""; inkey = ($0 == "[[keys]]"); next }
    inkey && /^name = / { name = $3; gsub(/"/, "", name) }
    inkey && /^type = / { ty = $3; gsub(/"/, "", ty) }
    END { if (name != "") print "K\t" name "\t" ty }
  ' "$catalog"
)"

report="$(jq -r --arg spec "$spec" '
  . as $root
  | def node: if type != "object" then .
      elif has("$ref") then $root.definitions[.["$ref"] | sub("^#/definitions/"; "")] | node
      elif (.allOf | length) == 1 then .allOf[0] | node
      else . end;
    def types: node
      | if (.type | type) == "string" then [.type]
        elif (.type | type) == "array" then .type
        elif has("oneOf") or has("anyOf") then [(.oneOf // .anyOf)[] | types[]]
        elif has("enum") then [.enum[] | type]
        else [] end
      | map(select(. != "null")) | unique;
    def at($path): reduce ($path | split("."))[] as $s (.;
      if . == null then null else (node | .properties[$s]) end);
    def want($t): {Str: "string", Bool: "boolean", Int: "integer",
      string: "string", boolean: "boolean", number: "integer"}[$t] // "";
  ($spec | split("\n") | map(select(. != "") | split("\t"))) as $rows
  | ($rows | map(select(.[0] == "C")) | map({key: .[1], value: want(.[2])}) | from_entries) as $cur
  | $rows[] | select(.[0] == "K") | .[1] as $name
  | ($cur[$name] // want(.[2] // "")) as $w
  | ($root | at($name)) as $n
  | if $n == null then "MISSING\t\($name)"
    else ($n | types) as $got
      | if $w == "" or ($got | length) == 0 or ($got | index($w)) != null
           or ($w == "integer" and ($got | index("number")) != null)
        then "ok\t\($name)"
        else "TYPE\t\($name)\twant \($w), upstream \($got | join("|"))" end
    end
' "$schema")"

echo "$report" | column -t -s $'\t'

bad="$(echo "$report" | grep -cv '^ok' || true)"
[ "$bad" -eq 0 ] || fail "$bad catalogued codex key(s) missing upstream or retyped in ${SCHEMA_LABEL:-$schema}."
echo "OK: every catalogued codex key exists upstream with the expected type."
