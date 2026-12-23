//! The expected length of a frame, for a host that cannot measure silence.

use core::fmt;

use rusty_modbus_types::{MAX_PDU_SIZE, RTU_CRC_LEN, UNIT_ID_BROADCAST};

use super::answer::requested_bytes;
use super::frame::Frame;

pub(super) const EXCEPTION_BIT: u8 = 0x80;
/// Unit identifier, function code, exception code and CRC.
const EXCEPTION_ADU_SIZE: usize = 5;

pub(super) const DIAGNOSTICS: u8 = 0x08;
pub(super) const RETURN_QUERY_DATA: [u8; 2] = [0x00, 0x00];
const FORCE_LISTEN_ONLY_MODE: [u8; 2] = [0x00, 0x04];

pub(super) const ENCAPSULATED_INTERFACE: u8 = 0x2B;
pub(super) const DEVICE_IDENTIFICATION: u8 = 0x0E;

/// Where a PDU says how long it is.
///
/// Sizes and positions count the bytes after the function code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LengthRule {
    /// Always this many bytes.
    Fixed(u8),
    /// The byte at `at` is the number of bytes after it.
    CountU8 {
        /// The position of the count.
        at: u8,
    },
    /// The two bytes at `at`, high byte first, are the number of bytes after them.
    CountU16 {
        /// The position of the first byte of the count.
        at: u8,
    },
}

impl LengthRule {
    /// The number of bytes up to the end of the count, and the count if it is in `data`,
    /// which is what follows the function code.
    fn read(self, data: &[u8]) -> (usize, Option<usize>) {
        match self {
            Self::Fixed(size) => (usize::from(size), Some(0)),
            Self::CountU8 { at } => {
                let at = usize::from(at);
                (at + 1, data.get(at).copied().map(usize::from))
            }
            Self::CountU16 { at } => {
                let at = usize::from(at);
                let count = data.get(at..).and_then(<[u8]>::first_chunk);
                (at + 2, count.map(|&c| usize::from(u16::from_be_bytes(c))))
            }
        }
    }

    /// The number of bytes that should follow the function code. A count that is not in
    /// `data` is taken as 0, and the result is then above the size of `data`.
    pub(super) fn data_size(self, data: &[u8]) -> usize {
        let (before, count) = self.read(data);
        before + count.unwrap_or(0)
    }

    /// The size of the frame whose PDU has `data` after the function code, or `None`
    /// if the count has not arrived.
    fn adu_size(self, data: &[u8]) -> Result<Option<usize>, LengthError> {
        let (before, count) = self.read(data);
        // Even with a count of zero this must fit, so check it before waiting.
        let least = adu_size(1 + before)?;
        match count {
            Some(0) => Ok(Some(least)),
            Some(count) => adu_size(1 + before + count).map(Some),
            None => Ok(None),
        }
    }
}

/// The request whose answer is due.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct PendingRequest<'a> {
    /// The unit that the request went to.
    pub unit_id: u8,
    /// The function code and data of the request.
    pub pdu: &'a [u8],
    /// The length of the answer, for a custom function or a type of FC 0x2B other
    /// than 0x0E. An answer of another length does not fit. It is not used for any other
    /// function, because the protocol gives the length of those.
    pub answer_length: Option<LengthRule>,
}

impl<'a> PendingRequest<'a> {
    /// A request with no rule for its answer. Set
    /// [`answer_length`](Self::answer_length) if it needs one.
    #[must_use]
    pub const fn new(unit_id: u8, pdu: &'a [u8]) -> Self {
        Self {
            unit_id,
            pdu,
            answer_length: None,
        }
    }

    /// Whether an answer is due. A broadcast gets none, and neither does FC 0x08
    /// sub-function 0x0004.
    #[must_use]
    pub fn expects_answer(&self) -> bool {
        self.unit_id != UNIT_ID_BROADCAST && !self.is_force_listen_only()
    }

    /// Whether this is the request that a device never answers.
    pub(crate) fn is_force_listen_only(&self) -> bool {
        self.pdu.first() == Some(&DIAGNOSTICS)
            && self.pdu.get(1..3) == Some(&FORCE_LISTEN_ONLY_MODE)
    }

