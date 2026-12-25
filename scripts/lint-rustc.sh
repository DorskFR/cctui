#!/usr/bin/env bash
# RUSTC_WORKSPACE_WRAPPER of CI's test jobs: workspace crates compile through
# clippy, so the build the tests need is also the lint pass. Findings stay
# warnings here and fail the job after the tests, so one run reports both.
# Not sh: dash drops CARGO_BIN_EXE_* variables whose name holds a hyphen.
set -euo pipefail

test='' lib='' prev=''
for a in "$@"; do
  case "$prev $a" in
    *' --test') test=1 ;;
    '--crate-type lib') lib=1 ;;
  esac
  prev="$a"
done

# With STUB_DIR set, packages this change does not reach (not in GROUP_CRATES)
# compile an empty test program, and packages none of the affected ones needs
# (not in NEEDED_CRATES) compile empty altogether. cargo still sees the group's
# whole selection, so features and the cached dependencies stay the same.
lists() { case " $1 " in *" $CARGO_PKG_NAME "*) return 0 ;; esac; return 1; }
if [ -n "${STUB_DIR:-}" ] && [ -n "${CARGO_PKG_NAME:-}" ] && [ "${CARGO_CRATE_NAME:-}" != build_script_build ]; then
  if ! lists "$NEEDED_CRATES" || { [ -n "$test" ] && ! lists "$GROUP_CRATES"; }; then
    args=() replaced=''
    for a in "$@"; do
      case "$a" in
        *.rs) [ -n "$replaced" ] || { a="$STUB_DIR/stub.rs"; replaced=1; } ;;
      esac
      args+=("$a")
    done
    exec "${args[@]}" --cap-lints allow
  fi
fi

# The library's test build holds the same code and its tests: clippy reads it
# there. rustc's own lints (dead code outside tests) still run here.
if [ -n "${CARGO_PKG_NAME:-}" ] && [ -n "$lib" ] && [ -z "$test" ]; then
  exec "$@" --cap-lints warn
fi
exec clippy-driver "$@" --cap-lints warn
