//! The place of one request, from `submit` until the host has its result.
//!
//! The rules for repeats, answers and results are here, once for both kinds of client. A
//! place knows nothing of the line or connection.

use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE};

use super::request::Repeats;
use super::{AttemptEnd, CloseReason, Error, Reason, Request, RequestId, Retries};
use crate::rtu::{LengthRule, PendingRequest};
use crate::time::{Duration, Instant};

/// Where the request in a place is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    /// There is none, or it is done. Its reports may still wait for the host.
    Free,
    /// It waits for its turn, first for the end of the delay if it is sent again.
    Waiting,
    /// Its frame is being sent.
    Sending,
    /// Its frame is being sent, but the caller gave up.
    GivenUp,
    /// It was sent, and an answer is due.
    Sent,
}

/// What the host still has to hear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Nothing, or not yet.
    Nothing,
    /// The result is that of the last attempt.
    AsAttempt,
    /// The caller gave up.
    Cancelled,
}

/// What a place tells the host.
pub(super) enum Report {
    AttemptEnded(AttemptEnd),
    Done(RequestId, Result<(), Error>),
}

/// One request with all that it needs to be sent again.
#[derive(Debug)]
pub(super) struct Place {
    state: State,
    /// Tells this request from others that had the place before.
    serial: u32,
    /// The transaction number of the last attempt. RTU has none.
    pub(super) transaction_id: u16,

    unit_id: u8,
    pdu: [u8; MAX_PDU_SIZE],
    pdu_len: u8,
    answer_length: Option<LengthRule>,
    /// The bits that the last byte of the answer to a read of bits must not set.
    unused_bits: u8,
    answer_timeout: Duration,
    expects_answer: bool,
    repeats: Repeats,

    /// How often sending began.
    attempts: u32,
    /// When sending began the last time, and when it ended, if it has.
    started: Instant,
    sent: Option<Instant>,
    /// When the last attempt ended or, before the first one, when the request came.
    ended: Instant,
    /// How the last attempt ended, or why there was none.
    result: Result<(), Reason>,
    /// The request may be sent again after `result`.
    repeatable: bool,
    /// The host has not heard yet that the attempt ended.
    attempt_ended: bool,
    outcome: Outcome,
}

impl Place {
    pub(super) const fn new() -> Self {
        let start = Instant::from_nanos(0);
        Self {
            state: State::Free,
            serial: 0,
            transaction_id: 0,
            unit_id: 0,
            pdu: [0; MAX_PDU_SIZE],
            pdu_len: 0,
            answer_length: None,
            unused_bits: 0,
            answer_timeout: Duration::from_nanos(0),
            expects_answer: false,
            repeats: Repeats::Never,
            attempts: 0,
            started: start,
            sent: None,
            ended: start,
            result: Ok(()),
            repeatable: false,
            attempt_ended: false,
            outcome: Outcome::Nothing,
        }
    }

    pub(super) const fn state(&self) -> State {
        self.state
    }

    /// Whether another request can have this place.
    pub(super) fn is_free(&self) -> bool {
        self.state == State::Free && !self.attempt_ended && self.outcome == Outcome::Nothing
    }

    /// Takes a request that was checked. Its PDU has at most 253 bytes.
    pub(super) fn submit(
        &mut self,
        serial: u32,
        now: Instant,
        request: &Request<'_>,
        repeats: Repeats,
        expects_answer: bool,
        answer_timeout: Duration,
    ) {
        let len = request.pdu.len();
        if let Some(pdu) = self.pdu.get_mut(..len) {
            pdu.copy_from_slice(request.pdu);
        }
        self.pdu_len = u8::try_from(len).unwrap_or(0);
        self.unit_id = request.unit_id;
        self.answer_length = request.answer_length;
        self.unused_bits = if request.accept_unused_bits {
            0
        } else {
            unused_bits(request.pdu)
        };
        self.answer_timeout = request.answer_timeout.unwrap_or(answer_timeout);
        self.expects_answer = expects_answer;
        self.repeats = repeats;
        self.serial = serial;
        self.attempts = 0;
        self.repeatable = false;
        self.ended = now;
        self.state = State::Waiting;
    }

    pub(super) const fn id(&self, place: u16) -> RequestId {
        RequestId {
            place,
            serial: self.serial,
        }
    }

    pub(super) const fn serial(&self) -> u32 {
        self.serial
    }

    pub(super) const fn unit_id(&self) -> u8 {
        self.unit_id
    }

    pub(super) fn pdu(&self) -> &[u8] {
        let (pdu, _) = self
            .pdu
            .split_at_checked(usize::from(self.pdu_len))
            .unwrap_or_default();
        pdu
    }

