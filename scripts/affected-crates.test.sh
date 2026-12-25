#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_COMMON_DIR CCTUI_CARGO_METADATA
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

repo="$tmp/repo"
mkdir -p "$repo/scripts"
cp "$here/affected-crates.sh" "$here/ci-changes.sh" "$repo/scripts/"
cd "$repo"
git init -q -b main
git config user.email t@example.com
git config user.name t
git config commit.gpgsign false
git config core.hooksPath /dev/null

write() {
  mkdir -p "$(dirname "$1")"
  printf '%s\n' "$2" >"$1"
}

pkg() {
  local name="$1" deps="$2" out="[" d kind
  for d in $deps; do
    kind=null
    case "$d" in *:dev) kind='"dev"' d="${d%:dev}" ;; esac
    out+="{\"name\":\"$d\",\"kind\":$kind,\"path\":\"$repo/crates/$d\"},"
  done
  out="${out%,}]"
  printf '{"name":"%s","manifest_path":"%s/crates/%s/Cargo.toml","dependencies":%s}' "$name" "$repo" "$name" "$out"
}
printf '{"workspace_root":"%s","packages":[%s,%s,%s,%s,%s,%s,%s,%s,%s]}' "$repo" \
  "$(pkg cctui-proto "")" "$(pkg cctui-crypto "")" "$(pkg core "cctui-proto cctui-crypto")" \
  "$(pkg server "core")" "$(pkg tui "cctui-proto")" "$(pkg leaf "")" "$(pkg tools "core:dev")" \
  "$(pkg cctui-guard-proxy "")" "$(pkg cctui-tui "")" \
  >"$tmp/metadata.json"
export CCTUI_CARGO_METADATA="$tmp/metadata.json"

write Cargo.toml '[workspace.package]
version = "0.1.0"'
for c in cctui-proto cctui-crypto cctui-guard-proxy cctui-tui core server tui leaf tools; do
  write "crates/$c/Cargo.toml" "[package]
name = \"$c\""
  write "crates/$c/src/lib.rs" '// a'
done
write webui/src/app.ts 'a'
git add -A
git commit -qm base
base="$(git rev-parse HEAD)"

