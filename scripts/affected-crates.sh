#!/usr/bin/env bash
# Usage: affected-crates.sh <base> <head> | --all
#          Changed workspace packages plus their dependents, one per line.
#        affected-crates.sh --group server|rest
#          The packages one CI test runner builds and tests: those with
#          database tests (the server family and telemetry), or everything else.
#        affected-crates.sh --needed <package>...
#          These packages and every workspace package they depend on.
#        affected-crates.sh test <package>... [-- <cargo test args>... [-- <test binary args>...]]
#          Runs only these packages' test binaries out of one build of the
#          workspace (or of CCTUI_TEST_BUILD): a -p selection of just these
#          packages unifies dependency features differently and rebuilds them.
#   CCTUI_CARGO_METADATA  `cargo metadata --no-deps` JSON to use instead of cargo
#   CCTUI_TEST_JOBS       test binaries run at once (default 1); each one's
#                         output is printed whole when it ends
#   CCTUI_TEST_BUILD      packages `test` builds instead of the whole workspace
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$(git rev-parse --show-toplevel)"

metadata() {
  if [ -n "${CCTUI_CARGO_METADATA:-}" ]; then
    cat "$CCTUI_CARGO_METADATA"
  else
    cargo metadata --no-deps --format-version 1
  fi
}

meta="$(metadata)"
mapfile -t members < <(jq -r '.packages[].name' <<<"$meta" | sort)

# Packages with database-backed tests: only the server runner has Postgres.
db_group='^cctui-(server(-.*)?|telemetry)$'

if [ "${1:-}" = --group ]; then
  case "${2:-}" in
    server) printf '%s\n' "${members[@]}" | grep -E "$db_group" ;;
    rest) printf '%s\n' "${members[@]}" | grep -vE "$db_group" ;;
    *) echo "affected-crates: unknown group '${2:-}'" >&2; exit 2 ;;
  esac
  exit 0
fi

if [ "${1:-}" = --needed ]; then
  shift
  jq -r --arg names "$*" '
    [.packages[].name] as $m
    | (.packages | map({key: .name, value: [.dependencies[] | select(.path != null) | .name | select(IN($m[]))]})
      | from_entries) as $deps
    | def close: (. + [.[] | $deps[.][]] | unique) as $more | if $more == unique then $more else ($more | close) end;
      $names | split(" ") | close | .[]' <<<"$meta"
  exit 0
fi

if [ "${1:-}" = test ]; then
  shift
  wanted=()
  while [ "$#" -gt 0 ] && [ "$1" != -- ]; do
    wanted+=("$1")
    shift
  done
  [ "${1:-}" != -- ] || shift
  cargo_args=()
  while [ "$#" -gt 0 ] && [ "$1" != -- ]; do
    cargo_args+=("$1")
    shift
  done
  [ "${1:-}" != -- ] || shift
  if [ "${#wanted[@]}" -eq 0 ]; then
    echo "affected-crates: no package to test" >&2
    exit 0
  fi
  jobs="${CCTUI_TEST_JOBS:-1}"
  scope=(--workspace)
  in_scope=("${members[@]}")
  if [ -n "${CCTUI_TEST_BUILD:-}" ]; then
    read -ra in_scope <<<"$CCTUI_TEST_BUILD"
    mapfile -t in_scope < <(printf '%s\n' "${in_scope[@]}" | sort -u)
    scope=()
    for p in "${in_scope[@]}"; do scope+=(-p "$p"); done
  fi
  everything=""
  if [ "$(printf '%s\n' "${wanted[@]}" | sort -u)" = "$(printf '%s\n' "${in_scope[@]}")" ]; then
    everything=1
    [ "$jobs" -gt 1 ] || exec cargo test "${scope[@]}" ${cargo_args[@]+"${cargo_args[@]}"} -- "$@"
  fi

  manifests="$(jq -r --arg names "${wanted[*]}" \
    '($names | split(" ")) as $w | .packages[] | select(.name | IN($w[])) | .manifest_path' <<<"$meta")"
  exes="$(cargo test "${scope[@]}" ${cargo_args[@]+"${cargo_args[@]}"} --no-run --message-format=json-render-diagnostics |
    jq -r --arg manifests "$manifests" '
      ($manifests | split("\n")) as $m
      | select(.reason == "compiler-artifact" and .profile.test and .executable != null)
      | select(.manifest_path | IN($m[]))
      | "\(.manifest_path)\t\(.executable)"')"

  # Every HTTP client a test builds parses the whole certificate bundle. No test
  # leaves the machine, so one certificate will do; an empty bundle is an error.
  bundle=/etc/ssl/certs/ca-certificates.crt
  if [ -z "${SSL_CERT_FILE:-}" ] && [ -r "$bundle" ]; then
    one_cert="$(mktemp)"
    trap 'rm -f "$one_cert"' EXIT
    sed '/-END CERTIFICATE-/q' "$bundle" >"$one_cert"
    export SSL_CERT_FILE="$one_cert" SSL_CERT_DIR=/nonexistent
  fi

  failed=()
  if [ "$jobs" -le 1 ]; then
    while IFS=$'\t' read -r manifest exe; do
      [ -n "$exe" ] || continue
      dir="$(dirname "$manifest")"
      echo "     Running ${exe#"$PWD/"} (${dir#"$PWD/"})"
      if ! (cd "$dir" && CARGO_MANIFEST_DIR="$dir" "$exe" "$@"); then
        failed+=("$exe")
      fi
    done <<<"$exes"
  else
    logs="$(mktemp -d)"
    trap 'rm -rf "$logs" "${one_cert:-}"' EXIT
    declare -A label=() started=() logof=()
    running=0 n=0
    reap() {
      local pid rc=0
      wait -n -p pid || rc=$?
      echo "     Running ${label[$pid]} ($((SECONDS - started[$pid]))s)"
      cat "${logof[$pid]}"
      [ "$rc" -eq 0 ] || failed+=("${label[$pid]}")
      running=$((running - 1))
    }
    # Keeps the doc tests the sequential `cargo test --workspace` path runs.
    doc=""
    if [ -n "$everything" ] && ! printf '%s\n' ${cargo_args[@]+"${cargo_args[@]}"} | grep -qxE -- '--(lib|bins?|tests?|examples?|benches|bench|all-targets)'; then
      doc=1
    fi
    # Largest first: the biggest binary sets the wall time.
    queue="$(while IFS=$'\t' read -r manifest exe; do
      [ -n "$exe" ] || continue
      printf '%s\t%s\t%s\n' "$(wc -c <"$exe")" "$(dirname "$manifest")" "$exe"
    done <<<"$exes" | sort -t$'\t' -k1,1nr)"
    if [ -n "$doc" ]; then
      queue="$(printf '0\t%s\t--doc\n%s' "$PWD" "$queue")"
    fi
    while IFS=$'\t' read -r _ dir exe; do
      [ -n "$exe" ] || continue
      [ "$running" -lt "$jobs" ] || reap
      n=$((n + 1))
      if [ "$exe" = --doc ]; then
        cargo test "${scope[@]}" ${cargo_args[@]+"${cargo_args[@]}"} --doc -- "$@" >"$logs/$n" 2>&1 &
        label[$!]="doc tests"
      else
        (cd "$dir" && CARGO_MANIFEST_DIR="$dir" "$exe" "$@") >"$logs/$n" 2>&1 &
        label[$!]="${exe#"$PWD/"} (${dir#"$PWD/"})"
      fi
      logof[$!]="$logs/$n"
      started[$!]=$SECONDS
      running=$((running + 1))
    done <<<"$queue"
    while [ "$running" -gt 0 ]; do reap; done
  fi
  if [ "${#failed[@]}" -gt 0 ]; then
    printf 'affected-crates: failed: %s\n' "${failed[@]}" >&2
    exit 101
  fi
  exit 0
