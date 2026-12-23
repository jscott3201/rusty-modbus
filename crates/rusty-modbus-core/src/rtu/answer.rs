//! Whether a frame answers the pending request.

use core::fmt;

use rusty_modbus_codec::{DecodeError, decode_response};

use super::length::{
    DIAGNOSTICS, ENCAPSULATED_INTERFACE, EXCEPTION_BIT, PendingRequest, RETURN_QUERY_DATA,
    caller_states_length,
};

impl PendingRequest<'_> {
    /// Checks that `answer`, the PDU of a frame from the unit of this request, answers it.
    ///
    /// An answer has the function of the request, with or without the exception bit. An
    /// exception has one byte more, its code. Any other answer decodes, and it matches all
    /// that the request fixes:
    ///
    /// - the count of a read, and of each record of a file;
    /// - the fields that a write repeats;
    /// - the sub-function of FC 0x08, and the data of sub-function 0x0000;
    /// - the type of FC 0x2B.
    ///
    /// An answer that only repeats the request does not have to decode. The device has
    /// done what it says, also with a value that the codec does not know.
    ///
    /// The answer to a custom function, or to a type of FC 0x2B other than 0x0E, does not have
    /// to decode. The function and the type are checked, and the length if
    /// [`answer_length`](Self::answer_length) states it.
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
            return Err(AnswerError::Function {
                expected: self.pdu.first().copied().unwrap_or(0),
                actual: answer.first().copied().unwrap_or(0),
            });
        };
        if answered & !EXCEPTION_BIT != function_code {
            return Err(AnswerError::Function {
                expected: function_code,
                actual: answered,
            });
        }

        let is_exception = answered != function_code;
        if !is_exception {
            match function_code {
                0x01..=0x04 | 0x17 => check_byte_count(self.pdu, data),
                // The answer to a multiple write leaves out the values.
                0x05 | 0x06 | 0x0F | 0x10 => {
                    return check_echo(request.get(..4).unwrap_or(request), data);
                }
                0x15 | 0x16 => return check_echo(request, data),
                0x14 => check_file_records(request, data),
                DIAGNOSTICS => {
                    check_sub_function(first_word(request), first_word(data))?;
                    if request.starts_with(&RETURN_QUERY_DATA) {
                        return check_echo(request, data);
                    }
                    Ok(())
                }
                ENCAPSULATED_INTERFACE => {
                    let first = |data: &[u8]| data.first().copied().map(u16::from);
                    check_sub_function(first(request), first(data))
                }
                _ => Ok(()),
            }?;
        }

        // An exception has the same form for every function (V1.1b3, §7).
        if is_exception || !caller_states_length(self.pdu) {
            decode_response(answer).map_err(AnswerError::Decode)?;
        } else if let Some(rule) = self.answer_length {
            let (expected, actual) = (rule.data_size(data), data.len());
            if expected != actual {
                return Err(AnswerError::Count { expected, actual });
            }
        }
        Ok(())
    }
}

/// The number of bytes with values that a read asks for, or `None` if `request` is not a
/// read of bits or registers.
pub(super) fn requested_bytes(request: &[u8]) -> Option<usize> {
    // Both a read and FC 0x17 have the number to read after an address.
    let (&function_code, data) = request.split_first()?;
    let quantity = usize::from(first_word(data.get(2..)?)?);
    match function_code {
        0x01 | 0x02 => Some(quantity.div_ceil(8)),
        0x03 | 0x04 | 0x17 => Some(2 * quantity),
        _ => None,
    }
}

fn check_byte_count(request: &[u8], answer: &[u8]) -> Result<(), AnswerError> {
    let expected = requested_bytes(request);
    let actual = answer.first().copied().map(usize::from);
    if expected.is_some() && expected == actual {
        return Ok(());
    }
    Err(AnswerError::Count {
        expected: expected.unwrap_or(0),
        actual: actual.unwrap_or(0),
    })
}

