use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
    path::Path,
};

use crate::analyze::shannon::EntropyStream;
use crate::scan::types::FileEntry;
use bpfs_core::constants::EMPTY_HASH;
use rayon::prelude::*;
use sha2::{Digest, Sha256};

/// Files above this size are read in `LARGE_CHUNK`s instead of `SMALL_CHUNK`s.
const LARGE_FILE: u64 = 16 * 1024 * 1024;
const LARGE_CHUNK: usize = 4 * 1024 * 1024;
const SMALL_CHUNK: usize = 64 * 1024;

/// Called after each chunk of a file is analyzed with
/// `(path, file_bytes_done, file_size_hint, chunk_len)`. Returning an error
/// (e.g. on cancellation) aborts the analysis.
pub type ChunkCallback<'a> = dyn Fn(&Path, u64, u64, u64) -> io::Result<()> + Sync + 'a;

/// Reads a file once, computing its SHA-256 hash, size and Shannon entropy.
///
/// # Errors
///
/// Returns an `io::Error` if the file cannot be opened or read, or if
/// `on_chunk` returns one.
fn perform_data_analysis(
    file_path: &Path,
    size_hint: u64,
    on_chunk: &ChunkCallback,
) -> io::Result<BlobInfo> {
    let mut file = File::open(file_path)?;
    let mut sha256 = Sha256::new();
    let mut entropy_stream = EntropyStream::new();

    // Large files get a bigger buffer; plain reads (rather than mmap) keep
    // memory use flat regardless of file size.
    let chunk = if size_hint > LARGE_FILE {
        LARGE_CHUNK
    } else {
        SMALL_CHUNK
    };
    let mut buffer = vec![0u8; chunk];
    let mut actual_size = 0usize;
    loop {
        let read_bytes = file.read(&mut buffer)?;
        if read_bytes == 0 {
            break;
        }
        sha256.update(&buffer[..read_bytes]);
        entropy_stream.feed_slice(&buffer[..read_bytes]);
        actual_size += read_bytes;
        on_chunk(file_path, actual_size as u64, size_hint, read_bytes as u64)?;
    }

    Ok(BlobInfo {
        hash: sha256.finalize().into(),
        size: actual_size,
        entropy: entropy_stream.entropy() as f32,
    })
}

/// Analysis result for a file's contents.
#[derive(Clone, Copy, Debug)]
pub struct BlobInfo {
    /// SHA-256 digest of full file.
    pub hash: [u8; 32],
    /// Size of the blob
    pub size: usize,
    /// Shannon entropy percentage of file contents.
    pub entropy: f32,
}

#[derive(Debug)]
pub struct BlobGroup {
    pub info: BlobInfo,
    pub indices: Vec<usize>,
}

/// Deduplicates a list of files into blobs, returning each blob and the indices
/// of files (in `files`) that map to it.
///
/// Files are analyzed in parallel, one task per file. The result is
/// deterministic: blobs appear in the order of their first file (empty files
/// share one blob, first if any), and each blob's `indices` are ascending.
///
/// `on_chunk` is called from several threads as files are analyzed.
pub fn collect_unique_blobs(
    files: &[FileEntry],
    on_chunk: &ChunkCallback,
) -> io::Result<Vec<BlobGroup>> {
    let infos: Vec<Option<BlobInfo>> = files
        .par_iter()
        .map(|entry| {
            if entry.size_hint == 0 {
                return Ok(None); // grouped below without reading
            }
            perform_data_analysis(&entry.fs_path, entry.size_hint, on_chunk)
                .map(Some)
                .map_err(|e| {
                    if e.kind() == io::ErrorKind::Interrupted {
                        e
                    } else {
                        io::Error::new(e.kind(), format!("{}: {e}", entry.fs_path.display()))
                    }
                })
        })
        .collect::<io::Result<_>>()?;

    let mut groups: Vec<BlobGroup> = Vec::new();
    let empties: Vec<usize> = (0..files.len()).filter(|&i| infos[i].is_none()).collect();
    if !empties.is_empty() {
        groups.push(BlobGroup {
            info: BlobInfo {
                hash: EMPTY_HASH,
                size: 0,
                entropy: 0.0,
            },
            indices: empties,
        });
    }
    // A file that was not empty when scanned but is now hashes to
    // EMPTY_HASH and joins the empty group (index 0) if there is one.
    let mut group_of_hash: HashMap<[u8; 32], usize> = HashMap::new();
    if !groups.is_empty() {
        group_of_hash.insert(EMPTY_HASH, 0);
    }
    for (i, info) in infos.into_iter().enumerate() {
        let Some(info) = info else { continue };
        let gi = *group_of_hash.entry(info.hash).or_insert_with(|| {
            groups.push(BlobGroup {
                info,
                indices: Vec::with_capacity(1),
            });
            groups.len() - 1
        });
        groups[gi].indices.push(i);
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpfs_core::filetimes::FileTimes;
    use std::path::PathBuf;

    fn entries(dir: &Path, contents: &[&[u8]]) -> Vec<FileEntry> {
        contents
            .iter()
            .enumerate()
            .map(|(i, body)| {
                let path = dir.join(format!("f{i}"));
                std::fs::write(&path, body).unwrap();
                FileEntry {
                    fs_path: path,
                    archive_path: PathBuf::from(format!("f{i}")),
                    size_hint: body.len() as u64,
                    filetimes: FileTimes {
                        created: 0,
                        modified: 0,
                        accessed: 0,
                    },
                }
            })
            .collect()
    }

    #[test]
    fn groups_identical_content_in_first_seen_order() {
        let dir = tempfile::tempdir().unwrap();
        let files = entries(dir.path(), &[b"bb", b"", b"aa", b"bb", b"", b"aa", b"cc"]);
        let groups = collect_unique_blobs(&files, &|_, _, _, _| Ok(())).unwrap();
        let shape: Vec<(usize, Vec<usize>)> = groups
            .iter()
            .map(|g| (g.info.size, g.indices.clone()))
            .collect();
        assert_eq!(
            shape,
            [
                (0, vec![1, 4]),
                (2, vec![0, 3]),
                (2, vec![2, 5]),
                (2, vec![6]),
            ]
        );
        assert_eq!(groups[0].info.hash, EMPTY_HASH);
    }
}
