//! Clients for the simulator tests. All of them connect in memory, for the paused clock.

// Each test file uses a part of this.
#![allow(dead_code)]

use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient, RetryConfig};
use rusty_modbus_frame::frame::FrameHeader;
use rusty_modbus_frame::{Frame, MbapCodec};
use rusty_modbus_sim::ModbusSimulator;
use rusty_modbus_tcp::{TransportError, TransportSink, TransportStream};
use rusty_modbus_types::{ExceptionCode, MbapHeader, UnitId};
use tokio::io::DuplexStream;
use tokio::time::{Instant, timeout};
use tokio_util::codec::Framed;

/// The time limit of the clients.
pub const LIMIT: Duration = Duration::from_secs(10);
/// Longer than anything that a test starts. The paused clock makes it free.
pub const LONG: Duration = Duration::from_secs(3600);

pub const ONE: UnitId = UnitId(1);
pub const TWO: UnitId = UnitId(2);

pub const fn ms(time: u64) -> Duration {
    Duration::from_millis(time)
}

type InMemory = Framed<DuplexStream, MbapCodec>;

pub struct Sink(SplitSink<InMemory, Frame>);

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

pub type Client = ModbusClient<Sink>;

/// A client that tries each request once.
pub fn client(simulator: &ModbusSimulator) -> Client {
    let end = simulator.connect_in_memory().unwrap();
    let (sink, stream) = Framed::new(end, MbapCodec).split();
    ModbusClient::from_transport(Sink(sink), Stream(stream), client_config())
}

pub fn client_config() -> ClientConfig {
    ClientConfig {
        timeout: LIMIT,
        retry: RetryConfig {
            max_retries: 0,
            ..RetryConfig::default()
        },
        ..ClientConfig::default()
    }
}

/// Whether a request ran into the time limit of the client.
pub fn timed_out<T: std::fmt::Debug>(result: Result<T, ClientError>) -> bool {
    match result {
        Err(ClientError::Timeout) => true,
        Err(ClientError::RetriesExhausted { last_error, .. }) => {
            matches!(*last_error, ClientError::Timeout)
        }
        other => panic!("expected no answer, and got {other:?}"),
    }
}

/// The exception that a request got.
pub fn exception<T: std::fmt::Debug>(result: Result<T, ClientError>) -> ExceptionCode {
    match result {
        Err(ClientError::Exception(answer)) => answer.exception_code,
        Err(ClientError::RetriesExhausted { last_error, .. }) => exception::<T>(Err(*last_error)),
        other => panic!("expected an exception, and got {other:?}"),
    }
}

/// How long something took, and its result.
pub async fn timed<T>(future: impl Future<Output = T>) -> (Duration, T) {
    let start = Instant::now();
    let result = future.await;
    (start.elapsed(), result)
}

/// A connection for requests that a client does not send, and to see each answer.
pub struct Wire(InMemory);

impl Wire {
    pub fn new(simulator: &ModbusSimulator) -> Self {
        let end = simulator.connect_in_memory().unwrap();
        Self(Framed::new(end, MbapCodec))
    }

    pub async fn send(&mut self, transaction_id: u16, unit: UnitId, pdu: &[u8]) {
        let length = u16::try_from(pdu.len()).unwrap();
        let request = Frame {
            header: FrameHeader::Mbap(MbapHeader::new(transaction_id, unit.0, length)),
            pdu: pdu.to_vec().into(),
        };
        self.0.send(request).await.unwrap();
    }

    /// The transaction id and the PDU of the next answer. `None` means that there is none
    /// for an hour.
    pub async fn receive(&mut self) -> Option<(u16, Vec<u8>)> {
        let answer = timeout(LONG, self.0.next()).await.ok()?;
        let answer = answer.expect("the connection has ended").unwrap();
        let FrameHeader::Mbap(header) = answer.header else {
            panic!("an answer without an MBAP header");
        };
        Some((header.transaction_id.get(), answer.pdu.to_vec()))
    }

    /// Sends a request, and returns the PDU of its answer.
    pub async fn ask(&mut self, unit: UnitId, pdu: &[u8]) -> Option<Vec<u8>> {
        self.send(1, unit, pdu).await;
        self.receive().await.map(|(_, pdu)| pdu)
    }

    /// Whether the simulator has closed the connection, without another answer.
    pub async fn has_ended(&mut self) -> bool {
        match timeout(LONG, self.0.next()).await {
            Err(_) => false,
            Ok(None | Some(Err(_))) => true,
            Ok(Some(Ok(answer))) => panic!("an answer: {:?}", answer.pdu),
        }
    }
}
