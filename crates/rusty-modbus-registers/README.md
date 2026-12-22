# rusty-modbus-registers

Typed values from Modbus registers and bits, and back (no_std)

Modbus moves bits and 16-bit registers and says nothing about what they mean. A
`Point` describes that: its table and address, its data type, both orders, and
optionally a mask, a scale, the believable range, and the number that means "not
available". It turns registers into a value, and a value into registers.

The crate has no allocator and no I/O, and does not need the client.

```rust
use rusty_modbus_registers::{
    ByteOrder, DataType, Number, Plausible, Point, PointFields, Reading, Scale, Value, WordOrder,
};
use rusty_modbus_types::{Address, DataTable};

// Tenths of a volt in holding register 40.
let voltage = Point::new(PointFields {
    word_order: Some(WordOrder::HighWordFirst),
    byte_order: Some(ByteOrder::HighByteFirst),
    scale: Some(Scale { factor: 0.1, ..Scale::default() }),
    plausible: Some(Plausible { low: Number::Integer(180), high: Number::Integer(260) }),
    ..PointFields::new(DataTable::HoldingRegister, Address(40), DataType::U16)
})?;

// No scale register and no text, so those two slices are empty.
match voltage.decode(&[2300], &[], &mut [])? {
    Reading::Good(value) => assert_eq!(value, Value::Float(230.0)),
    Reading::Implausible(value) => println!("not believable: {value:?}"),
    Reading::NotAvailable => println!("no value"),
}

let mut registers = [0];
voltage.encode(Value::Float(231.5), &[], &mut registers)?;
assert_eq!(registers, [2315]);
```

Neither order has a default: a wrong order still gives a believable number, so
every point in a register table states both.

## Saved points

With the `serde` feature, a point is saved under the names of
[ADR 0011](../../docs/adr/0011-register-data-names.md), which later releases may
add to but not change:

```json
{
  "table": "holding_register",
  "address": 83,
  "data_type": "i16",
  "word_order": "high_word_first",
  "byte_order": "high_byte_first",
  "scale": {
    "from_register": {
      "kind": "power_of_ten",
      "table": "holding_register",
      "address": 84,
      "data_type": "i16",
      "word_order": "high_word_first",
      "byte_order": "high_byte_first",
      "not_available": -32768
    }
  },
  "plausible": { "low": -5000, "high": 5000.5 },
  "not_available": -32768
}
```

A description with an unknown field, a field that does not apply, or a number that
makes no sense is refused as a whole. 64-bit integers stay exact. `serde_json` can
read a float of 17 digits as its neighbour unless its `float_roundtrip` feature is
on, which matters only for the `not_available` of an `f64`.

- 📖 [API documentation](https://docs.rs/rusty-modbus-registers)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
