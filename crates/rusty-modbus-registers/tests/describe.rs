//! The rules that a description must keep, one test for each refusal in ADR 0011.

mod support;

use rusty_modbus_registers::{
    ByteOrder, DataType, Number, Plausible, Point, PointError, PointFields, Scale, ScaleKind,
    ScaleRegister, WordOrder,
};
use rusty_modbus_types::{Address, DataTable};
use support::{fields, floats, integers, scale_by, scale_from};

const NUMBERS: [DataType; 8] = [
    DataType::U16,
    DataType::I16,
    DataType::U32,
    DataType::I32,
    DataType::U64,
    DataType::I64,
    DataType::F32,
    DataType::F64,
];

fn refused(fields: PointFields) -> PointError {
    Point::new(fields).expect_err("this description breaks a rule")
}

#[test]
fn accepts_each_kind_of_point_with_every_field_that_applies() {
    for table in [DataTable::Coil, DataTable::DiscreteInput] {
        let point = Point::new(PointFields::new(table, Address(9), DataType::Bit)).unwrap();
        assert_eq!((point.count(), point.scale_register_count()), (1, 0));
    }
    for table in [DataTable::InputRegister, DataTable::HoldingRegister] {
        let bit = PointFields {
            table,
            mask: Some(0x8000),
            not_available: Some(Number::Integer(0xFFFF)),
            ..fields(DataType::Bit)
        };
        assert_eq!(Point::new(bit).unwrap().fields(), &bit);
        for data_type in NUMBERS {
            let unsigned = matches!(data_type, DataType::U16 | DataType::U32 | DataType::U64);
            let number = PointFields {
                table,
                mask: unsigned.then_some(0x0FF0),
                scale: Some(scale_from(ScaleKind::PowerOfTen, DataType::I16)),
                plausible: Some(integers(0, 100)),
                not_available: Some(Number::Integer(0)),
                ..fields(data_type)
            };
            let point = Point::new(number).unwrap();
            assert_eq!(point.fields(), &number);
            assert_eq!(point.scale_register_count(), 1);
        }
    }
    assert_eq!(support::text(7, support::ORDERS[0]).count(), 7);
}

#[test]
fn counts_the_registers_of_each_type() {
    for (data_type, count) in NUMBERS.into_iter().zip([1, 1, 2, 2, 4, 4, 2, 4]) {
        assert_eq!(Point::new(fields(data_type)).unwrap().count(), count);
        let scaled = PointFields {
            scale: Some(scale_from(ScaleKind::Multiplier, data_type)),
            ..fields(DataType::U16)
        };
        assert_eq!(Point::new(scaled).unwrap().scale_register_count(), count);
    }
}

#[test]
fn refuses_a_point_in_a_register_table_without_both_orders() {
    for data_type in [DataType::U16, DataType::F64, DataType::Text, DataType::Bit] {
        let complete = PointFields {
            length: (data_type == DataType::Text).then_some(1),
            mask: (data_type == DataType::Bit).then_some(1),
            ..fields(data_type)
        };
        assert!(Point::new(complete).is_ok());
        assert_eq!(
            refused(PointFields {
                word_order: None,
                ..complete
            }),
            PointError::Missing("word_order")
        );
        assert_eq!(
            refused(PointFields {
                byte_order: None,
                ..complete
            }),
            PointError::Missing("byte_order")
        );
    }
}

#[test]
fn refuses_a_text_without_length_and_a_register_bit_without_mask() {
    assert_eq!(
        refused(fields(DataType::Text)),
        PointError::Missing("length")
    );
    assert_eq!(refused(fields(DataType::Bit)), PointError::Missing("mask"));
}

#[test]
fn refuses_a_length_of_zero() {
    let empty = PointFields {
        length: Some(0),
        ..fields(DataType::Text)
    };
    assert_eq!(refused(empty), PointError::OutOfRange("length"));
}

#[test]
fn refuses_every_other_field_and_type_in_a_bit_table() {
    for table in [DataTable::Coil, DataTable::DiscreteInput] {
        let bit = PointFields::new(table, Address(0), DataType::Bit);
        for (fields, name) in [
            (
                PointFields {
                    length: Some(1),
                    ..bit
                },
                "length",
            ),
            (
                PointFields {
                    word_order: Some(WordOrder::HighWordFirst),
                    ..bit
                },
                "word_order",
            ),
            (
                PointFields {
                    byte_order: Some(ByteOrder::HighByteFirst),
                    ..bit
                },
                "byte_order",
            ),
            (
                PointFields {
                    mask: Some(1),
                    ..bit
                },
                "mask",
            ),
            (
                PointFields {
                    scale: Some(Scale::default()),
                    ..bit
                },
                "scale",
            ),
            (
                PointFields {
                    plausible: Some(integers(0, 1)),
                    ..bit
                },
                "plausible",
            ),
            (
                PointFields {
                    not_available: Some(Number::Integer(1)),
                    ..bit
                },
                "not_available",
            ),
        ] {
            assert_eq!(refused(fields), PointError::DoesNotApply(name));
        }
        for data_type in NUMBERS.into_iter().chain([DataType::Text]) {
            assert_eq!(
                refused(PointFields { data_type, ..bit }),
                PointError::DataType("data_type")
            );
        }
    }
}