fi

if [ "${1:-}" = --all ]; then
  printf '%s\n' "${members[@]}"
  exit 0
fi

base="$1" head="$2"
mapfile -t dirs < <(jq -r '.workspace_root as $r | .packages[]
  | "\(.name)\t\(.manifest_path | ltrimstr($r + "/") | rtrimstr("Cargo.toml"))"' <<<"$meta")

declare -A affected=()
is_member() { printf '%s\n' "${members[@]}" | grep -qx -- "$1"; }
add_or_all() {
  if is_member "$1"; then affected[$1]=1; else all=1; fi
}

all=""
while IFS= read -r f; do
  [ -n "$f" ] || continue
  case "$f" in
    webui/src/lib/bindings/* | webui/scripts/gen-bindings.sh)
      add_or_all cctui-proto
      continue
      ;;
    webui/src/lib/scrubDetectors.generated.ts | webui/scripts/gen-scrub-detectors.mjs)
      add_or_all cctui-crypto
      continue
      ;;
    webui/messages/en.json)
      add_or_all cctui-tui
      continue
      ;;
    # A cctui-guard-proxy test includes this source without depending on the crate.
    crates/cctui-proto/src/dispatch_identity.rs) add_or_all cctui-guard-proxy ;;
  esac
  owner=""
  for entry in "${dirs[@]}"; do
    dir="${entry#*$'\t'}"
    case "$f" in "$dir"*) owner="${entry%%$'\t'*}" ;; esac
  done
  if [ -n "$owner" ]; then affected[$owner]=1; else all=1; fi
done < <(bash "$here/ci-changes.sh" --rust-files "$base" "$head")

if [ -n "$all" ]; then
  printf '%s\n' "${members[@]}"
  exit 0
fi

declare -A dependents=()
while IFS=$'\t' read -r dep pkg; do
  [ -n "$dep" ] || continue
  dependents[$dep]+=" $pkg"
done < <(jq -r '[.packages[].name] as $m | .packages[] | .name as $p
  | .dependencies[] | select(.path != null and (.name | IN($m[]))) | "\(.name)\t\($p)"' <<<"$meta")

queue=("${!affected[@]}")
while [ "${#queue[@]}" -gt 0 ]; do
  pkg="${queue[0]}"
  queue=("${queue[@]:1}")
  for d in ${dependents[$pkg]:-}; do
    [ -z "${affected[$d]:-}" ] || continue
    affected[$d]=1
    queue+=("$d")
  done
done

[ "${#affected[@]}" -eq 0 ] || printf '%s\n' "${!affected[@]}" | sort
