//! What a request does to its connection and to the other requests, whatever goes wrong.

mod support;

use std::future::{Future, poll_fn};
use std::io;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use rusty_modbus_client::{
    AnswerError, ClientConfig, ClientError, CloseReason, LengthRule, ModbusClient, Reason, Repeat,
    RequestOptions, RetryConfig, RtuConfig, RtuSerialFormat, SessionRetirementReason,
    SessionReuseVerdict, SubmitError, UnitZero,
};
use rusty_modbus_core::{mbap, rtu};
use rusty_modbus_frame::frame::Frame;
use rusty_modbus_types::{ExceptionCode, MAX_TCP_ADU_SIZE, UnitId};
use support::{
    ControlledStream, SendOutcome, TransportControls, controlled_rtu_transport,
    controlled_transport, mbap_frame, mbap_response, mbap_transaction_id, rtu_frame,
};
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex,
};
use tokio::task::{JoinHandle, coop, yield_now};
use tokio::time::{Instant, Sleep, advance, sleep, timeout};

const TIMEOUT: Duration = Duration::from_secs(1);
const READ: &[u8] = &[0x03, 0, 0, 0, 1];
const WRITE: &[u8] = &[0x06, 0, 1, 0, 1];
const VALUE: &[u8] = &[0x03, 2, 0, 42];

const fn ms(time: u64) -> Duration {
    Duration::from_millis(time)
}

fn no_retries() -> ClientConfig {
    ClientConfig {
        timeout: TIMEOUT,
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    }
}

type Answer = JoinHandle<Result<Bytes, ClientError>>;

/// Asks a unit, in a task of its own.
fn ask(client: &ModbusClient, unit_id: u8, pdu: &'static [u8]) -> Answer {
    let client = client.clone();
    tokio::spawn(async move { client.request(UnitId(unit_id), pdu).await })
}

/// Asks unit 1 on a connection that takes the frame at once, and returns the frame.
async fn send(
    client: &ModbusClient,
    controls: &mut TransportControls,
    pdu: &'static [u8],
) -> (Frame, Answer) {
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let answer = ask(client, 1, pdu);
    (controls.sent_rx.recv().await.unwrap(), answer)
}

async fn futures_poll<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

/// Gives a request up, and lets its future go.
async fn give_up(answer: Answer) {
    answer.abort();
    assert!(answer.await.unwrap_err().is_cancelled());
}

fn is_dropped(controls: &TransportControls) -> bool {
    controls
        .stream_dropped
        .load(std::sync::atomic::Ordering::SeqCst)
}

const fn retire(reason: SessionRetirementReason) -> SessionReuseVerdict {
    SessionReuseVerdict::Retire(reason)
}

// Answers that do not fit

