# rusty-modbus

Feature-gated facade for the workspace's Modbus components

> [!WARNING]
> **The gateway is not ready for live equipment.** See the
> [project README](https://github.com/jscott3201/rusty-modbus#readme).

Capability and limitation evidence is profile-scoped: [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[TCP server](../../docs/conformance/ledger.md#profile-tcp-server),
[physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client),
[physical RTU responder](../../docs/conformance/ledger.md#profile-physical-rtu-responder),
[gateway](../../docs/conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security),
[simulator](../../docs/conformance/ledger.md#profile-simulator), and
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension).

`rusty_modbus::Client` is one client for Modbus/TCP, TLS, serial lines and RTU over TCP. The
default feature `tcp` has it, and so has `rtu`. `rtu-serial` opens serial ports, and `tls` TLS
connections. See [the API guide](../../docs/api.md#rust-client).

With the feature `server`, `rusty_modbus::Server` serves your data on TCP. The data is in a
store that implements `rusty_modbus::server::AsyncStore`, and `rusty_modbus::server::Units`
holds several units behind one address. See [the API guide](../../docs/api.md#rust-server).

Enable **both** `server` and `tls` (or `full`) for
`rusty_modbus::server::TlsModbusServer`, `TlsModbusServerConfig`, and the
`rusty_modbus::TlsServer` alias. The `tls` feature weakly forwards to an already
enabled server dependency; TLS-only does not enable the server, and default TCP
or server-only normal builds do not acquire TLS dependencies.

This is a bounded, sequential **identity-only mTLS** foundation, not role
authorization: every CA-authenticated peer can access the data of every unit.
The new startup API rejects disabled client authentication and any authorization
callback. Configuration, metrics, shutdown limits and remaining profile gaps are in
[the API guide](../../docs/api.md#identity-only-tls-server).

- 📖 [API documentation](https://docs.rs/rusty-modbus)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
