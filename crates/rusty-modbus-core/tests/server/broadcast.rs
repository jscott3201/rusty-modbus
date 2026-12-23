//! Which functions run on a broadcast, and that nothing is ever answered (ADR 0013).

use rusty_modbus_core::server::{Destination, DeviceIdentification, refuse};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

use crate::support::{Device, ask, fields, file_request, group, read_write, write};

fn device() -> Device {
    let mut device = Device::default();
    device.files.insert(1, vec![0; 10]);
    device
}

/// Every function once, and whether it runs on a broadcast.
fn requests() -> Vec<(Vec<u8>, bool)> {
    let records = [group(6, 1, 0, 1), vec![0, 0]].concat();
    vec![
        (fields(0x01, &[0, 1]), false),
        (fields(0x02, &[0, 1]), false),
        (fields(0x03, &[0, 1]), false),
        (fields(0x04, &[0, 1]), false),
        (fields(0x05, &[0, 0xFF00]), true),
        (fields(0x06, &[0, 1]), true),
        (vec![0x07], false),
        (fields(0x08, &[0x0A, 0]), true),
        (fields(0x08, &[0x00, 0]), true),
        (fields(0x08, &[0x04, 0]), true),
        (vec![0x0B], false),
        (vec![0x0C], false),
        (write(0x0F, 0, 1, 1), true),
        (write(0x10, 0, 1, 2), true),
        (vec![0x11], false),
        (file_request(0x14, &[group(6, 1, 0, 1)]), false),
        (file_request(0x15, &[records.clone(), records]), true),
        (fields(0x16, &[0, 0, 0]), true),
        (read_write([0, 1], [0, 1], 2), false),
        (fields(0x18, &[0]), false),
        (vec![0x2B, 0x0E, 1, 0], false),
        (vec![0x41], false),
    ]
}

#[test]
fn only_writes_and_diagnostics_run_and_nothing_is_answered() {
    let identification = DeviceIdentification::new("Acme", "P-7", "1.2");
    for (pdu, runs) in requests() {
        for failure in [None, Some(ExceptionCode::ServerDeviceFailure)] {
            let mut device = device();
            device.failure = failure;
            let answer = ask(
                &mut device,
                &pdu,
                Destination::Broadcast,
                Some(&identification),
            );
            assert_eq!(answer, None, "{pdu:x?}");
            let calls = match (runs, pdu[0]) {
                (false, _) => 0,
                (true, 0x15) if failure.is_none() => 2,
                (true, _) => 1,
            };
            assert_eq!(device.calls.len(), calls, "{pdu:x?}");
        }
    }
}

#[test]
fn a_broadcast_with_a_fault_is_dropped() {
    let mut device = device();
    for pdu in [
        vec![],
        vec![0x00],
        vec![0x08, 0, 5],
        vec![0x2B, 0x0D],
        fields(0x05, &[0, 1]),
        write(0x10, 0, 1, 1),
        write(0x10, 0xFFFF, 2, 4),
        file_request(0x15, &[group(5, 1, 0, 1), vec![0, 0]]),
        file_request(0x14, &[group(6, 1, 0, 125)]),
        vec![0x41; 254],
    ] {
        assert_eq!(ask(&mut device, &pdu, Destination::Broadcast, None), None);
    }
    assert_eq!(device.calls, [""; 0]);
}

/// The host decides what a broadcast is. On TCP, unit 0 can be the device itself.
#[test]
fn unit_0_is_answered_if_the_host_says_it_is_this_device() {
    for unit_id in [0, 1, 247, 255] {
        for (pdu, _) in requests() {
            let listen_only = pdu.starts_with(&[0x08, 0x00, 0x04]);
            let answer = ask(&mut device(), &pdu, Destination::Unit(unit_id), None);
            assert_eq!(answer.is_none(), listen_only, "{pdu:x?}");
        }
        let mut device = device();
        ask(&mut device, &[0x41], Destination::Unit(unit_id), None);
        assert_eq!(device.calls, [format!("custom {unit_id:x} 41 [] 252")]);
    }
}

#[test]
fn a_host_can_refuse_a_request_itself() {
    let mut buffer = [0xEE; MAX_PDU_SIZE];
    let busy = ExceptionCode::ServerDeviceBusy;

    let reply = refuse(&[0x03, 0, 0], Destination::Unit(1), busy, &mut buffer).unwrap();
    assert_eq!((reply.len, reply.exception), (2, Some(busy)));
    assert_eq!(buffer[..3], [0x83, 0x06, 0xEE]);

    let mut buffer = [0xEE; MAX_PDU_SIZE];
    assert_eq!(
        refuse(&[0x03], Destination::Broadcast, busy, &mut buffer),
        None
    );
    assert_eq!(buffer, [0xEE; MAX_PDU_SIZE]);
}
