//! RTU-over-TCP loopback setup for benchmarks.

use std::net::SocketAddr;
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use rusty_modbus_frame::frame::{Frame, FrameHeader};
use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
use rusty_modbus_rtu::{RtuOverTcpTransport, RtuTcpRecvStream, RtuTcpSink};
use rusty_modbus_server::{AsyncStore, Destination};
use rusty_modbus_tcp::TcpConfig;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::codec::Framed;

use crate::helpers::respond;

/// Start an RTU-over-TCP server that runs requests on the server core.
/// Returns join handle + bound address.
pub async fn make_rtu_tcp_server<S: AsyncStore + 'static>(
    store: Arc<S>,
) -> (JoinHandle<()>, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        while let Ok((tcp_stream, _)) = listener.accept().await {
            let conn_store = Arc::clone(&store);
            tokio::spawn(async move {
                let codec = RtuOverTcpCodec::new(RtuOverTcpDirection::Request);
                let framed = Framed::new(tcp_stream, codec);
                let (mut sink, mut stream) = framed.split();

                while let Some(Ok(frame)) = stream.next().await {
                    let unit_id = frame.unit_id();
                    let destination = match unit_id {
                        0 => Destination::Broadcast,
                        _ => Destination::Unit(unit_id),
                    };
                    let answer = respond(conn_store.as_ref(), &frame.pdu, destination).await;
                    if let Some(pdu) = answer {
                        let resp = Frame {
                            header: FrameHeader::Rtu { unit_id },
                            pdu,
                        };
                        if sink.send(resp).await.is_err() {
                            break;
                        }
                    }
                }
            });
        }
    });

    (handle, addr)
}

/// Connect an RTU-over-TCP client, returning raw split halves.
pub async fn make_rtu_tcp_client(addr: SocketAddr) -> (RtuTcpSink, RtuTcpRecvStream) {
    RtuOverTcpTransport::connect(addr, TcpConfig::default())
        .await
        .unwrap()
}
