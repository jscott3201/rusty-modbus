# rusty-modbus-client

Pipelined async Modbus client

Client evidence is transport-specific: [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension).
Each profile lists its evidence level and compatibility deviations.

- 📖 [API documentation](https://docs.rs/rusty-modbus-client)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## Retry and deadline behavior

`ClientConfig::timeout` bounds each request attempt after semaphore admission.
Waiting for admission is not timed; the bounded logical-request envelope starts
when a permit is acquired. The client retries response timeouts and transport
timeouts only for replay-safe reads. Typed writes are not replayed after an
ambiguous timeout or transport failure; either error may occur after the server
applied the write. A configured Server Device Busy (`0x06`) response remains
retryable for reads and writes.

Acknowledge (`0x05`) is terminal. It is returned as
`ClientError::Exception(ExceptionResponse)` to show that the server accepted the
request and is still processing it. The application owns any completion check;
the client does not report Acknowledge as success or replay the request.

## RTU

`ModbusClient::from_rtu_transport` sends one request at a time, because an RTU frame has
no transaction number.

On a serial port, a fault fails only the request that waits for an answer, and the client
stays connected:

- No answer in time gives `ClientError::Timeout`.
- A bad frame, or an answer that does not fit the request, gives `ClientError::Transport`
  with `TransportError::FrameDropped`. The client does not retry the request.

The next request then waits until the line is quiet. If that takes too long, it fails with
`TransportError::LineBusy`, and nothing was sent. The client does not retry it.

Over RTU-over-TCP each of these faults ends the client, and later calls return
`ClientError::NotConnected`. If no answer comes in time and retries are on, no retry can go
out. A read then returns `ClientError::RetriesExhausted` with the timeout in it.

A request also ends the client if the caller gave up the one before it, unless the whole
answer to that one has come. This request returns `ClientError::Transport` with
`TransportError::Disconnected`, and only later ones return `NotConnected`.

A request that ends by `ClientConfig::timeout` counts as given up, and `is_connected()` can
stay true after it. Over RTU-over-TCP, set `TcpConfig::read_timeout` below that timeout.

`ClientConfig::timeout` limits a whole attempt, with the wait for the line. Set it above two
response timeouts and the quiet time of the line.

The [`rusty-modbus-rtu` README](../rusty-modbus-rtu/README.md) has the rules for the
answers.

## Client lifecycle

`shutdown().await` seals admission before draining. Operations admitted before
the seal keep the reader and deadline scheduler available and retain their retry
policy. A caller already waiting for admission receives
`ClientError::ShuttingDown`; a new call after the seal receives
`ClientError::NotConnected`. When `ClientConfig::shutdown_timeout` expires, the
client cancels remaining operations with `ShuttingDown`, stops the reader and
deadline scheduler, and joins both tasks before returning. Concurrent shutdown
callers wait for the same coordinator, so dropping one shutdown future does not
cancel shutdown.

`abort()` seals admission and requests cancellation immediately. It is
synchronous, idempotent, and can be called without a running Tokio runtime. It
does not wait for task termination; call `shutdown().await` later when a join is
required. Dropping the final client owner uses this immediate path. If a client
is stored in an `Arc`, dropping a non-final handle leaves the shared client
running.

Shutdown completes the client-owned logical lifecycle; it does not guarantee a
transport flush or physical close. The client does not call `TransportSink::close`,
and retains the generic sink until the client itself is dropped. Cancellation
can race a transport send after some or all request bytes were accepted, so
mutating requests retain the same ambiguous-write warning as transport errors
and timeouts.

Device Identification pagination admits each page separately. A shutdown seal
between pages rejects the next page instead of treating the full page chain as
one admitted operation.

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
