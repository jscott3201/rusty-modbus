//! Device identification: FC 0x2B with MEI type 0x0E.

use rusty_modbus_codec::request::ReadDeviceIdentificationRequest;
use rusty_modbus_codec::response::device_id::ReadDeviceIdentificationResponse;
use rusty_modbus_core::client::Reason;
use rusty_modbus_core::rtu::AnswerError;
use rusty_modbus_types::{DeviceIdCode, UnitId};

use crate::client::ModbusClient;
use crate::error::ClientError;
use crate::methods::data;
use crate::session::SessionRetirementReason;

/// There are three basic objects, so more pages than that cannot be right.
const MAX_BASIC_DEVICE_ID_RESPONSE_PAGES: u8 = 3;

/// What a device says about itself, see [`ModbusClient::read_device_identification`].
///
/// These are the three objects that each device has to have. One that did not send all of them
/// has a `None` here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceIdentification {
    /// The name of the vendor (object 0x00).
    pub vendor_name: Option<String>,
    /// The code of the product (object 0x01).
    pub product_code: Option<String>,
    /// The revision, major and minor (object 0x02).
    pub major_minor_revision: Option<String>,
}

impl ModbusClient {
    /// Read the basic device identification (FC 0x2B, MEI type 0x0E).
    ///
    /// The client asks for more if the device says that more follows. Each page is a request of
    /// its own, so a shutdown can come between two of them.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError`] if a request cannot be sent, if no good answer comes, or if the
    /// answer is an exception. An answer also has to lead to a page after it.
    pub async fn read_device_identification(
        &self,
        unit_id: UnitId,
    ) -> Result<DeviceIdentification, ClientError> {
        let mut identification = DeviceIdentification::default();
        let mut object_id = 0;

        for page_number in 1.. {
            let request = ReadDeviceIdentificationRequest {
                device_id_code: DeviceIdCode::BasicStream,
                object_id,
            };
            let answer = data(self.call(unit_id, &request).await?, 1);
            let page = ReadDeviceIdentificationResponse::decode(&answer).map_err(|error| {
                ClientError::BadAnswer(Reason::WrongAnswer(AnswerError::Decode(error)))
            })?;

            for object in page.objects() {
                let value = String::from_utf8_lossy(object.value).into_owned();
                match object.id {
                    0x00 => identification.vendor_name = Some(value),
                    0x01 => identification.product_code = Some(value),
                    0x02 => identification.major_minor_revision = Some(value),
                    _ => {} // The device sent more than the basic objects.
                }
            }

            if !page.more_follows {
                return Ok(identification);
            }
            let error = if page_number == MAX_BASIC_DEVICE_ID_RESPONSE_PAGES {
                ClientError::DeviceIdentificationPaginationLimit { limit: page_number }
            } else if page.next_object_id <= object_id {
                ClientError::InvalidDeviceIdentificationContinuation {
                    previous_object_id: object_id,
                    next_object_id: page.next_object_id,
                }
            } else {
                object_id = page.next_object_id;
                continue;
            };
            self.retire(SessionRetirementReason::TypedResponseDataInvalid);
            return Err(error);
        }
        unreachable!("the last page ends the loop")
    }
}
