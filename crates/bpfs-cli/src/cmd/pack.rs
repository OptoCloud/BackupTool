use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ed25519_dalek::SigningKey;

use bpfs_core::append::AppendPoint;
use bpfs_core::progress::Monitor;
use bpfs_core::signing::verify_integrity_hash;
use bpfs_core::types::enums::CompressionType;
use bpfs_core::util::to_hex;
use bpfs_pack::pack::{pack_into_file, PackOptions};
use bpfs_pack::policy::compression::DefaultCompressionPolicy;
use bpfs_pack::scan::exclude::ExcludeRules;
use bpfs_read::verify::signed_generation_count;
use bpfs_read::{read_archive_with_monitor, Archive};

use super::keys::load_signing_key;
use super::progress::StderrMonitor;

/// Warns when the new snapshot would make the archive fail `verify
/// --public-key`: unsigned after signed snapshots, or signed with a different
/// key than earlier ones.
fn warn_about_signatures<R>(archive: &Archive<R>, key: Option<&SigningKey>, monitor: &dyn Monitor) {
    match key {
        None => {
            let signed = signed_generation_count(archive);
            if signed > 0 {
                monitor.log(&format!(
                    "Warning: {signed} earlier snapshot(s) are signed but this one will not be \
                     (pass --sign-key)"
                ));
            }
        }
        Some(key) => {
            let public = key.verifying_key();
            let other_key = archive.generations.iter().any(|g| {
                g.signature_type != 0
                    && !verify_integrity_hash(&public, &g.integrity_hash, &g.signature)
            });
            if other_key {
                monitor.log("Warning: earlier snapshots are signed with a different key");
            }
        }
    }
}

pub fn run(
    src: &str,
    out: &str,
    final_hash: bool,
    compression: CompressionType,
    sign_key: Option<&str>,
    exclude: &[String],
    exclude_from: &[PathBuf],
) -> Result<()> {
    let out_path = Path::new(out);
    let signing_key = sign_key.map(load_signing_key).transpose()?;
    let excludes = ExcludeRules::new(exclude, exclude_from)?;
    let monitor = StderrMonitor::new();

    let appending = out_path.exists();
    let point = if appending {
        let file = File::open(out_path).with_context(|| format!("opening {out}"))?;
        let archive = read_archive_with_monitor(BufReader::new(file), &monitor)
            .context("reading existing archive")?;
        warn_about_signatures(&archive, signing_key.as_ref(), &monitor);
        archive.append_point()
    } else {
        AppendPoint::new_archive()
    };

    let policy = DefaultCompressionPolicy::default();
    let options = PackOptions {
        signing_key: signing_key.as_ref(),
        exclude: Some(&excludes),
        ..PackOptions::at(&point, &policy, compression)
    };
    let summary = pack_into_file(out_path, Path::new(src), appending, options, &monitor)
        .context("pack failed")?;
    drop(monitor);

    println!(
        "wrote generation {}: {} files, {} dirs, {} symlinks, {} blobs ({} new bytes)",
        point.generation_idx,
        summary.file_count,
        summary.dir_count,
        summary.symlink_count,
        summary.blob_count,
        summary.new_blob_bytes
    );
    if final_hash {
        println!("integrity_hash: {}", to_hex(&summary.integrity_hash));
    }
    Ok(())
}
