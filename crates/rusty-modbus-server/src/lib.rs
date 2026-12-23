//! Async Modbus server with pluggable data store.
//!
//! Handles incoming requests, validates per spec state machines, and
//! reads/writes from a configurable data store.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all, clippy::pedantic)]
#![allow(clippy::needless_pass_by_value)] // API boundary types are intentionally consumed
#![allow(clippy::missing_errors_doc)] // Error conditions documented at trait level

pub mod config;
mod device_id;
pub mod error;
mod file_record;
pub mod handler;
mod lifecycle;
mod response_encode;
mod serve;
pub mod server;
pub mod store;
#[cfg(feature = "tls")]
pub mod tls;

pub use config::{DeviceIdentification, ServerConfig};
pub use error::{ServerConfigError, ServerError};
pub use lifecycle::{ServerMetrics, ShutdownOutcome};
pub use rusty_modbus_core::server::{
    Access, BitTable, Bits, BitsMut, CommEventCounter, Destination, Done, RegisterTable, Registers,
    RegistersMut, Reply, Store,
};
pub use serve::serve;
pub use server::ModbusServer;
pub use store::memory::{InMemoryStore, StoreConfig, StoreError};
pub use store::{AsyncStore, CommEventLog, CommEventLogMeta, DataStore, Locked};
#[cfg(feature = "tls")]
pub use tls::{
    IdentityTlsConfigError, TlsModbusServer, TlsModbusServerConfig, TlsServerMetrics,
    TlsServerStartError,
};
