#![no_main]
#![forbid(unsafe_code)]

mod support;

use libfuzzer_sys::fuzz_target;
use rusty_modbus_core::rtu::{
    LengthError, LengthRule, PendingRequest, request_length, response_length,
};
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
        let pending = PendingRequest {
            unit_id: *unit_id,
            pdu,
            answer_length: Some(rule),
        };
        check_length(|bytes| response_length(bytes, Some(&pending)), answer);
    }
});
