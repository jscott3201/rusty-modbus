//! The client for RTU, on a serial line or over TCP.
//!
//! RTU has no request number. An answer that comes too late therefore looks like the answer
//! to the next request. So one request is on the line at a time, and after a fault nothing
//! goes out until an old answer can no longer come. A serial line waits until it has been
//! silent for the quiet time, and a TCP connection closes. [ADR 0012][adr] has these rules.
//!
//! | What happened | The request | Then, on serial | Then, over TCP |
//! |---|---|---|---|
//! | A good frame from another unit | Waits on | Go on | Go on |
//! | A good frame from the right unit that is no answer | Fails | Wait for quiet | Close |
//! | A wrong CRC, or no length can be found | Fails | Wait for quiet | Close |
//! | No answer in time | Fails | Wait for quiet | Close |
//! | Sending fails, or takes too long | Fails | Wait for quiet | Close |
//! | Bytes with no request pending | – | Wait for quiet | Close |
//!
//! Four limits remain. An answer that comes after the quiet time can still be taken for the
//! next one. So can an answer that reaches a new connection, or a port that was opened again.
//! So can the second copy from a device that answers twice, if the line was silent between the
//! two. And a port that returns the client's own bytes makes some writes look answered.
//!
//! # Two ways to pass in what was received
//!
//! - A host that gets bytes in groups calls [`RtuClient::on_bytes`]. The client finds the end
//!   of the answer by its length.
//! - Firmware that sees when each byte arrives uses the timed
//!   [`Assembler`](crate::rtu::assembler::Assembler). It passes in its frames with
//!   [`RtuClient::on_frame`], says with [`RtuClient::on_discarded`] that one was thrown away,
//!   and calls [`RtuClient::on_activity`] when bytes arrive.
//!
//! In firmware, an interrupt puts each byte with its time into a queue, and the main loop does
//! this:
//!
//! ```
//! use rusty_modbus_core::client::rtu::{Action, RtuClient};
//! use rusty_modbus_core::rtu::assembler::{Assembler, Outcome};
//! use rusty_modbus_core::time::Instant;
//!
//! /// Does all that is due at `now`, with the bytes that have come until then.
//! fn work(
//!     client: &mut RtuClient,
//!     assembler: &mut Assembler,
//!     queue: impl Iterator<Item = (Instant, u8)>,
//!     now: Instant,
//! ) {
//!     // If a frame has left, `client.on_sent` comes first.
//!     for (time, byte) in queue {
//!         pass_on(client, time, assembler.on_byte(time, byte));
//!         // A part of a frame keeps the next request back.
//!         client.on_activity(time);
//!     }
//!     if assembler.next_deadline().is_some_and(|end| end <= now) {
//!         pass_on(client, now, assembler.on_deadline(now));
//!     }
//!     client.on_deadline(now);
//!     loop {
//!         match client.poll_action() {
//!             Action::Send(frame) => { /* Start to send it. */ }
//!             Action::Idle => break,
//!             other => { /* Stop sending, or tell the caller its result. */ }
//!         }
//!     }
//!     // Sleep until a byte comes, until the frame has left, or until `next_deadline` of the
//!     // client or the assembler.
//! }
//!
//! fn pass_on(client: &mut RtuClient, time: Instant, outcome: Outcome<'_>) {
//!     match outcome {
//!         Outcome::Frame(frame) => {
//!             if let Some(request) = client.on_frame(time, &frame) { /* Read `frame.pdu`. */ }
//!         }
//!         Outcome::Discarded(reason) => client.on_discarded(time, reason),
//!         Outcome::Progress | Outcome::Recovered(_) => {}
//!     }
//! }
//! # use rusty_modbus_core::client::{Request, rtu::Config};
//! # use rusty_modbus_core::rtu::{CharacterBits, Timing};
//! # use rusty_modbus_core::time::Duration;
//! # let ms = |ms: u64| Instant::from_nanos(ms * 1_000_000);
//! # let timing = Timing::for_line(9_600.try_into().unwrap(), CharacterBits::Eleven);
//! # let mut assembler = Assembler::new(timing);
//! # let mut client = RtuClient::new(Config::serial(timing, Duration::from_nanos(1_000_000_000)));
//! # client.submit(ms(0), &Request::new(1, &[0x03, 0, 0, 0, 1])).unwrap();
//! # assert!(matches!(client.poll_action(), Action::Send(_)));
//! # client.on_sent(ms(9));
//! # let answer = [1, 0x03, 2, 0, 5, 0x78, 0x47];
//! # let mut queue = (20..).map(ms).zip(answer);
//! # // Too early for the end of the frame. The request is not done.
//! # work(&mut client, &mut assembler, queue.by_ref(), ms(27));
//! # client.submit(ms(27), &Request::new(1, &[0x07])).unwrap_err();
//! # work(&mut client, &mut assembler, queue, ms(40));
//! # client.submit(ms(40), &Request::new(1, &[0x07])).unwrap();
//! # assert!(matches!(client.poll_action(), Action::Send(_)));
//! ```
//!
//! [adr]: https://github.com/jscott3201/rusty-modbus/blob/main/docs/adr/0012-protocol-cores-and-rtu-frame-end.md

