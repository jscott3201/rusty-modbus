//! Spec V1.1b3 §7 and client safety policy: retries preserve request semantics.

#[path = "../../rusty-modbus-client/tests/support/mod.rs"]
mod support;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use rusty_modbus_client::{
    ClientConfig, ClientError, ModbusClient, RequestOptions, RetryConfig, SessionRetirementReason,
    SessionReuseVerdict,
};
use rusty_modbus_types::{ExceptionCode, UnitId};
use support::{
    SendOutcome, controlled_rtu_transport, controlled_transport, mbap_response, rtu_frame,
};

fn config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(1),
        },
        ..ClientConfig::default()
    }
}

async fn poll_once<F: Future>(future: Pin<&mut F>) -> Option<F::Output> {
    // The task of the client goes first.
    tokio::task::yield_now().await;
    tokio::select! {
        biased;
        output = future => Some(output),
        () = std::future::ready(()) => None,
    }
}

const BUSY: &[u8] = &[0x83, 0x06];
const VALUE: &[u8] = &[0x03, 0x02, 0x00, 0x2A];

#[tokio::test]
async fn acknowledge_is_terminal() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, &[0x83, 0x05][..]))
        .unwrap();

    assert!(matches!(
        request.await,
        Err(ClientError::Exception(exception))
            if exception.exception_code == ExceptionCode::Acknowledge
    ));
    assert!(controls.sent_rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn typed_tcp_and_rtu_writes_do_not_replay_response_timeout() {
    let (tcp_stream, mut tcp_controls) = controlled_transport();
    let tcp_client = ModbusClient::from_stream(tcp_stream, config());
    tcp_controls.outcome_tx.send(SendOutcome::Success).unwrap();

    assert!(matches!(
        tcp_client.write_single_register(UnitId(1), 0, 0x1234).await,
        Err(ClientError::Timeout)
    ));
    assert_eq!(tcp_controls.sent_rx.try_recv().unwrap().pdu[0], 0x06);
    assert!(tcp_controls.sent_rx.try_recv().is_err());

    let (rtu_stream, mut rtu_controls) = controlled_rtu_transport();
    let rtu_client = ModbusClient::from_rtu_stream(rtu_stream, config());
    rtu_controls.outcome_tx.send(SendOutcome::Success).unwrap();

    assert!(matches!(
        rtu_client
            .read_write_multiple_registers(UnitId(1), 0, 1, 0, &[0x1234])
            .await,
        Err(ClientError::Timeout)
    ));
    assert_eq!(rtu_controls.sent_rx.try_recv().unwrap().pdu[0], 0x17);
    assert!(rtu_controls.sent_rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_timeout_retries_a_read_and_remains_bounded() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, config());
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    controls.outcome_tx.send(SendOutcome::Success).unwrap();

    let peer = async {
        let request = controls.sent_rx.recv().await.unwrap();
        assert_eq!(request.pdu[0], 0x03);
        let retry = controls.sent_rx.recv().await.unwrap();
        assert_eq!(retry.pdu, request.pdu);
        controls
            .response_tx
            .send(mbap_response(&retry, VALUE))
            .unwrap();
    };
    let (value, ()) = tokio::join!(client.read_holding_registers(UnitId(1), 0, 1), peer);

    assert_eq!(value.unwrap(), vec![0x002A]);
    assert!(controls.sent_rx.try_recv().is_err());
}

/// RTU carries no request number, so its connection cannot be used after a timeout. The device
/// is what did not answer.
#[tokio::test(start_paused = true)]
async fn a_request_that_cannot_be_retried_keeps_its_own_result() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, config());
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let error = client
        .read_holding_registers(UnitId(1), 0, 1)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            ClientError::RetriesExhausted { attempts: 1, last_error }
                if matches!(**last_error, ClientError::Timeout)
        ),
        "{error:?}"
    );
    assert!(controls.sent_rx.try_recv().is_ok());
    assert!(controls.sent_rx.try_recv().is_err());

    // A device that is busy has answered. The connection ends before the retry.
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, config());
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut read = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(read.as_mut()).await.is_none());
    assert!(controls.sent_rx.try_recv().is_ok());
    controls.response_tx.send(rtu_frame(1, BUSY)).unwrap();
    assert!(poll_once(read.as_mut()).await.is_none());
    drop(controls.response_tx);
    let error = read.await.unwrap_err();
    assert!(
        matches!(
            &error,
            ClientError::RetriesExhausted { attempts: 1, last_error }
                if matches!(**last_error, ClientError::Exception(_))
        ),
        "{error:?}"
    );
    assert!(controls.sent_rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_request_without_an_answer_does_not_disturb_the_others() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, config());
    let patient = client.with(RequestOptions::new().timeout(Duration::from_hours(1)));
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    controls.outcome_tx.send(SendOutcome::Success).unwrap();

    let mut write = Box::pin(client.write_single_register(UnitId(1), 0, 1));
    let mut read = Box::pin(patient.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(write.as_mut()).await.is_none());
    assert!(poll_once(read.as_mut()).await.is_none());
    let sent_write = controls.sent_rx.try_recv().unwrap();
    let sent_read = controls.sent_rx.try_recv().unwrap();

    assert!(matches!(write.await, Err(ClientError::Timeout)));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::RequestTimedOut)
    );

    // The other one goes on. The answer to a request that is over changes nothing.
    let late = mbap_response(&sent_write, &[0x06, 0, 0, 0, 1][..]);
    controls.response_tx.send(late).unwrap();
    assert!(poll_once(read.as_mut()).await.is_none());
    controls
        .response_tx
        .send(mbap_response(&sent_read, VALUE))
        .unwrap();
    assert_eq!(read.await.unwrap(), [0x002A]);
    assert!(client.is_connected());
}
