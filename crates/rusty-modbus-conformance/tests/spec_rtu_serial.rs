//! Spec: a client on a hosted serial port.
//!
//! An operating system delivers bytes in groups, so an answer can arrive in pieces.
//! The client finds its end by the expected length. A bad frame fails its request
//! and nothing else. RTU has no request number, so after a fault the client sends nothing
//! until an old answer can no longer come.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use bytes::Bytes;
use rusty_modbus_client::{
    ClientConfig, ClientError, ModbusClient, SessionRetirementReason, SessionReuseVerdict,
};
use rusty_modbus_core::crc::crc16;
use rusty_modbus_core::rtu::AnswerError;
use rusty_modbus_frame::{Frame, FrameError, FrameHeader};
use rusty_modbus_rtu::{RtuConfig, RtuSerialFormat, SerialTransport};
use rusty_modbus_tcp::{TransportError, TransportSink, TransportStream};
use rusty_modbus_types::UnitId;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

/// The time for an answer.
const TIMEOUT: Duration = Duration::from_secs(1);
/// The time for a whole request. After a fault, a request waits for the line first.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(3);

fn config() -> RtuConfig {
    // Linux refuses parity on a pseudo-terminal.
    RtuConfig::new(19_200, RtuSerialFormat::EightNoneTwo, TIMEOUT).unwrap()
}

fn frame(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
    let mut frame = [&[unit_id], pdu].concat();
    let crc = crc16(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());
    frame
}

/// The answer to a read of one register.
fn answer(unit_id: u8, value: u8) -> Vec<u8> {
    frame(unit_id, &[0x03, 2, 0, value])
}

fn client<S, R>((sink, stream): (S, R), timeout: Duration) -> ModbusClient<S>
where
    S: TransportSink + 'static,
    R: TransportStream + 'static,
{
    let mut config = ClientConfig {
        timeout,
        ..ClientConfig::default()
    };
    config.retry.max_retries = 0;
    ModbusClient::from_rtu_transport(sink, stream, config)
}

