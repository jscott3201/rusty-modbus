//! TLS client example — mutual authentication over Modbus/TCP Security.
//!
//! Run: `cargo run -p rusty-modbus --features full --example tls_client -- <host:port> <ca.pem> <client.pem> <client-key.pem>`

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use rusty_modbus::client::{ClientConfig, ModbusClient};
use rusty_modbus::tls::{TlsClientConfig, TlsTransport};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 5 {
        eprintln!(
            "Usage: {} <host:port> <ca.pem> <client.pem> <client-key.pem>",
            args[0]
        );
        std::process::exit(1);
    }

    let addr = args[1].parse()?;
    let config = TlsClientConfig {
        ca_cert: PathBuf::from(&args[2]),
        client_cert: PathBuf::from(&args[3]),
        client_key: PathBuf::from(&args[4]),
        // Verify against the connection IP (an IP-SAN cert). Set to
        // `Some("hostname".into())` to verify a DNS-SAN cert by name instead.
        server_name: None,
        connect_timeout: Duration::from_secs(5),
        ..TlsClientConfig::default()
    };

    let stream = TlsTransport::connect_stream(addr, &config).await?;
    println!("TLS 1.3 connection established to {addr}");

    let client = ModbusClient::from_stream(stream, ClientConfig::default());
    let values = client
        .read_holding_registers(client.unit_id(), 0, 5)
        .await?;
    println!("Holding registers 0 to 4: {values:?}");

    client.shutdown().await;
    Ok(())
}
