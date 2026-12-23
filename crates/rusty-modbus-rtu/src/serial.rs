//! Serial (RS-232/RS-485) client transport for physical Modbus RTU devices.
//!
//! Gated behind the `serial` feature. Requires `tokio-serial` for async
//! serial port access.
//!
//! An operating system delivers bytes in groups, so the gaps between reads say nothing
//! about the gaps on the line. The read half therefore finds the end of an answer by
//! its expected length, with the pending request, and never by time. The write half
//! waits until the line has been silent for t3.5 since the last byte, sent or received.
//!
//! RTU has no request number. After a fault, the write half therefore waits until the line
//! has been silent for the quiet time, so that an answer that is late is not taken for the
//! next one.

use std::io;

use rusty_modbus_core::rtu::LengthRule;
use rusty_modbus_frame::frame::Frame;
use rusty_modbus_tcp::TransportError;
use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_serial::{SerialPortBuilder, SerialPortBuilderExt, SerialStream};

use crate::config::{Parity, ResolvedRtuConfig, RtuConfig, StopBits};
use crate::error::RtuError;
use crate::link::{self, LinkConfig, LinkSink, LinkStream};
use crate::unit_id::RtuUnitIdRole;

/// Serial transport factory for physical Modbus RTU ports.
pub struct SerialTransport;

impl SerialTransport {
    /// Open a serial port and return split transport halves.
    ///
    /// After a fault, wait at least as long as the slowest device takes to answer before
    /// you open the port again. The new halves know nothing of the request that failed, and
    /// their first request can take its answer for its own.
    ///
    /// # Errors
    ///
    /// Returns [`RtuError::SerialPort`] if the port cannot be opened or does not take
    /// the configuration.
    pub fn open(
        path: &str,
        config: &RtuConfig,
    ) -> Result<(SerialSink, SerialRecvStream), RtuError> {
        let port = port_builder(path, &config.resolve())
            .open_native_async()
            .map_err(|e| RtuError::SerialPort(e.to_string()))?;
        Ok(Self::from_stream(port, config))
    }

    /// Return split transport halves over a byte stream that is already open, such as
    /// a port behind an adapter of your own or a pipe in a test.
    ///
    /// This sets no baud rate or character format on the stream. `config` gives only
    /// the timers.
    ///
    /// The bytes have to leave the stream when they are written, because it is never
    /// flushed.
    pub fn from_stream<T: AsyncRead + AsyncWrite + Unpin>(
        stream: T,
        config: &RtuConfig,
    ) -> (SerialSink<T>, SerialRecvStream<T>) {
        let config = config.resolve();
        let (sink, stream) = link::split(
            stream,
            LinkConfig {
                silence: config.t3_5(),
                quiet: Some(config.quiet_time()),
                turnaround: config.turnaround_time(),
                character_time: config.character_time(),
                write_timeout: Some(config.response_timeout()),
                response_timeout: Some(config.response_timeout()),
            },
        );
        (
            SerialSink { link: sink, config },
            SerialRecvStream {
                link: stream,
                config,
            },
        )
    }
}

fn port_builder(path: &str, config: &ResolvedRtuConfig) -> SerialPortBuilder {
    tokio_serial::new(path, config.baud_rate())
        .data_bits(tokio_serial::DataBits::Eight)
        .parity(match config.parity() {
            Parity::None => tokio_serial::Parity::None,
            Parity::Even => tokio_serial::Parity::Even,
            Parity::Odd => tokio_serial::Parity::Odd,
        })
        .stop_bits(match config.stop_bits() {
            StopBits::One => tokio_serial::StopBits::One,
            StopBits::Two => tokio_serial::StopBits::Two,
        })
}

