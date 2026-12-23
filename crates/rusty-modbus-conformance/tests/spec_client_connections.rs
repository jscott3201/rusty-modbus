//! One type of client serves Modbus/TCP, with TLS too, a serial line, and RTU over TCP.

#[path = "support/tls.rs"]
mod tls;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
use rusty_modbus_frame::{Frame, FrameError, FrameHeader};
use rusty_modbus_rtu::{RtuConfig, RtuSerialFormat};
use rusty_modbus_server::{
    InMemoryStore, ModbusServer, ServerConfig, StoreConfig, TlsModbusServer,
};
use rusty_modbus_tcp::{TransportError, TransportSink, TransportStream};
use rusty_modbus_tls::{TlsServerListener, TlsTransport};
use rusty_modbus_types::{MbapHeader, UnitId};
use tokio::io::{AsyncRead, AsyncWrite, duplex};
use tokio::net::TcpListener;
use tokio_util::codec::Framed;

const ANSWER_TIME: Duration = Duration::from_secs(5);

fn store(value: u16) -> Arc<InMemoryStore> {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
    store.set_holding_register(0, value).unwrap();
    store
}

/// Answers each read of one register with `value`.
async fn rtu_device(line: impl AsyncRead + AsyncWrite + Unpin, value: u8) {
    let codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Request);
    let mut line = Framed::new(line, codec);
    while let Some(Ok(request)) = line.next().await {
        assert_eq!(request.pdu[..], [0x03, 0, 0, 0, 1]);
        let answer = Frame {
            header: request.header,
            pdu: Bytes::from(vec![0x03, 2, 0, value]),
        };
        line.send(answer).await.unwrap();
    }
}

#[tokio::test]
async fn clients_of_four_kinds_of_connection_fit_into_one_list() {
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = ModbusServer::start(config, store(1)).await.unwrap();
    let (_files, tls_config, tls_client) = tls::fixture();
    let tls_server = TlsModbusServer::start(tls_config, store(2)).await.unwrap();
    let (line, port) = duplex(1024);
    tokio::spawn(rtu_device(line, 3));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = listener.local_addr().unwrap();
    tokio::spawn(async move { rtu_device(listener.accept().await.unwrap().0, 4).await });

    let config = ClientConfig {
        timeout: ANSWER_TIME,
        ..ClientConfig::default()
    };
    let stream = TlsTransport::connect_stream(tls_server.local_addr(), &tls_client)
        .await
        .unwrap();
    let line = RtuConfig::new(19_200, RtuSerialFormat::EightEvenOne, ANSWER_TIME).unwrap();
    let clients: Vec<ModbusClient> = vec![
        ModbusClient::connect(server.local_addr(), config.clone())
            .await
            .unwrap(),
        ModbusClient::from_stream(stream, config.clone()),
        ModbusClient::from_serial_port(port, &line, config.clone()),
        ModbusClient::connect_rtu_over_tcp(bridge, config)
            .await
            .unwrap(),
    ];

    for _ in 0..2 {
        for (client, value) in clients.iter().zip(1..) {
            let values = client.read_holding_registers(UnitId(1), 0, 1).await;
            assert_eq!(values.unwrap(), [value]);
        }
    }
    for client in &clients {
        client.shutdown().await;
        assert!(!client.is_connected());
    }
}

/// Answers the first request of a client, which reads one register, with 9.
async fn answer_a_read(sink: &mut impl TransportSink, device: &mut impl TransportStream) {
    assert_eq!(device.recv().await.unwrap().pdu[..], [0x03, 0, 0, 0, 1]);
    let pdu = Bytes::from_static(&[0x03, 2, 0, 9]);
    // The first request of a client has number 1.
    let header = FrameHeader::Mbap(MbapHeader::new(1, 1, 4));
    sink.send(Frame { header, pdu }).await.unwrap();
}

/// The operating system would otherwise go on sending a write that has failed.
#[tokio::test]
async fn a_tls_connection_is_reset_only_while_a_write_has_no_answer() {
    let (_files, config, tls_client) = tls::fixture();
    let listener = TlsServerListener::bind(config.listen_addr, &config.tls)
        .await
        .unwrap();
    for has_write in [false, true] {
        let stream = TlsTransport::connect_stream(listener.local_addr().unwrap(), &tls_client);
        let (stream, device) = tokio::join!(stream, listener.accept());
        let (mut sink, mut device, ..) = device.unwrap();
        let client = ModbusClient::from_stream(stream.unwrap(), ClientConfig::default());

        // With this answer, the client has also read what TLS sends after the handshake. An
        // operating system resets a connection that is closed with unread bytes.
        let answer = answer_a_read(&mut sink, &mut device);
        let (values, ()) = tokio::join!(client.read_holding_registers(UnitId(1), 0, 1), answer);
        assert_eq!(values.unwrap(), [9]);
        if has_write {
            let client = client.clone();
            tokio::spawn(async move { client.write_single_register(UnitId(1), 0, 5).await });
            assert_eq!(device.recv().await.unwrap().pdu[..], [0x06, 0, 0, 0, 5]);
        }

        client.abort();
        let end = device.recv().await.unwrap_err();
        let was_reset = matches!(&end, TransportError::Frame(FrameError::Io(error))
            if error.kind() == std::io::ErrorKind::ConnectionReset);
        assert_eq!(was_reset, has_write, "{end:?}");
    }
}

/// RFC 8446, section 6.1: each side says that it sends nothing more, before it closes.
#[tokio::test]
async fn a_tls_server_sees_that_the_client_has_ended_in_order() {
    let (_files, config, tls_client) = tls::fixture();
    let listener = TlsServerListener::bind(config.listen_addr, &config.tls)
        .await
        .unwrap();
    let stream = TlsTransport::connect_stream(listener.local_addr().unwrap(), &tls_client);
    let (stream, device) = tokio::join!(stream, listener.accept());
    let (mut sink, mut device, ..) = device.unwrap();
    let client = ModbusClient::from_stream(stream.unwrap(), ClientConfig::default());
    let answer = answer_a_read(&mut sink, &mut device);
    let (values, ()) = tokio::join!(client.read_holding_registers(UnitId(1), 0, 1), answer);
    assert_eq!(values.unwrap(), [9]);

    client.shutdown().await;
    let end = device.recv().await.unwrap_err();
    assert!(matches!(end, TransportError::Disconnected), "{end:?}");
}