use core::mem;

use rusty_modbus_types::{MAX_RTU_ADU_SIZE, UNIT_ID_BROADCAST, UNIT_ID_MAX_SLAVE};

use super::place::{Place, Report, State};
use super::{
    Answer, AttemptEnd, CloseReason, Connection, Error, Reason, Received, Request, RequestId,
    Retries, SubmitError, count,
};
use crate::rtu::assembler::DiscardReason;
use crate::rtu::{
    self, AduError, AnswerForm, Frame, LengthError, Timing, check_frame, form_length,
};
use crate::time::{Duration, Instant};

/// The quiet time of [`Config::serial`], 200 milliseconds.
pub const DEFAULT_QUIET: Duration = Duration::from_nanos(200_000_000);
/// The turnaround time of [`Config::serial`], 100 milliseconds.
pub const DEFAULT_TURNAROUND: Duration = Duration::from_nanos(100_000_000);

/// How an [`RtuClient`] works.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Config {
    /// What the frames go over, with the times of a serial line.
    pub line: Line,
    /// The time between the end of one request and the start of the next. The times of the
    /// line hold too.
    pub pause: Duration,
    /// How long sending one frame may take. It has to be enough for the longest frame at the
    /// speed of the line.
    pub send_timeout: Duration,
    /// How long an answer may take, from the end of sending. It has to be enough for the
    /// longest answer at the speed of the line and, with the timed assembler, for the silence
    /// after it. A request can have its own time.
    pub answer_timeout: Duration,
    /// How often a request is sent again. Over TCP, only exception 0x06 leaves a connection
    /// on which that can happen.
    pub retries: Retries,
}

/// What RTU frames go over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    /// A serial line.
    Serial {
        /// How long the line has to be silent before a request, t3.5.
        silence: Duration,
        /// How long the line has to be silent after a fault. It counts from the last byte, or
        /// from the end of the time for the answer that failed if that is later. It must be
        /// longer than the port takes to deliver bytes. If `silence` is longer, that counts.
        quiet: Duration,
        /// How long the next request waits after one that gets no answer.
        turnaround: Duration,
    },
    /// A TCP connection. It has no silence that could tell when an old answer can no longer
    /// come, so a fault closes it.
    OverTcp,
}

impl Config {
    /// For a serial line with these timers, [`DEFAULT_QUIET`] and [`DEFAULT_TURNAROUND`].
    /// Sending and answers may take `timeout` each, and nothing is sent again.
    #[must_use]
    pub const fn serial(timing: Timing, timeout: Duration) -> Self {
        Self::new(
            Line::Serial {
                silence: timing.t3_5(),
                quiet: DEFAULT_QUIET,
                turnaround: DEFAULT_TURNAROUND,
            },
            timeout,
        )
    }