    /// Checks that [`response_length`] will find the end of the answer, if one is due.
    ///
    /// A host that goes by the length calls this first, and does not send a request
    /// that fails here.
    ///
    /// # Errors
    ///
    /// Returns [`LengthError`] when the answer has no length without a rule from the
    /// caller, or when the rule allows no frame.
    pub fn check_answer_length(&self) -> Result<(), LengthError> {
        if !self.expects_answer() {
            return Ok(());
        }
        let function_code = self.pdu.first().copied().unwrap_or(0);
        // The answer repeats the request up to its sub-function or type.
        let repeated = match function_code {
            DIAGNOSTICS => 3,
            ENCAPSULATED_INTERFACE => 2,
            _ => 1,
        };
        match self.pdu.get(..repeated) {
            Some(repeated) if function_code & EXCEPTION_BIT == 0 => {
                let mut answer = [self.unit_id; 4];
                let answer = &mut answer[..=repeated.len()];
                answer[1..].copy_from_slice(repeated);
                response_length(answer, Some(self)).map(|_| ())
            }
            _ => Err(unknown(function_code)),
        }
    }
}

/// Finds the size of the request frame at the start of `input`, CRC included.
///
/// `Ok(None)` means that the bytes so far do not tell. More are needed, and it never
/// happens with 256 bytes or more. A size is from 4 to 256. It says nothing about
/// the values in the frame, so check the CRC of that many bytes next.
///
/// # Errors
///
/// Returns [`LengthError`] when no length can be found. The end of the frame is then
/// unknown.
pub fn request_length(input: &[u8]) -> Result<Option<usize>, LengthError> {
    let [_, function_code, data @ ..] = input else {
        return Ok(None);
    };
    let rule = match *function_code {
        0x01..=0x06 => LengthRule::Fixed(4),
        0x07 | 0x0B | 0x0C | 0x11 => LengthRule::Fixed(0),
        DIAGNOSTICS => return diagnostics_length(data, None),
        0x0F | 0x10 => LengthRule::CountU8 { at: 4 },
        0x14 | 0x15 => LengthRule::CountU8 { at: 0 },
        0x16 => LengthRule::Fixed(6),
        0x17 => LengthRule::CountU8 { at: 8 },
        0x18 => LengthRule::Fixed(2),
        ENCAPSULATED_INTERFACE => match data.first() {
            None => return Ok(None),
            Some(&DEVICE_IDENTIFICATION) => LengthRule::Fixed(3),
            Some(_) => return Err(unknown(ENCAPSULATED_INTERFACE)),
        },
        other => return Err(unknown(other)),
    };
    rule.adu_size(data)
}

/// Finds the size of the response frame at the start of `input`, CRC included.
///
/// `pending` is used only if the frame has its unit and function. The answer to FC
/// 0x08 sub-function 0x0000 repeats the request, and a custom function has the length
/// that the caller states, so neither has a length without it.
///
/// The result is that of [`request_length`].
///
/// # Errors
///
/// Returns [`LengthError`] when no length can be found. The end of the frame is then
/// unknown.
pub fn response_length(
    input: &[u8],
    pending: Option<&PendingRequest<'_>>,
) -> Result<Option<usize>, LengthError> {
    form_length(input, pending.and_then(AnswerForm::new))
}

/// Does the work of [`response_length`] with the form of the answer that is due.
pub(crate) fn form_length(
    input: &[u8],
    form: Option<AnswerForm>,
) -> Result<Option<usize>, LengthError> {
    let [unit_id, function_code, data @ ..] = input else {
        return Ok(None);
    };
    let form = form.filter(|form| form.unit_id == *unit_id);
    answer_length(*function_code, data, form)
}

/// What tells whether a frame can be the answer to a request, for a client that no longer
/// has the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AnswerForm {
    pub(crate) unit_id: u8,
    function_code: u8,
    /// The type of FC 0x2B.
    interface_type: Option<u8>,
    /// The length that the request fixes, or that the caller states. Without it, any length
    /// that the function allows is right.
    rule: Option<LengthRule>,
}

