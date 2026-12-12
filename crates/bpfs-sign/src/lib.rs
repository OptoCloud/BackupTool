//! Opens the key that signs snapshots. A key is named by one string, the same
//! in the CLI (`--sign-key`) and the GUI:
//!
//! - a **key file** made by `bpfs-cli keygen` (64 hex characters, Ed25519);
//! - a **FIDO2 security key file**, made by `bpfs-cli fido2-enroll` or
//!   `ssh-keygen -t ed25519-sk` / `ecdsa-sk`. Signed by talking to the
//!   security key directly (see [`fido2`]), with no vendor software;
//! - an **OpenSSH private key file**, e.g. `~/.ssh/id_ed25519`. Signed with
//!   `ssh-keygen -Y sign`, which asks for the passphrase itself;
//! - an **OpenSSH public key** (a `.pub` file or the `ssh-ed25519 AAAA...`
//!   line). The matching private key must be loaded in `ssh-agent` (or
//!   Pageant, 1Password, gpg-agent, ...);
//! - a **PKCS#11 URI** (RFC 7512), e.g.
//!   `pkcs11:token=YubiKey%20PIV%20%2312345678;object=Private%20key%20for%20Digital%20Signature`,
//!   for YubiKey PIV, Nitrokey, smart cards and HSMs.

use std::fs;
use std::path::Path;

use bpfs_core::errors::{ArchiveError, Result};
use bpfs_core::signing::{signing_key_from_hex, PublicKey, SnapshotSigner};

pub mod fido2;
pub mod pkcs11;
pub mod ssh;

/// Settings for opening a signer that are not part of the key string.
#[derive(Clone, Debug, Default)]
pub struct SignerOptions {
    /// PIN for a PKCS#11 token (unless the URI carries `pin-value` or
    /// `pin-source`), or for a FIDO2 security key where the system does not
    /// ask for it itself.
    pub pin: Option<String>,
    /// Whether `ssh-keygen` may ask on the terminal (for a key passphrase).
    /// The GUI has no terminal, so it uses an agent or an unencrypted key.
    pub interactive: bool,
}

/// What kind of key a `--sign-key` string names, without opening it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    /// A `bpfs-cli keygen` Ed25519 key file.
    File,
    /// An OpenSSH security key file (`ed25519-sk`, `ecdsa-sk`), signed by
    /// the security key directly.
    Fido2,
    /// An OpenSSH private key file, signed with `ssh-keygen`.
    SshPrivateKey,
    /// An OpenSSH public key, signed by `ssh-agent`.
    SshAgent,
    /// A PKCS#11 token.
    Pkcs11,
}

impl KeyKind {
    /// Whether opening this key needs a PIN that is not in the key string.
    pub fn may_need_pin(self, spec: &str) -> bool {
        match self {
            Self::Pkcs11 => !pkcs11::Pkcs11Uri::parse(spec).is_ok_and(|u| u.has_pin()),
            Self::Fido2 => {
                !fido2::system_asks_for_pin()
                    && fido2::Fido2Signer::from_file(Path::new(spec.trim()), Some(String::new()))
                        .is_ok_and(|s| s.requires_pin())
            }
            _ => false,
        }
    }
}

/// `spec` with any `pin-value` in a PKCS#11 URI replaced by `***`, for logs
/// and error messages.
pub fn redact(spec: &str) -> String {
    let Some((path, query)) = spec.split_once('?') else {
        return spec.to_string();
    };
    let query: Vec<String> = query
        .split('&')
        .map(|attr| match attr.split_once('=') {
            Some(("pin-value", _)) => "pin-value=***".to_string(),
            _ => attr.to_string(),
        })
        .collect();
    format!("{path}?{}", query.join("&"))
}

/// Works out what kind of key `spec` names. Reads the file if it is one.
pub fn key_kind(spec: &str) -> Result<KeyKind> {
    let spec = spec.trim();
    if spec.starts_with("pkcs11:") {
        return Ok(KeyKind::Pkcs11);
    }
    if ssh::parse_public_key(spec).is_some() {
        return Ok(KeyKind::SshAgent);
    }
    let text = fs::read_to_string(spec)
        .map_err(|e| ArchiveError::InvalidKey(format!("reading {}: {e}", redact(spec))))?;
    let text = text.trim();
    if signing_key_from_hex(text).is_ok() {
        Ok(KeyKind::File)
    } else if text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
        let security_key = ssh_key::PrivateKey::from_openssh(text).is_ok_and(|k| {
            matches!(
                k.algorithm(),
                ssh_key::Algorithm::SkEd25519 | ssh_key::Algorithm::SkEcdsaSha2NistP256
            )
        });
        Ok(if security_key {
            KeyKind::Fido2
        } else {
            KeyKind::SshPrivateKey
        })
    } else if ssh::parse_public_key(text).is_some() {
        Ok(KeyKind::SshAgent)
    } else {
        Err(ArchiveError::InvalidKey(format!(
            "{spec} is not a bpfs key file, an OpenSSH key or a PKCS#11 URI \
             (PEM and PuTTY private keys are not supported; use an OpenSSH key or ssh-agent)"
        )))
    }
}

/// Opens the signer `spec` names. A PKCS#11 token is logged in to here, so a
/// wrong PIN fails before any data is packed; an SSH agent is checked for
/// the key.
pub fn open_signer(spec: &str, options: &SignerOptions) -> Result<Box<dyn SnapshotSigner + Send>> {
    let spec = spec.trim();
    Ok(match key_kind(spec)? {
        KeyKind::File => {
            let text = fs::read_to_string(spec)
                .map_err(|e| ArchiveError::InvalidKey(format!("reading {spec}: {e}")))?;
            Box::new(signing_key_from_hex(&text)?)
        }
        KeyKind::Fido2 => Box::new(fido2::Fido2Signer::from_file(
            Path::new(spec),
            options.pin.clone(),
        )?),
        KeyKind::SshPrivateKey => Box::new(ssh::SshSigner::private_key_file(
            Path::new(spec),
            options.interactive,
        )?),
        KeyKind::SshAgent => Box::new(ssh::SshSigner::agent(spec, options.interactive)?),
        KeyKind::Pkcs11 => Box::new(pkcs11::Pkcs11Signer::open(
            &pkcs11::Pkcs11Uri::parse(spec)?,
            options.pin.as_deref(),
        )?),
    })
}

/// The public key matching `spec`, to give to `verify --public-key`. Needs
/// no PIN or passphrase.
pub fn public_key(spec: &str) -> Result<PublicKey> {
    let spec = spec.trim();
    match key_kind(spec)? {
        KeyKind::File => {
            let text = fs::read_to_string(spec)
                .map_err(|e| ArchiveError::InvalidKey(format!("reading {spec}: {e}")))?;
            Ok(PublicKey::Ed25519(
                signing_key_from_hex(&text)?.verifying_key(),
            ))
        }
        KeyKind::Fido2 | KeyKind::SshPrivateKey | KeyKind::SshAgent => {
            ssh::public_key_of(spec).map(PublicKey::Ssh)
        }
        KeyKind::Pkcs11 => pkcs11::public_key(&pkcs11::Pkcs11Uri::parse(spec)?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_hides_pin_values_only() {
        assert_eq!(
            redact("pkcs11:token=a?module-path=/m.so&pin-value=1234"),
            "pkcs11:token=a?module-path=/m.so&pin-value=***"
        );
        assert_eq!(redact("pkcs11:token=a"), "pkcs11:token=a");
        assert_eq!(
            redact("/home/me/.ssh/id_ed25519"),
            "/home/me/.ssh/id_ed25519"
        );
    }
}
