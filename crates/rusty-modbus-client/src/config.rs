//! Settings of a client, and of single requests.

use std::time::Duration;

use rusty_modbus_core::client::Repeat;
use rusty_modbus_core::client::tcp::UnitZero;
use rusty_modbus_core::rtu::LengthRule;
use rusty_modbus_types::UnitId;

/// Client configuration.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// The unit that [`ModbusClient::unit_id`](crate::ModbusClient::unit_id) returns.
    /// Default: 255, the device at the other end of a TCP connection.
    pub unit_id: UnitId,
    /// How long an answer may take, from the end of sending. Default: 5 s.
    ///
    /// It is also the limit for a new connection and, unless they are set, for the turn and
    /// for sending. On a serial port, [`RtuConfig`](crate::RtuConfig) has the time for an
    /// answer instead.
    pub timeout: Duration,
    /// How long a request may wait for its turn on Modbus/TCP. Without it, this is
    /// [`timeout`](Self::timeout).
    ///
    /// The wait for one of the [`max_in_flight`](Self::max_in_flight) places comes before
    /// that, and has no limit. On RTU, a request waits for the line for the time of one answer
    /// and the quiet time.
    pub turn_timeout: Option<Duration>,
    /// How long sending one request may take. Without it, this is
    /// [`timeout`](Self::timeout). A serial port gets the time of the longest frame on top.
    pub send_timeout: Option<Duration>,
    /// The time between the end of one request and the start of the next. On Modbus/TCP it is
    /// used only if [`max_in_flight`](Self::max_in_flight) is 1. Default: none.
    pub pause: Duration,
    /// The most requests at a time on Modbus/TCP, from 1 to 16. A request keeps its place
    /// until it is done, also while it waits to be sent again. RTU has one at a time.
    /// Default: 16.
    pub max_in_flight: usize,
    /// How often a request is sent again.
    pub retry: RetryConfig,
    /// Whether a Modbus/TCP connection also closes when no answer comes in time, or one that
    /// does not fit the request. Default: no.
    pub strict: bool,
    /// What unit 0 means on Modbus/TCP: all units behind a gateway, which do not answer, or
    /// the device at the other end of the connection. Default: a broadcast.
    pub unit_zero: UnitZero,
    /// How long [`ModbusClient::shutdown`](crate::ModbusClient::shutdown) waits for the
    /// requests that are on their way. Default: 10 s.
    pub shutdown_timeout: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            unit_id: UnitId(0xFF),
            timeout: Duration::from_secs(5),
            turn_timeout: None,
            send_timeout: None,
            pause: Duration::ZERO,
            max_in_flight: 16,
            retry: RetryConfig::default(),
            strict: false,
            unit_zero: UnitZero::Broadcast,
            shutdown_timeout: Duration::from_secs(10),
        }
    }
}

/// How often a request is sent again.
///
/// After which failures that happens depends on the request, see [`Repeat`].
#[derive(Debug, Clone)]
pub struct RetryConfig {
    /// The most times that one request is sent again. 0 turns this off. Default: 3.
    pub max_retries: u32,
    /// The time from the end of an attempt until the request waits for its turn again.
    /// Default: 100 ms.
    pub retry_delay: Duration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            retry_delay: Duration::from_millis(100),
        }
    }
}

/// Settings for single requests, for [`ModbusClient::with`](crate::ModbusClient::with).
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct RequestOptions {
    /// How long the answer may take, from the end of sending. Without it, the time of the
    /// client counts.
    pub timeout: Option<Duration>,
    /// Whether the request may be sent again.
    pub repeat: Repeat,
    /// The length of the answer to a custom function, or to a type of FC 0x2B other than
    /// 0x0E. RTU needs it for these. It is not used for any other function.
    pub answer_length: Option<LengthRule>,
    /// Whether a read of bits also succeeds if the answer sets bits that were not asked for.
    /// The methods that return the bits leave them out, and [`ModbusClient::request`] returns
    /// the answer as it came. This is for a device that always sets them, and for a program that
    /// passes answers on and leaves the check to whoever asked.
    ///
    /// [`ModbusClient::request`]: crate::ModbusClient::request
    pub accept_unused_bits: bool,
}

impl RequestOptions {
    /// Options that change nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets how long the answer may take, from the end of sending.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Sets whether the request may be sent again.
    #[must_use]
    pub const fn repeat(mut self, repeat: Repeat) -> Self {
        self.repeat = repeat;
        self
    }

    /// Sets how long the answer to a custom function is.
    #[must_use]
    pub const fn answer_length(mut self, rule: LengthRule) -> Self {
        self.answer_length = Some(rule);
        self
    }

    /// Sets whether the answer to a read of bits may set bits that were not asked for.
    #[must_use]
    pub const fn accept_unused_bits(mut self, accept: bool) -> Self {
        self.accept_unused_bits = accept;
        self
    }
}
