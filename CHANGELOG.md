# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0]

The client and the server now run on `rusty-modbus-core`, a protocol core without I/O that also
works in firmware. There is one `ModbusClient` for every kind of connection, a client that can only
read, typed values and grouped reads in `rusty-modbus-registers`, a server for several units, and a
simulator whose units misbehave on demand. Most programs need changes: read the lines marked
**Breaking** under "Changed" and "Removed".

### Added

- Added `rusty-modbus-registers`, a `no_std` crate without an allocator that
  decodes and encodes typed values: integers and floats of 16 to 64 bits, text and
  bits, in every word and byte order, with masks, scaling, plausible ranges and
  "not available" markers. The facade has it as `rusty_modbus::registers` behind
  the new `registers` feature, which `full` includes.
- `rusty-modbus-registers` also groups points into read requests. `group_reads`
  joins neighbours in each table up to a largest request and a largest gap that the
  caller sets, and never splits a value. `Span::part` finds a point's registers or bits
  in the answer.
- Added a `serde` feature to the facade. It turns on `serde` for `types` and, if
  enabled, for `registers`, and is not part of `full`.
- Added the `rusty-modbus-core` crate, which the facade re-exports as
  `rusty_modbus::protocol`. It holds the MBAP and RTU framing, CRC-16, the RTU timers
  and the timed RTU assembler as `no_std` code that does no I/O and never allocates.
  The Tokio codecs are built on it.
- `rusty_modbus_core::rtu::response_length` finds the length of a response, and
  takes the pending request for the responses that have no length of their own: FC
  0x08 sub-function 0x0000, custom functions, and FC 0x2B types other than 0x0E.
  `PendingRequest::check_answer_length` tells before sending whether it will.
- `rusty_modbus_core::rtu::PendingRequest::check_answer` tells whether an answer fits its
  request, and returns an `AnswerError` if not.
- The module `rusty_modbus_core::server` answers requests without I/O or allocation, for
  firmware and simple hosts. `serve` takes a request PDU and a `Store` with your data. An
  asynchronous host uses `accept` and `Request`, and `Access::run` if its store is a
  synchronous one behind a lock. `rusty-modbus-server` runs on it.
- `rusty_modbus_server::Units` holds several units behind one address, for TCP and TLS.
  Each `Unit` has its store and its device identification. One of them can be the device
  itself, which also answers unit ids 0 and 255. `UnservedUnit` chooses what a request for
  any other unit gets: no answer, exception 0A or exception 0B.
- `rusty_modbus_server::Locked` makes a store for the server of a synchronous
  `rusty_modbus_core::server::Store`. Requests then run one at a time.
- `rusty_modbus_server::serve` runs one request on a store. `AsyncStore::respond` calls it,
  and the server calls that for each request, also for those that never reach the other
  methods. A store that has its own can delay or leave out an answer. A host with a transport
  of its own calls `respond` too.
- `ModbusServer::serve_connection` serves a connection that did not come from the listener,
  such as one in memory.
- `ModbusServer::disconnect_for` ends all connections at once, without a drain, and refuses
  new ones for a time. The server keeps its port.
- `InMemoryStore::holding_register` and `InMemoryStore::coil` read one value.
- `InMemoryStore::set_holding_registers` and `InMemoryStore::set_input_registers` set several
  registers in one step, so that no request reads half of a value. `StoreError` has the new
  variant `RangeOutOfRange` for them. `SimulatedUnit` has both methods too.
- The simulator serves several units, and each can misbehave: no answer, a late one, an
  exception, another word order of its values, or a restart. A test changes this while the
  simulator runs, with `SimulatedUnit::add_fault` and `remove_fault`, and a configuration
  file says when it begins and ends. Silence, delays and exceptions can be for some requests
  only.
- `ModbusSimulator::restart` restarts the whole simulated device: all connections close, and
  the device comes back on the same port.
- `ModbusSimulator::connect_in_memory` opens a connection without a socket, for tests that
  pause the Tokio clock.
- `rusty_modbus_core::rtu::encode_in_place` finishes an RTU frame around a PDU that is
  already in it.
- `rusty_modbus_core::client` decides when a request is sent, which answer belongs to it,
  when it has failed and whether it is sent again, for Modbus/TCP, serial lines and RTU over
  TCP. It does no I/O, and its memory is fixed. `ModbusClient` runs on it.
- `RtuConfig::with_quiet_time` sets how long a serial line must be silent after a fault
  before the next request, 200 ms by default. `RtuConfig::with_turnaround_time` sets how
  long the next request waits after a request that gets no answer, 100 ms by default.
- `rusty_modbus_core::rtu::Timing` also computes t1.5 and t3.5 for characters of 10
  bits, such as 8N1.
- `ModbusClient::request` sends a request PDU of your own and returns the PDU of the answer,
  for custom functions and for programs that pass requests on.
