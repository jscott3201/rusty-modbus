//! Integration tests for ModbusClient.

mod support;

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use bytes::Bytes;
use rusty_modbus_client::{
    AnswerError, ClientConfig, ClientError, CloseReason, ModbusClient, Reason, RetryConfig,
    RtuConfig, RtuSerialFormat, SessionRetirementReason, SessionReuseVerdict,
};
use rusty_modbus_codec::EncodeError;
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_tcp::config::TcpServerConfig;
use rusty_modbus_tcp::listener::TcpServerListener;
use rusty_modbus_tcp::transport::{TransportSink, TransportStream};
use rusty_modbus_types::{ExceptionCode, MbapHeader, UnitId};
use support::{
    ControlledStream, SendOutcome, TransportControls, controlled_rtu_transport,
    controlled_transport, mbap_response, mbap_transaction_id, rtu_frame,
};
use tokio::sync::mpsc;

async fn poll_once<F: Future>(future: Pin<&mut F>) -> Option<F::Output> {
    // The task of the client goes first.
    tokio::task::yield_now().await;
    tokio::select! {
        biased;
        output = future => Some(output),
        () = std::future::ready(()) => None,
    }
}

/// Start a test server that responds to ReadHoldingRegisters with [0x1234, 0x5678].
async fn start_register_server() -> SocketAddr {
    let listener =
        TcpServerListener::bind("127.0.0.1:0".parse().unwrap(), TcpServerConfig::default())
            .await
            .unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((mut sink, mut stream, _, _guard)) = listener.accept().await {
            tokio::spawn(async move {
                while let Ok(req_frame) = stream.recv().await {
                    let txn_id = match req_frame.header {
                        FrameHeader::Mbap(h) => h.transaction_id.get(),
                        FrameHeader::Rtu { .. } => 0,
                    };
                    let unit_id = req_frame.unit_id();
                    let fc = req_frame.pdu[0];

                    let resp_pdu: Vec<u8> = if fc == 0x03 || fc == 0x04 {
                        // ReadHoldingRegisters/ReadInputRegisters response.
                        vec![fc, 0x04, 0x12, 0x34, 0x56, 0x78]
                    } else if fc == 0x06 {
                        // WriteSingleRegister echo.
                        req_frame.pdu.to_vec()
                    } else if fc == 0x10 {
                        // WriteMultipleRegisters response: echo first 4 bytes (FC, addr, qty).
                        let mut resp = vec![fc];
                        resp.extend_from_slice(&req_frame.pdu[1..5]);
                        resp
                    } else if fc == 0x05 {
                        // WriteSingleCoil echo.
                        req_frame.pdu.to_vec()
                    } else {
                        // Unknown FC — return exception.
                        vec![fc | 0x80, 0x01]
                    };

                    let header = MbapHeader::new(txn_id, unit_id, resp_pdu.len() as u16);
                    let resp_frame = Frame {
                        header: FrameHeader::Mbap(header),
                        pdu: Bytes::from(resp_pdu),
                    };
                    if sink.send(resp_frame).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    addr
}

/// Start a server that returns exception on first request, then succeeds.
async fn start_busy_then_ok_server() -> SocketAddr {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    let listener =
        TcpServerListener::bind("127.0.0.1:0".parse().unwrap(), TcpServerConfig::default())
            .await
            .unwrap();
    let addr = listener.local_addr().unwrap();
    let call_count = Arc::new(AtomicU32::new(0));

    tokio::spawn(async move {
        while let Ok((mut sink, mut stream, _, _guard)) = listener.accept().await {
            let count = Arc::clone(&call_count);
            tokio::spawn(async move {
                while let Ok(req_frame) = stream.recv().await {
                    let txn_id = match req_frame.header {
                        FrameHeader::Mbap(h) => h.transaction_id.get(),
                        FrameHeader::Rtu { .. } => 0,
                    };
                    let n = count.fetch_add(1, Ordering::Relaxed);

                    let resp_pdu = if n == 0 {
                        // First call: ServerDeviceBusy exception.
                        vec![0x83, 0x06]
                    } else {
                        // Subsequent: success.
                        vec![0x03, 0x02, 0x00, 0x42]
                    };

                    let header =
                        MbapHeader::new(txn_id, req_frame.unit_id(), resp_pdu.len() as u16);
                    let resp = Frame {
                        header: FrameHeader::Mbap(header),
                        pdu: Bytes::from(resp_pdu),
                    };
                    if sink.send(resp).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    addr
}

fn default_config() -> ClientConfig {
    ClientConfig {
        timeout: Duration::from_secs(2),
        ..ClientConfig::default()
    }
}

/// A client on a serial line that is so fast that bytes take no time. The silence before a
/// request is 1.75 ms, and that after a fault 5 ms. An answer has 19 ms.
fn serial_client(stream: ControlledStream, config: ClientConfig) -> ModbusClient {
    let timeout = Duration::from_millis(19);
    let line = RtuConfig::new(u32::MAX, RtuSerialFormat::EightEvenOne, timeout).unwrap();
    let line = line.with_quiet_time(Duration::from_millis(5)).unwrap();
    ModbusClient::from_serial_port(stream, &line, config)
}

fn assert_quantity_encode_error<T>(result: Result<T, ClientError>, quantity: u16) {
    assert!(
        matches!(
            result,
            Err(ClientError::Encode(EncodeError::QuantityOutOfRange { quantity: got }))
                if got == quantity
        ),
        "expected quantity encode error for {quantity}"
    );
}

fn assert_file_byte_count_encode_error<T>(
    result: Result<T, ClientError>,
    count: usize,
    minimum: usize,
    maximum: usize,
) {
    assert!(
        matches!(
            result,
            Err(ClientError::Encode(EncodeError::ByteCountOutOfRange {
                count: got,
                minimum: got_minimum,
                maximum: got_maximum,
            })) if got == count && got_minimum == minimum && got_maximum == maximum
        ),
        "expected file byte-count encode error for {count}"
    );
}

fn assert_echo_mismatch<T>(
    result: Result<T, ClientError>,
    field: &'static str,
    expected: u16,
    got: u16,
) {
    let field_at = match field {
        "address" => 0,
        "value" | "quantity" => 2,
        "or_mask" => 4,
        _ => unreachable!(),
    };
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(AnswerError::Echo {
                at,
                expected: got_expected,
                actual,
            }))) if at == field_at && got_expected == expected && actual == got
        ),
        "expected echo mismatch for {field}: {expected:#06x} != {got:#06x}"
    );
}

fn assert_unexpected_length<T>(
    result: Result<T, ClientError>,
    function_code: u8,
    expected: usize,
    actual: usize,
) {
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(AnswerError::Count {
                expected: got_expected,
                actual: got_actual,
            }))) if got_expected == expected && got_actual == actual
        ),
        "expected response length mismatch for function {function_code:#04x}"
    );
}

fn assert_unexpected_padding<T>(
    result: Result<T, ClientError>,
    function_code: u8,
    invalid_mask: u8,
    actual: u8,
) {
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::UnusedBits {
                mask,
                actual: got_actual,
            })) if mask == invalid_mask && got_actual == actual
        ),
        "expected response padding mismatch for function {function_code:#04x}"
    );
}

