//! What a request asks of the store, and what the store says about it.

use rusty_modbus_types::{DataTable, DiagnosticSubFunction, ExceptionCode};

use super::{Bits, BitsMut, CommEventCounter, CommEventLog, Registers, RegistersMut};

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
        table: DataTable,
        address: u16,
        values: BitsMut<'a>,
    },
    /// 0x03 and 0x04. Report [`Done::Completed`].
    ReadRegisters {
        table: DataTable,
        address: u16,
        values: RegistersMut<'a>,
    },
    /// 0x05 and 0x0F. Report [`Done::Completed`].
    WriteBits {
        table: DataTable,
        address: u16,
        values: Bits<'a>,
    },
    /// 0x06 and 0x10. Report [`Done::Completed`].
    WriteRegisters {
        table: DataTable,
        address: u16,
        values: Registers<'a>,
    },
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
    /// 0x18. Report [`Done::Length`], in registers.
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

/// What the store returned for an [`Access`].
///
/// One that does not belong to the access is answered with 04.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Done {
    /// The values were read or written.
    Completed,
    /// The store used this much of its space: registers for 0x18, bytes for the others.
    Length(usize),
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

    /// The length, if the space of `max` could hold it.
    pub(super) const fn length(self, max: usize) -> Result<usize, ExceptionCode> {
        match self {
            Self::Length(len) if len <= max => Ok(len),
            _ => Err(ExceptionCode::ServerDeviceFailure),
        }
    }
}
