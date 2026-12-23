//! Runs one request without a connection.

use rusty_modbus_server::{AsyncStore, Destination, DeviceIdentification, serve};
use rusty_modbus_types::{MAX_PDU_SIZE, UnitId};

/// Returns the answer PDU. Unit 0 is a broadcast here, as on a serial line.
pub async fn process_request<S: AsyncStore>(
    pdu: &[u8],
    unit_id: UnitId,
    store: &S,
    device_id: &DeviceIdentification,
) -> Option<Vec<u8>> {
    let destination = if unit_id.is_broadcast() {
        Destination::Broadcast
    } else {
        Destination::Unit(unit_id.0)
    };
    let mut answer = [0; MAX_PDU_SIZE];
    let reply = serve(
        store,
        pdu,
        destination,
        Some(&device_id.into()),
        &mut answer,
    )
    .await?;
    Some(answer[..reply.len].to_vec())
}
