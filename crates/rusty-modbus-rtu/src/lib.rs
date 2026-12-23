//! Settings of a Modbus RTU line, and serial ports for them.
//!
//! [`RtuConfig`] has the speed of the line and its times. With the `serial` feature,
//! `SerialTransport::open` opens a port with it. `ModbusClient` of `rusty-modbus-client` sends
//! requests over that port, or over a TCP connection that carries RTU frames.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]

pub mod config;
pub mod error;
#[cfg(feature = "serial")]
pub mod serial;

pub use config::{ResolvedRtuConfig, RtuConfig, RtuSerialFormat, RtuTimingMode};
pub use error::{RtuConfigError, RtuError};
#[cfg(feature = "serial")]
pub use serial::{SerialStream, SerialTransport};
