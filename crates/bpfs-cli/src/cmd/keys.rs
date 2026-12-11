//! Key files: 64 hex characters plus a newline. The private key file holds
//! the 32-byte Ed25519 seed; `<file>.pub` holds the public key.

use anyhow::{Context, Result};
use ed25519_dalek::{SigningKey, VerifyingKey};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use bpfs_core::signing::{generate_signing_key, signing_key_from_hex, verifying_key_from_hex};
use bpfs_core::util::to_hex;

fn public_path(private: &Path) -> PathBuf {
    let mut p = private.as_os_str().to_owned();
    p.push(".pub");
    PathBuf::from(p)
}

/// Creates `path`, failing if it exists. Private keys are owner-only on Unix.
fn write_new(path: &Path, contents: &str, private: bool) -> Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut f = opts
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(contents.as_bytes())?;
    f.sync_all()?;
    Ok(())
}

pub fn keygen(out: &str) -> Result<()> {
    let private = Path::new(out);
    let public = public_path(private);
    if public.exists() {
        anyhow::bail!("{} already exists", public.display());
    }
    let key = generate_signing_key();
    write_new(private, &format!("{}\n", to_hex(&key.to_bytes())), true)?;
    let public_hex = to_hex(key.verifying_key().as_bytes());
    if let Err(e) = write_new(&public, &format!("{public_hex}\n"), false) {
        let _ = fs::remove_file(private);
        return Err(e);
    }
    println!("private key: {} (keep it secret)", private.display());
    println!("public key:  {}", public.display());
    println!("{public_hex}");
    Ok(())
}

pub fn load_signing_key(path: &str) -> Result<SigningKey> {
    let text = fs::read_to_string(path).with_context(|| format!("reading key {path}"))?;
    signing_key_from_hex(&text).with_context(|| format!("reading key {path}"))
}

/// `arg` is either a public key file or the 64-character hex key itself.
pub fn load_verifying_key(arg: &str) -> Result<VerifyingKey> {
    if let Ok(key) = verifying_key_from_hex(arg) {
        return Ok(key);
    }
    let text = fs::read_to_string(arg).with_context(|| format!("reading public key {arg}"))?;
    verifying_key_from_hex(&text).with_context(|| format!("reading public key {arg}"))
}
