# rusty-modbus-tcp

Modbus/TCP transport — split sink/stream traits and TCP implementation

Transport evidence and remaining gaps are scoped to the [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[TCP server](../../docs/conformance/ledger.md#profile-tcp-server),
[gateway](../../docs/conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[simulator](../../docs/conformance/ledger.md#profile-simulator) profiles.

- 📖 [API documentation](https://docs.rs/rusty-modbus-tcp)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## Passive idle observation

`inspect_idle_tcp` consumes and reconstructs a matching `TcpSink` and
`TcpRecvStream` while preserving their socket, codec state, buffered data, and
timeout settings. It reports decoder-buffered bytes, immediately socket-readable
bytes, peer EOF, or a bounded socket error kind without consuming receive bytes,
sending data, or waiting for readiness. Mismatched halves are returned unchanged
with a defensive classification.

The result is only an instantaneous passive observation. In particular,
`NoAdverseSignal` does not prove peer liveness, Modbus protocol synchronization,
or future silence, and input can race with the observation.

## The end of a connection

`TransportSink::close` tells the peer that nothing more comes, and the peer can still send.
`TcpSink` ends the stream for that. A sink that does not have the method does nothing, and the
peer sees the end when the sink and its stream are dropped. `close` can wait for a peer that
does not read, so set a limit. The write timeout of `TcpConfig` is one.

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
