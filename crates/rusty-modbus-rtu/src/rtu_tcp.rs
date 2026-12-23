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
    /// `config.read_timeout` is the time for each answer, from the end of sending. When it
    /// ends, the connection closes. `config.write_timeout` limits the writing of one
    /// request.
    ///
    /// For `ModbusClient`, set `config.read_timeout` below `ClientConfig::timeout`. If the
    /// timeout of the client ends first, the connection stays open until the next request
    /// or retry, and `is_connected()` stays true.
    ///
    /// After a fault, wait at least as long as the slowest device takes to answer before
    /// you connect again. A bridge can pass a late answer from its serial side to the new
    /// connection, and the first request there can take it for its own.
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

/// TCP has no silent intervals, so nothing tells when an old answer can no longer come.
/// The connection cannot be used after a fault.
pub(crate) fn link_config(config: &TcpConfig) -> LinkConfig {
    LinkConfig {
        silence: Duration::ZERO,
        quiet: None,
        turnaround: Duration::ZERO,
        character_time: Duration::ZERO,
        write_timeout: config.write_timeout,
        response_timeout: config.read_timeout,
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
/// One request can wait for its answer at a time. RTU has no request number, so sending a
/// request while another one waits closes the connection, and returns
/// [`TransportError::Disconnected`]. If the whole answer to the other one is already there,
/// that is dropped instead, and the new request goes out.
///
/// A request whose answer has no known length is refused with
/// [`TransportError::Frame`], and nothing is sent.
/// [`send_with_answer_length`](Self::send_with_answer_length) takes the length.
///
/// If sending stops partway, the peer still waits for the rest, so the connection closes.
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
/// The connection closes when a frame has a wrong CRC, has no valid length or does not
/// answer the request, and when bytes arrive with no request pending. It also closes when
/// no answer comes in time: [`TransportError::NoAnswer`] then names the request. With no
/// request pending, the wait has no limit.
pub struct RtuTcpRecvStream {
    link: LinkStream<TcpStream>,
}

impl TransportStream for RtuTcpRecvStream {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        self.link.recv().await
    }
}
