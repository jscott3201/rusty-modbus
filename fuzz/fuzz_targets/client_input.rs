#![no_main]
#![forbid(unsafe_code)]

use std::collections::HashMap;

use libfuzzer_sys::fuzz_target;
use rusty_modbus_core::client::rtu::{self, RtuClient};
use rusty_modbus_core::client::tcp::{self, TcpClient, UnitZero};
use rusty_modbus_core::client::{
    CloseReason, Error, Reason, Received, Request, RequestId, Retries,
};
use rusty_modbus_core::rtu::{
    CharacterBits, Frame, LengthRule, PendingRequest, Timing, check_frame,
};
use rusty_modbus_core::time::{Duration, Instant};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE, MAX_RTU_ADU_SIZE, MAX_TCP_ADU_SIZE};

const MAX_APPEND: usize = 64;
const TIMEOUT: Duration = Duration::from_nanos(1_000_000_000);
/// A value, bits with a part of the last byte unused, and an echo.
const REQUESTS: [&[u8]; 3] = [
    &[0x03, 0, 0, 0, 1],
    &[0x01, 0, 0, 0, 3],
    &[0x06, 0, 1, 0, 2],
];

/// What the bytes and the time after them led to.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    /// Requests that get no answer and are done when they are sent.
    unanswered: Vec<RequestId>,
    answers: Vec<(RequestId, Vec<u8>)>,
    results: Vec<(RequestId, Result<(), Error>)>,
    closed: Option<CloseReason>,
}

impl Outcome {
    /// Notes that a request was accepted.
    fn submitted(&mut self, request: RequestId, unit_id: u8, pdu: &[u8]) {
        if !PendingRequest::new(unit_id, pdu).expects_answer() {
            self.unanswered.push(request);
        }
    }

    /// Notes the one result of a request.
    fn done(&mut self, request: RequestId, result: Result<(), Error>) {
        assert!(self.results.iter().all(|(other, _)| *other != request));
        let is_answered = self.answers.iter().any(|(other, _)| *other == request);
        let is_unanswered = self.unanswered.contains(&request);
        assert!(!(is_answered && is_unanswered));
        assert_eq!(result.is_ok(), is_answered || is_unanswered);
        self.results.push((request, result));
    }

    fn close(&mut self, reason: CloseReason) {
        assert_eq!(self.closed.replace(reason), None);
    }
}

/// Checks that `answer` is no exception, that it has the length that the caller stated, and
/// that it fits the request.
fn check_answer(request: &PendingRequest<'_>, answer: &[u8]) {
    assert_eq!(answer[0], request.pdu[0]);
    let has_own_length = matches!(
        request.pdu,
        [0x01..=0x08 | 0x0B | 0x0C | 0x0F..=0x11 | 0x14..=0x18, ..] | [0x2B, 0x0E, ..]
    );
    if let Some(LengthRule::CountU8 { at }) = request.answer_length.filter(|_| !has_own_length) {
        let (before, counted) = answer[1..].split_at(usize::from(at) + 1);
        assert_eq!(before[usize::from(at)], counted.len() as u8);
    }
    assert_eq!(request.check_answer(answer), Ok(()));
}

/// If an attempt ended with an exception, `pdu` is what the last call was given. It has to be
/// a function code and an exception code, for every function (V1.1b3, §7).
fn check_exception(result: Result<(), Reason>, pdu: &[u8]) {
    if let Err(Reason::Exception(code)) = result {
        assert!(matches!(*pdu, [0x80..=0xFF, actual] if ExceptionCode::from_raw(actual) == code));
    }
}

/// Adds the bytes of `stream` to a buffer in groups of `width`, and passes them in as a host
/// does. `take` handles one call, with the buffer.
fn feed(stream: &[u8], width: usize, maximum_pending: usize, mut take: impl FnMut(&[u8]) -> usize) {
    let mut buffer = Vec::new();
    for bytes in stream.chunks(width) {
        buffer.extend_from_slice(bytes);
        loop {
            let used = take(&buffer);
            buffer.drain(..used);
            if used == 0 {
                break;
            }
        }
        // A buffer for one frame is enough.
        assert!(buffer.len() < maximum_pending);
    }
}