failures=0
check() {
  local name="$1" want="$2" got="$3"
  if [ "$got" = "$want" ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name"
    diff <(echo "$want") <(echo "$got") | sed 's/^/       /' || true
    failures=$((failures + 1))
  fi
}

affected() {
  git checkout -q --detach "$base"
  "$@"
  git add -A
  git commit -qm change --allow-empty
  bash scripts/affected-crates.sh "$base" HEAD | tr '\n' ' '
}

everything="cctui-crypto cctui-guard-proxy cctui-proto cctui-tui core leaf server tools tui "
check "a leaf change is only the leaf" "leaf " "$(affected write crates/leaf/src/lib.rs '// b')"
check "a shared crate pulls in its dependents, dev ones too" "core server tools " \
  "$(affected write crates/core/src/lib.rs '// b')"
check "dependents are followed transitively" "cctui-proto core server tools tui " \
  "$(affected write crates/cctui-proto/src/lib.rs '// b')"
check "a crate manifest belongs to its crate" "server " "$(affected write crates/server/Cargo.toml '[package]')"
check "a webui change affects no crate" "" "$(affected write webui/src/app.ts 'b')"
check "a version-only workspace bump affects no crate" "" \
  "$(affected write Cargo.toml '[workspace.package]
version = "0.2.0"')"
check "a workspace manifest change affects every crate" "$everything" \
  "$(affected write Cargo.toml '[workspace.dependencies]')"
check "a Rust input outside the crates affects every crate" "$everything" \
  "$(affected write migrations/0001.sql 'select 1;')"
check "a committed binding belongs to cctui-proto" "cctui-proto core server tools tui " \
  "$(affected write webui/src/lib/bindings/A.ts 'export type A = 1;')"
check "the scrub detector copy belongs to cctui-crypto" "cctui-crypto core server tools " \
  "$(affected write webui/src/lib/scrubDetectors.generated.ts 'x')"
check "a source cctui-guard-proxy includes tests it too" "cctui-guard-proxy cctui-proto core server tools tui " \
  "$(affected write crates/cctui-proto/src/dispatch_identity.rs '// b')"
check "a silence text belongs to cctui-tui" "cctui-tui " \
  "$(affected write webui/messages/en.json '{ "diagnose_codex_idle": "x" }')"
check "--all lists every crate" "$everything" "$(bash scripts/affected-crates.sh --all | tr '\n' ' ')"
check "--needed follows dependencies, dev ones too" "cctui-crypto cctui-proto core tools " \
  "$(bash scripts/affected-crates.sh --needed tools | tr '\n' ' ')"
check "--needed of a leaf is the leaf" "leaf " "$(bash scripts/affected-crates.sh --needed leaf | tr '\n' ' ')"

stub="$tmp/stub"
mkdir -p "$stub"
log="$tmp/cargo.log"
for c in core server tui; do
  printf '#!/usr/bin/env bash\necho "%s ran in $PWD manifest=$CARGO_MANIFEST_DIR args=$*" >>"%s"\n' "$c" "$log" >"$tmp/$c-test"
done
# With RENDEZVOUS set, core and tui each wait for the other: they pass only together.
for pair in core:tui tui:core; do
  cat >>"$tmp/${pair%%:*}-test" <<EOF
if [ -n "\${RENDEZVOUS:-}" ]; then
  touch "\$RENDEZVOUS/${pair%%:*}"
  for _ in \$(seq 1 50); do [ -e "\$RENDEZVOUS/${pair##*:}" ] && exit 0; sleep 0.1; done
  exit 1
fi
EOF
done
printf '#!/usr/bin/env bash\necho "server ran"  >>"%s"\nexit 1\n' "$log" >"$tmp/server-test"
chmod +x "$tmp"/*-test
cat >"$stub/cargo" <<EOF
#!/usr/bin/env bash
echo "cargo \$*" >>"$log"
case " \$* " in *" --no-run "*) ;; *) exit 0 ;; esac
for c in core server tui; do
  printf '{"reason":"compiler-artifact","manifest_path":"$repo/crates/%s/Cargo.toml","profile":{"test":true},"executable":"$tmp/%s-test"}\n' "\$c" "\$c"
  printf '{"reason":"compiler-artifact","manifest_path":"$repo/crates/%s/Cargo.toml","profile":{"test":false},"executable":null}\n' "\$c"
done
echo '{"reason":"build-finished","success":true}'
EOF
chmod +x "$stub/cargo"

run_tests() { : >"$log"; PATH="$stub:$PATH" bash scripts/affected-crates.sh test "$@" >/dev/null 2>&1 && echo 0 || echo $?; }

check "tests of the named packages pass" 0 "$(run_tests core tui -- --locked)"
check "the build covers the workspace with the caller's args" "cargo test --workspace --locked --no-run --message-format=json-render-diagnostics" \
  "$(head -n1 "$log")"
check "only the named packages' binaries run, from their crate dir" \
  "core ran in $repo/crates/core manifest=$repo/crates/core args=
tui ran in $repo/crates/tui manifest=$repo/crates/tui args=" "$(grep ' ran' "$log")"
check "a failing binary fails the run" 101 "$(run_tests server tui)"
check "the binaries after a failure still run" "server ran
tui ran in $repo/crates/tui manifest=$repo/crates/tui args=" "$(grep ' ran' "$log")"
check "every package is a plain workspace run" 0 "$(run_tests tools leaf tui server core cctui-proto cctui-crypto cctui-guard-proxy cctui-tui -- --locked)"
check "the plain run passes the caller's args" "cargo test --workspace --locked --" "$(cat "$log")"
check "binary args reach every binary" "core ran in $repo/crates/core manifest=$repo/crates/core args=--ignored a::b" \
  "$(run_tests core -- --locked --lib -- --ignored a::b >/dev/null; grep ' ran' "$log")"
check "cargo args shape the build" "cargo test --workspace --locked --lib --no-run --message-format=json-render-diagnostics" \
  "$(head -n1 "$log")"
check "binary args reach a plain workspace run" "cargo test --workspace --locked -- --ignored" \
  "$(run_tests tools leaf tui server core cctui-proto cctui-crypto cctui-guard-proxy cctui-tui -- --locked -- --ignored >/dev/null; cat "$log")"
run_jobs() { : >"$log"; CCTUI_TEST_JOBS=2 PATH="$stub:$PATH" bash scripts/affected-crates.sh test "$@" >"$tmp/jobs.out" 2>&1 && echo 0 || echo $?; }

check "jobs: named packages pass" 0 "$(run_jobs core tui -- --locked)"
check "jobs: every named binary runs, from its crate dir" \
  "core ran in $repo/crates/core manifest=$repo/crates/core args=
tui ran in $repo/crates/tui manifest=$repo/crates/tui args=" "$(grep ' ran' "$log" | sort)"
check "jobs: each binary is reported with its output" 2 "$(grep -c '^     Running ' "$tmp/jobs.out")"
mkdir -p "$tmp/rendezvous"
check "jobs: binaries run at the same time" 0 "$(RENDEZVOUS="$tmp/rendezvous" run_jobs core tui -- --locked)"
check "jobs: a failing binary fails the run" 101 "$(run_jobs server tui core)"
check "jobs: the others still run" 3 "$(grep -c ' ran' "$log")"
check "jobs: the failure is named" 1 "$(grep -c 'affected-crates: failed: .*server-test' "$tmp/jobs.out")"
check "jobs: every package builds once and adds the doc tests" \
  "cargo test --workspace --locked --doc --
cargo test --workspace --locked --no-run --message-format=json-render-diagnostics" \
  "$(run_jobs tools leaf tui server core cctui-proto cctui-crypto cctui-guard-proxy cctui-tui -- --locked >/dev/null; grep '^cargo' "$log" | sort)"
check "jobs: a target selection runs no doc tests" "" \
  "$(run_jobs tools leaf tui server core cctui-proto cctui-crypto cctui-guard-proxy cctui-tui -- --locked --lib >/dev/null; grep -- '--doc' "$log")"

check "build scope: the build covers only the named packages" \
  "cargo test -p core -p tui --locked --no-run --message-format=json-render-diagnostics" \
  "$(: >"$log"; CCTUI_TEST_BUILD="tui core" PATH="$stub:$PATH" bash scripts/affected-crates.sh test core -- --locked >/dev/null 2>&1; head -n1 "$log")"
check "build scope: all of it is a plain scoped run" "cargo test -p core -p tui --locked --" \
  "$(: >"$log"; CCTUI_TEST_BUILD="tui core" PATH="$stub:$PATH" bash scripts/affected-crates.sh test core tui -- --locked >/dev/null 2>&1; cat "$log")"
check "build scope: jobs keep the doc tests in scope" \
  "cargo test -p core -p tui --locked --doc --
cargo test -p core -p tui --locked --no-run --message-format=json-render-diagnostics" \
  "$(CCTUI_TEST_BUILD="core tui" run_jobs core tui -- --locked >/dev/null; grep '^cargo' "$log" | sort)"

check "the server group is the cctui-server family" "" "$(bash scripts/affected-crates.sh --group server | tr '\n' ' ')"
check "the rest group is every other package" "$everything" "$(bash scripts/affected-crates.sh --group rest | tr '\n' ' ')"
real_server="$(cd "$here/.." && CCTUI_CARGO_METADATA= bash scripts/affected-crates.sh --group server)"
real_rest="$(cd "$here/.." && CCTUI_CARGO_METADATA= bash scripts/affected-crates.sh --group rest)"
check "real workspace: the server group holds the database-tested crates, not the daemon" "yes yes yes no" \
  "$(for p in cctui-server cctui-server-kernel cctui-telemetry cctui-daemon; do grep -qx "$p" <<<"$real_server" && printf yes || printf no; [ "$p" = cctui-daemon ] || printf ' '; done)"
check "real workspace: the two groups split every package once" \
  "$(cd "$here/.." && CCTUI_CARGO_METADATA= bash scripts/affected-crates.sh --all | sort)" "$(printf '%s\n%s\n' "$real_server" "$real_rest" | sort)"
db_crates="$(cd "$here/.." && grep -rlE '(test_db_url|db_url)\(' crates --include='*.rs' | cut -d/ -f2 | sort -u)"
check "real workspace: every crate with database tests runs on the server group" "" \
  "$(comm -23 <(printf '%s\n' "$db_crates") <(printf '%s\n' "$real_server" | sort))"
check "an unknown group fails" 2 "$(bash scripts/affected-crates.sh --group nope >/dev/null 2>&1 && echo 0 || echo $?)"

check "no package runs nothing" 0 "$(run_tests)"
check "no package calls no cargo" "" "$(cat "$log")"

if [ "$failures" -gt 0 ]; then
  echo "$failures failure(s)"
  exit 1
fi
echo "all affected-crates cases passed"
