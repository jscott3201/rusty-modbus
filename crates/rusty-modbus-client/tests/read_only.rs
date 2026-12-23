//! The read-only client sends the request that its method names.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rusty_modbus_client::{
    ClientConfig, ClientError, ModbusClient, ReadOnlyClient, Repeat, RequestOptions,
};
use rusty_modbus_types::UnitId;
use tokio::task::yield_now;
use tokio::time::Instant;

mod support;

use support::{SendOutcome, TransportControls, controlled_transport, mbap_response};

const UNIT: UnitId = UnitId(7);

/// Runs a read, and checks its request before it gives the answer.
async fn exchange<T>(
    read: impl Future<Output = Result<T, ClientError>>,
    controls: &mut TransportControls,
    request: &[u8],
    answer: &'static [u8],
) -> T {
    let device = async {
        let sent = controls.sent_rx.recv().await.unwrap();
        assert_eq!((sent.unit_id(), &sent.pdu[..]), (UNIT.0, request));
        controls.outcome_tx.send(SendOutcome::Success).ok().unwrap();
        let answer = mbap_response(&sent, answer);
        controls.response_tx.send(answer).unwrap();
    };
    tokio::join!(read, device).0.unwrap()
}

#[tokio::test]
async fn each_read_sends_its_own_function() {
    let (stream, mut controls) = controlled_transport();
    let controls = &mut controls;
    let client = ReadOnlyClient::new(ModbusClient::from_stream(stream, ClientConfig::default()));

    let read = client.read_coils(UNIT, 1, 3);
    let coils = exchange(read, controls, &[1, 0, 1, 0, 3], &[1, 1, 0b101]).await;
    assert_eq!(coils, [true, false, true]);

    let read = client.read_discrete_inputs(UNIT, 2, 2);
    let inputs = exchange(read, controls, &[2, 0, 2, 0, 2], &[2, 1, 0b10]).await;
    assert_eq!(inputs, [false, true]);

    let read = client.read_holding_registers(UNIT, 3, 1);
    let registers = exchange(read, controls, &[3, 0, 3, 0, 1], &[3, 2, 1, 2]).await;
    assert_eq!(registers, [0x0102]);

    let read = client.read_holding_registers_raw(UNIT, 4, 1);
    let registers = exchange(read, controls, &[3, 0, 4, 0, 1], &[3, 2, 3, 4]).await;
    assert_eq!(registers, [3, 4].as_slice());

    let read = client.read_input_registers(UNIT, 5, 1);
    let registers = exchange(read, controls, &[4, 0, 5, 0, 1], &[4, 2, 5, 6]).await;
    assert_eq!(registers, [0x0506]);

    let record = [6, 0, 1, 0, 2, 0, 1];
    let request = [&[0x14, 7], &record[..]].concat();
    let read = client.read_file_record(UNIT, &record);
    let file = exchange(read, controls, &request, &[0x14, 4, 3, 6, 7, 8]).await;
    assert_eq!(file.data, [3, 6, 7, 8].as_slice());

    let read = client.read_fifo_queue(UNIT, 6);
    let queue = exchange(read, controls, &[0x18, 0, 6], &[0x18, 0, 4, 0, 1, 9, 10]).await;
    assert_eq!(queue, [0x090A]);

    let read = client.read_device_identification(UNIT);
    let answer = &[0x2B, 0x0E, 1, 1, 0, 0, 1, 0, 1, b'A'];
    let device = exchange(read, controls, &[0x2B, 0x0E, 1, 0], answer).await;
    assert_eq!(device.vendor_name.as_deref(), Some("A"));
}

/// A read on its way when the client ends.
async fn end_during_a_read(
    end: impl AsyncFnOnce(&ReadOnlyClient),
) -> Result<Vec<bool>, ClientError> {
    let (stream, mut controls) = controlled_transport();
    let client = ReadOnlyClient::new(ModbusClient::from_stream(stream, ClientConfig::default()));
    let read = client.clone();
    let read = tokio::spawn(async move { read.read_coils(UNIT, 0, 1).await });
    let sent = controls.sent_rx.recv().await.unwrap();
    controls.outcome_tx.send(SendOutcome::Success).ok().unwrap();
    let answer = async {
        // The end comes first, and the answer after it.
        yield_now().await;
        let answer = mbap_response(&sent, vec![1, 1, 1]);
        // After `abort`, nobody takes it.
        let _ = controls.response_tx.send(answer);
    };
    tokio::join!(end(&client), answer);
    assert!(!client.is_connected());
    assert!(controls.stream_dropped.load(Ordering::SeqCst));
    let result = client.read_coils(UNIT, 0, 1).await;
    assert!(
        matches!(result, Err(ClientError::NotConnected)),
        "{result:?}"
    );
    read.await.unwrap()
}

#[tokio::test]
async fn a_shutdown_lets_a_read_finish_and_an_abort_does_not() {
    let read = end_during_a_read(async |client| client.shutdown().await).await;
    assert_eq!(read.unwrap(), [true]);
    let read = end_during_a_read(async |client| client.abort()).await;
    assert!(
        matches!(read, Err(ClientError::ShuttingDown { .. })),
        "{read:?}"
    );
}

/// Without the options, the read would be sent four times.
#[tokio::test(start_paused = true)]
async fn a_read_has_the_options_of_its_handle() {
    let (stream, mut controls) = controlled_transport();
    let client = ReadOnlyClient::new(ModbusClient::from_stream(stream, ClientConfig::default()));
    let options = RequestOptions::default()
        .timeout(Duration::from_millis(7))
        .repeat(Repeat::Never);
    controls.outcome_tx.send(SendOutcome::Success).ok().unwrap();
    let start = Instant::now();
    let read = client.with(options).read_fifo_queue(UNIT, 0).await;
    assert!(matches!(read, Err(ClientError::Timeout)), "{read:?}");
    assert_eq!(start.elapsed(), Duration::from_millis(7));
    controls.sent_rx.try_recv().unwrap();
    assert!(controls.sent_rx.try_recv().is_err(), "it was sent again");
}

#[tokio::test]
async fn bits_that_were_not_asked_for_are_an_error_or_left_out() {
    const ANSWER: &[u8] = &[1, 1, 0b1111_1101];
    let (stream, mut controls) = controlled_transport();
    let client = ReadOnlyClient::new(ModbusClient::from_stream(stream, ClientConfig::default()));

    let lenient = client.with(RequestOptions::new().accept_unused_bits(true));
    let read = lenient.read_coils(UNIT, 0, 3);
    let coils = exchange(read, &mut controls, &[1, 0, 0, 0, 3], ANSWER).await;
    assert_eq!(coils, [true, false, true]);

    let strict = client.with(RequestOptions::new().repeat(Repeat::Never));
    let read = async { Ok(strict.read_coils(UNIT, 0, 3).await) };
    let coils = exchange(read, &mut controls, &[1, 0, 0, 0, 3], ANSWER).await;
    assert!(matches!(coils, Err(ClientError::BadAnswer(_))), "{coils:?}");
}
