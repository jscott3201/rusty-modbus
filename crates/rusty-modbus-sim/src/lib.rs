//! A Modbus/TCP device to test clients against, with units that misbehave on demand.
//!
//! [`ModbusSimulator`] serves the units of a [`SimConfig`], which can come from JSON. Each
//! unit has its own registers, and a list of [`Fault`]s: it can be silent, slow, refuse
//! requests, change the word order of its values, or restart. A test changes these while it
//! runs, and the next request sees the change.
//!
//! ```
//! use std::time::Duration;
//!
//! use rusty_modbus_sim::{Fault, ModbusSimulator, SimConfig, generic_io, power_meter};
//! use rusty_modbus_types::{ExceptionCode, FunctionCode, UnitId};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let config = SimConfig::device(generic_io(UnitId(1))).with(power_meter(UnitId(2)));
//! let mut simulator = ModbusSimulator::from_config(config)?;
//! let address = simulator.start().await?;
//! // Connect a client to `address`.
//! # let _ = address;
//!
//! let meter = simulator.unit(UnitId(2))?;
//! let silence = meter.add_fault(Fault::silence())?;
//! // No request to unit 2 is answered now. Unit 1 still answers.
//! meter.remove_fault(silence);
//!
//! meter.add_fault(Fault::delay(Duration::from_millis(300)))?;
//! meter.add_fault(
//!     Fault::exception(ExceptionCode::ServerDeviceBusy)
//!         .on_function(FunctionCode::ReadInputRegisters)
//!         .on_address(6),
//! )?;
//! simulator.stop().await;
//! # Ok(())
//! # }
//! ```
//!
//! # Time
//!
//! All times follow the Tokio clock, so a test can pause it and needs no real waiting. A
//! paused clock moves on whenever the runtime is idle, and it does not know that bytes are
//! on their way through a socket. So such a test connects with
//! [`ModbusSimulator::connect_in_memory`].

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]
#![allow(clippy::missing_errors_doc)]

mod check;
pub mod config;
pub mod error;
pub mod fault;
mod memory;
mod object;
pub mod scenario;
pub mod simulator;
pub mod unit;

/// The example in the README is compiled, but is no part of the API.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub use config::{SimConfig, UnitConfig};
pub use error::{ConfigError, ConfigProblem, SimError};
pub use fault::{AfterRestart, Fault, FaultKind, Trigger};
pub use scenario::{generic_io, hvac_controller, power_meter, vfd_drive};
pub use simulator::ModbusSimulator;
pub use unit::{FaultId, SimulatedUnit};
