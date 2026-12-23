//! Connections that the application gives to the server, the end of all connections, and a
//! store that answers whole requests itself.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};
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
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tokio_util::codec::Framed;

const READ: &[u8] = &[0x03, 0x00, 0x00, 0x00, 0x01];
/// The size of the answer to it on the wire.
const ANSWER_SIZE: usize = 11;
/// The transaction identifier of what the server sends last.
const GOODBYE: u16 = 0xFFFF;
const DOWN: Duration = Duration::from_secs(5);
/// The longest time that a test waits for something that should come at once.
const LIMIT: Duration = Duration::from_secs(10);

type InMemory = Framed<DuplexStream, MbapCodec>;

struct Sink(SplitSink<InMemory, Frame>);

/// Takes leave before the end, as TLS does. That needs space in the buffer.
impl TransportSink for Sink {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        Ok(self.0.send(frame).await?)
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.0.send(frame(GOODBYE, &[0])).await?;
        Ok(self.0.close().await?)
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
    connect_with_buffer(server, 1024)
}

fn connect_with_buffer<S: AsyncStore + 'static>(
    server: &ModbusServer<S>,
    size: usize,
) -> Result<InMemory, ConnectionRefused> {
    let (client, device) = tokio::io::duplex(size);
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

fn frame(transaction_id: u16, pdu: &'static [u8]) -> Frame {
    let len = u16::try_from(pdu.len()).unwrap();
    Frame {
        header: FrameHeader::Mbap(MbapHeader::new(transaction_id, 1, len)),
        pdu: Bytes::from_static(pdu),
    }
}

async fn send(client: &mut InMemory, transaction_id: u16, pdu: &'static [u8]) {
    client.send(frame(transaction_id, pdu)).await.unwrap();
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

/// Waits until nothing more can happen without the clock. The paused clock only moves then.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

/// A client that has sent a request and then ended its side, and does not read yet. The answer
/// fills the buffer, so the end does not fit.
async fn connect_and_end<S: AsyncStore + 'static>(server: &ModbusServer<S>) -> InMemory {
    let mut client = connect_with_buffer(server, ANSWER_SIZE).unwrap();
    send(&mut client, 1, READ).await;
    client.get_mut().shutdown().await.unwrap();
    client
}

/// How long the server still takes to end its only connection.
async fn time_to_end<S: AsyncStore + 'static>(server: &ModbusServer<S>) -> Duration {
    let begin = Instant::now();
    while server.metrics().active_connections > 0 {
        assert!(begin.elapsed() < LIMIT, "the connection does not end");
        settle().await;
    }
    begin.elapsed()
}

/// The timer works in whole milliseconds and may round up, and so may the test.
fn assert_took(took: Duration, expected: Duration) {
    let latest = expected + Duration::from_millis(2);
    assert!(
        (expected..=latest).contains(&took),
        "{took:?} and not {expected:?}"
    );
}

/// The client keeps its side open, so the server waits for more requests until its limit. The
/// client does not have to wait that long.
#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_answers_before_it_drops_requests() {
    let server = start(in_memory()).await;
    let mut client = connect(&server).unwrap();
    send(&mut client, 1, READ).await;
    assert_eq!(receive(&mut client).await.unwrap().0, 1);

    let begin = Instant::now();
    let (outcome, ended) = tokio::join!(server.stop(), async {
        assert_eq!(receive(&mut client).await.unwrap().0, GOODBYE);
        assert_eq!(receive(&mut client).await, None);
        begin.elapsed()
    });

    assert_eq!(ended, Duration::ZERO);
    assert_eq!(outcome, ShutdownOutcome::Drained);
    assert_took(begin.elapsed(), Duration::from_millis(10));
}