- `RequestOptions` has settings for single requests: the time for the answer, whether the
  request may be sent again, the length of the answer to a custom function on RTU, and
  whether to accept unused bits that are set. `ModbusClient::with` returns a handle to the
  same connection whose requests have them.
- `ClientError::sending_began` tells whether sending a request that failed had begun. If it had,
  the result of a write is unknown.
- New settings of `ClientConfig`: `turn_timeout` and `send_timeout` for the time limits before
  the answer, `pause` between two requests, `strict` to close a Modbus/TCP connection after a
  lost or wrong answer, and `unit_zero` to use unit 0 as the device itself.
- `ModbusClient` is `Clone`. A clone uses the same connection.
- `rusty_modbus_tcp::OverTcp` is for streams on top of TCP. `TlsTransport::connect_stream`
  returns a `Box<dyn OverTcp>`, and the client finds the socket below it.
- `rusty_modbus_core::client::Request::is_read` tells whether a request counts as a read.
- `ReadOnlyClient` is a client that has only the reads, for programs that must not change a
  device. A write through it does not compile.
- `TlsTransport::connect_stream` and `TcpTransport::connect_stream` return a plain stream, and
  `TcpTransport::split` and `unsplit` turn one into two halves and back.
- `ModbusClient::from_serial_port` runs a serial client on any byte stream, such as a pipe in a
  test.
- `rusty_modbus_frame::rtu::decode_response` takes one response off a buffer, with the
  pending request.
- `TransportSink::close` tells the peer that nothing more comes. `TcpSink` ends the stream,
  and `TlsSink` sends the alert `close_notify` before that. A sink of your own goes on to work
  without it, and then does nothing.

### Changed

- **Breaking:** `ModbusClient` is one type for Modbus/TCP, TLS, serial lines and RTU over TCP,
  without a type parameter. It runs on `rusty_modbus_core::client`. To change your code:

  | Up to 0.2 | Now |
  |---|---|
  | `ModbusClient<S>`, `Arc<ModbusClient>` | `ModbusClient`, which is a handle |
  | `TlsTransport::connect` and `ModbusClient::from_transport` | `TlsTransport::connect_stream` and `ModbusClient::from_stream` |
  | `SerialTransport::open` and `ModbusClient::from_rtu_transport` | `SerialTransport::open` and `ModbusClient::from_serial_port` |
  | `RtuOverTcpTransport::connect` and `ModbusClient::from_rtu_transport` | `ModbusClient::connect_rtu_over_tcp`, or `from_rtu_stream` |
  | a sink and a stream of your own | a stream that is `AsyncRead` and `AsyncWrite` |

  The two halves of the RTU transports are gone, with `SerialSink`, `SerialRecvStream`,
  `RtuTcpSink`, `RtuTcpRecvStream` and `RtuOverTcpTransport`. `rusty-modbus-rtu` has the
  settings of a line and opens ports, and `RtuOverTcpCodec` is only in `rusty-modbus-frame`. In
  the facade, `rtu` now also turns on the client.
- **Breaking:** `ClientConfig` has more fields. End a literal that names all of the old ones with
  `..ClientConfig::default()`.
- **Breaking:** `RtuError` has only the variant `SerialPort`, is `#[non_exhaustive]`, and does not
  convert into a `TransportError` any more.
- **Breaking:** `StoreError` has the variant `RangeOutOfRange`, so a match on all of its variants
  needs one more arm.
- **Breaking:** the errors of `ModbusClient` have new names, and `ClientError` is
  `#[non_exhaustive]`:

  | Up to 0.2 | Now |
  |---|---|
  | `Transport`, from `connect` | `Connect` |
  | `Transport`, from a request | `SendFailed` or `Closed`; `Timeout` if sending took too long |
  | `ShuttingDown` | `ShuttingDown { sending_began }` |
  | `UnexpectedResponse`, `UnexpectedResponseUnitId`, `UnexpectedResponseEcho`, `UnexpectedResponseLength`, `UnexpectedResponsePadding`, `UnexpectedFileRecordSubResponseCount`, `ShortResponse`, `Codec` | `BadAnswer`, with a `Reason` that has the expected and the received value |
  | `TransactionConflict` | Gone: a number that is in use is skipped |
  | – | `NotSent`: the request waited too long for its turn |
  | – | `Refused`: the client cannot send this request |

- **Breaking:** with `max_retries: 0`, a request fails with the plain error and not with
  `RetriesExhausted`. `attempts` in that error counts the attempts that were sent.
- **Breaking:** in Python, a read without an answer gives `TimeoutError` and not `RetryError` if
  retries are off, and `ModbusExceptionError` after exception 0x06. A request that waited too long
  for its turn, and was not sent, also gives `TimeoutError`.
