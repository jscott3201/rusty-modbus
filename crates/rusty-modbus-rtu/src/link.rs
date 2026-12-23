//! One request at a time over a byte stream: a serial port or RTU-over-TCP.
//!
//! RTU has no request number, so an answer that comes too late looks like the answer to
//! the next request. The link therefore keeps a request pending until its answer has come
//! or the time for it has ended, and after any fault it lets nothing out until an old
//! answer can no longer come. A serial line waits for silence, and a TCP connection
//! closes. The rules are those of ADR 0012.
//!
//! The two halves share the stream and the state of the line.

use std::future::poll_fn;
use std::io;
use std::pin::{Pin, pin};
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
use tokio::time::{Instant, Sleep, sleep_until, timeout};
use tokio_util::io::poll_read_buf;

/// How often one half reads in a row. If more is there, other tasks go first.
const READS_PER_TURN: usize = 32;
const PAUSE: Duration = Duration::from_millis(1);

/// Stands for no limit. A few of these can be added to the time of today.
const NO_LIMIT: Duration = Duration::from_hours(10 * 365 * 24);

/// What differs between a serial line and a TCP connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkConfig {
    /// How long the line must be silent before a request.
    pub silence: Duration,
    /// How long the line must be silent after a fault. Without this, a fault closes the
    /// stream.
    pub quiet: Option<Duration>,
    /// How long the next request waits after one that gets no answer.
    pub turnaround: Duration,
    /// How long one byte takes to leave after it was written.
    pub character_time: Duration,
    /// How long writing a request may take, on top of the time that its bytes need to
    /// leave.
    pub write_timeout: Option<Duration>,
    /// How long an answer may take, from the end of sending.
    pub response_timeout: Option<Duration>,
}

/// Splits `io` into a half that sends requests and one that receives their answers.
pub(crate) fn split<T>(io: T, config: LinkConfig) -> (LinkSink<T>, LinkStream<T>) {
    let limit = |time: Option<Duration>| time.unwrap_or(NO_LIMIT).min(NO_LIMIT);
    let quiet = config.quiet.map(|quiet| quiet.min(NO_LIMIT));
    let turnaround = config.turnaround.min(NO_LIMIT);
    let response_timeout = limit(config.response_timeout);
    let link = Arc::new(Mutex::new(Link {
        io: Some(io),
        silence: config.silence,
        quiet,
        turnaround,
        character_time: config.character_time,
        response_timeout,
        line: Line::Idle {
            gap: config.silence,
            not_before: None,
        },
        input: BytesMut::with_capacity(2 * MAX_RTU_ADU_SIZE),
        last_byte: None,
        reader: Waker::noop().clone(),
        writer: None,
    }));
    let sink = LinkSink {
        link: Arc::clone(&link),
        output: BytesMut::new(),
        line_timeout: (response_timeout + quiet.unwrap_or_default()).max(turnaround),
        write_timeout: limit(config.write_timeout),
        character_time: config.character_time,
    };
    (sink, LinkStream { link })
}

/// The half that sends requests.
pub(crate) struct LinkSink<T> {
    link: Arc<Mutex<Link<T>>>,
    output: BytesMut,
    /// The longest time that a request waits for the line.
    line_timeout: Duration,
    write_timeout: Duration,
    character_time: Duration,
}

impl<T: AsyncRead + AsyncWrite + Unpin> LinkSink<T> {
    /// Sends a request once the line is free. It returns when the last byte has left, by
    /// the character time.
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

        let limit = Instant::now() + self.line_timeout;
        run(|waker| self.link.lock().begin(limit, waker)).await?;

        let sending = Sending(&self.link);
        let characters = u32::try_from(self.output.len()).unwrap_or(u32::MAX);
        let write_timeout = self.write_timeout + self.character_time * characters;
        let mut sent = 0;
        let write = poll_fn(|cx| self.link.lock().poll_send(cx, &self.output, &mut sent));
        timeout(write_timeout, write)
            .await
            .unwrap_or(Err(TransportError::Timeout))?;
        let end = self.link.lock().sent(request);
        drop(sending);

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
}

impl<T: AsyncRead + AsyncWrite + Unpin> LinkStream<T> {
    /// Waits for the answer to the pending request, or for the fault that ends it. With
    /// no request pending, this waits without a limit.
    pub(crate) async fn recv(&mut self) -> Result<Frame, TransportError> {
        run(|waker| self.link.lock().receive(waker)).await
    }
}

/// What one half does next.
enum Step<R> {
    Done(R),
    /// Ask again at this time, if there is one, or when something wakes the task.
    Wait(Option<Instant>),
}

