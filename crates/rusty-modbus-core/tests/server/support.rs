//! A device with everything, and helpers to ask it.

use std::collections::BTreeMap;

use rusty_modbus_core::server::{
    Bits, BitsMut, CommEventCounter, CommEventLog, Destination, DeviceIdentification, Registers,
    RegistersMut, Store, serve,
};
use rusty_modbus_types::{DataTable, DiagnosticSubFunction, ExceptionCode, MAX_PDU_SIZE};

pub const UNIT_ID: u8 = 0x11;

/// A store with every function. It writes down each call before it does anything, so a
/// test sees a call that the core should not have made.
pub struct Device {
    pub coils: Vec<bool>,
    pub discrete_inputs: Vec<bool>,
    pub holding_registers: Vec<u16>,
    pub input_registers: Vec<u16>,
    pub files: BTreeMap<u16, Vec<u16>>,
    pub queue: Vec<u16>,
    pub server_id: Vec<u8>,
    pub events: Vec<u8>,
    pub calls: Vec<String>,
    /// What every call returns after it has done its work.
    pub failure: Option<ExceptionCode>,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            coils: vec![false; 0x1_0000],
            discrete_inputs: vec![false; 0x1_0000],
            holding_registers: vec![0; 0x1_0000],
            input_registers: vec![0; 0x1_0000],
            files: BTreeMap::new(),
            queue: Vec::new(),
            server_id: Vec::new(),
            events: Vec::new(),
            calls: Vec::new(),
            failure: None,
        }
    }
}

impl Device {
    fn call(&mut self, call: String) {
        self.calls.push(call);
    }

    fn outcome<T>(&self, value: T) -> Result<T, ExceptionCode> {
        self.failure.map_or(Ok(value), Err)
    }

    /// The calls since the last time.
    pub fn take_calls(&mut self) -> Vec<String> {
        std::mem::take(&mut self.calls)
    }
}

fn range<T>(table: &mut [T], first: u16, len: usize) -> Result<&mut [T], ExceptionCode> {
    let first = usize::from(first);
    table
        .get_mut(first..first + len)
        .ok_or(ExceptionCode::IllegalDataAddress)
}

/// Fills the start of `space`, as a store does for an answer of any length.
fn fill(space: &mut [u8], data: &[u8]) -> usize {
    let len = data.len().min(space.len());
    space[..len].copy_from_slice(&data[..len]);
    data.len()
}