fn assert_no_sent_frame(controls: &mut TransportControls) {
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

async fn assert_mutating_timeout_once<F, T>(
    controls: &mut TransportControls,
    future: F,
    expected_function: u8,
) where
    F: Future<Output = Result<T, ClientError>>,
{
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut future = Box::pin(future);
    assert!(poll_once(future.as_mut()).await.is_none());
    assert_eq!(
        controls.sent_rx.try_recv().unwrap().pdu[0],
        expected_function
    );

    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(matches!(
        poll_once(future.as_mut()).await,
        Some(Err(ClientError::Timeout))
    ));
    assert_no_sent_frame(controls);
}

#[tokio::test]
async fn read_holding_registers() {
    let addr = start_register_server().await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let regs = client
        .read_holding_registers(UnitId(0xFF), 0, 2)
        .await
        .unwrap();

    assert_eq!(regs, vec![0x1234, 0x5678]);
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

#[tokio::test]
async fn read_input_registers() {
    let addr = start_register_server().await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let regs = client
        .read_input_registers(UnitId(0xFF), 0, 2)
        .await
        .unwrap();

    assert_eq!(regs, vec![0x1234, 0x5678]);
}

#[tokio::test]
async fn write_single_register() {
    let addr = start_register_server().await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    client
        .write_single_register(UnitId(0xFF), 0x0001, 0xABCD)
        .await
        .unwrap();
}

#[tokio::test]
async fn write_multiple_registers() {
    let addr = start_register_server().await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    client
        .write_multiple_registers(UnitId(0xFF), 0x0001, &[0x0001, 0x0002])
        .await
        .unwrap();
}

#[tokio::test]
async fn write_single_coil() {
    let addr = start_register_server().await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    client
        .write_single_coil(UnitId(0xFF), 0x0000, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn broadcast_read_rejected() {
    let addr = start_register_server().await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_holding_registers(UnitId(0x00), 0, 1).await;
    assert!(matches!(result, Err(ClientError::BroadcastReadNotAllowed)));
}

#[tokio::test]
async fn rtu_broadcast_waits_for_pending_unicast() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut unicast = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(unicast.as_mut()).await.is_none());
    let sent_unicast = controls.sent_rx.try_recv().unwrap();
    assert_eq!(sent_unicast.unit_id(), 1);
    assert_eq!(sent_unicast.pdu[0], 0x03);

    let mut broadcast = Box::pin(client.write_single_register(UnitId(0), 7, 0x1234));
    assert!(poll_once(broadcast.as_mut()).await.is_none());
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    controls
        .response_tx
        .send(rtu_frame(1, vec![0x03, 0x02, 0x00, 0x2A]))
        .unwrap();
    assert_eq!(unicast.await.unwrap(), vec![0x002A]);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    broadcast.await.unwrap();
    let sent_broadcast = controls.sent_rx.try_recv().unwrap();
    assert_eq!(sent_broadcast.unit_id(), 0);
    assert_eq!(sent_broadcast.pdu[0], 0x06);
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn repeated_rtu_broadcasts_send_once_without_response_or_transaction() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, default_config());

    for value in 0..20 {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        client
            .write_single_register(UnitId(0), value, value)
            .await
            .unwrap();
        let frame = controls.sent_rx.try_recv().unwrap();
        assert_eq!(frame.unit_id(), 0);
        assert_eq!(frame.pdu[0], 0x06);
        assert!(matches!(
            controls.sent_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut unicast = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(unicast.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 1);
    controls
        .response_tx
        .send(rtu_frame(1, vec![0x03, 0x02, 0x00, 0x2A]))
        .unwrap();
    assert_eq!(unicast.await.unwrap(), vec![0x002A]);
}

#[tokio::test(start_paused = true)]
async fn rtu_broadcast_send_failure_releases_admission() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = serial_client(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Failure).unwrap();
    let result = client.write_single_register(UnitId(0), 1, 1).await;
    assert!(matches!(result, Err(ClientError::SendFailed(_))));
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 0);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    client.write_single_register(UnitId(0), 2, 2).await.unwrap();
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 0);
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn cancelled_waiting_rtu_broadcast_does_not_send_or_leak_admission() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut unicast = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(unicast.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 1);

    let mut cancelled = Box::pin(client.write_single_register(UnitId(0), 1, 1));
    assert!(poll_once(cancelled.as_mut()).await.is_none());
    drop(cancelled);
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    controls
        .response_tx
        .send(rtu_frame(1, vec![0x03, 0x02, 0x00, 0x2A]))
        .unwrap();
    assert_eq!(unicast.await.unwrap(), vec![0x002A]);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    client.write_single_register(UnitId(0), 2, 2).await.unwrap();
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 0);
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn cancelled_acquired_rtu_broadcast_releases_admission() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, default_config());

    let mut cancelled = Box::pin(client.write_single_register(UnitId(0), 1, 1));
    assert!(poll_once(cancelled.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 0);
    drop(cancelled);

    // The first frame goes out to its end, and then the second one.
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    client.write_single_register(UnitId(0), 2, 2).await.unwrap();
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 0);
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn tcp_broadcast_uses_one_admission_slot_without_global_serialization() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 2,
        ..default_config()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut unicast = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(unicast.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 1);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    client.write_single_register(UnitId(0), 1, 1).await.unwrap();
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 0);

    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(1, 1, 4)),
            pdu: Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        })
        .unwrap();
    assert_eq!(unicast.await.unwrap(), vec![0x002A]);
}

#[tokio::test]
async fn tcp_response_with_wrong_unit_id_is_rejected() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    let txn_id = match sent.header {
        FrameHeader::Mbap(header) => header.transaction_id.get(),
        FrameHeader::Rtu { .. } => panic!("expected MBAP request"),
    };

    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(txn_id, 2, 4)),
            pdu: Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        })
        .unwrap();

    let result = request.await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongUnit {
                expected: 1,
                actual: 2
            }))
        ),
        "expected a typed unit ID mismatch, got {result:?}"
    );
}

#[tokio::test]
async fn rtu_response_with_wrong_unit_id_is_ignored() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    assert_eq!(sent.unit_id(), 1);

    controls
        .response_tx
        .send(rtu_frame(2, vec![0x03, 0x02, 0x00, 0x11]))
        .unwrap();
    controls
        .response_tx
        .send(rtu_frame(1, vec![0x03, 0x02, 0x00, 0x2A]))
        .unwrap();

    assert_eq!(request.await.unwrap(), vec![0x002A]);
}

#[tokio::test]
async fn unicast_send_failure_closes_the_connection() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Failure).unwrap();
    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    assert!(matches!(result, Err(ClientError::SendFailed(_))));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::SendFailed)
    );
    let failed_request = controls.sent_rx.try_recv().unwrap();
    assert_eq!(failed_request.unit_id(), 1);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    assert!(matches!(result, Err(ClientError::NotConnected)));
    assert_no_sent_frame(&mut controls);
    assert!(
        controls
            .stream_dropped
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::SendFailed)
    );
}

#[tokio::test]
async fn early_response_wins_over_unicast_send_failure() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    let txn_id = match sent.header {
        FrameHeader::Mbap(header) => header.transaction_id.get(),
        FrameHeader::Rtu { .. } => panic!("expected MBAP request"),
    };

    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(txn_id, 1, 4)),
            pdu: Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    controls.outcome_tx.send(SendOutcome::Failure).unwrap();

    assert_eq!(request.await.unwrap(), vec![0x002A]);
}

#[tokio::test]
async fn device_identification_broadcast_read_is_rejected_before_transport() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, default_config());

    let mut request = Box::pin(client.read_device_identification(UnitId(0)));
    let result = poll_once(request.as_mut())
        .await
        .expect("broadcast read rejection must not wait for transport");
    assert!(matches!(result, Err(ClientError::BroadcastReadNotAllowed)));
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn pipelining_concurrent_requests() {
    let addr = start_register_server().await;
    let client = std::sync::Arc::new(ModbusClient::connect(addr, default_config()).await.unwrap());

    let mut handles = Vec::new();
    for _ in 0..4 {
        let c = std::sync::Arc::clone(&client);
        handles.push(tokio::spawn(async move {
            c.read_holding_registers(UnitId(0xFF), 0, 2).await
        }));
    }

    for h in handles {
        let result = h.await.unwrap().unwrap();
        assert_eq!(result, vec![0x1234, 0x5678]);
    }
}

#[tokio::test]
async fn retry_on_server_device_busy() {
    let addr = start_busy_then_ok_server().await;
    let config = ClientConfig {
        timeout: Duration::from_secs(2),
        retry: RetryConfig {
            max_retries: 3,
            retry_delay: Duration::from_millis(50),
        },
        ..ClientConfig::default()
    };

    let client = ModbusClient::connect(addr, config).await.unwrap();
    let regs = client
        .read_holding_registers(UnitId(0xFF), 0, 1)
        .await
        .unwrap();

    assert_eq!(regs, vec![0x0042]);
}

