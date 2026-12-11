use anyhow::{Context, Result};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use bpfs_read::iter::{current_files, current_symlinks};
use bpfs_read::read_archive;

pub fn run(archive: &str, tree: bool, snapshot: Option<usize>) -> Result<()> {
    let file = File::open(Path::new(archive)).with_context(|| format!("opening {archive}"))?;
    let archive_data = read_archive(BufReader::new(file)).context("failed to read archive")?;
    let gen = archive_data.snapshot(snapshot)?;

    // (path, symlink target)
    let mut entries: Vec<(PathBuf, Option<PathBuf>)> = current_files(gen)
        .context("failed to resolve file tree")?
        .into_iter()
        .map(|r| (r.path, None))
        .collect();
    entries.extend(
        current_symlinks(gen)
            .context("failed to resolve symlinks")?
            .into_iter()
            .map(|l| (l.path, Some(l.target))),
    );
    entries.sort();

    for (path, target) in &entries {
        let shown = if tree {
            let depth = path.components().count().saturating_sub(1);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            format!("{}{}", "  ".repeat(depth), name)
        } else {
            path.display().to_string()
        };
        match target {
            Some(t) => println!("{shown} -> {}", t.display()),
            None => println!("{shown}"),
        }
    }

    Ok(())
}
