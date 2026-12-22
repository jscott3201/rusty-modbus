//! Typed values from Modbus registers and bits, and back.
//!
//! Modbus moves bits and 16-bit registers and says nothing about what they mean. A
//! [`Point`] describes that meaning: where the value is, its data type and its
//! order, how it is scaled, and which values are believable. It then decodes the
//! registers of a response and encodes the registers of a write. [`group_reads`] joins
//! many points into few read requests.
//!
//! `no_std`, with no allocator and no I/O, so it works with any client or server.
//! The names and rules are fixed by [ADR 0011], and the `serde` feature saves a point
//! under the same names.
//!
//! ```
//! use rusty_modbus_registers::{
//!     ByteOrder, DataType, Number, Plausible, Point, PointFields, Reading, Scale, Value, WordOrder,
//! };
//! use rusty_modbus_types::{Address, DataTable};
//!
//! // Tenths of a volt in holding register 40.
//! let mut fields = PointFields::new(DataTable::HoldingRegister, Address(40), DataType::U16);
//! fields.word_order = Some(WordOrder::HighWordFirst);
//! fields.byte_order = Some(ByteOrder::HighByteFirst);
//! let mut tenths = Scale::new();
//! tenths.factor = 0.1;
//! fields.scale = Some(tenths);
//! fields.plausible = Some(Plausible::new(Number::Integer(180), Number::Integer(260)));
//! let voltage = Point::new(fields)?;
//!
//! // No scale register and no text, so those two slices are empty.
//! match voltage.decode(&[2300], &[], &mut [])? {
//!     Reading::Good(value) => assert_eq!(value, Value::Float(230.0)),
//!     Reading::Implausible(value) => println!("not believable: {value:?}"),
//!     Reading::NotAvailable => println!("no value"),
//! }
//!
//! let mut registers = [0];
//! voltage.encode(Value::Float(231.5), &[], &mut registers)?;
//! assert_eq!(registers, [2315]);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [ADR 0011]: https://github.com/jscott3201/rusty-modbus/blob/main/docs/adr/0011-register-data-names.md

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]

mod codec;
mod error;
mod group;
mod number;
mod order;
mod point;
#[cfg(feature = "serde")]
mod saved;

pub use codec::{Reading, Value};
pub use error::{DecodeError, EncodeError, GroupError, PointError};
pub use group::{ReadLimits, ReadRequest, Span, group_reads};
pub use number::Number;
pub use point::{
    ByteOrder, DataType, Plausible, Point, PointFields, Scale, ScaleKind, ScaleRegister, WordOrder,
};