    /// For RTU over TCP. Sending and answers may take `timeout` each, and nothing is sent
    /// again.
    #[must_use]
    pub const fn over_tcp(timeout: Duration) -> Self {
        Self::new(Line::OverTcp, timeout)
    }

    const fn new(line: Line, timeout: Duration) -> Self {
        Self {
            line,
            pause: Duration::from_nanos(0),
            send_timeout: timeout,
            answer_timeout: timeout,
            retries: Retries::OFF,
        }
    }
}

/// What the host has to do next.
#[derive(Debug)]
#[must_use = "an action is handed out only once"]
pub enum Action<'a> {
    /// Send this frame, and call [`RtuClient::on_sent`] or [`RtuClient::on_send_failed`]
    /// afterwards. No other frame comes before that.
    Send(Outgoing<'a>),
    /// Sending took too long, on a serial line. Stop it, and do not report it. The rest of
    /// the frame must not go out later.
    StopSending,
    /// An attempt has ended. The request may be sent again.
    AttemptEnded(AttemptEnd),
    /// The request is done. This comes once for each request.
    Done {
        /// The request.
        request: RequestId,
        /// Nothing if it was answered, or sent if no answer is due. The call that took the
        /// bytes has returned the answer.
        result: Result<(), Error>,
    },
    /// Drop the connection, on RTU over TCP. The client takes no more requests.
    Close(CloseReason),
    /// Nothing, until the next call or [`RtuClient::next_deadline`].
    Idle,
}

/// A frame to send. It borrows from the client.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Outgoing<'a> {
    /// The request that the frame is for.
    pub request: RequestId,
    /// The unit that the request is for.
    pub unit_id: u8,
    /// The function code and its data.
    pub pdu: &'a [u8],
}

impl Outgoing<'_> {
    /// Writes the frame to the start of `output`, CRC included, and returns it.
    pub fn write_to<'b>(&self, output: &'b mut [u8; MAX_RTU_ADU_SIZE]) -> &'b [u8] {
        // `submit` has checked the size of the PDU, and every frame fits.
        let len = rtu::encode(self.unit_id, self.pdu, output);
        output.get(..len.unwrap_or(0)).unwrap_or_default()
    }
}

/// Counts since the host last took them. Each stops at [`u32::MAX`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Counters {
    /// Good frames from another unit than the one that was asked.
    pub other_units: u32,
    /// Times that something was received with no request pending.
    pub unasked: u32,
    /// Answers to a request that its caller had given up.
    pub unwanted_answers: u32,
}

/// What the line is used for. A request that its caller gave up leaves its place, but not
/// the line.
#[derive(Debug, Clone, Copy)]
enum Phase {
    /// Nothing. All that arrives is dropped.
    Free,
    /// A request is being sent.
    Sending { deadline: Instant },
    /// A request was sent, and its answer can come until the deadline. If the place does not
    /// hold a request that was sent, the caller has given it up.
    Answer { form: AnswerForm, deadline: Instant },
}

