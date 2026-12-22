//! From a value to registers, and every write that ADR 0011 refuses. The registers
//! of each type in each order are in `decode.rs`, which tests them both ways.

mod support;

use rusty_modbus_registers::{
    DataType, EncodeError, Number, Point, PointFields, Reading, Scale, ScaleKind, ScaleRegister,
    Value,
};
use rusty_modbus_types::{Address, DataTable};
use support::{ORDERS, fields, floats, integers, read, scale_by, scale_from, text};

/// Encodes a value for a point without a scale register. A refusal must leave the
/// registers alone.
fn write(point: &Point, value: Value<'_>) -> Result<Vec<u16>, EncodeError> {
    write_scaled(point, value, &[])
}

fn write_scaled(
    point: &Point,
    value: Value<'_>,
    scale_register: &[u16],
) -> Result<Vec<u16>, EncodeError> {
    let mut registers = vec![0xAAAA; point.count().into()];
    match point.encode(value, scale_register, &mut registers) {
        Ok(()) => Ok(registers),
        Err(error) => {
            assert!(registers.iter().all(|register| *register == 0xAAAA));
            Err(error)
        }
    }
}

fn scaled(data_type: DataType, scale: Scale) -> Point {
    Point::new(PointFields {
        scale: Some(scale),
        ..fields(data_type)
    })
    .unwrap()
}

#[test]
fn an_integer_point_without_scale_takes_only_an_integer() {
    let point = Point::new(fields(DataType::I16)).unwrap();
    assert_eq!(write(&point, Value::Integer(-2)), Ok(vec![0xFFFE]));
    for value in [
        Value::Float(5.0),
        Value::Float(f64::NAN),
        Value::Bit(true),
        Value::Text("5"),
    ] {
        assert_eq!(write(&point, value), Err(EncodeError::WrongKind));
    }
}

#[test]
fn a_scaled_or_float_point_takes_integers_and_floats_and_nothing_else() {
    let tenths = scaled(DataType::I16, scale_by(0.1));
    assert_eq!(write(&tenths, Value::Integer(-5)), Ok(vec![0xFFCE]));
    assert_eq!(write(&tenths, Value::Float(-5.0)), Ok(vec![0xFFCE]));
    let single = Point::new(fields(DataType::F32)).unwrap();
    assert_eq!(write(&single, Value::Integer(1)), Ok(vec![0x3F80, 0]));
    for value in [Value::Bit(true), Value::Text("5")] {
        assert_eq!(write(&tenths, value), Err(EncodeError::WrongKind));
        assert_eq!(write(&single, value), Err(EncodeError::WrongKind));
    }
    for value in [Value::Bit(true), Value::Integer(5), Value::Float(5.0)] {
        assert_eq!(
            write(&text(1, ORDERS[0]), value),
            Err(EncodeError::WrongKind)
        );
    }
}

#[test]
fn encoding_is_the_steps_of_decoding_backwards() {
    let point = scaled(
        DataType::I16,
        Scale {
            factor: 0.5,
            offset: -20.0,
            ..scale_from(ScaleKind::PowerOfTen, DataType::I16)
        },
    );
    // (480 + 20) / 10 / 0.5
    assert_eq!(
        write_scaled(&point, Value::Float(480.0), &[1]),
        Ok(vec![100])
    );
    // (0 + 20) * 10 / 0.5, with a power of -1
    assert_eq!(
        write_scaled(&point, Value::Float(0.0), &[0xFFFF]),
        Ok(vec![400])
    );
    let multiplied = scaled(
        DataType::U16,
        scale_from(ScaleKind::Multiplier, DataType::F32),
    );
    // 2.5 is 0x4020_0000.
    assert_eq!(
        write_scaled(&multiplied, Value::Float(25.0), &[0x4020, 0]),
        Ok(vec![10])
    );
}

