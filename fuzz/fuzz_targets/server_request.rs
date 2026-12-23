#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use rusty_modbus_codec::decode_request;
use rusty_modbus_core::rtu::PendingRequest;
use rusty_modbus_core::server::{
    Bits, BitsMut, CommEventCounter, CommEventLog, Destination, DeviceIdentification, Registers,
    RegistersMut, Reply, Store, accept, serve,
};
use rusty_modbus_types::{DataTable, DiagnosticSubFunction, ExceptionCode, MAX_PDU_SIZE};

/// What the store does with a call.
#[derive(Clone, Copy)]
enum Behaviour {
    /// Fills all of its space.
    Fill,
    /// Says that it has filled its space, and does not.
    Idle,
    /// Fills its space, and then fails at the call with this number.
    FailAt(usize),
    /// Fills its space, and returns this length.
    Claim(usize),
}

/// Checks that each call is one that the protocol allows.
struct Checked {
    behaviour: Behaviour,
    broadcast: bool,
    calls: usize,
}

impl Checked {
    fn call(&mut self) -> Result<(), ExceptionCode> {
        self.calls += 1;
        match self.behaviour {
            Behaviour::FailAt(call) if call == self.calls => Err(ExceptionCode::ServerDeviceBusy),
            _ => Ok(()),
        }
    }

    fn read_registers(&mut self, mut values: RegistersMut<'_>) -> Result<(), ExceptionCode> {
        assert!(!self.broadcast);
        if !matches!(self.behaviour, Behaviour::Idle) {
            // One past the end, which must not be written.
            for index in 0..=values.len() {
                values.set(index, 0xA5C3);
            }
        }
        self.call()
    }

    fn fill(&mut self, space: &mut [u8], len: usize) -> Result<usize, ExceptionCode> {
        if !matches!(self.behaviour, Behaviour::Idle) {
            space.fill(0xA5);
        }
        self.call()?;
        Ok(match self.behaviour {
            Behaviour::Claim(len) => len,
            _ => len,
        })
    }
}

fn check_range(address: u16, len: usize, most: usize) {
    assert!((1..=most).contains(&len));
    assert!(usize::from(address) + len <= 0x1_0000);
}

fn check_records(file: u16, record: u16, len: usize, most: usize) {
    assert!(file != 0 && (1..=most).contains(&len));
    assert!(usize::from(record) + len <= 10_000);
}

