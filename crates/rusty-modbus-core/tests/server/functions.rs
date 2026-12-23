//! One good request for every function, with the bytes of its answer. The requests and
//! values are the examples in V1.1b3, in the clause that each test names.

use rusty_modbus_core::server::Destination;
use rusty_modbus_types::ExceptionCode;

use crate::support::{Device, UNIT_ID, answer_to, ask, code_of, fields};

fn set_bits(table: &mut [bool], first: usize, bits: &[u8]) {
    for (index, bit) in table[first..].iter_mut().take(8 * bits.len()).enumerate() {
        *bit = bits[index / 8] >> (index % 8) & 1 != 0;
    }
}

/// V1.1b3, §6.1.
#[test]
fn fc01_reads_coils() {
    let mut device = Device::default();
    // The bits after the 19 that are asked for are set, and must not be sent.
    set_bits(&mut device.coils, 19, &[0xCD, 0x6B, 0xFD]);

    let answer = answer_to(&mut device, &[0x01, 0x00, 0x13, 0x00, 0x13]);
    assert_eq!(answer, [0x01, 0x03, 0xCD, 0x6B, 0x05]);
    assert_eq!(device.calls, ["read Coil 19 19"]);
}

/// V1.1b3, §6.2.
#[test]
fn fc02_reads_discrete_inputs() {
    let mut device = Device::default();
    set_bits(&mut device.discrete_inputs, 196, &[0xAC, 0xDB, 0xF5]);

    let answer = answer_to(&mut device, &[0x02, 0x00, 0xC4, 0x00, 0x16]);
    assert_eq!(answer, [0x02, 0x03, 0xAC, 0xDB, 0x35]);
    assert_eq!(device.calls, ["read DiscreteInput 196 22"]);
}

/// V1.1b3, §6.3.
#[test]
fn fc03_reads_holding_registers() {
    let mut device = Device::default();
    device.holding_registers[107..110].copy_from_slice(&[0x022B, 0, 0x64]);

    let answer = answer_to(&mut device, &[0x03, 0x00, 0x6B, 0x00, 0x03]);
    assert_eq!(answer, [0x03, 0x06, 0x02, 0x2B, 0x00, 0x00, 0x00, 0x64]);
    assert_eq!(device.calls, ["read Holding 107 3"]);
}

/// V1.1b3, §6.4.
#[test]
fn fc04_reads_input_registers() {
    let mut device = Device::default();
    device.input_registers[8] = 10;

    let answer = answer_to(&mut device, &[0x04, 0x00, 0x08, 0x00, 0x01]);
    assert_eq!(answer, [0x04, 0x02, 0x00, 0x0A]);
    assert_eq!(device.calls, ["read Input 8 1"]);
}

/// V1.1b3, §6.5.
#[test]
fn fc05_writes_one_coil() {
    let mut device = Device::default();
    for (value, bit) in [(0xFF, '1'), (0x00, '0')] {
        let request = [0x05, 0x00, 0xAC, value, 0x00];
        assert_eq!(answer_to(&mut device, &request), request);
        assert_eq!(device.coils[172], value != 0);
        assert_eq!(device.take_calls(), [format!("write Coil 172 {bit}")]);
    }
}

/// V1.1b3, §6.6.
#[test]
fn fc06_writes_one_register() {
    let mut device = Device::default();
    let request = [0x06, 0x00, 0x01, 0x12, 0x03];

    assert_eq!(answer_to(&mut device, &request), request);
    assert_eq!(device.holding_registers[..3], [0, 0x1203, 0]);
    assert_eq!(device.calls, ["write HoldingRegister 1 [1203]"]);
}

/// V1.1b3, §6.7.
#[test]
fn fc07_reads_the_exception_status() {
    let mut device = Device::default();
    assert_eq!(answer_to(&mut device, &[0x07]), [0x07, 0x6D]);
    assert_eq!(device.calls, ["exception status"]);
}

/// V1.1b3, §6.8.
#[test]
fn fc08_runs_a_diagnostic() {
    let mut device = Device::default();
    let answer = answer_to(&mut device, &[0x08, 0x00, 0x0B, 0x00, 0x00]);
    assert_eq!(answer, [0x08, 0x00, 0x0B, 0x12, 0x34]);
    assert_eq!(device.calls, ["ReturnBusMessageCount [0, 0] 250"]);
}

/// A device in listen-only mode does not answer 0x0001 or 0x0004 (V1.1b3, §6.8.1). Only the
/// store knows its mode, so the core takes its word for every sub-function.
#[test]
fn the_store_can_leave_a_diagnostic_without_an_answer() {
    let mut device = Device::default();
    for sub_function in [0x01, 0x04] {
        let request = fields(0x08, &[sub_function, 0]);
        let answer = ask(&mut device, &request, Destination::Unit(UNIT_ID), None);
        assert_eq!(answer, None);
        assert_eq!(device.take_calls().len(), 1);
    }
}

