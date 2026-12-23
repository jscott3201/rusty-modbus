//! The rules for RTU, on a serial line and over TCP.
//!
//! The tests of `rtu_line` are those of the hosted transports, for one request after
//! another.

use rusty_modbus_core::client::rtu::{Action, Config, Line, RtuClient};
use rusty_modbus_core::client::{CloseReason, Reason, Repeat, Request, RequestId, SubmitError};
use rusty_modbus_core::rtu::assembler::{Assembler, DiscardReason, Outcome};
use rusty_modbus_core::rtu::{AnswerError, Frame, LengthError, LengthRule, Timing, encode};
use rusty_modbus_core::time::{Duration, Instant};

use crate::common::{
    BUSY, CUSTOM, End, Event, FUNCTIONS, READ, READ_TWO, WRITE, exception,
    exceptions_of_a_wrong_size, failed, fields, ms, repeat, retries, time, value,
};

pub const SILENCE: u64 = 35;
pub const QUIET: u64 = 200;
pub const TURNAROUND: u64 = 100;
pub const TIMEOUT: u64 = 1_000;

/// A slow serial line, on which sending may take 300 ms.
pub fn serial() -> Config {
    let timing = Timing::new(time(15), time(SILENCE)).unwrap();
    let mut config = Config::serial(timing, time(TIMEOUT));
    config.send_timeout = time(300);
    let line = Line::Serial {
        silence: time(SILENCE),
        quiet: time(QUIET),
        turnaround: time(TURNAROUND),
    };
    assert_eq!(config.line, line);
    config
}

pub fn over_tcp() -> Config {
    let mut config = Config::over_tcp(time(TIMEOUT));
    config.send_timeout = time(300);
    config
}

pub fn with(mut config: Config, change: impl FnOnce(&mut Config)) -> Config {
    change(&mut config);
    config
}

pub fn adu(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
    let mut output = [0; 256];
    let len = encode(unit_id, pdu, &mut output).unwrap();
    output[..len].to_vec()
}

pub struct Host(pub RtuClient);

impl Host {
    pub fn new(config: Config) -> Self {
        Self(RtuClient::new(config))
    }

    /// Runs `poll_action` until it is idle.
    pub fn events(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            events.push(match self.0.poll_action() {
                Action::Send(frame) => {
                    let mut output = [0; 256];
                    let sent = frame.write_to(&mut output).to_vec();
                    assert_eq!(sent, adu(frame.unit_id, frame.pdu));
                    Event::Send(frame.request, sent)
                }
                Action::StopSending => Event::StopSending,
                Action::AttemptEnded(end) => {
                    Event::AttemptEnded(end.request, end.attempt, end.result)
                }
                Action::Done { request, result } => Event::Done(request, fields(result)),
                Action::Close(reason) => Event::Close(reason),
                Action::Idle => return events,
            });
        }
    }

    pub fn submit(&mut self, now: Instant, pdu: &[u8]) -> RequestId {
        self.0.submit(now, &Request::new(1, pdu)).unwrap()
    }

    /// Checks that the only thing to do is to send this request.
    #[track_caller]
    pub fn take_send(&mut self, request: RequestId) {
        let events = self.events();
        assert!(
            matches!(&events[..], [Event::Send(id, _)] if *id == request),
            "{events:?}"
        );
    }

    /// Submits a request and sends all of it.
    #[track_caller]
    pub fn send(&mut self, now: Instant, pdu: &[u8]) -> RequestId {
        self.send_with(now, &Request::new(1, pdu))
    }

    #[track_caller]
    pub fn send_with(&mut self, now: Instant, request: &Request<'_>) -> RequestId {
        let request = self.0.submit(now, request).unwrap();
        self.take_send(request);
        self.0.on_sent(now);
        request
    }

    /// Passes in bytes until no more are used, as a host does. Returns the request that
    /// they answer. All of them have to be used.
    #[track_caller]
    pub fn receive(&mut self, now: Instant, mut input: &[u8]) -> Option<RequestId> {
        let mut request = None;
        while !input.is_empty() {
            let received = self.0.on_bytes(now, input);
            assert_ne!(received.used, 0, "{input:X?}");
            if let Some(answer) = received.answer {
                assert_eq!(request.replace(answer.request), None);
                assert_eq!(
                    (answer.start, answer.pdu),
                    (1, &input[1..=answer.pdu.len()])
                );
            }
            input = &input[received.used..];
        }
        request
    }

    /// Calls `on_deadline` at the next deadline, which has to be this one.
    #[track_caller]
    pub fn wait_until(&mut self, deadline: Instant) {
        assert_eq!(self.0.next_deadline(), Some(deadline));
        self.0.on_deadline(deadline);
        assert!(self.0.next_deadline().is_none_or(|next| next > deadline));
    }

    /// Submits a request, and returns when it goes out. Everything else is ignored.
    #[track_caller]
    pub fn time_to_send(&mut self, submitted: Instant) -> Instant {
        let request = self.submit(submitted, READ);
        let mut now = submitted;
        loop {
            for event in self.events() {
                match event {
                    Event::Send(sent, _) => {
                        assert_eq!(sent, request);
                        return now;
                    }
                    Event::Done(done, result) if done == request => panic!("{result:?}"),
                    _ => {}
                }
            }
            now = self.0.next_deadline().unwrap();
            self.0.on_deadline(now);
        }
    }

    /// The results of the requests that are done, which has to be all there is to do.
    #[track_caller]
    pub fn assert_done(&mut self, results: &[(RequestId, End)]) {
        let mut events = self.events();
        events.retain(|event| !matches!(event, Event::AttemptEnded(..)));
        let expected: Vec<_> = results
            .iter()
            .map(|(id, end)| Event::Done(*id, *end))
            .collect();
        assert_eq!(events, expected);
    }

    /// The connection closes for this reason, which is also the result of the request.
    #[track_caller]
    pub fn assert_closes(&mut self, reason: CloseReason, done: &[(RequestId, (Reason, u32))]) {
        let mut events = self.events();
        assert!(!self.0.is_open());
        events.retain(|event| !matches!(event, Event::AttemptEnded(..)));
        let results = done.iter().map(|(id, error)| Event::Done(*id, Err(*error)));
        let expected: Vec<_> = [Event::Close(reason)].into_iter().chain(results).collect();
        assert_eq!(events, expected);
        assert_eq!(self.0.next_deadline(), None);
        let refused = self.0.submit(ms(0), &Request::new(1, READ));
        assert_eq!(refused, Err(SubmitError::Closed));
    }
}

// The table of ADR 0012, in all orders.

/// What can happen while a request waits for its answer, or after that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Answer,
    Exception,
    OtherUnit,
    NoAnswerToTheRequest,
    WrongCrc,
    NoLength,
    GiveUp,
}

const ROWS: [Row; 7] = [
    Row::Answer,
    Row::Exception,
    Row::OtherUnit,
    Row::NoAnswerToTheRequest,
    Row::WrongCrc,
    Row::NoLength,
    Row::GiveUp,
];

