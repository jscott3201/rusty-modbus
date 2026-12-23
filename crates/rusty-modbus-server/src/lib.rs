//! A Modbus server on TCP and TLS, for Tokio.
//!
//! [`rusty_modbus_core::server`] checks the requests and writes the answers. This crate has
//! the connections, and awaits the [`AsyncStore`] that holds the data.
//!
//! - [`ModbusServer`] serves on TCP. With the feature `tls`, `TlsModbusServer` serves on TLS.
//! - [`Units`] has the units behind the address, each with its store and identification.
//! - [`InMemoryStore`] keeps the data in memory.
//! - [`Locked`] makes an [`AsyncStore`] of a [`Store`], which is the synchronous one.
//! - [`serve`] runs a single request on a store. [`AsyncStore::respond`] calls it, and a host
//!   with a transport of its own calls that.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]
#![allow(clippy::needless_pass_by_value)] // API boundary types are intentionally consumed
#![allow(clippy::missing_errors_doc)] // Error conditions documented at trait level

pub mod config;
pub mod error;
mod lifecycle;
mod serve;
pub mod server;
pub mod store;
#[cfg(feature = "tls")]
pub mod tls;
mod units;

pub use config::{DeviceIdentification, ServerConfig};
pub use error::{ConnectionRefused, ServerConfigError, ServerError};
pub use lifecycle::{ServerMetrics, ShutdownOutcome};
pub use rusty_modbus_core::server::{
    Access, BitTable, Bits, BitsMut, CommEventCounter, CommEventLog, Destination, Done,
    RegisterTable, Registers, RegistersMut, Reply, Store,
};
pub use serve::serve;
pub use server::ModbusServer;
pub use store::memory::{InMemoryStore, StoreConfig, StoreError};
pub use store::{AsyncStore, Locked};
#[cfg(feature = "tls")]
pub use tls::{
    IdentityTlsConfigError, TlsModbusServer, TlsModbusServerConfig, TlsServerMetrics,
    TlsServerStartError,
};
pub use units::{Unit, Units, UnservedUnit};
