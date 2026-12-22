//! One request at a time over a byte stream: a serial port or RTU-over-TCP.
//!
//! The two halves share the stream and the pending request. The write half sets the
//! request when it starts to send, and the read half finds the end of the answer with
//! it. The rules are those of ADR 0012.

use std::future::{Future, poll_fn};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use parking_lot::Mutex;
use rusty_modbus_core::rtu::{LengthRule, PendingRequest};
use rusty_modbus_frame::rtu::{append_frame, decode_response};
use rusty_modbus_frame::{Frame, FrameError};
use rusty_modbus_tcp::TransportError;
use rusty_modbus_types::MAX_RTU_ADU_SIZE;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::unconstrained;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::io::poll_read_buf;

/// How often the write half reads in a row. If more is there, other tasks go first.
const READS_PER_TURN: usize = 32;
const PAUSE: Duration = Duration::from_millis(1);

/// What differs between a serial line and a TCP connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkConfig {
    /// How long the line must be silent before a request.
    pub silence: Duration,
    /// Whether bad input ends the stream. A serial line goes on instead.
    pub close_on_bad_input: bool,
    /// The time limit for sending, with the wait for silence.
    pub send_timeout: Option<Duration>,
    /// The time limit for one call to [`LinkStream::recv`].
    pub recv_timeout: Option<Duration>,
}

/// Splits `io` into a half that sends requests and one that receives their answers.
pub(crate) fn split<T>(io: T, config: LinkConfig) -> (LinkSink<T>, LinkStream<T>) {
    let link = Arc::new(Mutex::new(Link {
        io,
        silence: config.silence,
        close_on_bad_input: config.close_on_bad_input,
        pending: None,
        input: BytesMut::with_capacity(2 * MAX_RTU_ADU_SIZE),
        last_byte: None,
        partly_sent: false,
        closed: false,
        reader: Waker::noop().clone(),
    }));
    let sink = LinkSink {
        link: Arc::clone(&link),
        output: BytesMut::new(),
        timeout: config.send_timeout,
    };
    let stream = LinkStream {
        link,
        timeout: config.recv_timeout,
    };
    (sink, stream)
}

