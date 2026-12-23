//! From a checked request to its accesses.

use rusty_modbus_codec::RequestPdu;
use rusty_modbus_codec::request::FileSubRequest;
use rusty_modbus_types::{
    DataTable, DiagnosticSubFunction, ExceptionCode, MAX_FIFO_VALUES, MAX_PDU_SIZE,
};

use super::access::{Access, Done};
use super::answer::MAX_EVENTS;
use super::check::{FILE_READ_GROUP_HEADER, FILE_READ_HEADER, check, runs_on_broadcast};
use super::device_id::DeviceIdentification;
use super::{Bits, BitsMut, Destination, Registers, RegistersMut, Reply, refuse};

const FILE_REFERENCE_TYPE: u8 = 6;

/// Checks a request PDU.
///
/// `pdu` starts with the function code. `answer` is where the answer will go. A broadcast
/// of a function that is not for broadcasts passes, but the request has no access then.
///
/// # Errors
///
/// Returns the exception code to answer with. Pass it to [`refuse`]. If a request breaks
/// several rules, this is the first of them:
///
/// 1. 01 for a function, a 0x08 sub-function or a 0x2B type that the core does not know
/// 2. 03 for a length, a count or a value
/// 3. 02 for an address range past 0xFFFF
///
/// The groups of a file request are checked in turn, each for its reference type and its
/// records (02), and then for its length (03). The size of a file read's answer comes last
/// (03).
pub fn accept<'a>(
    pdu: &'a [u8],
    destination: Destination,
    answer: &'a mut [u8; MAX_PDU_SIZE],
) -> Result<Request<'a>, ExceptionCode> {
    let decoded = check(pdu)?;
    let runs = match destination {
        // The answer to 0x2B comes from the device identification.
        Destination::Unit(_) => !matches!(decoded, RequestPdu::EncapsulatedInterface(_)),
        Destination::Broadcast => runs_on_broadcast(&decoded),
    };
    let groups = match &decoded {
        RequestPdu::ReadFileRecord(request) => request.sub_requests,
        RequestPdu::WriteFileRecord(request) => request.sub_requests,
        _ => &[],
    };
    Ok(Request {
        pdu,
        destination,
        decoded,
        step: if runs {
            Step::Ready
        } else {
            Step::Finished(Ok(Done::Completed))
        },
        groups,
        answer,
        file_read_len: FILE_READ_HEADER,
    })
}

/// A request that has passed every check that needs no data.
///
/// It says what to ask of the store, and writes the answer. [`serve`](super::serve) uses it
/// with a synchronous store. An asynchronous host takes the same steps:
///
/// 1. [`next_access`](Self::next_access), until it returns `None`.
/// 2. [`complete`](Self::complete) after each access.
/// 3. [`answer`](Self::answer).
#[derive(Debug)]
#[must_use = "the request has not run yet"]
pub struct Request<'a> {
    pub(super) pdu: &'a [u8],
    destination: Destination,
    /// The same request, decoded.
    pub(super) decoded: RequestPdu<'a>,
    step: Step,
    /// The groups of a file request that the host has not been given yet.
    groups: &'a [u8],
    pub(super) answer: &'a mut [u8; MAX_PDU_SIZE],
    /// The size of the answer to a file read, up to the last group given out.
    pub(super) file_read_len: usize,
}

#[derive(Debug, Clone, Copy)]
enum Step {
    /// The next access can be given out.
    Ready,
    /// The host has not reported the result of the last access.
    Waiting,
    /// There is no more access.
    Finished(Result<Done, ExceptionCode>),
}