#[test]
fn the_raw_number_is_the_nearest_and_halves_round_away_from_zero() {
    let point = scaled(DataType::I16, Scale::default());
    for (value, raw) in [
        (2.4, 2),
        (2.5, 3),
        (3.5, 4),
        (-2.4, -2),
        (-2.5, -3),
        (-3.5, -4),
        (0.499_999_999_999_999_94, 0),
        (-0.4, 0),
        (32767.4, i16::MAX),
        (-32768.4, i16::MIN),
    ] {
        assert_eq!(
            write(&point, Value::Float(value)),
            Ok(vec![i16::cast_unsigned(raw)]),
            "{value}"
        );
    }
}

#[test]
fn refuses_an_integer_that_the_type_cannot_hold() {
    for (data_type, low, high) in [
        (DataType::U16, 0, 0xFFFF),
        (DataType::I16, -0x8000, 0x7FFF),
        (DataType::U32, 0, 0xFFFF_FFFF),
        (DataType::I32, -0x8000_0000, 0x7FFF_FFFF),
        (DataType::U64, 0, 0xFFFF_FFFF_FFFF_FFFF),
        (DataType::I64, -0x8000_0000_0000_0000, 0x7FFF_FFFF_FFFF_FFFF),
    ] {
        let point = Point::new(fields(data_type)).unwrap();
        for integer in [low, high] {
            let registers = write(&point, Value::Integer(integer)).unwrap();
            assert_eq!(
                read(&point, &registers),
                Reading::Good(Value::Integer(integer))
            );
        }
        for integer in [low - 1, high + 1, i128::MIN, i128::MAX] {
            assert_eq!(
                write(&point, Value::Integer(integer)),
                Err(EncodeError::OutOfRange)
            );
        }
    }
}

#[test]
fn refuses_a_scaled_value_at_the_limits_of_64_bits() {
    // An f64 cannot hold the largest u64 or i64. The nearest is one too many, and a
    // plain cast would quietly write the largest instead.
    let unsigned = scaled(DataType::U64, Scale::default());
    for (value, expected) in [
        (
            18_446_744_073_709_549_568.0,
            Ok(vec![0xFFFF, 0xFFFF, 0xFFFF, 0xF800]),
        ),
        (18_446_744_073_709_551_616.0, Err(EncodeError::OutOfRange)),
        (1e300, Err(EncodeError::OutOfRange)),
        (-0.4, Ok(vec![0, 0, 0, 0])),
        (-0.5, Err(EncodeError::OutOfRange)),
    ] {
        assert_eq!(write(&unsigned, Value::Float(value)), expected, "{value}");
    }
    let signed = scaled(DataType::I64, Scale::default());
    for (value, expected) in [
        (
            9_223_372_036_854_774_784.0,
            Ok(vec![0x7FFF, 0xFFFF, 0xFFFF, 0xFC00]),
        ),
        (9_223_372_036_854_775_808.0, Err(EncodeError::OutOfRange)),
        (-9_223_372_036_854_775_808.0, Ok(vec![0x8000, 0, 0, 0])),
        (-9_223_372_036_854_777_856.0, Err(EncodeError::OutOfRange)),
        (-1e300, Err(EncodeError::OutOfRange)),
    ] {
        assert_eq!(write(&signed, Value::Float(value)), expected, "{value}");
    }
    assert_eq!(
        write(&unsigned, Value::Integer(u64::MAX.into())),
        Err(EncodeError::OutOfRange),
        "with a scale, the value is a float, and the nearest one is 2^64"
    );
}

#[test]
fn refuses_a_float_that_the_type_cannot_hold() {
    let single = Point::new(fields(DataType::F32)).unwrap();
    assert_eq!(
        write(&single, Value::Float(f32::MAX.into())),
        Ok(vec![0x7F7F, 0xFFFF])
    );
    for value in [3.5e38, -3.5e38, f64::MAX] {
        assert_eq!(
            write(&single, Value::Float(value)),
            Err(EncodeError::OutOfRange)
        );
    }
    let tenths = scaled(DataType::F64, scale_by(0.1));
    assert_eq!(
        write(&tenths, Value::Float(f64::MAX)),
        Err(EncodeError::OutOfRange)
    );
}

