//! One type of client serves Modbus/TCP, with TLS too, a serial line, and RTU over TCP.

#[path = "support/tls.rs"]
mod tls;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_frame::Frame;
use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
use rusty_modbus_rtu::{RtuConfig, RtuSerialFormat};
use rusty_modbus_server::{
    InMemoryStore, ModbusServer, ServerConfig, StoreConfig, TlsModbusServer,
};
use rusty_modbus_tls::TlsTransport;
use rusty_modbus_types::UnitId;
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
