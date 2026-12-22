//! RTU-over-TCP client transport.
//!
//! Carries RTU-framed Modbus PDUs over a TCP connection instead of a physical
//! serial line. This is useful for remote serial bridges and for testing
//! without serial hardware.

use std::net::SocketAddr;
use std::time::Duration;

use rusty_modbus_core::rtu::LengthRule;
use rusty_modbus_frame::frame::Frame;
use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
use rusty_modbus_tcp::{TcpConfig, TransportError};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::error::RtuError;
use crate::link::{self, LinkConfig, LinkSink, LinkStream};

/// RTU-over-TCP transport factory.
///
/// Establishes a TCP connection and frames data using the RTU wire format
/// (unit-id + PDU + CRC-16) rather than MBAP.
pub struct RtuOverTcpTransport;

impl RtuOverTcpTransport {
    /// Connect to a remote RTU-over-TCP endpoint and return split halves.
    ///
    /// # Errors
    ///
    /// Returns [`RtuError::Timeout`] if the connection cannot be established
    /// within `config.connect_timeout`, or [`RtuError::Io`] on socket errors.
    pub async fn connect(
        addr: SocketAddr,
        config: TcpConfig,
    ) -> Result<(RtuTcpSink, RtuTcpRecvStream), RtuError> {
        let stream = timeout(config.connect_timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| RtuError::Timeout)?
            .map_err(RtuError::Io)?;

        configure_socket(&stream, &config)?;

        let (sink, stream) = link::split(stream, link_config(&config));
        Ok((RtuTcpSink { link: sink }, RtuTcpRecvStream { link: stream }))
    }
}

/// TCP has no silent intervals, and loses no bytes. Bad input means that the two ends
/// disagree about where a frame starts, so the connection cannot be used after it.
pub(crate) fn link_config(config: &TcpConfig) -> LinkConfig {
    LinkConfig {
        silence: Duration::ZERO,
        character_time: Duration::ZERO,
        close_on_bad_input: true,
        send_timeout: config.write_timeout,
        recv_timeout: config.read_timeout,
    }
}

/// Apply TCP socket options.
fn configure_socket(stream: &TcpStream, config: &TcpConfig) -> Result<(), RtuError> {
    stream.set_nodelay(config.tcp_nodelay)?;

    let sock_ref = socket2::SockRef::from(stream);
    if let Some(keepalive_duration) = config.keepalive {
        let keepalive = socket2::TcpKeepalive::new().with_time(keepalive_duration);
        sock_ref.set_tcp_keepalive(&keepalive)?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Split halves
// ---------------------------------------------------------------------------

/// Write half of an RTU-over-TCP transport.
///
/// One request can wait for its answer at a time. Sending a request gives up the one
/// before it.
///
/// A request whose answer has no known length is refused with
/// [`TransportError::Frame`], and nothing is sent.
/// [`send_with_answer_length`](Self::send_with_answer_length) takes the length.
///
/// If sending stops partway, the peer still waits for the rest. The next call then
/// returns [`TransportError::Disconnected`] and closes the connection.
pub struct RtuTcpSink {
    link: LinkSink<TcpStream>,
}

impl RtuTcpSink {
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
        self.link.send(frame, Some(answer_length)).await
    }
}

impl TransportSink for RtuTcpSink {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        self.link.send(frame, None).await
    }
}

/// Read half of an RTU-over-TCP transport.
///
/// It returns the answer to the pending request, however many pieces it arrives in.
/// Answers from other units are dropped.
///
/// A frame with a wrong CRC or without a valid length closes the connection, and so do
/// bytes that arrive when no request is pending. The transport does not look for the
/// start of another frame.
pub struct RtuTcpRecvStream {
    link: LinkStream<TcpStream>,
}

impl TransportStream for RtuTcpRecvStream {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        self.link.recv().await
    }
}