- **Breaking:** `RetryConfig::retryable_exceptions` and `is_retryable` are gone. A request is sent
  again after exception 0x06 (Server Device Busy) and after no other one.
- **Breaking:** a send that fails or takes too long closes the connection. The client used to go
  on, and could hand over a write after it had reported a timeout for it. A read is no longer sent
  again after that. A serial line stays open, and the next request waits for the quiet time.
- **Breaking:** `ClientConfig::timeout` now counts from the end of sending, and only for the
  answer. The turn of a request and its sending have limits of their own, `turn_timeout` and
  `send_timeout`, so a call can take longer than before. Each is as long as `timeout` if you do not
  set it. A request that waits too long for its turn fails as `NotSent`.
- If a caller gives a request up while its frame is being sent, the rest of the frame still goes
  out. It used to go out with the next request, or never.
- An answer counts if it came before its deadline, also if the client is late to look at it, and
  if it came before the end of sending.
- A read on a serial line is sent again after a wrong CRC.
- `write_file_record` can go to unit 0.
- Answers to Read File Record, Write File Record and Read Device Identification are checked more
  strictly on Modbus/TCP. An example is a group of Read File Record with another number of
  registers than it was asked for.
- **Breaking:** `SessionRetirementReason` has no `ShutdownIncomplete`, `ResponseExpired` and
  `ResponseChannelClosed` any more. The client cannot get into these states.
- **Breaking:** `inspect_idle_tcp` borrows a `TcpStream` that nobody uses, and returns only the
  observation. `TcpIdleObservation` has no `MismatchedHalves`.
- **Breaking:** the pool: `into_retiring_client` returns a `ModbusClient`, and
  `PooledClientSession::client` a reference to one. The wrappers for a sink and a stream are gone.
  A clone of a client from a session ends with the session. A connection counts against the
  capacity until it closes, and no longer until the last handle of its client is dropped.
- **Breaking:** the server runs on `rusty_modbus_core::server`, and a store implements
  `AsyncStore` in place of `DataStore`. The values are views in wire order, which have the
  length of the request, so a store returns no count. What it leaves out is sent as zero.
  To change a store:

  | `DataStore` | `AsyncStore` |
  |---|---|
  | `read_coils`, `read_discrete_inputs`, and their `_packed` forms | `read_bits`, which gets the table |
  | `read_holding_registers`, `read_input_registers`, and their `_be` forms | `read_registers`, which gets the table |
  | `write_coil`, `write_coils`, `write_coils_packed` | `write_bits` |
  | `write_register`, `write_registers`, `write_registers_be` | `write_registers` |
  | `atomic_mask_write_register` | `mask_write_register` |
  | `atomic_read_write_registers_be` | `read_write_registers` |
  | `read_file_record`, `write_file_record`, and their `_be` forms | `read_file_record`, `write_file_record` |
  | `read_fifo_queue`, `read_fifo_queue_be` | `read_fifo_queue`, which returns the length of the queue |
  | `diagnostic`, `append_diagnostic_response` | `diagnostics` |
  | `report_server_id`, `append_server_id` | `server_id` |
  | `get_comm_event_counter` | `comm_event_counter`, which returns a `CommEventCounter` |
  | `get_comm_event_log`, `append_comm_event_log` | `comm_event_log`, which writes the events into a buffer and returns their number |
  | `handle_custom_function` | `custom_function`, which gets the unit id as a `u8` |

  `handler::process_request` is now `serve`, and `CommEventLogMeta` is gone. The methods of
  a Python store keep their names.
- **Breaking:** `ModbusServer::start` and `TlsModbusServer::start` take a store or `Units`.
  `unit_id` and `device_id` are gone from `ServerConfig` and `TlsModbusServerConfig`. Pass
  `Units::device(unit_id, Unit::new(store, device_id))`. `store()` of a server is now
  `units()`. `ServerConfigError` is `#[non_exhaustive]`, and a server without a unit does
  not start.
- **Breaking:** a server on TCP or TLS runs and answers a request to unit 0. It used to
  drop a read, and to run a write without an answer. `ModbusClient` still sends a write to
  unit 0 as a broadcast. It drops the answer, also a late one, and a pool can use the
  connection again. To talk to the device itself, use unit id 255, or `UnitZero::Device` in
  `ClientConfig`.
- A request on Modbus/TCP that gets no answer has transaction number 0, and no other request
  has it. These are broadcasts and FC 0x08 with sub-function 0x0004. If a device answers one of
  them after all, that answer cannot be taken for the one to another request.
- `ModbusClient::shutdown` and `abort` close the connection, and `shutdown` does so also if its
  future is dropped. The connection used to stay open until the last handle was dropped.