/// Repeats `step` until it is done.
async fn run<R>(
    mut step: impl FnMut(&Waker) -> Result<Step<R>, TransportError>,
) -> Result<R, TransportError> {
    let mut timer = pin!(None::<Sleep>);
    // Without a budget of its own, a busy task could be told that no input is there when
    // there is.
    unconstrained(poll_fn(|cx| {
        loop {
            let until = match step(cx.waker())? {
                Step::Done(result) => return Poll::Ready(Ok(result)),
                Step::Wait(until) => until,
            };
            if timer.as_ref().as_pin_ref().map(|timer| timer.deadline()) != until {
                timer.set(until.map(sleep_until));
            }
            match timer.as_mut().as_pin_mut() {
                Some(timer) => ready!(timer.poll(cx)),
                None => return Poll::Pending,
            }
        }
    }))
    .await
}

/// A request that has been sent, or will be.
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

/// What the next request has to wait for.
enum Line {
    /// Silence of `gap` since the last byte, and `not_before`. All that arrives is
    /// dropped.
    Idle {
        gap: Duration,
        not_before: Option<Instant>,
    },
    /// The end of sending. [`Sending`] ends this state, whatever happens.
    Sending,
    /// The answer to this request, or the end of the time for it.
    Waiting(Request, Instant),
}

struct Link<T> {
    /// The stream, until something ends it.
    io: Option<T>,
    silence: Duration,
    quiet: Option<Duration>,
    turnaround: Duration,
    character_time: Duration,
    response_timeout: Duration,
    line: Line,
    /// What has arrived of the answer.
    input: BytesMut,
    /// When the last byte was received or has left. Bytes that were written but are
    /// still leaving put this into the future.
    last_byte: Option<Instant>,
    /// The task that waits for an answer. A stream wakes only the last waker that it
    /// was polled for input with, so the write half has to use this one too.
    reader: Waker,
    /// The task that waits for the line to become free.
    writer: Option<Waker>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> Link<T> {
    /// Takes the line for a request, or tells when it may become free.
    fn begin(&mut self, limit: Instant, waker: &Waker) -> Result<Step<()>, TransportError> {
        self.writer = None;
        loop {
            // The caller has moved on from that request, so its result goes to nobody.
            let given_up = matches!(self.line, Line::Waiting(..));
            match self.read() {
                Ok(Step::Wait(_)) => break,
                Err(error) if !given_up => return Err(error),
                Ok(Step::Done(_)) | Err(_) => {}
            }
        }

        let free = match (&self.line, self.quiet) {
            (Line::Idle { gap, not_before }, _) => {
                self.last_byte.map(|last| last + *gap).max(*not_before)
            }
            (Line::Waiting(_, deadline), Some(quiet)) => Some(*deadline + quiet),
            (Line::Waiting(..), None) => {
                self.close();
                return Err(TransportError::Disconnected);
            }
            // Only if a future that was sending is neither polled nor dropped.
            (Line::Sending, _) => return Err(TransportError::LineBusy),
        };
        let now = Instant::now();
        // If there is more input than one turn reads, its last byte came just now.
        match free {
            Some(free) if free > now => {
                if limit <= now {
                    return Err(TransportError::LineBusy);
                }
                self.writer = Some(waker.clone());
                Ok(Step::Wait(Some(free.min(limit))))
            }
            _ => {
                self.line = Line::Sending;
                Ok(Step::Done(()))
            }
        }
    }

    /// Writes the rest of `output`.
    ///
    /// This does not flush. On a serial port that blocks the thread until the bytes have
    /// left, or does nothing, depending on the system.
    fn poll_send(
        &mut self,
        cx: &mut Context<'_>,
        output: &[u8],
        sent: &mut usize,
    ) -> Poll<Result<(), TransportError>> {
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
        Poll::Ready(Ok(()))
    }

    fn receive(&mut self, waker: &Waker) -> Result<Step<Frame>, TransportError> {
        self.reader.clone_from(waker);
        self.read()
    }

    /// Reads what is there, and returns the result of the pending request if it has one.
    /// Otherwise this tells when to read again if nothing arrives before.
    fn read(&mut self) -> Result<Step<Frame>, TransportError> {
        if matches!(self.line, Line::Sending) {
            return Ok(Step::Wait(None));
        }
        let mut again = None;
        for reads in 0.. {
            self.drop_unasked()?;
            if let Some(answer) = self.take_answer()? {
                return Ok(Step::Done(answer));
            }
            if reads == READS_PER_TURN {
                again = Some(Instant::now() + PAUSE);
                break;
            }
            match self.poll_input() {
                Poll::Ready(result) => result?,
                Poll::Pending => break,
            }
        }

        // All that has arrived was looked at before the time counts as over.
        if let Line::Waiting(request, deadline) = &self.line {
            let (request, deadline) = (request.frame.header, *deadline);
            if deadline <= Instant::now() {
                self.fail(deadline);
                return Err(TransportError::NoAnswer { request });
            }
            again = Some(again.map_or(deadline, |again| again.min(deadline)));
        }
        Ok(Step::Wait(again))
    }

    /// Reads once, for the task that waits for an answer.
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

    /// Takes the answer out of the input, and drops answers from other units.
    fn take_answer(&mut self) -> Result<Option<Frame>, TransportError> {
        while let Line::Waiting(request, deadline) = &self.line {
            let pending = request.pending();
            let error = match decode_response(&mut self.input, Some(&pending)) {
                Ok(None) => break,
                Ok(Some(frame)) if frame.unit_id() != pending.unit_id => continue,
                Ok(Some(frame)) => match pending.check_answer(&frame.pdu) {
                    Ok(()) => {
                        let answer = request.answer(frame.pdu);
                        self.set_idle(self.silence, None);
                        return Ok(Some(answer));
                    }
                    Err(error) => error.into(),
                },
                Err(error) => error,
            };
            let (request, deadline) = (request.frame.header, *deadline);
            self.fail(deadline);
            return Err(if self.io.is_some() {
                TransportError::FrameDropped { request, error }
            } else {
                TransportError::Frame(error)
            });
        }
        Ok(None)
    }

    /// Drops input that no request has asked for.
    fn drop_unasked(&mut self) -> Result<(), TransportError> {
        let Line::Idle { gap, .. } = &mut self.line else {
            return Ok(());
        };
        if self.input.is_empty() {
            return Ok(());
        }
        self.input.clear();
        if let Some(quiet) = self.quiet {
            *gap = quiet;
            return Ok(());
        }
        self.close();
        let error = "bytes arrived with no RTU request pending";
        Err(io::Error::new(io::ErrorKind::InvalidData, error).into())
    }
}

impl<T> Link<T> {
    /// The time of the last byte, if it still has to leave, or else now.
    fn last_byte_or_now(&self) -> Instant {
        let now = Instant::now();
        self.last_byte.map_or(now, |last| last.max(now))
    }

