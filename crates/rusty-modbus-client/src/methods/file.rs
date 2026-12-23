//! File records: FC 0x14 and 0x15.

use bytes::Bytes;
use rusty_modbus_codec::request::{ReadFileRecordRequest, WriteFileRecordRequest};
use rusty_modbus_frame::owned::{OwnedReadFileRecordResponse, OwnedWriteFileRecordResponse};
use rusty_modbus_types::UnitId;

use crate::client::ModbusClient;
use crate::error::ClientError;
use crate::methods::{checked_byte_count, data};

const MIN_BYTE_COUNT: u8 = 0x07;
const MAX_BYTE_COUNT: u8 = 0xF5;

/// The number of bytes in the data of a checked answer, which has at most 253 in all.
fn byte_count(data: &Bytes) -> u8 {
    u8::try_from(data.len()).unwrap_or(u8::MAX)
}

impl ModbusClient {
    /// Read file records (FC 0x14).
    ///
    /// `sub_request_data` has 7 bytes for each record: the reference type `0x06`, the file
    /// number (2), the record number (2) and the record length (2).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception. An answer is good if it has each record in the length that
    /// was asked for.
    pub async fn read_file_record(
        &self,
        unit_id: UnitId,
        sub_request_data: &[u8],
    ) -> Result<OwnedReadFileRecordResponse, ClientError> {
        let request = ReadFileRecordRequest {
            byte_count: checked_byte_count(sub_request_data.len(), MIN_BYTE_COUNT, MAX_BYTE_COUNT)?,
            sub_requests: sub_request_data,
        };
        let data = data(self.call(unit_id, &request).await?, 2);
        Ok(OwnedReadFileRecordResponse {
            byte_count: byte_count(&data),
            data,
        })
    }

    /// Write file records (FC 0x15).
    ///
    /// `sub_request_data` has for each record the reference type `0x06`, the file number (2),
    /// the record number (2), the record length (2) and the registers.
    ///
    /// The answer repeats the request. After a broadcast, which gets no answer, this returns
    /// the data of the request.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if the request cannot be sent, if no good answer comes, or if
    /// the answer is an exception.
    pub async fn write_file_record(
        &self,
        unit_id: UnitId,
        sub_request_data: &[u8],
    ) -> Result<OwnedWriteFileRecordResponse, ClientError> {
        let request = WriteFileRecordRequest {
            byte_count: checked_byte_count(sub_request_data.len(), MIN_BYTE_COUNT, MAX_BYTE_COUNT)?,
            sub_requests: sub_request_data,
        };
        let answer = self.call(unit_id, &request).await?;
        let data = if self.is_broadcast(unit_id) {
            Bytes::copy_from_slice(sub_request_data)
        } else {
            data(answer, 2)
        };
        Ok(OwnedWriteFileRecordResponse {
            byte_count: byte_count(&data),
            data,
        })
    }
}
