//! From registers to a value. The registers are written by hand from the rules of
//! ADR 0011, never calculated with this crate.

mod support;

use rusty_modbus_registers::{
    DataType, DecodeError, Number, Plausible, Point, PointFields, Reading, Scale, ScaleKind,
    ScaleRegister, Value, WordOrder,
};
use rusty_modbus_types::{Address, DataTable};
use support::{ORDERS, fields, floats, integers, ordered, read, scale_by, scale_from, text};

/// A value, and its registers in the four orders: ABCD, CDAB, BADC, DCBA.
type Vector = (DataType, Value<'static>, [&'static [u16]; 4]);

const NUMBERS: [Vector; 9] = [
    (
        DataType::U16,
        Value::Integer(0x0A0B),
        [&[0x0A0B], &[0x0A0B], &[0x0B0A], &[0x0B0A]],
    ),
    (
        DataType::I16,
        Value::Integer(-2),
        [&[0xFFFE], &[0xFFFE], &[0xFEFF], &[0xFEFF]],
    ),
    // The table in ADR 0011.
    (
        DataType::U32,
        Value::Integer(0x0A0B_0C0D),
        [
            &[0x0A0B, 0x0C0D],
            &[0x0C0D, 0x0A0B],
            &[0x0B0A, 0x0D0C],
            &[0x0D0C, 0x0B0A],
        ],
    ),
    // 0xFEDC_BA98 in two's complement.
    (
        DataType::I32,
        Value::Integer(-19_088_744),
        [
            &[0xFEDC, 0xBA98],
            &[0xBA98, 0xFEDC],
            &[0xDCFE, 0x98BA],
            &[0x98BA, 0xDCFE],
        ],
    ),
    (
        DataType::U64,
        Value::Integer(0x0102_0304_0506_0708),
        [
            &[0x0102, 0x0304, 0x0506, 0x0708],
            &[0x0708, 0x0506, 0x0304, 0x0102],
            &[0x0201, 0x0403, 0x0605, 0x0807],
            &[0x0807, 0x0605, 0x0403, 0x0201],
        ],
    ),
    // 0xFEDC_BA98_7654_3210 in two's complement.
    (
        DataType::I64,
        Value::Integer(-81_985_529_216_486_896),
        [
            &[0xFEDC, 0xBA98, 0x7654, 0x3210],
            &[0x3210, 0x7654, 0xBA98, 0xFEDC],
            &[0xDCFE, 0x98BA, 0x5476, 0x1032],
            &[0x1032, 0x5476, 0x98BA, 0xDCFE],
        ],
    ),
    // 123.456 is 0x42F6_E979 in single precision, which is this number exactly.
    (
        DataType::F32,
        Value::Float(123.456_001_281_738_28),
        [
            &[0x42F6, 0xE979],
            &[0xE979, 0x42F6],
            &[0xF642, 0x79E9],
            &[0x79E9, 0xF642],
        ],
    ),
    // Pi is 0x4009_21FB_5444_2D18 in double precision.
    (
        DataType::F64,
        Value::Float(std::f64::consts::PI),
        [
            &[0x4009, 0x21FB, 0x5444, 0x2D18],
            &[0x2D18, 0x5444, 0x21FB, 0x4009],
            &[0x0940, 0xFB21, 0x4454, 0x182D],
            &[0x182D, 0x4454, 0xFB21, 0x0940],
        ],
    ),
    (
        DataType::F64,
        Value::Float(-0.5),
        [
            &[0xBFE0, 0, 0, 0],
            &[0, 0, 0, 0xBFE0],
            &[0xE0BF, 0, 0, 0],
            &[0, 0, 0, 0xE0BF],
        ],
    ),
];

/// `ABCDE` in three registers, so that the last byte is padding and the middle
/// register stays in place.
const TEXT: [[u16; 3]; 4] = [
    [0x4142, 0x4344, 0x4500],
    [0x4500, 0x4344, 0x4142],
    [0x4241, 0x4443, 0x0045],
    [0x0045, 0x4443, 0x4241],
];

fn decode_text<'t>(registers: &[u16], buffer: &'t mut [u8]) -> Reading<'t> {
    let length = u16::try_from(registers.len()).unwrap();
    text(length, ORDERS[0])
        .decode(registers, &[], buffer)
        .unwrap()
}

