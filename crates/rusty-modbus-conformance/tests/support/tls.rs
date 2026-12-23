//! A TLS server and a TLS client that know each other.

use std::time::Duration;

use rcgen::{CertificateParams, CertifiedIssuer, KeyPair};
use rusty_modbus_server::TlsModbusServerConfig;
use rusty_modbus_tls::{TlsClientConfig, TlsServerConfig};

/// The directory has the certificates and goes when it is dropped.
pub fn fixture() -> (tempfile::TempDir, TlsModbusServerConfig, TlsClientConfig) {
    let dir = tempfile::tempdir().unwrap();
    let mut params = CertificateParams::new(vec!["conformance synthetic CA".into()]).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let mut server = CertificateParams::new(vec!["localhost".into()]).unwrap();
    server
        .subject_alt_names
        .push(rcgen::SanType::IpAddress("127.0.0.1".parse().unwrap()));
    let server_key = KeyPair::generate().unwrap();
    let server_cert = server.signed_by(&server_key, &*ca).unwrap();
    let client_key = KeyPair::generate().unwrap();
    let client_cert = CertificateParams::new(vec!["null role client".into()])
        .unwrap()
        .signed_by(&client_key, &*ca)
        .unwrap();
    for (name, pem) in [
        ("ca", ca.pem()),
        ("server", server_cert.pem()),
        ("server-key", server_key.serialize_pem()),
        ("client", client_cert.pem()),
        ("client-key", client_key.serialize_pem()),
    ] {
        std::fs::write(dir.path().join(name), pem).unwrap();
    }
    let tls = TlsServerConfig {
        server_cert: dir.path().join("server"),
        server_key: dir.path().join("server-key"),
        ca_cert: dir.path().join("ca"),
        ..TlsServerConfig::default()
    };
    let mut server = TlsModbusServerConfig::new(tls);
    server.listen_addr = "127.0.0.1:0".parse().unwrap();
    server.max_connections = 2;
    server.max_handshakes = 2;
    server.read_timeout = None;
    server.handshake_timeout = Duration::from_mins(1);
    let client = TlsClientConfig {
        ca_cert: dir.path().join("ca"),
        client_cert: dir.path().join("client"),
        client_key: dir.path().join("client-key"),
        ..TlsClientConfig::default()
    };
    (dir, server, client)
}
