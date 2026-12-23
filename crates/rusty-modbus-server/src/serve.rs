//! One request, from its PDU to its answer.

use rusty_modbus_core::server::{Destination, DeviceIdentification, Reply, accept};
use rusty_modbus_types::MAX_PDU_SIZE;

use crate::store::AsyncStore;

/// Runs one request, and writes the answer to the start of `answer`.
///
/// This is [`rusty_modbus_core::server::serve`] for a store that the caller has to wait for.
/// [`AsyncStore::respond`] does this unless a store has its own way. A host with a transport
/// of its own calls that method, so that it also works with such a store.
///
/// `pdu` starts with the function code. `None` means that nothing is to be sent. Without an
/// `identification`, 0x2B type 0x0E is answered with 01.
///
/// The type of `identification` is the one of the core, which borrows its texts. `into` makes
/// it from a reference to [`DeviceIdentification`](crate::DeviceIdentification) of this crate:
///
/// ```
/// use rusty_modbus_server::{
///     Destination, DeviceIdentification, InMemoryStore, StoreConfig, serve,
/// };
/// use rusty_modbus_types::MAX_PDU_SIZE;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let store = InMemoryStore::new(StoreConfig::default());
/// let texts = DeviceIdentification::default();
/// let identification = (&texts).into();
///
/// let request = [0x2B, 0x0E, 0x04, 0x00];
/// let mut answer = [0; MAX_PDU_SIZE];
/// let reply = serve(
///     &store,
///     &request,
///     Destination::Unit(1),
///     Some(&identification),
///     &mut answer,
/// )
/// .await
/// .expect("only a broadcast has no answer here");
/// assert!(answer[..reply.len].ends_with(texts.vendor_name.as_bytes()));
/// # }
/// ```
pub async fn serve<S: AsyncStore + ?Sized>(
    store: &S,
    pdu: &[u8],
    destination: Destination,
    identification: Option<&DeviceIdentification<'_>>,
    answer: &mut [u8; MAX_PDU_SIZE],
) -> Option<Reply> {
    let mut request = match accept(pdu, destination, answer) {
        Ok(request) => request,
        Err(reply) => return reply,
    };
    while let Some(access) = request.next_access() {
        let result = store.run(access).await;
        request.complete(result);
    }
    request.answer(identification)
}
