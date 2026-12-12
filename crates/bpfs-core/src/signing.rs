//! Snapshot signatures, so `bpfs-pack` and `bpfs-read` agree on exactly what
//! gets signed and how it is checked. Every signature covers the 32-byte
//! generation `integrity_hash`. The signature types stored in an archive:
//!
//! | Type | Name       | Signature bytes                                               |
//! | ---- | ---------- | ------------------------------------------------------------- |
//! | 1    | Ed25519    | 64-byte Ed25519 signature of `integrity_hash`                 |
//! | 2    | SshSig     | OpenSSH `SSHSIG` blob (binary), namespace [`SSH_NAMESPACE`]   |
//! | 3    | EcdsaP256  | 64-byte `r‖s` ECDSA P-256 signature, SHA-256 of the hash      |
//! | 4    | EcdsaP384  | 96-byte `r‖s` ECDSA P-384 signature, SHA-384 of the hash      |
//!
//! File keys are exchanged as 64 hex characters: the 32-byte Ed25519 private
//! key seed, or the 32-byte public key. Public keys may also be an OpenSSH
//! public key line (`ssh-ed25519 AAAA...`, `sk-ssh-ed25519@openssh.com ...`)
//! or a PEM `PUBLIC KEY` block (Ed25519, P-256 or P-384), which is what
//! hardware tokens usually export.

use std::fmt;

use ed25519_dalek::pkcs8::{DecodePublicKey, EncodePublicKey};
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use ssh_key::encoding::Decode;

use crate::errors::{ArchiveError, Result};
use crate::types::enums::SignatureType;

pub const SIGNATURE_SIZE: usize = 64;

/// The namespace of SSH signatures, as passed to `ssh-keygen -Y sign -n`. It
/// keeps a snapshot signature from being valid for anything else (a git
/// commit, a file) and the other way round.
pub const SSH_NAMESPACE: &str = "bpfs";

/// A signature ready to be stored in a generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub kind: SignatureType,
    pub bytes: Vec<u8>,
}

/// Something that can sign a snapshot: a key file, an SSH key or agent, or a
/// hardware token. Signing happens once per snapshot, after all its data has
/// been written, and may block until the user touches a security key.
pub trait SnapshotSigner: Sync {
    fn sign(&self, integrity_hash: &[u8; 32]) -> Result<Signature>;

    /// The matching public key, used to warn when an archive's earlier
    /// snapshots were signed by a different key.
    fn public_key(&self) -> Option<PublicKey>;

    /// Shown to the user right before signing, e.g. "Touch your security key".
    fn prompt(&self) -> Option<String> {
        None
    }
}

impl SnapshotSigner for SigningKey {
    fn sign(&self, integrity_hash: &[u8; 32]) -> Result<Signature> {
        Ok(Signature {
            kind: SignatureType::Ed25519,
            bytes: sign_integrity_hash(self, integrity_hash).to_vec(),
        })
    }

    fn public_key(&self) -> Option<PublicKey> {
        Some(PublicKey::Ed25519(self.verifying_key()))
    }
}

pub fn sign_integrity_hash(key: &SigningKey, integrity_hash: &[u8; 32]) -> [u8; SIGNATURE_SIZE] {
    Signer::sign(key, integrity_hash).to_bytes()
}

pub fn verify_integrity_hash(
    key: &VerifyingKey,
    integrity_hash: &[u8; 32],
    signature: &[u8],
) -> bool {
    let Ok(sig_bytes) = <[u8; SIGNATURE_SIZE]>::try_from(signature) else {
        return false;
    };
    let signature = ed25519_dalek::Signature::from_bytes(&sig_bytes);
    key.verify(integrity_hash, &signature).is_ok()
}

/// A key that snapshot signatures are checked against.
#[derive(Clone, Debug)]
pub enum PublicKey {
    Ed25519(VerifyingKey),
    EcdsaP256(p256::ecdsa::VerifyingKey),
    EcdsaP384(p384::ecdsa::VerifyingKey),
    Ssh(ssh_key::PublicKey),
}

