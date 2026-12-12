use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use bpfs_core::append::AppendPoint;
use bpfs_core::progress::Monitor;
use bpfs_core::signing::SnapshotSigner;
use bpfs_core::types::enums::CompressionType;
use bpfs_core::util::to_hex;
use bpfs_pack::pack::{pack_into_file, PackOptions};
use bpfs_pack::policy::compression::DefaultCompressionPolicy;
use bpfs_pack::scan::exclude::ExcludeRules;
use bpfs_read::read_archive_with_monitor;
use bpfs_read::verify::signing_warning;

use super::keys::open_signer;
use super::progress::StderrMonitor;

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
    let signer = sign_key.map(open_signer).transpose()?;
    let signer = signer.as_deref().map(|s| s as &dyn SnapshotSigner);
    let excludes = ExcludeRules::new(exclude, exclude_from)?;
    let monitor = StderrMonitor::new();

    let appending = out_path.exists();
    let point = if appending {
        let file = File::open(out_path).with_context(|| format!("opening {out}"))?;
        let archive = read_archive_with_monitor(BufReader::new(file), &monitor)
            .context("reading existing archive")?;
        let public = signer.and_then(|s| s.public_key());
        if let Some(warning) = signing_warning(&archive, public.as_ref(), signer.is_some()) {
            let hint = if signer.is_some() {
                ""
            } else {
                " (pass --sign-key)"
            };
            monitor.log(&format!("Warning: {warning}{hint}"));
        }
        archive.append_point()
    } else {
        AppendPoint::new_archive()
    };

    let policy = DefaultCompressionPolicy::default();
    let options = PackOptions {
        signer,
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
