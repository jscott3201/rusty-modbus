# rusty-modbus-frame

Tokio codecs for Modbus frames: MBAP, RTU and RTU over TCP

Framing evidence is tracked under the [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[TCP server](../../docs/conformance/ledger.md#profile-tcp-server),
[physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client),
[gateway](../../docs/conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension)
profiles. RTU-over-TCP does not inherit physical-line or MBAP claims.

The checks themselves are in `rusty-modbus-core`. This crate wraps them as Tokio
codecs.

## RTU responses

`rtu::decode_response` takes the first response off a buffer. It finds the length from
the function code, the counts and the pending request, and checks the CRC once at that
length. The RTU clients in `rusty-modbus-rtu` are built on it.

## RTU-over-TCP framing

`RtuOverTcpCodec::new` takes the direction of the incoming frames, `Request` or
`Response`. The codec finds the length of a frame from its function code and counts,
and checks the CRC once at that length. It never looks for a length at which the CRC
happens to match.

The codec does not know which request a response answers. For that, use
`rtu::decode_response`. The codec refuses a frame whose
length the function code does not give, in either direction, with
`IndeterminateRtuFrameLength`:

- custom, reserved and unknown functions, such as 0x09;
- FC 0x08 sub-functions other than 0x0001 to 0x0003, 0x000A to 0x0012 and 0x0014, so
  also 0x0000, Return Query Data;
- FC 0x2B types other than 0x0E.

So a server built on `RtuOverTcpCodec` cannot take custom requests. Every framing
error is terminal; callers must close the framed connection rather than attempt
resynchronization.

See [ADR 0004](../../docs/adr/0004-rtu-over-tcp-framing-policy.md) and
[ADR 0012](../../docs/adr/0012-protocol-cores-and-rtu-frame-end.md).

- 📖 [API documentation](https://docs.rs/rusty-modbus-frame)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
