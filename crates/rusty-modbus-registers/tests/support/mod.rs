//! Points that several test files use.

#![allow(dead_code, reason = "each test file uses only a part of this")]

use rusty_modbus_registers::{
    ByteOrder, DataType, Number, Plausible, Point, PointFields, Reading, Scale, ScaleKind,
    ScaleRegister, WordOrder,
};
use rusty_modbus_types::{Address, DataTable};

/// All four orders, as in the table of ADR 0011: ABCD, CDAB, BADC, DCBA.
pub const ORDERS: [(WordOrder, ByteOrder); 4] = [
    (WordOrder::HighWordFirst, ByteOrder::HighByteFirst),
    (WordOrder::LowWordFirst, ByteOrder::HighByteFirst),
    (WordOrder::HighWordFirst, ByteOrder::LowByteFirst),
    (WordOrder::LowWordFirst, ByteOrder::LowByteFirst),
];

/// A holding register at address 0, with the most significant part first.
pub fn fields(data_type: DataType) -> PointFields {
    ordered(data_type, ORDERS[0])
}

pub fn ordered(data_type: DataType, order: (WordOrder, ByteOrder)) -> PointFields {
    with(
        PointFields::new(DataTable::HoldingRegister, Address(0), data_type),
        |it| {
            it.word_order = Some(order.0);
            it.byte_order = Some(order.1);
        },
    )
}

pub fn text(length: u16, order: (WordOrder, ByteOrder)) -> Point {
    Point::new(with(ordered(DataType::Text, order), |it| {
        it.length = Some(length)
    }))
    .unwrap()
}

pub fn scale_by(factor: f64) -> Scale {
    with(Scale::new(), |it| it.factor = factor)
}

pub fn scale_from(kind: ScaleKind, data_type: DataType) -> Scale {
    with(Scale::new(), |it| {
        it.from_register = Some(ScaleRegister::new(
            kind,
            DataTable::HoldingRegister,
            Address(100),
            data_type,
            WordOrder::HighWordFirst,
            ByteOrder::HighByteFirst,
        ))
    })
}

pub fn integers(low: i128, high: i128) -> Plausible {
    Plausible::new(Number::Integer(low), Number::Integer(high))
}

pub fn floats(low: f64, high: f64) -> Plausible {
    Plausible::new(Number::Float(low), Number::Float(high))
}

/// A description with some fields changed.
pub fn with<T>(mut description: T, change: impl FnOnce(&mut T)) -> T {
    change(&mut description);
    description
}

/// Decodes a point that has no scale register and is not text.
pub fn read(point: &Point, registers: &[u16]) -> Reading<'static> {
    point.decode(registers, &[], &mut []).unwrap()
}
