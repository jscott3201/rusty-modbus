//! Read Device Identification (0x2B, type 0x0E).

use rusty_modbus_codec::request::ReadDeviceIdentificationRequest;
use rusty_modbus_types::{DeviceIdCode, DeviceIdObject, ExceptionCode, MAX_PDU_SIZE};

/// Function, type, access code, conformity level, whether more follows, the next object,
/// and the number of objects.
const HEADER_SIZE: usize = 7;
/// The id and the length of an object.
const OBJECT_HEADER_SIZE: usize = 2;
/// The longest text that fits in an answer of its own.
const MAX_TEXT_SIZE: usize = MAX_PDU_SIZE - HEADER_SIZE - OBJECT_HEADER_SIZE;

const LAST_BASIC: u8 = DeviceIdObject::MajorMinorRevision as u8;
const LAST_REGULAR: u8 = DeviceIdObject::UserApplicationName as u8;

/// The texts that describe a device to its clients (0x2B, type 0x0E).
///
/// The specification asks for the first three, and for ASCII. A text over 244 bytes does
/// not fit in an answer, so requests that cover it are answered with 04.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeviceIdentification<'a> {
    /// The vendor name, object 0x00.
    pub vendor_name: &'a str,
    /// The product code, object 0x01.
    pub product_code: &'a str,
    /// The revision, object 0x02.
    pub major_minor_revision: &'a str,
    /// The vendor's address on the web, object 0x03.
    pub vendor_url: Option<&'a str>,
    /// The product name, object 0x04.
    pub product_name: Option<&'a str>,
    /// The model name, object 0x05.
    pub model_name: Option<&'a str>,
    /// The name of the application, object 0x06.
    pub user_application_name: Option<&'a str>,
}

impl<'a> DeviceIdentification<'a> {
    /// The three texts that every device has. Set the others if there are any.
    #[must_use]
    pub const fn new(
        vendor_name: &'a str,
        product_code: &'a str,
        major_minor_revision: &'a str,
    ) -> Self {
        Self {
            vendor_name,
            product_code,
            major_minor_revision,
            vendor_url: None,
            product_name: None,
            model_name: None,
            user_application_name: None,
        }
    }

    fn object(&self, id: u8) -> Option<&'a str> {
        match DeviceIdObject::from_raw(id)? {
            DeviceIdObject::VendorName => Some(self.vendor_name),
            DeviceIdObject::ProductCode => Some(self.product_code),
            DeviceIdObject::MajorMinorRevision => Some(self.major_minor_revision),
            DeviceIdObject::VendorUrl => self.vendor_url,
            DeviceIdObject::ProductName => self.product_name,
            DeviceIdObject::ModelName => self.model_name,
            DeviceIdObject::UserApplicationName => self.user_application_name,
        }
    }

    /// Basic or regular identification, each with access to single objects.
    fn conformity_level(&self) -> u8 {
        let regular = (LAST_BASIC + 1..=LAST_REGULAR).any(|id| self.object(id).is_some());
        if regular { 0x82 } else { 0x81 }
    }
}

/// Writes the answer after the function code, and returns the length of the PDU.
pub(super) fn encode(
    request: ReadDeviceIdentificationRequest,
    identification: &DeviceIdentification<'_>,
    answer: &mut [u8; MAX_PDU_SIZE],
) -> Result<usize, ExceptionCode> {
    let access = request.device_id_code;
    let asked = request.object_id;
    let known = identification.object(asked).is_some();
    let covered = match access {
        DeviceIdCode::Individual if known => asked..=asked,
        DeviceIdCode::Individual => return Err(ExceptionCode::IllegalDataAddress),
        DeviceIdCode::BasicStream => 0..=LAST_BASIC,
        // There are no extended objects, so the answer is the regular ones.
        DeviceIdCode::RegularStream | DeviceIdCode::ExtendedStream => 0..=LAST_REGULAR,
    };
    let mut texts = covered.clone().filter_map(|id| identification.object(id));
    if texts.any(|text| text.len() > MAX_TEXT_SIZE) {
        return Err(ExceptionCode::ServerDeviceFailure);
    }

    // A stream that asks for an object it does not cover starts again (V1.1b3, §6.21).
    let first = if known && covered.contains(&asked) {
        asked
    } else {
        *covered.start()
    };
    let mut len = HEADER_SIZE;
    let mut count = 0;
    let mut next = None;
    for id in first..=*covered.end() {
        let Some(text) = identification.object(id) else {
            continue;
        };
        let end = len + OBJECT_HEADER_SIZE + text.len();
        let Some([object_id, size, value @ ..]) = answer.get_mut(len..end) else {
            next = Some(id);
            break;
        };
        *object_id = id;
        *size = u8::try_from(text.len()).map_err(|_| ExceptionCode::ServerDeviceFailure)?;
        value.copy_from_slice(text.as_bytes());
        len = end;
        count += 1;
    }

    answer[1] = 0x0E;
    answer[2] = access.code();
    answer[3] = identification.conformity_level();
    answer[4] = if next.is_some() { 0xFF } else { 0x00 };
    answer[5] = next.unwrap_or(0);
    answer[6] = count;
    Ok(len)
}
