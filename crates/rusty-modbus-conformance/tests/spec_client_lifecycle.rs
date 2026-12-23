//! Project lifecycle policy: client shutdown seals admission before bounded drain.

#[path = "../../rusty-modbus-client/tests/support/mod.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient, RetryConfig};
use rusty_modbus_types::UnitId;
use support::{SendOutcome, controlled_transport, mbap_response};

fn config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_secs(1),
        shutdown_timeout: Duration::from_millis(100),
        max_in_flight: 1,
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    }
}

#[tokio::test]
async fn graceful_shutdown_seals_admission_but_keeps_response_processing_alive() {
    let (stream, mut controls) = controlled_transport();
    let client = Arc::new(ModbusClient::from_stream(stream, config()));

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let request_client = Arc::clone(&client);
    let request =
        tokio::spawn(async move { request_client.read_holding_registers(UnitId(1), 0, 1).await });
    let sent = controls.sent_rx.recv().await.unwrap();

    let shutdown_client = Arc::clone(&client);
    let shutdown = tokio::spawn(async move { shutdown_client.shutdown().await });
    tokio::task::yield_now().await;
    assert!(!shutdown.is_finished());

    assert!(matches!(
        client.read_holding_registers(UnitId(1), 0, 1).await,
        Err(ClientError::NotConnected)
    ));
    assert!(controls.sent_rx.try_recv().is_err());

    let answer: &[u8] = &[0x03, 0x02, 0x00, 0x2A];
    let answer = mbap_response(&sent, answer);
    controls.response_tx.send(answer).unwrap();
    assert_eq!(request.await.unwrap().unwrap(), vec![0x002A]);
    shutdown.await.unwrap();
    assert!(controls.stream_dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn abort_cancels_broadcast_and_shutdown_can_finalize_tasks() {
    let (stream, mut controls) = controlled_transport();
    let client = Arc::new(ModbusClient::from_stream(stream, config()));

    let broadcast_client = Arc::clone(&client);
    let broadcast = tokio::spawn(async move {
        broadcast_client
            .write_single_register(UnitId(0), 0, 1)
            .await
    });
    assert_eq!(controls.sent_rx.recv().await.unwrap().unit_id(), 0);

    client.abort();
    assert!(matches!(
        broadcast.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: true
        })
    ));
    assert!(matches!(
        client.read_holding_registers(UnitId(1), 0, 1).await,
        Err(ClientError::NotConnected)
    ));
    client.shutdown().await;
    assert!(controls.stream_dropped.load(Ordering::SeqCst));
}