    /// Makes `request` the pending one, now that all of it is written. Returns when its
    /// last byte has left.
    fn sent(&mut self, request: Request) -> Instant {
        let end = self.last_byte_or_now();
        if request.pending().expects_answer() {
            self.line = Line::Waiting(request, end + self.response_timeout);
        } else {
            self.set_idle(self.silence, Some(end + self.turnaround));
        }
        // The read half does not read during sending, and has to know the time limit.
        self.reader.wake_by_ref();
        end
    }

    /// Ends the pending request, whose answer can still come until `deadline`.
    fn fail(&mut self, deadline: Instant) {
        match self.quiet {
            Some(quiet) => self.set_idle(quiet, Some(deadline + quiet)),
            None => self.close(),
        }
    }

    fn set_idle(&mut self, gap: Duration, not_before: Option<Instant>) {
        self.line = Line::Idle { gap, not_before };
        if let Some(writer) = self.writer.take() {
            writer.wake();
        }
    }

    /// Closes the stream, which ends both halves.
    fn close(&mut self) {
        self.io = None;
        self.input.clear();
        self.set_idle(self.silence, None);
        self.reader.wake_by_ref();
    }
}

/// Lasts while a request is written. If that stops partway, the request has failed.
struct Sending<'a, T>(&'a Mutex<Link<T>>);

