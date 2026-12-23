//! The device's end of a connection in memory.

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rusty_modbus_frame::{Frame, MbapCodec};
use rusty_modbus_tcp::{TransportError, TransportSink, TransportStream};
use tokio::io::DuplexStream;
use tokio_util::codec::Framed;

type InMemory = Framed<DuplexStream, MbapCodec>;

pub(crate) struct MemorySink(SplitSink<InMemory, Frame>);
pub(crate) struct MemoryStream(SplitStream<InMemory>);

pub(crate) fn halves(end: DuplexStream) -> (MemorySink, MemoryStream) {
    let (sink, stream) = Framed::new(end, MbapCodec).split();
    (MemorySink(sink), MemoryStream(stream))
}

impl TransportSink for MemorySink {
    async fn send(&mut self, frame: Frame) -> Result<(), TransportError> {
        Ok(self.0.send(frame).await?)
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        Ok(self.0.close().await?)
    }
}

impl TransportStream for MemoryStream {
    async fn recv(&mut self) -> Result<Frame, TransportError> {
        Ok(self.0.next().await.ok_or(TransportError::Disconnected)??)
    }
}
