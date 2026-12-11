use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use bpfs_core::constants::{DATA_BLOCK_SIZE, VERSION};
use bpfs_core::types::enums::CompressionType;
use bpfs_pack::pack::{
    pack_into_file, ExistingBlob, ExistingBlobLookup, NoExistingBlobs, PackOptions,
};
use bpfs_pack::policy::compression::DefaultCompressionPolicy;
use bpfs_pack::scan::exclude::ExcludeRules;
use bpfs_read::read_archive_with_monitor;

use super::keys::load_signing_key;
use super::progress::StderrMonitor;
use bpfs_core::progress::Monitor;
use bpfs_core::signing::{to_hex, verify_integrity_hash};
use bpfs_read::verify::signed_generation_count;
use bpfs_read::Archive;
use ed25519_dalek::SigningKey;

/// Warns when the new snapshot would make the archive fail `verify
/// --public-key`: unsigned after signed snapshots, or signed with a different
/// key than earlier ones.
fn warn_about_signatures<R>(archive: &Archive<R>, key: Option<&SigningKey>, monitor: &dyn Monitor) {
    let signed = signed_generation_count(archive);
    match key {
        None if signed > 0 => monitor.log(&format!(
            "Warning: {signed} earlier snapshot(s) are signed but this one will not be \
             (pass --sign-key)"
        )),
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
        None => {}
    }
}

struct BlobIndex(HashMap<[u8; 32], ExistingBlob>);

impl ExistingBlobLookup for BlobIndex {
    fn find(&self, hash: &[u8; 32]) -> Option<ExistingBlob> {
        self.0.get(hash).copied()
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
    let src_path = Path::new(src);
    let out_path = Path::new(out);
    let signing_key = sign_key.map(load_signing_key).transpose()?;
    let excludes = ExcludeRules::new(exclude, exclude_from)?;
    let monitor = StderrMonitor::new();

    let policy = DefaultCompressionPolicy {
        incompressible_entropy: 96.25,
    };

    let appending = out_path.exists();

    let (format_version, generation_idx, previous_integrity_hash, existing_blobs): (
        u16,
        u32,
        [u8; 32],
        Box<dyn ExistingBlobLookup>,
    ) = if appending {
        let file = File::open(out_path).with_context(|| format!("opening {out}"))?;
        let archive = read_archive_with_monitor(BufReader::new(file), &monitor)
            .context("reading existing archive")?;
        warn_about_signatures(&archive, signing_key.as_ref(), &monitor);

        let mut map = HashMap::new();
        for gen in &archive.generations {
            for (i, b) in gen.blobs.iter().enumerate() {
                map.entry(gen.blob_hashes[i]).or_insert(ExistingBlob {
                    generation_idx: b.generation_idx,
                    section_idx: b.section_idx,
                    section_blob_idx: b.section_blob_idx,
                });
            }
        }

        (
            archive.version,
            archive.generations.len() as u32,
            archive.latest().integrity_hash,
            Box::new(BlobIndex(map)),
        )
    } else {
        (VERSION, 0, [0u8; 32], Box::new(NoExistingBlobs))
    };

    let summary = pack_into_file(
        out_path,
        src_path,
        appending,
        PackOptions {
            format_version,
            generation_idx,
            previous_integrity_hash,
            policy: &policy,
            compression,
            block_size: DATA_BLOCK_SIZE,
            signing_key: signing_key.as_ref(),
            existing_blobs: existing_blobs.as_ref(),
            exclude: Some(&excludes),
        },
        &monitor,
    )
    .context("pack failed")?;
    drop(monitor);

    println!(
        "wrote generation {generation_idx}: {} files, {} dirs, {} symlinks, {} blobs ({} new bytes)",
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
