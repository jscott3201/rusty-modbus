//! From the result of the last access to the answer.

use rusty_modbus_codec::RequestPdu;
use rusty_modbus_codec::request::{
    ReadCoilsRequest, ReadDeviceIdentificationRequest, ReadDiscreteInputsRequest,
    ReadHoldingRegistersRequest, ReadInputRegistersRequest, ReadWriteMultipleRegistersRequest,
};
use rusty_modbus_types::{ExceptionCode, MAX_FIFO_VALUES, MAX_PDU_SIZE};

use super::access::Done;
use super::check::{FILE_READ_HEADER, is_diagnostic_len};
use super::device_id::{self, DeviceIdentification};
use super::request::Request;

/// The most event bytes in the answer to 0x0C (V1.1b3, §6.10).
pub(super) const MAX_EVENTS: usize = 64;

const FAILURE: ExceptionCode = ExceptionCode::ServerDeviceFailure;

impl Request<'_> {
    /// Writes all that the store has not, and returns the length of the PDU.
    pub(super) fn encode(
        &mut self,
        done: Done,
        identification: Option<&DeviceIdentification<'_>>,
    ) -> Result<usize, ExceptionCode> {
        self.repeat(1)?;
        match self.decoded {
            RequestPdu::ReadCoils(ReadCoilsRequest { quantity, .. })
            | RequestPdu::ReadDiscreteInputs(ReadDiscreteInputsRequest { quantity, .. }) => {
                done.completed()?;
                self.count_bytes(usize::from(quantity.0).div_ceil(8))
            }
            RequestPdu::ReadHoldingRegisters(ReadHoldingRegistersRequest { quantity, .. })
            | RequestPdu::ReadInputRegisters(ReadInputRegistersRequest { quantity, .. })
            | RequestPdu::ReadWriteMultipleRegisters(ReadWriteMultipleRegistersRequest {
                read_quantity: quantity,
                ..
            }) => {
                done.completed()?;
                self.count_bytes(2 * usize::from(quantity.0))
            }
            RequestPdu::ReadFileRecord(_) => {
                done.completed()?;
                self.count_bytes(self.file_read_len - FILE_READ_HEADER)
            }
            RequestPdu::WriteSingleCoil(_)
            | RequestPdu::WriteSingleRegister(_)
            | RequestPdu::MaskWriteRegister(_)
            | RequestPdu::WriteFileRecord(_) => {
                done.completed()?;
                self.repeat(self.pdu.len())
            }
            RequestPdu::WriteMultipleCoils(_) | RequestPdu::WriteMultipleRegisters(_) => {
                done.completed()?;
                // The function code, the address and the count.
                self.repeat(5)
            }
            RequestPdu::ReadExceptionStatus => {
                let Done::ExceptionStatus(status) = done else {
                    return Err(FAILURE);
                };
                self.answer[1] = status;
                Ok(2)
            }
            RequestPdu::Diagnostics(request) => {
                let len = done.length(MAX_PDU_SIZE - 3)?;
                if !is_diagnostic_len(request.sub_function, len) {
                    return Err(FAILURE);
                }
                // The function code and the sub-function.
                Ok(self.repeat(3)? + len)
            }
            RequestPdu::GetCommEventCounter => {
                let Done::CommEventCounter(counter) = done else {
                    return Err(FAILURE);
                };
                self.answer[1..3].copy_from_slice(&counter.status.to_be_bytes());
                self.answer[3..5].copy_from_slice(&counter.event_count.to_be_bytes());
                Ok(5)
            }
            RequestPdu::GetCommEventLog => {
                let Done::CommEventLog(log) = done else {
                    return Err(FAILURE);
                };
                let len = Done::Length(log.len).length(MAX_EVENTS)?;
                self.answer[2..4].copy_from_slice(&log.status.to_be_bytes());
                self.answer[4..6].copy_from_slice(&log.event_count.to_be_bytes());
                self.answer[6..8].copy_from_slice(&log.message_count.to_be_bytes());
                self.count_bytes(6 + len)
            }
            RequestPdu::ReportServerId => {
                let len = done.length(MAX_PDU_SIZE - 2)?;
                self.count_bytes(len)
            }
            RequestPdu::ReadFifoQueue(_) => {
                let Done::RegisterCount(count) = done else {
                    return Err(FAILURE);
                };
                // The specification has a code of its own for a queue that is too long
                // (V1.1b3, §6.18).
                let count = u16::try_from(count)
                    .ok()
                    .filter(|count| *count <= MAX_FIFO_VALUES)
                    .ok_or(ExceptionCode::IllegalDataValue)?;
                // The length in bytes, which includes the count, and then the count.
                self.answer[1..3].copy_from_slice(&(2 + 2 * count).to_be_bytes());
                self.answer[3..5].copy_from_slice(&count.to_be_bytes());
                Ok(5 + 2 * usize::from(count))
            }
            RequestPdu::EncapsulatedInterface(_) => {
                let identification = identification.ok_or(ExceptionCode::IllegalFunction)?;
                let request = self.pdu.get(1..).unwrap_or_default();
                let request = ReadDeviceIdentificationRequest::decode(request)
                    .map_err(|_| ExceptionCode::IllegalDataValue)?;
                device_id::encode(request, identification, self.answer)
            }
            RequestPdu::Custom(..) => Ok(1 + done.length(MAX_PDU_SIZE - 1)?),
        }
    }

    /// Copies the first `len` bytes of the request to the answer.
    pub(super) fn repeat(&mut self, len: usize) -> Result<usize, ExceptionCode> {
        let source = self.pdu.get(..len).ok_or(FAILURE)?;
        self.answer
            .get_mut(..len)
            .ok_or(FAILURE)?
            .copy_from_slice(source);
        Ok(len)
    }

    /// Writes how many bytes follow the byte after the function code.
    fn count_bytes(&mut self, count: usize) -> Result<usize, ExceptionCode> {
        self.answer[1] = u8::try_from(count).map_err(|_| FAILURE)?;
        Ok(2 + count)
    }
}
