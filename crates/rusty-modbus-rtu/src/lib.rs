//! Modbus RTU transport layer.
//!
//! Provides serial and RTU-over-TCP client transports that implement the
//! `TransportSink`/`TransportStream` traits from `modbus-tcp`, allowing
//! RTU devices to be used interchangeably with TCP endpoints.
//!
//! Both send one request at a time and find the end of its answer by the expected
//! length, with the request. They differ in what follows bad input: a serial port goes
//! on with the next request, and an RTU-over-TCP connection ends.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]

pub mod config;
pub mod error;
mod link;
pub mod rtu_tcp;
#[cfg(feature = "serial")]
pub mod serial;
pub mod unit_id;

pub use config::{ResolvedRtuConfig, RtuConfig, RtuSerialFormat, RtuTimingMode};
pub use error::{RtuConfigError, RtuError};
pub use rtu_tcp::{RtuOverTcpTransport, RtuTcpRecvStream, RtuTcpSink};
pub use rusty_modbus_core::rtu::LengthRule;
pub use rusty_modbus_frame::rtu_tcp::{RtuOverTcpCodec, RtuOverTcpDirection};
#[cfg(feature = "serial")]
pub use serial::{SerialRecvStream, SerialSink, SerialTransport};
pub use unit_id::{RtuUnitIdError, RtuUnitIdRole};
