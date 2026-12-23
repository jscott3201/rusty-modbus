//! Messaging guide V1.0b, §4.4.1.2: which requests a server on TCP answers, by their unit
//! id, and with whose data. ADR 0013 has the rules.

use std::sync::Arc;

use bytes::Bytes;
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_server::{
    DeviceIdentification, InMemoryStore, ModbusServer, ServerConfig, ServerConfigError,
    ServerError, StoreConfig, Unit, Units, UnservedUnit,
};
use rusty_modbus_tcp::config::TcpConfig;
use rusty_modbus_tcp::transport::{TransportConnect, TransportSink, TransportStream};
use rusty_modbus_tcp::{TcpRecvStream, TcpSink, TcpTransport};
use rusty_modbus_types::{MbapHeader, UnitId};

const READ: [u8; 5] = [0x03, 0x00, 0x00, 0x00, 0x01];

/// The answer to `READ` from a store with `value`.
fn value(value: u16) -> Option<Vec<u8>> {
    let [high, low] = value.to_be_bytes();
    Some(vec![0x03, 2, high, low])
}

fn config() -> ServerConfig {
    ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    }
}

/// A store with `value` in holding register 0.
fn store(value: u16) -> Arc<InMemoryStore> {
    let store = InMemoryStore::new(StoreConfig::default());
    store.set_holding_register(0, value).unwrap();
    Arc::new(store)
}

struct Client {
    sink: TcpSink,
    stream: TcpRecvStream,
}

impl Client {
    async fn connect(address: std::net::SocketAddr) -> Self {
        let (sink, stream) = TcpTransport::connect(TcpConfig::default(), address)
            .await
            .unwrap();
        Self { sink, stream }
    }

    /// Sends one request, and returns the answer, or `None` if there is none.
    ///
    /// A second request goes to unit 1, which always answers. If its answer comes first,
    /// the first request gets none.
    async fn ask(&mut self, unit_id: u8, pdu: &[u8]) -> Option<Vec<u8>> {
        for (id, unit_id, pdu) in [(1, unit_id, pdu), (2, 1, &READ[..])] {
            let len = u16::try_from(pdu.len()).unwrap();
            let frame = Frame {
                header: FrameHeader::Mbap(MbapHeader::new(id, unit_id, len)),
                pdu: Bytes::copy_from_slice(pdu),
            };
            self.sink.send(frame).await.unwrap();
        }
        let mut answer = None;
        loop {
            let frame = self.stream.recv().await.unwrap();
            let FrameHeader::Mbap(header) = frame.header else {
                panic!("expected an MBAP answer");
            };
            if header.transaction_id.get() == 2 {
                return answer;
            }
            assert_eq!(header.unit_id, unit_id);
            answer = Some(frame.pdu.to_vec());
        }
    }
}

#[tokio::test]
async fn unit_0_is_the_device_itself() {
    let server = ModbusServer::start(config(), store(0x1234)).await.unwrap();
    let mut client = Client::connect(server.local_addr()).await;

    assert_eq!(client.ask(0, &READ).await, value(0x1234));
}

#[tokio::test]
async fn a_write_to_unit_0_is_answered() {
    let server = ModbusServer::start(config(), store(0x1234)).await.unwrap();
    let mut client = Client::connect(server.local_addr()).await;

    let write = [0x06, 0x00, 0x00, 0x56, 0x78];
    assert_eq!(client.ask(0, &write).await, Some(write.to_vec()));
    assert_eq!(client.ask(1, &READ).await, value(0x5678));
}

