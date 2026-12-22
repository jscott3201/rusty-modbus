# ADR 0011: Public names for register data

Status: accepted

Modbus moves bits and 16-bit registers and says nothing about what they mean.
`rusty-modbus-registers`, a `no_std` crate with no allocator and no I/O, will
describe that meaning. Users will save its names in configuration files, so this
note fixes the names before any code. A later release may add a name. It does
not rename or remove one, or change what one means.

## A point

| Field | Meaning |
|---|---|
| `table` | `coil`, `discrete_input`, `input_register`, `holding_register` |
| `address` | Zero-based, as sent in the request |
| `data_type` | `bit`, `u16`, `i16`, `u32`, `i32`, `u64`, `i64`, `f32`, `f64`, `text` |
| `length` | Registers held by a `text`, 1 to 125; required there |
| `word_order` | `high_word_first` or `low_word_first` |
| `byte_order` | `high_byte_first` or `low_byte_first` |
| `mask` | The bits of the raw number that belong to this point, optional |
| `scale` | How the raw number becomes a value, optional: `factor`, `offset`, `from_register` |
| `plausible` | The believable values, optional: `low` and `high`, both required and both included |
| `not_available` | The raw number a device sends when it has no value, optional |

`from_register` describes a second register to scale by. It has its own `table`,
`address`, `data_type`, `word_order`, `byte_order` and optional `not_available`, and
a `kind`: `power_of_ten` or `multiplier`.

These spellings are the saved form. Rust uses the same words in its own case, such
as `WordOrder::LowWordFirst`. `table` is the existing `DataTable`. Its `serde` form
changes from `Coil` to `coil` to match, which is a breaking change.

**A description that is not fully understood is refused**, never read in part. That
covers a name this release does not know, a field that does not apply to the point,
a field without a value, a list in place of named fields, a `factor` of 0, a number
that is not finite, `low` above `high`, and a point that runs past address 65535.

| Point | Fields that apply besides `table`, `address` and `data_type` |
|---|---|
| In a bit table, always a `bit` | None |
| `bit` in a register table | Both orders, `mask` (required, one bit), `not_available` |
| `u16`, `u32`, `u64` | Both orders, `mask`, `scale`, `plausible`, `not_available` |
| `i16`, `i32`, `i64`, `f32`, `f64` | Both orders, `scale`, `plausible`, `not_available` |
| `text` | Both orders, `length` |

## Order

**Neither order has a default.** A wrong order still gives a believable number,
so every point in a register table states both, even where one has no effect.

Both rules apply to every type alike. Write the value with its most significant
byte, or its first character, first. `low_word_first` reverses the registers.
`low_byte_first` swaps the two bytes inside each register. For the 32-bit value
`0x0A0B0C0D`:

| Word order | Byte order | Registers | Often called |
|---|---|---|---|
| `high_word_first` | `high_byte_first` | `0A0B 0C0D` | ABCD |
| `low_word_first` | `high_byte_first` | `0C0D 0A0B` | CDAB |
| `high_word_first` | `low_byte_first` | `0B0A 0D0C` | BADC |
| `low_word_first` | `low_byte_first` | `0D0C 0B0A` | DCBA |

The names avoid "big endian" and "little endian", which vendors use for either
order or for both.

## From registers to a value

1. Order the bytes and read the raw number, of the point's `data_type`. For a `bit`
   it is the whole register, as a `u16`.
2. If it equals `not_available`, a number of that same type, the point has no value.
   This looks at the whole number, before any mask.
3. Apply `mask` and shift the result down to bit 0. A mask is one run of adjacent
   bits, and must fit in the raw number's type.
4. Apply `scale`: `value = raw * factor * from_register + offset`. `factor` is 1
   and `offset` is 0 unless given.
5. If the result is not a number, the point has no value. If it is infinite, or
   outside `plausible`, it is implausible.

`multiplier` multiplies by the other register's number. `power_of_ten` multiplies by
ten to that power, and needs an integer type. A power outside -10 to 10, the range
SunSpec gives its scale factors (§6.4.8), counts as no value. So does a `multiplier`
of 0, which would make every reading the offset, and one that is not finite. If the
other register has no value, neither does this point.

A read has three results: a good value, an implausible value, or not available.
They are separate cases of one type, so a caller cannot take a bad value for a
good one by accident.

Without `scale`, integers stay integers: 64-bit values are exact and are compared
with `plausible` exactly. With it, the result is an `f64`, exact to 53 bits. Bounds on
floats and scaled values allow an error of one millionth of the bound or of `offset`,
whichever is larger when signs are ignored. Otherwise 2301 with a factor of 0.1 would
fail a `high` of 230.1.

`text` ends at its first zero byte, and trailing spaces are dropped. Text that is not
valid UTF-8 is not available.

## Writing

Encoding is the same steps backwards. A raw integer is rounded to the nearest one,
and halves round away from zero. A raw float is the nearest one that its type holds.
An integer point without `scale` takes only an integer. `text` is filled up with zero
bytes.

These are refused:

- a value outside `plausible`, or one that would read back as outside it;
- a raw number that the type cannot hold, or that equals `not_available`;
- a float that is infinite or not a number, and text of more than two bytes for each
  register of `length`;
- text that holds a zero byte or ends in a space, because it would not read back;
- any value while the scale register has none;
- a point with a mask, because writing the whole register would overwrite the
  other bits.

## Left out

- **Addresses such as `40001`.** They start at 1, carry the table in a digit, and
  come in five- and six-digit forms. Front ends convert them.
- **48-bit integers, packed decimal, other text encodings, and other register
  arrangements.** Nobody has asked for them. Each can be added later as a new name.
- **Wrong-order test devices.** They belong to the simulator, in issue 154.