/// An RTU client with one request at a time.
///
/// ```
/// use core::num::NonZeroU32;
///
/// use rusty_modbus_core::client::rtu::{Action, Config, RtuClient};
/// use rusty_modbus_core::client::Request;
/// use rusty_modbus_core::rtu::{CharacterBits, Timing};
/// use rusty_modbus_core::time::{Duration, Instant};
///
/// let ms = |ms: u64| Instant::from_nanos(ms * 1_000_000);
/// let timing = Timing::for_line(NonZeroU32::new(19_200).unwrap(), CharacterBits::Eleven);
/// let mut client = RtuClient::new(Config::serial(timing, Duration::from_nanos(1_000_000_000)));
///
/// // Read ten registers of unit 1.
/// client.submit(ms(0), &Request::new(1, &[0x03, 0, 0, 0, 10])).unwrap();
/// let Action::Send(frame) = client.poll_action() else { panic!() };
/// let mut output = [0; 256];
/// assert_eq!(frame.write_to(&mut output), [1, 0x03, 0, 0, 0, 10, 0xC5, 0xCD]);
/// client.on_sent(ms(5));
///
/// // No answer comes. The next request may go out after the time for it and the quiet time.
/// assert_eq!(client.next_deadline(), Some(ms(1_005)));
/// client.on_deadline(ms(1_005));
/// assert!(matches!(client.poll_action(), Action::AttemptEnded(_)));
/// assert!(matches!(client.poll_action(), Action::Done { result: Err(_), .. }));
/// client.submit(ms(1_005), &Request::new(1, &[0x07])).unwrap();
/// assert!(matches!(client.poll_action(), Action::Idle));
/// assert_eq!(client.next_deadline(), Some(ms(1_205)));
/// ```
#[derive(Debug)]
pub struct RtuClient {
    config: Config,
    connection: Connection,
    now: Instant,
    place: Place,
    phase: Phase,
    /// When the last byte came or left.
    last_byte: Option<Instant>,
    /// How long the line has to be silent after that before the next request.
    gap: Duration,
    /// The next request does not go out before this.
    not_before: Instant,
    /// How many bytes the host still holds since the last call.
    held: usize,
    /// How many of those came before the request on the line, and are no part of its answer.
    stale: usize,
    /// The host has to stop sending, and does not know yet.
    must_stop: bool,
    next_serial: u32,
    counters: Counters,
}

