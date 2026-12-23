//! The client for Modbus/TCP, with or without TLS.
//!
//! Several requests can be on their way. Each has a transaction number, and an answer goes
//! to the request with its number, in any order. All requests that get no answer have number
//! 0, and no other request has it. Those are broadcasts, and FC 0x08 with sub-function 0x0004.
//!
//! What a fault does to the connection:
//!
//! | What happened | The connection |
//! |---|---|
//! | An answer with a number that no request has: late, a second one, or to a broadcast | Goes on |
//! | An answer that does not fit the request with its number | Goes on, or closes if strict |
//! | No answer in time | Goes on, or closes if strict |
//! | Sending fails, or takes too long | Closes |
//! | A header that cannot be right | Closes |

use core::cmp::Reverse;

use rusty_modbus_types::{MAX_TCP_ADU_SIZE, UNIT_ID_BROADCAST};

use super::place::{Place, Report, State};
use super::{
    Answer, AttemptEnd, CloseReason, Connection, Error, Reason, Received, Request, RequestId,
    Retries, SubmitError, UnknownAnswer, count,
};
use crate::mbap::{self, Found, Frame, find_frame};
use crate::time::{Duration, Instant};

/// How a [`TcpClient`] works.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Config {
    /// The most requests on their way at a time. A request counts from `submit` until the
    /// host has its result, also during the delay before it is sent again. 0 counts as 1, and
    /// a number above that of the places as that number.
    pub limit: usize,
    /// The time between the end of one request and the start of the next. It is used only if
    /// [`limit`](Self::limit) is 1.
    pub pause: Duration,
    /// How long a request may wait for its turn. If [`pause`](Self::pause) is used and is
    /// longer, that counts.
    pub turn_timeout: Duration,
    /// How long sending one frame may take.
    pub send_timeout: Duration,
    /// How long an answer may take, from the end of sending. A request can have its own time.
    pub answer_timeout: Duration,
    /// How often a request is sent again.
    pub retries: Retries,
    /// What unit 0 means.
    pub unit_zero: UnitZero,
    /// Whether the connection also closes when no answer comes in time, or one that does not
    /// fit the request.
    pub strict: bool,
}

impl Config {
    /// Uses all places, waits for `timeout` at each of the three limits, and sends nothing
    /// again.
    #[must_use]
    pub const fn new(timeout: Duration) -> Self {
        Self {
            limit: usize::MAX,
            pause: Duration::from_nanos(0),
            turn_timeout: timeout,
            send_timeout: timeout,
            answer_timeout: timeout,
            retries: Retries::OFF,
            unit_zero: UnitZero::Broadcast,
            strict: false,
        }
    }
}

/// What unit 0 means on Modbus/TCP.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum UnitZero {
    /// All units behind a gateway. No answer comes, so a request is done when it is sent.
    /// Only some functions can be broadcast.
    #[default]
    Broadcast,
    /// The device at the other end of the connection, which answers (messaging guide V1.0b,
    /// §4.4.1.2).
    Device,
}

/// What the host has to do next.
#[derive(Debug)]
#[must_use = "an action is handed out only once"]
pub enum Action<'a> {
    /// Send this frame, and call [`TcpClient::on_sent`] or [`TcpClient::on_send_failed`]
    /// afterwards. No other frame comes before that.
    Send(Outgoing<'a>),
    /// An attempt has ended. The request may be sent again.
    AttemptEnded {
        /// The transaction number of the attempt. It is 0 if no answer is due.
        transaction_id: u16,
        /// How the attempt went.
        end: AttemptEnd,
    },
    /// A request is done. This comes once for each request.
    Done {
        /// The request.
        request: RequestId,
        /// Nothing if it was answered, or sent if no answer is due. The call that took the
        /// bytes has returned the answer.
        result: Result<(), Error>,
    },
    /// Drop the connection. Do not shut it down in order, because that could still send the
    /// rest of a frame. The client takes no more requests.
    Close(CloseReason),
    /// Nothing, until the next call or [`TcpClient::next_deadline`].
    Idle,
}

