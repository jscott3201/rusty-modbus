//! One request, from its PDU to its answer.

use rusty_modbus_core::server::{Destination, DeviceIdentification, Reply, accept};
use rusty_modbus_types::MAX_PDU_SIZE;

use crate::store::AsyncStore;

/// Runs one request, and writes the answer to the start of `answer`.
///
/// This is [`rusty_modbus_core::server::serve`] for a store that the caller has to wait for.
/// [`ModbusServer`](crate::ModbusServer) uses it for each request. It is also for a host with
/// a transport of its own.
///
/// `pdu` starts with the function code. `None` means that nothing is to be sent. Without an
/// `identification`, 0x2B type 0x0E is answered with 01.
pub async fn serve<S: AsyncStore>(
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
