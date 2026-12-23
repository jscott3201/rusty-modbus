//! Handing the TCP connection of a lease to a client, and taking it back.

use std::any::Any;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use parking_lot::Mutex;
use rusty_modbus_client::{
    ClientConfig, ModbusClient, SessionRetirementReason, SessionReuseVerdict,
};
use rusty_modbus_tcp::OverTcp;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::pool::{PoolEntry, PoolInner};

/// One charge against the capacity of the pool. It is released when this is dropped.
pub(crate) struct ActiveCharge {
    pool: Arc<Mutex<PoolInner>>,
    capacity_changed: Arc<Notify>,
    addr: SocketAddr,
    is_priority: bool,
    /// The connection went back to idle, and the charge with it.
    is_released: bool,
}

impl ActiveCharge {
    pub(crate) fn new(
        pool: Arc<Mutex<PoolInner>>,
        capacity_changed: Arc<Notify>,
        addr: SocketAddr,
        is_priority: bool,
    ) -> Self {
        Self {
            pool,
            capacity_changed,
            addr,
            is_priority,
            is_released: false,
        }
    }
}

impl Drop for ActiveCharge {
    fn drop(&mut self) {
        if !self.is_released {
            let mut inner = self.pool.lock();
            inner.retire_active(self.is_priority, self.addr);
        }
        self.capacity_changed.notify_waiters();
    }
}

/// The connection of a lease, as a client has it. The pool counts it as active for as long as
/// it exists.
pub(crate) struct LeasedStream {
    // The order counts: the connection closes before its charge is released.
    stream: TcpStream,
    charge: ActiveCharge,
}

impl LeasedStream {
    pub(crate) fn new(stream: TcpStream, charge: ActiveCharge) -> Self {
        Self { stream, charge }
    }

    /// The client has to find the socket. So it gets the stream in a box that has a method
    /// for that.
    pub(crate) fn into_client(self, config: ClientConfig) -> ModbusClient {
        let stream: Box<dyn OverTcp> = Box::new(self);
        ModbusClient::from_stream(stream, config)
    }

    /// Takes the stream back from a client that [`into_client`](Self::into_client) made.
    async fn take_from(client: &ModbusClient) -> Option<Self> {
        let stream: Box<dyn Any> = client.shutdown_and_take::<Box<dyn OverTcp>>().await?;
        stream.downcast().ok().map(|stream| *stream)
    }

    /// Makes the connection idle, unless the pool shuts down.
    fn return_to_pool(self) -> PooledClientReturnOutcome {
        let Self { stream, mut charge } = self;
        let pool = Arc::clone(&charge.pool);
        let mut inner = pool.lock();
        if inner.shutting_down {
            drop(inner);
            drop(stream);
            return PooledClientReturnOutcome::PoolShuttingDown;
        }
        // Both happen under one lock, so nobody sees the connection twice or not at all.
        inner.release_active(charge.is_priority, charge.addr);
        charge.is_released = true;
        inner.idle.push(PoolEntry {
            addr: charge.addr,
            stream,
            last_used: Instant::now(),
            is_priority: charge.is_priority,
        });
        PooledClientReturnOutcome::ReturnedToIdle
    }
}

impl OverTcp for LeasedStream {
    fn socket(&self) -> &TcpStream {
        &self.stream
    }
}

impl AsyncRead for LeasedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for LeasedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// Outcome of consuming a reusable pooled client session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PooledClientReturnOutcome {
    /// Graceful shutdown was locally clean and the TCP connection returned to idle.
    ReturnedToIdle,
    /// The final local verdict was not eligible for reuse, so the connection retired.
    Retired(SessionReuseVerdict),
    /// Pool shutdown won the return race, so the connection retired.
    PoolShuttingDown,
    /// The session was clean, but its connection is closed.
    ///
    /// This is so if [`ModbusClient::shutdown`] was called on
    /// [`PooledClientSession::client`] before.
    TransportRecoveryFailed,
}

#[derive(Clone, Copy)]
enum SessionCompletionTrigger {
    ShutdownAndReturn,
    WrapperDrop,
}

