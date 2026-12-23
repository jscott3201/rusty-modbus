//! Each limit of a request, at it and one past it.

use rusty_modbus_core::server::Destination;

use crate::support::{
    Device, UNIT_ID, answer_to, ask, code_of, fields, file_request, group, read_write, write,
};

/// Checks requests that must succeed, and then requests with the code that they must give.
/// Nothing that fails may reach the store.
#[track_caller]
fn check(good: &[Vec<u8>], bad: &[(Vec<u8>, u8)]) {
    let mut device = Device::default();
    device.files.insert(1, vec![0; 10_000]);
    device.files.insert(0xFFFF, vec![0; 10_000]);
    for request in good {
        assert_eq!(code_of(&mut device, request), 0, "{request:x?}");
        assert!(!device.take_calls().is_empty(), "{request:x?}");
    }
    for (request, code) in bad {
        assert_eq!(code_of(&mut device, request), *code, "{request:x?}");
        assert_eq!(device.calls, [""; 0], "{request:x?}");
    }
}

/// The request with its last byte gone, and with one more.
fn wrong_lengths(request: &[u8]) -> [(Vec<u8>, u8); 2] {
    [
        (request[..request.len() - 1].to_vec(), 0x03),
        ([request, &[0]].concat(), 0x03),
    ]
}

#[test]
fn reads_have_a_count_and_a_last_address() {
    for (function_code, most) in [(0x01, 2000), (0x02, 2000), (0x03, 125), (0x04, 125)] {
        let read = |address, count| fields(function_code, &[address, count]);
        let last = 0xFFFF - most + 1;
        check(
            &[read(0, 1), read(0, most), read(last, most), read(0xFFFF, 1)],
            &[
                (read(0, 0), 0x03),
                (read(0, most + 1), 0x03),
                (read(0, 0xFFFF), 0x03),
                (read(last + 1, most), 0x02),
                (read(0xFFFF, 2), 0x02),
            ],
        );
        check(&[], &wrong_lengths(&read(0, 1)));

        let answer = answer_to(&mut Device::default(), &read(0, most));
        assert_eq!(answer.len(), 252);
        assert_eq!(answer[1], 250);
    }
}

#[test]
fn single_writes_have_a_value_and_every_address() {
    check(
        &[
            fields(0x05, &[0, 0xFF00]),
            fields(0x05, &[0xFFFF, 0x0000]),
            fields(0x06, &[0, 0]),
            fields(0x06, &[0xFFFF, 0xFFFF]),
            fields(0x16, &[0, 0, 0]),
            fields(0x16, &[0xFFFF, 0xFFFF, 0xFFFF]),
        ],
        &[
            (fields(0x05, &[0, 0x0001]), 0x03),
            (fields(0x05, &[0, 0xFF01]), 0x03),
            (fields(0x05, &[0, 0xFE00]), 0x03),
            (fields(0x05, &[0, 0x0100]), 0x03),
        ],
    );
    check(&[], &wrong_lengths(&fields(0x05, &[0, 0])));
    check(&[], &wrong_lengths(&fields(0x06, &[0, 0])));
    check(&[], &wrong_lengths(&fields(0x16, &[0, 0, 0])));
}

#[test]
fn multiple_writes_have_a_count_a_length_and_a_last_address() {
    let coils = |address, count, bytes| write(0x0F, address, count, bytes);
    check(
        &[
            coils(0, 1, 1),
            coils(0, 8, 1),
            coils(0, 9, 2),
            coils(0xFFFF - 1967, 1968, 246),
            coils(0xFFFF, 1, 1),
        ],
        &[
            (coils(0, 0, 0), 0x03),
            (coils(0, 1969, 247), 0x03),
            (coils(0, 8, 2), 0x03),
            (coils(0, 9, 1), 0x03),
            (coils(0xFFFF - 1966, 1968, 246), 0x02),
            (coils(0xFFFF, 2, 1), 0x02),
        ],
    );
    check(&[], &wrong_lengths(&coils(0, 9, 2)));

    let registers = |address, count, bytes| write(0x10, address, count, bytes);
    check(
        &[
            registers(0, 1, 2),
            registers(0xFFFF - 122, 123, 246),
            registers(0xFFFF, 1, 2),
        ],
        &[
            (registers(0, 0, 0), 0x03),
            (registers(0, 124, 247), 0x03),
            (registers(0, 2, 2), 0x03),
            (registers(0, 2, 5), 0x03),
            (registers(0xFFFF - 121, 123, 246), 0x02),
            (registers(0xFFFF, 2, 4), 0x02),
        ],
    );
    check(&[], &wrong_lengths(&registers(0, 1, 2)));
}

#[test]
fn a_read_and_write_has_both_limits() {
    check(
        &[
            read_write([0, 1], [0, 1], 2),
            read_write([0xFFFF - 124, 125], [0xFFFF - 120, 121], 242),
            read_write([0xFFFF, 1], [0xFFFF, 1], 2),
        ],
        &[
            (read_write([0, 0], [0, 1], 2), 0x03),
            (read_write([0, 126], [0, 1], 2), 0x03),
            (read_write([0, 1], [0, 0], 0), 0x03),
            (read_write([0, 1], [0, 122], 243), 0x03),
            (read_write([0, 1], [0, 2], 2), 0x03),
            (read_write([0xFFFF, 2], [0, 1], 2), 0x02),
            (read_write([0, 1], [0xFFFF, 2], 4), 0x02),
        ],
    );
    check(&[], &wrong_lengths(&read_write([0, 1], [0, 1], 2)));
}

