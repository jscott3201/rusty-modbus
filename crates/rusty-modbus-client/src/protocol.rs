//! One type for the two clients of the core.

use std::time::Duration;

use rusty_modbus_core::client::rtu::{self, RtuClient};
use rusty_modbus_core::client::tcp::{self, TcpClient};
use rusty_modbus_core::client::{
    AttemptEnd, CloseReason, Error, Received, Request, RequestId, Retries, SubmitError,
};
use rusty_modbus_core::time::{Duration as CoreDuration, Instant};
use rusty_modbus_types::{MAX_CLIENT_TRANSACTIONS, MAX_TCP_ADU_SIZE};

use crate::config::ClientConfig;

/// The most requests at a time.
const MAX_REQUESTS: usize = MAX_CLIENT_TRANSACTIONS as usize;

/// The frame that is being sent. An RTU frame is shorter.
pub(crate) type FrameBuffer = [u8; MAX_TCP_ADU_SIZE];

pub(crate) enum Protocol {
    Tcp(Box<TcpClient<MAX_REQUESTS>>),
    Rtu(Box<RtuClient>),
}

/// What the host does next.
pub(crate) enum Step {
    /// Send the first `len` bytes of the buffer.
    Send {
        len: usize,
        unit_id: u8,
        /// Only on Modbus/TCP.
        transaction_id: Option<u16>,
    },
    /// Stop sending, on a serial line. The core knows.
    StopSending,
    AttemptEnded(AttemptEnd),
    Done(RequestId, Result<(), Error>),
    Close(CloseReason),
    Idle,
}

/// A time that is too long for the core is the longest one that it has.
pub(crate) fn core_time(time: Duration) -> CoreDuration {
    time.try_into()
        .unwrap_or(CoreDuration::from_nanos(u64::MAX))
}

fn retries(config: &ClientConfig) -> Retries {
    Retries {
        max: config.retry.max_retries,
        delay: core_time(config.retry.retry_delay),
    }
}

impl Protocol {
    pub(crate) fn tcp(config: &ClientConfig) -> Self {
        let timeout = core_time(config.timeout);
        let mut settings = tcp::Config::new(timeout);
        settings.limit = config.max_in_flight;
        settings.pause = core_time(config.pause);
        settings.turn_timeout = config.turn_timeout.map_or(timeout, core_time);
        settings.send_timeout = config.send_timeout.map_or(timeout, core_time);
        settings.retries = retries(config);
        settings.unit_zero = config.unit_zero;
        settings.strict = config.strict;
        Self::Tcp(Box::new(TcpClient::new(settings)))
    }

    /// `settings` has the times of the line.
    pub(crate) fn rtu(mut settings: rtu::Config, config: &ClientConfig) -> Self {
        settings.pause = core_time(config.pause);
        settings.retries = retries(config);
        Self::Rtu(Box::new(RtuClient::new(settings)))
    }

    pub(crate) fn is_open(&self) -> bool {
        match self {
            Self::Tcp(client) => client.is_open(),
            Self::Rtu(client) => client.is_open(),
        }
    }

    pub(crate) fn has_place(&self) -> bool {
        match self {
            Self::Tcp(client) => client.has_place(),
            Self::Rtu(client) => client.has_place(),
        }
    }

    pub(crate) fn submit(
        &mut self,
        now: Instant,
        request: &Request<'_>,
    ) -> Result<RequestId, SubmitError> {
        match self {
            Self::Tcp(client) => client.submit(now, request),
            Self::Rtu(client) => client.submit(now, request),
        }
    }

    pub(crate) fn cancel(&mut self, now: Instant, request: RequestId) {
        match self {
            Self::Tcp(client) => client.cancel(now, request),
            Self::Rtu(client) => client.cancel(now, request),
        }
    }

    pub(crate) fn on_sent(&mut self, now: Instant) {
        match self {
            Self::Tcp(client) => client.on_sent(now),
            Self::Rtu(client) => client.on_sent(now),
        }
    }

    pub(crate) fn on_send_failed(&mut self, now: Instant) {
        match self {
            Self::Tcp(client) => client.on_send_failed(now),
            Self::Rtu(client) => client.on_send_failed(now),
        }
    }

    pub(crate) fn on_closed(&mut self, now: Instant) {
        match self {
            Self::Tcp(client) => client.on_closed(now),
            Self::Rtu(client) => client.on_closed(now),
        }
    }

    pub(crate) fn on_bytes<'a>(&mut self, now: Instant, input: &'a [u8]) -> Received<'a> {
        match self {
            Self::Tcp(client) => client.on_bytes(now, input),
            Self::Rtu(client) => client.on_bytes(now, input),
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        match self {
            Self::Tcp(client) => client.next_deadline(),
            Self::Rtu(client) => client.next_deadline(),
        }
    }

    pub(crate) fn on_deadline(&mut self, now: Instant) {
        match self {
            Self::Tcp(client) => client.on_deadline(now),
            Self::Rtu(client) => client.on_deadline(now),
        }
    }

    /// Takes the next step, and writes a frame to send into `buffer`.
    pub(crate) fn next_step(&mut self, buffer: &mut FrameBuffer) -> Step {
        match self {
            Self::Tcp(client) => match client.poll_action() {
                tcp::Action::Send(frame) => Step::Send {
                    len: frame.write_to(buffer).len(),
                    unit_id: frame.unit_id,
                    transaction_id: Some(frame.transaction_id),
                },
                tcp::Action::AttemptEnded { end, .. } => Step::AttemptEnded(end),
                tcp::Action::Done { request, result } => Step::Done(request, result),
                tcp::Action::Close(reason) => Step::Close(reason),
                tcp::Action::Idle => Step::Idle,
            },
            Self::Rtu(client) => match client.poll_action() {
                rtu::Action::Send(frame) => {
                    let (buffer, _) = buffer
                        .split_first_chunk_mut()
                        .expect("an RTU frame is shorter than one of Modbus/TCP");
                    Step::Send {
                        len: frame.write_to(buffer).len(),
                        unit_id: frame.unit_id,
                        transaction_id: None,
                    }
                }
                rtu::Action::StopSending => Step::StopSending,
                rtu::Action::AttemptEnded(end) => Step::AttemptEnded(end),
                rtu::Action::Done { request, result } => Step::Done(request, result),
                rtu::Action::Close(reason) => Step::Close(reason),
                rtu::Action::Idle => Step::Idle,
            },
        }
    }
}