/// Write half of a serial transport.
///
/// One request can wait for its answer at a time, until the answer has come or the response
/// timeout has ended. The next request waits for that, and then for one of these:
///
/// - After an answer, t3.5 of silence.
/// - After a fault, silence for the quiet time. It counts from the last byte, or from the
///   end of the response timeout of the failed request if that is later. Faults are no
///   answer in time, a bad frame, a frame that does not answer the request, a request that
///   was not sent to its end, and bytes that no request has asked for.
/// - After a request that gets no answer, the turnaround time. These are broadcasts and
///   FC 0x08 sub-function 0x0004.
///
/// An answer that the read half has not taken when the next request goes out is dropped.
///
/// A request waits for that no longer than the response timeout and the quiet time
/// together, or than the turnaround time if that is longer. Then it fails with
/// [`TransportError::LineBusy`], and nothing was sent. This does not make the wait of the
/// next request longer.
///
/// A request is refused, and nothing is sent, in these cases:
///
/// - Its unit is above 247. The error is a [`TransportError::Io`] with
///   [`io::ErrorKind::InvalidInput`] and a typed [`crate::RtuUnitIdError`] source.
/// - Its answer has no known length. The error is a [`TransportError::Frame`].
///   [`send_with_answer_length`](Self::send_with_answer_length) takes the length.
///
/// Sending returns when the last byte has left. That time is worked out from the baud rate
/// and the character format, because asking the driver would block the thread. A USB
/// adapter may hold the bytes longer than that.
///
/// The port has to take the bytes within the response timeout and the time that they need
/// to leave. If not, the error is [`TransportError::Timeout`], and the request counts as
/// sent in part.
pub struct SerialSink<T = SerialStream> {
    link: LinkSink<T>,
    config: ResolvedRtuConfig,
}

impl<T: AsyncRead + AsyncWrite + Unpin> SerialSink<T> {
    /// Return the settings and timers that the port was opened with.
    #[must_use]
    pub const fn resolved_config(&self) -> &ResolvedRtuConfig {
        &self.config
    }

    /// Send a request and state the length of its answer, as a custom function or an
    /// FC 0x2B type other than 0x0E needs. The rule is not used for other functions.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`send`](TransportSink::send).
    pub async fn send_with_answer_length(
        &mut self,
        frame: Frame,
        answer_length: LengthRule,
    ) -> Result<(), TransportError> {
        self.send_request(frame, Some(answer_length)).await
    }

    async fn send_request(
        &mut self,
        frame: Frame,
        answer_length: Option<LengthRule>,
    ) -> Result<(), TransportError> {
        RtuUnitIdRole::ClientDestination
            .validate(frame.unit_id())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        self.link.send(frame, answer_length).await
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> TransportSink for SerialSink<T> {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        self.send_request(frame, None).await
    }
}

/// Read half of a serial transport.
///
/// It returns the answer to the pending request, however many pieces it arrives in.
/// Answers from other units are dropped, and so is all that arrives when no request is
/// pending.
///
/// The wait for an answer ends with [`TransportError::NoAnswer`] when the response timeout
/// ends, and with [`TransportError::FrameDropped`] after a frame with a wrong CRC, without a
/// valid length, or that does not answer the request. Both name the request, and the
/// transport goes on. With no request pending, the wait has no limit.
pub struct SerialRecvStream<T = SerialStream> {
    link: LinkStream<T>,
    config: ResolvedRtuConfig,
}

impl<T> SerialRecvStream<T> {
    /// Return the settings and timers that the port was opened with.
    #[must_use]
    pub const fn resolved_config(&self) -> &ResolvedRtuConfig {
        &self.config
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> TransportStream for SerialRecvStream<T> {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        self.link.recv().await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::RtuSerialFormat;

    #[test]
    fn the_port_gets_the_configured_rate_and_format() {
        use tokio_serial::{Parity, StopBits};

        for (format, parity, stop_bits) in [
            (RtuSerialFormat::EightEvenOne, Parity::Even, StopBits::One),
            (RtuSerialFormat::EightOddOne, Parity::Odd, StopBits::One),
            (RtuSerialFormat::EightNoneTwo, Parity::None, StopBits::Two),
            (RtuSerialFormat::EightNoneOne, Parity::None, StopBits::One),
        ] {
            let config = RtuConfig::new(57_600, format, Duration::from_millis(400)).unwrap();
            assert_eq!(
                port_builder("port", &config.resolve()),
                tokio_serial::new("port", 57_600)
                    .data_bits(tokio_serial::DataBits::Eight)
                    .parity(parity)
                    .stop_bits(stop_bits)
            );
        }
    }
}
