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

[ "$failures" -eq 0 ] || exit 1
echo "all lint-rustc cases passed"
