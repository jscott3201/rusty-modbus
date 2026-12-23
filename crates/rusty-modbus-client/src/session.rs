//! Whether a connection can be used again.

use rusty_modbus_core::client::{CloseReason, Reason};
use rusty_modbus_core::rtu::AnswerError;

/// A local verdict about whether this client's connection could be used again safely.
///
/// It is about what this client has seen. It is not a check of the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionReuseVerdict {
    /// The client has not been shut down.
    NotQuiescent,
    /// The client was shut down. Every request was done, and nothing was in doubt.
    ReuseEligible,
    /// The connection must not be used again. This is the first reason that was seen.
    Retire(SessionRetirementReason),
}

/// The first thing that made a connection unsafe to use again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionRetirementReason {
    /// The client was aborted.
    Aborted,
    /// The last handle to the client was dropped.
    FinalOwnerDropped,
    /// Requests were still on their way when the time for the shutdown ended.
    ShutdownDeadlineExceeded,
    /// The background task of the client failed.
    BackgroundTaskFailed,
    /// The caller of a request gave up after sending had begun. Its answer can still come.
    DispatchCancelled,
    /// No answer came in time, or sending took too long.
    RequestTimedOut,
    /// Sending failed.
    SendFailed,
    /// An answer came from another unit.
    UnexpectedResponseUnit,
    /// An answer had another function code.
    UnexpectedResponseFunction,
    /// An answer was damaged or could not be decoded.
    MalformedResponse,
    /// Something came that no request was waiting for. The answer to a broadcast of this
    /// client on Modbus/TCP does not count.
    UnknownOrDuplicateResponse,
    /// The peer closed the connection.
    ReaderDisconnected,
    /// Reading failed, or a header could not be right.
    ReaderTransportFailed,
    /// An answer did not have the size or the content that the request asks for.
    TypedResponseDataInvalid,
    /// The answer to a write did not repeat what was written.
    TypedResponseEchoMismatch,
}

impl SessionRetirementReason {
    /// What the end of an attempt says about the connection. After an exception, it is good.
    ///
    /// If the connection closed, the reason for that has the details.
    pub(crate) fn of_attempt(reason: Reason) -> Option<Self> {
        Some(match reason {
            Reason::Exception(_) | Reason::NotSent | Reason::Closed(_) => return None,
            Reason::SendFailed => Self::SendFailed,
            Reason::SendTimeout | Reason::NoAnswer => Self::RequestTimedOut,
            Reason::WrongUnit { .. } => Self::UnexpectedResponseUnit,
            Reason::WrongAnswer(AnswerError::Function { .. }) => Self::UnexpectedResponseFunction,
            Reason::WrongAnswer(AnswerError::Echo { .. }) => Self::TypedResponseEchoMismatch,
            Reason::WrongAnswer(AnswerError::Count { .. } | AnswerError::SubFunction { .. })
            | Reason::UnusedBits { .. } => Self::TypedResponseDataInvalid,
            Reason::Cancelled => Self::DispatchCancelled,
            _ => Self::MalformedResponse,
        })
    }

    /// Why the core closes a connection. This counts if no attempt has a reason of its own.
    pub(crate) fn of_close(reason: CloseReason) -> Self {
        match reason {
            CloseReason::Ended => Self::ReaderDisconnected,
            CloseReason::SendingStopped => Self::SendFailed,
            CloseReason::Header(_) => Self::ReaderTransportFailed,
            CloseReason::NoAnswer => Self::RequestTimedOut,
            CloseReason::UnaskedBytes => Self::UnknownOrDuplicateResponse,
            CloseReason::AnswerOutstanding => Self::DispatchCancelled,
            _ => Self::MalformedResponse,
        }
    }
}
