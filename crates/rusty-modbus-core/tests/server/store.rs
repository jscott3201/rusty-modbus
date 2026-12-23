//! Stores that do not keep to the rules. None may cause a panic, an answer that is too long,
//! or bytes of an earlier answer in this one.

use std::mem::take;

use rusty_modbus_core::server::{
    Bits, BitsMut, CommEventCounter, CommEventLog, Registers, RegistersMut, Store,
};
use rusty_modbus_types::{DataTable, DiagnosticSubFunction, ExceptionCode};

use crate::support::{Device, answer_to, code_of, fields, file_request, group, read_write, write};

/// Says that it has done everything, uses `len` of any space, and fills in nothing.
struct Idle {
    len: usize,
}

impl Store for Idle {
    fn read_bits(&mut self, _: DataTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
        Ok(())
    }

    fn read_registers(
        &mut self,
        _: DataTable,
        _: u16,
        _: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        Ok(())
    }

    fn write_bits(&mut self, _: DataTable, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
        Ok(())
    }

    fn write_registers(
        &mut self,
        _: DataTable,
        _: u16,
        _: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        Ok(())
    }

    fn read_write_registers(
        &mut self,
        _: u16,
        _: RegistersMut<'_>,
        _: u16,
        _: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        Ok(())
    }

    fn diagnostics(
        &mut self,
        _: DiagnosticSubFunction,
        _: &[u8],
        mut answer: &mut [u8],
    ) -> Result<Option<usize>, ExceptionCode> {
        // The store has only its own reference, so this does not shorten the answer.
        assert_eq!(take(&mut answer).len(), 250);
        Ok(Some(self.len))
    }

    fn comm_event_log(&mut self, _: &mut [u8]) -> Result<CommEventLog, ExceptionCode> {
        Ok(CommEventLog {
            len: self.len,
            ..CommEventLog::default()
        })
    }

    fn server_id(&mut self, _: &mut [u8]) -> Result<usize, ExceptionCode> {
        Ok(self.len)
    }

    fn read_file_record(
        &mut self,
        _: u16,
        _: u16,
        _: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        Ok(())
    }

    fn read_fifo_queue(&mut self, _: u16, _: RegistersMut<'_>) -> Result<usize, ExceptionCode> {
        Ok(self.len)
    }

    fn custom_function(
        &mut self,
        _: u8,
        _: u8,
        _: &[u8],
        _: &mut [u8],
    ) -> Result<usize, ExceptionCode> {
        Ok(self.len)
    }
}

