use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::{Component, Path, PathBuf};

use bpfs_core::errors::{ArchiveError, Result};
use bpfs_core::progress::{Item, Monitor, Phase, Progress};
use bpfs_core::types::packed::NO_PARENT;

use crate::archive::Archive;
use crate::generation::Generation;

#[derive(Debug, Clone)]
pub struct ResolvedFile {
    pub path: PathBuf,
    pub file_idx: usize,
}

/// Reconstructs a directory's full path by walking its `parent_id` chain.
pub fn resolve_dir_path(gen: &Generation, dir_idx: u32) -> Result<PathBuf> {
    let mut parts = Vec::new();
    let mut cur = Some(dir_idx);
    let mut steps = 0usize;

    while let Some(idx) = cur {
        steps += 1;
        if steps > gen.dirs.len() + 1 {
            return Err(ArchiveError::Format(
                "directory parent chain cycle detected".into(),
            ));
        }
        let d = gen
            .dirs
            .get(idx as usize)
            .ok_or(ArchiveError::IndexOutOfBounds("DirectoryEntry.parent_id"))?;
        let name = gen.strings.get_os(d.name_stridx)?;
        if !name.is_empty() {
            parts.push(name);
        }
        cur = if d.parent_id == NO_PARENT {
            None
        } else {
            Some(d.parent_id)
        };
    }

    parts.reverse();
    Ok(parts.into_iter().collect())
}

