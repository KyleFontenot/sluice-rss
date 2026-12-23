//! Password hashing (Argon2id) and API tokens.
//!
//! Tokens are 32 random bytes, shown to the client once as `slc_` plus
//! base64url. Only their SHA-256 is stored: they are high-entropy, so a slow
//! hash adds nothing, and lookups stay a single indexed query.

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

pub const TOKEN_PREFIX: &str = "slc_";

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("password hashing failed: {0}")]
    Hash(String),
    #[error("random number generator failed: {0}")]
    Random(String),
}

fn random_bytes<const N: usize>() -> Result<[u8; N], AuthError> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).map_err(|e| AuthError::Random(e.to_string()))?;
    Ok(buf)
}

/// Hashes a password with Argon2id and a random salt. CPU-heavy: call it from
/// a blocking task.
pub fn hash_password(password: &str) -> Result<String, AuthError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| AuthError::Hash(e.to_string()))
}

/// Checks a password against a stored hash. CPU-heavy: call it from a
/// blocking task. A malformed stored hash counts as a mismatch.
pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    PasswordHash::new(stored_hash)
        .map(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
        .unwrap_or(false)
}

/// A freshly minted token: the plaintext for the client, the hash for storage.
pub struct NewToken {
    pub plaintext: String,
    pub hash: String,
}

pub fn new_token() -> Result<NewToken, AuthError> {
    new_prefixed_token(TOKEN_PREFIX)
}

/// Prefix of newsletter inbound secrets (see [`new_inbound_secret`]).
pub const INBOUND_SECRET_PREFIX: &str = "sli_";

/// A secret for the inbound email endpoint. Same strength and storage as an
/// API token, but a different prefix (and table): it can't be used as one.
pub fn new_inbound_secret() -> Result<NewToken, AuthError> {
    new_prefixed_token(INBOUND_SECRET_PREFIX)
}

/// Prefix of webhook tokens (see [`new_webhook_token`]).
pub const WEBHOOK_TOKEN_PREFIX: &str = "slh_";

/// A token for an event channel's webhook address. Same strength and
/// storage as an API token, but a different prefix: it can't be used as one.
pub fn new_webhook_token() -> Result<NewToken, AuthError> {
    new_prefixed_token(WEBHOOK_TOKEN_PREFIX)
}

fn new_prefixed_token(prefix: &str) -> Result<NewToken, AuthError> {
    let plaintext = format!("{prefix}{}", URL_SAFE_NO_PAD.encode(random_bytes::<32>()?));
    let hash = hash_token(&plaintext);
    Ok(NewToken { plaintext, hash })
}

/// Compares two byte strings in time that depends only on their lengths.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn hash_token(plaintext: &str) -> String {
    hex::encode(Sha256::digest(plaintext.as_bytes()))
}

/// Hex SHA-256 of arbitrary text, used for entry hashes in compat APIs.
pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_round_trip() {
        let hash = hash_password("correct horse").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse", &hash));
        assert!(!verify_password("wrong", &hash));
        assert!(!verify_password("correct horse", "not a hash"));
    }

    #[test]
    fn tokens_are_unique_and_hash_consistently() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert!(a.plaintext.starts_with(TOKEN_PREFIX));
        assert_ne!(a.plaintext, b.plaintext);
        assert_eq!(hash_token(&a.plaintext), a.hash);
        assert_eq!(a.hash.len(), 64);
    }
}
