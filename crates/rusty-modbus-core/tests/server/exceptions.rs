//! Which exception code a request gets that breaks several rules (ADR 0013).

use rusty_modbus_core::server::{Bits, BitsMut, Registers, RegistersMut, Store};
use rusty_modbus_types::{DataTable, ExceptionCode};

use crate::support::{Device, answer_to, code_of, fields, read_write, write};

/// A store that has only the four data tables, and never the address.
struct TablesOnly;

impl Store for TablesOnly {
    fn read_bits(&mut self, _: DataTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalDataAddress)
    }

    fn read_registers(
        &mut self,
        _: DataTable,
        _: u16,
        _: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalDataAddress)
    }

    fn write_bits(&mut self, _: DataTable, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalDataAddress)
    }

    fn write_registers(
        &mut self,
        _: DataTable,
        _: u16,
        _: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalDataAddress)
    }
}

#[test]
fn an_unknown_function_comes_before_a_bad_length() {
    let too_long = |start: &[u8]| {
        let mut pdu = start.to_vec();
        pdu.resize(300, 0);
        pdu
    };
    let mut device = Device::default();
    for pdu in [
        // Functions that do not exist, and one with the exception bit.
        vec![0x00],
        vec![0x80],
        vec![0x83, 0, 0, 0, 1],
        vec![0xFF],
        too_long(&[0x00]),
        too_long(&[0x83]),
        // An unknown sub-function, with a byte too many.
        vec![0x08, 0x00, 0x05, 0x00],
        too_long(&[0x08, 0x00, 0x05]),
        // Types other than 0x0E, with nothing after them or too much.
        vec![0x2B, 0x00],
        vec![0x2B, 0x0D],
        vec![0x2B, 0x0F],
        vec![0x2B, 0x0F, 1, 0, 0],
        too_long(&[0x2B, 0x0D]),
    ] {
        assert_eq!(answer_to(&mut device, &pdu), [pdu[0] | 0x80, 0x01]);
    }

    // The function is known here, or it is not there at all.
    for pdu in [
        vec![],
        vec![0x08, 0x00],
        vec![0x2B],
        vec![0x2B, 0x0E],
        too_long(&[0x03]),
        too_long(&[0x08, 0x00, 0x00]),
        too_long(&[0x2B, 0x0E, 1, 0]),
        too_long(&[0x41]),
    ] {
        assert_eq!(code_of(&mut device, &pdu), 0x03, "{pdu:x?}");
    }
    assert_eq!(device.calls, [""; 0]);
}

#[test]
fn a_bad_count_or_value_comes_before_a_bad_address() {
    let mut device = Device::default();
    for pdu in [
        // Counts that are too large, from an address where they do not fit either.
        fields(0x01, &[0xFFFF, 2001]),
        fields(0x02, &[0xFFFF, 2001]),
        fields(0x03, &[0xFFFF, 126]),
        fields(0x04, &[0xFFFF, 126]),
        write(0x0F, 0xFFFF, 1969, 247),
        write(0x10, 0xFFFF, 124, 247),
        read_write([0xFFFF, 126], [0, 1], 2),
        read_write([0xFFFF, 2], [0, 0], 0),
        read_write([0, 126], [0xFFFF, 2], 4),
        // The length does not fit the count.
        write(0x0F, 0xFFFF, 9, 1),
        write(0x10, 0xFFFF, 2, 2),
        read_write([0xFFFF, 2], [0, 2], 2),
    ] {
        assert_eq!(code_of(&mut device, &pdu), 0x03, "{pdu:x?}");
    }
    assert_eq!(device.calls, [""; 0]);
}

#[test]
fn a_bad_address_range_comes_before_the_store() {
    let mut device = Device {
        failure: Some(ExceptionCode::ServerDeviceBusy),
        ..Device::default()
    };
    for (past_the_end, at_the_end) in [
        (fields(0x01, &[0xFFFF, 2]), fields(0x01, &[0xFFFE, 2])),
        (fields(0x02, &[0xFFFF, 2]), fields(0x02, &[0xFFFE, 2])),
        (fields(0x03, &[0xFFFF, 2]), fields(0x03, &[0xFFFE, 2])),
        (fields(0x04, &[0xFFFF, 2]), fields(0x04, &[0xFFFE, 2])),
        (write(0x0F, 0xFFFF, 2, 1), write(0x0F, 0xFFFE, 2, 1)),
        (write(0x10, 0xFFFF, 2, 4), write(0x10, 0xFFFE, 2, 4)),
        (
            read_write([0xFFFF, 2], [0, 1], 2),
            read_write([0xFFFE, 2], [0, 1], 2),
        ),
        (
            read_write([0, 1], [0xFFFF, 2], 4),
            read_write([0, 1], [0xFFFE, 2], 4),
        ),
    ] {
        assert_eq!(code_of(&mut device, &past_the_end), 0x02);
        assert_eq!(device.take_calls(), [""; 0]);
        assert_eq!(code_of(&mut device, &at_the_end), 0x06);
        assert_eq!(device.take_calls().len(), 1);
    }
}

/// A function that the store does not have is 01, but only for a request without a fault.
#[test]
fn a_missing_function_comes_last() {
    let store = &mut TablesOnly;
    for (good, bad, code) in [
        (vec![0x07], vec![0x07, 0], 0x03),
        (fields(0x08, &[0x0B, 0]), vec![0x08, 0, 0x0B, 0], 0x03),
        (vec![0x0B], vec![0x0B, 0], 0x03),
        (vec![0x0C], vec![0x0C, 0], 0x03),
        (vec![0x11], vec![0x11, 0], 0x03),
        (
            vec![0x14, 7, 6, 0, 1, 0, 0, 0, 1],
            vec![0x14, 7, 6, 0, 0, 0, 0, 0, 1],
            0x02,
        ),
        (
            vec![0x15, 9, 6, 0, 1, 0, 0, 0, 1, 0, 0],
            vec![0x15, 9, 6, 0, 0, 0, 0, 0, 1, 0, 0],
            0x02,
        ),
        (fields(0x16, &[0, 0, 0]), fields(0x16, &[0, 0]), 0x03),
        (
            read_write([0, 1], [0, 1], 2),
            read_write([0xFFFF, 2], [0, 1], 2),
            0x02,
        ),
        // Without a queue the answer is 01 and not 02.
        (fields(0x18, &[0]), vec![0x18, 0], 0x03),
        // Without a device identification.
        (vec![0x2B, 0x0E, 1, 0], vec![0x2B, 0x0E, 5, 0], 0x03),
        (vec![0x41], vec![0x41; 254], 0x03),
    ] {
        assert_eq!(code_of(store, &good), 0x01, "{good:x?}");
        assert_eq!(code_of(store, &bad), code, "{bad:x?}");
    }
    assert_eq!(code_of(store, &fields(0x03, &[0, 1])), 0x02);
}

#[test]
fn a_store_can_answer_with_any_code() {
    for code in (1..=8).chain([0x0A, 0x0B, 0x42]) {
        let mut device = Device {
            failure: Some(ExceptionCode::from_raw(code)),
            ..Device::default()
        };
        assert_eq!(answer_to(&mut device, &fields(0x03, &[0, 1])), [0x83, code]);
        assert_eq!(answer_to(&mut device, &[0x41]), [0xC1, code]);
    }
}
