# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build & Test Commands

```bash
cargo build --workspace              # Build everything
scripts/test-local.sh                # Run workspace tests via nextest + doctests
cargo test -p rusty-modbus-codec     # Test a single crate
cargo test -p rusty-modbus-conformance -- spec_fc01  # Run specific conformance tests
cargo clippy --workspace --all-targets  # Lint (must be zero warnings; CI uses -Dwarnings)
cargo nextest run --workspace        # Faster test runner (used in CI); doctests via `cargo test --doc`
cargo fmt --all --check              # Format check
cargo deny check bans licenses sources  # Supply-chain policy (advisories handled by cargo-audit)
cargo audit                          # Advisory / vulnerability scan
cargo check -p rusty-modbus --features full  # Verify facade with all features
scripts/ci-features.sh               # Lint each crate on its own, with and without default features
```

Install local git hooks once per clone (pre-commit fmt, pre-push rust-analyzer + clippy):
```bash
bash scripts/install-hooks.sh
```

Benchmarks:
```bash
cargo bench -p rusty-modbus-benchmarks --bench codec
cargo bench -p rusty-modbus-benchmarks --bench tcp_latency
cargo run -p rusty-modbus-benchmarks --bin stress-test -- --help
python3 scripts/read-cost.py         # Instructions + allocations per register read (needs Docker)
```

Python bindings (excluded from workspace — requires Python dev headers):
```bash
cd crates/rusty-modbus-python
python3 -m venv .venv && source .venv/bin/activate
pip install maturin pytest pytest-asyncio
maturin develop                      # Build + install into venv
pytest tests/ -v                     # Run Python tests (93 tests)
```

MSRV: **Rust 1.100**, Edition 2024, Resolver 3. The toolchain is pinned in `rust-toolchain.toml`.

## Architecture

### Layered Crate Design

The workspace has 16 Rust crates + 1 Python binding crate, organized in dependency layers:

```
Layer 5: rusty-modbus-python (PyO3 bindings, excluded from workspace)
           ↓
Layer 4: CLI / Conformance / Sim / Facade
           ↓
Layer 3: client / server / gateway / pool
           ↓
Layer 2: tcp / tls (connections and transports) / rtu (serial port and its settings)
           ↓
Layer 1: frame (Tokio codecs, owned Bytes types)
           ↓
Layer 0: core (framing, RTU timing, client and server cores, no_std) / codec (sans-IO, no_std) / registers (typed values, no_std) / types (newtypes, no_std)
```

**Foundation crates (`types`, `codec`, `registers`, `core`) are `no_std` with zero allocator requirement.** `types`, `codec` and `core` operate on `&[u8]` slices (decode) and `&mut [u8]` buffers (encode), `registers` on slices of `u16`. This is deliberate — do not add `std` or `alloc` dependencies to them. `scripts/ci-bare-metal.sh` builds them for Cortex-M0+, Cortex-M4F, RISC-V and wasm32; add every new `no_std` crate to its list.

### Key Design Patterns

- **Sans-IO codec**: `rusty-modbus-codec` has no I/O or async dependencies. Encode/decode is pure data transformation. Transport-specific framing lives in `rusty-modbus-core`, and the Tokio codecs that wrap it in `rusty-modbus-frame`. `core` follows the rules in `docs/adr/0012-protocol-cores-and-rtu-frame-end.md`: time is an argument, input cannot fail, and there is no clock, lock or log call. Its module `server` takes a request to its answer (`docs/adr/0013-server-core.md`), and `client` matches answers to requests with time limits and repeats (`docs/adr/0014-client-core.md`). The Tokio server runs on `server`, and the Tokio client on `client`.
- **Transport traits use RPITIT** (native `impl Future` in traits, no `async_trait` crate): `TransportSink::send()` and `TransportStream::recv()` in `rusty-modbus-tcp`. These traits are **not object-safe** due to RPITIT — use generics, not `Box<dyn>`.
- **One client type**: `ModbusClient` has no type parameter and is `Clone`. It serves TCP, TLS, serial lines and RTU over TCP: `connect`, `from_stream`, `connect_rtu_over_tcp`, `from_rtu_stream`, `from_serial_port`. The connection is a boxed `AsyncRead + AsyncWrite` inside. `with(RequestOptions)` gives a second handle with other settings for its requests, and `request` sends any PDU. `ReadOnlyClient` wraps it and has only the reads.
- **Client host** (`crates/rusty-modbus-client/src/host.rs`): what the client does around its core. All state is behind one short lock that is never held over an `await`. A caller writes its own frame if nothing else is being sent; one task finishes frames, reads, and keeps the time. The connection always gets the waker of the task, so a caller can be dropped at any time. Wakers and connections are dropped or run after the lock.
- **Client lifecycle**: `shutdown` lets the requests on their way finish up to a limit and joins the task, `abort` and the last drop end everything at once. `shutdown_and_take` returns the connection if it can be used again, which is how the pool gets it back.
- **Two-pool architecture** (per Modbus/TCP Guide §4.2.1): priority pool (configured devices, never evicted) + non-priority pool (LRU eviction).
- **Zero copy**: an answer is a slice of the receive buffer (`Bytes`).
- **`#![forbid(unsafe_code)]`** on all Rust crates (not the Python crate — PyO3 macros generate unsafe internally).

