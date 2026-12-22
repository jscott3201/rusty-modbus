//! Fixed-seed properties: what is read can be written back, and what is written
//! reads back.

mod support;

use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed};
use rusty_modbus_registers::{DataType, Point, PointFields, Reading, Scale, ScaleKind, Value};
use support::{ORDERS, ordered, scale_from};

fn property_config() -> Config {
    Config {
        cases: 1024,
        failure_persistence: None,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(0x5EED_0011_2026_1222),
        ..Config::default()
    }
}

fn integer_types() -> impl Strategy<Value = DataType> {
    select(vec![
        DataType::U16,
        DataType::I16,
        DataType::U32,
        DataType::I32,
        DataType::U64,
        DataType::I64,
    ])
}

/// Mostly ordinary numbers, and some of any size.
fn floats() -> impl Strategy<Value = f64> {
    prop_oneof![-1e5..1e5, -3e19..3e19, any::<f64>()]
}

proptest! {
    #![proptest_config(property_config())]

    #[test]
    fn any_registers_that_hold_a_good_number_can_be_written_back(
        data_type in prop_oneof![integer_types(), select(vec![DataType::F32, DataType::F64])],
        order in select(ORDERS.to_vec()),
        registers in any::<[u16; 4]>(),
    ) {
        let point = Point::new(ordered(data_type, order)).unwrap();
        let registers = &registers[..point.count().into()];
        match support::read(&point, registers) {
            Reading::Good(value) => {
                let mut written = [0; 4];
                let written = &mut written[..point.count().into()];
                prop_assert_eq!(point.encode(value, &[], written), Ok(()));
                prop_assert_eq!(written, registers);
            }
            // Infinite, or not a number.
            _ => prop_assert!(matches!(data_type, DataType::F32 | DataType::F64)),
        }
    }

    #[test]
    fn a_scaled_value_that_is_written_back_gives_the_same_registers(
        data_type in select(vec![DataType::U16, DataType::I16, DataType::U32, DataType::I32]),
        order in select(ORDERS.to_vec()),
        registers in any::<[u16; 2]>(),
        factor in select(vec![1.0, 0.1, 0.01, -0.001, 3.0, 1e6]),
        offset in select(vec![0.0, -273.15, 40.0]),
        power in -10_i16..=10,
    ) {
        let point = Point::new(PointFields {
            scale: Some(Scale {
                factor,
                offset: offset * factor,
                ..scale_from(ScaleKind::PowerOfTen, DataType::I16)
            }),
            ..ordered(data_type, order)
        })
        .unwrap();
        let registers = &registers[..point.count().into()];
        // An offset far larger than one raw step would use up the 53 bits.
        let power = if offset == 0.0 { power } else { power.max(-2) };
        let power = [power.cast_unsigned()];

        let Ok(Reading::Good(value)) = point.decode(registers, &power, &mut []) else {
            return Err(TestCaseError::fail("no plausible range and no not_available"));
        };
        let mut written = [0; 2];
        let written = &mut written[..point.count().into()];
        prop_assert_eq!(point.encode(value, &power, written), Ok(()));
        prop_assert_eq!(written, registers);
    }

    #[test]
    fn a_value_is_refused_or_reads_back_within_half_a_step(
        data_type in integer_types(),
        factor in select(vec![1.0, 0.1, -2.5, 1000.0]),
        value in floats(),
    ) {
        let point = Point::new(PointFields {
            scale: Some(support::scale_by(factor)),
            ..ordered(data_type, ORDERS[0])
        })
        .unwrap();
        let mut registers = [0; 4];
        let registers = &mut registers[..point.count().into()];
        if point.encode(Value::Float(value), &[], registers).is_ok() {
            let Reading::Good(Value::Float(back)) = support::read(&point, registers) else {
                return Err(TestCaseError::fail("a written value must read back"));
            };
            let step = f64::abs(factor) / 2.0;
            let rounding = value.abs() * 4.0 * f64::EPSILON;
            prop_assert!((back - value).abs() <= step + rounding, "{value} became {back}");
        }
    }

    #[test]
    fn text_reads_back_without_its_trailing_spaces(
        order in select(ORDERS.to_vec()),
        length in 1_u16..12,
        text in "[ -~\u{a1}-\u{ff}\u{4e00}-\u{4eff}]{0,24}",
    ) {
        let point = support::text(length, order);
        let mut registers = vec![0; length.into()];
        let written = point.encode(Value::Text(&text), &[], &mut registers);
        prop_assert_eq!(written.is_ok(), text.len() <= usize::from(length) * 2);
        if written.is_ok() {
            let mut buffer = [0; 24];
            prop_assert_eq!(
                point.decode(&registers, &[], &mut buffer),
                Ok(Reading::Good(Value::Text(text.trim_end_matches(' '))))
            );
        }
    }
}
