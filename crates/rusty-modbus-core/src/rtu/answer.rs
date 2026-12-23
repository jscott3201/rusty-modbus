//! Whether a frame answers the pending request.

use core::fmt;

use rusty_modbus_codec::{DecodeError, decode_response};

use super::length::{
    DEVICE_IDENTIFICATION, DIAGNOSTICS, ENCAPSULATED_INTERFACE, EXCEPTION_BIT, PendingRequest,
    RETURN_QUERY_DATA,
};

impl PendingRequest<'_> {
    /// Checks that `answer`, the PDU of a frame from the unit of this request, answers it.
    ///
    /// An answer has the function of the request, with or without the exception bit. It
    /// decodes, and it matches all that the request fixes:
    ///
    /// - the count of a read, and of each record of a file;
    /// - the fields that a write repeats;
    /// - the sub-function of FC 0x08, and the data of sub-function 0x0000;
    /// - the type of FC 0x2B.
    ///
    /// An answer that only repeats the request does not have to decode. The device has
    /// done what it says, also with a value that the codec does not know.
    ///
    /// If the caller states the length of the answer, only the function is checked, and
    /// the type of FC 0x2B.
    ///
    /// The answer to a read does not repeat the address. This check therefore cannot tell
    /// the answer to an earlier read of the same size from the right one.
    ///
    /// # Errors
    ///
    /// Returns [`AnswerError`] with the first difference.
    pub fn check_answer(&self, answer: &[u8]) -> Result<(), AnswerError> {
        let (Some((&function_code, request)), Some((&answered, data))) =
            (self.pdu.split_first(), answer.split_first())
        else {
            return Err(AnswerError::Function);
        };
        if answered & !EXCEPTION_BIT != function_code {
            return Err(AnswerError::Function);
        }

        if answered == function_code {
            // Both a read and FC 0x17 have the number to read after an address.
            let quantity = request
                .get(2..4)
                .map(|quantity| usize::from(u16::from_be_bytes([quantity[0], quantity[1]])));
            let count = data.first().copied().map(usize::from);
            match function_code {
                0x01 | 0x02 => ensure(
                    count == quantity.map(|bits| bits.div_ceil(8)),
                    AnswerError::Count,
                ),
                0x03 | 0x04 | 0x17 => ensure(
                    count == quantity.map(|registers| 2 * registers),
                    AnswerError::Count,
                ),
                // The answer to a multiple write leaves out the values.
                0x05 | 0x06 | 0x0F | 0x10 => {
                    return ensure(request.get(..4) == Some(data), AnswerError::Echo);
                }
                0x15 | 0x16 => return ensure(request == data, AnswerError::Echo),
                0x14 => ensure(file_records_fit(request, data), AnswerError::Count),
                DIAGNOSTICS => {
                    ensure(request.get(..2) == data.get(..2), AnswerError::SubFunction)?;
                    if request.starts_with(&RETURN_QUERY_DATA) {
                        return ensure(request == data, AnswerError::Echo);
                    }
                    Ok(())
                }
                ENCAPSULATED_INTERFACE => {
                    ensure(request.first() == data.first(), AnswerError::SubFunction)
                }
                _ => Ok(()),
            }?;
        }

        let caller_states_length = match function_code {
            0x01..=0x08 | 0x0B | 0x0C | 0x0F..=0x11 | 0x14..=0x18 => false,
            ENCAPSULATED_INTERFACE => request.first() != Some(&DEVICE_IDENTIFICATION),
            _ => true,
        };
        if !caller_states_length {
            decode_response(answer).map_err(AnswerError::Decode)?;
        }
        Ok(())
    }
}

fn ensure(fits: bool, error: AnswerError) -> Result<(), AnswerError> {
    if fits { Ok(()) } else { Err(error) }
}

/// Whether the answer to FC 0x14 has one record for each that was asked for, with as
/// many registers. Both start with a count of bytes.
fn file_records_fit(request: &[u8], answer: &[u8]) -> bool {
    let (Some((_, request)), Some((_, mut answer))) = (request.split_first(), answer.split_first())
    else {
        return false;
    };
    // Type, file, first register, and the number of registers.
    let (groups, rest) = request.as_chunks::<7>();
    for group in groups {
        let registers = usize::from(u16::from_be_bytes([group[5], group[6]]));
        // The length of the record counts its type too.
        let length = 1 + 2 * registers;
        match answer.split_at_checked(1 + length) {
            Some((record, others)) if usize::from(record[0]) == length => answer = others,
            _ => return false,
        }
    }
    rest.is_empty() && answer.is_empty()
}