### Python Bindings (`crates/rusty-modbus-python/`)

PyO3 0.30 + maturin crate providing `rusty_modbus` Python package. Excluded from workspace via `Cargo.toml` `exclude` (requires Python headers to build cdylib).

- **`ModbusClient`** — async client, methods return awaitables via `pyo3_async_runtimes::tokio::future_into_py`
- **`SyncModbusClient`** — blocking wrapper owning its own `tokio::runtime::Runtime`
- **Error mapping** — `client_error_to_pyerr()` free function (not `From` impl — orphan rule). All exceptions subclass `ModbusError`.
- **Type stubs** — `rusty_modbus.pyi` + `py.typed` at crate root, shipped by maturin automatically

### Conformance Test Suite

`rusty-modbus-conformance/tests/` contains 59 test files organized by spec section. Tests are named `spec_fc01_*`, `spec_fc02_*`, etc. for function codes, plus `spec_header`, `spec_exceptions`, `spec_broadcast`, `spec_rtu_framing`, `spec_tls_handshake` for protocol-level validation. Tests use localhost loopback with per-test mock servers.

### Facade Crate Feature Flags

`rusty-modbus` re-exports subcrates behind feature flags. `tcp` is the only default. `full` enables everything except `serde`. When adding a new subcrate, it must be wired into the facade's `Cargo.toml` features and conditionally re-exported.

## CI Pipeline

Four GitHub Actions workflows model a `feature → dev → main` flow plus tag releases:

- **`ci.yml`** (PRs → `dev`): fmt, clippy (`-D warnings`), nextest + doctests on Linux, `scripts/ci-bare-metal.sh`, and cargo-deny (only when dependency manifests change). The everyday fast gate.
- **`release.yml`** (PRs → `main`): the comprehensive pre-release gate — fmt, clippy + nextest/doctests across Linux/macOS/Windows, `scripts/ci-features.sh` (clippy for each crate on its own, and for the facade with no-default/full/all features), `scripts/ci-bare-metal.sh`, cargo-deny (`bans licenses sources`), and cargo-audit.
- **`nightly.yml`** (06:30 UTC daily + push to `main`): clippy + tests on macOS, and a cargo-audit advisory-db drift scan against the pinned `Cargo.lock`.
- **`publish.yml`** (`v*` tags): validate tag matches version → publish crates sequentially → build CLI binaries for 5 targets → GitHub release.

All CI commands use `--locked` to enforce `Cargo.lock`. The toolchain is pinned to 1.100.1 in both `rust-toolchain.toml` and each workflow. `cargo-deny` enforces supply-chain policy (bans/licenses/sources, incl. a rustls-only TLS posture); `cargo-audit` enforces advisories. Local hooks (`scripts/install-hooks.sh`) mirror the cheap gate. Use `scripts/test-local.sh` for the local nextest + doctest test gate and `scripts/ci-pr.sh` for the full PR mirror.

Crate publish order matters due to inter-crate dependencies: types → codec → registers → core → frame → tcp → rtu → tls → client → pool → server → gateway → sim → facade. `scripts/check-publish-versions.py` compares the list in `publish.yml` with the real dependencies.

## Conventions

- All new Rust crates must have `#![forbid(unsafe_code)]` (exception: Python crate)
- PRs that change the framing, client or server path report `scripts/read-cost.py` counts before and after (see `benchmarks.md`)
- Zero clippy warnings enforced (`RUSTFLAGS: -Dwarnings` in CI)
- Async tests use `#[tokio::test]`, not a custom runtime
- Transports for the server, and for the raw halves that the pool gives out, impl both the `TransportSink` and the `TransportStream` trait. The client needs only an `AsyncRead + AsyncWrite` stream
- Server backends impl the `AsyncStore` trait: four required async methods for the data tables, optional ones for the other functions (they answer 01), and `respond`, which runs a whole request and can delay, drop or refuse it. `Locked` makes one of a synchronous `rusty_modbus_core::server::Store`
- No advisory is ignored, in `deny.toml` or in the `cargo audit` calls in CI. A full `cargo deny check` passes too
