//! How a client uses a line that carries RTU: one request at a time, with silence before it.
//!
//! RTU has no request number. After a fault, a serial line has to be silent for the quiet
//! time, and RTU over TCP ends.

use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use rusty_modbus_client::{
    AnswerError, ClientConfig, ClientError, CloseReason, LengthRule, ModbusClient, Reason,
    RequestOptions, RetryConfig, RtuConfig, RtuSerialFormat, SubmitError,
};
use rusty_modbus_core::rtu::encode;
use rusty_modbus_types::{MAX_RTU_ADU_SIZE, UnitId};
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex,
};
use tokio::task::{JoinHandle, coop, yield_now};
use tokio::time::{Instant, advance, sleep, timeout};

const TIMEOUT: Duration = Duration::from_secs(1);
const SEND_TIMEOUT: Duration = ms(400);
const QUIET: Duration = ms(200);
const TURNAROUND: Duration = ms(100);
/// How long a request for a read takes on [`slow`].
const SENDING: Duration = ms(80);

const READ: &[u8] = &[0x03, 0, 0, 0, 1];
const WRITE: &[u8] = &[0x06, 0, 1, 0, 1];
const ECHO: &[u8] = &[0x08, 0, 0, 1, 2, 3];

const fn ms(time: u64) -> Duration {
    Duration::from_millis(time)
}

#[derive(Clone, Copy)]
enum Kind {
    Serial(RtuConfig),
    Tcp,
}

/// A serial line so slow that the clock of the runtime, which counts whole milliseconds, has
/// every time exactly: a byte takes 10 ms, and the silence before a request 35 ms.
fn slow() -> Kind {
    let line = RtuConfig::new(1_100, RtuSerialFormat::EightEvenOne, TIMEOUT).unwrap();
    assert_eq!(line.resolve().character_time(), ms(10));
    assert_eq!(line.resolve().t3_5(), ms(35));
    Kind::Serial(
        line.with_turnaround_time(TURNAROUND)
            .with_quiet_time(QUIET)
            .unwrap(),
    )
}

fn slow_with_turnaround(time: u64) -> Kind {
    let Kind::Serial(line) = slow() else {
        unreachable!()
    };
    Kind::Serial(line.with_turnaround_time(ms(time)))
}

fn serial() -> Kind {
    Kind::Serial(RtuConfig::new(19_200, RtuSerialFormat::EightEvenOne, TIMEOUT).unwrap())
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
struct Port<T>(T);

impl<T: AsyncRead + Unpin> AsyncRead for Port<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buffer)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Port<T> {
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
        panic!("the client drops the stream");
    }
}

type Answer = JoinHandle<Result<Bytes, ClientError>>;

/// A client, and the other end of its line.
struct Line {
    client: ModbusClient,
    peer: DuplexStream,
    character_time: Duration,
}

impl Line {
    fn new(kind: Kind) -> Self {
        Self::with_capacity(kind, 4_096)
    }

    /// The line has this many bytes on their way at most.
    fn with_capacity(kind: Kind, capacity: usize) -> Self {
        let config = ClientConfig {
            timeout: TIMEOUT,
            send_timeout: Some(SEND_TIMEOUT),
            retry: RetryConfig {
                max_retries: 0,
                ..RetryConfig::default()
            },
            ..ClientConfig::default()
        };
        let (stream, peer) = duplex(capacity);
        let (client, character_time) = match kind {
            Kind::Serial(line) => (
                ModbusClient::from_serial_port(Port(stream), &line, config),
                line.resolve().character_time(),
            ),
            Kind::Tcp => (
                ModbusClient::from_rtu_stream(stream, config),
                Duration::ZERO,
            ),
        };
        Self {
            client,
            peer,
            character_time,
        }
    }

    /// Asks a unit, in a task of its own.
    fn ask(&self, unit_id: u8, pdu: &[u8]) -> Answer {
        self.ask_with(RequestOptions::new(), unit_id, pdu)
    }

    fn ask_with(&self, options: RequestOptions, unit_id: u8, pdu: &[u8]) -> Answer {
        let client = self.client.with(options);
        let pdu = pdu.to_vec();
        tokio::spawn(async move { client.request(UnitId(unit_id), &pdu).await })
    }

    /// Takes a request from the other end.
    async fn take(&mut self, unit_id: u8, pdu: &[u8]) {
        let mut sent = vec![0; pdu.len() + 3];
        self.peer.read_exact(&mut sent).await.unwrap();
        assert_eq!(sent, adu(unit_id, pdu));
    }

    /// Sends a request to unit 1, takes it from the other end, and waits until its last byte
    /// has left.
    async fn send(&mut self, pdu: &[u8]) -> Answer {
        self.send_with(RequestOptions::new(), 1, pdu).await
    }

