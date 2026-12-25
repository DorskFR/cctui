//! At-rest vault encryption for `cctui-server`.
//!
//! Stored format: `v1:<hex(nonce ‖ ciphertext‖tag)>` (ChaCha20-Poly1305,
//! random 12-byte nonce per value). Values without the `v1:` marker are
//! legacy XOR-hex rows and must keep decrypting (lazy migration); legacy
//! values are pure hex, so they can never collide with the prefix.
//!
//! Key: `CCTUI_VAULT_KEY`, hex-encoded, at least 32 bytes. Empty key =
//! pass-through (dev/test, or a legacy instance; see [`resolve_startup_key`]); a longer key
//! is stretched to 32 via SHA-256 so historical keys keep working.
//!
//! The variable may hold a secret ref (see `cctui_secrets::SCHEMES`). It is
//! resolved once per process and never reloaded: every stored value is
//! encrypted under the key, so swapping it at runtime would make them
//! unreadable. Rotating it is a re-encryption, not a reload.

pub mod redact;

use chacha20poly1305::aead::{Aead, Generate, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};

const V1_PREFIX: &str = "v1:";
const NONCE_LEN: usize = 12;

fn aead_key(key: &[u8]) -> Key {
    if key.len() == 32 {
        Key::try_from(key).expect("length checked")
    } else {
        Key::from(<[u8; 32]>::from(Sha256::digest(key)))
    }
}

/// AEAD-encrypt `plaintext`, producing a `v1:`-prefixed self-describing
/// string. An empty key is a pass-through.
#[must_use]
pub fn encrypt(plaintext: &str, key: &[u8]) -> String {
    if key.is_empty() {
        return plaintext.to_string();
    }
    let cipher = ChaCha20Poly1305::new(&aead_key(key));
    let nonce = Nonce::generate();
    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_bytes())
        .expect("ChaCha20-Poly1305 encryption of an in-memory buffer cannot fail");
    let mut blob = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ciphertext);
    format!("{V1_PREFIX}{}", hex::encode(blob))
}

/// Decrypt a stored value: `v1:` values via AEAD, anything else legacy XOR.
///
/// Returns `None` — with a logged error, never silent garbage — on malformed
/// input or a failed authentication tag (tampering / wrong key).
#[must_use]
pub fn decrypt(value: &str, key: &[u8]) -> Option<String> {
    if key.is_empty() {
        return Some(value.to_string());
    }
    if let Some(body) = value.strip_prefix(V1_PREFIX) {
        return decrypt_v1(body, key);
    }
    xor_deobfuscate(value, key)
}

/// Whether [`decrypt`] would open `value`, without a word in the log.
#[must_use]
pub fn opens(value: &str, key: &[u8]) -> bool {
    if key.is_empty() {
        return true;
    }
    value.strip_prefix(V1_PREFIX).map_or_else(
        || xor_deobfuscate(value, key).is_some(),
        |body| try_decrypt_v1(body, key).is_ok(),
    )
}

fn decrypt_v1(body: &str, key: &[u8]) -> Option<String> {
    match try_decrypt_v1(body, key) {
        Ok(s) => Some(s),
        Err(reason) => {
            tracing::error!("vault decrypt failed: {reason}");
            None
        }
    }
}

fn try_decrypt_v1(body: &str, key: &[u8]) -> Result<String, String> {
    let blob = hex::decode(body).map_err(|e| format!("v1 value is not valid hex: {e}"))?;
    if blob.len() <= NONCE_LEN {
        return Err("v1 value too short".to_string());
    }
    let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
    let plaintext = ChaCha20Poly1305::new(&aead_key(key))
        .decrypt(&Nonce::try_from(nonce).expect("length checked"), ciphertext)
        .map_err(|_| {
            "authentication failed (tampered value or wrong CCTUI_VAULT_KEY)".to_string()
        })?;
    String::from_utf8(plaintext).map_err(|e| format!("plaintext is not UTF-8: {e}"))
}