/// Checks that the answer to FC 0x14 has one record for each that was asked for, with as
/// many registers. Both start with a count of bytes.
fn check_file_records(request: &[u8], answer: &[u8]) -> Result<(), AnswerError> {
    // Type, file, first register, and the number of registers.
    let (groups, rest) = request.get(1..).unwrap_or_default().as_chunks::<7>();
    let mut answer = answer.get(1..).unwrap_or_default();
    for group in groups {
        let registers = usize::from(u16::from_be_bytes([group[5], group[6]]));
        // The length of the record counts its type too.
        let expected = 1 + 2 * registers;
        let stated = answer.first().copied().map_or(0, usize::from);
        match answer.split_at_checked(1 + expected) {
            Some((_, others)) if stated == expected => answer = others,
            _ => {
                let actual = if stated == expected {
                    answer.len() - 1
                } else {
                    stated
                };
                return Err(AnswerError::Count { expected, actual });
            }
        }
    }
    if groups.is_empty() || !rest.is_empty() || !answer.is_empty() {
        return Err(AnswerError::Count {
            expected: 0,
            actual: answer.len(),
        });
    }
    Ok(())
}

fn check_sub_function(expected: Option<u16>, actual: Option<u16>) -> Result<(), AnswerError> {
    if expected.is_some() && expected == actual {
        return Ok(());
    }
    Err(AnswerError::SubFunction {
        expected: expected.unwrap_or(0),
        actual,
    })
}

fn check_echo(expected: &[u8], actual: &[u8]) -> Result<(), AnswerError> {
    if expected.len() != actual.len() {
        return Err(AnswerError::Count {
            expected: expected.len(),
            actual: actual.len(),
        });
    }
    let words = expected.chunks(2).zip(actual.chunks(2));
    for (at, (expected, actual)) in (0..).step_by(2).zip(words) {
        if expected != actual {
            let word = |bytes: &[u8]| match *bytes {
                [high, low, ..] => u16::from_be_bytes([high, low]),
                [high] => u16::from_be_bytes([high, 0]),
                [] => 0,
            };
            return Err(AnswerError::Echo {
                at,
                expected: word(expected),
                actual: word(actual),
            });
        }
    }
    Ok(())
}

fn first_word(data: &[u8]) -> Option<u16> {
    data.first_chunk().map(|word| u16::from_be_bytes(*word))
}

/// Why a frame from the right unit does not answer the pending request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnswerError {
    /// It has another function.
    Function {
        /// The function code of the request.
        expected: u8,
        /// The function code of the frame, with its exception bit.
        actual: u8,
    },
    /// It has another sub-function of FC 0x08, or another type of FC 0x2B.
    SubFunction {
        /// The sub-function or type of the request.
        expected: u16,
        /// The one in the frame, or `None` if that is too short to have one.
        actual: Option<u16>,
    },
    /// It has another number of bytes than the request asks for.
    ///
    /// They are the bytes with values for a read, those of the first record that differs
    /// for FC 0x14, and all after the function code for an answer that repeats the request or
    /// whose length the caller states. A number is 0 if there is none.
    Count {
        /// The number of bytes that the request asks for.
        expected: usize,
        /// The number of bytes in the frame.
        actual: usize,
    },
    /// It does not repeat what it has to repeat of the request.
    Echo {
        /// Where the first two bytes that differ start, counted after the function code.
        at: u8,
        /// These bytes in the request, high byte first. A last single byte has a 0 after it.
        expected: u16,
        /// The same bytes in the frame.
        actual: u16,
    },
    /// It does not decode.
    Decode(DecodeError),
}

