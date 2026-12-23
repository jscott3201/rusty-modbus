//! RTU over TCP with real sockets.

use std::net::SocketAddr;

use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_client::{
    ClientConfig, ClientError, CloseReason, LengthRule, ModbusClient, RequestOptions, SubmitError,
};
use rusty_modbus_core::rtu::check_frame;
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_frame::rtu::append_frame;
use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
use rusty_modbus_types::UnitId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::codec::Framed;

/// Starts a device that answers each request on one connection with what `answer` returns.
async fn start_device(answer: impl Fn(Bytes) -> Bytes + Send + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut framed = Framed::new(stream, RtuOverTcpCodec::new(RtuOverTcpDirection::Request));
        while let Some(Ok(request)) = framed.next().await {
            let answer = Frame {
                header: request.header,
                pdu: answer(request.pdu),
            };
            framed.send(answer).await.unwrap();
        }
    });
    addr
}

async fn connect(addr: SocketAddr) -> ModbusClient {
    let config = ClientConfig::default();
    ModbusClient::connect_rtu_over_tcp(addr, config)
        .await
        .unwrap()
}

async fn connect_to_listener() -> (ModbusClient, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = connect(listener.local_addr().unwrap()).await;
    let (peer, _) = listener.accept().await.unwrap();
    (client, peer)
}

#[tokio::test]
async fn rtu_over_tcp_echo_roundtrip() {
    let client = connect(start_device(|request| request).await).await;
    for unit_id in 1..=3 {
        let written = client.write_single_register(UnitId(unit_id), 0, 1).await;
        written.unwrap();
    }
}

#[tokio::test]
async fn rtu_over_tcp_full_modbus_decode() {
    const ANSWER: &[u8] = &[0x03, 0x04, 0xAB, 0xCD, 0x12, 0x34];
    let client = connect(start_device(|_| Bytes::from_static(ANSWER)).await).await;
    let values = client.read_holding_registers(UnitId(1), 0, 2).await;
    assert_eq!(values.unwrap(), [0xABCD, 0x1234]);
}

#[tokio::test]
async fn rtu_over_tcp_response_ends_where_its_byte_count_says() {
    // The first register is the CRC of the three bytes before it, so the first five
    // bytes of the response look like a frame.
    const ANSWER: &[u8] = &[0x03, 0x04, 0x21, 0x33, 0x12, 0x34];
    assert!(check_frame(&[0x01, 0x03, 0x04, 0x21, 0x33]).is_ok());

    let client = connect(start_device(|_| Bytes::from_static(ANSWER)).await).await;
    let values = client.read_holding_registers(UnitId(1), 0, 2).await;
    assert_eq!(values.unwrap(), [0x2133, 0x1234]);
}

#[tokio::test]
async fn rtu_over_tcp_disconnect_detection() {
    let (client, mut peer) = connect_to_listener().await;
    let read = client.read_holding_registers(UnitId(1), 0, 1);
    let (result, ()) = tokio::join!(read, async move {
        peer.read_exact(&mut [0; 8]).await.unwrap();
    });
    assert!(
        matches!(
            result,
            Err(ClientError::Closed {
                reason: CloseReason::Ended,
                sending_began: true
            })
        ),
        "{result:?}"
    );
    assert!(!client.is_connected());
}

#[tokio::test]
async fn rtu_over_tcp_diagnostics_and_custom_functions() {
    let (client, mut server) = connect_to_listener().await;

    // A custom function is not sent without the length of its answer.
    let refused = client.request(UnitId(1), &[0x41, 9]).await;
    assert!(
        matches!(
            refused,
            Err(ClientError::Refused(SubmitError::AnswerLength(_)))
        ),
        "{refused:?}"
    );

    // The answer to Return Query Data is as long as the request.
    let custom_length = LengthRule::CountU8 { at: 0 };
    let client = client.with(RequestOptions::new().answer_length(custom_length));
    for (request, answer) in [
        (&[0x08, 0, 0, 0xA5, 0x37][..], &[0x08, 0, 0, 0xA5, 0x37][..]),
        (&[0x41, 9], &[0x41, 2, 7, 8]),
    ] {
        let (result, ()) = tokio::join!(client.request(UnitId(1), request), async {
            let mut received = vec![0; request.len() + 3];
            server.read_exact(&mut received).await.unwrap();
            assert_eq!(received[1..=request.len()], *request);

            let answer = Frame {
                header: FrameHeader::Rtu { unit_id: 1 },
                pdu: Bytes::from_static(answer),
            };
            let mut bytes = BytesMut::new();
            append_frame(&answer, &mut bytes).unwrap();
            server.write_all(&bytes).await.unwrap();
        });
        assert_eq!(result.unwrap(), answer);
    }
}