/// How the host hears the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Bytes,
    Timed,
}

fn damaged(mut adu: Vec<u8>) -> Vec<u8> {
    *adu.last_mut().unwrap() ^= 1;
    adu
}

impl Row {
    fn frame(self) -> Vec<u8> {
        match self {
            Self::Answer => adu(1, &value(5)),
            Self::Exception => adu(1, &[0x83, 2]),
            Self::OtherUnit => adu(2, &value(5)),
            Self::NoAnswerToTheRequest => adu(1, &[0x03, 4, 0, 1, 0, 2]),
            Self::WrongCrc => damaged(adu(1, &value(5))),
            Self::NoLength => adu(1, &[0x41, 1, 2]),
            Self::GiveUp => Vec::new(),
        }
    }

    /// Makes it happen, with the last byte at `now`. Returns the request that is answered.
    fn happen(
        self,
        host: &mut Host,
        now: u64,
        input: Input,
        request: RequestId,
    ) -> Option<RequestId> {
        if self == Self::GiveUp {
            host.0.cancel(ms(now), request);
            return None;
        }
        let adu = self.frame();
        if input == Input::Bytes {
            return host.receive(ms(now), &adu);
        }
        host.0.on_activity(ms(now));
        let (&unit_id, pdu) = adu[..adu.len() - 2].split_first().unwrap();
        if self == Self::WrongCrc {
            host.0
                .on_discarded(ms(now + SILENCE), DiscardReason::CrcMismatch);
            return None;
        }
        host.0.on_frame(ms(now + SILENCE), &Frame { unit_id, pdu })
    }

    /// The error of the request, and why RTU over TCP closes.
    fn fault(self, input: Input) -> Option<(Reason, CloseReason)> {
        let function = AnswerError::Function {
            expected: 0x03,
            actual: 0x41,
        };
        let count = AnswerError::Count {
            expected: 2,
            actual: 4,
        };
        Some(match (self, input) {
            (Self::NoAnswerToTheRequest, _) => {
                (Reason::WrongAnswer(count), CloseReason::WrongAnswer)
            }
            (Self::WrongCrc, Input::Bytes) => {
                let crc = u16::from_le_bytes(adu(1, &value(5))[5..].try_into().unwrap());
                let reason = Reason::WrongCrc {
                    expected: crc,
                    actual: crc ^ 0x100,
                };
                (reason, CloseReason::BadFrame)
            }
            (Self::WrongCrc, Input::Timed) => (
                Reason::Discarded(DiscardReason::CrcMismatch),
                CloseReason::BadFrame,
            ),
            (Self::NoLength, Input::Bytes) => {
                let error = LengthError::Unknown {
                    function_code: 0x41,
                };
                (Reason::NoLength(error), CloseReason::BadFrame)
            }
            // The assembler finds the end without a length.
            (Self::NoLength, Input::Timed) => {
                (Reason::WrongAnswer(function), CloseReason::WrongAnswer)
            }
            _ => return None,
        })
    }
}

/// Does what the notes say, in as few words as possible: who has the line, and until when.
struct Expected {
    /// The request waits for its answer until [`TIMEOUT`], and whether its caller does too.
    pending: Option<bool>,
    free: u64,
    result: Option<End>,
    closed: Option<CloseReason>,
}

impl Expected {
    fn row(&mut self, row: Row, now: u64, input: Input) {
        if self.closed.is_some() {
            return;
        }
        let Some(is_wanted) = self.pending else {
            if row != Row::GiveUp {
                self.free = self.free.max(now + QUIET);
                self.closed = Some(CloseReason::UnaskedBytes);
            }
            return;
        };
        if row != Row::GiveUp {
            self.free = self.free.max(now + SILENCE);
        }
        let end = match row {
            Row::OtherUnit => return,
            Row::Answer => Ok(()),
            Row::Exception => failed(exception(2), 1),
            Row::GiveUp => {
                if is_wanted {
                    self.pending = Some(false);
                    self.result = Some(failed(Reason::Cancelled, 1));
                }
                return;
            }
            _ => {
                let (reason, close) = row.fault(input).unwrap();
                self.free = self.free.max(TIMEOUT + QUIET).max(now + QUIET);
                self.closed = Some(close);
                failed(reason, 1)
            }
        };
        self.pending = None;
        self.result.get_or_insert(end);
    }

    fn time_is_over(&mut self) {
        if self.closed.is_none() && self.pending.take().is_some() {
            self.free = self.free.max(TIMEOUT + QUIET);
            self.closed = Some(CloseReason::NoAnswer);
            self.result.get_or_insert(failed(Reason::NoAnswer, 1));
        }
    }
}

fn check_order(rows: &[Row], late: Option<Row>, input: Input, is_serial: bool) {
    let what = format!("{rows:?} {late:?} {input:?}");
    let mut host = Host::new(if is_serial { serial() } else { over_tcp() });
    let request = host.send(ms(0), READ);
    let mut expected = Expected {
        pending: Some(true),
        free: 0,
        result: None,
        closed: None,
    };
    let mut events = Vec::new();
    let mut step = |host: &mut Host, expected: &Expected, answered: Option<RequestId>| {
        let had_result = events.iter().any(|event| matches!(event, Event::Done(..)));
        let is_answer = expected.result == Some(Ok(())) && !had_result;
        assert_eq!(answered, is_answer.then_some(request), "{what}");
        events.extend(host.events());
        let done: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Done(id, result) => Some((*id, *result)),
                _ => None,
            })
            .collect();
        let result = expected.result.map(|result| (request, result));
        assert_eq!(done, Vec::from_iter(result), "{what}");
        let closed = events.iter().find_map(|event| match event {
            Event::Close(reason) => Some(*reason),
            _ => None,
        });
        let close = expected.closed.filter(|_| !is_serial);
        assert_eq!(closed, close, "{what}");
        close.is_some()
    };

    let mut now = 0;
    for row in rows {
        now += 100;
        // On serial the reader goes on after a fault.
        if is_serial {
            expected.closed = None;
        }
        expected.row(*row, now, input);
        let answered = row.happen(&mut host, now, input, request);
        if step(&mut host, &expected, answered) {
            return;
        }
    }
    now += SILENCE;
    if let Some(row) = late {
        if is_serial {
            expected.closed = None;
        }
        expected.time_is_over();
        if expected.result == Some(failed(Reason::NoAnswer, 1)) {
            assert_eq!(host.0.next_deadline(), Some(ms(TIMEOUT)), "{what}");
        }
        host.0.on_deadline(ms(TIMEOUT));
        if step(&mut host, &expected, None) {
            return;
        }
        now = TIMEOUT + 60;
        if is_serial {
            expected.closed = None;
        }
        expected.row(row, now, input);
        let answered = row.happen(&mut host, now, input, request);
        if step(&mut host, &expected, answered) {
            return;
        }
        now += SILENCE;
    }

    if is_serial {
        if expected.pending == Some(true) {
            now = TIMEOUT;
            host.0.on_deadline(ms(now));
            host.events();
        }
        expected.time_is_over();
        let free = ms(expected.free.max(now));
        assert_eq!(host.time_to_send(ms(now)), free, "{what}");
    } else if expected.pending.is_some() {
        // A new request does not wait for the answer to one that was given up.
        if expected.pending == Some(false) {
            let next = host.submit(ms(now), READ);
            let close = CloseReason::AnswerOutstanding;
            host.assert_closes(close, &[(next, (Reason::Closed(close), 0))]);
        }
    } else {
        assert_eq!(host.time_to_send(ms(now)), ms(now), "{what}");
    }
}

