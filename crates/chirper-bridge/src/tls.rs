//! The TLS configuration every driver's HTTP client uses.
//!
//! Certificates are checked against the Mozilla root programme bundled in `webpki-roots`, on every
//! platform. The OS verifier is never used: on Android `rustls-platform-verifier` must be
//! initialised through JNI with the application context, and without that its first call panics.

use std::sync::Arc;

use rustls::crypto::aws_lc_rs;
use rustls::{ClientConfig, RootCertStore};

/// The bundled Mozilla roots, as a root store.
pub fn root_store() -> RootCertStore {
    RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned())
}

/// A rustls client configuration: bundled roots, TLS 1.2 and 1.3 only, HTTP/1.1 ALPN (the only
/// protocol the shared client negotiates; `http2` is not enabled in this crate).
///
/// The provider is passed explicitly, so this never depends on a process-wide default and works
/// even when another crate in the build enables a second provider.
pub fn client_config() -> Result<ClientConfig, rustls::Error> {
    let mut config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_protocol_versions(rustls::DEFAULT_VERSIONS)?
        .with_root_certificates(root_store())
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_store_holds_the_bundled_mozilla_roots() {
        let roots = root_store();
        assert_eq!(roots.len(), webpki_roots::TLS_SERVER_ROOTS.len());
        assert!(
            roots.len() > 100,
            "the Mozilla root programme has over 100 roots"
        );
    }

    #[test]
    fn client_config_builds_with_tls12_and_tls13_and_http1_alpn() {
        let config = client_config().expect("the shared TLS configuration is valid");
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
        assert!(config.enable_sni);
        let versions: Vec<_> = rustls::DEFAULT_VERSIONS.iter().map(|v| v.version).collect();
        assert!(versions.contains(&rustls::ProtocolVersion::TLSv1_2));
        assert!(versions.contains(&rustls::ProtocolVersion::TLSv1_3));
        assert!(!versions.contains(&rustls::ProtocolVersion::TLSv1_1));
    }
}