impl AnswerForm {
    /// Returns `None` if the request has no function code.
    pub(crate) fn new(request: &PendingRequest<'_>) -> Option<Self> {
        let (&function_code, data) = request.pdu.split_first()?;
        let rule = if caller_states_length(request.pdu) {
            request.answer_length
        } else {
            // No answer has more than 252 bytes, so 255 stands for all that are too long.
            requested_length(request.pdu)
                .map(|length| LengthRule::Fixed(u8::try_from(length).unwrap_or(u8::MAX)))
        };
        Some(Self {
            unit_id: request.unit_id,
            function_code,
            interface_type: data.first().copied(),
            rule,
        })
    }

    /// Whether `frame` has the unit, the function and the length of the answer. An
    /// exception from the unit has them too.
    pub(crate) fn is_answered_by(self, frame: &Frame<'_>) -> bool {
        let Some((&function_code, data)) = frame.pdu.split_first() else {
            return false;
        };
        let size = match self.rule {
            Some(rule) if function_code & EXCEPTION_BIT == 0 => rule.adu_size(data),
            _ => answer_length(function_code, data, None),
        };
        frame.unit_id == self.unit_id
            && function_code & !EXCEPTION_BIT == self.function_code
            && size == Ok(Some(1 + frame.pdu.len() + RTU_CRC_LEN))
    }
}

/// The number of bytes after the function code of the answer, if the request fixes it and
/// the function does not.
fn requested_length(request: &[u8]) -> Option<usize> {
    if let Some(bytes) = requested_bytes(request) {
        return Some(1 + bytes);
    }
    match request {
        // The answer repeats the request.
        [DIAGNOSTICS, 0, 0, ..] | [0x15, ..] => Some(request.len() - 1),
        [0x14, _, groups @ ..] => {
            let registers = |group: &[u8; 7]| usize::from(u16::from_be_bytes([group[5], group[6]]));
            let (groups, _) = groups.as_chunks();
            Some(
                1 + groups
                    .iter()
                    .map(|group| 2 + 2 * registers(group))
                    .sum::<usize>(),
            )
        }
        _ => None,
    }
}

/// Whether only the caller knows the length of the answer to this request.
pub(super) fn caller_states_length(request: &[u8]) -> bool {
    match request {
        [] | [0x01..=0x08 | 0x0B | 0x0C | 0x0F..=0x11 | 0x14..=0x18, ..] => false,
        [ENCAPSULATED_INTERFACE, interface_type, ..] => *interface_type != DEVICE_IDENTIFICATION,
        [_, ..] => true,
    }
}

/// Finds the size of a response frame from its function code and what has arrived of the
/// bytes after that.
fn answer_length(
    function_code: u8,
    data: &[u8],
    form: Option<AnswerForm>,
) -> Result<Option<usize>, LengthError> {
    if function_code & EXCEPTION_BIT != 0 {
        return Ok(Some(EXCEPTION_ADU_SIZE));
    }
    let form = form.filter(|form| form.function_code == function_code);

    let rule = match function_code {
        0x01..=0x04 | 0x0C | 0x11 | 0x14 | 0x15 | 0x17 => LengthRule::CountU8 { at: 0 },
        0x05 | 0x06 | 0x0B | 0x0F | 0x10 => LengthRule::Fixed(4),
        0x07 => LengthRule::Fixed(1),
        DIAGNOSTICS => return diagnostics_length(data, form.and_then(|form| form.rule)),
        0x16 => LengthRule::Fixed(6),
        0x18 => LengthRule::CountU16 { at: 0 },
        ENCAPSULATED_INTERFACE => match data.first() {
            None => return Ok(None),
            Some(&DEVICE_IDENTIFICATION) => return device_identification_length(data),
            // The type is the byte after the function code in the request as well.
            interface_type => form
                .filter(|form| form.interface_type.as_ref() == interface_type)
                .and_then(|form| form.rule)
                .ok_or(unknown(ENCAPSULATED_INTERFACE))?,
        },
        other => form.and_then(|form| form.rule).ok_or(unknown(other))?,
    };
    rule.adu_size(data)
}

