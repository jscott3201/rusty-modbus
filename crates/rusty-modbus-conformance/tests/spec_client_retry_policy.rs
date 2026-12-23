//! Spec V1.1b3 §7 and client safety policy: retries preserve request semantics.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use rusty_modbus_client::{
    ClientConfig, ClientError, ModbusClient, RetryConfig, SessionRetirementReason,
    SessionReuseVerdict,
};
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_tcp::TransportError;
use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
use rusty_modbus_types::{ExceptionCode, MbapHeader, UnitId};
use tokio::sync::mpsc;

enum SendOutcome {
    Success,
    Timeout,
    LineBusy,
}

struct PolicySink {
    sent: mpsc::UnboundedSender<Frame>,
    outcomes: mpsc::UnboundedReceiver<SendOutcome>,
}

impl TransportSink for PolicySink {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        self.sent
            .send(frame)
            .map_err(|_| TransportError::Disconnected)?;
        match self.outcomes.recv().await {
            Some(SendOutcome::Success) => Ok(()),
            Some(SendOutcome::Timeout) => Err(TransportError::Timeout),
            Some(SendOutcome::LineBusy) => Err(TransportError::LineBusy),
            None => Err(TransportError::Disconnected),
        }
    }
}

struct PolicyStream {
    responses: mpsc::UnboundedReceiver<Result<Frame, TransportError>>,
}

impl TransportStream for PolicyStream {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        self.responses
            .recv()
            .await
            .unwrap_or(Err(TransportError::Disconnected))
    }
}

struct PolicyControls {
    sent: mpsc::UnboundedReceiver<Frame>,
    outcomes: mpsc::UnboundedSender<SendOutcome>,
    responses: mpsc::UnboundedSender<Result<Frame, TransportError>>,
}

fn policy_transport() -> (PolicySink, PolicyStream, PolicyControls) {
    let (sent_tx, sent_rx) = mpsc::unbounded_channel();
    let (outcome_tx, outcome_rx) = mpsc::unbounded_channel();
    let (response_tx, response_rx) = mpsc::unbounded_channel();
    (
        PolicySink {
            sent: sent_tx,
            outcomes: outcome_rx,
        },
        PolicyStream {
            responses: response_rx,
        },
        PolicyControls {
            sent: sent_rx,
            outcomes: outcome_tx,
            responses: response_tx,
        },
    )
}

fn config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(1),
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    }
}

async fn poll_once<F: Future>(future: Pin<&mut F>) -> Option<F::Output> {
    tokio::select! {
        biased;
        output = future => Some(output),
        () = std::future::ready(()) => None,
    }
}

fn mbap_response(request: &Frame, pdu: &'static [u8]) -> Frame {
    let FrameHeader::Mbap(header) = request.header else {
        panic!("expected MBAP request header");
    };
    Frame {
        header: FrameHeader::Mbap(MbapHeader::new(
            header.transaction_id.get(),
            request.unit_id(),
            pdu.len() as u16,
        )),
        pdu: Bytes::from_static(pdu),
    }
}

#[tokio::test]
async fn acknowledge_is_terminal_even_when_selected_for_retry() {
    let (sink, stream, mut controls) = policy_transport();
    let mut client_config = config();
    client_config.retry.retryable_exceptions = vec![ExceptionCode::Acknowledge];
    let client = ModbusClient::from_transport(sink, stream, client_config);

    controls.outcomes.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent.try_recv().unwrap();
    controls
        .responses
        .send(Ok(mbap_response(&sent, &[0x83, 0x05])))
        .unwrap();

    assert!(matches!(
        request.await,
        Err(ClientError::Exception(exception))
            if exception.exception_code == ExceptionCode::Acknowledge
    ));
    assert!(controls.sent.try_recv().is_err());
}

#[tokio::test]
async fn typed_tcp_and_rtu_writes_do_not_replay_response_timeout() {
    let (tcp_sink, tcp_stream, mut tcp_controls) = policy_transport();
    let tcp_client = ModbusClient::from_transport(tcp_sink, tcp_stream, config());
    tcp_controls.outcomes.send(SendOutcome::Success).unwrap();

    assert!(matches!(
        tcp_client.write_single_register(UnitId(1), 0, 0x1234).await,
        Err(ClientError::Timeout)
    ));
    assert_eq!(tcp_controls.sent.try_recv().unwrap().pdu[0], 0x06);
    assert!(tcp_controls.sent.try_recv().is_err());

    let (rtu_sink, rtu_stream, mut rtu_controls) = policy_transport();
    let rtu_client = ModbusClient::from_rtu_transport(rtu_sink, rtu_stream, config());
    rtu_controls.outcomes.send(SendOutcome::Success).unwrap();

    assert!(matches!(
        rtu_client
            .read_write_multiple_registers(UnitId(1), 0, 1, 0, &[0x1234])
            .await,
        Err(ClientError::Timeout)
    ));
    assert_eq!(rtu_controls.sent.try_recv().unwrap().pdu[0], 0x17);
    assert!(rtu_controls.sent.try_recv().is_err());
}