impl PublicKey {
    /// Parses 64 hex characters (Ed25519), an OpenSSH public key line, or a
    /// PEM `PUBLIC KEY` block. Surrounding whitespace is ignored.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.starts_with("-----BEGIN") {
            if let Ok(key) = VerifyingKey::from_public_key_pem(text) {
                return Ok(Self::Ed25519(key));
            }
            if let Ok(key) = p256::ecdsa::VerifyingKey::from_public_key_pem(text) {
                return Ok(Self::EcdsaP256(key));
            }
            if let Ok(key) = p384::ecdsa::VerifyingKey::from_public_key_pem(text) {
                return Ok(Self::EcdsaP384(key));
            }
            return Err(ArchiveError::InvalidKey(
                "PEM public key is not Ed25519, ECDSA P-256 or ECDSA P-384".into(),
            ));
        }
        if text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return verifying_key_from_hex(text).map(Self::Ed25519);
        }
        if let Ok(key) = ssh_key::PublicKey::from_openssh(text) {
            return Ok(Self::Ssh(key));
        }
        Err(ArchiveError::InvalidKey(
            "expected 64 hex characters, an OpenSSH public key or a PEM public key".into(),
        ))
    }

    /// The key in the form [`PublicKey::parse`] reads back: hex for Ed25519,
    /// PEM for ECDSA, an OpenSSH line for SSH keys.
    pub fn to_text(&self) -> String {
        let pem = |r: std::result::Result<String, _>| {
            r.unwrap_or_else(|e: ed25519_dalek::pkcs8::spki::Error| format!("<{e}>"))
        };
        match self {
            Self::Ed25519(k) => crate::util::to_hex(k.as_bytes()),
            Self::EcdsaP256(k) => pem(k.to_public_key_pem(Default::default())),
            Self::EcdsaP384(k) => pem(k.to_public_key_pem(Default::default())),
            Self::Ssh(k) => k.to_openssh().unwrap_or_else(|e| format!("<{e}>")),
        }
    }

    /// Whether `signature` of `signature_type` is a valid signature of
    /// `integrity_hash` by this key. A type this key cannot make is never
    /// valid.
    pub fn verify(&self, signature_type: u32, integrity_hash: &[u8; 32], signature: &[u8]) -> bool {
        let Ok(kind) = SignatureType::try_from(signature_type) else {
            return false;
        };
        match (self, kind) {
            (Self::Ed25519(k), SignatureType::Ed25519) => {
                verify_integrity_hash(k, integrity_hash, signature)
            }
            (Self::EcdsaP256(k), SignatureType::EcdsaP256) => {
                p256::ecdsa::Signature::from_slice(signature)
                    .is_ok_and(|s| k.verify(integrity_hash, &s.normalize_s()).is_ok())
            }
            (Self::EcdsaP384(k), SignatureType::EcdsaP384) => {
                p384::ecdsa::Signature::from_slice(signature)
                    .is_ok_and(|s| k.verify(integrity_hash, &s.normalize_s()).is_ok())
            }
            (Self::Ssh(k), SignatureType::SshSig) => {
                let Ok(mut decoder) = ssh_key::encoding::Decoder::from_bytes(signature) else {
                    return false;
                };
                let Ok(sig) = ssh_key::SshSig::decode(&mut decoder) else {
                    return false;
                };
                k.verify(SSH_NAMESPACE, integrity_hash, &sig).is_ok()
            }
            _ => false,
        }
    }
}

impl PublicKey {
    /// The OpenSSH SHA-256 fingerprint (`SHA256:...`) of an SSH key.
    pub fn ssh_fingerprint(&self) -> Option<String> {
        match self {
            Self::Ssh(k) => Some(k.fingerprint(ssh_key::HashAlg::Sha256).to_string()),
            _ => None,
        }
    }

    /// The public key an SSH signature names as its signer. Every `SSHSIG`
    /// carries one, but it proves nothing by itself: whoever made the
    /// signature chose it. Trust it only once something else vouches for
    /// it, e.g. a security key proving it holds the private half.
    pub fn named_in_signature(signature_type: u32, signature: &[u8]) -> Option<PublicKey> {
        if signature_type != SignatureType::SshSig as u32 {
            return None;
        }
        let mut decoder = ssh_key::encoding::Decoder::from_bytes(signature).ok()?;
        let sig = ssh_key::SshSig::decode(&mut decoder).ok()?;
        Some(Self::Ssh(ssh_key::PublicKey::new(
            sig.public_key().clone(),
            "",
        )))
    }
}

impl fmt::Display for PublicKey {
    /// A short description such as "Ed25519" or "SSH sk-ssh-ed25519@openssh.com".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ed25519(_) => f.write_str("Ed25519"),
            Self::EcdsaP256(_) => f.write_str("ECDSA P-256"),
            Self::EcdsaP384(_) => f.write_str("ECDSA P-384"),
            Self::Ssh(k) => write!(f, "SSH {}", k.algorithm()),
        }
    }
}

