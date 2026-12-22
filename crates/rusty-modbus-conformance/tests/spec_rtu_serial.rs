//! Spec: a client on a hosted serial port.
//!
//! An operating system delivers bytes in groups, so an answer can arrive in pieces.
//! The client finds its end by the expected length. A bad frame fails its request
//! and nothing else.

use std::future::Future;
use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient};
use rusty_modbus_core::crc::crc16;
use rusty_modbus_frame::FrameError;
use rusty_modbus_rtu::{RtuConfig, RtuSerialFormat, SerialTransport};
use rusty_modbus_tcp::{TransportError, TransportSink, TransportStream};
use rusty_modbus_types::UnitId;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::time::{Instant, sleep};

const TIMEOUT: Duration = Duration::from_secs(1);

fn config() -> RtuConfig {
    // Linux refuses parity on a pseudo-terminal.
    RtuConfig::new(19_200, RtuSerialFormat::EightNoneTwo, TIMEOUT).unwrap()
}

fn frame(unit_id: u8, pdu: &[u8]) -> Vec<u8> {
    let mut frame = [&[unit_id], pdu].concat();
    let crc = crc16(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());
    frame
}

/// The answer to a read of one register.
fn answer(unit_id: u8, value: u8) -> Vec<u8> {
    frame(unit_id, &[0x03, 2, 0, value])
}

fn client<S, R>((sink, stream): (S, R)) -> ModbusClient<S>
where
    S: TransportSink + 'static,
    R: TransportStream + 'static,
{
    let mut config = ClientConfig {
        timeout: TIMEOUT,
        ..ClientConfig::default()
    };
    config.retry.max_retries = 0;
    ModbusClient::from_rtu_transport(sink, stream, config)
}