fn xor_deobfuscate(ciphertext: &str, key: &[u8]) -> Option<String> {
    if !ciphertext.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::new();
    for i in (0..ciphertext.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&ciphertext[i..i + 2], 16).ok()?);
    }
    let result: Vec<u8> = bytes.iter().enumerate().map(|(i, &b)| b ^ key[i % key.len()]).collect();
    String::from_utf8(result).ok()
}

#[derive(Debug)]
pub enum KeyError {
    Unset,
    InvalidHex(hex::FromHexError),
    TooShort(usize),
    /// The variable is a secret ref that did not resolve; carries the
    /// resolver's error, which names the ref and never a value.
    Ref(String),
}

pub const VAULT_KEY_ENV: &str = "CCTUI_VAULT_KEY";

/// Minimum decoded vault key length, in bytes.
pub const MIN_KEY_LEN: usize = 32;

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unset => f.write_str("CCTUI_VAULT_KEY is not set (hex-encoded 32-byte key)"),
            Self::InvalidHex(e) => write!(f, "CCTUI_VAULT_KEY is not valid hex: {e}"),
            Self::TooShort(n) => write!(
                f,
                "CCTUI_VAULT_KEY decodes to {n} bytes; at least {MIN_KEY_LEN} are required \
                 (generate one with `openssl rand -hex 32`)"
            ),
            Self::Ref(e) => write!(f, "CCTUI_VAULT_KEY: {e}"),
        }
    }
}

impl std::error::Error for KeyError {}

fn resolve_raw(
    raw: Option<String>,
    resolve: impl FnOnce(&str) -> anyhow::Result<String>,
) -> Result<Option<String>, String> {
    raw.map(|raw| resolve(&raw).map_err(|e| format!("{e:#}"))).transpose()
}

fn resolved_var() -> Result<Result<String, std::env::VarError>, KeyError> {
    static RESOLVED: std::sync::OnceLock<Result<Option<String>, String>> =
        std::sync::OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            resolve_raw(std::env::var(VAULT_KEY_ENV).ok(), cctui_secrets::resolve_blocking)
        })
        .clone()
        .map(|raw| raw.ok_or(std::env::VarError::NotPresent))
        .map_err(KeyError::Ref)
}

fn key_from_env(var: Result<String, std::env::VarError>) -> Result<Vec<u8>, KeyError> {
    let raw = var.map_err(|_| KeyError::Unset)?;
    let key = hex::decode(raw.trim()).map_err(KeyError::InvalidHex)?;
    if key.len() < MIN_KEY_LEN {
        return Err(KeyError::TooShort(key.len()));
    }
    Ok(key)
}

static WEAK_KEY_WARNED: std::sync::Once = std::sync::Once::new();

fn weak_key_from_env(var: Result<String, std::env::VarError>) -> Vec<u8> {
    match key_from_env(var.clone()) {
        Ok(key) => key,
        Err(KeyError::Unset) => Vec::new(),
        Err(KeyError::InvalidHex(e)) => {
            WEAK_KEY_WARNED.call_once(|| {
                tracing::error!(
                    "CCTUI_VAULT_KEY is set but not valid hex ({e}); falling back to pass-through \
                     — vault values will be stored UNENCRYPTED"
                );
            });
            Vec::new()
        }
        Err(e @ KeyError::TooShort(_)) => {
            WEAK_KEY_WARNED.call_once(|| tracing::error!("{e}"));
            var.ok().and_then(|raw| hex::decode(raw.trim()).ok()).unwrap_or_default()
        }
        Err(e @ KeyError::Ref(_)) => weak_key_from_ref_error(&e),
    }
}

/// Like [`vault_key`] but rejects an unset, non-hex or too-short key, so a
/// caller can fail closed instead of silently degrading to pass-through.
pub fn vault_key_checked() -> Result<Vec<u8>, KeyError> {
    key_from_env(resolved_var()?)
}