/// Why a frame from the right unit does not answer the pending request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnswerError {
    /// It has another function.
    Function,
    /// It has another sub-function of FC 0x08, or another type of FC 0x2B.
    SubFunction,
    /// It does not have as many values as the request asks for.
    Count,
    /// It does not repeat what it has to repeat of the request.
    Echo,
    /// It does not decode.
    Decode(DecodeError),
}

impl fmt::Display for AnswerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Function => f.write_str("another function"),
            Self::SubFunction => f.write_str("another sub-function or type"),
            Self::Count => f.write_str("another number of values than asked for"),
            Self::Echo => f.write_str("a field of the request is not repeated"),
            Self::Decode(error) => write!(f, "{error}"),
        }
    }
}

impl core::error::Error for AnswerError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtu::LengthRule;

    fn check(request: &[u8], answer: &[u8]) -> Result<(), AnswerError> {
        PendingRequest::new(1, request).check_answer(answer)
    }

    /// Each standard request with an answer to it.
    const EXCHANGES: &[(&[u8], &[u8])] = &[
        (&[0x01, 0, 7, 0, 9], &[0x01, 2, 0xFF, 1]),
        (&[0x02, 0, 7, 0, 8], &[0x02, 1, 0xFF]),
        (&[0x03, 0, 7, 0, 2], &[0x03, 4, 0, 1, 0, 2]),
        (&[0x04, 0, 7, 0, 1], &[0x04, 2, 0, 1]),
        (&[0x05, 0, 7, 0xFF, 0], &[0x05, 0, 7, 0xFF, 0]),
        (&[0x06, 0, 7, 1, 2], &[0x06, 0, 7, 1, 2]),
        (&[0x07], &[0x07, 0x55]),
        (&[0x08, 0, 0, 1, 2], &[0x08, 0, 0, 1, 2]),
        (&[0x08, 0, 0], &[0x08, 0, 0]),
        // The device puts its own value into the data.
        (&[0x08, 0, 2, 0, 0], &[0x08, 0, 2, 1, 2]),
        (&[0x0B], &[0x0B, 0, 0, 1, 2]),
        (&[0x0C], &[0x0C, 7, 0, 0, 0, 1, 0, 1, 9]),
        (&[0x0F, 0, 7, 0, 9, 2, 0xFF, 1], &[0x0F, 0, 7, 0, 9]),
        (&[0x10, 0, 7, 0, 1, 2, 1, 2], &[0x10, 0, 7, 0, 1]),
        (&[0x11], &[0x11, 2, 0xAA, 0xFF]),
        (
            &[0x14, 14, 6, 0, 4, 0, 1, 0, 2, 6, 0, 3, 0, 9, 0, 1],
            &[0x14, 10, 5, 6, 1, 2, 3, 4, 3, 6, 5, 6],
        ),
        (
            &[0x15, 9, 6, 0, 4, 0, 7, 0, 1, 1, 2],
            &[0x15, 9, 6, 0, 4, 0, 7, 0, 1, 1, 2],
        ),
        (
            &[0x16, 0, 7, 0, 0xF2, 0, 0x25],
            &[0x16, 0, 7, 0, 0xF2, 0, 0x25],
        ),
        (
            &[0x17, 0, 7, 0, 2, 0, 9, 0, 1, 2, 0, 5],
            &[0x17, 4, 0, 1, 0, 2],
        ),
        (&[0x18, 0, 7], &[0x18, 0, 4, 0, 1, 1, 2]),
        (
            &[0x2B, 0x0E, 1, 0],
            &[0x2B, 0x0E, 1, 1, 0, 0, 1, 0, 1, b'a'],
        ),
    ];

    #[test]
    fn the_right_answer_and_every_exception_fit() {
        for &(request, answer) in EXCHANGES {
            assert_eq!(check(request, answer), Ok(()), "{request:02X?}");
            let exception = [request[0] | EXCEPTION_BIT, 2];
            assert_eq!(check(request, &exception), Ok(()), "{request:02X?}");
        }
    }

    #[test]
    fn an_answer_with_another_function_does_not_fit() {
        for &(request, _) in EXCHANGES {
            for &(other, answer) in EXCHANGES.iter().filter(|(other, _)| other[0] != request[0]) {
                for answer in [answer, &[other[0] | EXCEPTION_BIT, 2]] {
                    assert_eq!(check(request, answer), Err(AnswerError::Function));
                }
            }
        }
        for (request, answer) in [(&[][..], &[0x03, 0][..]), (&[0x03], &[]), (&[], &[])] {
            assert_eq!(check(request, answer), Err(AnswerError::Function));
        }
        assert_eq!(check(&[0xC1], &[0xC1, 1]), Err(AnswerError::Function));
    }

    #[test]
    fn a_read_gets_as_many_values_as_it_asked_for() {
        for (request, answers) in [
            // Nine bits need two bytes, and so do sixteen.
            (
                &[0x01, 0, 7, 0, 9][..],
                [&[0x01, 1, 0][..], &[0x01, 3, 0, 0, 0]],
            ),
            (&[0x01, 0, 7, 0, 16], [&[0x01, 1, 0], &[0x01, 3, 0, 0, 0]]),
            (&[0x02, 0, 7, 0, 8], [&[0x02, 0], &[0x02, 2, 0, 0]]),
            (&[0x03, 0, 7, 0, 1], [&[0x03, 0], &[0x03, 4, 0, 0, 0, 0]]),
            (&[0x04, 0, 7, 0, 1], [&[0x04, 0], &[0x04, 4, 0, 0, 0, 0]]),
            (
                &[0x17, 0, 7, 0, 1, 0, 9, 0, 2, 4, 0, 5, 0, 6],
                [&[0x17, 0], &[0x17, 4, 0, 0, 0, 0]],
            ),
            // The number of values is above 255 and has the same low byte.
            (
                &[0x03, 0, 7, 1, 1],
                [&[0x03, 2, 0, 0], &[0x03, 4, 0, 0, 0, 0]],
            ),
            // The request has no number of values.
            (&[0x03, 0, 7], [&[0x03, 2, 0, 0], &[0x03, 0]]),
        ] {
            for answer in answers {
                assert_eq!(
                    check(request, answer),
                    Err(AnswerError::Count),
                    "{answer:02X?} to {request:02X?}"
                );
            }
        }
    }

    #[test]
    fn a_file_read_gets_the_records_that_it_asked_for() {
        // Two registers of one file, and one register of another.
        let request = &[0x14, 14, 6, 0, 4, 0, 1, 0, 2, 6, 0, 3, 0, 9, 0, 1];
        for answer in [
            // One record is missing, one is too many, and both have another size.
            &[0x14, 6, 5, 6, 1, 2, 3, 4][..],
            &[0x14, 14, 5, 6, 1, 2, 3, 4, 3, 6, 5, 6, 3, 6, 7, 8],
            &[0x14, 10, 3, 6, 1, 2, 5, 6, 3, 4, 5, 6],
            &[0x14, 0],
            &[0x14],
        ] {
            assert_eq!(check(request, answer), Err(AnswerError::Count));
        }
    }

    #[test]
    fn a_write_gets_its_fields_back() {
        for (request, repeated) in [
            (&[0x05, 0, 7, 0xFF, 0][..], 4),
            (&[0x06, 0, 7, 1, 2], 4),
            (&[0x0F, 0, 7, 0, 9, 2, 0xFF, 1], 4),
            (&[0x10, 0, 7, 0, 1, 2, 1, 2], 4),
            (&[0x15, 9, 6, 0, 4, 0, 7, 0, 1, 1, 2], 10),
            (&[0x16, 0, 7, 0, 0xF2, 0, 0x25], 6),
            (&[0x08, 0, 0, 1, 2], 4),
        ] {
            let mut answer = request[..=repeated].to_vec();
            assert_eq!(check(request, &answer), Ok(()));
            for at in 1..=repeated {
                answer[at] ^= 1;
                let expected = match (request[0], at) {
                    (DIAGNOSTICS, 1 | 2) => AnswerError::SubFunction,
                    _ => AnswerError::Echo,
                };
                assert_eq!(check(request, &answer), Err(expected), "byte {at}");
                answer[at] ^= 1;
            }

            let next = request.get(repeated + 1).copied().unwrap_or_default();
            let longer = [&answer[..], &[next]].concat();
            for answer in [&answer[..repeated], &longer] {
                assert_eq!(check(request, answer), Err(AnswerError::Echo));
            }
        }
    }

    /// The device has done what the request says, so the caller has to get this answer.
    #[test]
    fn a_repeated_value_does_not_have_to_decode() {
        for (request, answer) in [
            // A coil is written with 0xFF00 or 0x0000.
            (&[0x05, 0, 0, 0x55, 0][..], &[0x05, 0, 0, 0x55, 0][..]),
            // The numbers of coils and of registers are not allowed.
            (&[0x0F, 0, 7, 0, 0, 0], &[0x0F, 0, 7, 0, 0]),
            (&[0x10, 0, 7, 0, 0x7C, 0], &[0x10, 0, 7, 0, 0x7C]),
            // A record of a file has the type 6.
            (
                &[0x15, 9, 7, 0, 4, 0, 7, 0, 1, 1, 2],
                &[0x15, 9, 7, 0, 4, 0, 7, 0, 1, 1, 2],
            ),
            // The data to return is not in whole registers.
            (&[0x08, 0, 0, 1], &[0x08, 0, 0, 1]),
        ] {
            assert_eq!(check(request, answer), Ok(()), "{request:02X?}");
        }
    }

    #[test]
    fn the_sub_function_and_the_type_are_those_of_the_request() {
        let mut interface = PendingRequest::new(1, &[0x2B, 0x0D, 1]);
        interface.answer_length = Some(LengthRule::Fixed(6));
        for (request, answer) in [
            (
                PendingRequest::new(1, &[0x08, 0, 0x0B, 0, 0]),
                &[0x08, 0, 0x0C, 0, 0][..],
            ),
            (
                PendingRequest::new(1, &[0x08, 0, 0x0B, 0, 0]),
                &[0x08, 0, 0, 0, 0],
            ),
            (interface, &[0x2B, 0x0E, 1, 1, 0, 0, 0]),
            (
                PendingRequest::new(1, &[0x2B, 0x0E, 1, 0]),
                &[0x2B, 0x0D, 1],
            ),
        ] {
            assert_eq!(request.check_answer(answer), Err(AnswerError::SubFunction));
        }
    }

    #[test]
    fn an_answer_has_to_decode() {
        for (request, answer) in [
            // The number of registers does not go with the number of bytes.
            (&[0x18, 0, 7][..], &[0x18, 0, 4, 0, 2, 1, 2][..]),
            // The record has another type.
            (&[0x14, 7, 6, 0, 4, 0, 1, 0, 1], &[0x14, 4, 3, 7, 1, 2]),
            // There is no conformity level 9.
            (&[0x2B, 0x0E, 1, 0], &[0x2B, 0x0E, 1, 9, 0, 0, 0]),
            // An exception has one byte of data.
            (&[0x03, 0, 7, 0, 1], &[0x83, 2, 2]),
        ] {
            let error = check(request, answer).unwrap_err();
            assert!(matches!(error, AnswerError::Decode(_)), "{error:?}");
        }
    }

    #[test]
    fn only_the_function_is_checked_if_the_caller_states_the_length() {
        for (request, answers) in [
            (&[0x41, 7][..], [&[0x41][..], &[0x41, 9, 9], &[0xC1, 9]]),
            (
                &[0x2B, 0x0D, 7],
                [&[0x2B, 0x0D], &[0x2B, 0x0D, 9, 9], &[0xAB, 9]],
            ),
        ] {
            let mut request = PendingRequest::new(1, request);
            request.answer_length = Some(LengthRule::Fixed(2));
            for answer in answers {
                assert_eq!(request.check_answer(answer), Ok(()), "{answer:02X?}");
            }
            assert_eq!(request.check_answer(&[0x42, 9]), Err(AnswerError::Function));
        }
    }
}