#[tokio::test(start_paused = true)]
async fn retry_policy_mutating_response_timeout_sends_once() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.write_single_register(UnitId(1), 7, 0x1234));
    assert!(poll_once(request.as_mut()).await.is_none());
    let first = controls.sent_rx.try_recv().unwrap();
    assert_eq!(first.pdu[0], 0x06);

    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(matches!(request.await, Err(ClientError::Timeout)));
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test(start_paused = true)]
async fn retry_policy_acknowledge_is_terminal() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(100),
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let first = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&first, Bytes::from_static(&[0x83, 0x05])))
        .unwrap();

    let mut result = poll_once(request.as_mut()).await;
    if result.is_none() {
        tokio::time::advance(Duration::from_millis(10)).await;
        result = poll_once(request.as_mut()).await;
    }

    assert!(matches!(
        result,
        Some(Err(ClientError::Exception(exc)))
            if exc.exception_code == ExceptionCode::Acknowledge
    ));
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test(start_paused = true)]
async fn attempt_deadline_is_exact() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);

    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(matches!(
        poll_once(request.as_mut()).await,
        Some(Err(ClientError::Timeout))
    ));
}

#[tokio::test(start_paused = true)]
async fn replay_safe_response_timeout_retries_then_succeeds() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);

    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(poll_once(request.as_mut()).await.is_none());
    tokio::time::advance(Duration::from_millis(9)).await;
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_no_sent_frame(&mut controls);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(poll_once(request.as_mut()).await.is_none());
    let retry = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &retry,
            Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        ))
        .unwrap();

    assert_eq!(request.await.unwrap(), vec![0x002A]);
    assert_no_sent_frame(&mut controls);
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::RequestTimedOut)
    );
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::RequestTimedOut)
    );
}

#[tokio::test(start_paused = true)]
async fn send_timeout_closes_and_retries_neither_reads_nor_writes() {
    let config = ClientConfig {
        timeout: Duration::from_millis(50),
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    for is_read in [true, false] {
        let (stream, mut controls) = controlled_transport();
        let client = ModbusClient::from_stream(stream, config.clone());

        controls.outcome_tx.send(SendOutcome::Stall).unwrap();
        let start = tokio::time::Instant::now();
        let result = if is_read {
            let read = client.read_holding_registers(UnitId(1), 0, 1).await;
            read.map(|_| ())
        } else {
            client.write_single_register(UnitId(1), 7, 0x1234).await
        };
        assert!(matches!(result, Err(ClientError::Timeout)));
        assert_eq!(start.elapsed(), Duration::from_millis(50));
        let function_code = if is_read { 0x03 } else { 0x06 };
        assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], function_code);
        tokio::time::advance(Duration::from_millis(10)).await;
        assert_no_sent_frame(&mut controls);
        assert!(!client.is_connected());
    }
}

#[tokio::test(start_paused = true)]
async fn non_timeout_transport_errors_remain_terminal_for_reads() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        retry: RetryConfig {
            max_retries: 3,
            retry_delay: Duration::from_millis(10),
        },
        ..default_config()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Failure).unwrap();
    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    assert!(matches!(result, Err(ClientError::SendFailed(_))));
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);
    tokio::time::advance(Duration::from_millis(30)).await;
    assert_no_sent_frame(&mut controls);
}

#[tokio::test(start_paused = true)]
async fn busy_write_retries_after_configured_delay_then_succeeds() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(50),
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut write = Box::pin(client.write_single_register(UnitId(1), 7, 0x1234));
    assert!(poll_once(write.as_mut()).await.is_none());
    let first = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&first, Bytes::from_static(&[0x86, 0x06])))
        .unwrap();
    tokio::task::yield_now().await;
    assert!(poll_once(write.as_mut()).await.is_none());

    tokio::time::advance(Duration::from_millis(9)).await;
    assert!(poll_once(write.as_mut()).await.is_none());
    assert_no_sent_frame(&mut controls);
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(poll_once(write.as_mut()).await.is_none());
    let retry = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(&retry, retry.pdu.clone()))
        .unwrap();

    write.await.unwrap();
    assert_no_sent_frame(&mut controls);
}

#[tokio::test(start_paused = true)]
async fn every_mutating_typed_function_sends_once_after_response_timeout() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 3,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    assert_mutating_timeout_once(
        &mut controls,
        client.write_single_coil(UnitId(1), 0, true),
        0x05,
    )
    .await;
    assert_mutating_timeout_once(
        &mut controls,
        client.write_single_register(UnitId(1), 0, 1),
        0x06,
    )
    .await;
    assert_mutating_timeout_once(
        &mut controls,
        client.write_multiple_coils(UnitId(1), 0, &[true, false]),
        0x0F,
    )
    .await;
    assert_mutating_timeout_once(
        &mut controls,
        client.write_multiple_registers(UnitId(1), 0, &[1, 2]),
        0x10,
    )
    .await;
    assert_mutating_timeout_once(
        &mut controls,
        client.write_file_record(UnitId(1), &[0x06, 0, 1, 0, 0, 0, 1, 0, 1]),
        0x15,
    )
    .await;
    assert_mutating_timeout_once(
        &mut controls,
        client.mask_write_register(UnitId(1), 0, 0xFF00, 0x00FF),
        0x16,
    )
    .await;
    assert_mutating_timeout_once(
        &mut controls,
        client.read_write_multiple_registers(UnitId(1), 0, 1, 0, &[1]),
        0x17,
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn retry_cap_and_total_operation_envelope_are_exact() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 2,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);
    let start = tokio::time::Instant::now();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));

    for attempt in 1..=3 {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        assert!(poll_once(request.as_mut()).await.is_none());
        assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);
        tokio::time::advance(Duration::from_millis(20)).await;
        let result = poll_once(request.as_mut()).await;
        if attempt < 3 {
            assert!(result.is_none());
            tokio::time::advance(Duration::from_millis(10)).await;
        } else {
            assert!(matches!(
                result,
                Some(Err(ClientError::RetriesExhausted {
                    attempts: 3,
                    last_error,
                })) if matches!(*last_error, ClientError::Timeout)
            ));
        }
    }

    assert_eq!(
        tokio::time::Instant::now().duration_since(start),
        Duration::from_millis(80)
    );
    assert_no_sent_frame(&mut controls);
}

#[tokio::test(start_paused = true)]
async fn logical_operation_holds_one_admission_permit_across_backoff() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        max_in_flight: 1,
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut first = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(first.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);
    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(poll_once(first.as_mut()).await.is_none());

    let mut waiting = Box::pin(client.read_input_registers(UnitId(1), 0, 1));
    assert!(poll_once(waiting.as_mut()).await.is_none());
    assert_no_sent_frame(&mut controls);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    tokio::time::advance(Duration::from_millis(10)).await;
    assert!(poll_once(first.as_mut()).await.is_none());
    let retry = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &retry,
            Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        ))
        .unwrap();
    assert_eq!(first.await.unwrap(), vec![0x002A]);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    assert!(poll_once(waiting.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    assert_eq!(sent.pdu[0], 0x04);
    controls
        .response_tx
        .send(mbap_response(
            &sent,
            Bytes::from_static(&[0x04, 0x02, 0x00, 0x11]),
        ))
        .unwrap();
    assert_eq!(waiting.await.unwrap(), vec![0x0011]);
}

#[tokio::test(start_paused = true)]
async fn expired_sink_wait_does_not_send_orphan_request() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        max_in_flight: 2,
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    let mut holding_sink = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(holding_sink.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);

    let mut waiting = Box::pin(client.write_single_register(UnitId(1), 0, 1));
    assert!(poll_once(waiting.as_mut()).await.is_none());
    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(matches!(
        poll_once(waiting.as_mut()).await,
        Some(Err(ClientError::Closed {
            reason: CloseReason::SendingStopped,
            sending_began: false,
        }))
    ));
    assert_no_sent_frame(&mut controls);

    drop(holding_sink);
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_no_sent_frame(&mut controls);
}

#[tokio::test(start_paused = true)]
async fn cancelled_request_releases_permit_and_deadline_reclaims_slot() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_millis(20),
        max_in_flight: 1,
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut cancelled = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(cancelled.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);
    drop(cancelled);

    tokio::time::advance(Duration::from_millis(20)).await;
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut next = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(next.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &sent,
            Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        ))
        .unwrap();
    assert_eq!(next.await.unwrap(), vec![0x002A]);
}

