//! What a request asks of the store, and what the store says about it.

use rusty_modbus_types::{DiagnosticSubFunction, ExceptionCode};

use super::{
    BitTable, Bits, BitsMut, CommEventCounter, CommEventLog, RegisterTable, Registers,
    RegistersMut, Store,
};

/// One thing that a request asks of the store.
///
/// Each variant belongs to the method of [`Store`](super::Store) with the same name, which
/// says what it means and what [`Done`] to report. This enum is exhaustive, so that a host
/// cannot miss a new one.
#[derive(Debug)]
#[expect(missing_docs, reason = "`Store` describes the parameters")]
pub enum Access<'a> {
    /// 0x01 and 0x02. Report [`Done::Completed`].
    ReadBits {
        table: BitTable,
        address: u16,
        values: BitsMut<'a>,
    },
    /// 0x03 and 0x04. Report [`Done::Completed`].
    ReadRegisters {
        table: RegisterTable,
        address: u16,
        values: RegistersMut<'a>,
    },
    /// 0x05 and 0x0F. Report [`Done::Completed`].
    WriteBits { address: u16, values: Bits<'a> },
    /// 0x06 and 0x10. Report [`Done::Completed`].
    WriteRegisters { address: u16, values: Registers<'a> },
    /// 0x16. Report [`Done::Completed`].
    MaskWriteRegister {
        address: u16,
        and_mask: u16,
        or_mask: u16,
    },
    /// 0x17. Report [`Done::Completed`].
    ReadWriteRegisters {
        read_address: u16,
        read: RegistersMut<'a>,
        write_address: u16,
        write: Registers<'a>,
    },
    /// 0x07. Report [`Done::ExceptionStatus`].
    ReadExceptionStatus,
    /// 0x08. Report [`Done::Length`] or [`Done::NoAnswer`].
    Diagnostics {
        sub_function: DiagnosticSubFunction,
        data: &'a [u8],
        answer: &'a mut [u8],
    },
    /// 0x0B. Report [`Done::CommEventCounter`].
    CommEventCounter,
    /// 0x0C. Report [`Done::CommEventLog`].
    CommEventLog { events: &'a mut [u8] },
    /// 0x11. Report [`Done::Length`].
    ServerId { answer: &'a mut [u8] },
    /// One group of 0x14. Report [`Done::Completed`].
    ReadFileRecord {
        file: u16,
        record: u16,
        values: RegistersMut<'a>,
    },
    /// One group of 0x15. Report [`Done::Completed`].
    WriteFileRecord {
        file: u16,
        record: u16,
        values: Registers<'a>,
    },
    /// 0x18. Report [`Done::RegisterCount`].
    ReadFifoQueue {
        address: u16,
        values: RegistersMut<'a>,
    },
    /// A function that the specification does not define. Report [`Done::Length`].
    CustomFunction {
        unit_id: u8,
        function_code: u8,
        data: &'a [u8],
        answer: &'a mut [u8],
    },
}

impl Access<'_> {
    /// Does this access on a synchronous store, and returns what to report.
    ///
    /// [`serve`](super::serve) uses this. It is also for a host that takes the steps itself
    /// because it has to wait for a lock around such a store.
    ///
    /// # Errors
    ///
    /// Returns the exception code that the store returned. Report it as well.
    pub fn run<S: Store + ?Sized>(self, store: &mut S) -> Result<Done, ExceptionCode> {
        match self {
            Self::ReadBits {
                table,
                address,
                values,
            } => store
                .read_bits(table, address, values)
                .map(|()| Done::Completed),
            Self::ReadRegisters {
                table,
                address,
                values,
            } => store
                .read_registers(table, address, values)
                .map(|()| Done::Completed),
            Self::WriteBits { address, values } => {
                store.write_bits(address, values).map(|()| Done::Completed)
            }
            Self::WriteRegisters { address, values } => store
                .write_registers(address, values)
                .map(|()| Done::Completed),
            Self::MaskWriteRegister {
                address,
                and_mask,
                or_mask,
            } => store
                .mask_write_register(address, and_mask, or_mask)
                .map(|()| Done::Completed),
            Self::ReadWriteRegisters {
                read_address,
                read,
                write_address,
                write,
            } => store
                .read_write_registers(read_address, read, write_address, write)
                .map(|()| Done::Completed),
            Self::ReadExceptionStatus => store.read_exception_status().map(Done::ExceptionStatus),
            Self::Diagnostics {
                sub_function,
                data,
                answer,
            } => store
                .diagnostics(sub_function, data, answer)
                .map(|len| len.map_or(Done::NoAnswer, Done::Length)),
            Self::CommEventCounter => store.comm_event_counter().map(Done::CommEventCounter),
            Self::CommEventLog { events } => store.comm_event_log(events).map(Done::CommEventLog),
            Self::ServerId { answer } => store.server_id(answer).map(Done::Length),
            Self::ReadFileRecord {
                file,
                record,
                values,
            } => store
                .read_file_record(file, record, values)
                .map(|()| Done::Completed),
            Self::WriteFileRecord {
                file,
                record,
                values,
            } => store
                .write_file_record(file, record, values)
                .map(|()| Done::Completed),
            Self::ReadFifoQueue { address, values } => store
                .read_fifo_queue(address, values)
                .map(Done::RegisterCount),
            Self::CustomFunction {
                unit_id,
                function_code,
                data,
                answer,
            } => store
                .custom_function(unit_id, function_code, data, answer)
                .map(Done::Length),
        }
    }
}

/// What the store returned for an [`Access`].
///
/// One that does not belong to the access is answered with 04.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Done {
    /// The values were read or written.
    Completed,
    /// The number of bytes that the store has written to its space.
    Length(usize),
    /// The number of registers in the queue of 0x18.
    RegisterCount(usize),
    /// The status bits of 0x07.
    ExceptionStatus(u8),
    /// The counter of 0x0B.
    CommEventCounter(CommEventCounter),
    /// The log of 0x0C.
    CommEventLog(CommEventLog),
    /// No answer is due. This is for 0x08 only.
    NoAnswer,
}

impl Done {
    /// Checks that this is the result of an access that returns nothing.
    pub(super) const fn completed(self) -> Result<(), ExceptionCode> {
        match self {
            Self::Completed => Ok(()),
            _ => Err(ExceptionCode::ServerDeviceFailure),
        }
    }

    /// The length, if a space of `max` bytes could hold it.
    pub(super) const fn length(self, max: usize) -> Result<usize, ExceptionCode> {
        match self {
            Self::Length(len) if len <= max => Ok(len),
            _ => Err(ExceptionCode::ServerDeviceFailure),
        }
    }
}