#[test]
fn refuses_fields_that_do_not_apply_in_a_register_table() {
    let text = PointFields {
        length: Some(1),
        ..fields(DataType::Text)
    };
    let bit = PointFields {
        mask: Some(1),
        ..fields(DataType::Bit)
    };
    for not_a_number in [text, bit] {
        assert_eq!(
            refused(PointFields {
                scale: Some(Scale::default()),
                ..not_a_number
            }),
            PointError::DoesNotApply("scale")
        );
        assert_eq!(
            refused(PointFields {
                plausible: Some(integers(0, 1)),
                ..not_a_number
            }),
            PointError::DoesNotApply("plausible")
        );
    }
    assert_eq!(
        refused(PointFields {
            not_available: Some(Number::Integer(0)),
            ..text
        }),
        PointError::DoesNotApply("not_available")
    );
    for data_type in NUMBERS.into_iter().chain([DataType::Bit]) {
        let with_length = PointFields {
            length: Some(1),
            ..fields(data_type)
        };
        assert_eq!(refused(with_length), PointError::DoesNotApply("length"));
    }
    for data_type in [
        DataType::I16,
        DataType::I32,
        DataType::I64,
        DataType::F32,
        DataType::F64,
    ] {
        let masked = PointFields {
            mask: Some(1),
            ..fields(data_type)
        };
        assert_eq!(refused(masked), PointError::DoesNotApply("mask"));
    }
    let masked_text = PointFields {
        mask: Some(1),
        ..text
    };
    assert_eq!(refused(masked_text), PointError::DoesNotApply("mask"));
}

#[test]
fn refuses_a_mask_that_is_not_one_run_or_does_not_fit() {
    let masked = |data_type, mask| {
        Point::new(PointFields {
            mask: Some(mask),
            ..fields(data_type)
        })
        .map(|_| ())
    };
    for mask in [0x0001, 0x8000, 0x0FF0, 0xFFFF] {
        assert_eq!(masked(DataType::U16, mask), Ok(()));
    }
    for mask in [0, 0b101, 0xF0F0, 0x1_0000, 0x1_8000] {
        assert_eq!(masked(DataType::U16, mask), Err(PointError::Mask));
    }
    assert_eq!(masked(DataType::U32, 0xFFFF_0000), Ok(()));
    assert_eq!(masked(DataType::U32, 1 << 32), Err(PointError::Mask));
    assert_eq!(masked(DataType::U64, 1 << 63), Ok(()));
    assert_eq!(masked(DataType::U64, u64::MAX), Ok(()));
    assert_eq!(masked(DataType::Bit, 0x8000), Ok(()));
    for mask in [0, 0b11, 0x1_0000] {
        assert_eq!(masked(DataType::Bit, mask), Err(PointError::Mask));
    }
}

#[test]
fn refuses_a_factor_of_zero_and_numbers_that_are_not_finite() {
    let scaled = |scale| {
        refused(PointFields {
            scale: Some(scale),
            ..fields(DataType::U16)
        })
    };
    assert_eq!(scaled(scale_by(0.0)), PointError::ZeroFactor);
    assert_eq!(scaled(scale_by(-0.0)), PointError::ZeroFactor);
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            scaled(scale_by(number)),
            PointError::NotFinite("scale.factor")
        );
        assert_eq!(
            scaled(Scale {
                offset: number,
                ..Scale::default()
            }),
            PointError::NotFinite("scale.offset")
        );
        for (plausible, name) in [
            (floats(number, 1.0), "plausible.low"),
            (floats(1.0, number), "plausible.high"),
        ] {
            assert_eq!(
                refused(PointFields {
                    plausible: Some(plausible),
                    ..fields(DataType::F64)
                }),
                PointError::NotFinite(name)
            );
        }
        assert_eq!(
            refused(PointFields {
                not_available: Some(Number::Float(number)),
                ..fields(DataType::F64)
            }),
            PointError::NotFinite("not_available")
        );
    }
}

#[test]
fn refuses_low_above_high_and_compares_them_exactly() {
    let bounded = |low, high| {
        Point::new(PointFields {
            plausible: Some(Plausible { low, high }),
            ..fields(DataType::U64)
        })
        .map(|_| ())
    };
    assert_eq!(bounded(Number::Integer(5), Number::Integer(5)), Ok(()));
    assert_eq!(
        bounded(Number::Integer(6), Number::Integer(5)),
        Err(PointError::LowAboveHigh)
    );
    assert_eq!(
        bounded(Number::Float(5.5), Number::Integer(5)),
        Err(PointError::LowAboveHigh)
    );
    // As floats, these two are equal.
    let two_to_53 = 9_007_199_254_740_992;
    assert_eq!(
        bounded(
            Number::Integer(two_to_53 + 1),
            Number::Float(9_007_199_254_740_992.0)
        ),
        Err(PointError::LowAboveHigh)
    );
    // A bound over 64 bits could not be saved.
    assert_eq!(
        bounded(Number::Integer(0), Number::Integer(1 << 64)),
        Err(PointError::OutOfRange("plausible.high"))
    );
    assert_eq!(
        bounded(
            Number::Integer(i128::from(i64::MIN) - 1),
            Number::Integer(0)
        ),
        Err(PointError::OutOfRange("plausible.low"))
    );
}

