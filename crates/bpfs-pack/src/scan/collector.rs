use crate::scan::exclude::ExcludeRules;
use crate::scan::types::{DirectoryEntry, FileEntry, SymlinkEntry};
use bpfs_core::filetimes::FileTimes;
use std::{
    collections::HashSet,
    fs::Metadata,
    io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct FileCollector {
    pub directories: Vec<DirectoryEntry>,
    pub files: Vec<FileEntry>,
    pub symlinks: Vec<SymlinkEntry>,
    /// How many entries were skipped by the exclude rules (an excluded
    /// directory counts once; its contents are never visited).
    pub excluded: usize,
    excludes: ExcludeRules,
    entries: HashSet<PathBuf>,
}

impl Default for FileCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl FileCollector {
    pub fn new() -> Self {
        Self {
            directories: Vec::new(),
            files: Vec::new(),
            symlinks: Vec::new(),
            excluded: 0,
            excludes: ExcludeRules::default(),
            entries: HashSet::new(),
        }
    }

    /// Skip entries matching `rules` in subsequent `add_path` calls.
    pub fn set_excludes(&mut self, rules: ExcludeRules) {
        self.excludes = rules;
    }

    /// Walks `fs_path`, recording everything under `archive_path`. The
    /// returned iterator does the work: it yields `Ok(entries so far)` after
    /// each directory is read, or the first filesystem error.
    pub fn add_path(
        &mut self,
        fs_path: PathBuf,
        archive_path: PathBuf,
        dereference_symlinks: bool,
    ) -> FileCollectorIter<'_> {
        let tasks = vec![Task::Entry {
            fs_path,
            archive_path,
            symlink_depth: 0,
            dereference_symlinks,
        }];
        FileCollectorIter {
            collector: self,
            tasks,
        }
    }

    /// Records `archive_path` as taken, or fails if an entry already has it.
    fn claim(&mut self, archive_path: &Path) -> io::Result<()> {
        if self.entries.insert(archive_path.to_path_buf()) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("entry already added: {}", archive_path.display()),
            ))
        }
    }

    fn add_file_entry(
        &mut self,
        fs_path: PathBuf,
        archive_path: PathBuf,
        meta: &Metadata,
    ) -> io::Result<()> {
        self.claim(&archive_path)?;
        self.files.push(FileEntry {
            fs_path,
            archive_path,
            size_hint: meta.len(),
            filetimes: FileTimes::from_metadata(meta),
        });
        Ok(())
    }

    fn add_symlink_entry(
        &mut self,
        fs_path: PathBuf,
        archive_path: PathBuf,
        fs_target_path: PathBuf,
        meta: &Metadata,
    ) -> io::Result<()> {
        self.claim(&archive_path)?;
        self.symlinks.push(SymlinkEntry {
            target_is_dir: symlink_points_to_dir(&fs_path, meta),
            fs_path,
            archive_path,
            fs_target_path,
            filetimes: FileTimes::from_metadata(meta),
        });
        Ok(())
    }

    fn add_directory_entry(
        &mut self,
        fs_path: PathBuf,
        archive_path: PathBuf,
        meta: &Metadata,
    ) -> io::Result<()> {
        self.claim(&archive_path)?;
        self.directories.push(DirectoryEntry {
            fs_path,
            archive_path,
            filetimes: FileTimes::from_metadata(meta),
        });
        Ok(())
    }
}

/// Whether the symlink at `path` (with `symlink_metadata` `meta`) is a
/// directory link. Windows records this on the link itself, so it is known
/// even when the target is missing; elsewhere the target is followed, and a
/// dangling link counts as a file link.
#[cfg(windows)]
fn symlink_points_to_dir(_path: &Path, meta: &Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    meta.file_type().is_symlink_dir()
}

#[cfg(not(windows))]
fn symlink_points_to_dir(path: &Path, _meta: &Metadata) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_dir())
}

/// Symlinks followed in a row before giving up (a loop, most likely).
const MAX_SYMLINK_DEPTH: u32 = 10;

