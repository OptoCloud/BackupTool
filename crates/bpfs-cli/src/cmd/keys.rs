//! Signing keys. `keygen` writes key files: 64 hex characters plus a
//! newline. The private key file holds the 32-byte Ed25519 seed; `<file>.pub`
//! holds the public key. `--sign-key` also takes SSH keys and PKCS#11 URIs
//! (see `bpfs_sign`).

use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use bpfs_core::signing::{generate_signing_key, PublicKey, SnapshotSigner};
use bpfs_core::util::to_hex;
use bpfs_sign::SignerOptions;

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

/// Opens the signer for `--sign-key`: a key file, an SSH key or a PKCS#11
/// URI. Asks for a token PIN on the terminal unless the URI or
/// `BPFS_PKCS11_PIN` gives one.
pub fn open_signer(spec: &str) -> Result<Box<dyn SnapshotSigner + Send>> {
    let mut options = SignerOptions {
        interactive: true,
        ..Default::default()
    };
    if bpfs_sign::key_kind(spec)?.may_need_pin(spec) {
        options.pin = match std::env::var("BPFS_PKCS11_PIN") {
            Ok(pin) => Some(pin),
            Err(_) => Some(rpassword::prompt_password("Token PIN: ").context("reading the PIN")?),
        };
    }
    bpfs_sign::open_signer(spec, &options)
        .with_context(|| format!("opening signing key {}", bpfs_sign::redact(spec)))
}

/// `arg` is a public key (hex, an OpenSSH line or PEM) or a file holding one.
pub fn load_public_key(arg: &str) -> Result<PublicKey> {
    if let Ok(key) = PublicKey::parse(arg) {
        return Ok(key);
    }
    let text = fs::read_to_string(arg).with_context(|| format!("reading public key {arg}"))?;
    PublicKey::parse(&text).with_context(|| format!("reading public key {arg}"))
}

/// Prints the public key for a signing key, in the form `verify
/// --public-key` reads.
pub fn print_public_key(spec: &str) -> Result<()> {
    let key = bpfs_sign::public_key(spec)
        .with_context(|| format!("reading {}", bpfs_sign::redact(spec)))?;
    eprintln!("{key} public key:");
    println!("{}", key.to_text().trim_end());
    Ok(())
}

/// Lists the keys on the plugged-in PKCS#11 tokens, with the URI to pass to
/// `--sign-key`.
pub fn list_tokens(module: Option<&Path>) -> Result<()> {
    let keys = bpfs_sign::pkcs11::list_keys(module)?;
    if keys.is_empty() {
        println!("No keys found. Is the token plugged in, and does it have a key?");
        return Ok(());
    }
    for key in keys {
        println!("{} / {} ({})", key.token, key.label, key.algorithm);
        println!("  {}", key.uri);
    }
    Ok(())
}