/// A standard sub-function carries one data word both ways, with two exceptions.
/// 0x0000 carries any data and is answered with the same, so `echo` gives the length of that
/// answer. 0x0004 has no answer.
fn diagnostics_length(data: &[u8], echo: Option<LengthRule>) -> Result<Option<usize>, LengthError> {
    let Some(sub_function) = data.first_chunk::<2>() else {
        return Ok(None);
    };
    match u16::from_be_bytes(*sub_function) {
        0x0001..=0x0003 | 0x000A..=0x0012 | 0x0014 => LengthRule::Fixed(4).adu_size(data),
        0x0000 => echo.ok_or(unknown(DIAGNOSTICS))?.adu_size(data),
        _ => Err(unknown(DIAGNOSTICS)),
    }
}

/// FC 0x2B type 0x0E: a list of objects, each with a length of its own.
fn device_identification_length(data: &[u8]) -> Result<Option<usize>, LengthError> {
    /// Type, access code, conformity level, two bytes that tell what follows, and the
    /// number of objects.
    const HEADER_SIZE: usize = 6;

    let Some(&object_count) = data.get(HEADER_SIZE - 1) else {
        return Ok(None);
    };
    // Each object has an identifier and a length, even if it has no value. A list
    // that cannot fit with the objects still to come is refused at once.
    let least_size = |size, objects: u8| adu_size(1 + size + 2 * usize::from(objects));
    least_size(HEADER_SIZE, object_count)?;

    let mut size = HEADER_SIZE;
    for still_to_come in (0..object_count).rev() {
        let Some(&value_size) = data.get(size + 1) else {
            return Ok(None);
        };
        size += 2 + usize::from(value_size);
        least_size(size, still_to_come)?;
    }
    adu_size(1 + size).map(Some)
}

/// The size of a frame with a PDU of `pdu_size` bytes.
const fn adu_size(pdu_size: usize) -> Result<usize, LengthError> {
    if pdu_size > MAX_PDU_SIZE {
        return Err(LengthError::TooLong { length: pdu_size });
    }
    Ok(1 + pdu_size + RTU_CRC_LEN)
}

const fn unknown(function_code: u8) -> LengthError {
    LengthError::Unknown { function_code }
}

/// Why no length can be found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LengthError {
    /// Nothing gives a length for this function, or for its sub-function or type.
    Unknown {
        /// The function code in the frame.
        function_code: u8,
    },
    /// The frame says that its PDU has more than 253 bytes.
    TooLong {
        /// The size that the PDU would have at the least.
        length: usize,
    },
}

impl fmt::Display for LengthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown { function_code } => {
                write!(f, "no length rule for function code {function_code:#04X}")
            }
            Self::TooLong { length } => write!(f, "PDU of {length} bytes is above 253"),
        }
    }
}

