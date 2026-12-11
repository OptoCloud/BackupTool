use anyhow::{Context, Result};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use bpfs_core::util::{format_archive_time, format_bytes};
use bpfs_read::read_archive;

pub fn run(archive: &str) -> Result<()> {
    let file = File::open(Path::new(archive)).with_context(|| format!("opening {archive}"))?;
    let archive_data = read_archive(BufReader::new(file)).context("failed to read archive")?;

    println!(
        "{:>4}  {:<23}  {:>8}  {:>10}  {:>10}  signed",
        "#", "created", "files", "size", "new data"
    );
    for s in archive_data.snapshots() {
        println!(
            "{:>4}  {:<23}  {:>8}  {:>10}  {:>10}  {}",
            s.number,
            format_archive_time(s.created_at),
            s.file_count,
            format_bytes(s.total_bytes),
            format_bytes(s.new_bytes),
            if s.signed { "yes" } else { "no" }
        );
    }
    Ok(())
}
