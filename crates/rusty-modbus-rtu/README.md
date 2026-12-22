# rusty-modbus-rtu

Modbus RTU transport — serial and RTU-over-TCP

> [!WARNING]
> **Not ready for live equipment.** After a timeout, a client can return the late
> answer as the result of the next request. See the
> [project README](https://github.com/jscott3201/rusty-modbus#readme).

## Serial port

```rust
let config = RtuConfig::new(19_200, RtuSerialFormat::EightEvenOne, Duration::from_secs(1))?;
let (sink, stream) = SerialTransport::open("/dev/ttyUSB0", &config)?;
```

The baud rate and the character format must be those of the devices on the line, so they
have no default. The formats are 8E1, 8O1, 8N2 and 8N1. The timers follow the real
character length and are rounded up to whole nanoseconds. Both halves return the
`ResolvedRtuConfig` that the port was opened with.

`SerialTransport::from_stream` takes a byte stream that is already open instead of a path.
It never flushes the stream.

The response timeout limits one wait for an answer when you use the two halves yourself. In
`ModbusClient`, `ClientConfig::timeout` does that.

Enable the crate's `serial` feature for physical ports. Through the `rusty-modbus`
facade, use `rtu-serial`; the smaller `rtu` feature does not pull in `tokio-serial`.

## Requests and answers

Serial and RTU-over-TCP clients share these rules:

- One request is pending at a time. Sending a request gives up the one before it.
- The end of an answer comes from its function code, its counts and the pending request.
  The CRC is checked once, at that length. It does not matter how many pieces the answer
  arrives in.
- An answer from another unit is dropped, and the wait goes on.
- An answer has the header that its request was sent with, and so has
  `TransportError::FrameDropped`. If another request has started by then, the header tells
  the two apart.
- A request whose answer has no known length is not sent. The error is
  `FrameError::IndeterminateRtuFrameLength`. These are custom, reserved and unknown
  functions, such as 0x09, FC 0x2B types other than 0x0E, and FC 0x08 sub-functions other
  than 0x0000 to 0x0004, 0x000A to 0x0012 and 0x0014. For a custom function or an FC 0x2B
  type, `send_with_answer_length` takes a `LengthRule`.

They differ in the rest:

| | Serial | RTU-over-TCP |
|---|---|---|
| Wrong CRC, or no valid length | The request fails with `TransportError::FrameDropped`, and the next one works | The connection closes |
| Bytes with no request pending | Dropped | The connection closes |
| Before a request | t3.5 of silence since the last byte sent or received | No wait |
| Sending returns | When the last byte has left, by the baud rate | When the bytes are written |
| Units | 0 to 247 | 0 to 255 |

A USB adapter may hold bytes longer than the baud rate says. The silence before the next
request is then shorter on the line by that time.

A serial line is not yet given time to become quiet after a timeout or a bad frame. The
rest of a late answer can then still reach the next request.

## Timed frame assembly

The timed assembler is `rusty_modbus_core::rtu::assembler::Assembler`. It is for a
host that sees when each byte arrives, such as firmware. `ResolvedRtuConfig::timing`
gives the t1.5 and t3.5 that it takes.

`SerialTransport` does not use it. An operating system delivers bytes in groups, so the
times of its reads say nothing about the silence on the line.

RTU-over-TCP remains a project extension, not Modbus/TCP or physical RTU. See
[ADR 0004](../../docs/adr/0004-rtu-over-tcp-framing-policy.md) and
[ADR 0012](../../docs/adr/0012-protocol-cores-and-rtu-frame-end.md).

The [physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client)
has listed deviations. A first-party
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
