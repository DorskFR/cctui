#!/usr/bin/env bash
# RUSTC_WORKSPACE_WRAPPER of CI's test jobs: workspace crates compile through
# clippy, so the build the tests need is also the lint pass. Findings stay
# warnings here and fail the job after the tests, so one run reports both.
# Not sh: dash drops CARGO_BIN_EXE_* variables whose name holds a hyphen.
exec clippy-driver "$@" --cap-lints warn
