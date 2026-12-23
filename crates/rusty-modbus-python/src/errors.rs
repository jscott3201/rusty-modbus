//! Python exception types for Modbus errors.

use pyo3::create_exception;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use rusty_modbus_client::ClientError;
use rusty_modbus_server::ServerError;
use rusty_modbus_types::ExceptionCode;

// Base exception — all rusty_modbus errors subclass this.
create_exception!(rusty_modbus, ModbusError, pyo3::exceptions::PyException);

// All subclass ModbusError so `except ModbusError` catches everything.
create_exception!(rusty_modbus, TimeoutError, ModbusError);
create_exception!(rusty_modbus, ConnectionError, ModbusError);
create_exception!(rusty_modbus, ModbusExceptionError, ModbusError);
create_exception!(rusty_modbus, RetryError, ModbusError);
create_exception!(rusty_modbus, IllegalFunctionError, ModbusError);
create_exception!(rusty_modbus, IllegalDataAddressError, ModbusError);
create_exception!(rusty_modbus, IllegalDataValueError, ModbusError);
create_exception!(rusty_modbus, ServerDeviceFailureError, ModbusError);
create_exception!(rusty_modbus, AcknowledgeError, ModbusError);
create_exception!(rusty_modbus, ServerDeviceBusyError, ModbusError);
create_exception!(rusty_modbus, NegativeAcknowledgeError, ModbusError);
create_exception!(rusty_modbus, MemoryParityError, ModbusError);
create_exception!(rusty_modbus, GatewayPathUnavailableError, ModbusError);
create_exception!(
    rusty_modbus,
    GatewayTargetDeviceFailedToRespondError,
    ModbusError
);

/// Register all exception types on the module.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("ModbusError", m.py().get_type::<ModbusError>())?;
    m.add("TimeoutError", m.py().get_type::<TimeoutError>())?;
    m.add("ConnectionError", m.py().get_type::<ConnectionError>())?;
    m.add(
        "ModbusExceptionError",
        m.py().get_type::<ModbusExceptionError>(),
    )?;
    m.add("RetryError", m.py().get_type::<RetryError>())?;
    m.add(
        "IllegalFunctionError",
        m.py().get_type::<IllegalFunctionError>(),
    )?;
    m.add(
        "IllegalDataAddressError",
        m.py().get_type::<IllegalDataAddressError>(),
    )?;
    m.add(
        "IllegalDataValueError",
        m.py().get_type::<IllegalDataValueError>(),
    )?;
    m.add(
        "ServerDeviceFailureError",
        m.py().get_type::<ServerDeviceFailureError>(),
    )?;
    m.add("AcknowledgeError", m.py().get_type::<AcknowledgeError>())?;
    m.add(
        "ServerDeviceBusyError",
        m.py().get_type::<ServerDeviceBusyError>(),
    )?;
    m.add(
        "NegativeAcknowledgeError",
        m.py().get_type::<NegativeAcknowledgeError>(),
    )?;
    m.add("MemoryParityError", m.py().get_type::<MemoryParityError>())?;
    m.add(
        "GatewayPathUnavailableError",
        m.py().get_type::<GatewayPathUnavailableError>(),
    )?;
    m.add(
        "GatewayTargetDeviceFailedToRespondError",
        m.py().get_type::<GatewayTargetDeviceFailedToRespondError>(),
    )?;
    Ok(())
}

/// Convert a `ClientError` into the appropriate Python exception.
pub fn client_error_to_pyerr(err: ClientError) -> PyErr {
    match err {
        ClientError::Timeout | ClientError::NotSent => TimeoutError::new_err(err.to_string()),
        ClientError::Exception(exc) => {
            let code = exc.exception_code.code();
            let msg = format!(
                "Modbus exception 0x{:02X}: {:?} (FC 0x{:02X})",
                code,
                exc.exception_code,
                exc.function_code.code(),
            );
            ModbusExceptionError::new_err((msg, code))
        }
        ClientError::RetriesExhausted { attempts, .. } => {
            RetryError::new_err((err.to_string(), attempts))
        }
        ClientError::Closed { .. }
        | ClientError::Connect(_)
        | ClientError::NotConnected
        | ClientError::SendFailed(_)
        | ClientError::ShuttingDown { .. } => ConnectionError::new_err(err.to_string()),
        _ => ModbusError::new_err(err.to_string()),
    }
}

/// Convert a `ServerError` into the appropriate Python exception.
pub fn server_error_to_pyerr(err: ServerError) -> PyErr {
    match err {
        ServerError::InvalidConfig(e) => PyValueError::new_err(e.to_string()),
        ServerError::Bind(e) => ConnectionError::new_err(format!("bind failed: {e}")),
        ServerError::Transport(e) => ConnectionError::new_err(format!("transport error: {e}")),
        ServerError::AlreadyRunning => ModbusError::new_err("server is already running"),
    }
}

/// Convert a Python data-store exception into the Modbus exception code sent on
/// the wire. Unknown Python exceptions become ServerDeviceFailure.
pub fn pyerr_to_exception_code(py: Python<'_>, err: PyErr) -> ExceptionCode {
    if err.is_instance_of::<IllegalFunctionError>(py) {
        ExceptionCode::IllegalFunction
    } else if err.is_instance_of::<IllegalDataAddressError>(py) {
        ExceptionCode::IllegalDataAddress
    } else if err.is_instance_of::<IllegalDataValueError>(py) {
        ExceptionCode::IllegalDataValue
    } else if err.is_instance_of::<ServerDeviceFailureError>(py) {
        ExceptionCode::ServerDeviceFailure
    } else if err.is_instance_of::<AcknowledgeError>(py) {
        ExceptionCode::Acknowledge
    } else if err.is_instance_of::<ServerDeviceBusyError>(py) {
        ExceptionCode::ServerDeviceBusy
    } else if err.is_instance_of::<NegativeAcknowledgeError>(py) {
        ExceptionCode::NegativeAcknowledge
    } else if err.is_instance_of::<MemoryParityError>(py) {
        ExceptionCode::MemoryParityError
    } else if err.is_instance_of::<GatewayPathUnavailableError>(py) {
        ExceptionCode::GatewayPathUnavailable
    } else if err.is_instance_of::<GatewayTargetDeviceFailedToRespondError>(py) {
        ExceptionCode::GatewayTargetDeviceFailedToRespond
    } else {
        ExceptionCode::ServerDeviceFailure
    }
}