#[test]
fn every_number_type_in_every_order_both_ways() {
    for (data_type, value, registers) in NUMBERS {
        for (order, registers) in ORDERS.into_iter().zip(registers) {
            let point = Point::new(ordered(data_type, order)).unwrap();
            assert_eq!(read(&point, registers), Reading::Good(value), "{order:?}");

            let mut written = vec![0xAAAA; registers.len()];
            point.encode(value, &[], &mut written).unwrap();
            assert_eq!(written, registers, "{data_type:?} {order:?}");
        }
    }
}

#[test]
fn text_of_odd_length_in_every_order_both_ways() {
    for (order, registers) in ORDERS.into_iter().zip(TEXT) {
        let point = text(3, order);
        let mut buffer = [0xAA; 6];
        assert_eq!(
            point.decode(&registers, &[], &mut buffer),
            Ok(Reading::Good(Value::Text("ABCDE"))),
            "{order:?}"
        );

        let mut written = [0xAAAA; 3];
        point
            .encode(Value::Text("ABCDE"), &[], &mut written)
            .unwrap();
        assert_eq!(written, registers, "{order:?}");
    }
}

#[test]
fn integers_stay_exact_at_both_ends_of_their_type() {
    for (data_type, low, low_registers, high, high_registers) in [
        (
            DataType::U64,
            0,
            [0, 0, 0, 0],
            i128::from(u64::MAX),
            [0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF],
        ),
        (
            DataType::I64,
            i128::from(i64::MIN),
            [0x8000, 0, 0, 0],
            i128::from(i64::MAX),
            [0x7FFF, 0xFFFF, 0xFFFF, 0xFFFF],
        ),
    ] {
        let point = Point::new(PointFields {
            plausible: Some(integers(low + 1, high - 1)),
            ..fields(data_type)
        })
        .unwrap();
        // As floats, each of these ends equals the bound beside it.
        assert_eq!(
            read(&point, &low_registers),
            Reading::Implausible(Value::Integer(low))
        );
        assert_eq!(
            read(&point, &high_registers),
            Reading::Implausible(Value::Integer(high))
        );
        let mut inside = high_registers;
        inside[3] -= 1;
        assert_eq!(
            read(&point, &inside),
            Reading::Good(Value::Integer(high - 1))
        );
    }
}

#[test]
fn an_integer_is_compared_with_a_float_bound_exactly() {
    let point = Point::new(PointFields {
        plausible: Some(floats(0.5, 2.5)),
        ..fields(DataType::U16)
    })
    .unwrap();
    assert_eq!(read(&point, &[0]), Reading::Implausible(Value::Integer(0)));
    assert_eq!(read(&point, &[1]), Reading::Good(Value::Integer(1)));
    assert_eq!(read(&point, &[2]), Reading::Good(Value::Integer(2)));
    assert_eq!(read(&point, &[3]), Reading::Implausible(Value::Integer(3)));
}

#[test]
fn a_mask_picks_its_bits_after_the_order_is_applied() {
    let masked = |data_type, order, mask| {
        Point::new(PointFields {
            mask: Some(mask),
            ..ordered(data_type, order)
        })
        .unwrap()
    };
    let nibble = masked(DataType::U16, ORDERS[0], 0x0F00);
    assert_eq!(read(&nibble, &[0x1234]), Reading::Good(Value::Integer(2)));
    // The raw number is 0x3412.
    let swapped = masked(DataType::U16, ORDERS[3], 0x0F00);
    assert_eq!(read(&swapped, &[0x1234]), Reading::Good(Value::Integer(4)));
    let top = masked(DataType::U64, ORDERS[0], 1 << 63);
    assert_eq!(
        read(&top, &[0x8000, 0, 0, 0]),
        Reading::Good(Value::Integer(1))
    );

    let bit = masked(DataType::Bit, ORDERS[0], 0x0100);
    assert_eq!(read(&bit, &[0x0100]), Reading::Good(Value::Bit(true)));
    assert_eq!(read(&bit, &[0xFEFF]), Reading::Good(Value::Bit(false)));
    let bit = masked(DataType::Bit, ORDERS[2], 0x0100);
    assert_eq!(read(&bit, &[0x0001]), Reading::Good(Value::Bit(true)));
    assert_eq!(read(&bit, &[0x0100]), Reading::Good(Value::Bit(false)));
}