#[tokio::test(start_paused = true)]
async fn a_wrong_answer_fails_its_request_and_closes_only_a_strict_connection() {
    for strict in [false, true] {
        for (unit_id, pdu, reason, verdict) in [
            (
                2,
                VALUE,
                Reason::WrongUnit {
                    expected: 1,
                    actual: 2,
                },
                SessionRetirementReason::UnexpectedResponseUnit,
            ),
            (
                1,
                &[0x04, 2, 0, 42][..],
                Reason::WrongAnswer(AnswerError::Function {
                    expected: 3,
                    actual: 4,
                }),
                SessionRetirementReason::UnexpectedResponseFunction,
            ),
            (
                1,
                &[0x03, 4, 0, 42, 0, 43],
                Reason::WrongAnswer(AnswerError::Count {
                    expected: 2,
                    actual: 4,
                }),
                SessionRetirementReason::TypedResponseDataInvalid,
            ),
        ] {
            let (stream, mut controls) = controlled_transport();
            // Retries are on, and change nothing.
            let config = ClientConfig {
                strict,
                ..ClientConfig::default()
            };
            let client = ModbusClient::from_stream(stream, config);
            let (request, answer) = send(&client, &mut controls, READ).await;
            let (other_request, other) = send(&client, &mut controls, READ).await;

            let number = mbap_transaction_id(&request);
            let frame = mbap_frame(number, unit_id, pdu);
            controls.response_tx.send(frame).unwrap();
            let error = answer.await.unwrap().unwrap_err();
            assert!(
                matches!(error, ClientError::BadAnswer(actual) if actual == reason),
                "{error:?}"
            );
            assert_eq!(client.session_reuse_verdict(), retire(verdict));

            if strict {
                let error = other.await.unwrap().unwrap_err();
                assert!(
                    matches!(
                        error,
                        ClientError::Closed {
                            reason: CloseReason::WrongAnswer,
                            sending_began: true
                        }
                    ),
                    "{error:?}"
                );
                assert!(is_dropped(&controls));
            } else {
                controls
                    .response_tx
                    .send(mbap_response(&other_request, VALUE))
                    .unwrap();
                assert_eq!(other.await.unwrap().unwrap(), VALUE);
                let (request, answer) = send(&client, &mut controls, READ).await;
                controls
                    .response_tx
                    .send(mbap_response(&request, VALUE))
                    .unwrap();
                assert_eq!(answer.await.unwrap().unwrap(), VALUE);
            }
            assert_eq!(client.is_connected(), !strict);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_with_a_wrong_transaction_number_is_dropped_in_both_modes() {
    for strict in [false, true] {
        let (stream, mut controls) = controlled_transport();
        let config = ClientConfig {
            strict,
            ..no_retries()
        };
        let client = ModbusClient::from_stream(stream, config);
        let (request, answer) = send(&client, &mut controls, READ).await;
        let number = mbap_transaction_id(&request);
        let wrong = mbap_frame(number + 1, 1, &[0x03, 2, 0, 9][..]);
        controls.response_tx.send(wrong).unwrap();
        sleep(ms(10)).await;
        assert!(!answer.is_finished());

        controls
            .response_tx
            .send(mbap_response(&request, VALUE))
            .unwrap();
        assert_eq!(answer.await.unwrap().unwrap(), VALUE);
        assert!(client.is_connected());
        assert_eq!(
            client.session_reuse_verdict(),
            retire(SessionRetirementReason::UnknownOrDuplicateResponse)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn no_answer_closes_only_a_strict_connection() {
    for strict in [false, true] {
        let (stream, mut controls) = controlled_transport();
        let config = ClientConfig {
            strict,
            ..no_retries()
        };
        let client = ModbusClient::from_stream(stream, config);
        let (_, answer) = send(&client, &mut controls, READ).await;
        let start = Instant::now();
        let error = answer.await.unwrap().unwrap_err();
        assert!(matches!(error, ClientError::Timeout), "{error:?}");
        assert_eq!(start.elapsed(), TIMEOUT);
        assert_eq!(client.is_connected(), !strict);
        assert_eq!(is_dropped(&controls), strict);
    }
}

// Callers that go away

/// A client, and the other end of its connection.
fn connect(is_rtu: bool, room: usize) -> (ModbusClient, DuplexStream) {
    connect_with(is_rtu, room, no_retries())
}

fn connect_with(is_rtu: bool, room: usize, config: ClientConfig) -> (ModbusClient, DuplexStream) {
    let (stream, peer) = duplex(room);
    let client = if is_rtu {
        ModbusClient::from_rtu_stream(stream, config)
    } else {
        ModbusClient::from_stream(stream, config)
    };
    (client, peer)
}

fn adu(is_rtu: bool, number: u16, pdu: &[u8]) -> Vec<u8> {
    let mut adu = [0; MAX_TCP_ADU_SIZE];
    let len = if is_rtu {
        rtu::encode(1, pdu, &mut adu).unwrap()
    } else {
        mbap::encode(number, 1, pdu, &mut adu).unwrap()
    };
    adu[..len].to_vec()
}

/// No other request comes, so the task of the client has to go on with the frame.
#[tokio::test(start_paused = true)]
async fn a_caller_that_goes_away_while_it_writes_leaves_a_whole_frame() {
    for is_rtu in [false, true] {
        let (client, mut peer) = connect(is_rtu, 5);
        let answer = ask(&client, 1, READ);
        yield_now().await;
        give_up(answer).await;

        let expected = adu(is_rtu, 1, READ);
        let mut sent = vec![0; expected.len()];
        let read = timeout(TIMEOUT / 2, peer.read_exact(&mut sent)).await;
        read.expect("nobody goes on with the frame").unwrap();
        assert_eq!(sent, expected);

        // The next one follows it, once the answer to the first is there.
        peer.write_all(&adu(is_rtu, 1, VALUE)).await.unwrap();
        let answer = ask(&client, 1, WRITE);
        let expected = adu(is_rtu, 2, WRITE);
        peer.read_exact(&mut sent).await.unwrap();
        assert_eq!(sent, expected);
        peer.write_all(&expected).await.unwrap();
        assert_eq!(answer.await.unwrap().unwrap(), WRITE);
    }
}

/// The caller goes away before the task of the client has run at all.
#[tokio::test(start_paused = true)]
async fn a_caller_that_goes_away_before_the_task_runs_leaves_a_whole_frame() {
    for is_rtu in [false, true] {
        let (client, mut peer) = connect(is_rtu, 5);
        {
            let mut request = pin!(client.request(UnitId(1), READ));
            assert!(poll(request.as_mut()).await.is_pending());
        }
        let expected = adu(is_rtu, 1, READ);
        let mut sent = vec![0; expected.len()];
        let read = timeout(TIMEOUT / 2, peer.read_exact(&mut sent)).await;
        read.expect("nobody goes on with the frame").unwrap();
        assert_eq!(sent, expected);
    }
}

async fn poll<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_goes_away_while_another_one_writes_sends_nothing() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    let first = ask(&client, 1, READ);
    let first_request = controls.sent_rx.recv().await.unwrap();
    let second = ask(&client, 1, WRITE);
    let third = ask(&client, 1, READ);
    yield_now().await;
    give_up(second).await;

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let third_request = controls.sent_rx.recv().await.unwrap();
    assert_eq!(third_request.pdu, READ);
    for (request, answer) in [(first_request, first), (third_request, third)] {
        controls
            .response_tx
            .send(mbap_response(&request, VALUE))
            .unwrap();
        assert_eq!(answer.await.unwrap().unwrap(), VALUE);
    }
    assert!(controls.sent_rx.try_recv().is_err());
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::ReuseEligible
    );
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_goes_away_while_it_waits_for_a_place_lets_the_others_go() {
    // It goes away before it is its turn, or after it was told so.
    for is_told in [false, true] {
        let (stream, mut controls) = controlled_transport();
        let config = ClientConfig {
            max_in_flight: 1,
            ..no_retries()
        };
        let client = ModbusClient::from_stream(stream, config);
        let (request, first) = send(&client, &mut controls, READ).await;
        {
            let mut second = pin!(client.request(UnitId(1), WRITE));
            assert!(poll(second.as_mut()).await.is_pending());
            let third = ask(&client, 1, READ);
            yield_now().await;
            if is_told {
                controls
                    .response_tx
                    .send(mbap_response(&request, VALUE))
                    .unwrap();
                assert_eq!(first.await.unwrap().unwrap(), VALUE);
                assert!(!third.is_finished());
                assert!(controls.sent_rx.try_recv().is_err());
            }
            // The rest needs the third one, but not this block.
            controls.outcome_tx.send(SendOutcome::Success).unwrap();
        }
        if !is_told {
            controls
                .response_tx
                .send(mbap_response(&request, VALUE))
                .unwrap();
        }
        let next = timeout(TIMEOUT / 2, controls.sent_rx.recv()).await;
        let next = next.expect("nobody takes the place").unwrap();
        assert_eq!(next.pdu, READ);
    }
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_goes_away_while_it_waits_for_its_answer_frees_its_place() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 1,
        ..no_retries()
    };
    let client = ModbusClient::from_stream(stream, config);
    let (first_request, first) = send(&client, &mut controls, READ).await;
    let second = ask(&client, 1, READ);
    yield_now().await;
    assert!(controls.sent_rx.try_recv().is_err());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    give_up(first).await;
    let next = timeout(TIMEOUT / 2, controls.sent_rx.recv()).await;
    let second_request = next.expect("nobody takes the place").unwrap();
    let late = mbap_response(&first_request, &[0x03, 2, 0, 9][..]);
    controls.response_tx.send(late).unwrap();
    controls
        .response_tx
        .send(mbap_response(&second_request, VALUE))
        .unwrap();
    assert_eq!(second.await.unwrap().unwrap(), VALUE);
    assert_eq!(
        client.session_reuse_verdict(),
        retire(SessionRetirementReason::DispatchCancelled)
    );
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_goes_away_before_a_retry_frees_its_place() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 1,
        timeout: TIMEOUT,
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);
    let (request, first) = send(&client, &mut controls, READ).await;
    let second = ask(&client, 1, WRITE);
    let busy = mbap_response(&request, &[0x83, 6][..]);
    controls.response_tx.send(busy).unwrap();
    sleep(ms(50)).await;
    assert!(!first.is_finished());
    assert!(controls.sent_rx.try_recv().is_err());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    give_up(first).await;
    let next = timeout(ms(10), controls.sent_rx.recv()).await;
    let next = next.expect("nobody takes the place").unwrap();
    assert_eq!(next.pdu, WRITE);
    controls
        .response_tx
        .send(mbap_response(&next, WRITE))
        .unwrap();
    assert_eq!(second.await.unwrap().unwrap(), WRITE);
    sleep(TIMEOUT).await;
    assert!(controls.sent_rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn callers_get_the_places_in_the_order_in_which_they_came() {
    const REQUESTS: [&[u8]; 6] = [
        &[0x03, 0, 0, 0, 1],
        &[0x03, 0, 1, 0, 1],
        &[0x03, 0, 2, 0, 1],
        &[0x03, 0, 3, 0, 1],
        &[0x03, 0, 4, 0, 1],
        &[0x03, 0, 5, 0, 1],
    ];
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 2,
        ..no_retries()
    };
    let client = ModbusClient::from_stream(stream, config);
    let mut answers = Vec::new();
    for request in REQUESTS {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        answers.push(ask(&client, 1, request));
        yield_now().await;
    }
    for (expected, answer) in REQUESTS.into_iter().zip(answers) {
        let request = controls.sent_rx.recv().await.unwrap();
        assert_eq!(request.pdu, expected);
        controls
            .response_tx
            .send(mbap_response(&request, VALUE))
            .unwrap();
        answer.await.unwrap().unwrap();
    }
}

/// Only the first in the queue learns of the places, so each one has to tell the next.
#[tokio::test(start_paused = true)]
async fn places_that_become_free_together_are_all_taken() {
    let (stream, controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 4,
        ..no_retries()
    };
    let client = ModbusClient::from_stream(stream, config);
    let answers = [READ; 8].map(|request| {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        ask(&client, 1, request)
    });
    sleep(ms(1)).await;
    assert_eq!(controls.sent_rx.len(), 4);
    // These time out together.
    sleep(TIMEOUT).await;
    assert_eq!(controls.sent_rx.len(), 8);
    for answer in answers {
        let error = answer.await.unwrap().unwrap_err();
        assert!(matches!(error, ClientError::Timeout), "{error:?}");
    }
}

/// The first task polls it once, and another one waits for it.
#[tokio::test(start_paused = true)]
async fn a_request_that_moves_to_another_task_is_woken_there() {
    // It waits for a place, or for its answer.
    for is_queued in [true, false] {
        let (stream, mut controls) = controlled_transport();
        let config = ClientConfig {
            max_in_flight: 1,
            ..no_retries()
        };
        let client = ModbusClient::from_stream(stream, config);
        let before = if is_queued {
            Some(send(&client, &mut controls, READ).await.0)
        } else {
            None
        };
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        let mut moving = Box::pin(async move { client.request(UnitId(1), WRITE).await });
        assert!(futures_poll(moving.as_mut()).await.is_pending());
        let moved = tokio::spawn(moving);
        yield_now().await;

        if let Some(request) = before {
            let response = mbap_response(&request, VALUE);
            controls.response_tx.send(response).unwrap();
        }
        let request = timeout(TIMEOUT / 2, controls.sent_rx.recv()).await;
        let request = request.expect("nobody takes the place").unwrap();
        let response = mbap_response(&request, WRITE);
        controls.response_tx.send(response).unwrap();
        let answer = timeout(TIMEOUT / 2, moved).await;
        assert_eq!(answer.expect("nobody wakes it").unwrap().unwrap(), WRITE);
    }
}

/// A place is free, and the first one in the queue was woken but has not run yet.
#[tokio::test(start_paused = true)]
async fn a_new_request_does_not_overtake_one_that_waits() {
    const FIRST: &[u8] = &[0x03, 0, 1, 0, 1];
    const LATER: &[u8] = &[0x03, 0, 2, 0, 1];
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 1,
        ..no_retries()
    };
    let client = ModbusClient::from_stream(stream, config);
    let (request, answer) = send(&client, &mut controls, READ).await;
    let mut first = pin!(client.request(UnitId(1), FIRST));
    assert!(futures_poll(first.as_mut()).await.is_pending());
    let response = mbap_response(&request, VALUE);
    controls.response_tx.send(response).unwrap();
    answer.await.unwrap().unwrap();

    let mut later = pin!(client.request(UnitId(1), LATER));
    assert!(futures_poll(later.as_mut()).await.is_pending());
    assert!(futures_poll(first.as_mut()).await.is_pending());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu, FIRST);
}

/// A stream that needs many steps for each read, more than Tokio allows a task at a time.
struct ManySteps(DuplexStream);

impl AsyncRead for ManySteps {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        for _ in 0..200 {
            ready!(coop::poll_proceed(cx)).made_progress();
        }
        Pin::new(&mut self.0).poll_read(cx, buffer)
    }
}

impl AsyncWrite for ManySteps {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_takes_many_steps_to_read_is_not_overlooked() {
    let (stream, mut peer) = duplex(1_024);
    let client = ModbusClient::from_stream(ManySteps(stream), no_retries());
    let answer = ask(&client, 1, READ);
    sleep(TIMEOUT - ms(1)).await;
    peer.write_all(&adu(false, 1, VALUE)).await.unwrap();
    assert_eq!(answer.await.unwrap().unwrap(), VALUE);
}

/// A stream that takes all bytes at once, and passes them on when it is flushed, as TLS can.
struct Holding {
    stream: DuplexStream,
    held: Vec<u8>,
}

impl AsyncRead for Holding {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Holding {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.held.extend(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Self { stream, held } = &mut *self;
        while !held.is_empty() {
            let written = ready!(Pin::new(&mut *stream).poll_write(cx, held))?;
            held.drain(..written);
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// The time for the answer starts when the last byte has left, and not when the stream has it.
#[tokio::test(start_paused = true)]
async fn a_stream_that_holds_bytes_is_flushed() {
    let (stream, mut peer) = duplex(5);
    let held = Vec::new();
    let client = ModbusClient::from_stream(Holding { stream, held }, no_retries());
    let answer = ask(&client, 1, READ);
    sleep(TIMEOUT / 2).await;
    let mut sent = [0; 12];
    let read = timeout(TIMEOUT / 4, peer.read_exact(&mut sent)).await;
    read.expect("the frame does not leave").unwrap();
    assert_eq!(sent, adu(false, 1, READ)[..]);
    let start = Instant::now();
    let error = answer.await.unwrap().unwrap_err();
    assert!(matches!(error, ClientError::Timeout), "{error:?}");
    assert_eq!(start.elapsed(), TIMEOUT);
}

// What the core asks of its host

/// Requests in all states get their result, and none has to wait for another event.
#[tokio::test(start_paused = true)]
async fn every_request_ends_when_the_connection_closes() {
    let (stream, mut peer) = duplex(30);
    let config = ClientConfig {
        max_in_flight: 4,
        ..no_retries()
    };
    let client = ModbusClient::from_stream(stream, config);

    // Two are sent, the third one only in part, one waits for its turn, and one for a place.
    let answers: Vec<_> = (0..5).map(|_| ask(&client, 1, READ)).collect();
    sleep(ms(1)).await;
    let start = Instant::now();
    // The protocol identifier is not 0.
    peer.write_all(&[0, 1, 0, 7, 0, 3, 1, 0x83, 2])
        .await
        .unwrap();
    for (index, answer) in answers.into_iter().enumerate() {
        let error = answer.await.unwrap().unwrap_err();
        assert_eq!(error.sending_began(), index < 3, "{index}: {error:?}");
        match error {
            ClientError::Closed {
                reason: CloseReason::Header(_),
                ..
            } if index < 4 => {}
            ClientError::NotConnected if index == 4 => {}
            error => panic!("{index}: {error:?}"),
        }
    }
    assert_eq!(start.elapsed(), ms(0));
    assert!(!client.is_connected());
    assert_eq!(
        client.session_reuse_verdict(),
        retire(SessionRetirementReason::ReaderTransportFailed)
    );
}

/// The task already has an alarm for the first request, and must not wait for it.
#[tokio::test(start_paused = true)]
async fn a_failed_send_is_reported_at_once() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    let (_, first) = send(&client, &mut controls, READ).await;
    sleep(TIMEOUT / 2).await;
    controls.outcome_tx.send(SendOutcome::Failure).unwrap();
    let start = Instant::now();
    let error = client.request(UnitId(1), READ).await.unwrap_err();
    assert!(matches!(error, ClientError::SendFailed(_)), "{error:?}");
    let error = first.await.unwrap().unwrap_err();
    assert!(
        matches!(
            error,
            ClientError::Closed {
                reason: CloseReason::SendingStopped,
                sending_began: true
            }
        ),
        "{error:?}"
    );
    assert_eq!(start.elapsed(), ms(0));
}

/// On RTU, the core uses nothing until the frame has been sent. The client keeps it.
#[tokio::test(start_paused = true)]
async fn an_answer_that_comes_while_the_frame_is_being_sent_counts() {
    for is_rtu in [false, true] {
        for held in [2, 7] {
            let (client, mut peer) = connect(is_rtu, 5);
            let answer = ask(&client, 1, READ);
            sleep(ms(1)).await;
            let bytes = adu(is_rtu, 1, VALUE);
            let (first, second) = bytes.split_at(held);
            peer.write_all(first).await.unwrap();
            sleep(ms(1)).await;
            assert!(!answer.is_finished());

            let mut sent = vec![0; adu(is_rtu, 1, READ).len()];
            peer.read_exact(&mut sent).await.unwrap();
            peer.write_all(second).await.unwrap();
            assert_eq!(answer.await.unwrap().unwrap(), VALUE);
            assert!(client.is_connected());
        }
    }
}

/// The end of sending, the answer and the deadline are all there when the client wakes.
#[tokio::test(start_paused = true)]
async fn an_answer_counts_even_if_the_client_wakes_long_after_its_time() {
    for is_rtu in [false, true] {
        let (stream, mut controls) = if is_rtu {
            controlled_rtu_transport()
        } else {
            controlled_transport()
        };
        let client = if is_rtu {
            ModbusClient::from_rtu_stream(stream, no_retries())
        } else {
            ModbusClient::from_stream(stream, no_retries())
        };
        let answer = ask(&client, 1, READ);
        let request = controls.sent_rx.recv().await.unwrap();

        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        let response = if is_rtu {
            rtu_frame(1, VALUE)
        } else {
            mbap_response(&request, VALUE)
        };
        controls.response_tx.send(response).unwrap();
        advance(10 * TIMEOUT).await;
        assert_eq!(answer.await.unwrap().unwrap(), VALUE);
        assert!(client.is_connected());
    }
}

/// A port that takes five bytes of the first frame, and then fails once.
struct FailingPort {
    stream: DuplexStream,
    taken: usize,
}

impl AsyncRead for FailingPort {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for FailingPort {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let len = match self.taken {
            0 => 5,
            5 => {
                self.taken += 1;
                return Poll::Ready(Err(io::Error::other("the port has failed")));
            }
            _ => bytes.len(),
        };
        self.taken += len;
        Pin::new(&mut self.stream).poll_write(cx, &bytes[..len])
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        unreachable!()
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        unreachable!()
    }
}

/// At 1,100 baud, a byte takes 10 ms.
fn slow_line() -> RtuConfig {
    RtuConfig::new(1_100, RtuSerialFormat::EightEvenOne, TIMEOUT).unwrap()
}

/// What the port has taken still leaves after the failure.
#[tokio::test(start_paused = true)]
async fn a_failed_write_on_serial_is_over_when_the_port_is_empty() {
    let (stream, mut peer) = duplex(64);
    let port = FailingPort { stream, taken: 0 };
    let line = slow_line();
    let client = ModbusClient::from_serial_port(port, &line, no_retries());
    let start = Instant::now();
    let error = client.request(UnitId(1), READ).await.unwrap_err();
    assert!(
        matches!(&error, ClientError::SendFailed(error) if error.to_string().contains("port")),
        "{error:?}"
    );
    assert_eq!(start.elapsed(), ms(50));
    peer.read_exact(&mut [0; 5]).await.unwrap();

    // It counts as a request whose answer was lost.
    let answer = ask(&client, 1, READ);
    let mut sent = [0; 8];
    peer.read_exact(&mut sent).await.unwrap();
    assert_eq!(sent[..], adu(true, 0, READ));
    assert_eq!(start.elapsed(), ms(50) + TIMEOUT + line.quiet_time());
    give_up(answer).await;
}

/// The core stops a frame that takes too long. The next one must not follow it closely.
#[tokio::test(start_paused = true)]
async fn a_frame_that_was_stopped_on_serial_leaves_the_port_before_the_next() {
    let (stream, mut peer) = duplex(6);
    // Nothing but the port keeps the next request back for longer than the quiet time.
    let line = slow_line()
        .with_turnaround_time(ms(0))
        .with_quiet_time(ms(35))
        .unwrap();
    let config = ClientConfig {
        send_timeout: Some(ms(0)),
        ..no_retries()
    };
    let client = ModbusClient::from_serial_port(stream, &line, config);
    let start = Instant::now();
    let first = ask(&client, 0, WRITE);
    // The port has room again just before the limit of 2,560 ms, and takes one byte more.
    sleep(ms(2_555)).await;
    peer.read_exact(&mut [0; 1]).await.unwrap();
    let error = first.await.unwrap().unwrap_err();
    assert!(matches!(error, ClientError::Timeout), "{error:?}");
    assert_eq!(start.elapsed(), ms(2_560));

    let second = ask(&client, 0, WRITE);
    peer.read_exact(&mut [0; 6]).await.unwrap();
    let mut sent = [0; 1];
    peer.read_exact(&mut sent).await.unwrap();
    assert_eq!(sent, [0]);
    // One byte went in at 2,555 ms. It left at 2,565 ms, and then the line was silent.
    assert_eq!(start.elapsed(), ms(2_565 + 35));
    give_up(second).await;
}

/// What the stream has taken can still arrive, but it gets nothing more of that frame.
#[tokio::test(start_paused = true)]
async fn a_write_that_was_reported_as_timed_out_is_not_handed_over_later() {
    for kind in ["Modbus/TCP", "RTU over TCP", "serial"] {
        let (stream, mut peer) = duplex(5);
        let is_rtu = kind != "Modbus/TCP";
        let client = match kind {
            "Modbus/TCP" => ModbusClient::from_stream(stream, no_retries()),
            "RTU over TCP" => ModbusClient::from_rtu_stream(stream, no_retries()),
            _ => ModbusClient::from_serial_port(stream, &slow_line(), no_retries()),
        };
        // The peer reads nothing, so only the start of the frame leaves.
        let error = client.request(UnitId(1), WRITE).await.unwrap_err();
        assert!(matches!(error, ClientError::Timeout), "{kind}: {error:?}");
        assert!(error.sending_began());

        let next = ask(&client, 1, READ);
        let mut received = Vec::new();
        let _ = timeout(ms(3_000), peer.read_to_end(&mut received)).await;
        let (part, rest) = received.split_at(5);
        assert_eq!(part, &adu(is_rtu, 1, WRITE)[..5], "{kind}");
        if kind == "serial" {
            assert_eq!(rest, adu(true, 0, READ), "{kind}");
        } else {
            assert_eq!(rest, [], "{kind}");
            let error = next.await.unwrap().unwrap_err();
            assert!(matches!(error, ClientError::NotConnected), "{error:?}");
        }
    }
}

// Unit 0

#[tokio::test(start_paused = true)]
async fn unit_0_is_the_device_itself_if_the_client_is_told_so() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        unit_zero: UnitZero::Device,
        ..no_retries()
    };
    let client = ModbusClient::from_stream(stream, config);
    for (pdu, answer) in [
        (READ, VALUE),
        (WRITE, WRITE),
        (READ, &[0x83, 2]),
        (WRITE, &[0x86, 4]),
    ] {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        let result = ask(&client, 0, pdu);
        let request = controls.sent_rx.recv().await.unwrap();
        assert_eq!((request.unit_id(), &request.pdu[..]), (0, pdu));
        sleep(ms(10)).await;
        assert!(!result.is_finished(), "it waits for the answer");
        controls
            .response_tx
            .send(mbap_response(&request, answer))
            .unwrap();
        match result.await.unwrap() {
            Ok(received) => assert_eq!(received, answer),
            Err(ClientError::Exception(exception)) => {
                assert_eq!(exception.exception_code.code(), answer[1]);
                assert_eq!(exception.function_code.code(), pdu[0]);
            }
            Err(error) => panic!("{error:?}"),
        }
    }

    // The typed methods know it too.
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let (values, ()) = tokio::join!(client.read_holding_registers(UnitId(0), 0, 1), async {
        let request = controls.sent_rx.recv().await.unwrap();
        controls
            .response_tx
            .send(mbap_response(&request, VALUE))
            .unwrap();
    });
    assert_eq!(values.unwrap(), [42]);
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::ReuseEligible
    );
}

/// A broadcast has transaction number 0, which no request with an answer has. A device can
/// answer it at any time, also when the client that sent it has ended.
#[tokio::test(start_paused = true)]
async fn only_an_answer_to_a_broadcast_leaves_the_connection_good() {
    let duplicate = SessionRetirementReason::UnknownOrDuplicateResponse;
    for has_sent_one in [true, false] {
        // The number and the unit of each answer.
        for (answers, verdict) in [
            (&[][..], SessionReuseVerdict::ReuseEligible),
            (&[(0, 0)], SessionReuseVerdict::ReuseEligible),
            (&[(0, 0), (0, 0)], SessionReuseVerdict::ReuseEligible),
            (&[(0, 1)], retire(duplicate)),
            (&[(1, 0)], retire(duplicate)),
        ] {
            let (stream, mut controls) = controlled_transport();
            let client = ModbusClient::from_stream(stream, no_retries());
            if has_sent_one {
                controls.outcome_tx.send(SendOutcome::Success).unwrap();
                assert_eq!(client.request(UnitId(0), WRITE).await.unwrap(), "");
                let broadcast = controls.sent_rx.recv().await.unwrap();
                assert_eq!(mbap_transaction_id(&broadcast), 0);
            }
            for (number, unit_id) in answers {
                let answer = mbap_frame(*number, *unit_id, WRITE);
                controls.response_tx.send(answer).unwrap();
            }
            sleep(ms(1)).await;
            client.shutdown().await;
            assert_eq!(client.session_reuse_verdict(), verdict, "{answers:?}");
        }
    }
}

// Settings of one request

#[tokio::test(start_paused = true)]
async fn sending_can_have_a_limit_of_its_own() {
    for is_rtu in [false, true] {
        let config = ClientConfig {
            send_timeout: Some(ms(300)),
            ..no_retries()
        };
        let (client, _peer) = connect_with(is_rtu, 5, config);
        let start = Instant::now();
        let error = client.request(UnitId(1), READ).await.unwrap_err();
        assert!(matches!(error, ClientError::Timeout), "{error:?}");
        assert_eq!(start.elapsed(), ms(300));
    }
}

#[tokio::test(start_paused = true)]
async fn the_pause_lies_between_the_end_of_a_request_and_the_next_one() {
    for is_rtu in [false, true] {
        let config = ClientConfig {
            max_in_flight: 1,
            pause: ms(50),
            ..no_retries()
        };
        let (client, mut peer) = connect_with(is_rtu, 1_024, config);
        for expected in [Duration::ZERO, ms(50)] {
            let start = Instant::now();
            let answer = ask(&client, 1, READ);
            let mut request = adu(is_rtu, 0, READ);
            peer.read_exact(&mut request).await.unwrap();
            assert_eq!(start.elapsed(), expected);
            // Modbus/TCP has the number of the request in these bytes. RTU does not use it.
            let number = u16::from_be_bytes([request[0], request[1]]);
            let response = adu(is_rtu, number, VALUE);
            peer.write_all(&response).await.unwrap();
            answer.await.unwrap().unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_options_of_a_handle_count_for_its_requests_only() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: TIMEOUT,
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: ms(100),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);
    let patient = client.with(RequestOptions::new().timeout(5 * TIMEOUT));
    let once = client.with(RequestOptions::new().repeat(Repeat::Never));
    for (client, time, attempts) in [
        (&client, 2 * TIMEOUT + ms(100), 2),
        (&patient, 10 * TIMEOUT + ms(100), 2),
        (&once, TIMEOUT, 1),
    ] {
        for _ in 0..attempts {
            controls.outcome_tx.send(SendOutcome::Success).unwrap();
        }
        let start = Instant::now();
        let result = client.read_holding_registers(UnitId(1), 0, 1).await;
        assert_eq!(start.elapsed(), time);
        match result.unwrap_err() {
            ClientError::RetriesExhausted {
                attempts: 2,
                last_error,
            } if attempts == 2 => assert!(matches!(*last_error, ClientError::Timeout)),
            ClientError::Timeout if attempts == 1 => {}
            error => panic!("{error:?}"),
        }
        for _ in 0..attempts {
            controls.sent_rx.try_recv().unwrap();
        }
        assert!(controls.sent_rx.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn a_custom_function_is_repeated_only_if_its_caller_says_so() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: TIMEOUT,
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: ms(0),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);
    let reading = client.with(RequestOptions::new().repeat(Repeat::AsRead));
    for (client, attempts) in [(&client, 1), (&reading, 2)] {
        for _ in 0..attempts {
            controls.outcome_tx.send(SendOutcome::Success).unwrap();
        }
        client.request(UnitId(1), &[0x41, 7]).await.unwrap_err();
        for _ in 0..attempts {
            assert_eq!(controls.sent_rx.try_recv().unwrap().pdu, &[0x41, 7][..]);
        }
        assert!(controls.sent_rx.try_recv().is_err());
    }
    let refused = reading.write_single_register(UnitId(1), 0, 1).await;
    assert!(matches!(
        refused,
        Err(ClientError::Refused(SubmitError::NotARead {
            function_code: 6
        }))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_stated_length_and_unused_bits_are_checked_as_the_options_say() {
    const BITS: &[u8] = &[0x01, 0, 0, 0, 3];
    let fixed = RequestOptions::new().answer_length(LengthRule::Fixed(2));
    let lenient = RequestOptions::new().accept_unused_bits(true);
    let plain = RequestOptions::new();
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    for (options, request, answer, is_good) in [
        (plain, &[0x41, 7][..], &[0x41, 1][..], true),
        (fixed, &[0x41, 7], &[0x41, 1], false),
        (fixed, &[0x41, 7], &[0x41, 1, 2], true),
        (plain, BITS, &[0x01, 1, 0xFF], false),
        (lenient, BITS, &[0x01, 1, 0xFF], true),
    ] {
        let (sent, result) = send(&client.with(options), &mut controls, request).await;
        controls
            .response_tx
            .send(mbap_response(&sent, answer))
            .unwrap();
        match result.await.unwrap() {
            Ok(received) => assert!(is_good && received == answer),
            Err(ClientError::BadAnswer(_)) => assert!(!is_good),
            Err(error) => panic!("{error:?}"),
        }
    }
}

// Errors

#[tokio::test(start_paused = true)]
async fn a_request_that_waits_too_long_for_its_turn_is_not_sent() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        turn_timeout: Some(ms(100)),
        ..no_retries()
    };
    let client = ModbusClient::from_stream(stream, config);
    let first = ask(&client, 1, READ);
    let request = controls.sent_rx.recv().await.unwrap();
    let start = Instant::now();
    let error = client.request(UnitId(1), WRITE).await.unwrap_err();
    assert!(matches!(error, ClientError::NotSent), "{error:?}");
    assert!(!error.sending_began());
    assert_eq!(start.elapsed(), ms(100));

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    controls
        .response_tx
        .send(mbap_response(&request, VALUE))
        .unwrap();
    assert_eq!(first.await.unwrap().unwrap(), VALUE);
    assert!(controls.sent_rx.try_recv().is_err());
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::ReuseEligible
    );
}

#[tokio::test(start_paused = true)]
async fn retries_that_are_used_up_are_counted_and_other_errors_stay_plain() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: TIMEOUT,
        retry: RetryConfig {
            max_retries: 2,
            retry_delay: ms(0),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);
    let busy = ExceptionCode::ServerDeviceBusy;
    let failed = ExceptionCode::ServerDeviceFailure;
    for (answers, attempts) in [
        (&[busy, busy, busy][..], Some(3)),
        (&[busy, failed], None),
        (&[failed], None),
    ] {
        let result = ask(&client, 1, WRITE);
        for code in answers {
            controls.outcome_tx.send(SendOutcome::Success).unwrap();
            let request = controls.sent_rx.recv().await.unwrap();
            let answer = Bytes::from(vec![0x86, code.code()]);
            controls
                .response_tx
                .send(mbap_response(&request, answer))
                .unwrap();
        }
        let error = result.await.unwrap().unwrap_err();
        assert!(error.sending_began());
        let error = match (error, attempts) {
            (
                ClientError::RetriesExhausted {
                    attempts,
                    last_error,
                },
                Some(expected),
            ) => {
                assert_eq!(attempts, expected);
                *last_error
            }
            (error, None) => error,
            (error, Some(_)) => panic!("{error:?}"),
        };
        let code = answers.last().unwrap();
        assert!(
            matches!(error, ClientError::Exception(exception) if exception.exception_code == *code),
            "{error:?}"
        );
    }
}

// The end of a client

/// The task cannot go on without its runtime, and nobody must wait for it.
#[test]
fn a_client_ends_with_the_runtime_of_its_task() {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
    };
    let (stream, controls) = controlled_transport();
    let first = runtime();
    let client = first.block_on(async { ModbusClient::from_stream(stream, no_retries()) });
    runtime().block_on(async {
        // The caller itself writes the frame. The task never runs again.
        let mut request = Box::pin(client.request(UnitId(1), READ));
        assert!(futures_util::poll!(&mut request).is_pending());
        first.shutdown_background();
        let error = request.await.unwrap_err();
        assert!(
            matches!(
                error,
                ClientError::ShuttingDown {
                    sending_began: true
                }
            ),
            "{error:?}"
        );
        let refused = client.request(UnitId(1), READ).await;
        assert!(matches!(refused, Err(ClientError::NotConnected)));
        client.shutdown().await;
    });
    assert!(is_dropped(&controls));
    assert_eq!(
        client.session_reuse_verdict(),
        retire(SessionRetirementReason::BackgroundTaskFailed)
    );
}

#[tokio::test(start_paused = true)]
async fn a_connection_can_be_taken_only_after_a_clean_shutdown() {
    let clean = || {
        let (stream, controls) = controlled_transport();
        (ModbusClient::from_stream(stream, no_retries()), controls)
    };

    let (client, controls) = clean();
    let taken = client.shutdown_and_take::<ControlledStream>().await;
    assert!(taken.is_some());
    assert!(!is_dropped(&controls));
    assert!(
        client
            .shutdown_and_take::<ControlledStream>()
            .await
            .is_none()
    );

    // It is something else.
    let (client, controls) = clean();
    assert!(client.shutdown_and_take::<DuplexStream>().await.is_none());
    assert!(is_dropped(&controls));

    // A shutdown closes it.
    let (client, controls) = clean();
    client.shutdown().await;
    assert!(is_dropped(&controls));
    assert!(
        client
            .shutdown_and_take::<ControlledStream>()
            .await
            .is_none()
    );

    // Something is in doubt.
    let (client, mut controls) = clean();
    let (_, answer) = send(&client, &mut controls, READ).await;
    give_up(answer).await;
    assert!(
        client
            .shutdown_and_take::<ControlledStream>()
            .await
            .is_none()
    );
    assert!(is_dropped(&controls));
}

/// The caller of the shutdown goes away at once, and a handle stays.
#[tokio::test(start_paused = true)]
async fn a_shutdown_closes_the_connection_also_without_its_caller() {
    for takes in [false, true] {
        let (stream, mut controls) = controlled_transport();
        let client = ModbusClient::from_stream(stream, no_retries());
        let (request, answer) = send(&client, &mut controls, READ).await;
        if takes {
            let mut end = pin!(client.shutdown_and_take::<ControlledStream>());
            assert!(futures_poll(end.as_mut()).await.is_pending());
        } else {
            let mut end = pin!(client.shutdown());
            assert!(futures_poll(end.as_mut()).await.is_pending());
        }
        sleep(ms(1)).await;
        assert!(!is_dropped(&controls), "a request is on its way");

        let response = mbap_response(&request, VALUE);
        controls.response_tx.send(response).unwrap();
        assert_eq!(answer.await.unwrap().unwrap(), VALUE);
        sleep(ms(1)).await;
        assert!(is_dropped(&controls), "takes: {takes}");
        assert_eq!(
            client.session_reuse_verdict(),
            SessionReuseVerdict::ReuseEligible
        );
    }
}

/// The client has ended, but who waits for the connection has not run since then.
#[tokio::test(start_paused = true)]
async fn a_connection_that_nobody_waits_for_any_more_closes() {
    let (stream, controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    let mut first = Box::pin(client.shutdown_and_take::<ControlledStream>());
    let mut second = Box::pin(client.shutdown_and_take::<ControlledStream>());
    assert!(futures_poll(first.as_mut()).await.is_pending());
    assert!(futures_poll(second.as_mut()).await.is_pending());
    sleep(ms(1)).await;
    assert!(!is_dropped(&controls));
    drop(first);
    assert!(!is_dropped(&controls), "the second one waits");
    drop(second);
    assert!(is_dropped(&controls));
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_leaves_the_connection_to_the_one_who_takes_it() {
    let (stream, controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    let ((), first, second) = tokio::join!(
        client.shutdown(),
        client.shutdown_and_take::<ControlledStream>(),
        client.shutdown_and_take::<ControlledStream>(),
    );
    assert_eq!((first.is_some(), second.is_some()), (true, false));
    assert!(!is_dropped(&controls));
}

/// The client has ended, and the connection waits for the one who takes it.
#[tokio::test(start_paused = true)]
async fn abort_closes_a_connection_that_nobody_has_taken_yet() {
    let (stream, controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    let mut taking = pin!(client.shutdown_and_take::<ControlledStream>());
    assert!(futures_poll(taking.as_mut()).await.is_pending());
    sleep(ms(1)).await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::ReuseEligible
    );
    assert!(!is_dropped(&controls));
    client.abort();
    assert!(is_dropped(&controls));
    assert!(taking.await.is_none());
    assert_eq!(
        client.session_reuse_verdict(),
        retire(SessionRetirementReason::Aborted)
    );
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_lets_a_frame_go_out_to_its_end() {
    for is_rtu in [false, true] {
        let (client, mut peer) = connect(is_rtu, 5);
        let answer = ask(&client, 1, READ);
        yield_now().await;
        give_up(answer).await;
        let mut sent = Vec::new();
        let ((), read) = tokio::join!(client.shutdown(), peer.read_to_end(&mut sent));
        read.unwrap();
        assert_eq!(sent, adu(is_rtu, 1, READ));
    }
}

/// The task writes the second frame right after it has the answer to the first request.
#[tokio::test(start_paused = true)]
async fn a_result_is_not_lost_if_the_connection_panics() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    let first = ask(&client, 1, READ);
    let request = controls.sent_rx.recv().await.unwrap();
    let second = ask(&client, 1, READ);
    yield_now().await;

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let response = mbap_response(&request, VALUE);
    controls.response_tx.send(response).unwrap();
    controls.outcome_tx.send(SendOutcome::Panic).unwrap();
    let first = timeout(10 * TIMEOUT, first).await;
    let first = first.expect("nobody wakes the first caller");
    assert_eq!(first.unwrap().unwrap(), VALUE);
    let error = second.await.unwrap().unwrap_err();
    assert!(
        matches!(
            error,
            ClientError::ShuttingDown {
                sending_began: true
            }
        ),
        "{error:?}"
    );
    assert!(is_dropped(&controls));
    assert_eq!(
        client.session_reuse_verdict(),
        retire(SessionRetirementReason::BackgroundTaskFailed)
    );
}

#[tokio::test(start_paused = true)]
async fn a_part_of_a_frame_at_the_end_makes_the_connection_unusable() {
    let (client, mut peer) = connect(false, 1_024);
    peer.write_all(&adu(false, 1, VALUE)[..8]).await.unwrap();
    yield_now().await;
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        retire(SessionRetirementReason::UnknownOrDuplicateResponse)
    );
}

#[tokio::test(start_paused = true)]
async fn a_client_lives_as_long_as_one_of_its_handles() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, no_retries());
    let other = client.with(RequestOptions::new());
    drop(client);
    sleep(ms(1)).await;
    assert!(other.is_connected());
    let (request, answer) = send(&other, &mut controls, READ).await;
    controls
        .response_tx
        .send(mbap_response(&request, VALUE))
        .unwrap();
    assert_eq!(answer.await.unwrap().unwrap(), VALUE);
    drop(other);
    sleep(ms(1)).await;
    assert!(is_dropped(&controls));
}

/// A stream that notes whether its end was asked for. It ends at once, or after a time.
struct Ending {
    stream: DuplexStream,
    asked: Arc<AtomicUsize>,
    delay: Option<Pin<Box<Sleep>>>,
}

impl AsyncRead for Ending {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Ending {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        match &mut self.delay {
            Some(delay) => delay.as_mut().poll(cx).map(Ok),
            None => Poll::Ready(Ok(())),
        }
    }
}

const NEVER: Duration = Duration::from_secs(3_600);

fn ending_stream(delay: Option<Duration>) -> (Ending, DuplexStream, Arc<AtomicUsize>) {
    let (stream, peer) = duplex(1_024);
    let asked = Arc::new(AtomicUsize::new(0));
    let stream = Ending {
        stream,
        asked: Arc::clone(&asked),
        delay: delay.map(|delay| Box::pin(sleep(delay))),
    };
    (stream, peer, asked)
}

fn ending(delay: Option<Duration>) -> (ModbusClient, DuplexStream, Arc<AtomicUsize>) {
    let (stream, peer, asked) = ending_stream(delay);
    (ModbusClient::from_stream(stream, no_retries()), peer, asked)
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_ends_the_stream_in_order_unless_a_write_has_no_answer() {
    for (request, count) in [(None, 1), (Some(READ), 1), (Some(WRITE), 0)] {
        let (client, _peer, asked) = ending(None);
        if let Some(request) = request {
            let result = client.request(UnitId(1), request).await;
            assert!(matches!(result, Err(ClientError::Timeout)), "{result:?}");
        }
        client.shutdown().await;
        assert_eq!(asked.load(Ordering::Relaxed), count, "{request:?}");
    }

    let (client, _peer, asked) = ending(None);
    assert!(client.shutdown_and_take::<Ending>().await.is_some());
    assert_eq!(asked.load(Ordering::Relaxed), 0, "it goes on elsewhere");

    let (client, _peer, asked) = ending(None);
    client.abort();
    client.shutdown().await;
    assert_eq!(asked.load(Ordering::Relaxed), 0);

    let (port, _peer, asked) = ending_stream(None);
    let client = ModbusClient::from_serial_port(port, &slow_line(), no_retries());
    client.shutdown().await;
    assert_eq!(asked.load(Ordering::Relaxed), 0, "a serial line has no end");
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_returns_as_soon_as_the_stream_has_ended() {
    let delay = no_retries().shutdown_timeout / 4;
    let (client, _peer, asked) = ending(Some(delay));
    let start = Instant::now();
    client.shutdown().await;
    assert_eq!(start.elapsed(), delay);
    assert_ne!(asked.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_does_not_end_costs_only_the_shutdown_timeout() {
    let limit = no_retries().shutdown_timeout;
    let (client, mut peer, _asked) = ending(Some(NEVER));
    let start = Instant::now();
    client.shutdown().await;
    assert_eq!(start.elapsed(), limit);
    assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0, "it is closed");

    // `abort` does not wait for it.
    let (client, mut peer, asked) = ending(Some(NEVER));
    let start = Instant::now();
    let shutdown = client.clone();
    let shutdown = tokio::spawn(async move { shutdown.shutdown().await });
    sleep(limit / 2).await;
    assert_ne!(asked.load(Ordering::Relaxed), 0);
    client.abort();
    shutdown.await.unwrap();
    assert_eq!(start.elapsed(), limit / 2);
    assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0, "it is closed");

    // The peer was told that nothing more comes, so nobody can go on with it.
    let (client, _peer, asked) = ending(Some(NEVER));
    let shutdown = client.clone();
    tokio::spawn(async move { shutdown.shutdown().await });
    sleep(ms(1)).await;
    assert_ne!(asked.load(Ordering::Relaxed), 0);
    assert!(client.shutdown_and_take::<Ending>().await.is_none());
}
