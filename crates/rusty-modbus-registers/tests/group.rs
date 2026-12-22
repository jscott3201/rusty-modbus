//! Things to read become requests, and the answers become their registers again.

mod support;

use rusty_modbus_registers::{
    DataType, DecodeError, GroupError, Point, PointFields, ReadLimits, ReadRequest, Reading,
    ScaleKind, Span, Value, group_reads,
};
use rusty_modbus_types::{Address, DataTable};
use support::{ORDERS, fields, scale_by, scale_from, with};

use DataTable::{Coil, DiscreteInput, HoldingRegister, InputRegister};

/// Every table, and the most that one request can read from it.
const TABLES: [(DataTable, u16); 4] = [
    (Coil, 2000),
    (DiscreteInput, 2000),
    (InputRegister, 125),
    (HoldingRegister, 125),
];

fn span(table: DataTable, address: u16, count: u16) -> Span {
    Span::new(table, Address(address), count).unwrap()
}

fn holding(address: u16, count: u16) -> Span {
    span(HoldingRegister, address, count)
}

/// Each request, with the places in `wanted` of the things that it covers.
fn requests(wanted: &[Span], limits: ReadLimits) -> Vec<(Span, Vec<usize>)> {
    let mut items: Vec<_> = wanted.iter().copied().zip(0..).collect();
    let covered = |request: ReadRequest<'_, usize>| {
        let mut places: Vec<_> = request.covered.iter().map(|&(_, place)| place).collect();
        places.sort_unstable();
        (request.span, places)
    };
    let requests = group_reads(&mut items, limits).unwrap();
    requests.map(covered).collect()
}

fn refused(wanted: &[Span], limits: ReadLimits) -> GroupError {
    let mut items: Vec<_> = wanted.iter().map(|&span| (span, ())).collect();
    let before = items.clone();
    let error = group_reads(&mut items, limits).expect_err("this breaks a limit");
    assert_eq!(items, before, "a refused slice keeps its order");
    error
}

#[test]
fn a_span_has_a_count_and_ends_at_the_last_address() {
    for (address, count) in [(0, 1), (0, u16::MAX), (1, u16::MAX), (65535, 1), (65532, 4)] {
        let span = Span::new(InputRegister, Address(address), count).unwrap();
        assert_eq!(span.table(), InputRegister);
        assert_eq!((span.address(), span.count()), (Address(address), count));
    }
    for (address, count) in [(0, 0), (65535, 0), (65535, 2), (65532, 5), (2, u16::MAX)] {
        assert_eq!(Span::new(InputRegister, Address(address), count), None);
    }
}

#[test]
fn a_point_gives_its_span_and_that_of_its_scale_register() {
    let plain = Point::new(with(fields(DataType::F64), |it| {
        it.address = Address(65532)
    }))
    .unwrap();
    assert_eq!(plain.span(), holding(65532, 4));
    assert_eq!(plain.scale_register_span(), None);
    assert_eq!(support::text(7, ORDERS[0]).span(), holding(0, 7));
    let bit = Point::new(PointFields::new(Coil, Address(9), DataType::Bit)).unwrap();
    assert_eq!(bit.span(), span(Coil, 9, 1));

    let mut scale = scale_from(ScaleKind::Multiplier, DataType::F32);
    scale.from_register.as_mut().unwrap().table = InputRegister;
    let scaled = Point::new(with(fields(DataType::U16), |it| it.scale = Some(scale))).unwrap();
    assert_eq!(scaled.span(), holding(0, 1));
    assert_eq!(
        scaled.scale_register_span(),
        Some(span(InputRegister, 100, 2))
    );
}

#[test]
fn a_request_reaches_the_limit_and_not_one_past_it() {
    let protocol = ReadLimits::new(0);
    let smaller = with(protocol, |it| {
        it.max_registers = 10;
        it.max_bits = 33;
    });
    for (table, protocol_maximum) in TABLES {
        let smaller_maximum = if protocol_maximum == 125 { 10 } else { 33 };
        for (limits, maximum) in [(protocol, protocol_maximum), (smaller, smaller_maximum)] {
            let long = span(table, 7, maximum - 2);
            let next = 7 + maximum - 2;
            assert_eq!(
                requests(&[long, span(table, next, 2)], limits),
                [(span(table, 7, maximum), vec![0, 1])]
            );
            assert_eq!(
                requests(&[long, span(table, next, 3)], limits),
                [(long, vec![0]), (span(table, next, 3), vec![1])]
            );
        }
    }
}