impl SessionCompletionTrigger {
    const fn label(self) -> &'static str {
        match self {
            Self::ShutdownAndReturn => "shutdown_and_return",
            Self::WrapperDrop => "wrapper_drop",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SessionCompletionFields {
    outcome: &'static str,
    trigger: &'static str,
    verdict: &'static str,
    retirement_reason: &'static str,
    is_priority: bool,
}

fn session_completion_fields(
    outcome: PooledClientReturnOutcome,
    trigger: SessionCompletionTrigger,
    verdict: SessionReuseVerdict,
    is_priority: bool,
) -> SessionCompletionFields {
    let outcome = pooled_client_outcome_label(outcome);
    let (verdict, retirement_reason) = session_reuse_verdict_labels(verdict);

    SessionCompletionFields {
        outcome,
        trigger: trigger.label(),
        verdict,
        retirement_reason,
        is_priority,
    }
}

pub(crate) const fn pooled_client_outcome_label(
    outcome: PooledClientReturnOutcome,
) -> &'static str {
    match outcome {
        PooledClientReturnOutcome::ReturnedToIdle => "returned_to_idle",
        PooledClientReturnOutcome::Retired(_) => "retired",
        PooledClientReturnOutcome::PoolShuttingDown => "pool_shutting_down",
        PooledClientReturnOutcome::TransportRecoveryFailed => "transport_recovery_failed",
    }
}

pub(crate) const fn session_reuse_verdict_labels(
    verdict: SessionReuseVerdict,
) -> (&'static str, &'static str) {
    match verdict {
        SessionReuseVerdict::ReuseEligible => ("reuse_eligible", "none"),
        SessionReuseVerdict::NotQuiescent => ("not_quiescent", "none"),
        SessionReuseVerdict::Retire(reason) => ("retire", retirement_reason_label(reason)),
        // Future verdicts conservatively retire in `shutdown_and_return`; keep
        // their observability bounded without claiming a current reason.
        _ => ("retire", "other"),
    }
}

pub(crate) const fn retirement_reason_label(reason: SessionRetirementReason) -> &'static str {
    match reason {
        SessionRetirementReason::Aborted => "aborted",
        SessionRetirementReason::FinalOwnerDropped => "final_owner_dropped",
        SessionRetirementReason::ShutdownDeadlineExceeded => "shutdown_deadline_exceeded",
        SessionRetirementReason::BackgroundTaskFailed => "background_task_failed",
        SessionRetirementReason::DispatchCancelled => "dispatch_cancelled",
        SessionRetirementReason::RequestTimedOut => "request_timed_out",
        SessionRetirementReason::SendFailed => "send_failed",
        SessionRetirementReason::UnexpectedResponseUnit => "unexpected_response_unit",
        SessionRetirementReason::UnexpectedResponseFunction => "unexpected_response_function",
        SessionRetirementReason::MalformedResponse => "malformed_response",
        SessionRetirementReason::UnknownOrDuplicateResponse => "unknown_or_duplicate_response",
        SessionRetirementReason::ReaderDisconnected => "reader_disconnected",
        SessionRetirementReason::ReaderTransportFailed => "reader_transport_failed",
        SessionRetirementReason::TypedResponseDataInvalid => "typed_response_data_invalid",
        SessionRetirementReason::TypedResponseEchoMismatch => "typed_response_echo_mismatch",
        _ => "other",
    }
}

fn emit_session_completion(
    outcome: PooledClientReturnOutcome,
    trigger: SessionCompletionTrigger,
    verdict: SessionReuseVerdict,
    is_priority: bool,
) {
    let fields = session_completion_fields(outcome, trigger, verdict, is_priority);
    if matches!(outcome, PooledClientReturnOutcome::TransportRecoveryFailed) {
        tracing::warn!(
            target: "rusty_modbus_pool::client_handoff",
            outcome = fields.outcome,
            trigger = fields.trigger,
            verdict = fields.verdict,
            retirement_reason = fields.retirement_reason,
            is_priority = fields.is_priority,
            "pooled_client_session_completed"
        );
    } else {
        tracing::debug!(
            target: "rusty_modbus_pool::client_handoff",
            outcome = fields.outcome,
            trigger = fields.trigger,
            verdict = fields.verdict,
            retirement_reason = fields.retirement_reason,
            is_priority = fields.is_priority,
            "pooled_client_session_completed"
        );
    }
}

/// An opt-in high-level client session that can return a locally clean TCP lease.
///
/// Use [`client`](Self::client) for normal high-level client operations. Only
/// [`shutdown_and_return`](Self::shutdown_and_return) can return the connection
/// to the idle pool. Dropping this wrapper, aborting its client, cancelling work,
/// or observing any verdict other than [`SessionReuseVerdict::ReuseEligible`]
/// retires the transport instead.
///
/// Eligibility is a local synchronization-safety result. It assumes a conforming
/// peer does not invent a future duplicate after all valid requests complete; it
/// is not an active probe or proof of peer liveness or permanent future silence.
/// It does not close the tracked F-017/F-018 recovery gaps.
///
/// The session ends for every clone of its client. After that, their requests fail.
pub struct PooledClientSession {
    client: ModbusClient,
    is_priority: bool,
    completion_recorded: bool,
}