#[test]
fn refuses_a_point_that_runs_past_the_last_address() {
    for (data_type, last) in [
        (DataType::U16, 65535),
        (DataType::U32, 65534),
        (DataType::F64, 65532),
    ] {
        let at = |address| PointFields {
            address: Address(address),
            ..fields(data_type)
        };
        assert!(Point::new(at(last)).is_ok());
        if last < 65535 {
            assert_eq!(
                refused(at(last + 1)),
                PointError::PastLastAddress("address")
            );
        }
    }
    let text = |address, length| PointFields {
        address: Address(address),
        length: Some(length),
        ..fields(DataType::Text)
    };
    assert!(Point::new(text(1, 65535)).is_ok());
    assert_eq!(
        refused(text(2, 65535)),
        PointError::PastLastAddress("address")
    );
}

#[test]
fn refuses_a_not_available_that_the_type_cannot_hold() {
    let sentinel = |data_type, number| {
        Point::new(PointFields {
            mask: (data_type == DataType::Bit).then_some(1),
            not_available: Some(number),
            ..fields(data_type)
        })
        .map(|_| ())
    };
    for (data_type, low, high) in [
        (DataType::Bit, 0, 0xFFFF),
        (DataType::U16, 0, 0xFFFF),
        (DataType::I16, -0x8000, 0x7FFF),
        (DataType::U32, 0, 0xFFFF_FFFF),
        (DataType::I32, -0x8000_0000, 0x7FFF_FFFF),
        (DataType::U64, 0, 0xFFFF_FFFF_FFFF_FFFF),
        (DataType::I64, -0x8000_0000_0000_0000, 0x7FFF_FFFF_FFFF_FFFF),
    ] {
        assert_eq!(sentinel(data_type, Number::Integer(low)), Ok(()));
        assert_eq!(sentinel(data_type, Number::Integer(high)), Ok(()));
        for number in [
            Number::Integer(low - 1),
            Number::Integer(high + 1),
            Number::Float(1.0),
        ] {
            assert_eq!(
                sentinel(data_type, number),
                Err(PointError::OutOfRange("not_available"))
            );
        }
    }
    // A float type takes an integer too, because a saved -9999 has no point.
    assert_eq!(sentinel(DataType::F32, Number::Integer(-9999)), Ok(()));
    assert_eq!(sentinel(DataType::F32, Number::Float(-9999.9)), Ok(()));
    assert_eq!(
        sentinel(DataType::F32, Number::Float(1e39)),
        Err(PointError::OutOfRange("not_available"))
    );
    assert_eq!(sentinel(DataType::F64, Number::Float(1e39)), Ok(()));
}

#[test]
fn refuses_a_scale_register_that_breaks_a_rule() {
    let check = |register| {
        Point::new(PointFields {
            scale: Some(Scale {
                from_register: Some(register),
                ..Scale::default()
            }),
            ..fields(DataType::I16)
        })
        .map(|_| ())
    };
    let register = |kind, data_type| scale_from(kind, data_type).from_register.unwrap();
    let no_such_type = Err(PointError::DataType("scale.from_register.data_type"));

    for kind in [ScaleKind::PowerOfTen, ScaleKind::Multiplier] {
        for data_type in [DataType::Bit, DataType::Text] {
            assert_eq!(check(register(kind, data_type)), no_such_type);
        }
        for table in [DataTable::Coil, DataTable::DiscreteInput] {
            let bit_table = ScaleRegister {
                table,
                ..register(kind, DataType::I16)
            };
            assert_eq!(check(bit_table), no_such_type);
        }
    }
    for data_type in [DataType::F32, DataType::F64] {
        assert_eq!(check(register(ScaleKind::Multiplier, data_type)), Ok(()));
        assert_eq!(
            check(register(ScaleKind::PowerOfTen, data_type)),
            no_such_type
        );
    }
    let scale_factor = register(ScaleKind::PowerOfTen, DataType::I32);
    assert_eq!(
        check(ScaleRegister {
            address: Address(65535),
            ..scale_factor
        }),
        Err(PointError::PastLastAddress("scale.from_register.address"))
    );
    assert_eq!(
        check(ScaleRegister {
            not_available: Some(Number::Integer(1 << 31)),
            ..scale_factor
        }),
        Err(PointError::OutOfRange("scale.from_register.not_available"))
    );
}

#[test]
fn errors_name_the_saved_field() {
    let error = refused(fields(DataType::Text));
    assert_eq!(error.to_string(), "this point needs `length`");
    let error: Box<dyn std::error::Error> = Box::new(PointError::DoesNotApply("mask"));
    assert_eq!(error.to_string(), "`mask` does not apply to this point");
}