/// V1.1b3, §6.9.
#[test]
fn fc0b_reads_the_event_counter() {
    let mut device = Device::default();
    assert_eq!(
        answer_to(&mut device, &[0x0B]),
        [0x0B, 0xFF, 0xFF, 0x01, 0x08]
    );
    assert_eq!(device.calls, ["event counter"]);
}

/// V1.1b3, §6.10.
#[test]
fn fc0c_reads_the_event_log() {
    let mut device = Device {
        events: vec![0x20, 0x00],
        ..Device::default()
    };
    assert_eq!(
        answer_to(&mut device, &[0x0C]),
        [0x0C, 0x08, 0x00, 0x00, 0x01, 0x08, 0x01, 0x21, 0x20, 0x00]
    );
    assert_eq!(device.calls, ["event log 64"]);

    // The device is still busy with a command, and has no events.
    device.log_status = 0xFFFF;
    device.events.clear();
    assert_eq!(
        answer_to(&mut device, &[0x0C]),
        [0x0C, 0x06, 0xFF, 0xFF, 0x01, 0x08, 0x01, 0x21]
    );
}

/// V1.1b3, §6.11.
#[test]
fn fc0f_writes_coils() {
    let mut device = Device::default();
    // Six bits of the second byte are unused. They are set here, and must not be written.
    let request = [0x0F, 0x00, 0x13, 0x00, 0x0A, 0x02, 0xCD, 0xFD];

    assert_eq!(
        answer_to(&mut device, &request),
        [0x0F, 0x00, 0x13, 0x00, 0x0A]
    );
    assert_eq!(device.calls, ["write Coil 19 1011001110"]);
    let mut expected = [false; 40];
    set_bits(&mut expected[..29], 19, &[0xCD, 0x01]);
    assert_eq!(device.coils[..40], expected);
}

/// V1.1b3, §6.12.
#[test]
fn fc10_writes_registers() {
    let mut device = Device::default();
    let request = [0x10, 0x00, 0x01, 0x00, 0x02, 0x04, 0x00, 0x0A, 0x01, 0x02];

    assert_eq!(
        answer_to(&mut device, &request),
        [0x10, 0x00, 0x01, 0x00, 0x02]
    );
    assert_eq!(device.holding_registers[..4], [0, 0x0A, 0x0102, 0]);
    assert_eq!(device.calls, ["write HoldingRegister 1 [a, 102]"]);
}

/// V1.1b3, §6.13. What is in the answer depends on the device.
#[test]
fn fc11_describes_the_server() {
    let mut device = Device {
        server_id: vec![0x2A, 0xFF, b'v', b'1'],
        ..Device::default()
    };
    assert_eq!(
        answer_to(&mut device, &[0x11]),
        [0x11, 0x04, 0x2A, 0xFF, b'v', b'1']
    );
    assert_eq!(device.calls, ["server id 251"]);
}

/// V1.1b3, §6.14.
#[test]
fn fc14_reads_file_records() {
    let mut device = Device::default();
    device.files.insert(4, vec![0, 0x0DFE, 0x0020]);
    let mut records = vec![0; 9];
    records.extend([0x33CD, 0x0040]);
    device.files.insert(3, records);

    let request = [
        0x14, 0x0E, 0x06, 0x00, 0x04, 0x00, 0x01, 0x00, 0x02, 0x06, 0x00, 0x03, 0x00, 0x09, 0x00,
        0x02,
    ];
    let expected = [
        0x14, 0x0C, 0x05, 0x06, 0x0D, 0xFE, 0x00, 0x20, 0x05, 0x06, 0x33, 0xCD, 0x00, 0x40,
    ];
    assert_eq!(answer_to(&mut device, &request), expected);
    assert_eq!(device.calls, ["read file 4 1 2", "read file 3 9 2"]);
}

/// V1.1b3, §6.15, with a second group.
#[test]
fn fc15_writes_file_records() {
    let mut device = Device::default();
    device.files.insert(4, vec![0; 11]);
    let request = [
        0x15, 0x16, 0x06, 0x00, 0x04, 0x00, 0x07, 0x00, 0x03, 0x06, 0xAF, 0x04, 0xBE, 0x10, 0x0D,
        0x06, 0x00, 0x04, 0x00, 0x00, 0x00, 0x01, 0x55, 0xAA,
    ];

    assert_eq!(answer_to(&mut device, &request), request);
    assert_eq!(device.calls, ["write file 4 7 3", "write file 4 0 1"]);
    assert_eq!(
        device.files[&4],
        [0x55AA, 0, 0, 0, 0, 0, 0, 0x06AF, 0x04BE, 0x100D, 0]
    );
}

