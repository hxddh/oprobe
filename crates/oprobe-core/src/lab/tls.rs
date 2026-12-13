//! The lab server's TLS: rustls with the crypto provider the client uses
//! ([`crate::net::tls::crypto_provider`]), so a run against `https://` pays the same TLS cost.

use std::sync::Arc;

use anyhow::{Context, Result};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

/// A TLS acceptor from a PEM certificate chain and PKCS#8 key, offering HTTP/2 and HTTP/1.1
/// (`enable_h2`) or HTTP/1.1 only.
pub(crate) fn acceptor(cert_pem: &str, key_pem: &str, enable_h2: bool) -> Result<TlsAcceptor> {
    let alpn: &[&[u8]] = if enable_h2 {
        &[b"h2", b"http/1.1"]
    } else {
        &[b"http/1.1"]
    };
    acceptor_alpn(cert_pem, key_pem, alpn)
}

/// A TLS acceptor offering exactly the `alpn` protocols (`[b"h2"]`: HTTP/2 only).
pub(crate) fn acceptor_alpn(cert_pem: &str, key_pem: &str, alpn: &[&[u8]]) -> Result<TlsAcceptor> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("failed to parse server certificate PEM")?;
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .context("failed to parse server private key PEM")?;
    let mut cfg = rustls::ServerConfig::builder_with_provider(crate::net::tls::crypto_provider())
        .with_safe_default_protocol_versions()
        .context("failed to configure server TLS versions")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("invalid server TLS certificate or private key")?;
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}