/// The first answer fills the buffer. Then the end does not fit, or the second answer, which
/// has no time limit here.
#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read_does_not_hold_up_a_stop() {
    let shutdown_timeout = ServerConfig::default().shutdown_timeout;
    for (requests, outcome, limit) in [
        (1, ShutdownOutcome::Drained, Duration::from_millis(10)),
        (2, ShutdownOutcome::Forced, shutdown_timeout),
    ] {
        let server = start(in_memory()).await;
        let mut client = connect_with_buffer(&server, ANSWER_SIZE).unwrap();
        for transaction_id in 1..=requests {
            send(&mut client, transaction_id, READ).await;
        }
        settle().await;

        let begin = Instant::now();
        assert_eq!(server.stop().await, outcome);
        assert_took(begin.elapsed(), limit);

        assert_eq!(receive(&mut client).await.unwrap().0, 1);
        assert_eq!(receive(&mut client).await, None);
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read_keeps_its_place_for_a_second() {
    let server = start(in_memory()).await;
    let mut client = connect_and_end(&server).await;

    assert_took(time_to_end(&server).await, Duration::from_secs(1));

    assert_eq!(receive(&mut client).await.unwrap().0, 1);
    assert_eq!(receive(&mut client).await, None);
}

/// A client that only reads late gets the end too.
#[tokio::test(start_paused = true)]
async fn a_client_that_has_ended_its_side_gets_the_end_when_it_reads() {
    let server = start(in_memory()).await;
    let mut client = connect_and_end(&server).await;
    tokio::time::sleep(Duration::from_millis(900)).await;

    assert_eq!(receive(&mut client).await.unwrap().0, 1);
    assert_eq!(receive(&mut client).await.unwrap().0, GOODBYE);
    assert_eq!(receive(&mut client).await, None);
    assert_took(time_to_end(&server).await, Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_stop_shortens_an_end_that_has_begun() {
    let server = start(in_memory()).await;
    let _client = connect_and_end(&server).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(server.metrics().active_connections, 1);

    let begin = Instant::now();
    assert_eq!(server.stop().await, ShutdownOutcome::Drained);
    assert_took(begin.elapsed(), Duration::from_millis(10));
}

/// Fails to send after a second, and notes whether the server ends its side after that.
struct Failing(Arc<AtomicBool>);

impl TransportSink for Failing {
    async fn send(&mut self, _: Frame) -> Result<(), TransportError> {
        tokio::time::sleep(Duration::from_secs(1)).await;
        Err(TransportError::Timeout)
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.0.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// The sink no longer works then, so to close it could only take time.
#[tokio::test(start_paused = true)]
async fn nothing_is_sent_after_an_answer_that_failed() {
    for stop in [false, true] {
        let server = start(in_memory()).await;
        let closed = Arc::new(AtomicBool::new(false));
        let (client, device) = tokio::io::duplex(1024);
        let mut client = Framed::new(client, MbapCodec);
        let (_, stream) = Framed::new(device, MbapCodec).split::<Frame>();
        server
            .serve_connection(Failing(Arc::clone(&closed)), Stream(stream))
            .unwrap();
        send(&mut client, 1, READ).await;
        settle().await;

        if stop {
            assert_eq!(server.stop().await, ShutdownOutcome::Drained);
        } else {
            assert_took(time_to_end(&server).await, Duration::from_millis(999));
        }
        assert!(!closed.load(Ordering::SeqCst), "stop: {stop}");
    }
}

/// The runtime looks at the main future of the test after every step of a task. So it sees
/// it if a disconnect returns before the last task has ended.
#[test]
fn a_disconnect_returns_after_the_last_task_has_ended() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .event_interval(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let reading = Arc::new(AtomicBool::new(false));
        let server = start(Stuck {
            inner: in_memory(),
            reading: Arc::clone(&reading),
        })
        .await;
        let mut stuck = connect(&server).unwrap();
        let _idle = connect(&server).unwrap();
        send(&mut stuck, 1, &[0x04, 0, 0, 0, 1]).await;
        while !reading.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }

        server.disconnect_for(DOWN).await;

        assert!(!reading.load(Ordering::SeqCst));
        assert_eq!(server.metrics().active_requests, 0);
        assert_eq!(server.metrics().active_connections, 0);
    });
}

/// The connection that no task serves yet must not wait for the requests of the others.
#[tokio::test(start_paused = true)]
async fn a_stop_ends_a_connection_that_waits_to_be_served_at_once() {
    let reading = Arc::new(AtomicBool::new(false));
    let server = start(Stuck {
        inner: in_memory(),
        reading: Arc::clone(&reading),
    })
    .await;
    let mut stuck = connect(&server).unwrap();
    send(&mut stuck, 1, &[0x04, 0, 0, 0, 1]).await;
    while !reading.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }

    let begin = Instant::now();
    let mut unserved = connect(&server).unwrap();
    let (outcome, ended) = tokio::join!(server.stop(), async {
        assert_eq!(receive(&mut unserved).await, None);
        begin.elapsed()
    });

    assert_eq!(ended, Duration::ZERO);
    assert_eq!(outcome, ShutdownOutcome::Forced);
    assert!(begin.elapsed() >= ServerConfig::default().shutdown_timeout);
}

/// The stop comes before the supervisor has seen the disconnect.
#[tokio::test(start_paused = true)]
async fn a_disconnect_counts_if_a_stop_comes_right_after_it() {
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

    let begin = Instant::now();
    let disconnect = async {
        server.disconnect_for(DOWN).await;
        assert!(!reading.load(Ordering::SeqCst), "a request still runs");
    };
    let ((), outcome) = tokio::join!(disconnect, server.stop());

    assert_eq!(outcome, ShutdownOutcome::Drained);
    assert_eq!(begin.elapsed(), Duration::ZERO);
    assert_eq!(receive(&mut client).await, None);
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

/// The two calls overlap in another way each time, so a fault shows only in some rounds. No
/// test can hold them at the place that matters, which is inside Tokio.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disconnect_during_a_stop_returns() {
    for round in 0..3_000 {
        let server = Arc::new(start(in_memory()).await);
        let both = Arc::new(tokio::sync::Barrier::new(2));
        let disconnect = tokio::spawn({
            let (server, both) = (Arc::clone(&server), Arc::clone(&both));
            async move {
                both.wait().await;
                for _ in 0..round % 60 {
                    std::hint::spin_loop();
                }
                server.disconnect_for(Duration::ZERO).await;
            }
        });
        let stop = tokio::spawn(async move {
            both.wait().await;
            server.stop().await
        });
        assert_eq!(stop.await.unwrap(), ShutdownOutcome::Drained);
        tokio::time::timeout(LIMIT, disconnect)
            .await
            .unwrap_or_else(|_| panic!("round {round}: the disconnect waits for ever"))
            .unwrap();
    }
}

/// Half of a connection that gives the server another connection when it is dropped, as an
/// application does that replaces the connections that end.
struct Replaced {
    server: Weak<ModbusServer<InMemoryStore>>,
    dropped: mpsc::Sender<Option<ConnectionRefused>>,
}

impl TransportSink for Replaced {
    async fn send(&mut self, _: Frame) -> Result<(), TransportError> {
        Ok(())
    }
}

impl Drop for Replaced {
    fn drop(&mut self) {
        let server = self.server.upgrade().unwrap();
        self.dropped.send(connect(&server).err()).unwrap();
    }
}

/// A refused connection is dropped, and that runs code of the application. It can call the
/// server again.
#[test]
fn a_refused_connection_may_call_the_server_when_it_is_dropped() {
    for (down, reason) in [
        (false, ConnectionRefused::LimitReached),
        (true, ConnectionRefused::NotAccepting),
    ] {
        // On a thread of its own, because a deadlock would hold up the whole runtime.
        let (dropped, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let server = Arc::new(start(in_memory()).await);
                let _connections = [connect(&server).unwrap(), connect(&server).unwrap()];
                if down {
                    server.disconnect_for(DOWN).await;
                }
                let sink = Replaced {
                    server: Arc::downgrade(&server),
                    dropped: dropped.clone(),
                };
                let (_, stream) = Framed::new(tokio::io::duplex(1).0, MbapCodec).split::<Frame>();
                let refused = server.serve_connection(sink, Stream(stream));
                dropped.send(refused.err()).unwrap();
            });
        });
        for call in ["the drop", "the call itself"] {
            let refused = seen.recv_timeout(LIMIT);
            assert_eq!(refused, Ok(Some(reason)), "{call}, down: {down}");
        }
    }
}

