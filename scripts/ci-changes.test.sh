#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/ci-changes.sh"

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_COMMON_DIR
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cd "$tmp"
git init -q -b main
git config user.email t@example.com
git config user.name t
git config commit.gpgsign false
git config core.hooksPath /dev/null

write() {
  mkdir -p "$(dirname "$1")"
  printf '%s\n' "$2" > "$1"
}

manifest() {
  write Cargo.toml "[workspace]
members = [\"crates/cctui-a\"]

[workspace.package]
version = \"$1\"

[workspace.dependencies]
serde = { version = \"$2\" }"
}

lock() {
  write Cargo.lock "[[package]]
name = \"cctui-a\"
version = \"$1\"
dependencies = [
 \"serde\",
]

[[package]]
name = \"serde\"
version = \"$2\""
}

npm_lock() {
  write webui/package-lock.json "{
  \"name\": \"cctui-webui\",
  \"version\": \"$1\",
  \"lockfileVersion\": 3,
  \"packages\": {
    \"\": { \"name\": \"cctui-webui\", \"version\": \"$1\" },
    \"node_modules/vite\": { \"version\": \"$2\" }
  }
}"
}

manifest 0.1.0-beta.1 1.0.0
lock 0.1.0-beta.1 1.0.0
write crates/cctui-a/src/lib.rs 'pub fn a() {}'
write webui/src/app.ts 'export const a = 1;'
write webui/e2e/tiles-docks.spec.ts 'test();'
write webui/e2e/sessions-zz-probe.spec.ts 'test();'
npm_lock 0.1.0-beta.1 1.0.0
git add -A
git commit -qm base
base="$(git rev-parse HEAD)"

