# API Surfaces

This document summarizes the public Rust and Python surfaces for
release 0.2.0. The project remains pre-1.0, and these APIs may change.

## Conformance evidence

The canonical ledger records profile-scoped dispositions and evidence for the
[TCP client](conformance/ledger.md#profile-tcp-client),
[TCP server](conformance/ledger.md#profile-tcp-server),
[physical RTU client](conformance/ledger.md#profile-physical-rtu-client),
[physical RTU responder](conformance/ledger.md#profile-physical-rtu-responder),
[gateway](conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](conformance/ledger.md#profile-modbus-security),
[simulator](conformance/ledger.md#profile-simulator), and
[RTU-over-TCP extension](conformance/ledger.md#profile-rtu-over-tcp-extension).
The current positive profile claims are seeded at `implemented`. The ledger
defines the higher evidence levels and their requirements. The physical
RTU responder is `not-implemented`. Each profile lists its compatibility
deviations and evidence gaps.

## Rust Crates

The Rust workspace uses edition 2024 with MSRV 1.100. The root facade crate is
`rusty-modbus`; lower-level crates are also publishable so users can depend on a
smaller API when they only need codec, transport, server, or simulator pieces.

| Crate | Public role |
|---|---|
| `rusty-modbus` | Facade crate with feature-gated re-exports. Default feature is `tcp`. |
| `rusty-modbus-types` | `no_std` Modbus newtypes, constants, enums, and fixed wire types. |
| `rusty-modbus-codec` | Sans-IO PDU request/response encode and decode. |
| `rusty-modbus-registers` | `no_std` typed values from registers and bits, and back. |
| `rusty-modbus-core` | `no_std` MBAP and RTU framing, CRC-16, RTU timing, the timed RTU assembler, the handling of server requests and the client core, without I/O. |
| `rusty-modbus-frame` | Tokio codecs for MBAP, RTU and RTU-over-TCP, and owned `Bytes` response types. |
| `rusty-modbus-tcp` | TCP transport traits and Modbus/TCP transport implementation. |
| `rusty-modbus-rtu` | Serial RTU and RTU-over-TCP transports. |
| `rusty-modbus-tls` | Modbus/TCP Security TLS transport and role primitives using rustls; not a composed secured server. |
| `rusty-modbus-client` | Pipelined async client with typed function-code methods. |
| `rusty-modbus-server` | TCP server, `AsyncStore` and the units behind one address; optional bounded identity-only TLS foundation, not role authorization. |
| `rusty-modbus-pool` | Connection pooling for client workloads. |
| `rusty-modbus-gateway` | TCP frontend with RTU-over-TCP backend routing and frame translation; not a physical serial gateway. |
| `rusty-modbus-sim` | Modbus/TCP device to test clients against, with units that misbehave on demand; library and installable program. |

The CLI crate is intentionally `publish = false`; release binaries are produced
by the GitHub release pipeline instead of crates.io.

## Facade Features

| Feature | Default | API exposed |
|---|---:|---|
| `tcp` | yes | `rusty_modbus::tcp`, `rusty_modbus::client`, `rusty_modbus::Client` |
| `rtu` | no | `rusty_modbus::rtu` configuration and RTU-over-TCP support, without physical serial dependencies |
| `rtu-serial` | no | Physical serial support in `rusty_modbus::rtu`, in addition to `rtu` |
| `rtu-tcp` | no | Alias for `rtu`, without physical serial dependencies |
| `tls` | no | `rusty_modbus::tls`; with `server`, identity-only TLS server types and `TlsServer` alias |
| `server` | no | `rusty_modbus::server`, `rusty_modbus::Server` |
| `gateway` | no | `rusty_modbus::gateway`, `rusty_modbus::Gateway` |
| `pool` | no | `rusty_modbus::pool` |
| `registers` | no | `rusty_modbus::registers` |
| `full` | no | All optional features except `serde` |
| `serde` | no | `serde` for `rusty_modbus::types` and, if enabled, `rusty_modbus::registers` |

The foundation crates `types`, `codec`, and `frame`, and `rusty-modbus-core` under the
name `protocol`, are always re-exported by the facade crate.

## Identity-only TLS server

This opt-in Rust API is deliberately narrower than a role-authorized Modbus
Security server. Enable `rusty-modbus-server/tls`, or facade `server` + `tls`
(`full` also includes both). TLS-only does not enable the server dependency;
default TCP and server-only normal graphs remain TLS-free.

```rust,no_run
use std::sync::Arc;
use rusty_modbus::{server::{InMemoryStore, StoreConfig, TlsModbusServerConfig}, tls::TlsServerConfig, TlsServer};
# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let config = TlsModbusServerConfig::new(TlsServerConfig {
    server_cert: "server.pem".into(), server_key: "server-key.pem".into(),
    ca_cert: "client-ca.pem".into(), ..TlsServerConfig::default()
});
let server = TlsServer::start(config, Arc::new(InMemoryStore::new(StoreConfig::default()))).await?;
let address = server.local_addr();
let counters = server.metrics();
let outcome = server.stop().await;
# let _ = (address, counters, outcome);
# Ok(()) }
```

Paths are operator-supplied certificates/keys, not shipped credentials. New
startup rejects `require_client_cert=false`, **any** `authz_callback`, zero
capacities/timeouts and capacities above Tokio's semaphore bound before bind.
Invalid certificate/CA/key errors also precede bind. Errors are the separate
`IdentityTlsConfigError` / `TlsServerStartError` types.

All CA-authenticated peers have access to every unit. Role metadata is not consulted
per request, and absent or unparseable roles retain the legacy extractor's `None`
handling. Do not infer strict R-22 validation, role authorization, PKI lifecycle,
or full Security-profile completion. The low-level TLS config's allow-all
`authorize` default and listener behavior have not changed.

Defaults: address `0.0.0.0:802`, connection maximum 64, handshake
maximum 16, handshake timeout 5s, shutdown timeout 10s, read/write timeouts 30s,
nodelay true, no IP ACL. Every TCP-admitted socket consumes the effective
`min(max_connections, tls.max_connections)` bound through handshake/session.
Concurrent handshakes use the lesser of that bound and `max_handshakes`; excess
sockets are rejected, not queued in unbounded tasks. IP ACL/nodelay precede TLS;
TLS uses the existing TLS 1.3/512-byte-fragment builder. Read/write `None` disables
that I/O timer, not connection bounds or stop cancellation.

Requests are sequential per connection. Units, checks and stores are those of the
[TCP server](#rust-server). The config omits ineffective outbound TCP settings. `stop()` uses the existing one-deadline, caller-
cancellation-safe coordinator: pending handshakes cancel, admitted requests
drain, and unfinished yielding tasks are aborted/joined. A session that is not
aborted ends with `close_notify`, as [Limits and shutdown](#limits-and-shutdown) says. Drop
is a nonwaiting abort request; a non-yielding store can delay cleanup and immediate rebinding
is not promised.

`TlsServerMetrics` embeds unchanged `ServerMetrics`. Its TCP accepted/active
counts include unauthenticated handshake sockets; separate TLS counters expose
starts, successes, failures, timeouts, cancellations, saturation and active
sessions. Snapshots are nontransactional. No key/certificate contents are logged.
No Python/CLI/simulator/gateway API is added. Pipelining, complete peer-context
authorization and performance/scale qualification remain later work.

The lower-level composition seams are `TcpServerListener::accept_socket`
(ACL/reservation/nodelay before returning a plaintext TCP socket and lifetime
guard) and `TlsServerAcceptor::accept` (TLS upgrade plus explicit framed I/O
timeouts and owned role). Upgrade callers retain guards and own handshake and
authorization policy. See [ADR 0010](adr/0010-identity-only-tls-server.md).

## Physical RTU configuration

`SerialTransport::open` takes a path and an `RtuConfig`, and returns the two halves of a
transport for `ModbusClient::from_rtu_transport`. `RtuConfig::new` needs a baud rate, a
character format and a response timeout, and refuses a baud rate of zero. None of these has
a default. The formats are 8E1, 8O1, 8N2 and 8N1. 8N1 is not in the serial guide, but many
devices use it. `SerialTransport::from_stream` takes a byte stream that is already open
instead of a path. It never flushes the stream.

`RtuConfig::with_quiet_time` sets how long the line must be silent after a fault. The
default is 200 ms, or t3.5 if that is longer, and a time below t3.5 is refused. It must be
longer than the port takes to deliver bytes. A longer one protects against slower devices,
and makes each request to a dead device cost more. `RtuConfig::with_turnaround_time` sets
how long the next request waits after a request that gets no answer. The default is 100 ms.

`RtuConfig::resolve` returns a `ResolvedRtuConfig` with the parity and stop bits, the
three times above, the character time, t1.5, t3.5 and the timing mode. Through 19,200
bit/s the timers are computed from the real character length, 10 bits for 8N1 and 11 for
the others, and each is rounded up to whole nanoseconds. Above that they are fixed at 750
microseconds and 1.75 milliseconds. Both halves return the snapshot that the port was
opened with. `ResolvedRtuConfig::timing` returns t1.5 and t3.5 as the timed assembler
takes them.

A serial client sends to units 0 to 247 only. An answer from any other unit than the one
asked is dropped, and that includes 0 and 248 to 255. There is no physical RTU responder.

## RTU requests and answers

The serial and RTU-over-TCP clients work alike, on one request at a time. The request is
pending from the moment its sending starts until its answer has come or the time for it has
ended. That time is `RtuConfig::response_timeout` or `TcpConfig::read_timeout`, and it
counts from the end of sending. With no request pending, `recv` waits without a limit. The
end of an answer comes from its function code, its counts and the request, and the CRC is
checked once at that length, so an answer can arrive in any number of pieces. The answer has
the header that its request was sent with, and `TransportError::FrameDropped` and `NoAnswer`
name that header too. `ModbusClient` uses the transaction number in it to fail or answer the
right request.

| Event | Serial | RTU-over-TCP |
|---|---|---|
| A request whose answer has no known length | `TransportError::Frame`; nothing is sent | The same |
| An answer from another unit | Dropped; the wait goes on | The same |
| No answer in time | `TransportError::NoAnswer`; wait for quiet | `TransportError::NoAnswer`; the connection closes |
| A wrong CRC, no valid length, or an answer that does not fit the request | `TransportError::FrameDropped`; wait for quiet | `TransportError::Frame`; the connection closes |
| Sending stops partway | The error of the request; wait for quiet | The error of the request; the connection closes |
| Bytes with no request pending | Dropped; wait for quiet | The connection closes |
| A new request while another one is pending | It waits | `TransportError::Disconnected`; the connection closes |
| A request that gets no answer | The next one waits for the turnaround time | The next one can go out at once |

`send_with_answer_length` on `SerialSink` and `RtuTcpSink` takes a `LengthRule` for a
custom function or an FC 0x2B type other than 0x0E. `ModbusClient` has no call for these.

A connection that closes does so at once, also while both halves still exist. It stays
closed: `ModbusClient` then returns `ClientError::NotConnected`. If it closed because no
answer came in time, a retry cannot go out, and the caller gets
`ClientError::RetriesExhausted` with the timeout. The client has ended then too, so check
`is_connected()` after this error.

After a fault, wait at least as long as the slowest device takes to answer before you open a
new client. A bridge can pass a late answer from its serial side to the new connection, and
the first request there can take it for its own. The same can happen when a serial port is
opened again.

On serial a request goes out after t3.5 of silence since the last byte sent or received. To
wait for quiet means to wait until the line has been silent for the quiet time. That counts
from the last byte, or from the end of the failed request's response timeout if that is
later, because the real answer can still come until then. The client drops what arrives.

A request waits for the line no longer than the response timeout and the quiet time
together, or than the turnaround time if that is longer. Then it fails with
`TransportError::LineBusy`. Nothing was sent, so this does not make the next request wait
longer, does not retire the session, and is not retried. A request can also fail like this
just before the line is free, if the caller before it gave up while its bytes were still
leaving.

Writing may take the response timeout and the time that the bytes need to leave. After that
it gives `TransportError::Timeout`, and the request counts as sent in part.

Sending returns when the last byte has left. That is worked out as the time of writing plus
one character time for each byte, because asking the driver would block the thread. A USB
adapter may hold the bytes longer than that.

`ModbusClient` reports `NoAnswer` as `ClientError::Timeout`. Its own `ClientConfig::timeout`
limits a whole attempt: the wait for the line, the sending and the answer. If it ends first,
the caller gets its timeout, but the request stays pending in the transport. Set it above
two response timeouts and the quiet time, or a request that follows a fault can time out
before it is sent. For RTU-over-TCP, set `TcpConfig::read_timeout` below it. The defaults are
30 s and 5 s, and `is_connected()` can stay true if the timeout of the client ends first.

RTU has no request number. An answer that comes after the quiet time can still be taken for
the answer to the next request. And if a port returns the client's own bytes, a write whose
answer repeats the request looks answered.

## Protocol core

`rusty_modbus_core`, or `rusty_modbus::protocol`, holds protocol code that does no I/O, for firmware and for the
Tokio crates alike. It never allocates, reads a clock, takes a lock or writes a log.
Its rules are in [ADR 0012](adr/0012-protocol-cores-and-rtu-frame-end.md).

| Module | Contents |
|---|---|
| `time` | `Instant` and `Duration`, both `u64` nanoseconds with saturating arithmetic. |
| `crc` | `crc16`. |
| `mbap` | `find_frame`, `header` and `encode`, on borrowed slices. |
| `rtu` | `check_frame`, `encode` and `encode_in_place`; `request_length` and `response_length`; `Timing` and `character_time`. |
| `rtu::assembler` | `Assembler`, which finds the end of a frame by silence. |
| `server` | `serve`, `accept`, `Request` and `Access`; the trait `Store`; `Registers`, `RegistersMut`, `Bits` and `BitsMut`. |
| `client` | `Request`, `Retries`, `Error` and what else the two clients share. |
| `client::tcp` | `TcpClient`, with a fixed number of places for requests. |
| `client::rtu` | `RtuClient`, for a serial line or RTU over TCP. |

`rtu::response_length` takes the pending request if there is one, and uses it only
for a frame with its unit and function. The request gives the length of the answer to
FC 0x08 sub-function 0x0000, which repeats it. For a custom function, or an FC 0x2B
type other than 0x0E, the caller states a `LengthRule`: a fixed size, or the position
of an 8-bit or 16-bit count. Without the request these answers have no length.
`PendingRequest::check_answer_length` tells before sending whether the answer will have
one, and `expects_answer` whether one is due.

`PendingRequest::check_answer` tells whether an answer from the right unit fits the request,
and returns an `AnswerError` if not. An exception has the function of the request with the
exception bit, and one byte with its code. For any other answer it checks the function, the
count of a read, the fields that a write repeats, the FC 0x08 sub-function and the
FC 0x2B type, and that the codec can decode the rest. An answer that only repeats the
request does not have to decode. Neither does one to a custom function or another FC 0x2B
type. It must have the length that the caller stated, if there is one.

`Assembler` takes each byte with its arrival time. A silence of more than t1.5 and
less than t3.5, or a 257th byte, discards the frame and ignores input until the line
has been silent for t3.5. A frame of 4 to 256 bytes with the right CRC comes out as a
borrowed `Frame`. `next_deadline` says when to call `on_deadline`. Calls return no
error: a byte with a time earlier than the last one counts as arriving at the last, and
a deadline call with nothing due is only counted. `take_counters` returns what happened
since the last call.

When a deadline comes, the host reads its clock, passes in the bytes that are waiting,
and then calls `on_deadline` with that reading.

The caller must supply arrival times that preserve the timing on the wire. The
assembler is not connected to `SerialTransport`, and it cannot recover timing that is
hidden in one read of an operating system. Its tests and fuzz target therefore do not
prove physical interoperability. PDU function semantics remain the codec's
responsibility.

`server::serve` answers one request PDU from a synchronous `Store` and returns a `Reply`,
or `None` if nothing is to be sent. The host says with `Destination` whether the request is
for this device or a broadcast. A store has four required methods, which read and write bits
and registers. A read names its table with `BitTable` or `RegisterTable`. The other methods
are optional and answer 01. Values are views in wire order that have the length of the
request. The core sets the space for an answer to zero first.

An asynchronous host takes the same steps itself. `server::accept` checks the request, and
writes the exception if it refuses it. `Request::next_access` returns each `Access`, and the
host passes the result to `Request::complete`. `Request::answer` writes the answer.
`Access::run` does an access on a synchronous store, for a host that waits for a lock around
it. `server::refuse` writes an exception for a reason of the host, such as busy.

`rusty-modbus-server` runs on this module. Its `AsyncStore` is the asynchronous form of
`Store`. The rules are in [ADR 0013](adr/0013-server-core.md).

`rtu::encode_in_place` writes the unit identifier and the CRC around a PDU that is already in
the frame, so the answer needs no second buffer.

### Client core

`client::tcp::TcpClient` and `client::rtu::RtuClient` decide when a request is sent, which
answer belongs to it, when it has failed, and whether it is sent again.
[ADR 0014](adr/0014-client-core.md) has their rules. `ModbusClient` does not use them yet.

The host calls `submit` with a `Request`, and then `poll_action` until it returns `Idle`. It
does so again after each call that passes something in:

| Call | When |
|---|---|
| `on_sent`, `on_send_failed` | The bytes of `Action::Send` have left, or could not be sent. |
| `on_bytes` | Bytes arrived. It says how many it used, and lends the answer if they held one. |
| `on_frame`, `on_discarded`, `on_activity` | Instead of `on_bytes`, on an RTU line with the timed `Assembler`. |
| `on_deadline` | The time of `next_deadline` has come. |
| `cancel` | The caller has given up. |
| `on_closed` | The connection has ended. |

Each accepted request ends with one `Action::Done`. An `Error` has a `Reason` and the number of
attempts, and `sending_began` tells whether the device can have seen the request.

`TcpClient<N>` has `N` places, up to 65,534, and `RtuClient` has one. A place holds the request
until its result is known, so that the core can send it again. The core repeats no request
unless `Config::retries` allows it. It then repeats a read after a lost or damaged answer or
exception 0x06, and a write only after exception 0x06, with which the device says that it has
not done it. It repeats nothing after an answer that does not fit. `Repeat::Never` forbids
repeats for one request, and `Repeat::AsRead` states that a custom function only reads.

## Rust Client

`rusty_modbus_client::ModbusClient` is async and transport-generic. The default
constructor connects over Modbus/TCP:

```rust
use rusty_modbus::client::{ClientConfig, ModbusClient};
use rusty_modbus::types::UnitId;

let client = ModbusClient::connect("127.0.0.1:502".parse()?, ClientConfig::default()).await?;
let values = client.read_holding_registers(UnitId(1), 0, 10).await?;
client.shutdown().await;
```

The client supports typed methods for the public client function-code surface:

- Coils and discrete inputs: FC 0x01, 0x02, 0x05, 0x0F.
- Registers: FC 0x03, 0x04, 0x06, 0x10, 0x16, 0x17.
- File records and FIFO: FC 0x14, 0x15, 0x18.
- Device identification: FC 0x2B / MEI 0x0E.

Modbus/TCP supports up to 16 concurrent in-flight transactions. RTU transports
force one in-flight request because RTU frames have no transaction ID.
`ClientConfig::timeout` applies to each attempt after semaphore admission.
Waiting for admission is not timed; the bounded logical-request envelope starts
when a permit is acquired. Response and transport timeouts are retried only for
replay-safe reads; typed writes are not replayed because a timeout or send
failure does not prove non-execution. A configured Server Device Busy (`0x06`)
response can retry either request kind. Acknowledge (`0x05`) is returned as
`ClientError::Exception` to report accepted, still-processing work; the
application owns any completion check.

`shutdown().await` atomically seals request admission, lets admitted operations
drain with response and deadline processing still active, and cancels remaining
work at `ClientConfig::shutdown_timeout`. It joins the reader and deadline tasks
before returning. Concurrent calls share one shutdown coordinator. `abort()` is
the synchronous alternative: it seals and cancels immediately without waiting
or requiring a live Tokio runtime. A later `shutdown().await` joins the tasks.
Dropping the final client owner follows the abort path; dropping a non-final
`Arc` handle does not stop shared work.

These lifecycle operations do not guarantee a flush or physical close while the
generic sink remains owned. The client does not call `TransportSink::close`, and cancellation
may happen after some or all request bytes were written. Device Identification
admits one page at a time, so a shutdown between pages rejects the next page.

These surfaces map to the [TCP client](conformance/ledger.md#profile-tcp-client),
[physical RTU client](conformance/ledger.md#profile-physical-rtu-client),
[Modbus/TCP Security](conformance/ledger.md#profile-modbus-security), and
[RTU-over-TCP extension](conformance/ledger.md#profile-rtu-over-tcp-extension)
profiles.

## Rust Server

`rusty_modbus_server::ModbusServer` serves Modbus/TCP. The data is in a store that
implements `AsyncStore`:

```rust
use rusty_modbus::server::{
    AsyncStore, BitTable, Bits, BitsMut, RegisterTable, Registers, RegistersMut,
};
use rusty_modbus::types::ExceptionCode;

/// Holding register 0 is a value that another task writes.
struct Sensor(tokio::sync::watch::Receiver<u16>);

impl AsyncStore for Sensor {
    async fn read_registers(
        &self,
        table: RegisterTable,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        match table {
            RegisterTable::Holding => values.copy_from_table(&[*self.0.borrow()], address),
            RegisterTable::Input => Err(ExceptionCode::IllegalFunction),
        }
    }

    async fn write_registers(&self, _: u16, _: Registers<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    async fn read_bits(&self, _: BitTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    async fn write_bits(&self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }
}
```

Those four methods are required. They cover coils, discrete inputs, holding registers and
input registers, for one value and for many. The optional ones answer 01 unless the store
has them: `mask_write_register` (0x16), `read_write_registers` (0x17),
`read_exception_status` (0x07), `diagnostics` (0x08), `comm_event_counter` (0x0B),
`comm_event_log` (0x0C), `server_id` (0x11), `read_file_record` (0x14),
`write_file_record` (0x15), `read_fifo_queue` (0x18) and `custom_function`.

- The server has checked the request before it calls the store. The store checks whether it
  has the addresses, and a write checks its whole range before it changes anything.
- The views have the length of the request and are in wire order. A read fills in its part
  of the answer directly. What it leaves out is sent as zero.
- 0x16 and 0x17 are one operation each. The server does not build them from reads and
  writes, because another request could run in between.
- Requests of different connections run at the same time, and one that waits holds up only
  its own connection. A synchronous `Store` in `Locked` runs one request at a time.
- A store is trusted code in the same process. A panic ends the connection.

`custom_function` answers function codes that the specification does not define. It gets the
unit id, the function code and the data after it, and writes up to 252 bytes of data. The
server puts the function code in front. The Python bindings, CLI and simulator do not have
this method.

`respond` runs a whole request and by default calls `serve`, which checks it, calls the
methods above and writes the answer. The server calls `respond` for each request, also for
those that the checks refuse and for Read Device Identification. A store that has its own can
hold an answer back, send nothing, or answer with an exception through
`rusty_modbus_core::server::refuse`. If the length that it returns does not fit in an answer,
the client gets 04. A host with a transport of its own calls `respond` too.

### Units

`ModbusServer::start` takes a store, which is then unit 1 and the device itself, or
`Units`:

```rust
use std::sync::Arc;

use rusty_modbus::server::{
    DeviceIdentification, InMemoryStore, ModbusServer, ServerConfig, StoreConfig, Unit, Units,
    UnservedUnit,
};
use rusty_modbus::types::UnitId;

let store = || Arc::new(InMemoryStore::new(StoreConfig::default()));
let mut meter = DeviceIdentification::default();
meter.product_code = String::from("METER");

let units = Units::device(UnitId(1), store())
    .with(UnitId(10), Unit::new(store(), meter))
    .on_unserved(UnservedUnit::PathUnavailable);
let server = ModbusServer::start(ServerConfig::default(), units).await?;
```

- Each unit has its own store and its own answer to Read Device Identification.
- `Units::device` names the unit that is the device itself. It also answers unit ids 0 and
  255, which a client uses for the device that has the address (messaging guide V1.0b,
  §4.4.1.2). `Units::new` names none, and 0 and 255 are then like any other.
- A request to unit 0 is run and answered. It is not a broadcast on TCP and TLS.
- A request for a unit that is not served gets no answer. `on_unserved` can choose
  exception 0A or 0B instead.
- All units have the same type of store. An enum that implements `AsyncStore` can hold
  different ones. It passes on `run` and `respond`, and can leave out the optional methods.

The client in this workspace still sends a write to unit 0 as a broadcast, and does not
expect the answer. The write returns and the connection still works, but the answer makes it
unfit for reuse, so a pool closes it when it comes back. Use unit id 255 to talk to the
device itself.

### Connections

`serve_connection` serves a connection that did not come from the listener, such as one in
memory. It takes the two halves of a transport, which carry Modbus/TCP frames:

- The connection counts against `max_connections` and in `active_connections`. If the limit
  is reached, or the server takes no connections, the call returns a `ConnectionRefused`.
- `stop`, `disconnect_for` and dropping the server end it like the others.
- IP access control does not apply to it. It has only the time limits of its own halves.

`disconnect_for(time)` ends all connections at once and refuses new ones for that time.
Requests that run are dropped and not answered. The listen socket stays open, so no other
process can take the address. The operating system still completes the handshake of a new
TCP connection, so a client's connect succeeds, and the server then closes the connection.
A device that has lost its power or its cable looks different. It closes nothing, and its
clients wait until their own time limits.

### Limits and shutdown

The server crate maps to the [TCP server profile](conformance/ledger.md#profile-tcp-server);
there is no first-party
[physical RTU responder](conformance/ledger.md#profile-physical-rtu-responder), and
TLS primitives do not compose a secured server on their own.

`ServerConfig::validate` runs before bind and rejects a `max_connections` or
`shutdown_timeout` of zero. Each TCP connection processes requests sequentially.

`ModbusServer::stop().await` seals listener and request admission and records
one absolute deadline. Idle connections are signalled to exit and are joined. A
request admitted before the seal may finish and send its answer; a
later frame on that connection is rejected. The supervisor drops the listener
before waiting, returns `ShutdownOutcome::Drained` when all connection tasks
finish, or aborts and joins the remainder before returning
`ShutdownOutcome::Forced`. Concurrent and repeated calls receive the same result
even if an earlier stop future was cancelled.

A connection ends in order when the server stops, when the client has ended its side, after
the read timeout, and after bytes that are not a frame. The client gets the last answer and
then the end of the stream. On TLS it gets the alert `close_notify` before that (RFC 8446,
§6.1).

- On a stop, the server then drops the requests that still arrive, so that they do not reset
  the connection. This and the end together take at most 10 milliseconds, and never more than
  half of the time that is left.
- Otherwise the end takes at most one second, and only if the client does not read. The
  connection counts against `max_connections` until then.
- `disconnect_for`, a stop at its deadline and dropping the server close a connection without
  all this, and so does the server after an answer that it could not send. A TLS client sees
  that as an error.

A sink that you give to `serve_connection` does this in `TransportSink::close`. Without a
`close` of its own, it is only dropped.

`ModbusServer::metrics()` returns an immutable `ServerMetrics` snapshot with
active connections and requests, accepted connections, access-control denials,
connection-limit rejections, and accept errors. After an accept error the server pauses
before the next accept, from 10 milliseconds up to 1 second with each error in a row. Only
accepting waits. Open connections, `serve_connection`, `disconnect_for` and `stop` do not.

Tokio abort is cooperative. A store future or Python callback that does not
yield can delay task termination beyond the configured deadline. Dropping a
server requests a synchronous, non-waiting supervisor abort; it does not provide
graceful completion or an immediate-rebind guarantee.

The built-in `InMemoryStore` is thread-safe and optimized for common paths:

- Coil and discrete-input tables are stored as packed byte-backed bit tables.
- Reads copy from the tables straight into the answer.
- `set_holding_registers` and `set_input_registers` set several registers in one step. Use
  them for a value that has more than one, or a request can read half of it.
- FC 0x16 uses one holding-register write guard. FC 0x17 validates both table ranges
  before writing and encoding the post-write read under one guard.

FC 0x15 validates every subrequest before submitting the first write. It then
calls the backend once per group. Backend failure, cancellation, and concurrent
access do not provide rollback or a transaction spanning those groups.

Custom stores own transaction and cancellation behavior inside `mask_write_register`
and `read_write_registers`. A successful store commit is not rolled back if response encoding or delivery
fails.

## Codec And Framing

The codec is written as a Sans-IO layer over caller-owned byte slices. Decode
paths validate function-specific envelopes and borrow variable-length payloads
from the input buffer. Owned frame responses use `bytes::Bytes` slicing to keep
payload ownership cheap without copying full response bodies.

The current capability and evidence inventory includes validation for:

- FC 0x14/0x15 file-record reference types and byte counts.
- FC 0x18 FIFO response limits.
- FC 0x2B / MEI 0x0E request/response control fields and pagination behavior.
- PDU length, MBAP framing, RTU CRC, and exception response handling.

RTU-over-TCP is a separately labeled project extension, not Modbus/TCP or
physical RTU. `RtuOverTcpCodec::new` takes the direction of the incoming frames,
derives one boundary from the function code and counts, and CRC-checks only there.

It covers FC 0x01-0x07, 0x0B, 0x0C, 0x0F-0x11, 0x14-0x18, the FC 0x08
sub-functions with one data word, FC 0x2B / MEI 0x0E, and every exception
response. The lengths are those of `request_length` and `response_length` in
`rusty_modbus_core::rtu`.

It rejects FC 0x08 Return Query Data, Force Listen Only Mode, unknown diagnostic
sub-functions, custom/reserved functions, exception-marked requests, and non-0x0E
MEI forms rather than guessing. It does not know the pending request, which gives the
length of some of these. `rusty_modbus_frame::rtu::decode_response` takes the request,
and `RtuOverTcpTransport::connect` uses that. Framing uses only length fields;
length-correct semantic errors remain for typed decode and validation. Any
framing error is terminal for that connection, and malformed input at the
256-byte ADU bound errors without waiting for byte 257. See
[ADR 0004](adr/0004-rtu-over-tcp-framing-policy.md) and
[ADR 0012](adr/0012-protocol-cores-and-rtu-frame-end.md).

## Register values

`rusty-modbus-registers`, or `rusty_modbus::registers` with the facade feature
`registers`, turns registers into typed values and back, and groups many points into
few read requests. It has no allocator, no I/O and no dependency on the client. The
names and rules of a point are in [ADR 0011](adr/0011-register-data-names.md).

- `Point::new` checks a `PointFields` and is the only way to make a `Point`, in
  code or through the `serde` feature. A broken rule is a `PointError` that names
  the field. `PointFields::new`, `Scale::new`, `ScaleRegister::new` and
  `Plausible::new` take what is required, and the other fields are set afterwards.
- `Point::decode` takes the point's registers, the contents of its scale register
  and memory for text; the last two are empty for a point without them. It returns
  a `Reading`: `Good`, `Implausible` or `NotAvailable`. `Point::decode_bit` is the
  same for coils and discrete inputs.
- `Point::encode` and `Point::encode_bit` go the other way. Every refused write is
  its own `EncodeError`, and leaves the output unchanged.
- `Point::count` and `Point::scale_register_count` are the numbers of registers to
  read.
- `group_reads` joins the things to read into as few requests as `ReadLimits` allows.
  It takes a slice of pairs, a `Span` and anything of the caller's such as an index,
  and sorts it in place. Each `ReadRequest` has the `Span` to ask for and the part of
  the slice that it covers. A limit of 0 or above the protocol's, and a thing longer
  than the largest request, are a `GroupError` before any request is given. A `Span` has
  no unit id, so group each device on its own.
- `Point::span` and `Point::scale_register_span` say what to read for a point.
  `Span::new` is for anything else.
- `Span::part` cuts the registers or bits of one thing out of the answer to a request.
  It gives `None` for an answer of the wrong length or a thing that is not in it.

`ReadLimits::new` takes the largest gap, which has no default because some devices
refuse a request that touches an address they do not have. `max_registers` and
`max_bits` are the protocol's 125 and 2000 unless set.

An integer type without `scale` gives an exact `Value::Integer`. Floats and scaled
numbers give a `Value::Float`.

## Simulator

`rusty-modbus-sim` serves the units of a `SimConfig` on a `ModbusServer`. The facade does not
have it. Its [README](../crates/rusty-modbus-sim/README.md) has all controls and the JSON form
of the configuration.

- `SimConfig::device` takes the unit that is the device itself, and `with` adds others.
  `UnitConfig::new`, `hvac_controller`, `power_meter`, `vfd_drive` and `generic_io` make units.
- `ModbusSimulator::from_config` and `from_json` check the configuration. A parser error is
  `SimError::ConfigParse` with the line and the column. A rule that is broken is a
  `ConfigError` with its place and a `ConfigProblem`.
- `start` returns the address, and `stop` ends it. The data stays, and the faults are those of
  the configuration again.
- `unit` returns a `SimulatedUnit`, which reads and sets the data. Its clones are the same
  unit. `set_holding_registers` and `set_input_registers` set a value of several registers in
  one step, so that no request reads half of it. `add_fault`, `remove_fault`, `clear_faults`
  and `faults` change how the unit misbehaves, and `restart` restarts it.
- A `Fault` is a silence, a delay, an exception, a word order or a restart. It can have a
  start, an end and a `Trigger`. A change counts from the next request on, without a new
  connection. A restart also loses the answers that a delay still holds back.
- `ModbusSimulator::restart` closes all connections and refuses new ones for a time. The
  simulator keeps its port, so the operating system still accepts a TCP connection in that
  time, and the simulator closes it at once. A client sees that at once, as when the program
  in a device starts again. A device that has lost its power closes nothing. A silence of all
  units is the nearest to that.
- `connect_in_memory` returns the client's end of a new connection as a
  `tokio::io::DuplexStream`, for tests with a paused clock. `MbapCodec` frames it.

The simulator runs the requests of one connection one after the other, so a delay of one unit
holds up the others on that connection. Other connections go on, also with requests to that
unit. A gateway with one serial line would hold up all of them.

## Python Package

The Python bindings live in `crates/rusty-modbus-python` and are excluded from
the Cargo workspace because they build a CPython extension module. The package
name is `rusty_modbus`, requires Python 3.14 or newer, and is validated against
standard CPython 3.14 plus free-threaded 3.14t.

Public Python classes:

| Class | Role |
|---|---|
| `ClientConfig`, `RetryConfig`, `TlsConfig` | Read-only connection configuration objects. |
| `ModbusClient` | Asyncio client. Methods return `Awaitable[...]`. |
| `SyncModbusClient` | Blocking client with the same typed operation surface. |
| `ServerConfig`, `StoreConfig` | Read-only server and store sizing configuration. |
| `ServerMetrics` | Read-only server connection, request, rejection, and accept-error snapshot. |
| `InMemoryStore` | Python-visible in-memory store for local servers. |
| `ModbusServer` | Background Modbus/TCP server wrapper. |
| `DeviceIdentification` | Result object for FC 0x2B / MEI 0x0E reads. |

The Python client exposes coils, registers, mask write, read/write multiple
registers, FIFO, file records, and device identification operations. This list
is not a parity claim; unresolved surface differences are recorded under
[CONF-008](conformance/ledger.md#requirement-conf-008).
Both client classes expose synchronous `abort()` methods. Their context-manager
exits still call graceful `shutdown`; `ClientConfig.shutdown_timeout_secs`
controls that drain and defaults to 10 seconds.

Python `ModbusServer.stop()` blocks without holding the GIL and returns the
literal string `"drained"` or `"forced"`. `ModbusServer.metrics()` returns a
read-only `ServerMetrics` object with the same fields as Rust. Server
`shutdown_timeout_secs` must be finite and positive. Synchronous Python
callbacks are not preempted while they are executing; a callback that does not
return can delay forced shutdown beyond the deadline.

The gateway and simulator are tracked separately under the
[gateway](conformance/ledger.md#profile-gateway) and
[simulator](conformance/ledger.md#profile-simulator) profiles. The simulator refuses a
configuration that asks for something it cannot do.

## Python Server Store Protocols

Python-backed stores are structural protocols in `rusty_modbus.pyi`. They are
typing-only contracts, not runtime classes exported by the extension module; use
them under `typing.TYPE_CHECKING` or in annotations evaluated by a type checker.

`DataStore` requires the four core data-table callbacks:

- `read_coils`, `write_coil`, `write_coils`.
- `read_discrete_inputs`.
- `read_holding_registers`, `write_register`, `write_registers`.
- `read_input_registers`.

Optional protocol extensions document additional callbacks:

| Protocol | Optional callbacks |
|---|---|
| `AtomicCompoundDataStore` | `atomic_mask_write_register`, `atomic_read_write_registers` |
| `FileRecordDataStore` | `read_file_record`, `write_file_record` |
| `FifoDataStore` | `read_fifo_queue` |
| `SerialDiagnosticsDataStore` | `read_exception_status`, `get_comm_event_counter`, `get_comm_event_log`, `diagnostic` |
| `ServerIdentificationDataStore` | `report_server_id` |

Callbacks may raise the Python Modbus exception classes to control the wire
exception code. Unknown Python exceptions map to Server Device Failure, as does a list of
the wrong length. An optional callback that a store does not have gives Illegal Function.
A write of one value calls `write_coil` or `write_register`, also if the request was one
for several values.

A Python server has one unit, `ServerConfig.unit_id`, which is also the device itself and
answers unit ids 0 and 255.
Compound callbacks are invoked once per accepted request and must provide their
own synchronization, transaction, and cancellation policy. The adapter does not
serialize them through a process-wide lock or assume GIL serialization.

## Python Typing Guarantees

The package ships `py.typed` plus `rusty_modbus.pyi`. The local and CI typing
gates are:

- `mypy.stubtest rusty_modbus`.
- `pyright --verifytypes rusty_modbus`.
- `pyright --project typing_tests/pyrightconfig.json`.

The public-contract pyright project verifies:

- Async methods return `Awaitable[...]`.
- Sync methods return concrete values.
- Config and result objects expose read-only properties.
- Byte-like file-record and diagnostics inputs are accepted in type signatures.
- Python store objects satisfy the datastore protocols structurally.

## Release Model

Everyday work lands on `dev`. Release work is a PR from `dev` into `main`; that
PR runs the broader `release.yml` gate across Linux, macOS, and Windows, plus
feature checks, cargo-deny, cargo-audit, and the Python binding compile check.

A `v*` tag on `main` triggers `publish.yml`. The tag must match the workspace
version exactly. The publish workflow then:

1. Validates tag version against `Cargo.toml`.
2. Runs the inter-crate publish-version guard.
3. Publishes crates to crates.io in dependency order.
4. Builds Python source and Linux manylinux wheels for CPython 3.14 and 3.14t.
5. Publishes Python distributions to PyPI through Trusted Publishing.
6. Builds CLI binaries for GitHub Releases.

PyPI Trusted Publishing should be configured for repository
`jscott3201/rusty-modbus`, workflow `.github/workflows/publish.yml`, and
environment `release`.

Do not bump versions as part of ordinary docs, CI, spec, performance, or typing
PRs. Version changes are release decisions.
