//! `rustls` configuration builders for client and server.
//!
//! Enforces TLS 1.3 (stronger than the spec's minimum of TLS 1.2)
//! with mutual x.509v3 authentication.

use std::fs;
use std::sync::Arc;

use std::sync::Once;

use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::{Error as PemError, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use rusty_modbus_types::MODBUS_TLS_MAX_FRAGMENT_SIZE;
use tracing::warn;

static CRYPTO_INIT: Once = Once::new();

/// The crypto provider that every configuration built here uses.
///
/// This is the process default. If the application has not installed one, the
/// *ring* provider is installed first, exactly once.
fn crypto_provider() -> Arc<CryptoProvider> {
    CRYPTO_INIT.call_once(|| {
        #[expect(
            deprecated,
            reason = "rustls deprecates ring for its lack of post-quantum key exchange and has no other ring provider"
        )]
        let ring = rustls::crypto::ring::default_provider();
        // An error means the application installed its own provider, which wins.
        let _ = ring.install_default();
    });
    CryptoProvider::get_default()
        .expect("a process default provider was installed above")
        .clone()
}

use crate::config::{TlsClientConfig, TlsServerConfig};
use crate::error::TlsError;

/// Build a `rustls::ClientConfig` for Modbus/TCP Security.
///
/// - TLS 1.3 enforced
/// - Mutual authentication: client always presents its certificate
/// - Server verified against the provided CA certificate
pub fn build_client_config(config: &TlsClientConfig) -> Result<ClientConfig, TlsError> {
    let provider = crypto_provider();
    let ca_certs = load_certs(&config.ca_cert)?;
    let client_certs = load_certs(&config.client_cert)?;
    let client_key = load_private_key(&config.client_key)?;

    let mut root_store = RootCertStore::empty();
    for cert in &ca_certs {
        root_store
            .add(cert.clone())
            .map_err(|e| TlsError::Certificate(format!("failed to add CA cert: {e}")))?;
    }

    let mut tls_config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(root_store)
        .with_client_auth_cert(client_certs, client_key)
        .map_err(|e| TlsError::Certificate(format!("client auth config failed: {e}")))?;
    tls_config.max_fragment_size = Some(MODBUS_TLS_MAX_FRAGMENT_SIZE);

    Ok(tls_config)
}

/// Build a `rustls::ServerConfig` for Modbus/TCP Security.
///
/// - TLS 1.3 enforced
/// - Mutual authentication: client certificate required (R-06)
/// - Client verified against the provided CA certificate
pub fn build_server_config(config: &TlsServerConfig) -> Result<ServerConfig, TlsError> {
    let provider = crypto_provider();
    let server_certs = load_certs(&config.server_cert)?;
    let server_key = load_private_key(&config.server_key)?;
    let ca_certs = load_certs(&config.ca_cert)?;

    let mut client_root_store = RootCertStore::empty();
    for cert in &ca_certs {
        client_root_store
            .add(cert.clone())
            .map_err(|e| TlsError::Certificate(format!("failed to add client CA cert: {e}")))?;
    }

    let client_verifier = if config.require_client_cert {
        WebPkiClientVerifier::builder_with_provider(Arc::new(client_root_store), provider.clone())
            .build()
            .map_err(|e| TlsError::Certificate(format!("client verifier failed: {e}")))?
    } else {
        // R-06 mandates mutual authentication. Warn loudly when disabled — in
        // ALL build profiles, since a release server silently skipping client
        // auth is exactly the dangerous case operators need to see.
        warn!(
            spec_requirement = "R-06",
            "TLS server running without client certificate verification; this violates Modbus/TCP Security mutual authentication"
        );
        WebPkiClientVerifier::builder_with_provider(Arc::new(client_root_store), provider.clone())
            .allow_unauthenticated()
            .build()
            .map_err(|e| TlsError::Certificate(format!("client verifier failed: {e}")))?
    };

    let mut tls_config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(server_certs, server_key)
        .map_err(|e| TlsError::Certificate(format!("server cert config failed: {e}")))?;
    tls_config.max_fragment_size = Some(MODBUS_TLS_MAX_FRAGMENT_SIZE);

    Ok(tls_config)
}

/// Load PEM-encoded certificates from a file.
fn load_certs(path: &std::path::Path) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let file = fs::File::open(path).map_err(|e| {
        TlsError::Certificate(format!("cannot open cert file {}: {e}", path.display()))
    })?;
    let certs: Vec<_> = CertificateDer::pem_reader_iter(file)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            TlsError::Certificate(format!(
                "cannot parse cert file {}: {}",
                path.display(),
                pem_error_text(&e)
            ))
        })?;
    if certs.is_empty() {
        return Err(TlsError::Certificate(format!(
            "no certificates found in {}",
            path.display()
        )));
    }
    Ok(certs)
}