/// Checks what a call returned, and gives the request and its answer.
fn check_received<'a>(received: &Received<'a>, input: &'a [u8]) -> Option<(RequestId, &'a [u8])> {
    assert!(received.used <= input.len());
    received.answer.map(|answer| {
        let end = answer.start + answer.pdu.len();
        assert!(end <= received.used);
        assert_eq!(answer.pdu, &input[answer.start..end]);
        (answer.request, answer.pdu)
    })
}

/// Sends four requests, and lets the peer say `stream`.
fn run_tcp(config: tcp::Config, last: &[u8], stream: &[u8], width: usize) -> (Outcome, u32) {
    let now = Instant::from_nanos(0);
    let mut client = TcpClient::<4>::new(config);
    let mut outcome = Outcome::default();
    // The request of each transaction number.
    let mut sent = HashMap::new();
    let mut accepted = 0;
    let mut act = |client: &mut TcpClient<4>, outcome: &mut Outcome, now, pdu: &[u8]| {
        loop {
            match client.poll_action() {
                tcp::Action::Send(frame) => {
                    let request = (frame.request, frame.unit_id, frame.pdu.to_vec());
                    assert_eq!(sent.insert(frame.transaction_id, request), None);
                    client.on_sent(now);
                }
                tcp::Action::AttemptEnded { end, .. } => check_exception(end.result, pdu),
                tcp::Action::Done { request, result } => outcome.done(request, result),
                tcp::Action::Close(reason) => outcome.close(reason),
                tcp::Action::Idle => return sent.clone(),
            }
        }
    };

    for pdu in REQUESTS.into_iter().chain([last]) {
        if let Ok(request) = client.submit(now, &Request::new(1, pdu)) {
            accepted += 1;
            outcome.submitted(request, 1, pdu);
        }
    }
    let mut sent = act(&mut client, &mut outcome, now, &[]);
    feed(stream, width, MAX_TCP_ADU_SIZE, |input| {
        let received = client.on_bytes(now, input);
        if let Some((request, pdu)) = check_received(&received, input) {
            // The number, the unit and the PDU are those of the request.
            let number = u16::from_be_bytes([input[0], input[1]]);
            let (owner, unit_id, asked) = &sent[&number];
            assert_eq!((*owner, *unit_id), (request, input[6]));
            check_answer(&PendingRequest::new(*unit_id, asked), pdu);
            outcome.answers.push((request, pdu.to_vec()));
        }
        let used = received.used;
        let pdu = input[..used].get(7..).unwrap_or_default();
        sent = act(&mut client, &mut outcome, now, pdu);
        used
    });
    let mut deadline = client.next_deadline();
    while let Some(now) = deadline {
        client.on_deadline(now);
        act(&mut client, &mut outcome, now, &[]);
        deadline = client.next_deadline();
        assert!(deadline.is_none_or(|next| next > now));
    }
    assert_eq!(outcome.results.len(), accepted);
    (outcome, client.take_counters().unknown_answers)
}