#[test]
fn not_available_is_the_whole_raw_number_before_the_mask() {
    let low_byte = PointFields {
        mask: Some(0x00FF),
        not_available: Some(Number::Integer(0xFFFF)),
        ..fields(DataType::U16)
    };
    let point = Point::new(low_byte).unwrap();
    assert_eq!(read(&point, &[0xFFFF]), Reading::NotAvailable);
    assert_eq!(read(&point, &[0x12FF]), Reading::Good(Value::Integer(0xFF)));

    let bit = Point::new(PointFields {
        data_type: DataType::Bit,
        mask: Some(1),
        ..low_byte
    })
    .unwrap();
    assert_eq!(read(&bit, &[0xFFFF]), Reading::NotAvailable);
    assert_eq!(read(&bit, &[0x7FFF]), Reading::Good(Value::Bit(true)));

    // It comes before the scale and the plausible range as well.
    let scaled = Point::new(PointFields {
        scale: Some(scale_by(0.5)),
        plausible: Some(integers(0, 10)),
        not_available: Some(Number::Integer(-32768)),
        ..fields(DataType::I16)
    })
    .unwrap();
    assert_eq!(read(&scaled, &[0x8000]), Reading::NotAvailable);
    assert_eq!(
        read(&scaled, &[0x8001]),
        Reading::Implausible(Value::Float(-16_383.5))
    );
}

#[test]
fn not_available_of_a_float_is_compared_in_its_own_precision() {
    // -9999.9 is 0xC61C_3F9A in single precision, and a different number in double.
    let point = Point::new(PointFields {
        not_available: Some(Number::Float(-9999.9)),
        ..fields(DataType::F32)
    })
    .unwrap();
    assert_eq!(read(&point, &[0xC61C, 0x3F9A]), Reading::NotAvailable);
    assert_eq!(
        read(&point, &[0xC61C, 0x3F9B]),
        Reading::Good(Value::Float(-9_999.901_367_187_5))
    );

    // -9999 is 0xC0C3_8780_0000_0000 in double precision.
    let point = Point::new(PointFields {
        not_available: Some(Number::Integer(-9999)),
        ..fields(DataType::F64)
    })
    .unwrap();
    assert_eq!(read(&point, &[0xC0C3, 0x8780, 0, 0]), Reading::NotAvailable);
}

#[test]
fn a_float_that_is_not_a_number_is_not_available_and_infinity_is_implausible() {
    let single = Point::new(fields(DataType::F32)).unwrap();
    assert_eq!(read(&single, &[0x7FC0, 0]), Reading::NotAvailable);
    assert_eq!(read(&single, &[0xFFFF, 0xFFFF]), Reading::NotAvailable);
    assert_eq!(
        read(&single, &[0x7F80, 0]),
        Reading::Implausible(Value::Float(f64::INFINITY))
    );
    let double = Point::new(fields(DataType::F64)).unwrap();
    assert_eq!(read(&double, &[0x7FF8, 0, 0, 0]), Reading::NotAvailable);
    assert_eq!(
        read(&double, &[0xFFF0, 0, 0, 0]),
        Reading::Implausible(Value::Float(f64::NEG_INFINITY))
    );
    // A finite raw number whose value is too large.
    let scaled = Point::new(PointFields {
        scale: Some(scale_by(10.0)),
        ..fields(DataType::F64)
    })
    .unwrap();
    assert_eq!(
        read(&scaled, &[0x7FEF, 0xFFFF, 0xFFFF, 0xFFFF]),
        Reading::Implausible(Value::Float(f64::INFINITY))
    );
}

#[test]
fn the_example_of_the_adr_is_plausible() {
    // 2301 * 0.1 is 230.10000000000002.
    let point = Point::new(PointFields {
        scale: Some(scale_by(0.1)),
        plausible: Some(floats(0.0, 230.1)),
        ..fields(DataType::U16)
    })
    .unwrap();
    assert_eq!(
        read(&point, &[2301]),
        Reading::Good(Value::Float(2301.0 * 0.1))
    );
    assert_eq!(
        read(&point, &[2302]),
        Reading::Implausible(Value::Float(2302.0 * 0.1))
    );
}

