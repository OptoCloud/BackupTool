use bpfs_core::filetimes::FileTimes;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct DirectoryEntry {
    pub fs_path: PathBuf,
    pub archive_path: PathBuf,
    pub filetimes: FileTimes,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub fs_path: PathBuf,
    pub archive_path: PathBuf,
    pub size_hint: u64,
    pub filetimes: FileTimes,
}

/// A symbolic link, stored as the link itself (its target is not followed).
///
/// TODO: Hard links are stored as separate files that share one deduplicated
/// blob; restoring them as hard links is not supported yet.
#[derive(Debug, Clone)]
pub struct SymlinkEntry {
    pub fs_path: PathBuf,
    pub archive_path: PathBuf,
    /// The link's target exactly as `read_link` returned it.
    pub fs_target_path: PathBuf,
    /// The link points at a directory (needed to recreate it on Windows).
    pub target_is_dir: bool,
    pub filetimes: FileTimes,
}
