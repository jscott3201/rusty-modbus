//! A connection that a test controls frame by frame.
//!
//! The client writes and reads bytes. A test sees each request as a [`Frame`], says what
//! happens to the write, and sends its answers as frames too.

#![allow(dead_code)] // Not every test file uses all of it.

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use rusty_modbus_core::{mbap, rtu};
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_types::{MAX_TCP_ADU_SIZE, MbapHeader};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;
use zerocopy::FromBytes;

/// What happens to a frame that the client writes. Until the test says so, the write waits.
pub enum SendOutcome {
    Success,
    Failure,
    /// The write never ends.
    Stall,
    Panic,
}

type Outcomes = Arc<Mutex<mpsc::UnboundedReceiver<SendOutcome>>>;

/// The connection. Each write has to be a whole frame.
pub struct ControlledStream {
    is_rtu: bool,
    sent_tx: mpsc::UnboundedSender<Frame>,
    /// The frame that is being written was reported.
    is_writing: bool,
    is_stalled: bool,
    outcome_rx: Outcomes,
    response_rx: mpsc::UnboundedReceiver<Frame>,
    /// Bytes of an answer that did not fit into the last read.
    unread: VecDeque<u8>,
    read_into: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

pub struct TransportControls {
    pub sent_rx: mpsc::UnboundedReceiver<Frame>,
    pub outcome_tx: mpsc::UnboundedSender<SendOutcome>,
    /// The connection ends when this is dropped.
    pub response_tx: mpsc::UnboundedSender<Frame>,
    pub stream_dropped: Arc<AtomicBool>,
    /// Where in memory the client has put the last bytes that it read.
    pub read_into: Arc<AtomicUsize>,
    /// These keep the channels open when the connection is gone.
    _open: (mpsc::UnboundedSender<Frame>, Outcomes),
}

/// A connection for Modbus/TCP.
pub fn controlled_transport() -> (ControlledStream, TransportControls) {
    controlled(false)
}

/// A connection for RTU.
pub fn controlled_rtu_transport() -> (ControlledStream, TransportControls) {
    controlled(true)
}

fn controlled(is_rtu: bool) -> (ControlledStream, TransportControls) {
    let (sent_tx, sent_rx) = mpsc::unbounded_channel();
    let (outcome_tx, outcome_rx) = mpsc::unbounded_channel();
    let (response_tx, response_rx) = mpsc::unbounded_channel();
    let stream_dropped = Arc::new(AtomicBool::new(false));
    let read_into = Arc::new(AtomicUsize::new(0));
    let outcome_rx = Arc::new(Mutex::new(outcome_rx));
    let open = (sent_tx.clone(), Arc::clone(&outcome_rx));

    (
        ControlledStream {
            is_rtu,
            sent_tx,
            is_writing: false,
            is_stalled: false,
            outcome_rx,
            response_rx,
            unread: VecDeque::new(),
            read_into: Arc::clone(&read_into),
            dropped: Arc::clone(&stream_dropped),
        },
        TransportControls {
            sent_rx,
            outcome_tx,
            response_tx,
            stream_dropped,
            read_into,
            _open: open,
        },
    )
}

/// The frame in these bytes, which have nothing else.
pub fn decode_frame(is_rtu: bool, bytes: &[u8]) -> Frame {
    let (header, pdu) = if is_rtu {
        let (unit_id, pdu) = (bytes[0], &bytes[1..bytes.len() - 2]);
        (FrameHeader::Rtu { unit_id }, pdu)
    } else {
        let (header, pdu) = MbapHeader::read_from_prefix(bytes).unwrap();
        (FrameHeader::Mbap(header), pdu)
    };
    let frame = Frame {
        header,
        pdu: Bytes::copy_from_slice(pdu),
    };
    assert_eq!(encode_frame(&frame), bytes, "not one whole frame");
    frame
}

pub fn encode_frame(frame: &Frame) -> Vec<u8> {
    let mut output = [0; MAX_TCP_ADU_SIZE];
    let len = match frame.header {
        FrameHeader::Mbap(header) => {
            let transaction_id = header.transaction_id.get();
            mbap::encode(transaction_id, header.unit_id, &frame.pdu, &mut output).unwrap()
        }
        FrameHeader::Rtu { unit_id } => rtu::encode(unit_id, &frame.pdu, &mut output).unwrap(),
    };
    output[..len].to_vec()
}

impl AsyncWrite for ControlledStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.is_stalled {
            return Poll::Pending;
        }
        if !self.is_writing {
            let frame = decode_frame(self.is_rtu, bytes);
            if self.sent_tx.send(frame).is_err() {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            self.is_writing = true;
        }
        let outcome = ready!(self.outcome_rx.lock().unwrap().poll_recv(cx));
        self.is_writing = false;
        Poll::Ready(match outcome {
            Some(SendOutcome::Success) => Ok(bytes.len()),
            Some(SendOutcome::Failure) => Err(io::Error::other("controlled send failure")),
            Some(SendOutcome::Stall) => {
                self.is_stalled = true;
                return Poll::Pending;
            }
            Some(SendOutcome::Panic) => panic!("a write that the test lets panic"),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        })
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        panic!("the client drops a connection, and does not shut it down")
    }
}

impl AsyncRead for ControlledStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.unread.is_empty() {
            let Some(frame) = ready!(self.response_rx.poll_recv(cx)) else {
                return Poll::Ready(Ok(()));
            };
            self.unread.extend(encode_frame(&frame));
        }
        let address = output.initialize_unfilled().as_ptr().addr();
        self.read_into.store(address, Ordering::SeqCst);
        let len = self.unread.len().min(output.remaining());
        let bytes: Vec<u8> = self.unread.drain(..len).collect();
        output.put_slice(&bytes);
        Poll::Ready(Ok(()))
    }
}

impl Drop for ControlledStream {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

pub fn rtu_frame(unit_id: u8, pdu: impl Into<Bytes>) -> Frame {
    Frame {
        header: FrameHeader::Rtu { unit_id },
        pdu: pdu.into(),
    }
}

pub fn mbap_frame(transaction_id: u16, unit_id: u8, pdu: impl Into<Bytes>) -> Frame {
    let pdu = pdu.into();
    let header = MbapHeader::new(transaction_id, unit_id, pdu.len() as u16);
    Frame {
        header: FrameHeader::Mbap(header),
        pdu,
    }
}

pub fn mbap_response(request: &Frame, pdu: impl Into<Bytes>) -> Frame {
    mbap_frame(mbap_transaction_id(request), request.unit_id(), pdu)
}

pub fn mbap_transaction_id(frame: &Frame) -> u16 {
    let FrameHeader::Mbap(header) = frame.header else {
        panic!("expected MBAP request");
    };
    header.transaction_id.get()
}