#[tokio::test(start_paused = true)]
async fn reclaim_cancelled_registration_rejects_queued_same_ring_stale_payload() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(
        stream,
        ClientConfig {
            timeout: Duration::from_secs(60),
            max_in_flight: 1,
            retry: RetryConfig {
                max_retries: 0,
                ..RetryConfig::default()
            },
            ..ClientConfig::default()
        },
    );
    let mut oldest = None;
    for _ in 0..16 {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        let mut cancelled = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
        assert!(poll_once(cancelled.as_mut()).await.is_none());
        let sent = controls.sent_rx.try_recv().unwrap();
        oldest.get_or_insert(sent);
        drop(cancelled);
    }
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::DispatchCancelled)
    );

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut replacement = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(replacement.as_mut()).await.is_none());
    let fresh = controls.sent_rx.try_recv().unwrap();
    let oldest = oldest.unwrap();
    assert_ne!(mbap_transaction_id(&fresh), mbap_transaction_id(&oldest));
    assert_eq!(
        mbap_transaction_id(&fresh) % 16,
        mbap_transaction_id(&oldest) % 16
    );
    // FIFO wrong-then-right payloads: success is not based on a premature pending poll.
    controls
        .response_tx
        .send(mbap_response(
            &oldest,
            Bytes::from_static(&[0x03, 0x02, 0xDE, 0xAD]),
        ))
        .unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &fresh,
            Bytes::from_static(&[0x03, 0x02, 0xBE, 0xEF]),
        ))
        .unwrap();
    assert_eq!(replacement.await.unwrap(), vec![0xBEEF]);
    assert_no_sent_frame(&mut controls);
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::DispatchCancelled)
    );
}

#[tokio::test(start_paused = true)]
async fn reclaim_timed_out_attempt_rejects_old_payload_and_preserves_operation_permit() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(
        stream,
        ClientConfig {
            timeout: Duration::from_millis(20),
            max_in_flight: 1,
            retry: RetryConfig {
                max_retries: 1,
                retry_delay: Duration::from_millis(10),
            },
            ..ClientConfig::default()
        },
    );
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let first = controls.sent_rx.try_recv().unwrap();
    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(poll_once(request.as_mut()).await.is_none());

    let mut waiting = Box::pin(client.read_holding_registers(UnitId(1), 1, 1));
    assert!(poll_once(waiting.as_mut()).await.is_none());
    tokio::time::advance(Duration::from_millis(9)).await;
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_no_sent_frame(&mut controls);
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(poll_once(request.as_mut()).await.is_none());
    let retry = controls.sent_rx.try_recv().unwrap();
    assert_ne!(mbap_transaction_id(&first), mbap_transaction_id(&retry));
    assert_ne!(mbap_transaction_id(&retry), 0);
    assert_eq!(first.pdu, retry.pdu);
    assert!(poll_once(waiting.as_mut()).await.is_none());
    assert_no_sent_frame(&mut controls);
    controls
        .response_tx
        .send(mbap_response(
            &first,
            Bytes::from_static(&[0x03, 0x02, 0xDE, 0xAD]),
        ))
        .unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &retry,
            Bytes::from_static(&[0x03, 0x02, 0xBE, 0xEF]),
        ))
        .unwrap();
    assert_eq!(request.await.unwrap(), vec![0xBEEF]);

    // The same logical operation held its permit across attempts/backoff; its
    // completion now admits the waiting operation without a leaked registration.
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    assert!(poll_once(waiting.as_mut()).await.is_none());
    let next = controls.sent_rx.try_recv().unwrap();
    assert_ne!(mbap_transaction_id(&next), mbap_transaction_id(&retry));
    controls
        .response_tx
        .send(mbap_response(
            &next,
            Bytes::from_static(&[0x03, 0x02, 0xCA, 0xFE]),
        ))
        .unwrap();
    assert_eq!(waiting.await.unwrap(), vec![0xCAFE]);
    assert_no_sent_frame(&mut controls);
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::RequestTimedOut)
    );
}

#[tokio::test(start_paused = true)]
async fn rtu_client_uses_same_read_and_write_retry_classification() {
    let (stream, mut controls) = controlled_rtu_transport();
    let config = ClientConfig {
        retry: RetryConfig {
            max_retries: 1,
            retry_delay: Duration::from_millis(10),
        },
        ..ClientConfig::default()
    };
    let client = serial_client(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut read = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(read.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);
    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(poll_once(read.as_mut()).await.is_none());
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    tokio::time::advance(Duration::from_millis(10)).await;
    assert!(poll_once(read.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);
    controls
        .response_tx
        .send(rtu_frame(1, Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A])))
        .unwrap();
    assert_eq!(read.await.unwrap(), vec![0x002A]);

    // The line has to be silent before the next request.
    tokio::time::advance(Duration::from_millis(2)).await;
    assert_mutating_timeout_once(
        &mut controls,
        client.write_single_register(UnitId(1), 0, 1),
        0x06,
    )
    .await;
}

#[tokio::test]
async fn shutdown_cancels_pending() {
    let addr = start_register_server().await;
    let client = std::sync::Arc::new(ModbusClient::connect(addr, default_config()).await.unwrap());

    client.shutdown().await;

    let result = client.read_holding_registers(UnitId(0xFF), 0, 1).await;
    assert!(matches!(result, Err(ClientError::NotConnected)));
}

#[tokio::test]
async fn zero_active_shutdown_joins_background_tasks_before_return() {
    let (stream, controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::NotQuiescent
    );
    client.shutdown().await;

    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::ReuseEligible
    );
    assert!(
        controls
            .stream_dropped
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

#[tokio::test]
async fn shutdown_keeps_reader_alive_while_admitted_request_drains() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        shutdown_timeout: Duration::from_secs(1),
        ..default_config()
    };
    let client = Arc::new(ModbusClient::from_stream(stream, config));

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let request_client = Arc::clone(&client);
    let request =
        tokio::spawn(async move { request_client.read_holding_registers(UnitId(1), 0, 1).await });
    let sent = controls.sent_rx.recv().await.unwrap();

    let shutdown_client = Arc::clone(&client);
    let shutdown = tokio::spawn(async move { shutdown_client.shutdown().await });
    tokio::task::yield_now().await;
    assert!(!shutdown.is_finished());

    controls
        .response_tx
        .send(mbap_response(
            &sent,
            Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        ))
        .unwrap();
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    assert!(request.is_finished());
    assert_eq!(request.await.unwrap().unwrap(), vec![0x002A]);
    shutdown.await.unwrap();
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::ReuseEligible
    );
}

#[tokio::test]
async fn shutdown_wakes_preseal_admission_waiter_without_sending() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 1,
        shutdown_timeout: Duration::from_secs(1),
        ..default_config()
    };
    let client = Arc::new(ModbusClient::from_stream(stream, config));

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let first_client = Arc::clone(&client);
    let first =
        tokio::spawn(async move { first_client.read_holding_registers(UnitId(1), 0, 1).await });
    let _sent = controls.sent_rx.recv().await.unwrap();

    let waiting_client = Arc::clone(&client);
    let waiting =
        tokio::spawn(async move { waiting_client.read_input_registers(UnitId(1), 0, 1).await });
    tokio::task::yield_now().await;
    assert_no_sent_frame(&mut controls);

    let shutdown_client = Arc::clone(&client);
    let shutdown = tokio::spawn(async move { shutdown_client.shutdown().await });
    tokio::task::yield_now().await;

    assert!(waiting.is_finished());
    assert!(matches!(
        waiting.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: false
        })
    ));
    assert_no_sent_frame(&mut controls);

    let rejected = client.read_holding_registers(UnitId(1), 0, 1).await;
    assert!(matches!(rejected, Err(ClientError::NotConnected)));
    assert_no_sent_frame(&mut controls);

    client.abort();
    assert!(matches!(
        first.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: true
        })
    ));
    shutdown.await.unwrap();
}

