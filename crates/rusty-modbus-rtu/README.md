# rusty-modbus-rtu

Settings of a Modbus RTU line, and serial ports for them

`ModbusClient` of [`rusty-modbus-client`](../rusty-modbus-client/README.md) sends the requests,
over a serial port or over a TCP connection that carries RTU frames. Its README has the rules
for faults, retries and answers.

## Serial port

```rust,ignore
let line = RtuConfig::new(19_200, RtuSerialFormat::EightEvenOne, Duration::from_secs(1))?;
let port = SerialTransport::open("/dev/ttyUSB0", &line)?;
let client = ModbusClient::from_serial_port(port, &line, ClientConfig::default());
```

The baud rate and the character format must be those of the devices on the line, so they
have no default. The formats are 8E1, 8O1, 8N2 and 8N1. The timers follow the real
character length and are rounded up to whole nanoseconds. `RtuConfig::resolve` returns them.

`from_serial_port` also takes any other byte stream, such as a pipe in a test. It never flushes
the stream, because on a serial port that would block the thread.

Three times belong to the line:

| `RtuConfig` | Default | What it is |
|---|---|---|
| `response_timeout` | none | The time for an answer to arrive in full, from the end of sending |
| `with_quiet_time` | 200 ms, or t3.5 if that is longer | How long the line must be silent after a fault before the next request |
| `with_turnaround_time` | 100 ms | How long the next request waits after a request that gets no answer |

The quiet time keeps a late answer away from the next request. It must be longer than the
port takes to deliver bytes. A longer one protects against slower devices. It is also the
price of a fault: each request to a dead device takes the response timeout and the quiet
time from the others on the line.

A request ends when its last byte has left, which is worked out from the baud rate. A USB
adapter may hold bytes longer than that. The silence before the next request is then shorter on
the line by that time.

Enable the crate's `serial` feature for physical ports. Through the `rusty-modbus`
facade, use `rtu-serial`; the smaller `rtu` feature does not pull in `tokio-serial`.

## Timed frame assembly

The timed assembler is `rusty_modbus_core::rtu::assembler::Assembler`. It is for a
host that sees when each byte arrives, such as firmware. `ResolvedRtuConfig::timing`
gives the t1.5 and t3.5 that it takes.

`ModbusClient` does not use it. An operating system delivers bytes in groups, so the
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
