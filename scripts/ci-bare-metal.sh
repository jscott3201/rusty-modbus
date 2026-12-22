#!/usr/bin/env bash
# Build the no_std crates for targets that a microcontroller or browser uses.
#
# A host build cannot prove no_std: std is always there to link. The bare-metal
# targets have no std at all, so any use of it fails to compile.
#
# Usage:
#   scripts/ci-bare-metal.sh
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

crates=(rusty-modbus-types rusty-modbus-codec rusty-modbus-registers rusty-modbus-core)
targets=(
  thumbv6m-none-eabi          # Cortex-M0 and M0+
  thumbv7em-none-eabihf       # Cortex-M4F
  riscv32imac-unknown-none-elf
  wasm32-unknown-unknown      # has a std, so it checks wasm support only
)

run() {
  echo
  echo "==> $*"
  "$@"
}

run rustup target add "${targets[@]}"
run cargo build --lib --no-default-features --locked \
  "${crates[@]/#/--package=}" "${targets[@]/#/--target=}"
