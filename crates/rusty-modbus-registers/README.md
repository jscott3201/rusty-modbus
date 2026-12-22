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
let mut fields = PointFields::new(DataTable::HoldingRegister, Address(40), DataType::U16);
fields.word_order = Some(WordOrder::HighWordFirst);
fields.byte_order = Some(ByteOrder::HighByteFirst);
let mut tenths = Scale::new();
tenths.factor = 0.1;
fields.scale = Some(tenths);
fields.plausible = Some(Plausible::new(Number::Integer(180), Number::Integer(260)));
let voltage = Point::new(fields)?;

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

A description with an unknown field, a field that does not apply, a field without a
value, or a number that makes no sense is refused as a whole. A point can also be
flattened into a larger structure with `#[serde(flatten)]`, but RON cannot load a
flattened one.

Saving works with self-describing formats only, such as JSON, YAML, TOML and RON.
64-bit integers stay exact. Two features of `serde_json` matter for floats:

- Without `float_roundtrip`, it may read a float as its neighbour if it has 16 or
  more digits, or is very large or small, such as `1e-30`. A loaded point may then
  not equal the saved one.
- With `arbitrary_precision`, a float in `plausible` or `not_available` fails to
  load.

- 📖 [API documentation](https://docs.rs/rusty-modbus-registers)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
