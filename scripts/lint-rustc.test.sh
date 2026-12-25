#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
printf '#!/usr/bin/env bash\necho "rustc $*"\n' >"$tmp/rustc"
printf '#!/usr/bin/env bash\nshift\necho "clippy $*"\n' >"$tmp/clippy-driver"
chmod +x "$tmp/rustc" "$tmp/clippy-driver"
export PATH="$tmp:$PATH"
unset STUB_DIR NEEDED_CRATES GROUP_CRATES CARGO_PKG_NAME CARGO_CRATE_NAME

failures=0
check() {
  local name="$1" want="$2" got
  shift 2
  got="$(env "$@")"
  if [ "$got" = "$want" ]; then
    echo "ok   — $name"
  else
    echo "FAIL — $name: wanted '$want', got '$got'"
    failures=$((failures + 1))
  fi
}
run=(bash "$here/lint-rustc.sh" "$tmp/rustc")

check "cargo's own questions go to clippy" "clippy -vV --cap-lints warn" "${run[@]}" -vV
check "a library's test build is linted by clippy" "clippy src/lib.rs --test --cap-lints warn" \
  CARGO_PKG_NAME=core "${run[@]}" src/lib.rs --test
check "a plain library is not linted a second time" "rustc src/lib.rs --crate-type lib --cap-lints warn" \
  CARGO_PKG_NAME=core "${run[@]}" src/lib.rs --crate-type lib
check "a program is linted by clippy" "clippy src/main.rs --crate-type bin --cap-lints warn" \
  CARGO_PKG_NAME=core "${run[@]}" src/main.rs --crate-type bin

scoped=(STUB_DIR=/stub "GROUP_CRATES=tui" "NEEDED_CRATES=core tui")
check "an affected package's tests compile" "clippy src/lib.rs --test --cap-lints warn" \
  "${scoped[@]}" CARGO_PKG_NAME=tui "${run[@]}" src/lib.rs --test
check "a needed library compiles" "rustc src/lib.rs --crate-type lib --cap-lints warn" \
  "${scoped[@]}" CARGO_PKG_NAME=core "${run[@]}" src/lib.rs --crate-type lib
check "the tests of a package the change does not reach are empty" "rustc /stub/stub.rs --test --cap-lints allow" \
  "${scoped[@]}" CARGO_PKG_NAME=core "${run[@]}" src/lib.rs --test
check "a package nothing affected needs is empty" "rustc /stub/stub.rs --crate-type lib --cap-lints allow" \
  "${scoped[@]}" CARGO_PKG_NAME=daemon "${run[@]}" src/lib.rs --crate-type lib
check "names are compared whole" "rustc /stub/stub.rs --crate-type lib --cap-lints allow" \
  "${scoped[@]}" CARGO_PKG_NAME=cor "${run[@]}" src/lib.rs --crate-type lib
check "build scripts always compile" "clippy build.rs --crate-type bin --cap-lints warn" \
  "${scoped[@]}" CARGO_PKG_NAME=daemon CARGO_CRATE_NAME=build_script_build "${run[@]}" build.rs --crate-type bin

[ "$failures" -eq 0 ] || exit 1
echo "all lint-rustc cases passed"