/// The hex-decoded vault key from the resolved `CCTUI_VAULT_KEY`.
///
/// Unset yields an empty key (pass-through) so non-prod builds and tests don't
/// panic. Invalid hex also degrades to pass-through, and a too-short key is
/// used as-is; both are logged at `error` — prefer [`vault_key_checked`] where
/// weak or missing encryption is unacceptable.
#[must_use]
pub fn vault_key() -> Vec<u8> {
    resolved_var().map_or_else(|e| weak_key_from_ref_error(&e), weak_key_from_env)
}

fn weak_key_from_ref_error(e: &KeyError) -> Vec<u8> {
    WEAK_KEY_WARNED.call_once(|| {
        tracing::error!(
            "{e}; falling back to pass-through — vault values will be stored UNENCRYPTED"
        );
    });
    Vec::new()
}

/// How the server may run with the configured key.
#[derive(Debug, PartialEq, Eq)]
pub enum StartupKey {
    Strong(Vec<u8>),
    /// Unset or short key kept only because the vault already holds data
    /// written under it. An unset key means pass-through (plaintext).
    Legacy(Vec<u8>, String),
}

/// Decide whether the server may start.
///
/// Invalid hex always refuses; an unset
/// or short key refuses on a fresh install but is tolerated when the vault
/// already holds data, so existing instances stay readable.
pub fn resolve_startup_key(
    var: Result<String, std::env::VarError>,
    has_encrypted_data: bool,
) -> Result<StartupKey, KeyError> {
    match key_from_env(var.clone()) {
        Ok(key) => Ok(StartupKey::Strong(key)),
        Err(e @ KeyError::InvalidHex(_)) => Err(e),
        Err(e) if !has_encrypted_data => Err(e),
        Err(e) => {
            let key = var.ok().and_then(|raw| hex::decode(raw.trim()).ok()).unwrap_or_default();
            Ok(StartupKey::Legacy(key, e.to_string()))
        }
    }
}

/// [`resolve_startup_key`] against the resolved `CCTUI_VAULT_KEY`. A ref that
/// fails to resolve refuses, whatever the vault holds.
pub fn startup_key(has_encrypted_data: bool) -> Result<StartupKey, KeyError> {
    resolve_startup_key(resolved_var()?, has_encrypted_data)
}