/// A frame to send. It borrows from the client.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Outgoing<'a> {
    /// The request that the frame is for.
    pub request: RequestId,
    /// The number of this attempt. It is 0 if no answer is due.
    pub transaction_id: u16,
    /// The unit that the request is for.
    pub unit_id: u8,
    /// The function code and its data.
    pub pdu: &'a [u8],
}

impl Outgoing<'_> {
    /// Writes the frame to the start of `output`, and returns it.
    ///
    /// Send it in one write if you can. Some devices expect a whole frame in one TCP segment.
    pub fn write_to<'b>(&self, output: &'b mut [u8; MAX_TCP_ADU_SIZE]) -> &'b [u8] {
        // `submit` has checked the size of the PDU, and every frame fits.
        let len = mbap::encode(self.transaction_id, self.unit_id, self.pdu, output);
        output.get(..len.unwrap_or(0)).unwrap_or_default()
    }
}

/// Counts since the host last took them. Each stops at [`u32::MAX`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Counters {
    /// Answers with a number that no request has. They came late, or twice, or somebody
    /// answered a broadcast.
    pub unknown_answers: u32,
}

/// The frame that is being sent. Its request can be answered before the host reports the end
/// of sending.
#[derive(Debug, Clone, Copy)]
struct Sending {
    deadline: Instant,
    place: usize,
}

/// A Modbus/TCP client with places for `N` requests.
///
/// ```
/// use rusty_modbus_core::client::tcp::{Action, Config, TcpClient};
/// use rusty_modbus_core::client::Request;
/// use rusty_modbus_core::time::{Duration, Instant};
///
/// let ms = |ms: u64| Instant::from_nanos(ms * 1_000_000);
/// let mut client = TcpClient::<4>::new(Config::new(Duration::from_nanos(1_000_000_000)));
///
/// // Read one register at address 7 of unit 1.
/// let request = client.submit(ms(0), &Request::new(1, &[0x03, 0, 7, 0, 1])).unwrap();
/// let Action::Send(frame) = client.poll_action() else { panic!() };
/// let mut output = [0; 260];
/// assert_eq!(frame.write_to(&mut output), [0, 1, 0, 0, 0, 6, 1, 0x03, 0, 7, 0, 1]);
/// client.on_sent(ms(1));
/// assert_eq!(client.next_deadline(), Some(ms(1_001)));
///
/// let input = [0, 1, 0, 0, 0, 5, 1, 0x03, 2, 0x12, 0x34];
/// let received = client.on_bytes(ms(9), &input);
/// assert_eq!(received.used, input.len());
/// let answer = received.answer.unwrap();
/// assert_eq!((answer.request, answer.pdu), (request, &[0x03, 2, 0x12, 0x34][..]));
///
/// assert!(matches!(client.poll_action(), Action::AttemptEnded { transaction_id: 1, .. }));
/// assert!(matches!(client.poll_action(), Action::Done { result: Ok(()), .. }));
/// assert!(matches!(client.poll_action(), Action::Idle));
/// ```
#[derive(Debug)]
pub struct TcpClient<const N: usize> {
    config: Config,
    connection: Connection,
    now: Instant,
    places: [Place; N],
    sending: Option<Sending>,
    /// The turn of the next request does not come before this.
    not_before: Instant,
    last_transaction_id: u16,
    next_serial: u32,
    counters: Counters,
}

impl<const N: usize> TcpClient<N> {
    /// A client for a connection that is open.
    ///
    /// `N` has to be from 1 to 65,534. Any other number does not compile.
    #[must_use]
    pub const fn new(config: Config) -> Self {
        const { assert!(N >= 1 && N < u16::MAX as usize) };
        Self {
            config,
            connection: Connection::Open,
            now: Instant::from_nanos(0),
            places: [const { Place::new() }; N],
            sending: None,
            not_before: Instant::from_nanos(0),
            last_transaction_id: 0,
            next_serial: 0,
            counters: Counters { unknown_answers: 0 },
        }
    }