#[test]
fn what_the_store_leaves_out_is_sent_as_zero() {
    let store = &mut Idle { len: 4 };
    // `answer_to` starts with a buffer full of 0xEE.
    for (pdu, expected) in [
        (fields(0x01, &[0, 9]), vec![0x01, 2, 0, 0]),
        (fields(0x02, &[0, 9]), vec![0x02, 2, 0, 0]),
        (fields(0x03, &[0, 2]), vec![0x03, 4, 0, 0, 0, 0]),
        (fields(0x04, &[0, 2]), vec![0x04, 4, 0, 0, 0, 0]),
        (fields(0x08, &[0x0B, 0]), vec![0x08, 0, 0x0B, 0, 0, 0, 0]),
        (vec![0x0C], vec![0x0C, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        (vec![0x11], vec![0x11, 4, 0, 0, 0, 0]),
        (
            file_request(0x14, &[group(6, 1, 0, 1), group(6, 1, 0, 2)]),
            vec![0x14, 10, 3, 6, 0, 0, 5, 6, 0, 0, 0, 0],
        ),
        (read_write([0, 2], [0, 1], 2), vec![0x17, 4, 0, 0, 0, 0]),
        (
            fields(0x18, &[0]),
            vec![0x18, 0, 10, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0],
        ),
        (vec![0x41], vec![0x41, 0, 0, 0, 0]),
    ] {
        assert_eq!(answer_to(store, &pdu), expected);
    }
    // The other end of the longest ones.
    for pdu in [fields(0x01, &[0, 2000]), fields(0x03, &[0, 125])] {
        assert_eq!(answer_to(store, &pdu)[2..], [0; 250]);
    }
}

#[test]
fn a_length_must_fit_the_space() {
    let diagnostic = fields(0x08, &[0x0B, 0]);
    let query = fields(0x08, &[0x00, 0x1234]);
    let queue = fields(0x18, &[0]);
    let custom = vec![0x41];
    // The request, the largest length, the size of the answer then, and the code past it.
    for (pdu, most, size, code) in [
        (&diagnostic, 250, 253, 0x04),
        (&query, 250, 253, 0x04),
        (&vec![0x0C], 64, 72, 0x04),
        (&vec![0x11], 251, 253, 0x04),
        (&queue, 31, 67, 0x03),
        (&custom, 252, 253, 0x04),
    ] {
        assert_eq!(answer_to(&mut Idle { len: most }, pdu).len(), size);
        for len in [
            most + 1,
            most + 2,
            256,
            0x1_0000,
            usize::MAX - 1,
            usize::MAX,
        ] {
            assert_eq!(code_of(&mut Idle { len }, pdu), code, "{pdu:x?} {len}");
        }
    }
    // Diagnostic data is made of 16-bit words (V1.1b3, §6.8).
    for (len, code) in [(0, 0), (1, 0x04), (2, 0), (249, 0x04)] {
        assert_eq!(code_of(&mut Idle { len }, &diagnostic), code);
        assert_eq!(code_of(&mut Idle { len }, &query), code);
    }
}

/// The device writes into the answer before it fails, and nothing of that is sent.
#[test]
fn a_failure_at_any_call_is_only_its_code() {
    let mut device = Device {
        holding_registers: vec![0x5555; 100],
        coils: vec![true; 100],
        failure: Some(ExceptionCode::MemoryParityError),
        ..Device::default()
    };
    let records = [group(6, 1, 0, 1), vec![0, 0]].concat();
    for pdu in [
        fields(0x01, &[0, 9]),
        fields(0x02, &[0, 9]),
        fields(0x03, &[0, 9]),
        fields(0x04, &[0, 9]),
        fields(0x05, &[0, 0xFF00]),
        fields(0x06, &[0, 1]),
        vec![0x07],
        fields(0x08, &[0x00, 0]),
        fields(0x08, &[0x04, 0]),
        fields(0x08, &[0x0B, 0]),
        vec![0x0B],
        vec![0x0C],
        write(0x0F, 0, 9, 2),
        write(0x10, 0, 2, 4),
        vec![0x11],
        file_request(0x14, &[group(6, 1, 0, 1)]),
        file_request(0x15, &[records]),
        fields(0x16, &[0, 0, 0]),
        read_write([0, 9], [0, 1], 2),
        fields(0x18, &[0]),
        vec![0x41],
    ] {
        assert_eq!(answer_to(&mut device, &pdu), [pdu[0] | 0x80, 0x08]);
        assert_eq!(device.take_calls().len(), 1);
    }
}

/// Changes a view past its end, and copies from tables that are too short.
struct Reckless;

impl Store for Reckless {
    fn read_bits(
        &mut self,
        _: DataTable,
        address: u16,
        mut values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode> {
        for index in 0..300 {
            values.set(index, true);
        }
        values.set(usize::MAX, true);
        if address == 1 {
            return values.copy_from_table(Bits::new(&[], 100), address);
        }
        Ok(())
    }

    fn read_registers(
        &mut self,
        _: DataTable,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        for index in 0..300 {
            values.set(index, 0x0102);
        }
        values.set(usize::MAX, 0x0102);
        let whole = take(&mut values.as_be_bytes_mut()).len();
        assert_eq!(whole, 2 * values.len());
        if address == 1 {
            return values.copy_from_table(&[1, 2], address);
        }
        Ok(())
    }

    fn write_bits(&mut self, _: DataTable, _: u16, values: Bits<'_>) -> Result<(), ExceptionCode> {
        assert_eq!(values.get(values.len()), None);
        values.copy_to_table(&mut BitsMut::new(&mut [0], 1), u16::MAX)
    }

    fn write_registers(
        &mut self,
        _: DataTable,
        _: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        assert_eq!(values.get(values.len()), None);
        values.copy_to_table(&mut [], u16::MAX)
    }

    fn comm_event_counter(&mut self) -> Result<CommEventCounter, ExceptionCode> {
        Ok(CommEventCounter::default())
    }
}

#[test]
fn a_view_cannot_be_left_by_its_store() {
    let store = &mut Reckless;
    // The seven unused bits stay clear, although the store has set them.
    assert_eq!(answer_to(store, &fields(0x01, &[0, 9])), [0x01, 2, 0xFF, 1]);
    assert_eq!(
        answer_to(store, &fields(0x03, &[0, 2])),
        [0x03, 4, 1, 2, 1, 2]
    );
    for pdu in [
        fields(0x01, &[1, 9]),
        fields(0x03, &[1, 2]),
        write(0x0F, 0, 9, 2),
        write(0x10, 0, 2, 4),
        fields(0x05, &[0, 0]),
        fields(0x06, &[0, 0]),
    ] {
        assert_eq!(code_of(store, &pdu), 0x02);
    }
    assert_eq!(answer_to(store, &[0x0B]), [0x0B, 0, 0, 0, 0]);
}
