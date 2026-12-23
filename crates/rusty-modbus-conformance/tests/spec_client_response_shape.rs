//! Spec V1.1b3 §§6.1–6.4 and §6.17: client success responses match the request shape.

#[path = "../../rusty-modbus-client/tests/support/mod.rs"]
mod support;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use rusty_modbus_client::{
    ClientConfig, ClientError, ModbusClient, RetryConfig, SessionRetirementReason,
    SessionReuseVerdict,
};
use rusty_modbus_codec::{DecodeError, EncodeError, decode_response};
use rusty_modbus_core::client::Reason;
use rusty_modbus_core::rtu::AnswerError;
use rusty_modbus_frame::OwnedResponsePdu;
use rusty_modbus_types::UnitId;
use support::{
    ControlledStream, SendOutcome, TransportControls, controlled_rtu_transport,
    controlled_transport, mbap_response, rtu_frame,
};
use tokio::sync::mpsc;

/// Every frame of the client goes out at once.
fn test_transport() -> (ControlledStream, TransportControls) {
    let (stream, controls) = controlled_transport();
    for _ in 0..4 {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
    }
    (stream, controls)
}

fn test_rtu_transport() -> (ControlledStream, TransportControls) {
    let (stream, controls) = controlled_rtu_transport();
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    (stream, controls)
}

fn config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    }
}

const TWO_FILE_RECORD_SUB_REQUESTS: &[u8] = &[
    0x06, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // first request group
    0x06, 0x00, 0x02, 0x00, 0x01, 0x00, 0x01, // second request group
];
const ONE_FILE_RECORD_RESPONSE: &[u8] = &[0x14, 0x04, 0x03, 0x06, 0x12, 0x34];
const TWO_FILE_RECORD_RESPONSES: &[u8] =
    &[0x14, 0x08, 0x03, 0x06, 0x12, 0x34, 0x03, 0x06, 0x56, 0x78];
const THREE_FILE_RECORD_RESPONSES: &[u8] = &[
    0x14, 0x0C, 0x03, 0x06, 0x12, 0x34, 0x03, 0x06, 0x56, 0x78, 0x03, 0x06, 0x9A, 0xBC,
];

async fn poll_once<F: Future>(future: Pin<&mut F>) -> Option<F::Output> {
    // The task of the client goes first.
    tokio::task::yield_now().await;
    tokio::select! {
        biased;
        output = future => Some(output),
        () = std::future::ready(()) => None,
    }
}

fn wrong_count<T>(result: Result<T, ClientError>, expected: usize, actual: usize) -> bool {
    let count = AnswerError::Count { expected, actual };
    matches!(result, Err(ClientError::BadAnswer(Reason::WrongAnswer(error))) if error == count)
}

#[tokio::test]
async fn tcp_typed_client_enforces_exact_length_padding_and_exception_shape() {
    let (stream, mut controls) = test_transport();
    let client = ModbusClient::from_stream(stream, config());

    let mut registers = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(registers.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &sent,
            &[0x03, 0x04, 0x00, 0x01, 0x00, 0x02][..],
        ))
        .unwrap();
    assert!(wrong_count(registers.await, 2, 4));

    let mut coils = Box::pin(client.read_coils(UnitId(1), 0, 9));
    assert!(poll_once(coils.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, &[0x01, 0x02, 0xFF, 0x80][..]))
        .unwrap();
    assert!(matches!(
        coils.await,
        Err(ClientError::BadAnswer(Reason::UnusedBits {
            mask: 0xFE,
            actual: 0x80
        }))
    ));

    let mut exception = Box::pin(client.read_input_registers(UnitId(1), 0, 125));
    assert!(poll_once(exception.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, &[0x84, 0x02][..]))
        .unwrap();
    assert!(matches!(exception.await, Err(ClientError::Exception(_))));
}

#[tokio::test]
async fn rtu_typed_client_uses_read_quantity_for_fc17_shape() {
    let (stream, mut controls) = test_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, config());

    let mut request =
        Box::pin(client.read_write_multiple_registers(UnitId(7), 0, 1, 0, &[0x0001, 0x0002]));
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 7);
    controls
        .response_tx
        .send(rtu_frame(7, &[0x17, 0x04, 0x00, 0x01, 0x00, 0x02][..]))
        .unwrap();

    assert!(wrong_count(request.await, 2, 4));
}