impl RtuClient {
    /// A client for a line that is open and silent.
    #[must_use]
    pub const fn new(config: Config) -> Self {
        Self {
            config,
            connection: Connection::Open,
            now: Instant::from_nanos(0),
            place: Place::new(),
            phase: Phase::Free,
            last_byte: None,
            gap: Duration::from_nanos(0),
            not_before: Instant::from_nanos(0),
            held: 0,
            stale: 0,
            must_stop: false,
            next_serial: 0,
            counters: Counters {
                other_units: 0,
                unasked: 0,
                unwanted_answers: 0,
            },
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
        self.is_open() && self.place.is_free()
    }

    /// Takes the counts and sets them to zero.
    #[must_use]
    pub fn take_counters(&mut self) -> Counters {
        mem::take(&mut self.counters)
    }

    /// Takes a request, and copies its PDU.
    ///
    /// It waits for the line no longer than its time for the answer and the quiet time
    /// together. If the turnaround time or the pause is longer, that counts.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError`] if the request cannot be sent, if the client is closed, or if
    /// it still has another one. The host then keeps it.
    pub fn submit(
        &mut self,
        now: Instant,
        request: &Request<'_>,
    ) -> Result<RequestId, SubmitError> {
        let repeats = request.check(request.unit_id == UNIT_ID_BROADCAST)?;
        if matches!(self.config.line, Line::Serial { .. }) && request.unit_id > UNIT_ID_MAX_SLAVE {
            return Err(SubmitError::UnitId(request.unit_id));
        }
        let pending = request.pending();
        pending
            .check_answer_length()
            .map_err(SubmitError::AnswerLength)?;
        if !self.is_open() {
            return Err(SubmitError::Closed);
        }
        if !self.place.is_free() {
            return Err(SubmitError::Full);
        }

        self.now = self.now.max(now);
        let serial = self.next_serial;
        self.next_serial = serial.wrapping_add(1);
        self.place.submit(
            serial,
            self.now,
            request,
            repeats,
            pending.expects_answer(),
            self.config.answer_timeout,
        );
        Ok(self.place.id(0))
    }

    /// The caller of this request has given up.
    ///
    /// The result is [`Reason::Cancelled`], unless there is one already. A frame that is
    /// being sent goes out to its end. The client then takes another request, but the line
    /// stays taken until the answer has come or the time for it has ended. Over TCP, a
    /// request before that closes the connection.
    pub fn cancel(&mut self, now: Instant, request: RequestId) {
        self.now = self.now.max(now);
        if request.place == 0 && self.place.serial() == request.serial {
            self.place.give_up(self.now);
        }
    }

    /// The last byte of the frame has left.
    pub fn on_sent(&mut self, now: Instant) {
        self.now = self.now.max(now);
        if !matches!(self.phase, Phase::Sending { .. }) {
            return;
        }
        self.last_byte = Some(self.now);
        let form = AnswerForm::new(&self.place.pending());
        if let Some(form) = form.filter(|_| self.place.expects_answer()) {
            let deadline = self.now.saturating_add(self.place.answer_timeout());
            self.phase = Phase::Answer { form, deadline };
        } else {
            self.phase = Phase::Free;
            self.wait_at_least(self.turnaround());
            self.wait_at_least(self.config.pause);
        }
        self.place.sending_ended(self.now);
    }

    /// The frame was not sent, or only in part.
    ///
    /// Call this when no more of its bytes can leave. The next request can go out after the
    /// quiet time, and bytes that still wait in the port would then damage it.
    pub fn on_send_failed(&mut self, now: Instant) {
        self.now = self.now.max(now);
        self.stop_sending(Reason::SendFailed);
    }

    /// The connection has ended, or the port is gone. First pass in the bytes that came
    /// before that.
    pub fn on_closed(&mut self, now: Instant) {
        self.now = self.now.max(now);
        self.close(CloseReason::Ended);
        self.connection = Connection::Closed;
    }

    /// Takes the frame at the start of `input`, which is all that was received and not used
    /// yet.
    ///
    /// Remove [`Received::used`] bytes from the front and no others, and call this again until
    /// it uses nothing more. While a frame is being sent, only bytes from before it are used.
    /// Pass the others in again after that.
    ///
    /// The time of the last byte is that of the first call that has it.
    pub fn on_bytes<'a>(&mut self, now: Instant, input: &'a [u8]) -> Received<'a> {
        self.now = self.now.max(now);
        if !input.is_empty() && input.len() != self.held {
            self.last_byte = Some(self.now);
        }
        let received = self.take_bytes(input);
        self.held = input.len().saturating_sub(received.used);
        received
    }

    /// Takes a frame from the timed assembler. Returns the request if this is its answer.
    ///
    /// A frame that comes while one is being sent is dropped, so report the end of sending
    /// first.
    ///
    /// The assembler finds the end of a frame by silence. An answer that then has another length
    /// than [`Request::answer_length`] states fails as a wrong answer.
    pub fn on_frame(&mut self, now: Instant, frame: &Frame<'_>) -> Option<RequestId> {
        self.hear(now, self.silence());
        match self.phase {
            Phase::Answer { form, .. } => self.take_frame(frame, form),
            Phase::Free | Phase::Sending { .. } => None,
        }
    }

    /// The timed assembler threw away what it had received. This counts as a wrong CRC.
    pub fn on_discarded(&mut self, now: Instant, reason: DiscardReason) {
        let silent_for = match reason {
            DiscardReason::TooShort | DiscardReason::CrcMismatch => self.silence(),
            DiscardReason::InterCharacterGap | DiscardReason::Overlength => Duration::from_nanos(0),
        };
        self.hear(now, silent_for);
        self.fail_answer(Reason::Discarded(reason), CloseReason::BadFrame);
    }

    /// Bytes have arrived, and the timed assembler does not have the whole frame yet.
    ///
    /// Firmware calls this with the time of the last byte that it passed to the assembler,
    /// before it runs `poll_action`. Without it, a request could go out while a frame is
    /// arriving. If that byte is not later than the last one that the client knows of, such as
    /// that of a frame, nothing changes.
    pub fn on_activity(&mut self, now: Instant) {
        if self.last_byte < Some(now) {
            self.hear(now, Duration::from_nanos(0));
        }
    }

    /// When to call [`on_deadline`](Self::on_deadline), if there is anything to wait for.
    ///
    /// Ask after `poll_action` has returned [`Action::Idle`]. After `on_deadline`, this is
    /// later than its `now`.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        let line = match self.phase {
            Phase::Free => None,
            Phase::Sending { deadline } | Phase::Answer { deadline, .. } => Some(deadline),
        };
        let place = self.place.waits_since(self.config.retries);
        let place = place.and_then(|since| {
            let limit = since.saturating_add(self.turn_timeout());
            match self.free_at().map(|free| free.max(since)) {
                Some(turn) if turn <= limit => (turn > self.now).then_some(turn),
                _ => Some(limit),
            }
        });
        [line, place].into_iter().flatten().min()
    }

    /// Ends what has reached its time limit at `now`.
    ///
    /// First pass in the bytes that you hold. An answer that is there counts, also if its
    /// time is over. If [`next_deadline`](Self::next_deadline) is after `now`, nothing ends.
    pub fn on_deadline(&mut self, now: Instant) {
        let now = self.now.max(now);
        self.now = now;

        match self.phase {
            Phase::Sending { deadline } if deadline <= now => {
                self.stop_sending(Reason::SendTimeout);
                self.must_stop = self.is_open();
            }
            Phase::Answer { deadline, .. } if deadline <= now => {
                self.fail_answer(Reason::NoAnswer, CloseReason::NoAnswer);
            }
            _ => {}
        }
        if let Some(since) = self.place.waits_since(self.config.retries) {
            let limit = since.saturating_add(self.turn_timeout());
            let is_in_time = self.free_at().is_some_and(|free| free <= limit);
            if limit <= now && !is_in_time {
                self.place.end_unsent(Reason::NotSent);
            }
        }
    }

    /// The next thing for the host to do. Call this until it is [`Action::Idle`].
    ///
    /// First pass in the bytes that you hold, because they are no part of the answer to a
    /// request that goes out now. A frame that this hands out counts as started at the `now`
    /// of the last call.
    pub fn poll_action(&mut self) -> Action<'_> {
        let waits_since = self.place.waits_since(self.config.retries);
        let waits_since = waits_since.filter(|since| *since <= self.now);
        if waits_since.is_some()
            && self.config.line == Line::OverTcp
            && matches!(self.phase, Phase::Answer { .. })
        {
            self.close(CloseReason::AnswerOutstanding);
        }

        if mem::take(&mut self.must_stop) {
            return Action::StopSending;
        }
        if let Connection::Closing(reason) = self.connection {
            self.connection = Connection::Closed;
            return Action::Close(reason);
        }
        match self.place.take_report(0) {
            Some(Report::AttemptEnded(end)) => return Action::AttemptEnded(end),
            Some(Report::Done(request, result)) => return Action::Done { request, result },
            None => {}
        }

        let (Some(since), Some(free)) = (waits_since, self.free_at()) else {
            return Action::Idle;
        };
        if free > self.now || free > since.saturating_add(self.turn_timeout()) {
            return Action::Idle;
        }
        self.phase = Phase::Sending {
            deadline: self.now.saturating_add(self.config.send_timeout),
        };
        self.gap = Duration::from_nanos(0);
        self.stale = self.held;
        self.place.start(self.now);
        Action::Send(Outgoing {
            request: self.place.id(0),
            unit_id: self.place.unit_id(),
            pdu: self.place.pdu(),
        })
    }

    fn take_bytes<'a>(&mut self, input: &'a [u8]) -> Received<'a> {
        let form = match self.phase {
            Phase::Free => {
                if !input.is_empty() {
                    self.drop_unasked();
                }
                return Received::nothing(input.len());
            }
            Phase::Sending { .. } => None,
            Phase::Answer { form, .. } => Some(form),
        };
        let stale = mem::take(&mut self.stale).min(input.len());
        let Some(form) = form.filter(|_| stale == 0) else {
            return Received::nothing(stale);
        };

        let adu = match form_length(input, Some(form)) {
            Ok(size) => size.and_then(|size| input.get(..size)),
            Err(error) => {
                self.fail_answer(Reason::NoLength(error), CloseReason::BadFrame);
                return Received::nothing(input.len());
            }
        };
        let Some(adu) = adu else {
            return Received::nothing(0);
        };
        let frame = match check_frame(adu) {
            Ok(frame) => frame,
            Err(error) => {
                self.fail_answer(wrong_frame(error), CloseReason::BadFrame);
                return Received::nothing(input.len());
            }
        };
        let request = self.take_frame(&frame, form);
        if matches!(self.phase, Phase::Answer { .. }) {
            // It came from another unit.
            return Received::nothing(adu.len());
        }
        if input.len() > adu.len() {
            // The line is free now, and nothing has asked for the rest.
            self.drop_unasked();
        }
        Received {
            used: input.len(),
            answer: request.map(|request| Answer {
                request,
                start: 1,
                pdu: frame.pdu,
            }),
            unknown: None,
        }
    }

    /// Notes that the last byte came this long before `now`.
    fn hear(&mut self, now: Instant, silent_for: Duration) {
        self.now = self.now.max(now);
        let last_byte = self.now.as_nanos().saturating_sub(silent_for.as_nanos());
        self.last_byte = self.last_byte.max(Some(Instant::from_nanos(last_byte)));
        if matches!(self.phase, Phase::Free) {
            self.drop_unasked();
        }
    }

    /// Takes a good frame while an answer is due. Returns the request if this is its answer.
    fn take_frame(&mut self, frame: &Frame<'_>, form: AnswerForm) -> Option<RequestId> {
        if frame.unit_id != form.unit_id {
            count(&mut self.counters.other_units);
            return None;
        }
        let is_wanted = self.place.state() == State::Sent;
        let result = if is_wanted {
            self.place.judge(frame.pdu)
        } else if form.is_answered_by(frame) {
            count(&mut self.counters.unwanted_answers);
            Ok(())
        } else {
            self.fail_answer(Reason::Cancelled, CloseReason::WrongAnswer);
            return None;
        };
        if let Err(reason @ Reason::WrongAnswer(_)) = result {
            self.fail_answer(reason, CloseReason::WrongAnswer);
            return None;
        }

        self.phase = Phase::Free;
        self.wait_at_least(self.config.pause);
        if !is_wanted {
            return None;
        }
        self.place
            .end_or_repeat(self.now, result, self.config.retries);
        result.is_ok().then(|| self.place.id(0))
    }

    /// Ends the wait for an answer with a fault. The real one can still come until its
    /// deadline.
    fn fail_answer(&mut self, reason: Reason, close_reason: CloseReason) {
        let Phase::Answer { deadline, .. } = self.phase else {
            return;
        };
        if self.place.state() == State::Sent {
            self.place
                .end_or_repeat(self.now, Err(reason), self.config.retries);
        }
        self.wait_at_least(self.config.pause);
        self.fault(Some(deadline), close_reason);
    }

    /// Ends the sending of a frame that may have left in part.
    fn stop_sending(&mut self, reason: Reason) {
        if !matches!(self.phase, Phase::Sending { .. }) {
            return;
        }
        if self.place.state() == State::Sending {
            self.place.end_attempt(self.now, Err(reason));
        } else {
            self.place.sending_ended(self.now);
        }
        // The device may have the whole request.
        let mut deadline = self.now;
        if self.place.expects_answer() {
            deadline = deadline.saturating_add(self.place.answer_timeout());
        } else {
            self.wait_at_least(self.turnaround());
        }
        self.wait_at_least(self.config.pause);
        self.fault(Some(deadline), CloseReason::SendingStopped);
    }

    /// Drops something that no request has asked for. A closed client just uses it up.
    fn drop_unasked(&mut self) {
        if self.is_open() {
            count(&mut self.counters.unasked);
            self.fault(None, CloseReason::UnaskedBytes);
        }
    }

    /// Frees the line after a fault. An answer that can come until `deadline` must not be
    /// taken for that of the next request.
    fn fault(&mut self, deadline: Option<Instant>, reason: CloseReason) {
        self.phase = Phase::Free;
        match self.config.line {
            Line::Serial { .. } => {
                self.gap = self.quiet();
                if let Some(deadline) = deadline {
                    self.not_before = self.not_before.max(deadline.saturating_add(self.gap));
                }
            }
            Line::OverTcp => self.close(reason),
        }
    }

    /// Ends the request, and lets the host close the connection.
    fn close(&mut self, reason: CloseReason) {
        if !self.is_open() {
            return;
        }
        self.connection = Connection::Closing(reason);
        self.phase = Phase::Free;
        self.place.close(self.now, reason);
    }

    /// Keeps the next request back for this time from now on.
    fn wait_at_least(&mut self, time: Duration) {
        self.not_before = self.not_before.max(self.now.saturating_add(time));
    }

    /// When the line is free for the next request, as far as is known now. `None` means that
    /// another one still has it.
    fn free_at(&self) -> Option<Instant> {
        if !matches!(self.phase, Phase::Free) {
            return None;
        }
        let gap = self.gap.max(self.silence());
        let silent_at = self.last_byte.map(|last| last.saturating_add(gap));
        silent_at.max(Some(self.not_before))
    }

    /// How long the request in the place may wait for the line.
    fn turn_timeout(&self) -> Duration {
        let answer_timeout = self.place.answer_timeout().as_nanos();
        let limit = answer_timeout.saturating_add(self.quiet().as_nanos());
        Duration::from_nanos(limit)
            .max(self.turnaround())
            .max(self.config.pause)
    }

    fn quiet(&self) -> Duration {
        match self.config.line {
            Line::Serial { silence, quiet, .. } => quiet.max(silence),
            Line::OverTcp => Duration::from_nanos(0),
        }
    }

    fn silence(&self) -> Duration {
        match self.config.line {
            Line::Serial { silence, .. } => silence,
            Line::OverTcp => Duration::from_nanos(0),
        }
    }

    fn turnaround(&self) -> Duration {
        match self.config.line {
            Line::Serial { turnaround, .. } => turnaround,
            Line::OverTcp => Duration::from_nanos(0),
        }
    }
}

