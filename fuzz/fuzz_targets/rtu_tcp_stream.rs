#![no_main]
#![forbid(unsafe_code)]

mod support;

use bytes::BytesMut;
use libfuzzer_sys::fuzz_target;
use rusty_modbus_core::crc::crc16;
use rusty_modbus_core::rtu::{
    LengthError, LengthRule, PendingRequest, request_length, response_length,
};
use rusty_modbus_frame::FrameError;
use rusty_modbus_frame::rtu::decode_response;
use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
use rusty_modbus_types::MAX_RTU_ADU_SIZE;

use support::{decode_incremental, validate_rtu_encoding};

/// Splits `input` into a request, the length rule for its answer, and the answer.
///
/// Half of the requests get the unit, function and sub-function of the answer.
fn split_exchange(input: &[u8]) -> Option<(Vec<u8>, LengthRule, &[u8])> {
    let [kind, value, request_size, rest @ ..] = input else {
        return None;
    };
    let (request, answer) = rest.split_at_checked(usize::from(*request_size))?;
    let rule = match kind % 3 {
        0 => LengthRule::Fixed(*value),
        1 => LengthRule::CountU8 { at: *value },
        _ => LengthRule::CountU16 { at: *value },
    };
    let mut request = request.to_vec();
    if kind & 0x80 != 0 {
        for (to, from) in request.iter_mut().zip(answer).take(4) {
            *to = *from;
        }
    }
    Some((request, rule, answer))
}

/// The answer must not change once it is known, and a full buffer must have one.
fn check_length(length: impl Fn(&[u8]) -> Result<Option<usize>, LengthError>, input: &[u8]) {
    let input = &input[..input.len().min(MAX_RTU_ADU_SIZE + 1)];
    let mut known = Ok(None);
    for received in 0..=input.len() {
        let found = length(&input[..received]);
        if known == Ok(None) {
            known = found;
        }
        assert_eq!(found, known);
        assert!(received < MAX_RTU_ADU_SIZE || known != Ok(None));
    }
    if let Ok(Some(size)) = known {
        assert!((4..=MAX_RTU_ADU_SIZE).contains(&size));
    }
}

/// Decodes `answer` one byte at a time, with the CRC right and then wrong, and checks a
/// whole frame against the request.
fn check_answer(pending: &PendingRequest<'_>, answer: &[u8]) {
    let Ok(Some(size)) = response_length(answer, Some(pending)) else {
        return;
    };
    let Some(answer) = answer.get(..size) else {
        return;
    };
    let (body, _) = answer.split_at(size - 2);
    for fault in [0, 1] {
        let crc = crc16(body) ^ fault;
        let answer = [body, &crc.to_le_bytes()].concat();
        if response_length(&answer, Some(pending)) != Ok(Some(size)) {
            // The stated length is 0, and the CRC took the place of the FC 0x2B type.
            return;
        }
        let mut source = BytesMut::new();
        for (received, byte) in (1..).zip(&answer) {
            source.extend_from_slice(&[*byte]);
            match decode_response(&mut source, Some(pending)) {
                Ok(None) => assert!(received < size),
                Ok(Some(frame)) => {
                    assert_eq!((received, fault), (size, 0));
                    assert_eq!((frame.unit_id(), &frame.pdu[..]), (body[0], &body[1..]));
                    assert!(source.is_empty());
                    let function_code = |pdu: &[u8]| pdu.first().map(|code| code & 0x7F);
                    if pending.check_answer(&frame.pdu).is_ok() {
                        assert_eq!(function_code(&frame.pdu), function_code(pending.pdu));
                    }
                }
                Err(FrameError::CrcMismatch { .. }) => assert_eq!((received, fault), (size, 1)),
                Err(error) => panic!("{error}"),
            }
        }
    }
}

fuzz_target!(|input: &[u8]| {
    for direction in [RtuOverTcpDirection::Request, RtuOverTcpDirection::Response] {
        let codec = RtuOverTcpCodec::new(direction);
        decode_incremental(codec, input, MAX_RTU_ADU_SIZE, |frame| {
            validate_rtu_encoding(codec, frame, MAX_RTU_ADU_SIZE);
        });
    }

    check_length(request_length, input);
    check_length(|bytes| response_length(bytes, None), input);
    if let Some((request, rule, answer)) = split_exchange(input)
        && let [unit_id, pdu @ ..] = &request[..]
    {
        let mut pending = PendingRequest::new(*unit_id, pdu);
        pending.answer_length = Some(rule);
        check_length(|bytes| response_length(bytes, Some(&pending)), answer);
        check_answer(&pending, answer);

        // A request that may be sent has an answer with a length.
        if pending.expects_answer()
            && pending.check_answer_length().is_ok()
            && answer.starts_with(&request[..request.len().min(4)])
        {
            let length = response_length(answer, Some(&pending));
            assert!(!matches!(length, Err(LengthError::Unknown { .. })));
        }
    }
});