/// Runs `answer` for each request of eight bytes on `line`, with its number from 1 on.
fn spawn_device<L, F>(mut line: L, mut answer: impl FnMut(L, u8) -> F + Send + 'static)
where
    L: AsyncReadExt + Unpin + Send + 'static,
    F: Future<Output = L> + Send,
{
    tokio::spawn(async move {
        let mut request = [0; 8];
        for number in 1.. {
            if line.read_exact(&mut request).await.is_err() {
                return;
            }
            line = answer(line, number).await;
        }
    });
}

async fn read<S: TransportSink>(client: &ModbusClient<S>) -> Result<Vec<u16>, ClientError> {
    client.read_holding_registers(UnitId(1), 0, 1).await
}

/// On a real port: the operating system's buffers and wake-ups are in the path.
#[cfg(unix)]
mod pseudo_terminal {
    use rusty_modbus_rtu::SerialSink;
    use tokio_serial::SerialStream;

    use super::*;

    struct Port {
        client: ModbusClient<SerialSink>,
        /// The line hangs up when the last user of the port closes it.
        #[cfg(target_os = "linux")]
        _open: SerialStream,
    }

    /// Opens one end of a pseudo-terminal as the client's port. `answer` gets the other
    /// end.
    #[cfg(target_os = "linux")]
    fn port<F>(
        timeout: Duration,
        answer: impl FnMut(SerialStream, u8) -> F + Send + 'static,
    ) -> Port
    where
        F: Future<Output = SerialStream> + Send,
    {
        use tokio_serial::SerialPort;

        let (line, port) = SerialStream::pair().unwrap();
        let path = port.name().unwrap();
        spawn_device(line, answer);
        Port {
            client: client(SerialTransport::open(&path, &config()).unwrap(), timeout),
            _open: port,
        }
    }

    /// The same without `SerialTransport::open`: macOS sets no baud rate on a
    /// pseudo-terminal.
    #[cfg(not(target_os = "linux"))]
    fn port<F>(
        timeout: Duration,
        answer: impl FnMut(SerialStream, u8) -> F + Send + 'static,
    ) -> Port
    where
        F: Future<Output = SerialStream> + Send,
    {
        let (line, port) = SerialStream::pair().unwrap();
        spawn_device(line, answer);
        Port {
            client: client(SerialTransport::from_stream(port, &config()), timeout),
        }
    }

    #[tokio::test]
    async fn an_answer_in_two_pieces_is_one_answer() {
        let port = port(CLIENT_TIMEOUT, |mut line, number| async move {
            let answer = answer(1, number);
            line.write_all(&answer[..5]).await.unwrap();
            sleep(Duration::from_millis(20)).await;
            line.write_all(&answer[5..]).await.unwrap();
            line
        });

        for number in 1..=3 {
            assert_eq!(read(&port.client).await.unwrap(), [number]);
        }
    }

    #[tokio::test]
    async fn a_wrong_crc_fails_only_its_request() {
        let port = port(CLIENT_TIMEOUT, |mut line, number| async move {
            let mut answer = answer(1, number);
            if number == 1 {
                answer[6] ^= 0xFF;
            }
            line.write_all(&answer).await.unwrap();
            line
        });

        let error = read(&port.client).await.unwrap_err();
        assert!(port.client.is_connected(), "after {error}");
        for number in 2..=3 {
            assert_eq!(read(&port.client).await.unwrap(), [number]);
        }
    }

    #[tokio::test]
    async fn a_late_answer_is_not_the_answer_to_the_next_request() {
        // With the first of these, the caller gives up when the time for the answer ends.
        for client_timeout in [TIMEOUT, CLIENT_TIMEOUT] {
            let port = port(client_timeout, |mut line, number| async move {
                if number == 1 {
                    // The caller has its timeout by now, and has made the next request.
                    sleep(TIMEOUT + Duration::from_millis(50)).await;
                }
                line.write_all(&answer(1, number)).await.unwrap();
                line
            });

            let error = read(&port.client).await.unwrap_err();
            assert!(
                matches!(error, ClientError::RetriesExhausted { .. }),
                "{error:?}"
            );
            for number in 2..=3 {
                assert_eq!(read(&port.client).await.unwrap(), [number]);
            }
        }
    }

    #[tokio::test]
    async fn an_answer_from_no_valid_unit_is_dropped() {
        for other in [0, 248] {
            let port = port(CLIENT_TIMEOUT, move |mut line, number| async move {
                line.write_all(&answer(other, 99)).await.unwrap();
                sleep(Duration::from_millis(20)).await;
                line.write_all(&answer(1, number)).await.unwrap();
                line
            });

            for number in 1..=3 {
                let value = read(&port.client).await.unwrap();
                assert_eq!(value, [number], "after unit {other}");
            }
        }
    }
}

fn pipe<F>(
    answer: impl FnMut(DuplexStream, u8) -> F + Send + 'static,
) -> ModbusClient<impl TransportSink>
where
    F: Future<Output = DuplexStream> + Send,
{
    let (line, port) = duplex(1024);
    spawn_device(line, answer);
    client(
        SerialTransport::from_stream(port, &config()),
        CLIENT_TIMEOUT,
    )
}

#[tokio::test(start_paused = true)]
async fn pieces_and_delays_do_not_change_the_answer() {
    let client = pipe(|mut line, number| async move {
        for byte in answer(1, number) {
            sleep(TIMEOUT / 10).await;
            line.write_all(&[byte]).await.unwrap();
        }
        line
    });

    for number in 1..=3 {
        assert_eq!(read(&client).await.unwrap(), [number]);
    }
}

#[tokio::test(start_paused = true)]
async fn each_kind_of_bad_frame_fails_only_its_request() {
    let mut wrong_crc = answer(1, 99);
    wrong_crc[6] ^= 1;
    let no_length = frame(1, &[0x41, 1, 2]);
    let too_long = vec![1, 0x14, 252];
    let two_registers = frame(1, &[0x03, 4, 0, 97, 0, 97]);
    for bad in [wrong_crc, no_length, too_long, two_registers] {
        let sent = bad.clone();
        let client = pipe(move |mut line, number| {
            // What follows the bad frame looks like an answer.
            let bytes = match number {
                1 => [sent.clone(), answer(1, 98)].concat(),
                _ => answer(1, number),
            };
            async move {
                line.write_all(&bytes).await.unwrap();
                line
            }
        });

        let error = read(&client).await.unwrap_err();
        let ClientError::Transport(TransportError::FrameDropped { error: fault, .. }) = error
        else {
            panic!("{error:?} after {bad:02X?}");
        };
        match bad[1..3] {
            [0x03, 2] => assert!(matches!(fault, FrameError::CrcMismatch { .. })),
            [0x03, _] => assert!(matches!(
                fault,
                FrameError::AnswerMismatch(AnswerError::Count {
                    expected: 2,
                    actual: 4
                })
            )),
            [0x41, _] => assert!(matches!(
                fault,
                FrameError::IndeterminateRtuFrameLength { .. }
            )),
            _ => assert!(matches!(fault, FrameError::InvalidRtuFrameLength { .. })),
        }
        assert!(client.is_connected());
        assert_eq!(
            client.session_reuse_verdict(),
            SessionReuseVerdict::Retire(SessionRetirementReason::MalformedResponse)
        );
        for number in 2..=3 {
            assert_eq!(read(&client).await.unwrap(), [number]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_with_a_bad_answer_reaches_the_device_once() {
    let requests = Arc::new(AtomicU8::new(0));
    let (line, port) = duplex(1024);
    spawn_device(line, {
        let requests = Arc::clone(&requests);
        move |mut line, number| {
            requests.store(number, Ordering::Relaxed);
            async move {
                let mut echo = frame(1, &[0x06, 0, 7, 0, 1]);
                echo[7] ^= 1;
                line.write_all(&echo).await.unwrap();
                line
            }
        }
    });
    let (sink, stream) = SerialTransport::from_stream(port, &config());
    let config = ClientConfig::default();
    assert!(config.retry.max_retries > 0);
    let client = ModbusClient::from_rtu_transport(sink, stream, config);

    // The device may have done it.
    let error = client.write_single_register(UnitId(1), 7, 1).await;
    assert!(
        matches!(
            error,
            Err(ClientError::Transport(TransportError::FrameDropped { .. }))
        ),
        "{error:?}"
    );
    sleep(10 * TIMEOUT).await;
    assert_eq!(requests.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn bytes_left_on_the_line_are_not_the_next_answer() {
    let client = pipe(|mut line, number| async move {
        line.write_all(&answer(1, number)).await.unwrap();
        line.write_all(&answer(1, 99)).await.unwrap();
        line
    });

    for number in 1..=3 {
        assert_eq!(read(&client).await.unwrap(), [number]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_whose_device_is_silent_works_when_it_answers_again() {
    let client = pipe(|mut line, number| async move {
        if number != 1 {
            line.write_all(&answer(1, number)).await.unwrap();
        }
        line
    });

    let error = read(&client).await.unwrap_err();
    let ClientError::RetriesExhausted { last_error, .. } = error else {
        panic!("{error:?}");
    };
    assert!(matches!(*last_error, ClientError::Timeout));
    for number in 2..=3 {
        assert_eq!(read(&client).await.unwrap(), [number]);
    }
}

/// A write half that says when the second request starts. The client has registered it
/// by then.
struct Announcing<S> {
    sink: S,
    requests: u8,
    second_request: Option<oneshot::Sender<()>>,
}

impl<S: TransportSink> TransportSink for Announcing<S> {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        self.requests += 1;
        if self.requests == 2 {
            self.second_request.take().unwrap().send(()).unwrap();
            // The client's reader goes first.
            sleep(Duration::from_millis(1)).await;
        }
        self.sink.send(frame).await
    }
}

/// A read half that keeps its first result until the second request starts.
struct Holding<R> {
    stream: R,
    second_request: Option<oneshot::Receiver<()>>,
}

impl<R: TransportStream> TransportStream for Holding<R> {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        let result = self.stream.recv().await;
        if let Some(second_request) = self.second_request.take() {
            second_request.await.unwrap();
        }
        result
    }
}

/// A client that gets what `first` makes of the first answer when it has given up the
/// first request and has started the second.
fn client_with_a_late_result(first: fn(Vec<u8>) -> Vec<u8>) -> ModbusClient<impl TransportSink> {
    let (line, port) = duplex(1024);
    spawn_device(line, move |mut line, number| async move {
        let answer = answer(1, number);
        let bytes = if number == 1 { first(answer) } else { answer };
        line.write_all(&bytes).await.unwrap();
        line
    });
    let (sink, stream) = SerialTransport::from_stream(port, &config());
    let (announce, second_request) = oneshot::channel();
    let sink = Announcing {
        sink,
        requests: 0,
        second_request: Some(announce),
    };
    let stream = Holding {
        stream,
        second_request: Some(second_request),
    };
    client((sink, stream), CLIENT_TIMEOUT)
}

async fn assert_first_times_out_and_others_get_their_own(client: ModbusClient<impl TransportSink>) {
    let error = read(&client).await.unwrap_err();
    assert!(
        matches!(error, ClientError::RetriesExhausted { .. }),
        "{error:?}"
    );
    for number in 2..=3 {
        assert_eq!(read(&client).await.unwrap(), [number]);
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_is_taken_late_is_not_the_next_answer() {
    let client = client_with_a_late_result(|answer| answer);
    assert_first_times_out_and_others_get_their_own(client).await;
}

#[tokio::test(start_paused = true)]
async fn a_bad_frame_that_is_taken_late_does_not_fail_the_next_request() {
    let client = client_with_a_late_result(|mut answer| {
        answer[6] ^= 1;
        answer
    });
    assert_first_times_out_and_others_get_their_own(client).await;
}

#[tokio::test(start_paused = true)]
async fn a_request_waits_until_the_line_was_silent_for_t3_5() {
    let delay = TIMEOUT / 10;
    let client = pipe(move |mut line, number| async move {
        sleep(delay).await;
        line.write_all(&answer(1, number)).await.unwrap();
        line
    });

    let t3_5 = config().resolve().t3_5();
    for silence in [Duration::ZERO, t3_5, t3_5] {
        let start = Instant::now();
        read(&client).await.unwrap();
        assert!(start.elapsed() >= silence + delay);
    }
}

/// The caller cannot tell the transport that it has given up.
#[tokio::test(start_paused = true)]
async fn a_request_that_the_caller_gave_up_keeps_the_line_until_it_is_over() {
    let gives_up = TIMEOUT / 10;
    let quiet = config().quiet_time();
    // The answer to it comes in time, too late, or never.
    for (answered_after, line_is_free) in [
        (TIMEOUT / 2, TIMEOUT / 2),
        (TIMEOUT + quiet / 2, TIMEOUT + quiet / 2 + quiet),
        (Duration::MAX, TIMEOUT + quiet),
    ] {
        let (mut line, port) = duplex(1024);
        let client = client(
            SerialTransport::from_stream(port, &config()),
            CLIENT_TIMEOUT,
        );
        let device = async move {
            let mut request = [0; 8];
            line.read_exact(&mut request).await.unwrap();
            let sent = Instant::now();
            if answered_after != Duration::MAX {
                sleep(answered_after).await;
                line.write_all(&answer(1, 1)).await.unwrap();
            }
            line.read_exact(&mut request).await.unwrap();
            let waited = sent.elapsed();
            line.write_all(&answer(1, 2)).await.unwrap();
            waited
        };
        let caller = async {
            let given_up = tokio::time::timeout(gives_up, read(&client)).await;
            assert!(given_up.is_err());
            assert_eq!(read(&client).await.unwrap(), [2]);
        };

        let (waited, ()) = tokio::join!(device, caller);
        // The device has the request before its last byte has left, by the baud rate.
        let late = waited.checked_sub(line_is_free).unwrap();
        assert!(late < Duration::from_millis(10), "{late:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_on_a_busy_line_fails_unsent_and_the_next_one_goes_out() {
    let (mut line, port) = duplex(1024);
    let client = client(
        SerialTransport::from_stream(port, &config()),
        CLIENT_TIMEOUT,
    );
    let quiet = config().quiet_time();
    let start = Instant::now();
    let device = async {
        while start.elapsed() < TIMEOUT + quiet {
            line.write_all(&[0xFF]).await.unwrap();
            sleep(quiet / 2).await;
        }
        let mut request = [0; 8];
        line.read_exact(&mut request).await.unwrap();
        assert_eq!(request[..6], [1, 0x03, 0, 0, 0, 1]);
        line.write_all(&answer(1, 2)).await.unwrap();
    };
    let caller = async {
        sleep(Duration::from_millis(1)).await;
        let busy = client.write_single_register(UnitId(1), 7, 1).await;
        assert!(
            matches!(busy, Err(ClientError::Transport(TransportError::LineBusy))),
            "{busy:?}"
        );
        assert_eq!(
            client.session_reuse_verdict(),
            SessionReuseVerdict::NotQuiescent
        );
        assert_eq!(read(&client).await.unwrap(), [2]);
        assert!(start.elapsed() < TIMEOUT + 2 * quiet + Duration::from_millis(10));
    };
    tokio::join!(device, caller);
}

#[tokio::test(start_paused = true)]
async fn the_devices_have_the_turnaround_time_after_a_broadcast() {
    // With the second one, that is longer than the time for an answer and the quiet time.
    let short = RtuConfig::new(
        19_200,
        RtuSerialFormat::EightNoneTwo,
        Duration::from_millis(50),
    )
    .unwrap()
    .with_quiet_time(Duration::from_millis(20))
    .unwrap();
    assert!(short.turnaround_time() > short.response_timeout() + short.quiet_time());
    for config in [config(), short] {
        let (mut line, port) = duplex(1024);
        let client = client(SerialTransport::from_stream(port, &config), CLIENT_TIMEOUT);
        let device = async {
            let mut request = [0; 8];
            line.read_exact(&mut request).await.unwrap();
            assert_eq!(request[..], frame(0, &[0x06, 0, 7, 0, 1]));
            let broadcast = Instant::now();
            line.read_exact(&mut request).await.unwrap();
            let waited = broadcast.elapsed();
            line.write_all(&answer(1, 2)).await.unwrap();
            waited
        };
        let caller = async {
            client.write_single_register(UnitId(0), 7, 1).await.unwrap();
            assert_eq!(read(&client).await.unwrap(), [2]);
        };

        let (waited, ()) = tokio::join!(device, caller);
        // The time to send the broadcast comes on top.
        let sending = 8 * config.resolve().character_time();
        let late = waited.checked_sub(config.turnaround_time() + sending);
        assert!(late.unwrap() < Duration::from_millis(3), "{late:?}");
    }
}

/// The wait for silence alone takes longer than the response timeout here, and so does the
/// time that a request takes to leave.
#[tokio::test(start_paused = true)]
async fn a_slow_line_has_time_to_send_and_to_become_silent() {
    let response_timeout = Duration::from_millis(5);
    let config = RtuConfig::new(1_200, RtuSerialFormat::EightNoneTwo, response_timeout).unwrap();
    let resolved = config.resolve();
    let time_to_leave = 8 * resolved.character_time();
    assert!(resolved.t3_5() > response_timeout);

    let (mut line, port) = duplex(1024);
    let (mut sink, mut stream) = SerialTransport::from_stream(port, &config);
    let start = Instant::now();
    for requests in 1..=3 {
        let request = Frame {
            header: FrameHeader::Rtu { unit_id: 1 },
            pdu: Bytes::from_static(&[0x03, 0, 0, 0, 1]),
        };
        sink.send(request).await.unwrap();
        let earliest = requests * time_to_leave + (requests - 1) * resolved.t3_5();
        let late = start.elapsed().checked_sub(earliest).unwrap();
        // The clock of the runtime counts whole milliseconds.
        assert!(late < Duration::from_millis(8), "{late:?}");

        line.write_all(&answer(1, 5)).await.unwrap();
        stream.recv().await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_port_that_takes_no_bytes_does_not_hold_a_request_for_ever() {
    let (_line, port) = duplex(1);
    let (mut sink, _stream) = SerialTransport::from_stream(port, &config());
    let request = Frame {
        header: FrameHeader::Rtu { unit_id: 1 },
        pdu: Bytes::from_static(&[0x03, 0, 0, 0, 1]),
    };
    let start = Instant::now();
    let sent = timeout(CLIENT_TIMEOUT, sink.send(request)).await;
    assert!(matches!(sent, Ok(Err(TransportError::Timeout))), "{sent:?}");
    let sending = 8 * config().resolve().character_time();
    let late = start.elapsed().checked_sub(TIMEOUT + sending);
    assert!(late.unwrap() < Duration::from_millis(3), "{late:?}");
}

#[tokio::test(start_paused = true)]
async fn nothing_is_sent_to_a_reserved_unit() {
    let (mut line, port) = duplex(1024);
    let client = client(
        SerialTransport::from_stream(port, &config()),
        CLIENT_TIMEOUT,
    );
    for unit_id in [248, 255] {
        let error = client.write_single_register(UnitId(unit_id), 0, 1).await;
        let Err(ClientError::Transport(TransportError::Io(error))) = error else {
            panic!("{error:?}");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
    assert!(client.is_connected());
    drop(client);
    let mut sent = Vec::new();
    line.read_to_end(&mut sent).await.unwrap();
    assert!(sent.is_empty());
}