impl Request<'_> {
    /// What to ask of the store next, or `None` if there is no more.
    ///
    /// There is no more after a failure, or until the last access is
    /// [completed](Self::complete). The place for a result is set to zero first.
    pub fn next_access(&mut self) -> Option<Access<'_>> {
        if !matches!(self.step, Step::Ready) {
            return None;
        }
        self.step = Step::Waiting;

        let answer = &mut *self.answer;
        Some(match &self.decoded {
            RequestPdu::ReadCoils(request) => Access::ReadBits {
                table: DataTable::Coil,
                address: request.address.0,
                values: bits(answer, request.quantity.0),
            },
            RequestPdu::ReadDiscreteInputs(request) => Access::ReadBits {
                table: DataTable::DiscreteInput,
                address: request.address.0,
                values: bits(answer, request.quantity.0),
            },
            RequestPdu::ReadHoldingRegisters(request) => Access::ReadRegisters {
                table: DataTable::HoldingRegister,
                address: request.address.0,
                values: registers(answer, 2, request.quantity.0),
            },
            RequestPdu::ReadInputRegisters(request) => Access::ReadRegisters {
                table: DataTable::InputRegister,
                address: request.address.0,
                values: registers(answer, 2, request.quantity.0),
            },
            RequestPdu::WriteSingleCoil(request) => Access::WriteBits {
                table: DataTable::Coil,
                address: request.address.0,
                values: Bits::single(request.value.as_bool()),
            },
            RequestPdu::WriteMultipleCoils(request) => Access::WriteBits {
                table: DataTable::Coil,
                address: request.address.0,
                values: Bits::new(request.coil_values, request.quantity.0.into()),
            },
            RequestPdu::WriteSingleRegister(request) => Access::WriteRegisters {
                table: DataTable::HoldingRegister,
                address: request.address.0,
                // The value comes after the function code and the address.
                values: Registers::from_be_bytes(self.pdu.get(3..).unwrap_or_default()),
            },
            RequestPdu::WriteMultipleRegisters(request) => Access::WriteRegisters {
                table: DataTable::HoldingRegister,
                address: request.address.0,
                values: Registers::from_be_bytes(request.register_values),
            },
            RequestPdu::MaskWriteRegister(request) => Access::MaskWriteRegister {
                address: request.address.0,
                and_mask: request.and_mask,
                or_mask: request.or_mask,
            },
            RequestPdu::ReadWriteMultipleRegisters(request) => Access::ReadWriteRegisters {
                read_address: request.read_address.0,
                read: registers(answer, 2, request.read_quantity.0),
                write_address: request.write_address.0,
                write: Registers::from_be_bytes(request.write_register_values),
            },
            RequestPdu::ReadExceptionStatus => Access::ReadExceptionStatus,
            RequestPdu::Diagnostics(request) => Access::Diagnostics {
                sub_function: request.sub_function,
                data: request.data,
                answer: space(answer, 3, MAX_PDU_SIZE - 3),
            },
            RequestPdu::GetCommEventCounter => Access::CommEventCounter,
            RequestPdu::GetCommEventLog => Access::CommEventLog {
                events: space(answer, 8, MAX_EVENTS),
            },
            RequestPdu::ReportServerId => Access::ServerId {
                answer: space(answer, 2, MAX_PDU_SIZE - 2),
            },
            RequestPdu::ReadFileRecord(_) => {
                read_group(&mut self.groups, &mut self.file_read_len, answer)?
            }
            RequestPdu::WriteFileRecord(_) => write_group(&mut self.groups)?,
            RequestPdu::ReadFifoQueue(request) => Access::ReadFifoQueue {
                address: request.fifo_pointer_address.0,
                values: registers(answer, 5, MAX_FIFO_VALUES),
            },
            &RequestPdu::Custom(function_code, data) => match self.destination {
                Destination::Unit(unit_id) => Access::CustomFunction {
                    unit_id,
                    function_code,
                    data,
                    answer: space(answer, 1, MAX_PDU_SIZE - 1),
                },
                Destination::Broadcast => return None,
            },
            RequestPdu::EncapsulatedInterface(_) => return None,
        })
    }

    /// Reports what the store returned for the last access.
    ///
    /// A call without an access before it does nothing.
    pub fn complete(&mut self, result: Result<Done, ExceptionCode>) {
        if matches!(self.step, Step::Waiting) {
            self.step = match result {
                Ok(Done::Completed) if !self.groups.is_empty() => Step::Ready,
                result => Step::Finished(result),
            };
        }
    }

    /// Writes the answer to the start of the buffer that [`accept`] was given. `None` means
    /// that nothing is to be sent.
    ///
    /// Without an `identification`, 0x2B type 0x0E is answered with 01. If the host has left
    /// out an access or a result, the answer is 04.
    #[must_use = "the answer has to be sent"]
    pub fn answer(mut self, identification: Option<&DeviceIdentification<'_>>) -> Option<Reply> {
        if self.destination == Destination::Broadcast {
            return None;
        }
        let diagnostic = match &self.decoded {
            RequestPdu::Diagnostics(request) => Some(request.sub_function),
            _ => None,
        };
        let result = match self.step {
            Step::Finished(Ok(Done::NoAnswer)) if diagnostic.is_some() => return None,
            Step::Finished(Ok(done)) => self.encode(done, identification),
            // The core sends the data back itself if the store does not.
            Step::Finished(Err(ExceptionCode::IllegalFunction))
                if diagnostic == Some(DiagnosticSubFunction::ReturnQueryData) =>
            {
                self.repeat(self.pdu.len())
            }
            Step::Finished(Err(code)) => Err(code),
            Step::Ready | Step::Waiting => Err(ExceptionCode::ServerDeviceFailure),
        };
        match result {
            Ok(len) => Some(Reply {
                len,
                exception: None,
            }),
            Err(code) => refuse(self.pdu, self.destination, code, self.answer),
        }
    }
}