/// What is wrong with a frame that has the length it should have.
fn wrong_frame(error: AduError) -> Reason {
    match error {
        AduError::CrcMismatch { expected, actual } => Reason::WrongCrc { expected, actual },
        // Not possible: `form_length` gives only sizes that a frame can have.
        AduError::TooShort { length } | AduError::TooLong { length } => {
            Reason::NoLength(LengthError::TooLong { length })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Instant = Instant::from_nanos(0);

    fn client() -> RtuClient {
        RtuClient::new(Config::over_tcp(Duration::from_nanos(9)))
    }

    /// Submits a request to unit 1 and sends it.
    fn send(client: &mut RtuClient) -> RequestId {
        let request = client.submit(NOW, &Request::new(1, &[0x07])).unwrap();
        assert!(matches!(client.poll_action(), Action::Send(_)));
        client.on_sent(NOW);
        request
    }

    #[test]
    fn only_the_whole_name_of_a_request_ends_it() {
        let mut client = client();
        let request = send(&mut client);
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
        assert!(matches!(client.poll_action(), Action::AttemptEnded(_)));
    }

    #[test]
    fn counters_stop_at_their_maximum() {
        let mut client = client();
        client.counters = Counters {
            other_units: u32::MAX,
            unasked: u32::MAX,
            unwanted_answers: u32::MAX,
        };
        let full = client.counters;
        let request = send(&mut client);
        client.cancel(NOW, request);
        for unit_id in [2, 1] {
            let pdu = &[0x07, 0x55];
            assert_eq!(client.on_frame(NOW, &Frame { unit_id, pdu }), None);
        }
        client.on_activity(Instant::from_nanos(1));
        assert!(!client.is_open());
        assert_eq!(client.take_counters(), full);
    }
}