- **Breaking:** some requests get another answer from a server:
  - an unknown type under FC 0x2B gets 01 and no longer 03;
  - FC 0x08 with another sub-function than 0x0000 gets 03 unless it has exactly two bytes
    of data. An answer of the store with another length is 04;
  - FC 0x08 sub-function 0x0000 gets its data back also if the store returns 01 for it;
  - FC 0x18 gets 01 and no longer 02 from a store without FIFO queues, also in Python;
  - one group of FC 0x14 can have 124 registers, which was 122. A request for more gets 03,
    before the store is asked for any of it.
- A Python store gets a write of one value through `write_coil` or `write_register`, also
  if the request was FC 0x0F or 0x10.
- A server allocates nothing to answer a read of registers from `InMemoryStore`.
- **Breaking:** the simulator reads JSON in place of YAML, and its configuration is a list of
  units:
  - `ModbusSimulator::from_yaml` is now `from_json`, and a parser error is a text in
    `SimError::ConfigParse`. Old files are not read.
  - `registers`, `faults` and the fields of `device` moved into the unit. `device.unit_id` is
    now `id`, and has no default any more. `listen_addr` is at the top.
  - `device` is now the id of the unit that also answers ids 0 and 255. Without it these are
    unknown ids, which get no answer by default. The old simulator always took them: it answered
    255, and ran a write to 0 without an answer.
  - `hvac_controller`, `power_meter`, `vfd_drive` and `generic_io` take a unit id and return
    a `UnitConfig`. `SimConfig::device` makes a configuration of it.
  - `SimError::Config` has a `ConfigError` with the place and the problem, and `SimError` is
    `#[non_exhaustive]`.
  - `set_holding_register` and the like moved to `SimulatedUnit`, which `unit(id)` returns.
    `unit_id()` is gone.
  - `FaultConfig`, `FaultType` and `FaultTrigger` are gone. The fault types `corrupt` and
    `timeout` and the field `probability` never had an effect.
  - The program writes `units=<id>[,<id>...]` in its line `RUSTY_MODBUS_SIM_READY`, in place
    of `unit_id=<id>`.
- **Breaking:** the `serde` names of `DataTable` are now `coil`, `discrete_input`,
  `input_register` and `holding_register`, to match the saved form of a point. The
  old spellings, such as `HoldingRegister`, are no longer read.
- **Breaking:** the RTU-over-TCP mode that took the first length with a matching CRC
  is removed. It could cut a response short when its first bytes looked like a
  frame. The length now always comes from the function code and counts.
  `RtuOverTcpFramingPolicy`, `ConfiguredRtuOverTcpCodec`,
  `RtuOverTcpCodec::with_policy`, `RtuOverTcpTransport::connect_with_framing_policy`,
  `RouteEntry::rtu_over_tcp_framing_policy` and
  `RouteEntry::with_rtu_over_tcp_framing_policy` are gone.
  `RtuOverTcpCodec::new` takes the direction of the incoming frames, and the codec
  has no `Default`.
- **Breaking:** an RTU client sends no request whose answer has no known length. The error is
  `ClientError::Refused`. These are:
  - custom, reserved and unknown functions, such as 0x09, unless the caller states the length;
  - FC 0x2B types other than 0x0E, unless the caller states the length;
  - FC 0x08 sub-functions other than 0x0000 to 0x0004, 0x000A to 0x0012 and 0x0014, always.

  This also applies to the gateway, which has no setting for such a length yet. It
  answers these requests with Gateway Path Unavailable and does not forward them.
- **Breaking:** `RtuOverTcpCodec` refuses the same frames, in both directions, as it did in
  the strict mode. It does not know the pending request, so it also refuses FC 0x08
  sub-functions 0x0000, Return Query Data, and 0x0004. A server built on it cannot take
  these requests.
- **Breaking:** `crc16` moved from `rusty_modbus_frame` to `rusty_modbus_core::crc`.
  `verify_crc` is gone. `rusty_modbus_core::rtu::check_frame` checks the CRC and the size of a
  frame.
- **Breaking:** the RTU assembler moved from `rusty_modbus_rtu` to
  `rusty_modbus_core::rtu::assembler`, and its names lost their prefixes. Its calls
  return no error: a time earlier than the last one counts as the last.
  `on_byte` replaces `observe_byte`, `on_deadline(now)` replaces the deadline tokens, and
  frames are borrowed. `take_counters` replaces `diagnostics`; it returns `u32` values and
  resets them. The timing comes from `ResolvedRtuConfig::timing`. `candidate_len()` and
  `timing()` are gone.
- **Breaking:** `SerialTransport::open` takes a validated configuration, and is the only
  way to open a port. `RtuConfig::new` needs the baud rate, the character format and the
  response timeout. None has a default: 9600 baud with 8N1 is no longer assumed. The
  formats are 8E1, 8O1, 8N2 and 8N1. `StrictRtuConfig` is now `RtuConfig`. The old
  `RtuConfig`, `open_strict`, `DataBits`, `ResolvedRtuConfig::data_bits` and
  `RtuConfigError::InvalidSerialFormat` are gone.
