# rusty-modbus-gateway

Modbus TCP-to-RTU-over-TCP gateway bridge

> [!WARNING]
> **Not ready for live equipment.** Requests can overlap on one RTU line. See the
> [project README](https://github.com/jscott3201/rusty-modbus#readme).

The [gateway profile](../../docs/conformance/ledger.md#profile-gateway) records
implemented routing evidence. The current backend uses RTU-over-TCP; a physical
serial gateway is not implemented.

A `RouteEntry` maps a range of Unit Identifiers to one RTU-over-TCP address. The
gateway finds the end of each response from its function code and counts. It does not
forward a response to FC 0x08 sub-function 0x0000 or to a custom function, because
their length is not known; the client gets Gateway Target Device Failed To Respond.
Broadcast forwarding is send-only.

- 📖 [API documentation](https://docs.rs/rusty-modbus-gateway)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