#[tokio::test]
async fn transport_timeout_retries_read_and_remains_bounded() {
    let (sink, stream, mut controls) = policy_transport();
    let client = ModbusClient::from_transport(sink, stream, config());
    controls.outcomes.send(SendOutcome::Timeout).unwrap();
    controls.outcomes.send(SendOutcome::Success).unwrap();

    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_eq!(controls.sent.try_recv().unwrap().pdu[0], 0x03);
    tokio::time::sleep(Duration::from_millis(2)).await;
    assert!(poll_once(request.as_mut()).await.is_none());
    let retry = controls.sent.try_recv().unwrap();
    controls
        .responses
        .send(Ok(mbap_response(&retry, &[0x03, 0x02, 0x00, 0x2A])))
        .unwrap();

    assert_eq!(request.await.unwrap(), vec![0x002A]);
    assert!(controls.sent.try_recv().is_err());
}

/// A connection that carries no request number cannot be used after a timeout, so the
/// retry finds it closed. The device is what did not answer.
#[tokio::test(start_paused = true)]
async fn a_retry_that_finds_the_connection_closed_leaves_the_timeout_as_the_result() {
    // The reader has seen the end before the retry, or the retry finds it.
    for reader_sees_the_end in [true, false] {
        for busy in [false, true] {
            let (sink, stream, controls) = policy_transport();
            let client = ModbusClient::from_transport(sink, stream, config());
            let PolicyControls {
                mut sent,
                outcomes,
                responses,
            } = controls;
            outcomes.send(SendOutcome::Success).unwrap();
            let mut read = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
            assert!(poll_once(read.as_mut()).await.is_none());
            let request = sent.try_recv().unwrap();

            let first = if busy {
                Ok(mbap_response(&request, &[0x83, 0x06]))
            } else {
                Err(TransportError::NoAnswer {
                    request: request.header,
                })
            };
            responses.send(first).unwrap();
            drop(outcomes);
            let _open = (!reader_sees_the_end).then_some(responses);

            let error = read.await.unwrap_err();
            match error {
                ClientError::RetriesExhausted {
                    attempts: 2,
                    last_error,
                } if !busy => assert!(matches!(*last_error, ClientError::Timeout)),
                // A device that is busy has answered.
                ClientError::NotConnected if busy && reader_sees_the_end => {}
                ClientError::Transport(TransportError::Disconnected)
                    if busy && !reader_sees_the_end => {}
                error => panic!("{error:?}"),
            }
        }
    }
}

#[tokio::test]
async fn a_request_that_a_busy_line_kept_back_is_not_retried_and_leaves_no_doubt() {
    let (sink, stream, mut controls) = policy_transport();
    let client = ModbusClient::from_rtu_transport(sink, stream, config());

    for unit_id in [1, 0] {
        controls.outcomes.send(SendOutcome::LineBusy).unwrap();
        let result = client.write_single_register(UnitId(unit_id), 0, 1).await;
        assert!(
            matches!(
                result,
                Err(ClientError::Transport(TransportError::LineBusy))
            ),
            "{result:?}"
        );
        assert!(controls.sent.try_recv().is_ok());
    }
    controls.outcomes.send(SendOutcome::LineBusy).unwrap();
    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    assert!(matches!(
        result,
        Err(ClientError::Transport(TransportError::LineBusy))
    ));
    assert!(controls.sent.try_recv().is_ok());

    // Not one was tried again, and nothing is on its way to the device.
    assert!(controls.sent.try_recv().is_err());
    assert!(client.is_connected());
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::NotQuiescent
    );
}

#[tokio::test(start_paused = true)]
async fn a_transport_that_gets_no_answer_fails_that_request_as_a_timeout() {
    let (sink, stream, mut controls) = policy_transport();
    let mut client_config = config();
    // Only the transport can end the request.
    client_config.timeout = Duration::from_hours(1);
    let client = ModbusClient::from_transport(sink, stream, client_config);
    for _ in 0..3 {
        controls.outcomes.send(SendOutcome::Success).unwrap();
    }

    let mut write = Box::pin(client.write_single_register(UnitId(1), 0, 1));
    let mut read = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(write.as_mut()).await.is_none());
    assert!(poll_once(read.as_mut()).await.is_none());
    let (sent_write, sent_read) = (
        controls.sent.try_recv().unwrap(),
        controls.sent.try_recv().unwrap(),
    );

    let no_answer = |request: &Frame| {
        Err(TransportError::NoAnswer {
            request: request.header,
        })
    };
    let start = tokio::time::Instant::now();
    controls.responses.send(no_answer(&sent_write)).unwrap();
    assert!(matches!(write.await, Err(ClientError::Timeout)));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::RequestTimedOut)
    );

    // The other request goes on, and a read is tried again after its own timeout.
    assert!(poll_once(read.as_mut()).await.is_none());
    controls.responses.send(no_answer(&sent_read)).unwrap();
    let (value, ()) = tokio::join!(read, async {
        let retry = controls.sent.recv().await.unwrap();
        // An error for a request that is over changes nothing.
        controls.responses.send(no_answer(&sent_read)).unwrap();
        controls
            .responses
            .send(Ok(mbap_response(&retry, &[0x03, 0x02, 0x00, 0x2A])))
            .unwrap();
    });
    assert_eq!(value.unwrap(), [0x002A]);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(client.is_connected());
}
