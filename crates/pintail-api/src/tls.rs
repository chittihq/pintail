//! Which cryptography the process's TLS clients use.
//!
//! The dependencies bring two implementations between them, and the `MySQL`
//! client takes the process's default: with two and none chosen, it panics on
//! its first encrypted connection.

/// Chooses the implementation for every TLS client that does not name its
/// own. Only the first choice in a process counts, so calling this again, or
/// after an embedding program made its own, changes nothing.
///
/// `aws-lc-rs` is what object storage always used, and it offers everything
/// `ring` does. The wire server's TLS names `ring` itself.
pub fn install_tls_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use rustls::crypto::{CryptoProvider, ring};

    /// As the `MySQL` client builds its configuration when it connects.
    #[test]
    fn a_source_connection_finds_a_provider_whoever_comes_first() {
        crate::dsn::source_opts("mysql://app@127.0.0.1:3306/app?require_ssl=true").expect("DSN");
        let _ = rustls::ClientConfig::builder();
        super::install_tls_provider();
        super::install_tls_provider();
    }

    /// The exporters and the sign-in client used `ring` before a default was
    /// chosen. A peer they could talk to then, they still can.
    #[test]
    fn the_default_offers_all_that_ring_does() {
        super::install_tls_provider();
        let chosen = CryptoProvider::get_default().expect("a default");
        let before = ring::default_provider();
        for suite in &before.cipher_suites {
            let offered = chosen
                .cipher_suites
                .iter()
                .any(|other| other.suite() == suite.suite());
            assert!(offered, "{suite:?}");
        }
        for group in &before.kx_groups {
            let offered = chosen
                .kx_groups
                .iter()
                .any(|other| other.name() == group.name());
            assert!(offered, "{group:?}");
        }
        let schemes = chosen.signature_verification_algorithms.supported_schemes();
        for scheme in before.signature_verification_algorithms.supported_schemes() {
            assert!(schemes.contains(&scheme), "{scheme:?}");
        }
    }
}
