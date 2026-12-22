# rusty-modbus-rtu

Modbus RTU transport — serial and RTU-over-TCP

> [!WARNING]
> **Not ready for live equipment.** After a timeout, a client can return the late
> answer as the result of the next request. See the
> [project README](https://github.com/jscott3201/rusty-modbus#readme).

## Physical serial configuration

`RtuConfig` retains the original 9600/8N1 default, and
`SerialTransport::open` remains permissive for compatibility. New physical
serial integrations should construct
`StrictRtuConfig` and call `SerialTransport::open_strict`. The strict path
accepts only 8E1, 8O1, or 8N2; rejects a zero baud rate; rounds calculated RTU
timers up to whole nanoseconds; and validates Unit Identifiers by direction.

The returned `SerialSink` and `SerialRecvStream` expose the immutable
`ResolvedRtuConfig` used to open the port. It includes the concrete serial
driver settings, response timeout, character time, t1.5, t3.5, and whether the
timers were character-calculated or use the fixed recommendation above 19,200
bit/s.

## Timed frame assembly

The timed assembler is `rusty_modbus_core::rtu::assembler::Assembler`. It is for a
host that sees when each byte arrives, such as firmware. `ResolvedRtuConfig::timing`
gives the t1.5 and t3.5 that it takes.

It is not connected to `SerialTransport`. An operating system delivers bytes in
groups, so the times of its reads say nothing about the silence on the line.

Enable the crate's `serial` feature for physical ports. Through the
`rusty-modbus` facade, use `rtu-serial`; the smaller `rtu` feature does not pull
in `tokio-serial`.

## RTU-over-TCP framing

`RtuOverTcpTransport::connect` finds the end of each response from its function code
and counts, and checks the CRC once at that length. PDU semantic validation remains
in the codec/client layers. Decoder errors terminate the connection and do not
trigger byte discard or resynchronization.

The reader finds no length for a response to a custom, reserved or unknown function,
such as 0x09, to an FC 0x2B type other than 0x0E, or to an FC 0x08 sub-function other
than 0x0001 to 0x0003, 0x000A to 0x0012 and 0x0014. That includes 0x0000, Return Query
Data. Such a response ends the connection with a typed error.

RTU-over-TCP remains a project extension, not Modbus/TCP or physical RTU. See
[ADR 0004](../../docs/adr/0004-rtu-over-tcp-framing-policy.md) and
[ADR 0012](../../docs/adr/0012-protocol-cores-and-rtu-frame-end.md).

The [physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client)
retains listed receive-framing and legacy compatibility deviations. A first-party
[physical RTU responder](../../docs/conformance/ledger.md#profile-physical-rtu-responder)
is not implemented. [Gateway](../../docs/conformance/ledger.md#profile-gateway)
evidence is separate from the
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension),
which has no physical-line or MBAP claim.

- 📖 [API documentation](https://docs.rs/rusty-modbus-rtu)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