failures=0
change() {
  local name="$1"; shift
  local want=()
  while [ "$1" != "--" ]; do want+=("$1"); shift; done
  shift
  git checkout -q --detach "$base"
  "$@"
  git add -A
  git commit -qm change --allow-empty
  local out ok=1
  out="$(bash "$script" "$base" HEAD)"
  for kv in "${want[@]}"; do
    grep -qx -- "$kv" <<<"$out" || ok=0
  done
  if [ "$ok" -eq 1 ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name (wanted ${want[*]})"
    echo "$out" | sed 's/^/       /'
    failures=$((failures + 1))
  fi
}

bump() { manifest 0.1.0-beta.2 1.0.0; lock 0.1.0-beta.2 1.0.0; }
npm_bump() { npm_lock 0.1.0-beta.2 1.0.0; }
bump_and_ui() { bump; write webui/src/app.ts 'export const a = 2;'; }
dep_manifest() { manifest 0.1.0-beta.1 2.0.0; }
dep_lock() { lock 0.1.0-beta.1 1.0.1; }
bump_and_dep_lock() { manifest 0.1.0-beta.2 1.0.0; lock 0.1.0-beta.2 1.0.1; }
rust_src() { write crates/cctui-a/src/lib.rs 'pub fn a() -> u8 { 1 }'; }
ui_src() { write webui/src/app.ts 'export const a = 3;'; }
bindings() { write webui/src/lib/bindings/A.ts 'export type A = number;'; }
catalog() { write crates/cctui-server-accounts/src/settings_catalog/catalog.toml 'x = 1'; }
journeys() { write docs/journeys/a/spec.md '# a'; }
workflow() { write .github/workflows/ci.yml 'name: ci'; }
lockfile() { npm_lock 0.1.0-beta.1 1.0.1; }
broken_lockfile() { write webui/package-lock.json '{'; }
site_lockfile() { write site/package-lock.json '{ "lockfileVersion": 3 }'; }
site_page() { write site/content/index.md '# Start'; }
docs() { write docs/notes.md 'notes'; }
release_key() { write keys/release.minisign.pub 'RWQ'; }
unit_template() { write packaging/systemd/cctui-daemon.service '[Unit]'; }
plugin_catalog() { write plugins/catalog.json '{}'; }
fixture() { write fixtures/a.json '{}'; }
deploy_example() { write deploy/examples/profile.yaml 'a: 1'; }
deploy_file() { write deploy/Dockerfile 'FROM scratch'; }
crd() { write deploy/workerprofile-crd.yaml 'kind: CustomResourceDefinition'; }
deploy_test() { write deploy/tests/test-a.sh 'exit 0'; }
ui_nginx() { write webui/nginx.conf 'server {}'; }
worker_base() { write deploy/worker.Dockerfile 'FROM scratch'; }
worker_sample() { write deploy/examples/worker-agents/Dockerfile 'FROM scratch'; }
harness_check() { write scripts/check-worker-image-harness.sh 'exit 0'; }
harness_check_test() { write scripts/check-worker-image-harness.test.sh 'exit 0'; }
fetch_release_test() { write scripts/fetch-release.test.sh 'exit 0'; }
codex_protocol_check() { write scripts/check-codex-protocol.sh 'exit 0'; }
e2e_spec() { write webui/e2e/tiles-docks.spec.ts 'test(1);'; }
core_features() { write deploy/features/core.toml 'a = 1'; }
core_manifest() { write deploy/core/server.yaml 'a: 1'; }
worker_entrypoint() { write deploy/worker-entrypoint.sh 'exit 0'; }
silence_message() { write webui/messages/en.json '{ "diagnose_codex_idle": "x" }'; }
other_message() { write webui/messages/en.json '{ "hello": "x" }'; }
parity_table() { write fixtures/parity/a.json '{}'; }
daemon_transcript() { write crates/cctui-daemon/src/adapters/claude_code/transcript.rs '// a'; }
fixture_seed() { write deploy/local/fixture/seed.sql 'select 1;'; }
service_worker() { write webui/static/sw.js '// a'; }
e2e_config() { write webui/playwright.config.ts 'export default {};'; }
tile_src() { write webui/src/lib/components/Tiles/DockBar.svelte '<div></div>'; }
tile_unit_test() { write webui/src/lib/components/Tiles/dock.test.ts 'test();'; }
probe_area_src() { write webui/src/lib/sessions/list.ts 'export {};'; }
session_binding() { write webui/src/lib/bindings/TileState.ts 'export type T = 1;'; }
lint_wrapper() { write scripts/lint-rustc.sh 'exit 0'; }
affected_script() { write scripts/affected-crates.sh 'exit 0'; }

change "a version-only bump with a webui change is webui-only" \
  rust=false webui=true deps=false -- bump_and_ui
change "a version-only bump alone touches nothing" \
  ci=false rust=false webui=false deps=false schema=false deploy=false worker=false -- bump
change "a version-only webui lockfile bump is not a deps change" deps=false rust=false -- npm_bump
change "a dependency bump in Cargo.toml is a Rust change" rust=true -- dep_manifest
change "a dependency bump in Cargo.lock is a Rust and deps change" rust=true deps=true -- dep_lock
change "a version bump riding with a dependency bump is still a Rust change" \
  rust=true deps=true -- bump_and_dep_lock
change "a crate source change is Rust-only" rust=true webui=false webtest=false -- rust_src
change "a webui source change is webui-only" rust=false webui=true webtest=true deps=false -- ui_src
change "a committed bindings change is checked by both" rust=true webui=true -- bindings
change "a settings catalog change runs the schema check" rust=true schema=true -- catalog
change "a journey spec change is checked by both" rust=true webui=true -- journeys
change "a ci.yml change flags ci" ci=true -- workflow
change "a webui lockfile change is a deps change" webui=true deps=true rust=false -- lockfile
change "an unreadable webui lockfile is a deps change" deps=true -- broken_lockfile
change "a site lockfile change is a deps change and tests the site" \
  site=true deps=true rust=false webui=false e2e=false -- site_lockfile
change "a page of the site tests the site alone" \
  site=true deps=false rust=false webui=false e2e=false -- site_page
change "a docs change touches nothing" rust=false webui=false deps=false site=false -- docs
change "a release key change is a Rust change" rust=true webui=false -- release_key
change "a packaging template change is a Rust change" rust=true webui=false -- unit_template
change "a plugin catalog change is a Rust change" rust=true webui=false -- plugin_catalog
change "a fixture change is a Rust change" rust=true webui=false -- fixture
change "a deploy example change is a Rust change" rust=true webui=false -- deploy_example
change "a Dockerfile change is not a Rust change" rust=false webui=false -- deploy_file
change "the WorkerProfile CRD runs its crdgen drift test" rust=true deploy=true -- crd
change "a deploy change runs the deploy suites" deploy=true rust=false webui=false -- deploy_file
change "a deploy suite change runs the deploy suites" deploy=true -- deploy_test
change "a deploy example change runs the deploy suites too" deploy=true rust=true -- deploy_example
change "the webui nginx config runs the deploy suites" deploy=true webui=true -- ui_nginx
change "a webui source change skips the deploy suites" deploy=false -- ui_src
change "the worker base builds the agents sample" worker=true deploy=true -- worker_base
change "the agents sample builds itself" worker=true deploy=true -- worker_sample
change "the harness check builds the agents sample" worker=true deploy=false -- harness_check
change "the harness check self-test builds the agents sample" worker=true deploy=false -- harness_check_test
change "the release lookup self-test builds the agents sample" worker=true deploy=false -- fetch_release_test
change "the codex protocol check skips the agents sample" worker=false deploy=false rust=false -- codex_protocol_check
change "another Dockerfile skips the agents sample" worker=false -- deploy_file
change "a crate change skips the agents sample" worker=false -- rust_src
change "the core feature file is read by Rust tests" rust=true deploy=true -- core_features
change "the core manifests are read by Rust tests" rust=true deploy=true -- core_manifest
change "the worker entrypoint is read by Rust tests" rust=true deploy=true -- worker_entrypoint
change "a silence text is compared by the terminal app" rust=true webtest=true -- silence_message
change "another text is not a Rust change" rust=false webtest=true -- other_message
change "a parity table is read by vitest too" rust=true webtest=true webui=false -- parity_table
change "a crate source vitest reads runs vitest" rust=true webtest=true webui=false -- daemon_transcript
change "the fixture seed is read by vitest" webtest=true webui=false rust=false -- fixture_seed
change "the service worker runs e2e" e2e=true webtest=true -- service_worker
change "a spec change runs e2e, not vitest" e2e=true webui=true webtest=false -- e2e_spec
change "the playwright config runs e2e, not vitest" e2e=true webtest=false -- e2e_config
change "a source file in a spec's area runs e2e" e2e=true -- tile_src
change "a unit test in a spec's area skips e2e" e2e=false webui=true -- tile_unit_test
change "a probe spec names no area" e2e=false webui=true -- probe_area_src
change "a regenerated binding skips e2e" e2e=false -- session_binding
change "a source file outside every spec area skips e2e" e2e=false webui=true -- ui_src
change "a crate change skips e2e" e2e=false -- rust_src
change "a webui lockfile change runs e2e" e2e=true -- lockfile
change "a version-only webui lockfile bump skips e2e" e2e=false -- npm_bump
change "the crate scoping script reruns everything" ci=true scripts=true -- affected_script
change "the lint wrapper reruns everything" ci=true scripts=true -- lint_wrapper
change "a Rust change leaves the script tests out" scripts=false -- release_key

files_case() {
  local name="$1" expected="$2"; shift 2
  git checkout -q --detach "$base"
  "$@"
  git add -A
  git commit -qm change --allow-empty
  local got
  got="$(bash "$script" --rust-files "$base" HEAD)"
  if [ "$got" = "$expected" ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name"
    diff <(echo "$expected") <(echo "$got") | sed 's/^/       /' || true
    failures=$((failures + 1))
  fi
}
files_case "--rust-files drops version-only manifest moves and webui paths" "" bump_and_ui
files_case "--rust-files keeps a dependency bump next to a version-only manifest" "Cargo.lock" bump_and_dep_lock
files_case "--rust-files keeps crate sources" "crates/cctui-a/src/lib.rs" rust_src
files_case "--rust-files keeps non-crate Rust inputs" "keys/release.minisign.pub" release_key
files_case "--rust-files keeps committed bindings" "webui/src/lib/bindings/A.ts" bindings
files_case "--rust-files keeps journey specs" "docs/journeys/a/spec.md" journeys

out="$(bash "$script" --all)"
if [ "$(grep -c '=true$' <<<"$out")" -eq 11 ]; then
  echo "ok   — --all turns every area on"
else
  echo "FAIL — --all turns every area on"
  echo "$out" | sed 's/^/       /'
  failures=$((failures + 1))
fi

[ "$failures" -eq 0 ] || exit 1
echo "all ci-changes cases passed"
