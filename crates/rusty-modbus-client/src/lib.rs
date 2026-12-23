//! An asynchronous Modbus client for Modbus/TCP, TLS, serial lines and RTU over TCP.
//!
//! [`ModbusClient`] has a method for each function that Modbus defines, and
//! [`ModbusClient::request`] for all others. [`ReadOnlyClient`] has only the reads. What is sent, when, and what may be sent again is
//! decided by the client of [`rusty_modbus_core`]. This crate gives it a connection, a clock
//! and callers.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]

pub mod client;
pub mod config;
pub mod error;
mod host;
mod methods;
mod protocol;
mod read_only;
mod session;

pub use client::ModbusClient;
pub use config::{ClientConfig, RequestOptions, RetryConfig};
pub use error::ClientError;
pub use methods::DeviceIdentification;
pub use read_only::ReadOnlyClient;
pub use rusty_modbus_core::client::tcp::UnitZero;
pub use rusty_modbus_core::client::{CloseReason, Reason, Repeat, SubmitError};
pub use rusty_modbus_core::rtu::{AnswerError, LengthError, LengthRule};
pub use rusty_modbus_rtu::{RtuConfig, RtuSerialFormat};
pub use session::{SessionRetirementReason, SessionReuseVerdict};