#[test]
fn refuses_a_value_that_is_infinite_or_not_a_number() {
    for point in [
        Point::new(fields(DataType::F32)).unwrap(),
        Point::new(fields(DataType::F64)).unwrap(),
        scaled(DataType::U16, scale_by(0.1)),
    ] {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                write(&point, Value::Float(value)),
                Err(EncodeError::NotFinite)
            );
        }
    }
}

#[test]
fn refuses_a_value_outside_the_plausible_range() {
    let point = Point::new(PointFields {
        plausible: Some(integers(-10, i128::from(i64::MAX) - 1)),
        ..fields(DataType::I64)
    })
    .unwrap();
    assert!(write(&point, Value::Integer(-10)).is_ok());
    for integer in [-11, i128::from(i64::MAX)] {
        assert_eq!(
            write(&point, Value::Integer(integer)),
            Err(EncodeError::Implausible)
        );
    }

    // The example of the ADR, the other way round.
    let volts = Point::new(PointFields {
        scale: Some(scale_by(0.1)),
        plausible: Some(floats(0.0, 230.1)),
        ..fields(DataType::U16)
    })
    .unwrap();
    assert_eq!(write(&volts, Value::Float(230.1)), Ok(vec![2301]));
    // This would round to 2301 as well.
    assert_eq!(
        write(&volts, Value::Float(230.14)),
        Err(EncodeError::Implausible)
    );
}

#[test]
fn refuses_a_value_that_would_read_back_outside_the_plausible_range() {
    // 5 rounds to a raw 1, which reads back as 10, and 4 to a raw 0.
    let tens = Point::new(PointFields {
        scale: Some(scale_by(10.0)),
        plausible: Some(integers(4, 6)),
        ..fields(DataType::U16)
    })
    .unwrap();
    for value in [4.0, 5.0, 6.0] {
        assert_eq!(
            write(&tens, Value::Float(value)),
            Err(EncodeError::ReadsBackImplausible)
        );
    }
    // Too small for single precision, so it would read back as 0.
    let tiny = Point::new(PointFields {
        plausible: Some(floats(1e-50, 1.0)),
        ..fields(DataType::F32)
    })
    .unwrap();
    assert_eq!(
        write(&tiny, Value::Float(1e-50)),
        Err(EncodeError::ReadsBackImplausible)
    );
}

#[test]
fn refuses_a_raw_number_that_means_not_available() {
    let with = |fields, number| {
        Point::new(PointFields {
            not_available: Some(number),
            ..fields
        })
        .unwrap()
    };
    let plain = with(fields(DataType::I16), Number::Integer(-32768));
    assert_eq!(
        write(&plain, Value::Integer(-32768)),
        Err(EncodeError::EqualsNotAvailable)
    );
    let tenths = PointFields {
        scale: Some(scale_by(0.1)),
        ..fields(DataType::U16)
    };
    // 6553.46 rounds to a raw 65535.
    assert_eq!(
        write(&with(tenths, Number::Integer(65535)), Value::Float(6553.46)),
        Err(EncodeError::EqualsNotAvailable)
    );
    // Not the same number in double precision, but the same in single.
    let single = with(fields(DataType::F32), Number::Float(-9999.9));
    for value in [-9999.9, -9_999.900_000_001] {
        assert_eq!(
            write(&single, Value::Float(value)),
            Err(EncodeError::EqualsNotAvailable)
        );
    }
}

#[test]
fn refuses_text_that_is_too_long_and_fills_up_with_zeros() {
    let point = text(2, ORDERS[0]);
    assert_eq!(write(&point, Value::Text("ABCD")), Ok(vec![0x4142, 0x4344]));
    assert_eq!(write(&point, Value::Text("A")), Ok(vec![0x4100, 0]));
    assert_eq!(write(&point, Value::Text("")), Ok(vec![0, 0]));
    // Four characters, but five bytes.
    for (value, length) in [("ABCDE", 5), ("20\u{b0}C", 5)] {
        assert_eq!(
            write(&point, Value::Text(value)),
            Err(EncodeError::TextTooLong { maximum: 4, length })
        );
    }
}

