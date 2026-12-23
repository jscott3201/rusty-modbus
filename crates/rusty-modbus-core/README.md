# rusty-modbus-core

Modbus framing, RTU timing and server requests without I/O (no_std)

- `mbap`: find a frame in a byte slice, check its header, and encode one.
- `rtu`: check and encode a frame, find its length from the function code, check that an
  answer fits its request, compute t1.5 and t3.5, and collect bytes into frames by their
  arrival times.
- `server`: check a request, ask your store for the data, and write the answer.
- `crc` and `time`: CRC-16/Modbus, and nanosecond instants and durations.

The crate has no allocator, clock, lock or log call. The host passes in the bytes
and the time. The Tokio codecs in `rusty-modbus-frame` are built on it.
[ADR 0012](../../docs/adr/0012-protocol-cores-and-rtu-frame-end.md) has the rules
that it follows, and [ADR 0013](../../docs/adr/0013-server-core.md) those of a server.

## A server

A store has the data. `serve` calls it only with a request that the protocol allows, and
writes the answer to your buffer.

```rust
use rusty_modbus_core::server::{
    BitTable, Bits, BitsMut, Destination, RegisterTable, Registers, RegistersMut, Store, serve,
};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

struct Device {
    holding: [u16; 4],
    coils: [u8; 1],
}

type Result = core::result::Result<(), ExceptionCode>;

impl Store for Device {
    fn read_bits(&mut self, table: BitTable, address: u16, mut values: BitsMut<'_>) -> Result {
        match table {
            BitTable::Coil => values.copy_from_table(Bits::new(&self.coils, 8), address),
            BitTable::DiscreteInput => Err(ExceptionCode::IllegalFunction),
        }
    }

    fn read_registers(
        &mut self,
        table: RegisterTable,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result {
        match table {
            RegisterTable::Holding => values.copy_from_table(&self.holding, address),
            RegisterTable::Input => Err(ExceptionCode::IllegalFunction),
        }
    }

    fn write_bits(&mut self, address: u16, values: Bits<'_>) -> Result {
        values.copy_to_table(&mut BitsMut::new(&mut self.coils, 8), address)
    }

    fn write_registers(&mut self, address: u16, values: Registers<'_>) -> Result {
        values.copy_to_table(&mut self.holding, address)
    }
}

let mut device = Device { holding: [0; 4], coils: [0] };
let mut answer = [0; MAX_PDU_SIZE];

// Write 0x1234 to holding register 2.
let request = [0x06, 0x00, 0x02, 0x12, 0x34];
let reply = serve(&mut device, &request, Destination::Unit(1), None, &mut answer);

let reply = reply.expect("only a broadcast has no answer here");
assert_eq!(answer[..reply.len], request);
assert_eq!(device.holding, [0, 0, 0x1234, 0]);
```

All other functions are methods of `Store` that you can add. The documentation of the
module shows a whole exchange on a serial line, with one buffer for the answer. If your
store has to wait, take the steps of `serve` yourself with `accept` and `Request`.

## Limits

The assembler needs the real arrival time of each byte. A hosted serial port cannot
give that, because the operating system delivers bytes in groups.

Framing evidence is tracked under the [TCP client](../../docs/conformance/ledger.md#profile-tcp-client),
[TCP server](../../docs/conformance/ledger.md#profile-tcp-server),
[physical RTU client](../../docs/conformance/ledger.md#profile-physical-rtu-client),
[gateway](../../docs/conformance/ledger.md#profile-gateway),
[Modbus/TCP Security](../../docs/conformance/ledger.md#profile-modbus-security), and
[RTU-over-TCP extension](../../docs/conformance/ledger.md#profile-rtu-over-tcp-extension)
profiles; it is not a blanket transport-conformance claim.

- 📖 [API documentation](https://docs.rs/rusty-modbus-core)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