/// Runs `answer` for each request of eight bytes on `line`, with its number from 1 on.
fn spawn_device<L, F>(mut line: L, mut answer: impl FnMut(L, u8) -> F + Send + 'static)
where
    L: AsyncReadExt + Unpin + Send + 'static,
    F: Future<Output = L> + Send,
{
    tokio::spawn(async move {
        let mut request = [0; 8];
        for number in 1.. {
            if line.read_exact(&mut request).await.is_err() {
                return;
            }
            line = answer(line, number).await;
        }
    });
}

async fn read<S: TransportSink>(client: &ModbusClient<S>) -> Result<Vec<u16>, ClientError> {
    client.read_holding_registers(UnitId(1), 0, 1).await
}

/// On a real port: the operating system's buffers and wake-ups are in the path.
///
/// Sending waits until the bytes have left the port. On macOS that is when the other end
/// has read them, so the device needs a thread of its own.
#[cfg(unix)]
mod pseudo_terminal {
    use rusty_modbus_rtu::SerialSink;
    use tokio_serial::SerialStream;

    use super::*;

    struct Port {
        client: ModbusClient<SerialSink>,
        /// The line hangs up when the last user of the port closes it.
        #[cfg(target_os = "linux")]
        _open: SerialStream,
    }

    /// Opens one end of a pseudo-terminal as the client's port. `answer` gets the other
    /// end.
    #[cfg(target_os = "linux")]
    fn port<F>(answer: impl FnMut(SerialStream, u8) -> F + Send + 'static) -> Port
    where
        F: Future<Output = SerialStream> + Send,
    {
        use tokio_serial::SerialPort;

        let (line, port) = SerialStream::pair().unwrap();
        let path = port.name().unwrap();
        spawn_device(line, answer);
        Port {
            client: client(SerialTransport::open(&path, &config()).unwrap()),
            _open: port,
        }
    }

    /// The same without `SerialTransport::open`: macOS sets no baud rate on a
    /// pseudo-terminal.
    #[cfg(not(target_os = "linux"))]
    fn port<F>(answer: impl FnMut(SerialStream, u8) -> F + Send + 'static) -> Port
    where
        F: Future<Output = SerialStream> + Send,
    {
        let (line, port) = SerialStream::pair().unwrap();
        spawn_device(line, answer);
        Port {
            client: client(SerialTransport::from_stream(port, &config())),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_in_two_pieces_is_one_answer() {
        let port = port(|mut line, number| async move {
            let answer = answer(1, number);
            line.write_all(&answer[..5]).await.unwrap();
            sleep(Duration::from_millis(20)).await;
            line.write_all(&answer[5..]).await.unwrap();
            line
        });

        for number in 1..=3 {
            assert_eq!(read(&port.client).await.unwrap(), [number]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wrong_crc_fails_only_its_request() {
        let port = port(|mut line, number| async move {
            let mut answer = answer(1, number);
            if number == 1 {
                answer[6] ^= 0xFF;
            }
            line.write_all(&answer).await.unwrap();
            line
        });

        let error = read(&port.client).await.unwrap_err();
        assert!(port.client.is_connected(), "after {error}");
        for number in 2..=3 {
            assert_eq!(read(&port.client).await.unwrap(), [number]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_from_no_valid_unit_is_dropped() {
        for other in [0, 248] {
            let port = port(move |mut line, number| async move {
                line.write_all(&answer(other, 99)).await.unwrap();
                sleep(Duration::from_millis(20)).await;
                line.write_all(&answer(1, number)).await.unwrap();
                line
            });

            for number in 1..=3 {
                let value = read(&port.client).await.unwrap();
                assert_eq!(value, [number], "after unit {other}");
            }
        }
    }
}

fn pipe<F>(
    answer: impl FnMut(DuplexStream, u8) -> F + Send + 'static,
) -> ModbusClient<impl TransportSink>
where
    F: Future<Output = DuplexStream> + Send,
{
    let (line, port) = duplex(1024);
    spawn_device(line, answer);
    client(SerialTransport::from_stream(port, &config()))
}

#[tokio::test(start_paused = true)]
async fn pieces_and_delays_do_not_change_the_answer() {
    let client = pipe(|mut line, number| async move {
        for byte in answer(1, number) {
            sleep(TIMEOUT / 10).await;
            line.write_all(&[byte]).await.unwrap();
        }
        line
    });

    for number in 1..=3 {
        assert_eq!(read(&client).await.unwrap(), [number]);
    }
}

#[tokio::test(start_paused = true)]
async fn each_kind_of_bad_frame_fails_only_its_request() {
    let mut wrong_crc = answer(1, 99);
    wrong_crc[6] ^= 1;
    let no_length = frame(1, &[0x41, 1, 2]);
    let too_long = vec![1, 0x14, 252];
    for bad in [wrong_crc, no_length, too_long] {
        let sent = bad.clone();
        let client = pipe(move |mut line, number| {
            // What follows the bad frame looks like an answer.
            let bytes = match number {
                1 => [sent.clone(), answer(1, 98)].concat(),
                _ => answer(1, number),
            };
            async move {
                line.write_all(&bytes).await.unwrap();
                line
            }
        });

        let error = read(&client).await.unwrap_err();
        let ClientError::Transport(TransportError::FrameDropped(fault)) = error else {
            panic!("{error:?} after {bad:02X?}");
        };
        match bad[1] {
            0x03 => assert!(matches!(fault, FrameError::CrcMismatch { .. })),
            0x41 => assert!(matches!(
                fault,
                FrameError::IndeterminateRtuFrameLength { .. }
            )),
            _ => assert!(matches!(fault, FrameError::InvalidRtuFrameLength { .. })),
        }
        assert!(client.is_connected());
        for number in 2..=3 {
            assert_eq!(read(&client).await.unwrap(), [number]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn bytes_left_on_the_line_are_not_the_next_answer() {
    let client = pipe(|mut line, number| async move {
        line.write_all(&answer(1, number)).await.unwrap();
        line.write_all(&answer(1, 99)).await.unwrap();
        line
    });

    for number in 1..=3 {
        assert_eq!(read(&client).await.unwrap(), [number]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_whose_device_is_silent_works_when_it_answers_again() {
    let client = pipe(|mut line, number| async move {
        if number != 1 {
            line.write_all(&answer(1, number)).await.unwrap();
        }
        line
    });

    let error = read(&client).await.unwrap_err();
    let ClientError::RetriesExhausted { last_error, .. } = error else {
        panic!("{error:?}");
    };
    assert!(matches!(*last_error, ClientError::Timeout));
    for number in 2..=3 {
        assert_eq!(read(&client).await.unwrap(), [number]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_waits_until_the_line_was_silent_for_t3_5() {
    let delay = TIMEOUT / 10;
    let client = pipe(move |mut line, number| async move {
        sleep(delay).await;
        line.write_all(&answer(1, number)).await.unwrap();
        line
    });

    let t3_5 = config().resolve().t3_5();
    for silence in [Duration::ZERO, t3_5, t3_5] {
        let start = Instant::now();
        read(&client).await.unwrap();
        assert!(start.elapsed() >= silence + delay);
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_is_sent_to_a_reserved_unit() {
    let (mut line, port) = duplex(1024);
    let client = client(SerialTransport::from_stream(port, &config()));
    for unit_id in [248, 255] {
        let error = client.write_single_register(UnitId(unit_id), 0, 1).await;
        let Err(ClientError::Transport(TransportError::Io(error))) = error else {
            panic!("{error:?}");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
    assert!(client.is_connected());
    drop(client);
    let mut sent = Vec::new();
    line.read_to_end(&mut sent).await.unwrap();
    assert!(sent.is_empty());
}
