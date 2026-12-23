//! Synchronous `SyncModbusClient` — blocking wrapper for use without ``asyncio``.

use std::net::SocketAddr;

use pyo3::prelude::*;
use rusty_modbus_client::ModbusClient as RustClient;
use rusty_modbus_tls::{TlsError, TlsTransport};
use rusty_modbus_types::UnitId;
use tokio::runtime::Runtime;

use crate::config::{ClientConfig, TlsConfig};
use crate::errors;
use crate::types::DeviceIdentification;

/// Synchronous (blocking) Modbus client.
///
/// Provides the same methods as [`ModbusClient`](crate::client::ModbusClient)
/// but blocks the calling thread instead of returning awaitables. Suitable for
/// scripts, REPL sessions, and non-async applications.
#[pyclass(module = "rusty_modbus")]
pub struct SyncModbusClient {
    inner: RustClient,
    runtime: Runtime,
}

#[pymethods]
impl SyncModbusClient {
    // ── construction ────────────────────────────────────────────────

    /// Connect to a Modbus/TCP server (blocking).
    #[staticmethod]
    #[pyo3(signature = (address, config=None))]
    fn connect(py: Python<'_>, address: &str, config: Option<ClientConfig>) -> PyResult<Self> {
        let addr: SocketAddr = address
            .parse()
            .map_err(|e| errors::ConnectionError::new_err(format!("invalid address: {e}")))?;
        let cfg = config.map_or_else(rusty_modbus_client::ClientConfig::default, |c| c.to_rust());

        let runtime = Runtime::new()
            .map_err(|e| errors::ConnectionError::new_err(format!("runtime error: {e}")))?;

        let client = py
            .detach(|| runtime.block_on(RustClient::connect(addr, cfg)))
            .map_err(errors::client_error_to_pyerr)?;

        Ok(Self {
            inner: client,
            runtime,
        })
    }

    /// Connect to a Modbus/TCP Security (TLS) server (blocking).
    #[staticmethod]
    #[pyo3(signature = (address, tls, config=None))]
    fn connect_tls(
        py: Python<'_>,
        address: &str,
        tls: TlsConfig,
        config: Option<ClientConfig>,
    ) -> PyResult<Self> {
        let addr: SocketAddr = address
            .parse()
            .map_err(|e| errors::ConnectionError::new_err(format!("invalid address: {e}")))?;
        let cfg = config.map_or_else(rusty_modbus_client::ClientConfig::default, |c| c.to_rust());
        let tls_cfg = tls.to_rust();

        let runtime = Runtime::new()
            .map_err(|e| errors::ConnectionError::new_err(format!("runtime error: {e}")))?;

        // The client starts a task, so it has to be made on the runtime too.
        let connect = async {
            let stream = TlsTransport::connect_stream(addr, &tls_cfg).await?;
            Ok(RustClient::from_stream(stream, cfg))
        };
        let client = py
            .detach(|| runtime.block_on(connect))
            .map_err(|e: TlsError| errors::ConnectionError::new_err(format!("TLS error: {e}")))?;

        Ok(Self {
            inner: client,
            runtime,
        })
    }

    // ── lifecycle ───────────────────────────────────────────────────