    async fn send_with(&mut self, options: RequestOptions, unit_id: u8, pdu: &[u8]) -> Answer {
        let answer = self.ask_with(options, unit_id, pdu);
        self.take(unit_id, pdu).await;
        sleep(self.character_time * u32::try_from(pdu.len() + 3).unwrap()).await;
        answer
    }

    /// Sends a request, and returns how long it took until the first byte came out.
    async fn time_to_send(&mut self) -> (Duration, Answer) {
        let start = Instant::now();
        let answer = self.ask(1, READ);
        self.take(1, READ).await;
        (start.elapsed(), answer)
    }

    async fn arrive(&mut self, bytes: &[u8]) {
        self.peer.write_all(bytes).await.unwrap();
    }

    /// Checks that a request and its answer still work.
    async fn assert_works(&mut self) {
        let answer = self.send(READ).await;
        self.arrive(&adu(1, &value(77))).await;
        assert_eq!(answer.await.unwrap().unwrap()[..], value(77));
    }

    async fn assert_closed(&mut self) {
        let refused = self.client.request(UnitId(1), READ).await;
        assert!(matches!(refused, Err(ClientError::NotConnected)));
        assert!(!self.client.is_connected());
        // The client still exists, so this is not because it was dropped.
        let end = timeout(TIMEOUT, self.peer.read(&mut [0])).await;
        assert_eq!(end.expect("the stream is still open").unwrap(), 0);
    }

    async fn assert_nothing_sent(&mut self) {
        let mut byte = [0];
        assert!(timeout(TIMEOUT, self.peer.read(&mut byte)).await.is_err());
    }
}

/// Gives a request up, and lets the client see that.
async fn give_up(answer: Answer) {
    answer.abort();
    assert!(answer.await.unwrap_err().is_cancelled());
}

fn assert_no_answer(result: &Result<Bytes, ClientError>) {
    assert!(matches!(result, Err(ClientError::Timeout)), "{result:?}");
}