impl PooledClientSession {
    pub(crate) fn new(stream: LeasedStream, config: ClientConfig) -> Self {
        let is_priority = stream.charge.is_priority;
        Self {
            client: stream.into_client(config),
            is_priority,
            completion_recorded: false,
        }
    }

    /// Borrow the high-level client.
    #[must_use]
    pub fn client(&self) -> &ModbusClient {
        &self.client
    }

    /// Gracefully shut down the client and conditionally return its TCP lease.
    ///
    /// The client gives the connection back only after its graceful shutdown, when
    /// its task has ended and the final local verdict is exactly
    /// [`SessionReuseVerdict::ReuseEligible`]. Pool shutdown is checked atomically
    /// with active-capacity release and idle insertion. Every other path retires
    /// the connection and releases its capacity charge exactly once.
    pub async fn shutdown_and_return(mut self) -> PooledClientReturnOutcome {
        let stream = LeasedStream::take_from(&self.client).await;
        let verdict = self.client.session_reuse_verdict();
        let outcome = match stream {
            // The client gives back only a connection that can be used again.
            Some(stream) => stream.return_to_pool(),
            None if verdict == SessionReuseVerdict::ReuseEligible => {
                PooledClientReturnOutcome::TransportRecoveryFailed
            }
            None => PooledClientReturnOutcome::Retired(verdict),
        };

        self.completion_recorded = true;
        emit_session_completion(
            outcome,
            SessionCompletionTrigger::ShutdownAndReturn,
            verdict,
            self.is_priority,
        );
        outcome
    }
}

impl Drop for PooledClientSession {
    fn drop(&mut self) {
        if self.completion_recorded {
            return;
        }

        self.completion_recorded = true;
        let verdict = self.client.session_reuse_verdict();
        // The caller can still have a clone of the client.
        self.client.abort();
        emit_session_completion(
            PooledClientReturnOutcome::Retired(verdict),
            SessionCompletionTrigger::WrapperDrop,
            verdict,
            self.is_priority,
        );
    }
}

impl std::fmt::Debug for PooledClientSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PooledClientSession")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_that_is_closed_has_its_own_outcome() {
        let outcome = PooledClientReturnOutcome::TransportRecoveryFailed;
        assert_eq!(
            session_completion_fields(
                outcome,
                SessionCompletionTrigger::ShutdownAndReturn,
                SessionReuseVerdict::ReuseEligible,
                false,
            ),
            SessionCompletionFields {
                outcome: "transport_recovery_failed",
                trigger: "shutdown_and_return",
                verdict: "reuse_eligible",
                retirement_reason: "none",
                is_priority: false,
            }
        );
    }

    #[test]
    fn current_retirement_reasons_have_stable_bounded_labels() {
        let cases = [
            (SessionRetirementReason::Aborted, "aborted"),
            (
                SessionRetirementReason::FinalOwnerDropped,
                "final_owner_dropped",
            ),
            (
                SessionRetirementReason::ShutdownDeadlineExceeded,
                "shutdown_deadline_exceeded",
            ),
            (
                SessionRetirementReason::BackgroundTaskFailed,
                "background_task_failed",
            ),
            (
                SessionRetirementReason::DispatchCancelled,
                "dispatch_cancelled",
            ),
            (
                SessionRetirementReason::RequestTimedOut,
                "request_timed_out",
            ),
            (SessionRetirementReason::SendFailed, "send_failed"),
            (
                SessionRetirementReason::UnexpectedResponseUnit,
                "unexpected_response_unit",
            ),
            (
                SessionRetirementReason::UnexpectedResponseFunction,
                "unexpected_response_function",
            ),
            (
                SessionRetirementReason::MalformedResponse,
                "malformed_response",
            ),
            (
                SessionRetirementReason::UnknownOrDuplicateResponse,
                "unknown_or_duplicate_response",
            ),
            (
                SessionRetirementReason::ReaderDisconnected,
                "reader_disconnected",
            ),
            (
                SessionRetirementReason::ReaderTransportFailed,
                "reader_transport_failed",
            ),
            (
                SessionRetirementReason::TypedResponseDataInvalid,
                "typed_response_data_invalid",
            ),
            (
                SessionRetirementReason::TypedResponseEchoMismatch,
                "typed_response_echo_mismatch",
            ),
        ];

        for (reason, expected) in cases {
            assert_eq!(retirement_reason_label(reason), expected);
        }
    }
}