#[test]
fn requests_without_data_have_no_data() {
    for function_code in [0x07, 0x0B, 0x0C, 0x11] {
        check(&[vec![function_code]], &[(vec![function_code, 0], 0x03)]);
    }
}

#[test]
fn a_queue_request_has_every_address() {
    check(&[fields(0x18, &[0]), fields(0x18, &[0xFFFF])], &[]);
    check(&[], &wrong_lengths(&fields(0x18, &[0])));
}

/// Only the data that comes back may be longer or shorter than 2 bytes (V1.1b3, §6.8.1).
#[test]
fn diagnostics_have_one_word_and_a_known_sub_function() {
    let sub_functions = (0x01..=0x04).chain(0x0A..=0x12).chain([0x14]);
    for sub_function in sub_functions.clone() {
        let request = |bytes: usize| [fields(0x08, &[sub_function]), vec![0; bytes]].concat();
        let mut device = Device::default();
        ask(&mut device, &request(2), Destination::Unit(UNIT_ID), None);
        assert_eq!(device.calls.len(), 1);
        for bytes in [0, 1, 3, 4, 250] {
            check(&[], &[(request(bytes), 0x03)]);
        }
    }

    let query = |bytes: usize| [fields(0x08, &[0x00]), vec![7; bytes]].concat();
    check(
        &[query(0), query(2), query(4), query(250)],
        &[
            (vec![0x08], 0x03),
            (vec![0x08, 0], 0x03),
            (query(1), 0x03),
            (query(249), 0x03),
        ],
    );
    for unknown in (0x05..=0x09).chain([0x13, 0x15, 0xFFFF]) {
        check(&[], &[(fields(0x08, &[unknown, 0]), 0x01)]);
    }
}

#[test]
fn a_file_read_has_records_and_an_answer_that_fits() {
    let read = |groups: &[Vec<u8>]| file_request(0x14, groups);
    check(
        &[
            read(&[group(6, 1, 0, 1)]),
            read(&[group(6, 0xFFFF, 9999, 1)]),
            read(&[group(6, 1, 9999 - 123, 124)]),
            // The answers have 252, 250 and 142 bytes.
            read(&[group(6, 1, 0, 100), group(6, 1, 0, 23)]),
            read(&vec![group(6, 1, 0, 3); 31]),
            read(&vec![group(6, 1, 0, 1); 35]),
        ],
        &[
            (read(&[]), 0x03),
            (read(&[group(5, 1, 0, 1)]), 0x02),
            (read(&[group(7, 1, 0, 1)]), 0x02),
            (read(&[group(6, 0, 0, 1)]), 0x02),
            (read(&[group(6, 1, 0, 0)]), 0x02),
            (read(&[group(6, 1, 10_000, 1)]), 0x02),
            (read(&[group(6, 1, 9999, 2)]), 0x02),
            (read(&[group(6, 1, 9999 - 122, 124)]), 0x02),
            (read(&[group(6, 1, 0, 125)]), 0x03),
            (read(&[group(6, 1, 0, 100), group(6, 1, 0, 24)]), 0x03),
            (read(&vec![group(6, 1, 0, 3); 32]), 0x03),
            (read(&vec![group(6, 1, 0, 1); 36]), 0x03),
        ],
    );
    check(&[], &wrong_lengths(&read(&[group(6, 1, 0, 1)])));
    // The length counts all bytes, but they are not whole groups.
    check(
        &[],
        &[([&[0x14, 8][..], &group(6, 1, 0, 1), &[0]].concat(), 0x03)],
    );

    let mut device = Device::default();
    device.files.insert(1, vec![0; 124]);
    let answer = answer_to(&mut device, &read(&[group(6, 1, 0, 124)]));
    assert_eq!(answer[..4], [0x14, 250, 249, 6]);
    assert_eq!(answer.len(), 252);
}

#[test]
fn a_file_write_has_records_and_all_their_data() {
    let write =
        |header: Vec<u8>, bytes: usize| file_request(0x15, &[[header, vec![1; bytes]].concat()]);
    check(
        &[
            write(group(6, 1, 0, 1), 2),
            write(group(6, 0xFFFF, 9999, 1), 2),
            write(group(6, 1, 9999 - 121, 122), 244),
        ],
        &[
            (write(group(5, 1, 0, 1), 2), 0x02),
            (write(group(6, 0, 0, 1), 2), 0x02),
            (write(group(6, 1, 0, 0), 2), 0x02),
            (write(group(6, 1, 10_000, 1), 2), 0x02),
            (write(group(6, 1, 9999, 2), 4), 0x02),
            // Not enough data, or bytes that are no group.
            (write(group(6, 1, 0, 2), 3), 0x03),
            (write(group(6, 1, 0, 1), 3), 0x03),
            (write(group(6, 1, 0, 123), 246), 0x03),
            (file_request(0x15, &[]), 0x03),
        ],
    );
    check(&[], &wrong_lengths(&write(group(6, 1, 0, 1), 2)));
}

#[test]
fn a_custom_function_has_every_length() {
    check(&[vec![0x41], vec![0x41; 253], vec![0x7F; 253]], &[]);
    check(&[], &[(vec![0x41; 254], 0x03)]);
}