/// A pending step of the depth-first walk.
enum Task {
    Entry {
        fs_path: PathBuf,
        archive_path: PathBuf,
        symlink_depth: u32,
        dereference_symlinks: bool,
    },
    /// A directory's children have all been enqueued: report progress.
    DirDone,
}

/// The iterator returned by `FileCollector::add_path`.
pub struct FileCollectorIter<'a> {
    collector: &'a mut FileCollector,
    tasks: Vec<Task>,
}

impl FileCollectorIter<'_> {
    fn visit(
        &mut self,
        fs_path: PathBuf,
        archive_path: PathBuf,
        symlink_depth: u32,
        dereference_symlinks: bool,
    ) -> io::Result<()> {
        let meta = fs_path.symlink_metadata()?;
        let file_type = meta.file_type();

        if file_type.is_file() {
            self.collector.add_file_entry(fs_path, archive_path, &meta)
        } else if file_type.is_symlink() {
            let target = fs_path.read_link()?;
            if !dereference_symlinks {
                return self
                    .collector
                    .add_symlink_entry(fs_path, archive_path, target, &meta);
            }
            if symlink_depth >= MAX_SYMLINK_DEPTH {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("too many levels of symlinks at {}", fs_path.display()),
                ));
            }
            // A relative target is relative to the link's own directory.
            let fs_path = match fs_path.parent() {
                Some(dir) if target.is_relative() => dir.join(target),
                _ => target,
            };
            self.tasks.push(Task::Entry {
                fs_path,
                archive_path,
                symlink_depth: symlink_depth + 1,
                dereference_symlinks,
            });
            Ok(())
        } else if file_type.is_dir() {
            let children = fs_path.read_dir()?;
            for entry in children {
                let entry = entry?;
                let child = archive_path.join(entry.file_name());
                // Symlinks count as files, as in git.
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                if self.collector.excludes.is_excluded(&child, is_dir) {
                    self.collector.excluded += 1;
                    continue;
                }
                self.tasks.push(Task::Entry {
                    fs_path: entry.path(),
                    archive_path: child,
                    symlink_depth,
                    dereference_symlinks,
                });
            }
            self.tasks.push(Task::DirDone);
            self.collector
                .add_directory_entry(fs_path, archive_path, &meta)
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported file type: {}", fs_path.display()),
            ))
        }
    }
}

