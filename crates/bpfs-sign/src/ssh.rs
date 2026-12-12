//! SSH signatures, made the way git makes SSH-signed commits: by running
//! `ssh-keygen -Y sign`. That covers every key OpenSSH can use: plain and
//! passphrase-protected key files, FIDO security keys (`ed25519-sk`,
//! `ecdsa-sk`, which ask for a touch), and keys held by `ssh-agent`.
//!
//! The program can be overridden with `BPFS_SSH_KEYGEN` (and the agent check
//! with `BPFS_SSH_ADD`).

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bpfs_core::errors::{ArchiveError, Result};
use bpfs_core::signing::{PublicKey, Signature, SnapshotSigner, SSH_NAMESPACE};
use bpfs_core::types::enums::SignatureType;
use ssh_key::encoding::Encode;
use ssh_key::{Algorithm, HashAlg, SshSig};

fn program(env: &str, default: &str) -> OsString {
    std::env::var_os(env).unwrap_or_else(|| default.into())
}

fn signing_error(message: impl Into<String>) -> ArchiveError {
    ArchiveError::Signing(message.into())
}

/// Parses one OpenSSH public key line (`ssh-ed25519 AAAA... comment`).
pub(crate) fn parse_public_key(text: &str) -> Option<ssh_key::PublicKey> {
    let text = text.trim();
    if text.lines().count() != 1 {
        return None;
    }
    ssh_key::PublicKey::from_openssh(text).ok()
}

/// The public key of an OpenSSH private key file, a public key file, or a
/// public key line. Works for passphrase-protected keys: OpenSSH stores the
/// public half unencrypted.
pub fn public_key_of(spec: &str) -> Result<ssh_key::PublicKey> {
    if let Some(key) = parse_public_key(spec) {
        return Ok(key);
    }
    let text = fs::read_to_string(spec)
        .map_err(|e| ArchiveError::InvalidKey(format!("reading {spec}: {e}")))?;
    if let Some(key) = parse_public_key(&text) {
        return Ok(key);
    }
    let private = ssh_key::PrivateKey::from_openssh(text.trim())
        .map_err(|e| ArchiveError::InvalidKey(format!("{spec}: {e}")))?;
    Ok(private.public_key().clone())
}

/// Whether an OpenSSH private key file needs a passphrase.
fn is_encrypted(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| ssh_key::PrivateKey::from_openssh(text.trim()).ok())
        .is_some_and(|key| key.is_encrypted())
}

/// Whether signing with this key needs a touch on a security key.
fn is_security_key(key: &ssh_key::PublicKey) -> bool {
    matches!(
        key.algorithm(),
        Algorithm::SkEd25519 | Algorithm::SkEcdsaSha2NistP256
    )
}

pub struct SshSigner {
    /// Passed to `ssh-keygen -f`: the private key, or with `agent` a file
    /// holding the public key.
    key_file: PathBuf,
    /// Keeps a temporary public key file alive for as long as the signer.
    _temp: Option<tempfile::NamedTempFile>,
    agent: bool,
    public: ssh_key::PublicKey,
    interactive: bool,
}

impl SshSigner {
    /// Signs with an OpenSSH private key file. `ssh-keygen` asks for its
    /// passphrase on the terminal if `interactive`, and for a touch if it is
    /// a security key.
    pub fn private_key_file(path: &Path, interactive: bool) -> Result<Self> {
        let public = public_key_of(&path.to_string_lossy())?;
        if !interactive && is_encrypted(path) {
            return Err(signing_error(format!(
                "{} is protected by a passphrase, which cannot be asked for here: \
                 load it into ssh-agent (ssh-add) and choose its .pub file instead",
                path.display()
            )));
        }
        Ok(Self {
            key_file: path.to_path_buf(),
            _temp: None,
            agent: false,
            public,
            interactive,
        })
    }

    /// Signs through `ssh-agent` with the key whose public half `spec` is
    /// (a `.pub` file or the key line). Fails now if the agent cannot be
    /// reached or does not hold the key.
    pub fn agent(spec: &str, interactive: bool) -> Result<Self> {
        let public = public_key_of(spec)?;
        check_agent_has(&public)?;
        let (key_file, temp) = if parse_public_key(spec).is_some() {
            let mut file = tempfile::Builder::new()
                .suffix(".pub")
                .tempfile()
                .map_err(|e| signing_error(format!("creating a temporary file: {e}")))?;
            let line = public
                .to_openssh()
                .map_err(|e| ArchiveError::InvalidKey(e.to_string()))?;
            writeln!(file, "{line}")
                .map_err(|e| signing_error(format!("writing a temporary file: {e}")))?;
            (file.path().to_path_buf(), Some(file))
        } else {
            (PathBuf::from(spec), None)
        };
        Ok(Self {
            key_file,
            _temp: temp,
            agent: true,
            public,
            interactive,
        })
    }

