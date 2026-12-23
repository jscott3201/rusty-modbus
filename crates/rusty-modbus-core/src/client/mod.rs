//! The client: it matches answers to requests, keeps the time limits, and decides what may
//! be sent again.
//!
//! There are two clients that do no I/O. [`tcp::TcpClient`] has up to `N` requests on their
//! way and finds the one for an answer by its transaction number. [`rtu::RtuClient`] has one,
//! on a serial line or over TCP. [ADR 0014][adr] has their rules.
//!
//! # What the host does
//!
//! - It reads the bytes and the clock, and tells the client about both. Each call takes
//!   `now`. A `now` earlier than the last one counts as the last one.
//! - After each call it runs `poll_action` until that returns `Idle`. An action can be a
//!   frame to send, the end of an attempt, the result of a request, or the end of the
//!   connection. It goes on until `Idle` after `Close` too, because results can still follow.
//! - It reports when the last byte of a frame has left, or that sending failed. If its caller
//!   can vanish while it writes, as with a future that is dropped, a guard has to call
//!   `on_send_failed`. Otherwise the client waits for the time limit of sending.
//! - It keeps what it receives in a buffer, and removes only the bytes that the client has
//!   used. The client on RTU knows how many the host still holds, so the host never clears
//!   that buffer itself.
//! - On RTU, no answer is taken while a frame is being sent. After `on_sent`, the host passes
//!   in again what it holds.
//! - At the time in `next_deadline`, it keeps to this order: it reports the end of sending, if
//!   the frame has left, then passes in the bytes that it holds, and then calls `on_deadline`.
//!
//! Every request that `submit` takes gets exactly one result, as the action `Done`. The
//! answer itself comes from the call that takes the bytes, and borrows from them, so nothing
//! is copied.
//!
//! No call can fail because the host makes it at a wrong time. One that does not fit changes
//! nothing.
//!
//! # Time limits
//!
//! 1. A request waits for its turn, from `submit` or from the end of the delay before it is
//!    sent again. If its turn does not come in time, it ends with [`Reason::NotSent`], or with
//!    the error of the attempt before if there was one. A request whose turn came in time is
//!    sent, also if the host looks later.
//! 2. Sending has a limit of its own. Past it, the frame counts as sent in part.
//! 3. The time for the answer starts when sending ends. Each request can have its own.
//!
//! A limit of [`u64::MAX`] nanoseconds never ends. Times do not wrap around: they stop at the
//! last moment that there is, 584 years after the start of the clock.
//!
//! [adr]: https://github.com/jscott3201/rusty-modbus/blob/main/docs/adr/0014-client-core.md

mod error;
mod place;
mod request;
pub mod rtu;
pub mod tcp;

pub use error::{CloseReason, Error, Reason, SubmitError};
pub use request::{Repeat, Request, Retries};

use crate::time::Instant;

/// Names a request that a client has taken.
///
/// Use it only with that client. A new one, such as after a reconnect, starts to count again,
/// and an old name can then be that of one of its requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId {
    place: u16,
    /// Counts all requests, and starts again after 2^32 of them.
    serial: u32,
}

impl RequestId {
    /// The place of the request, below the number of places of its client.
    ///
    /// No other request has it until the host has taken the result. The host can therefore
    /// keep what belongs to a request, such as the caller that waits, in an array.
    #[must_use]
    pub const fn place(self) -> usize {
        self.place as usize
    }
}

/// What a client did with the bytes that the host passed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "the client passes over used bytes only once, and an answer is lost if it is not taken"]
pub struct Received<'a> {
    /// The number of bytes to remove from the front of the input.
    pub used: usize,
    /// The answer to a request, if these bytes had one. The action `Done` for the request
    /// follows.
    pub answer: Option<Answer<'a>>,
    /// The Modbus/TCP frame that these bytes had, if no request on its way has its number. It
    /// was dropped and counted.
    pub unknown: Option<UnknownAnswer>,
}

impl Received<'_> {
    const fn nothing(used: usize) -> Self {
        Self {
            used,
            answer: None,
            unknown: None,
        }
    }
}

/// The answer to a request. It fits the request, and is no exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer<'a> {
    /// The request that it answers.
    pub request: RequestId,
    /// Where the PDU starts in the input.
    pub start: usize,
    /// The function code and its data. They borrow from the input.
    pub pdu: &'a [u8],
}

/// A Modbus/TCP frame with a transaction number that no request on its way has.
///
/// It is late, or a second answer. With number 0 and unit 0 it answers a broadcast, because
/// number 0 is only for requests that get no answer. A client that had the connection before
/// can have sent that broadcast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnknownAnswer {
    /// The number in the frame.
    pub transaction_id: u16,
    /// The unit in the frame.
    pub unit_id: u8,
}

/// How one attempt to send a request went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct AttemptEnd {
    /// The request.
    pub request: RequestId,
    /// The number of the attempt. The first is 1.
    pub attempt: u32,
    /// When the client handed out the frame.
    pub started: Instant,
    /// When its last byte had left. It is `None` if the attempt ended before that.
    pub sent: Option<Instant>,
    /// When the attempt ended.
    pub ended: Instant,
    /// Nothing if it was answered, or sent if no answer is due. Otherwise this says what went
    /// wrong. The request may be sent again after that.
    pub result: Result<(), Reason>,
}

/// Whether requests can still go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Connection {
    Open,
    /// The host has to close it, and does not know yet.
    Closing(CloseReason),
    Closed,
}

fn count(counter: &mut u32) {
    *counter = counter.saturating_add(1);
}
