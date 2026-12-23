# rusty-modbus-rtu

Modbus RTU transport — serial and RTU-over-TCP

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

`ClientConfig::timeout` in `ModbusClient` limits a whole attempt, with the wait for the line,
the sending and the answer. After a fault, a request can wait for the line for the response
timeout and the quiet time together. Set `ClientConfig::timeout` above that and one more
response timeout. If it is shorter, a request that follows a fault can time out before it is
sent.

For RTU-over-TCP, `TcpConfig::read_timeout` is the time for an answer. Set it below
`ClientConfig::timeout`. The defaults are 30 s and 5 s, so the client would give up first,
and `is_connected()` could stay true with a dead device.

Enable the crate's `serial` feature for physical ports. Through the `rusty-modbus`
facade, use `rtu-serial`; the smaller `rtu` feature does not pull in `tokio-serial`.

## Requests and answers

Serial and RTU-over-TCP clients share these rules:

- One request is pending at a time, until its answer has come or the time for it has
  ended. A caller that gives up earlier does not change that.
- The end of an answer comes from its function code, its counts and the pending request.
  The CRC is checked once, at that length. It does not matter how many pieces the answer
  arrives in.
- An answer from another unit is dropped, and the wait goes on.
- An answer has to fit its request: the function, the count of a read, the fields that a
  write repeats, the FC 0x08 sub-function and the FC 0x2B type. The error for one that does
  not fit is `FrameError::AnswerMismatch`. When you state the length of an answer, only its
  function and the FC 0x2B type are checked.
- An answer has the header that its request was sent with. `TransportError::FrameDropped`
  and `NoAnswer` name that header too. If another request has started by then, the header
  tells the two apart.
- A request whose answer has no known length is not sent. The error is
  `FrameError::IndeterminateRtuFrameLength`. These are custom, reserved and unknown
  functions, such as 0x09, FC 0x2B types other than 0x0E, and FC 0x08 sub-functions other
  than 0x0000 to 0x0004, 0x000A to 0x0012 and 0x0014. For a custom function or an FC 0x2B
  type, `send_with_answer_length` takes a `LengthRule`.

They differ in the rest:

| | Serial | RTU-over-TCP |
|---|---|---|
| No answer in time | `TransportError::NoAnswer`, then wait for quiet | `TransportError::NoAnswer`, and the connection closes |
| Wrong CRC, no valid length, or an answer that does not fit | `TransportError::FrameDropped`, then wait for quiet | `TransportError::Frame`, and the connection closes |
| A request that was sent only in part | Its own error, then wait for quiet | Its own error, and the connection closes |
| Bytes with no request pending | Dropped, then wait for quiet | The connection closes |
| A new request while another one is pending | It waits | The connection closes |
| Before any other request | t3.5 of silence since the last byte sent or received | No wait |
| After a broadcast, or FC 0x08 sub-function 0x0004 | The turnaround time, from the end of sending | No wait |
| Sending returns | When the last byte has left, by the baud rate | When the bytes are written |
| Units | 0 to 247 | 0 to 255 |

**Wait for quiet** means that no request goes out until the line has been silent for the
quiet time. The silence counts from the last byte, or from the end of the failed request's
response timeout if that is later, because the real answer can still come until then. What
arrives is dropped.

A request waits for the line no longer than the response timeout and the quiet time
together, or than the turnaround time if that is longer. Then it fails with
`TransportError::LineBusy`, and nothing was sent.

A connection that closed stays closed. Later requests fail as not connected, and you open a
new client. After a fault, wait at least as long as your slowest device takes to answer
before you do. A bridge can pass a late answer from its serial side to the new connection,
and the first request there can take it for its own. The same can happen when you open a
serial port again.

A USB adapter may hold bytes longer than the baud rate says. The silence before the next
request is then shorter on the line by that time.

Two other limits remain:

- RTU has no request number. An answer that comes after the quiet time can still be taken
  for the answer to the next request.
- Some adapters return the bytes that the client sends. The answer to many writes is a copy
  of the request, so such a write looks answered even if no device is there.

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