- **Breaking:** the timers for 8N1 follow its 10 bits per character. The old `RtuConfig`
  counted 11.
- **Breaking:** an RTU client works on one request at a time until its answer has come or the
  time for it has ended, also when its caller has given up. The next one waits for that on
  serial, and closes the connection on RTU-over-TCP.
- **Breaking:** `RtuConfig::response_timeout` now limits the time for an answer on a serial
  line, from the end of sending. It used to limit one call to `recv`, and `ModbusClient` ignored
  it. On RTU-over-TCP, `ClientConfig::timeout` is that limit.
- **Breaking:** an RTU-over-TCP connection closes when no answer comes in time, or when an
  answer does not fit its request. Later requests fail as not connected.
- If an attempt timed out and the next one finds the connection closed, `ModbusClient`
  returns `ClientError::RetriesExhausted` with the timeout. It used to return
  `NotConnected` or `TransportError::Disconnected`, as for a fault of the network. The client
  has ended then, so code that opens a new one has to check `is_connected()` after this error.
  In Python the exception is `RetryError` and no longer `ConnectionError`.
- **Breaking:** an RTU client refuses an answer that does not fit its request: another
  function, count, sub-function or type, or other fields in the echo of a write. The gateway
  used to pass such an answer on, and now refuses it too. An example is a read that is answered
  with more registers than it asked for, as some devices with 32-bit registers do.
  `ModbusClient` refused that already.
- **Breaking:** `TransportError`, `FrameError`, `RtuConfigError` and `RtuSerialFormat` are
  `#[non_exhaustive]`, so a match on them needs a wildcard arm.
- **Breaking:** `RtuUnitIdRole` and `RtuUnitIdError` are gone. A client takes answers only from
  the unit that it asked, and `ClientError::Refused` names a unit that a serial line does not
  have.
- Sending on a serial port ends when the last byte has left, as worked out from the baud
  rate and the character format. It used to flush the port, which blocked the thread on
  Unix and did nothing on Windows. A USB adapter may hold the bytes longer than that.
- **Breaking:** `FrameError::IndeterminateRtuOverTcpFrameLength` and
  `FrameError::InvalidRtuOverTcpFrameLength` are now `IndeterminateRtuFrameLength` and
  `InvalidRtuFrameLength`, because `rtu::decode_response` returns them too.
- An RTU-over-TCP response with the exception bit set is always read as 5 bytes, also
  when its function is a custom one. The strict mode refused those.
- An RTU-over-TCP connection also closes when bytes arrive with no request pending, or
  when a request was sent only in part.
- The gateway waits until its timeout when another unit answers. It used to report
  Gateway Target Device Failed To Respond at once.

### Fixed

- A serial client finds the end of an answer by its expected length. An answer that
  arrived in pieces used to end the client.
- A bad frame on serial, with a wrong CRC or without a valid length, fails only its
  request, with `ClientError::BadAnswer`. It used to end the client.
- A serial client passes over answers from units 0 and 248 to 255, as from any other unit
  that it did not ask. They used to end the client.
- A serial client drops bytes that arrive when no request is pending. Before a request it
  waits until the line has been silent for t3.5 since the last byte sent or received. It
  used to count only from the last byte sent.
- An RTU client no longer returns a late answer as the result of the next request. After a
  timeout, a bad frame or another fault, a serial client sends nothing until the line has
  been silent for the quiet time, and RTU-over-TCP closes the connection. RTU has no request
  number, so an answer that comes after the quiet time can still be taken for the next one.
  So can one that reaches a new connection, or a serial port that was opened again.
- After a broadcast, a serial client gives the devices the turnaround time before the next
  request.
- A request that was admitted, but not yet sent, when `abort()` ran or the time limit of
  `shutdown()` ended could wait for ever. It now ends with `ClientError::ShuttingDown`.
- A request that was reported as failed is never handed to the connection afterwards. Its
  result is still unknown if sending had begun: a write may have been carried out.
- A write without an answer no longer leaves this machine after its connection was closed. The
  operating system used to go on sending what it had taken over. A client on TCP, TLS or RTU over
  TCP now resets a connection on which a write has no answer. All others end in order.
- `ModbusClient::shutdown` ends the stream in order before it closes the connection, so a TLS
  server gets `close_notify`. It used to see a connection that somebody had cut off.
- `TlsClientConfig::connect_timeout` also limits the TLS handshake. A connect to a peer that
  accepted the connection and then said nothing used to wait for ever.
- `SyncModbusClient.connect_tls` in Python works. It always ended with a panic.
- `modbus shell` no longer sends a write again after a lost connection if its sending had
  begun, because the device may have carried it out. The shell says so, reconnects, and leaves
  the write to the user. It still repeats a read, and a write that was not sent.