/// V1.1b3, §6.16.
#[test]
fn fc16_masks_a_register() {
    let mut device = Device::default();
    device.holding_registers[4] = 0x12;
    let request = [0x16, 0x00, 0x04, 0x00, 0xF2, 0x00, 0x25];

    assert_eq!(answer_to(&mut device, &request), request);
    assert_eq!(device.holding_registers[4], 0x17);
    assert_eq!(device.calls, ["mask 4 f2 25"]);
}

/// V1.1b3, §6.17. The read covers one of the registers written, and sees the new value.
#[test]
fn fc17_writes_and_then_reads_registers() {
    let mut device = Device::default();
    device.holding_registers[3..9].copy_from_slice(&[0xFE, 0x0ACD, 1, 3, 0x0D, 0x77]);
    let request = [
        0x17, 0x00, 0x03, 0x00, 0x06, 0x00, 0x08, 0x00, 0x03, 0x06, 0x00, 0xFF, 0x00, 0xFE, 0x00,
        0xFD,
    ];
    let expected = [
        0x17, 0x0C, 0x00, 0xFE, 0x0A, 0xCD, 0x00, 0x01, 0x00, 0x03, 0x00, 0x0D, 0x00, 0xFF,
    ];

    assert_eq!(answer_to(&mut device, &request), expected);
    assert_eq!(device.holding_registers[8..12], [0xFF, 0xFE, 0xFD, 0]);
    assert_eq!(device.calls, ["write 8 3 read 3 6"]);
}

/// V1.1b3, §6.18.
#[test]
fn fc18_reads_a_queue() {
    let mut device = Device {
        queue: vec![0x01B8, 0x1284],
        ..Device::default()
    };
    assert_eq!(
        answer_to(&mut device, &[0x18, 0x04, 0xDE]),
        [0x18, 0x00, 0x06, 0x00, 0x02, 0x01, 0xB8, 0x12, 0x84]
    );
    assert_eq!(device.calls, ["queue 1246 31"]);

    device.queue.clear();
    assert_eq!(
        answer_to(&mut device, &[0x18, 0x04, 0xDE]),
        [0x18, 0x00, 0x02, 0x00, 0x00]
    );
}

#[test]
fn a_custom_function_gets_the_unit_and_all_its_data() {
    let mut device = Device::default();
    assert_eq!(answer_to(&mut device, &[0x41, 7, 8]), [0x41, 7, 8]);
    assert_eq!(answer_to(&mut device, &[0x64]), [0x64]);
    assert_eq!(
        device.calls,
        [
            format!("custom {UNIT_ID:x} 41 [7, 8] 252"),
            format!("custom {UNIT_ID:x} 64 [] 252")
        ]
    );
}

/// The core sends the data back if the store does not have the sub-function, and only then
/// (V1.1b3, §6.8).
#[test]
fn return_query_data_is_answered_without_the_store() {
    let mut device = Device::default();
    for data in [&[][..], &[0xA5, 0x37], &[0x5A; 250]] {
        let request = [&[0x08, 0x00, 0x00], data].concat();
        assert_eq!(answer_to(&mut device, &request), request);
        assert_eq!(device.take_calls().len(), 1);
    }

    device.failure = Some(ExceptionCode::ServerDeviceBusy);
    assert_eq!(code_of(&mut device, &[0x08, 0x00, 0x00, 1, 2]), 0x06);
    device.failure = Some(ExceptionCode::IllegalFunction);
    assert_eq!(code_of(&mut device, &[0x08, 0x00, 0x00, 1, 2]), 0);
    assert_eq!(code_of(&mut device, &[0x08, 0x00, 0x0B, 1, 2]), 0x01);
}

/// A store cannot tell how a single value was written.
#[test]
fn one_value_is_written_the_same_way_by_both_functions() {
    let mut device = Device::default();
    for request in [
        &[0x05, 0x00, 0x07, 0xFF, 0x00][..],
        &[0x0F, 0x00, 0x07, 0x00, 0x01, 0x01, 0x01],
    ] {
        answer_to(&mut device, request);
        assert_eq!(device.take_calls(), ["write Coil 7 1"]);
    }
    for request in [
        fields(0x06, &[7, 0x1234]),
        [fields(0x10, &[7, 1]), vec![2, 0x12, 0x34]].concat(),
    ] {
        answer_to(&mut device, &request);
        assert_eq!(device.take_calls(), ["write HoldingRegister 7 [1234]"]);
    }
}
