# rusty-modbus-core

Modbus framing and RTU timing without I/O (no_std)

- `mbap`: find a frame in a byte slice, check its header, and encode one.
- `rtu`: check and encode a frame, find its length from the function code, check that an
  answer fits its request, compute t1.5 and t3.5, and collect bytes into frames by their
  arrival times.
- `crc` and `time`: CRC-16/Modbus, and nanosecond instants and durations.

The crate has no allocator, clock, lock or log call. The host passes in the bytes
and the time. The Tokio codecs in `rusty-modbus-frame` are built on it.
[ADR 0012](../../docs/adr/0012-protocol-cores-and-rtu-frame-end.md) has the rules
that it follows.

The assembler needs the real arrival time of each byte. A hosted serial port cannot
give that, because the operating system delivers bytes in groups.

Framing evidence is tracked under the [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[TCP server](../../docs/conformance/ledger.md#profile-tcp-server),
[physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client),
[gateway](../../docs/conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension)
profiles; it is not a blanket transport-conformance claim.

- 📖 [API documentation](https://docs.rs/rusty-modbus-core)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