- A server that stops no longer resets a connection because of requests that have arrived
  but will not run. It ends its own side, drops them for up to 10 ms, and then closes the
  connection, so the client gets the last answer and then the end of the connection. A
  request that arrives after that can still cause a reset.
- `TlsModbusServer` sends `close_notify` when it stops, when the client has ended its side,
  after the read timeout, and after bytes that are not a frame. The client used to get an error
  in place of a normal end, and could not tell it from a connection that somebody had cut off.
- `rusty-modbus-frame` compiles without its default features. The examples of the facade
  name the features that they need, so `cargo test -p rusty-modbus` works.

### Removed

- **Breaking:** the owned response types of `rusty-modbus-frame` (`OwnedResponsePdu` and the
  module `owned`) are gone. `rusty_modbus_codec::decode_response` reads a response out of a
  `Bytes` without a copy, and `Bytes::slice_ref` keeps a part of it for longer. The function
  code is the first byte of the PDU, and the field `input_status` of discrete inputs is
  `coil_status` there. `ModbusClient::read_file_record` and `write_file_record` now return
  the data of the answer as `Bytes`, which was the field `data`; its length was `byte_count`.
  `read_device_identification` returns `rusty_modbus_client::DeviceIdentification`, with the
  same three fields as `OwnedDeviceIdentification`.
- **Breaking:** `max_transactions` is gone from the `ServerConfig` of Rust and Python, with
  `ServerConfigError::ZeroMaxTransactions`, and so is `--max-transactions` of
  `modbus server`. It never had an effect: a connection runs one request at a time. In
  Python, `shutdown_timeout_secs` is now keyword-only, so code that passes four arguments
  by position gets a `TypeError` and not another timeout.
- `rusty-modbus-tls` no longer depends on `webpki-roots`, which it never used. It
  still trusts only the CA certificates that it is given.
- **Breaking:** the `std` features of `rusty-modbus-types`, `rusty-modbus-codec` and
  `rusty-modbus-frame`. Their errors now always implement `core::error::Error`, which is
  the same trait as `std::error::Error`. Take `std` out of your feature list.

## [0.2.0]

### Added

- Added opt-in Rust `TlsModbusServer`: bounded sequential identity-only mTLS
  serving, handshake limits/timeouts and owned shutdown. All trusted peers have
  datastore access; disabled mTLS and authorization callbacks are rejected at
  startup. This is not role authorization or full Security-profile completion.
  Facade `server` + `tls` enables it without changing default features.
- Added synchronous, idempotent `ModbusClient::abort()` for immediate
  cancellation without a live Tokio runtime. The Python async and sync clients
  expose the same method, and Python `ClientConfig` now exposes the Rust client
  shutdown timeout as `shutdown_timeout_secs`.
- Added immutable server metrics and `ShutdownOutcome::{Drained, Forced}`.
  Python exposes the same counters through a read-only `ServerMetrics` class and
  returns a typed `"drained" | "forced"` result from `ModbusServer.stop()`.
- Added `modbus server --shutdown-timeout-secs`; the CLI reports the shutdown
  outcome and connection, request, admission-rejection, and accept-error counters.
- Added defaulted atomic FC 0x16/0x17 `DataStore` hooks and matching optional
  Python store callbacks. Existing custom stores still compile and return Illegal
  Function for these operations until they implement the new capability.
- Added a bounded Rust `DataStore::handle_custom_function` hook for non-standard
  function codes. Existing stores keep the Illegal Function default; the hook is
  not exposed through Python, the CLI, or the simulator.
- Added the `rusty-modbus-sim <CONFIG>` executable. It reports the actual bound
  address and Unit Identifier on stdout, serves until SIGINT/SIGTERM on Unix or
  Ctrl-C elsewhere, and waits for the existing bounded server stop path.
- Added an explicit framing policy for RTU-over-TCP, `RtuOverTcpFramingPolicy`.
  The default keeps the previous CRC scan. `FunctionAwareStrict` works out where
  a frame ends from its function code.
- Added pooled client sessions. `into_reusable_client` returns a connection to
  the pool only after a clean shutdown with no request in doubt, and
  `into_retiring_client` always closes it.
  `ModbusClient::session_reuse_verdict()` reports the verdict.
- Added `ConnectionPool::get_with_acquisition_timeout`, which waits a bounded
  time for capacity. `get` still fails at once when the pool is full.
- Added `PooledConnection::invalidate` and `LeaseInvalidationReason`, so a caller
  can retire a connection it no longer trusts.
- Added `ConnectionPool::metrics()` and `ConnectionPool::shutdown_and_wait()`.
- Added two pool options for priority devices, both off by default:
  `PoolConfig::priority_replenishment` keeps one idle connection ready, and
  `PriorityDevice::probe` checks idle connections with an FC01 to FC04 read.