/// While the process has no file descriptor left, the server waits longer and longer before
/// it accepts again. That may not hold up anything else.
///
/// The test starts itself again with a low limit on descriptors, because it has to use them
/// all up.
#[cfg(unix)]
#[test]
fn a_pause_after_a_failed_accept_holds_up_nothing_else() {
    const NAME: &str = "a_pause_after_a_failed_accept_holds_up_nothing_else";
    const CHILD: &str = "RUSTY_MODBUS_TEST_FEW_DESCRIPTORS";

    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new("sh")
            .args(["-c", r#"ulimit -n 64 && exec "$0" "$@""#])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text =
            String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
        return;
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = start(in_memory()).await;
        let mut old = connect(&server).unwrap();
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        let mut files = Vec::new();
        while let Ok(file) = std::fs::File::open("/dev/null") {
            files.push(file);
        }
        let _waiting = socket.connect(server.local_addr()).await.unwrap();

        // The clock stands still while this loop runs, so the pause is not over after it.
        let begin = Instant::now();
        while server.metrics().accept_errors == 0 {
            tokio::task::yield_now().await;
        }
        let mut new = connect(&server).unwrap();
        for client in [&mut old, &mut new] {
            send(client, 1, READ).await;
            assert_eq!(receive(client).await.unwrap().0, 1);
        }
        server.disconnect_for(Duration::ZERO).await;
        assert_eq!(receive(&mut old).await, None);
        assert_eq!(receive(&mut new).await, None);
        assert_eq!(server.metrics().accept_errors, 1);
        assert_eq!(begin.elapsed(), Duration::ZERO);

        // The server goes on to accept when the pause is over. macOS has dropped the first
        // connection by then.
        drop(files);
        let _next = TcpStream::connect(server.local_addr()).await.unwrap();
        while server.metrics().accepted_connections == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(server.metrics().accept_errors, 1);
        assert!(begin.elapsed() >= Duration::from_millis(10));
        assert_eq!(server.stop().await, ShutdownOutcome::Drained);
    });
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
            // The length of the answer is the address of this read.
            [0x04, high, low, ..] => {
                let mut reply = serve(&self.0, pdu, destination, identification, answer).await?;
                reply.len = u16::from_be_bytes([*high, *low]).into();
                Some(reply)
            }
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

#[tokio::test(start_paused = true)]
async fn an_answer_with_a_length_that_does_not_fit_becomes_04() {
    let server = start(WholeRequests(in_memory())).await;
    let mut client = connect(&server).unwrap();

    for (transaction_id, pdu, expected) in [
        (1, &[0x04, 0, 0, 0, 1], 0),
        (2, &[0x04, 0, 1, 0, 1], 1),
        (3, &[0x04, 0, 253, 0, 1], 253),
        (4, &[0x04, 0, 254, 0, 1], 0),
        (5, &[0x04, 0xFF, 0xFF, 0, 1], 0),
    ] {
        send(&mut client, transaction_id, pdu).await;
        let (answered, answer) = receive(&mut client).await.expect("the connection ended");
        assert_eq!(answered, transaction_id);
        if expected == 0 {
            assert_eq!(answer[..], [0x84, 0x04], "{pdu:?}");
        } else {
            assert_eq!((answer.len(), answer[0]), (expected, 0x04), "{pdu:?}");
        }
    }
}
