use rustls::crypto::CryptoProvider;

#[must_use]
pub fn crypto_provider() -> CryptoProvider {
    // ring has no post-quantum support; moving off it is a deliberate later decision.
    #[allow(deprecated)]
    rustls::crypto::ring::default_provider()
}

pub fn install_crypto_provider() {
    let _ = crypto_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_crypto_provider_is_idempotent() {
        install_crypto_provider();
        install_crypto_provider();
        assert!(CryptoProvider::get_default().is_some());
    }
}
