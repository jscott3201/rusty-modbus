# rusty-modbus-frame

Modbus framing — MBAP/RTU codecs, owned Bytes types

Framing evidence is tracked under the [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[TCP server](../../docs/conformance/ledger.md#profile-tcp-server),
[physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client),
[gateway](../../docs/conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension)
profiles. RTU-over-TCP does not inherit physical-line or MBAP claims.

The checks themselves are in `rusty-modbus-core`. This crate wraps them as Tokio
codecs.

## RTU-over-TCP framing

`RtuOverTcpCodec::new` takes the direction of the incoming frames, `Request` or
`Response`. The codec finds the length of a frame from its function code and counts,
and checks the CRC once at that length. It never looks for a length at which the CRC
happens to match.

It does not know which request a response answers. A response to FC 0x08
sub-function 0x0000 or to a custom function therefore fails with
`IndeterminateRtuOverTcpFrameLength`. Every framing error is terminal; callers must
close the framed connection rather than attempt resynchronization.

See [ADR 0004](../../docs/adr/0004-rtu-over-tcp-framing-policy.md) and
[ADR 0012](../../docs/adr/0012-protocol-cores-and-rtu-frame-end.md).

- 📖 [API documentation](https://docs.rs/rusty-modbus-frame)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