/// Sends one request, and lets the devices say `stream`. Without a `width`, that is one frame
/// from the timed assembler, which has taken off the CRC.
fn run_rtu(
    config: rtu::Config,
    asked: &Request<'_>,
    stream: &[u8],
    width: Option<usize>,
) -> Outcome {
    let now = Instant::from_nanos(0);
    let mut client = RtuClient::new(config);
    let mut outcome = Outcome::default();
    let act = |client: &mut RtuClient, outcome: &mut Outcome, pdu: &[u8]| {
        loop {
            match client.poll_action() {
                rtu::Action::Send(_) => client.on_sent(now),
                rtu::Action::StopSending => panic!("nothing is slow"),
                rtu::Action::AttemptEnded(end) => check_exception(end.result, pdu),
                rtu::Action::Done { request, result } => outcome.done(request, result),
                rtu::Action::Close(reason) => outcome.close(reason),
                rtu::Action::Idle => return,
            }
        }
    };

    let request = client.submit(now, asked);
    if let Ok(request) = request {
        outcome.submitted(request, asked.unit_id, asked.pdu);
    }
    act(&mut client, &mut outcome, &[]);
    let mut pending = PendingRequest::new(asked.unit_id, asked.pdu);
    pending.answer_length = asked.answer_length;
    if let Some(width) = width {
        feed(stream, width, MAX_RTU_ADU_SIZE, |input| {
            let received = client.on_bytes(now, input);
            if let Some((request, pdu)) = check_received(&received, input) {
                let frame = check_frame(&input[..pdu.len() + 3]).expect("the CRC is right");
                assert_eq!((frame.unit_id, frame.pdu), (asked.unit_id, pdu));
                check_answer(&pending, pdu);
                outcome.answers.push((request, pdu.to_vec()));
            }
            let used = received.used;
            // An exception has five bytes, with the unit and the CRC.
            let exception = input.get(..5).and_then(|adu| check_frame(adu).ok());
            let pdu = exception.map_or(&[][..], |frame| frame.pdu);
            act(&mut client, &mut outcome, pdu);
            used
        });
    } else if let Some((&unit_id, pdu)) = stream.split_first() {
        let pdu = &pdu[..pdu.len().min(MAX_PDU_SIZE)];
        if let Some(request) = client.on_frame(now, &Frame { unit_id, pdu }) {
            assert_eq!(unit_id, asked.unit_id);
            check_answer(&pending, pdu);
            outcome.answers.push((request, pdu.to_vec()));
        }
        act(&mut client, &mut outcome, pdu);
    }
    while let Some(now) = client.next_deadline() {
        client.on_deadline(now);
        act(&mut client, &mut outcome, &[]);
        assert!(client.next_deadline().is_none_or(|next| next > now));
    }
    assert_eq!(outcome.results.len(), usize::from(request.is_ok()));
    outcome
}

/// The settings, a request, and the bytes that a client then receives.
///
/// It must not matter how the bytes are split, so each input runs in groups and as one.
fuzz_target!(|input: &[u8]| {
    let [settings, width, request_size, rest @ ..] = input else {
        return;
    };
    let Some((pdu, stream)) = rest.split_at_checked(usize::from(*request_size)) else {
        return;
    };
    let width = usize::from(*width) % MAX_APPEND + 1;
    let option = |bit: u8| settings & (1 << bit) != 0;

    if option(0) {
        let config = if option(1) {
            rtu::Config::over_tcp(TIMEOUT)
        } else {
            let baud = 19_200.try_into().unwrap();
            rtu::Config::serial(Timing::for_line(baud, CharacterBits::Eleven), TIMEOUT)
        };
        let mut request = Request::new(1, pdu);
        request.answer_length = Some(LengthRule::CountU8 { at: settings >> 4 });
        if option(2) {
            run_rtu(config, &request, stream, None);
            return;
        }
        let split = run_rtu(config, &request, stream, Some(width));
        let whole = run_rtu(config, &request, stream, Some(MAX_RTU_ADU_SIZE));
        assert_eq!(split, whole);
    } else {
        let mut config = tcp::Config::new(TIMEOUT);
        config.strict = option(1);
        if option(2) {
            config.unit_zero = UnitZero::Device;
        }
        if option(3) {
            config.retries = Retries {
                max: 2,
                ..Retries::OFF
            };
        }
        let split = run_tcp(config, pdu, stream, width);
        let whole = run_tcp(config, pdu, stream, MAX_TCP_ADU_SIZE);
        assert_eq!(split, whole);
    }
});
