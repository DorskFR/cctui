#!/usr/bin/env bash
set -euo pipefail

script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release-line.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
failures=0
check() {
  local name="$1"; shift
  if "$@"; then echo "ok   — $name"; else echo "FAIL — $name"; failures=$((failures + 1)); fi
}
run() { CCTUI_REPO=acme/widgets PATH="$tmp/bin:$PATH" bash "$script" "$@" >"$tmp/out" 2>&1; }
fails() { ! run "$@"; }
said() { grep -qF -- "$1" "$tmp/out"; }
called() { grep -qF -- "$1" "$tmp/calls"; }
not_called() { ! grep -qE -- "$1" "$tmp/calls"; }
committed() { jq -r --arg p "$1" '.variables.input.fileChanges.additions[] | select(.path == $p) | .contents' "$tmp/commit" | base64 -d; }
versions() { test "$(committed "$1" | grep -o 'version.*[0-9]' | tr -d ' "' | tr '\n' ' ')" = "$2"; }
sent() { jq -e "$1" "$tmp/put" >/dev/null; }
reset() {
  : >"$tmp/calls"
  rm -f "$tmp/put" "$tmp/commit"
  mkdir -p "$tmp/tree/webui"
  printf '[workspace.package]\nversion = "0.38.0-beta.3"\n[workspace.dependencies]\nversion = "9"\n' >"$tmp/tree/Cargo.toml"
  printf 'name = "cctui-proto"\nversion = "0.38.0-beta.3"\n\nname = "serde"\nversion = "0.38.0-beta.3"\n' >"$tmp/tree/Cargo.lock"
  printf '{\n  "version": "0.38.0-beta.3",\n  "x": {\n    "version": "1"\n  }\n}\n' >"$tmp/tree/webui/package.json"
  printf '{\n  "version": "0.38.0-beta.3",\n  "packages": {\n    "": {\n      "version": "0.38.0-beta.3"\n    },\n    "a": {\n      "version": "0.38.0-beta.3"\n    }\n  }\n}\n' >"$tmp/tree/webui/package-lock.json"
  printf '%s\n' 0.37.0 0.38.0 >"$tmp/branches"
  echo '{"isDraft":false,"isPrerelease":false}' >"$tmp/release"
  echo 'target-branch: "0.39.0"' >"$tmp/dependabot-main"
  cat >"$tmp/ruleset" <<'J'
{"id":7,"name":"final releases","target":"branch","enforcement":"active","bypass_actors":[],
 "conditions":{"ref_name":{"include":["refs/heads/0.37.0"],"exclude":[]}},"rules":[{"type":"update"}],"node_id":"x"}
J
}

# A gh that answers from the files above and records each call.
mkdir "$tmp/bin"
cat >"$tmp/bin/gh" <<'G'
#!/usr/bin/env bash
set -euo pipefail
t="$(cd "$(dirname "$0")/.." && pwd)"
echo "$*" >>"$t/calls"
filter="" prev=""
for a in "$@"; do [ "$prev" != --jq ] || filter="$a"; prev="$a"; done
out() { if [ -n "$filter" ]; then jq -r "$filter"; else cat; fi; }
case "$*" in
  "api -X POST repos/acme/widgets/git/refs "*) echo 0.39.0 >>"$t/branches" ;;
  "api graphql --input -") cat >"$t/commit" ;;
  "api -X PUT repos/acme/widgets/rulesets/7 "*) cat >"$t/put"; [ -e "$t/deaf" ] || cp "$t/put" "$t/ruleset" ;;
  "api repos/acme/widgets/git/matching-refs/heads/"*)
    jq -Rn --arg w "${2##*/}" '[inputs | select(startswith($w)) | {ref: "refs/heads/\(.)", object: {sha: "sha-of-\(.)"}}]' <"$t/branches" | out ;;
  "api repos/acme/widgets/rulesets/7") cat "$t/ruleset" ;;
  "api repos/acme/widgets/rulesets "*) jq '[. + {id: 7}]' "$t/ruleset" | out ;;
  "api repos/acme/widgets/contents/.github/dependabot.yml?ref=main "*) cat "$t/dependabot-main" ;;
  "api repos/acme/widgets/contents/"*"?ref=0.39.0 "*) f="${2#*/contents/}"; cat "$t/tree/${f%%\?*}" ;;
  "release view v0.38.0 "*) out <"$t/release" ;;
  "release view "*) exit 1 ;;
  "pr list "*"--base main --author app/dependabot"*) echo '[{"number":30}]' | out ;;
  "pr list "*"--base 0.38.0"*) echo '[{"number":10},{"number":20}]' | out ;;
  "pr edit "* | "pr comment "*) ;;
  *) echo "unexpected: gh $*" >&2; exit 9 ;;