impl Store for Checked {
    fn read_bits(
        &mut self,
        table: DataTable,
        address: u16,
        mut values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode> {
        assert!(!self.broadcast);
        assert!(matches!(table, DataTable::Coil | DataTable::DiscreteInput));
        check_range(address, values.len(), 2000);
        if !matches!(self.behaviour, Behaviour::Idle) {
            for index in 0..=values.len() {
                values.set(index, true);
            }
        }
        self.call()
    }

    fn read_registers(
        &mut self,
        table: DataTable,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        assert!(matches!(
            table,
            DataTable::HoldingRegister | DataTable::InputRegister
        ));
        check_range(address, values.len(), 125);
        Checked::read_registers(self, values)
    }

    fn write_bits(
        &mut self,
        table: DataTable,
        address: u16,
        values: Bits<'_>,
    ) -> Result<(), ExceptionCode> {
        assert_eq!(table, DataTable::Coil);
        check_range(address, values.len(), 1968);
        assert_eq!(values.iter().count(), values.len());
        self.call()
    }

    fn write_registers(
        &mut self,
        table: DataTable,
        address: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        assert_eq!(table, DataTable::HoldingRegister);
        check_range(address, values.len(), 123);
        self.call()
    }

    fn mask_write_register(&mut self, _: u16, _: u16, _: u16) -> Result<(), ExceptionCode> {
        self.call()
    }

    fn read_write_registers(
        &mut self,
        read_address: u16,
        read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        check_range(read_address, read.len(), 125);
        check_range(write_address, write.len(), 121);
        Checked::read_registers(self, read)
    }

    fn read_exception_status(&mut self) -> Result<u8, ExceptionCode> {
        assert!(!self.broadcast);
        self.call().map(|()| 0xA5)
    }

    fn diagnostics(
        &mut self,
        sub_function: DiagnosticSubFunction,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<Option<usize>, ExceptionCode> {
        assert_eq!(answer.len(), 250);
        assert!(sub_function == DiagnosticSubFunction::ReturnQueryData || data.len() == 2);
        match sub_function {
            DiagnosticSubFunction::ReturnQueryData => {
                self.call()?;
                Err(ExceptionCode::IllegalFunction)
            }
            DiagnosticSubFunction::ForceListenOnlyMode => self.call().map(|()| None),
            _ => self.fill(answer, data.len()).map(Some),
        }
    }

    fn comm_event_counter(&mut self) -> Result<CommEventCounter, ExceptionCode> {
        assert!(!self.broadcast);
        self.call().map(|()| CommEventCounter::default())
    }

    fn comm_event_log(&mut self, events: &mut [u8]) -> Result<CommEventLog, ExceptionCode> {
        assert!(!self.broadcast);
        assert_eq!(events.len(), 64);
        let mut log = CommEventLog::default();
        log.len = self.fill(events, 64)?;
        Ok(log)
    }

    fn server_id(&mut self, answer: &mut [u8]) -> Result<usize, ExceptionCode> {
        assert!(!self.broadcast);
        assert_eq!(answer.len(), 251);
        self.fill(answer, 251)
    }

    fn read_file_record(
        &mut self,
        file: u16,
        record: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        check_records(file, record, values.len(), 124);
        Checked::read_registers(self, values)
    }

    fn write_file_record(
        &mut self,
        file: u16,
        record: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        check_records(file, record, values.len(), 122);
        self.call()
    }

    fn read_fifo_queue(
        &mut self,
        _: u16,
        values: RegistersMut<'_>,
    ) -> Result<usize, ExceptionCode> {
        assert_eq!(values.len(), 31);
        Checked::read_registers(self, values)?;
        Ok(match self.behaviour {
            Behaviour::Claim(len) => len,
            _ => 31,
        })
    }

    fn custom_function(
        &mut self,
        _: u8,
        _: u8,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<usize, ExceptionCode> {
        assert!(!self.broadcast);
        assert_eq!(answer.len(), 252);
        self.fill(answer, data.len())
    }
}

fuzz_target!(|input: &[u8]| {
    // The first byte selects the destination and the store, the second is a parameter of
    // that store and the unit identifier. The request PDU follows.
    let Some((&[mode, parameter], pdu)) = input.split_first_chunk::<2>() else {
        return;
    };
    let pdu = &pdu[..pdu.len().min(MAX_PDU_SIZE + 1)];
    let broadcast = mode & 0x80 != 0;
    let destination = if broadcast {
        Destination::Broadcast
    } else {
        Destination::Unit(parameter)
    };
    let behaviour = match mode & 0x03 {
        0 => Behaviour::Fill,
        1 => Behaviour::Idle,
        2 => Behaviour::FailAt(usize::from(parameter % 40)),
        _ => Behaviour::Claim(match parameter {
            0xFF => usize::MAX,
            0xFE => 0x1_0000,
            len => usize::from(len),
        }),
    };
    let texts = ["vendor", "product", "1.0", "a text of some length"].map(|text| text.repeat(6));
    let mut identification = DeviceIdentification::new(&texts[0], &texts[1], &texts[2]);
    if mode & 0x04 != 0 {
        identification.vendor_url = Some(&texts[3]);
        identification.model_name = Some(&texts[3]);
    }
    let identification = (mode & 0x08 == 0).then_some(&identification);

    // What was in the buffer before must not be seen in the answer.
    let [first, second] = [0x00, 0xFF].map(|before| {
        let mut buffer = [before; MAX_PDU_SIZE];
        let mut store = Checked {
            behaviour,
            broadcast,
            calls: 0,
        };
        let reply = serve(&mut store, pdu, destination, identification, &mut buffer);
        (reply, store.calls, buffer)
    });
    assert_eq!((first.0, first.1), (second.0, second.1));

    let refused = accept(pdu, destination, &mut [0; MAX_PDU_SIZE]).err();
    if refused.is_some() {
        assert_eq!(first.1, 0);
    } else {
        assert!(decode_request(pdu).is_ok());
    }

    let (Some(Reply { len, exception, .. }), _, buffer) = first else {
        let listen_only = pdu.starts_with(&[0x08, 0x00, 0x04]);
        assert!(broadcast || (listen_only && refused.is_none()));
        return;
    };
    assert!(!broadcast);
    let answer = &buffer[..len];
    assert_eq!(answer, &second.2[..len]);
    let function_code = pdu.first().copied().unwrap_or(0);
    if let Some(code) = exception {
        assert_eq!(answer, [function_code | 0x80, code.code()]);
    } else {
        assert_eq!(refused, None);
        assert_eq!(answer[0], function_code);
        // A client takes the answer for what it asked.
        assert_eq!(PendingRequest::new(1, pdu).check_answer(answer), Ok(()));
    }
});
