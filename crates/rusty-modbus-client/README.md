# rusty-modbus-client

Asynchronous Modbus client for Modbus/TCP, TLS, serial lines and RTU over TCP

Client evidence is transport-specific: [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension).
Each profile lists its evidence level and compatibility deviations.

- 📖 [API documentation](https://docs.rs/rusty-modbus-client)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

```rust,no_run
use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_types::UnitId;

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let client = ModbusClient::connect("127.0.0.1:502".parse()?, ClientConfig::default()).await?;
let values = client.read_holding_registers(UnitId(1), 0, 10).await?;
client.shutdown().await;
# Ok(())
# }
```

`ModbusClient` is one type for every kind of connection, so clients of all kinds fit into one
`Vec`:

| Connection | Constructor |
|---|---|
| Modbus/TCP | `connect` |
| Modbus/TCP over TLS, or over another stream | `from_stream` |
| Serial port | `from_serial_port` |
| RTU over TCP | `connect_rtu_over_tcp` |
| RTU over another stream | `from_rtu_stream` |

It is a handle: a clone uses the same connection. What is sent and when, which answer belongs
to which request, and what is sent again is decided by the client in
[`rusty-modbus-core`](../rusty-modbus-core/README.md). The rules are in
[ADR 0014](../../docs/adr/0014-client-core.md).

## Only reading

`ReadOnlyClient` has only the reads, for a program that must not change a device. A write through
it does not compile. It is made from a client for any kind of connection:

```rust,no_run
# use rusty_modbus_client::{ClientError, ModbusClient, ReadOnlyClient};
# use rusty_modbus_types::UnitId;
# async fn example(client: ModbusClient) -> Result<(), ClientError> {
let client = ReadOnlyClient::new(client);
let values = client.read_holding_registers(UnitId(1), 0, 10).await?;
# Ok(())
# }
```

It has no `request`, because that sends any PDU. Clones that were made of the `ModbusClient`
before can still write. Some devices also change something when they are read, for example a
register that is cleared by reading it.

## Settings

`ClientConfig` has the settings of a client, and `RequestOptions` those of single requests.
`with` returns a handle to the same connection whose requests have these options:

```rust,no_run
# use std::time::Duration;
# use rusty_modbus_client::{ClientError, ModbusClient, RequestOptions};
# use rusty_modbus_types::UnitId;
# async fn example(client: ModbusClient) -> Result<(), ClientError> {
// This device needs up to 20 s for its answer.
let slow = client.with(RequestOptions::new().timeout(Duration::from_secs(20)));
let values = slow.read_holding_registers(UnitId(7), 0, 10).await?;
# Ok(())
# }
```

`request` sends a PDU of your own, for custom functions and for programs that pass requests
on. On RTU, a custom function needs `RequestOptions::answer_length`.

## Time limits

| Limit | Setting | What happens after it |
|---|---|---|
| For one of the `max_in_flight` places | None | The request waits, in the order of the calls |
| For its turn to be sent | `ClientConfig::turn_timeout` | `ClientError::NotSent`; nothing was sent |
| For sending | `ClientConfig::send_timeout` | `ClientError::Timeout`; on TCP the connection closes |
| For the answer, from the end of sending | `ClientConfig::timeout`, `RequestOptions::timeout` | `ClientError::Timeout`, or the request is sent again |

Without a value of their own, the second and the third are `ClientConfig::timeout`. On RTU, a
request waits for its turn for the time of one answer and the quiet time together. On a serial
port, the answer has `RtuConfig::response_timeout`, and sending has the time of the longest
frame on top.

## What is sent again

`ClientConfig::retry` allows three retries, 100 ms apart, unless you change it. `max_retries: 0`
turns them off.

- A read is sent again if no answer comes in time, and on serial after a wrong CRC or a frame
  without a length.
- A read or a write is sent again after exception 0x06, with which the device says that it is
  busy and has not done it.
- Nothing else is sent again. Exception 0x05 (Acknowledge) means that the device has accepted
  the request and is still at work, so you get it as an error, and check later.

`RequestOptions::repeat` changes this: `Repeat::Never` for a read that has an effect, such as
one that empties a queue, and `Repeat::AsRead` for a custom function that has none.

## Errors

`ClientError::sending_began` tells after every failure whether sending had begun. If it returns
`false`, nothing was sent. If it returns `true`, the result of a write is unknown, so check before
you repeat it.

### A write that failed can still be on its way

A write that timed out can arrive much later, for example when a broken network comes back. While
the connection is open, the operating system goes on sending it. Close the connection with
`abort()`, or use `ClientConfig::strict`, which closes it after each lost answer. Then nothing more
of the write leaves this machine:

- While a write has no answer, the client has told the socket to drop what it has not sent when it
  closes. This also counts if the process dies. The device sees a reset. All other connections end
  in order.
- An answer in time, to the write or to a later request, shows that the write is not on this
  machine any more. From then on, the connection ends in order again.
- The reset also drops a broadcast that was sent after such a write and is still on this machine.
- This works on a `TcpStream`, on `TlsTransport::connect_stream`, and on connections from the
  pool. For another stream on top of TCP, implement `rusty_modbus_tcp::OverTcp`, and pass a
  `Box<dyn OverTcp>` to `from_stream`. The client uses `SO_LINGER` for this, so do not set that
  yourself.

What had left before the close can still be carried out. It can be on the network, or in a gateway
that waits for its serial line. So one look at the device right after a failure does not prove that
the write will not come.

`RetriesExhausted` has the number of attempts and the last error. It comes only if retries are
on and the error is one after which the request may be sent again. All other errors are plain.
`BadAnswer` has what was expected and what came.

## Faults on Modbus/TCP

| What happened | The request | The connection |
|---|---|---|
| No answer in time | Fails, or is sent again | Goes on |
| An answer that does not fit its request | Fails | Goes on |
| An answer with an unknown number, such as a late one | Not affected | Goes on |
| Sending fails or takes too long | Fails | Closes |
| A header that cannot be right | All fail | Closes |

With `ClientConfig::strict`, it also closes in the first two cases.

After a close, `is_connected` returns `false`, new requests fail with
`ClientError::NotConnected`, and you make a new client.

If the caller drops a request, the client forgets it. A frame that is being sent still goes
out to its end, because the peer would take what follows for the rest of it.

## Unit 0

Unit 0 is a broadcast: the request is done once it is sent, and only writes and FC 0x08 can go
there. A server on Modbus/TCP may take unit 0 for itself and answer. The client drops that
answer, and a pool can still use the connection again. All requests that get no answer have
transaction number 0, so a late answer to one of them does not match a request of the next
client on the connection.

With `ClientConfig::unit_zero` set to `UnitZero::Device`, unit 0 is the device at the other end
of a Modbus/TCP connection. Then the client waits for its answer.

## RTU

RTU has no request number, so one request is on its way at a time. An answer from another unit
is passed over. The end of an answer comes from its function code, its counts and the request,
so it can arrive in any number of pieces.

| | Serial | RTU over TCP |
|---|---|---|
| No answer in time | The request fails or is sent again, then wait for quiet | The request fails, and the connection closes |
| Wrong CRC, or no valid length | The same | The same |
| An answer that does not fit | The request fails, then wait for quiet | The same |
| Sending fails or takes too long | The request fails, then wait for quiet | The same |
| Bytes with no request on its way | Dropped, then wait for quiet | The connection closes |
| The caller gives up after sending has begun | The next request waits until that one is over | The next request closes the connection, unless the whole answer has come |
| Before any other request | t3.5 of silence since the last byte sent or received | No wait |
| After a broadcast | The turnaround time, from the end of sending | No wait |
| Units | 0 to 247 | 0 to 255 |

**Wait for quiet** means that no request goes out until the line has been silent for the quiet
time. The silence counts from the last byte, or from the end of the failed request's time if
that is later, because the real answer can still come until then. What arrives is dropped.
`RtuConfig` has these times, see the [`rusty-modbus-rtu` README](../rusty-modbus-rtu/README.md).

A request whose answer has no known length is not sent, and fails with `ClientError::Refused`.
These are custom, reserved and unknown functions, FC 0x2B types other than 0x0E, and FC 0x08
sub-functions other than 0x0000 to 0x0004, 0x000A to 0x0012 and 0x0014.

Three limits remain:

- An answer that comes after the quiet time can still be taken for the answer to the next
  request.
- After a fault, a new client does not know that an old answer can still come. Wait at least as
  long as your slowest device takes to answer before you make one, on RTU over TCP and when you
  open a serial port again.
- Some adapters return the bytes that the client sends. The answer to many writes is a copy of
  the request, so such a write looks answered even if no device is there.

## The end of a client

`shutdown().await` takes no new requests and lets those on their way finish, with their
retries. A caller that still waits for a place gets `ClientError::ShuttingDown`, and so do those
that are not done after `ClientConfig::shutdown_timeout`. When it returns, the task of the client
has ended and the connection is closed. If you drop the future, the shutdown goes on and still
closes the connection. The stream ends in order, which over TLS sends `close_notify`, except if a
[write that failed](#a-write-that-failed-can-still-be-on-its-way) may still be on this machine.

`abort()` ends every request at once and closes the connection, also in the middle of a frame.
It does not wait, and needs no Tokio runtime. Dropping the last handle does the same.

Device Identification asks for one page at a time, so a shutdown can come between two of them.

`shutdown_and_take` returns the stream if it can be used again, and `session_reuse_verdict` says
why not. Call it in place of `shutdown`, because a client that has ended has no connection any
more.

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
