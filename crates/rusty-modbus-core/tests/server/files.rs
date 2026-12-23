//! The order of the checks in a request with several groups of file records, and what the
//! store sees of it (ADR 0013).

use rusty_modbus_types::ExceptionCode;

use crate::support::{Device, code_of, file_request, group};

fn device() -> Device {
    let mut device = Device::default();
    device.files.insert(1, vec![0; 10]);
    device
}

/// The codes of a request with these groups. The store must not be asked.
#[track_caller]
fn refused(function_code: u8, groups: &[Vec<u8>]) -> u8 {
    let mut device = device();
    let code = code_of(&mut device, &file_request(function_code, groups));
    assert_eq!(device.calls, [""; 0]);
    code
}

/// A group of a file write with its data.
fn records(reference_type: u8, file: u16, record: u16, len: u16, bytes: usize) -> Vec<u8> {
    [group(reference_type, file, record, len), vec![0; bytes]].concat()
}

#[test]
fn the_length_of_the_request_comes_before_its_groups() {
    // The length says one byte less than there is, and the type is wrong as well.
    assert_eq!(
        code_of(&mut device(), &[0x14, 6, 5, 0, 1, 0, 0, 0, 1]),
        0x03
    );
    assert_eq!(
        code_of(&mut device(), &[0x15, 8, 5, 0, 1, 0, 0, 0, 1, 0, 0]),
        0x03
    );
    assert_eq!(refused(0x14, &[group(5, 1, 0, 1), vec![6]]), 0x03);
}

#[test]
fn the_records_of_a_group_come_before_its_length() {
    // Too long for an answer, or without all of its data, and with a fault before that.
    for (reference_type, file, record) in [(5, 1, 0), (6, 0, 0), (6, 1, 10_000), (6, 1, 9999)] {
        assert_eq!(
            refused(0x14, &[group(reference_type, file, record, 125)]),
            0x02
        );
        assert_eq!(
            refused(0x15, &[records(reference_type, file, record, 125, 2)]),
            0x02
        );
    }
    assert_eq!(refused(0x14, &[group(6, 1, 0, 125)]), 0x03);
    assert_eq!(refused(0x15, &[records(6, 1, 0, 125, 2)]), 0x03);
}

#[test]
fn a_group_comes_before_the_next_one() {
    let too_long = group(6, 1, 0, 125);
    let wrong_type = group(5, 1, 0, 1);
    assert_eq!(refused(0x14, &[too_long.clone(), wrong_type.clone()]), 0x03);
    assert_eq!(refused(0x14, &[wrong_type, too_long]), 0x02);

    // In a write, a group without all of its data is always the last.
    let good = records(6, 1, 0, 1, 2);
    let short = records(6, 1, 0, 2, 2);
    let wrong_type = records(5, 1, 0, 1, 2);
    assert_eq!(refused(0x15, &[good.clone(), short.clone()]), 0x03);
    assert_eq!(refused(0x15, &[wrong_type.clone(), short]), 0x02);
    assert_eq!(refused(0x15, &[good, wrong_type]), 0x02);
}

#[test]
fn the_size_of_the_answer_comes_after_every_group() {
    let half = group(6, 1, 0, 100);
    assert_eq!(refused(0x14, &[half.clone(), half.clone()]), 0x03);
    assert_eq!(
        refused(0x14, &[half.clone(), half.clone(), group(5, 1, 0, 1)]),
        0x02
    );
    assert_eq!(
        refused(0x14, &[half.clone(), half, group(6, 0, 0, 1)]),
        0x02
    );
}

/// Every check comes before the first access, so a store that would fail is not asked.
#[test]
fn a_fault_in_the_last_group_keeps_the_first_from_running() {
    for last in [group(5, 1, 0, 1), group(6, 1, 0, 125), group(6, 1, 0, 124)] {
        refused(0x14, &[group(6, 2, 0, 1), last]);
    }
    for last in [records(5, 1, 0, 1, 2), records(6, 1, 0, 2, 2)] {
        refused(0x15, &[records(6, 2, 0, 1, 2), last]);
    }
}

/// The groups before the failure stay written, and those after it are not tried.
#[test]
fn the_first_failure_of_the_store_ends_the_request() {
    let mut device = device();
    let pdu = file_request(
        0x15,
        &[
            [group(6, 1, 0, 1), vec![0x12, 0x34]].concat(),
            [group(6, 2, 0, 1), vec![0, 0]].concat(),
            [group(6, 1, 1, 1), vec![0x56, 0x78]].concat(),
        ],
    );
    assert_eq!(code_of(&mut device, &pdu), 0x02);
    assert_eq!(
        device.take_calls(),
        ["write file 1 0 1", "write file 2 0 1"]
    );
    assert_eq!(device.files[&1][..2], [0x1234, 0]);

    let pdu = file_request(
        0x14,
        &[group(6, 1, 0, 1), group(6, 1, 9, 2), group(6, 1, 0, 1)],
    );
    assert_eq!(code_of(&mut device, &pdu), 0x02);
    assert_eq!(device.take_calls(), ["read file 1 0 1", "read file 1 9 2"]);

    device.failure = Some(ExceptionCode::ServerDeviceBusy);
    assert_eq!(code_of(&mut device, &pdu), 0x06);
    assert_eq!(device.take_calls(), ["read file 1 0 1"]);
}