#[test]
fn a_thing_longer_than_the_largest_request_is_refused_before_any_request() {
    let smaller = with(ReadLimits::new(0), |it| {
        it.max_registers = 10;
        it.max_bits = 33;
    });
    for (table, protocol_maximum) in TABLES {
        let smaller_maximum = if protocol_maximum == 125 { 10 } else { 33 };
        for (limits, maximum) in [
            (ReadLimits::new(0), protocol_maximum),
            (smaller, smaller_maximum),
        ] {
            let longest = span(table, 50, maximum);
            assert_eq!(requests(&[longest], limits), [(longest, vec![0])]);

            let too_long = span(table, 50, maximum + 1);
            assert_eq!(
                refused(&[longest, too_long, span(table, 0, maximum + 2)], limits),
                GroupError::TooLong {
                    span: too_long,
                    maximum
                }
            );
        }
    }
}

#[test]
fn a_limit_of_zero_or_above_the_protocol_is_refused() {
    let registers = |maximum| with(ReadLimits::new(0), |it| it.max_registers = maximum);
    let bits = |maximum| with(ReadLimits::new(0), |it| it.max_bits = maximum);
    for limits in [registers(1), registers(125), bits(1), bits(2000)] {
        assert_eq!(requests(&[], limits), []);
    }
    // Even when there is nothing to read from such a table.
    for (limits, field) in [
        (registers(0), "max_registers"),
        (registers(126), "max_registers"),
        (registers(u16::MAX), "max_registers"),
        (bits(0), "max_bits"),
        (bits(2001), "max_bits"),
        (bits(u16::MAX), "max_bits"),
    ] {
        assert_eq!(refused(&[], limits), GroupError::OutOfRange(field));
    }
}

#[test]
fn a_gap_is_bridged_up_to_the_limit_and_not_one_past_it() {
    for (table, _) in TABLES {
        let first = span(table, 20, 3);
        for max_gap in [0, 1, 6] {
            let limits = ReadLimits::new(max_gap);
            // The next free address is 23.
            let reached = span(table, 23 + max_gap, 2);
            assert_eq!(
                requests(&[first, reached], limits),
                [(span(table, 20, 5 + max_gap), vec![0, 1])]
            );
            let too_far = span(table, 24 + max_gap, 2);
            assert_eq!(
                requests(&[first, too_far], limits),
                [(first, vec![0]), (too_far, vec![1])]
            );
        }
    }
}

#[test]
fn a_value_that_would_straddle_the_limit_starts_a_new_request() {
    let at = |address| {
        let integer = with(fields(DataType::U64), |it| it.address = Address(address));
        Point::new(integer).unwrap().span()
    };
    let text = |address| {
        let text = with(fields(DataType::Text), |it| {
            it.address = Address(address);
            it.length = Some(20);
        });
        Point::new(text).unwrap().span()
    };
    let before = |count| holding(0, count);
    let limits = ReadLimits::new(0);

    for (fits, straddles) in [
        ([before(121), at(121)], [before(122), at(122)]),
        ([before(105), text(105)], [before(106), text(106)]),
    ] {
        assert_eq!(requests(&fits, limits), [(holding(0, 125), vec![0, 1])]);
        assert_eq!(
            requests(&straddles, limits),
            [(straddles[0], vec![0]), (straddles[1], vec![1])]
        );
    }
}

#[test]
fn a_short_thing_inside_a_long_one_does_not_end_the_request() {
    // The last thing touches the first one, but is far from the one between them.
    let wanted = [holding(0, 10), holding(2, 1), holding(10, 2)];
    assert_eq!(
        requests(&wanted, ReadLimits::new(0)),
        [(holding(0, 12), vec![0, 1, 2])]
    );
    assert_eq!(
        requests(&wanted[..2], ReadLimits::new(0)),
        [(holding(0, 10), vec![0, 1])]
    );
}

#[test]
fn overlapping_and_repeated_things_share_a_request() {
    let wanted = [
        holding(5, 1),
        holding(3, 4),
        holding(5, 1),
        holding(5, 4),
        holding(3, 4),
    ];
    assert_eq!(
        requests(&wanted, ReadLimits::new(0)),
        [(holding(3, 6), vec![0, 1, 2, 3, 4])]
    );
}

