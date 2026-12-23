//! Basic Modbus/TCP server — in-memory store with pre-populated registers.
//!
//! Run: `cargo run -p rusty-modbus --features full --example basic_server`

use std::sync::Arc;

use rusty_modbus::server::{InMemoryStore, ModbusServer, ServerConfig, StoreConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = Arc::new(InMemoryStore::new(StoreConfig::default()));

    for i in 0u16..10 {
        store.set_holding_register(i, i * 100)?;
    }

    let config = ServerConfig {
        listen_addr: "0.0.0.0:5020".parse()?,
        ..ServerConfig::default()
    };

    // The store is unit 1. `Units` serves more, or another one.
    let server = ModbusServer::start(config, store).await?;
    println!("Modbus server on {}", server.local_addr());
    println!("Ctrl+C to stop.");

    tokio::signal::ctrl_c().await?;
    let outcome = server.stop().await;
    println!("Server shutdown {outcome}: {:?}", server.metrics());
    Ok(())
}