/// Like [`vault_key`] but panics when `CCTUI_VAULT_KEY` is unset or not valid
/// hex — for binaries that must never fall back to pass-through.
#[must_use]
pub fn vault_key_required() -> Vec<u8> {
    match vault_key_checked() {
        Ok(key) => key,
        Err(e) => panic!("{e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    fn legacy_xor_obfuscate(plaintext: &str, key: &[u8]) -> String {
        if key.is_empty() {
            return plaintext.to_string();
        }
        let mut result = String::new();
        for (i, b) in plaintext.bytes().enumerate() {
            let _ = write!(result, "{:02x}", b ^ key[i % key.len()]);
        }
        result
    }

    const KEY: &[u8] = b"test-key-32-bytes-test-key-32byt";

    #[test]
    fn aead_round_trip() {
        let secret = "sk-ant-supersecret-token";
        let enc = encrypt(secret, KEY);
        assert_ne!(enc, secret);
        assert_eq!(decrypt(&enc, KEY).as_deref(), Some(secret));
    }

    #[test]
    fn new_writes_carry_the_version_marker() {
        assert!(encrypt("x", KEY).starts_with("v1:"));
        assert!(opens(&encrypt("x", KEY), KEY));
        assert!(!opens(&encrypt("x", KEY), &[9; 32]));
    }

    #[test]
    fn nonce_is_random_per_value() {
        assert_ne!(encrypt("same", KEY), encrypt("same", KEY));
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let enc = encrypt("secret", KEY);
        let (prefix, hex_body) = enc.split_at(V1_PREFIX.len());
        let mut bytes = hex::decode(hex_body).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        let tampered = format!("{prefix}{}", hex::encode(bytes));
        assert_eq!(decrypt(&tampered, KEY), None);
    }

    #[test]
    fn wrong_key_is_rejected() {
        let enc = encrypt("secret", KEY);
        assert_eq!(decrypt(&enc, b"another-32-byte-key-another-32by"), None);
    }

    #[test]
    fn legacy_xor_values_still_read() {
        let legacy = legacy_xor_obfuscate("legacy-refresh-token", KEY);
        assert!(!legacy.starts_with("v1:"));
        assert_eq!(decrypt(&legacy, KEY).as_deref(), Some("legacy-refresh-token"));
    }

    #[test]
    fn non_32_byte_key_round_trips() {
        let key = b"short-key";
        let enc = encrypt("secret", key);
        assert_eq!(decrypt(&enc, key).as_deref(), Some("secret"));
    }

    #[test]
    fn empty_key_is_passthrough() {
        assert_eq!(encrypt("x", &[]), "x");
        assert_eq!(decrypt("x", &[]).as_deref(), Some("x"));
    }

    #[test]
    fn malformed_values_degrade_to_none() {
        assert_eq!(decrypt("abc", KEY), None);
        assert_eq!(decrypt("zz", KEY), None);
        assert_eq!(decrypt("v1:zz", KEY), None);
        assert_eq!(decrypt("v1:00ff", KEY), None);
    }

    #[test]
    fn key_from_env_unset_is_error() {
        assert!(matches!(key_from_env(Err(std::env::VarError::NotPresent)), Err(KeyError::Unset)));
    }

    #[test]
    fn key_from_env_invalid_hex_is_error() {
        assert!(matches!(key_from_env(Ok("nothex-zz".to_owned())), Err(KeyError::InvalidHex(_))));
    }

    #[test]
    fn key_from_env_valid_hex_decodes() {
        let hex = "00ff".repeat(16);
        assert_eq!(key_from_env(Ok(hex.clone())).unwrap(), hex::decode(hex).unwrap());
    }

    #[test]
    fn key_from_env_empty_is_error() {
        assert!(matches!(key_from_env(Ok(String::new())), Err(KeyError::TooShort(0))));
    }

    #[test]
    fn key_from_env_one_byte_is_error() {
        assert!(matches!(key_from_env(Ok("00".to_owned())), Err(KeyError::TooShort(1))));
        assert!(matches!(key_from_env(Ok("00".repeat(31))), Err(KeyError::TooShort(31))));
    }

    fn unset() -> Result<String, std::env::VarError> {
        Err(std::env::VarError::NotPresent)
    }

    #[test]
    fn startup_invalid_hex_refuses_even_with_data() {
        assert!(matches!(
            resolve_startup_key(Ok("zz".to_owned()), true),
            Err(KeyError::InvalidHex(_))
        ));
        assert!(matches!(
            resolve_startup_key(Ok("zz".to_owned()), false),
            Err(KeyError::InvalidHex(_))
        ));
    }

    #[test]
    fn startup_short_key_with_data_runs_legacy() {
        let got = resolve_startup_key(Ok("00ff".to_owned()), true).unwrap();
        assert!(matches!(got, StartupKey::Legacy(ref k, _) if k == &[0x00, 0xff]));
    }

    #[test]
    fn startup_short_key_fresh_install_refuses() {
        assert!(matches!(
            resolve_startup_key(Ok("00ff".to_owned()), false),
            Err(KeyError::TooShort(2))
        ));
    }

    #[test]
    fn startup_unset_with_data_runs_passthrough() {
        let got = resolve_startup_key(unset(), true).unwrap();
        assert!(matches!(got, StartupKey::Legacy(ref k, _) if k.is_empty()));
    }

    #[test]
    fn startup_unset_fresh_install_refuses() {
        assert!(matches!(resolve_startup_key(unset(), false), Err(KeyError::Unset)));
    }

    #[test]
    fn startup_good_key_is_strong() {
        let hex = "ab".repeat(32);
        for has_data in [true, false] {
            assert_eq!(
                resolve_startup_key(Ok(hex.clone()), has_data).unwrap(),
                StartupKey::Strong(hex::decode(&hex).unwrap())
            );
        }
    }

    struct Refs {
        rt: tokio::runtime::Runtime,
        fixture: cctui_secrets::testing::Fixture,
    }

    impl Refs {
        fn start() -> Self {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let fixture = rt.block_on(cctui_secrets::testing::Fixture::start());
            Self { rt, fixture }
        }

        fn resolve(&self, raw: &str) -> Result<Result<String, std::env::VarError>, KeyError> {
            resolve_raw(Some(raw.to_owned()), |r| {
                self.rt.block_on(cctui_secrets::resolve_value(self.fixture.engines(), r))
            })
            .map(|v| v.ok_or(std::env::VarError::NotPresent))
            .map_err(KeyError::Ref)
        }
    }

    #[test]
    fn vault_key_resolves_from_every_ref_kind_and_passes_the_startup_check() {
        let refs = Refs::start();
        let hex = "cd".repeat(32);
        refs.fixture.set("vault-key", &hex);
        for kind in cctui_secrets::testing::KINDS {
            let var = refs.resolve(&refs.fixture.reference(kind, "vault-key")).unwrap();
            assert_eq!(var.as_deref(), Ok(hex.as_str()), "{kind}");
            assert_eq!(
                resolve_startup_key(var, false).unwrap(),
                StartupKey::Strong(hex::decode(&hex).unwrap()),
                "{kind}"
            );
        }
    }

    #[test]
    fn weak_key_behind_a_ref_is_still_refused_on_a_fresh_install() {
        let refs = Refs::start();
        refs.fixture.set("short-key", "00ff");
        refs.fixture.set("not-hex", "zz");
        for kind in cctui_secrets::testing::KINDS {
            let short = refs.resolve(&refs.fixture.reference(kind, "short-key")).unwrap();
            assert!(
                matches!(resolve_startup_key(short.clone(), false), Err(KeyError::TooShort(2))),
                "{kind}"
            );
            let legacy = resolve_startup_key(short, true).unwrap();
            assert!(matches!(legacy, StartupKey::Legacy(ref k, _) if k == &[0x00, 0xff]), "{kind}");
            let bad = refs.resolve(&refs.fixture.reference(kind, "not-hex")).unwrap();
            let refused = resolve_startup_key(bad, true);
            assert!(matches!(refused, Err(KeyError::InvalidHex(_))), "{kind}");
        }
    }

    #[test]
    fn unresolvable_ref_names_the_variable_and_ref_never_a_value() {
        let refs = Refs::start();
        refs.fixture.set("other-key", &"ef".repeat(32));
        for kind in cctui_secrets::testing::KINDS {
            let reference = refs.fixture.reference(kind, "missing-key");
            let err = refs.resolve(&reference).unwrap_err();
            let msg = err.to_string();
            assert!(msg.starts_with("CCTUI_VAULT_KEY: "), "{kind}: {msg}");
            let shown = cctui_secrets::SecretRef::parse(&reference).unwrap().to_string();
            assert!(msg.contains(&shown), "{kind}: {msg}");
            assert!(!msg.contains(&"ef".repeat(32)), "{kind}: {msg}");
        }
    }

    #[test]
    fn literal_and_unset_keys_resolve_unchanged() {
        let refs = Refs::start();
        let hex = "ab".repeat(32);
        assert_eq!(refs.resolve(&hex).unwrap().as_deref(), Ok(hex.as_str()));
        assert_eq!(refs.resolve(&format!("literal:{hex}")).unwrap().as_deref(), Ok(hex.as_str()));
        let unset = resolve_raw(None, |_| unreachable!("nothing to resolve")).unwrap();
        assert_eq!(unset, None);
    }

    #[test]
    fn weak_key_keeps_its_bytes_for_non_server_callers() {
        assert_eq!(weak_key_from_env(Ok("00ff".to_owned())), vec![0x00, 0xff]);
        assert!(weak_key_from_env(Ok(String::new())).is_empty());
        assert!(weak_key_from_env(Err(std::env::VarError::NotPresent)).is_empty());
    }
}