#[test]
fn things_at_one_address_stay_together_at_the_limit() {
    // One register at 100 would still fit in the first request, but 30 do not.
    let wanted = [
        holding(100, 1),
        holding(0, 10),
        holding(100, 30),
        holding(100, 1),
    ];
    assert_eq!(
        requests(&wanted, ReadLimits::new(u16::MAX)),
        [(holding(0, 10), vec![1]), (holding(100, 30), vec![0, 2, 3])]
    );
}

#[test]
fn things_that_overlap_across_the_limit_are_each_read_whole() {
    let wanted = [holding(0, 100), holding(99, 27)];
    assert_eq!(
        requests(&wanted, ReadLimits::new(0)),
        [(wanted[0], vec![0]), (wanted[1], vec![1])]
    );
}

#[test]
fn unsorted_things_from_every_table_are_grouped_by_table() {
    let mut wanted = Vec::new();
    for address in [31, 10, 30, 11] {
        wanted.extend(TABLES.map(|(table, _)| span(table, address, 1)));
    }
    let requests = requests(&wanted, ReadLimits::new(5));
    assert_eq!(requests.len(), 8);
    for (n, (table, _)) in TABLES.into_iter().enumerate() {
        let of_table: Vec<_> = requests
            .iter()
            .filter(|(span, _)| span.table() == table)
            .collect();
        assert_eq!(
            of_table,
            [
                &(span(table, 10, 2), vec![n + 4, n + 12]),
                &(span(table, 30, 2), vec![n, n + 8])
            ]
        );
    }
}

#[test]
fn nothing_gives_no_request_and_one_thing_gives_one() {
    assert_eq!(requests(&[], ReadLimits::new(0)), []);
    for only in [holding(0, 1), holding(65535, 1), span(Coil, 40, 3)] {
        assert_eq!(requests(&[only], ReadLimits::new(9)), [(only, vec![0])]);
    }
}

#[test]
fn requests_reach_the_last_address() {
    let last = [holding(65535, 1), holding(65411, 124)];
    assert_eq!(
        requests(&last, ReadLimits::new(0)),
        [(holding(65411, 125), vec![0, 1])]
    );
    let last = [span(Coil, 65535, 1), span(Coil, 63536, 1)];
    assert_eq!(
        requests(&last, ReadLimits::new(1998)),
        [(span(Coil, 63536, 2000), vec![0, 1])]
    );
    // All 65536 addresses together are more than a count can say.
    let ends = [holding(65535, 1), holding(0, 1)];
    assert_eq!(
        requests(&ends, ReadLimits::new(u16::MAX)),
        [(ends[1], vec![1]), (ends[0], vec![0])]
    );
}

#[test]
fn part_gives_only_what_the_answer_holds() {
    let read = holding(10, 4);
    let answer = [100, 101, 102, 103];
    let part = |wanted| read.part(&answer, wanted);
    assert_eq!(part(read), Some(&answer[..]));
    assert_eq!(part(holding(10, 1)), Some(&answer[..1]));
    assert_eq!(part(holding(11, 2)), Some(&answer[1..3]));
    assert_eq!(part(holding(13, 1)), Some(&answer[3..]));

    for (address, count) in [
        (9, 1),
        (9, 2),
        (13, 2),
        (14, 1),
        (15, 1),
        (9, 6),
        (0, 65535),
    ] {
        assert_eq!(part(holding(address, count)), None, "{address} {count}");
    }
    assert_eq!(part(span(InputRegister, 11, 2)), None);

    let longer = [100, 101, 102, 103, 104];
    for answer in [&longer[..0], &longer[..3], &longer[..]] {
        assert_eq!(read.part(answer, holding(10, 1)), None);
    }
    let bits = [false, true, false];
    assert_eq!(
        span(Coil, 65533, 3).part(&bits, span(Coil, 65534, 1)),
        Some(&[true][..])
    );
}

/// A device that holds a different number at every address of every table.
fn register(table: DataTable, address: u16) -> u16 {
    let salt = if table == InputRegister { 40503 } else { 25717 };
    address.wrapping_mul(salt).rotate_left(3)
}

fn read_registers(span: Span) -> Vec<u16> {
    let addresses = (span.address().0..=u16::MAX).take(span.count().into());
    addresses
        .map(|address| register(span.table(), address))
        .collect()
}