    /// Whether the client is currently connected.
    #[getter]
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }

    /// Gracefully shut down the client.
    fn shutdown(&self, py: Python<'_>) {
        py.detach(|| self.runtime.block_on(self.inner.shutdown()));
    }

    /// Immediately cancel client work without waiting.
    fn abort(&self) {
        self.inner.abort();
    }

    /// Sync context manager — enter.
    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    /// Sync context manager — exit (calls shutdown).
    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        _exc_val: &Bound<'_, PyAny>,
        _exc_tb: &Bound<'_, PyAny>,
    ) -> bool {
        self.shutdown(py);
        false
    }

    // ── register methods ────────────────────────────────────────────

    /// Read holding registers (FC 0x03).
    #[pyo3(signature = (unit_id, address, quantity))]
    fn read_holding_registers(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        quantity: u16,
    ) -> PyResult<Vec<u16>> {
        let result = py.detach(|| {
            self.runtime.block_on(self.inner.read_holding_registers(
                UnitId(unit_id),
                address,
                quantity,
            ))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Read input registers (FC 0x04).
    #[pyo3(signature = (unit_id, address, quantity))]
    fn read_input_registers(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        quantity: u16,
    ) -> PyResult<Vec<u16>> {
        let result = py.detach(|| {
            self.runtime.block_on(self.inner.read_input_registers(
                UnitId(unit_id),
                address,
                quantity,
            ))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Write a single register (FC 0x06).
    #[pyo3(signature = (unit_id, address, value))]
    fn write_single_register(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        value: u16,
    ) -> PyResult<()> {
        let result = py.detach(|| {
            self.runtime.block_on(
                self.inner
                    .write_single_register(UnitId(unit_id), address, value),
            )
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Write multiple registers (FC 0x10).
    #[pyo3(signature = (unit_id, address, values))]
    fn write_multiple_registers(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        values: Vec<u16>,
    ) -> PyResult<()> {
        let result = py.detach(|| {
            self.runtime.block_on(self.inner.write_multiple_registers(
                UnitId(unit_id),
                address,
                &values,
            ))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Mask write register (FC 0x16).
    #[pyo3(signature = (unit_id, address, and_mask, or_mask))]
    fn mask_write_register(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        and_mask: u16,
        or_mask: u16,
    ) -> PyResult<()> {
        let result = py.detach(|| {
            self.runtime.block_on(self.inner.mask_write_register(
                UnitId(unit_id),
                address,
                and_mask,
                or_mask,
            ))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Read and write multiple registers (FC 0x17).
    #[pyo3(signature = (unit_id, read_address, read_quantity, write_address, write_values))]
    fn read_write_multiple_registers(
        &self,
        py: Python<'_>,
        unit_id: u8,
        read_address: u16,
        read_quantity: u16,
        write_address: u16,
        write_values: Vec<u16>,
    ) -> PyResult<Vec<u16>> {
        let result = py.detach(|| {
            self.runtime
                .block_on(self.inner.read_write_multiple_registers(
                    UnitId(unit_id),
                    read_address,
                    read_quantity,
                    write_address,
                    &write_values,
                ))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    // ── coil / discrete input methods ───────────────────────────────

    /// Read coils (FC 0x01).
    #[pyo3(signature = (unit_id, address, quantity))]
    fn read_coils(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        quantity: u16,
    ) -> PyResult<Vec<bool>> {
        let result = py.detach(|| {
            self.runtime
                .block_on(self.inner.read_coils(UnitId(unit_id), address, quantity))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Read discrete inputs (FC 0x02).
    #[pyo3(signature = (unit_id, address, quantity))]
    fn read_discrete_inputs(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        quantity: u16,
    ) -> PyResult<Vec<bool>> {
        let result = py.detach(|| {
            self.runtime.block_on(self.inner.read_discrete_inputs(
                UnitId(unit_id),
                address,
                quantity,
            ))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Write a single coil (FC 0x05).
    #[pyo3(signature = (unit_id, address, value))]
    fn write_single_coil(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        value: bool,
    ) -> PyResult<()> {
        let result = py.detach(|| {
            self.runtime.block_on(
                self.inner
                    .write_single_coil(UnitId(unit_id), address, value),
            )
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    /// Write multiple coils (FC 0x0F).
    #[pyo3(signature = (unit_id, address, values))]
    fn write_multiple_coils(
        &self,
        py: Python<'_>,
        unit_id: u8,
        address: u16,
        values: Vec<bool>,
    ) -> PyResult<()> {
        let result = py.detach(|| {
            self.runtime.block_on(self.inner.write_multiple_coils(
                UnitId(unit_id),
                address,
                &values,
            ))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    // ── FIFO ────────────────────────────────────────────────────────

    /// Read FIFO queue (FC 0x18).
    #[pyo3(signature = (unit_id, pointer_address))]
    fn read_fifo_queue(
        &self,
        py: Python<'_>,
        unit_id: u8,
        pointer_address: u16,
    ) -> PyResult<Vec<u16>> {
        let result = py.detach(|| {
            self.runtime
                .block_on(self.inner.read_fifo_queue(UnitId(unit_id), pointer_address))
        });
        result.map_err(errors::client_error_to_pyerr)
    }

    // ── file record ─────────────────────────────────────────────────

    /// Read file record (FC 0x14). Returns raw response bytes.
    #[pyo3(signature = (unit_id, sub_request_data))]
    fn read_file_record(
        &self,
        py: Python<'_>,
        unit_id: u8,
        sub_request_data: Vec<u8>,
    ) -> PyResult<Vec<u8>> {
        let result = py.detach(|| {
            self.runtime.block_on(
                self.inner
                    .read_file_record(UnitId(unit_id), &sub_request_data),
            )
        });
        result
            .map(|data| data.to_vec())
            .map_err(errors::client_error_to_pyerr)
    }

    /// Write file record (FC 0x15). Returns raw response bytes.
    #[pyo3(signature = (unit_id, sub_request_data))]
    fn write_file_record(
        &self,
        py: Python<'_>,
        unit_id: u8,
        sub_request_data: Vec<u8>,
    ) -> PyResult<Vec<u8>> {
        let result = py.detach(|| {
            self.runtime.block_on(
                self.inner
                    .write_file_record(UnitId(unit_id), &sub_request_data),
            )
        });
        result
            .map(|data| data.to_vec())
            .map_err(errors::client_error_to_pyerr)
    }

    // ── device identification ───────────────────────────────────────

    /// Read device identification (FC 0x2B / MEI 0x0E).
    #[pyo3(signature = (unit_id))]
    fn read_device_identification(
        &self,
        py: Python<'_>,
        unit_id: u8,
    ) -> PyResult<DeviceIdentification> {
        let result = py.detach(|| {
            self.runtime
                .block_on(self.inner.read_device_identification(UnitId(unit_id)))
        });
        result
            .map(DeviceIdentification::from)
            .map_err(errors::client_error_to_pyerr)
    }
}