/// Load a PEM-encoded private key from a file.
fn load_private_key(path: &std::path::Path) -> Result<PrivateKeyDer<'static>, TlsError> {
    let file = fs::File::open(path).map_err(|e| {
        TlsError::Certificate(format!("cannot open key file {}: {e}", path.display()))
    })?;

    // The first key in the file wins, whether PKCS#8, PKCS#1 (RSA) or SEC1 (EC).
    PrivateKeyDer::from_pem_reader(file).map_err(|e| match e {
        PemError::NoItemsFound => {
            TlsError::Certificate(format!("no private key found in {}", path.display()))
        }
        e => TlsError::Certificate(format!(
            "cannot parse key file {}: {}",
            path.display(),
            pem_error_text(&e)
        )),
    })
}

/// Describe a PEM error with markers as text; its `Display` prints them as byte lists.
fn pem_error_text(error: &PemError) -> String {
    match error {
        PemError::MissingSectionEnd { end_marker } => format!(
            "section end {:?} missing",
            String::from_utf8_lossy(end_marker)
        ),
        PemError::IllegalSectionStart { line } => {
            format!("illegal section start: {:?}", String::from_utf8_lossy(line))
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;

    use rcgen::{CertificateParams, CertifiedIssuer, KeyPair};
    use tempfile::NamedTempFile;

    use super::*;
    use crate::config::{TlsClientConfig, TlsServerConfig};

    struct TestCerts {
        ca_cert: NamedTempFile,
        server_cert: NamedTempFile,
        server_key: NamedTempFile,
        client_cert: NamedTempFile,
        client_key: NamedTempFile,
    }

    fn generate_test_certs() -> TestCerts {
        let mut ca_params = CertificateParams::new(vec![String::from("Test CA")]).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let ca = CertifiedIssuer::self_signed(ca_params, ca_key).unwrap();

        let mut server_params = CertificateParams::new(vec![String::from("127.0.0.1")]).unwrap();
        server_params
            .subject_alt_names
            .push(rcgen::SanType::IpAddress(std::net::IpAddr::V4(
                std::net::Ipv4Addr::LOCALHOST,
            )));
        let server_key = KeyPair::generate().unwrap();
        let server_cert = server_params.signed_by(&server_key, &*ca).unwrap();

        let client_params = CertificateParams::new(vec![String::from("Test Client")]).unwrap();
        let client_key = KeyPair::generate().unwrap();
        let client_cert = client_params.signed_by(&client_key, &*ca).unwrap();

        let mut ca_file = NamedTempFile::new().unwrap();
        ca_file.write_all(ca.pem().as_bytes()).unwrap();

        let mut server_cert_file = NamedTempFile::new().unwrap();
        server_cert_file
            .write_all(server_cert.pem().as_bytes())
            .unwrap();

        let mut server_key_file = NamedTempFile::new().unwrap();
        server_key_file
            .write_all(server_key.serialize_pem().as_bytes())
            .unwrap();

        let mut client_cert_file = NamedTempFile::new().unwrap();
        client_cert_file
            .write_all(client_cert.pem().as_bytes())
            .unwrap();

        let mut client_key_file = NamedTempFile::new().unwrap();
        client_key_file
            .write_all(client_key.serialize_pem().as_bytes())
            .unwrap();

        TestCerts {
            ca_cert: ca_file,
            server_cert: server_cert_file,
            server_key: server_key_file,
            client_cert: client_cert_file,
            client_key: client_key_file,
        }
    }

    #[test]
    fn builders_set_modbus_security_max_fragment_size() {
        let certs = generate_test_certs();

        assert_eq!(
            client_config(&certs).max_fragment_size,
            Some(MODBUS_TLS_MAX_FRAGMENT_SIZE)
        );

        assert_eq!(
            server_config(&certs).max_fragment_size,
            Some(MODBUS_TLS_MAX_FRAGMENT_SIZE)
        );
    }

    #[test]
    fn missing_files_fail_before_fragment_setting() {
        let missing = PathBuf::from("/definitely/not/a/certificate.pem");
        let err = build_client_config(&TlsClientConfig {
            ca_cert: missing.clone(),
            client_cert: missing.clone(),
            client_key: missing,
            ..TlsClientConfig::default()
        })
        .unwrap_err();
        assert!(matches!(err, TlsError::Certificate(_)));
    }

    fn pem_file(contents: &str) -> NamedTempFile {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        file
    }

    fn certificate_error<T: std::fmt::Debug>(result: Result<T, TlsError>) -> String {
        match result.unwrap_err() {
            TlsError::Certificate(message) => message,
            other => panic!("expected a certificate error, got {other:?}"),
        }
    }

    #[test]
    fn load_certs_keeps_every_certificate_and_skips_other_sections() {
        let certs = generate_test_certs();
        let read = |file: &NamedTempFile| fs::read_to_string(file.path()).unwrap();
        let bundle = pem_file(&format!(
            "leading text\n{}{}{}",
            read(&certs.server_cert),
            read(&certs.server_key),
            read(&certs.ca_cert)
        ));

        let loaded = load_certs(bundle.path()).unwrap();
        let expected = [
            load_certs(certs.server_cert.path()).unwrap(),
            load_certs(certs.ca_cert.path()).unwrap(),
        ]
        .concat();
        assert_eq!(loaded, expected);
    }

    #[test]
    fn load_certs_reports_a_file_without_certificates() {
        let certs = generate_test_certs();
        for file in [pem_file(""), certs.server_key] {
            assert_eq!(
                certificate_error(load_certs(file.path())),
                format!("no certificates found in {}", file.path().display())
            );
        }
    }

    #[test]
    fn load_private_key_reports_a_file_without_a_key() {
        let certs = generate_test_certs();
        for file in [pem_file(""), certs.server_cert] {
            assert_eq!(
                certificate_error(load_private_key(file.path())),
                format!("no private key found in {}", file.path().display())
            );
        }
    }

    #[test]
    fn malformed_pem_is_a_parse_error_and_not_an_empty_file() {
        let cert = pem_file("-----BEGIN CERTIFICATE-----\nAAAA\n");
        assert_eq!(
            certificate_error(load_certs(cert.path())),
            format!(
                "cannot parse cert file {}: section end \"CERTIFICATE\" missing",
                cert.path().display()
            )
        );

        let key = pem_file("-----BEGIN PRIVATE KEY\nAAAA\n");
        assert_eq!(
            certificate_error(load_private_key(key.path())),
            format!(
                "cannot parse key file {}: illegal section start: \"-----BEGIN PRIVATE KEY\\n\"",
                key.path().display()
            )
        );
    }

    #[test]
    fn load_private_key_accepts_each_pem_key_format() {
        // The section label picks the format; the body is not parsed at this point.
        let load = |label: &str| {
            let file = pem_file(&format!(
                "-----BEGIN {label}-----\nAAAA\n-----END {label}-----\n"
            ));
            load_private_key(file.path()).unwrap()
        };
        assert!(matches!(load("PRIVATE KEY"), PrivateKeyDer::Pkcs8(_)));
        assert!(matches!(load("RSA PRIVATE KEY"), PrivateKeyDer::Pkcs1(_)));
        assert!(matches!(load("EC PRIVATE KEY"), PrivateKeyDer::Sec1(_)));
    }

    fn client_config(certs: &TestCerts) -> ClientConfig {
        build_client_config(&TlsClientConfig {
            ca_cert: certs.ca_cert.path().to_path_buf(),
            client_cert: certs.client_cert.path().to_path_buf(),
            client_key: certs.client_key.path().to_path_buf(),
            ..TlsClientConfig::default()
        })
        .unwrap()
    }

    fn server_config(certs: &TestCerts) -> ServerConfig {
        build_server_config(&TlsServerConfig {
            server_cert: certs.server_cert.path().to_path_buf(),
            server_key: certs.server_key.path().to_path_buf(),
            ca_cert: certs.ca_cert.path().to_path_buf(),
            require_client_cert: true,
            max_connections: 64,
            authz_callback: None,
        })
        .unwrap()
    }

    fn provider_with_groups(
        kx_groups: Vec<&'static dyn rustls::crypto::SupportedKxGroup>,
    ) -> Arc<CryptoProvider> {
        Arc::new(CryptoProvider {
            kx_groups,
            ..(*crypto_provider()).clone()
        })
    }

    /// Run a handshake in memory, failing if either side rejects it or it stalls.
    fn handshake(client: ClientConfig, server: ServerConfig) {
        let name = "127.0.0.1".try_into().unwrap();
        let mut client = rustls::ClientConnection::new(Arc::new(client), name).unwrap();
        let mut server = rustls::ServerConnection::new(Arc::new(server)).unwrap();
        for _ in 0..8 {
            let mut wire = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut wire).unwrap();
            }
            let mut unread = wire.as_slice();
            while !unread.is_empty() {
                server.read_tls(&mut unread).unwrap();
                server.process_new_packets().unwrap();
            }

            let mut wire = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut wire).unwrap();
            }
            let mut unread = wire.as_slice();
            while !unread.is_empty() {
                client.read_tls(&mut unread).unwrap();
                client.process_new_packets().unwrap();
            }
        }
        assert!(!client.is_handshaking() && !server.is_handshaking());
    }

    // rustls chooses which group to offer first and which one a server prefers, and it
    // changes both between releases. Peers with another preference must still connect,
    // which can take a second ClientHello.
    #[test]
    fn server_accepts_a_client_that_offers_x25519_first() {
        use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};

        let certs = generate_test_certs();
        let mut roots = RootCertStore::empty();
        for cert in load_certs(certs.ca_cert.path()).unwrap() {
            roots.add(cert).unwrap();
        }
        let provider = provider_with_groups(vec![X25519, SECP256R1, SECP384R1]);
        let client = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_client_auth_cert(
                load_certs(certs.client_cert.path()).unwrap(),
                load_private_key(certs.client_key.path()).unwrap(),
            )
            .unwrap();
        handshake(client, server_config(&certs));
    }

    #[test]
    fn client_connects_to_a_server_that_supports_only_x25519() {
        use rustls::crypto::ring::kx_group::X25519;

        let certs = generate_test_certs();
        let server = ServerConfig::builder_with_provider(provider_with_groups(vec![X25519]))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                load_certs(certs.server_cert.path()).unwrap(),
                load_private_key(certs.server_key.path()).unwrap(),
            )
            .unwrap();
        handshake(client_config(&certs), server);
    }
}