/// Frames that cannot be the answer to [`READ`], and the error that each gives.
fn bad_frames() -> [(Vec<u8>, &'static str); 8] {
    let mut wrong_crc = adu(1, &value(5));
    wrong_crc[6] ^= 1;
    [
        (wrong_crc, "WrongCrc"),
        (adu(1, &[0x41, 1, 2]), "NoLength(Unknown"),
        (adu(1, &[0x08, 0, 0, 1, 2]), "NoLength(Unknown"),
        (vec![1, 0x14, 252], "NoLength(TooLong { length: 254"),
        // It cannot be passed over, because nothing says where it ends.
        (adu(2, &[0x41, 1, 2]), "NoLength(Unknown"),
        // These are good frames from the right unit.
        (adu(1, &[0x03, 4, 0, 5, 0, 6]), "WrongAnswer(Count"),
        (adu(1, &[0x04, 2, 0, 5]), "WrongAnswer(Function"),
        (adu(1, &[0x84, 2]), "WrongAnswer(Function"),
    ]
}

#[tokio::test(start_paused = true)]
async fn an_answer_split_anywhere_is_one_answer() {
    for kind in [serial(), Kind::Tcp] {
        let bytes = adu(1, &value(5));
        for (first, second) in (1..bytes.len()).map(|at| bytes.split_at(at)) {
            let mut line = Line::new(kind);
            let answer = line.send(READ).await;
            line.arrive(first).await;
            sleep(TIMEOUT / 2).await;
            line.arrive(second).await;
            assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_can_come_byte_by_byte() {
    for kind in [serial(), Kind::Tcp] {
        let mut line = Line::new(kind);
        let mut answer = line.send(ECHO).await;
        for byte in adu(1, ECHO) {
            assert!(timeout(ms(20), &mut answer).await.is_err());
            line.arrive(&[byte]).await;
        }
        assert_eq!(answer.await.unwrap().unwrap(), ECHO);
    }
}

// Faults on a serial line

/// The next request goes out when the line has been silent for the quiet time since the
/// last moment at which the real answer could come.
#[tokio::test(start_paused = true)]
async fn a_bad_frame_on_serial_costs_as_much_time_as_a_lost_one() {
    for (bad, expected) in bad_frames() {
        // More bytes with the frame, or after it. They could pass for an answer.
        for together in [true, false] {
            let mut line = Line::new(slow());
            let answer = line.send(READ).await;
            let sent = Instant::now();
            sleep(ms(10)).await;
            line.arrive(&bad).await;
            if together {
                line.arrive(&adu(1, &value(6))).await;
            }

            let error = answer.await.unwrap().unwrap_err();
            assert_eq!(sent.elapsed(), ms(10));
            assert!(matches!(error, ClientError::BadAnswer(_)));
            assert!(format!("{error:?}").contains(expected), "{error:?}");
            if !together {
                line.arrive(&adu(1, &value(6))).await;
            }
            sleep(ms(10)).await;
            let (_, answer) = line.time_to_send().await;
            assert_eq!(sent.elapsed(), TIMEOUT + QUIET);
            sleep(SENDING).await;
            line.arrive(&adu(1, &value(5))).await;
            assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_real_answer_after_a_bad_frame_starts_the_quiet_time_again() {
    // Late in the time for the answer, and in the quiet time after that.
    for (late, silent_since) in [(990, 1_000), (1_050, 1_050)] {
        let mut line = Line::new(slow());
        let answer = line.send(READ).await;
        let sent = Instant::now();
        line.arrive(&bad_frames()[0].0).await;
        answer.await.unwrap().unwrap_err();

        sleep(ms(late)).await;
        line.arrive(&adu(1, &value(6))).await;
        sleep(ms(1)).await;
        let (_, answer) = line.time_to_send().await;
        assert_eq!(sent.elapsed(), ms(silent_since) + QUIET);
        sleep(SENDING).await;
        line.arrive(&adu(1, &value(5))).await;
        assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_without_its_answer_fails_when_its_time_ends() {
    let mut line = Line::new(slow());
    for _ in 0..2 {
        // The time counts from the end of sending.
        let (_, answer) = line.time_to_send().await;
        let start = Instant::now();
        assert_no_answer(&answer.await.unwrap());
        assert_eq!(start.elapsed(), SENDING + TIMEOUT);

        // An answer that comes now goes to nobody, and the quiet time counts from it.
        sleep(ms(50)).await;
        line.arrive(&adu(1, &value(6))).await;
        sleep(QUIET).await;
    }
    let (time, answer) = line.time_to_send().await;
    assert_eq!(time, ms(0));
    sleep(SENDING).await;
    line.arrive(&adu(1, &value(5))).await;
    assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
}

#[tokio::test(start_paused = true)]
async fn the_quiet_time_counts_from_a_late_answer() {
    // To the end of the time for it, or to the last byte of the answer.
    for (late, expected) in [(None, 200), (Some(1), 201), (Some(199), 399)] {
        let mut line = Line::new(slow());
        let answer = line.send(READ).await;
        assert_no_answer(&answer.await.unwrap());
        let timed_out = Instant::now();
        let answer = line.ask(1, READ);
        if let Some(late) = late {
            sleep(ms(late)).await;
            line.arrive(&adu(1, &value(6))).await;
        }
        line.take(1, READ).await;
        assert_eq!(timed_out.elapsed(), ms(expected));
        sleep(SENDING).await;
        line.arrive(&adu(1, &value(5))).await;
        assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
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
        let mut line = Line::new(slow());
        let answer = line.send(READ).await;
        // The client does not run before the time has ended.
        line.arrive(arrived).await;
        advance(TIMEOUT + ms(100)).await;
        answer.await.unwrap().unwrap_err();
        assert_eq!(line.time_to_send().await.0, QUIET);
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_waits_until_the_one_before_it_is_over() {
    // The caller gives up the first request early. Its answer comes in time, or not.
    for (answered, expected) in [(true, 700 + 35), (false, 1_000 + 200)] {
        let mut line = Line::new(slow());
        let first = line.send(READ).await;
        let sent = Instant::now();
        sleep(ms(300)).await;
        give_up(first).await;

        let second = line.ask(1, READ);
        if answered {
            sleep(ms(400)).await;
            line.arrive(&adu(1, &value(6))).await;
        }
        line.take(1, READ).await;
        assert_eq!(sent.elapsed(), ms(expected));
        sleep(SENDING).await;
        line.arrive(&adu(1, &value(5))).await;
        assert_eq!(second.await.unwrap().unwrap()[..], value(5));
    }
}

#[tokio::test(start_paused = true)]
async fn unasked_bytes_on_serial_start_the_quiet_time() {
    let mut line = Line::new(slow());
    for before in ["nothing", "an answer", "a broadcast"] {
        match before {
            "an answer" => line.assert_works().await,
            "a broadcast" => {
                let done = line.send_with(RequestOptions::new(), 0, WRITE).await;
                assert_eq!(done.await.unwrap().unwrap(), Bytes::new());
            }
            _ => {}
        }
        line.arrive(&adu(1, &value(6))).await;
        sleep(ms(50)).await;
        let (time, answer) = line.time_to_send().await;
        assert_eq!(time, ms(150), "after {before}");
        sleep(SENDING).await;
        line.arrive(&adu(1, &value(5))).await;
        assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
        sleep(TIMEOUT).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_is_sent_in_part_on_serial_costs_as_much_time_as_a_lost_one() {
    let mut line = Line::with_capacity(slow(), 5);
    let start = Instant::now();
    let answer = line.ask(1, READ);
    assert_no_answer(&answer.await.unwrap());
    // The longest frame leaves within 2,560 ms.
    assert_eq!(start.elapsed(), SEND_TIMEOUT + ms(2_560));

    let mut part = [0; 5];
    line.peer.read_exact(&mut part).await.unwrap();
    assert_eq!(part, adu(1, READ)[..5]);
    let stopped = Instant::now();
    sleep(TIMEOUT).await;
    // The client sees this at once. The quiet time does not count from here.
    line.arrive(&[0xFF]).await;
    sleep(ms(190)).await;
    line.time_to_send().await;
    assert_eq!(stopped.elapsed(), TIMEOUT + QUIET);
}

/// More bytes come during sending than the client holds. It has to go on reading after that,
/// because what comes then counts for the silence.
#[tokio::test(start_paused = true)]
async fn a_full_buffer_does_not_end_the_reading_when_sending_stops() {
    let mut line = Line::with_capacity(slow(), 5);
    let answer = line.ask(1, READ);
    sleep(ms(1)).await;
    let noise = timeout(SEND_TIMEOUT + ms(2_560), line.arrive(&[0xFF; 6_000])).await;
    noise.expect("the client takes no more bytes");
    assert_no_answer(&answer.await.unwrap());

    line.peer.read_exact(&mut [0; 5]).await.unwrap();
    sleep(TIMEOUT).await;
    line.arrive(&[0xFF]).await;
    let last_byte = Instant::now();
    line.time_to_send().await;
    assert_eq!(last_byte.elapsed(), QUIET);
}

#[tokio::test(start_paused = true)]
async fn a_request_that_was_given_up_before_it_was_sent_changes_nothing() {
    let mut line = Line::new(slow());
    let answer = line.send(READ).await;
    let sent = Instant::now();
    assert_no_answer(&answer.await.unwrap());

    let waiting = line.ask(1, READ);
    sleep(ms(150)).await;
    give_up(waiting).await;
    line.time_to_send().await;
    assert_eq!(sent.elapsed(), TIMEOUT + QUIET);
}

// A line that is busy

#[tokio::test(start_paused = true)]
async fn a_request_that_the_line_keeps_back_fails_unsent_and_does_not_start_the_count_again() {
    let mut line = Line::new(slow());
    let start = Instant::now();
    let client = line.client.clone();
    let busy = tokio::spawn(async move {
        let busy = client.request(UnitId(1), READ).await;
        (busy, start.elapsed())
    });
    // The first of these bytes is there before the client runs. The last one comes 100 ms
    // before the request fails.
    for _ in 0..12 {
        line.arrive(&[0xFF]).await;
        sleep(ms(100)).await;
    }
    let (busy, time) = busy.await.unwrap();
    assert!(matches!(busy, Err(ClientError::NotSent)), "{busy:?}");
    assert_eq!(time, TIMEOUT + QUIET);

    // Nothing came out, and the next request waits for the rest of the quiet time only.
    assert_eq!(line.time_to_send().await.0, ms(100));
    assert_eq!(start.elapsed(), ms(1_100) + QUIET);
}

#[tokio::test(start_paused = true)]
async fn a_request_can_go_out_at_the_very_end_of_its_limit() {
    let mut line = Line::new(slow());
    let first = line.send(READ).await;
    // This request starts when the one before it has left, the earliest moment.
    give_up(first).await;
    assert_eq!(line.time_to_send().await.0, TIMEOUT + QUIET);
}

// Requests without an answer

#[tokio::test(start_paused = true)]
async fn the_next_request_on_serial_waits_for_the_turnaround_time() {
    let listen_only = &[0x08, 0, 4, 0, 0][..];
    for (unit_id, request) in [(0, WRITE), (1, listen_only)] {
        // The silence between two frames holds too.
        // The last one is longer than the time for an answer and the quiet time.
        for (turnaround, expected) in [(100, 100), (0, 35), (700, 700), (1_500, 1_500)] {
            let mut line = Line::new(slow_with_turnaround(turnaround));
            let done = line
                .send_with(RequestOptions::new(), unit_id, request)
                .await;
            assert_eq!(done.await.unwrap().unwrap(), Bytes::new());
            let (time, answer) = line.time_to_send().await;
            assert_eq!(time, ms(expected));
            sleep(SENDING).await;
            line.arrive(&adu(1, &value(5))).await;
            assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
            assert_eq!(line.time_to_send().await.0, ms(35), "after an answer");
        }
    }

    // Noise does not make that time shorter.
    let mut line = Line::new(slow_with_turnaround(700));
    let done = line.send_with(RequestOptions::new(), 0, WRITE).await;
    done.await.unwrap().unwrap();
    line.arrive(&[0xFF]).await;
    assert_eq!(line.time_to_send().await.0, ms(700));
}

// Faults on RTU over TCP

#[tokio::test(start_paused = true)]
async fn a_bad_frame_on_tcp_closes_the_connection() {
    for (bad, expected) in bad_frames() {
        let mut line = Line::new(Kind::Tcp);
        let answer = line.send(READ).await;
        line.arrive(&bad).await;
        line.arrive(&adu(1, &value(6))).await;

        let error = answer.await.unwrap().unwrap_err();
        assert!(matches!(error, ClientError::BadAnswer(_)));
        assert!(format!("{error:?}").contains(expected), "{error:?}");
        line.assert_closed().await;
    }
}

#[tokio::test(start_paused = true)]
async fn no_answer_on_tcp_closes_the_connection() {
    let mut line = Line::new(Kind::Tcp);
    let answer = line.send(READ).await;
    // A part of the answer is not enough.
    line.arrive(&adu(1, &value(6))[..3]).await;
    let sent = Instant::now();
    assert_no_answer(&answer.await.unwrap());
    assert_eq!(sent.elapsed(), TIMEOUT);
    line.assert_closed().await;
}

#[tokio::test(start_paused = true)]
async fn a_request_on_tcp_closes_the_connection_if_another_one_still_waits() {
    let answer = adu(1, &value(6));
    let mut late = answer.clone();
    late[6] ^= 1;
    for (arrived, expected) in [
        (&[][..], CloseReason::AnswerOutstanding),
        (&answer[..3], CloseReason::AnswerOutstanding),
        (&late, CloseReason::BadFrame),
    ] {
        let mut line = Line::new(Kind::Tcp);
        // Its caller has gone, so it no longer keeps others back.
        give_up(line.send(READ).await).await;
        line.arrive(arrived).await;
        yield_now().await;

        let closed = line.client.request(UnitId(1), READ).await;
        if expected == CloseReason::BadFrame {
            assert!(matches!(closed, Err(ClientError::NotConnected)));
        } else {
            assert!(
                matches!(
                    closed,
                    Err(ClientError::Closed {
                        reason,
                        sending_began: false
                    }) if reason == expected
                ),
                "{closed:?}"
            );
        }
        line.assert_closed().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_on_tcp_goes_out_if_the_whole_answer_to_the_last_one_is_there() {
    let mut line = Line::new(Kind::Tcp);
    give_up(line.send(READ).await).await;
    line.arrive(&adu(1, &value(6))).await;

    let mut second = Box::pin(line.client.request(UnitId(1), READ));
    assert!(futures_poll(second.as_mut()).await.is_pending());
    let mut sent = [0; 8];
    line.peer.read_exact(&mut sent).await.unwrap();
    line.peer.write_all(&adu(1, &value(5))).await.unwrap();
    assert_eq!(second.await.unwrap()[..], value(5));
}

/// The second one is still held when the first is dropped.
#[tokio::test(start_paused = true)]
async fn a_request_on_tcp_closes_the_connection_if_two_answers_are_there() {
    let mut line = Line::new(Kind::Tcp);
    give_up(line.send(READ).await).await;
    line.arrive(&adu(1, &value(6)).repeat(2)).await;

    let error = line.client.request(UnitId(1), READ).await.unwrap_err();
    assert!(matches!(error, ClientError::NotConnected), "{error:?}");
    line.assert_closed().await;
}

#[tokio::test(start_paused = true)]
async fn a_request_that_is_sent_in_part_on_tcp_closes_the_connection_at_once() {
    for gives_up in [false, true] {
        let mut line = Line::with_capacity(Kind::Tcp, 5);
        let start = Instant::now();
        let answer = line.ask(1, READ);
        yield_now().await;
        if gives_up {
            give_up(answer).await;
            // Until then, the peer could still take the rest.
            sleep(SEND_TIMEOUT - ms(1)).await;
            assert!(line.client.is_connected());
            sleep(ms(2)).await;
        } else {
            assert_no_answer(&answer.await.unwrap());
            assert_eq!(start.elapsed(), SEND_TIMEOUT);
        }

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
        let mut line = Line::new(serial());
        line.arrive(before).await;
        line.assert_works().await;
    }

    let mut line = Line::new(Kind::Tcp);
    line.arrive(&answer).await;
    let error = line.client.request(UnitId(1), READ).await.unwrap_err();
    assert!(matches!(error, ClientError::NotConnected), "{error:?}");
    line.assert_closed().await;
}

#[tokio::test(start_paused = true)]
async fn bytes_left_from_an_earlier_answer_are_no_part_of_the_next() {
    let leftover = [adu(1, &value(5)), adu(1, &value(6))].concat();
    for sleeps in [true, false] {
        let mut line = Line::new(serial());
        let answer = line.send(READ).await;
        line.arrive(&leftover).await;
        assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
        if sleeps {
            sleep(ms(10)).await;
        }
        line.assert_works().await;
    }

    let mut line = Line::new(Kind::Tcp);
    let answer = line.send(READ).await;
    line.arrive(&leftover).await;
    assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
    line.assert_closed().await;
}

/// Polls a future once in a task that has used up what the runtime lets it do.
async fn poll_when_busy<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    poll_fn(|cx| {
        while let Poll::Ready(turn) = coop::poll_proceed(cx) {
            turn.made_progress();
        }
        Poll::Ready(future.as_mut().poll(cx))
    })
    .await
}

async fn futures_poll<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

#[tokio::test(start_paused = true)]
async fn a_busy_task_drops_old_bytes_too() {
    let mut line = Line::new(serial());
    line.arrive(&adu(1, &value(6))).await;

    let mut request = Box::pin(line.client.request(UnitId(1), READ));
    assert!(poll_when_busy(request.as_mut()).await.is_pending());
    let nothing = futures_poll(Box::pin(line.peer.read_u8()).as_mut()).await;
    assert!(nothing.is_pending(), "the old bytes start the silence");

    let mut sent = [0; 8];
    line.peer.read_exact(&mut sent).await.unwrap();
    line.peer.write_all(&adu(1, &value(5))).await.unwrap();
    assert_eq!(request.await.unwrap()[..], value(5));
}

#[tokio::test(start_paused = true)]
async fn an_answer_from_another_unit_is_passed_over() {
    for kind in [serial(), Kind::Tcp] {
        for other in [0, 2, 248, 255] {
            let mut line = Line::new(kind);
            let answer = line.send(READ).await;
            line.arrive(&adu(other, &value(9))).await;
            line.arrive(&adu(other, &[0x83, 2])).await;
            line.arrive(&adu(1, &value(5))).await;
            assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_time_to_wait_goes_on_after_an_answer_from_another_unit() {
    let mut line = Line::new(slow());
    let answer = line.send(READ).await;
    let start = Instant::now();
    sleep(TIMEOUT / 2).await;
    line.arrive(&adu(2, &value(9))).await;
    assert_no_answer(&answer.await.unwrap());
    assert_eq!(start.elapsed(), TIMEOUT);
}

#[tokio::test(start_paused = true)]
async fn an_answer_can_have_the_length_of_its_request_or_a_stated_one() {
    let rule = RequestOptions::new().answer_length(LengthRule::CountU8 { at: 1 });
    let interface = RequestOptions::new().answer_length(LengthRule::Fixed(3));
    for kind in [serial(), Kind::Tcp] {
        for (request, options, answer) in [
            (ECHO, RequestOptions::new(), ECHO),
            // No coil has this value. The device has taken it all the same.
            (
                &[0x05, 0, 0, 0x55, 0],
                RequestOptions::new(),
                &[0x05, 0, 0, 0x55, 0],
            ),
            (&[0x41, 7], rule, &[0x41, 9, 2, 1, 2][..]),
            (&[0x2B, 0x0D], interface, &[0x2B, 0x0D, 1, 2]),
        ] {
            let mut line = Line::new(kind);
            let result = line.send_with(options, 1, request).await;
            line.arrive(&adu(1, answer)).await;
            assert_eq!(result.await.unwrap().unwrap(), answer);
            line.assert_works().await;

            let result = line.send_with(options, 1, request).await;
            line.arrive(&adu(1, &[request[0] | 0x80, 1])).await;
            let result = result.await.unwrap();
            assert!(
                matches!(&result, Err(ClientError::Exception(exception))
                    if exception.function_code.code() == request[0]
                        && exception.exception_code.code() == 1),
                "{result:?}"
            );
            line.assert_works().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_whose_answer_has_no_length_is_not_sent() {
    for kind in [serial(), Kind::Tcp] {
        for request in [&[0x41, 7][..], &[0x09], &[0x2B, 0x0D], &[0x08, 0, 5, 0, 0]] {
            let mut line = Line::new(kind);
            let result = line.client.request(UnitId(1), request).await;
            assert!(
                matches!(
                    result,
                    Err(ClientError::Refused(SubmitError::AnswerLength(_)))
                ),
                "{result:?}"
            );
            line.assert_nothing_sent().await;
            line.assert_works().await;
        }
    }
}

// Time on a serial line

#[tokio::test(start_paused = true)]
async fn a_request_waits_for_silence_after_the_last_byte_in_or_out() {
    let mut line = Line::new(slow());
    let (time, answer) = line.time_to_send().await;
    assert_eq!(time, ms(0), "the line was silent");

    sleep(SENDING + TIMEOUT / 2).await;
    // An answer from another unit is no fault.
    line.arrive(&adu(2, &value(9))).await;
    line.arrive(&adu(1, &value(5))).await;
    assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
    let (time, answer) = line.time_to_send().await;
    assert_eq!(time, ms(35), "after an answer");
    sleep(SENDING).await;
    line.arrive(&adu(1, &value(5))).await;
    answer.await.unwrap().unwrap();

    sleep(ms(35)).await;
    assert_eq!(line.time_to_send().await.0, ms(0), "the line was silent");
}

#[tokio::test(start_paused = true)]
async fn sending_ends_when_the_last_byte_has_left() {
    let mut line = Line::new(slow());
    // The answer can be there before that. An adapter may be faster than its rate.
    let start = Instant::now();
    let (_, answer) = line.time_to_send().await;
    line.arrive(&adu(1, &value(5))).await;
    assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
    assert_eq!(start.elapsed(), SENDING);
    assert_eq!(line.time_to_send().await.0, ms(35));
}

#[tokio::test(start_paused = true)]
async fn bytes_that_were_written_late_leave_late() {
    // The port takes five bytes, and the other three after a pause.
    for (pause, end) in [(20, 80), (200, 230)] {
        let mut line = Line::with_capacity(slow(), 5);
        let start = Instant::now();
        // It is done when it has left.
        let broadcast = line.ask(0, WRITE);
        sleep(ms(pause)).await;
        line.take(0, WRITE).await;
        broadcast.await.unwrap().unwrap();
        assert_eq!(start.elapsed(), ms(end));
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_was_cancelled_while_it_left_still_gets_its_answer() {
    let mut line = Line::new(slow());
    let start = Instant::now();
    let answer = line.ask(1, READ);
    sleep(ms(30)).await;
    give_up(answer).await;
    line.take(1, READ).await;

    sleep(ms(70)).await;
    line.arrive(&adu(1, &value(6))).await;
    // The line is free after that.
    line.time_to_send().await;
    assert_eq!(start.elapsed(), ms(100 + 35));
}

#[tokio::test(start_paused = true)]
async fn a_port_may_take_the_bytes_only_as_they_leave() {
    let line = RtuConfig::new(1_100, RtuSerialFormat::EightEvenOne, TIMEOUT).unwrap();
    let config = ClientConfig {
        send_timeout: Some(ms(40)),
        ..ClientConfig::default()
    };
    let (port, mut peer) = duplex(1);
    let client = ModbusClient::from_serial_port(Port(port), &line, config);
    // The longest frame has 256 bytes.
    let mut request = vec![0x10, 0, 0, 0, 123, 246];
    request.resize(6 + 246, 0);
    let pdu = request.clone();
    let broadcast = tokio::spawn(async move { client.request(UnitId(0), &pdu).await });
    let mut received = Vec::new();
    for _ in 0..request.len() + 3 {
        sleep(ms(10)).await;
        received.push(peer.read_u8().await.unwrap());
    }
    broadcast.await.unwrap().unwrap();
    assert_eq!(received, adu(0, &request));
}

// The task of the client

#[tokio::test(start_paused = true)]
async fn input_without_end_does_not_hold_up_the_task() {
    let endless = tokio::io::join(tokio::io::repeat(0xFF), tokio::io::sink());
    let Kind::Serial(line) = serial() else {
        unreachable!()
    };
    let config = ClientConfig {
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_serial_port(Port(endless), &line, config);
    let mut request = Box::pin(client.request(UnitId(1), READ));
    // The client always has something to do, so the clock does not go on by itself.
    let mut time = ms(0);
    let result = loop {
        if let Poll::Ready(result) = futures_poll(request.as_mut()).await {
            break result;
        }
        advance(ms(1)).await;
        time += ms(1);
    };
    assert!(matches!(result, Err(ClientError::NotSent)), "{result:?}");
    assert!(
        (TIMEOUT + QUIET..TIMEOUT + QUIET + ms(5)).contains(&time),
        "{time:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_idle_line_keeps_no_bytes() {
    let mut line = Line::new(serial());
    // If the client kept them, it would stop reading at some point.
    let noise = [0xFF; 100_000];
    let written = timeout(TIMEOUT, line.arrive(&noise)).await;
    written.expect("the client does not read any more");
    line.assert_works().await;
}

#[tokio::test(start_paused = true)]
async fn a_waiting_task_still_wakes_after_a_request_starts() {
    for kind in [slow(), Kind::Tcp] {
        for answered in [true, false] {
            let mut line = Line::new(kind);
            // The task waits for input.
            yield_now().await;
            let answer = line.send(READ).await;
            let start = Instant::now();
            if answered {
                line.arrive(&adu(1, &value(5))).await;
                assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
                assert_eq!(start.elapsed(), ms(0));
            } else {
                assert_no_answer(&answer.await.unwrap());
                assert_eq!(start.elapsed(), TIMEOUT);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_was_written_in_two_parts_leaves_tcp_open() {
    let mut line = Line::with_capacity(Kind::Tcp, 5);
    for _ in 0..3 {
        let (_, answer) = line.time_to_send().await;
        line.arrive(&adu(1, &value(5))).await;
        answer.await.unwrap().unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_the_peer_left_no_room_for_closes_tcp() {
    let mut line = Line::with_capacity(Kind::Tcp, 8);
    line.client.request(UnitId(0), WRITE).await.unwrap();
    assert_no_answer(&line.client.request(UnitId(1), READ).await);

    // That one counts as sent in part, although no byte of it went out.
    let mut received = Vec::new();
    line.peer.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, adu(0, WRITE));
    line.assert_closed().await;
}

#[tokio::test(start_paused = true)]
async fn a_request_that_was_given_up_gets_no_answer_out_of_a_long_input() {
    // The client cannot read all of this in one turn.
    let late = adu(1, &value(6)).repeat(64 * MAX_RTU_ADU_SIZE);
    let mut line = Line::with_capacity(serial(), late.len());
    give_up(line.send(READ).await).await;
    line.arrive(&late).await;

    let answer = line.ask(1, READ);
    line.take(1, READ).await;
    line.arrive(&adu(1, &value(5))).await;
    assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
}

#[tokio::test(start_paused = true)]
async fn the_end_of_the_stream_ends_every_request() {
    for kind in [serial(), Kind::Tcp] {
        let mut line = Line::new(kind);
        let sent = line.send(READ).await;
        let queued = line.ask(1, READ);
        yield_now().await;
        line.peer.shutdown().await.unwrap();
        let sent = sent.await.unwrap();
        assert!(
            matches!(
                sent,
                Err(ClientError::Closed {
                    reason: CloseReason::Ended,
                    sending_began: true
                })
            ),
            "{sent:?}"
        );
        assert!(matches!(
            queued.await.unwrap(),
            Err(ClientError::NotConnected)
        ));
        line.assert_closed().await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_is_there_when_its_time_ends_counts() {
    for kind in [serial(), Kind::Tcp] {
        let mut line = Line::new(kind);
        let answer = line.send(READ).await;
        // The client does not run before the time has ended.
        line.arrive(&adu(1, &value(5))).await;
        advance(2 * TIMEOUT).await;
        assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
    }
}

#[tokio::test(start_paused = true)]
async fn a_time_without_a_limit_does_not_overflow() {
    for (kind, stays_open) in [(serial(), true), (Kind::Tcp, false)] {
        let config = ClientConfig {
            timeout: Duration::MAX,
            ..ClientConfig::default()
        };
        let (stream, peer) = duplex(4_096);
        let client = match kind {
            Kind::Serial(_) => {
                let line = RtuConfig::new(19_200, RtuSerialFormat::EightEvenOne, Duration::MAX);
                let line = line.unwrap().with_turnaround_time(Duration::MAX);
                let line = line.with_quiet_time(Duration::MAX).unwrap();
                ModbusClient::from_serial_port(Port(stream), &line, config)
            }
            Kind::Tcp => ModbusClient::from_rtu_stream(stream, config),
        };
        let mut line = Line {
            client,
            peer,
            character_time: Duration::ZERO,
        };
        let mut answer = line.send(READ).await;
        let day = Duration::from_hours(24);
        assert!(timeout(day, &mut answer).await.is_err());
        line.arrive(&adu(1, &value(5))).await;
        assert_eq!(answer.await.unwrap().unwrap()[..], value(5));
        let done = line.send_with(RequestOptions::new(), 0, WRITE).await;
        done.await.unwrap().unwrap();
        // This closes the stream, or the next request waits.
        line.arrive(&[0xFF]).await;
        let sent = timeout(day, line.client.request(UnitId(1), READ)).await;
        assert_eq!(sent.is_err(), stays_open);
    }
}

/// The clock of the runtime rounds a wait up to a whole millisecond, so waiting for
/// a time that has already come still takes time.
#[tokio::test(start_paused = true)]
async fn sending_over_tcp_does_not_wait() {
    advance(Duration::from_micros(300)).await;
    let mut line = Line::new(Kind::Tcp);

    // After nothing, after an answer, and after a request without an answer.
    for (unit_id, request) in [(1, READ), (0, WRITE), (1, READ)] {
        let mut sending = Box::pin(line.client.request(UnitId(unit_id), request));
        let sent = futures_poll(sending.as_mut()).await;
        let mut bytes = [0; 8];
        let read = futures_poll(Box::pin(line.peer.read_exact(&mut bytes)).as_mut()).await;
        assert!(matches!(read, Poll::Ready(Ok(8))));
        assert_eq!(bytes[..], adu(unit_id, request));
        if unit_id == 1 {
            line.peer.write_all(&adu(1, &value(5))).await.unwrap();
            assert_eq!(sending.await.unwrap()[..], value(5));
        } else {
            assert!(matches!(sent, Poll::Ready(Ok(_))));
        }
    }
}

#[test]
fn a_wrong_answer_has_both_values() {
    // The names in the table of bad frames come from these.
    let count = AnswerError::Count {
        expected: 2,
        actual: 4,
    };
    assert_eq!(
        ClientError::BadAnswer(Reason::WrongAnswer(count)).to_string(),
        "bad answer: not the answer to the request: 4 bytes, expected 2"
    );
}
