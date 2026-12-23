//! What the tests of both clients use.

use rusty_modbus_codec::DecodeError;
use rusty_modbus_core::client::{CloseReason, Error, Reason, Repeat, Request, RequestId, Retries};
use rusty_modbus_core::rtu::{AnswerError, LengthRule};
use rusty_modbus_core::time::{Duration, Instant};
use rusty_modbus_types::ExceptionCode;

/// Reads register 0. [`value`] makes an answer.
pub const READ: &[u8] = &[0x03, 0, 0, 0, 1];
/// Reads registers 0 and 1.
pub const READ_TWO: &[u8] = &[0x03, 0, 0, 0, 2];
/// Writes 7 to register 0. The answer repeats it.
pub const WRITE: &[u8] = &[0x06, 0, 0, 0, 7];
/// Exception 0x06 to [`READ`].
pub const BUSY: &[u8] = &[0x83, 6];

/// One request for each function, and for each kind of FC 0x08 and 0x2B, with a right answer
/// and whether it is a read.
pub const FUNCTIONS: &[(&[u8], &[u8], bool)] = &[
    (&[0x01, 0, 0, 0, 3], &[0x01, 1, 0x05], true),
    (&[0x02, 0, 0, 0, 8], &[0x02, 1, 0xFF], true),
    (READ, &[0x03, 2, 0, 9], true),
    (&[0x04, 0, 0, 0, 1], &[0x04, 2, 0, 9], true),
    (&[0x05, 0, 0, 0xFF, 0], &[0x05, 0, 0, 0xFF, 0], false),
    (WRITE, WRITE, false),
    (&[0x07], &[0x07, 0x55], true),
    (&[0x08, 0, 0, 1, 2], &[0x08, 0, 0, 1, 2], false),
    (&[0x08, 0, 0x0B, 0, 0], &[0x08, 0, 0x0B, 0, 4], false),
    (&[0x0B], &[0x0B, 0xFF, 0xFF, 0, 1], true),
    (&[0x0C], &[0x0C, 7, 0, 0, 0, 1, 0, 2, 0x20], true),
    (&[0x0F, 0, 0, 0, 1, 1, 1], &[0x0F, 0, 0, 0, 1], false),
    (&[0x10, 0, 0, 0, 1, 2, 0, 1], &[0x10, 0, 0, 0, 1], false),
    (&[0x11], &[0x11, 2, 1, 0xFF], true),
    (
        &[0x14, 7, 6, 0, 1, 0, 0, 0, 1],
        &[0x14, 4, 3, 6, 0, 1],
        true,
    ),
    (
        &[0x15, 9, 6, 0, 1, 0, 0, 0, 1, 0, 5],
        &[0x15, 9, 6, 0, 1, 0, 0, 0, 1, 0, 5],
        false,
    ),
    (&[0x16, 0, 0, 0, 1, 0, 2], &[0x16, 0, 0, 0, 1, 0, 2], false),
    (
        &[0x17, 0, 0, 0, 1, 0, 0, 0, 1, 2, 0, 1],
        &[0x17, 2, 0, 1],
        false,
    ),
    (&[0x18, 0, 0], &[0x18, 0, 4, 0, 1, 0, 3], true),
    (
        &[0x2B, 0x0E, 1, 0],
        &[0x2B, 0x0E, 1, 1, 0, 0, 1, 0, 1, b'x'],
        true,
    ),
];

/// Requests with answers whose length only the caller knows: the request, the rule for the
/// length, and an answer.
pub const CUSTOM: &[(&[u8], LengthRule, &[u8])] = &[
    (
        &[0x41, 7],
        LengthRule::CountU8 { at: 1 },
        &[0x41, 9, 2, 1, 2],
    ),
    (&[0x2B, 0x0D, 1], LengthRule::Fixed(3), &[0x2B, 0x0D, 4, 5]),
];

/// Exceptions to a request that have no code, or more than a code. Each has the reason with
/// which it fails the request. The one byte that an exception has to have is for every
/// function (V1.1b3, §7).
pub fn exceptions_of_a_wrong_size(pdu: &[u8]) -> [(Vec<u8>, Reason); 2] {
    let function_code = pdu[0] | 0x80;
    let wrong = |error| Reason::WrongAnswer(AnswerError::Decode(error));
    let no_code = DecodeError::Truncated {
        expected: 1,
        actual: 0,
    };
    let too_long = DecodeError::LengthMismatch {
        expected: 1,
        actual: 3,
    };
    [
        (vec![function_code], wrong(no_code)),
        // With this code alone, the request could be sent again.
        (vec![function_code, 6, 9, 9], wrong(too_long)),
    ]
}

pub const fn ms(ms: u64) -> Instant {
    Instant::from_nanos(ms * 1_000_000)
}

pub const fn time(ms: u64) -> Duration {
    Duration::from_nanos(ms * 1_000_000)
}

pub const fn retries(max: u32, delay: u64) -> Retries {
    Retries {
        max,
        delay: time(delay),
    }
}

/// The answer to [`READ`].
pub const fn value(value: u8) -> [u8; 4] {
    [0x03, 2, 0, value]
}

pub fn repeat(repeat: Repeat, unit_id: u8, pdu: &[u8]) -> Request<'_> {
    let mut request = Request::new(unit_id, pdu);
    request.repeat = repeat;
    request
}

/// The result of a request, with the reason and the number of attempts of its error.
pub type End = Result<(), (Reason, u32)>;

/// A result with this reason, after this many attempts.
pub fn failed(reason: Reason, attempts: u32) -> End {
    Err((reason, attempts))
}

pub fn exception(code: u8) -> Reason {
    Reason::Exception(ExceptionCode::from_raw(code))
}

/// An [`Error`] cannot be made outside its crate, so the tests compare its fields.
pub fn fields(result: Result<(), Error>) -> End {
    result.map_err(|error| {
        assert_eq!(error.sending_began(), error.attempts > 0);
        (error.reason, error.attempts)
    })
}

/// What a client asked its host to do, without what it lends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The request, its attempt and the whole frame.
    Send(RequestId, Vec<u8>),
    StopSending,
    /// The attempt and its result.
    AttemptEnded(RequestId, u32, Result<(), Reason>),
    Done(RequestId, End),
    Close(CloseReason),
}