/// A new random signing key from the operating system's secure RNG.
pub fn generate_signing_key() -> SigningKey {
    SigningKey::generate(&mut rand::rng())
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
    use crate::util::to_hex;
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

    #[test]
    fn file_key_signer_verifies_through_public_key() {
        let key = generate_signing_key();
        let hash = [3u8; 32];
        let sig = SnapshotSigner::sign(&key, &hash).unwrap();
        assert_eq!(sig.kind, SignatureType::Ed25519);
        let public = PublicKey::parse(&to_hex(key.verifying_key().as_bytes())).unwrap();
        assert!(public.verify(1, &hash, &sig.bytes));
        assert!(!public.verify(1, &[4u8; 32], &sig.bytes));
        assert!(!public.verify(3, &hash, &sig.bytes), "wrong type must fail");
    }

    #[test]
    fn ed25519_pem_public_key_parses_to_the_same_key() {
        let key = generate_signing_key();
        let pem = key
            .verifying_key()
            .to_public_key_pem(Default::default())
            .unwrap();
        let PublicKey::Ed25519(parsed) = PublicKey::parse(&pem).unwrap() else {
            panic!("expected Ed25519");
        };
        assert_eq!(parsed, key.verifying_key());
    }

    #[test]
    fn ecdsa_p256_signatures_verify() {
        use p256::ecdsa::signature::Signer as _;
        use p256::elliptic_curve::Generate;
        let key = p256::ecdsa::SigningKey::generate_from_rng(&mut rand::rng());
        let hash = [9u8; 32];
        let sig: p256::ecdsa::Signature = key.sign(&hash);
        let pem = key
            .verifying_key()
            .to_public_key_pem(Default::default())
            .unwrap();
        let public = PublicKey::parse(&pem).unwrap();
        assert!(matches!(public, PublicKey::EcdsaP256(_)));
        assert!(public.verify(3, &hash, &sig.to_bytes()));
        assert!(!public.verify(3, &[1u8; 32], &sig.to_bytes()));
        assert_eq!(
            PublicKey::parse(&public.to_text()).unwrap().to_text(),
            public.to_text()
        );
    }

    #[test]
    fn ecdsa_p384_signatures_verify() {
        use p384::ecdsa::signature::Signer as _;
        use p384::elliptic_curve::Generate;
        let key = p384::ecdsa::SigningKey::generate_from_rng(&mut rand::rng());
        let hash = [9u8; 32];
        let sig: p384::ecdsa::Signature = key.sign(&hash);
        let public = PublicKey::EcdsaP384(*key.verifying_key());
        assert!(public.verify(4, &hash, &sig.to_bytes()));
        assert!(!public.verify(3, &hash, &sig.to_bytes()));
    }

    #[test]
    fn ssh_signatures_verify_with_namespace_and_key() {
        use ssh_key::encoding::Encode;
        use ssh_key::{Algorithm, HashAlg, PrivateKey, SshSig};
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let hash = [5u8; 32];
        let sig = SshSig::sign(&key, SSH_NAMESPACE, HashAlg::Sha512, &hash).unwrap();
        let bytes = sig.encode_vec().unwrap();
        let line = key.public_key().to_openssh().unwrap();
        let public = PublicKey::parse(&line).unwrap();
        assert!(public.verify(2, &hash, &bytes));
        assert!(!public.verify(2, &[6u8; 32], &bytes));

        let other_ns = SshSig::sign(&key, "git", HashAlg::Sha512, &hash).unwrap();
        assert!(!public.verify(2, &hash, &other_ns.encode_vec().unwrap()));

        let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let other_public = PublicKey::Ssh(other.public_key().clone());
        assert!(!other_public.verify(2, &hash, &bytes));

        let named = PublicKey::named_in_signature(2, &bytes).unwrap();
        assert_eq!(named.to_text(), public.to_text());
        assert!(PublicKey::named_in_signature(1, &bytes).is_none());
        assert!(PublicKey::named_in_signature(2, b"garbage").is_none());
    }

    #[test]
    fn unknown_public_key_text_is_rejected() {
        assert!(PublicKey::parse("hello").is_err());
        assert!(
            PublicKey::parse("-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----").is_err()
        );
    }
}