#[test]
fn a_bound_on_a_float_allows_one_millionth_of_itself() {
    let within = |low, high, value: f64| {
        let point = Point::new(PointFields {
            plausible: Some(floats(low, high)),
            ..fields(DataType::F64)
        })
        .unwrap();
        let bits = value.to_bits().to_be_bytes();
        let registers: Vec<u16> = bits
            .chunks(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        matches!(read(&point, &registers), Reading::Good(_))
    };
    assert!(within(-100.0, 100.0, 100.000_09));
    assert!(!within(-100.0, 100.0, 100.000_11));
    assert!(within(-100.0, 100.0, -100.000_09));
    assert!(!within(-100.0, 100.0, -100.000_11));
    // The other side of a negative bound.
    assert!(within(-200.0, -100.0, -99.999_91));
    assert!(!within(-200.0, -100.0, -99.999_89));
    // One millionth of 0 is 0.
    assert!(within(0.0, 0.0, 0.0));
    assert!(within(0.0, 0.0, -0.0));
    assert!(!within(0.0, 1.0, -1e-300));
    assert!(!within(-1.0, 0.0, 1e-300));
    assert!(within(f64::MIN, f64::MAX, f64::MAX));
}

#[test]
fn a_single_precision_value_reaches_its_own_bound() {
    // 230.1 is 0x4366_199A in single precision, which is above 230.1 in double.
    let point = Point::new(PointFields {
        plausible: Some(floats(0.0, 230.1)),
        ..fields(DataType::F32)
    })
    .unwrap();
    assert_eq!(
        read(&point, &[0x4366, 0x199A]),
        Reading::Good(Value::Float(230.100_006_103_515_63))
    );
}

#[test]
fn a_bound_on_a_scaled_value_allows_one_millionth_of_the_offset() {
    let shifted = |offset| {
        Point::new(PointFields {
            scale: Some(Scale {
                factor: 0.1,
                offset,
                from_register: None,
            }),
            plausible: Some(integers(0, 0)),
            ..fields(DataType::I16)
        })
        .unwrap()
    };
    // 2301 * 0.1 - 230.1 is not exactly 0, and one millionth of the bound is.
    let good =
        |point: &Point, raw: i16| matches!(read(point, &[raw.cast_unsigned()]), Reading::Good(_));
    let point = shifted(-230.1);
    assert!(good(&point, 2301));
    assert!(!good(&point, 2300) && !good(&point, 2302));
    let point = shifted(230.1);
    assert!(good(&point, -2301));
    assert!(!good(&point, -2300) && !good(&point, -2302));
}

#[test]
fn scale_multiplies_by_factor_and_register_and_then_adds_the_offset() {
    let point = Point::new(PointFields {
        scale: Some(Scale {
            factor: 0.5,
            offset: -20.0,
            ..scale_from(ScaleKind::PowerOfTen, DataType::I16)
        }),
        ..fields(DataType::I16)
    })
    .unwrap();
    assert_eq!(
        point.decode(&[100], &[1], &mut []),
        Ok(Reading::Good(Value::Float(480.0)))
    );
}

#[test]
fn a_power_of_ten_is_exact_from_minus_10_to_10() {
    let point = Point::new(PointFields {
        scale: Some(scale_from(ScaleKind::PowerOfTen, DataType::I16)),
        ..fields(DataType::U16)
    })
    .unwrap();
    let at = |raw, power: i16| {
        point
            .decode(&[raw], &[power.cast_unsigned()], &mut [])
            .unwrap()
    };
    // 3 * 0.1 would be 0.30000000000000004.
    assert_eq!(at(3, -1), Reading::Good(Value::Float(0.3)));
    assert_eq!(at(12345, -2), Reading::Good(Value::Float(123.45)));
    assert_eq!(at(7, 0), Reading::Good(Value::Float(7.0)));
    assert_eq!(at(7, 3), Reading::Good(Value::Float(7000.0)));
    assert_eq!(at(7, 10), Reading::Good(Value::Float(7e10)));
    assert_eq!(at(7, -10), Reading::Good(Value::Float(7e-10)));
    for power in [11, -11, i16::MAX, i16::MIN] {
        assert_eq!(at(7, power), Reading::NotAvailable, "{power}");
    }
}

#[test]
fn a_multiplier_is_read_in_its_own_order_and_type() {
    let mut scale = scale_from(ScaleKind::Multiplier, DataType::F32);
    scale.from_register = scale.from_register.map(|register| ScaleRegister {
        word_order: WordOrder::LowWordFirst,
        ..register
    });
    let point = Point::new(PointFields {
        scale: Some(scale),
        ..fields(DataType::U16)
    })
    .unwrap();
    let times = |low, high| point.decode(&[10], &[low, high], &mut []).unwrap();
    // 2.5 is 0x4020_0000.
    assert_eq!(times(0, 0x4020), Reading::Good(Value::Float(25.0)));
    assert_eq!(times(0, 0x7FC0), Reading::NotAvailable);
    assert_eq!(
        times(0, 0x7F80),
        Reading::Implausible(Value::Float(f64::INFINITY))
    );
}

#[test]
fn a_point_has_no_value_while_its_scale_register_has_none() {
    let mut scale = scale_from(ScaleKind::PowerOfTen, DataType::I16);
    scale.from_register = scale.from_register.map(|register| ScaleRegister {
        not_available: Some(Number::Integer(1)),
        ..register
    });
    let point = Point::new(PointFields {
        scale: Some(scale),
        ..fields(DataType::U16)
    })
    .unwrap();
    assert_eq!(point.decode(&[5], &[1], &mut []), Ok(Reading::NotAvailable));
    assert_eq!(
        point.decode(&[5], &[2], &mut []),
        Ok(Reading::Good(Value::Float(500.0)))
    );
}

#[test]
fn text_ends_at_the_first_zero_and_drops_trailing_spaces() {
    let mut buffer = [0; 8];
    for (registers, expected) in [
        (&[0x4142, 0x4344][..], "ABCD"),
        (&[0x4142, 0x0043], "AB"),
        (&[0x4120, 0x2020], "A"),
        (&[0x2041, 0x2000], " A"),
        (&[0x4120, 0x0042], "A"),
        (&[0x0000, 0x4142], ""),
        (&[0x2020], ""),
        // Only spaces are dropped.
        (&[0x4109, 0x0A20], "A\t\n"),
        // Only what comes before the zero has to be UTF-8.
        (&[0x4100, 0xFFFF], "A"),
        // The degree sign is two bytes, here in two registers.
        (&[0x41C2, 0xB043], "A\u{b0}C"),
    ] {
        assert_eq!(
            decode_text(registers, &mut buffer),
            Reading::Good(Value::Text(expected)),
            "{registers:04X?}"
        );
    }
    for registers in [&[0xFFFF, 0xFFFF][..], &[0x41C2], &[0x41C2, 0x0000]] {
        assert_eq!(decode_text(registers, &mut buffer), Reading::NotAvailable);
    }
}

#[test]
fn a_bit_table_decodes_a_bit() {
    let coil = Point::new(PointFields::new(DataTable::Coil, Address(3), DataType::Bit)).unwrap();
    for bit in [false, true] {
        assert_eq!(coil.decode_bit(bit), Ok(Reading::Good(Value::Bit(bit))));
    }
    assert_eq!(
        coil.decode(&[1], &[], &mut []),
        Err(DecodeError::WrongTable)
    );
    let register = Point::new(fields(DataType::U16)).unwrap();
    assert_eq!(register.decode_bit(true), Err(DecodeError::WrongTable));
}

#[test]
fn a_slice_of_the_wrong_length_is_an_error() {
    let point = Point::new(fields(DataType::U32)).unwrap();
    for registers in [&[][..], &[1], &[1, 2, 3]] {
        assert_eq!(
            point.decode(registers, &[], &mut []),
            Err(DecodeError::RegisterCount {
                expected: 2,
                actual: registers.len()
            })
        );
    }
    let mut small = [0; 5];
    assert_eq!(
        text(3, ORDERS[0]).decode(&[0; 3], &[], &mut small),
        Err(DecodeError::TextBufferTooSmall {
            required: 6,
            available: 5
        })
    );
}

#[test]
fn a_scale_register_cannot_be_left_out_or_made_up() {
    let scaled = Point::new(PointFields {
        scale: Some(scale_from(ScaleKind::Multiplier, DataType::F32)),
        plausible: Some(Plausible {
            low: Number::Integer(0),
            high: Number::Float(1e9),
        }),
        ..fields(DataType::U16)
    })
    .unwrap();
    for scale_register in [&[][..], &[1], &[1, 2, 3]] {
        assert_eq!(
            scaled.decode(&[1], scale_register, &mut []),
            Err(DecodeError::ScaleRegisterCount {
                expected: 2,
                actual: scale_register.len()
            })
        );
    }
    let plain = Point::new(fields(DataType::U16)).unwrap();
    assert_eq!(
        plain.decode(&[1], &[1], &mut []),
        Err(DecodeError::ScaleRegisterCount {
            expected: 0,
            actual: 1
        })
    );
}
