#!/usr/bin/env python3
"""Count the instructions and allocations of one register read, per side.

Builds the `read-cost` program and runs it under Valgrind in a container, so it
needs Docker and nothing else. Each figure is the difference between a long and
a short run divided by the extra reads, which removes start-up and shutdown.

Each checkout keeps its own build in the Docker volume `rusty-modbus-read-cost`.
Cargo compares file times, so with a shared build it would take the program of
another checkout for its own.

Counts cover user-space code only, not the kernel's socket work. They depend on
the processor architecture and the compiler, so compare two commits on the same
machine.

Usage:
    python3 scripts/read-cost.py
"""

from __future__ import annotations

import hashlib
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SIDES = ("client", "server")
REGISTERS = (1, 125)
SHORT_RUN = 500
LONG_RUN = 1500

DOCKERFILE = """\
FROM docker.io/library/rust:{rust}-slim-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends valgrind
"""
TOOLS = {
    "instructions": (
        ["--tool=callgrind", "--callgrind-out-file=/dev/null"],
        re.compile(r"Collected : (\d+)"),
    ),
    "allocations": (
        ["--tool=memcheck", "--leak-check=no"],
        re.compile(r"total heap usage: ([\d,]+) allocs"),
    ),
}


def run(command: list[str], **options) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(command, text=True, capture_output=True, **options)
    if result.returncode != 0:
        sys.exit(f"{' '.join(command)}\n{result.stdout}{result.stderr}")
    return result


def parse_count(tool: str, output: str) -> int:
    match = TOOLS[tool][1].search(output)
    if match is None:
        raise ValueError(f"no {tool} count in:\n{output}")
    return int(match.group(1).replace(",", ""))


def per_read(short: int, long: int) -> float:
    return (long - short) / (LONG_RUN - SHORT_RUN)


def checkout() -> str:
    git = ["git", "-C", str(ROOT)]
    commit = run([*git, "rev-parse", "--short", "HEAD"]).stdout.strip()
    changed = run([*git, "status", "--porcelain"]).stdout
    return f"Commit {commit}{', with local changes' if changed else ''}"


def main() -> None:
    measured = checkout()
    toolchain = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())
    rust = toolchain["toolchain"]["channel"]
    image = f"rusty-modbus-read-cost:{rust}"
    run(["docker", "build", "-t", image, "-"], input=DOCKERFILE.format(rust=rust))

    target = f"/build/target-{hashlib.sha256(str(ROOT).encode()).hexdigest()[:12]}"
    container = [
        "docker", "run", "--rm",
        "-v", f"{ROOT}:/src:ro", "-w", "/src",
        "-v", "rusty-modbus-read-cost:/build",
        "-e", "CARGO_HOME=/build/cargo", "-e", f"CARGO_TARGET_DIR={target}",
        "-e", f"RUSTUP_TOOLCHAIN={rust}",
        image,
    ]  # fmt: skip
    run([*container, "cargo", "build", "--release", "--locked", "--bin", "read-cost"])

    def count(tool: str, side: str, registers: int, requests: int) -> int:
        program = [f"{target}/release/read-cost", side]
        limits = ["--registers", str(registers), "--requests", str(requests)]
        result = run([*container, "valgrind", *TOOLS[tool][0], *program, *limits])
        return parse_count(tool, result.stderr)

    arch = run([*container, "uname", "-m"]).stdout.strip()
    valgrind = run([*container, "valgrind", "--version"]).stdout.strip()
    print(f"{measured}, Rust {rust}, {arch}, {valgrind}\n")
    print("| Side | Registers | Instructions per read | Allocations per read |")
    print("|---|---:|---:|---:|")
    for side in SIDES:
        for registers in REGISTERS:
            cells = {
                tool: per_read(
                    count(tool, side, registers, SHORT_RUN),
                    count(tool, side, registers, LONG_RUN),
                )
                for tool in TOOLS
            }
            print(
                f"| {side} | {registers} | {cells['instructions']:,.0f} "
                f"| {cells['allocations']:.2f} |"
            )


if __name__ == "__main__":
    main()
