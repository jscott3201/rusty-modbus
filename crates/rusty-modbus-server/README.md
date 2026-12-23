# rusty-modbus-server

A Modbus server on TCP and TLS, for Tokio, with your own data behind it

The server implements the [TCP server profile](../../docs/conformance/ledger.md#profile-tcp-server).
A first-party [physical RTU responder](../../docs/conformance/ledger.md#profile-physical-rtu-responder)
is not implemented. The opt-in TLS foundation below does not complete the
[Modbus/TCP Security profile](../../docs/conformance/ledger.md#profile-modbus-security).

## Stores and units

A store holds the data of a unit. It implements `AsyncStore`: four methods read and write
bits and registers, and the others are optional and answer exception 01. The server checks
each request before it calls the store, with the rules of `rusty_modbus_core::server`. A
store writes its values straight into the answer.

- `InMemoryStore` keeps the four tables, file records and FIFO queues in memory.
- `Locked` puts one lock around a synchronous `Store`, such as one that also runs in
  firmware. Its requests then run one at a time, also those of different connections.

`ModbusServer::start` takes a store, which is then unit 1 and the device itself. For more
units it takes `Units`, where each unit has its store and its device identification:

```rust
use std::sync::Arc;

use rusty_modbus_server::{
    DeviceIdentification, InMemoryStore, ModbusServer, ServerConfig, StoreConfig, Unit, Units,
    UnservedUnit,
};
use rusty_modbus_types::UnitId;

let store = || Arc::new(InMemoryStore::new(StoreConfig::default()));
let mut meter = DeviceIdentification::default();
meter.product_code = String::from("METER");

let units = Units::device(UnitId(1), store())
    .with(UnitId(10), Unit::new(store(), meter))
    .on_unserved(UnservedUnit::TargetFailedToRespond);
let server = ModbusServer::start(ServerConfig::default(), units).await?;
```

| Unit id of a request | What the server does |
|---|---|
| One that it serves | Runs and answers it |
| 0 or 255, if a unit is the device itself | That unit runs and answers it |
| Any other | Nothing, or exception 0A or 0B if `on_unserved` says so |

`Units::device` names the device itself, and `Units::new` starts without one. Unit 0 is not
a broadcast on TCP and TLS. All units of a server have the same type of store. An enum that
implements `AsyncStore` can hold different ones.

A connection runs one request at a time. `ServerConfig::validate` rejects a connection
limit or shutdown timeout of zero before bind.

A Rust store can also answer function codes that the specification does not define, with
`AsyncStore::custom_function`. It gets the unit id, the function code and the data, and
writes the data of the answer. This is not in the Python bindings, the CLI or the
simulator. A store is trusted code in the same process. A panic in it ends the connection.

`AsyncStore::respond` runs a whole request. The server calls it for each one, also for those
that the checks refuse and for Read Device Identification, which reach no other method. By
default it calls `serve`. A store that has its own can hold an answer back, send nothing, or
answer with an exception. A store that passes requests on to another one has to pass on
`respond` as well as `run`.

`ModbusServer::serve_connection` serves a connection that did not come from the listener,
such as one in memory, on a `TransportSink` and a `TransportStream`. It counts against
`max_connections`, and ends like the others. `ModbusServer::disconnect_for` ends all
connections at once, without a drain, and refuses new ones for a time. The listen socket
stays open, so no other process can take the address. A client can therefore still connect
in that time, and the server closes the connection at once. A device that has lost its power
looks different: it closes nothing, and its clients wait until their own time limits.

`InMemoryStore::set_holding_registers` and `set_input_registers` set several registers in one
step. Use them for a value that has more than one, or a request can read half of it.

`ModbusServer::stop` seals listener and request admission, drops the listener,
and lets admitted requests finish until `ServerConfig::shutdown_timeout`. It
returns `ShutdownOutcome::Drained` when all connection tasks finish or
`ShutdownOutcome::Forced` after aborting and joining the remainder. Concurrent
callers share one deadline and outcome. `ModbusServer::metrics` returns active
connection/request counts plus cumulative listener rejection and error counts.

A connection ends in order when the server stops, when the client has ended its side, after
the read timeout, and after bytes that are not a frame: the client gets the last answer and
then the end of the stream. A client that does not read can hold this up for 10 milliseconds on a stop, and otherwise for
one second. `disconnect_for`, a stop at its deadline and dropping the server close it without
that.

Tokio task abort is cooperative. A store future that does not yield can
delay forced shutdown beyond the deadline. Dropping `ModbusServer` is a
synchronous abort request; it does not wait for graceful completion or guarantee
that the listen address can be rebound immediately.

## Opt-in identity-only TLS foundation

Enable this crate's `tls` feature and use `TlsModbusServer<S>` with
`TlsModbusServerConfig::new(rusty_modbus_tls::TlsServerConfig { ... })`.
Certificate/key/CA configuration is explicit. The constructor defaults to
`0.0.0.0:802`, connection limit 64, handshake limit 16, handshake timeout 5s,
shutdown timeout 10s, read/write timeouts 30s, and `TCP_NODELAY=true`. Its units
follow the same rules as those of `ModbusServer`.

**Every peer authenticated by the configured client CA has access to the
data of every unit. There is no per-request role authorization.** Startup
rejects `require_client_cert=false` and **any** `authz_callback=Some`, even an
allow-all callback, before certificate loading/bind. It never silently ignores
an authorization policy. Missing/unparseable role metadata does not deny a
trusted peer under this identity-only profile; the legacy role extractor is not
a strict malformed-role validator.

`TlsServerStartError` retains typed configuration, TLS-material and transport
errors. `IdentityTlsConfigError` identifies unsupported profiles, zero limits/
configured timeouts, and capacities above `tokio::sync::Semaphore::MAX_PERMITS`.
Read/write `None` is permitted; handshake/shutdown timeouts must remain nonzero.
The effective connection limit is
`min(config.max_connections, config.tls.max_connections)` and counts **all**
admitted TCP sockets, including handshakes and authenticated sessions. The
handshake cap is `min(config.max_handshakes, effective_connection_limit)`;
excess handshakes are rejected without a waiting task queue. ACL and nodelay
setup happen before TLS. The existing TLS 1.3/512-byte fragment builder is reused.

The same sequential request runner handles standard and custom PDUs, unit ids,
exceptions and PDU bounds. The configuration has no outbound-connect, keepalive or
secondary-port knobs that would be accepted but ignored.

`start`, `local_addr`, `units`, `metrics` and `stop -> ShutdownOutcome` mirror the
TCP server's ownership model. Stop seals admission, cancels pending handshakes,
drains admitted requests against the single shared absolute shutdown deadline,
then aborts/joins unfinished yielding tasks. Cancelling a stop caller does not
cancel that coordinator. A session that ends in order ends with the TLS alert
`close_notify`. Drop is nonwaiting cancellation, not graceful shutdown
or guaranteed immediate rebind. Non-yielding store futures retain Tokio's abort
limitations.

`TlsServerMetrics.server` contains the existing snapshot: accepted/active
connections are TCP admission counts, **not authenticated-client counts**.
Separate counters expose active handshakes/sessions, handshake starts/successes/
failures/timeouts/cancellations and handshake-cap rejections. Snapshots are
nontransactional. Low-level TLS listener behavior, including its callback and
limit non-enforcement, is unchanged. This Rust-only foundation adds no Python,
CLI, simulator or gateway serving API, no pipelining, and no full role-authorized
Security-profile claim. See [ADR 0010](../../docs/adr/0010-identity-only-tls-server.md)
and [API details](../../docs/api.md#identity-only-tls-server).

- 📖 [API documentation](https://docs.rs/rusty-modbus-server)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
