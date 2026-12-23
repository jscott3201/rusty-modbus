//! Connections that the application gives to the server, the end of all connections, and a
//! store that answers whole requests itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_core::server::{DeviceIdentification, refuse};
use rusty_modbus_frame::Frame;
use rusty_modbus_frame::frame::FrameHeader;
use rusty_modbus_frame::mbap::MbapCodec;
use rusty_modbus_server::{
    AsyncStore, BitTable, Bits, BitsMut, ConnectionRefused, Destination, InMemoryStore,
    ModbusServer, RegisterTable, Registers, RegistersMut, Reply, ServerConfig, ShutdownOutcome,
    StoreConfig, serve,
};
use rusty_modbus_tcp::{TransportError, TransportSink, TransportStream};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE, MbapHeader};
use tokio::io::{AsyncReadExt, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tokio_util::codec::Framed;

const READ: &[u8] = &[0x03, 0x00, 0x00, 0x00, 0x01];
const DOWN: Duration = Duration::from_secs(5);

type InMemory = Framed<DuplexStream, MbapCodec>;

struct Sink(SplitSink<InMemory, Frame>);

impl TransportSink for Sink {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        Ok(self.0.send(frame).await?)
    }
}

struct Stream(SplitStream<InMemory>);

impl TransportStream for Stream {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        Ok(self.0.next().await.ok_or(TransportError::Disconnected)??)
    }
}

/// Gives the server one end of a connection in memory, and returns the other one.
fn connect<S: AsyncStore + 'static>(
    server: &ModbusServer<S>,
) -> Result<InMemory, ConnectionRefused> {
    let (client, device) = tokio::io::duplex(1024);
    let (sink, stream) = Framed::new(device, MbapCodec).split();
    server.serve_connection(Sink(sink), Stream(stream))?;
    Ok(Framed::new(client, MbapCodec))
}

async fn start<S: AsyncStore + 'static>(store: S) -> ModbusServer<S> {
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        max_connections: 2,
        ..ServerConfig::default()
    };
    ModbusServer::start(config, Arc::new(store)).await.unwrap()
}

fn in_memory() -> InMemoryStore {
    InMemoryStore::new(StoreConfig::default())
}

async fn send(client: &mut InMemory, transaction_id: u16, pdu: &'static [u8]) {
    let len = u16::try_from(pdu.len()).unwrap();
    let request = Frame {
        header: FrameHeader::Mbap(MbapHeader::new(transaction_id, 1, len)),
        pdu: Bytes::from_static(pdu),
    };
    client.send(request).await.unwrap();
}

/// The transaction identifier and the PDU of the next answer, or `None` if the connection
/// has ended.
async fn receive(client: &mut InMemory) -> Option<(u16, Bytes)> {
    let answer = client.next().await?.unwrap();
    let FrameHeader::Mbap(header) = answer.header else {
        panic!("an answer without an MBAP header");
    };
    Some((header.transaction_id.get(), answer.pdu))
}

/// A store that never finishes a read of input registers.
struct Stuck {
    inner: InMemoryStore,
    reading: Arc<AtomicBool>,
}

struct Reading(Arc<AtomicBool>);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl AsyncStore for Stuck {
    async fn read_registers(
        &self,
        table: RegisterTable,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        if table == RegisterTable::Input {
            self.reading.store(true, Ordering::SeqCst);
            let _reading = Reading(Arc::clone(&self.reading));
            std::future::pending::<()>().await;
        }
        self.inner.read_registers(table, address, values).await
    }

    async fn write_registers(
        &self,
        address: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        self.inner.write_registers(address, values).await
    }

    async fn read_bits(&self, _: BitTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }

    async fn write_bits(&self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
        Err(ExceptionCode::IllegalFunction)
    }
}