/// Resolves every file in `gen` to its full archive-relative path. Since
/// every `pack()` call writes a complete snapshot, the newest generation
/// (`archive.latest()`) is the current state of the backed-up tree.
pub fn current_files(gen: &Generation) -> Result<Vec<ResolvedFile>> {
    let mut out = Vec::with_capacity(gen.files.len());
    for (idx, f) in gen.files.iter().enumerate() {
        let dir_path = resolve_dir_path(gen, f.dir_idx)?;
        let name = gen.strings.get_os(f.name_stridx)?;
        out.push(ResolvedFile {
            path: dir_path.join(name),
            file_idx: idx,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ResolvedSymlink {
    pub path: PathBuf,
    /// The link's target, verbatim as stored (may be relative or absolute).
    pub target: PathBuf,
    pub target_is_dir: bool,
}

/// Resolves every symlink in `gen` to its full archive-relative path.
pub fn current_symlinks(gen: &Generation) -> Result<Vec<ResolvedSymlink>> {
    let mut out = Vec::with_capacity(gen.symlinks.len());
    for l in &gen.symlinks {
        let dir_path = resolve_dir_path(gen, l.dir_idx)?;
        out.push(ResolvedSymlink {
            path: dir_path.join(gen.strings.get_os(l.name_stridx)?),
            target: PathBuf::from(gen.strings.get_os(l.target_stridx)?),
            target_is_dir: l.target_is_dir(),
        });
    }
    Ok(out)
}

/// Resolves every directory in `gen` except the root to its full
/// archive-relative path. Restoring these recreates empty directories too.
pub fn current_dirs(gen: &Generation) -> Result<Vec<PathBuf>> {
    let mut out = Vec::with_capacity(gen.dirs.len());
    for idx in 0..gen.dirs.len() {
        let path = resolve_dir_path(gen, idx as u32)?;
        if !path.as_os_str().is_empty() {
            out.push(path);
        }
    }
    Ok(out)
}

/// The entries of a snapshot to restore with [`extract_files`].
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub files: Vec<ResolvedFile>,
    pub symlinks: Vec<ResolvedSymlink>,
    pub dirs: Vec<PathBuf>,
}

impl Selection {
    /// Every file, symlink and directory in `gen`.
    pub fn all(gen: &Generation) -> Result<Self> {
        Ok(Self {
            files: current_files(gen)?,
            symlinks: current_symlinks(gen)?,
            dirs: current_dirs(gen)?,
        })
    }

    /// Keeps only entries at or below one of `prefixes` (archive-relative).
    /// An empty `prefixes` keeps everything.
    pub fn retain_under(&mut self, prefixes: &[PathBuf]) {
        if prefixes.is_empty() {
            return;
        }
        let keep = |p: &Path| prefixes.iter().any(|prefix| p.starts_with(prefix));
        self.files.retain(|f| keep(&f.path));
        self.symlinks.retain(|l| keep(&l.path));
        self.dirs.retain(|d| keep(d));
    }
}

/// Reads one resolved file's bytes into memory.
pub fn extract_file_bytes<R: Read + Seek>(
    archive: &Archive<R>,
    gen: &Generation,
    resolved: &ResolvedFile,
) -> Result<Vec<u8>> {
    let file = gen
        .files
        .get(resolved.file_idx)
        .ok_or(ArchiveError::IndexOutOfBounds("ResolvedFile.file_idx"))?;
    let blob = gen
        .blobs
        .get(file.blob_idx as usize)
        .ok_or(ArchiveError::IndexOutOfBounds("FileEntry.blob_idx"))?;
    archive.read_blob(blob)
}

/// Rejects archive paths that could escape the destination directory.
fn check_relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(ArchiveError::Format(format!(
            "unsafe path in archive: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Fails if any directory between `dest` and `rel`'s parent is a symlink, so
/// nothing is ever written through a link into another location.
fn check_no_symlink_ancestors(dest: &Path, rel: &Path) -> Result<()> {
    let mut cur = dest.to_path_buf();
    if let Some(parent) = rel.parent() {
        for c in parent.components() {
            cur.push(c);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(ArchiveError::Format(format!(
                        "refusing to write {} through the symlink {}",
                        rel.display(),
                        cur.display()
                    )));
                }
                Ok(_) => {}
                Err(_) => break, // nothing further down exists yet
            }
        }
    }
    Ok(())
}

/// Makes room for a new file or symlink at `path`. Without `overwrite`
/// anything there is an error; with it, a file or symlink is removed (so a
/// file is never written through an existing link), but a directory is not.
fn clear_target(path: &Path, overwrite: bool) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !overwrite {
        return Err(ArchiveError::Format(format!(
            "{} already exists",
            path.display()
        )));
    }
    if meta.is_dir() {
        return Err(ArchiveError::Format(format!(
            "{} is a directory",
            path.display()
        )));
    }
    fs::remove_file(path)?;
    Ok(())
}

#[cfg(unix)]
fn create_symlink(target: &Path, link: &Path, _target_is_dir: bool) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_symlink(target: &Path, link: &Path, target_is_dir: bool) -> std::io::Result<()> {
    if target_is_dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

pub struct ExtractSummary {
    pub files: usize,
    pub symlinks: usize,
    pub dirs: usize,
    pub bytes: u64,
}

const COPY_CHUNK: usize = 1024 * 1024;

/// Writes the directories, files and symlinks of `selection` (resolved from
/// `gen`) under `dest`, streaming each blob. Directories are created first,
/// so empty ones are restored too; an existing directory is reused. Fails
/// before writing anything if a file or symlink target exists and
/// `overwrite` is false. A file interrupted by an error or cancellation is
/// removed. Symlinks are created after every file, and nothing is written
/// through an existing symlink.
pub fn extract_files<R: Read + Seek>(
    archive: &Archive<R>,
    gen: &Generation,
    selection: &Selection,
    dest: &Path,
    overwrite: bool,
    monitor: &dyn Monitor,
) -> Result<ExtractSummary> {
    let Selection {
        files,
        symlinks,
        dirs,
    } = selection;
    let mut total = 0u64;
    for r in files {
        check_relative(&r.path)?;
        let file = gen
            .files
            .get(r.file_idx)
            .ok_or(ArchiveError::IndexOutOfBounds("ResolvedFile.file_idx"))?;
        total += gen.blobs[file.blob_idx as usize].raw_size;
    }
    for l in symlinks {
        check_relative(&l.path)?;
    }
    for d in dirs {
        check_relative(d)?;
        let target = dest.join(d);
        if let Ok(meta) = fs::symlink_metadata(&target) {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(ArchiveError::Format(format!(
                    "{} exists and is not a directory",
                    target.display()
                )));
            }
        }
    }
    if !overwrite {
        let paths = files.iter().map(|r| &r.path);
        for p in paths.chain(symlinks.iter().map(|l| &l.path)) {
            let target = dest.join(p);
            if fs::symlink_metadata(&target).is_ok() {
                return Err(ArchiveError::Format(format!(
                    "{} already exists",
                    target.display()
                )));
            }
        }
    }

    fs::create_dir_all(dest)?;
    for d in dirs {
        monitor.checkpoint()?;
        check_no_symlink_ancestors(dest, d)?;
        fs::create_dir_all(dest.join(d))?;
    }
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut done = 0u64;
    for r in files {
        monitor.checkpoint()?;
        let entry = &gen.files[r.file_idx];
        let blob = &gen.blobs[entry.blob_idx as usize];
        let out_path = dest.join(&r.path);
        check_no_symlink_ancestors(dest, &r.path)?;
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        clear_target(&out_path, overwrite)?;

        let mut copy = || -> Result<()> {
            let mut reader = archive.blob_reader(blob)?;
            let mut out = File::create(&out_path)?;
            let mut file_done = 0u64;
            let report = |done, file_done| {
                monitor.progress(Progress {
                    phase: Phase::Extracting,
                    done,
                    total,
                    item: Some(Item {
                        path: &r.path,
                        done: file_done,
                        total: blob.raw_size,
                    }),
                });
            };
            report(done, 0);
            loop {
                monitor.checkpoint()?;
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                file_done += n as u64;
                done += n as u64;
                report(done, file_done);
            }
            Ok(())
        };
        if let Err(e) = copy() {
            let _ = fs::remove_file(&out_path);
            return Err(match e {
                ArchiveError::Io(io) if io.kind() != std::io::ErrorKind::Interrupted => {
                    ArchiveError::Format(format!("{}: {io}", r.path.display()))
                }
                other => other,
            });
        }
    }

    for l in symlinks {
        monitor.checkpoint()?;
        let link_path = dest.join(&l.path);
        check_no_symlink_ancestors(dest, &l.path)?;
        if let Some(parent) = link_path.parent() {
            fs::create_dir_all(parent)?;
        }
        clear_target(&link_path, overwrite)?;
        create_symlink(&l.target, &link_path, l.target_is_dir).map_err(|e| {
            ArchiveError::Format(format!(
                "{}: could not create symlink to {}: {e}",
                l.path.display(),
                l.target.display()
            ))
        })?;
    }

    Ok(ExtractSummary {
        files: files.len(),
        symlinks: symlinks.len(),
        dirs: dirs.len(),
        bytes: done,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::read_archive;
    use bpfs_core::append::NoExistingBlobs;
    use bpfs_core::constants::{DATA_BLOCK_SIZE, ZERO_HASH};
    use bpfs_core::progress::NoMonitor;
    use bpfs_core::types::enums::CompressionType;
    use bpfs_pack::pack::{pack_directory, PackOptions};
    use bpfs_pack::policy::compression::DefaultCompressionPolicy;
    use std::collections::HashSet;
    use std::io::Cursor;
    use tempfile::tempdir;

    fn pack_tree(dir: &Path) -> Archive<Cursor<Vec<u8>>> {
        let policy = DefaultCompressionPolicy::default();
        let mut buf = Vec::new();
        pack_directory(
            &mut buf,
            dir,
            true,
            PackOptions {
                format_version: bpfs_core::constants::VERSION,
                generation_idx: 0,
                previous_integrity_hash: ZERO_HASH,
                policy: &policy,
                compression: CompressionType::Zstd,
                block_size: DATA_BLOCK_SIZE,
                signing_key: None,
                existing_blobs: &NoExistingBlobs,
                exclude: None,
            },
        )
        .unwrap();
        read_archive(Cursor::new(buf)).unwrap()
    }

    #[test]
    fn resolves_nested_paths() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::write(dir.path().join("a/b/c.txt"), b"deep").unwrap();
        fs::write(dir.path().join("top.txt"), b"shallow").unwrap();

        let archive = pack_tree(dir.path());
        let gen = archive.latest();
        let resolved = current_files(gen).unwrap();

        let paths: HashSet<PathBuf> = resolved.iter().map(|r| r.path.clone()).collect();
        assert!(paths.contains(&PathBuf::from("a/b/c.txt")));
        assert!(paths.contains(&PathBuf::from("top.txt")));
    }

    #[test]
    fn extracts_correct_bytes_for_each_file() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"content A").unwrap();
        fs::write(dir.path().join("b.txt"), b"content B, longer").unwrap();

        let archive = pack_tree(dir.path());
        let gen = archive.latest();
        let resolved = current_files(gen).unwrap();

        for r in &resolved {
            let bytes = extract_file_bytes(&archive, gen, r).unwrap();
            let expected = fs::read(dir.path().join(&r.path)).unwrap();
            assert_eq!(bytes, expected, "mismatch for {:?}", r.path);
        }
    }

    #[test]
    fn extract_files_writes_tree_and_respects_overwrite() {
        let src = tempdir().unwrap();
        fs::create_dir_all(src.path().join("x/y")).unwrap();
        fs::write(src.path().join("x/y/z.txt"), b"nested").unwrap();
        fs::write(src.path().join("empty.txt"), b"").unwrap();

        let archive = pack_tree(src.path());
        let gen = archive.latest();
        let selection = Selection::all(gen).unwrap();

        let dest = tempdir().unwrap();
        let summary =
            extract_files(&archive, gen, &selection, dest.path(), false, &NoMonitor).unwrap();
        assert_eq!(summary.files, 2);
        assert_eq!(summary.dirs, 2);
        assert_eq!(summary.bytes, 6);
        assert_eq!(fs::read(dest.path().join("x/y/z.txt")).unwrap(), b"nested");
        assert_eq!(fs::read(dest.path().join("empty.txt")).unwrap(), b"");

        assert!(extract_files(&archive, gen, &selection, dest.path(), false, &NoMonitor).is_err());
        assert!(extract_files(&archive, gen, &selection, dest.path(), true, &NoMonitor).is_ok());
    }

    #[test]
    fn empty_directories_are_restored() {
        let src = tempdir().unwrap();
        fs::create_dir_all(src.path().join("empty/nested-empty")).unwrap();
        fs::create_dir_all(src.path().join("full")).unwrap();
        fs::write(src.path().join("full/f.txt"), b"f").unwrap();

        let archive = pack_tree(src.path());
        let gen = archive.latest();
        let mut dirs = current_dirs(gen).unwrap();
        dirs.sort();
        assert_eq!(
            dirs,
            [
                PathBuf::from("empty"),
                PathBuf::from("empty/nested-empty"),
                PathBuf::from("full")
            ]
        );

        let dest = tempdir().unwrap();
        let selection = Selection::all(gen).unwrap();
        extract_files(&archive, gen, &selection, dest.path(), false, &NoMonitor).unwrap();
        assert!(dest.path().join("empty/nested-empty").is_dir());
        assert_eq!(fs::read(dest.path().join("full/f.txt")).unwrap(), b"f");

        // Existing directories are reused, not reported as conflicts.
        fs::remove_file(dest.path().join("full/f.txt")).unwrap();
        extract_files(&archive, gen, &selection, dest.path(), false, &NoMonitor).unwrap();
    }

    #[test]
    fn a_file_where_a_directory_belongs_is_an_error() {
        let src = tempdir().unwrap();
        fs::create_dir(src.path().join("d")).unwrap();
        let archive = pack_tree(src.path());
        let gen = archive.latest();

        let dest = tempdir().unwrap();
        fs::write(dest.path().join("d"), b"in the way").unwrap();
        let selection = Selection::all(gen).unwrap();
        assert!(extract_files(&archive, gen, &selection, dest.path(), true, &NoMonitor).is_err());
        assert_eq!(fs::read(dest.path().join("d")).unwrap(), b"in the way");
    }

    #[test]
    fn retain_under_filters_every_kind_of_entry() {
        let src = tempdir().unwrap();
        fs::create_dir_all(src.path().join("keep/empty")).unwrap();
        fs::create_dir_all(src.path().join("drop/empty")).unwrap();
        fs::write(src.path().join("keep/a.txt"), b"a").unwrap();
        fs::write(src.path().join("drop/b.txt"), b"b").unwrap();
        let archive = pack_tree(src.path());

        let mut selection = Selection::all(archive.latest()).unwrap();
        selection.retain_under(&[PathBuf::from("keep")]);
        let files: Vec<_> = selection.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(files, [PathBuf::from("keep/a.txt")]);
        let mut dirs = selection.dirs.clone();
        dirs.sort();
        assert_eq!(dirs, [PathBuf::from("keep"), PathBuf::from("keep/empty")]);

        let mut all = Selection::all(archive.latest()).unwrap();
        all.retain_under(&[]);
        assert_eq!(all.files.len(), 2);
    }

    #[test]
    fn rejects_paths_that_escape_destination() {
        assert!(check_relative(Path::new("../evil")).is_err());
        assert!(check_relative(Path::new("/etc/passwd")).is_err());
        assert!(check_relative(Path::new("a/./b")).is_ok());
        assert!(check_relative(Path::new("a/b")).is_ok());
    }

    #[test]
    fn empty_tree_resolves_to_no_files() {
        let dir = tempdir().unwrap();
        let archive = pack_tree(dir.path());
        assert!(current_files(archive.latest()).unwrap().is_empty());
    }

    #[cfg(unix)] // only the symlink tests use it
    fn extract_all(
        archive: &Archive<Cursor<Vec<u8>>>,
        dest: &Path,
        overwrite: bool,
    ) -> Result<ExtractSummary> {
        let gen = archive.latest();
        extract_files(
            archive,
            gen,
            &Selection::all(gen)?,
            dest,
            overwrite,
            &NoMonitor,
        )
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_roundtrip_through_extraction() {
        use std::os::unix::fs::symlink;
        let src = tempdir().unwrap();
        fs::create_dir(src.path().join("sub")).unwrap();
        fs::write(src.path().join("sub/f.txt"), b"data").unwrap();
        symlink("sub/f.txt", src.path().join("to_file")).unwrap();
        symlink("sub", src.path().join("to_dir")).unwrap();
        symlink("/nonexistent/abs", src.path().join("sub/dangling")).unwrap();

        let archive = pack_tree(src.path());
        let mut links = current_symlinks(archive.latest()).unwrap();
        links.sort_by(|a, b| a.path.cmp(&b.path));
        let summary: Vec<_> = links
            .iter()
            .map(|l| {
                (
                    l.path.to_str().unwrap(),
                    l.target.to_str().unwrap(),
                    l.target_is_dir,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("sub/dangling", "/nonexistent/abs", false),
                ("to_dir", "sub", true),
                ("to_file", "sub/f.txt", false),
            ]
        );

        let dest = tempdir().unwrap();
        let s = extract_all(&archive, dest.path(), false).unwrap();
        assert_eq!((s.files, s.symlinks), (1, 3));
        for (link, target) in [
            ("to_file", "sub/f.txt"),
            ("to_dir", "sub"),
            ("sub/dangling", "/nonexistent/abs"),
        ] {
            let p = dest.path().join(link);
            assert!(p.symlink_metadata().unwrap().file_type().is_symlink());
            assert_eq!(fs::read_link(&p).unwrap(), PathBuf::from(target));
        }
        assert_eq!(fs::read(dest.path().join("to_file")).unwrap(), b"data");

        // Existing links count as existing entries, and overwrite replaces them.
        assert!(extract_all(&archive, dest.path(), false).is_err());
        assert!(extract_all(&archive, dest.path(), true).is_ok());
        assert_eq!(
            fs::read_link(dest.path().join("to_dir")).unwrap(),
            PathBuf::from("sub")
        );
    }

    #[cfg(unix)]
    #[test]
    fn overwrite_never_writes_through_existing_symlinks() {
        use std::os::unix::fs::symlink;
        let src = tempdir().unwrap();
        fs::create_dir(src.path().join("d")).unwrap();
        fs::write(src.path().join("d/f.txt"), b"new").unwrap();
        fs::write(src.path().join("g.txt"), b"new").unwrap();
        let archive = pack_tree(src.path());

        let outside = tempdir().unwrap();
        fs::write(outside.path().join("f.txt"), b"keep").unwrap();
        fs::write(outside.path().join("g.txt"), b"keep").unwrap();

        // A symlinked parent directory is refused.
        let dest = tempdir().unwrap();
        symlink(outside.path(), dest.path().join("d")).unwrap();
        assert!(extract_all(&archive, dest.path(), true).is_err());
        assert_eq!(fs::read(outside.path().join("f.txt")).unwrap(), b"keep");

        // A symlink at a file's own path is replaced, not followed.
        let dest = tempdir().unwrap();
        symlink(outside.path().join("g.txt"), dest.path().join("g.txt")).unwrap();
        extract_all(&archive, dest.path(), true).unwrap();
        assert_eq!(fs::read(outside.path().join("g.txt")).unwrap(), b"keep");
        assert!(!dest
            .path()
            .join("g.txt")
            .symlink_metadata()
            .unwrap()
            .is_symlink());
        assert_eq!(fs::read(dest.path().join("g.txt")).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn appending_to_a_version_2_archive_skips_symlinks() {
        use std::os::unix::fs::symlink;
        let src = tempdir().unwrap();
        fs::write(src.path().join("a.txt"), b"a").unwrap();
        symlink("a.txt", src.path().join("link")).unwrap();

        let policy = DefaultCompressionPolicy::default();
        // A version 2 header followed by a version 2 generation.
        let mut buf = Vec::new();
        bpfs_pack::encode::header::write_header(&mut buf, 0).unwrap();
        buf[4..6].copy_from_slice(&2u16.to_le_bytes());
        let summary = pack_directory(
            &mut buf,
            src.path(),
            false,
            PackOptions {
                format_version: 2,
                generation_idx: 0,
                previous_integrity_hash: ZERO_HASH,
                policy: &policy,
                compression: CompressionType::Zstd,
                block_size: DATA_BLOCK_SIZE,
                signing_key: None,
                existing_blobs: &NoExistingBlobs,
                exclude: None,
            },
        )
        .unwrap();
        assert_eq!(summary.symlink_count, 0);

        let archive = read_archive(Cursor::new(buf)).unwrap();
        assert_eq!(archive.version, 2);
        assert_eq!(archive.latest().files.len(), 1);
        assert!(archive.latest().symlinks.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_root_is_backed_up_as_its_target() {
        let real = tempdir().unwrap();
        fs::write(real.path().join("a.txt"), b"a").unwrap();
        let holder = tempdir().unwrap();
        let link = holder.path().join("root_link");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();

        let archive = pack_tree(&link);
        let files = current_files(archive.latest()).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, PathBuf::from("a.txt"));
        assert!(archive.latest().symlinks.is_empty());
    }

    /// Creates a tree with non-UTF-8 names, or returns `None` if the
    /// filesystem refuses them (macOS requires UTF-8).
    #[cfg(unix)]
    fn non_utf8_tree() -> Option<(tempfile::TempDir, PathBuf, PathBuf, PathBuf)> {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let src = tempdir().unwrap();
        let dir = PathBuf::from(OsStr::from_bytes(b"d\xfe"));
        let file = dir.join(OsStr::from_bytes(b"caf\xe9.txt"));
        let link = PathBuf::from(OsStr::from_bytes(b"l\xff"));
        fs::create_dir(src.path().join(&dir)).ok()?;
        fs::write(src.path().join(&file), b"latin-1").unwrap();
        std::os::unix::fs::symlink(&file, src.path().join(&link)).unwrap();
        Some((src, dir, file, link))
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_roundtrip_exactly() {
        let Some((src, _dir, file, link)) = non_utf8_tree() else {
            return;
        };
        let archive = pack_tree(src.path());
        let files = current_files(archive.latest()).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, file);
        let links = current_symlinks(archive.latest()).unwrap();
        assert_eq!((&links[0].path, &links[0].target), (&link, &file));

        let dest = tempdir().unwrap();
        extract_all(&archive, dest.path(), false).unwrap();
        assert_eq!(fs::read(dest.path().join(&file)).unwrap(), b"latin-1");
        assert_eq!(fs::read_link(dest.path().join(&link)).unwrap(), file);
    }

    #[cfg(unix)]
    #[test]
    fn version_2_refuses_non_utf8_names() {
        let Some((src, ..)) = non_utf8_tree() else {
            return;
        };
        let policy = DefaultCompressionPolicy::default();
        let err = pack_directory(
            &mut Vec::new(),
            src.path(),
            false,
            PackOptions {
                format_version: 2,
                generation_idx: 0,
                previous_integrity_hash: ZERO_HASH,
                policy: &policy,
                compression: CompressionType::Zstd,
                block_size: DATA_BLOCK_SIZE,
                signing_key: None,
                existing_blobs: &NoExistingBlobs,
                exclude: None,
            },
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
    }
}