#[tokio::test]
async fn units_have_their_own_data_and_identification() {
    let unit = |register, name: &str| {
        let device_id = DeviceIdentification {
            product_code: String::from(name),
            ..DeviceIdentification::default()
        };
        Unit::new(store(register), device_id)
    };
    let units = Units::device(UnitId(1), unit(0x1111, "one")).with(UnitId(2), unit(0x2222, "two"));
    let server = ModbusServer::start(config(), units).await.unwrap();
    let mut client = Client::connect(server.local_addr()).await;

    let product_code = [0x2B, 0x0E, 0x04, 0x01];
    for (id, register, name) in [(1, 0x1111, b"one"), (2, 0x2222, b"two")] {
        assert_eq!(client.ask(id, &READ).await, value(register));
        let answer = client.ask(id, &product_code).await.unwrap();
        assert!(answer.ends_with(name), "{answer:02X?}");
    }

    let write = [0x06, 0x00, 0x00, 0x56, 0x78];
    assert_eq!(client.ask(2, &write).await, Some(write.to_vec()));
    assert_eq!(client.ask(2, &READ).await, value(0x5678));
    assert_eq!(client.ask(1, &READ).await, value(0x1111));
    let written = server.units().get(UnitId(2)).unwrap();
    assert_eq!(written.store.holding_register(0), Ok(0x5678));
}

#[tokio::test]
async fn units_0_and_255_are_the_device_itself() {
    let units = Units::device(UnitId(2), store(0x2222)).with(UnitId(1), store(0x1111));
    let server = ModbusServer::start(config(), units).await.unwrap();
    let mut client = Client::connect(server.local_addr()).await;

    for (id, answer) in [
        (0, value(0x2222)),
        (255, value(0x2222)),
        (2, value(0x2222)),
        (1, value(0x1111)),
        (3, None),
        (254, None),
    ] {
        assert_eq!(client.ask(id, &READ).await, answer, "unit {id}");
    }
}

#[tokio::test]
async fn without_a_device_itself_units_0_and_255_are_like_any_other() {
    let units = Units::new().with(UnitId(1), store(0x1111));
    let server = ModbusServer::start(config(), units).await.unwrap();
    let mut client = Client::connect(server.local_addr()).await;

    for id in [0, 255, 3] {
        assert_eq!(client.ask(id, &READ).await, None, "unit {id}");
    }
    let write = [0x06, 0x00, 0x00, 0x56, 0x78];
    assert_eq!(client.ask(0, &write).await, None);
    assert_eq!(client.ask(1, &READ).await, value(0x1111));
}

#[tokio::test]
async fn a_unit_with_id_0_or_255_comes_before_the_device_itself() {
    let units = Units::device(UnitId(1), store(0x1111))
        .with(UnitId(0), store(0x0A0A))
        .with(UnitId(255), store(0xFFFF));
    let server = ModbusServer::start(config(), units).await.unwrap();
    let mut client = Client::connect(server.local_addr()).await;

    assert_eq!(client.ask(0, &READ).await, value(0x0A0A));
    assert_eq!(client.ask(255, &READ).await, value(0xFFFF));
}

#[tokio::test]
async fn a_unit_with_an_id_that_is_there_already_replaces_it() {
    let units = Units::device(UnitId(1), store(0x1111)).with(UnitId(1), store(0x2222));
    let server = ModbusServer::start(config(), units).await.unwrap();
    let mut client = Client::connect(server.local_addr()).await;

    // The new one is the device itself as well.
    for id in [0, 1, 255] {
        assert_eq!(client.ask(id, &READ).await, value(0x2222), "unit {id}");
    }
}

#[tokio::test]
async fn a_request_for_a_unit_that_is_not_served_can_get_an_exception() {
    for (unserved, code) in [
        (UnservedUnit::PathUnavailable, 0x0A),
        (UnservedUnit::TargetFailedToRespond, 0x0B),
    ] {
        let units = Units::new()
            .with(UnitId(1), store(0x1111))
            .on_unserved(unserved);
        let server = ModbusServer::start(config(), units).await.unwrap();
        let mut client = Client::connect(server.local_addr()).await;

        let write = [0x06, 0x00, 0x00, 0x56, 0x78];
        let custom = [0x41];
        for id in [0, 3, 255] {
            for request in [&READ[..], &write, &custom] {
                let exception = Some(vec![request[0] | 0x80, code]);
                assert_eq!(client.ask(id, request).await, exception);
            }
        }
        assert_eq!(client.ask(1, &READ).await, value(0x1111));
    }
}

#[tokio::test]
async fn a_server_without_a_unit_does_not_start() {
    let result = ModbusServer::start(config(), Units::<InMemoryStore>::new()).await;
    assert!(matches!(
        result.err(),
        Some(ServerError::InvalidConfig(ServerConfigError::NoUnits))
    ));
}