    /// The request, for the checks of its answer.
    pub(super) fn pending(&self) -> PendingRequest<'_> {
        let mut pending = PendingRequest::new(self.unit_id, self.pdu());
        pending.answer_length = self.answer_length;
        pending
    }

    pub(super) const fn expects_answer(&self) -> bool {
        self.expects_answer
    }

    /// The time that the answer may take, from the end of sending.
    pub(super) const fn answer_timeout(&self) -> Duration {
        self.answer_timeout
    }

    /// From when on the request waits for its turn, if it does.
    pub(super) fn waits_since(&self, retries: Retries) -> Option<Instant> {
        (self.state == State::Waiting).then(|| match self.attempts {
            0 => self.ended,
            _ => self.ended.saturating_add(retries.delay),
        })
    }

    /// When the time for the answer ends, if one is due.
    pub(super) fn answer_deadline(&self) -> Option<Instant> {
        match (self.state, self.sent) {
            (State::Sent, Some(sent)) => Some(sent.saturating_add(self.answer_timeout)),
            _ => None,
        }
    }

    /// Begins an attempt.
    pub(super) fn start(&mut self, now: Instant) {
        self.state = State::Sending;
        self.attempts = self.attempts.saturating_add(1);
        self.started = now;
        self.sent = None;
    }

    /// Notes the end of sending. Without an answer to wait for, the request is done.
    pub(super) fn sending_ended(&mut self, now: Instant) {
        match self.state {
            State::Sending => {
                self.sent = Some(now);
                self.state = State::Sent;
                if !self.expects_answer {
                    self.end_attempt(now, Ok(()));
                }
            }
            State::GivenUp => self.state = State::Free,
            State::Free | State::Waiting | State::Sent => {}
        }
    }

    /// Ends the attempt and the request.
    pub(super) fn end_attempt(&mut self, now: Instant, result: Result<(), Reason>) {
        self.ended = now;
        self.result = result;
        self.repeatable = false;
        self.attempt_ended = true;
        self.state = State::Free;
        self.outcome = Outcome::AsAttempt;
    }

    /// Ends the attempt. The request waits for the next one, if it may be sent again.
    pub(super) fn end_or_repeat(
        &mut self,
        now: Instant,
        result: Result<(), Reason>,
        retries: Retries,
    ) {
        self.end_attempt(now, result);
        self.repeatable = result.is_err_and(|reason| self.repeats.allow(reason));
        if self.repeatable && self.attempts <= retries.max {
            self.state = State::Waiting;
            self.outcome = Outcome::Nothing;
        }
    }

    /// Ends a request that waits, for a reason that is no fault of an attempt. If there was
    /// an attempt, what went wrong then says more.
    pub(super) fn end_unsent(&mut self, reason: Reason) {
        if self.attempts == 0 {
            self.result = Err(reason);
        }
        self.state = State::Free;
        self.outcome = Outcome::AsAttempt;
    }

    /// The caller gives up. A request that is done stays as it is.
    pub(super) fn give_up(&mut self, now: Instant) {
        match self.state {
            State::Free | State::GivenUp => return,
            State::Waiting => self.state = State::Free,
            State::Sending | State::Sent => {
                let was = self.state;
                self.end_attempt(now, Err(Reason::Cancelled));
                if was == State::Sending {
                    self.state = State::GivenUp;
                }
            }
        }
        self.outcome = Outcome::Cancelled;
    }

    /// Ends the request because the connection is closed.
    pub(super) fn close(&mut self, now: Instant, reason: CloseReason) {
        match self.state {
            State::Free => {}
            State::Waiting => self.end_unsent(Reason::Closed(reason)),
            State::Sending | State::Sent => {
                self.end_attempt(now, Err(Reason::Closed(reason)));
            }
            State::GivenUp => self.state = State::Free,
        }
    }

    /// Tells what a frame from the right unit means for the request.
    pub(super) fn judge(&self, answer: &[u8]) -> Result<(), Reason> {
        let request = self.pending();
        request.check_answer(answer).map_err(Reason::WrongAnswer)?;
        match answer {
            [0x80..=0xFF, code, ..] => Err(Reason::Exception(ExceptionCode::from_raw(*code))),
            [0x01 | 0x02, .., last] => {
                let mask = self.unused_bits;
                if last & mask == 0 {
                    Ok(())
                } else {
                    Err(Reason::UnusedBits {
                        mask,
                        actual: *last,
                    })
                }
            }
            _ => Ok(()),
        }
    }

    /// Hands over what the host has not heard yet: first the end of an attempt, then the
    /// result.
    pub(super) fn take_report(&mut self, place: u16) -> Option<Report> {
        let request = self.id(place);
        if self.attempt_ended {
            self.attempt_ended = false;
            return Some(Report::AttemptEnded(AttemptEnd {
                request,
                attempt: self.attempts,
                started: self.started,
                sent: self.sent,
                ended: self.ended,
                result: self.result,
            }));
        }
        let result = match core::mem::replace(&mut self.outcome, Outcome::Nothing) {
            Outcome::Nothing => return None,
            Outcome::AsAttempt => self.result,
            Outcome::Cancelled => {
                self.repeatable = false;
                Err(Reason::Cancelled)
            }
        };
        let error = |reason| Error {
            reason,
            attempts: self.attempts,
            repeatable: self.repeatable,
        };
        Some(Report::Done(request, result.map_err(error)))
    }
}

/// The bits in the last byte of the answer that a read of bits does not ask for.
fn unused_bits(request: &[u8]) -> u8 {
    // The number of bits comes after an address. Its last three bits are enough here.
    match request.get(4).map(|low| low % 8) {
        None | Some(0) => 0,
        Some(used) => 0xFF << used,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_stop_at_their_maximum() {
        let now = Instant::from_nanos(0);
        let request = Request::new(1, &[0x07]);
        let mut place = Place::new();
        place.submit(
            0,
            now,
            &request,
            Repeats::AfterAnyLoss,
            true,
            Duration::from_nanos(9),
        );
        place.attempts = u32::MAX;
        place.start(now);
        let retries = Retries {
            max: 9,
            ..Retries::OFF
        };
        place.end_or_repeat(now, Err(Reason::NoAnswer), retries);
        let Some(Report::AttemptEnded(end)) = place.take_report(0) else {
            panic!();
        };
        assert_eq!(end.attempt, u32::MAX);
        let Some(Report::Done(_, Err(error))) = place.take_report(0) else {
            panic!();
        };
        assert_eq!(error.attempts, u32::MAX);
        assert!(error.sending_began());
    }
}
