//! Identity-only TLS serving foundation: authenticated transport and bounded lifecycle.
//! Not role authorization, strict role validation, pipelining, or full Security-profile proof.

#![forbid(unsafe_code)]

#[path = "support/tls.rs"]
mod tls;

use std::sync::Arc;
use std::time::Duration;

use rusty_modbus_client::{ClientConfig, ModbusClient};
use rusty_modbus_server::{
    IdentityTlsConfigError, InMemoryStore, ShutdownOutcome, StoreConfig, TlsModbusServer,
    TlsServerStartError,
};
use rusty_modbus_tls::TlsTransport;
use rusty_modbus_types::UnitId;
use tls::fixture;

#[tokio::test]
async fn identity_only_mtls_serves_normal_modbus_without_claiming_role_authorization() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (_files, config, client_config) = fixture();
        let store = Arc::new(InMemoryStore::new(StoreConfig::default()));
        let mut invalid = config.clone();
        invalid.tls.require_client_cert = false;
        assert!(matches!(
            TlsModbusServer::start(invalid, Arc::clone(&store)).await,
            Err(TlsServerStartError::InvalidConfig(
                IdentityTlsConfigError::MutualTlsRequired
            ))
        ));
        let mut invalid = config.clone();
        invalid.tls.authz_callback = Some(Arc::new(|_| {
            panic!("unsupported authorization must not execute")
        }));
        assert!(matches!(
            TlsModbusServer::start(invalid, Arc::clone(&store)).await,
            Err(TlsServerStartError::InvalidConfig(
                IdentityTlsConfigError::AuthorizationUnsupported
            ))
        ));
        let server = TlsModbusServer::start(config, store).await.unwrap();
        let stream = TlsTransport::connect_stream(server.local_addr(), &client_config)
            .await
            .unwrap();
        let client = ModbusClient::from_stream(stream, ClientConfig::default());
        client
            .write_single_register(UnitId(1), 7, 0xBEEF)
            .await
            .unwrap();
        assert_eq!(
            client
                .read_holding_registers(UnitId(1), 7, 1)
                .await
                .unwrap(),
            vec![0xBEEF]
        );
        client.shutdown().await;
        assert_eq!(server.stop().await, ShutdownOutcome::Drained);
        let metrics = server.metrics();
        assert_eq!(metrics.handshakes_succeeded, 1);
        assert_eq!(metrics.server.active_connections, 0);
        assert_eq!(metrics.server.active_requests, 0);
        assert_eq!(metrics.active_handshakes, 0);
        assert_eq!(metrics.active_sessions, 0);
    })
    .await
    .expect("TLS serving conformance sequence stalled");
}

#[tokio::test]
async fn stalled_tls_handshake_consumes_admission_and_stop_reclaims_it() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (_files, mut config, _) = fixture();
        config.max_connections = 1;
        let server =
            TlsModbusServer::start(config, Arc::new(InMemoryStore::new(StoreConfig::default())))
                .await
                .unwrap();
        let stalled = tokio::net::TcpStream::connect(server.local_addr())
            .await
            .unwrap();
        while server.metrics().active_handshakes != 1 {
            tokio::task::yield_now().await;
        }
        let rejected = tokio::net::TcpStream::connect(server.local_addr())
            .await
            .unwrap();
        while server.metrics().server.connection_limit_rejections == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(server.metrics().handshakes_started, 1);
        assert_eq!(server.stop().await, ShutdownOutcome::Drained);
        assert_eq!(server.metrics().handshakes_cancelled, 1);
        assert_eq!(server.metrics().active_handshakes, 0);
        assert_eq!(server.metrics().server.active_connections, 0);
        assert!(
            tokio::net::TcpStream::connect(server.local_addr())
                .await
                .is_err()
        );
        drop((stalled, rejected));
    })
    .await
    .expect("stalled TLS shutdown sequence exceeded watchdog");
}