#[tokio::test]
async fn shutdown_drains_broadcast_without_a_transaction_slot() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        shutdown_timeout: Duration::from_secs(1),
        ..default_config()
    };
    let client = Arc::new(ModbusClient::from_stream(stream, config));

    let broadcast_client = Arc::clone(&client);
    let broadcast = tokio::spawn(async move {
        broadcast_client
            .write_single_register(UnitId(0), 1, 1)
            .await
    });
    assert_eq!(controls.sent_rx.recv().await.unwrap().unit_id(), 0);

    let shutdown_client = Arc::clone(&client);
    let shutdown = tokio::spawn(async move { shutdown_client.shutdown().await });
    tokio::task::yield_now().await;
    assert!(!shutdown.is_finished());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    broadcast.await.unwrap().unwrap();
    shutdown.await.unwrap();
}

#[tokio::test]
async fn dropping_registered_requests_reclaims_exact_slots_immediately() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_secs(60),
        max_in_flight: 1,
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);

    for _ in 0..16 {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
        assert!(poll_once(request.as_mut()).await.is_none());
        controls.sent_rx.try_recv().unwrap();
        drop(request);
    }

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut next = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(next.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &sent,
            Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        ))
        .unwrap();
    assert_eq!(next.await.unwrap(), vec![0x002A]);
}

#[tokio::test]
async fn dropping_while_waiting_for_sink_before_dispatch_remains_reuse_eligible() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 2,
        shutdown_timeout: Duration::from_secs(1),
        ..default_config()
    };
    let client = ModbusClient::from_stream(stream, config);

    let mut first = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(first.as_mut()).await.is_none());
    let first_frame = controls.sent_rx.try_recv().unwrap();

    let mut waiting = Box::pin(client.read_input_registers(UnitId(1), 0, 1));
    assert!(poll_once(waiting.as_mut()).await.is_none());
    assert_no_sent_frame(&mut controls);
    drop(waiting);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &first_frame,
            Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        ))
        .unwrap();
    assert_eq!(first.await.unwrap(), vec![0x002A]);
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

#[tokio::test]
async fn dropping_after_frame_observation_retires_session() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().pdu[0], 0x03);
    drop(request);

    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::DispatchCancelled)
    );
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::DispatchCancelled)
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_deadline_hard_cancels_registered_request_and_ignores_late_response() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_secs(60),
        shutdown_timeout: Duration::from_millis(20),
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    };
    let client = Arc::new(ModbusClient::from_stream(stream, config));

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let request_client = Arc::clone(&client);
    let request =
        tokio::spawn(async move { request_client.read_holding_registers(UnitId(1), 0, 1).await });
    let sent = controls.sent_rx.recv().await.unwrap();

    let shutdown_client = Arc::clone(&client);
    let shutdown = tokio::spawn(async move { shutdown_client.shutdown().await });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(19)).await;
    assert!(!request.is_finished());
    assert!(!shutdown.is_finished());

    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(matches!(
        request.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: true
        })
    ));
    shutdown.await.unwrap();
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::ShutdownDeadlineExceeded)
    );
    assert!(
        controls
            .response_tx
            .send(mbap_response(
                &sent,
                Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
            ))
            .is_err()
    );
}

#[tokio::test]
async fn abort_cancels_sink_send_and_sink_mutex_wait_without_a_second_frame() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 2,
        ..default_config()
    };
    let client = Arc::new(ModbusClient::from_stream(stream, config));

    let sending_client = Arc::clone(&client);
    let sending =
        tokio::spawn(async move { sending_client.write_single_register(UnitId(1), 0, 1).await });
    assert_eq!(controls.sent_rx.recv().await.unwrap().pdu[0], 0x06);

    let waiting_client = Arc::clone(&client);
    let waiting =
        tokio::spawn(async move { waiting_client.read_holding_registers(UnitId(1), 0, 1).await });
    tokio::task::yield_now().await;
    assert_no_sent_frame(&mut controls);

    client.abort();
    assert!(matches!(
        sending.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: true
        })
    ));
    assert!(matches!(
        waiting.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: false
        })
    ));
    assert_no_sent_frame(&mut controls);
    client.shutdown().await;
}

type Read = Pin<Box<dyn Future<Output = Result<Vec<u16>, ClientError>> + Send>>;

/// Lets a waiting request go on at the moment that another one is cancelled.
struct GoOnWhenCancelled {
    requests: Mutex<Option<(Read, Read)>>,
    outcome_tx: mpsc::UnboundedSender<SendOutcome>,
    started: Mutex<Option<Read>>,
}

impl Wake for GoOnWhenCancelled {
    fn wake(self: Arc<Self>) {
        let Some((sending, mut waiting)) = self.requests.lock().unwrap().take() else {
            return;
        };
        drop(sending);
        self.outcome_tx.send(SendOutcome::Success).unwrap();
        let first_poll = waiting
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        // The request may see the cancellation here already.
        *self.started.lock().unwrap() = Some(match first_poll {
            Poll::Ready(result) => Box::pin(std::future::ready(result)),
            Poll::Pending => waiting,
        });
    }
}

/// `abort` wakes the callers one after another, and a waker can poll another request. That one
/// must not start any more, or it would wait for ever.
#[tokio::test(start_paused = true)]
async fn abort_ends_a_request_that_starts_meanwhile() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        max_in_flight: 3,
        ..default_config()
    };
    let client = Arc::new(ModbusClient::from_stream(stream, config));
    let read = || -> Read {
        let client = Arc::clone(&client);
        Box::pin(async move { client.read_holding_registers(UnitId(1), 0, 1).await })
    };

    // The number of a request gives its slot, so the next one gets the last slot.
    for _ in 1..15 {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        let (value, ()) = tokio::join!(read(), async {
            let sent = controls.sent_rx.recv().await.unwrap();
            let answer = mbap_response(&sent, Bytes::from_static(&[0x03, 2, 0, 7]));
            controls.response_tx.send(answer).unwrap();
        });
        assert_eq!(value.unwrap(), [7]);
    }

    let hook = Arc::new(GoOnWhenCancelled {
        requests: Mutex::new(None),
        outcome_tx: controls.outcome_tx.clone(),
        started: Mutex::new(None),
    });
    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut answered = read();
    let waker = Waker::from(Arc::clone(&hook));
    let poll = answered.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(poll.is_pending());
    assert_eq!(
        mbap_transaction_id(&controls.sent_rx.try_recv().unwrap()),
        15
    );

    let (mut sending, mut waiting) = (read(), read());
    assert!(poll_once(Pin::new(&mut sending)).await.is_none());
    assert!(poll_once(Pin::new(&mut waiting)).await.is_none());
    *hook.requests.lock().unwrap() = Some((sending, waiting));

    client.abort();

    let started = hook.started.lock().unwrap().take().unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3600), started).await;
    let result = result.expect("the request hangs");
    assert!(matches!(
        result,
        Err(ClientError::ShuttingDown {
            sending_began: false
        })
    ));
    assert!(matches!(
        answered.await,
        Err(ClientError::ShuttingDown {
            sending_began: true
        })
    ));
    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn abort_during_busy_backoff_prevents_retry() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        timeout: Duration::from_secs(1),
        retry: RetryConfig {
            max_retries: 3,
            retry_delay: Duration::from_secs(30),
        },
        ..ClientConfig::default()
    };
    let client = Arc::new(ModbusClient::from_stream(stream, config));

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let request_client = Arc::clone(&client);
    let request =
        tokio::spawn(async move { request_client.read_holding_registers(UnitId(1), 0, 1).await });
    let sent = controls.sent_rx.recv().await.unwrap();
    controls
        .response_tx
        .send(mbap_response(&sent, Bytes::from_static(&[0x83, 0x06])))
        .unwrap();
    tokio::task::yield_now().await;

    client.abort();
    assert!(matches!(
        request.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: true
        })
    ));
    tokio::time::advance(Duration::from_secs(30)).await;
    assert_no_sent_frame(&mut controls);
    client.shutdown().await;
}