/// Takes the next group off a file read, and writes the header of its answer at `len`.
fn read_group<'a>(
    groups: &mut &[u8],
    len: &mut usize,
    answer: &'a mut [u8; MAX_PDU_SIZE],
) -> Option<Access<'a>> {
    let group = split_header(groups)?;
    // This counts the reference type and the registers.
    let size = 1 + 2 * usize::from(group.record_length);
    let start = *len;
    *len += 1 + size;
    let [length, reference_type] = space(answer, start, FILE_READ_GROUP_HEADER) else {
        return None;
    };
    *length = u8::try_from(size).ok()?;
    *reference_type = FILE_REFERENCE_TYPE;
    Some(Access::ReadFileRecord {
        file: group.file_number,
        record: group.record_number,
        values: registers(answer, start + FILE_READ_GROUP_HEADER, group.record_length),
    })
}

/// Takes the next group off a file write.
fn write_group<'a>(groups: &mut &'a [u8]) -> Option<Access<'a>> {
    let group = split_header(groups)?;
    let values = groups.split_off(..2 * usize::from(group.record_length))?;
    Some(Access::WriteFileRecord {
        file: group.file_number,
        record: group.record_number,
        values: Registers::from_be_bytes(values),
    })
}

/// Takes what a group of a file request starts with. It has been checked before.
fn split_header(groups: &mut &[u8]) -> Option<FileSubRequest> {
    FileSubRequest::decode(groups.split_off(..7)?).ok()
}

/// A part of the answer for the store to fill, set to zero.
fn space(answer: &mut [u8; MAX_PDU_SIZE], start: usize, len: usize) -> &mut [u8] {
    // The checks leave no request whose answer is too long.
    let space = answer.get_mut(start..start + len).unwrap_or_default();
    space.fill(0);
    space
}

fn registers(answer: &mut [u8; MAX_PDU_SIZE], start: usize, count: u16) -> RegistersMut<'_> {
    RegistersMut::from_be_bytes(space(answer, start, 2 * usize::from(count)))
}

/// The bits after the function code and the length.
fn bits(answer: &mut [u8; MAX_PDU_SIZE], count: u16) -> BitsMut<'_> {
    let count = usize::from(count);
    BitsMut::new(space(answer, 2, count.div_ceil(8)), count)
}
