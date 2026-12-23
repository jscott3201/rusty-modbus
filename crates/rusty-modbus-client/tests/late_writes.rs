//! A write must not leave this machine after its connection was closed.
//!
//! The operating system goes on sending what it has taken, also after a close. A connection with
//! a write that nobody has answered is therefore reset, and all others end in order. The peer
//! can tell the two apart.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use rusty_modbus_client::{
    ClientConfig, ClientError, ModbusClient, Repeat, RequestOptions, RetryConfig,
};
use rusty_modbus_tcp::OverTcp;
use rusty_modbus_types::UnitId;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const UNIT: UnitId = UnitId(1);
const READ: &[u8] = &[3, 0, 0, 0, 1];
const READ_ANSWER: &[u8] = &[3, 2, 0, 9];
const WRITE: &[u8] = &[6, 0, 0, 0, 5];
const CUSTOM: &[u8] = &[0x41, 1];

/// How a connection ended for the peer.
#[derive(Debug, PartialEq, Eq)]
enum End {
    InOrder,
    Reset,
}

struct Device(TcpStream);

impl Device {
    /// Takes a request, and returns its transaction number and its PDU.
    async fn take(&mut self) -> (u16, Vec<u8>) {
        let mut header = [0; 7];
        self.0.read_exact(&mut header).await.unwrap();
        let length = u16::from_be_bytes([header[4], header[5]]);
        let mut pdu = vec![0; usize::from(length) - 1];
        self.0.read_exact(&mut pdu).await.unwrap();
        (u16::from_be_bytes([header[0], header[1]]), pdu)
    }

    async fn answer(&mut self, number: u16, pdu: &[u8]) {
        let [high, low] = number.to_be_bytes();
        let length = u8::try_from(pdu.len() + 1).unwrap();
        let frame = [&[high, low, 0, 0, 0, length, UNIT.0], pdu].concat();
        self.0.write_all(&frame).await.unwrap();
    }

    async fn end(mut self) -> End {
        let mut rest = Vec::new();
        match self.0.read_to_end(&mut rest).await {
            Ok(_) => End::InOrder,
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => End::Reset,
            Err(error) => panic!("{error}"),
        }
    }
}

async fn sockets() -> (TcpStream, Device) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap());
    let (client, device) = tokio::join!(client, listener.accept());
    (client.unwrap(), Device(device.unwrap().0))
}

/// Connects a client that sends nothing again.
async fn connect() -> (ModbusClient, Device) {
    let (stream, device) = sockets().await;
    let retry = RetryConfig {
        max_retries: 0,
        ..RetryConfig::default()
    };
    let config = ClientConfig {
        retry,
        ..ClientConfig::default()
    };
    let client = ModbusClient::from_stream(stream, config);
    (client, device)
}

/// Sends a request in a task of its own, which goes on without its answer.
fn ask(client: &ModbusClient, pdu: &'static [u8]) -> JoinHandle<Result<(), ClientError>> {
    let client = client.clone();
    tokio::spawn(async move { client.request(UNIT, pdu).await.map(drop) })
}

/// Reads, and gets an answer.
async fn read(client: &ModbusClient, device: &mut Device) {
    let read = ask(client, READ);
    let (number, _) = device.take().await;
    device.answer(number, READ_ANSWER).await;
    read.await.unwrap().unwrap();
}

/// Sends a request that gets no answer in time.
async fn time_out(client: &ModbusClient, device: &mut Device, pdu: &'static [u8]) {
    let hasty = client.with(RequestOptions::new().timeout(Duration::from_millis(5)));
    let result = hasty.request(UNIT, pdu).await;
    assert!(matches!(result, Err(ClientError::Timeout)), "{result:?}");
    device.take().await;
}

#[tokio::test]
async fn a_close_is_a_reset_only_while_a_write_has_no_answer() {
    type Case = (&'static [u8], Option<&'static [u8]>, End);
    let cases: [Case; 7] = [
        (WRITE, None, End::Reset),
        (WRITE, Some(WRITE), End::InOrder),
        // The device refuses the write.
        (WRITE, Some(&[0x86, 2]), End::InOrder),
        (READ, None, End::InOrder),
        (READ, Some(READ_ANSWER), End::InOrder),
        // Nobody knows what this one does.
        (CUSTOM, None, End::Reset),
        (CUSTOM, Some(&[0x41]), End::InOrder),
    ];
    for (pdu, answer, end) in cases {
        let (client, mut device) = connect().await;
        let request = ask(&client, pdu);
        let (number, _) = device.take().await;
        if let Some(answer) = answer {
            device.answer(number, answer).await;
            let _ = request.await.unwrap();
        }
        client.abort();
        assert_eq!(device.end().await, end, "{pdu:?} {answer:?}");
    }
}

#[tokio::test]
async fn the_caller_can_say_what_a_request_does() {
    for (pdu, repeat, end) in [
        (CUSTOM, Repeat::AsRead, End::InOrder),
        (READ, Repeat::Never, End::Reset),
    ] {
        let (client, mut device) = connect().await;
        ask(&client.with(RequestOptions::new().repeat(repeat)), pdu);
        device.take().await;
        client.abort();
        assert_eq!(device.end().await, end, "{pdu:?}");
    }
}