impl Iterator for FileCollectorIter<'_> {
    /// `Ok(entries recorded so far)` each time a directory has been read.
    type Item = io::Result<usize>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(task) = self.tasks.pop() {
            match task {
                Task::Entry {
                    fs_path,
                    archive_path,
                    symlink_depth,
                    dereference_symlinks,
                } => {
                    if let Err(e) =
                        self.visit(fs_path, archive_path, symlink_depth, dereference_symlinks)
                    {
                        return Some(Err(e));
                    }
                }
                Task::DirDone => return Some(Ok(self.collector.entries.len())),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn single_file() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"hello").unwrap();

        let mut collector = FileCollector::new();
        let results: Vec<_> = collector
            .add_path(dir.path().to_path_buf(), PathBuf::new(), false)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(!results.is_empty());

        assert_eq!(collector.directories.len(), 1); // the root itself
        assert_eq!(collector.files.len(), 1);
        assert_eq!(collector.files[0].archive_path, PathBuf::from("a.txt"));
        assert_eq!(collector.files[0].size_hint, 5);
    }

    #[test]
    fn nested_directories() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub/inner")).unwrap();
        fs::write(dir.path().join("sub/inner/f.bin"), b"1234").unwrap();

        let mut collector = FileCollector::new();
        for r in collector.add_path(dir.path().to_path_buf(), PathBuf::new(), false) {
            r.unwrap();
        }

        // root, sub, sub/inner
        assert_eq!(collector.directories.len(), 3);
        assert_eq!(collector.files.len(), 1);
        assert_eq!(
            collector.files[0].archive_path,
            PathBuf::from("sub/inner/f.bin")
        );

        // parent must always be recorded before child in `directories`
        let idx_of = |p: &str| {
            collector
                .directories
                .iter()
                .position(|d| d.archive_path.as_path() == std::path::Path::new(p))
                .unwrap()
        };
        assert!(idx_of("") < idx_of("sub"));
        assert!(idx_of("sub") < idx_of("sub/inner"));
    }

    #[test]
    fn empty_directory_is_recorded_with_no_files() {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("empty")).unwrap();

        let mut collector = FileCollector::new();
        for r in collector.add_path(dir.path().to_path_buf(), PathBuf::new(), false) {
            r.unwrap();
        }

        assert_eq!(collector.directories.len(), 2); // root + empty
        assert!(collector.files.is_empty());
    }

    #[test]
    fn duplicate_archive_path_is_rejected() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"x").unwrap();

        let mut collector = FileCollector::new();
        for r in collector.add_path(dir.path().to_path_buf(), PathBuf::new(), false) {
            r.unwrap();
        }
        // Adding the same fs tree at the same archive path again must fail.
        let err = collector
            .add_path(dir.path().to_path_buf(), PathBuf::new(), false)
            .collect::<Result<Vec<_>, _>>();
        assert!(err.is_err());
    }

    #[test]
    fn multiple_files_all_collected() {
        let dir = tempdir().unwrap();
        for i in 0..10 {
            fs::write(dir.path().join(format!("f{i}.txt")), b"data").unwrap();
        }

        let mut collector = FileCollector::new();
        for r in collector.add_path(dir.path().to_path_buf(), PathBuf::new(), false) {
            r.unwrap();
        }
        assert_eq!(collector.files.len(), 10);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_recorded_not_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"x").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        symlink("a.txt", dir.path().join("to_file")).unwrap();
        symlink("sub", dir.path().join("to_dir")).unwrap();
        symlink("missing", dir.path().join("dangling")).unwrap();

        let mut collector = FileCollector::new();
        for r in collector.add_path(dir.path().to_path_buf(), PathBuf::new(), false) {
            r.unwrap();
        }
        assert_eq!(collector.files.len(), 1);
        assert_eq!(collector.directories.len(), 2); // root + sub, not to_dir

        let mut links: Vec<_> = collector
            .symlinks
            .iter()
            .map(|l| {
                (
                    l.archive_path.to_str().unwrap(),
                    l.fs_target_path.to_str().unwrap(),
                    l.target_is_dir,
                )
            })
            .collect();
        links.sort();
        assert_eq!(
            links,
            [
                ("dangling", "missing", false),
                ("to_dir", "sub", true),
                ("to_file", "a.txt", false),
            ]
        );
    }

    #[test]
    fn excluded_entries_are_skipped_without_descending() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        fs::write(dir.path().join("node_modules/pkg/i.js"), b"x").unwrap();
        fs::write(dir.path().join("a.log"), b"x").unwrap();
        fs::write(dir.path().join("keep.txt"), b"x").unwrap();

        let mut collector = FileCollector::new();
        collector.set_excludes(
            ExcludeRules::new(&["node_modules/".into(), "*.log".into()], &[]).unwrap(),
        );
        for r in collector.add_path(dir.path().to_path_buf(), PathBuf::new(), false) {
            r.unwrap();
        }
        assert_eq!(collector.files.len(), 1);
        assert_eq!(collector.files[0].archive_path, PathBuf::from("keep.txt"));
        assert_eq!(collector.directories.len(), 1); // just the root
        assert_eq!(collector.excluded, 2);
    }

    #[cfg(unix)]
    #[test]
    fn dereferenced_relative_symlinks_resolve_from_the_links_directory() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("real.txt"), b"x").unwrap();
        std::os::unix::fs::symlink("real.txt", sub.join("link.txt")).unwrap();

        let mut c = FileCollector::new();
        for step in c.add_path(dir.path().to_path_buf(), PathBuf::new(), true) {
            step.unwrap();
        }
        let mut names: Vec<_> = c.files.iter().map(|f| f.archive_path.clone()).collect();
        names.sort();
        assert_eq!(
            names,
            [Path::new("sub/link.txt"), Path::new("sub/real.txt")]
        );
        assert!(c.symlinks.is_empty());
    }
}
