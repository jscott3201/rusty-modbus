//! The checks of a request that need no data.

use rusty_modbus_codec::request::FileSubRequest;
use rusty_modbus_codec::{DecodeError, RequestPdu, decode_request, validate};
use rusty_modbus_types::{DiagnosticSubFunction, ExceptionCode, MAX_PDU_SIZE, MeiType};

/// The function code and the length, before the groups in the answer to a file read.
pub(super) const FILE_READ_HEADER: usize = 2;
/// The length and the reference type, before the registers of a group in that answer.
pub(super) const FILE_READ_GROUP_HEADER: usize = 2;
/// The most registers in one group of a file read. That is what fits in an answer.
const MAX_FILE_READ_REGISTERS: usize =
    (MAX_PDU_SIZE - FILE_READ_HEADER - FILE_READ_GROUP_HEADER) / 2;

/// Decodes a request, or returns the exception code for the first rule that it breaks.
/// [`accept`](super::accept) has the order of the rules.
pub(super) fn check(pdu: &[u8]) -> Result<RequestPdu<'_>, ExceptionCode> {
    let start = pdu.get(..MAX_PDU_SIZE).unwrap_or(pdu);
    let checked = check_values(start);
    // Only an unknown function comes before a PDU that is too long. The codec has these
    // two the other way round.
    if pdu.len() > MAX_PDU_SIZE && !matches!(checked, Err(ExceptionCode::IllegalFunction)) {
        return Err(ExceptionCode::IllegalDataValue);
    }
    checked
}

fn check_values(pdu: &[u8]) -> Result<RequestPdu<'_>, ExceptionCode> {
    let decoded = match decode_request(pdu) {
        Ok(decoded) => decoded,
        Err(error) => {
            let code = exception_code(error);
            // The codec has no limit for the length of one group in a file read. A group
            // before the one that it refuses can be too long, and that comes first.
            if let ([0x14, _, groups @ ..], ExceptionCode::IllegalDataAddress) = (pdu, code) {
                file_read_size(groups)?;
            }
            return Err(code);
        }
    };
    match &decoded {
        RequestPdu::ReadCoils(request) => {
            validate::validate_read_coils(request.address.0, request.quantity.0)?;
        }
        RequestPdu::ReadDiscreteInputs(request) => {
            validate::validate_read_discrete_inputs(request.address.0, request.quantity.0)?;
        }
        RequestPdu::ReadHoldingRegisters(request) => {
            validate::validate_read_registers(request.address.0, request.quantity.0)?;
        }
        RequestPdu::ReadInputRegisters(request) => {
            validate::validate_read_registers(request.address.0, request.quantity.0)?;
        }
        RequestPdu::WriteMultipleCoils(request) => {
            validate::validate_write_coils(
                request.address.0,
                request.quantity.0,
                request.byte_count,
            )?;
        }
        RequestPdu::WriteMultipleRegisters(request) => {
            validate::validate_write_registers(
                request.address.0,
                request.quantity.0,
                request.byte_count,
            )?;
        }
        RequestPdu::ReadWriteMultipleRegisters(request) => {
            validate::validate_read_write_registers(
                request.read_address.0,
                request.read_quantity.0,
                request.write_address.0,
                request.write_quantity.0,
                request.write_byte_count,
            )?;
        }
        RequestPdu::ReadFileRecord(request) => {
            if file_read_size(request.sub_requests)? > MAX_PDU_SIZE {
                return Err(ExceptionCode::IllegalDataValue);
            }
        }
        RequestPdu::Diagnostics(request) => {
            if !is_diagnostic_len(request.sub_function, request.data.len()) {
                return Err(ExceptionCode::IllegalDataValue);
            }
        }
        RequestPdu::EncapsulatedInterface(request) => {
            if request.mei_type != MeiType::ReadDeviceIdentification {
                return Err(ExceptionCode::IllegalFunction);
            }
        }
        // The codec has checked all there is. A single address is always in range.
        RequestPdu::WriteSingleCoil(_)
        | RequestPdu::WriteSingleRegister(_)
        | RequestPdu::MaskWriteRegister(_)
        | RequestPdu::ReadFifoQueue(_)
        | RequestPdu::WriteFileRecord(_)
        | RequestPdu::ReadExceptionStatus
        | RequestPdu::GetCommEventCounter
        | RequestPdu::GetCommEventLog
        | RequestPdu::ReportServerId
        | RequestPdu::Custom(..) => {}
    }
    Ok(decoded)
}

fn exception_code(error: DecodeError) -> ExceptionCode {
    match error {
        DecodeError::UnknownFunctionCode(_)
        | DecodeError::UnknownDiagnosticSubFunction(_)
        | DecodeError::UnknownMeiType(_) => ExceptionCode::IllegalFunction,
        DecodeError::InvalidReferenceType(_) | DecodeError::FileRecordOutOfRange { .. } => {
            ExceptionCode::IllegalDataAddress
        }
        _ => ExceptionCode::IllegalDataValue,
    }
}

/// Checks the groups of a file read in turn, and returns the size of the answer.
fn file_read_size(groups: &[u8]) -> Result<usize, ExceptionCode> {
    let mut size = FILE_READ_HEADER;
    for group in groups.as_chunks::<7>().0 {
        let group = FileSubRequest::decode(group).map_err(exception_code)?;
        let registers = usize::from(group.record_length);
        if registers > MAX_FILE_READ_REGISTERS {
            return Err(ExceptionCode::IllegalDataValue);
        }
        size += FILE_READ_GROUP_HEADER + 2 * registers;
    }
    Ok(size)
}

/// Whether a function runs when the request is for every device on the line.
pub(super) const fn runs_on_broadcast(request: &RequestPdu<'_>) -> bool {
    match request {
        RequestPdu::WriteSingleCoil(_)
        | RequestPdu::WriteSingleRegister(_)
        | RequestPdu::Diagnostics(_)
        | RequestPdu::WriteMultipleCoils(_)
        | RequestPdu::WriteMultipleRegisters(_)
        | RequestPdu::WriteFileRecord(_)
        | RequestPdu::MaskWriteRegister(_) => true,
        // 0x17 writes as well, but it reads, and nothing can be answered.
        RequestPdu::ReadWriteMultipleRegisters(_)
        | RequestPdu::ReadCoils(_)
        | RequestPdu::ReadDiscreteInputs(_)
        | RequestPdu::ReadHoldingRegisters(_)
        | RequestPdu::ReadInputRegisters(_)
        | RequestPdu::ReadExceptionStatus
        | RequestPdu::GetCommEventCounter
        | RequestPdu::GetCommEventLog
        | RequestPdu::ReportServerId
        | RequestPdu::ReadFileRecord(_)
        | RequestPdu::ReadFifoQueue(_)
        | RequestPdu::EncapsulatedInterface(_)
        | RequestPdu::Custom(..) => false,
    }
}

/// Whether the data of a diagnostic, in a request or an answer, can have this length. It is
/// one word, and only 0x0000 may have more or less than that (V1.1b3, §6.8.1).
pub(super) fn is_diagnostic_len(sub_function: DiagnosticSubFunction, len: usize) -> bool {
    match sub_function {
        DiagnosticSubFunction::ReturnQueryData => len.is_multiple_of(2),
        _ => len == 2,
    }
}