#[tokio::test]
async fn tcp_fc14_requires_one_normal_response_group_per_request_group() {
    let (stream, mut controls) = test_transport();
    let client = ModbusClient::from_stream(stream, config());

    let mut valid = Box::pin(client.read_file_record(UnitId(1), TWO_FILE_RECORD_SUB_REQUESTS));
    assert!(poll_once(valid.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, TWO_FILE_RECORD_RESPONSES))
        .unwrap();
    let response = valid.await.unwrap();
    assert_eq!(response.byte_count, 8);
    assert_eq!(response.data.as_ref(), &TWO_FILE_RECORD_RESPONSES[2..]);
    // The data follow a header of 7 bytes, the function code and the length.
    let received_at = controls.read_into.load(Ordering::SeqCst);
    assert_eq!(response.data.as_ptr().addr(), received_at + 9);
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::NotQuiescent
    );

    let mut missing = Box::pin(client.read_file_record(UnitId(1), TWO_FILE_RECORD_SUB_REQUESTS));
    assert!(poll_once(missing.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, ONE_FILE_RECORD_RESPONSE))
        .unwrap();
    assert!(wrong_count(missing.await, 3, 0));

    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::TypedResponseDataInvalid)
    );
}

#[tokio::test]
async fn tcp_fc14_extra_response_group_is_terminal_and_retires_stickily() {
    let (stream, mut controls) = test_transport();
    let client = ModbusClient::from_stream(
        stream,
        ClientConfig {
            retry: RetryConfig {
                max_retries: 3,
                ..RetryConfig::default()
            },
            ..config()
        },
    );

    let mut request = Box::pin(client.read_file_record(UnitId(1), TWO_FILE_RECORD_SUB_REQUESTS));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, THREE_FILE_RECORD_RESPONSES))
        .unwrap();
    assert!(wrong_count(request.await, 0, 4));
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::TypedResponseDataInvalid)
    );

    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::TypedResponseDataInvalid)
    );
}

#[tokio::test]
async fn rtu_fc14_uses_the_shared_normal_response_group_validator() {
    let (stream, mut controls) = test_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, config());

    let mut request = Box::pin(client.read_file_record(UnitId(7), TWO_FILE_RECORD_SUB_REQUESTS));
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 7);
    controls
        .response_tx
        .send(rtu_frame(7, ONE_FILE_RECORD_RESPONSE))
        .unwrap();
    assert!(wrong_count(request.await, 3, 0));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::TypedResponseDataInvalid)
    );
    client.shutdown().await;
}

#[tokio::test]
async fn fc14_exception_bypasses_cardinality_and_invalid_grouping_is_pre_send() {
    let (stream, mut controls) = test_transport();
    let client = ModbusClient::from_stream(stream, config());

    let malformed_request = [0x06, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00];
    assert!(matches!(
        client.read_file_record(UnitId(1), &malformed_request).await,
        Err(ClientError::Encode(EncodeError::InvalidFileRecordLength {
            length: 8
        }))
    ));
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::NotQuiescent
    );

    let mut exception = Box::pin(client.read_file_record(UnitId(1), TWO_FILE_RECORD_SUB_REQUESTS));
    assert!(poll_once(exception.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, &[0x94, 0x02][..]))
        .unwrap();
    assert!(matches!(exception.await, Err(ClientError::Exception(_))));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::NotQuiescent
    );

    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::ReuseEligible
    );
}

#[test]
fn register_response_decoders_reject_odd_data_lengths() {
    for pdu in [
        &[0x03, 0x03, 0x00, 0x01, 0x02][..],
        &[0x04, 0x03, 0x00, 0x01, 0x02][..],
        &[0x17, 0x03, 0x00, 0x01, 0x02][..],
    ] {
        assert!(matches!(
            decode_response(pdu),
            Err(DecodeError::InvalidRegisterDataLength { length: 3 })
        ));
        assert!(matches!(
            OwnedResponsePdu::from_pdu(Bytes::copy_from_slice(pdu)),
            Err(DecodeError::InvalidRegisterDataLength { length: 3 })
        ));
    }
}