### Changed

- Added `ClientError::UnexpectedResponseUnitId { expected, got }`. Downstream
  Rust code that exhaustively matches `ClientError` must handle this variant.
- Added `ClientError::UnexpectedResponseLength`,
  `ClientError::UnexpectedResponsePadding`, and
  `DecodeError::InvalidRegisterDataLength` /
  `EncodeError::InvalidRegisterDataLength`. Exhaustive Rust matches on these
  error enums must handle the new variants.
- Added `ClientError::UnexpectedFileRecordSubResponseCount` for FC14 responses
  with the wrong number of groups. Exhaustive matches must handle it.
- A raw pooled connection is now closed when it is dropped, instead of returning
  to the pool. Use `into_reusable_client` to reuse connections.
- `RouteEntry`, `PoolConfig` and `PriorityDevice` have new public fields, so code
  that builds them field by field must set those too. `RouteEntry::new` builds a
  route with the default framing policy.
- Simulator YAML now rejects unknown or duplicate fields, unsupported update
  modes and faults, invalid direct TCP Unit Identifiers and listen addresses,
  noncanonical static bounds, zero or overflowing blocks, excess initial
  values, and same-table overlaps before runtime state is created.
- The licence is now `MIT OR Apache-2.0`. Earlier releases were MIT only.
- The minimum supported Rust version is now 1.100.
- TLS handshakes now prefer P-384 over X25519 for key exchange, which is the
  default from `rustls` 0.23.48. Handshakes use more CPU time, and a peer that
  offers X25519 first needs one more round trip. X25519 and P-256 are still
  accepted, and established connections are unaffected.

### Fixed

- Typed writes are no longer replayed after ambiguous response or transport
  timeouts. Replay-safe reads retain bounded timeout retries, and configured
  Server Device Busy (`0x06`) responses remain retryable for reads and writes.
- Acknowledge (`0x05`) is now a terminal typed exception even when manually
  included in `retryable_exceptions`; it no longer triggers automatic replay.
- Client attempt timeouts now use the nearest deadline in the fixed 16-slot
  transaction ring instead of a periodic 500 ms sweep. One logical request holds
  its admission permit across its bounded attempts and backoff. Its operation
  envelope starts after admission; waiting for a permit is not timed.
- Client responses now successfully complete a Modbus/TCP request only when the
  transaction ID, Unit Identifier, and normal or exception function identity
  match. RTU clients ignore responses for other units while retaining the active
  request.
- Typed FC01/02 reads now reject excess data and nonzero final-byte padding.
  Typed FC03/04/17 reads reject excess register data instead of truncating it,
  and their decoders reject odd register byte counts. Raw FC03 responses retain
  their existing `Bytes` storage after validation rather than copying it.
- Client shutdown now seals admission before drain, keeps response and deadline
  processing active for admitted operations, and enforces one absolute shutdown
  deadline for admitted sink waits, sends, response waits, retries, backoff, and
  broadcasts. Admission waiters are rejected when the seal closes the
  semaphore. Remaining work receives `ClientError::ShuttingDown`, and shutdown
  joins the reader and deadline tasks before returning. Final-owner `Drop` uses
  the non-waiting abort path.
- Server configuration now rejects zero connection, transaction, and shutdown
  limits before bind. Server shutdown drops the listener before drain, lets an
  admitted sequential request finish, rejects the next frame, and aborts and
  joins remaining connection tasks at one absolute deadline. Concurrent stop
  callers share that deadline and outcome. Listener admission is atomic and
  reports saturation, access-control rejection, and setup cleanup accurately.
  `max_transactions` remains configuration-only pending per-connection
  pipelining and runtime enforcement.
- FC 0x16 and FC 0x17 now execute through one atomic store callback. The built-in
  `InMemoryStore` holds one write guard across each compound operation, including
  the FC 0x17 post-write read.
- RTU clients no longer send a broadcast while another request is in flight.
  Device Identification reads to Unit Identifier 0 are rejected before sending.
- Cancelling a pool acquisition, or a failed connection attempt, no longer leaks
  capacity. Pre-connected priority connections now count against their limit.
- The pool closes an idle TCP connection that has unread data, was closed by the
  peer or has a socket error, instead of handing it out.

### Security

- Upgraded every dependency in the workspace, Python and fuzz lockfiles. This
  clears nine advisories in the workspace lockfile: RUSTSEC-2026-0285,
  RUSTSEC-2026-0346, RUSTSEC-2026-0348 and RUSTSEC-2026-0349 (`rustls`),
  RUSTSEC-2026-0382 (`rustls-webpki`), RUSTSEC-2026-0381 (`webpki-roots`), and
  RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659 (`serde_json`).