#[test]
fn every_row_has_its_result_and_its_wait_in_every_order() {
    for input in [Input::Bytes, Input::Timed] {
        for is_serial in [true, false] {
            check_order(&[], None, input, is_serial);
            for first in ROWS {
                check_order(&[first], None, input, is_serial);
                for second in ROWS {
                    check_order(&[first, second], None, input, is_serial);
                    check_order(&[first], Some(second), input, is_serial);
                    for third in ROWS {
                        check_order(&[first, second, third], None, input, is_serial);
                        check_order(&[first, second], Some(third), input, is_serial);
                        for fourth in ROWS {
                            let rows = [first, second, third, fourth];
                            check_order(&rows, None, input, is_serial);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn sending_that_fails_or_takes_too_long_costs_as_much_time_as_a_lost_answer() {
    let fails: fn(&mut Host) = |host| host.0.on_send_failed(ms(300));
    let too_long: fn(&mut Host) = |host| host.wait_until(ms(300));
    for (fail, reason, stop) in [
        (fails, Reason::SendFailed, false),
        (too_long, Reason::SendTimeout, true),
    ] {
        for is_given_up in [false, true] {
            let reason = if is_given_up {
                Reason::Cancelled
            } else {
                reason
            };
            let start = |config| {
                let mut host = Host::new(with(config, |config| config.retries = retries(9, 0)));
                let request = host.submit(ms(0), READ);
                host.take_send(request);
                if is_given_up {
                    host.0.cancel(ms(1), request);
                    // Its place is taken until its frame is sent.
                    let full = host.0.submit(ms(1), &Request::new(1, READ));
                    assert_eq!(full, Err(SubmitError::Full));
                }
                fail(&mut host);
                (host, request)
            };
            let (mut host, request) = start(serial());
            let mut events = host.events();
            assert_eq!(events[0] == Event::StopSending, stop);
            events.retain(|event| matches!(event, Event::Done(..)));
            assert_eq!(events, [Event::Done(request, failed(reason, 1))]);
            // What the device says to the part that it got is dropped.
            assert_eq!(host.receive(ms(400), &adu(1, &value(1))), None);
            assert_eq!(host.time_to_send(ms(401)), ms(300 + TIMEOUT + QUIET));

            let (mut host, request) = start(over_tcp());
            host.assert_closes(CloseReason::SendingStopped, &[(request, (reason, 1))]);
        }
    }
}

#[test]
fn sending_that_fails_for_a_request_without_an_answer_costs_only_the_quiet_time() {
    let listen_only = &[0x08, 0, 4, 0, 0][..];
    for (unit_id, pdu) in [(0, WRITE), (1, listen_only)] {
        for (turnaround, wait) in [(TURNAROUND, QUIET), (QUIET + 50, QUIET + 50)] {
            for is_given_up in [false, true] {
                let mut config = serial();
                config.line = Line::Serial {
                    silence: time(SILENCE),
                    quiet: time(QUIET),
                    turnaround: time(turnaround),
                };
                let start = || {
                    let mut host = Host::new(config);
                    let request = host.0.submit(ms(0), &Request::new(unit_id, pdu)).unwrap();
                    host.take_send(request);
                    if is_given_up {
                        host.0.cancel(ms(1), request);
                    }
                    host
                };
                let mut host = start();
                host.0.on_send_failed(ms(20));
                host.events();
                assert_eq!(host.time_to_send(ms(20)), ms(20 + wait));

                let mut host = start();
                host.wait_until(ms(300));
                host.events();
                assert_eq!(host.time_to_send(ms(300)), ms(300 + wait));
            }
        }
    }
}

#[test]
fn bytes_from_an_answer_that_ends_late_are_dropped() {
    // A part of the answer is there when its time ends, and the rest comes later.
    let answer = adu(1, &value(5));
    let mut host = Host::new(serial());
    let request = host.send(ms(0), READ);
    assert_eq!(host.0.on_bytes(ms(990), &answer[..4]).used, 0);
    host.wait_until(ms(TIMEOUT));
    host.assert_done(&[(request, failed(Reason::NoAnswer, 1))]);
    assert_eq!(host.receive(ms(1_010), &answer), None);
    assert_eq!(host.time_to_send(ms(1_010)), ms(1_210));
}

// The caller gives up.

#[test]
fn a_request_that_was_given_up_keeps_the_line_until_its_own_answer_comes() {
    // What arrives, and when the next request goes out.
    let cases: [(&[u8], u8, &[u8], u64); 8] = [
        (READ, 1, &value(5), 100 + SILENCE),
        (READ, 1, &[0x83, 2], 100 + SILENCE),
        // Another length, function, or unit.
        (READ, 1, &[0x03, 4, 0, 1, 0, 2], TIMEOUT + QUIET),
        (READ, 1, &[0x04, 2, 0, 5], TIMEOUT + QUIET),
        (READ, 1, &[0x84, 2], TIMEOUT + QUIET),
        (READ, 2, &value(5), TIMEOUT + QUIET),
        (WRITE, 1, WRITE, 100 + SILENCE),
        // The values of a write are not kept. Another one with its length may be an old one,
        // and nothing tells.
        (WRITE, 1, &[0x06, 0, 9, 0, 9], 100 + SILENCE),
    ];
    for (request, unit_id, answer, free) in cases {
        for input in [Input::Bytes, Input::Timed] {
            let mut host = Host::new(serial());
            let request = host.send(ms(0), request);
            host.0.cancel(ms(50), request);
            host.assert_done(&[(request, failed(Reason::Cancelled, 1))]);
            let answered = match input {
                Input::Bytes => host.receive(ms(100), &adu(unit_id, answer)),
                Input::Timed => {
                    host.0.on_activity(ms(100));
                    let frame = Frame {
                        unit_id,
                        pdu: answer,
                    };
                    host.0.on_frame(ms(100 + SILENCE), &frame)
                }
            };
            assert_eq!(answered, None);
            assert_eq!(host.time_to_send(ms(136)), ms(free.max(136)), "{answer:X?}");
            let counters = host.0.take_counters();
            assert_eq!(counters.unwanted_answers, u32::from(free < TIMEOUT));
        }
    }
}

#[test]
fn a_client_has_a_place_when_it_would_take_a_request() {
    let mut host = Host::new(serial());
    assert!(host.0.has_place());
    let given_up = host.submit(ms(0), READ);
    assert!(!host.0.has_place());
    host.take_send(given_up);
    host.0.cancel(ms(1), given_up);
    host.events();
    // Its frame is still being sent.
    assert!(!host.0.has_place());
    host.0.on_sent(ms(2));
    // The line stays taken, but the next request can wait for it in the client.
    assert!(host.0.has_place());
    host.submit(ms(3), READ);
    assert!(!host.0.has_place());
    host.0.on_closed(ms(4));
    host.events();
    assert!(!host.0.has_place());
}

/// A times out. B is sent and given up. The late answer to A arrives, and has another
/// length. If it freed the line, the answer to B would be taken for the one to C.
#[test]
fn a_late_answer_does_not_free_the_line_of_a_request_that_was_given_up() {
    let mut host = Host::new(serial());
    let a = host.send(ms(0), READ_TWO);
    host.wait_until(ms(1_000));
    host.assert_done(&[(a, failed(Reason::NoAnswer, 1))]);
    let b = host.submit(ms(1_000), READ);
    host.wait_until(ms(1_200));
    host.take_send(b);
    host.0.on_sent(ms(1_200));
    host.0.cancel(ms(1_210), b);
    host.assert_done(&[(b, failed(Reason::Cancelled, 1))]);

    let c = host.submit(ms(1_215), READ);
    assert_eq!(
        host.receive(ms(1_220), &adu(1, &[0x03, 4, 0, 0xA, 0, 0xA])),
        None
    );
    assert_eq!(host.events(), []);
    // The answer to B comes when C would have been sent, and is dropped.
    assert_eq!(host.receive(ms(1_300), &adu(1, &value(0xB))), None);
    assert_eq!(host.events(), []);
    host.wait_until(ms(1_200 + TIMEOUT + QUIET));
    host.take_send(c);
    host.0.on_sent(ms(2_400));
    assert_eq!(host.receive(ms(2_410), &adu(1, &value(0xC))), Some(c));
}

#[test]
fn a_request_over_tcp_closes_the_connection_if_the_answer_to_one_given_up_can_still_come() {
    let mut host = Host::new(over_tcp());
    let request = host.submit(ms(0), READ);
    host.take_send(request);
    host.0.cancel(ms(1), request);
    host.events();
    let full = host.0.submit(ms(2), &Request::new(1, READ));
    assert_eq!(full, Err(SubmitError::Full), "it is still being sent");
    host.0.on_sent(ms(3));
    assert!(host.0.is_open());
    let next = host.submit(ms(4), READ);
    let close = CloseReason::AnswerOutstanding;
    host.assert_closes(close, &[(next, (Reason::Closed(close), 0))]);

    // The connection goes on if the answer comes first, or if there was no request yet.
    for sent in [false, true] {
        let mut host = Host::new(over_tcp());
        let request = host.submit(ms(0), READ);
        if sent {
            host.take_send(request);
            host.0.on_sent(ms(0));
        }
        host.0.cancel(ms(1), request);
        host.assert_done(&[(request, failed(Reason::Cancelled, u32::from(sent)))]);
        if sent {
            assert_eq!(host.receive(ms(2), &adu(1, &value(1))), None);
        }
        host.send(ms(3), READ);
    }
}

#[test]
fn a_broadcast_that_was_given_up_frees_the_line_when_it_is_sent() {
    let mut host = Host::new(serial());
    let request = host.0.submit(ms(0), &Request::new(0, WRITE)).unwrap();
    host.take_send(request);
    host.0.cancel(ms(1), request);
    host.assert_done(&[(request, failed(Reason::Cancelled, 1))]);
    host.0.on_sent(ms(10));
    assert_eq!(host.time_to_send(ms(10)), ms(10 + TURNAROUND));
}

#[test]
fn a_caller_can_give_up_before_sending_or_in_the_delay_before_a_repeat() {
    let mut host = Host::new(with(serial(), |config| config.retries = retries(1, 500)));
    let request = host.send(ms(0), READ);
    host.receive(ms(100), &adu(1, BUSY));
    assert_eq!(host.events().len(), 1);
    host.0.cancel(ms(200), request);
    host.0.cancel(ms(200), request);
    host.assert_done(&[(request, failed(Reason::Cancelled, 1))]);
    assert_eq!(host.0.next_deadline(), None);
    let next = host.submit(ms(200), READ);
    host.0.cancel(ms(200), request);
    host.take_send(next);
    // An answer is there when the caller gives up. It has one result.
    host.0.on_sent(ms(200));
    assert_eq!(host.receive(ms(300), &adu(1, &value(1))), Some(next));
    host.0.cancel(ms(300), next);
    host.assert_done(&[(next, Ok(()))]);
}

// What may be sent again.

/// How often sending began, if every attempt ends in the same way.
fn attempts(config: Config, request: &Request<'_>, fail: impl Fn(&mut Host, Instant)) -> u32 {
    let mut host = Host::new(with(config, |config| config.retries = retries(2, 10)));
    let id = host.0.submit(ms(0), request).unwrap();
    let mut now = ms(0);
    loop {
        for event in host.events() {
            match event {
                Event::Send(..) => {
                    fail(&mut host, now);
                    break;
                }
                Event::Done(done, result) => {
                    assert_eq!(done, id);
                    return result.unwrap_err().1;
                }
                _ => {}
            }
        }
        if let Some(deadline) = host.0.next_deadline() {
            now = deadline;
            host.0.on_deadline(now);
        }
    }
}

#[test]
fn only_what_the_table_allows_is_sent_again() {
    let mut custom = Request::new(1, &[0x64]);
    custom.answer_length = Some(LengthRule::Fixed(1));
    let requests = FUNCTIONS
        .iter()
        .map(|(pdu, _, is_read)| (Request::new(1, pdu), *is_read))
        .chain([(custom, false)]);
    for (mut request, is_read) in requests {
        let function_code = request.pdu[0];
        for choice in [Repeat::ByFunction, Repeat::Never, Repeat::AsRead] {
            request.repeat = choice;
            if choice == Repeat::AsRead && !is_read && function_code != 0x64 {
                let refused = RtuClient::new(serial()).submit(ms(0), &request);
                assert_eq!(refused, Err(SubmitError::NotARead { function_code }));
                continue;
            }
            let after_busy = if choice == Repeat::Never { 1 } else { 3 };
            let is_repeated = is_read && choice != Repeat::Never || choice == Repeat::AsRead;
            let after_loss = if is_repeated { 3 } else { 1 };

            // What happens, and how often it does on serial and over TCP.
            type Fault<'a> = &'a dyn Fn(&mut Host, Instant);
            let answer = |unit_id: u8, pdu: &[u8]| {
                let input = adu(unit_id, pdu);
                move |host: &mut Host, now| {
                    host.0.on_sent(now);
                    assert_eq!(host.receive(now, &input), None);
                }
            };
            let faults: [(Fault<'_>, u32, u32); 12] = [
                (
                    &answer(1, &[function_code | 0x80, 6]),
                    after_busy,
                    after_busy,
                ),
                (&answer(1, &[function_code | 0x80, 5]), 1, 1),
                (&answer(1, &[function_code | 0x80, 4]), 1, 1),
                (&answer(1, &[function_code | 0x80, 0x0B]), 1, 1),
                (&|host, now| host.0.on_sent(now), after_loss, 1),
                (&answer(2, &value(0)), after_loss, 1),
                (
                    &|host, now| {
                        host.0.on_sent(now);
                        host.receive(now, &damaged(adu(1, &[function_code | 0x80, 6])));
                    },
                    after_loss,
                    1,
                ),
                (&answer(1, &[0x63, 1]), after_loss, 1),
                (
                    &|host, now| {
                        host.0.on_sent(now);
                        host.0.on_discarded(now, DiscardReason::InterCharacterGap);
                    },
                    after_loss,
                    1,
                ),
                // A good frame that is no answer.
                (&answer(1, &[0x80 | (function_code ^ 1), 6]), 1, 1),
                (&|host, now| host.0.on_send_failed(now), 1, 1),
                (&|_, _| {}, 1, 1),
            ];
            for (index, (fault, on_serial, on_tcp)) in faults.into_iter().enumerate() {
                let what = format!("{:X?} {choice:?} {index}", request.pdu);
                assert_eq!(attempts(serial(), &request, fault), on_serial, "{what}");
                assert_eq!(attempts(over_tcp(), &request, fault), on_tcp, "{what}");
            }
        }
    }
}

#[test]
fn a_repeat_waits_for_the_line_and_has_all_limits_again() {
    let mut host = Host::new(with(serial(), |config| config.retries = retries(2, 50)));
    let request = host.submit(ms(0), READ);
    host.take_send(request);
    host.0.on_sent(ms(250));
    host.wait_until(ms(1_250));
    let lost = Event::AttemptEnded(request, 1, Err(Reason::NoAnswer));
    assert_eq!(host.events(), [lost]);
    host.wait_until(ms(1_450));
    host.take_send(request);
    host.0.on_sent(ms(1_700));
    // A wrong CRC. The real answer can come until 2,700 ms.
    host.receive(ms(1_800), &damaged(adu(1, &value(1))));
    assert_eq!(host.events().len(), 1);
    host.wait_until(ms(2_900));
    host.take_send(request);
    host.0.on_sent(ms(2_950));
    assert_eq!(host.receive(ms(3_000), &adu(1, &value(1))), Some(request));
    host.assert_done(&[(request, Ok(()))]);

    // A longer delay.
    let mut host = Host::new(with(serial(), |config| config.retries = retries(1, 900)));
    let request = host.send(ms(0), READ);
    host.receive(ms(100), &adu(1, BUSY));
    host.events();
    host.wait_until(ms(1_000));
    host.take_send(request);
}

#[test]
fn a_repeat_that_the_line_keeps_back_ends_with_the_error_before_it() {
    let mut host = Host::new(with(serial(), |config| config.retries = retries(1, 0)));
    let request = host.send(ms(0), READ);
    host.wait_until(ms(1_000));
    host.events();
    for now in (1_100..2_200).step_by(100) {
        host.receive(ms(now), &[0xFF]);
        host.0.on_deadline(ms(now));
        assert_eq!(host.events(), [], "{now}");
    }
    host.wait_until(ms(2_200));
    host.assert_done(&[(request, failed(Reason::NoAnswer, 1))]);
}

// Waiting for the line.

#[test]
fn a_request_waits_for_the_longest_of_all_reasons_to_wait() {
    // The pause counts from the end of a request, however it ends.
    for (pause, free) in [(20, 135), (300, 400)] {
        let config = with(serial(), |config| config.pause = time(pause));
        let ends: [fn(&mut Host, RequestId); 3] = [
            |host, id| assert_eq!(host.receive(ms(100), &adu(1, &value(1))), Some(id)),
            |host, _| assert_eq!(host.receive(ms(100), &adu(1, &[0x83, 4])), None),
            |host, id| {
                host.0.cancel(ms(50), id);
                assert_eq!(host.receive(ms(100), &adu(1, &value(1))), None);
            },
        ];
        for end in ends {
            let mut host = Host::new(config);
            let request = host.send(ms(0), READ);
            end(&mut host, request);
            host.events();
            assert_eq!(host.time_to_send(ms(100)), ms(free));
        }

        let mut host = Host::new(config);
        host.0.submit(ms(0), &Request::new(0, WRITE)).unwrap();
        host.events();
        host.0.on_sent(ms(100));
        host.events();
        assert_eq!(host.time_to_send(ms(100)), ms(100 + pause.max(TURNAROUND)));
    }
    // A fault does not shorten it.
    let mut host = Host::new(with(serial(), |config| config.pause = time(5_000)));
    host.send(ms(0), READ);
    host.receive(ms(100), &damaged(adu(1, &value(1))));
    host.events();
    assert_eq!(host.time_to_send(ms(100)), ms(5_100));

    // It holds over TCP too, and a request waits for it as long as it is.
    let mut host = Host::new(with(over_tcp(), |config| config.pause = time(5_000)));
    host.send(ms(0), READ);
    host.receive(ms(100), &adu(1, &value(1)));
    host.events();
    assert_eq!(host.time_to_send(ms(100)), ms(5_100));
}

#[test]
fn a_line_that_is_never_silent_ends_a_request_as_not_sent() {
    for input in [Input::Bytes, Input::Timed] {
        let mut host = Host::new(serial());
        host.receive(ms(0), &[0xFF]);
        let request = host.submit(ms(0), READ);
        for now in (50..=TIMEOUT + QUIET).step_by(50) {
            assert_eq!(host.events(), [], "{now}");
            match input {
                Input::Bytes => assert_eq!(host.receive(ms(now), &[0xFF]), None),
                Input::Timed => host.0.on_activity(ms(now)),
            }
            host.0.on_deadline(ms(now));
        }
        host.assert_done(&[(request, failed(Reason::NotSent, 0))]);
        // This does not start the count again.
        assert_eq!(host.time_to_send(ms(1_250)), ms(1_400));
    }
}

#[test]
fn a_line_that_is_free_too_late_ends_a_request_also_if_the_host_looks_later() {
    let limit = TIMEOUT + QUIET;
    let mut host = Host::new(serial());
    let request = host.submit(ms(0), READ);
    host.receive(ms(0), &[0xFF]);
    // The line is free 10 ms after the limit.
    host.receive(ms(limit - QUIET + 10), &[0xFF]);
    assert_eq!(host.0.on_bytes(ms(limit + 50), &[]).used, 0);
    assert_eq!(host.events(), []);
    assert_eq!(host.0.next_deadline(), Some(ms(limit)));
    host.0.on_deadline(ms(limit + 50));
    host.assert_done(&[(request, failed(Reason::NotSent, 0))]);
}

#[test]
fn bytes_that_the_host_passes_in_again_are_not_new() {
    let mut host = Host::new(serial());
    host.send(ms(0), READ);
    let start = &adu(1, &value(1))[..3];
    for now in [900, 1_100] {
        assert_eq!(host.0.on_bytes(ms(now), start).used, 0);
    }
    // The host is late. The time for the answer ended at 1,000 ms.
    host.0.on_deadline(ms(1_100));
    host.events();
    assert_eq!(host.time_to_send(ms(1_100)), ms(1_200));
}

#[test]
fn the_quiet_time_is_never_shorter_than_the_silence() {
    // At 110 baud, t3.5 is 350 ms.
    let line = Line::Serial {
        silence: time(350),
        quiet: time(200),
        turnaround: time(0),
    };
    let mut host = Host::new(with(serial(), |config| config.line = line));
    host.send(ms(0), READ);
    host.receive(ms(900), &damaged(adu(1, &value(1))));
    host.events();
    assert_eq!(host.time_to_send(ms(900)), ms(1_350));
}

// Sending.

#[test]
fn no_bytes_are_used_while_a_frame_is_being_sent() {
    let mut host = Host::new(serial());
    let request = host.submit(ms(0), READ);
    host.take_send(request);
    let answer = adu(1, &value(5));
    for now in [10, 20] {
        let received = host.0.on_bytes(ms(now), &answer);
        assert_eq!((received.used, received.answer), (0, None));
    }
    assert_eq!(host.0.next_deadline(), Some(ms(300)));
    host.0.on_sent(ms(30));
    assert_eq!(host.receive(ms(31), &answer), Some(request));
}

#[test]
fn bytes_that_the_host_still_holds_are_no_part_of_the_next_answer() {
    // Without a quiet time, the next request can go out before the host has passed in again
    // what is left of the last answer.
    let line = Line::Serial {
        silence: time(0),
        quiet: time(0),
        turnaround: time(0),
    };
    let mut host = Host::new(with(serial(), |config| config.line = line));
    host.send(ms(0), READ);
    let mut input = adu(1, &value(1))[..3].to_vec();
    assert_eq!(host.0.on_bytes(ms(5), &input).used, 0);
    host.wait_until(ms(1_000));
    host.events();
    let request = host.submit(ms(1_000), READ);
    host.take_send(request);
    host.0.on_sent(ms(1_000));
    input.extend(adu(1, &value(2)));
    let received = host.0.on_bytes(ms(1_001), &input);
    assert_eq!((received.used, received.answer), (3, None));
    assert_eq!(host.receive(ms(1_001), &input[3..]), Some(request));
}

#[test]
fn bytes_from_before_one_request_do_not_count_against_a_later_one() {
    let line = Line::Serial {
        silence: time(0),
        quiet: time(0),
        turnaround: time(0),
    };
    let mut host = Host::new(with(serial(), |config| config.line = line));
    host.send(ms(0), READ);
    let part = &adu(1, &value(1))[..3];
    assert_eq!(host.0.on_bytes(ms(5), part).used, 0);
    host.wait_until(ms(1_000));
    host.events();
    // The host holds the part when this one goes out, and does not pass it in until it is over.
    host.send(ms(1_000), READ);
    host.wait_until(ms(2_000));
    host.events();
    assert_eq!(host.0.on_bytes(ms(2_000), part).used, 3);
    let request = host.send(ms(2_000), READ);
    let answered = host.receive(ms(2_001), &adu(1, &value(2)));
    assert_eq!(answered, Some(request));
}

// Answers.

#[test]
fn unused_bits_fail_the_request_and_leave_the_line_free() {
    for config in [serial(), over_tcp()] {
        let mut host = Host::new(with(config, |config| config.retries = retries(3, 0)));
        let request = host.send(ms(0), &[0x01, 0, 0, 0, 3]);
        assert_eq!(host.receive(ms(100), &adu(1, &[0x01, 1, 0x0A])), None);
        let reason = Reason::UnusedBits {
            mask: 0xF8,
            actual: 0x0A,
        };
        host.assert_done(&[(request, failed(reason, 1))]);
        let free = if config.line == Line::OverTcp {
            100
        } else {
            100 + SILENCE
        };
        assert_eq!(host.time_to_send(ms(100)), ms(free));
    }
}

#[test]
fn a_request_can_accept_unused_bits() {
    for config in [serial(), over_tcp()] {
        let mut host = Host::new(config);
        let mut request = Request::new(1, &[0x01, 0, 0, 0, 3]);
        request.accept_unused_bits = true;
        let id = host.send_with(ms(0), &request);
        let answered = host.receive(ms(1), &adu(1, &[0x01, 1, 0x0A]));
        assert_eq!(answered, Some(id));
        host.assert_done(&[(id, Ok(()))]);
    }
}

#[test]
fn every_function_goes_out_and_its_answer_comes_back() {
    for config in [serial(), over_tcp()] {
        for (request, answer, _) in FUNCTIONS {
            for input in [Input::Bytes, Input::Timed] {
                let mut host = Host::new(config);
                let id = host.send(ms(0), request);
                let answered = match input {
                    Input::Bytes => host.receive(ms(1), &adu(1, answer)),
                    Input::Timed => host.0.on_frame(
                        ms(1),
                        &Frame {
                            unit_id: 1,
                            pdu: answer,
                        },
                    ),
                };
                assert_eq!(answered, Some(id), "{request:X?}");
                host.assert_done(&[(id, Ok(()))]);
            }
        }
    }
}

// Requests.

#[test]
fn a_request_that_cannot_be_sent_is_refused() {
    let mut host = Host::new(serial());
    let mut submit = |unit_id, pdu: &[u8]| host.0.submit(ms(0), &Request::new(unit_id, pdu));
    assert_eq!(submit(1, &[]), Err(SubmitError::EmptyPdu));
    assert_eq!(
        submit(1, &[3; 254]),
        Err(SubmitError::PduTooLong { length: 254 })
    );
    assert_eq!(submit(1, &[0x83, 1]), Err(SubmitError::FunctionCode(0x83)));
    assert_eq!(submit(1, &[0, 1]), Err(SubmitError::FunctionCode(0)));
    assert_eq!(submit(248, READ), Err(SubmitError::UnitId(248)));
    for (pdu, _, _) in FUNCTIONS {
        let function_code = pdu[0];
        if !matches!(
            function_code,
            0x05 | 0x06 | 0x08 | 0x0F | 0x10 | 0x15 | 0x16
        ) {
            assert_eq!(
                submit(0, pdu),
                Err(SubmitError::NoBroadcast { function_code })
            );
        }
    }
    let function_code = 0x41;
    let error = LengthError::Unknown { function_code };
    assert_eq!(
        submit(1, &[function_code]),
        Err(SubmitError::AnswerLength(error))
    );
    assert!(submit(247, READ).is_ok());
    assert_eq!(submit(1, READ), Err(SubmitError::Full));

    let mut client = RtuClient::new(over_tcp());
    assert!(client.submit(ms(0), &Request::new(255, READ)).is_ok());
    let read = repeat(Repeat::AsRead, 1, READ);
    assert!(RtuClient::new(serial()).submit(ms(0), &read).is_ok());
}

// The end of the port or connection, and calls at a wrong time.

#[test]
fn the_end_of_the_connection_ends_the_request_in_every_state() {
    let ended = Reason::Closed(CloseReason::Ended);
    for config in [serial(), over_tcp()] {
        let config = with(config, |config| config.retries = retries(1, 100));
        type Prepare = fn(&mut Host, RequestId);
        let states: [(Prepare, Reason, u32); 6] = [
            (|_, _| {}, ended, 0),
            (|host, id| host.take_send(id), ended, 1),
            (
                |host, id| {
                    host.take_send(id);
                    host.0.on_sent(ms(1));
                },
                ended,
                1,
            ),
            (
                |host, id| {
                    host.take_send(id);
                    host.0.on_sent(ms(1));
                    host.receive(ms(2), &adu(1, BUSY));
                    host.events();
                },
                exception(6),
                1,
            ),
            (
                |host, id| {
                    host.take_send(id);
                    host.0.cancel(ms(1), id);
                },
                Reason::Cancelled,
                1,
            ),
            (|host, id| host.0.cancel(ms(1), id), Reason::Cancelled, 0),
        ];
        for (index, (prepare, reason, count)) in states.into_iter().enumerate() {
            let mut host = Host::new(config);
            let request = host.submit(ms(0), READ);
            prepare(&mut host, request);
            host.0.on_closed(ms(10));
            host.0.on_closed(ms(10));
            let mut events = host.events();
            events.retain(|event| !matches!(event, Event::AttemptEnded(..)));
            let done = Event::Done(request, failed(reason, count));
            assert_eq!(events, [done], "{index}");
            // Nothing more comes, whatever the host does.
            host.0.on_sent(ms(11));
            host.0.on_send_failed(ms(11));
            host.0.cancel(ms(11), request);
            host.0.on_activity(ms(11));
            host.0.on_discarded(ms(11), DiscardReason::Overlength);
            host.0.on_deadline(ms(99_999));
            assert_eq!(host.receive(ms(11), &adu(1, &value(1))), None);
            let refused = host.0.submit(ms(11), &Request::new(1, READ));
            assert_eq!(refused, Err(SubmitError::Closed));
            assert_eq!((host.events(), host.0.next_deadline()), (vec![], None));
        }
    }
}

#[test]
fn a_call_that_does_not_fit_changes_nothing() {
    let mut host = Host::new(serial());
    host.0.on_sent(ms(1));
    host.0.on_send_failed(ms(1));
    host.0.on_deadline(ms(1));
    let request = host.submit(ms(1), READ);
    host.0.on_sent(ms(1));
    host.take_send(request);
    host.0.on_sent(ms(2));
    host.0.on_sent(ms(900));
    host.0.on_send_failed(ms(900));
    host.0.on_deadline(ms(900));
    assert_eq!(host.0.next_deadline(), Some(ms(1_002)));
    assert_eq!(host.receive(ms(901), &adu(1, &value(1))), Some(request));
    host.assert_done(&[(request, Ok(()))]);
}

#[test]
fn a_time_that_goes_back_counts_as_the_last_one() {
    let mut host = Host::new(serial());
    let request = host.submit(ms(100), READ);
    host.take_send(request);
    host.0.on_sent(ms(50));
    assert_eq!(host.0.next_deadline(), Some(ms(1_100)));
    host.0.on_deadline(ms(20));
    host.receive(ms(30), &adu(1, &value(1)));
    host.assert_done(&[(request, Ok(()))]);
    assert_eq!(host.time_to_send(ms(40)), ms(100 + SILENCE));

    // A deadline call has a time too, also if nothing is due.
    let mut host = Host::new(serial());
    host.0.on_deadline(ms(500));
    host.send(ms(400), READ);
    assert_eq!(host.0.next_deadline(), Some(ms(1_500)));
}

#[test]
fn a_connection_that_ends_by_itself_does_not_have_to_be_closed() {
    let mut host = Host::new(over_tcp());
    let request = host.send(ms(0), READ);
    host.0.on_deadline(ms(TIMEOUT));
    host.0.on_closed(ms(TIMEOUT));
    host.assert_done(&[(request, failed(Reason::NoAnswer, 1))]);
    assert!(!host.0.is_open());
}

#[test]
fn an_attempt_that_is_given_up_or_closed_says_when_it_was_sent_and_ended() {
    type End = fn(&mut Host, RequestId);
    let ends: [(End, Reason); 2] = [
        (|host, id| host.0.cancel(ms(5), id), Reason::Cancelled),
        (
            |host, _| host.0.on_closed(ms(5)),
            Reason::Closed(CloseReason::Ended),
        ),
    ];
    for (finish, reason) in ends {
        for sent in [None, Some(ms(3))] {
            let mut host = Host::new(serial());
            let request = host.submit(ms(1), READ);
            host.take_send(request);
            if let Some(sent) = sent {
                host.0.on_sent(sent);
            }
            finish(&mut host, request);
            // The attempt was over before this.
            host.0.on_sent(ms(7));
            host.0.on_deadline(ms(8));
            let Action::AttemptEnded(end) = host.0.poll_action() else {
                panic!();
            };
            assert_eq!((end.request, end.attempt), (request, 1));
            assert_eq!((end.started, end.sent, end.ended), (ms(1), sent, ms(5)));
            assert_eq!(end.result, Err(reason));
            host.assert_done(&[(request, failed(reason, 1))]);
        }
    }
}

#[test]
fn a_closed_client_does_nothing_more() {
    for config in [serial(), over_tcp()] {
        let mut host = Host::new(config);
        let request = host.send(ms(0), READ);
        host.0.on_closed(ms(1));
        assert_eq!(host.events().len(), 2);
        host.0.on_closed(ms(1));
        host.0.on_sent(ms(1));
        host.0.on_send_failed(ms(1));
        host.0.on_activity(ms(1));
        host.0.on_deadline(ms(9_000));
        host.0.cancel(ms(9_000), request);
        assert_eq!(host.receive(ms(1), &adu(1, &value(1))), None);
        assert_eq!(host.receive(ms(1), &[1, 3]), None);
        let result = host.0.submit(ms(1), &Request::new(1, READ));
        assert_eq!(result, Err(SubmitError::Closed));
        assert_eq!((host.events(), host.0.next_deadline()), (vec![], None));
        assert!(!host.0.is_open());
        assert_eq!(host.0.take_counters().unasked, 0);
    }
}

// With the timed assembler.

/// A main loop that takes bytes and their times out of a queue.
#[test]
fn firmware_uses_the_client_with_the_timed_assembler() {
    let timing = Timing::new(time(15), time(SILENCE)).unwrap();
    let mut assembler = Assembler::new(timing);
    let mut host = Host::new(serial());
    let mut results = Vec::new();
    let mut sent = Vec::new();

    let good = adu(1, &value(5));
    let bad = damaged(good.clone());
    // The first byte of each answer comes 100 ms after the request, the others 10 ms apart.
    let mut queue: Vec<(u64, u8)> = Vec::new();
    let mut now = 0;
    host.submit(ms(0), READ);
    let mut answers = [&good, &bad, &good].into_iter();
    while results.len() < 3 {
        let events = host.events();
        for event in &events {
            match event {
                Event::Send(..) => {
                    sent.push(now);
                    host.0.on_sent(ms(now));
                    let answer = answers.next().unwrap();
                    let times = (now + 100..).step_by(10);
                    queue.extend(times.zip(answer.iter().copied()));
                }
                Event::Done(_, result) => {
                    results.push(*result);
                    if results.len() < 3 {
                        host.submit(ms(now), READ);
                    }
                }
                _ => {}
            }
        }
        if !events.is_empty() {
            continue;
        }
        // The next thing that happens: a byte, the end of a frame, or a time limit.
        let byte = queue.first().map(|(time, _)| ms(*time));
        let next = [byte, assembler.next_deadline(), host.0.next_deadline()];
        let at = next.into_iter().flatten().min().unwrap();
        now = at.as_nanos() / 1_000_000;
        let outcome = if byte == Some(at) {
            assembler.on_byte(at, queue.remove(0).1)
        } else {
            assembler.on_deadline(at)
        };
        match outcome {
            Outcome::Frame(frame) => {
                host.0.on_frame(at, &frame);
            }
            Outcome::Discarded(reason) => host.0.on_discarded(at, reason),
            Outcome::Progress | Outcome::Recovered(_) => {}
        }
        if byte == Some(at) {
            host.0.on_activity(at);
        }
        host.0.on_deadline(at);
    }
    let lost = Reason::Discarded(DiscardReason::CrcMismatch);
    assert_eq!(results, [Ok(()), failed(lost, 1), Ok(())]);
    // The frame ends 160 ms after the request, and t3.5 later the line is free. After the
    // bad one, its time and the quiet time have to pass.
    assert_eq!(sent, [0, 195, 195 + TIMEOUT + QUIET]);
}

#[test]
fn an_exception_has_a_code_and_nothing_else() {
    let functions = FUNCTIONS.iter().map(|(pdu, ..)| (*pdu, None));
    let custom = CUSTOM.iter().map(|(pdu, rule, _)| (*pdu, Some(*rule)));
    for (pdu, answer_length) in functions.chain(custom) {
        let mut request = Request::new(1, pdu);
        request.answer_length = answer_length;
        for (answer, reason) in exceptions_of_a_wrong_size(pdu) {
            let config = with(serial(), |config| config.retries = retries(5, 0));
            let mut host = Host::new(config);
            let id = host.send_with(ms(0), &request);
            let frame = Frame {
                unit_id: 1,
                pdu: &answer,
            };
            assert_eq!(host.0.on_frame(ms(90), &frame), None, "{answer:02X?}");
            host.assert_done(&[(id, failed(reason, 1))]);
            assert_eq!(host.time_to_send(ms(90)), ms(TIMEOUT + QUIET));
        }
    }
}

#[test]
fn an_answer_has_the_length_that_the_caller_states() {
    for (pdu, rule, answer) in CUSTOM {
        let mut request = Request::new(1, pdu);
        request.answer_length = Some(*rule);
        let longer = [answer, &[0][..]].concat();
        for (answer, is_right) in [
            (*answer, true),
            (&answer[..answer.len() - 1], false),
            (&longer, false),
        ] {
            let frame = Frame {
                unit_id: 1,
                pdu: answer,
            };
            let mut host = Host::new(serial());
            let id = host.send_with(ms(0), &request);
            let answered = host.0.on_frame(ms(90), &frame);
            assert_eq!(answered, is_right.then_some(id), "{answer:02X?}");
            let count = AnswerError::Count {
                expected: longer.len() - 2,
                actual: answer.len() - 1,
            };
            let failure = failed(Reason::WrongAnswer(count), 1);
            host.assert_done(&[(id, if is_right { Ok(()) } else { failure })]);
            let free = if is_right { 90 } else { TIMEOUT + QUIET };
            assert_eq!(host.time_to_send(ms(90)), ms(free));
        }
    }
}

#[test]
fn a_byte_that_the_client_knows_is_not_activity() {
    let frame = Frame {
        unit_id: 1,
        pdu: &value(1),
    };
    // The last byte of the answer comes at 100.
    let answered = || {
        let mut host = Host::new(serial());
        let request = host.send(ms(0), READ);
        host.0.on_activity(ms(100));
        assert_eq!(host.0.on_frame(ms(100 + SILENCE), &frame), Some(request));
        host.assert_done(&[(request, Ok(()))]);
        host
    };
    for (activity, unasked, free) in [
        (100, 0, 100 + SILENCE),
        (99, 0, 100 + SILENCE),
        // This one is new. Its time is that of the call before it.
        (101, 1, 100 + SILENCE + QUIET),
    ] {
        let mut host = answered();
        host.0.on_activity(ms(activity));
        assert_eq!(host.time_to_send(ms(100 + SILENCE)), ms(free), "{activity}");
        assert_eq!(host.0.take_counters().unasked, unasked);
    }
}

#[test]
fn a_request_does_not_go_out_while_a_frame_arrives() {
    let mut host = Host::new(serial());
    host.0.on_activity(ms(0));
    let request = host.submit(ms(1), READ);
    assert_eq!(host.events(), []);
    host.0.on_activity(ms(150));
    host.0.on_deadline(ms(180));
    assert_eq!(host.events(), []);
    assert_eq!(
        host.0.on_frame(
            ms(150 + SILENCE),
            &Frame {
                unit_id: 1,
                pdu: &value(1)
            }
        ),
        None
    );
    host.wait_until(ms(350));
    host.take_send(request);
    assert_eq!(host.0.take_counters().unasked, 3);
}

#[test]
fn an_rtu_client_has_the_size_of_one_place_and_the_line() {
    let size = size_of::<RtuClient>();
    println!("{size}");
    assert!((300..=560).contains(&size), "{size}");
}

#[test]
fn times_stop_at_the_last_moment() {
    let forever = Duration::from_nanos(u64::MAX);
    let last = Instant::from_nanos(u64::MAX);
    for quiet in [forever, time(0)] {
        let line = Line::Serial {
            silence: time(0),
            quiet,
            turnaround: forever,
        };
        let config = with(serial(), |config| {
            config.line = line;
            config.answer_timeout = forever;
            config.pause = time(0);
        });
        let start = Instant::from_nanos(u64::MAX - 5);
        let mut host = Host::new(config);
        let request = host.send(start, READ);
        assert_eq!(host.0.next_deadline(), Some(last));
        assert_eq!(host.receive(start, &adu(1, &value(5))), Some(request));
        host.assert_done(&[(request, Ok(()))]);
        host.send_with(start, &Request::new(0, WRITE));
        host.events();
        let next = host.submit(start, READ);
        assert_eq!(
            (host.events(), host.0.next_deadline()),
            (vec![], Some(last))
        );
        host.0.on_deadline(last);
        host.take_send(next);
    }
}