#[tokio::test]
async fn abort_hard_cancels_broadcast_after_frame_observation() {
    let (stream, mut controls) = controlled_transport();
    let client = Arc::new(ModbusClient::from_stream(stream, default_config()));

    let broadcast_client = Arc::clone(&client);
    let broadcast = tokio::spawn(async move {
        broadcast_client
            .write_single_register(UnitId(0), 1, 1)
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
    client.shutdown().await;
}

#[tokio::test]
async fn concurrent_shutdown_callers_share_coordinator_when_one_caller_is_cancelled() {
    let (stream, mut controls) = controlled_transport();
    let client = Arc::new(ModbusClient::from_stream(stream, default_config()));

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let request_client = Arc::clone(&client);
    let request =
        tokio::spawn(async move { request_client.read_holding_registers(UnitId(1), 0, 1).await });
    let sent = controls.sent_rx.recv().await.unwrap();

    let mut shutdowns = Vec::new();
    for _ in 0..32 {
        let shutdown_client = Arc::clone(&client);
        shutdowns.push(tokio::spawn(async move {
            shutdown_client.shutdown().await;
        }));
    }
    tokio::task::yield_now().await;
    shutdowns.remove(0).abort();

    controls
        .response_tx
        .send(mbap_response(
            &sent,
            Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        ))
        .unwrap();
    assert_eq!(request.await.unwrap().unwrap(), vec![0x002A]);
    for shutdown in shutdowns {
        shutdown.await.unwrap();
    }
    assert!(!client.is_connected());
}

#[tokio::test]
async fn abort_is_idempotent_rejects_new_calls_and_shutdown_still_joins() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    client.abort();
    client.abort();
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::Aborted)
    );
    let result = client.read_holding_registers(UnitId(1), 0, 1).await;
    assert!(matches!(result, Err(ClientError::NotConnected)));
    assert_no_sent_frame(&mut controls);

    client.shutdown().await;
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::Aborted)
    );
    assert!(
        controls
            .stream_dropped
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

#[tokio::test]
async fn rtu_abort_uses_the_generic_cancellation_path() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = Arc::new(ModbusClient::from_rtu_stream(stream, default_config()));

    let request_client = Arc::clone(&client);
    let request =
        tokio::spawn(async move { request_client.read_holding_registers(UnitId(1), 0, 1).await });
    assert_eq!(controls.sent_rx.recv().await.unwrap().unit_id(), 1);
    client.abort();
    assert!(matches!(
        request.await.unwrap(),
        Err(ClientError::ShuttingDown {
            sending_began: true
        })
    ));
    client.shutdown().await;
}

#[test]
fn abort_and_drop_after_runtime_shutdown_do_not_panic() {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (stream, _controls) = controlled_transport();
        let client =
            runtime.block_on(async { ModbusClient::from_stream(stream, default_config()) });
        drop(runtime);
        client.abort();
        drop(client);
    }));

    assert!(result.is_ok());
}

#[test]
fn drop_outside_runtime_requests_background_task_cancellation() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (stream, controls) = controlled_transport();
    let stream_dropped = Arc::clone(&controls.stream_dropped);
    let client = runtime.block_on(async { ModbusClient::from_stream(stream, default_config()) });

    std::thread::spawn(move || drop(client)).join().unwrap();

    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(1), async {
            while !stream_dropped.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("final-owner Drop should abort the reader task");
    });
}

#[tokio::test]
async fn invalid_request_arguments_return_encode_errors_before_send() {
    let addr = start_register_server().await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_quantity_encode_error(client.read_coils(UnitId(0xFF), 0, 2001).await, 2001);
    assert_quantity_encode_error(client.read_holding_registers(UnitId(0xFF), 0, 0).await, 0);
    assert_quantity_encode_error(client.read_input_registers(UnitId(0xFF), 0, 126).await, 126);

    assert_quantity_encode_error(client.write_multiple_coils(UnitId(0xFF), 0, &[]).await, 0);
    let too_many_coils = vec![false; 1969];
    assert_quantity_encode_error(
        client
            .write_multiple_coils(UnitId(0xFF), 0, &too_many_coils)
            .await,
        1969,
    );

    let too_many_registers = vec![0; 124];
    assert_quantity_encode_error(
        client
            .write_multiple_registers(UnitId(0xFF), 0, &too_many_registers)
            .await,
        124,
    );

    assert_quantity_encode_error(
        client
            .read_write_multiple_registers(UnitId(0xFF), 0, 126, 0, &[0x0001])
            .await,
        126,
    );

    assert_file_byte_count_encode_error(
        client.read_file_record(UnitId(0xFF), &[0; 6]).await,
        6,
        7,
        245,
    );
    assert_file_byte_count_encode_error(
        client.write_file_record(UnitId(0xFF), &[0; 246]).await,
        246,
        7,
        245,
    );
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

// ---------------------------------------------------------------------------
// Client/transport correctness regression tests
// ---------------------------------------------------------------------------

/// Start a server that builds each response PDU from a closure of
/// `(function_code, request_pdu)`. Lets a test script malformed/adversarial
/// responses (short byte counts, wrong function codes, ...).
async fn start_scripted_server<F>(respond: F) -> SocketAddr
where
    F: Fn(u8, &[u8]) -> Vec<u8> + Send + Sync + 'static,
{
    let respond = std::sync::Arc::new(respond);
    let listener =
        TcpServerListener::bind("127.0.0.1:0".parse().unwrap(), TcpServerConfig::default())
            .await
            .unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((mut sink, mut stream, _, _guard)) = listener.accept().await {
            let respond = std::sync::Arc::clone(&respond);
            tokio::spawn(async move {
                while let Ok(req) = stream.recv().await {
                    let txn_id = match req.header {
                        FrameHeader::Mbap(h) => h.transaction_id.get(),
                        FrameHeader::Rtu { .. } => 0,
                    };
                    let unit_id = req.unit_id();
                    let resp_pdu = respond(req.pdu[0], &req.pdu);
                    let header = MbapHeader::new(txn_id, unit_id, resp_pdu.len() as u16);
                    let resp = Frame {
                        header: FrameHeader::Mbap(header),
                        pdu: Bytes::from(resp_pdu),
                    };
                    if sink.send(resp).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    addr
}

fn device_id_basic_response(more_follows: bool, next_object_id: u8, object_id: u8) -> Vec<u8> {
    vec![
        0x2B,
        0x0E,
        0x01,
        0x81,
        if more_follows { 0xFF } else { 0x00 },
        if more_follows { next_object_id } else { 0x00 },
        0x01,
        object_id,
        0x00,
    ]
}

/// Nothing happens on an idle connection, however long the timeout is.
#[tokio::test(start_paused = true)]
async fn an_idle_client_stays_connected() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());
    for _ in 0..2 {
        controls.outcome_tx.send(SendOutcome::Success).unwrap();
        let (values, ()) = tokio::join!(client.read_holding_registers(UnitId(1), 0, 1), async {
            let request = controls.sent_rx.recv().await.unwrap();
            let answer = mbap_response(&request, Bytes::from_static(&[0x03, 2, 0x12, 0x34]));
            controls.response_tx.send(answer).unwrap();
        });
        assert_eq!(values.unwrap(), [0x1234]);

        tokio::time::sleep(Duration::from_hours(1)).await;
        assert!(client.is_connected());
    }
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

#[tokio::test]
async fn malformed_matching_response_retires_session() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    controls
        .response_tx
        .send(mbap_response(
            &sent,
            Bytes::from_static(&[0x03, 0x02, 0x00]),
        ))
        .unwrap();

    assert!(matches!(
        request.await,
        Err(ClientError::BadAnswer(Reason::WrongAnswer(
            AnswerError::Decode(_)
        )))
    ));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::MalformedResponse)
    );
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::MalformedResponse)
    );
}

#[tokio::test]
async fn wrong_unit_response_retires_session() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    let transaction_id = match sent.header {
        FrameHeader::Mbap(header) => header.transaction_id.get(),
        FrameHeader::Rtu { .. } => panic!("expected MBAP request"),
    };
    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(transaction_id, 2, 4)),
            pdu: Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        })
        .unwrap();

    assert!(matches!(
        request.await,
        Err(ClientError::BadAnswer(Reason::WrongUnit {
            expected: 1,
            actual: 2
        }))
    ));
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::UnexpectedResponseUnit)
    );
}

