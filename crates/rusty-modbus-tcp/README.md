# rusty-modbus-tcp

Modbus/TCP transport — split sink/stream traits and TCP implementation

Transport evidence and remaining gaps are scoped to the [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[TCP server](../../docs/conformance/ledger.md#profile-tcp-server),
[gateway](../../docs/conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[simulator](../../docs/conformance/ledger.md#profile-simulator) profiles.

- 📖 [API documentation](https://docs.rs/rusty-modbus-tcp)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## Connections

`TcpTransport::connect_stream` returns a plain `TcpStream`, such as `ModbusClient::from_stream`
takes. `TcpTransport::connect` returns two halves that send and receive frames. `split` makes
these halves of a stream, and `unsplit` puts them together again if nothing is held in between.

## Passive idle observation

`inspect_idle_tcp` looks at a `TcpStream` that nobody uses. It reports bytes that can be read,
the end of the connection, or an error of the socket. It takes no bytes, sends nothing, and does
not wait.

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