#[tokio::test]
async fn a_write_that_failed_counts_until_a_later_request_is_answered() {
    for is_answered in [false, true] {
        let (client, mut device) = connect().await;
        read(&client, &mut device).await;
        time_out(&client, &mut device, WRITE).await;
        if is_answered {
            read(&client, &mut device).await;
        } else {
            time_out(&client, &mut device, READ).await;
        }
        client.abort();
        let end = if is_answered {
            End::InOrder
        } else {
            End::Reset
        };
        assert_eq!(device.end().await, end);
    }
}

#[tokio::test]
async fn the_answer_to_an_earlier_request_says_nothing_about_a_write() {
    let (client, mut device) = connect().await;
    let read = ask(&client, READ);
    let (number, _) = device.take().await;
    ask(&client, WRITE);
    device.take().await;
    device.answer(number, READ_ANSWER).await;
    read.await.unwrap().unwrap();
    client.abort();
    assert_eq!(device.end().await, End::Reset);
}

#[tokio::test]
async fn a_write_whose_caller_has_left_counts_too() {
    let (client, mut device) = connect().await;
    let write = ask(&client, WRITE);
    device.take().await;
    write.abort();
    assert!(write.await.unwrap_err().is_cancelled());
    drop(client);
    assert_eq!(device.end().await, End::Reset);
}

#[tokio::test]
async fn a_broadcast_is_delivered_after_the_end_of_the_client() {
    for has_failed_write in [false, true] {
        let (client, mut device) = connect().await;
        if has_failed_write {
            time_out(&client, &mut device, WRITE).await;
        }
        client.write_single_register(UnitId(0), 0, 5).await.unwrap();
        client.shutdown().await;
        assert_eq!(device.take().await.1, WRITE);
        // A broadcast has no answer, so it proves nothing about the write before it.
        let end = if has_failed_write {
            End::Reset
        } else {
            End::InOrder
        };
        assert_eq!(device.end().await, end);
    }
}

#[tokio::test]
async fn a_connection_that_is_taken_out_ends_in_order() {
    let (client, mut device) = connect().await;
    let write = ask(&client, WRITE);
    let (number, _) = device.take().await;
    device.answer(number, WRITE).await;
    write.await.unwrap().unwrap();
    client.write_single_register(UnitId(0), 0, 5).await.unwrap();
    let stream: TcpStream = client.shutdown_and_take().await.unwrap();
    assert_eq!(stream.linger().unwrap(), None);
}

#[tokio::test]
async fn a_write_on_rtu_over_tcp_counts_too() {
    for (pdu, end) in [(WRITE, End::Reset), (READ, End::InOrder)] {
        let (stream, mut device) = sockets().await;
        let client = ModbusClient::from_rtu_stream(stream, ClientConfig::default());
        ask(&client, pdu);
        device.0.read_exact(&mut [0; 8]).await.unwrap();
        client.abort();
        assert_eq!(device.end().await, end, "{pdu:?}");
    }
}

/// A stream on top of TCP that changes nothing. When it is asked to send a write, the socket
/// must already have been told what to do at a close, because the process can die at any time.
struct Layer(TcpStream);

impl AsyncRead for Layer {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, output)
    }
}

impl AsyncWrite for Layer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let is_write = bytes.ends_with(WRITE);
        let linger = is_write.then_some(Duration::ZERO);
        if self.0.linger().unwrap() != linger {
            // The device then sees the end of the connection in place of the request.
            return Poll::Ready(Err(io::Error::other("the socket is not prepared")));
        }
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl OverTcp for Layer {
    fn socket(&self) -> &TcpStream {
        &self.0
    }
}

#[tokio::test]
async fn a_stream_on_top_of_tcp_is_reset_too() {
    for (pdu, end) in [(WRITE, End::Reset), (READ, End::InOrder)] {
        let (stream, mut device) = sockets().await;
        let stream: Box<dyn OverTcp> = Box::new(Layer(stream));
        let client = ModbusClient::from_stream(stream, ClientConfig::default());
        ask(&client, pdu);
        device.take().await;
        client.abort();
        assert_eq!(device.end().await, end, "{pdu:?}");
    }
}

/// The device stops reading, and goes on after the client has given up.
#[tokio::test]
async fn a_write_that_waits_in_the_system_does_not_leave_after_the_close() {
    const WRITES: u16 = 128;

    let listener = TcpSocket::new_v4().unwrap();
    listener.set_recv_buffer_size(4 << 10).unwrap();
    listener.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = listener.listen(1).unwrap();
    let client = TcpSocket::new_v4().unwrap();
    client.set_send_buffer_size(256 << 10).unwrap();
    let client = client.connect(listener.local_addr().unwrap());
    let (client, device) = tokio::join!(client, listener.accept());
    let client = ModbusClient::from_stream(client.unwrap(), ClientConfig::default());
    let mut device = device.unwrap().0;

    // About 32 KiB. The device holds what fits into its buffer, and the rest has to wait.
    let hasty = client.with(RequestOptions::new().timeout(Duration::from_millis(1)));
    for number in 1..=WRITES {
        let result = hasty
            .write_multiple_registers(UNIT, 0, &[number; 120])
            .await;
        assert!(matches!(result, Err(ClientError::Timeout)), "{result:?}");
    }
    let mut held = vec![0; 64 << 10];
    let held = device.peek(&mut held).await.unwrap();
    client.abort();

    // With its buffer full, the device can miss the reset. So this does not wait for the end.
    let mut received = Vec::new();
    let silence = Duration::from_millis(500);
    while let Ok(Ok(1..)) = timeout(silence, device.read_buf(&mut received)).await {}
    assert_eq!(received.len(), held, "something came after the close");
}
