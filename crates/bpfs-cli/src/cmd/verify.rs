use anyhow::{Context, Result};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use bpfs_read::read_archive_with_monitor;
use bpfs_read::verify::{
    named_signers, signed_generation_count, verify_blob_hashes, verify_integrity, verify_signatures,
};

use super::keys::{load_public_key, security_key_signer};
use super::progress::StderrMonitor;

pub fn run(archive: &str, deep: bool, public_key: Option<&str>, security_key: bool) -> Result<()> {
    let mut key = public_key.map(load_public_key).transpose()?;
    let monitor = StderrMonitor::new();
    let file = File::open(Path::new(archive)).with_context(|| format!("opening {archive}"))?;
    let archive_data = read_archive_with_monitor(BufReader::new(file), &monitor)
        .context("archive structure is invalid")?;
    if security_key {
        key = Some(security_key_signer(&named_signers(&archive_data))?);
    }

    verify_integrity(&archive_data, &monitor).context("integrity check failed")?;
    if deep {
        verify_blob_hashes(&archive_data, &monitor).context("content check failed")?;
    }
    if let Some(key) = &key {
        verify_signatures(&archive_data, key).context("signature check failed")?;
    }
    drop(monitor);

    let total = archive_data.generations.len();
    let signatures = match (&key, signed_generation_count(&archive_data)) {
        (Some(k), _) if security_key => {
            format!(", all signed by the security key's {}", fingerprint(k))
        }
        (Some(_), _) => ", all signed by the given key".to_string(),
        (None, 0) => String::new(),
        (None, n) => format!(", {n} of {total} signed (pass --public-key to check)"),
    };
    println!(
        "OK: {total} generation(s) verified{}{signatures}",
        if deep { " (deep)" } else { "" }
    );
    Ok(())
}

/// An SSH key's SHA-256 fingerprint, or its kind for other keys.
fn fingerprint(key: &bpfs_core::signing::PublicKey) -> String {
    match key.ssh_fingerprint() {
        Some(fingerprint) => format!("key {fingerprint}"),
        None => format!("{key} key"),
    }
}