    fn run_ssh_keygen(&self, message: &Path) -> Result<()> {
        let mut cmd = Command::new(program("BPFS_SSH_KEYGEN", "ssh-keygen"));
        cmd.args(["-Y", "sign", "-n", SSH_NAMESPACE, "-f"])
            .arg(&self.key_file);
        if self.agent {
            cmd.arg("-U");
        }
        cmd.arg(message)
            .stdin(if self.interactive {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let output = cmd.output().map_err(|e| {
            signing_error(format!("running ssh-keygen: {e} (is OpenSSH installed?)"))
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(signing_error(format!(
                "ssh-keygen could not sign: {}",
                stderr.trim()
            )));
        }
        Ok(())
    }
}

impl SnapshotSigner for SshSigner {
    fn sign(&self, integrity_hash: &[u8; 32]) -> Result<Signature> {
        let dir = tempfile::tempdir()
            .map_err(|e| signing_error(format!("creating a temporary folder: {e}")))?;
        let message = dir.path().join("snapshot");
        fs::write(&message, integrity_hash)
            .map_err(|e| signing_error(format!("writing a temporary file: {e}")))?;
        self.run_ssh_keygen(&message)?;

        let mut sig_path = message.into_os_string();
        sig_path.push(".sig");
        let pem = fs::read_to_string(&sig_path)
            .map_err(|e| signing_error(format!("reading the signature from ssh-keygen: {e}")))?;
        let sig = SshSig::from_pem(pem.trim())
            .map_err(|e| signing_error(format!("ssh-keygen wrote an invalid signature: {e}")))?;
        self.public
            .verify(SSH_NAMESPACE, integrity_hash, &sig)
            .map_err(|e| signing_error(format!("ssh-keygen signed with a different key: {e}")))?;
        let bytes = sig.encode_vec().map_err(|e| signing_error(e.to_string()))?;
        Ok(Signature {
            kind: SignatureType::SshSig,
            bytes,
        })
    }

    fn public_key(&self) -> Option<PublicKey> {
        Some(PublicKey::Ssh(self.public.clone()))
    }

    fn prompt(&self) -> Option<String> {
        let fingerprint = self.public.fingerprint(HashAlg::Sha256);
        Some(if is_security_key(&self.public) {
            format!("Touch your security key to sign the snapshot ({fingerprint})")
        } else {
            format!("Signing the snapshot with SSH key {fingerprint}")
        })
    }
}

/// Checks with `ssh-add -L` that the agent holds `key`. If `ssh-add` itself
/// is missing the check is skipped, and `ssh-keygen` reports any problem.
fn check_agent_has(key: &ssh_key::PublicKey) -> Result<()> {
    let output = match Command::new(program("BPFS_SSH_ADD", "ssh-add"))
        .arg("-L")
        .stdin(Stdio::null())
        .output()
    {
        Ok(output) => output,
        Err(_) => return Ok(()),
    };
    match output.status.code() {
        Some(0) => {}
        Some(1) => {
            return Err(signing_error(
                "ssh-agent holds no keys: add the key with ssh-add first",
            ))
        }
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(signing_error(format!(
                "could not reach ssh-agent: {}",
                stderr.trim()
            )));
        }
    }
    let listed = String::from_utf8_lossy(&output.stdout);
    let found = listed
        .lines()
        .filter_map(parse_public_key)
        .any(|k| k.key_data() == key.key_data());
    if found {
        Ok(())
    } else {
        Err(signing_error(format!(
            "ssh-agent does not hold the key {}: add it with ssh-add first",
            key.fingerprint(HashAlg::Sha256)
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_key::{LineEnding, PrivateKey};

    fn ssh_keygen_available() -> bool {
        Command::new(program("BPFS_SSH_KEYGEN", "ssh-keygen"))
            .arg("-?")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    }

    #[test]
    fn public_key_of_reads_private_key_files_and_lines() {
        let dir = tempfile::tempdir().unwrap();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let path = dir.path().join("id_ed25519");
        fs::write(&path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let line = key.public_key().to_openssh().unwrap();

        let from_file = public_key_of(&path.to_string_lossy()).unwrap();
        let from_line = public_key_of(&line).unwrap();
        assert_eq!(from_file.key_data(), key.public_key().key_data());
        assert_eq!(from_line.key_data(), key.public_key().key_data());
        assert_eq!(
            crate::key_kind(&path.to_string_lossy()).unwrap(),
            crate::KeyKind::SshPrivateKey
        );
        assert_eq!(crate::key_kind(&line).unwrap(), crate::KeyKind::SshAgent);
    }

    /// Signs through the real `ssh-keygen` when it is installed.
    #[test]
    fn signs_with_ssh_keygen_and_verifies() {
        if !ssh_keygen_available() {
            eprintln!("ssh-keygen not found; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let path = dir.path().join("id_ed25519");
        fs::write(&path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let signer = SshSigner::private_key_file(&path, false).unwrap();
        let hash = [0x42u8; 32];
        let sig = match signer.sign(&hash) {
            Ok(sig) => sig,
            // Windows OpenSSH refuses key files other users can read, and a
            // temp folder may not have tight enough permissions.
            Err(e)
                if e.to_string().contains("UNPROTECTED")
                    || e.to_string().contains("bad permissions") =>
            {
                eprintln!("ssh-keygen refused the test key's permissions; skipping: {e}");
                return;
            }
            Err(e) => panic!("{e}"),
        };
        assert_eq!(sig.kind, SignatureType::SshSig);
        let public = PublicKey::parse(&key.public_key().to_openssh().unwrap()).unwrap();
        assert!(public.verify(SignatureType::SshSig as u32, &hash, &sig.bytes));
        assert!(!public.verify(SignatureType::SshSig as u32, &[0u8; 32], &sig.bytes));
    }
}
