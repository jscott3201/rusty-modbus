# rusty-modbus-registers

Typed values from Modbus registers and bits, and back (no_std)

Modbus moves bits and 16-bit registers and says nothing about what they mean. A
`Point` describes that: its table and address, its data type, both orders, and
optionally a mask, a scale, the believable range, and the number that means "not
available". It turns registers into a value, and a value into registers. The crate also
groups many points into few read requests.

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

## Reading many points

On a direct TCP connection, reading 125 registers costs a host about as much as reading
one, so a host that polls many points gains most from fewer and longer reads.
`group_reads` sorts what it is given and joins it into as few requests as the limits
allow. A value is never split, and masked points in the same register read it once.

```rust
use rusty_modbus_registers::{ReadLimits, ScaleKind, ScaleRegister, group_reads};

// `power` is like `voltage` above, but input register 7 holds its power of ten.
let mut by_register = Scale::new();
by_register.from_register = Some(ScaleRegister::new(
    ScaleKind::PowerOfTen,
    DataTable::InputRegister,
    Address(7),
    DataType::I16,
    WordOrder::HighWordFirst,
    ByteOrder::HighByteFirst,
));
fields.address = Address(44);
fields.scale = Some(by_register);
fields.plausible = None;
let power = Point::new(fields)?;

// The device in this example is two arrays.
let (mut holding_registers, mut input_registers) = ([0; 100], [0; 100]);
holding_registers[40] = 2300;
holding_registers[44] = 15;
input_registers[7] = 2;

let points = [voltage, power];
let mut wanted: Vec<_> = points
    .iter()
    .flat_map(|point| [Some(point.span()), point.scale_register_span()])
    .flatten()
    .map(|span| (span, ())) // or an index, which `request.covered` gives back
    .collect();

// Read up to 8 unwanted registers to join two points, and at most 100 at once.
let mut limits = ReadLimits::new(8);
limits.max_registers = 100;

let mut answers = Vec::new();
for request in group_reads(&mut wanted, limits)? {
    // A client would send the request here.
    let device = match request.span.table() {
        DataTable::HoldingRegister => &holding_registers,
        _ => &input_registers,
    };
    let start = usize::from(request.span.address().0);
    let answer = &device[start..][..request.span.count().into()];
    answers.push((request.span, answer));
}
assert_eq!(answers.len(), 2); // holding registers 40 to 44, and input register 7

// If no answer holds a span, `decode` refuses the empty slice.
let find = |span| {
    let part = answers.iter().find_map(|(read, answer)| read.part(answer, span));
    part.unwrap_or(&[])
};
for point in &points {
    let scale_register = point.scale_register_span().map_or(&[][..], find);
    let reading = point.decode(find(point.span()), scale_register, &mut [])?;
    println!("{reading:?}"); // 230.0, then 1500.0
}
```

A point in a bit table is decoded with `decode_bit` instead.

- Group each device on its own. A span does not say which device it is in, so points of
  two devices in one list would share a request.
- The largest gap has no default. Some devices refuse a whole request that touches an
  address they do not have, and 0 joins only points that touch or overlap. On a serial
  line, also behind a gateway, every register in a gap costs time.
- A value and its scale register may end up in different requests, even as neighbours.
  If the device changes the scale while it runs, add a `Span` over both.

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