impl fmt::Display for AnswerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Function { expected, actual } => {
                write!(f, "function code {actual:#04X}, expected {expected:#04X}")
            }
            Self::SubFunction {
                expected,
                actual: Some(actual),
            } => write!(
                f,
                "sub-function or type {actual:#06X}, expected {expected:#06X}"
            ),
            Self::SubFunction {
                expected,
                actual: None,
            } => write!(f, "no sub-function or type, expected {expected:#06X}"),
            Self::Count { expected, actual } => write!(f, "{actual} bytes, expected {expected}"),
            Self::Echo {
                at,
                expected,
                actual,
            } => write!(f, "{actual:#06X} at byte {at}, expected {expected:#06X}"),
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
    fn an_exception_has_one_byte_of_data_for_every_function() {
        let custom = [&[0x41, 7][..], &[0x2B, 0x0D, 1], &[0x2B]];
        for request in EXCHANGES.iter().map(|(request, _)| *request).chain(custom) {
            for rule in [None, Some(LengthRule::Fixed(0)), Some(LengthRule::Fixed(3))] {
                let mut pending = PendingRequest::new(1, request);
                pending.answer_length = rule;
                let function_code = request[0] | EXCEPTION_BIT;
                assert_eq!(pending.check_answer(&[function_code, 2]), Ok(()));
                for answer in [&[function_code][..], &[function_code, 6, 9, 9]] {
                    let error = pending.check_answer(answer);
                    assert!(
                        matches!(error, Err(AnswerError::Decode(_))),
                        "{answer:02X?}: {error:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn an_answer_with_another_function_does_not_fit() {
        for &(request, _) in EXCHANGES {
            for &(other, answer) in EXCHANGES.iter().filter(|(other, _)| other[0] != request[0]) {
                for answer in [answer, &[other[0] | EXCEPTION_BIT, 2]] {
                    let error = AnswerError::Function {
                        expected: request[0],
                        actual: answer[0],
                    };
                    assert_eq!(check(request, answer), Err(error));
                }
            }
        }
        for (request, answer, expected, actual) in [
            (&[][..], &[0x03, 0][..], 0, 0x03),
            (&[0x03], &[], 0x03, 0),
            (&[], &[], 0, 0),
            (&[0xC1], &[0xC1, 1], 0xC1, 0xC1),
        ] {
            assert_eq!(
                check(request, answer),
                Err(AnswerError::Function { expected, actual })
            );
        }
    }

    #[test]
    fn a_read_gets_as_many_values_as_it_asked_for() {
        for (request, expected, answers) in [
            // Nine bits need two bytes, and so do sixteen.
            (
                &[0x01, 0, 7, 0, 9][..],
                2,
                [&[0x01, 1, 0][..], &[0x01, 3, 0, 0, 0]],
            ),
            (
                &[0x01, 0, 7, 0, 16],
                2,
                [&[0x01, 1, 0], &[0x01, 3, 0, 0, 0]],
            ),
            (&[0x02, 0, 7, 0, 8], 1, [&[0x02, 0], &[0x02, 2, 0, 0]]),
            (&[0x03, 0, 7, 0, 1], 2, [&[0x03, 0], &[0x03, 4, 0, 0, 0, 0]]),
            (&[0x04, 0, 7, 0, 1], 2, [&[0x04, 0], &[0x04, 4, 0, 0, 0, 0]]),
            (
                &[0x17, 0, 7, 0, 1, 0, 9, 0, 2, 4, 0, 5, 0, 6],
                2,
                [&[0x17, 0], &[0x17, 4, 0, 0, 0, 0]],
            ),
            // The number of values is above 255 and has the same low byte.
            (
                &[0x03, 0, 7, 1, 1],
                514,
                [&[0x03, 2, 0, 0], &[0x03, 4, 0, 0, 0, 0]],
            ),
            // The request has no number of values, or the answer no count.
            (&[0x03, 0, 7], 0, [&[0x03, 2, 0, 0], &[0x03, 0]]),
            (&[0x03, 0, 7, 0, 1], 2, [&[0x03], &[0x03, 0]]),
        ] {
            for answer in answers {
                let actual = answer.get(1).copied().map_or(0, usize::from);
                assert_eq!(
                    check(request, answer),
                    Err(AnswerError::Count { expected, actual }),
                    "{answer:02X?} to {request:02X?}"
                );
            }
        }
    }

    #[test]
    fn a_file_read_gets_the_records_that_it_asked_for() {
        // Two registers of one file, and one register of another.
        let request = &[0x14, 14, 6, 0, 4, 0, 1, 0, 2, 6, 0, 3, 0, 9, 0, 1];
        for (answer, expected, actual) in [
            // One record is missing, one is too many, and both have another size.
            (&[0x14, 6, 5, 6, 1, 2, 3, 4][..], 3, 0),
            (&[0x14, 14, 5, 6, 1, 2, 3, 4, 3, 6, 5, 6, 3, 6, 7, 8], 0, 4),
            (&[0x14, 10, 3, 6, 1, 2, 5, 6, 3, 4, 5, 6], 5, 3),
            // The first record says that it is longer than what is there.
            (&[0x14, 4, 5, 6, 1, 2], 5, 3),
            (&[0x14, 0], 5, 0),
            (&[0x14], 5, 0),
        ] {
            assert_eq!(
                check(request, answer),
                Err(AnswerError::Count { expected, actual }),
                "{answer:02X?}"
            );
        }
        // The request ends in the middle of a record, or has none.
        for request in [&request[..15], &[0x14, 0], &[0x14]] {
            let answer = &[0x14, 6, 5, 6, 1, 2, 3, 4];
            let error = check(request, answer).unwrap_err();
            assert!(matches!(error, AnswerError::Count { expected: 0, .. }));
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
                let start = (at - 1) & !1;
                let word = |pdu: &[u8]| {
                    let low = pdu[..=repeated].get(start + 2).copied();
                    u16::from_be_bytes([pdu[start + 1], low.unwrap_or(0)])
                };
                let (expected, actual) = (word(request), word(&answer));
                let error = match (request[0], at) {
                    (DIAGNOSTICS, 1 | 2) => AnswerError::SubFunction {
                        expected,
                        actual: Some(actual),
                    },
                    _ => AnswerError::Echo {
                        at: u8::try_from(start).unwrap(),
                        expected,
                        actual,
                    },
                };
                assert_eq!(check(request, &answer), Err(error), "byte {at}");
                answer[at] ^= 1;
            }

            let next = request.get(repeated + 1).copied().unwrap_or_default();
            let longer = [&answer[..], &[next]].concat();
            for answer in [&answer[..repeated], &longer] {
                let error = AnswerError::Count {
                    expected: repeated,
                    actual: answer.len() - 1,
                };
                assert_eq!(check(request, answer), Err(error));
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
        let count = PendingRequest::new(1, &[0x08, 0, 0x0B, 0, 0]);
        let identification = PendingRequest::new(1, &[0x2B, 0x0E, 1, 0]);
        for (request, answer, expected, actual) in [
            (count, &[0x08, 0, 0x0C, 0, 0][..], 0x0B, Some(0x0C)),
            (count, &[0x08, 0, 0, 0, 0], 0x0B, Some(0)),
            (count, &[0x08, 0], 0x0B, None),
            (interface, &[0x2B, 0x0E, 1, 1, 0, 0, 0], 0x0D, Some(0x0E)),
            (identification, &[0x2B, 0x0D, 1], 0x0E, Some(0x0D)),
            (identification, &[0x2B], 0x0E, None),
        ] {
            assert_eq!(
                request.check_answer(answer),
                Err(AnswerError::SubFunction { expected, actual })
            );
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
    fn a_custom_answer_has_the_function_and_the_length_that_the_caller_states() {
        let fixed = Some(LengthRule::Fixed(2));
        let one_byte = Some(LengthRule::CountU8 { at: 1 });
        let two_bytes = Some(LengthRule::CountU16 { at: 1 });
        // The numbers of bytes that are right and that there are, if they differ.
        for (request, rule, answer, sizes) in [
            (&[0x41, 7][..], None, &[0x41][..], None),
            (&[0x41, 7], None, &[0x41, 9, 9, 9], None),
            (&[0x41, 7], fixed, &[0x41, 9, 9], None),
            (&[0x41, 7], fixed, &[0x41], Some((2, 0))),
            (&[0x41, 7], fixed, &[0x41, 9, 9, 9], Some((2, 3))),
            (&[0x41, 7], one_byte, &[0x41, 9, 1, 5], None),
            (&[0x41, 7], one_byte, &[0x41, 9, 0], None),
            (&[0x41, 7], one_byte, &[0x41, 9, 1], Some((3, 2))),
            (&[0x41, 7], one_byte, &[0x41, 9, 1, 5, 6], Some((3, 4))),
            // The count itself is missing, or a part of it.
            (&[0x41, 7], one_byte, &[0x41, 9], Some((2, 1))),
            (&[0x41, 7], two_bytes, &[0x41, 9, 1], Some((3, 2))),
            // No frame has that many bytes.
            (&[0x41, 7], two_bytes, &[0x41, 9, 1, 0], Some((259, 3))),
            (&[0x2B, 0x0D, 7], None, &[0x2B, 0x0D], None),
            (&[0x2B, 0x0D, 7], fixed, &[0x2B, 0x0D, 9], None),
            (&[0x2B, 0x0D, 7], fixed, &[0x2B, 0x0D], Some((2, 1))),
            // The protocol gives the length of this one, so the rule is not used.
            (&[0x03, 0, 0, 0, 1], fixed, &[0x03, 2, 0, 5], None),
        ] {
            let mut pending = PendingRequest::new(1, request);
            pending.answer_length = rule;
            let expected = match sizes {
                None => Ok(()),
                Some((expected, actual)) => Err(AnswerError::Count { expected, actual }),
            };
            assert_eq!(pending.check_answer(answer), expected, "{answer:02X?}");
        }
    }
}
