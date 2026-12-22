# rusty-modbus-gateway

Modbus TCP-to-RTU-over-TCP gateway bridge

> [!WARNING]
> **Not ready for live equipment.** Requests can overlap on one RTU line. See the
> [project README](https://github.com/jscott3201/rusty-modbus#readme).

The [gateway profile](../../docs/conformance/ledger.md#profile-gateway) records
implemented routing evidence. The current backend uses RTU-over-TCP; a physical
serial gateway is not implemented.

A `RouteEntry` maps a range of Unit Identifiers to one RTU-over-TCP address. The
gateway finds the end of each response from its function code, its counts and the
request. A request whose response would have no known length is not forwarded, and the
client gets Gateway Path Unavailable. These are requests with custom, reserved and unknown
functions, such as 0x09, with FC 0x2B types other than 0x0E, and with FC 0x08
sub-functions other than 0x0000 to 0x0004, 0x000A to 0x0012 and 0x0014.
A response from another unit is dropped, and the gateway waits on until its timeout.
Broadcast forwarding is send-only.

- 📖 [API documentation](https://docs.rs/rusty-modbus-gateway)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
