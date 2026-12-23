#!/usr/bin/env bash
# Lint every crate on its own, with and without its default features.
#
# A run over the whole workspace turns on the features that any crate asks for. So it
# does not see a crate that fails with fewer of them.
#
# Usage:
#   scripts/ci-features.sh
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

run() {
  echo
  echo "==> $*"
  "$@"
}

for manifest in crates/*/Cargo.toml; do
  crate=$(basename "$(dirname "$manifest")")
  # Not in the workspace: it needs the Python headers.
  [ "$crate" = rusty-modbus-python ] && continue
  run cargo clippy -p "$crate" --no-default-features --locked -- -D warnings
  run cargo clippy -p "$crate" --locked -- -D warnings
done

run cargo clippy -p rusty-modbus --features full --locked -- -D warnings
run cargo clippy -p rusty-modbus --all-features --locked -- -D warnings