#[tokio::test]
async fn unknown_response_retires_session() {
    let (stream, controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());
    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(41, 1, 4)),
            pdu: Bytes::from_static(&[0x03, 0x02, 0x00, 0x2A]),
        })
        .unwrap();

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if client.session_reuse_verdict()
                == SessionReuseVerdict::Retire(SessionRetirementReason::UnknownOrDuplicateResponse)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reader should classify the unknown response promptly");

    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::UnknownOrDuplicateResponse)
    );
}

#[tokio::test]
async fn idle_reader_disconnect_retires_session() {
    let (stream, controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());
    drop(controls.response_tx);

    tokio::time::timeout(Duration::from_secs(1), async {
        while client.is_connected() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reader should observe the disconnect promptly");
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::ReaderDisconnected)
    );

    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::ReaderDisconnected)
    );
}

/// A server returning fewer coil bytes than the requested quantity needs must
/// produce a clean error, not an out-of-bounds panic in `coil(i)`.
#[tokio::test]
async fn short_coil_response_is_error_not_panic() {
    // FC01 reply with byte_count = 1 regardless of how many coils were asked.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x01 {
            vec![0x01, 0x01, 0xFF]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    // Request 64 coils (needs 8 bytes); server returns 1.
    let result = client.read_coils(UnitId(0xFF), 0, 64).await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Count { .. }
            )))
        ),
        "expected a wrong count, got {result:?}"
    );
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

/// A response whose function code does not echo the request (but lands on the
/// matching transaction slot) must be rejected, not silently misinterpreted.
#[tokio::test]
async fn wrong_function_code_is_rejected() {
    // Answer an FC03 request with an FC04 response body.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x03 {
            vec![0x04, 0x02, 0x00, 0x42]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_holding_registers(UnitId(0xFF), 0, 1).await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Function {
                    expected: 0x03,
                    actual: 0x04
                }
            )))
        ),
        "expected a wrong function, got {result:?}"
    );
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::UnexpectedResponseFunction)
    );
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::UnexpectedResponseFunction)
    );
}

/// A register read whose response is shorter than the requested quantity must
/// error instead of silently returning a truncated vector.
#[tokio::test]
async fn short_register_response_is_error() {
    // FC03 reply with byte_count = 2 (one register) regardless of the request.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x03 {
            vec![0x03, 0x02, 0x00, 0x42]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_holding_registers(UnitId(0xFF), 0, 10).await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Count { .. }
            )))
        ),
        "expected a wrong count, got {result:?}"
    );
}

#[tokio::test]
async fn read_discrete_inputs_happy_path() {
    // FC02 reply: byte_count=1, bits 0b0001_0101 (inputs 0,2,4 set).
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x02 {
            vec![0x02, 0x01, 0x15]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let inputs = client
        .read_discrete_inputs(UnitId(0xFF), 0, 5)
        .await
        .unwrap();
    assert_eq!(inputs, vec![true, false, true, false, true]);
}

#[tokio::test]
async fn short_discrete_input_response_is_error_not_panic() {
    // FC02 reply with byte_count=1 while 64 inputs were requested.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x02 {
            vec![0x02, 0x01, 0xFF]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_discrete_inputs(UnitId(0xFF), 0, 64).await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Count { .. }
            )))
        ),
        "expected a wrong count, got {result:?}"
    );
}

#[tokio::test]
async fn exception_with_mismatched_fc_is_rejected() {
    // Answer an FC03 request with an exception flagged for FC04 (0x84). The FC
    // echo check must reject it rather than surfacing it as the request's
    // exception.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x03 {
            vec![0x84, 0x01]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_holding_registers(UnitId(0xFF), 0, 1).await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Function {
                    expected: 0x03,
                    actual: 0x84
                }
            )))
        ),
        "expected a wrong function, got {result:?}"
    );
}

#[tokio::test]
async fn matching_exception_surfaces_as_exception() {
    // An exception that DOES echo the request FC (0x83 for FC03, non-retryable
    // IllegalDataAddress 0x02) must pass the FC check and surface as Exception.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x03 {
            vec![0x83, 0x02]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_holding_registers(UnitId(0xFF), 0, 1).await;
    match result {
        Err(ClientError::Exception(exc)) => assert_eq!(exc.function_code.code(), 0x03),
        other => panic!("expected Exception for FC 0x03, got {other:?}"),
    }
}

#[tokio::test]
async fn write_single_register_rejects_mismatched_echo() {
    // FC06 response must echo the requested address and value.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x06 {
            vec![0x06, 0x00, 0x02, 0xBE, 0xEF]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_echo_mismatch(
        client
            .write_single_register(UnitId(0xFF), 0x0001, 0xBEEF)
            .await,
        "address",
        0x0001,
        0x0002,
    );
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::TypedResponseEchoMismatch)
    );
    client.shutdown().await;
    assert_eq!(
        client.session_reuse_verdict(),
        SessionReuseVerdict::Retire(SessionRetirementReason::TypedResponseEchoMismatch)
    );
}

#[tokio::test]
async fn write_single_coil_rejects_mismatched_echo() {
    // FC05 response must echo 0xFF00 for an ON write.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x05 {
            vec![0x05, 0x00, 0x05, 0x00, 0x00]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_echo_mismatch(
        client.write_single_coil(UnitId(0xFF), 0x0005, true).await,
        "value",
        0xFF00,
        0x0000,
    );
}

#[tokio::test]
async fn write_multiple_coils_rejects_mismatched_echo() {
    // FC0F response must echo the starting address and quantity written.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x0F {
            vec![0x0F, 0x00, 0x10, 0x00, 0x03]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_echo_mismatch(
        client
            .write_multiple_coils(UnitId(0xFF), 0x0010, &[true, false])
            .await,
        "quantity",
        0x0002,
        0x0003,
    );
}

#[tokio::test]
async fn write_multiple_registers_rejects_mismatched_echo() {
    // FC10 response must echo the starting address and quantity written.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x10 {
            vec![0x10, 0x00, 0x20, 0x00, 0x01]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_echo_mismatch(
        client
            .write_multiple_registers(UnitId(0xFF), 0x0020, &[0x0001, 0x0002])
            .await,
        "quantity",
        0x0002,
        0x0001,
    );
}

#[tokio::test]
async fn mask_write_register_rejects_mismatched_echo() {
    // FC16 response must echo address, AND mask, and OR mask.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x16 {
            vec![0x16, 0x00, 0x04, 0x00, 0xF2, 0x00, 0x24]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_echo_mismatch(
        client
            .mask_write_register(UnitId(0xFF), 0x0004, 0x00F2, 0x0025)
            .await,
        "or_mask",
        0x0025,
        0x0024,
    );
}

#[tokio::test]
async fn short_input_register_response_is_error() {
    // FC04 reply with byte_count=2 (one register) while 10 were requested.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x04 {
            vec![0x04, 0x02, 0x00, 0x42]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_input_registers(UnitId(0xFF), 0, 10).await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Count { .. }
            )))
        ),
        "expected a wrong count, got {result:?}"
    );
}

#[tokio::test]
async fn short_read_write_registers_response_is_error() {
    // FC17 reply with byte_count=2 while read_quantity=10 — the guard must key
    // on the read quantity, not the write quantity.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x17 {
            vec![0x17, 0x02, 0x00, 0x42]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client
        .read_write_multiple_registers(UnitId(0xFF), 0, 10, 0, &[0x0001])
        .await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Count { .. }
            )))
        ),
        "expected a wrong count, got {result:?}"
    );
}

#[tokio::test]
async fn short_raw_register_response_is_error() {
    // The zero-copy raw variant must apply the same short-response guard.
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x03 {
            vec![0x03, 0x02, 0x00, 0x42]
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_holding_registers_raw(UnitId(0xFF), 0, 10).await;
    assert!(
        matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Count { .. }
            )))
        ),
        "expected a wrong count, got {result:?}"
    );
}

