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
    PointFields {
        word_order: Some(order.0),
        byte_order: Some(order.1),
        ..PointFields::new(DataTable::HoldingRegister, Address(0), data_type)
    }
}

pub fn text(length: u16, order: (WordOrder, ByteOrder)) -> Point {
    Point::new(PointFields {
        length: Some(length),
        ..ordered(DataType::Text, order)
    })
    .unwrap()
}

pub fn scale_by(factor: f64) -> Scale {
    Scale {
        factor,
        ..Scale::default()
    }
}

pub fn scale_from(kind: ScaleKind, data_type: DataType) -> Scale {
    Scale {
        from_register: Some(ScaleRegister {
            kind,
            table: DataTable::HoldingRegister,
            address: Address(100),
            data_type,
            word_order: WordOrder::HighWordFirst,
            byte_order: ByteOrder::HighByteFirst,
            not_available: None,
        }),
        ..Scale::default()
    }
}

pub fn integers(low: i128, high: i128) -> Plausible {
    Plausible {
        low: Number::Integer(low),
        high: Number::Integer(high),
    }
}

pub fn floats(low: f64, high: f64) -> Plausible {
    Plausible {
        low: Number::Float(low),
        high: Number::Float(high),
    }
}

/// Decodes a point that has no scale register and is not text.
pub fn read(point: &Point, registers: &[u16]) -> Reading<'static> {
    point.decode(registers, &[], &mut []).unwrap()
}