- Replaced the unmaintained `rustls-pemfile` (RUSTSEC-2025-0134) with the PEM
  reader in `rustls-pki-types`, and removed the advisory exception from
  `deny.toml` and CI. Accepted certificate and key files are unchanged, and so
  are the errors for a file that holds none.

## [0.1.1]

### Added

- Added SHA-bound correctness and benchmark recording, a structurally validated
  conformance ledger, fixed-seed parser resilience properties, and pinned
  retained fuzz replay.
- Added a strict physical RTU configuration profile for 8E1, 8O1, and 8N2,
  including direction-aware Unit Identifier validation and ceiling-based timing.
- Added a timestamp-driven, fixed-buffer RTU frame assembler with bounded
  recovery diagnostics and retained fuzz coverage.

### Changed

- Refreshed the local and Docker benchmark report and corrected the Python
  cargo-deny command ordering.

### Security

- Updated PyO3 and pyo3-async-runtimes to 0.29 to address
  RUSTSEC-2026-0176 and RUSTSEC-2026-0177 in the Python binding lockfile.
- Updated crossbeam-epoch to 0.9.20, the first patched release for
  RUSTSEC-2026-0204.

### Boundaries

- The timestamp-driven assembler is not integrated with the physical
  `SerialTransport`. Its repository tests and fuzz targets do not establish
  OS/USB read-chunk invariance or physical interoperability.
- The recorded evidence is repository-scoped. This candidate makes no claim of
  independent interoperability, formal certification, or 1.0 readiness.

## [0.1.0] - 2026-06-03

The first public release. `rusty-modbus` is a layered, async Modbus protocol
stack for Rust.

### Added

- **Foundation** — `no_std` `types` (newtypes) and sans-IO `codec`
  (encode/decode on `&[u8]`/`&mut [u8]`), plus a `frame` layer with Tokio codecs
  and CRC-16.
- **Transports** — Modbus/TCP, RTU (serial and RTU-over-TCP), and Modbus/TCP
  Security (TLS 1.3 mutual auth). Transport traits use native RPITIT.
- **Pipelined client** — generic `ModbusClient<S>` over any transport, with a
  16-slot transaction ring, background reader, and timeout sweep. 14 typed
  function codes.
- **Server** — `DataStore`-backed async server dispatching all 19 standard
  function codes. The built-in `InMemoryStore` serves register/coil access,
  Read Device Identification (MEI), File Record (0x14/0x15), FIFO Queue (0x18),
  Read Exception Status (0x07), Diagnostics loopback (0x08), and Report Server
  ID (0x11); Get Comm Event Counter/Log (0x0B/0x0C) are exposed as `DataStore`
  hooks with conformant defaults. The new capability methods are default-bodied,
  so existing `DataStore` implementations keep compiling unchanged.
- **Gateway** — Modbus/TCP ↔ RTU translation.
- **Connection pool** — two-pool model (priority devices + LRU non-priority)
  per the Modbus/TCP Implementation Guide §4.2.1.
- **Python bindings** — `rusty_modbus` (PyO3) with async and sync clients.
- **Conformance suite** — spec-grounded tests against Modbus V1.1b3 / TCP /
  Serial / Security specifications.

### Fixed (pre-release hardening)

- **Client**: the background reader no longer dies on a benign idle read
  timeout; bit/register reads guard short responses instead of panicking or
  silently truncating; responses are verified to echo the requested function
  code (V1.1b3 §4.4).
- **RTU client**: requests over the pipelined client now correlate correctly —
  RTU is forced single-in-flight and responses are matched to the outstanding
  request (previously every RTU request timed out).
- **Gateway**: relayed responses are validated to come from the addressed unit
  with the expected function code before forwarding.
- **Server**: an unrecognized Diagnostics (0x08) sub-function now returns
  IllegalFunction (0x01) rather than IllegalDataValue (0x03), per V1.1b3 §6.8
  (Figure 18).
- **Pool**: genuine separate budgets for the priority and non-priority pools so
  idle priority connections can no longer starve non-priority requests; wired
  the per-device connection cap and exponential reconnect backoff; pre-connect
  tasks are aborted on shutdown.
- **TLS**: optional hostname/SNI verification; client role extraction from the
  peer certificate (with a robust ASN.1 parser) surfaced from `accept()`; an
  `authorize()` helper; the missing-client-cert warning now fires in release
  builds.

### Security

- TLS enforces TLS 1.3 with mutual x.509v3 authentication by default.
- `#![forbid(unsafe_code)]` on all Rust crates (except the PyO3 bindings, where
  the macros generate `unsafe` internally).

[Unreleased]: https://github.com/jscott3201/rusty-modbus/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/jscott3201/rusty-modbus/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/jscott3201/rusty-modbus/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/jscott3201/rusty-modbus/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/jscott3201/rusty-modbus/releases/tag/v0.1.0
