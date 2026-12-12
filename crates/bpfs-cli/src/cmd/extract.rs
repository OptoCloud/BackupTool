use anyhow::{Context, Result};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use bpfs_read::iter::{extract_files, Selection};
use bpfs_read::read_archive_with_monitor;

use super::progress::StderrMonitor;

pub fn run(
    archive: &str,
    dest: &str,
    snapshot: Option<usize>,
    paths: &[String],
    overwrite: bool,
) -> Result<()> {
    let monitor = StderrMonitor::new();
    let file = File::open(Path::new(archive)).with_context(|| format!("opening {archive}"))?;
    let archive_data = read_archive_with_monitor(BufReader::new(file), &monitor)
        .context("failed to read archive")?;
    let gen = archive_data.snapshot(snapshot)?;
    let mut selection = Selection::all(gen).context("failed to resolve file tree")?;
    let filter: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    selection.retain_under(&filter);

    let dest = Path::new(dest);
    let summary = extract_files(&archive_data, gen, &selection, dest, overwrite, &monitor)
        .context("extraction failed (pass --overwrite to replace existing files)")?;
    drop(monitor);

    if summary.symlinks > 0 {
        println!(
            "extracted {} file(s) and {} symlink(s) to {}",
            summary.files,
            summary.symlinks,
            dest.display()
        );
    } else {
        println!("extracted {} file(s) to {}", summary.files, dest.display());
    }
    Ok(())
}