impl Store for Device {
    fn read_bits(
        &mut self,
        table: DataTable,
        address: u16,
        mut values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode> {
        self.call(format!("read {table:?} {address} {}", values.len()));
        let bits = match table {
            DataTable::Coil => &mut self.coils,
            DataTable::DiscreteInput => &mut self.discrete_inputs,
            other => panic!("{other:?} has no bits"),
        };
        for (index, bit) in range(bits, address, values.len())?.iter().enumerate() {
            values.set(index, *bit);
        }
        self.outcome(())
    }

    fn read_registers(
        &mut self,
        table: DataTable,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        self.call(format!("read {table:?} {address} {}", values.len()));
        let registers = match table {
            DataTable::HoldingRegister => &self.holding_registers,
            DataTable::InputRegister => &self.input_registers,
            other => panic!("{other:?} has no registers"),
        };
        values.copy_from_table(registers, address)?;
        self.outcome(())
    }

    fn write_bits(
        &mut self,
        table: DataTable,
        address: u16,
        values: Bits<'_>,
    ) -> Result<(), ExceptionCode> {
        assert_eq!(table, DataTable::Coil);
        let digits = values.iter().map(|bit| if bit { '1' } else { '0' });
        self.call(format!(
            "write Coil {address} {}",
            digits.collect::<String>()
        ));
        for (coil, value) in range(&mut self.coils, address, values.len())?
            .iter_mut()
            .zip(values.iter())
        {
            *coil = value;
        }
        self.outcome(())
    }

    fn write_registers(
        &mut self,
        table: DataTable,
        address: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        assert_eq!(table, DataTable::HoldingRegister);
        let written: Vec<_> = values.iter().collect();
        self.call(format!("write HoldingRegister {address} {written:x?}"));
        values.copy_to_table(&mut self.holding_registers, address)?;
        self.outcome(())
    }

    fn mask_write_register(
        &mut self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> Result<(), ExceptionCode> {
        self.call(format!("mask {address} {and_mask:x} {or_mask:x}"));
        let register = &mut self.holding_registers[usize::from(address)];
        *register = (*register & and_mask) | (or_mask & !and_mask);
        self.outcome(())
    }

    fn read_write_registers(
        &mut self,
        read_address: u16,
        mut read: RegistersMut<'_>,
        write_address: u16,
        write: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.call(format!(
            "write {write_address} {} read {read_address} {}",
            write.len(),
            read.len()
        ));
        write.copy_to_table(&mut self.holding_registers, write_address)?;
        read.copy_from_table(&self.holding_registers, read_address)?;
        self.outcome(())
    }

    fn read_exception_status(&mut self) -> Result<u8, ExceptionCode> {
        self.call("exception status".into());
        self.outcome(0x6D)
    }

    fn diagnostics(
        &mut self,
        sub_function: DiagnosticSubFunction,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<Option<usize>, ExceptionCode> {
        self.call(format!("{sub_function:?} {data:x?} {}", answer.len()));
        let len = match sub_function {
            DiagnosticSubFunction::ReturnBusMessageCount => Some(fill(answer, &[0x12, 0x34])),
            DiagnosticSubFunction::ClearCountersAndDiagRegister => Some(fill(answer, data)),
            DiagnosticSubFunction::ForceListenOnlyMode => None,
            _ => return self.outcome(()).and(Err(ExceptionCode::IllegalFunction)),
        };
        self.outcome(len)
    }

    fn comm_event_counter(&mut self) -> Result<CommEventCounter, ExceptionCode> {
        self.call("event counter".into());
        self.outcome(CommEventCounter {
            status: 0xFFFF,
            event_count: 0x0108,
        })
    }

    fn comm_event_log(&mut self, events: &mut [u8]) -> Result<CommEventLog, ExceptionCode> {
        self.call(format!("event log {}", events.len()));
        self.outcome(CommEventLog {
            status: 0,
            event_count: 0x0108,
            message_count: 0x0121,
            len: fill(events, &self.events),
        })
    }

    fn server_id(&mut self, answer: &mut [u8]) -> Result<usize, ExceptionCode> {
        self.call(format!("server id {}", answer.len()));
        self.outcome(fill(answer, &self.server_id))
    }

    fn read_file_record(
        &mut self,
        file: u16,
        record: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        self.call(format!("read file {file} {record} {}", values.len()));
        self.outcome(())?;
        let records = self
            .files
            .get(&file)
            .ok_or(ExceptionCode::IllegalDataAddress)?;
        values.copy_from_table(records, record)
    }

    fn write_file_record(
        &mut self,
        file: u16,
        record: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.call(format!("write file {file} {record} {}", values.len()));
        self.outcome(())?;
        let records = self
            .files
            .get_mut(&file)
            .ok_or(ExceptionCode::IllegalDataAddress)?;
        values.copy_to_table(records, record)
    }

    fn read_fifo_queue(
        &mut self,
        address: u16,
        mut values: RegistersMut<'_>,
    ) -> Result<usize, ExceptionCode> {
        self.call(format!("queue {address} {}", values.len()));
        for (index, value) in self.queue.iter().enumerate() {
            values.set(index, *value);
        }
        self.outcome(self.queue.len())
    }

    fn custom_function(
        &mut self,
        unit_id: u8,
        function_code: u8,
        data: &[u8],
        answer: &mut [u8],
    ) -> Result<usize, ExceptionCode> {
        self.call(format!(
            "custom {unit_id:x} {function_code:x} {data:x?} {}",
            answer.len()
        ));
        self.outcome(fill(answer, data))
    }
}

/// Asks the store, and checks what holds for every answer.
#[track_caller]
pub fn ask(
    store: &mut dyn Store,
    pdu: &[u8],
    destination: Destination,
    identification: Option<&DeviceIdentification<'_>>,
) -> Option<Vec<u8>> {
    let mut buffer = [0xEE; MAX_PDU_SIZE];
    let reply = serve(store, pdu, destination, identification, &mut buffer)?;
    let answer = buffer[..reply.len].to_vec();
    let function_code = pdu.first().copied().unwrap_or(0);
    match reply.exception {
        Some(code) => assert_eq!(answer, [function_code | 0x80, code.code()]),
        None => assert_eq!(answer[0], function_code),
    }
    Some(answer)
}

/// The answer to a request for this device.
#[track_caller]
pub fn answer_to(store: &mut dyn Store, pdu: &[u8]) -> Vec<u8> {
    ask(store, pdu, Destination::Unit(UNIT_ID), None).expect("an answer is due")
}

/// The exception code of the answer, or 0 if it is a normal one.
#[track_caller]
pub fn code_of(store: &mut dyn Store, pdu: &[u8]) -> u8 {
    match answer_to(store, pdu)[..] {
        [function_code, code] if function_code & 0x80 != 0 => code,
        _ => 0,
    }
}

/// A function code and 16-bit fields.
pub fn fields(function_code: u8, fields: &[u16]) -> Vec<u8> {
    let mut pdu = vec![function_code];
    pdu.extend(fields.iter().flat_map(|field| field.to_be_bytes()));
    pdu
}

/// 0x0F and 0x10: a write of `count` values in `bytes` bytes, each 0x01.
pub fn write(function_code: u8, address: u16, count: u16, bytes: u8) -> Vec<u8> {
    let mut pdu = fields(function_code, &[address, count]);
    pdu.push(bytes);
    pdu.resize(pdu.len() + usize::from(bytes), 1);
    pdu
}

/// 0x17: `read` and `write` are an address and a count each. Every value is 0x0101.
pub fn read_write(read: [u16; 2], write: [u16; 2], bytes: u8) -> Vec<u8> {
    let mut pdu = fields(0x17, &[read[0], read[1], write[0], write[1]]);
    pdu.push(bytes);
    pdu.resize(pdu.len() + usize::from(bytes), 1);
    pdu
}

/// A group of 0x14, or the header of one of 0x15: type, file, record and length.
pub fn group(reference_type: u8, file: u16, record: u16, len: u16) -> Vec<u8> {
    fields(reference_type, &[file, record, len])
}

/// 0x14 and 0x15: the length and then the groups.
pub fn file_request(function_code: u8, groups: &[Vec<u8>]) -> Vec<u8> {
    let groups = groups.concat();
    let len = u8::try_from(groups.len()).unwrap();
    [&[function_code, len], &groups[..]].concat()
}