/// The half that sends requests.
pub(crate) struct LinkSink<T> {
    link: Arc<Mutex<Link<T>>>,
    output: BytesMut,
    timeout: Option<Duration>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> LinkSink<T> {
    /// Sends a request once the line is silent. This gives up the request before it.
    ///
    /// A request whose answer would have no length is refused before anything is sent.
    pub(crate) async fn send(
        &mut self,
        frame: Frame,
        answer_length: Option<LengthRule>,
    ) -> Result<(), TransportError> {
        self.output.clear();
        append_frame(&frame, &mut self.output)?;
        let request = Request {
            unit_id: frame.unit_id(),
            pdu: frame.pdu,
            answer_length,
        };
        request
            .pending()
            .check_answer_length()
            .map_err(FrameError::from)?;
        let mut request = request.pending().expects_answer().then_some(request);

        within(self.timeout, async {
            loop {
                // Without a budget of its own, a busy task could be told that no input
                // is there when there is.
                let begin = poll_fn(|_| Poll::Ready(self.link.lock().begin(&mut request)));
                let wait = unconstrained(begin).await?;
                if wait.is_zero() {
                    break;
                }
                sleep(wait).await;
            }
            let mut sent = 0;
            poll_fn(|cx| self.link.lock().poll_send(cx, &self.output, &mut sent)).await
        })
        .await
    }
}

/// The half that receives answers.
pub(crate) struct LinkStream<T> {
    link: Arc<Mutex<Link<T>>>,
    timeout: Option<Duration>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> LinkStream<T> {
    /// Waits for the answer to the pending request, or for the fault that ends it.
    pub(crate) async fn recv(&mut self) -> Result<Frame, TransportError> {
        let answer = poll_fn(|cx| self.link.lock().poll_answer(cx));
        within(self.timeout, answer).await
    }
}

async fn within<R>(
    limit: Option<Duration>,
    operation: impl Future<Output = Result<R, TransportError>>,
) -> Result<R, TransportError> {
    match limit {
        Some(limit) => timeout(limit, operation)
            .await
            .unwrap_or(Err(TransportError::Timeout)),
        None => operation.await,
    }
}

/// A request whose answer is due.
struct Request {
    unit_id: u8,
    pdu: Bytes,
    answer_length: Option<LengthRule>,
}

impl Request {
    fn pending(&self) -> PendingRequest<'_> {
        let mut pending = PendingRequest::new(self.unit_id, &self.pdu);
        pending.answer_length = self.answer_length;
        pending
    }
}

struct Link<T> {
    io: T,
    silence: Duration,
    close_on_bad_input: bool,
    /// Set from the moment that sending starts until the answer has come.
    pending: Option<Request>,
    /// What has arrived of the answer.
    input: BytesMut,
    /// When a byte was last sent or received.
    last_byte: Option<Instant>,
    /// Whether the last request to be started still has bytes to send.
    partly_sent: bool,
    closed: bool,
    /// The task that waits for an answer. A stream wakes only the last waker that it
    /// was polled for input with, so the write half has to use this one too.
    reader: Waker,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Link<T> {
    /// Makes `request` the pending one, or returns how long the line must stay silent
    /// first. Until sending starts, all that arrives is dropped.
    fn begin(&mut self, request: &mut Option<Request>) -> Result<Duration, TransportError> {
        if self.partly_sent && self.close_on_bad_input {
            // The peer takes the next bytes for the rest of that request.
            self.close();
        }
        for reads in 0.. {
            if self.closed {
                return Err(TransportError::Disconnected);
            }
            self.drop_unasked()?;
            self.input.clear();
            if reads == READS_PER_TURN {
                return Ok(self.silence.max(PAUSE));
            }
            match self.poll_input() {
                Poll::Ready(result) => result?,
                Poll::Pending => break,
            }
        }
        self.pending = None;

        let silence = self.last_byte.map_or(self.silence, |last| last.elapsed());
        let wait = self.silence.saturating_sub(silence);
        if wait.is_zero() {
            self.pending = request.take();
            self.partly_sent = true;
        }
        Ok(wait)
    }

    fn poll_send(
        &mut self,
        cx: &mut Context<'_>,
        output: &[u8],
        sent: &mut usize,
    ) -> Poll<Result<(), TransportError>> {
        while *sent < output.len() {
            let written = ready!(Pin::new(&mut self.io).poll_write(cx, &output[*sent..]))?;
            if written == 0 {
                return Poll::Ready(Err(io::Error::from(io::ErrorKind::WriteZero).into()));
            }
            *sent += written;
            self.last_byte = Some(Instant::now());
        }
        self.partly_sent = false;
        // On a serial port this waits until the last byte has left.
        ready!(Pin::new(&mut self.io).poll_flush(cx))?;
        self.last_byte = Some(Instant::now());
        Poll::Ready(Ok(()))
    }

    fn poll_answer(&mut self, cx: &mut Context<'_>) -> Poll<Result<Frame, TransportError>> {
        self.reader.clone_from(cx.waker());
        loop {
            if self.closed {
                return Poll::Ready(Err(TransportError::Disconnected));
            }
            self.drop_unasked()?;
            if let Some(answer) = self.take_answer()? {
                return Poll::Ready(Ok(answer));
            }
            ready!(self.poll_input())?;
        }
    }

    /// Reads what is there, for the task that waits for an answer.
    fn poll_input(&mut self) -> Poll<Result<(), TransportError>> {
        self.input.reserve(MAX_RTU_ADU_SIZE);
        let mut cx = Context::from_waker(&self.reader);
        let received = ready!(poll_read_buf(
            Pin::new(&mut self.io),
            &mut cx,
            &mut self.input
        ))?;
        if received == 0 {
            return Poll::Ready(Err(TransportError::Disconnected));
        }
        self.last_byte = Some(Instant::now());
        Poll::Ready(Ok(()))
    }

    /// Takes the answer out of the input, and drops answers from other units.
    fn take_answer(&mut self) -> Result<Option<Frame>, TransportError> {
        while let Some(request) = &self.pending {
            match decode_response(&mut self.input, Some(&request.pending())) {
                Ok(Some(frame)) if frame.unit_id() == request.unit_id => {
                    self.pending = None;
                    return Ok(Some(frame));
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => {
                    // This also drops the input: no request asks for it any more.
                    self.pending = None;
                    if self.close_on_bad_input {
                        self.close();
                        return Err(TransportError::Frame(error));
                    }
                    return Err(TransportError::FrameDropped(error));
                }
            }
        }
        Ok(None)
    }

    /// Drops input that no request has asked for.
    fn drop_unasked(&mut self) -> Result<(), TransportError> {
        if self.pending.is_some() || self.input.is_empty() {
            return Ok(());
        }
        self.input.clear();
        if self.close_on_bad_input {
            self.close();
            let error = "bytes arrived with no RTU request pending";
            return Err(io::Error::new(io::ErrorKind::InvalidData, error).into());
        }
        Ok(())
    }

    /// Ends both halves.
    fn close(&mut self) {
        self.closed = true;
        self.reader.wake_by_ref();
    }
}

#[cfg(test)]
mod tests {
    use rusty_modbus_core::rtu::encode;
    use rusty_modbus_frame::FrameHeader;
    use rusty_modbus_tcp::TcpConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
    use tokio::task::coop;
    use tokio::time::advance;

    use super::*;
    use crate::rtu_tcp::link_config;

    const SILENCE: Duration = Duration::from_micros(2_006);
    const TIMEOUT: Duration = Duration::from_secs(1);
    const SERIAL: LinkConfig = LinkConfig {
        silence: SILENCE,
        close_on_bad_input: false,
        send_timeout: Some(TIMEOUT),
        recv_timeout: Some(TIMEOUT),
    };

    const READ: &[u8] = &[0x03, 0, 0, 0, 1];
    const ECHO: &[u8] = &[0x08, 0, 0, 1, 2, 3];

    fn tcp() -> LinkConfig {
        link_config(&TcpConfig {
            read_timeout: Some(TIMEOUT),
            write_timeout: Some(TIMEOUT),
            ..TcpConfig::default()
        })
    }

    fn adu(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
        let mut adu = [0; MAX_RTU_ADU_SIZE];
        let size = encode(unit_id, pdu, &mut adu).unwrap();
        adu[..size].to_vec()
    }

    /// The answer to [`READ`].
    fn value(value: u8) -> [u8; 4] {
        [0x03, 2, 0, value]
    }

    /// Both halves of a link, and the other end of its byte stream.
    struct Line {
        sink: LinkSink<DuplexStream>,
        stream: LinkStream<DuplexStream>,
        peer: DuplexStream,
    }

    impl Line {
        fn new(config: LinkConfig) -> Self {
            Self::with_capacity(config, 4096)
        }

        fn with_capacity(config: LinkConfig, capacity: usize) -> Self {
            let (io, peer) = duplex(capacity);
            let (sink, stream) = split(io, config);
            Self { sink, stream, peer }
        }

        /// Sends a request to unit 1, and takes it from the other end.
        async fn send(&mut self, pdu: &[u8]) {
            self.send_with(1, pdu, None).await.unwrap();
        }

        async fn send_with(
            &mut self,
            unit_id: u8,
            pdu: &[u8],
            answer_length: Option<LengthRule>,
        ) -> Result<(), TransportError> {
            self.sink.send(frame(unit_id, pdu), answer_length).await?;
            let mut sent = vec![0; pdu.len() + 3];
            self.peer.read_exact(&mut sent).await.unwrap();
            assert_eq!(sent, adu(unit_id, pdu));
            Ok(())
        }

        async fn arrive(&mut self, bytes: &[u8]) {
            self.peer.write_all(bytes).await.unwrap();
        }

        async fn assert_answer(&mut self, pdu: &[u8]) {
            let frame = self.stream.recv().await.unwrap();
            assert_eq!((frame.unit_id(), &frame.pdu[..]), (1, pdu));
        }

        /// Checks that a request and its answer still work.
        async fn assert_works(&mut self) {
            self.send(READ).await;
            self.arrive(&adu(1, &value(77))).await;
            self.assert_answer(&value(77)).await;
        }

        async fn assert_closed(&mut self) {
            let received = self.stream.recv().await;
            assert!(matches!(received, Err(TransportError::Disconnected)));
            let sent = self.sink.send(frame(1, READ), None).await;
            assert!(matches!(sent, Err(TransportError::Disconnected)));
        }

        async fn assert_nothing_sent(&mut self) {
            let mut byte = [0];
            assert!(timeout(TIMEOUT, self.peer.read(&mut byte)).await.is_err());
        }
    }

    fn frame(unit_id: u8, pdu: &[u8]) -> Frame {
        Frame {
            header: FrameHeader::Rtu { unit_id },
            pdu: Bytes::copy_from_slice(pdu),
        }
    }

    /// Frames that cannot be the answer to [`READ`], and the error that each gives.
    fn bad_frames() -> [(Vec<u8>, &'static str); 5] {
        let mut wrong_crc = adu(1, &value(5));
        wrong_crc[6] ^= 1;
        [
            (wrong_crc, "CrcMismatch"),
            (adu(1, &[0x41, 1, 2]), "Indeterminate"),
            (adu(1, &[0x08, 0, 0, 1, 2]), "Indeterminate"),
            (vec![1, 0x14, 252], "InvalidRtuFrameLength { length: 254"),
            // It cannot be passed over, because nothing says where it ends.
            (adu(2, &[0x41, 1, 2]), "Indeterminate"),
        ]
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_split_anywhere_is_one_answer() {
        for config in [SERIAL, tcp()] {
            let answer = adu(1, &value(5));
            for (first, second) in (1..answer.len()).map(|at| answer.split_at(at)) {
                let mut line = Line::new(config);
                line.send(READ).await;
                line.arrive(first).await;
                let ((), answer) = tokio::join!(
                    async {
                        sleep(TIMEOUT / 2).await;
                        line.peer.write_all(second).await.unwrap();
                    },
                    line.stream.recv(),
                );
                assert_eq!(answer.unwrap().pdu[..], value(5));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_may_take_longer_than_one_call_waits() {
        for config in [SERIAL, tcp()] {
            let mut line = Line::new(config);
            line.send(ECHO).await;
            let answer = adu(1, ECHO);
            for byte in &answer[..answer.len() - 1] {
                line.arrive(&[*byte]).await;
                let early = line.stream.recv().await;
                assert!(matches!(early, Err(TransportError::Timeout)));
            }
            line.arrive(&answer[answer.len() - 1..]).await;
            line.assert_answer(ECHO).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_bad_frame_on_serial_ends_only_its_request() {
        for (bad, expected) in bad_frames() {
            // More bytes with the frame, or after it. They could pass for an answer.
            for together in [true, false] {
                let mut line = Line::new(SERIAL);
                line.send(READ).await;
                line.arrive(&bad).await;
                if together {
                    line.arrive(&adu(1, &value(6))).await;
                }

                let error = line.stream.recv().await.unwrap_err();
                assert!(matches!(error, TransportError::FrameDropped(_)));
                assert!(format!("{error:?}").contains(expected), "{error:?}");
                if !together {
                    line.arrive(&adu(1, &value(6))).await;
                }
                let nothing = line.stream.recv().await;
                assert!(matches!(nothing, Err(TransportError::Timeout)));
                line.assert_works().await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_bad_frame_on_tcp_closes_the_connection() {
        for (bad, expected) in bad_frames() {
            let mut line = Line::new(tcp());
            line.send(READ).await;
            line.arrive(&bad).await;
            line.arrive(&adu(1, &value(6))).await;

            let error = line.stream.recv().await.unwrap_err();
            assert!(matches!(error, TransportError::Frame(_)));
            assert!(format!("{error:?}").contains(expected), "{error:?}");
            line.assert_closed().await;
            line.assert_nothing_sent().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_from_before_the_request_are_no_part_of_its_answer() {
        // A whole answer, the start of one, and noise. None has been read yet.
        let answer = adu(1, &value(6));
        for before in [&answer[..], &answer[..3], &[0xFF; 300]] {
            let mut line = Line::new(SERIAL);
            line.arrive(before).await;
            line.assert_works().await;
        }

        let mut line = Line::new(tcp());
        line.arrive(&answer).await;
        let error = line.send_with(1, READ, None).await.unwrap_err();
        assert!(error.to_string().contains("no RTU request pending"));
        line.assert_closed().await;
        line.assert_nothing_sent().await;
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_left_from_an_earlier_answer_are_no_part_of_the_next() {
        let leftover = [adu(1, &value(5)), adu(1, &value(6))].concat();
        for reads_again in [true, false] {
            let mut line = Line::new(SERIAL);
            line.send(READ).await;
            line.arrive(&leftover).await;
            line.assert_answer(&value(5)).await;
            if reads_again {
                let nothing = line.stream.recv().await;
                assert!(matches!(nothing, Err(TransportError::Timeout)));
            }
            line.assert_works().await;
        }

        let mut line = Line::new(tcp());
        line.send(READ).await;
        line.arrive(&leftover).await;
        line.assert_answer(&value(5)).await;
        let error = line.stream.recv().await.unwrap_err();
        assert!(error.to_string().contains("no RTU request pending"));
        line.assert_closed().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_task_drops_old_bytes_too() {
        let mut line = Line::new(SERIAL);
        line.arrive(&adu(1, &value(6))).await;

        let mut send = Box::pin(line.sink.send(frame(1, READ), None));
        let first = poll_fn(|cx| {
            // Use up what the runtime lets one task do before it must wait.
            while let Poll::Ready(turn) = coop::poll_proceed(cx) {
                turn.made_progress();
            }
            Poll::Ready(send.as_mut().poll(cx))
        });
        assert!(first.await.is_pending(), "the old bytes start the silence");
        send.await.unwrap();

        line.arrive(&adu(1, &value(5))).await;
        line.assert_answer(&value(5)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_from_another_unit_is_passed_over() {
        for config in [SERIAL, tcp()] {
            for other in [0, 2, 248, 255] {
                let mut line = Line::new(config);
                line.send(READ).await;
                line.arrive(&adu(other, &value(9))).await;
                line.arrive(&adu(other, &[0x83, 2])).await;
                line.arrive(&adu(1, &value(5))).await;
                line.assert_answer(&value(5)).await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_to_wait_goes_on_after_an_answer_from_another_unit() {
        let mut line = Line::new(SERIAL);
        line.send(READ).await;
        let start = Instant::now();
        let ((), result) = tokio::join!(
            async {
                sleep(TIMEOUT / 2).await;
                line.peer.write_all(&adu(2, &value(9))).await.unwrap();
            },
            line.stream.recv(),
        );
        assert!(matches!(result, Err(TransportError::Timeout)));
        assert_eq!(start.elapsed().as_secs(), TIMEOUT.as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_can_have_the_length_of_its_request_or_a_stated_one() {
        let rule = Some(LengthRule::CountU8 { at: 1 });
        let interface = Some(LengthRule::Fixed(3));
        for config in [SERIAL, tcp()] {
            for (request, answer_length, answer) in [
                (ECHO, None, ECHO),
                (&[0x41, 7], rule, &[0x41, 9, 2, 1, 2][..]),
                (&[0x2B, 0x0D], interface, &[0x2B, 0x0D, 1, 2]),
            ] {
                for answer in [answer, &[request[0] | 0x80, 1]] {
                    let mut line = Line::new(config);
                    line.send_with(1, request, answer_length).await.unwrap();
                    line.arrive(&adu(1, answer)).await;
                    line.assert_answer(answer).await;
                    line.assert_works().await;
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_whose_answer_has_no_length_is_not_sent() {
        for config in [SERIAL, tcp()] {
            for request in [&[0x41, 7][..], &[0x09], &[0x2B, 0x0D], &[0x08, 0, 5, 0, 0]] {
                let mut line = Line::new(config);
                let error = line.send_with(1, request, None).await.unwrap_err();
                assert!(matches!(
                    error,
                    TransportError::Frame(FrameError::IndeterminateRtuFrameLength { .. })
                ));
                line.assert_nothing_sent().await;
                line.assert_works().await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_without_an_answer_is_done_once_sent() {
        for (unit_id, request) in [
            (0, &[0x06, 0, 1, 0, 1][..]),
            (0, &[0x41, 7]),
            (1, &[0x08, 0, 4, 0, 0]),
        ] {
            let mut line = Line::new(SERIAL);
            line.send_with(unit_id, request, None).await.unwrap();
            line.arrive(&adu(unit_id, request)).await;
            let nothing = line.stream.recv().await;
            assert!(matches!(nothing, Err(TransportError::Timeout)));
            line.assert_works().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_for_silence_after_the_last_byte_in_or_out() {
        // The clock of the runtime counts whole milliseconds.
        let after_silence = SILENCE..SILENCE + Duration::from_millis(2);

        let mut line = Line::new(SERIAL);
        let start = Instant::now();
        line.send(READ).await;
        assert_eq!(start.elapsed(), Duration::ZERO, "the line was silent");

        advance(TIMEOUT / 2).await;
        line.arrive(&adu(1, &value(5))).await;
        line.assert_answer(&value(5)).await;
        let start = Instant::now();
        line.send(READ).await;
        assert!(after_silence.contains(&start.elapsed()), "after an answer");

        let start = Instant::now();
        line.send(READ).await;
        assert!(after_silence.contains(&start.elapsed()), "after a request");

        // A byte in the middle of the wait starts it again.
        let start = Instant::now();
        let ((), sent) = tokio::join!(
            async {
                sleep(SILENCE / 2).await;
                line.peer.write_all(&[0xFF]).await.unwrap();
            },
            line.sink.send(frame(1, READ), None),
        );
        sent.unwrap();
        assert!(start.elapsed() >= SILENCE / 2 + SILENCE);

        advance(SILENCE).await;
        let start = Instant::now();
        line.sink.send(frame(1, READ), None).await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO, "the line was silent");
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_sent_on_a_line_that_is_never_silent() {
        let mut line = Line::new(SERIAL);
        line.arrive(&[0xFF]).await;
        let noise = async {
            loop {
                sleep(SILENCE / 2).await;
                line.peer.write_all(&[0xFF]).await.unwrap();
            }
        };
        tokio::select! {
            () = noise => {}
            sent = line.sink.send(frame(1, READ), None) => {
                assert!(matches!(sent, Err(TransportError::Timeout)));
            }
        }
        line.assert_nothing_sent().await;
        line.assert_works().await;
    }

    #[tokio::test(start_paused = true)]
    async fn input_without_end_does_not_hold_up_the_task() {
        let endless = tokio::io::join(tokio::io::repeat(0xFF), tokio::io::sink());
        let (mut sink, _stream) = split(endless, SERIAL);
        let sent = sink.send(frame(1, READ), None).await;
        assert!(matches!(sent, Err(TransportError::Timeout)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_answer_to_a_request_that_was_given_up_is_dropped() {
        let mut line = Line::new(SERIAL);
        line.send(READ).await;

        // It comes while the next request waits for the line to be silent.
        let late = async {
            sleep(SILENCE / 2).await;
            line.peer.write_all(&adu(1, &value(6))).await.unwrap();
            let mut request = [0; 8];
            line.peer.read_exact(&mut request).await.unwrap();
            line.peer.write_all(&adu(1, &value(5))).await.unwrap();
        };
        let ((), sent, answer) = tokio::join!(
            late,
            line.sink.send(frame(1, READ), None),
            line.stream.recv(),
        );
        sent.unwrap();
        assert_eq!(answer.unwrap().pdu[..], value(5));
    }

    #[tokio::test(start_paused = true)]
    async fn the_start_of_an_answer_to_a_request_that_was_given_up_is_dropped() {
        for config in [SERIAL, tcp()] {
            let mut line = Line::new(config);
            line.send(READ).await;
            line.arrive(&adu(1, &value(6))[..3]).await;
            let early = line.stream.recv().await;
            assert!(matches!(early, Err(TransportError::Timeout)));
            line.assert_works().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_reader_still_wakes_after_a_request_starts() {
        let mut line = Line::new(SERIAL);
        let start = Instant::now();
        let reader = tokio::spawn(async move { line.stream.recv().await });
        tokio::task::yield_now().await;

        line.sink.send(frame(1, READ), None).await.unwrap();
        line.peer.write_all(&adu(1, &value(5))).await.unwrap();
        assert_eq!(reader.await.unwrap().unwrap().pdu[..], value(5));
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_sent_in_part_closes_tcp_but_not_serial() {
        for config in [SERIAL, tcp()] {
            let mut line = Line::with_capacity(config, 5);
            let sent = line.sink.send(frame(1, READ), None).await;
            assert!(matches!(sent, Err(TransportError::Timeout)));

            let mut part = [0; 5];
            line.peer.read_exact(&mut part).await.unwrap();
            assert_eq!(part, adu(1, READ)[..5]);
            if config.close_on_bad_input {
                let reader = tokio::spawn(async move { line.stream.recv().await });
                tokio::task::yield_now().await;
                let start = Instant::now();
                let sent = line.sink.send(frame(1, READ), None).await;
                assert!(matches!(sent, Err(TransportError::Disconnected)));
                let received = reader.await.unwrap();
                assert!(matches!(received, Err(TransportError::Disconnected)));
                assert_eq!(start.elapsed(), Duration::ZERO);
            } else {
                let mut request = [0; 8];
                let (sent, _) = tokio::join!(
                    line.sink.send(frame(1, READ), None),
                    line.peer.read_exact(&mut request),
                );
                sent.unwrap();
                assert_eq!(request, adu(1, READ)[..]);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_the_stream_ends_both_halves() {
        for config in [SERIAL, tcp()] {
            let mut line = Line::new(config);
            line.send(READ).await;
            line.peer.shutdown().await.unwrap();
            line.assert_closed().await;
        }
    }
}