#[tokio::test]
async fn typed_reads_reject_overlong_success_responses() {
    let addr = start_scripted_server(|fc, _req| match fc {
        0x01 | 0x02 => vec![fc, 0x02, 0x00, 0x00],
        0x03 | 0x04 | 0x17 => vec![fc, 0x04, 0x00, 0x01, 0x00, 0x02],
        _ => vec![fc | 0x80, 0x01],
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_unexpected_length(client.read_coils(UnitId(1), 0, 1).await, 0x01, 1, 2);
    assert_unexpected_length(
        client.read_discrete_inputs(UnitId(1), 0, 1).await,
        0x02,
        1,
        2,
    );
    assert_unexpected_length(
        client.read_holding_registers(UnitId(1), 0, 1).await,
        0x03,
        2,
        4,
    );
    assert_unexpected_length(
        client.read_holding_registers_raw(UnitId(1), 0, 1).await,
        0x03,
        2,
        4,
    );
    assert_unexpected_length(
        client.read_input_registers(UnitId(1), 0, 1).await,
        0x04,
        2,
        4,
    );
    assert_unexpected_length(
        client
            .read_write_multiple_registers(UnitId(1), 0, 1, 0, &[0x0001, 0x0002])
            .await,
        0x17,
        2,
        4,
    );
}

#[tokio::test]
async fn typed_bit_reads_reject_nonzero_final_padding() {
    let addr = start_scripted_server(|fc, _req| match fc {
        0x01 | 0x02 => vec![fc, 0x01, 0x80],
        _ => vec![fc | 0x80, 0x01],
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    assert_unexpected_padding(client.read_coils(UnitId(1), 0, 1).await, 0x01, 0xFE, 0x80);
    assert_unexpected_padding(
        client.read_discrete_inputs(UnitId(1), 0, 1).await,
        0x02,
        0xFE,
        0x80,
    );
}

#[tokio::test]
async fn raw_holding_register_response_keeps_the_owned_payload_slice() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());
    let response_pdu = Bytes::from_static(&[0x03, 0x02, 0x12, 0x34]);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers_raw(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    let txn_id = match sent.header {
        FrameHeader::Mbap(header) => header.transaction_id.get(),
        FrameHeader::Rtu { .. } => panic!("expected MBAP request"),
    };
    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(txn_id, 1, 4)),
            pdu: response_pdu,
        })
        .unwrap();

    let raw = request.await.unwrap();
    // The registers follow a header of 7 bytes, the function code and the byte count.
    let received_at = controls.read_into.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(raw, Bytes::from_static(&[0x12, 0x34]));
    assert_eq!(raw.as_ptr().addr(), received_at + 9);
}

#[tokio::test]
async fn typed_register_reads_reject_odd_payloads_before_materialization() {
    let addr = start_scripted_server(|fc, _req| match fc {
        0x03 | 0x04 | 0x17 => vec![fc, 0x03, 0x00, 0x01, 0x02],
        _ => vec![fc | 0x80, 0x01],
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let results = [
        client
            .read_holding_registers(UnitId(1), 0, 1)
            .await
            .map(|_| ()),
        client
            .read_holding_registers_raw(UnitId(1), 0, 1)
            .await
            .map(|_| ()),
        client
            .read_input_registers(UnitId(1), 0, 1)
            .await
            .map(|_| ()),
        client
            .read_write_multiple_registers(UnitId(1), 0, 1, 0, &[0x0001])
            .await
            .map(|_| ()),
    ];

    for result in results {
        assert!(matches!(
            result,
            Err(ClientError::BadAnswer(Reason::WrongAnswer(
                AnswerError::Count {
                    expected: 2,
                    actual: 3
                }
            )))
        ));
    }
}

#[tokio::test]
async fn response_shape_errors_are_not_retried() {
    let (stream, mut controls) = controlled_transport();
    let config = ClientConfig {
        retry: RetryConfig {
            max_retries: 3,
            ..RetryConfig::default()
        },
        ..default_config()
    };
    let client = ModbusClient::from_stream(stream, config);

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_coils(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    let txn_id = match sent.header {
        FrameHeader::Mbap(header) => header.transaction_id.get(),
        FrameHeader::Rtu { .. } => panic!("expected MBAP request"),
    };
    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(txn_id, 1, 4)),
            pdu: Bytes::from_static(&[0x01, 0x02, 0x00, 0x00]),
        })
        .unwrap();

    assert_unexpected_length(request.await, 0x01, 1, 2);
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn rtu_typed_reads_use_shared_response_shape_validation() {
    let (stream, mut controls) = controlled_rtu_transport();
    let client = ModbusClient::from_rtu_stream(stream, default_config());

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request = Box::pin(client.read_holding_registers(UnitId(1), 0, 1));
    assert!(poll_once(request.as_mut()).await.is_none());
    assert_eq!(controls.sent_rx.try_recv().unwrap().unit_id(), 1);
    controls
        .response_tx
        .send(rtu_frame(
            1,
            Bytes::from_static(&[0x03, 0x04, 0x00, 0x01, 0x00, 0x02]),
        ))
        .unwrap();

    assert_unexpected_length(request.await, 0x03, 2, 4);
}

#[tokio::test]
async fn register_quantity_above_limit_is_rejected_before_transport() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());

    assert_quantity_encode_error(client.read_holding_registers(UnitId(1), 0, 126).await, 126);
    assert_quantity_encode_error(
        client.read_holding_registers_raw(UnitId(1), 0, 126).await,
        126,
    );
    assert_quantity_encode_error(client.read_input_registers(UnitId(1), 0, 126).await, 126);
    assert_quantity_encode_error(
        client
            .read_write_multiple_registers(UnitId(1), 0, 126, 0, &[0x0001])
            .await,
        126,
    );
    assert!(matches!(
        controls.sent_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn read_write_registers_accepts_maximum_read_and_write_quantities() {
    let (stream, mut controls) = controlled_transport();
    let client = ModbusClient::from_stream(stream, default_config());
    let write_values = vec![0x1234; 121];

    controls.outcome_tx.send(SendOutcome::Success).unwrap();
    let mut request =
        Box::pin(client.read_write_multiple_registers(UnitId(1), 0, 125, 0, &write_values));
    assert!(poll_once(request.as_mut()).await.is_none());
    let sent = controls.sent_rx.try_recv().unwrap();
    assert_eq!(sent.pdu.len(), 252);
    assert_eq!(&sent.pdu[3..5], &125u16.to_be_bytes());
    assert_eq!(&sent.pdu[7..9], &121u16.to_be_bytes());
    assert_eq!(sent.pdu[9], 242);
    let txn_id = match sent.header {
        FrameHeader::Mbap(header) => header.transaction_id.get(),
        FrameHeader::Rtu { .. } => panic!("expected MBAP request"),
    };
    let mut response_pdu = vec![0x17, 250];
    response_pdu.resize(252, 0);
    controls
        .response_tx
        .send(Frame {
            header: FrameHeader::Mbap(MbapHeader::new(txn_id, 1, 252)),
            pdu: Bytes::from(response_pdu),
        })
        .unwrap();

    assert_eq!(request.await.unwrap(), vec![0; 125]);
}

#[tokio::test]
async fn device_identification_rejects_non_advancing_continuation() {
    let addr = start_scripted_server(|fc, _req| {
        if fc == 0x2B {
            device_id_basic_response(true, 0x00, 0x00)
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_device_identification(UnitId(0xFF)).await;
    assert!(
        matches!(
            result,
            Err(ClientError::InvalidDeviceIdentificationContinuation {
                previous_object_id: 0x00,
                next_object_id: 0x00,
            })
        ),
        "expected invalid continuation, got {result:?}"
    );
}

#[tokio::test]
async fn device_identification_rejects_too_many_basic_pages() {
    let addr = start_scripted_server(|fc, req| {
        if fc == 0x2B {
            let object_id = req[3];
            device_id_basic_response(true, object_id.wrapping_add(1), object_id)
        } else {
            vec![fc | 0x80, 0x01]
        }
    })
    .await;
    let client = ModbusClient::connect(addr, default_config()).await.unwrap();

    let result = client.read_device_identification(UnitId(0xFF)).await;
    assert!(
        matches!(
            result,
            Err(ClientError::DeviceIdentificationPaginationLimit { limit: 3 })
        ),
        "expected pagination limit, got {result:?}"
    );
}