#[tokio::test(start_paused = true)]
async fn a_given_connection_is_served_and_counts_against_the_limit() {
    let server = start(in_memory()).await;
    let mut first = connect(&server).unwrap();
    let second = connect(&server).unwrap();

    send(&mut first, 7, READ).await;
    let (transaction_id, answer) = receive(&mut first).await.unwrap();
    assert_eq!((transaction_id, &answer[..]), (7, &[0x03, 2, 0, 0][..]));
    assert_eq!(server.metrics().active_connections, 2);
    assert_eq!(
        connect(&server).err(),
        Some(ConnectionRefused::LimitReached)
    );
    assert_eq!(server.metrics().active_connections, 2);

    drop(second);
    while server.metrics().active_connections == 2 {
        tokio::task::yield_now().await;
    }
    connect(&server).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_a_given_connection_and_takes_no_more() {
    let server = start(in_memory()).await;
    let mut client = connect(&server).unwrap();
    // The supervisor has not started to serve this one.
    let mut unserved = connect(&server).unwrap();

    assert_eq!(server.stop().await, ShutdownOutcome::Drained);

    assert_eq!(receive(&mut client).await, None);
    assert_eq!(receive(&mut unserved).await, None);
    assert_eq!(server.metrics().active_connections, 0);
    assert_eq!(
        connect(&server).err(),
        Some(ConnectionRefused::NotAccepting)
    );
}

#[tokio::test(start_paused = true)]
async fn dropping_the_server_ends_a_given_connection() {
    let server = start(in_memory()).await;
    let mut client = connect(&server).unwrap();
    send(&mut client, 1, READ).await;
    assert!(receive(&mut client).await.is_some());

    drop(server);
    assert_eq!(receive(&mut client).await, None);
}

#[tokio::test(start_paused = true)]
async fn a_disconnect_drops_running_requests_and_refuses_for_a_time() {
    let reading = Arc::new(AtomicBool::new(false));
    let server = start(Stuck {
        inner: in_memory(),
        reading: Arc::clone(&reading),
    })
    .await;
    let mut client = connect(&server).unwrap();
    send(&mut client, 1, &[0x04, 0, 0, 0, 1]).await;
    while !reading.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }

    let start = Instant::now();
    server.disconnect_for(DOWN).await;

    // There was no drain. The task has ended, and the client sees that.
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(!reading.load(Ordering::SeqCst));
    assert_eq!(server.metrics().active_connections, 0);
    assert_eq!(server.metrics().active_requests, 0);
    assert_eq!(receive(&mut client).await, None);

    tokio::time::sleep(DOWN - Duration::from_millis(1)).await;
    assert_eq!(
        connect(&server).err(),
        Some(ConnectionRefused::NotAccepting)
    );
    tokio::time::sleep(Duration::from_millis(1)).await;
    let mut client = connect(&server).unwrap();
    send(&mut client, 2, READ).await;
    assert_eq!(receive(&mut client).await.unwrap().0, 2);
    assert_eq!(server.stop().await, ShutdownOutcome::Drained);
}

/// This one needs real sockets, so it runs on real time.
#[tokio::test]
async fn a_disconnect_keeps_the_port_and_closes_new_tcp_connections() {
    let server = start(in_memory()).await;
    let address = server.local_addr();
    let mut client = TcpStream::connect(address).await.unwrap();
    while server.metrics().active_connections == 0 {
        tokio::task::yield_now().await;
    }

    // Far longer than the test, so that only the second call can end it.
    server.disconnect_for(Duration::from_hours(1)).await;

    assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
    let taken = TcpListener::bind(address).await;
    assert_eq!(
        taken.unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse,
        "another socket could take the port"
    );
    let mut refused = TcpStream::connect(address).await.unwrap();
    assert_eq!(refused.read(&mut [0]).await.unwrap(), 0);

    server.disconnect_for(Duration::ZERO).await;
    let _client = TcpStream::connect(address).await.unwrap();
    while server.metrics().active_connections == 0 {
        tokio::task::yield_now().await;
    }
}

/// Drops what the server never gives to the data methods, and refuses writes.
struct WholeRequests(InMemoryStore);

impl AsyncStore for WholeRequests {
    async fn respond(
        &self,
        pdu: &[u8],
        destination: Destination,
        identification: Option<&DeviceIdentification<'_>>,
        answer: &mut [u8; MAX_PDU_SIZE],
    ) -> Option<Reply> {
        match pdu {
            [0x2B, ..] | [0x03, _, _, 0, 0] => None,
            [0x06, ..] => refuse(pdu, destination, ExceptionCode::ServerDeviceBusy, answer),
            _ => serve(&self.0, pdu, destination, identification, answer).await,
        }
    }

    async fn read_registers(
        &self,
        _: RegisterTable,
        _: u16,
        _: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        unreachable!("`respond` asks the other store")
    }

    async fn write_registers(&self, _: u16, _: Registers<'_>) -> Result<(), ExceptionCode> {
        unreachable!("`respond` asks the other store")
    }

    async fn read_bits(&self, _: BitTable, _: u16, _: BitsMut<'_>) -> Result<(), ExceptionCode> {
        unreachable!("`respond` asks the other store")
    }

    async fn write_bits(&self, _: u16, _: Bits<'_>) -> Result<(), ExceptionCode> {
        unreachable!("`respond` asks the other store")
    }
}

#[tokio::test(start_paused = true)]
async fn a_store_can_answer_whole_requests() {
    let server = start(WholeRequests(in_memory())).await;
    let mut client = connect(&server).unwrap();

    // Device identification, and a read of no registers, which the core refuses.
    send(&mut client, 1, &[0x2B, 0x0E, 0x01, 0x00]).await;
    send(&mut client, 2, &[0x03, 0, 0, 0, 0]).await;
    send(&mut client, 3, &[0x06, 0, 0, 0, 1]).await;
    send(&mut client, 4, READ).await;

    let (transaction_id, answer) = receive(&mut client).await.unwrap();
    assert_eq!((transaction_id, &answer[..]), (3, &[0x86, 0x06][..]));
    let (transaction_id, answer) = receive(&mut client).await.unwrap();
    assert_eq!((transaction_id, &answer[..]), (4, &[0x03, 2, 0, 0][..]));
}
