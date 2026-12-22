//! Fixed-seed properties: what is read can be written back, what is written reads
//! back, and grouped requests keep every rule.

mod support;

use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed};
use rusty_modbus_registers::{
    DataType, Point, ReadLimits, Reading, ScaleKind, Span, Value, group_reads,
};
use rusty_modbus_types::{Address, DataTable};
use support::{ORDERS, ordered, scale_from, with};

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

fn limits() -> impl Strategy<Value = ReadLimits> {
    let registers = prop_oneof![1_u16..=8, 1_u16..=125];
    let bits = prop_oneof![1_u16..=8, 1_u16..=2000];
    let gap = prop_oneof![Just(0), 0_u16..12, any::<u16>()];
    (registers, bits, gap).prop_map(|(max_registers, max_bits, max_gap)| {
        with(ReadLimits::new(max_gap), |it| {
            it.max_registers = max_registers;
            it.max_bits = max_bits;
        })
    })
}

fn is_bit_table(table: DataTable) -> bool {
    matches!(table, DataTable::Coil | DataTable::DiscreteInput)
}

/// Limits, and things that keep them. Most are close together, near either end of the
/// address range, so that they share requests.
fn limits_and_things() -> impl Strategy<Value = (ReadLimits, Vec<Span>)> {
    let table = select(vec![
        DataTable::Coil,
        DataTable::DiscreteInput,
        DataTable::InputRegister,
        DataTable::HoldingRegister,
    ]);
    let near = prop_oneof![0_u16..40, 0_u16..400, any::<u16>()];
    let count = prop_oneof![1_u16..=4, 1..=u16::MAX];
    let thing = (table, near, any::<bool>(), count);
    (limits(), prop::collection::vec(thing, 0..60)).prop_map(|(limits, things)| {
        let fit = |(table, near, from_the_end, count)| {
            let address: u16 = if from_the_end { u16::MAX - near } else { near };
            let maximum = if is_bit_table(table) {
                limits.max_bits
            } else {
                limits.max_registers
            };
            let room = (u16::MAX - address).saturating_add(1);
            let count = (count - 1) % maximum.min(room) + 1;
            Span::new(table, Address(address), count).unwrap()
        };
        (limits, things.into_iter().map(fit).collect())
    })
}

/// The addresses of a span, the last one not included.
fn ends(span: Span) -> (u32, u32) {
    let start = span.address().0.into();
    (start, start + u32::from(span.count()))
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
        let point = Point::new(with(ordered(data_type, order), |it| it.scale = Some(with(scale_from(ScaleKind::PowerOfTen, DataType::I16), |it| { it.factor = factor; it.offset = offset * factor; }))))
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
        let point = Point::new(with(ordered(data_type, ORDERS[0]), |it| it.scale = Some(support::scale_by(factor))))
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
    fn text_is_refused_or_reads_back_as_it_was(
        order in select(ORDERS.to_vec()),
        length in 1_u16..12,
        text in "[ -~\u{a1}-\u{ff}\u{4e00}-\u{4eff}]{0,24}",
    ) {
        let point = support::text(length, order);
        let mut registers = vec![0; length.into()];
        let written = point.encode(Value::Text(&text), &[], &mut registers);
        let fits = text.len() <= usize::from(length) * 2;
        prop_assert_eq!(written.is_ok(), fits && !text.ends_with(' '));
        if written.is_ok() {
            let mut buffer = [0; 24];
            prop_assert_eq!(
                point.decode(&registers, &[], &mut buffer),
                Ok(Reading::Good(Value::Text(&text)))
            );
        }
    }

    #[test]
    fn requests_cover_everything_once_within_the_limits(
        (limits, things) in limits_and_things(),
    ) {
        let mut wanted: Vec<_> = things.iter().copied().zip(0..).collect();
        let requests: Vec<_> = group_reads(&mut wanted, limits).unwrap().collect();

        let mut times_covered = vec![0; things.len()];
        for request in &requests {
            let table = request.span.table();
            let maximum = if is_bit_table(table) { limits.max_bits } else { limits.max_registers };
            prop_assert!(request.span.count() <= maximum);

            let (start, end) = ends(request.span);
            let answer: Vec<_> = (start..end).collect();
            // The request starts and ends with something wanted, and no gap in it is
            // too wide.
            let mut wanted_up_to = start;
            for &(thing, index) in request.covered {
                times_covered[index] += 1;
                prop_assert_eq!(thing, things[index]);
                prop_assert_eq!(thing.table(), table);
                let (thing_start, thing_end) = ends(thing);
                let expected: Vec<_> = (thing_start..thing_end).collect();
                prop_assert_eq!(request.span.part(&answer, thing), Some(&expected[..]));
                prop_assert!(thing_start <= wanted_up_to + u32::from(limits.max_gap));
                wanted_up_to = wanted_up_to.max(thing_end);
            }
            prop_assert_eq!(ends(request.covered[0].0).0, start);
            prop_assert_eq!(wanted_up_to, end);
        }
        prop_assert!(times_covered.iter().all(|&times| times == 1));

        // Two requests share an address only where two things overlap in part.
        for (index, one) in requests.iter().enumerate() {
            for later in &requests[index + 1..] {
                let shared = one.span.table() == later.span.table()
                    && ends(later.span).0 < ends(one.span).1;
                let in_part = one.covered.iter().any(|&(thing, _)| {
                    later.covered.iter().any(|&(other, _)| {
                        let ((start, end), (other_start, other_end)) = (ends(thing), ends(other));
                        start < other_start && other_start < end && end < other_end
                    })
                });
                prop_assert!(!shared || in_part, "{one:?} and {later:?} share addresses");
            }
        }

        for pair in requests.windows(2) {
            let (one, next) = (pair[0].span, pair[1].span);
            if one.table() == next.table() {
                let maximum =
                    if is_bit_table(one.table()) { limits.max_bits } else { limits.max_registers };
                let ((start, end), (next_start, next_end)) = (ends(one), ends(next));
                prop_assert!(start < next_start, "in order of address");
                prop_assert!(
                    next_end.max(end) - start > maximum.into()
                        || next_start > end + u32::from(limits.max_gap),
                    "{one:?} and {next:?} fit in one request"
                );
            } else {
                let later = requests.iter().skip_while(|it| it.span != next);
                let tables: Vec<_> = later.map(|it| it.span.table()).collect();
                prop_assert!(!tables.contains(&one.table()), "one table comes together");
            }
        }
    }
}