    /// Whether the client takes requests. If not, the connection has ended or has to be
    /// closed.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.connection == Connection::Open
    }

    /// Whether [`submit`](Self::submit) would take a request now, if the request itself is
    /// good. A request that its caller gave up during sending keeps its place until the frame
    /// has left.
    #[must_use]
    pub fn has_place(&self) -> bool {
        self.is_open() && self.free_place().is_some()
    }

    /// Takes the counts and sets them to zero.
    #[must_use]
    pub fn take_counters(&mut self) -> Counters {
        core::mem::take(&mut self.counters)
    }

    /// Takes a request, and copies its PDU. Requests go out in the order in which they come.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError`] if the request cannot be sent, if the client is closed, or if
    /// there is no place for it. The host then keeps it.
    pub fn submit(
        &mut self,
        now: Instant,
        request: &Request<'_>,
    ) -> Result<RequestId, SubmitError> {
        let is_broadcast =
            request.unit_id == UNIT_ID_BROADCAST && self.config.unit_zero == UnitZero::Broadcast;
        let repeats = request.check(is_broadcast)?;
        if !self.is_open() {
            return Err(SubmitError::Closed);
        }

        let free = self.free_place();
        let (index, place) = free
            .and_then(|free| (0..).zip(&mut self.places).nth(free))
            .ok_or(SubmitError::Full)?;

        self.now = self.now.max(now);
        let serial = self.next_serial;
        self.next_serial = serial.wrapping_add(1);
        place.submit(
            serial,
            self.now,
            request,
            repeats,
            !is_broadcast && !request.pending().is_force_listen_only(),
            self.config.answer_timeout,
        );
        Ok(place.id(index))
    }

    /// The caller of this request has given up.
    ///
    /// The result is [`Reason::Cancelled`], unless there is one already. A frame that is
    /// being sent goes out to its end. An answer that still comes is dropped.
    pub fn cancel(&mut self, now: Instant, request: RequestId) {
        self.now = self.now.max(now);
        let place = self.places.get_mut(request.place());
        let Some(place) = place.filter(|place| place.serial() == request.serial) else {
            return;
        };
        let was_sent = place.state() == State::Sent;
        place.give_up(self.now);
        if was_sent {
            self.pause();
        }
    }

    /// The last byte of the frame has left.
    pub fn on_sent(&mut self, now: Instant) {
        self.now = self.now.max(now);
        let Some(sending) = self.sending.take() else {
            return;
        };
        self.not_before = self.now;
        let place = self.places.get_mut(sending.place);
        if let Some(place) = place {
            place.sending_ended(self.now);
            if place.state() == State::Sent {
                return;
            }
        }
        self.pause();
    }

    /// The frame was not sent, or only in part. This closes the connection.
    pub fn on_send_failed(&mut self, now: Instant) {
        self.now = self.now.max(now);
        self.stop_sending(Reason::SendFailed);
    }

    /// The connection has ended. First pass in the bytes that came before that.
    pub fn on_closed(&mut self, now: Instant) {
        self.now = self.now.max(now);
        self.close(CloseReason::Ended);
        self.connection = Connection::Closed;
    }

    /// Takes the frame at the start of `input`, which is all that was received and not used
    /// yet.
    ///
    /// Remove [`Received::used`] bytes from the front, and call this again until it uses
    /// nothing more.
    pub fn on_bytes<'a>(&mut self, now: Instant, input: &'a [u8]) -> Received<'a> {
        self.now = self.now.max(now);
        if !self.is_open() {
            return Received::nothing(input.len());
        }
        match find_frame(input) {
            Ok(Found::Incomplete { .. }) => Received::nothing(0),
            Ok(Found::Frame(frame)) => {
                let answered = self.take_frame(&frame);
                Received {
                    used: frame.header.adu_length(),
                    answer: answered.ok().flatten().map(|request| Answer {
                        request,
                        start: frame.header.adu_length() - frame.pdu.len(),
                        pdu: frame.pdu,
                    }),
                    unknown: answered.err(),
                }
            }
            Err(error) => {
                self.close(CloseReason::Header(error));
                Received::nothing(input.len())
            }
        }
    }

    /// When to call [`on_deadline`](Self::on_deadline), if there is anything to wait for.
    ///
    /// Ask after `poll_action` has returned [`Action::Idle`]. After `on_deadline`, this is
    /// later than its `now`.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        let first = self.next_to_send();
        let places = self.places.iter().enumerate().filter_map(|(index, place)| {
            if let Some(since) = place.waits_since(self.config.retries) {
                let limit = since.saturating_add(self.turn_timeout());
                let turn = since.max(self.not_before);
                return if first == Some(index) {
                    None // It is sent at the next `poll_action`.
                } else if self.sending.is_none() && turn > self.now {
                    Some(turn.min(limit))
                } else {
                    Some(limit)
                };
            }
            place.answer_deadline()
        });
        places
            .chain(self.sending.map(|sending| sending.deadline))
            .min()
    }

    /// Ends what has reached its time limit at `now`.
    ///
    /// First pass in the bytes that you hold. An answer that is there counts, also if its
    /// time is over. If [`next_deadline`](Self::next_deadline) is after `now`, nothing ends.
    pub fn on_deadline(&mut self, now: Instant) {
        let now = self.now.max(now);
        self.now = now;

        if self.sending.is_some_and(|sending| sending.deadline <= now) {
            self.stop_sending(Reason::SendTimeout);
            return;
        }
        let mut unanswered = false;
        for place in &mut self.places {
            if place.answer_deadline().is_some_and(|end| end <= now) {
                place.end_or_repeat(now, Err(Reason::NoAnswer), self.config.retries);
                unanswered = true;
            }
        }
        if unanswered {
            self.pause();
            if self.config.strict {
                self.close(CloseReason::NoAnswer);
                return;
            }
        }

        // The first in line can still go out. The others have to wait for its end.
        let first = self.next_to_send();
        let turn_timeout = self.turn_timeout();
        for (index, place) in self.places.iter_mut().enumerate() {
            let since = place.waits_since(self.config.retries);
            if since.is_some_and(|since| since.saturating_add(turn_timeout) <= now)
                && first != Some(index)
            {
                place.end_unsent(Reason::NotSent);
            }
        }
    }

    /// The next thing for the host to do. Call this until it is [`Action::Idle`].
    ///
    /// A frame that this hands out counts as started at the `now` of the last call.
    pub fn poll_action(&mut self) -> Action<'_> {
        if let Connection::Closing(reason) = self.connection {
            self.connection = Connection::Closed;
            return Action::Close(reason);
        }
        for (index, place) in (0..).zip(&mut self.places) {
            match place.take_report(index) {
                None => {}
                Some(Report::AttemptEnded(end)) => {
                    let transaction_id = place.transaction_id;
                    return Action::AttemptEnded {
                        transaction_id,
                        end,
                    };
                }
                Some(Report::Done(request, result)) => return Action::Done { request, result },
            }
        }

        let Some(index) = self.next_to_send() else {
            return Action::Idle;
        };
        let next_id = self.next_transaction_id();
        let Some((id, place)) = (0..).zip(&mut self.places).nth(index) else {
            return Action::Idle;
        };
        let transaction_id = if place.expects_answer() {
            self.last_transaction_id = next_id;
            next_id
        } else {
            0
        };
        self.sending = Some(Sending {
            deadline: self.now.saturating_add(self.config.send_timeout),
            place: index,
        });
        place.start(self.now);
        place.transaction_id = transaction_id;
        Action::Send(Outgoing {
            request: place.id(id),
            transaction_id,
            unit_id: place.unit_id(),
            pdu: place.pdu(),
        })
    }

    /// The first free place, if the limit allows another request.
    fn free_place(&self) -> Option<usize> {
        let taken = self.places.iter().filter(|place| !place.is_free()).count();
        let free = self.places.iter().position(Place::is_free);
        free.filter(|_| taken < self.config.limit.max(1))
    }

    /// Gives a frame to its request. Returns the request if this is its answer, and an error
    /// if there is no request with its number.
    fn take_frame(&mut self, frame: &Frame<'_>) -> Result<Option<RequestId>, UnknownAnswer> {
        let transaction_id = frame.header.transaction_id.get();
        // An answer can come before the host reports the end of sending.
        let Some((id, place)) = (0..)
            .zip(&mut self.places)
            .filter(|(_, place)| {
                matches!(place.state(), State::Sending | State::Sent) && place.expects_answer()
            })
            .find(|(_, place)| place.transaction_id == transaction_id)
        else {
            count(&mut self.counters.unknown_answers);
            return Err(UnknownAnswer {
                transaction_id,
                unit_id: frame.header.unit_id,
            });
        };

        let (expected, actual) = (place.unit_id(), frame.header.unit_id);
        let result = if expected == actual {
            place.judge(frame.pdu)
        } else {
            Err(Reason::WrongUnit { expected, actual })
        };

        let does_not_fit = matches!(
            result,
            Err(Reason::WrongUnit { .. } | Reason::WrongAnswer(_))
        );
        place.end_or_repeat(self.now, result, self.config.retries);
        let request = place.id(id);
        self.pause();
        if does_not_fit && self.config.strict {
            self.close(CloseReason::WrongAnswer);
        }
        Ok(result.is_ok().then_some(request))
    }

    /// The request whose turn it is now, if it came in time. The oldest is first.
    fn next_to_send(&self) -> Option<usize> {
        if !self.is_open() || self.sending.is_some() || self.not_before > self.now {
            return None;
        }
        let waiting = self.places.iter().enumerate().filter_map(|(index, place)| {
            let since = place.waits_since(self.config.retries)?;
            let limit = since.saturating_add(self.turn_timeout());
            let age = self.next_serial.wrapping_sub(place.serial());
            (since <= self.now && self.not_before <= limit).then_some((since, Reverse(age), index))
        });
        waiting.min().map(|(_, _, index)| index)
    }

    /// The number after the last one that is not in use. It is never 0, which is for requests
    /// that get no answer.
    fn next_transaction_id(&self) -> u16 {
        let mut id = self.last_transaction_id;
        loop {
            id = id.checked_add(1).unwrap_or(1);
            // There are fewer places than numbers, so one is free.
            let is_used =
                |place: &Place| place.state() == State::Sent && place.transaction_id == id;
            if !self.places.iter().any(is_used) {
                return id;
            }
        }
    }

    fn is_one_at_a_time(&self) -> bool {
        self.config.limit.min(N) <= 1
    }

    fn turn_timeout(&self) -> Duration {
        if self.is_one_at_a_time() {
            self.config.turn_timeout.max(self.config.pause)
        } else {
            self.config.turn_timeout
        }
    }

    /// Starts the pause after a request.
    fn pause(&mut self) {
        if self.is_one_at_a_time() {
            self.not_before = self.now.saturating_add(self.config.pause);
        }
    }

    /// Ends the sending of a frame that may have left in part.
    fn stop_sending(&mut self, reason: Reason) {
        let Some(sending) = self.sending.take() else {
            return;
        };
        let place = self.places.get_mut(sending.place);
        if let Some(place) = place.filter(|place| place.state() == State::Sending) {
            place.end_attempt(self.now, Err(reason));
        }
        self.close(CloseReason::SendingStopped);
    }

    /// Ends all requests, and lets the host close the connection. Nothing is sent again.
    fn close(&mut self, reason: CloseReason) {
        if !self.is_open() {
            return;
        }
        self.connection = Connection::Closing(reason);
        self.sending = None;
        for place in &mut self.places {
            place.close(self.now, reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Instant = Instant::from_nanos(0);

    fn client() -> TcpClient<2> {
        TcpClient::new(Config::new(Duration::from_nanos(9)))
    }

    #[test]
    fn only_the_whole_name_of_a_request_ends_it() {
        let mut client = client();
        let request = client.submit(NOW, &Request::new(1, &[0x07])).unwrap();
        assert!(matches!(client.poll_action(), Action::Send(_)));
        for bit in 0..u32::BITS {
            let serial = request.serial ^ (1 << bit);
            client.cancel(NOW, RequestId { serial, ..request });
        }
        for bit in 0..u16::BITS {
            let place = request.place ^ (1 << bit);
            client.cancel(NOW, RequestId { place, ..request });
        }
        assert!(matches!(client.poll_action(), Action::Idle));
        client.cancel(NOW, request);
        assert!(matches!(client.poll_action(), Action::AttemptEnded { .. }));
    }

    #[test]
    fn the_counter_stops_at_its_maximum() {
        let mut client = client();
        client.counters.unknown_answers = u32::MAX;
        let received = client.on_bytes(NOW, &[0, 1, 0, 0, 0, 3, 1, 0x07, 0x55]);
        assert_eq!(received.used, 9);
        assert_eq!(client.take_counters().unknown_answers, u32::MAX);
    }
}
