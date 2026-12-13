//! TLS 1.2/1.3 client & server configuration: rustls with the aws-lc-rs provider — the same
//! crypto OpenDAL's default reqwest client uses, so TLS CPU cost matches production.

use std::sync::{Arc, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::{DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

static CRYPTO_PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();

/// Return the shared `rustls::crypto::CryptoProvider` (aws-lc-rs).
pub fn crypto_provider() -> Arc<CryptoProvider> {
    CRYPTO_PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .clone()
}

/// TLS client negotiation & trust options.
#[derive(Clone, Debug)]
pub struct TlsClientOptions {
    /// ALPN protocols advertised during ClientHello (e.g., `["h2", "http/1.1"]`).
    pub alpn_protocols: Vec<Vec<u8>>,
    /// Optional extra PEM certificate bundle (for private S3 / MinIO / Ceph / testbed CAs).
    pub extra_ca_pem: Option<String>,
    /// Explicitly bypass X.509 certificate verification (for local self-signed dev endpoints).
    pub insecure_skip_verify: bool,
}

impl Default for TlsClientOptions {
    fn default() -> Self {
        Self {
            alpn_protocols: vec![b"h2".to_vec(), b"http/1.1".to_vec()],
            extra_ca_pem: None,
            insecure_skip_verify: false,
        }
    }
}

#[derive(Debug)]
pub(crate) struct InsecureCertVerifier {
    pub(crate) provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for InsecureCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