#[test]
fn refuses_any_value_while_the_scale_register_has_none() {
    let mut scale = scale_from(ScaleKind::PowerOfTen, DataType::I16);
    scale.from_register = scale.from_register.map(|register| ScaleRegister {
        not_available: Some(Number::Integer(-32768)),
        ..register
    });
    let power = scaled(DataType::I16, scale);
    assert_eq!(write_scaled(&power, Value::Integer(70), &[1]), Ok(vec![7]));
    // Not available, 11 and -11.
    for register in [0x8000, 11, 0xFFF5] {
        assert_eq!(
            write_scaled(&power, Value::Integer(70), &[register]),
            Err(EncodeError::ScaleNotAvailable)
        );
    }
    let multiplier = scaled(
        DataType::I16,
        scale_from(ScaleKind::Multiplier, DataType::F32),
    );
    // Not a number, and infinite.
    for register in [0x7FC0, 0x7F80, 0xFF80] {
        assert_eq!(
            write_scaled(&multiplier, Value::Integer(0), &[register, 0]),
            Err(EncodeError::ScaleNotAvailable)
        );
    }
}

#[test]
fn refuses_any_value_while_a_multiplier_is_zero() {
    let point = scaled(
        DataType::I16,
        scale_from(ScaleKind::Multiplier, DataType::F32),
    );
    // 0 and -0
    for register in [0, 0x8000] {
        assert_eq!(
            write_scaled(&point, Value::Integer(0), &[register, 0]),
            Err(EncodeError::ScaleIsZero)
        );
    }
    // A power of 0 is a multiplier of 1.
    let power = scaled(
        DataType::I16,
        scale_from(ScaleKind::PowerOfTen, DataType::I16),
    );
    assert_eq!(write_scaled(&power, Value::Integer(9), &[0]), Ok(vec![9]));
}

#[test]
fn refuses_a_point_with_a_mask() {
    for (data_type, mask, value) in [
        (DataType::U16, 0x00FF, Value::Integer(1)),
        (DataType::U16, 0xFFFF, Value::Integer(1)),
        (DataType::Bit, 0x0001, Value::Bit(true)),
    ] {
        let point = Point::new(PointFields {
            mask: Some(mask),
            ..fields(data_type)
        })
        .unwrap();
        assert_eq!(write(&point, value), Err(EncodeError::Masked));
    }
}

#[test]
fn a_bit_table_encodes_a_bit() {
    let coil = Point::new(PointFields::new(DataTable::Coil, Address(3), DataType::Bit)).unwrap();
    for bit in [false, true] {
        assert_eq!(coil.encode_bit(Value::Bit(bit)), Ok(bit));
    }
    assert_eq!(
        coil.encode_bit(Value::Integer(1)),
        Err(EncodeError::WrongKind)
    );
    assert_eq!(write(&coil, Value::Bit(true)), Err(EncodeError::WrongTable));
    let register = Point::new(fields(DataType::U16)).unwrap();
    assert_eq!(
        register.encode_bit(Value::Bit(true)),
        Err(EncodeError::WrongTable)
    );
}

#[test]
fn a_slice_of_the_wrong_length_is_an_error() {
    let point = scaled(
        DataType::U32,
        scale_from(ScaleKind::PowerOfTen, DataType::I16),
    );
    for length in [0, 1, 3] {
        assert_eq!(
            point.encode(Value::Integer(1), &[0], &mut vec![0; length]),
            Err(EncodeError::RegisterCount {
                expected: 2,
                actual: length
            })
        );
    }
    for scale_register in [&[][..], &[0, 0]] {
        assert_eq!(
            write_scaled(&point, Value::Integer(1), scale_register),
            Err(EncodeError::ScaleRegisterCount {
                expected: 1,
                actual: scale_register.len()
            })
        );
    }
}
