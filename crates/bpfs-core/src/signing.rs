//! Thin wrapper around Ed25519 so `bpfs-pack` and `bpfs-read` agree on exactly
//! what gets signed/verified: the 32-byte generation `integrity_hash`.
//!
//! Keys are exchanged as 64 hex characters: the 32-byte private key seed, or
//! the 32-byte public key.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

use crate::errors::{ArchiveError, Result};

pub const SIGNATURE_SIZE: usize = 64;
pub const PUBLIC_KEY_SIZE: usize = 32;

pub fn sign_integrity_hash(key: &SigningKey, integrity_hash: &[u8; 32]) -> [u8; SIGNATURE_SIZE] {
    key.sign(integrity_hash).to_bytes()
}

pub fn verify_integrity_hash(
    key: &VerifyingKey,
    integrity_hash: &[u8; 32],
    signature: &[u8],
) -> bool {
    let Ok(sig_bytes) = <[u8; SIGNATURE_SIZE]>::try_from(signature) else {
        return false;
    };
    let signature = Signature::from_bytes(&sig_bytes);
    key.verify(integrity_hash, &signature).is_ok()
}

/// A new random signing key from the operating system's secure RNG.
pub fn generate_signing_key() -> SigningKey {
    SigningKey::generate(&mut rand::rng())
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses exactly 32 bytes of hex, ignoring surrounding whitespace.
fn key_bytes_from_hex(text: &str) -> Result<[u8; 32]> {
    let text = text.trim();
    let invalid = || ArchiveError::InvalidKey("expected 64 hexadecimal characters".into());
    if text.len() != 64 || !text.is_ascii() {
        return Err(invalid());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(|_| invalid())?;
    }
    Ok(out)
}

pub fn signing_key_from_hex(text: &str) -> Result<SigningKey> {
    Ok(SigningKey::from_bytes(&key_bytes_from_hex(text)?))
}

pub fn verifying_key_from_hex(text: &str) -> Result<VerifyingKey> {
    VerifyingKey::from_bytes(&key_bytes_from_hex(text)?)
        .map_err(|_| ArchiveError::InvalidKey("not a valid Ed25519 public key".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn keys_roundtrip_through_hex() {
        let key = generate_signing_key();
        let private = to_hex(&key.to_bytes());
        let public = to_hex(key.verifying_key().as_bytes());
        assert_eq!(private.len(), 64);
        assert_eq!(signing_key_from_hex(&format!("{private}\n")).unwrap(), key);
        assert_eq!(
            verifying_key_from_hex(&public).unwrap(),
            key.verifying_key()
        );
    }

    #[test]
    fn malformed_hex_keys_are_rejected() {
        assert!(signing_key_from_hex("abc").is_err());
        assert!(signing_key_from_hex(&"zz".repeat(32)).is_err());
        assert!(verifying_key_from_hex(&"0".repeat(66)).is_err());
        assert!(signing_key_from_hex(&"é".repeat(32)).is_err());
    }

    #[test]
    fn sign_then_verify_succeeds() {
        let key = SigningKey::generate(&mut rand::rng());
        let hash = [7u8; 32];
        let sig = sign_integrity_hash(&key, &hash);
        assert!(verify_integrity_hash(&key.verifying_key(), &hash, &sig));
    }

    #[test]
    fn tampered_hash_fails_verification() {
        let key = SigningKey::generate(&mut rand::rng());
        let hash = [7u8; 32];
        let sig = sign_integrity_hash(&key, &hash);
        let tampered = [8u8; 32];
        assert!(!verify_integrity_hash(
            &key.verifying_key(),
            &tampered,
            &sig
        ));
    }

    #[test]
    fn wrong_key_fails_verification() {
        let key = SigningKey::generate(&mut rand::rng());
        let other = SigningKey::generate(&mut rand::rng());
        let hash = [7u8; 32];
        let sig = sign_integrity_hash(&key, &hash);
        assert!(!verify_integrity_hash(&other.verifying_key(), &hash, &sig));
    }

    #[test]
    fn malformed_signature_bytes_rejected() {
        let key = SigningKey::generate(&mut rand::rng());
        let hash = [7u8; 32];
        assert!(!verify_integrity_hash(
            &key.verifying_key(),
            &hash,
            &[0u8; 10]
        ));
    }
}