esac
G
chmod +x "$tmp/bin/gh"

reset
check "close succeeds" run close 0.38.0 0.39.0 --keep 20
check "the next branch starts at the head of the closed one" called "ref=refs/heads/0.39.0 -f sha=sha-of-0.38.0"
check "an open pull request moves" called "pr edit 10 -R acme/widgets --base 0.39.0"
check "a moved pull request gets one comment" test "$(grep -c '^pr comment 10 ' "$tmp/calls")" = 1
check "a Dependabot pull request on main moves" called "pr edit 30 -R acme/widgets --base 0.39.0"
check "the release pull request stays" not_called '^pr (edit|comment) 20 '
check "the workspace gets the first beta" versions Cargo.toml 'version=0.39.0-beta.1 version=9 '
check "only our crates change in Cargo.lock" versions Cargo.lock 'version=0.39.0-beta.1 version=0.38.0-beta.3 '
check "the page gets the first beta" versions webui/package.json 'version:0.39.0-beta.1 version:1 '
check "only the page changes in its lock file" versions webui/package-lock.json 'version:0.39.0-beta.1 version:0.39.0-beta.1 version:0.38.0-beta.3 '
check "the commit expects the head it was made from" jq -e '.variables.input.expectedHeadOid == "sha-of-0.39.0"' "$tmp/commit"

reset; echo 0.39.0 >>"$tmp/branches"
sed -i.bak 's/0.38.0-beta.3/0.39.0-beta.2/' "$tmp/tree/Cargo.toml"
check "close runs again when the next branch exists" run close 0.38.0 0.39.0
check "an existing branch is not created" not_called '-X POST'
check "a version of that line stays" not_called graphql

reset; echo 0.39.01 >>"$tmp/branches"
check "close succeeds beside a longer name" run close 0.38.0 0.39.0
check "a longer name is not the next branch" called "-X POST"

reset
check "close refuses a missing branch" fails close 0.40.0 0.41.0
check "close refuses a beta as the next branch" fails close 0.38.0 0.39.0-beta.1
check "close refuses the same branch" fails close 0.38.0 0.38.0
check "a refused close changes nothing" not_called '-X|pr (edit|comment)'

reset
check "lock succeeds" run lock 0.38.0
check "lock adds the branch and keeps the others" sent '.conditions.ref_name.include == ["refs/heads/0.37.0","refs/heads/0.38.0"]'
check "lock keeps the rules and sends no read-only field" sent '.rules == [{"type":"update"}] and .bypass_actors == [] and (has("id") or has("node_id") | not)'
check "lock runs again" run lock 0.38.0
check "a second lock adds nothing" sent '.conditions.ref_name.include | length == 2'

reset; echo 'target-branch: "0.38.0"' >"$tmp/dependabot-main"
check "lock succeeds while Dependabot points at the branch" run lock 0.38.0
check "and says so" said "still points at 0.38.0"

reset; echo '{"isDraft":false,"isPrerelease":true}' >"$tmp/release"
check "lock refuses a pre-release" fails lock 0.38.0
check "lock refuses a version without a release" fails lock 0.37.0
check "a refused lock changes nothing" not_called '-X'
reset; touch "$tmp/deaf"
check "lock fails when the ruleset did not take the branch" fails lock 0.38.0

printf 'updates:\n  - package-ecosystem: cargo\n    target-branch: "0.38.0"\n  - package-ecosystem: npm\n    target-branch: "0.38.0"\n' >"$tmp/d.yml"
export CCTUI_DEPENDABOT_FILE="$tmp/d.yml"
check "dependabot moves the entries" run dependabot 0.39.0
check "no entry is left behind" test "$(grep -c '"0.39.0"' "$tmp/d.yml")" = 2
echo '  - package-ecosystem: docker' >>"$tmp/d.yml"
check "dependabot fails when an entry has no target-branch" fails dependabot 0.40.0

[ "$failures" -eq 0 ] || { echo "$failures check(s) failed" >&2; exit 1; }