impl core::error::Error for LengthError {}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use rusty_modbus_types::MAX_RTU_ADU_SIZE;

    use super::*;

    const UNIT: u8 = 0x11;

    fn pending(pdu: &[u8], answer_length: Option<LengthRule>) -> PendingRequest<'_> {
        let mut request = PendingRequest::new(UNIT, pdu);
        request.answer_length = answer_length;
        request
    }

    /// A frame with this PDU, and bytes after it that must not matter. The CRC does
    /// not matter either.
    fn stream(pdu: &[u8]) -> Vec<u8> {
        [&[UNIT], pdu, &[0xFF; 300]].concat()
    }

    /// Checks that `length` finds the end of `pdu` as soon as `known` bytes of it have
    /// arrived, and asks for more until then.
    #[track_caller]
    fn assert_length(
        pdu: &[u8],
        known: usize,
        length: impl Fn(&[u8]) -> Result<Option<usize>, LengthError>,
    ) {
        let stream = stream(pdu);
        for received in 0..stream.len() {
            let expected = (received > known).then_some(pdu.len() + 3);
            assert_eq!(
                length(&stream[..received]),
                Ok(expected),
                "{received} bytes of {pdu:02X?}"
            );
        }
    }

    #[test]
    fn every_standard_request_has_a_length() {
        let forms: &[(&[u8], usize)] = &[
            (&[0x01, 0, 0, 0, 1], 1),
            (&[0x02, 0, 0, 0, 1], 1),
            (&[0x03, 0, 0, 0, 1], 1),
            (&[0x04, 0, 0, 0, 1], 1),
            (&[0x05, 0, 0, 0xFF, 0], 1),
            (&[0x06, 0, 0, 0, 1], 1),
            (&[0x07], 1),
            (&[0x08, 0, 1, 0, 0], 3),
            (&[0x0B], 1),
            (&[0x0C], 1),
            (&[0x0F, 0, 0, 0, 8, 1, 0], 6),
            (&[0x10, 0, 0, 0, 1, 2, 0, 1], 6),
            (&[0x11], 1),
            (&[0x14, 3, 0xAA, 0xBB, 0xCC], 2),
            (&[0x15, 2, 0xAA, 0xBB], 2),
            (&[0x16, 0, 1, 0xFF, 0, 0, 1], 1),
            (&[0x17, 0, 0, 0, 1, 0, 2, 0, 1, 2, 0, 3], 10),
            (&[0x18, 0, 1], 1),
            (&[0x2B, 0x0E, 1, 0], 2),
        ];
        for &(pdu, known) in forms {
            assert_length(pdu, known, request_length);
        }
    }

    #[test]
    fn every_standard_response_has_a_length_without_the_request() {
        let forms: &[(&[u8], usize)] = &[
            (&[0x01, 1, 0], 2),
            (&[0x02, 1, 0], 2),
            (&[0x03, 2, 0, 1], 2),
            (&[0x04, 0], 2),
            (&[0x05, 0, 0, 0xFF, 0], 1),
            (&[0x06, 0, 0, 0, 1], 1),
            (&[0x07, 0], 1),
            (&[0x08, 0, 2, 0, 0], 3),
            (&[0x0B, 0, 0, 0, 1], 1),
            (&[0x0C, 6, 0, 0, 0, 1, 0, 1], 2),
            (&[0x0F, 0, 0, 0, 8], 1),
            (&[0x10, 0, 0, 0, 1], 1),
            (&[0x11, 2, 0xAA, 0xBB], 2),
            (&[0x14, 2, 0xAA, 0xBB], 2),
            (&[0x15, 2, 0xAA, 0xBB], 2),
            (&[0x16, 0, 1, 0xFF, 0, 0, 1], 1),
            (&[0x17, 2, 0, 1], 2),
            (&[0x18, 0, 2, 0, 1], 3),
            (&[0x2B, 0x0E, 1, 1, 0, 0, 0], 7),
            (&[0x2B, 0x0E, 1, 1, 0, 0, 2, 0, 1, b'a', 1, 1, b'z'], 12),
        ];
        for &(pdu, known) in forms {
            assert_length(pdu, known, |input| response_length(input, None));
        }
    }

    #[test]
    fn every_exception_has_five_bytes() {
        for function_code in 0x80..=0xFF {
            let pdu = [function_code, 2];
            assert_length(&pdu, 1, |input| response_length(input, None));
            assert_eq!(
                request_length(&stream(&pdu)),
                Err(LengthError::Unknown { function_code })
            );
        }
    }

    #[test]
    fn diagnostics_have_one_data_word_except_for_the_echo() {
        let one_word = |sub: u16| matches!(sub, 1..=3 | 0x0A..=0x12 | 0x14);
        for sub_function in 0..=0x20_u16 {
            let [high, low] = sub_function.to_be_bytes();
            let input = stream(&[0x08, high, low, 0x12, 0x34]);
            let expected = if one_word(sub_function) {
                Ok(Some(8))
            } else {
                Err(unknown(0x08))
            };
            assert_eq!(request_length(&input), expected, "{sub_function:#06X}");
            assert_eq!(response_length(&input, None), expected);
        }
    }

    #[test]
    fn the_diagnostic_echo_is_as_long_as_its_request() {
        for data_size in [0, 1, 2, 7, 250] {
            let request = [&[0x08, 0, 0][..], &vec![0x5A; data_size]].concat();
            assert_length(&request, 3, |input| {
                response_length(input, Some(&pending(&request, None)))
            });
        }

        let request = vec![0x08; MAX_PDU_SIZE + 1];
        let request = [&[0x08, 0, 0], &request[3..]].concat();
        assert_eq!(
            response_length(&stream(&request), Some(&pending(&request, None))),
            Err(LengthError::TooLong { length: 254 })
        );
    }

    #[test]
    fn the_request_counts_only_for_its_unit_function_and_type() {
        let rule = Some(LengthRule::Fixed(2));
        let echo = stream(&[0x08, 0, 0, 1, 2]);
        let custom = stream(&[0x41, 1, 2]);
        let interface = stream(&[0x2B, 0x0D, 1]);

        assert_eq!(
            response_length(&custom, Some(&pending(&[0x41], rule))),
            Ok(Some(6))
        );
        assert_eq!(
            response_length(&interface, Some(&pending(&[0x2B, 0x0D], rule))),
            Ok(Some(6))
        );

        let another_unit = |pdu| PendingRequest {
            unit_id: UNIT + 1,
            ..pending(pdu, rule)
        };
        let cases = [
            (&echo, another_unit(&[0x08, 0, 0, 1, 2])),
            (&echo, pending(&[0x08, 0, 1, 1, 2], rule)),
            (&echo, pending(&[0x08], rule)),
            (&echo, pending(&[0x41, 0, 0, 1, 2], rule)),
            (&custom, another_unit(&[0x41])),
            (&custom, pending(&[0x42], rule)),
            (&custom, pending(&[], rule)),
            (&custom, pending(&[0x41], None)),
            (&interface, another_unit(&[0x2B, 0x0D])),
            (&interface, pending(&[0x2B, 0x0E], rule)),
            (&interface, pending(&[0x2B], rule)),
            (&interface, pending(&[0x2B, 0x0D], None)),
        ];
        for (input, request) in cases {
            assert_eq!(
                response_length(input, Some(&request)),
                Err(unknown(input[1])),
                "{request:02X?}"
            );
        }
        for input in [&echo, &custom, &interface] {
            assert_eq!(response_length(input, None), Err(unknown(input[1])));
        }
    }

    #[test]
    fn a_custom_answer_has_the_length_that_the_caller_states() {
        let cases: &[(&[u8], LengthRule, usize)] = &[
            (&[0x41], LengthRule::Fixed(0), 1),
            (&[0x41, 9, 9, 9], LengthRule::Fixed(3), 1),
            (&[0x41, 1, 9], LengthRule::CountU8 { at: 0 }, 2),
            (&[0x41, 9, 9, 2, 9, 9], LengthRule::CountU8 { at: 2 }, 4),
            (&[0x41, 0, 1, 9], LengthRule::CountU16 { at: 0 }, 3),
            (&[0x41, 9, 0, 0], LengthRule::CountU16 { at: 1 }, 4),
        ];
        for &(pdu, rule, known) in cases {
            let request = pending(&[0x41, 7], Some(rule));
            assert_length(pdu, known, |input| response_length(input, Some(&request)));
        }

        // An exception ends the wait whatever the rule says.
        let request = pending(&[0x41], Some(LengthRule::Fixed(9)));
        assert_length(&[0xC1, 1], 1, |input| {
            response_length(input, Some(&request))
        });
    }

    #[test]
    fn a_rule_for_a_standard_function_is_not_used() {
        let rule = Some(LengthRule::Fixed(77));
        for pdu in [
            &[0x03, 2, 0, 1][..],
            &[0x08, 0, 1, 0, 0],
            &[0x2B, 0x0E, 1, 1, 0, 0, 0],
        ] {
            assert_eq!(
                response_length(&stream(pdu), Some(&pending(pdu, rule))),
                Ok(Some(pdu.len() + 3))
            );
        }
    }

    #[test]
    fn a_request_is_refused_if_its_answer_has_no_length() {
        let rule = Some(LengthRule::Fixed(2));
        let forms: &[(&[u8], bool)] = &[
            (&[0x01, 0, 0, 0, 1], true),
            // The address is not taken for a count in the answer.
            (&[0x03, 0xFF, 0xFF, 0, 1], true),
            (&[0x07], true),
            (&[0x08, 0, 0, 1, 2, 3], true),
            (&[0x08, 0, 1, 0, 0], true),
            (&[0x08, 0, 5, 0, 0], false),
            (&[0x08, 0], false),
            (&[0x18, 0, 1], true),
            (&[0x2B, 0x0E, 1, 0], true),
            (&[0x2B], false),
        ];
        for &(pdu, known) in forms {
            for rule in [None, rule] {
                let expected = if known { Ok(()) } else { Err(unknown(pdu[0])) };
                assert_eq!(pending(pdu, rule).check_answer_length(), expected);
            }
        }

        for pdu in [&[0x41, 1][..], &[0x09], &[0x2B, 0x0D, 1]] {
            assert_eq!(
                pending(pdu, None).check_answer_length(),
                Err(unknown(pdu[0]))
            );
            assert_eq!(pending(pdu, rule).check_answer_length(), Ok(()));
        }
        assert_eq!(
            pending(&[0x41], Some(LengthRule::Fixed(253))).check_answer_length(),
            Err(LengthError::TooLong { length: 254 })
        );
        for pdu in [&[0xC1][..], &[]] {
            assert!(pending(pdu, rule).check_answer_length().is_err());
        }
    }

    #[test]
    fn a_request_without_an_answer_needs_no_length() {
        for (unit_id, pdu, expected) in [
            (0, &[0x06, 0, 1, 0, 1][..], false),
            (0, &[0x41], false),
            (UNIT, &[0x08, 0, 4, 0, 0], false),
            (UNIT, &[0x08, 0, 0, 0, 4], true),
            (UNIT, &[0x06, 0, 4, 0, 0], true),
        ] {
            let request = PendingRequest::new(unit_id, pdu);
            assert_eq!(request.expects_answer(), expected, "{request:02X?}");
            assert_eq!(request.check_answer_length(), Ok(()));
        }
    }

    #[test]
    fn a_length_above_the_limit_is_an_error_at_once() {
        let too_long = |length| Err(LengthError::TooLong { length });
        let response = |input: &[u8]| response_length(input, None);

        assert_eq!(response(&[UNIT, 0x14, 251]), Ok(Some(256)));
        assert_eq!(response(&[UNIT, 0x14, 252]), too_long(254));
        assert_eq!(response(&[UNIT, 0x18, 0, 250]), Ok(Some(256)));
        assert_eq!(response(&[UNIT, 0x18, 0, 251]), too_long(254));
        assert_eq!(response(&[UNIT, 0x18, 0xFF, 0xFF]), too_long(65_538));
        assert_eq!(
            request_length(&[UNIT, 0x10, 0, 0, 0, 1, 247]),
            Ok(Some(256))
        );
        assert_eq!(
            request_length(&[UNIT, 0x10, 0, 0, 0, 1, 248]),
            too_long(254)
        );

        let objects = |count, first| [UNIT, 0x2B, 0x0E, 1, 1, 0, 0, count, 0, first];
        assert_eq!(response(&objects(1, 244)), Ok(Some(256)));
        assert_eq!(response(&objects(1, 245)), too_long(254));
        assert_eq!(response(&objects(123, 0)), Ok(None));
        assert_eq!(response(&objects(124, 0)), too_long(255));

        // The objects still to come need two bytes each.
        assert_eq!(response(&objects(2, 242)), Ok(None));
        assert_eq!(response(&objects(2, 243)), too_long(254));
        let input = [0x11, 0x2B, 0x0E, 1, 1, 0, 0, 0x7B, 0, 0xC8];
        assert_eq!(response(&input), too_long(453));

        for (rule, length) in [
            (LengthRule::Fixed(253), 254),
            (LengthRule::CountU8 { at: 252 }, 254),
            (LengthRule::CountU8 { at: 255 }, 257),
            (LengthRule::CountU16 { at: 251 }, 254),
        ] {
            let request = pending(&[0x41], Some(rule));
            assert_eq!(
                response_length(&[UNIT, 0x41], Some(&request)),
                too_long(length)
            );
        }
    }

    /// The request is gone, so only the unit, the function and the length are known.
    #[test]
    fn an_answer_is_known_by_its_unit_function_and_length() {
        let two_records = &[0x14, 14, 6, 0, 4, 0, 1, 0, 2, 6, 0, 3, 0, 9, 0, 1];
        let rule = Some(LengthRule::CountU8 { at: 0 });
        let forms: &[(&[u8], &[u8], &[u8])] = &[
            // A request, an answer of the right length, and one of another.
            (&[0x01, 0, 7, 0, 9], &[0x01, 2, 9, 9], &[0x01, 1, 9]),
            (
                &[0x03, 0, 7, 0, 1],
                &[0x03, 2, 9, 9],
                &[0x03, 4, 9, 9, 9, 9],
            ),
            (&[0x03, 0, 7, 1, 1], &[0x83, 2], &[0x03, 2, 9, 9]),
            (&[0x06, 0, 7, 0, 1], &[0x06, 9, 9, 9, 9], &[0x06, 9, 9, 9]),
            (&[0x08, 0, 0, 1], &[0x08, 0, 0, 9], &[0x08, 0, 2, 9, 9]),
            (
                &[0x08, 0, 2, 0, 0],
                &[0x08, 0, 3, 9, 9],
                &[0x08, 0, 0, 9, 9],
            ),
            (&[0x0B], &[0x0B, 9, 9, 9, 9], &[0x0B, 9, 9]),
            (&[0x11], &[0x11, 3, 9, 9, 9], &[0x11, 3, 9, 9]),
            (
                two_records,
                &[0x14, 10, 5, 6, 9, 9, 9, 9, 3, 6, 9, 9],
                &[0x14, 6, 5, 6, 9, 9, 9, 9],
            ),
            (&[0x15, 2, 1, 2], &[0x15, 2, 9, 9], &[0x15, 1, 9]),
            (&[0x18, 0, 7], &[0x18, 0, 2, 0, 0], &[0x18, 0, 2, 0]),
            (
                &[0x2B, 0x0E, 1, 0],
                &[0x2B, 0x0E, 1, 1, 0, 0, 0],
                &[0x2B, 0x0E, 1, 1, 0, 0, 1],
            ),
            (&[0x41], &[0x41, 2, 9, 9], &[0x41, 2, 9]),
        ];
        for &(request, right, wrong) in forms {
            let form = AnswerForm::new(&pending(request, rule)).unwrap();
            let is_answered_by = |unit_id, pdu: &[u8]| form.is_answered_by(&Frame { unit_id, pdu });

            assert!(is_answered_by(UNIT, right), "{right:02X?}");
            assert!(is_answered_by(UNIT, &[request[0] | EXCEPTION_BIT, 2]));
            assert!(!is_answered_by(UNIT, wrong), "{wrong:02X?}");
            assert!(!is_answered_by(UNIT + 1, right));
            assert!(!is_answered_by(UNIT, &[request[0] | EXCEPTION_BIT, 2, 2]));
            assert!(!is_answered_by(UNIT, &[0x04, 2, 9, 9]));
            assert!(!is_answered_by(UNIT, &[]));
        }
        assert_eq!(AnswerForm::new(&pending(&[], None)), None);
    }

    #[test]
    fn a_full_buffer_always_has_an_answer() {
        let rules = (0..=u8::MAX).flat_map(|n| {
            [
                LengthRule::Fixed(n),
                LengthRule::CountU8 { at: n },
                LengthRule::CountU16 { at: n },
            ]
        });
        for rule in rules {
            let request = pending(&[0x41], Some(rule));
            let mut input = [0; MAX_RTU_ADU_SIZE];
            input[..2].copy_from_slice(&[UNIT, 0x41]);
            assert_ne!(response_length(&input, Some(&request)), Ok(None));
        }

        for function_code in 0..=u8::MAX {
            for filler in 0..=u8::MAX {
                let mut input = [filler; MAX_RTU_ADU_SIZE];
                input[1] = function_code;
                for second in [filler, DEVICE_IDENTIFICATION] {
                    input[2] = second;
                    for length in [request_length(&input), response_length(&input, None)] {
                        assert_ne!(length, Ok(None), "{function_code:#04X} {filler:#04X}");
                        if let Ok(Some(size)) = length {
                            assert!((4..=MAX_RTU_ADU_SIZE).contains(&size));
                        }
                    }
                }
            }
        }
    }
}