#[test]
fn points_decode_from_a_request_as_they_do_alone() {
    let at = |table, address, data_type| {
        with(fields(data_type), |it| {
            it.table = table;
            it.address = Address(address);
        })
    };
    // Scaled by two registers far away in the other table.
    let mut far = scale_from(ScaleKind::Multiplier, DataType::U32);
    let from_register = far.from_register.as_mut().unwrap();
    from_register.table = InputRegister;
    from_register.address = Address(65534);
    let points = [
        with(at(HoldingRegister, 300, DataType::I32), |it| {
            it.scale = Some(far);
        }),
        with(at(HoldingRegister, 12, DataType::U16), |it| {
            it.mask = Some(0x0FF0);
        }),
        with(at(HoldingRegister, 12, DataType::Bit), |it| {
            it.mask = Some(0x8000);
        }),
        with(at(HoldingRegister, 10, DataType::U64), |it| {
            (it.word_order, it.byte_order) = (Some(ORDERS[1].0), Some(ORDERS[1].1));
        }),
        with(at(InputRegister, 12, DataType::I16), |it| {
            it.scale = Some(scale_by(0.1));
        }),
        at(InputRegister, 65532, DataType::U32),
    ]
    .map(|fields| Point::new(fields).unwrap());

    let mut wanted: Vec<_> = points
        .iter()
        .flat_map(|point| [Some(point.span()), point.scale_register_span()])
        .flatten()
        .map(|span| (span, ()))
        .collect();
    assert_eq!(wanted.len(), 7);
    let answers: Vec<_> = group_reads(&mut wanted, ReadLimits::new(4))
        .unwrap()
        .map(|request| (request.span, read_registers(request.span)))
        .collect();
    let spans: Vec<_> = answers.iter().map(|&(span, _)| span).collect();
    assert_eq!(
        spans,
        [
            span(InputRegister, 12, 1),
            span(InputRegister, 65532, 4),
            holding(10, 4),
            holding(300, 2)
        ]
    );

    for point in &points {
        let grouped = |span| {
            let mut parts = answers
                .iter()
                .filter_map(|(read, answer)| read.part(answer, span));
            let part = parts.next().unwrap();
            assert_eq!(parts.next(), None);
            part
        };
        let scale = point.scale_register_span();
        let from_requests =
            point.decode(grouped(point.span()), scale.map_or(&[], grouped), &mut []);
        let alone = point.decode(
            &read_registers(point.span()),
            &scale.map_or(vec![], read_registers),
            &mut [],
        );
        assert!(matches!(alone, Ok(Reading::Good(_))), "{alone:?}");
        assert_eq!(from_requests, alone);
    }

    // A scale register that nobody read is an error, not a value without its scale.
    assert_eq!(
        points[0].decode(&read_registers(points[0].span()), &[], &mut []),
        Err(DecodeError::ScaleRegisterCount {
            expected: 2,
            actual: 0
        })
    );
}

#[test]
fn bits_decode_from_a_request() {
    let points = [17, 3, 9].map(|address| {
        Point::new(PointFields::new(
            DiscreteInput,
            Address(address),
            DataType::Bit,
        ))
        .unwrap()
    });
    let mut wanted = points.each_ref().map(|point| (point.span(), point));
    let mut requests = group_reads(&mut wanted, ReadLimits::new(7)).unwrap();
    assert_eq!(requests.clone().count(), 1);
    let request = requests.next().unwrap();
    assert_eq!(request.span, span(DiscreteInput, 3, 15));
    assert_eq!(requests.next(), None);

    // Only input 9 is on.
    let answer: Vec<_> = (3..18).map(|address| address == 9).collect();
    for &(span, point) in request.covered {
        let &[bit] = request.span.part(&answer, span).unwrap() else {
            panic!("a bit is one long");
        };
        assert_eq!(
            point.decode_bit(bit),
            Ok(Reading::Good(Value::Bit(span.address() == Address(9))))
        );
    }
}

#[test]
fn an_error_says_what_is_wrong() {
    let limits = with(ReadLimits::new(0), |it| it.max_registers = 8);
    assert_eq!(
        refused(&[holding(40, 9)], limits).to_string(),
        "too long for one request: 9 from address 40 in HoldingRegister (maximum 8)"
    );
    let limits = with(limits, |it| it.max_registers = 0);
    assert_eq!(
        refused(&[], limits).to_string(),
        "`max_registers` is out of range"
    );
}