impl<T> Drop for Sending<'_, T> {
    fn drop(&mut self) {
        let mut link = self.0.lock();
        if matches!(link.line, Line::Sending) {
            let deadline = link.last_byte_or_now() + link.response_timeout;
            link.fail(deadline);
            link.reader.wake_by_ref();
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;
    use rusty_modbus_core::rtu::encode;
    use rusty_modbus_tcp::TcpConfig;
    use rusty_modbus_types::MbapHeader;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, ReadBuf, duplex};
    use tokio::task::{JoinHandle, coop};
    use tokio::time::{advance, sleep};

    use super::*;
    use crate::rtu_tcp::link_config;

    const TIMEOUT: Duration = Duration::from_secs(1);
    /// The write timeout of [`tcp`].
    const WRITE_TIMEOUT: Duration = ms(400);
    const QUIET: Duration = ms(200);
    const TURNAROUND: Duration = ms(100);
    const SERIAL: LinkConfig = LinkConfig {
        silence: Duration::from_micros(2_006),
        quiet: Some(QUIET),
        turnaround: TURNAROUND,
        character_time: Duration::from_micros(573),
        write_timeout: Some(TIMEOUT),
        response_timeout: Some(TIMEOUT),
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
            write_timeout: Some(WRITE_TIMEOUT),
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
            let send = async { self.sink.send(frame(1, READ), None).await.unwrap() };
            let ((), time) = tokio::join!(send, async {
                Self::take_request(&mut self.peer).await;
                start.elapsed()
            });
            time
        }

        async fn arrive(&mut self, bytes: &[u8]) {
            self.peer.write_all(bytes).await.unwrap();
        }

        /// Waits for this long, and checks that nothing goes to the reader.
        async fn assert_nothing_received(&mut self, time: Duration) {
            let received = timeout(time, self.stream.recv()).await;
            assert!(received.is_err(), "{received:?}");
        }

        /// Receives in a task of its own, as a client does.
        fn spawn_reader(&self) -> JoinHandle<Result<Frame, TransportError>> {
            let link = Arc::clone(&self.stream.link);
            tokio::spawn(async move { LinkStream { link }.recv().await })
        }

        /// Waits until the time for the answer has ended.
        async fn assert_no_answer(&mut self) {
            let received = self.stream.recv().await;
            assert!(
                matches!(received, Err(TransportError::NoAnswer { .. })),
                "{received:?}"
            );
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
    fn bad_frames() -> [(Vec<u8>, &'static str); 8] {
        let mut wrong_crc = adu(1, &value(5));
        wrong_crc[6] ^= 1;
        [
            (wrong_crc, "CrcMismatch"),
            (adu(1, &[0x41, 1, 2]), "Indeterminate"),
            (adu(1, &[0x08, 0, 0, 1, 2]), "Indeterminate"),
            (vec![1, 0x14, 252], "InvalidRtuFrameLength { length: 254"),
            // It cannot be passed over, because nothing says where it ends.
            (adu(2, &[0x41, 1, 2]), "Indeterminate"),
            // These are good frames from the right unit.
            (adu(1, &[0x03, 4, 0, 5, 0, 6]), "AnswerMismatch(Count)"),
            (adu(1, &[0x04, 2, 0, 5]), "AnswerMismatch(Function)"),
            (adu(1, &[0x84, 2]), "AnswerMismatch(Function)"),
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
    async fn a_wait_for_an_answer_can_be_given_up_and_taken_up_again() {
        for config in [SERIAL, tcp()] {
            let mut line = Line::new(config);
            line.send(ECHO).await;
            for byte in adu(1, ECHO) {
                line.assert_nothing_received(ms(20)).await;
                line.arrive(&[byte]).await;
            }
            line.assert_answer(ECHO).await;
        }
    }

    // What the client does with it, serial

    /// The next request goes out when the line has been silent for the quiet time since the
    /// last moment at which the real answer could come.
    #[tokio::test(start_paused = true)]
    async fn a_bad_frame_on_serial_costs_as_much_time_as_a_lost_one() {
        for (bad, expected) in bad_frames() {
            // More bytes with the frame, or after it. They could pass for an answer.
            for together in [true, false] {
                let mut line = Line::new(SLOW);
                line.send(READ).await;
                let sent = Instant::now();
                sleep(ms(10)).await;
                line.arrive(&bad).await;
                if together {
                    line.arrive(&adu(1, &value(6))).await;
                }

                let error = line.stream.recv().await.unwrap_err();
                assert_eq!(sent.elapsed(), ms(10));
                assert!(matches!(error, TransportError::FrameDropped { .. }));
                assert!(format!("{error:?}").contains(expected), "{error:?}");
                if !together {
                    line.arrive(&adu(1, &value(6))).await;
                }
                line.assert_nothing_received(ms(10)).await;
                line.time_to_send().await;
                assert_eq!(sent.elapsed(), TIMEOUT + QUIET + ms(80));
                line.arrive(&adu(1, &value(5))).await;
                line.assert_answer(&value(5)).await;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_real_answer_after_a_bad_frame_starts_the_quiet_time_again() {
        // Late in the time for the answer, and in the quiet time after that.
        for (late, silent_since) in [(990, 1_000), (1_050, 1_050)] {
            let mut line = Line::new(SLOW);
            line.send(READ).await;
            let sent = Instant::now();
            line.arrive(&bad_frames()[0].0).await;
            line.stream.recv().await.unwrap_err();

            line.assert_nothing_received(ms(late)).await;
            line.arrive(&adu(1, &value(6))).await;
            line.assert_nothing_received(ms(1)).await;
            line.time_to_send().await;
            assert_eq!(sent.elapsed(), ms(silent_since) + QUIET + ms(80));
            line.arrive(&adu(1, &value(5))).await;
            line.assert_answer(&value(5)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_without_its_answer_fails_when_its_time_ends() {
        let mut line = Line::new(SLOW);
        for reader_is_first in [true, false] {
            let start = Instant::now();
            // The time counts from the end of sending, also for a reader that waits already.
            let ((), received) = if reader_is_first {
                let (received, ()) = tokio::join!(line.stream.recv(), async {
                    line.sink.send(frame(1, READ), None).await.unwrap();
                    Line::take_request(&mut line.peer).await;
                });
                ((), received)
            } else {
                (line.send(READ).await, line.stream.recv().await)
            };
            let Err(TransportError::NoAnswer { request }) = received else {
                panic!("{received:?}");
            };
            assert!(matches!(request, FrameHeader::Rtu { unit_id: 1 }));
            assert_eq!(start.elapsed(), ms(80) + TIMEOUT);

            // An answer that comes now goes to nobody, and the quiet time counts from it.
            line.assert_nothing_received(ms(50)).await;
            line.arrive(&adu(1, &value(6))).await;
            line.assert_nothing_received(QUIET).await;
        }
        assert_eq!(line.time_to_send().await, ms(0));
        line.arrive(&adu(1, &value(5))).await;
        line.assert_answer(&value(5)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_quiet_time_counts_from_a_late_answer() {
        // To the end of the time for it, or to the last byte of the answer.
        for (late, expected) in [(None, 200), (Some(1), 201), (Some(199), 399)] {
            let mut line = Line::new(SLOW);
            line.send(READ).await;
            line.assert_no_answer().await;
            let timed_out = Instant::now();
            let reader = line.spawn_reader();
            let ((), sent) = tokio::join!(
                async {
                    if let Some(late) = late {
                        sleep(ms(late)).await;
                        line.peer.write_all(&adu(1, &value(6))).await.unwrap();
                    }
                    Line::take_request(&mut line.peer).await;
                    assert_eq!(timed_out.elapsed(), ms(expected));
                    line.peer.write_all(&adu(1, &value(5))).await.unwrap();
                },
                line.sink.send(frame(1, READ), None),
            );
            sent.unwrap();
            assert_eq!(reader.await.unwrap().unwrap().pdu[..], value(5));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_quiet_time_counts_from_bytes_that_are_read_after_the_time_has_ended() {
        let [wrong_crc, .., wrong_function] = bad_frames();
        for arrived in [
            &adu(1, &value(6))[..3],
            &adu(2, &value(6)),
            &wrong_crc.0,
            &wrong_function.0,
        ] {
            let mut line = Line::new(SLOW);
            line.send(READ).await;
            advance(TIMEOUT + ms(100)).await;
            line.arrive(arrived).await;
            line.stream.recv().await.unwrap_err();
            assert_eq!(line.time_to_send().await, QUIET);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_until_the_one_before_it_is_over() {
        // The caller gives up the first request early. Its answer comes in time, or not.
        for (answered, expected) in [(true, 700 + 35), (false, 1_000 + 200)] {
            let mut line = Line::new(SLOW);
            let mut first = frame(1, READ);
            first.header = FrameHeader::Mbap(MbapHeader::new(1, 1, 5));
            line.sink.send(first, None).await.unwrap();
            Line::take_request(&mut line.peer).await;
            let sent = Instant::now();
            line.assert_nothing_received(ms(300)).await;

            // The read half has a task of its own, as in the client.
            let mut stream = line.stream;
            let reader = tokio::spawn(async move { [stream.recv().await, stream.recv().await] });
            let mut second = frame(1, READ);
            second.header = FrameHeader::Mbap(MbapHeader::new(2, 1, 5));
            let ((), result) = tokio::join!(
                async {
                    if answered {
                        sleep(ms(400)).await;
                        line.peer.write_all(&adu(1, &value(6))).await.unwrap();
                    }
                    Line::take_request(&mut line.peer).await;
                    assert_eq!(sent.elapsed(), ms(expected));
                    line.peer.write_all(&adu(1, &value(5))).await.unwrap();
                },
                line.sink.send(second, None),
            );
            result.unwrap();
            // The client can tell the two apart, and ignores the first.
            let number = |header: FrameHeader| match header {
                FrameHeader::Mbap(header) => header.transaction_id.get(),
                FrameHeader::Rtu { .. } => panic!("{header:?}"),
            };
            let [first, second] = reader.await.unwrap();
            match first {
                Ok(first) if answered => {
                    assert_eq!((number(first.header), &first.pdu[..]), (1, &value(6)[..]));
                }
                Err(TransportError::NoAnswer { request }) if !answered => {
                    assert_eq!(number(request), 1);
                }
                other => panic!("{other:?}"),
            }
            let second = second.unwrap();
            assert_eq!((number(second.header), &second.pdu[..]), (2, &value(5)[..]));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn unasked_bytes_on_serial_start_the_quiet_time() {
        let mut line = Line::new(SLOW);
        for before in ["nothing", "an answer", "a broadcast"] {
            match before {
                "an answer" => {
                    line.send(READ).await;
                    line.arrive(&adu(1, &value(5))).await;
                    line.assert_answer(&value(5)).await;
                }
                "a broadcast" => line.send_with(0, &[0x06, 0, 1, 0, 1], None).await.unwrap(),
                _ => {}
            }
            line.arrive(&adu(1, &value(6))).await;
            line.assert_nothing_received(ms(50)).await;
            assert_eq!(line.time_to_send().await, ms(150), "after {before}");
            line.arrive(&adu(1, &value(5))).await;
            line.assert_answer(&value(5)).await;
            line.assert_nothing_received(TIMEOUT).await;
        }
    }

    /// The caller gives up while the bytes are written, or the port does not take them.
    #[tokio::test(start_paused = true)]
    async fn a_request_that_is_sent_in_part_on_serial_costs_as_much_time_as_a_lost_one() {
        for give_up in [Some(ms(20)), None] {
            let mut line = Line::with_capacity(SLOW, 5);
            let reader = line.spawn_reader();
            let send = line.sink.send(frame(1, READ), None);
            if let Some(time) = give_up {
                assert!(timeout(time, send).await.is_err());
            } else {
                let start = Instant::now();
                assert!(matches!(send.await, Err(TransportError::Timeout)));
                assert_eq!(start.elapsed(), TIMEOUT + ms(80));
            }
            // The bytes that the port has taken leave until 50 ms after the start.
            let left = if give_up.is_some() { ms(30) } else { ms(0) };

            let mut part = [0; 5];
            line.peer.read_exact(&mut part).await.unwrap();
            assert_eq!(part, adu(1, READ)[..5]);
            let stopped = Instant::now();
            sleep(TIMEOUT).await;
            line.arrive(&[0xFF]).await;
            // The reader sees that byte at once. The quiet time does not count from here.
            sleep(ms(190)).await;
            line.time_to_send().await;
            assert_eq!(stopped.elapsed(), left + TIMEOUT + QUIET + ms(80));
            assert!(!reader.is_finished());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_was_given_up_before_it_was_sent_changes_nothing() {
        let mut line = Line::new(SLOW);
        line.send(READ).await;
        let sent = Instant::now();
        line.assert_no_answer().await;

        let given_up = timeout(ms(150), line.sink.send(frame(1, READ), None)).await;
        assert!(given_up.is_err());
        line.time_to_send().await;
        assert_eq!(sent.elapsed(), TIMEOUT + QUIET + ms(80));
    }

    // Line busy

    #[tokio::test(start_paused = true)]
    async fn a_request_that_the_line_keeps_back_fails_unsent_and_does_not_start_the_count_again() {
        let mut line = Line::new(SLOW);
        let start = Instant::now();
        let ((), received, ()) = tokio::join!(
            async {
                // The last of these bytes comes 100 ms before the first request fails.
                for _ in 0..12 {
                    line.peer.write_all(&[0xFF]).await.unwrap();
                    sleep(ms(100)).await;
                }
            },
            timeout(ms(1_250), line.stream.recv()),
            async {
                let busy = line.sink.send(frame(1, READ), None).await;
                assert!(matches!(busy, Err(TransportError::LineBusy)), "{busy:?}");
                assert_eq!(start.elapsed(), TIMEOUT + QUIET);
            },
        );
        assert!(received.is_err(), "{received:?}");

        // Nothing came out, and the next request waits for the rest of the quiet time only.
        assert_eq!(line.time_to_send().await, ms(50));
        assert_eq!(start.elapsed(), ms(1_100) + QUIET + ms(80));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_can_go_out_at_the_very_end_of_its_limit() {
        // Either half can be the one that finds that the time for the answer has ended.
        for reader_waits in [true, false] {
            let mut line = Line::new(SLOW);
            line.send(READ).await;
            // This request starts when the one before it has left, the earliest moment.
            let reader = reader_waits.then(|| line.spawn_reader());
            assert_eq!(line.time_to_send().await, TIMEOUT + QUIET);
            if let Some(reader) = reader {
                let received = reader.await.unwrap();
                assert!(matches!(received, Err(TransportError::NoAnswer { .. })));
            }
        }
    }

    // Requests without an answer

    #[tokio::test(start_paused = true)]
    async fn the_next_request_on_serial_waits_for_the_turnaround_time() {
        let broadcast = (0, &[0x06, 0, 1, 0, 1][..]);
        let listen_only = (1, &[0x08, 0, 4, 0, 0][..]);
        for (unit_id, request) in [broadcast, listen_only, (0, &[0x41, 7])] {
            // The silence between two frames holds too.
            // The last one is longer than the time for an answer and the quiet time.
            for (turnaround, expected) in [(100, 100), (0, 35), (700, 700), (1_500, 1_500)] {
                let turnaround = ms(turnaround);
                let mut line = Line::new(LinkConfig { turnaround, ..SLOW });
                line.send_with(unit_id, request, None).await.unwrap();
                assert_eq!(line.time_to_send().await, ms(expected));
                line.arrive(&adu(1, &value(5))).await;
                line.assert_answer(&value(5)).await;
                assert_eq!(line.time_to_send().await, ms(35), "after an answer");
            }
        }

        // Noise does not make that time shorter.
        let mut line = Line::new(LinkConfig {
            turnaround: ms(700),
            ..SLOW
        });
        line.send_with(0, broadcast.1, None).await.unwrap();
        line.arrive(&[0xFF]).await;
        assert_eq!(line.time_to_send().await, ms(700));
    }

    // What the client does with it, RTU-over-TCP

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
    async fn no_answer_on_tcp_closes_the_connection() {
        let mut line = Line::new(tcp());
        line.send(READ).await;
        // A part of the answer is not enough.
        line.arrive(&adu(1, &value(6))[..3]).await;
        let sent = Instant::now();
        line.assert_no_answer().await;
        assert_eq!(sent.elapsed(), TIMEOUT);
        line.assert_closed().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_on_tcp_closes_the_connection_if_another_one_still_waits() {
        let answer = adu(1, &value(6));
        let mut late = answer.clone();
        late[6] ^= 1;
        for arrived in [&[][..], &answer[..3], &late] {
            let mut line = Line::new(tcp());
            line.send(READ).await;
            line.arrive(arrived).await;
            let reader = line.spawn_reader();

            let sent = line.sink.send(frame(1, READ), None).now_or_never();
            assert!(
                matches!(sent, Some(Err(TransportError::Disconnected))),
                "{sent:?}"
            );
            let received = reader.await.unwrap();
            assert!(
                matches!(received, Err(TransportError::Disconnected)),
                "{received:?}"
            );
            line.assert_closed().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_on_tcp_goes_out_if_the_whole_answer_to_the_last_one_is_there() {
        let mut line = Line::new(tcp());
        line.send(READ).await;
        line.arrive(&adu(1, &value(6))).await;

        let sent = line.sink.send(frame(1, READ), None).now_or_never();
        assert!(matches!(sent, Some(Ok(()))), "{sent:?}");
        Line::take_request(&mut line.peer).await;
        line.arrive(&adu(1, &value(5))).await;
        line.assert_answer(&value(5)).await;
    }

    /// The second one is still held when the first is dropped.
    #[tokio::test(start_paused = true)]
    async fn a_request_on_tcp_closes_the_connection_if_two_answers_are_there() {
        let mut line = Line::new(tcp());
        line.send(READ).await;
        line.arrive(&adu(1, &value(6)).repeat(2)).await;

        let error = line.sink.send(frame(1, READ), None).await.unwrap_err();
        assert!(error.to_string().contains("no RTU request pending"));
        line.assert_closed().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_is_sent_in_part_on_tcp_closes_the_connection_at_once() {
        for give_up in [Some(ms(20)), None] {
            let mut line = Line::with_capacity(tcp(), 5);
            let reader = line.spawn_reader();
            let start = Instant::now();
            let send = line.sink.send(frame(1, READ), None);
            if let Some(time) = give_up {
                assert!(timeout(time, send).await.is_err());
            } else {
                assert!(matches!(send.await, Err(TransportError::Timeout)));
            }
            let received = reader.await.unwrap();
            assert!(matches!(received, Err(TransportError::Disconnected)));
            assert_eq!(start.elapsed(), give_up.unwrap_or(WRITE_TIMEOUT));

            let mut part = Vec::new();
            line.peer.read_to_end(&mut part).await.unwrap();
            assert_eq!(part, adu(1, READ)[..5]);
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
                line.assert_nothing_received(ms(10)).await;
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
        let mut line = Line::new(SLOW);
        line.send(READ).await;
        let start = Instant::now();
        let ((), result) = tokio::join!(
            async {
                sleep(TIMEOUT / 2).await;
                line.peer.write_all(&adu(2, &value(9))).await.unwrap();
            },
            line.stream.recv(),
        );
        assert!(matches!(result, Err(TransportError::NoAnswer { .. })));
        assert_eq!(start.elapsed(), TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_can_have_the_length_of_its_request_or_a_stated_one() {
        let rule = Some(LengthRule::CountU8 { at: 1 });
        let interface = Some(LengthRule::Fixed(3));
        for config in [SERIAL, tcp()] {
            for (request, answer_length, answer) in [
                (ECHO, None, ECHO),
                // No coil has this value. The device has taken it all the same.
                (&[0x05, 0, 0, 0x55, 0], None, &[0x05, 0, 0, 0x55, 0]),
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
    async fn a_request_waits_for_silence_after_the_last_byte_in_or_out() {
        let mut line = Line::new(SLOW);
        assert_eq!(line.time_to_send().await, ms(0), "the line was silent");

        advance(TIMEOUT / 2).await;
        // An answer from another unit is no fault.
        line.arrive(&adu(2, &value(9))).await;
        line.arrive(&adu(1, &value(5))).await;
        line.assert_answer(&value(5)).await;
        assert_eq!(line.time_to_send().await, ms(35), "after an answer");
        line.arrive(&adu(1, &value(5))).await;
        line.assert_answer(&value(5)).await;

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
    async fn a_request_that_was_cancelled_while_it_left_still_gets_its_answer() {
        let mut line = Line::new(SLOW);
        let start = Instant::now();
        let cancelled = timeout(ms(30), line.sink.send(frame(1, READ), None)).await;
        assert!(cancelled.is_err());
        Line::take_request(&mut line.peer).await;

        line.assert_nothing_received(ms(70)).await;
        line.arrive(&adu(1, &value(6))).await;
        line.assert_answer(&value(6)).await;
        line.time_to_send().await;
        assert_eq!(start.elapsed(), ms(100 + 35 + 80));
    }

    #[tokio::test(start_paused = true)]
    async fn a_port_may_take_the_bytes_only_as_they_leave() {
        let mut line = Line::with_capacity(
            LinkConfig {
                write_timeout: Some(ms(40)),
                ..SLOW
            },
            1,
        );
        let (sent, ()) = tokio::join!(line.sink.send(frame(1, READ), None), async {
            for _ in 0..8 {
                sleep(SLOW.character_time).await;
                line.peer.read_u8().await.unwrap();
            }
        });
        sent.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn input_without_end_does_not_hold_up_the_task() {
        let endless = tokio::io::join(tokio::io::repeat(0xFF), tokio::io::sink());
        let (mut sink, mut stream) = split(endless, SERIAL);
        let sent = sink.send(frame(1, READ), None).await;
        assert!(matches!(sent, Err(TransportError::LineBusy)));
        assert!(timeout(TIMEOUT, stream.recv()).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_reader_still_wakes_after_a_request_starts() {
        for config in [SLOW, tcp()] {
            for answered in [true, false] {
                let mut line = Line::new(config);
                let reader = line.spawn_reader();
                tokio::task::yield_now().await;

                line.sink.send(frame(1, READ), None).await.unwrap();
                let start = Instant::now();
                if answered {
                    line.arrive(&adu(1, &value(5))).await;
                    assert_eq!(reader.await.unwrap().unwrap().pdu[..], value(5));
                    assert_eq!(start.elapsed(), ms(0));
                } else {
                    let received = reader.await.unwrap();
                    assert!(matches!(received, Err(TransportError::NoAnswer { .. })));
                    assert_eq!(start.elapsed(), TIMEOUT);
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_was_written_in_two_parts_leaves_tcp_open() {
        let mut line = Line::with_capacity(tcp(), 5);
        for _ in 0..3 {
            line.time_to_send().await;
            line.peer.write_u8(1).await.unwrap();
            let answer = adu(1, &value(5));
            let (answer, ()) = tokio::join!(line.stream.recv(), async {
                line.peer.write_all(&answer[1..]).await.unwrap();
            });
            answer.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_the_peer_left_no_room_for_closes_tcp() {
        let mut line = Line::with_capacity(tcp(), 8);
        let broadcast = &[0x06, 0, 1, 0, 1];
        line.sink.send(frame(0, broadcast), None).await.unwrap();
        let sent = line.sink.send(frame(1, READ), None).await;
        assert!(matches!(sent, Err(TransportError::Timeout)));

        // That one counts as sent in part, although no byte of it went out.
        let mut received = Vec::new();
        line.peer.read_to_end(&mut received).await.unwrap();
        assert_eq!(received, adu(0, broadcast));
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
            timeout(TIMEOUT, line.stream.recv()),
        );
        assert!(nothing.is_err(), "{nothing:?}");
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

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_is_there_when_its_time_ends_counts() {
        for config in [SERIAL, tcp()] {
            let mut line = Line::new(config);
            line.send(READ).await;
            line.arrive(&adu(1, &value(5))).await;
            advance(2 * TIMEOUT).await;

            let mut receive = Box::pin(line.stream.recv());
            let first = poll_fn(|cx| {
                // Use up what the runtime lets one task do before it must wait.
                while let Poll::Ready(turn) = coop::poll_proceed(cx) {
                    turn.made_progress();
                }
                Poll::Ready(receive.as_mut().poll(cx))
            });
            let Poll::Ready(Ok(answer)) = first.await else {
                panic!("the answer was there");
            };
            assert_eq!(answer.pdu[..], value(5));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_time_without_a_limit_does_not_overflow() {
        for time in [Some(Duration::MAX), None] {
            for quiet in [Some(Duration::MAX), None] {
                let mut line = Line::new(LinkConfig {
                    quiet,
                    turnaround: Duration::MAX,
                    write_timeout: time,
                    response_timeout: time,
                    ..SERIAL
                });
                line.send(READ).await;
                line.assert_nothing_received(Duration::from_hours(24)).await;
                line.arrive(&adu(1, &value(5))).await;
                line.assert_answer(&value(5)).await;
                line.send_with(0, &[0x06, 0, 1, 0, 1], None).await.unwrap();
                // This closes the stream, or the next request waits.
                line.arrive(&[0xFF]).await;
                let sent = timeout(TIMEOUT, line.sink.send(frame(1, READ), None)).await;
                assert_eq!(sent.is_err(), quiet.is_some());
            }
        }
    }

    /// The clock of the runtime rounds a wait up to a whole millisecond, so waiting for
    /// a time that has already come still takes time.
    #[tokio::test(start_paused = true)]
    async fn sending_over_tcp_does_not_wait() {
        advance(Duration::from_micros(300)).await;
        let mut line = Line::new(tcp());

        // After nothing, after an answer, and after a request without an answer.
        for (unit_id, request) in [(1, READ), (0, &[0x06, 0, 1, 0, 1]), (1, READ)] {
            let sent = line.sink.send(frame(unit_id, request), None).now_or_never();
            assert!(matches!(sent, Some(Ok(()))), "{sent:?}");
            if unit_id == 1 {
                line.arrive(&adu(1, &value(5))).await;
                line.assert_answer(&value(5)).await;
            }
        }
    }
}
