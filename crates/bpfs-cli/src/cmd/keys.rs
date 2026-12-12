//! Signing keys. `keygen` writes key files: 64 hex characters plus a
//! newline. The private key file holds the 32-byte Ed25519 seed; `<file>.pub`
//! holds the public key. `--sign-key` also takes SSH keys and PKCS#11 URIs
//! (see `bpfs_sign`), and
//! `fido2-enroll` makes a key on a FIDO2 security key.

use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use bpfs_core::signing::{generate_signing_key, PublicKey, SnapshotSigner};
use bpfs_core::util::to_hex;
use bpfs_sign::fido2::{self, EnrollOptions, Fido2Algorithm};
use bpfs_sign::{KeyKind, SignerOptions};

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

/// A PIN from the environment variable `env`, or asked for on the terminal.
fn read_pin(env: &str, prompt: &str) -> Result<String> {
    match std::env::var(env) {
        Ok(pin) => Ok(pin),
        Err(_) => rpassword::prompt_password(prompt).context("reading the PIN"),
    }
}

/// Opens the signer for `--sign-key`: a key file, an SSH key, a FIDO2
/// security key file or a PKCS#11 URI. Asks for a PIN on the terminal when
/// one is needed, unless the URI, `BPFS_PKCS11_PIN` or `BPFS_FIDO2_PIN`
/// gives it.
pub fn open_signer(spec: &str) -> Result<Box<dyn SnapshotSigner + Send>> {
    let mut options = SignerOptions {
        interactive: true,
        ..Default::default()
    };
    let kind = bpfs_sign::key_kind(spec)?;
    if kind.may_need_pin(spec) {
        options.pin = Some(match kind {
            KeyKind::Fido2 => read_pin("BPFS_FIDO2_PIN", "Security key PIN: ")?,
            _ => read_pin("BPFS_PKCS11_PIN", "Token PIN: ")?,
        });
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

/// Asks the plugged-in security key which of `candidates` (the signers an
/// archive names) it holds. See `fido2::find_held_key`.
pub fn security_key_signer(candidates: &[PublicKey]) -> Result<PublicKey> {
    let pin = if !fido2::system_asks_for_pin() && fido2::device_has_pin()? {
        Some(read_pin("BPFS_FIDO2_PIN", "Security key PIN: ")?)
    } else {
        None
    };
    eprintln!("Touch your security key to show it holds the archive's signing key...");
    Ok(fido2::find_held_key(candidates, pin.as_deref())?)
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

/// Makes a new key on a FIDO2 security key and writes `out` (the key
/// handle, an OpenSSH `-sk` key file) and `out.pub`.
pub fn fido2_enroll(
    out: &str,
    algorithm: Fido2Algorithm,
    require_pin: bool,
    resident: bool,
) -> Result<()> {
    let path = Path::new(out);
    for p in [path.to_path_buf(), public_path(path)] {
        if p.exists() {
            anyhow::bail!("{} already exists", p.display());
        }
    }
    let mut options = EnrollOptions {
        algorithm,
        require_pin,
        resident,
        comment: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        ..Default::default()
    };
    if !fido2::system_asks_for_pin() && (require_pin || fido2::device_has_pin()?) {
        options.pin = Some(read_pin("BPFS_FIDO2_PIN", "Security key PIN: ")?);
    }
    if resident {
        eprintln!(
            "The key will be stored on the security key, so `verify --security-key` can find it."
        );
    }
    eprintln!("Touch your security key to make the new key...");
    let key = fido2::enroll(&options)?;
    let public = fido2::write_key_files(&key, path)?;
    println!(
        "key file:   {} (use it with --sign-key; it only works with this security key)",
        path.display()
    );
    println!("public key: {}", public.display());
    println!("{}", key.public_key().to_openssh()?);
    Ok(())
}
