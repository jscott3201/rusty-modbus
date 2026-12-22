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
use rusty_modbus_frame::{Frame, FrameError, FrameHeader};
use rusty_modbus_tcp::TransportError;
use rusty_modbus_types::MAX_RTU_ADU_SIZE;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::unconstrained;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::io::poll_read_buf;

/// How often the write half reads in a row. If more is there, other tasks go first.
const READS_PER_TURN: usize = 32;
const PAUSE: Duration = Duration::from_millis(1);

/// What differs between a serial line and a TCP connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkConfig {
    /// How long the line must be silent before a request.
    pub silence: Duration,
    /// How long one byte takes to leave after it was written.
    pub character_time: Duration,
    /// Whether bad input ends the stream. A serial line goes on instead.
    pub close_on_bad_input: bool,
    /// The time limit for the wait for silence and for writing the request.
    pub send_timeout: Option<Duration>,
    /// The time limit for one call to [`LinkStream::recv`].
    pub recv_timeout: Option<Duration>,
}

/// Splits `io` into a half that sends requests and one that receives their answers.
pub(crate) fn split<T>(io: T, config: LinkConfig) -> (LinkSink<T>, LinkStream<T>) {
    let link = Arc::new(Mutex::new(Link {
        io: Some(io),
        silence: config.silence,
        character_time: config.character_time,
        close_on_bad_input: config.close_on_bad_input,
        pending: None,
        input: BytesMut::with_capacity(2 * MAX_RTU_ADU_SIZE),
        last_byte: None,
        partly_sent: false,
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
    /// It returns when the last byte has left, by the character time.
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
            frame,
            answer_length,
        };
        request
            .pending()
            .check_answer_length()
            .map_err(FrameError::from)?;
        let mut request = request.pending().expects_answer().then_some(request);

        let end = within(self.timeout, async {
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
        .await?;
        // Even a wait for a time in the past can take a millisecond.
        if end > Instant::now() {
            sleep_until(end).await;
        }
        Ok(())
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
    frame: Frame,
    answer_length: Option<LengthRule>,
}

impl Request {
    fn pending(&self) -> PendingRequest<'_> {
        let mut pending = PendingRequest::new(self.frame.unit_id(), &self.frame.pdu);
        pending.answer_length = self.answer_length;
        pending
    }

    /// Gives the answer the header of this request. The caller may have moved on to
    /// another request before it sees the answer, and can tell by the header.
    fn answer(&self, pdu: Bytes) -> Frame {
        let mut header = self.frame.header;
        if let FrameHeader::Mbap(header) = &mut header {
            let length = u16::try_from(1 + pdu.len()).unwrap_or(u16::MAX);
            header.length.set(length);
        }
        Frame { header, pdu }
    }
}

struct Link<T> {
    /// The stream, until something ends it.
    io: Option<T>,
    silence: Duration,
    character_time: Duration,
    close_on_bad_input: bool,
    /// Set from the moment that sending starts until the answer has come.
    pending: Option<Request>,
    /// What has arrived of the answer.
    input: BytesMut,
    /// When the last byte was received or has left. Bytes that were written but are
    /// still leaving put this into the future.
    last_byte: Option<Instant>,
    /// Whether the last request to be started still has bytes to send.
    partly_sent: bool,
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
            self.drop_unasked()?;
            self.input.clear();
            if reads == READS_PER_TURN {
                self.pending = None;
                return Ok(self.silence.max(PAUSE));
            }
            match self.poll_input() {
                Poll::Ready(result) => result?,
                Poll::Pending => break,
            }
        }
        self.pending = None;

        let wait = self.last_byte.map_or(Duration::ZERO, |last| {
            (last + self.silence).saturating_duration_since(Instant::now())
        });
        if wait.is_zero() {
            self.pending = request.take();
            self.partly_sent = true;
        }
        Ok(wait)
    }

    /// Writes the rest of `output`, and returns when its last byte has left.
    ///
    /// This does not flush. On a serial port that blocks the thread until the bytes have
    /// left, or does nothing, depending on the system.
    fn poll_send(
        &mut self,
        cx: &mut Context<'_>,
        output: &[u8],
        sent: &mut usize,
    ) -> Poll<Result<Instant, TransportError>> {
        while *sent < output.len() {
            let Some(io) = &mut self.io else {
                return Poll::Ready(Err(TransportError::Disconnected));
            };
            let written = ready!(Pin::new(io).poll_write(cx, &output[*sent..]))?;
            if written == 0 {
                return Poll::Ready(Err(io::Error::from(io::ErrorKind::WriteZero).into()));
            }
            let characters = u32::try_from(written).unwrap_or(u32::MAX);
            self.last_byte = Some(self.last_byte_or_now() + self.character_time * characters);
            *sent += written;
        }
        self.partly_sent = false;
        Poll::Ready(Ok(self.last_byte_or_now()))
    }

    fn poll_answer(&mut self, cx: &mut Context<'_>) -> Poll<Result<Frame, TransportError>> {
        self.reader.clone_from(cx.waker());
        loop {
            self.drop_unasked()?;
            if let Some(answer) = self.take_answer()? {
                return Poll::Ready(Ok(answer));
            }
            ready!(self.poll_input())?;
        }
    }

    /// Reads what is there, for the task that waits for an answer.
    fn poll_input(&mut self) -> Poll<Result<(), TransportError>> {
        let Some(io) = &mut self.io else {
            return Poll::Ready(Err(TransportError::Disconnected));
        };
        self.input.reserve(MAX_RTU_ADU_SIZE);
        let mut cx = Context::from_waker(&self.reader);
        let error = match ready!(poll_read_buf(Pin::new(io), &mut cx, &mut self.input)) {
            Ok(1..) => {
                self.last_byte = Some(self.last_byte_or_now());
                return Poll::Ready(Ok(()));
            }
            Ok(0) => TransportError::Disconnected,
            Err(error) => error.into(),
        };
        self.close();
        Poll::Ready(Err(error))
    }

    /// The time of the last byte, if it still has to leave, or else now.
    fn last_byte_or_now(&self) -> Instant {
        let now = Instant::now();
        self.last_byte.map_or(now, |last| last.max(now))
    }

    /// Takes the answer out of the input, and drops answers from other units.
    fn take_answer(&mut self) -> Result<Option<Frame>, TransportError> {
        while let Some(request) = &self.pending {
            match decode_response(&mut self.input, Some(&request.pending())) {
                Ok(Some(frame)) if frame.unit_id() == request.frame.unit_id() => {
                    let answer = request.answer(frame.pdu);
                    self.pending = None;
                    return Ok(Some(answer));
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => {
                    let request = request.frame.header;
                    // This also drops the input: no request asks for it any more.
                    self.pending = None;
                    if self.close_on_bad_input {
                        self.close();
                        return Err(TransportError::Frame(error));
                    }
                    return Err(TransportError::FrameDropped { request, error });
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

    /// Closes the stream, which ends both halves.
    fn close(&mut self) {
        self.io = None;
        self.pending = None;
        self.input.clear();
        self.reader.wake_by_ref();
    }
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;
    use rusty_modbus_core::rtu::encode;
    use rusty_modbus_tcp::TcpConfig;
    use rusty_modbus_types::MbapHeader;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, ReadBuf, duplex};
    use tokio::task::coop;
    use tokio::time::advance;

    use super::*;
    use crate::rtu_tcp::link_config;

    const SILENCE: Duration = Duration::from_micros(2_006);
    const TIMEOUT: Duration = Duration::from_secs(1);
    const SERIAL: LinkConfig = LinkConfig {
        silence: SILENCE,
        character_time: Duration::from_micros(573),
        close_on_bad_input: false,
        send_timeout: Some(TIMEOUT),
        recv_timeout: Some(TIMEOUT),
    };

    /// A serial line so slow that the clock of the runtime, which counts whole
    /// milliseconds, has every time exactly. A request for a read takes 80 ms.
    const SLOW: LinkConfig = LinkConfig {
        silence: ms(35),
        character_time: ms(10),
        ..SERIAL
    };

    const fn ms(time: u64) -> Duration {
        Duration::from_millis(time)
    }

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

    /// A port that must not be flushed.
    struct Port(DuplexStream);

    impl AsyncRead for Port {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buffer)
        }
    }

    impl AsyncWrite for Port {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, bytes)
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            panic!("a serial port blocks the thread here");
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            unreachable!("the link drops the stream");
        }
    }

    /// Both halves of a link, and the other end of its byte stream.
    struct Line {
        sink: LinkSink<Port>,
        stream: LinkStream<Port>,
        peer: DuplexStream,
    }

    impl Line {
        fn new(config: LinkConfig) -> Self {
            Self::with_capacity(config, 4096)
        }

        fn with_capacity(config: LinkConfig, capacity: usize) -> Self {
            let (io, peer) = duplex(capacity);
            let (sink, stream) = split(Port(io), config);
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

        /// Sends a request, and returns how long it took until the first byte came out.
        async fn time_to_send(&mut self) -> Duration {
            let start = Instant::now();
            let (sent, time) = tokio::join!(self.sink.send(frame(1, READ), None), async {
                Self::take_request(&mut self.peer).await;
                start.elapsed()
            });
            sent.unwrap();
            time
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
            self.assert_peer_sees_the_end().await;
        }

        /// Both halves still exist, so this is not because they were dropped.
        async fn assert_peer_sees_the_end(&mut self) {
            let end = timeout(TIMEOUT, self.peer.read(&mut [0])).await;
            assert_eq!(end.expect("the stream is still open").unwrap(), 0);
        }

        /// Takes a request for a read from the other end.
        async fn take_request(peer: &mut DuplexStream) {
            let mut request = [0; 8];
            peer.read_exact(&mut request).await.unwrap();
            assert_eq!(request, adu(1, READ)[..]);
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
                assert!(matches!(error, TransportError::FrameDropped { .. }));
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
        let mut line = Line::new(SLOW);
        assert_eq!(line.time_to_send().await, ms(0), "the line was silent");
        assert_eq!(line.time_to_send().await, ms(35), "after a request");

        advance(TIMEOUT / 2).await;
        line.arrive(&adu(1, &value(5))).await;
        line.assert_answer(&value(5)).await;
        assert_eq!(line.time_to_send().await, ms(35), "after an answer");

        // A byte in the middle of the wait starts it again.
        let start = Instant::now();
        let ((), sent, answer) = tokio::join!(
            async {
                sleep(ms(20)).await;
                line.peer.write_all(&[0xFF]).await.unwrap();
                Line::take_request(&mut line.peer).await;
                assert_eq!(start.elapsed(), ms(20 + 35));
                line.peer.write_all(&adu(1, &value(5))).await.unwrap();
            },
            line.sink.send(frame(1, READ), None),
            line.stream.recv(),
        );
        sent.unwrap();
        answer.unwrap();

        advance(SLOW.silence).await;
        assert_eq!(line.time_to_send().await, ms(0), "the line was silent");
    }

    #[tokio::test(start_paused = true)]
    async fn sending_ends_when_the_last_byte_has_left() {
        let mut line = Line::new(SLOW);
        let start = Instant::now();
        // The answer can be read before that. An adapter may be faster than its rate.
        let (sent, answer, ()) = tokio::join!(
            async {
                line.sink.send(frame(1, READ), None).await.unwrap();
                start.elapsed()
            },
            async {
                line.stream.recv().await.unwrap();
                start.elapsed()
            },
            async {
                Line::take_request(&mut line.peer).await;
                line.peer.write_all(&adu(1, &value(5))).await.unwrap();
            },
        );
        assert_eq!((sent, answer), (ms(80), ms(0)));
        assert_eq!(line.time_to_send().await, ms(35));
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_that_were_written_late_leave_late() {
        // The port takes five bytes, and the other three after a pause.
        for (pause, end) in [(20, 80), (200, 230)] {
            let mut line = Line::with_capacity(SLOW, 5);
            let start = Instant::now();
            let (sent, ()) = tokio::join!(line.sink.send(frame(1, READ), None), async {
                sleep(ms(pause)).await;
                Line::take_request(&mut line.peer).await;
            });
            sent.unwrap();
            assert_eq!(start.elapsed(), ms(end));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_for_one_that_was_cancelled_while_it_left() {
        let mut line = Line::new(SLOW);
        let start = Instant::now();
        let cancelled = timeout(ms(30), line.sink.send(frame(1, READ), None)).await;
        assert!(cancelled.is_err());
        Line::take_request(&mut line.peer).await;

        let (sent, ()) = tokio::join!(line.sink.send(frame(1, READ), None), async {
            Line::take_request(&mut line.peer).await;
            assert_eq!(start.elapsed(), ms(80 + 35));
        });
        sent.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_limit_does_not_count_the_time_to_leave() {
        let mut line = Line::new(LinkConfig {
            send_timeout: Some(ms(40)),
            ..SLOW
        });
        for _ in 0..2 {
            line.send(READ).await;
        }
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
        let mut line = Line::new(SLOW);
        line.send(READ).await;

        // It comes while the next request waits for the line to be silent.
        let late = async {
            sleep(SLOW.silence / 2).await;
            line.peer.write_all(&adu(1, &value(6))).await.unwrap();
            Line::take_request(&mut line.peer).await;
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
        let reader = tokio::spawn(async move { line.stream.recv().await });
        tokio::task::yield_now().await;

        line.sink.send(frame(1, READ), None).await.unwrap();
        let start = Instant::now();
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
                let end = timeout(TIMEOUT, line.peer.read(&mut [0])).await;
                assert_eq!(end.expect("the stream is still open").unwrap(), 0);
            } else {
                line.time_to_send().await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_was_written_in_two_parts_leaves_tcp_open() {
        let mut line = Line::with_capacity(tcp(), 5);
        for _ in 0..3 {
            line.time_to_send().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_the_peer_left_no_room_for_closes_tcp() {
        let mut line = Line::with_capacity(tcp(), 8);
        line.sink.send(frame(1, READ), None).await.unwrap();
        let sent = line.sink.send(frame(1, READ), None).await;
        assert!(matches!(sent, Err(TransportError::Timeout)));

        // That one counts as sent in part, although no byte of it went out.
        Line::take_request(&mut line.peer).await;
        let sent = line.sink.send(frame(1, READ), None).await;
        assert!(matches!(sent, Err(TransportError::Disconnected)));
        line.assert_closed().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_and_a_bad_frame_have_the_header_of_their_request() {
        let mbap = FrameHeader::Mbap(MbapHeader::new(7, 1, 5));
        for config in [SERIAL, tcp()] {
            let mut line = Line::new(config);
            let mut request = frame(1, READ);
            request.header = mbap;
            line.sink.send(request.clone(), None).await.unwrap();
            line.arrive(&adu(1, &value(5))).await;
            let answer = line.stream.recv().await.unwrap();
            let FrameHeader::Mbap(header) = answer.header else {
                panic!("{answer:?}");
            };
            assert_eq!((header.transaction_id.get(), header.unit_id), (7, 1));
            assert_eq!(usize::from(header.pdu_length()), answer.pdu.len());
            Line::take_request(&mut line.peer).await;

            line.send(READ).await;
            line.arrive(&adu(1, &value(5))).await;
            let answer = line.stream.recv().await.unwrap();
            assert!(matches!(answer.header, FrameHeader::Rtu { unit_id: 1 }));
        }

        let mut line = Line::new(SERIAL);
        let mut request = frame(1, READ);
        request.header = mbap;
        line.sink.send(request, None).await.unwrap();
        line.arrive(&bad_frames()[0].0).await;
        let error = line.stream.recv().await.unwrap_err();
        let TransportError::FrameDropped { request, .. } = error else {
            panic!("{error:?}");
        };
        let FrameHeader::Mbap(header) = request else {
            panic!("{request:?}");
        };
        assert_eq!(header.transaction_id.get(), 7);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_line_keeps_no_bytes() {
        let mut line = Line::new(SERIAL);
        let ((), nothing) = tokio::join!(
            async {
                for _ in 0..1_000 {
                    line.peer.write_all(&[0xFF; 100]).await.unwrap();
                }
            },
            line.stream.recv(),
        );
        assert!(matches!(nothing, Err(TransportError::Timeout)));
        let held = line.stream.link.lock().input.capacity();
        assert!(held <= 4 * MAX_RTU_ADU_SIZE, "{held}");
        line.assert_works().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_was_given_up_gets_no_answer_out_of_a_long_input() {
        // The write half cannot read all of this in one turn.
        let late = adu(1, &value(6)).repeat(READS_PER_TURN * MAX_RTU_ADU_SIZE);
        let mut line = Line::with_capacity(SERIAL, late.len());
        line.send(READ).await;
        line.arrive(&late).await;

        let ((), sent, answer) = tokio::join!(
            async {
                Line::take_request(&mut line.peer).await;
                line.peer.write_all(&adu(1, &value(5))).await.unwrap();
            },
            line.sink.send(frame(1, READ), None),
            line.stream.recv(),
        );
        sent.unwrap();
        assert_eq!(answer.unwrap().pdu[..], value(5));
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

    /// The clock of the runtime rounds a wait up to a whole millisecond, so waiting for
    /// a time that has already come still takes time.
    #[tokio::test(start_paused = true)]
    async fn sending_over_tcp_does_not_wait() {
        advance(Duration::from_micros(300)).await;
        let mut line = Line::new(tcp());

        let sent = line.sink.send(frame(1, READ), None).now_or_never();

        assert!(matches!(sent, Some(Ok(()))), "{sent:?}");
    }
}
